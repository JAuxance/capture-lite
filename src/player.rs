//! Built-in player: FFmpeg decodes the picture (RGBA) and the sound (f32
//! PCM), egui displays the frames, cpal plays the sound. The clock starts
//! when the first frame and the beginning of the sound are ready, then
//! gently re-aligns itself on the sound actually played: the picture always
//! follows the sound.
//!
//! Fast seeking:
//! - the audio output stays open from one seek to the next (only the decoder changes);
//! - old decoders are stopped off the UI thread;
//! - seeks in quick succession (key held down) are grouped;
//! - while dragging on the timeline, only the nearest keyframe is decoded
//!   (instant preview), then the exact seek happens on release;
//! - frames are converted in the decoder thread, not in the UI.
//!
//! How it fits in: the app owns one `Player` for the video being watched,
//! local file or `http://` URL served by the Coach-mode proxy. It calls
//! `update` every UI frame and draws `texture()`. There is no seeking inside
//! a running decoder: every seek kills the two FFmpeg processes (video and
//! audio) and starts new ones at the target position.

use crate::ffmpeg::{self, Probe};
use crate::i18n::tr;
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

/// A decoded frame: (timeline position in seconds, image).
type Frame = (f64, egui::ColorImage);

/// Seeks closer together than this are grouped (we wait for the last one).
const SEEK_BURST: Duration = Duration::from_millis(150);
/// How long a grouped seek waits for a newer one before it is launched.
const SEEK_SETTLE: Duration = Duration::from_millis(60);

/// A running video decoder (one FFmpeg process plus its reader thread).
struct VideoDec {
    /// The FFmpeg process, killed on drop.
    child: Child,
    /// Decoded frames, in order (bounded channel: the decoder is throttled
    /// when the UI does not consume).
    rx: Receiver<Frame>,
    /// The reader thread saw the end of the stream.
    done: Arc<AtomicBool>,
}

    // Blocks until FFmpeg has exited: always dropped through `retire`
    // while the UI is running.
impl Drop for VideoDec {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Audio output, opened once for the whole playback.
struct AudioDev {
    /// The cpal stream; kept only so it stays alive.
    _stream: cpal::Stream,
    /// Samples waiting to be played, interleaved, at the device's format.
    ring: Arc<Mutex<VecDeque<f32>>>,
    /// While set, the callback outputs silence and consumes nothing (pause, seek).
    hold: Arc<AtomicBool>,
    /// Device sample rate in Hz.
    rate: u32,
    /// Device channel count.
    ch: usize,
    /// Samples played since the last seek.
    total: Arc<AtomicU64>,
    /// Samples sent to the sound card before the last audio callback.
    played: Arc<AtomicU64>,
    /// Estimated delay between sending to the sound card and hearing it, in microseconds.
    latency_us: Arc<AtomicU32>,
}

/// Audio decoder starting from a position.
struct AudioFeed {
    /// The FFmpeg process, killed on drop.
    child: Child,
    /// Tells the reader thread to stop pushing samples.
    stop: Arc<AtomicBool>,
    /// The decoder has sent everything (end of the video).
    eof: Arc<AtomicBool>,
    /// Playback position at which this stream started.
    start: f64,
}

impl Drop for AudioFeed {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Playback state of one opened video.
#[allow(dead_code)]
pub struct Player {
    /// Library uuid of the video being played.
    pub uuid: String,
    /// File path or `http://` URL of the video.
    path: PathBuf,
    /// FFmpeg binary.
    ff: PathBuf,
    /// What `ffmpeg::probe` read about the file.
    pub info: Probe,
    /// Decoded frame width (source scaled down to fit 1600×900, even).
    w: u32,
    /// Decoded frame height.
    h: u32,
    /// Frame rate the decoder outputs, capped at 60.
    fps: f64,
    /// Timeline seconds per real second. Equals 1, except for videos from
    /// before the fix, whose timeline contains gaps at the segment junctions.
    stretch: f64,
    /// User-chosen playback speed multiplier (0.25..=4.0).
    speed: f64,
    /// Texture holding the frame on screen.
    tex: Option<egui::TextureHandle>,
    /// Current video decoder.
    video: Option<VideoDec>,
    /// Remote video (coach): keyframe shown while the exact seek is loading.
    peek: Option<VideoDec>,
    /// Audio output; None if the video has no sound or no device is available.
    dev: Option<AudioDev>,
    /// Current audio decoder.
    feed: Option<AudioFeed>,
    /// Effective gain read by the audio callback (f32 bits; 0 when muted).
    volume: Arc<AtomicU32>,
    /// Sound muted by the user.
    pub muted: bool,
    /// Volume chosen by the user (0..=1), kept while muted.
    vol: f32,
    /// Timeline position at the moment the clock was last (re)started.
    clock_base: f64,
    /// When the clock was started; None while it is stopped (pause, buffering).
    clock_start: Option<Instant>,
    /// Waiting for the first frame (and a little sound) after a seek.
    buffering: bool,
    /// When the current buffering began (audio wait timeout).
    buffer_since: Instant,
    /// Paused by the user or by the end of the video.
    pub paused: bool,
    /// Frame received from the decoder but not due yet.
    pending: Option<Frame>,
    /// Timeline position of the frame on screen.
    pub shown: f64,
    /// The end of the video was reached.
    pub ended: bool,
    /// Seek requested, not launched yet: (position, due at, preview only).
    seek_due: Option<(f64, Instant, bool)>,
    /// Count of seeks and pauses (watching together: used to spot user actions).
    pub actions: u64,
    /// When the last seek was requested (burst detection).
    last_seek: Instant,
    /// Preview frame (dragging on the timeline): the clock is not running.
    previewing: bool,
    /// Frame displayed, clock waiting for a little sound.
    wait_audio: bool,
    /// Frames sent to the screen (benchmarks).
    uploads: u64,
}

/// Rounds to an even number of pixels, at least 2 (scalers and pixel
/// formats do not like odd sizes).
fn even(x: f64) -> u32 {
    ((x.round() as u32) / 2 * 2).max(2)
}

/// Supported playback speed presets (slow motion through 4x fast-forward).
pub const SPEEDS: [f64; 9] = [0.25, 0.5, 0.75, 1.0, 1.25, 1.5, 2.0, 3.0, 4.0];

/// Builds an FFmpeg `atempo` filter chain for `speed` (each stage stays within
/// FFmpeg's `0.5..=2.0` range). Returns `None` at normal `1.0x` speed.
fn atempo_filter(speed: f64) -> Option<String> {
    if (speed - 1.0).abs() < 0.001 {
        return None;
    }
    let mut rem = speed.clamp(0.25, 4.0);
    let mut stages: Vec<String> = Vec::new();
    while rem > 2.0 {
        stages.push("atempo=2.0".to_string());
        rem /= 2.0;
    }
    while rem < 0.5 {
        stages.push("atempo=0.5".to_string());
        rem /= 0.5;
    }
    stages.push(format!("atempo={rem:.4}"));
    Some(stages.join(","))
}

/// Detects old videos: average frame rate 0.5 to 5 % below the nominal
/// rate, the signature of the gaps added at each segment junction.
/// Returns the factor by which their timeline is stretched (1 = normal).
fn timeline_stretch(info: &Probe) -> f64 {
    if info.fps <= 0.0 || info.nominal_fps <= 0.0 {
        return 1.0;
    }
    let ratio = info.nominal_fps / info.fps;
    if (1.005..=1.05).contains(&ratio) { ratio } else { 1.0 }
}

/// Stops decoders without blocking the UI (dropping one waits for FFmpeg to exit).
fn retire<T: Send + 'static>(x: Option<T>) {
    if let Some(x) = x {
        std::thread::spawn(move || drop(x));
    }
}

/// FFmpeg input options: HTTP playback (Coach mode) over a single reused
/// connection, with no probing request.
fn input_args(c: &mut std::process::Command, path: &Path) {
    if path.to_string_lossy().starts_with("http://") {
        c.args(["-multiple_requests", "1", "-seekable", "1"]);
    }
    ffmpeg::remote_input_args(c, path);
}

impl Player {
    /// Opens a video and starts decoding from the beginning. `info` is the
    /// result of `ffmpeg::probe`, done by the caller: probing a coach's video
    /// goes over the network, so it runs on a worker thread.
    /// `uuid` is only carried along for the caller.
    pub fn open_probed(ff: &Path, path: &Path, uuid: &str, info: Option<ffmpeg::Probe>) -> Result<Self, String> {
        let info = info.ok_or(tr("Could not read this video"))?;
        if info.width == 0 {
            return Err(tr("No video track").into());
        }
        // Never decode above 1600×900: raw RGBA frames go through a pipe and
        // a texture upload, and the player area is rarely larger.
        let scale = (1600.0 / info.width as f64).min(900.0 / info.height as f64).min(1.0);
        let stretch = timeline_stretch(&info);
        // Old stretched videos are read at their nominal rate (see `stretch`).
        let fps = if stretch > 1.0 { info.nominal_fps } else { info.fps };
        // The volume is an f32 stored as bits so the audio callback can read
        // it without a lock.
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
            speed: 1.0,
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
            // In the past, so the very first seek is not treated as a burst.
            last_seek: Instant::now() - SEEK_BURST,
            previewing: false,
            wait_audio: false,
            uploads: 0,
        };
        // Launch right away instead of waiting for the first `update`.
        p.seek(0.0);
        p.launch_due(true);
        Ok(p)
    }

    /// Width / height of the picture.
    pub fn aspect(&self) -> f32 {
        self.w as f32 / self.h as f32
    }

    /// Texture of the current frame, None until one has been decoded.
    pub fn texture(&self) -> Option<egui::TextureId> {
        self.tex.as_ref().map(|t| t.id())
    }

    /// Duration of the video in seconds.
    pub fn duration(&self) -> f64 {
        self.info.duration
    }

    /// Volume chosen by the user (0..=1), ignoring mute.
    pub fn volume(&self) -> f32 {
        self.vol
    }

    /// Sets the volume (clamped to 0..=1).
    pub fn set_volume(&mut self, v: f32) {
        self.vol = v.clamp(0.0, 1.0);
        self.apply_volume();
    }

    /// Mutes or unmutes.
    pub fn toggle_mute(&mut self) {
        self.muted = !self.muted;
        self.apply_volume();
    }

    /// Publishes the effective gain to the audio callback.
    fn apply_volume(&self) {
        let v = if self.muted { 0.0 } else { self.vol };
        self.volume.store(v.to_bits(), Ordering::Relaxed);
    }

    /// Waiting for frames (loading after a seek, or slow network).
    pub fn is_buffering(&self) -> bool {
        self.buffering || self.seek_due.is_some()
    }

    /// Current playback speed multiplier (1.0 = normal).
    pub fn speed(&self) -> f64 {
        self.speed
    }

    /// Changes playback speed (0.25..=4.0), restarting decoders seamlessly at
    /// the current position so video and pitch-corrected audio stay in sync.
    pub fn set_speed(&mut self, speed: f64) {
        let speed = speed.clamp(0.25, 4.0);
        if (speed - self.speed).abs() < 0.001 {
            return;
        }
        let pos = if self.paused { self.shown } else { self.position() };
        self.speed = speed;
        self.seek(pos);
    }

    /// Timeline seconds elapsed per real second (`stretch * speed`).
    fn effective_rate(&self) -> f64 {
        self.stretch * self.speed
    }

    /// Current playback position in seconds, from the clock.
    pub fn position(&self) -> f64 {
        let p = self.clock_base + self.clock_start.map(|t| t.elapsed().as_secs_f64() * self.effective_rate()).unwrap_or(0.0);
        p.min(self.info.duration)
    }

    /// Gently re-aligns the clock on the sound being heard (2 ms at most per call, invisible).
    fn sync_to_audio(&mut self) {
        let (Some(a), Some(f), Some(started)) = (&self.dev, &self.feed, self.clock_start) else { return };
        // Empty queue: end of the sound or underrun, the measurement is not reliable.
        if a.ring.lock().unwrap().is_empty() {
            return;
        }
        let played = a.played.load(Ordering::Relaxed);
        if played == 0 {
            return;
        }
        // What is heard now = samples handed to the device, minus the
        // device's output latency.
        let latency = a.latency_us.load(Ordering::Relaxed) as f64 / 1_000_000.0;
        let heard = (played as f64 / (a.rate as f64 * a.ch as f64) - latency).max(0.0);
        let rate = self.effective_rate();
        let audio_pos = f.start + heard * rate;
        let clock = self.clock_base + started.elapsed().as_secs_f64() * rate;
        // Correct 5 % of the error per call, capped, so the picture never jumps.
        self.clock_base += ((audio_pos - clock) * 0.05).clamp(-0.002, 0.002);
    }

    /// Cuts the current picture and sound (without waiting for the processes to end).
    fn stop_decoders(&mut self) {
        retire(self.video.take());
        retire(self.peek.take());
        // Flag first: the reader thread must stop pushing into the ring
        // before it is cleared below.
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

    /// Common part of `seek` and `preview`: stops everything and schedules
    /// the new decode at `t`.
    fn request(&mut self, t: f64, preview: bool) {
        // Stay just short of the end so there is always a frame to show.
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
        // Burst (key held down, dragging): wait for it to settle.
        let burst = self.last_seek.elapsed() < SEEK_BURST;
        self.last_seek = Instant::now();
        let at = if burst { Instant::now() + SEEK_SETTLE } else { Instant::now() };
        self.seek_due = Some((t, at, preview));
    }

    /// Exact seek (picture and sound).
    pub fn seek(&mut self, t: f64) {
        self.request(t, false);
    }

    /// Preview while dragging: nearest keyframe, no sound.
    pub fn preview(&mut self, t: f64) {
        self.request(t, true);
    }

    /// Frame by frame (paused): `n` frames forward or backward.
    pub fn step(&mut self, n: i32) {
        self.set_paused(true);
        // Start from the pending seek, if any, so repeated steps add up.
        let base = self.seek_due.map(|s| s.0).unwrap_or(self.shown);
        self.seek(base + n as f64 * self.stretch / self.fps);
    }

    /// Launches the requested seek when it is due. `now`: do not wait.
    fn launch_due(&mut self, now: bool) {
        let Some((t, at, preview)) = self.seek_due else { return };
        if !now && Instant::now() < at {
            return;
        }
        self.seek_due = None;
        self.video = self.start_video(t, preview);
        // Over the network the exact frame can take a while: also fetch the
        // nearest keyframe, which arrives first.
        if !preview && self.is_remote() {
            self.peek = self.start_video(t, true);
        }
        if !preview && self.dev.is_some() {
            self.feed = self.start_feed(t);
        }
    }

    /// The video is streamed from a player (Coach mode).
    fn is_remote(&self) -> bool {
        self.path.to_string_lossy().starts_with("http://")
    }

    /// Play / pause. At the end of the video, starts again from the beginning.
    pub fn toggle_pause(&mut self) {
        if self.ended {
            self.paused = false;
            self.seek(0.0);
            return;
        }
        if self.previewing {
            // Resuming after a preview: exact seek to the displayed frame.
            self.paused = false;
            self.seek(self.shown);
            return;
        }
        self.set_paused(!self.paused);
    }

    /// Pauses or resumes playback.
    pub fn set_paused(&mut self, paused: bool) {
        if paused == self.paused {
            return;
        }
        self.actions += 1;
        self.paused = paused;
        if paused {
            // Freeze the clock at the current position.
            self.clock_base = self.position();
            self.clock_start = None;
            if let Some(a) = &self.dev {
                a.hold.store(true, Ordering::SeqCst);
            }
            // Only a keyframe is on screen, no decoder is running: start one.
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

    /// Starts a video decoder at `t`. `preview`: a single frame, the nearest
    /// keyframe.
    fn start_video(&self, t: f64, preview: bool) -> Option<VideoDec> {
        let mut c = ffmpeg::command(&self.ff);
        c.args(["-hide_banner", "-loglevel", "error"]);
        if preview {
            // Nearest keyframe, a single thread: no waiting for the following
            // frames to output the first one.
            c.args(["-noaccurate_seek", "-threads", "1"]);
        } else {
            // No GPU decoding (an earlier version used it when possible):
            // its initialisation costs ~200 ms on every seek, and the CPU
            // easily keeps up at 60 fps.
        }
        input_args(&mut c, &self.path);
        c.arg("-ss").arg(format!("{t:.3}")).arg("-i").arg(&self.path).args(["-an", "-sn"]);
        // At >1x speed, thin the source frame rate so the pipe never has to
        // decode more than 60 real-time frames/s (smooth 2x/3x/4x playback).
        let out_fps = if self.speed > 1.0 && !preview && self.stretch <= 1.0 {
            (self.fps / self.speed).clamp(10.0, self.fps)
        } else {
            self.fps
        };
        if preview {
            c.args(["-frames:v", "1", "-vf"]).arg(format!("scale={}:{}:flags=fast_bilinear", self.w, self.h));
        } else if self.stretch > 1.0 {
            // Old video: frames are read without repeating those of the gaps,
            // like the sound, so that both stay aligned.
            c.args(["-fps_mode", "passthrough", "-vf"])
                .arg(format!("scale={}:{}:flags=bilinear", self.w, self.h));
        } else {
            // Constant frame rate: frame n is exactly at t + n / out_fps, which
            // is how the reader thread timestamps them (raw video carries none).
            c.arg("-vf").arg(format!("fps={out_fps:.4},scale={}:{}:flags=bilinear", self.w, self.h));
        }
        c.args(["-pix_fmt", "rgba", "-f", "rawvideo", "pipe:1"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = c.spawn().ok()?;
        ffmpeg::bind_to_app_lifetime(&child);
        let mut out = child.stdout.take()?;
        // A few frames of read-ahead; the pipe then blocks FFmpeg.
        let (tx, rx) = sync_channel::<Frame>(4);
        let done = Arc::new(AtomicBool::new(false));
        let done2 = done.clone();
        let (w, h) = (self.w as usize, self.h as usize);
        let frame_step = self.stretch / out_fps;
        std::thread::spawn(move || {
            let mut n: u64 = 0;
            let mut buf = vec![0u8; w * h * 4];
            loop {
                if out.read_exact(&mut buf).is_err() {
                    break;
                }
                // Conversion here, off the UI thread (alpha is always opaque).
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

    /// Starts the audio decoder at `t`, resampled by FFmpeg to the output
    /// device's rate and channel count.
    fn start_feed(&self, t: f64) -> Option<AudioFeed> {
        let a = self.dev.as_ref()?;
        let mut c = ffmpeg::command(&self.ff);
        c.args(["-hide_banner", "-loglevel", "error"]);
        input_args(&mut c, &self.path);
        c.arg("-ss")
            .arg(format!("{t:.3}"))
            .arg("-i")
            .arg(&self.path)
            .args(["-vn", "-sn"]);
        if let Some(af) = atempo_filter(self.speed) {
            c.args(["-af", &af]);
        }
        c.args(["-f", "f32le", "-ac"])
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
        let cap = a.rate as usize * a.ch / 2; // 0.5 s of read-ahead at most
        std::thread::spawn(move || {
            let mut buf = [0u8; 8192];
            // `carry` keeps the bytes of a sample split across two reads.
            let mut carry: Vec<u8> = Vec::new();
            while !s3.load(Ordering::Relaxed) {
                // Ring full: wait for the audio callback to consume.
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
                    // Checked under the lock: after a seek, nothing from the old stream.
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

    /// Puts a frame on screen (creates the texture the first time).
    fn upload(&mut self, ctx: &egui::Context, img: egui::ColorImage) {
        self.uploads += 1;
        match &mut self.tex {
            Some(t) => t.set(img, egui::TextureOptions::LINEAR),
            None => self.tex = Some(ctx.load_texture("player", img, egui::TextureOptions::LINEAR)),
        }
    }

    /// Next decoded frame, if one is available (never blocks).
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

    /// Advances playback. Call on every UI frame.
    pub fn update(&mut self, ctx: &egui::Context) {
        // 1. A seek is waiting for its burst to settle.
        if self.seek_due.is_some() {
            self.launch_due(false);
            ctx.request_repaint_after(Duration::from_millis(10));
            return;
        }
        if self.buffering && self.wait_audio {
            // Frame already displayed: only waiting for the sound.
            self.try_start_clock();
            ctx.request_repaint_after(Duration::from_millis(5));
            return;
        }
        // 2. Waiting for the first frame after a seek.
        if self.buffering {
            if let Some(img) = self.peek.as_ref().and_then(|p| p.rx.try_recv().ok()).map(|f| f.1) {
                // Keyframe while waiting for the exact frame (a player's video).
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
                    // Frame displayed; wait for a little sound before starting the clock.
                    self.buffering = true;
                    self.wait_audio = true;
                }
                self.try_start_clock();
                // Decoder finished without a frame: seek past the last frame.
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
        // 3. Normal playback: show the newest frame that is due, drop the
        // ones we are late for, keep the first future one as `pending`.
        self.sync_to_audio();
        let pos = self.position();
        let mut latest: Option<Frame> = None;
        while let Some(f) = self.next_frame() {
            // Due = within half a frame of the clock.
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
            // The clock may stop slightly before the nominal duration.
        if video_done && self.pending.is_none() && pos >= self.info.duration - 0.25 {
            self.ended = true;
            self.set_paused(true);
            self.clock_base = self.info.duration;
        }
        // Next frame: wake up just in time (the display already limits the rate).
        let next = self.pending.as_ref().map(|f| ((f.0 - pos) / self.effective_rate()).max(0.0)).unwrap_or(0.004);
        ctx.request_repaint_after(Duration::from_secs_f64(next.min(0.016)));
    }

    /// 50 ms of sound ready, sound finished (end of video) or 1.5 s of waiting.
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

    /// Starts the clock once a little sound is ready (or after 1.5 s without sound).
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

/// Opens the audio output (once per playback), in the device's own format.
/// The stream starts on hold (silence) until the clock starts.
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
            // Runs on cpal's real-time thread.
            move |data: &mut [f32], info: &cpal::OutputCallbackInfo| {
                if h2.load(Ordering::Relaxed) {
                    data.fill(0.0);
                    return;
                }
                // Latency = when this buffer will be heard minus now, capped
                // at 0.5 s against absurd driver values.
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
                    // Only real sound advances the clock, not the fallback silence.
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
            |e| eprintln!("audio playback: {e}"),
            None,
        )
        .ok()?;
    stream.play().ok()?;
    Some(AudioDev { _stream: stream, ring, hold, rate, ch, total, played, latency_us })
}

/// Manual latency benchmarks (ignored by default, need real files).
#[cfg(test)]
mod bench {
    use super::*;

    /// Waits for the exact frame after a seek; returns the delay (and prints,
    /// if there was one before, that of the first frame displayed).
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
            eprintln!("    keyframe at {f:?}, exact frame at {total:?}");
        }
        total
    }

    /// `CL_FFMPEG`, `CL_TEST_VIDEO`: player measurements, locally then on the
    /// coach side (proxy, simulated network: 40 ms round trip, 20 Mb/s).
    #[test]
    #[ignore = "benchmark, needs test files"]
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
            // Simulated network: 40 ms round trip, 20 Mb/s shared between requests.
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

    /// Runs the whole series of measurements on one source and prints them.
    fn measure(src: &str) {
        let ff = PathBuf::from(std::env::var("CL_FFMPEG").unwrap());
        let ctx = egui::Context::default();
        let t = Instant::now();
        let mut p = Player::open_probed(&ff, Path::new(src), "bench", crate::ffmpeg::probe(&ff, Path::new(src))).unwrap();
        let first = until_shown(&mut p, &ctx);
        eprintln!("open + 1st frame: {:?} ({}x{}, {:.0} fps, {:.1} s)", t.elapsed(), p.w, p.h, p.fps, p.duration());
        let _ = first;

        // 3 s of playback: frames displayed / expected.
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
        eprintln!("playback: {frames} frames in {played:.2} s of video ({:.1} fps, expected {:.0})", frames as f64 / played, p.fps);

        let d = p.duration();
        let mut exact = vec![];
        for target in [d * 0.5, d * 0.2, d * 0.8, d * 0.5 + 5.0, d - 0.3] {
            std::thread::sleep(SEEK_BURST);
            p.seek(target);
            exact.push(until_shown(&mut p, &ctx));
            assert!((p.shown - target).abs() < 0.1, "seek to {target:.2}, displayed {:.2}", p.shown);
        }
        eprintln!("exact seek (1st frame): {exact:?}");

        let mut prev = vec![];
        for target in [d * 0.3, d * 0.6, d * 0.9, d * 0.31] {
            std::thread::sleep(SEEK_BURST);
            p.preview(target);
            prev.push(until_shown(&mut p, &ctx));
        }
        eprintln!("drag preview: {prev:?}");

        std::thread::sleep(SEEK_BURST);
        p.seek(d * 0.5);
        until_shown(&mut p, &ctx);
        let before = p.shown;
        std::thread::sleep(SEEK_BURST);
        p.step(1);
        let st = until_shown(&mut p, &ctx);
        eprintln!("next frame: {st:?}, {:.4} → {:.4} s", before, p.shown);
        assert!(p.shown > before && p.shown - before < 0.05);

        // Key held down: 10 seeks in a burst = a single decode launched.
        for i in 0..10 {
            p.seek(d * 0.4 + i as f64);
            p.update(&ctx);
            std::thread::sleep(Duration::from_millis(30));
        }
        let burst = until_shown(&mut p, &ctx);
        eprintln!("burst of 10 seeks, final frame after: {burst:?} (at {:.2} s)", p.shown);
    }
}

#[cfg(test)]
mod speed_tests {
    use super::*;

    #[test]
    fn atempo_chains_cover_full_range() {
        assert_eq!(atempo_filter(1.0), None);
        assert_eq!(atempo_filter(0.5).as_deref(), Some("atempo=0.5000"));
        assert_eq!(atempo_filter(0.25).as_deref(), Some("atempo=0.5,atempo=0.5000"));
        assert_eq!(atempo_filter(2.0).as_deref(), Some("atempo=2.0000"));
        assert_eq!(atempo_filter(3.0).as_deref(), Some("atempo=2.0,atempo=1.5000"));
        assert_eq!(atempo_filter(4.0).as_deref(), Some("atempo=2.0,atempo=2.0000"));
    }
}
