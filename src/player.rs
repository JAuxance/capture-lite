//! Lecteur intégré : FFmpeg décode l'image (RGBA) et le son (PCM f32),
//! egui affiche les images, cpal joue le son. L'horloge démarre quand la
//! première image et le début du son sont prêts, pour rester synchronisés.

use crate::ffmpeg::{self, Probe};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use eframe::egui;
use std::collections::VecDeque;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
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

impl Player {
    pub fn open(ff: &Path, path: &Path, uuid: &str) -> Result<Self, String> {
        let info = ffmpeg::probe(ff, path).ok_or("Impossible de lire cette vidéo")?;
        if info.width == 0 {
            return Err("Aucune piste vidéo".into());
        }
        let scale = (1600.0 / info.width as f64).min(900.0 / info.height as f64).min(1.0);
        let mut p = Self {
            uuid: uuid.to_string(),
            path: path.to_path_buf(),
            ff: ff.to_path_buf(),
            w: even(info.width as f64 * scale),
            h: even(info.height as f64 * scale),
            fps: info.fps.clamp(1.0, 60.0),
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
        let p = self.clock_base + self.clock_start.map(|t| t.elapsed().as_secs_f64()).unwrap_or(0.0);
        p.min(self.info.duration)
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
            .args(["-an", "-sn", "-vf"])
            .arg(format!("fps={},scale={}:{}:flags=bilinear", self.fps, self.w, self.h))
            .args(["-pix_fmt", "rgba", "-f", "rawvideo", "pipe:1"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = c.spawn().ok()?;
        ffmpeg::bind_to_app_lifetime(&child);
        let mut out = child.stdout.take()?;
        let (tx, rx) = sync_channel::<Frame>(4);
        let done = Arc::new(AtomicBool::new(false));
        let done2 = done.clone();
        let size = (self.w * self.h * 4) as usize;
        let fps = self.fps;
        std::thread::spawn(move || {
            let mut n: u64 = 0;
            loop {
                let mut buf = vec![0u8; size];
                if out.read_exact(&mut buf).is_err() {
                    break;
                }
                if tx.send((t + n as f64 / fps, buf)).is_err() {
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
        let (r2, h2, v2) = (ring.clone(), hold.clone(), self.volume.clone());
        let stream = dev
            .build_output_stream(
                &cfg,
                move |data: &mut [f32], _: &cpal::OutputCallbackInfo| {
                    if h2.load(Ordering::Relaxed) {
                        data.fill(0.0);
                        return;
                    }
                    let vol = f32::from_bits(v2.load(Ordering::Relaxed));
                    let mut r = r2.lock().unwrap();
                    for s in data.iter_mut() {
                        *s = r.pop_front().unwrap_or(0.0) * vol;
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
        Some(AudioOut { child, _stream: stream, ring, hold, stop, rate, ch })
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
        let pos = self.position();
        let mut latest: Option<Frame> = None;
        while let Some(f) = self.next_frame() {
            if f.0 <= pos + 0.5 / self.fps {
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
