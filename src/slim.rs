//! Slimming old games: re-encodes in the background the videos older than N
//! days (AV1 or HEVC, ≈ 40 % of the bitrate, 1080p at most, audio copied).
//! The duration is identical, so the timeline, events, annotations and notes
//! stay valid. Never during a game or a recording, one video at a time,
//! FFmpeg at low priority.
//!
//! Safe replacement: encode into `<name>.slim.part`, check the duration, then
//! swap the files, with the swap tracked in the `slim_job` table so it can be
//! finished or rolled back after a crash or power cut.
//!
//! How it fits in: `recorder::periodic_cleanup` calls `spawn` periodically;
//! the settings page shows `status()`. The pass reads its settings and FFmpeg path from the
//! recorder's shared state and tells the UI to reload the library when a
//! file was replaced.

use crate::db::{Db, VideoRow};
use crate::recorder::{AppEvent, Shared};
use crate::{ffmpeg, paths, util};
use rusqlite::{params, OptionalExtension};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Mutex;

/// Target bitrate, as a share of the original video bitrate.
const RATIO: f64 = 0.40;
/// Tolerated duration difference between the original and the slimmed version, in seconds.
const MAX_DRIFT: f64 = 1.0;
/// Do not go below this bitrate (videos that are already light are skipped).
const MIN_KBPS: u32 = 1200;
/// Ceiling for the target bitrate (tiny duration or absurd size).
const MAX_KBPS: u32 = 200_000;
/// AV1 if a hardware encoder exists: the bundled FFmpeg decodes it (libaom),
/// about 3× faster than real time in 1080p60 on a 12-thread CPU, but twice as
/// slowly as HEVC. HEVC by default: lighter playback (the player decodes on
/// the CPU, including on the coach's side).
const PREFER_AV1: bool = false;
/// Extension appended to the source path for the file being encoded.
const PART_EXT: &str = "slim.part";
/// Extension appended to the original while the swap is in progress.
const OLD_EXT: &str = "slim-old";

/// State shown in the settings.
#[derive(Clone, Default)]
pub struct Status {
    /// Number of videos slimmed so far (all passes).
    pub done: u32,
    /// Total bytes saved so far.
    pub saved: i64,
    /// Video in progress and its progress (thousandths).
    pub current: Option<(String, u32)>,
    /// No suitable encoder on this PC.
    pub no_encoder: bool,
}

/// Latest status, shared with the UI thread.
static STATUS: Mutex<Option<Status>> = Mutex::new(None);
/// A pass is running (only one at a time).
static RUNNING: AtomicBool = AtomicBool::new(false);
/// Crash recovery has been done for this run of the app.
static RECOVERED: AtomicBool = AtomicBool::new(false);

/// Snapshot of the slimming status for display.
pub fn status() -> Status {
    STATUS.lock().unwrap().clone().unwrap_or_default()
}

/// Updates the shared status in place.
fn set_status(f: impl FnOnce(&mut Status)) {
    let mut s = STATUS.lock().unwrap();
    f(s.get_or_insert_with(Status::default));
}

// ---------- Database: the module's own table ----------
// `state` values are data: 'encoding', 'swap', 'done', 'skip', 'failed'.

impl Db {
    /// Creates the `slim_job` table: one row per video ever considered, with
    /// its state, the temp and original paths, and the sizes before/after.
    fn slim_init(&self) -> rusqlite::Result<()> {
        self.conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS slim_job (
                uuid TEXT PRIMARY KEY,
                state TEXT NOT NULL,
                tmp TEXT NOT NULL DEFAULT '',
                orig TEXT NOT NULL DEFAULT '',
                before INTEGER NOT NULL DEFAULT 0,
                after INTEGER NOT NULL DEFAULT 0,
                ms REAL NOT NULL DEFAULT 0
            )",
        )
    }

    /// Records (or replaces) the job row of a video.
    fn slim_mark(&self, uuid: &str, state: &str, tmp: &str, orig: &str, before: i64, after: i64) -> rusqlite::Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO slim_job (uuid, state, tmp, orig, before, after, ms) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![uuid, state, tmp, orig, before, after, util::now_ms()],
        )?;
        Ok(())
    }

    /// Forgets a video, so a later pass will consider it again.
    fn slim_unmark(&self, uuid: &str) {
        let _ = self.conn.execute("DELETE FROM slim_job WHERE uuid = ?1", params![uuid]);
    }

    /// Videos already processed or to be skipped (every state).
    fn slim_known(&self) -> std::collections::HashSet<String> {
        let Ok(mut st) = self.conn.prepare("SELECT uuid FROM slim_job") else { return Default::default() };
        st.query_map([], |r| r.get::<_, String>(0)).map(|r| r.flatten().collect()).unwrap_or_default()
    }

    /// Interrupted jobs: (uuid, state, tmp, orig, after).
    fn slim_pending(&self) -> Vec<(String, String, String, String, i64)> {
        let Ok(mut st) = self.conn.prepare("SELECT uuid, state, tmp, orig, after FROM slim_job WHERE state IN ('encoding', 'swap')") else {
            return Vec::new();
        };
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))
            .map(|r| r.flatten().collect())
            .unwrap_or_default()
    }

    /// Current state of a video: (favorite, recycled, path), None if deleted.
    /// An error (database busy…) is not "deleted": the caller must not act on it.
    fn slim_state(&self, uuid: &str) -> rusqlite::Result<Option<(bool, bool, String)>> {
        self.conn
            .query_row(
                "SELECT v.file_path, f.video_uuid IS NOT NULL, r.video_uuid IS NOT NULL FROM video v
                 LEFT JOIN video_favorited_at f ON f.video_uuid = v.uuid
                 LEFT JOIN video_recycled_at r ON r.video_uuid = v.uuid
                 WHERE v.uuid = ?1",
                params![uuid],
                |r| Ok((r.get(1)?, r.get(2)?, r.get(0)?)),
            )
            .optional()
    }

    /// (number of videos slimmed, bytes saved) over all finished jobs.
    fn slim_totals(&self) -> (u32, i64) {
        self.conn
            .query_row("SELECT COUNT(*), COALESCE(SUM(before - after), 0) FROM slim_job WHERE state = 'done'", [], |r| {
                Ok((r.get::<_, u32>(0)?, r.get::<_, i64>(1)?))
            })
            .unwrap_or((0, 0))
    }
}

// ---------- Pure rules ----------

/// Original video bitrate (kb/s) estimated from the file size.
pub fn source_kbps(size: i64, duration: f64, has_audio: bool) -> u32 {
    if duration <= 0.0 || size <= 0 {
        return 0;
    }
    // Total bitrate minus the audio track, which recordings encode at 192 kb/s.
    let total = size as f64 * 8.0 / duration / 1000.0;
    (total - if has_audio { 192.0 } else { 0.0 }).max(0.0) as u32
}

/// Target bitrate, or None if the video is already light enough.
/// Rounded to the nearest 100 kb/s.
pub fn target_kbps(source_kbps: u32) -> Option<u32> {
    let t = ((source_kbps as f64 * RATIO / 100.0).round() * 100.0) as u32;
    (t >= MIN_KBPS).then_some(t.min(MAX_KBPS))
}

/// Already HEVC or AV1: nothing to gain.
pub fn already_compact(codec: &str) -> bool {
    matches!(codec, "hevc" | "av1")
}

/// Codec the output of `enc` must contain (as `ffmpeg::probe` names it).
fn expected_codec(enc: &str) -> &'static str {
    if ffmpeg::is_hevc(enc) { "hevc" } else { "av1" }
}

/// Is the video still to be slimmed (neither deleted, nor favorite, nor
/// recycled, nor moved since the start of the pass)?
fn still_wanted(state: Option<&(bool, bool, String)>, path: &str) -> bool {
    state.is_some_and(|(fav, rec, p)| !fav && !rec && p == path)
}

/// Acceptance of the slimmed version: expected codec, container and video
/// stream durations identical (difference < 1 s), smaller file.
fn acceptable(codec_ok: bool, container: f64, video: Option<f64>, duration: f64, new_size: i64, size: i64) -> bool {
    codec_ok
        && (container - duration).abs() < MAX_DRIFT
        && video.is_some_and(|d| (d - duration).abs() < MAX_DRIFT)
        && new_size > 0
        && new_size < size
}

/// Slimming encoder: hardware HEVC (hardware AV1 first if `PREFER_AV1`), otherwise x265.
pub fn pick(av1: &[String], hevc: &[String], x265: bool) -> Option<String> {
    if PREFER_AV1 {
        if let Some(e) = av1.first() {
            return Some(e.clone());
        }
    }
    hevc.first().cloned().or_else(|| x265.then(|| "libx265".to_string()))
}

/// Candidates: local, not favorite, not recycled, not processed yet, older
/// than `days` days. Oldest first. `known` comes from `slim_job`, `slim` from
/// the videos already flagged as slimmed in the library.
pub fn candidates<'a>(rows: &'a [VideoRow], known: &std::collections::HashSet<String>, slim: &std::collections::HashSet<String>, days: u32, now_ms: f64) -> Vec<&'a VideoRow> {
    if days == 0 {
        return Vec::new();
    }
    let limit = now_ms - days as f64 * 86_400_000.0;
    let mut v: Vec<&VideoRow> = rows
        .iter()
        .filter(|v| !v.favorite && !v.recycled() && v.created_ms < limit && v.duration > 0.0)
        .filter(|v| !known.contains(&v.uuid) && !slim.contains(&v.uuid))
        .collect();
    v.sort_by(|a, b| a.created_ms.total_cmp(&b.created_ms));
    v
}

/// Appends `.ext` to the full file name (`a.mp4` → `a.mp4.slim.part`), so the
/// temp file sits next to the original, on the same volume (atomic rename).
fn with_ext(p: &Path, ext: &str) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(".");
    s.push(ext);
    PathBuf::from(s)
}

// ---------- Background task ----------

/// True when slimming must not run or must stop: recording, game in
/// progress, or the app is quitting.
fn busy(sh: &Shared) -> bool {
    let r = sh.lock().unwrap();
    r.recording.is_some() || r.current_game.is_some() || crate::window::quitting()
}

/// Starts a slimming pass if none is running.
pub fn spawn(sh: &Shared) {
    if RUNNING.swap(true, Ordering::SeqCst) {
        return;
    }
    let sh = sh.clone();
    std::thread::spawn(move || {
        pass(&sh);
        set_status(|s| s.current = None);
        RUNNING.store(false, Ordering::SeqCst);
    });
}

/// One pass: recover from a previous crash, list the candidates, slim them
/// one by one until done or until the PC gets busy.
fn pass(sh: &Shared) {
    // Own connection: SQLite connections are not shared across threads here.
    let Ok(db) = Db::open(&paths::get().db) else { return };
    if db.slim_init().is_err() {
        return;
    }
        // Once per run, before anything else touches the files.
    if !RECOVERED.swap(true, Ordering::SeqCst) {
        let out_dir = sh.lock().unwrap().settings.output_dir.clone();
        recover(&db, &out_dir);
    }
    let (done, saved) = db.slim_totals();
    set_status(|s| {
        s.done = done;
        s.saved = saved;
    });
    let Some(job) = sh.lock().unwrap().job_ctx() else { return };
    let days = job.settings.slim_after_days;
    if days == 0 || busy(sh) {
        return;
    }
    let rows = db.list();
    let todo: Vec<VideoRow> = candidates(&rows, &db.slim_known(), &db.slim_videos(), days, util::now_ms()).into_iter().cloned().collect();
    if todo.is_empty() {
        return;
    }
    let ff = job.ffmpeg.clone();
    // x265 is only probed (slow software test) when no hardware encoder exists.
    let x265 = ffmpeg::detect_av1(&ff).is_empty() && ffmpeg::detect_hevc(&ff).is_empty() && ffmpeg::has_x265(&ff);
    let Some(enc) = pick(ffmpeg::detect_av1(&ff), ffmpeg::detect_hevc(&ff), x265) else {
        set_status(|s| s.no_encoder = true);
        return;
    };
    let mut changed = false;
    for v in todo {
        if busy(sh) {
            break;
        }
        match slim_one(sh, &db, &ff, &enc, &v) {
            Ok(true) => changed = true,
            Ok(false) => {}
            Err(e) if e == ffmpeg::STOPPED => break,
            Err(e) => {
                // Lasting failure (unreadable file…): do not retry in a loop.
                let _ = db.slim_mark(&v.uuid, "failed", "", "", v.size, v.size);
                log(&format!("could not slim \"{}\": {e}", v.path));
            }
        }
    }
    if changed {
        let (done, saved) = db.slim_totals();
        set_status(|s| {
            s.done = done;
            s.saved = saved;
        });
        job.send(AppEvent::LibraryChanged);
    }
}

/// Appends a line to the capture log (the same file the recorder writes to).
fn log(msg: &str) {
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&paths::get().capture_log) {
        let _ = writeln!(f, "{} [Slim] {msg}", chrono::Local::now().format("%Y-%m-%d %H:%M:%S"));
    }
}

/// Ok(true): video slimmed; Ok(false): skipped (already light, file busy).
fn slim_one(sh: &Shared, db: &Db, ff: &Path, enc: &str, v: &VideoRow) -> Result<bool, String> {
    let src = PathBuf::from(&v.path);
    // Row re-read: the list dates from the start of the pass.
    if !src.is_file() || !still_wanted(db.slim_state(&v.uuid).ok().flatten().as_ref(), &v.path) {
        return Ok(false);
    }
    // Open elsewhere (player, coach): the swap would be refused, so we do
    // not encode for nothing. Retried on the next pass.
    if !exclusive(&src) {
        return Ok(false);
    }
    let info = ffmpeg::probe(ff, &src).ok_or("unreadable video")?;
    let size = std::fs::metadata(&src).map(|m| m.len() as i64).unwrap_or(v.size);
    let kbps = if already_compact(&info.codec) { None } else { target_kbps(source_kbps(size, info.duration, info.has_audio)) };
    let Some(kbps) = kbps else {
        // Remember it so it is not probed again on every pass.
        db.slim_mark(&v.uuid, "skip", "", "", size, size).map_err(|e| e.to_string())?;
        return Ok(false);
    };
    let tmp = with_ext(&src, PART_EXT);
    let tmp_s = tmp.to_string_lossy().into_owned();
    // Written before encoding starts, so a crash leaves a trace of the temp file.
    db.slim_mark(&v.uuid, "encoding", &tmp_s, &v.path, size, 0).map_err(|e| e.to_string())?;
    set_status(|s| s.current = Some((v.display_name(), 0)));

    let fps = if info.fps > 0.0 { (info.fps.round() as u32).clamp(1, 240) } else { 30 };
    let cmd = slim_cmd(ff, &src, &tmp, enc, kbps, fps);
    let progress = AtomicU32::new(0);
    let name = v.display_name();
    // Polled by `run_progress` every 100 ms: doubles as the status refresh.
    let stop = || {
        set_status(|s| s.current = Some((name.clone(), progress.load(Ordering::Relaxed))));
        busy(sh)
    };
    if let Err(e) = ffmpeg::run_progress(cmd, info.duration, &progress, &stop) {
        let _ = std::fs::remove_file(&tmp);
        db.slim_unmark(&v.uuid);
        return Err(e);
    }
    verify_and_swap(db, ff, v, &src, &tmp, info.duration, size, enc)
}

/// Re-encode command (low priority, progress on standard output).
fn slim_cmd(ff: &Path, src: &Path, tmp: &Path, enc: &str, kbps: u32, fps: u32) -> std::process::Command {
    let mut cmd = ffmpeg::command(ff);
    ffmpeg::low_priority(&mut cmd);
    // -xerror: abort on the first decode error rather than produce a file
    // with holes that would still pass for a valid video.
    cmd.args(["-y", "-hide_banner", "-loglevel", "error", "-xerror", "-nostats", "-progress", "pipe:1", "-i"])
        .arg(src)
        // First video stream and every audio stream; never upscale, keep the
        // aspect ratio (-2 = even width).
        .args(["-map", "0:v:0", "-map", "0:a?", "-vf"])
        .arg(format!("scale=-2:'min(1080,ih)':flags=bicubic,format={}", ffmpeg::pix_fmt(enc)))
        .args(["-c:v", enc])
        .args(slim_opts(enc))
        .arg("-b:v")
        .arg(format!("{kbps}k"))
        // Constrained VBR: peaks up to 1.5× the target, 2 s buffer.
        .arg("-maxrate")
        .arg(format!("{}k", kbps.saturating_mul(3) / 2))
        .arg("-bufsize")
        .arg(format!("{}k", kbps.saturating_mul(2)))
        // Keyframe every 2 s: seeking stays responsive in the player.
        .arg("-g")
        .arg(fps.saturating_mul(2).to_string())
        .args(["-c:a", "copy", "-sn", "-dn"]);
    if ffmpeg::is_hevc(enc) {
        cmd.args(ffmpeg::HVC1);
    }
    // The temp name does not end in .mp4, hence the explicit `-f mp4`.
    cmd.args(["-movflags", "+faststart", "-f", "mp4"]).arg(tmp);
    cmd
}

/// Duration of the video stream alone, from its last packet (copy without
/// decoding). The audio, copied, always has the full duration: the
/// container duration is not enough.
fn video_duration(ff: &Path, file: &Path) -> Option<f64> {
    let mut c = ffmpeg::command(ff);
    c.args(["-hide_banner", "-loglevel", "error", "-nostats", "-progress", "pipe:1", "-i"])
        .arg(file)
        .args(["-map", "0:v:0", "-c", "copy", "-f", "null", "-"])
        .stderr(std::process::Stdio::null());
    let out = c.output().ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8_lossy(&out.stdout).lines().rev().find_map(ffmpeg::parse_progress_line)
}

/// Expected codec, identical durations (difference < 1 s) and smaller file.
/// Returns the new size in bytes.
fn verified(ff: &Path, tmp: &Path, duration: f64, size: i64, enc: &str) -> Result<i64, String> {
    let new = ffmpeg::probe(ff, tmp);
    let new_size = std::fs::metadata(tmp).map(|m| m.len() as i64).unwrap_or(0);
    let codec_ok = new.as_ref().is_some_and(|n| n.width > 0 && n.codec == expected_codec(enc));
    let video = video_duration(ff, tmp);
    if acceptable(codec_ok, new.as_ref().map(|n| n.duration).unwrap_or(0.0), video, duration, new_size, size) {
        Ok(new_size)
    } else {
        Err(format!(
            "verification failed (codec {}, duration {:.2} s, video {:.2} s instead of {:.2} s, {new_size} bytes)",
            new.as_ref().map(|n| n.codec.as_str()).unwrap_or("?"),
            new.as_ref().map(|n| n.duration).unwrap_or(0.0),
            video.unwrap_or(0.0),
            duration
        ))
    }
}

/// Nobody else has the file open (opened with no sharing).
#[cfg(windows)]
fn exclusive(p: &Path) -> bool {
    use std::os::windows::fs::OpenOptionsExt;
    std::fs::OpenOptions::new().read(true).share_mode(0).open(p).is_ok()
}

/// Non-Windows stub: no share modes, assume the file is free.
#[cfg(not(windows))]
fn exclusive(_: &Path) -> bool {
    true
}

/// Checks the encoded file then replaces the original with it.
/// Ok(true): replaced; Ok(false): gave up without error (video changed or busy).
#[allow(clippy::too_many_arguments)]
fn verify_and_swap(db: &Db, ff: &Path, v: &VideoRow, src: &Path, tmp: &Path, duration: f64, size: i64, enc: &str) -> Result<bool, String> {
    let tmp_s = tmp.to_string_lossy().into_owned();
    let new_size = match verified(ff, tmp, duration, size, enc) {
        Ok(n) => n,
        Err(e) => {
            let _ = std::fs::remove_file(tmp);
            db.slim_unmark(&v.uuid);
            return Err(e);
        }
    };
    // Re-read just before the swap: favorite, recycled, deleted or moved
    // during the encode → keep the original.
    let Ok(state) = db.slim_state(&v.uuid) else {
        // State unknown: keep the original, the video will be retried later.
        let _ = std::fs::remove_file(tmp);
        db.slim_unmark(&v.uuid);
        return Ok(false);
    };
    if !still_wanted(state.as_ref(), &v.path) {
        let _ = std::fs::remove_file(tmp);
        db.slim_unmark(&v.uuid);
        if state.is_none() {
            // Deleted during the encode (the file, open in FFmpeg, could not
            // be removed then): leave no copy behind.
            let _ = std::fs::remove_file(src);
        }
        return Ok(false);
    }

    // Swap: original → .slim-old, .slim.part → original, database, delete.
    db.slim_mark(&v.uuid, "swap", &tmp_s, &v.path, size, new_size).map_err(|e| e.to_string())?;
    let old = with_ext(src, OLD_EXT);
    if std::fs::rename(src, &old).is_err() {
        // Video open (player, coach): we will retry later.
        let _ = std::fs::remove_file(tmp);
        db.slim_unmark(&v.uuid);
        return Ok(false);
    }
    if let Err(e) = std::fs::rename(tmp, src) {
        // Second rename failed: try to put the original back.
        if std::fs::rename(&old, src).is_ok() {
            let _ = std::fs::remove_file(tmp);
            db.slim_unmark(&v.uuid);
            return Err(e.to_string());
        }
        // Original not restored: the 'swap' state stays, `recover` will put
        // it back at the next start (no 'failed' mark that would overwrite it).
        log(&format!("swap of \"{}\" interrupted ({e}): will resume at the next start", v.path));
        return Ok(false);
    }
    if let Err(e) = finish_swap(db, &v.uuid, &v.path, &old, new_size) {
        // Files swapped but the database not updated: the 'swap' state stays
        // (no 'failed' mark over it) and `recover` finishes at the next start.
        log(&format!("swap of \"{}\" not recorded ({e}): will resume at the next start", v.path));
        return Ok(false);
    }
    log(&format!("\"{}\" slimmed with {enc}: {} → {}", v.path, util::fmt_size(size), util::fmt_size(new_size)));
    Ok(true)
}

/// Last step of the swap: update the library row, mark the job done, delete
/// the original kept as `.slim-old`.
fn finish_swap(db: &Db, uuid: &str, path: &str, old: &Path, new_size: i64) -> Result<(), String> {
    if db.set_slim(uuid, path, new_size).map_err(|e| e.to_string())? == 0 {
        // Video deleted during the encode (the file, open in FFmpeg, could
        // not be removed then): leave no copy behind.
        let _ = std::fs::remove_file(path);
        let _ = std::fs::remove_file(old);
        db.slim_unmark(uuid);
        return Err("video deleted while slimming".into());
    }
    let _ = db.conn.execute("UPDATE slim_job SET state = 'done', tmp = '' WHERE uuid = ?1", params![uuid]);
    let _ = std::fs::remove_file(old);
    Ok(())
}

/// Encoder options for slimming: slower, better presets than for recording
/// since nothing is real-time here, and VBR instead of CBR.
fn slim_opts(enc: &str) -> Vec<&'static str> {
    match enc {
        "av1_nvenc" | "hevc_nvenc" => vec!["-preset", "p5", "-tune", "hq", "-rc", "vbr"],
        "av1_amf" | "hevc_amf" => vec!["-quality", "quality", "-rc", "vbr_peak"],
        "av1_qsv" | "hevc_qsv" => vec!["-preset", "slower"],
        _ => ffmpeg::encoder_opts(enc),
    }
}

/// After a crash or power cut: deletes the `.slim.part` files and finishes or rolls back the swaps.
fn recover(db: &Db, out_dir: &Path) {
    for (uuid, state, tmp, orig, after) in db.slim_pending() {
        let src = PathBuf::from(&orig);
        let old = with_ext(&src, OLD_EXT);
        match state.as_str() {
            "swap" if old.is_file() && src.is_file() => {
                // Swap done, database not updated yet.
                let _ = finish_swap(db, &uuid, &orig, &old, after);
            }
            "swap" if old.is_file() => {
                // Only the original is left, under its temporary name: put it
                // back. If that fails: retried at the next start.
                if std::fs::rename(&old, &src).is_ok() {
                    let _ = std::fs::remove_file(&tmp);
                    db.slim_unmark(&uuid);
                }
            }
            // 'encoding', or 'swap' that never started: drop the partial file.
            _ => {
                if !tmp.is_empty() {
                    let _ = std::fs::remove_file(&tmp);
                }
                db.slim_unmark(&uuid);
            }
        }
    }
    // Possible leftovers unknown to the database, in the videos folder.
    for e in std::fs::read_dir(out_dir).into_iter().flatten().flatten() {
        let p = e.path();
        if p.to_string_lossy().ends_with(&format!(".{PART_EXT}")) {
            let _ = std::fs::remove_file(p);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Test row created `days_old` days before day 100.
    fn row(uuid: &str, days_old: f64, favorite: bool, recycled: bool) -> VideoRow {
        VideoRow {
            uuid: uuid.into(),
            kind: "recording".into(),
            created_ms: 100.0 * 86_400_000.0 - days_old * 86_400_000.0,
            duration: 60.0,
            path: format!("C:\\v\\{uuid}.mp4"),
            size: 100_000_000,
            name: None,
            game: None,
            favorite,
            recycled_ms: recycled.then_some(1.0),
            start_ms: None,
        }
    }

    #[test]
    fn choose_videos() {
        let rows = vec![row("a", 40.0, false, false), row("b", 10.0, false, false), row("c", 50.0, true, false), row("d", 60.0, false, true), row("e", 45.0, false, false), row("f", 70.0, false, false)];
        let now = 100.0 * 86_400_000.0;
        let known: std::collections::HashSet<String> = ["e".to_string()].into();
        let slim: std::collections::HashSet<String> = ["f".to_string()].into();
        let c: Vec<&str> = candidates(&rows, &known, &slim, 30, now).iter().map(|v| v.uuid.as_str()).collect();
        assert_eq!(c, vec!["a"]);
        assert!(candidates(&rows, &known, &slim, 0, now).is_empty());
        let c: Vec<&str> = candidates(&rows, &Default::default(), &Default::default(), 7, now).iter().map(|v| v.uuid.as_str()).collect();
        assert_eq!(c, vec!["f", "e", "a", "b"]); // oldest first
    }

    #[test]
    fn bitrate() {
        // 10 s, 23.5 MB with audio: ≈ 18,600 kb/s of video.
        let k = source_kbps(23_488_017, 10.03, true);
        assert!((18_500..18_700).contains(&k), "{k}");
        assert_eq!(target_kbps(k), Some(7_400));
        assert_eq!(target_kbps(2_000), None); // already light
        assert_eq!(source_kbps(0, 10.0, true), 0);
        // Tiny duration: bitrate saturated, target capped, no overflow.
        let huge = source_kbps(i64::MAX, 1e-9, false);
        assert_eq!(huge, u32::MAX);
        assert_eq!(target_kbps(huge), Some(MAX_KBPS));
        let cmd = slim_cmd(Path::new("ffmpeg"), Path::new("a.mp4"), Path::new("b"), "libx265", u32::MAX, u32::MAX);
        let args: Vec<String> = cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert!(args.contains(&format!("{}k", u32::MAX)) && args.contains(&u32::MAX.to_string()));
    }

    #[test]
    fn codec_skip() {
        assert!(already_compact("hevc"));
        assert!(already_compact("av1"));
        assert!(!already_compact("h264"));
        assert_eq!(expected_codec("hevc_nvenc"), "hevc");
        assert_eq!(expected_codec("libx265"), "hevc");
        assert_eq!(expected_codec("av1_amf"), "av1");
    }

    #[test]
    fn still_wanted_rules() {
        let p = "C:\\v\\a.mp4";
        assert!(still_wanted(Some(&(false, false, p.into())), p));
        assert!(!still_wanted(None, p)); // deleted
        assert!(!still_wanted(Some(&(true, false, p.into())), p)); // favorite
        assert!(!still_wanted(Some(&(false, true, p.into())), p)); // recycled
        assert!(!still_wanted(Some(&(false, false, "D:\\a.mp4".into())), p)); // moved
    }

    #[test]
    fn acceptance() {
        assert!(acceptable(true, 60.0, Some(59.98), 60.0, 10, 100));
        assert!(!acceptable(false, 60.0, Some(60.0), 60.0, 10, 100)); // wrong codec
        assert!(!acceptable(true, 60.0, Some(12.0), 60.0, 10, 100)); // video truncated, audio complete
        assert!(!acceptable(true, 60.0, None, 60.0, 10, 100)); // no video stream
        assert!(!acceptable(true, 60.0, Some(60.0), 60.0, 100, 100)); // not smaller
    }

    #[test]
    fn encoder_order() {
        let s = |l: &[&str]| l.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let first = if PREFER_AV1 { "av1_nvenc" } else { "hevc_nvenc" };
        assert_eq!(pick(&s(&["av1_nvenc"]), &s(&["hevc_nvenc"]), true).as_deref(), Some(first));
        assert_eq!(pick(&[], &s(&["hevc_amf"]), true).as_deref(), Some("hevc_amf"));
        assert_eq!(pick(&[], &[], true).as_deref(), Some("libx265"));
        assert_eq!(pick(&[], &[], false), None);
    }

    /// Real run: CL_FFMPEG=path to ffmpeg.exe, CL_SRC=test video.
    #[test]
    #[ignore]
    fn real_slim() {
        let (Ok(ff), Ok(src)) = (std::env::var("CL_FFMPEG"), std::env::var("CL_SRC")) else { return };
        let (ff, src) = (PathBuf::from(ff), PathBuf::from(src));
        let info = ffmpeg::probe(&ff, &src).unwrap();
        let size = std::fs::metadata(&src).unwrap().len() as i64;
        for enc in ffmpeg::detect_av1(&ff).iter().chain(ffmpeg::detect_hevc(&ff)).cloned().chain(["libx265".to_string()]) {
            let tmp = with_ext(&src, &format!("{enc}.{PART_EXT}"));
            let kbps = target_kbps(source_kbps(size, info.duration, info.has_audio)).unwrap();
            let p = AtomicU32::new(0);
            let t = std::time::Instant::now();
            ffmpeg::run_progress(slim_cmd(&ff, &src, &tmp, &enc, kbps, 60), info.duration, &p, &|| false).unwrap();
            let new = verified(&ff, &tmp, info.duration, size, &enc).unwrap();
            let n = ffmpeg::probe(&ff, &tmp).unwrap();
            println!("{enc}: {kbps} kb/s, {size} -> {new} bytes ({:.0} %), {:.2} s -> {:.2} s, {}p {}, {:.1} s", new as f64 * 100.0 / size as f64, info.duration, n.duration, n.height, n.codec, t.elapsed().as_secs_f64());
            assert_eq!(p.load(Ordering::Relaxed), 1000);
            let _ = std::fs::remove_file(&tmp);
        }
    }

    #[test]
    fn temp_names() {
        assert_eq!(with_ext(Path::new("C:\\v\\a b.mp4"), PART_EXT), PathBuf::from("C:\\v\\a b.mp4.slim.part"));
    }
}
