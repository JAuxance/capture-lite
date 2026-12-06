//! Lecteur intégré : FFmpeg décode l'image (RGBA) et le son (PCM f32),
//! egui affiche les images, cpal joue le son. L'horloge démarre quand la
//! première image et le début du son sont prêts, puis se recale en douceur
//! sur le son réellement joué : l'image suit toujours le son.
//!
//! Sauts rapides :
//! - la sortie son reste ouverte d'un saut à l'autre (seul le décodeur change) ;
//! - les anciens décodeurs sont arrêtés hors du thread de l'interface ;
//! - des sauts rapprochés (touche maintenue) sont regroupés ;
//! - pendant un glissement sur la timeline, seule l'image clé la plus proche
//!   est décodée (aperçu instantané), puis le saut exact a lieu au relâcher ;
//! - les images sont converties dans le thread du décodeur, pas dans l'interface.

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
use std::time::{Duration, Instant};

type Frame = (f64, egui::ColorImage);

/// Sauts plus rapprochés que ça : regroupés (on attend le dernier).
const SEEK_BURST: Duration = Duration::from_millis(150);
const SEEK_SETTLE: Duration = Duration::from_millis(60);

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

/// Sortie son, ouverte une fois pour toute la lecture.
struct AudioDev {
    _stream: cpal::Stream,
    ring: Arc<Mutex<VecDeque<f32>>>,
    hold: Arc<AtomicBool>,
    rate: u32,
    ch: usize,
    /// Échantillons joués depuis le dernier saut.
    total: Arc<AtomicU64>,
    /// Échantillons envoyés à la carte son avant le dernier rappel audio.
    played: Arc<AtomicU64>,
    /// Délai estimé entre l'envoi à la carte son et l'écoute, en microsecondes.
    latency_us: Arc<AtomicU32>,
}

/// Décodeur du son à partir d'une position.
struct AudioFeed {
    child: Child,
    stop: Arc<AtomicBool>,
    /// Le décodeur a tout envoyé (fin de la vidéo).
    eof: Arc<AtomicBool>,
    /// Position de lecture à laquelle ce flux a démarré.
    start: f64,
}

impl Drop for AudioFeed {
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
    /// Vidéo distante (coach) : image clé affichée pendant que le saut exact charge.
    peek: Option<VideoDec>,
    dev: Option<AudioDev>,
    feed: Option<AudioFeed>,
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
    /// Saut demandé, pas encore lancé : (position, demandé à, aperçu seul).
    seek_due: Option<(f64, Instant, bool)>,
    /// Compteur des sauts et pauses (visionnage ensemble : repère les actions).
    pub actions: u64,
    last_seek: Instant,
    /// Image d'aperçu (glissement sur la timeline) : l'horloge ne tourne pas.
    previewing: bool,
    /// Image affichée, horloge en attente d'un peu de son.
    wait_audio: bool,
    /// Images envoyées à l'écran (mesures).
    uploads: u64,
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

/// Arrête des décodeurs sans bloquer l'interface.
fn retire<T: Send + 'static>(x: Option<T>) {
    if let Some(x) = x {
        std::thread::spawn(move || drop(x));
    }
}

/// Options d'entrée de FFmpeg : lecture HTTP (mode Coach) sur une seule
/// connexion réutilisée, sans requête de test.
fn input_args(c: &mut std::process::Command, path: &Path) {
    if path.to_string_lossy().starts_with("http://") {
        c.args(["-multiple_requests", "1", "-seekable", "1"]);
    }
    ffmpeg::remote_input_args(c, path);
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
        let volume = Arc::new(AtomicU32::new(1.0f32.to_bits()));
        let dev = if info.has_audio { open_audio(volume.clone()) } else { None };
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
            peek: None,
            dev,
            feed: None,
            volume,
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
            seek_due: None,
            actions: 0,
            last_seek: Instant::now() - SEEK_BURST,
            previewing: false,
            wait_audio: false,
            uploads: 0,
        };
        p.seek(0.0);
        p.launch_due(true);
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

    /// En attente d'images (chargement après un saut ou réseau lent).
    pub fn is_buffering(&self) -> bool {
        self.buffering || self.seek_due.is_some()
    }

    pub fn position(&self) -> f64 {
        let p = self.clock_base + self.clock_start.map(|t| t.elapsed().as_secs_f64() * self.stretch).unwrap_or(0.0);
        p.min(self.info.duration)
    }

    /// Recale doucement l'horloge sur le son entendu (2 ms max par appel, invisible).
    fn sync_to_audio(&mut self) {
        let (Some(a), Some(f), Some(started)) = (&self.dev, &self.feed, self.clock_start) else { return };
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
        let audio_pos = f.start + heard * self.stretch;
        let clock = self.clock_base + started.elapsed().as_secs_f64() * self.stretch;
        self.clock_base += ((audio_pos - clock) * 0.05).clamp(-0.002, 0.002);
    }

    /// Coupe image et son en cours (sans attendre la fin des processus).
    fn stop_decoders(&mut self) {
        retire(self.video.take());
        retire(self.peek.take());
        if let Some(f) = &self.feed {
            f.stop.store(true, Ordering::SeqCst);
        }
        retire(self.feed.take());
        if let Some(a) = &self.dev {
            a.hold.store(true, Ordering::SeqCst);
            a.ring.lock().unwrap().clear();
            a.total.store(0, Ordering::SeqCst);
            a.played.store(0, Ordering::SeqCst);
        }
        self.pending = None;
    }

    fn request(&mut self, t: f64, preview: bool) {
        let t = t.clamp(0.0, (self.info.duration - 0.05).max(0.0));
        self.actions += 1;
        self.stop_decoders();
        self.ended = false;
        self.clock_base = t;
        self.clock_start = None;
        self.buffering = true;
        self.buffer_since = Instant::now();
        self.shown = t;
        self.previewing = preview;
        self.wait_audio = false;
        // Rafale (touche maintenue, glissement) : on attend que ça se pose.
        let burst = self.last_seek.elapsed() < SEEK_BURST;
        self.last_seek = Instant::now();
        let at = if burst { Instant::now() + SEEK_SETTLE } else { Instant::now() };
        self.seek_due = Some((t, at, preview));
    }

    /// Saut exact (image et son).
    pub fn seek(&mut self, t: f64) {
        self.request(t, false);
    }

    /// Aperçu pendant un glissement : image clé la plus proche, sans son.
    pub fn preview(&mut self, t: f64) {
        self.request(t, true);
    }

    /// Image par image (en pause) : `n` images en avant ou en arrière.
    pub fn step(&mut self, n: i32) {
        self.set_paused(true);
        let base = self.seek_due.map(|s| s.0).unwrap_or(self.shown);
        self.seek(base + n as f64 * self.stretch / self.fps);
    }

    /// Lance le saut demandé quand il est temps.
    fn launch_due(&mut self, now: bool) {
        let Some((t, at, preview)) = self.seek_due else { return };
        if !now && Instant::now() < at {
            return;
        }
        self.seek_due = None;
        self.video = self.start_video(t, preview);
        if !preview && self.is_remote() {
            self.peek = self.start_video(t, true);
        }
        if !preview && self.dev.is_some() {
            self.feed = self.start_feed(t);
        }
    }

    fn is_remote(&self) -> bool {
        self.path.to_string_lossy().starts_with("http://")
    }

    pub fn toggle_pause(&mut self) {
        if self.ended {
            self.paused = false;
            self.seek(0.0);
            return;
        }
        if self.previewing {
            // Reprise après un aperçu : saut exact à l'image affichée.
            self.paused = false;
            self.seek(self.shown);
            return;
        }
        self.set_paused(!self.paused);
    }

    pub fn set_paused(&mut self, paused: bool) {
        if paused == self.paused {
            return;
        }
        self.actions += 1;
        self.paused = paused;
        if paused {
            self.clock_base = self.position();
            self.clock_start = None;
            if let Some(a) = &self.dev {
                a.hold.store(true, Ordering::SeqCst);
            }
        } else if self.previewing {
            let t = self.shown;
            self.seek(t);
        } else if !self.buffering {
            self.clock_start = Some(Instant::now());
            if let Some(a) = &self.dev {
                a.hold.store(false, Ordering::SeqCst);
            }
        }
    }

    fn start_video(&self, t: f64, preview: bool) -> Option<VideoDec> {
        let mut c = ffmpeg::command(&self.ff);
        c.args(["-hide_banner", "-loglevel", "error"]);
        if preview {
            // Image clé la plus proche, un seul thread : pas d'attente des
            // images suivantes pour sortir la première.
            c.args(["-noaccurate_seek", "-threads", "1"]);
        } else {
            // Décodage par la carte graphique quand c'est possible (sinon logiciel).
            // Pas de décodage par la carte graphique : son initialisation coûte
            // ~200 ms à chaque saut, et le processeur suit sans peine à 60 i/s.
        }
        input_args(&mut c, &self.path);
        c.arg("-ss").arg(format!("{t:.3}")).arg("-i").arg(&self.path).args(["-an", "-sn"]);
        if preview {
            c.args(["-frames:v", "1", "-vf"]).arg(format!("scale={}:{}:flags=fast_bilinear", self.w, self.h));
        } else if self.stretch > 1.0 {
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
        let (w, h) = (self.w as usize, self.h as usize);
        let frame_step = self.stretch / self.fps;
        std::thread::spawn(move || {
            let mut n: u64 = 0;
            let mut buf = vec![0u8; w * h * 4];
            loop {
                if out.read_exact(&mut buf).is_err() {
                    break;
                }
                // Conversion ici, hors de l'interface (alpha toujours opaque).
                let img = egui::ColorImage::from_rgba_premultiplied([w, h], &buf);
                if tx.send((t + n as f64 * frame_step, img)).is_err() {
                    break;
                }
                n += 1;
            }
            done2.store(true, Ordering::SeqCst);
        });
        Some(VideoDec { child, rx, done })
    }

    fn start_feed(&self, t: f64) -> Option<AudioFeed> {
        let a = self.dev.as_ref()?;
        let mut c = ffmpeg::command(&self.ff);
        c.args(["-hide_banner", "-loglevel", "error"]);
        input_args(&mut c, &self.path);
        c.arg("-ss")
            .arg(format!("{t:.3}"))
            .arg("-i")
            .arg(&self.path)
            .args(["-vn", "-sn", "-f", "f32le", "-ac"])
            .arg(a.ch.to_string())
            .arg("-ar")
            .arg(a.rate.to_string())
            .arg("pipe:1")
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = c.spawn().ok()?;
        ffmpeg::bind_to_app_lifetime(&child);
        let mut out = child.stdout.take()?;
        let stop = Arc::new(AtomicBool::new(false));
        let eof = Arc::new(AtomicBool::new(false));
        let (r3, s3, e3) = (a.ring.clone(), stop.clone(), eof.clone());
        let cap = a.rate as usize * a.ch / 2; // 0,5 s d'avance max
        std::thread::spawn(move || {
            let mut buf = [0u8; 8192];
            let mut carry: Vec<u8> = Vec::new();
            while !s3.load(Ordering::Relaxed) {
                while r3.lock().unwrap().len() > cap {
                    if s3.load(Ordering::Relaxed) {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                let n = match out.read(&mut buf) {
                    Ok(0) | Err(_) => {
                        e3.store(true, Ordering::SeqCst);
                        break;
                    }
                    Ok(n) => n,
                };
                carry.extend_from_slice(&buf[..n]);
                let whole = carry.len() / 4 * 4;
                {
                    let mut r = r3.lock().unwrap();
                    // Vérifié sous le verrou : après un saut, plus rien de l'ancien flux.
                    if s3.load(Ordering::SeqCst) {
                        return;
                    }
                    for c in carry[..whole].chunks_exact(4) {
                        r.push_back(f32::from_le_bytes([c[0], c[1], c[2], c[3]]));
                    }
                }
                carry.drain(..whole);
            }
        });
        Some(AudioFeed { child, stop, eof, start: t })
    }

    fn upload(&mut self, ctx: &egui::Context, img: egui::ColorImage) {
        self.uploads += 1;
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
        if self.seek_due.is_some() {
            self.launch_due(false);
            ctx.request_repaint_after(Duration::from_millis(10));
            return;
        }
        if self.buffering && self.wait_audio {
            // Image déjà affichée : on attend seulement le son.
            self.try_start_clock();
            ctx.request_repaint_after(Duration::from_millis(5));
            return;
        }
        if self.buffering {
            if let Some(img) = self.peek.as_ref().and_then(|p| p.rx.try_recv().ok()).map(|f| f.1) {
                // Image clé en attendant l'image exacte (vidéo d'un joueur).
                self.upload(ctx, img);
            }
            if let Some((ft, img)) = self.next_frame() {
                retire(self.peek.take());
                self.upload(ctx, img);
                self.shown = if self.previewing { self.clock_base } else { ft };
                if self.previewing {
                    self.buffering = false;
                    return;
                }
                self.clock_base = ft;
                let audio_ready = self.audio_ready();
                self.buffering = false;
                if !audio_ready {
                    // Image affichée ; on attend un peu de son avant de lancer l'horloge.
                    self.buffering = true;
                    self.wait_audio = true;
                }
                self.try_start_clock();
            } else if self.video.as_ref().map(|v| v.done.load(Ordering::SeqCst)).unwrap_or(true) {
                self.buffering = false;
                if !self.previewing {
                    self.ended = true;
                    self.paused = true;
                }
            }
            ctx.request_repaint_after(Duration::from_millis(5));
            return;
        }
        if self.paused || self.previewing {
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
        if let Some((ft, img)) = latest {
            self.upload(ctx, img);
            self.shown = ft;
        }
        let video_done = self.video.as_ref().map(|v| v.done.load(Ordering::SeqCst)).unwrap_or(true);
        if video_done && self.pending.is_none() && pos >= self.info.duration - 0.25 {
            self.ended = true;
            self.set_paused(true);
            self.clock_base = self.info.duration;
        }
        // Prochaine image : on se réveille juste à temps (l'écran limite déjà la cadence).
        let next = self.pending.as_ref().map(|f| ((f.0 - pos) / self.stretch).max(0.0)).unwrap_or(0.004);
        ctx.request_repaint_after(Duration::from_secs_f64(next.min(0.016)));
    }

    /// 50 ms de son prêtes, son terminé (fin de vidéo) ou 1,5 s d'attente.
    fn audio_ready(&self) -> bool {
        match (&self.dev, &self.feed) {
            (Some(a), Some(f)) => {
                a.ring.lock().unwrap().len() >= a.rate as usize * a.ch / 20
                    || f.eof.load(Ordering::SeqCst)
                    || self.buffer_since.elapsed().as_secs_f32() > 1.5
            }
            _ => true,
        }
    }

    /// Démarre l'horloge quand un peu de son est prêt (ou après 1,5 s sans son).
    fn try_start_clock(&mut self) {
        if self.wait_audio {
            if !self.audio_ready() {
                return;
            }
            self.wait_audio = false;
            self.buffering = false;
        }
        if !self.paused {
            self.clock_start = Some(Instant::now());
            if let Some(a) = &self.dev {
                a.hold.store(false, Ordering::SeqCst);
            }
        }
    }
}

/// Ouvre la sortie son (une fois par lecture).
fn open_audio(volume: Arc<AtomicU32>) -> Option<AudioDev> {
    let host = cpal::default_host();
    let dev = host.default_output_device()?;
    let sup = dev.default_output_config().ok()?;
    let rate = sup.sample_rate().0;
    let ch = sup.channels() as usize;
    let cfg: cpal::StreamConfig = sup.config();
    let ring: Arc<Mutex<VecDeque<f32>>> = Arc::new(Mutex::new(VecDeque::new()));
    let hold = Arc::new(AtomicBool::new(true));
    let total = Arc::new(AtomicU64::new(0));
    let played = Arc::new(AtomicU64::new(0));
    let latency_us = Arc::new(AtomicU32::new(0));
    let (r2, h2, v2, t2, p2, l2) = (ring.clone(), hold.clone(), volume, total.clone(), played.clone(), latency_us.clone());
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
                let before = t2.load(Ordering::Relaxed);
                p2.store(before, Ordering::Relaxed);
                let vol = f32::from_bits(v2.load(Ordering::Relaxed));
                let mut n = 0u64;
                let mut r = r2.lock().unwrap();
                for s in data.iter_mut() {
                    // Seul le vrai son fait avancer l'horloge, pas le silence de secours.
                    *s = match r.pop_front() {
                        Some(x) => {
                            n += 1;
                            x * vol
                        }
                        None => 0.0,
                    };
                }
                t2.fetch_add(n, Ordering::Relaxed);
            },
            |e| eprintln!("lecture audio : {e}"),
            None,
        )
        .ok()?;
    stream.play().ok()?;
    Some(AudioDev { _stream: stream, ring, hold, rate, ch, total, played, latency_us })
}

#[cfg(test)]
mod bench {
    use super::*;

    /// Attend l'image exacte après un saut ; renvoie le délai (et, s'il y en a
    /// eu une avant, celui de la première image affichée).
    fn until_shown(p: &mut Player, ctx: &egui::Context) -> Duration {
        let (t0, u0) = (Instant::now(), p.uploads);
        let mut first = None;
        while (p.buffering || p.seek_due.is_some()) && t0.elapsed() < Duration::from_secs(10) {
            p.update(ctx);
            if first.is_none() && p.uploads > u0 {
                first = Some(t0.elapsed());
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        let total = t0.elapsed();
        if let Some(f) = first.filter(|f| total.saturating_sub(*f) > Duration::from_millis(30)) {
            eprintln!("    image clé à {f:?}, image exacte à {total:?}");
        }
        total
    }

    /// `CL_FFMPEG`, `CL_TEST_VIDEO` : mesures du lecteur, en local puis côté
    /// coach (proxy, réseau simulé : 40 ms aller-retour, 20 Mb/s).
    #[test]
    #[ignore = "mesure, fichiers de test"]
    fn seek_latency() {
        let src = std::env::var("CL_TEST_VIDEO").unwrap();
        eprintln!("== local");
        measure(&src);
        let path = PathBuf::from(&src);
        let size = std::fs::metadata(&path).unwrap().len();
        let mbps: f64 = std::env::var("CL_MBPS").ok().and_then(|v| v.parse().ok()).unwrap_or(20.0);
        let fetch: crate::remote::proxy::Fetch = Arc::new(move |_: &str, off: u64, len: u32| {
            use std::io::{Seek, SeekFrom};
            let mut f = std::fs::File::open(&path).map_err(|e| e.to_string())?;
            f.seek(SeekFrom::Start(off)).map_err(|e| e.to_string())?;
            let mut b = Vec::new();
            f.take(len as u64).read_to_end(&mut b).map_err(|e| e.to_string())?;
            // Réseau simulé : 40 ms aller-retour, 20 Mb/s partagés entre les requêtes.
            static LINK: Mutex<()> = Mutex::new(());
            std::thread::sleep(Duration::from_millis(20));
            {
                let _l = LINK.lock().unwrap();
                std::thread::sleep(Duration::from_secs_f64(b.len() as f64 * 8.0 / (mbps * 1e6)));
            }
            std::thread::sleep(Duration::from_millis(20));
            Ok(b)
        });
        let sizes = Arc::new(Mutex::new(std::collections::HashMap::from([("v".to_string(), size)])));
        let proxy = crate::remote::proxy::Proxy::start(fetch, sizes).unwrap();
        eprintln!("== coach (40 ms, {mbps} Mb/s)");
        measure(&proxy.url("v"));
    }

    fn measure(src: &str) {
        let ff = PathBuf::from(std::env::var("CL_FFMPEG").unwrap());
        let ctx = egui::Context::default();
        let t = Instant::now();
        let mut p = Player::open(&ff, Path::new(src), "bench").unwrap();
        let first = until_shown(&mut p, &ctx);
        eprintln!("ouverture + 1re image : {:?} ({}x{}, {:.0} i/s, {:.1} s)", t.elapsed(), p.w, p.h, p.fps, p.duration());
        let _ = first;

        // Lecture 3 s : images affichées / attendues.
        let (mut shown, mut frames) = (p.shown, 0);
        let t0 = Instant::now();
        let start_pos = p.position();
        while t0.elapsed() < Duration::from_secs(3) {
            p.update(&ctx);
            if p.shown != shown {
                shown = p.shown;
                frames += 1;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        let played = p.position() - start_pos;
        eprintln!("lecture : {frames} images en {played:.2} s de vidéo ({:.1} i/s, attendu {:.0})", frames as f64 / played, p.fps);

        let d = p.duration();
        let mut exact = vec![];
        for target in [d * 0.5, d * 0.2, d * 0.8, d * 0.5 + 5.0, d - 0.3] {
            std::thread::sleep(SEEK_BURST);
            p.seek(target);
            exact.push(until_shown(&mut p, &ctx));
            assert!((p.shown - target).abs() < 0.1, "saut à {target:.2}, affiché {:.2}", p.shown);
        }
        eprintln!("saut exact (1re image) : {exact:?}");

        let mut prev = vec![];
        for target in [d * 0.3, d * 0.6, d * 0.9, d * 0.31] {
            std::thread::sleep(SEEK_BURST);
            p.preview(target);
            prev.push(until_shown(&mut p, &ctx));
        }
        eprintln!("aperçu de glissement : {prev:?}");

        std::thread::sleep(SEEK_BURST);
        p.seek(d * 0.5);
        until_shown(&mut p, &ctx);
        let before = p.shown;
        std::thread::sleep(SEEK_BURST);
        p.step(1);
        let st = until_shown(&mut p, &ctx);
        eprintln!("image suivante : {st:?}, {:.4} → {:.4} s", before, p.shown);
        assert!(p.shown > before && p.shown - before < 0.05);

        // Touche maintenue : 10 sauts en rafale = un seul décodage lancé.
        for i in 0..10 {
            p.seek(d * 0.4 + i as f64);
            p.update(&ctx);
            std::thread::sleep(Duration::from_millis(30));
        }
        let burst = until_shown(&mut p, &ctx);
        eprintln!("rafale de 10 sauts, image finale après : {burst:?} (à {:.2} s)", p.shown);
    }
}
