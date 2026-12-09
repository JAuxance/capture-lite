//! Hover preview for a library card: a small, silent decode (480×270,
//! 15 frames/s) of a short excerpt of the video, with no probe and no sound.
//!
//! The app (`app.rs`) owns at most one `Preview` at a time and drops
//! it as soon as the mouse leaves the card. Each instance is one short-lived
//! FFmpeg process writing raw RGBA frames to a pipe; a reader thread turns
//! them into `egui::ColorImage`s and the UI thread paces them with `tick`.

use crate::ffmpeg;
use eframe::egui;
use std::io::Read;
use std::path::Path;
use std::process::{Child, Stdio};
use std::sync::mpsc::{sync_channel, Receiver, TryRecvError};
use std::time::{Duration, Instant};

/// Preview frame width in pixels. Small on purpose: the card is small and raw
/// RGBA frames go through a pipe, so every pixel costs CPU on the UI machine.
const W: usize = 480;
/// Preview frame height in pixels (16:9 with `W`).
const H: usize = 270;
/// Preview frame rate. Low enough to keep FFmpeg and texture uploads cheap,
/// high enough to read as motion.
const FPS: f32 = 15.0;
/// Length of the excerpt in seconds; the caller replays it in a loop.
pub const LOOP_SECS: f32 = 6.0;

/// One running hover preview: the FFmpeg process, the decoded-frame channel
/// and the texture currently on screen.
pub struct Preview {
    /// The FFmpeg process. `Option` so `Drop` can move it to a reaper thread.
    child: Option<Child>,
    /// Decoded frames coming from the reader thread (bounded, see `start`).
    rx: Receiver<egui::ColorImage>,
    /// Texture shown on the card; reused from one loop to the next.
    tex: Option<egui::TextureHandle>,
    /// When the first frame was shown: serves as the playback clock.
    started: Option<Instant>,
    /// Number of frames consumed from the channel so far.
    shown: u32,
    /// The excerpt is over (or FFmpeg stopped).
    pub done: bool,
}

impl Preview {
    /// Starts decoding `LOOP_SECS` seconds from `at`.
    /// `keep`: texture of the previous loop, left on screen while the new
    /// process spins up so the card does not flash back to the thumbnail.
    /// Returns `None` when FFmpeg cannot be spawned.
    pub fn start(ff: &Path, path: &Path, at: f64, keep: Option<egui::TextureHandle>) -> Option<Self> {
        let mut c = ffmpeg::command(ff);
        // `-noaccurate_seek` jumps to the nearest keyframe instead of decoding
        // up to the exact timestamp: the preview starts much sooner and the
        // exact position does not matter here. One thread keeps a hover from
        // stealing CPU from a recording in progress.
        c.args(["-hide_banner", "-loglevel", "error", "-noaccurate_seek", "-threads", "1"]);
        ffmpeg::remote_input_args(&mut c, path);
        c.arg("-ss").arg(format!("{at:.3}")).arg("-i").arg(path);
        c.arg("-t").arg(format!("{LOOP_SECS}")).args(["-an", "-sn", "-vf"]);
        // Scale to cover then crop, so any aspect ratio fills the 16:9 card.
        c.arg(format!("fps={FPS},scale={W}:{H}:force_original_aspect_ratio=increase:flags=fast_bilinear,crop={W}:{H}"));
        c.args(["-pix_fmt", "rgba", "-f", "rawvideo", "pipe:1"]);
        c.stdout(Stdio::piped()).stderr(Stdio::null());
        let mut child = c.spawn().ok()?;
        // Tie FFmpeg to our process: if the app dies, the child dies with it.
        ffmpeg::bind_to_app_lifetime(&child);
        let mut out = child.stdout.take()?;
        // Small bounded channel: when the UI falls behind, the reader blocks,
        // the pipe fills up and FFmpeg itself is throttled (no memory growth).
        let (tx, rx) = sync_channel::<egui::ColorImage>(3);
        std::thread::spawn(move || {
            let mut buf = vec![0u8; W * H * 4];
                // The receiver is gone when the preview was dropped: stop reading.
            while out.read_exact(&mut buf).is_ok() {
                if tx.send(egui::ColorImage::from_rgba_premultiplied([W, H], &buf)).is_err() {
                    break;
                }
            }
        });
        Some(Self { child: Some(child), rx, tex: keep, started: None, shown: 0, done: false })
    }

    /// Advances the preview; returns the texture to draw (none until a first
    /// frame has been decoded). Call once per UI frame while the card is hovered.
    pub fn tick(&mut self, ctx: &egui::Context) -> Option<egui::TextureId> {
        // Index of the frame that should be visible by now. Before the first
        // frame the clock has not started, so only frame 0 is due.
        let due = self.started.map_or(0, |s| (s.elapsed().as_secs_f32() * FPS) as u32);
        let mut last = None;
        // Drop late frames: only the newest due one is uploaded to the GPU.
        while self.shown <= due {
            match self.rx.try_recv() {
                Ok(img) => {
                    last = Some(img);
                    self.shown += 1;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.done = true;
                    break;
                }
            }
        }
        if let Some(img) = last {
            // The clock starts at the first frame actually shown, so FFmpeg's
            // start-up time does not eat into the excerpt.
            self.started.get_or_insert_with(Instant::now);
            match &mut self.tex {
                Some(t) => t.set(img, egui::TextureOptions::LINEAR),
                None => self.tex = Some(ctx.load_texture("preview", img, egui::TextureOptions::LINEAR)),
            }
        }
        // Poll quickly (30 ms) while waiting for the first frame, then once
        // per preview frame.
        ctx.request_repaint_after(Duration::from_millis(if self.started.is_some() { 1000 / FPS as u64 } else { 30 }));
        self.tex.as_ref().map(|t| t.id())
    }

    /// Progress through the loop (0 to 1).
    pub fn progress(&self) -> f32 {
        (self.shown as f32 / (FPS * LOOP_SECS)).clamp(0.0, 1.0)
    }

    /// Hands the texture over for the next loop (see `keep` in `start`).
    pub fn take_texture(&mut self) -> Option<egui::TextureHandle> {
        self.tex.take()
    }
}

impl Drop for Preview {
    fn drop(&mut self) {
        // Stop off the UI thread: waiting for FFmpeg must not freeze the app.
        if let Some(mut child) = self.child.take() {
            std::thread::spawn(move || {
                let _ = child.kill();
                let _ = child.wait();
            });
        }
    }
}
