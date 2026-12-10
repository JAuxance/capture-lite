//! Everything that goes through FFmpeg: locating the binary, probing which
//! encoders really work, probing files, concatenation, trimming, thumbnails
//! and progress-tracked re-encodes.
//!
//! FFmpeg is always run as a separate process (never linked): the recorder,
//! the library, the export and the "slim" background re-encoder all build
//! their command lines on top of the helpers here. Everything FFmpeg tells us
//! is parsed from its stderr / `-progress` output, which is why several
//! string constants below are FFmpeg output fragments, not UI text.

use crate::i18n::{tr, trf};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

/// Prevents Windows from opening a console window for a child process
/// (the app is a GUI app; every FFmpeg run would otherwise flash a terminal).
pub fn no_window(cmd: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    cmd
}

/// Attaches a child process to a "kill on close" Job Object: if the app
/// crashes or is killed, Windows terminates FFmpeg too.
#[cfg(windows)]
pub fn bind_to_app_lifetime(child: &std::process::Child) {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::JobObjects::*;
    // One job for the whole app, created on first use. Stored as usize
    // because a raw HANDLE is not Sync; 0 means the job could not be created.
    static JOB: OnceLock<usize> = OnceLock::new();
    let job = *JOB.get_or_init(|| unsafe {
        let h = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if h.is_null() {
            return 0;
        }
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        SetInformationJobObject(
            h,
            JobObjectExtendedLimitInformation,
            &info as *const _ as *const core::ffi::c_void,
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        );
        h as usize
    });
    // The job handle is never closed on purpose: Windows closes it when our
    // process ends, which is exactly what triggers the kill.
    if job != 0 {
        unsafe {
            AssignProcessToJobObject(job as _, child.as_raw_handle() as _);
        }
    }
}

/// Non-Windows stub: no Job Objects.
#[cfg(not(windows))]
pub fn bind_to_app_lifetime(_child: &std::process::Child) {}

/// Base FFmpeg command: no console window, no stdin (FFmpeg would otherwise
/// read keys from it and could stall or react to stray input).
pub fn command(ffmpeg: &Path) -> Command {
    let mut c = Command::new(ffmpeg);
    no_window(&mut c);
    c.stdin(Stdio::null());
    c
}

/// True if `p` is an executable that answers `-version` successfully.
pub fn works(p: &Path) -> bool {
    let mut c = Command::new(p);
    no_window(&mut c);
    c.arg("-version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Finds a working FFmpeg. Order: the path chosen in settings, next to our
/// executable (where the installer puts it), then PATH.
pub fn find_ffmpeg(custom: &str) -> Option<PathBuf> {
    let mut candidates = file_candidates(custom);
    candidates.push(PathBuf::from("ffmpeg"));
    candidates.into_iter().find(|p| works(p))
}

/// The path chosen in settings, then the copies next to our executable.
fn file_candidates(custom: &str) -> Vec<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if !custom.trim().is_empty() {
        candidates.push(PathBuf::from(custom.trim()));
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("ffmpeg.exe"));
            candidates.push(dir.join("ffmpeg").join("ffmpeg.exe"));
        }
    }
    candidates
}

/// Startup version of `find_ffmpeg`: the first candidate that exists as a
/// file, without running it, so the window opens without waiting for FFmpeg.
/// The caller must confirm it later with `works` (off the UI thread). Only
/// when no file is found does it fall back to the full search (PATH lookup).
pub fn locate_ffmpeg(custom: &str) -> Option<PathBuf> {
    file_candidates(custom).into_iter().find(|p| p.is_file()).or_else(|| find_ffmpeg(custom))
}

/// Last `lines` non-empty lines of FFmpeg's stderr: that is where the actual
/// error is, after the banner and stream dumps.
fn tail(bytes: &[u8], lines: usize) -> String {
    let s = String::from_utf8_lossy(bytes);
    let v: Vec<&str> = s.lines().filter(|l| !l.trim().is_empty()).collect();
    v[v.len().saturating_sub(lines)..].join("\n")
}

/// Runs FFmpeg to completion; on failure returns the end of its stderr.
fn run(mut cmd: Command) -> Result<(), String> {
    let out = cmd
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| trf("Could not start FFmpeg: {e}", &[("e", &e)]))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(tail(&out.stderr, 4))
    }
}

// ---------- Encoders ----------

/// H.264 encoders, from best to safest (the last one is software).
pub const ENCODER_ORDER: [&str; 4] = ["h264_nvenc", "h264_amf", "h264_qsv", "libx264"];
/// Hardware HEVC encoders usable for recording. `libx265` is too heavy to
/// record while playing: it is only used for slimming (see `slim`).
pub const HEVC_ORDER: [&str; 3] = ["hevc_nvenc", "hevc_amf", "hevc_qsv"];
/// Hardware AV1 encoders (only for slimming old games).
pub const AV1_ORDER: [&str; 3] = ["av1_nvenc", "av1_amf", "av1_qsv"];
/// Recording: always the best hardware encoder, in HEVC when available.
pub const RECORD_ENCODER: &str = "auto";
/// Codec requested for recording (falls back to H.264, see `pick_encoder`).
pub const RECORD_CODEC: &str = "hevc";

/// Display name of an encoder. The "Encoder" setting designates the graphics
/// card; the codec is chosen separately.
pub fn encoder_label(name: &str) -> &'static str {
    match name {
        "h264_nvenc" => "NVIDIA NVENC",
        "h264_amf" => "AMD AMF",
        "h264_qsv" => "Intel Quick Sync",
        "libx264" => tr("CPU (H.264 only)"),
        "hevc_nvenc" => "NVIDIA NVENC (HEVC)",
        "hevc_amf" => "AMD AMF (HEVC)",
        "hevc_qsv" => "Intel Quick Sync (HEVC)",
        "libx265" => "CPU (HEVC)",
        "av1_nvenc" => "NVIDIA NVENC (AV1)",
        "av1_amf" => "AMD AMF (AV1)",
        "av1_qsv" => "Intel Quick Sync (AV1)",
        "auto" => tr("Automatic"),
        _ => tr("Unknown"),
    }
}

/// True for any HEVC encoder, hardware or software.
pub fn is_hevc(encoder: &str) -> bool {
    encoder.starts_with("hevc_") || encoder == "libx265"
}

/// Pixel format to feed the encoder: Quick Sync wants NV12, the others take
/// planar 4:2:0.
pub fn pix_fmt(encoder: &str) -> &'static str {
    if encoder.ends_with("_qsv") { "nv12" } else { "yuv420p" }
}

/// Encoder-specific FFmpeg options for recording.
pub fn encoder_opts(encoder: &str) -> Vec<&'static str> {
    // Settings balanced between quality and load for recording while playing.
    match encoder {
        "h264_nvenc" | "hevc_nvenc" => vec!["-preset", "p4", "-tune", "hq", "-rc", "cbr"],
        "h264_amf" | "hevc_amf" => vec!["-quality", "balanced", "-rc", "cbr"],
        "h264_qsv" | "hevc_qsv" => vec!["-preset", "faster"],
        "libx265" => vec!["-preset", "fast", "-x265-params", "log-level=error"],
        // libx264: fastest usable preset; no scene-cut keyframes so the
        // keyframe cadence stays regular (segments and trimming rely on it).
        _ => vec!["-preset", "superfast", "-sc_threshold", "0"],
    }
}

/// Working H.264 encoders, detected once per run.
static ENCODERS: OnceLock<Vec<String>> = OnceLock::new();
/// Hardware (HEVC, AV1) encoders that really work.
static EXTRA: OnceLock<(Vec<String>, Vec<String>)> = OnceLock::new();
/// Whether `libx265` works, detected on demand.
static X265: OnceLock<bool> = OnceLock::new();

/// Encodes five black 720p frames with `enc` to see whether it really works
/// on this machine (driver present, GPU supports it, session limit not hit).
fn encoder_works(ffmpeg: &Path, enc: &str) -> bool {
    let mut c = command(ffmpeg);
    c.args(["-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i"])
        .arg("color=c=black:s=1280x720:r=30")
        .args(["-frames:v", "5", "-pix_fmt", pix_fmt(enc), "-c:v", enc, "-f", "null", "-"]);
    run(c).is_ok()
}

/// Filters `list` down to the encoders that pass `encoder_works`, keeping order.
fn working(ffmpeg: &Path, list: &[&str]) -> Vec<String> {
    list.iter().filter(|e| encoder_works(ffmpeg, e)).map(|s| s.to_string()).collect()
}

/// Actually tests each hardware encoder (a listed encoder is not necessarily usable).
/// Returns the H.264 encoders; HEVC and AV1 are detected along the way.
/// Slow (several FFmpeg runs) the first time, cached afterwards.
pub fn detect_encoders(ffmpeg: &Path) -> &'static Vec<String> {
    let h264 = ENCODERS.get_or_init(|| working(ffmpeg, &ENCODER_ORDER));
    detect_extra(ffmpeg);
    h264
}

/// Detects the hardware HEVC and AV1 encoders once.
fn detect_extra(ffmpeg: &Path) -> &'static (Vec<String>, Vec<String>) {
    EXTRA.get_or_init(|| (working(ffmpeg, &HEVC_ORDER), working(ffmpeg, &AV1_ORDER)))
}

/// Working hardware HEVC encoders (runs the detection if needed).
pub fn detect_hevc(ffmpeg: &Path) -> &'static Vec<String> {
    &detect_extra(ffmpeg).0
}

/// Working hardware AV1 encoders (runs the detection if needed).
pub fn detect_av1(ffmpeg: &Path) -> &'static Vec<String> {
    &detect_extra(ffmpeg).1
}

/// `libx265` is usable (last resort for slimming, tested on demand).
pub fn has_x265(ffmpeg: &Path) -> bool {
    *X265.get_or_init(|| encoder_works(ffmpeg, "libx265"))
}

/// Working H.264 encoders if the detection has already run (never blocks).
pub fn cached_encoders() -> Option<&'static Vec<String>> {
    ENCODERS.get()
}

/// Detected hardware HEVC encoders (None: detection not done yet).
pub fn cached_hevc() -> Option<&'static Vec<String>> {
    EXTRA.get().map(|e| &e.0)
}

/// Picks the encoder for a given codec, with no side effect.
/// `choice`: the "Encoder" setting ("auto" or an H.264 encoder, which then
/// designates the card). For HEVC the same card is kept; "auto" takes the best
/// HEVC. With no usable HEVC, falls back to H.264.
pub fn pick_encoder(choice: &str, codec: &str, h264: &[String], hevc: &[String]) -> String {
    let auto = choice.is_empty() || choice == "auto";
    // Old setting value or an HEVC encoder typed in directly: map it back to the card.
    let h264_choice = match choice.strip_prefix("hevc_") {
        Some(v) => format!("h264_{v}"),
        None if choice == "libx265" => "libx264".into(),
        None => choice.to_string(),
    };
    let h264_pick = if auto { h264.first().cloned().unwrap_or_else(|| "libx264".into()) } else { h264_choice };
    if codec != "hevc" {
        return h264_pick;
    }
    // Same vendor suffix (nvenc/amf/qsv) in HEVC, if that card supports it.
    if let Some(v) = h264_pick.strip_prefix("h264_").map(|v| format!("hevc_{v}")) {
        if hevc.contains(&v) {
            return v;
        }
    }
    match hevc.first() {
        Some(v) if auto => v.clone(),
        _ => h264_pick,
    }
}

/// Recording encoder for the requested codec. The boolean reports a fallback
/// to H.264 for lack of a usable HEVC encoder.
pub fn resolve_encoder_for(ffmpeg: &Path, choice: &str, codec: &str) -> (String, bool) {
    let enc = pick_encoder(choice, codec, detect_encoders(ffmpeg), detect_hevc(ffmpeg));
    let fell_back = codec == "hevc" && !is_hevc(&enc);
    (enc, fell_back)
}

/// HEVC variant of the displayed encoder when the HEVC codec is chosen (for
/// the settings estimate, from the detections already made; never blocks).
pub fn with_codec(enc: &str, codec: &str) -> String {
    if codec != "hevc" || is_hevc(enc) {
        return enc.to_string();
    }
    match cached_hevc() {
        Some(hevc) => pick_encoder(enc, codec, &[], hevc),
        None => enc.to_string(),
    }
}

/// H.264 variant of the chosen encoder (export for Discord: HEVC plays badly there).
pub fn h264_encoder(ffmpeg: &Path, choice: &str) -> String {
    let list = detect_encoders(ffmpeg);
    let h264 = pick_encoder(choice, "h264", list, &[]);
    if h264 == "libx264" || list.contains(&h264) { h264 } else { list.first().cloned().unwrap_or_else(|| "libx264".into()) }
}

/// Chosen encoder, without triggering a detection (for display).
pub fn resolved_encoder_cached(choice: &str) -> Option<String> {
    if choice != "auto" && !choice.is_empty() {
        return Some(choice.to_string());
    }
    cached_encoders().and_then(|l| l.first().cloned())
}

/// 100 % GPU capture: the `ddagrab` textures go straight to NVENC, with no
/// copy to the CPU and no scaling (so the video is at native resolution).
/// `scale_d3d11` does not work on these textures with the bundled FFmpeg,
/// hence no resizing. AMF also accepts D3D11 but has not been verified: it
/// keeps the CPU path. `hevc_nvenc` accepts the same textures (verified with
/// the bundled FFmpeg).
pub fn gpu_direct(capture_dda: bool, encoder: &str) -> bool {
    capture_dda && (encoder == "h264_nvenc" || encoder == "hevc_nvenc")
}

/// Native size of each monitor, by `ddagrab` output index.
static SCREENS: OnceLock<std::sync::Mutex<std::collections::HashMap<u32, (u32, u32)>>> = OnceLock::new();

/// Native size of screen `output_idx` as `ddagrab` sees it (cached).
/// Costs one short FFmpeg run the first time.
pub fn screen_size(ffmpeg: &Path, monitor: u32) -> Option<(u32, u32)> {
    let cache = SCREENS.get_or_init(Default::default);
    if let Some(s) = cache.lock().unwrap().get(&monitor) {
        return Some(*s);
    }
    // Grab a single frame to nowhere and read the size FFmpeg prints for the stream.
    let mut c = command(ffmpeg);
    c.args(["-hide_banner", "-f", "lavfi", "-i"])
        .arg(format!("ddagrab=output_idx={monitor}:framerate=5"))
        .args(["-frames:v", "1", "-f", "null", "-"]);
    let out = c.stdout(Stdio::null()).stderr(Stdio::piped()).output().ok()?;
    let s = String::from_utf8_lossy(&out.stderr);
    // FFmpeg output, parsed: e.g. "Stream #0:0: Video: wrapped_avframe, d3d11(…), 2560x1440, …".
    let line = s.lines().find(|l| l.contains(" Video: "))?;
    let size = line.split([',', ' ', '(', ')']).find_map(|tok| {
        let (w, h) = tok.split_once('x')?;
        let (w, h) = (w.parse::<u32>().ok()?, h.parse::<u32>().ok()?);
        (w > 0 && h > 0).then_some((w, h)) // rules out "0x1234…" (hex addresses)
    })?;
    cache.lock().unwrap().insert(monitor, size);
    Some(size)
}

/// Monitor size if `screen_size` already measured it (never blocks).
pub fn cached_screen_size(monitor: u32) -> Option<(u32, u32)> {
    SCREENS.get()?.lock().unwrap().get(&monitor).copied()
}

// ---------- Probing ----------

/// What `probe` could read about a media file.
#[derive(Clone, Debug, Default)]
pub struct Probe {
    /// Duration in seconds.
    pub duration: f64,
    /// Video width in pixels (0 if there is no video stream).
    pub width: u32,
    /// Video height in pixels.
    pub height: u32,
    /// Average frame rate; 30 when FFmpeg does not print one.
    pub fps: f64,
    /// Nominal frame rate (`tbr`), 0 if unknown.
    pub nominal_fps: f64,
    /// The file has at least one audio stream.
    pub has_audio: bool,
    /// Video codec as FFmpeg writes it ("h264", "hevc", "av1"…).
    pub codec: String,
}

/// Video served by a player (Coach mode): its content is not trusted.
/// Only the MP4 demuxer and the HTTP protocol are allowed, so that a forged
/// playlist or "concat" cannot make FFmpeg read a local file or another
/// address (M5).
pub fn remote_input_args(c: &mut Command, path: &Path) {
    if path.to_string_lossy().starts_with("http://") {
        c.args(["-protocol_whitelist", "http,tcp", "-f", "mp4"]);
    }
}

/// Reads duration, resolution, frame rate and audio presence from `ffmpeg -i`.
/// (No ffprobe is shipped: FFmpeg exits with an error because no output is
/// given, but prints the stream description first.)
pub fn probe(ffmpeg: &Path, file: &Path) -> Option<Probe> {
    let mut c = command(ffmpeg);
    c.arg("-hide_banner");
    remote_input_args(&mut c, file);
    c.arg("-i").arg(file);
    let out = c.stdout(Stdio::null()).stderr(Stdio::piped()).output().ok()?;
    let s = String::from_utf8_lossy(&out.stderr);
    // Everything below parses FFmpeg's English stderr, e.g.
    //   Duration: 00:12:34.56, start: …
    //   Stream #0:0: Video: hevc (Main), yuv420p, 1920x1080, 60 fps, 60 tbr, …
    let mut p = Probe { fps: 30.0, ..Default::default() };
    let i = s.find("Duration: ")?;
    let t = s[i + 10..].split(',').next()?.trim();
    let mut parts = t.split(':');
    let h: f64 = parts.next()?.parse().ok()?;
    let m: f64 = parts.next()?.parse().ok()?;
    let sec: f64 = parts.next()?.parse().ok()?;
    p.duration = h * 3600.0 + m * 60.0 + sec;
    for line in s.lines() {
        if line.contains(" Audio: ") {
            p.has_audio = true;
        }
        // Only the first video stream counts.
        if line.contains(" Video: ") && p.width == 0 {
            if let Some(rest) = line.split(" Video: ").nth(1) {
                p.codec = rest.split([' ', ',']).next().unwrap_or("").to_string();
            }
            for tok in line.split(", ") {
                let first = tok.split_whitespace().next().unwrap_or("");
                // "1920x1080" possibly followed by " [SAR 1:1 DAR 16:9]".
                if let Some((w, hh)) = first.split_once('x') {
                    if let (Ok(w), Ok(hh)) = (w.parse::<u32>(), hh.parse::<u32>()) {
                        p.width = w;
                        p.height = hh;
                    }
                }
                if let Some(f) = tok.strip_suffix(" fps") {
                    if let Ok(f) = f.trim().parse::<f64>() {
                        p.fps = f;
                    }
                }
                if let Some(f) = tok.strip_suffix(" tbr") {
                    if let Ok(f) = f.trim().parse::<f64>() {
                        p.nominal_fps = f;
                    }
                }
            }
        }
    }
    Some(p)
}

// ---------- Post-processing ----------

/// Writes a 480-px-wide thumbnail of the frame at `at` seconds (image format
/// from `out`'s extension).
pub fn thumbnail(ffmpeg: &Path, video: &Path, out: &Path, at: f64) -> Result<(), String> {
    let mut c = command(ffmpeg);
    // `-ss` before `-i`: fast keyframe seek, good enough for a thumbnail.
    c.args(["-y", "-hide_banner", "-loglevel", "error", "-ss"])
        .arg(format!("{at:.2}"))
        .arg("-i")
        .arg(video)
        .args(["-frames:v", "1", "-vf", "scale=480:-2", "-q:v", "4"])
        .arg(out);
    run(c)
}

/// Joins the MPEG-TS segments end to end inside FFmpeg, without re-encoding.
/// Their timestamps are continuous: the `concat` demuxer is not used because
/// it estimates each file's duration and adds ~40 ms of gap per junction.
pub fn concat(ffmpeg: &Path, segments: &[PathBuf], out: &Path, has_audio: bool) -> Result<(), String> {
    let hevc = segments.first().and_then(|s| probe(ffmpeg, s)).is_some_and(|p| p.codec == "hevc");
    let mut c = command(ffmpeg);
    // MPEG-TS can simply be byte-concatenated: we stream the files one after
    // the other into FFmpeg's stdin and let it remux to MP4.
    c.args(["-y", "-hide_banner", "-loglevel", "error", "-f", "mpegts", "-i", "pipe:0", "-c", "copy"]);
    if has_audio {
        // AAC in TS carries ADTS headers; MP4 wants the raw form.
        c.args(["-bsf:a", "aac_adtstoasc"]);
    }
    if hevc {
        c.args(HVC1);
    }
    // faststart moves the index to the front so playback (and HTTP serving
    // in Coach mode) can begin without reading the whole file.
    c.args(["-avoid_negative_ts", "make_zero", "-movflags", "+faststart"])
        .arg(out)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let mut child = c.spawn().map_err(|e| trf("Could not start FFmpeg: {e}", &[("e", &e)]))?;
    // 1 MiB buffer: `io::copy` fills it directly, instead of pushing a long
    // recording through the pipe 8 KiB at a time.
    let mut stdin = std::io::BufWriter::with_capacity(1 << 20, child.stdin.take().ok_or(tr("FFmpeg input unavailable"))?);
    let stderr = child.stderr.take();
    // Read in parallel: a full error pipe would block FFmpeg.
    let log = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(mut e) = stderr {
            let _ = e.read_to_end(&mut bytes);
        }
        bytes
    });
    let mut copy_error = None;
    for seg in segments {
        if let Err(e) = std::fs::File::open(seg).and_then(|mut f| std::io::copy(&mut f, &mut stdin)) {
            copy_error = Some(format!("{}: {e}", seg.display()));
            break;
        }
    }
    if copy_error.is_none() {
        if let Err(e) = stdin.flush() {
            copy_error = Some(e.to_string());
        }
    }
    drop(stdin); // end of stream: FFmpeg finalises the MP4
    let status = child.wait().map_err(|e| e.to_string())?;
    let log = log.join().unwrap_or_default();
    if !status.success() {
        return Err(tail(&log, 4));
    }
    // FFmpeg succeeded on what it received, but a segment was missing or
    // unreadable: still report it.
    copy_error.map_or(Ok(()), Err)
}

/// Trims without re-encoding (accuracy ≈ 1 s thanks to a keyframe every second).
pub fn trim(ffmpeg: &Path, src: &Path, start: f64, end: f64, out: &Path) -> Result<(), String> {
    let hevc = probe(ffmpeg, src).is_some_and(|p| p.codec == "hevc");
    let mut c = command(ffmpeg);
    c.args(["-y", "-hide_banner", "-loglevel", "error", "-ss"])
        .arg(format!("{start:.3}"))
        .arg("-i")
        .arg(src)
        .arg("-t")
        .arg(format!("{:.3}", (end - start).max(0.1)))
        .args(["-map", "0", "-c", "copy", "-avoid_negative_ts", "make_zero", "-movflags", "+faststart"]);
    if hevc {
        c.args(HVC1);
    }
    c.arg(out);
    run(c)
}

/// MP4 tag for HEVC that the Windows player and Apple can read ("hev1" by default).
pub const HVC1: [&str; 2] = ["-tag:v", "hvc1"];

// ---------- Tracked re-encoding (export, slimming) ----------

/// Low priority for background work (slimming): the game comes first.
pub fn low_priority(cmd: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000 | 0x0000_4000); // CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS
    }
    cmd
}

/// Progress read from `-progress pipe:1`: "out_time_us=…" (or `out_time_ms`,
/// which is also in microseconds), in seconds.
pub fn parse_progress_line(line: &str) -> Option<f64> {
    let v = line.strip_prefix("out_time_us=").or_else(|| line.strip_prefix("out_time_ms="))?;
    let us: i64 = v.trim().parse().ok()?;
    (us >= 0).then_some(us as f64 / 1e6)
}

/// Runs `cmd` (which must contain `-progress pipe:1 -nostats`) and tracks its
/// progress: `progress` receives thousandths of `duration`. `stop` is polled
/// every 100 ms: if it returns true, FFmpeg is killed and the call returns
/// `Err(STOPPED)`.
pub fn run_progress(
    mut cmd: Command,
    duration: f64,
    progress: &std::sync::atomic::AtomicU32,
    stop: &dyn Fn() -> bool,
) -> Result<(), String> {
    use std::io::BufRead;
    use std::sync::atomic::Ordering;
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| trf("Could not start FFmpeg: {e}", &[("e", &e)]))?;
    bind_to_app_lifetime(&child);
    // stderr is drained on its own thread so a chatty FFmpeg cannot block on
    // a full pipe while we are reading stdout.
    let stderr = child.stderr.take();
    let log = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(mut e) = stderr {
            let _ = e.read_to_end(&mut bytes);
        }
        bytes
    });
    // The reader thread publishes here; the loop below copies it to the
    // caller's atomic (which is borrowed and cannot move into the thread).
    let shared = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
    let reader = child.stdout.take().map(|out| {
        let shared = shared.clone();
        std::thread::spawn(move || {
            for line in std::io::BufReader::new(out).lines().map_while(Result::ok) {
                if let Some(t) = parse_progress_line(&line) {
                    let f = if duration > 0.0 { (t / duration).clamp(0.0, 1.0) } else { 0.0 };
                    shared.store((f * 1000.0) as u32, Ordering::Relaxed);
                }
            }
        })
    });
    let status = loop {
        progress.store(shared.load(Ordering::Relaxed), Ordering::Relaxed);
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if stop() => {
                let _ = child.kill();
                let _ = child.wait();
                if let Some(r) = reader {
                    let _ = r.join();
                }
                let _ = log.join();
                return Err(STOPPED.into());
            }
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(100)),
            Err(e) => return Err(e.to_string()),
        }
    };
    // Wait for the reader to see the last progress line before reporting.
    if let Some(r) = reader {
        let _ = r.join();
    }
    let log = log.join().unwrap_or_default();
    if status.success() {
        progress.store(1000, Ordering::Relaxed);
        Ok(())
    } else {
        Err(tail(&log, 4))
    }
}

/// Error returned by `run_progress` after a cancellation. Callers compare
/// against this constant, never against the literal text.
pub const STOPPED: &str = "Cancelled";

#[cfg(test)]
mod tests {
    use super::*;

    /// Shorthand: `&[&str]` → `Vec<String>`.
    fn v(l: &[&str]) -> Vec<String> {
        l.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn pick_h264() {
        let h = v(&["h264_nvenc", "h264_amf"]);
        assert_eq!(pick_encoder("auto", "h264", &h, &[]), "h264_nvenc");
        assert_eq!(pick_encoder("", "h264", &[], &[]), "libx264");
        assert_eq!(pick_encoder("h264_amf", "h264", &h, &[]), "h264_amf");
        // Old HEVC value: back to the same card in H.264.
        assert_eq!(pick_encoder("hevc_amf", "h264", &h, &[]), "h264_amf");
    }

    #[test]
    fn pick_hevc() {
        let h = v(&["h264_nvenc", "h264_amf"]);
        let x = v(&["hevc_amf"]);
        // Auto: same card if possible, otherwise the best HEVC.
        assert_eq!(pick_encoder("auto", "hevc", &h, &v(&["hevc_nvenc", "hevc_amf"])), "hevc_nvenc");
        assert_eq!(pick_encoder("auto", "hevc", &h, &x), "hevc_amf");
        // Forced card: the same one in HEVC, otherwise H.264.
        assert_eq!(pick_encoder("h264_amf", "hevc", &h, &x), "hevc_amf");
        assert_eq!(pick_encoder("h264_nvenc", "hevc", &h, &x), "h264_nvenc");
        assert_eq!(pick_encoder("libx264", "hevc", &h, &x), "libx264");
        // No HEVC at all: H.264.
        assert_eq!(pick_encoder("auto", "hevc", &h, &[]), "h264_nvenc");
    }

    #[test]
    fn pick_record_auto() {
        assert_eq!(pick_encoder(RECORD_ENCODER, RECORD_CODEC, &v(&["h264_nvenc"]), &v(&["hevc_nvenc"])), "hevc_nvenc");
        assert_eq!(pick_encoder(RECORD_ENCODER, RECORD_CODEC, &v(&["h264_amf"]), &[]), "h264_amf");
    }

    #[test]
    fn progress_lines() {
        assert_eq!(parse_progress_line("out_time_us=1500000"), Some(1.5));
        assert_eq!(parse_progress_line("out_time_ms=2000000"), Some(2.0));
        assert_eq!(parse_progress_line("out_time_us=N/A"), None);
        assert_eq!(parse_progress_line("out_time_us=-5"), None);
        assert_eq!(parse_progress_line("frame=12"), None);
    }

    #[test]
    fn families() {
        assert!(is_hevc("hevc_nvenc") && is_hevc("libx265") && !is_hevc("h264_nvenc"));
        assert_eq!(pix_fmt("hevc_qsv"), "nv12");
        assert!(gpu_direct(true, "hevc_nvenc") && !gpu_direct(false, "hevc_nvenc") && !gpu_direct(true, "hevc_amf"));
    }
}
