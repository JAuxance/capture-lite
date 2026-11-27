//! Lecteur intégré : FFmpeg décode l'image (RGBA) et le son (PCM f32),
//! egui affiche les images, cpal joue le son. L'horloge démarre quand la
//! première image et le début du son sont prêts, puis se recale en douceur
//! sur le son réellement joué : l'image suit toujours le son.

use crate::ffmpeg::{self, Probe};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use eframe::egui;
use std::collections::VecDeque;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::Instant;

type Frame = (f64, Vec<u8>);

struct VideoDec {
    child: Child,
    rx: Receiver<Frame>,
    done: Arc<AtomicBool>,
}

impl Drop for VideoDec {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct AudioOut {
    child: Child,
    _stream: cpal::Stream,
    ring: Arc<Mutex<VecDeque<f32>>>,
    hold: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    rate: u32,
    ch: usize,
    /// Position de lecture à laquelle ce flux a démarré.
    start: f64,
    /// Échantillons envoyés à la carte son avant le dernier rappel audio.
    played: Arc<AtomicU64>,
    /// Délai estimé entre l'envoi à la carte son et l'écoute, en microsecondes.
    latency_us: Arc<AtomicU32>,
}

impl Drop for AudioOut {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[allow(dead_code)]
pub struct Player {
    pub uuid: String,
    path: PathBuf,
    ff: PathBuf,
    pub info: Probe,
    w: u32,
    h: u32,
    fps: f64,
    /// Secondes de chronologie par seconde réelle. Vaut 1, sauf pour les vidéos
    /// d'avant la correction, dont la chronologie contient des vides aux jonctions.
    stretch: f64,
    tex: Option<egui::TextureHandle>,
    video: Option<VideoDec>,
    audio: Option<AudioOut>,
    volume: Arc<AtomicU32>,
    pub muted: bool,
    vol: f32,
    clock_base: f64,
    clock_start: Option<Instant>,
    buffering: bool,
    buffer_since: Instant,
    pub paused: bool,
    pending: Option<Frame>,
    pub shown: f64,
    pub ended: bool,
}

fn even(x: f64) -> u32 {
    ((x.round() as u32) / 2 * 2).max(2)
}

/// Détecte les anciennes vidéos : moyenne d'images 0,5 à 5 % sous la fréquence
/// nominale, signature des vides ajoutés à chaque jonction de segments.
fn timeline_stretch(info: &Probe) -> f64 {
    if info.fps <= 0.0 || info.nominal_fps <= 0.0 {
        return 1.0;
    }
    let ratio = info.nominal_fps / info.fps;
    if (1.005..=1.05).contains(&ratio) { ratio } else { 1.0 }
}

impl Player {
    pub fn open(ff: &Path, path: &Path, uuid: &str) -> Result<Self, String> {
        let info = ffmpeg::probe(ff, path).ok_or("Impossible de lire cette vidéo")?;
        if info.width == 0 {
            return Err("Aucune piste vidéo".into());
        }
        let scale = (1600.0 / info.width as f64).min(900.0 / info.height as f64).min(1.0);
        let stretch = timeline_stretch(&info);
        let fps = if stretch > 1.0 { info.nominal_fps } else { info.fps };
        let mut p = Self {
            uuid: uuid.to_string(),
            path: path.to_path_buf(),
            ff: ff.to_path_buf(),
            w: even(info.width as f64 * scale),
            h: even(info.height as f64 * scale),
            fps: fps.clamp(1.0, 60.0),
            stretch,
            info,
            tex: None,
            video: None,
            audio: None,
            volume: Arc::new(AtomicU32::new(1.0f32.to_bits())),
            muted: false,
            vol: 1.0,
            clock_base: 0.0,
            clock_start: None,
            buffering: true,
            buffer_since: Instant::now(),
            paused: false,
            pending: None,
            shown: 0.0,
            ended: false,
        };
        p.seek(0.0);
        Ok(p)
    }

    pub fn aspect(&self) -> f32 {
        self.w as f32 / self.h as f32
    }

    pub fn texture(&self) -> Option<egui::TextureId> {
        self.tex.as_ref().map(|t| t.id())
    }

    pub fn duration(&self) -> f64 {
        self.info.duration
    }

    pub fn volume(&self) -> f32 {
        self.vol
    }

    pub fn set_volume(&mut self, v: f32) {
        self.vol = v.clamp(0.0, 1.0);
        self.apply_volume();
    }

    pub fn toggle_mute(&mut self) {
        self.muted = !self.muted;
        self.apply_volume();
    }

    fn apply_volume(&self) {
        let v = if self.muted { 0.0 } else { self.vol };
        self.volume.store(v.to_bits(), Ordering::Relaxed);
    }

    pub fn position(&self) -> f64 {
        let p = self.clock_base + self.clock_start.map(|t| t.elapsed().as_secs_f64() * self.stretch).unwrap_or(0.0);
        p.min(self.info.duration)
    }

    /// Recale doucement l'horloge sur le son entendu (2 ms max par appel, invisible).
    fn sync_to_audio(&mut self) {
        let (Some(a), Some(started)) = (&self.audio, self.clock_start) else { return };
        // File vide : fin du son ou sous-alimentation, la mesure n'est pas fiable.
        if a.ring.lock().unwrap().is_empty() {
            return;
        }
        let played = a.played.load(Ordering::Relaxed);
        if played == 0 {
            return;
        }
        let latency = a.latency_us.load(Ordering::Relaxed) as f64 / 1_000_000.0;
        let heard = (played as f64 / (a.rate as f64 * a.ch as f64) - latency).max(0.0);
        let audio_pos = a.start + heard * self.stretch;
        let clock = self.clock_base + started.elapsed().as_secs_f64() * self.stretch;
        self.clock_base += ((audio_pos - clock) * 0.05).clamp(-0.002, 0.002);
    }

    pub fn seek(&mut self, t: f64) {
        let t = t.clamp(0.0, (self.info.duration - 0.05).max(0.0));
        self.video = None;
        self.audio = None;
        self.pending = None;
        self.ended = false;
        self.clock_base = t;
        self.clock_start = None;
        self.buffering = true;
        self.buffer_since = Instant::now();
        self.shown = t;
        self.video = self.start_video(t);
        if self.info.has_audio {
            self.audio = self.start_audio(t);
        }
    }

    pub fn toggle_pause(&mut self) {
        if self.ended {
            self.paused = false;
            self.seek(0.0);
            return;
        }
        self.set_paused(!self.paused);
    }

    pub fn set_paused(&mut self, paused: bool) {
        if paused == self.paused {
            return;
        }
        self.paused = paused;
        if paused {
            self.clock_base = self.position();
            self.clock_start = None;
            if let Some(a) = &self.audio {
                a.hold.store(true, Ordering::SeqCst);
            }
        } else if !self.buffering {
            self.clock_start = Some(Instant::now());
            if let Some(a) = &self.audio {
                a.hold.store(false, Ordering::SeqCst);
            }
        }
    }

    fn start_video(&self, t: f64) -> Option<VideoDec> {
        let mut c = ffmpeg::command(&self.ff);
        c.args(["-hide_banner", "-loglevel", "error", "-ss"])
            .arg(format!("{t:.3}"))
            .arg("-i")
            .arg(&self.path)
            .args(["-an", "-sn"]);
        if self.stretch > 1.0 {
            // Ancienne vidéo : on lit les images sans répéter celles des vides,
            // comme le son, pour que les deux restent alignés.
            c.args(["-fps_mode", "passthrough", "-vf"])
                .arg(format!("scale={}:{}:flags=bilinear", self.w, self.h));
        } else {
            c.arg("-vf").arg(format!("fps={},scale={}:{}:flags=bilinear", self.fps, self.w, self.h));
        }
        c.args(["-pix_fmt", "rgba", "-f", "rawvideo", "pipe:1"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = c.spawn().ok()?;
        ffmpeg::bind_to_app_lifetime(&child);
        let mut out = child.stdout.take()?;
        let (tx, rx) = sync_channel::<Frame>(4);
        let done = Arc::new(AtomicBool::new(false));
        let done2 = done.clone();
        let size = (self.w * self.h * 4) as usize;
        let frame_step = self.stretch / self.fps;
        std::thread::spawn(move || {
            let mut n: u64 = 0;
            loop {
                let mut buf = vec![0u8; size];
                if out.read_exact(&mut buf).is_err() {
                    break;
                }
                if tx.send((t + n as f64 * frame_step, buf)).is_err() {
                    break;
                }
                n += 1;
            }
            done2.store(true, Ordering::SeqCst);
        });
        Some(VideoDec { child, rx, done })
    }

    fn start_audio(&self, t: f64) -> Option<AudioOut> {
        let host = cpal::default_host();
        let dev = host.default_output_device()?;
        let sup = dev.default_output_config().ok()?;
        let rate = sup.sample_rate().0;
        let ch = sup.channels() as usize;
        let cfg: cpal::StreamConfig = sup.config();

        let ring: Arc<Mutex<VecDeque<f32>>> = Arc::new(Mutex::new(VecDeque::new()));
        let hold = Arc::new(AtomicBool::new(true));
        let stop = Arc::new(AtomicBool::new(false));
        let played = Arc::new(AtomicU64::new(0));
        let latency_us = Arc::new(AtomicU32::new(0));
        let (r2, h2, v2, p2, l2) = (ring.clone(), hold.clone(), self.volume.clone(), played.clone(), latency_us.clone());
        let mut total: u64 = 0;
        let stream = dev
            .build_output_stream(
                &cfg,
                move |data: &mut [f32], info: &cpal::OutputCallbackInfo| {
                    if h2.load(Ordering::Relaxed) {
                        data.fill(0.0);
                        return;
                    }
                    let ts = info.timestamp();
                    if let Some(d) = ts.playback.duration_since(&ts.callback) {
                        l2.store(d.as_micros().min(500_000) as u32, Ordering::Relaxed);
                    }
                    p2.store(total, Ordering::Relaxed);
                    let vol = f32::from_bits(v2.load(Ordering::Relaxed));
                    let mut r = r2.lock().unwrap();
                    for s in data.iter_mut() {
                        // Seul le vrai son fait avancer l'horloge, pas le silence de secours.
                        *s = match r.pop_front() {
                            Some(x) => {
                                total += 1;
                                x * vol
                            }
                            None => 0.0,
                        };
                    }
                },
                |e| eprintln!("lecture audio : {e}"),
                None,
            )
            .ok()?;
        stream.play().ok()?;

        let mut c = ffmpeg::command(&self.ff);
        c.args(["-hide_banner", "-loglevel", "error", "-ss"])
            .arg(format!("{t:.3}"))
            .arg("-i")
            .arg(&self.path)
            .args(["-vn", "-sn", "-f", "f32le", "-ac"])
            .arg(ch.to_string())
            .arg("-ar")
            .arg(rate.to_string())
            .arg("pipe:1")
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = c.spawn().ok()?;
        ffmpeg::bind_to_app_lifetime(&child);
        let mut out = child.stdout.take()?;
        let (r3, s3) = (ring.clone(), stop.clone());
        let cap = rate as usize * ch / 2; // 0,5 s d'avance max
        std::thread::spawn(move || {
            let mut buf = [0u8; 8192];
            let mut carry: Vec<u8> = Vec::new();
            while !s3.load(Ordering::Relaxed) {
                while r3.lock().unwrap().len() > cap {
                    if s3.load(Ordering::Relaxed) {
                        return;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                let n = match out.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => n,
                };
                carry.extend_from_slice(&buf[..n]);
                let whole = carry.len() / 4 * 4;
                {
                    let mut r = r3.lock().unwrap();
                    for c in carry[..whole].chunks_exact(4) {
                        r.push_back(f32::from_le_bytes([c[0], c[1], c[2], c[3]]));
                    }
                }
                carry.drain(..whole);
            }
        });
        Some(AudioOut { child, _stream: stream, ring, hold, stop, rate, ch, start: t, played, latency_us })
    }

    fn upload(&mut self, ctx: &egui::Context, buf: &[u8]) {
        let img = egui::ColorImage::from_rgba_unmultiplied([self.w as usize, self.h as usize], buf);
        match &mut self.tex {
            Some(t) => t.set(img, egui::TextureOptions::LINEAR),
            None => self.tex = Some(ctx.load_texture("player", img, egui::TextureOptions::LINEAR)),
        }
    }

    fn next_frame(&mut self) -> Option<Frame> {
        if self.pending.is_none() {
            if let Some(v) = &self.video {
                match v.rx.try_recv() {
                    Ok(f) => self.pending = Some(f),
                    Err(TryRecvError::Empty) | Err(TryRecvError::Disconnected) => {}
                }
            }
        }
        self.pending.take()
    }

    /// À appeler à chaque image d'interface.
    pub fn update(&mut self, ctx: &egui::Context) {
        if self.buffering {
            if let Some(f) = self.next_frame() {
                self.upload(ctx, &f.1);
                self.shown = f.0;
                self.clock_base = f.0;
                let audio_ready = match &self.audio {
                    Some(a) => {
                        a.ring.lock().unwrap().len() >= a.rate as usize * a.ch / 20
                            || self.buffer_since.elapsed().as_secs_f32() > 1.5
                    }
                    None => true,
                };
                if audio_ready {
                    self.buffering = false;
                    if !self.paused {
                        self.clock_start = Some(Instant::now());
                        if let Some(a) = &self.audio {
                            a.hold.store(false, Ordering::SeqCst);
                        }
                    }
                } else {
                    // garde l'image (déjà affichée) en attendant le son
                    self.pending = Some(f);
                }
            } else if self.video.as_ref().map(|v| v.done.load(Ordering::SeqCst)).unwrap_or(true) {
                self.buffering = false;
                self.ended = true;
                self.paused = true;
            }
            ctx.request_repaint_after(std::time::Duration::from_millis(5));
            return;
        }
        if self.paused {
            return;
        }
        self.sync_to_audio();
        let pos = self.position();
        let mut latest: Option<Frame> = None;
        while let Some(f) = self.next_frame() {
            if f.0 <= pos + 0.5 * self.stretch / self.fps {
                latest = Some(f);
            } else {
                self.pending = Some(f);
                break;
            }
        }
        if let Some(f) = latest {
            self.upload(ctx, &f.1);
            self.shown = f.0;
        }
        let video_done = self.video.as_ref().map(|v| v.done.load(Ordering::SeqCst)).unwrap_or(true);
        if video_done && self.pending.is_none() && pos >= self.info.duration - 0.25 {
            self.ended = true;
            self.set_paused(true);
            self.clock_base = self.info.duration;
        }
        ctx.request_repaint_after(std::time::Duration::from_millis(4));
    }
}
