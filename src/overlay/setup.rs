//! State of the game setting the overlay depends on (borderless windowed
//! mode), for the warning in the settings page.
//!
//! A small thread re-reads the game config every few seconds out of game,
//! while the overlay is switched on. Nothing is written to the game config
//! unless the user clicks "Fix" in the settings, with the game closed.

use crate::i18n::tr;
use crate::recorder::Shared;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Last game config status read.
static CFG: Mutex<Option<crate::lol_config::LolCfgStatus>> = Mutex::new(None);
/// Message of the last "Fix" action and when it was produced.
static FIX: Mutex<Option<(String, Instant)>> = Mutex::new(None);

/// Last known state of the game config (`None`: not read yet, or not found).
pub fn cfg_status() -> Option<crate::lol_config::LolCfgStatus> {
    CFG.lock().ok().and_then(|c| *c)
}

/// Re-reads the game config right away.
fn refresh_cfg_status() {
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

/// Thread: re-reads the game config every 5 s out of game while the overlay
/// is on. During a game the config cannot change, so it only waits.
pub fn spawn(shared: Shared) {
    let _ = std::thread::Builder::new().name("lookout-overlay-cfg".into()).spawn(move || {
        let mut overlay = false;
        loop {
            // `try_lock`: never block behind the recorder.
            if let Ok(r) = shared.try_lock() {
                overlay = r.settings.overlay_enabled;
            }
            if overlay && crate::lol::live().is_none() {
                refresh_cfg_status();
            }
            std::thread::sleep(Duration::from_secs(5));
        }
    });
}
