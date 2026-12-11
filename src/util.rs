//! Small shared helpers used all over the app: the app name constants, unique
//! file naming, human-readable formatting (durations, sizes, dates, day
//! headers), and thin wrappers around Windows shell tools (Explorer, the
//! default browser, the "run at startup" registry value).
//!
//! Everything here is stateless; the UI modules call these directly.

use crate::i18n::{tr, trf, trk};
use chrono::{Datelike, Local, TimeZone};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Display name of the app (window titles, registry "Run" value name).
pub const APP_NAME: &str = "Lookout";
/// Identifier without spaces: used for folders, the exe name and keys.
pub const APP_ID: &str = "Lookout"; // no space: folders, exe, keys
/// Donation page, opened from Settings › General.
pub const SUPPORT_URL: &str = "https://buymeacoffee.com/auxance";

/// Current time as Unix milliseconds (UTC), the timestamp unit used by the database.
pub fn now_ms() -> f64 {
    chrono::Utc::now().timestamp_millis() as f64
}

/// Builds a path `dir/prefix YYYY-MM-DD HH-MM-SS.ext` that does not exist yet.
/// Two files created within the same second get a " (2)", " (3)"… suffix
/// instead of overwriting each other.
pub fn unique_path(dir: &Path, prefix: &str, ext: &str) -> PathBuf {
    // Dashes instead of colons in the time: ':' is not allowed in Windows file names.
    let stamp = Local::now().format("%Y-%m-%d %H-%M-%S");
    let mut p = dir.join(format!("{prefix} {stamp}.{ext}"));
    let mut n = 2;
    while p.exists() {
        p = dir.join(format!("{prefix} {stamp} ({n}).{ext}"));
        n += 1;
    }
    p
}

/// Same naming as `unique_path`, but the name is reserved by creating the
/// file (empty) atomically: checking `exists()` alone races with FFmpeg,
/// which only creates the file later, so two videos saved within the same
/// second could get the same path. The caller lets FFmpeg overwrite the
/// placeholder (`-y`) and must remove it if the job fails.
pub fn reserve_unique_path(dir: &Path, prefix: &str, ext: &str) -> std::io::Result<PathBuf> {
    let stamp = Local::now().format("%Y-%m-%d %H-%M-%S");
    let mut p = dir.join(format!("{prefix} {stamp}.{ext}"));
    let mut n = 2;
    loop {
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&p) {
            Ok(_) => return Ok(p),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                p = dir.join(format!("{prefix} {stamp} ({n}).{ext}"));
                n += 1;
            }
            Err(e) => return Err(e),
        }
    }
}

/// Formats a duration in seconds as `m:ss`, or `h:mm:ss` from one hour up.
/// Negative values are clamped to zero.
pub fn fmt_dur(secs: f64) -> String {
    let s = secs.max(0.0).floor() as u64;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

/// Formats a byte count with decimal units ("1.4 GB", "250 MB", "12 KB"),
/// matching what Windows Explorer users expect for disk space.
pub fn fmt_size(bytes: i64) -> String {
    let b = bytes.max(0) as f64;
    if b >= 1e9 {
        format!("{:.1} GB", b / 1e9)
    } else if b >= 1e6 {
        format!("{:.0} MB", b / 1e6)
    } else {
        format!("{:.0} KB", b / 1e3)
    }
}

/// Month names, indexed by `month0()` (0 = January).
const MOIS: [&str; 12] =
    [trk("January"), trk("February"), trk("March"), trk("April"), trk("May"), trk("June"), trk("July"), trk("August"), trk("September"), trk("October"), trk("November"), trk("December")];
/// Weekday names, indexed by `num_days_from_monday()` (0 = Monday).
const JOURS: [&str; 7] = [trk("Monday"), trk("Tuesday"), trk("Wednesday"), trk("Thursday"), trk("Friday"), trk("Saturday"), trk("Sunday")];

/// Local time of day of a Unix-ms timestamp, as `HH:MM` (24-hour clock).
/// Returns an empty string for an out-of-range timestamp.
pub fn fmt_time(ms: f64) -> String {
    Local.timestamp_millis_opt(ms as i64).single().map(|d| d.format("%H:%M").to_string()).unwrap_or_default()
}

/// Full local date and time of a Unix-ms timestamp: "December 8, 2026 at 18:17".
/// Returns an empty string for an out-of-range timestamp.
pub fn fmt_date_long(ms: f64) -> String {
    match Local.timestamp_millis_opt(ms as i64).single() {
        Some(d) => {
            let month = tr(MOIS[d.month0() as usize]);
            trf("{month} {day}, {year} at {time}", &[("month", &month), ("day", &d.day()), ("year", &d.year()), ("time", &d.format("%H:%M"))])
        }
        None => String::new(),
    }
}

/// Grouping key for a calendar day (yyyymmdd), in local time.
pub fn day_key(ms: f64) -> i32 {
    Local.timestamp_millis_opt(ms as i64).single().map(|d| d.year() * 10000 + d.month() as i32 * 100 + d.day() as i32).unwrap_or(0)
}

/// Header shown above a day of videos: "Today", "Yesterday", or
/// "Saturday, November 22" (with the year appended when it is not the current one).
pub fn day_label(ms: f64) -> String {
    let Some(d) = Local.timestamp_millis_opt(ms as i64).single() else { return String::new() };
    let today = Local::now().date_naive();
    let day = d.date_naive();
    if day == today {
        return tr("Today").into();
    }
    if Some(day) == today.pred_opt() {
        return tr("Yesterday").into();
    }
    let (wd, month) = (tr(JOURS[d.weekday().num_days_from_monday() as usize]), tr(MOIS[d.month0() as usize]));
    let s = if d.year() != today.year() {
        trf("{weekday}, {month} {day}, {year}", &[("weekday", &wd), ("month", &month), ("day", &d.day()), ("year", &d.year())])
    } else {
        trf("{weekday}, {month} {day}", &[("weekday", &wd), ("month", &month), ("day", &d.day())])
    };
    // Capitalise the first letter (a no-op now that the day names are already
    // capitalised, kept so the label stays correct whatever the name tables hold).
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
}

/// Display name of a video kind. The `kind` values are the ones stored in the
/// database ("replay", "recording", "clip"); anything else falls back to "Video".
pub fn kind_label(kind: &str) -> &'static str {
    match kind {
        "replay" => tr("Replay"),
        "recording" => tr("Recording"),
        "clip" => tr("Clip"),
        _ => tr("Video"),
    }
}

/// Opens the video with the default Windows player.
#[allow(dead_code)]
pub fn open_external(path: &str) {
    let _ = Command::new(system_tool("explorer.exe")).arg(path).spawn();
}

/// Opens the URL in the user's default browser, whichever it is (through an
/// absolute System32 path).
pub fn open_url(url: &str) {
    let mut c = Command::new(system_tool("rundll32.exe"));
    c.args(["url.dll,FileProtocolHandler", url]);
    let _ = c.spawn();
}

/// Opens Explorer with the file selected.
pub fn reveal(path: &str) {
    let mut c = Command::new(system_tool("explorer.exe"));
    #[cfg(windows)]
    {
        // `raw_arg` because Explorer parses "/select," itself: the standard
        // Rust quoting would wrap the whole argument and break the switch.
        use std::os::windows::process::CommandExt;
        c.raw_arg(format!("/select,\"{path}\""));
    }
    let _ = c.spawn();
}

/// Absolute path of a Windows tool (System32), so a same-named program dropped
/// in the current folder or in the PATH is never launched instead.
pub fn system_tool(exe: &str) -> std::path::PathBuf {
    let root = std::env::var_os("SystemRoot").map(std::path::PathBuf::from).unwrap_or_else(|| "C:\\Windows".into());
    // explorer.exe lives directly in the Windows folder, not in System32.
    if exe == "explorer.exe" {
        root.join(exe)
    } else {
        root.join("System32").join(exe)
    }
}

/// Shortens `s` to at most `max` characters, ending with "…" when it was cut.
/// Counts characters, not bytes, so accented text is never split mid-character.
pub fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() > max {
        format!("{}…", s.chars().take(max.saturating_sub(1)).collect::<String>())
    } else {
        s.to_string()
    }
}

/// Per-user registry key listing the programs Windows starts at sign-in.
const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";

/// Adds the app to / removes it from Windows startup (it then starts minimized).
pub fn set_autostart(on: bool) {
    // A test instance (separate data folder) must never take over the
    // startup entry of the real installation.
    if std::env::var_os("CAPTURE_LITE_DATA").is_some() {
        return;
    }
    // `reg.exe` is used rather than a registry crate: no extra dependency, and
    // HKCU needs no elevation.
    let mut c = Command::new(system_tool("reg.exe"));
    crate::ffmpeg::no_window(&mut c);
    if on {
        let Ok(exe) = std::env::current_exe() else { return };
        c.args(["add", RUN_KEY, "/v", APP_NAME, "/t", "REG_SZ", "/d"])
            .arg(format!("\"{}\" --minimized", exe.to_string_lossy()))
            .arg("/f");
    } else {
        c.args(["delete", RUN_KEY, "/v", APP_NAME, "/f"]);
    }
    let _ = c.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status();
    // Clean up the old registry value (from before the rename). "Capture Lite"
    // is the legacy value name: it is data, do not change it.
    let mut old = Command::new(system_tool("reg.exe"));
    crate::ffmpeg::no_window(&mut old);
    old.args(["delete", RUN_KEY, "/v", "Capture Lite", "/f"]);
    let _ = old.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status();
}

/// Reads a JSON object into `T`, tolerating invalid fields: a top-level field
/// that does not fit `T` (unknown enum value written by another version, wrong
/// type) keeps its default instead of making the whole object unreadable.
/// None when the text is not a JSON object at all.
pub fn lenient_json<T>(text: &str) -> Option<T>
where
    T: Default + serde::Serialize + serde::de::DeserializeOwned,
{
    if let Ok(v) = serde_json::from_str::<T>(text) {
        return Some(v);
    }
    let serde_json::Value::Object(stored) = serde_json::from_str(text).ok()? else { return None };
    let serde_json::Value::Object(mut good) = serde_json::to_value(T::default()).ok()? else { return None };
    for (k, v) in stored {
        let before = good.insert(k.clone(), v);
        if serde_json::from_value::<T>(serde_json::Value::Object(good.clone())).is_err() {
            match before {
                Some(b) => good.insert(k, b),
                None => good.remove(&k),
            };
        }
    }
    serde_json::from_value(serde_json::Value::Object(good)).ok()
}

#[cfg(test)]
mod lenient_tests {
    use super::lenient_json;
    use crate::settings::Settings;

    #[test]
    fn one_bad_field_keeps_the_rest() {
        let mut v = serde_json::to_value(Settings::default()).unwrap();
        v["replay_secs"] = serde_json::json!(42);
        v["language"] = serde_json::json!("not-a-language");
        v["max_storage_gb"] = serde_json::json!("oops");
        let s: Settings = lenient_json(&v.to_string()).unwrap();
        assert_eq!(s.replay_secs, 42);
        assert_eq!(s.language, Settings::default().language);
        assert_eq!(s.max_storage_gb, Settings::default().max_storage_gb);
        assert!(lenient_json::<Settings>("not json").is_none());
    }
}
