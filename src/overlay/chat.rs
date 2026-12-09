//! Reads the LoL chat on screen (Windows' built-in OCR) to track the enemy
//! summoner spells that allies call out, and holds the state of the game
//! settings the overlay depends on (borderless windowed mode, timestamps in
//! chat).
//!
//! A dedicated thread ([`spawn`]) captures the chat area during games, runs
//! OCR on it when it changes and publishes the recognised lines in
//! `CHAT_LINES`; the overlay's timer logic (`timers.rs`) interprets them.
//!
//! Nothing is read from the game's memory, nothing is typed on the player's
//! behalf, and nothing is modified (game config, Windows languages) without
//! the user clicking in the settings.

use super::CHAT_LINES;
use crate::chat_ocr;
use crate::i18n::tr;
use crate::recorder::Shared;
use std::hash::{Hash, Hasher};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Chat reading language, as exposed to the app (settings page).
#[derive(Clone, Debug, PartialEq)]
pub struct OcrLang {
    /// Wanted language ("zh-Hans-CN"…), derived from the LoL client language.
    pub wanted: String,
    /// Installed OCR language that fits, `None` if one must be installed.
    pub usable: Option<String>,
    /// Windows capability to install in that case.
    pub capability: String,
}

/// Result of the last language detection, shared with the settings page.
static LANG: Mutex<Option<OcrLang>> = Mutex::new(None);

/// Last detected language (`None` until a first check has been made).
pub fn lang() -> Option<OcrLang> {
    LANG.lock().ok().and_then(|l| l.clone())
}

/// Re-checks the language (after an installation).
pub fn refresh_lang() -> OcrLang {
    let l = detect_lang();
    if let Ok(mut g) = LANG.lock() {
        *g = Some(l.clone());
    }
    l
}

/// Last game config status read by the chat thread.
static CFG: Mutex<Option<crate::lol_config::LolCfgStatus>> = Mutex::new(None);
/// Message of the last "Fix" action and when it was produced.
static FIX: Mutex<Option<(String, Instant)>> = Mutex::new(None);

/// Last known state of the game config (`None`: not read yet, or not found).
/// Re-read by the chat thread every ~5 s out of game: never on every frame.
pub fn cfg_status() -> Option<crate::lol_config::LolCfgStatus> {
    CFG.lock().ok().and_then(|c| *c)
}

/// Re-reads the game config right away (after a click on "Fix").
pub fn refresh_cfg_status() {
    let s = crate::lol_config::status();
    if let Ok(mut c) = CFG.lock() {
        *c = s;
    }
}

/// Result of the last "Fix" of the settings, kept for 10 s.
pub fn fix_result() -> Option<String> {
    FIX.lock().ok().and_then(|f| f.clone()).filter(|(_, at)| at.elapsed() < Duration::from_secs(10)).map(|(m, _)| m)
}

/// Fixes a game setting at the user's request (never on its own), then
/// re-reads the state. `apply` is one of the `lol_config` fixers; its error
/// string is already a user-facing message.
pub fn fix(apply: fn() -> Result<bool, String>) {
    let msg = match apply() {
        Ok(_) => tr("Setting fixed").to_string(),
        Err(e) => e,
    };
    if let Ok(mut f) = FIX.lock() {
        *f = Some((msg, Instant::now()));
    }
    refresh_cfg_status();
}

/// Works out which OCR language matches the game client's locale and whether
/// Windows has it installed.
fn detect_lang() -> OcrLang {
    let locale = crate::lol_config::game_locale().unwrap_or_default();
    let (tag, cap) = chat_ocr::ocr_language_for(&locale);
    let usable = pick_language(&chat_ocr::available_languages(), tag);
    OcrLang { wanted: tag.to_string(), usable, capability: cap.to_string() }
}

/// Installed language matching `wanted`: same language and same script
/// ("zh-Hans-CN" accepts "zh-Hans" or "zh-CN", not "zh-Hant-TW").
pub fn pick_language(available: &[String], wanted: &str) -> Option<String> {
    // An exact tag match wins.
    if let Some(a) = available.iter().find(|a| a.eq_ignore_ascii_case(wanted)) {
        return Some(a.clone());
    }
    // Splits a BCP-47 tag into (language, script, region): the script is the
    // 4-letter subtag, the region the 2-letter one.
    let parts = |t: &str| {
        let t = t.to_ascii_lowercase();
        let mut it = t.split('-');
        let lang = it.next().unwrap_or("").to_string();
        let rest: Vec<String> = it.map(str::to_string).collect();
        let script = rest.iter().find(|p| p.len() == 4).cloned();
        let region = rest.iter().find(|p| p.len() == 2).cloned();
        (lang, script, region)
    };
    // For Chinese, the script is inferred from the region when not given.
    let script_of = |(l, s, r): (String, Option<String>, Option<String>)| {
        let s = s.or_else(|| match (l.as_str(), r.as_deref()) {
            ("zh", Some("tw" | "hk" | "mo")) => Some("hant".into()),
            ("zh", Some(_)) => Some("hans".into()),
            _ => None,
        });
        (l, s)
    };
    let (wl, ws) = script_of(parts(wanted));
    // Same language; scripts must agree when both sides have one.
    available
        .iter()
        .find(|a| {
            let (al, as_) = script_of(parts(a));
            al == wl && (ws.is_none() || as_.is_none() || as_ == ws)
        })
        .cloned()
}

/// Thread: reads the chat during games; between games it only re-reads the
/// game config status and the reading language.
pub fn spawn(shared: Shared) {
    let _ = std::thread::Builder::new().name("lookout-chat".into()).spawn(move || run(shared));
}

/// Chat diagnostic log (`chat.log`, next to `overlay.log`): every message
/// read and what the overlay made of it.
pub fn log(line: &str) {
    use std::io::Write;
    let path = crate::paths::get().capture_log.with_file_name("chat.log");
    // Crude rotation: start over once the file exceeds 512 KB.
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > 512 * 1024) {
        let _ = std::fs::remove_file(&path);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(f, "{} {line}", chrono::Local::now().format("%Y-%m-%d %H:%M:%S"));
    }
}

/// Image of the area being read (`chat-zone.png`), to check that it covers the chat.
fn save_zone(img: &chat_ocr::Bgra) {
    // Capture is BGRA with an undefined alpha channel: convert to opaque RGBA.
    let mut rgba = img.px.clone();
    for p in rgba.chunks_exact_mut(4) {
        p.swap(0, 2);
        p[3] = 255;
    }
    let path = crate::paths::get().capture_log.with_file_name("chat-zone.png");
    if let Some(im) = image::RgbaImage::from_raw(img.w, img.h, rgba) {
        let _ = im.save(path);
    }
}

/// Body of the chat thread.
fn run(shared: Shared) {
    // Settings snapshot: whether to read the chat, and whether the overlay is on at all.
    let mut read_chat = false;
    let mut overlay = false;
    // Language resolved for the current game (reset between games).
    let mut game_lang: Option<OcrLang> = None;
    let mut lang_checked_at = Instant::now();
    let mut cfg_checked_at: Option<Instant> = None;
    // Hash of the last captured image: OCR only runs when the pixels change.
    let mut last_hash = 0u64;
    // Last OCR error logged, so a persistent failure is not logged on every pass.
    let mut last_error = String::new();
    // Whether the diagnostic image of the area was saved for this game.
    let mut zone_saved = false;
    let started = Instant::now();
    loop {
        // `try_lock`: never block behind the recorder; keep the previous
        // values if the lock is busy.
        if let Ok(r) = shared.try_lock() {
            let s = &r.settings;
            overlay = s.overlay_enabled;
            read_chat = s.overlay_enabled && s.overlay_flash && s.overlay_chat;
        }
        let live = crate::lol::live().is_some();
        if !live {
            game_lang = None;
            last_hash = 0;
            zone_saved = false;
            // Game settings (borderless, chat timestamps): only read, for
            // the warnings in the settings page. Nothing is written here.
            if overlay && cfg_checked_at.is_none_or(|t| t.elapsed() > Duration::from_secs(5)) {
                cfg_checked_at = Some(Instant::now());
                refresh_cfg_status();
            }
            // Reading language: checked every 30 s out of game. If it is
            // missing, the settings offer to install it (never on its own).
            // The first check waits 20 s after launch to keep startup light.
            if read_chat && started.elapsed() > Duration::from_secs(20) && lang_checked_at.elapsed() > Duration::from_secs(30) {
                lang_checked_at = Instant::now();
                refresh_lang();
            }
            std::thread::sleep(Duration::from_secs(2));
            continue;
        }

        // The overlay window thread publishes where the chat is on screen;
        // until it has, or when chat reading is off, just wait.
        let area = super::win::CHAT_AREA.lock().ok().and_then(|a| *a);
        let Some(area) = area.filter(|_| read_chat) else {
            std::thread::sleep(Duration::from_millis(500));
            continue;
        };
        // Language: once per game, then every 30 s if it is missing
        // (it may get installed during the game).
        let stale = game_lang.as_ref().is_some_and(|l| l.usable.is_none()) && lang_checked_at.elapsed() > Duration::from_secs(30);
        if game_lang.is_none() || stale {
            let l = refresh_lang();
            lang_checked_at = Instant::now();
            if game_lang.as_ref() != Some(&l) {
                match &l.usable {
                    Some(t) => super::win::log(&format!("chat: reading in {t}")),
                    None => super::win::log(&format!("chat: language {} missing from Windows, reading disabled", l.wanted)),
                }
            }
            game_lang = Some(l);
        }
        let Some(tag) = game_lang.as_ref().and_then(|l| l.usable.clone()) else {
            std::thread::sleep(Duration::from_secs(1));
            continue;
        };

        let started = Instant::now();
        if let Some(img) = chat_ocr::capture(area.x, area.y, area.w, area.h) {
            if !zone_saved {
                zone_saved = true;
                save_zone(&img);
                log(&format!("area read {area:?} (chat-zone.png), language {tag}"));
            }
            let mut h = std::collections::hash_map::DefaultHasher::new();
            img.px.hash(&mut h);
            let hash = h.finish();
            if hash != last_hash {
                last_hash = hash;
                // 2× upscale: the chat font is small and the OCR engine is
                // noticeably more accurate on larger glyphs.
                match chat_ocr::recognize(&chat_ocr::upscale(&img, 2), &tag) {
                    Ok(lines) => {
                        last_error.clear();
                        // Full state of the chat: the overlay compares it with
                        // the previous one to handle only the new messages.
                        if let Ok(mut c) = CHAT_LINES.lock() {
                            *c = Some(super::timers::join_wrapped(&lines));
                        }
                    }
                    Err(e) if e != last_error => {
                        super::win::log(&format!("chat: OCR error ({e})"));
                        last_error = e;
                    }
                    Err(_) => {}
                }
            }
        }
        // ~0.6 s between two reads, whatever the OCR time (and at least 150 ms of rest).
        std::thread::sleep(Duration::from_millis(600).saturating_sub(started.elapsed()).max(Duration::from_millis(150)));
    }
}

#[cfg(test)]
mod tests {
    use super::pick_language;

    /// Builds an owned list of language tags.
    fn v(t: &[&str]) -> Vec<String> {
        t.iter().map(|s| s.to_string()).collect()
    }

    /// Exact, script-compatible and region-only matches; mismatched scripts or
    /// languages are refused. The tags are data (BCP-47 language tags).
    #[test]
    fn picks_matching_ocr_language() {
        assert_eq!(pick_language(&v(&["en-US", "zh-Hans-CN"]), "zh-Hans-CN").as_deref(), Some("zh-Hans-CN"));
        assert_eq!(pick_language(&v(&["en-US", "zh-CN"]), "zh-Hans-CN").as_deref(), Some("zh-CN"));
        assert_eq!(pick_language(&v(&["en-US", "zh-Hans"]), "zh-Hans-CN").as_deref(), Some("zh-Hans"));
        assert_eq!(pick_language(&v(&["en-US", "zh-Hant-TW"]), "zh-Hans-CN"), None);
        assert_eq!(pick_language(&v(&["en-GB"]), "en-US").as_deref(), Some("en-GB"));
        assert_eq!(pick_language(&v(&["fr-FR"]), "en-US"), None);
    }
}
