//! Capture engine.
//!
//! A single FFmpeg process captures the screen (and the audio) continuously
//! and writes 2 s MPEG-TS segments. The replay buffer only keeps the latest
//! segments; "save the replay" concatenates the last N, and a recording
//! concatenates every segment since it started.
//!
//! How it fits in: the UI (`app.rs`), the global hotkeys and the game
//! detector all drive the engine through the shared `Recorder` (`Shared`) and
//! the free functions below (`dispatch`, `game_tick`, `housekeeping`…). The
//! engine answers with `AppEvent`s on a channel the UI drains every frame.
//! Finished videos are registered in the library through `finish_video`.

use crate::audio::{self, AudioSource};
use crate::db::{Db, NewVideo};
use crate::i18n::{tr, trf};
use crate::{ffmpeg, games, highlight, paths, settings::*, util, window};
use eframe::egui;
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Stdio};
use std::sync::mpsc::Sender;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// Length of one MPEG-TS segment, in seconds. Must match `-segment_time` in
/// `build_args`.
pub const SEG_SECS: u64 = 2;

/// With no new segment for this long, the picture is frozen: a segment is
/// only cut on a keyframe (one per second), so if the video stops without a
/// recognised message, only the sound goes on and the segment grows forever.
/// Safety net: losing access to the screen is usually spotted right away in
/// FFmpeg's log (see `VIDEO_LOST_MARKERS`).
/// Videos being written right now (concat running or about to). The app must
/// not exit or update while this is not zero: the file would be lost.
static FINALISING: AtomicUsize = AtomicUsize::new(0);
/// A stop is in progress: a second click on the button must not start anything.
static STOPPING: AtomicBool = AtomicBool::new(false);
/// Serialises starting and stopping the capture: a start slipping in the
/// middle of a stop would wipe the segments being saved.
static TRANSITION: Mutex<()> = Mutex::new(());

/// Counts one video being finalised for as long as it lives.
struct Finalising;

impl Finalising {
    fn new() -> Self {
        FINALISING.fetch_add(1, Ordering::SeqCst);
        Finalising
    }
}

impl Drop for Finalising {
    fn drop(&mut self) {
        FINALISING.fetch_sub(1, Ordering::SeqCst);
    }
}

/// A video is still being written to disk.
pub fn finalising() -> bool {
    FINALISING.load(Ordering::SeqCst) > 0
}

const STALL_AFTER: Duration = Duration::from_secs(8);
/// FFmpeg messages that mean the video has stopped (FFmpeg output, matched
/// as is: do not translate). `887a0026` is DXGI_ERROR_ACCESS_LOST: Windows
/// withdraws access to the screen when an exclusive-fullscreen game changes
/// mode (alt-tab, loading screen, UAC…). `ddagrab` cannot resume by itself:
/// FFmpeg has to be restarted.
const VIDEO_LOST_MARKERS: [&str; 2] = ["AcquireNextFrame failed", "Error during demuxing"];
/// Number of restarts within a minute beyond which the user is warned.
const RESTART_STORM: usize = 6;
/// How often `housekeeping` lists the whole segments folder to purge it.
/// Purging later only keeps a few more segments around than needed.
const FULL_SCAN_EVERY: Duration = Duration::from_secs(10);

/// The recorder as shared between the UI thread, the hotkey thread and the
/// background workers.
pub type Shared = Arc<Mutex<Recorder>>;

/// A user command, from a button or a global hotkey.
#[derive(Clone, Copy, Debug)]
pub enum Action {
    /// Start a manual recording, or stop the one in progress.
    ToggleRecord,
    /// Instant clip: saves the last seconds of a recording in progress.
    SaveReplay,
    /// Shows or hides the Mini Lookout window.
    ToggleMini,
}

/// What the engine (and other background modules) report to the UI.
#[derive(Debug)]
pub enum AppEvent {
    /// A video was added to the library. `kind` is the database value
    /// ("recording", "replay", "clip"). `open`: open the video in the player
    /// (end of a game).
    VideoSaved { uuid: String, kind: String, open: bool },
    /// The thumbnail of this video (uuid) is ready.
    ThumbReady(String),
    /// The library changed on disk or in the database: reload it.
    LibraryChanged,
    /// Error to show to the user.
    Error(String),
    /// Status message to show to the user (dropped while the window is hidden).
    Info(String),
    /// A game is starting and the window is about to be hidden: stop playback.
    GameStarted,
    /// Coach mode: state change (request, session, remote library).
    Coach(crate::remote::CoachEvent),
}

/// A recording in progress: nothing more than a range of segments.
pub struct RecordingSession {
    /// Index of the first segment that belongs to the recording.
    start_idx: u64,
    /// When the recording started (for the elapsed-time display).
    pub started: Instant,
    /// Wall-clock start, in ms since the Unix epoch (stored in the library).
    created_ms: f64,
    /// Game being played, if one was detected.
    pub game: Option<String>,
    /// Started by game detection (and therefore stopped by it too).
    pub auto: bool,
}

/// What a background job needs, without holding the lock.
#[derive(Clone)]
pub struct JobCtx {
    /// Path of the FFmpeg binary.
    pub ffmpeg: PathBuf,
    /// Channel to the UI.
    pub tx: Sender<AppEvent>,
    /// egui context, to wake the UI when an event is sent.
    pub ctx: Option<egui::Context>,
    /// Snapshot of the settings at the time the job was created.
    pub settings: Settings,
}

/// Status messages ("detected", "finalising…") only make sense in the
/// moment: with the window hidden or minimised (in game), they are not kept,
/// otherwise they would all pop up at once on return.
fn worth_sending(ev: &AppEvent) -> bool {
    !matches!(ev, AppEvent::Info(_)) || window::on_screen()
}

impl JobCtx {
    /// Sends an event to the UI and wakes it up.
    pub fn send(&self, ev: AppEvent) {
        if !worth_sending(&ev) {
            return;
        }
        let _ = self.tx.send(ev);
        // egui only repaints on input: without this the event would wait for
        // the next mouse move.
        if let Some(c) = &self.ctx {
            c.request_repaint();
        }
    }
}

/// State of the capture engine. Always used behind `Shared`.
pub struct Recorder {
    /// Current settings (the UI replaces them when they change).
    pub settings: Settings,
    /// FFmpeg binary, None if it could not be found.
    pub ffmpeg: Option<PathBuf>,
    /// egui context, set once the UI exists.
    pub ctx: Option<egui::Context>,
    /// When the running capture started; None when stopped.
    pub buffer_started: Option<Instant>,
    /// Recording in progress, if any.
    pub recording: Option<RecordingSession>,
    /// Encoder of the running capture (for display).
    pub encoder_in_use: Option<String>,
    /// Names of the audio sources actually captured (for display).
    pub audio_labels: Vec<&'static str>,
    /// Game currently detected, if any.
    pub current_game: Option<String>,
    /// Running audio captures, in FFmpeg input order (inputs 1..=n).
    audio: Vec<AudioSource>,
    /// The capture FFmpeg process.
    child: Option<Child>,
    /// Its stdin, used to ask it to quit cleanly.
    stdin: Option<ChildStdin>,
    /// Last lines of FFmpeg's stderr (shown when the capture dies).
    log: Arc<Mutex<VecDeque<String>>>,
    /// Channel to the UI.
    tx: Sender<AppEvent>,
    /// Last segment seen and when it appeared (frozen-picture detection).
    seg_progress: Option<(Option<u64>, Instant)>,
    /// Recent restarts after a frozen picture.
    stall_restarts: VecDeque<Instant>,
    /// Raised by the FFmpeg log reader when the video stops.
    video_lost: Arc<AtomicBool>,
    /// Last "restarting in a loop" warning (once per 5 min).
    storm_warned: Option<Instant>,
    /// Last full listing of the segments folder (see `housekeeping`).
    last_scan: Option<Instant>,
}

impl Recorder {
    /// Creates the engine, stopped. FFmpeg is located right away.
    pub fn new(settings: Settings, tx: Sender<AppEvent>) -> Shared {
        // Existence check only: running FFmpeg to validate it would delay the
        // first frame. `main` confirms it in the background (`verify_ffmpeg`).
        let ffmpeg = ffmpeg::locate_ffmpeg(&settings.ffmpeg_path);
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
            last_scan: None,
        }))
    }

    /// The capture FFmpeg process is running.
    pub fn is_running(&self) -> bool {
        self.child.is_some()
    }

    /// The app's event channel (for background modules).
    pub fn events_tx(&self) -> Sender<AppEvent> {
        self.tx.clone()
    }

    /// Context for a background job; None when FFmpeg is missing.
    pub fn job_ctx(&self) -> Option<JobCtx> {
        Some(JobCtx {
            ffmpeg: self.ffmpeg.clone()?,
            tx: self.tx.clone(),
            ctx: self.ctx.clone(),
            settings: self.settings.clone(),
        })
    }

    /// Same as `JobCtx::send`, for code that already holds the lock.
    fn send(&self, ev: AppEvent) {
        if !worth_sending(&ev) {
            return;
        }
        let _ = self.tx.send(ev);
        if let Some(c) = &self.ctx {
            c.request_repaint();
        }
    }

    /// Last three lines of FFmpeg's log.
    fn log_tail(&self) -> String {
        let log = self.log.lock().unwrap();
        log.iter().rev().take(3).rev().cloned().collect::<Vec<_>>().join("\n")
    }

    /// Resets everything tied to the capture process and stops the audio sources.
    fn clear_capture(&mut self) {
        // A process still there was not stopped by the caller: never leave it running.
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
        self.stdin = None;
        self.buffer_started = None;
        self.encoder_in_use = None;
        self.audio_labels.clear();
        self.seg_progress = None;
        self.last_scan = None;
        for a in self.audio.drain(..) {
            a.stop();
        }
    }

    /// Links the segments into a working folder (they can then be purged from
    /// the buffer safely), then concatenates in the background.
    /// `kind` is the database value ("recording" or "replay"). `reveal`: bring
    /// the window back once the video is saved (end of an auto-recorded game).
    fn start_job(
        &self,
        segs: Vec<PathBuf>,
        kind: &'static str,
        created_ms: f64,
        game: Option<String>,
        reveal: bool,
    ) -> Result<JoinHandle<()>, String> {
        let job = self.job_ctx().ok_or(tr("FFmpeg not found"))?;
        let job_dir = paths::get().jobs.join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir_all(&job_dir).map_err(|e| e.to_string())?;
        let mut linked = Vec::with_capacity(segs.len());
            // Hard link: instant and free. Copy as a fallback (segments folder
            // and jobs folder on different volumes). A segment that vanished
            // meanwhile is simply skipped.
        for (i, src) in segs.iter().enumerate() {
            let dst = job_dir.join(format!("{i:06}.ts"));
            if std::fs::hard_link(src, &dst).is_err() && std::fs::copy(src, &dst).is_err() {
                continue;
            }
            linked.push(dst);
        }
        if linked.is_empty() {
            let _ = std::fs::remove_dir_all(&job_dir);
            return Err(tr("No segment to save").into());
        }
        // Prefix of the file name, which is also the video's default title.
        // "replay" is the database kind, not UI text.
        let prefix = match (&game, kind) {
            (Some(g), "replay") => format!("{g} · Replay"),
            (Some(g), _) => g.clone(),
            (None, "replay") => "Replay".into(),
            (None, _) => "Recording".into(),
        };
        let has_audio = !self.audio.is_empty();
        // Taken now, not when the concat ends: used to compute the real start time.
        let end_ms = util::now_ms();
        let busy = Finalising::new();
        Ok(thread::spawn(move || {
            let _busy = busy;
            let write = |dir: &Path| -> Result<PathBuf, String> {
                std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
                let out = util::reserve_unique_path(dir, &prefix, "mp4").map_err(|e| format!("{}: {e}", dir.display()))?;
                ffmpeg::concat(&job.ffmpeg, &linked, &out, has_audio).map(|()| out.clone()).inspect_err(|_| {
                    // Nothing registers a failed file: do not leave it behind.
                    let _ = std::fs::remove_file(&out);
                })
            };
            // Videos folder unplugged, full or read-only: the recording goes to
            // the default folder instead of being lost.
            let fallback = Settings::default().output_dir;
            let res = write(&job.settings.output_dir).or_else(|e| if fallback != job.settings.output_dir { write(&fallback) } else { Err(e) });
            // End of a game: the window hidden during the game comes back
            // minimised in the taskbar, without opening the video or taking focus.
            let reveal = reveal && window::take_hidden_for_game() && !window::quitting();
            match res {
                Ok(out) => {
                    let _ = std::fs::remove_dir_all(&job_dir);
                    finish_video(&job, &out, kind, created_ms, game.as_deref(), None, Some(end_ms), false)
                }
                // The job folder holds the only copy of the footage (the
                // segments are purged once the job has its links): keep it
                // where the startup cleanup does not wipe it.
                Err(e) => match keep_failed_job(&job_dir) {
                    Some(kept) => job.send(AppEvent::Error(trf(
                        "Could not save the video: {e}\nThe recorded segments were kept in {dir}",
                        &[("e", &e), ("dir", &kept.display())],
                    ))),
                    None => job.send(AppEvent::Error(trf("Could not save the video: {e}", &[("e", &e)]))),
                },
            }
            if reveal {
                window::show_in_taskbar();
            }
        }))
    }
}

/// Moves the folder of a job that could not be saved to `failed/` (next to
/// the jobs folder, which is wiped at startup) and returns its new path.
/// None if the move failed: the folder then stays where it is until the next
/// startup.
fn keep_failed_job(job_dir: &Path) -> Option<PathBuf> {
    let failed = paths::get().jobs.parent()?.join("failed");
    std::fs::create_dir_all(&failed).ok()?;
    let kept = failed.join(job_dir.file_name()?);
    std::fs::rename(job_dir, &kept).ok()?;
    Some(kept)
}

impl Drop for Recorder {
    fn drop(&mut self) {
        // No clean stop here: the process must not outlive us.
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
        }
    }
}

/// Registers a finished video: duration, thumbnail, database row, then
/// automatic deletion of old videos if enabled.
/// `clip_of`: (source video uuid, start, end in seconds) when the video is a
/// clip cut from another one. `end_ms`: wall-clock time of its last frame.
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
    let path = out.to_string_lossy().into_owned();
    let res = Db::open(&paths::get().db).and_then(|db| {
        // Real start time of the video, to place game events on it.
        let start_ms = match clip_of {
            Some((src, start, _)) => db.start_of(src).map(|s| s + start * 1000.0),
            None => end_ms.map(|e| e - duration * 1000.0),
        };
        // Thumbnail taken at the video's best game moment, if it has one.
        let events = start_ms.map(|s| highlight::video_events(&db.events_between(s, s + duration * 1000.0), s, duration)).unwrap_or_default();
        let _ = ffmpeg::thumbnail(&job.ffmpeg, out, &thumb, highlight::thumb_time(duration, &events));
        db.insert_video(&NewVideo { uuid: &uuid, kind, created_ms, duration, path: &path, size, game, clip_of, start_ms })?;
        Ok(db.auto_delete(&job.settings))
    });
    match res {
        Ok(deleted) => {
            job.send(AppEvent::VideoSaved { uuid, kind: kind.to_string(), open });
            if deleted > 0 {
                job.send(AppEvent::Info(trf("{n} old video(s) deleted automatically", &[("n", &deleted)])));
            }
        }
        Err(e) => job.send(AppEvent::Error(trf("Database: {e}", &[("e", &e)]))),
    }
}

/// Segments present in `dir` (`seg_000123.ts`), sorted by index.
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

/// Paths of the segments from index `start` onwards.
fn segments_since(start: u64) -> Vec<PathBuf> {
    list_segments(&paths::get().segments).into_iter().filter(|(i, _)| *i >= start).map(|(_, p)| p).collect()
}

/// Video settings actually applied.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VideoParams {
    /// Output height in pixels.
    pub height: u32,
    /// Frames per second.
    pub fps: u32,
    /// Video bitrate in kb/s.
    pub kbps: u32,
    /// 100 % GPU path (native resolution), see `ffmpeg::gpu_direct`.
    pub gpu: bool,
}

/// HEVC bitrate for a quality comparable to the preset's H.264.
pub const HEVC_RATIO: f64 = 0.65;

/// With GPU capture the video keeps the screen's height: the preset bitrate
/// is raised for comparable quality (∝ height^1.25, capped).
/// In HEVC, the bitrate is reduced by `HEVC_RATIO`.
/// `screen`: native (width, height) of the captured monitor, if known.
pub fn video_params(s: &Settings, enc: &str, screen: Option<(u32, u32)>) -> VideoParams {
    let enc = &ffmpeg::with_codec(enc, ffmpeg::RECORD_CODEC);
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

/// Full FFmpeg command line of the capture.
/// `first_seg`: index of the first segment to write (non-zero after a restart).
fn build_args(s: &Settings, enc: &str, v: VideoParams, seg_dir: &Path, audio: &[AudioSource], first_seg: u64) -> Vec<String> {
    let VideoParams { height: h, fps, kbps, gpu } = v;
    let pix = ffmpeg::pix_fmt(enc);
    let mut a: Vec<String> = ["-hide_banner", "-loglevel", "warning", "-y"].map(String::from).to_vec();
    let vf = match s.capture {
            // Desktop Duplication: frames arrive as D3D11 textures.
        CaptureMethod::Dda => {
            a.extend(["-f".into(), "lavfi".into(), "-i".into()]);
            a.push(format!("ddagrab=output_idx={}:framerate={fps}:draw_mouse=1", s.monitor));
            if gpu {
                // NVENC converts RGB to YUV itself (limited range): without
                // these tags the file claims "full range" and the picture
                // comes out washed out in players.
                "setparams=range=tv:colorspace=bt709:color_primaries=bt709:color_trc=iec61966-2-1".into()
            } else {
                // Other encoders: bring the frame back to system memory, scale there.
                format!("hwdownload,format=bgra,scale=-2:{h}:flags=bicubic,format={pix}")
            }
        }
            // GDI: slower, but works where Desktop Duplication does not.
        CaptureMethod::Gdi => {
            a.extend(["-f", "gdigrab", "-framerate"].map(String::from));
            a.push(fps.to_string());
            a.extend(["-draw_mouse", "1", "-i", "desktop"].map(String::from));
            format!("scale=-2:{h}:flags=bicubic,format={pix}")
        }
    };
    // Audio pipes are inputs 1..=n, in the order `mix_filter` expects.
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
    // CBR-like: maxrate = bitrate with a 2 s buffer, so segment sizes are
    // predictable.
    a.extend([
        "-b:v".into(),
        format!("{kbps}k"),
        "-maxrate".into(),
        format!("{kbps}k"),
        "-bufsize".into(),
        format!("{}k", kbps * 2),
        "-g".into(),
        fps.to_string(), // one keyframe per second
    ]);
    if !audio.is_empty() {
        a.extend(["-c:a", "aac", "-b:a", "192k"].map(String::from));
    }
    // Timestamps continuous from one segment to the next: they are joined end
    // to end (see `ffmpeg::concat`). The flag avoids a false corruption alarm
    // at every junction, since each segment restarts its MPEG-TS counters.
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
    // After a restart the numbering goes on: the earlier segments stay usable
    // and the recording in progress sees no cut. Timestamps start again from
    // zero, which `ffmpeg::concat` stitches back together (the MPEG-TS
    // demuxer fixes discontinuities by itself).
    a.extend(["-segment_start_number".to_string(), first_seg.to_string()]);
    a.push(seg_dir.join("seg_%06d.ts").to_string_lossy().into_owned());
    a
}

/// FFmpeg log on disk, reset when it exceeds 1 MB. Writes a header line
/// describing the capture and returns the file for the stderr reader.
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
        "--- {} capture {:?}{} {h}p {fps} fps {kbps} kbps, encoder {enc}",
        chrono::Local::now().format("%Y-%m-%d %H:%M:%S"),
        s.capture,
        if gpu { " GPU" } else { "" }
    );
    Some(f)
}

/// Adds a line of our own to the in-memory log and to the capture log file.
fn log_line(sh: &Shared, msg: &str) {
    let log = sh.lock().unwrap().log.clone();
    log.lock().unwrap().push_back(msg.to_string());
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&paths::get().capture_log) {
        let _ = writeln!(f, "{} [{}] {msg}", chrono::Local::now().format("%H:%M:%S"), crate::util::APP_NAME);
    }
}

/// Starts the capture (no-op if it is already running).
pub fn start_buffer(sh: &Shared) -> Result<(), String> {
    start_capture(sh, false)
}

/// `resume`: restart after losing the picture. Existing segments are kept
/// and the numbering continues, so a recording or replay in progress spans
/// the restart without being cut.
fn start_capture(sh: &Shared, resume: bool) -> Result<(), String> {
    let _turn = TRANSITION.lock().unwrap_or_else(|e| e.into_inner());
    let (settings, ff) = {
        let r = sh.lock().unwrap();
        if r.child.is_some() {
            return Ok(());
        }
        (r.settings.clone(), r.ffmpeg.clone())
    };
    let ff = ff.ok_or(tr("FFmpeg not found. Set its path in Settings › Recording."))?;
    // Possibly slow detection: done outside the lock.
    let (enc, fell_back) = ffmpeg::resolve_encoder_for(&ff, ffmpeg::RECORD_ENCODER, ffmpeg::RECORD_CODEC);
    if fell_back && !resume {
        log_line(sh, &format!("no usable HEVC encoder: recording in H.264 ({enc})"));
    }
    let screen = if ffmpeg::gpu_direct(settings.capture == CaptureMethod::Dda, &enc) {
        ffmpeg::screen_size(&ff, settings.monitor)
    } else {
        None
    };
    let video = video_params(&settings, &enc, screen);

    // Audio sources (they create the pipes FFmpeg is about to open).
    let mut sources = Vec::new();
    let mut labels = Vec::new();
    let mut warnings = Vec::new();
    if settings.system_audio {
        // Muting some apps needs the per-app capture; if Windows cannot do
        // it, warn and fall back to the plain system sound.
        let per_app = if settings.muted_apps.is_empty() {
            None
        } else {
            match AudioSource::start_apps(&settings.muted_apps, settings.system_volume) {
                Ok(s) => Some(s),
                Err(e) => {
                    warnings.push(trf("Could not mute some apps (requires Windows 10 2004 or later): {e}", &[("e", &e)]));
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
                labels.push("System sound");
            }
            Err(e) => warnings.push(trf("System sound unavailable: {e}", &[("e", &e)])),
        }
    }
    if settings.mic {
        match AudioSource::start(false, &settings.mic_device, settings.mic_volume) {
            Ok(mut s) => {
                // The RNNoise model is only extracted to disk when denoising is on.
                s.filter = audio::denoise_filter(settings.mic_denoise, (settings.mic_denoise > 0).then(audio::rnnoise_model).flatten().as_deref());
                sources.push(s);
                labels.push("Microphone");
            }
            Err(e) => warnings.push(trf("Microphone unavailable: {e}", &[("e", &e)])),
        }
    }

    // Lock taken again: another thread may have started the capture meanwhile
    // (checked just below). A missing audio source is not fatal: the capture
    // starts without it.
    let mut r = sh.lock().unwrap();
    for w in warnings {
        r.send(AppEvent::Error(w));
    }
    if r.child.is_some() {
        return Ok(());
    }
    // Restart after losing the picture, but the recording was stopped in the
    // meantime (checked here, under the lock that the stop also takes): the
    // capture must not come back with nothing to record it (the audio
    // sources stop when dropped).
    if resume && r.recording.is_none() {
        return Ok(());
    }
    let seg_dir = paths::get().segments.clone();
    let existing = list_segments(&seg_dir);
    // Fresh start: old segments are stale, wipe them and count from zero.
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
    let mut child = cmd.spawn().map_err(|e| trf("Could not start FFmpeg: {e}", &[("e", &e)]))?;
    ffmpeg::bind_to_app_lifetime(&child);
    r.log.lock().unwrap().clear();
    // Flag specific to this process: the reader of a stopped FFmpeg must not
    // trigger a restart of the next one.
    let lost = Arc::new(AtomicBool::new(false));
    r.video_lost = lost.clone();
    if let Some(stderr) = child.stderr.take() {
        let log = r.log.clone();
        let mut file = open_capture_log(&enc, &settings, video);
        // stderr reader: copies to the log file, watches for the "video lost"
        // markers and keeps the last 50 lines in memory.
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

/// Asks FFmpeg to finish cleanly ("q"), then kills it after 5 s.
/// A clean exit lets it close the last segment properly.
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

/// Stops the capture. A recording in progress is finalised (the returned
/// handle lets the caller wait for it, useful on exit).
pub fn stop_buffer(sh: &Shared) -> Option<JoinHandle<()>> {
    let _turn = TRANSITION.lock().unwrap_or_else(|e| e.into_inner());
    let (child, stdin, session) = {
        let mut r = sh.lock().unwrap();
        (r.child.take(), r.stdin.take(), r.recording.take())
    };
    // From here until the concat thread takes over, the recording only exists
    // as segments: counted as being finalised.
    let _busy = session.is_some().then(Finalising::new);
    STOPPING.store(true, Ordering::SeqCst);
    // Outside the lock: this can take up to 5 s.
    quit_ffmpeg(child, stdin);
    let mut r = sh.lock().unwrap();
    // The job must know whether there is audio before the sources are released.
    // The window is only brought back if the game is over (not on an F9 mid-game).
    let game_over = r.current_game.is_none();
    let had_session = session.is_some();
    let handle = session.and_then(|sess| match r.start_job(segments_since(sess.start_idx), "recording", sess.created_ms, sess.game, sess.auto && game_over) {
        Ok(h) => Some(h),
        Err(e) => {
            r.send(AppEvent::Error(e));
            None
        }
    });
    r.clear_capture();
    drop(r);
    // The capture is stopped and the job holds its own links: the segments
    // are no longer needed (a long game leaves several GB of them).
    if handle.is_some() || !had_session {
        for (_, p) in list_segments(&paths::get().segments) {
            let _ = std::fs::remove_file(p);
        }
    }
    STOPPING.store(false, Ordering::SeqCst);
    handle
}

/// Starts a recording (starting the capture if needed). `auto`: triggered by
/// game detection.
fn begin_recording(sh: &Shared, game: Option<String>, auto: bool) -> Result<(), String> {
    start_buffer(sh)?;
    let mut r = sh.lock().unwrap();
    if r.recording.is_some() {
        return Ok(());
    }
    // The recording starts at the segment being written right now.
    let idx = list_segments(&paths::get().segments).last().map(|s| s.0).unwrap_or(0);
    let msg = match &game {
        Some(g) if auto => trf("{game} detected · automatic recording", &[("game", g)]),
        _ => tr("Recording started").into(),
    };
    r.recording = Some(RecordingSession { start_idx: idx, started: Instant::now(), created_ms: util::now_ms(), game, auto });
    r.send(AppEvent::Info(msg));
    Ok(())
}

/// Ends the recording and stops the capture (no permanent buffer).
fn end_recording(sh: &Shared) -> Result<(), String> {
    {
        let r = sh.lock().unwrap();
        if r.recording.is_none() {
            return Ok(());
        }
        r.send(AppEvent::Info(tr("Recording finished, finalising…").into()));
    }
    stop_buffer(sh);
    Ok(())
}

/// Runs a user action; errors are reported to the UI. Blocking (may wait for
/// FFmpeg): use `dispatch_async` from the UI thread.
pub fn dispatch(sh: &Shared, a: Action) {
    let res = match a {
        // A second click while the recording is being stopped: ignored, it
        // would start a new recording nobody asked for.
        Action::ToggleRecord if STOPPING.load(Ordering::SeqCst) => Ok(()),
        Action::ToggleRecord => {
            let (active, game) = {
                let r = sh.lock().unwrap();
                (r.recording.is_some(), r.current_game.clone())
            };
            if active { end_recording(sh) } else { begin_recording(sh, game, false) }
        }
        Action::SaveReplay => save_instant_clip(sh),
        Action::ToggleMini => {
            crate::mini::toggle();
            Ok(())
        }
    };
    if let Err(e) = res {
        sh.lock().unwrap().send(AppEvent::Error(e));
    }
}

/// Number of segments needed to cover `secs` seconds: the last one, still
/// being written, is only partial, hence one more segment.
pub fn clip_segment_count(secs: u32) -> usize {
    (secs.max(1) as u64).div_ceil(SEG_SECS) as usize + 1
}

/// Instant clip: the last `replay_secs` seconds of the recording in progress
/// become a "replay" (same section as the old replays, and it is not an
/// excerpt of an existing video: the recording is not finished).
/// The recording goes on.
fn save_instant_clip(sh: &Shared) -> Result<(), String> {
    let r = sh.lock().unwrap();
    if !r.settings.instant_clip {
        return Ok(());
    }
    let Some(sess) = &r.recording else {
        r.send(AppEvent::Info(tr("Nothing to save: no recording in progress").into()));
        return Ok(());
    };
    let secs = r.settings.replay_secs.clamp(5, 600);
    let all = segments_since(sess.start_idx);
    let segs = all[all.len().saturating_sub(clip_segment_count(secs))..].to_vec();
    let game = sess.game.clone();
    // The segment being written is linked as is: the clip ends as close as possible to the key press.
    r.start_job(segs, "replay", util::now_ms(), game, false)?;
    r.send(AppEvent::Info(trf("Saving a clip of the last {secs} seconds", &[("secs", &secs)])));
    Ok(())
}

/// `dispatch` on its own thread, so the caller never blocks.
pub fn dispatch_async(sh: &Shared, a: Action) {
    let sh = sh.clone();
    thread::spawn(move || dispatch(&sh, a));
}

/// Restarts the capture in the background (after a settings change).
pub fn restart_async(sh: &Shared) {
    let sh = sh.clone();
    thread::spawn(move || {
        stop_buffer(&sh);
        if let Err(e) = start_buffer(&sh) {
            sh.lock().unwrap().send(AppEvent::Error(e));
        }
    });
}

/// Game detection: starts/stops the automatic recording. Called periodically.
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
    // In game, the coach no longer streams video: upload and disk are left to the game.
    crate::remote::host::set_in_game(detected.is_some());
    match detected {
        Some(game) => {
            if settings.hide_during_games && window::is_visible() {
                sh.lock().unwrap().send(AppEvent::GameStarted);
                thread::sleep(Duration::from_millis(300)); // time for the player to stop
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
        // Recording stopped by hand during the game: bring the window back anyway.
        None => {
            if window::take_hidden_for_game() {
                window::show_in_taskbar();
            }
        }
    }
}

/// Newest segment index at or after `seen`, found by probing the next file
/// names: much cheaper than listing a folder that holds a whole recording.
fn probe_newest(dir: &Path, seen: u64) -> u64 {
    let mut n = seen;
    while dir.join(format!("seg_{:06}.ts", n + 1)).exists() {
        n += 1;
    }
    n
}

/// Called every second: detects a dead FFmpeg, a frozen picture, and purges old segments.
/// The file system work is done outside the lock: during a long recording
/// the folder holds thousands of segments, and the UI and the hotkeys must
/// not wait for it.
pub fn housekeeping(sh: &Shared) {
    let (started, seen, full_scan) = {
        let mut guard = sh.lock().unwrap();
        let r = &mut *guard;
        let Some(child) = r.child.as_mut() else { return };
        if let Ok(Some(status)) = child.try_wait() {
            capture_exited(sh, guard, status);
            return;
        }
        // The full listing (needed to purge) only runs every few seconds;
        // in between, the newest segment is found by probing.
        let full_scan = r.last_scan.is_none_or(|t| t.elapsed() >= FULL_SCAN_EVERY);
        if full_scan {
            r.last_scan = Some(Instant::now());
        }
        (r.buffer_started, r.seg_progress.and_then(|p| p.0), full_scan)
    };
    let seg_dir = &paths::get().segments;
    let (newest, segs) = match seen {
        Some(seen) if !full_scan => (Some(probe_newest(seg_dir, seen)), Vec::new()),
        _ => {
            let segs = list_segments(seg_dir);
            (segs.last().map(|s| s.0), segs)
        }
    };
    // Holding the transition lock while deleting: a fresh start (which
    // numbers its segments from zero again) cannot slip in and have its new
    // files deleted under old names. A transition in progress skips the purge.
    let turn = if segs.is_empty() {
        None
    } else {
        match TRANSITION.try_lock() {
            Ok(t) => Some(t),
            Err(std::sync::TryLockError::Poisoned(e)) => Some(e.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) => None,
        }
    };
    let mut guard = sh.lock().unwrap();
    let r = &mut *guard;
    // Stopped or restarted meanwhile: what was read belongs to another process.
    if r.child.is_none() || r.buffer_started != started {
        return;
    }
    // Stalled = the newest segment index has not changed for STALL_AFTER.
    let stalled = match r.seg_progress {
        Some((seen, since)) if seen == newest => since.elapsed() > STALL_AFTER,
        _ => {
            r.seg_progress = Some((newest, Instant::now()));
            false
        }
    };
    // `swap`: a single restart per reported loss.
    let lost = r.video_lost.swap(false, Ordering::Relaxed);
    if lost || stalled {
        r.seg_progress = Some((newest, Instant::now())); // only one restart at a time
        drop(guard);
        let sh = sh.clone();
        let why = if lost { "screen access lost" } else { "frozen picture" };
        thread::spawn(move || recover_capture(&sh, why));
        return;
    }
    let (Some(newest), Some(_turn)) = (newest, turn) else { return };
    // Purge: keep enough segments for an instant clip (plus a margin of 3),
    // and never anything belonging to the recording in progress.
    let keep = (r.settings.replay_secs as u64).div_ceil(SEG_SECS) + 3;
    let mut min_keep = newest.saturating_sub(keep);
    if let Some(sess) = &r.recording {
        min_keep = min_keep.min(sess.start_idx);
    }
    drop(guard);
    for (i, p) in segs {
        if i < min_keep {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// FFmpeg exited by itself. When it lost the screen (or died in the middle
/// of an automatic game recording), the session is kept and the capture
/// restarted, as when the picture freezes: finalising here would end the
/// recording for the rest of the game. Otherwise it is a crash: what was
/// recorded so far is saved.
fn capture_exited(sh: &Shared, mut guard: std::sync::MutexGuard<'_, Recorder>, status: std::process::ExitStatus) {
    let r = &mut *guard;
    let lost = r.video_lost.swap(false, Ordering::Relaxed);
    let in_game = r.recording.as_ref().is_some_and(|s| s.auto) && r.current_game.is_some();
    // A process that keeps dying is not restarted forever without a sign of
    // a lost screen: past the storm threshold it is handled as a crash.
    let now = Instant::now();
    let storm = r.stall_restarts.iter().filter(|t| now.duration_since(**t) < Duration::from_secs(60)).count() >= RESTART_STORM;
    if r.recording.is_some() && (lost || (in_game && !storm)) {
        drop(guard);
        let sh = sh.clone();
        let why = if lost { "screen access lost, FFmpeg exited" } else { "FFmpeg exited during a game" };
        thread::spawn(move || recover_capture(&sh, why));
        return;
    }
    // Dying within seconds of starting usually means the capture method
    // does not work on this machine.
    let early = r.buffer_started.map(|t| t.elapsed() < Duration::from_secs(6)).unwrap_or(false);
    let tail = r.log_tail();
    let hint = if early && r.settings.capture == CaptureMethod::Dda {
        format!("\n{}", tr("Tip: try the \"GDI\" capture method in the settings."))
    } else {
        String::new()
    };
    r.send(AppEvent::Error(trf("The capture stopped ({status}).\n{tail}{hint}", &[("status", &status), ("tail", &tail), ("hint", &hint)])));
    // Save what was recorded up to the crash.
    if let Some(sess) = r.recording.take() {
        let _ = r.start_job(segments_since(sess.start_idx), "recording", sess.created_ms, sess.game, false);
    }
    r.clear_capture();
}

/// The video stopped while FFmpeg is still running (screen access lost,
/// typically an alt-tab out of a fullscreen game): FFmpeg is restarted,
/// continuing the segment numbering. The recording in progress is neither
/// finalised nor cut: it spans both processes, with a gap of about one second
/// during the restart. `why` goes to the log.
fn recover_capture(sh: &Shared, why: &str) {
    let (child, stdin, had_recording, storm) = {
        let mut r = sh.lock().unwrap();
        // Count the restarts of the last minute to detect a restart storm.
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
        return; // capture stopped in the meantime
    }
    log_line(sh, &format!("{why}: capture restarted"));
    quit_ffmpeg(child, stdin);
    // Let the display mode change finish (alt-tab).
    thread::sleep(Duration::from_millis(500));
    {
        let mut r = sh.lock().unwrap();
        if r.child.is_some() {
            return; // restarted elsewhere in the meantime
        }
        let ended = had_recording && r.recording.is_none();
        r.clear_capture();
        if ended {
            return; // the recording was stopped during the restart
        }
    }
    let res = start_capture(sh, true);
    let r = sh.lock().unwrap();
    match res {
        Err(e) => r.send(AppEvent::Error(e)),
        Ok(()) if storm => r.send(AppEvent::Error(
            tr("The capture keeps losing access to the screen. Switch the game to borderless windowed mode if possible.").into(),
        )),
        Ok(()) => {}
    }
}

/// Confirms, off the UI thread, the FFmpeg located at startup by running it;
/// if it does not work, falls back to the full search. Returns the FFmpeg to
/// use from now on.
pub fn verify_ffmpeg(sh: &Shared) -> Option<PathBuf> {
    let (ff, custom) = {
        let r = sh.lock().unwrap();
        (r.ffmpeg.clone()?, r.settings.ffmpeg_path.clone())
    };
    if ffmpeg::works(&ff) {
        return Some(ff);
    }
    let found = ffmpeg::find_ffmpeg(&custom);
    let mut r = sh.lock().unwrap();
    // The path may have been changed in the settings meanwhile: only replace
    // the one that was checked.
    if r.ffmpeg.as_ref() == Some(&ff) {
        r.ffmpeg = found;
    }
    r.ffmpeg.clone()
}

/// Periodic automatic deletion (in addition to the one done after each save).
pub fn periodic_cleanup(sh: &Shared) {
    // Since 1.6.0: slimming of old games (separate thread, one at a time).
    crate::slim::spawn(sh);
    let Some(job) = sh.lock().unwrap().job_ctx() else { return };
    if let Ok(db) = Db::open(&paths::get().db) {
        let n = db.auto_delete(&job.settings);
        if n > 0 {
            job.send(AppEvent::LibraryChanged);
            job.send(AppEvent::Info(trf("{n} old video(s) deleted automatically", &[("n", &n)])));
        }
    }
}

/// Clean exit: finalises a recording in progress, if any, before quitting.
pub fn shutdown(sh: &Shared) {
    if let Some(h) = stop_buffer(sh) {
        let _ = h.join();
    }
    // Videos started earlier (end of a game, instant clip) are still being
    // written on their own threads: wait for them too, within reason.
    let t = Instant::now();
    while finalising() && t.elapsed() < Duration::from_secs(600) {
        thread::sleep(Duration::from_millis(100));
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
        let s = Settings::default();
        let v = video_params(&s, "hevc_amf", None);
        assert_eq!(v.kbps, 5200); // Standard: 8000 × 0.65
        let h = video_params(&s, "h264_amf", None);
        assert_eq!(h.kbps, 8000);
    }
}
