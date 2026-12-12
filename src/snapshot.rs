//! Snapshot mode, to check the interface without clicking through it: with
//! `LOOKOUT_SNAPSHOT=<folder>` (and preferably `CAPTURE_LITE_DATA` pointing to a
//! copy of the data), the app starts no capture, no hotkeys and no network; it
//! goes through each scene of `LOOKOUT_SNAPSHOT_SHOTS` (or the default list),
//! saves a PNG image of it, then exits.
//!
//! This module holds the environment handling, the scene list, the progress
//! state and the PNG writer. The code that drives the UI into each scene lives
//! in `app/snap.rs`; `main.rs` checks `active()` to skip the background
//! services.

use eframe::egui;
use std::path::PathBuf;

/// Output folder for the screenshots, from `LOOKOUT_SNAPSHOT`; `None` when
/// snapshot mode is off.
pub fn dir() -> Option<PathBuf> {
    std::env::var_os("LOOKOUT_SNAPSHOT").map(PathBuf::from)
}

/// Window size for the screenshots, from `LOOKOUT_SNAPSHOT_SIZE` ("WIDTHxHEIGHT"),
/// to check how the interface fits in a small window. `None` outside
/// snapshot mode or when unset.
pub fn size() -> Option<[f32; 2]> {
    dir()?;
    let s = std::env::var("LOOKOUT_SNAPSHOT_SIZE").ok()?;
    let (w, h) = s.split_once('x')?;
    Some([w.trim().parse().ok()?, h.trim().parse().ok()?])
}

/// Interface language forced by `LOOKOUT_SNAPSHOT_LANG` (`fr` or `en`), to
/// capture both languages from the same data. `None` outside snapshot mode.
pub fn language() -> Option<crate::i18n::Language> {
    dir()?;
    match std::env::var("LOOKOUT_SNAPSHOT_LANG").ok()?.as_str() {
        "fr" => Some(crate::i18n::Language::French),
        "en" => Some(crate::i18n::Language::English),
        _ => None,
    }
}

/// Whether the app runs in snapshot mode.
pub fn active() -> bool {
    dir().is_some()
}

/// Scenes to capture, in order: the comma-separated `LOOKOUT_SNAPSHOT_SHOTS`
/// list if set, otherwise `DEFAULT`.
pub fn shots() -> Vec<String> {
    match std::env::var("LOOKOUT_SNAPSHOT_SHOTS") {
        Ok(s) if !s.trim().is_empty() => s.split(',').map(|x| x.trim().to_string()).collect(),
        _ => DEFAULT.iter().map(|s| s.to_string()).collect(),
    }
}

/// Default scene list. Each name is also the PNG file name. A `light-` prefix
/// selects the light theme; `settings-<tab>` opens a settings tab and
/// `league-<page>[-<tab>]` a page of the League section. Further
/// scenes understood by `App::set_scene` but not captured by default:
/// `sidebar-collapsed`, `tiles-small`, `tiles-large`, `player-paused`,
/// `player-trim`.
pub const DEFAULT: &[&str] = &[
    "library",
    "library-empty",
    "player",
    "settings-general",
    "settings-recording",
    "settings-library",
    "settings-coach",
    "league-ongoing",
    "league-ongoing-settings",
    "league-history",
    "league-assistant",
    "league-assistant-alerts",
    "league-assistant-game",
    "league-automation",
    "league-automation-select",
    "league-automation-champ",
    "league-automation-misc",
    "league-toolkit",
    "league-toolkit-queue",
    "league-toolkit-champ",
    "league-toolkit-profile",
    "league-toolkit-friends",
    "league-overlay",
    "league-loading",
    "light-league-overlay",
    "light-library",
    "light-settings-general",
    "dialog-follow",
    "toast",
];

/// Progress through the scene list.
#[derive(Default)]
pub struct State {
    /// Index of the current scene in `shots()`.
    pub index: usize,
    /// Frames rendered since the current scene was set up; the screenshot is
    /// requested only after a delay, to let thumbnails and animations settle.
    pub frames: u32,
    /// Whether the screenshot of the current scene has been requested (so it is
    /// asked for only once).
    pub requested: bool,
}

/// Saves the received image (`Event::Screenshot`) as `<name>.png` in the
/// snapshot folder. Errors are ignored: this is a developer tool.
pub fn save(name: &str, img: &egui::ColorImage) {
    let Some(dir) = dir() else { return };
    let _ = std::fs::create_dir_all(&dir);
    let [w, h] = img.size;
    // Flatten egui's Color32 pixels into the raw RGBA buffer the `image` crate
    // expects.
    let mut buf = Vec::with_capacity(w * h * 4);
    for c in &img.pixels {
        buf.extend_from_slice(&c.to_array());
    }
    if let Some(png) = image::RgbaImage::from_raw(w as u32, h as u32, buf) {
        let _ = png.save(dir.join(format!("{name}.png")));
    }
}
