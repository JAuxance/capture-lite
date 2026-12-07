use chrono::{Datelike, Local, TimeZone};
use std::path::{Path, PathBuf};
use std::process::Command;

pub const APP_NAME: &str = "Lookout";
pub const APP_ID: &str = "Lookout"; // sans espace : dossiers, exe, clés

pub fn now_ms() -> f64 {
    chrono::Utc::now().timestamp_millis() as f64
}

pub fn unique_path(dir: &Path, prefix: &str, ext: &str) -> PathBuf {
    let stamp = Local::now().format("%Y-%m-%d %H-%M-%S");
    let mut p = dir.join(format!("{prefix} {stamp}.{ext}"));
    let mut n = 2;
    while p.exists() {
        p = dir.join(format!("{prefix} {stamp} ({n}).{ext}"));
        n += 1;
    }
    p
}

pub fn fmt_dur(secs: f64) -> String {
    let s = secs.max(0.0).floor() as u64;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

pub fn fmt_size(bytes: i64) -> String {
    let b = bytes.max(0) as f64;
    if b >= 1e9 {
        format!("{:.1} Go", b / 1e9).replace('.', ",")
    } else if b >= 1e6 {
        format!("{:.0} Mo", b / 1e6)
    } else {
        format!("{:.0} Ko", b / 1e3)
    }
}

const MOIS: [&str; 12] =
    ["janvier", "février", "mars", "avril", "mai", "juin", "juillet", "août", "septembre", "octobre", "novembre", "décembre"];
const JOURS: [&str; 7] = ["lundi", "mardi", "mercredi", "jeudi", "vendredi", "samedi", "dimanche"];

pub fn fmt_time(ms: f64) -> String {
    Local.timestamp_millis_opt(ms as i64).single().map(|d| d.format("%H:%M").to_string()).unwrap_or_default()
}

pub fn fmt_date_long(ms: f64) -> String {
    match Local.timestamp_millis_opt(ms as i64).single() {
        Some(d) => format!("{} {} {} à {}", d.day(), MOIS[d.month0() as usize], d.year(), d.format("%H:%M")),
        None => String::new(),
    }
}

/// Clé de regroupement par jour (aaaammjj).
pub fn day_key(ms: f64) -> i32 {
    Local.timestamp_millis_opt(ms as i64).single().map(|d| d.year() * 10000 + d.month() as i32 * 100 + d.day() as i32).unwrap_or(0)
}

/// « Aujourd'hui », « Hier », « samedi 22 novembre ».
pub fn day_label(ms: f64) -> String {
    let Some(d) = Local.timestamp_millis_opt(ms as i64).single() else { return String::new() };
    let today = Local::now().date_naive();
    let day = d.date_naive();
    if day == today {
        return "Aujourd'hui".into();
    }
    if Some(day) == today.pred_opt() {
        return "Hier".into();
    }
    let wd = JOURS[d.weekday().num_days_from_monday() as usize];
    let mut s = format!("{wd} {} {}", d.day(), MOIS[d.month0() as usize]);
    if d.year() != today.year() {
        s.push_str(&format!(" {}", d.year()));
    }
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
}

pub fn kind_label(kind: &str) -> &'static str {
    match kind {
        "replay" => "Replay",
        "recording" => "Enregistrement",
        "clip" => "Clip",
        _ => "Vidéo",
    }
}

/// Ouvre la vidéo avec le lecteur par défaut de Windows.
#[allow(dead_code)]
pub fn open_external(path: &str) {
    let _ = Command::new(system_tool("explorer.exe")).arg(path).spawn();
}

/// Ouvre un lien http(s) dans le navigateur par défaut (lien déjà vérifié).
pub fn open_url(url: &str) {
    if url.starts_with("https://") || url.starts_with("http://") {
        let mut c = Command::new(system_tool("rundll32.exe"));
        c.args(["url.dll,FileProtocolHandler", url]);
        let _ = c.spawn();
    }
}

/// Ouvre l'Explorateur avec le fichier sélectionné.
pub fn reveal(path: &str) {
    let mut c = Command::new(system_tool("explorer.exe"));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.raw_arg(format!("/select,\"{path}\""));
    }
    let _ = c.spawn();
}

/// Chemin absolu d'un outil de Windows (System32), pour ne jamais lancer un
/// homonyme posé dans le dossier courant ou dans le PATH.
pub fn system_tool(exe: &str) -> std::path::PathBuf {
    let root = std::env::var_os("SystemRoot").map(std::path::PathBuf::from).unwrap_or_else(|| "C:\\Windows".into());
    if exe == "explorer.exe" {
        root.join(exe)
    } else {
        root.join("System32").join(exe)
    }
}

pub fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() > max {
        format!("{}…", s.chars().take(max.saturating_sub(1)).collect::<String>())
    } else {
        s.to_string()
    }
}

const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";

/// Ajoute / retire l'app du lancement au démarrage de Windows (démarrage réduit).
pub fn set_autostart(on: bool) {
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
    // Nettoyage de l'ancienne valeur de registre (avant le renommage).
    let mut old = Command::new(system_tool("reg.exe"));
    crate::ffmpeg::no_window(&mut old);
    old.args(["delete", RUN_KEY, "/v", "Capture Lite", "/f"]);
    let _ = old.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status();
}
