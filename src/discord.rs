//! "Discord" export: re-encodes a video (or an excerpt) to H.264 + AAC so it
//! fits under Discord's upload limit, then copies it to the clipboard so it
//! can be pasted straight into a conversation.
//!
//! [`plan`] turns a size target into encoding settings, [`args`] builds the
//! FFmpeg command line and [`start`] runs it on a background thread.

use crate::ffmpeg;
use crate::i18n::{tr, trf};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

/// Audio bitrate (stereo AAC).
pub const AUDIO_KBPS: u32 = 96;
/// Below this the picture is no longer watchable: the export is refused.
pub const MIN_VIDEO_KBPS: u32 = 250;
/// Margin for the MP4 header and the encoder's bitrate deviations.
const MARGIN: f64 = 0.93;
/// Beyond this, more bitrate brings nothing visible for a clip.
const MAX_VIDEO_KBPS: u32 = 12_000;

/// Encoding settings chosen for an export.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Plan {
    /// Output height in pixels (always even).
    pub height: u32,
    /// Output frame rate.
    pub fps: u32,
    /// Video bitrate in kbps.
    pub video_kbps: u32,
    /// Whether an audio track is kept.
    pub audio: bool,
}

/// Export settings to fit under `target_mb` MB (10⁶ bytes):
/// bitrate = size × 0.93 × 8 / duration − audio, then resolution and frame
/// rate according to the bitrate, never exceeding those of the source.
/// `Err(n)`: too long, an excerpt shorter than `n` seconds is needed.
pub fn plan(target_mb: u32, duration: f64, src_height: u32, src_fps: f64, audio: bool) -> Result<Plan, u32> {
    let audio_kbps = if audio { AUDIO_KBPS } else { 0 };
    // Total kilobits available for the whole file.
    let budget_kbps = target_mb as f64 * 1e6 * MARGIN * 8.0 / 1000.0;
    // Longest duration that still leaves the minimum video bitrate.
    let max_secs = (budget_kbps / (MIN_VIDEO_KBPS + audio_kbps) as f64).floor() as u32;
    if !duration.is_finite() || duration <= 0.0 {
        return Err(max_secs);
    }
    let total = budget_kbps / duration;
    let video = total - audio_kbps as f64;
    if video < MIN_VIDEO_KBPS as f64 {
        return Err(max_secs);
    }
    let video = (video as u32).min(MAX_VIDEO_KBPS);
    // A sharp small picture looks better than a blocky large one: the
    // resolution and frame rate step down with the available bitrate.
    let (height, fps) = match video {
        v if v >= 4500 => (1080, 60),
        v if v >= 2500 => (720, 60),
        v if v >= 1200 => (720, 30),
        _ => (480, 30),
    };
    // Unknown source values (0, NaN) are treated as "no constraint".
    let height = if src_height > 0 { height.min(src_height) } else { height };
    let src_fps = if src_fps.is_finite() && src_fps >= 1.0 { src_fps.round() as u32 } else { 60 };
    // H.264 with 4:2:0 chroma needs even dimensions: clear the lowest bit.
    Ok(Plan { height: height & !1, fps: fps.min(src_fps), video_kbps: video, audio })
}

/// Encoding options for a file meant to be shared (quality before speed).
fn export_opts(enc: &str) -> Vec<&'static str> {
    // Each hardware encoder has its own option names (FFmpeg arguments: data).
    match enc {
        "h264_nvenc" => vec!["-preset", "p5", "-tune", "hq", "-rc", "vbr", "-multipass", "qres"],
        "h264_amf" => vec!["-quality", "quality", "-rc", "vbr_peak"],
        "h264_qsv" => vec!["-preset", "medium"],
        _ => vec!["-preset", "veryfast"],
    }
}

/// FFmpeg arguments for the export (without the path to FFmpeg).
pub fn args(src: &Path, range: Option<(f64, f64)>, p: &Plan, enc: &str, out: &Path) -> Vec<String> {
    // "-progress pipe:1" makes FFmpeg print machine-readable progress on
    // stdout, which `ffmpeg::run_progress` parses.
    let mut a: Vec<String> = ["-y", "-hide_banner", "-loglevel", "error", "-nostats", "-progress", "pipe:1"].map(String::from).to_vec();
    // "-ss" before "-i" seeks in the input (fast) instead of decoding from the start.
    if let Some((start, _)) = range {
        a.extend(["-ss".into(), format!("{start:.3}")]);
    }
    a.extend(["-i".into(), src.to_string_lossy().into_owned()]);
    if let Some((start, end)) = range {
        a.extend(["-t".into(), format!("{:.3}", (end - start).max(0.1))]);
    }
    a.extend(["-map", "0:v:0"].map(String::from));
    if p.audio {
        // The '?' makes the audio stream optional: no error if the source has none.
        a.extend(["-map", "0:a:0?"].map(String::from));
    }
    a.extend([
        "-vf".into(),
        // scale=-2 keeps the aspect ratio with an even width.
        format!("scale=-2:{}:flags=bicubic,fps={},format={}", p.height, p.fps, ffmpeg::pix_fmt(enc)),
        "-c:v".into(),
        enc.into(),
    ]);
    a.extend(export_opts(enc).into_iter().map(String::from));
    let k = format!("{}k", p.video_kbps);
    // maxrate = bitrate with a one-second buffer: the file size stays
    // predictable. A keyframe every 2 seconds keeps seeking responsive.
    a.extend(["-b:v".into(), k.clone(), "-maxrate".into(), k.clone(), "-bufsize".into(), k, "-g".into(), (p.fps * 2).to_string()]);
    // Not passed to QSV, which is left to pick its own profile.
    if enc != "h264_qsv" {
        a.extend(["-profile:v", "high"].map(String::from));
    }
    if p.audio {
        a.extend(["-c:a".into(), "aac".into(), "-b:a".into(), format!("{AUDIO_KBPS}k"), "-ac".into(), "2".into()]);
    } else {
        a.push("-an".into());
    }
    // No subtitles or data streams; "+faststart" moves the index to the
    // front so Discord can play the file while it downloads.
    a.extend(["-sn", "-dn", "-movflags", "+faststart"].map(String::from));
    a.push(out.to_string_lossy().into_owned());
    a
}

/// Export in progress, shared with the UI.
pub struct Job {
    /// Progress in thousandths (0..=1000).
    pub progress: AtomicU32,
    /// Set by the UI to ask the export to stop.
    pub cancel: AtomicBool,
    /// File created and whether it could be copied to the clipboard.
    /// `None` while the export is still running.
    pub result: Mutex<Option<Result<(PathBuf, bool), String>>>,
}

/// Parameters of an export to run in the background.
pub struct Request {
    /// Path to ffmpeg.exe.
    pub ff: PathBuf,
    /// Source video.
    pub src: PathBuf,
    /// Excerpt (start, end) in seconds, otherwise the whole video.
    pub range: Option<(f64, f64)>,
    /// Encoding settings computed by [`plan`].
    pub plan: Plan,
    /// Size limit in MB (10⁶ bytes).
    pub target_mb: u32,
    /// "Encoder" setting: its H.264 variant is chosen in the thread
    /// (detection can take a second).
    pub encoder: String,
    /// Folder where the exported file is written.
    pub out_dir: PathBuf,
    /// File name without extension.
    pub name: String,
}

/// Starts the export in the background and returns the handle the UI polls.
/// `ctx` is repainted when the export ends.
pub fn start(req: Request, ctx: eframe::egui::Context) -> Arc<Job> {
    let job = Arc::new(Job { progress: AtomicU32::new(0), cancel: AtomicBool::new(false), result: Mutex::new(None) });
    let j = job.clone();
    std::thread::spawn(move || {
        let res = run(&req, &j);
        *j.result.lock().unwrap() = Some(res);
        ctx.request_repaint();
    });
    job
}

/// Runs the export on the current thread. Returns the file and whether it
/// was copied to the clipboard.
fn run(req: &Request, job: &Job) -> Result<(PathBuf, bool), String> {
    let Request { ff, src, range, out_dir, name, .. } = req;
    let range = *range;
    let enc = &ffmpeg::h264_encoder(ff, &req.encoder);
    std::fs::create_dir_all(out_dir).map_err(|e| trf("Discord folder: {e}", &[("e", &e)]))?;
    let out = crate::util::unique_path(out_dir, name, "mp4");
    // The duration only scales the progress bar; 0 if the probe fails.
    let duration = match range {
        Some((a, b)) => b - a,
        None => ffmpeg::probe(ff, src).map(|i| i.duration).unwrap_or(0.0),
    };
    let limit = req.target_mb as f64 * 1e6;
    let mut plan = req.plan;
    // Two attempts: if the encoder overshot the target, retry 15 % lower.
    for attempt in 0..2 {
        let mut cmd = ffmpeg::command(ff);
        cmd.args(args(src, range, &plan, enc, &out));
        let stop = || job.cancel.load(Ordering::Relaxed);
        if let Err(e) = ffmpeg::run_progress(cmd, duration, &job.progress, &stop) {
            // Never leave a partial file behind (failure or cancellation).
            let _ = std::fs::remove_file(&out);
            return Err(e);
        }
        let size = std::fs::metadata(&out).map(|m| m.len()).unwrap_or(0);
        if size == 0 {
            let _ = std::fs::remove_file(&out);
            return Err(tr("Empty file").into());
        }
        if attempt == 0 && size as f64 > limit {
            plan.video_kbps = (plan.video_kbps as f64 * 0.85) as u32;
            // If lowering would make it unwatchable, keep the first result.
            if plan.video_kbps >= MIN_VIDEO_KBPS {
                continue;
            }
        }
        break;
    }
    // A clipboard failure is not an export failure: the file exists and the
    // UI just tells the user where it is.
    let copied = crate::clipboard::copy_file(&out).is_ok();
    Ok((out, copied))
}

/// Safe file name built from the display name of a video.
pub fn file_name(display: &str) -> String {
    // Characters Windows forbids in file names become dashes; the length is
    // capped so the full path stays short.
    let clean: String = display
        .chars()
        .map(|c| if c.is_control() || r#"<>:"/\|?*"#.contains(c) { '-' } else { c })
        .take(60)
        .collect();
    // Windows also refuses names ending with a dot or a space.
    let clean = clean.trim().trim_end_matches('.').trim();
    if clean.is_empty() { "Video · Discord".into() } else { format!("{clean} · Discord") }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Real-world check: CL_FFMPEG=path to ffmpeg.exe, CL_SRC=test video.
    #[test]
    #[ignore]
    fn real_export() {
        let (Ok(ff), Ok(src)) = (std::env::var("CL_FFMPEG"), std::env::var("CL_SRC")) else { return };
        let (ff, src) = (PathBuf::from(ff), PathBuf::from(src));
        let info = ffmpeg::probe(&ff, &src).unwrap();
        let out_dir = std::env::temp_dir().join("cl-discord-test");
        for (mb, range) in [(10, None), (20, None), (10, Some((2.0, 7.0)))] {
            let d = range.map(|(a, b): (f64, f64)| b - a).unwrap_or(info.duration);
            let plan = plan(mb, d, info.height, info.fps, info.has_audio).unwrap();
            let req = Request { ff: ff.clone(), src: src.clone(), range, plan, target_mb: mb, encoder: "auto".into(), out_dir: out_dir.clone(), name: format!("t{mb}"), };
            let job = Job { progress: AtomicU32::new(0), cancel: AtomicBool::new(false), result: Mutex::new(None) };
            let t = std::time::Instant::now();
            let (out, copied) = run(&req, &job).unwrap();
            let size = std::fs::metadata(&out).unwrap().len();
            let n = ffmpeg::probe(&ff, &out).unwrap();
            println!("{mb} MB {range:?}: {plan:?} -> {size} bytes, {:.2} s, {}p {} {:.0} fps, clipboard {copied}, {:.1} s", n.duration, n.height, n.codec, n.fps, t.elapsed().as_secs_f64());
            assert!(size as f64 <= mb as f64 * 1e6);
            assert_eq!(n.codec, "h264");
            let _ = std::fs::remove_file(&out);
        }
        // Cancellation.
        let plan = plan(10, info.duration, info.height, info.fps, info.has_audio).unwrap();
        let req = Request { ff, src, range: None, plan, target_mb: 10, encoder: "auto".into(), out_dir, name: "cancel".into() };
        let job = Job { progress: AtomicU32::new(0), cancel: AtomicBool::new(true), result: Mutex::new(None) };
        assert_eq!(run(&req, &job).unwrap_err(), ffmpeg::STOPPED);
    }

    #[test]
    fn names() {
        assert_eq!(file_name("Ranked: 12/3"), "Ranked- 12-3 · Discord");
        assert_eq!(file_name(" .. "), "Video · Discord");
    }

    #[test]
    fn short_clip_full_quality() {
        // 10 s under 10 MB: 7,440 − 96 = 7,344 kb/s, 1080p60.
        let p = plan(10, 10.0, 1440, 60.0, true).unwrap();
        assert_eq!(p, Plan { height: 1080, fps: 60, video_kbps: 7344, audio: true });
    }

    #[test]
    fn resolution_follows_bitrate() {
        assert_eq!(plan(10, 25.0, 1080, 60.0, true).unwrap().height, 720); // 2,880 kb/s
        let p = plan(10, 45.0, 1080, 60.0, true).unwrap(); // 1,557 kb/s
        assert_eq!((p.height, p.fps), (720, 30));
        let p = plan(10, 120.0, 1080, 60.0, true).unwrap(); // 524 kb/s
        assert_eq!((p.height, p.fps), (480, 30));
        // 20 MB: twice the headroom.
        assert_eq!(plan(20, 45.0, 1080, 60.0, true).unwrap().height, 720);
        assert_eq!(plan(20, 45.0, 1080, 60.0, true).unwrap().fps, 60);
    }

    #[test]
    fn never_above_source() {
        let p = plan(20, 5.0, 720, 30.0, true).unwrap();
        assert_eq!((p.height, p.fps), (720, 30));
        assert_eq!(p.video_kbps, MAX_VIDEO_KBPS);
    }

    #[test]
    fn too_long() {
        // 10 MB: 74,400 kb ÷ 346 kb/s = 215 s at most.
        assert_eq!(plan(10, 300.0, 1080, 60.0, true), Err(215));
        assert!(plan(10, 214.0, 1080, 60.0, true).is_ok());
        assert_eq!(plan(20, 1000.0, 1080, 60.0, false), Err(595));
        assert!(plan(10, 0.0, 1080, 60.0, true).is_err());
    }

    #[test]
    fn ffmpeg_args() {
        let p = plan(10, 10.0, 1080, 60.0, true).unwrap();
        let a = args(Path::new("in.mp4"), Some((5.0, 15.0)), &p, "h264_nvenc", Path::new("out.mp4"));
        let s = a.join(" ");
        assert!(s.contains("-ss 5.000 -i in.mp4 -t 10.000"));
        assert!(s.contains("scale=-2:1080:flags=bicubic,fps=60,format=yuv420p"));
        assert!(s.contains("-b:v 7344k -maxrate 7344k"));
        assert!(s.contains("-c:a aac -b:a 96k"));
        assert!(s.ends_with("out.mp4"));
    }
}
