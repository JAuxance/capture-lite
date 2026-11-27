//! Moteur de capture.
//!
//! Un seul processus FFmpeg capture l'écran (et l'audio) en continu et écrit
//! des segments MPEG-TS de 2 s. Le replay buffer ne garde que les derniers
//! segments ; « sauvegarder le replay » concatène les N derniers, et un
//! enregistrement concatène tous les segments depuis son démarrage.

use crate::audio::{self, AudioSource};
use crate::db::{Db, NewVideo};
use crate::{ffmpeg, games, paths, settings::*, util};
use eframe::egui;
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Stdio};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

pub const SEG_SECS: u64 = 2;

pub type Shared = Arc<Mutex<Recorder>>;

#[derive(Clone, Copy, Debug)]
pub enum Action {
    ToggleRecord,
}

pub enum AppEvent {
    VideoSaved { uuid: String, kind: String },
    ThumbReady(String),
    LibraryChanged,
    Error(String),
    Info(String),
}

pub struct RecordingSession {
    start_idx: u64,
    pub started: Instant,
    created_ms: f64,
    pub game: Option<String>,
    pub auto: bool,
}

/// Ce dont un travail en arrière-plan a besoin, sans tenir le verrou.
#[derive(Clone)]
pub struct JobCtx {
    pub ffmpeg: PathBuf,
    pub tx: Sender<AppEvent>,
    pub ctx: Option<egui::Context>,
    pub settings: Settings,
}

impl JobCtx {
    pub fn send(&self, ev: AppEvent) {
        let _ = self.tx.send(ev);
        if let Some(c) = &self.ctx {
            c.request_repaint();
        }
    }
}

pub struct Recorder {
    pub settings: Settings,
    pub ffmpeg: Option<PathBuf>,
    pub ctx: Option<egui::Context>,
    pub buffer_started: Option<Instant>,
    pub recording: Option<RecordingSession>,
    pub encoder_in_use: Option<String>,
    pub audio_labels: Vec<&'static str>,
    pub current_game: Option<String>,
    audio: Vec<AudioSource>,
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    log: Arc<Mutex<VecDeque<String>>>,
    tx: Sender<AppEvent>,
}

impl Recorder {
    pub fn new(settings: Settings, tx: Sender<AppEvent>) -> Shared {
        let ffmpeg = ffmpeg::find_ffmpeg(&settings.ffmpeg_path);
        Arc::new(Mutex::new(Self {
            settings,
            ffmpeg,
            ctx: None,
            buffer_started: None,
            recording: None,
            encoder_in_use: None,
            audio_labels: Vec::new(),
            current_game: None,
            audio: Vec::new(),
            child: None,
            stdin: None,
            log: Arc::new(Mutex::new(VecDeque::new())),
            tx,
        }))
    }

    pub fn is_running(&self) -> bool {
        self.child.is_some()
    }

    pub fn job_ctx(&self) -> Option<JobCtx> {
        Some(JobCtx {
            ffmpeg: self.ffmpeg.clone()?,
            tx: self.tx.clone(),
            ctx: self.ctx.clone(),
            settings: self.settings.clone(),
        })
    }

    fn send(&self, ev: AppEvent) {
        let _ = self.tx.send(ev);
        if let Some(c) = &self.ctx {
            c.request_repaint();
        }
    }

    fn log_tail(&self) -> String {
        let log = self.log.lock().unwrap();
        log.iter().rev().take(3).rev().cloned().collect::<Vec<_>>().join("\n")
    }

    fn clear_capture(&mut self) {
        self.child = None;
        self.stdin = None;
        self.buffer_started = None;
        self.encoder_in_use = None;
        self.audio_labels.clear();
        for a in self.audio.drain(..) {
            a.stop();
        }
    }

    /// Lie les segments dans un dossier de travail (ils peuvent alors être purgés
    /// du buffer sans risque), puis concatène en arrière-plan.
    fn start_job(
        &self,
        segs: Vec<PathBuf>,
        kind: &'static str,
        created_ms: f64,
        game: Option<String>,
    ) -> Result<JoinHandle<()>, String> {
        let job = self.job_ctx().ok_or("FFmpeg introuvable")?;
        let job_dir = paths::get().jobs.join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir_all(&job_dir).map_err(|e| e.to_string())?;
        let mut linked = Vec::with_capacity(segs.len());
        for (i, src) in segs.iter().enumerate() {
            let dst = job_dir.join(format!("{i:06}.ts"));
            if std::fs::hard_link(src, &dst).is_err() && std::fs::copy(src, &dst).is_err() {
                continue;
            }
            linked.push(dst);
        }
        if linked.is_empty() {
            let _ = std::fs::remove_dir_all(&job_dir);
            return Err("Aucun segment à sauvegarder".into());
        }
        let prefix = match (&game, kind) {
            (Some(g), "replay") => format!("{g} · Replay"),
            (Some(g), _) => g.clone(),
            (None, "replay") => "Replay".into(),
            (None, _) => "Enregistrement".into(),
        };
        let has_audio = !self.audio.is_empty();
        let end_ms = util::now_ms();
        Ok(thread::spawn(move || {
            let out_dir = job.settings.output_dir.clone();
            let _ = std::fs::create_dir_all(&out_dir);
            let out = util::unique_path(&out_dir, &prefix, "mp4");
            let res = ffmpeg::concat(&job.ffmpeg, &linked, &out, has_audio);
            let _ = std::fs::remove_dir_all(&job_dir);
            match res {
                Ok(()) => finish_video(&job, &out, kind, created_ms, game.as_deref(), None, Some(end_ms)),
                Err(e) => job.send(AppEvent::Error(format!("Échec de la sauvegarde : {e}"))),
            }
        }))
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
        }
    }
}

/// Enregistre une vidéo terminée : durée, miniature, ligne en base, puis
/// suppression automatique éventuelle.
pub fn finish_video(
    job: &JobCtx,
    out: &Path,
    kind: &str,
    created_ms: f64,
    game: Option<&str>,
    clip_of: Option<(&str, f64, f64)>,
    end_ms: Option<f64>,
) {
    let duration = ffmpeg::probe(&job.ffmpeg, out).map(|p| p.duration).unwrap_or(0.0);
    let size = std::fs::metadata(out).map(|m| m.len() as i64).unwrap_or(0);
    let uuid = uuid::Uuid::new_v4().to_string();
    let thumb = paths::get().thumbs.join(format!("{uuid}.jpg"));
    let _ = ffmpeg::thumbnail(&job.ffmpeg, out, &thumb, (duration / 2.0).min(3.0));
    let path = out.to_string_lossy().into_owned();
    let res = Db::open(&paths::get().db).and_then(|db| {
        // Heure réelle du début de la vidéo, pour y placer les événements de jeu.
        let start_ms = match clip_of {
            Some((src, start, _)) => db.start_of(src).map(|s| s + start * 1000.0),
            None => end_ms.map(|e| e - duration * 1000.0),
        };
        db.insert_video(&NewVideo { uuid: &uuid, kind, created_ms, duration, path: &path, size, game, clip_of, start_ms })?;
        Ok(db.auto_delete(&job.settings))
    });
    match res {
        Ok(deleted) => {
            job.send(AppEvent::VideoSaved { uuid, kind: kind.to_string() });
            if deleted > 0 {
                job.send(AppEvent::Info(format!("{deleted} ancienne(s) vidéo(s) supprimée(s) automatiquement")));
            }
        }
        Err(e) => job.send(AppEvent::Error(format!("Base de données : {e}"))),
    }
}

fn list_segments(dir: &Path) -> Vec<(u64, PathBuf)> {
    let mut v: Vec<(u64, PathBuf)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            let name = p.file_name()?.to_str()?;
            let idx = name.strip_prefix("seg_")?.strip_suffix(".ts")?.parse().ok()?;
            Some((idx, p))
        })
        .collect();
    v.sort_by_key(|s| s.0);
    v
}

fn segments_since(start: u64) -> Vec<PathBuf> {
    list_segments(&paths::get().segments).into_iter().filter(|(i, _)| *i >= start).map(|(_, p)| p).collect()
}

fn build_args(s: &Settings, enc: &str, seg_dir: &Path, audio: &[AudioSource]) -> Vec<String> {
    let (h, fps, kbps) = s.preset.params(s);
    let pix = ffmpeg::pix_fmt(enc);
    let mut a: Vec<String> = ["-hide_banner", "-loglevel", "warning", "-y"].map(String::from).to_vec();
    let vf = match s.capture {
        CaptureMethod::Dda => {
            a.extend(["-f".into(), "lavfi".into(), "-i".into()]);
            a.push(format!("ddagrab=output_idx={}:framerate={fps}:draw_mouse=1", s.monitor));
            format!("hwdownload,format=bgra,scale=-2:{h}:flags=bicubic,format={pix}")
        }
        CaptureMethod::Gdi => {
            a.extend(["-f", "gdigrab", "-framerate"].map(String::from));
            a.push(fps.to_string());
            a.extend(["-draw_mouse", "1", "-i", "desktop"].map(String::from));
            format!("scale=-2:{h}:flags=bicubic,format={pix}")
        }
    };
    for src in audio {
        a.extend(src.ffmpeg_input_args());
    }
    if !audio.is_empty() {
        a.extend(["-filter_complex".to_string(), audio::mix_filter(audio)]);
    }
    a.extend(["-map", "0:v"].map(String::from));
    if !audio.is_empty() {
        a.extend(["-map", "[aout]"].map(String::from));
    }
    a.extend(["-vf".to_string(), vf, "-c:v".to_string(), enc.to_string()]);
    a.extend(ffmpeg::encoder_opts(enc).into_iter().map(String::from));
    a.extend([
        "-b:v".into(),
        format!("{kbps}k"),
        "-maxrate".into(),
        format!("{kbps}k"),
        "-bufsize".into(),
        format!("{}k", kbps * 2),
        "-g".into(),
        fps.to_string(), // une image clé par seconde
    ]);
    if !audio.is_empty() {
        a.extend(["-c:a", "aac", "-b:a", "192k"].map(String::from));
    }
    // Timestamps continus d'un segment à l'autre : ils sont assemblés bout à bout
    // (voir `ffmpeg::concat`). Le drapeau évite une fausse alerte de corruption
    // à chaque jonction, car chaque segment redémarre ses compteurs MPEG-TS.
    a.extend(
        [
            "-f",
            "segment",
            "-segment_time",
            "2",
            "-segment_format",
            "mpegts",
            "-segment_format_options",
            "mpegts_flags=+initial_discontinuity",
        ]
        .map(String::from),
    );
    a.push(seg_dir.join("seg_%06d.ts").to_string_lossy().into_owned());
    a
}

pub fn start_buffer(sh: &Shared) -> Result<(), String> {
    let (settings, ff) = {
        let r = sh.lock().unwrap();
        if r.child.is_some() {
            return Ok(());
        }
        (r.settings.clone(), r.ffmpeg.clone())
    };
    let ff = ff.ok_or("FFmpeg introuvable. Indique son chemin dans Réglages › Avancé.")?;
    // Détection potentiellement lente : hors verrou.
    let enc = ffmpeg::resolve_encoder(&ff, &settings.encoder);

    // Sources audio (créent les tubes que FFmpeg va ouvrir).
    let mut sources = Vec::new();
    let mut labels = Vec::new();
    let mut warnings = Vec::new();
    if settings.system_audio {
        match AudioSource::start(true, &settings.system_device, settings.system_volume) {
            Ok(s) => {
                sources.push(s);
                labels.push("Son du système");
            }
            Err(e) => warnings.push(format!("Son du système indisponible : {e}")),
        }
    }
    if settings.mic {
        match AudioSource::start(false, &settings.mic_device, settings.mic_volume) {
            Ok(mut s) => {
                s.filter = audio::denoise_filter(settings.mic_denoise);
                sources.push(s);
                labels.push("Micro");
            }
            Err(e) => warnings.push(format!("Micro indisponible : {e}")),
        }
    }

    let mut r = sh.lock().unwrap();
    for w in warnings {
        r.send(AppEvent::Error(w));
    }
    if r.child.is_some() {
        return Ok(());
    }
    let seg_dir = paths::get().segments.clone();
    for (_, p) in list_segments(&seg_dir) {
        let _ = std::fs::remove_file(p);
    }
    let mut cmd = ffmpeg::command(&ff);
    cmd.args(build_args(&settings, &enc, &seg_dir, &sources))
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| format!("Impossible de lancer FFmpeg : {e}"))?;
    ffmpeg::bind_to_app_lifetime(&child);
    r.log.lock().unwrap().clear();
    if let Some(stderr) = child.stderr.take() {
        let log = r.log.clone();
        thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                let mut l = log.lock().unwrap();
                l.push_back(line);
                if l.len() > 50 {
                    l.pop_front();
                }
            }
        });
    }
    r.stdin = child.stdin.take();
    r.child = Some(child);
    r.buffer_started = Some(Instant::now());
    r.encoder_in_use = Some(enc);
    r.audio = sources;
    r.audio_labels = labels;
    Ok(())
}

/// Arrête la capture. Un enregistrement en cours est finalisé (le handle
/// retourné permet d'attendre sa fin, utile à la fermeture).
pub fn stop_buffer(sh: &Shared) -> Option<JoinHandle<()>> {
    let (child, stdin, session) = {
        let mut r = sh.lock().unwrap();
        (r.child.take(), r.stdin.take(), r.recording.take())
    };
    if let Some(mut child) = child {
        if let Some(mut s) = stdin {
            let _ = s.write_all(b"q");
            let _ = s.flush();
        }
        let t = Instant::now();
        loop {
            match child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) if t.elapsed() < Duration::from_secs(5) => thread::sleep(Duration::from_millis(100)),
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break;
                }
            }
        }
    }
    let mut r = sh.lock().unwrap();
    // Le job doit connaître la présence d'audio avant qu'on libère les sources.
    let handle = session.and_then(|sess| match r.start_job(segments_since(sess.start_idx), "recording", sess.created_ms, sess.game) {
        Ok(h) => Some(h),
        Err(e) => {
            r.send(AppEvent::Error(e));
            None
        }
    });
    r.clear_capture();
    handle
}

fn begin_recording(sh: &Shared, game: Option<String>, auto: bool) -> Result<(), String> {
    start_buffer(sh)?;
    let mut r = sh.lock().unwrap();
    if r.recording.is_some() {
        return Ok(());
    }
    let idx = list_segments(&paths::get().segments).last().map(|s| s.0).unwrap_or(0);
    let msg = match &game {
        Some(g) if auto => format!("{g} détecté · enregistrement automatique"),
        _ => "Enregistrement démarré".into(),
    };
    r.recording = Some(RecordingSession { start_idx: idx, started: Instant::now(), created_ms: util::now_ms(), game, auto });
    r.send(AppEvent::Info(msg));
    Ok(())
}

/// Termine l'enregistrement et coupe la capture (pas de buffer permanent).
fn end_recording(sh: &Shared) -> Result<(), String> {
    {
        let r = sh.lock().unwrap();
        if r.recording.is_none() {
            return Ok(());
        }
        r.send(AppEvent::Info("Enregistrement terminé, finalisation…".into()));
    }
    stop_buffer(sh);
    Ok(())
}

pub fn dispatch(sh: &Shared, a: Action) {
    let res = match a {
        Action::ToggleRecord => {
            let (active, game) = {
                let r = sh.lock().unwrap();
                (r.recording.is_some(), r.current_game.clone())
            };
            if active { end_recording(sh) } else { begin_recording(sh, game, false) }
        }
    };
    if let Err(e) = res {
        sh.lock().unwrap().send(AppEvent::Error(e));
    }
}

pub fn dispatch_async(sh: &Shared, a: Action) {
    let sh = sh.clone();
    thread::spawn(move || dispatch(&sh, a));
}

pub fn restart_async(sh: &Shared) {
    let sh = sh.clone();
    thread::spawn(move || {
        stop_buffer(&sh);
        if let Err(e) = start_buffer(&sh) {
            sh.lock().unwrap().send(AppEvent::Error(e));
        }
    });
}

/// Détection des jeux : démarre/arrête l'enregistrement automatique.
pub fn game_tick(sh: &Shared) {
    let settings = sh.lock().unwrap().settings.clone();
    let detected = games::detect(&settings).map(String::from);
    let (current, auto_rec) = {
        let r = sh.lock().unwrap();
        (r.current_game.clone(), r.recording.as_ref().map(|s| s.auto).unwrap_or(false))
    };
    if detected == current {
        return;
    }
    sh.lock().unwrap().current_game = detected.clone();
    match detected {
        Some(game) => {
            if let Err(e) = begin_recording(sh, Some(game), true) {
                sh.lock().unwrap().send(AppEvent::Error(e));
            }
        }
        None if auto_rec => {
            let _ = end_recording(sh);
        }
        None => {}
    }
}

/// Appelé chaque seconde : détecte un FFmpeg mort et purge les vieux segments.
pub fn housekeeping(sh: &Shared) {
    let mut guard = sh.lock().unwrap();
    let r = &mut *guard;
    let Some(child) = r.child.as_mut() else { return };
    if let Ok(Some(status)) = child.try_wait() {
        let early = r.buffer_started.map(|t| t.elapsed() < Duration::from_secs(6)).unwrap_or(false);
        let tail = r.log_tail();
        let hint = if early && r.settings.capture == CaptureMethod::Dda {
            "\nAstuce : essaie la méthode de capture « GDI » dans les réglages."
        } else {
            ""
        };
        r.send(AppEvent::Error(format!("La capture s'est arrêtée ({status}).\n{tail}{hint}")));
        if let Some(sess) = r.recording.take() {
            let _ = r.start_job(segments_since(sess.start_idx), "recording", sess.created_ms, sess.game);
        }
        r.clear_capture();
        return;
    }
    let segs = list_segments(&paths::get().segments);
    if let Some(&(newest, _)) = segs.last() {
        let keep = (r.settings.replay_secs as u64).div_ceil(SEG_SECS) + 3;
        let mut min_keep = newest.saturating_sub(keep);
        if let Some(sess) = &r.recording {
            min_keep = min_keep.min(sess.start_idx);
        }
        for (i, p) in segs {
            if i < min_keep {
                let _ = std::fs::remove_file(p);
            }
        }
    }
}

/// Suppression automatique périodique (hors sauvegardes).
pub fn periodic_cleanup(sh: &Shared) {
    let Some(job) = sh.lock().unwrap().job_ctx() else { return };
    if let Ok(db) = Db::open(&paths::get().db) {
        let n = db.auto_delete(&job.settings);
        if n > 0 {
            job.send(AppEvent::LibraryChanged);
            job.send(AppEvent::Info(format!("{n} ancienne(s) vidéo(s) supprimée(s) automatiquement")));
        }
    }
}

/// Fermeture propre : finalise un éventuel enregistrement avant de quitter.
pub fn shutdown(sh: &Shared) {
    if let Some(h) = stop_buffer(sh) {
        let _ = h.join();
    }
}
