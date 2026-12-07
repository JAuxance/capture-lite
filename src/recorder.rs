//! Moteur de capture.
//!
//! Un seul processus FFmpeg capture l'écran (et l'audio) en continu et écrit
//! des segments MPEG-TS de 2 s. Le replay buffer ne garde que les derniers
//! segments ; « sauvegarder le replay » concatène les N derniers, et un
//! enregistrement concatène tous les segments depuis son démarrage.

use crate::audio::{self, AudioSource};
use crate::db::{Db, NewVideo};
use crate::{ffmpeg, games, paths, settings::*, util, window};
use eframe::egui;
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Stdio};
use std::sync::mpsc::Sender;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

pub const SEG_SECS: u64 = 2;

/// Sans nouveau segment pendant ce délai, l'image est figée : un segment ne se
/// coupe que sur une image clé (une par seconde), donc si la vidéo s'arrête
/// sans message reconnu, seul le son continue et le segment grossit sans fin.
/// Filet de sécurité : la perte d'accès à l'écran est d'habitude repérée tout
/// de suite dans le journal de FFmpeg (voir `VIDEO_LOST_MARKERS`).
const STALL_AFTER: Duration = Duration::from_secs(8);
/// Messages de FFmpeg qui signalent que la vidéo s'est arrêtée. `887a0026`
/// est DXGI_ERROR_ACCESS_LOST : Windows retire l'accès à l'écran quand un jeu
/// en plein écran exclusif change de mode (alt-tab, écran de chargement, UAC…).
/// `ddagrab` ne sait pas reprendre seul : il faut relancer FFmpeg.
const VIDEO_LOST_MARKERS: [&str; 2] = ["AcquireNextFrame failed", "Error during demuxing"];
/// Relances rapprochées au-delà desquelles on prévient l'utilisateur.
const RESTART_STORM: usize = 6;

pub type Shared = Arc<Mutex<Recorder>>;

#[derive(Clone, Copy, Debug)]
pub enum Action {
    ToggleRecord,
    /// Clip instantané : sauvegarde les dernières secondes d'un enregistrement en cours.
    SaveReplay,
}

#[derive(Debug)]
pub enum AppEvent {
    /// `open` : ouvrir la vidéo dans le lecteur (fin d'une partie).
    VideoSaved { uuid: String, kind: String, open: bool },
    ThumbReady(String),
    LibraryChanged,
    Error(String),
    Info(String),
    /// Une partie commence et la fenêtre va être cachée : arrêter la lecture.
    GameStarted,
    /// Mode Coach : changement d'état (demande, session, bibliothèque distante).
    Coach(crate::remote::CoachEvent),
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

/// Les messages d'état (« détecté », « finalisation… ») n'ont de sens que sur
/// le moment : fenêtre cachée ou réduite (en partie), ils ne sont pas gardés,
/// sinon ils s'affichent tous d'un coup au retour.
fn worth_sending(ev: &AppEvent) -> bool {
    !matches!(ev, AppEvent::Info(_)) || window::on_screen()
}

impl JobCtx {
    pub fn send(&self, ev: AppEvent) {
        if !worth_sending(&ev) {
            return;
        }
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
    /// Dernier segment vu et moment où il est apparu (détection d'image figée).
    seg_progress: Option<(Option<u64>, Instant)>,
    /// Relances récentes après une image figée.
    stall_restarts: VecDeque<Instant>,
    /// Levé par le lecteur du journal de FFmpeg quand la vidéo s'arrête.
    video_lost: Arc<AtomicBool>,
    /// Dernier avertissement « relances en boucle » (une fois par 5 min).
    storm_warned: Option<Instant>,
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
            seg_progress: None,
            stall_restarts: VecDeque::new(),
            video_lost: Arc::new(AtomicBool::new(false)),
            storm_warned: None,
        }))
    }

    pub fn is_running(&self) -> bool {
        self.child.is_some()
    }

    /// Canal des événements de l'app (pour les modules en arrière-plan).
    pub fn events_tx(&self) -> Sender<AppEvent> {
        self.tx.clone()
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
        if !worth_sending(&ev) {
            return;
        }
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
        self.seg_progress = None;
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
        reveal: bool,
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
            // Fin de partie : la fenêtre cachée pendant le jeu revient réduite dans
            // la barre des tâches, sans ouvrir la vidéo ni passer au premier plan.
            let reveal = reveal && window::take_hidden_for_game() && !window::quitting();
            match res {
                Ok(()) => finish_video(&job, &out, kind, created_ms, game.as_deref(), None, Some(end_ms), false),
                Err(e) => job.send(AppEvent::Error(format!("Échec de la sauvegarde : {e}"))),
            }
            if reveal {
                window::show_in_taskbar();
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
    open: bool,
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
            job.send(AppEvent::VideoSaved { uuid, kind: kind.to_string(), open });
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

/// Réglages vidéo réellement appliqués.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VideoParams {
    pub height: u32,
    pub fps: u32,
    pub kbps: u32,
    /// Chemin 100 % GPU (résolution native), voir `ffmpeg::gpu_direct`.
    pub gpu: bool,
}

/// Débit HEVC à qualité comparable au H.264 du préréglage.
pub const HEVC_RATIO: f64 = 0.65;

/// En capture GPU la vidéo garde la hauteur de l'écran : le débit du preset
/// est augmenté pour une qualité comparable (∝ hauteur^1,25, plafonné).
/// En HEVC (réglage `codec`), le débit est réduit de `HEVC_RATIO`.
pub fn video_params(s: &Settings, enc: &str, screen: Option<(u32, u32)>) -> VideoParams {
    let enc = &ffmpeg::with_codec(enc, &s.codec);
    let (h, fps, kbps) = s.preset.params(s);
    let kbps = if ffmpeg::is_hevc(enc) { ((kbps as f64 * HEVC_RATIO / 100.0).round() * 100.0) as u32 } else { kbps };
    match screen {
        Some((_, native)) if ffmpeg::gpu_direct(s.capture == CaptureMethod::Dda, enc) => {
            let ratio = (native as f64 / h as f64).max(1.0).powf(1.25);
            let kbps = ((kbps as f64 * ratio / 100.0).round() * 100.0).min(60_000.0) as u32;
            VideoParams { height: native, fps, kbps: kbps.max(1000), gpu: true }
        }
        _ => VideoParams { height: h, fps, kbps, gpu: false },
    }
}

fn build_args(s: &Settings, enc: &str, v: VideoParams, seg_dir: &Path, audio: &[AudioSource], first_seg: u64) -> Vec<String> {
    let VideoParams { height: h, fps, kbps, gpu } = v;
    let pix = ffmpeg::pix_fmt(enc);
    let mut a: Vec<String> = ["-hide_banner", "-loglevel", "warning", "-y"].map(String::from).to_vec();
    let vf = match s.capture {
        CaptureMethod::Dda => {
            a.extend(["-f".into(), "lavfi".into(), "-i".into()]);
            a.push(format!("ddagrab=output_idx={}:framerate={fps}:draw_mouse=1", s.monitor));
            if gpu {
                // NVENC convertit lui-même le RGB en YUV (plage limitée) : sans ces
                // étiquettes, le fichier se dit « plage complète » et l'image sort
                // délavée dans les lecteurs.
                "setparams=range=tv:colorspace=bt709:color_primaries=bt709:color_trc=iec61966-2-1".into()
            } else {
                format!("hwdownload,format=bgra,scale=-2:{h}:flags=bicubic,format={pix}")
            }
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
    // Après une relance, la numérotation continue : les segments d'avant restent
    // utilisables et l'enregistrement en cours ne voit pas de coupure. Les
    // timestamps repartent de zéro, ce que `ffmpeg::concat` recolle (le démuxeur
    // MPEG-TS corrige lui-même les discontinuités).
    a.extend(["-segment_start_number".to_string(), first_seg.to_string()]);
    a.push(seg_dir.join("seg_%06d.ts").to_string_lossy().into_owned());
    a
}

/// Journal FFmpeg sur disque, remis à zéro quand il dépasse 1 Mo.
fn open_capture_log(enc: &str, s: &Settings, v: VideoParams) -> Option<std::fs::File> {
    let path = &paths::get().capture_log;
    let big = std::fs::metadata(path).map(|m| m.len() > 1_000_000).unwrap_or(false);
    let mut opts = std::fs::OpenOptions::new();
    opts.create(true);
    if big { opts.write(true).truncate(true) } else { opts.append(true) };
    let mut f = opts.open(path).ok()?;
    let VideoParams { height: h, fps, kbps, gpu } = v;
    let _ = writeln!(
        f,
        "--- {} capture {:?}{} {h}p {fps} i/s {kbps} kbps, encodeur {enc}",
        chrono::Local::now().format("%Y-%m-%d %H:%M:%S"),
        s.capture,
        if gpu { " GPU" } else { "" }
    );
    Some(f)
}

fn log_line(sh: &Shared, msg: &str) {
    let log = sh.lock().unwrap().log.clone();
    log.lock().unwrap().push_back(msg.to_string());
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&paths::get().capture_log) {
        let _ = writeln!(f, "{} [{}] {msg}", chrono::Local::now().format("%H:%M:%S"), crate::util::APP_NAME);
    }
}

pub fn start_buffer(sh: &Shared) -> Result<(), String> {
    start_capture(sh, false)
}

/// `resume` : relance après une perte de l'image. Les segments existants sont
/// gardés et la numérotation continue, pour qu'un enregistrement ou un replay
/// en cours couvre la relance sans être coupé.
fn start_capture(sh: &Shared, resume: bool) -> Result<(), String> {
    let (settings, ff) = {
        let r = sh.lock().unwrap();
        if r.child.is_some() {
            return Ok(());
        }
        (r.settings.clone(), r.ffmpeg.clone())
    };
    let ff = ff.ok_or("FFmpeg introuvable. Indique son chemin dans Réglages › Avancé.")?;
    // Détection potentiellement lente : hors verrou.
    let (enc, fell_back) = ffmpeg::resolve_encoder_for(&ff, &settings.encoder, &settings.codec);
    if fell_back && !resume {
        log_line(sh, &format!("aucun encodeur HEVC utilisable pour « {} » : enregistrement en H.264 ({enc})", settings.encoder));
    }
    let screen = if ffmpeg::gpu_direct(settings.capture == CaptureMethod::Dda, &enc) {
        ffmpeg::screen_size(&ff, settings.monitor)
    } else {
        None
    };
    let video = video_params(&settings, &enc, screen);

    // Sources audio (créent les tubes que FFmpeg va ouvrir).
    let mut sources = Vec::new();
    let mut labels = Vec::new();
    let mut warnings = Vec::new();
    if settings.system_audio {
        let per_app = if settings.muted_apps.is_empty() {
            None
        } else {
            match AudioSource::start_apps(&settings.muted_apps, settings.system_volume) {
                Ok(s) => Some(s),
                Err(e) => {
                    warnings.push(format!("Impossible de couper le son de certaines applis (Windows 10 2004 ou plus récent requis) : {e}"));
                    None
                }
            }
        };
        let system = match per_app {
            Some(s) => Ok(s),
            None => AudioSource::start(true, &settings.system_device, settings.system_volume),
        };
        match system {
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
    let existing = list_segments(&seg_dir);
    let first_seg = match existing.last() {
        Some(&(last, _)) if resume => last + 1,
        _ => {
            for (_, p) in existing {
                let _ = std::fs::remove_file(p);
            }
            0
        }
    };
    let mut cmd = ffmpeg::command(&ff);
    cmd.args(build_args(&settings, &enc, video, &seg_dir, &sources, first_seg))
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| format!("Impossible de lancer FFmpeg : {e}"))?;
    ffmpeg::bind_to_app_lifetime(&child);
    r.log.lock().unwrap().clear();
    // Drapeau propre à ce processus : le lecteur d'un FFmpeg arrêté ne doit pas
    // déclencher la relance du suivant.
    let lost = Arc::new(AtomicBool::new(false));
    r.video_lost = lost.clone();
    if let Some(stderr) = child.stderr.take() {
        let log = r.log.clone();
        let mut file = open_capture_log(&enc, &settings, video);
        thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                if let Some(f) = file.as_mut() {
                    let _ = writeln!(f, "{} {line}", chrono::Local::now().format("%H:%M:%S"));
                }
                if VIDEO_LOST_MARKERS.iter().any(|m| line.contains(m)) {
                    lost.store(true, Ordering::Relaxed);
                }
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

/// Demande à FFmpeg de finir proprement (« q »), puis le tue au bout de 5 s.
fn quit_ffmpeg(child: Option<Child>, stdin: Option<ChildStdin>) {
    let Some(mut child) = child else { return };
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

/// Arrête la capture. Un enregistrement en cours est finalisé (le handle
/// retourné permet d'attendre sa fin, utile à la fermeture).
pub fn stop_buffer(sh: &Shared) -> Option<JoinHandle<()>> {
    let (child, stdin, session) = {
        let mut r = sh.lock().unwrap();
        (r.child.take(), r.stdin.take(), r.recording.take())
    };
    quit_ffmpeg(child, stdin);
    let mut r = sh.lock().unwrap();
    // Le job doit connaître la présence d'audio avant qu'on libère les sources.
    // Réaffichage seulement si la partie est finie (pas sur un F9 en plein jeu).
    let game_over = r.current_game.is_none();
    let handle = session.and_then(|sess| match r.start_job(segments_since(sess.start_idx), "recording", sess.created_ms, sess.game, sess.auto && game_over) {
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
        Action::SaveReplay => save_instant_clip(sh),
    };
    if let Err(e) = res {
        sh.lock().unwrap().send(AppEvent::Error(e));
    }
}

/// Nombre de segments pour couvrir `secs` secondes : le dernier, en cours
/// d'écriture, n'est que partiel, d'où un segment de plus.
pub fn clip_segment_count(secs: u32) -> usize {
    (secs.max(1) as u64).div_ceil(SEG_SECS) as usize + 1
}

/// Clip instantané : les `replay_secs` dernières secondes de l'enregistrement en
/// cours deviennent un « replay » (même rubrique que les anciens replays, et ce
/// n'est pas un extrait d'une vidéo existante : l'enregistrement n'est pas fini).
/// L'enregistrement continue.
fn save_instant_clip(sh: &Shared) -> Result<(), String> {
    let r = sh.lock().unwrap();
    if !r.settings.instant_clip {
        return Ok(());
    }
    let Some(sess) = &r.recording else {
        r.send(AppEvent::Info("Rien à sauvegarder : aucun enregistrement en cours".into()));
        return Ok(());
    };
    let secs = r.settings.replay_secs.clamp(5, 600);
    let all = segments_since(sess.start_idx);
    let segs = all[all.len().saturating_sub(clip_segment_count(secs))..].to_vec();
    let game = sess.game.clone();
    // Le segment en cours d'écriture est lié tel quel : la fin du clip est au plus près de l'appui.
    r.start_job(segs, "replay", util::now_ms(), game, false)?;
    r.send(AppEvent::Info(format!("Clip des {secs} dernières secondes en cours d'enregistrement")));
    Ok(())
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
    // En partie, le coach ne lit plus de vidéo : upload et disque restent au jeu.
    crate::remote::host::set_in_game(detected.is_some());
    match detected {
        Some(game) => {
            if settings.hide_during_games && window::is_visible() {
                sh.lock().unwrap().send(AppEvent::GameStarted);
                thread::sleep(Duration::from_millis(300)); // le temps de couper le lecteur
            }
            if settings.hide_during_games {
                window::hide_for_game();
            }
            if let Err(e) = begin_recording(sh, Some(game), true) {
                sh.lock().unwrap().send(AppEvent::Error(e));
            }
        }
        None if auto_rec => {
            let _ = end_recording(sh);
        }
        // Enregistrement arrêté pendant la partie : on réaffiche quand même.
        None => {
            if window::take_hidden_for_game() {
                window::show_in_taskbar();
            }
        }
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
            let _ = r.start_job(segments_since(sess.start_idx), "recording", sess.created_ms, sess.game, false);
        }
        r.clear_capture();
        return;
    }
    let segs = list_segments(&paths::get().segments);
    let newest = segs.last().map(|s| s.0);
    let stalled = match r.seg_progress {
        Some((seen, since)) if seen == newest => since.elapsed() > STALL_AFTER,
        _ => {
            r.seg_progress = Some((newest, Instant::now()));
            false
        }
    };
    // `swap` : une seule relance par perte signalée.
    let lost = r.video_lost.swap(false, Ordering::Relaxed);
    if lost || stalled {
        r.seg_progress = Some((newest, Instant::now())); // une seule relance à la fois
        drop(guard);
        let sh = sh.clone();
        let why = if lost { "accès à l'écran perdu" } else { "image figée" };
        thread::spawn(move || recover_capture(&sh, why));
        return;
    }
    if let Some(newest) = newest {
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

/// La vidéo s'est arrêtée alors que FFmpeg tourne (accès à l'écran perdu,
/// typiquement un alt-tab hors d'un jeu en plein écran) : on relance FFmpeg en
/// continuant la numérotation des segments. L'enregistrement en cours n'est ni
/// finalisé ni coupé : il couvre les deux processus, avec un trou d'une seconde
/// environ pendant la relance.
fn recover_capture(sh: &Shared, why: &str) {
    let (child, stdin, had_recording, storm) = {
        let mut r = sh.lock().unwrap();
        let now = Instant::now();
        r.stall_restarts.retain(|t| now.duration_since(*t) < Duration::from_secs(60));
        r.stall_restarts.push_back(now);
        let storm = r.stall_restarts.len() >= RESTART_STORM
            && r.storm_warned.is_none_or(|t| t.elapsed() > Duration::from_secs(300));
        if storm {
            r.storm_warned = Some(now);
        }
        (r.child.take(), r.stdin.take(), r.recording.is_some(), storm)
    };
    if child.is_none() {
        return; // capture arrêtée entre-temps
    }
    log_line(sh, &format!("{why} : capture relancée"));
    quit_ffmpeg(child, stdin);
    // Laisse le changement de mode d'affichage se terminer (alt-tab).
    thread::sleep(Duration::from_millis(500));
    {
        let mut r = sh.lock().unwrap();
        if r.child.is_some() {
            return; // relancée ailleurs entre-temps
        }
        let ended = had_recording && r.recording.is_none();
        r.clear_capture();
        if ended {
            return; // l'enregistrement a été arrêté pendant la relance
        }
    }
    let res = start_capture(sh, true);
    let r = sh.lock().unwrap();
    match res {
        Err(e) => r.send(AppEvent::Error(e)),
        Ok(()) if storm => r.send(AppEvent::Error(
            "La capture perd l'accès à l'écran en boucle. Passe le jeu en « plein écran fenêtré » (borderless) si possible."
                .into(),
        )),
        Ok(()) => {}
    }
}

/// Suppression automatique périodique (hors sauvegardes).
pub fn periodic_cleanup(sh: &Shared) {
    // 1.6.0 capture : allègement des vieilles parties (thread à part, une à la fois).
    crate::slim::spawn(sh);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instant_clip_segments() {
        assert_eq!(clip_segment_count(30), 16);
        assert_eq!(clip_segment_count(31), 17);
        assert_eq!(clip_segment_count(0), 2);
    }

    #[test]
    fn hevc_bitrate() {
        let s = Settings { codec: "hevc".into(), ..Default::default() };
        let v = video_params(&s, "hevc_amf", None);
        assert_eq!(v.kbps, 5200); // Standard : 8000 × 0,65
        let h = video_params(&Settings::default(), "h264_amf", None);
        assert_eq!(h.kbps, 8000);
    }
}
