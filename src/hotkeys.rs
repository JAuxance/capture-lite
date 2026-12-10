//! Global shortcuts (they work even while the game has the focus).
//!
//! Registers the hotkeys chosen in the settings with Windows and forwards
//! each press to the recorder as an [`Action`].

use crate::i18n::trf;
use crate::recorder::{self, Action, Shared};
use crate::settings::Settings;
use global_hotkey::{hotkey::HotKey, GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// Owns the registered global hotkeys and their mapping to recorder actions.
pub struct Hotkeys {
    /// Handle on the OS registration; dropping it unregisters everything.
    manager: GlobalHotKeyManager,
    /// Hotkeys currently registered, so they can be released before re-applying.
    registered: Vec<HotKey>,
    /// Hotkey id -> action, shared with the listener thread.
    map: Arc<Mutex<HashMap<u32, Action>>>,
}

/// Parses a shortcut as typed in the settings ("F9", "Ctrl+Shift+R"…).
/// The error text comes from the hotkey library.
pub fn parse(s: &str) -> Result<HotKey, String> {
    s.trim().parse::<HotKey>().map_err(|e| e.to_string())
}

impl Hotkeys {
    /// Must be created on the main thread (Win32 event loop).
    pub fn new(shared: Shared) -> Result<Self, String> {
        let manager = GlobalHotKeyManager::new().map_err(|e| e.to_string())?;
        let map: Arc<Mutex<HashMap<u32, Action>>> = Arc::new(Mutex::new(HashMap::new()));
        let m2 = map.clone();
        // Events are delivered on a channel; a dedicated thread drains it so
        // shortcuts keep working while the UI is hidden and not repainting.
        std::thread::spawn(move || {
            let rx = GlobalHotKeyEvent::receiver();
            while let Ok(ev) = rx.recv() {
                // Act on key down only, otherwise each press would fire twice.
                if ev.state != HotKeyState::Pressed {
                    continue;
                }
                // Copy the action out so the lock is not held during dispatch.
                let action = m2.lock().unwrap().get(&ev.id).copied();
                // Async: a stop can wait seconds for FFmpeg, and a press queued
                // behind it would then start a recording nobody asked for
                // (`dispatch` ignores presses made while a stop is running).
                if let Some(a) = action {
                    recorder::dispatch_async(&shared, a);
                }
            }
        });
        Ok(Self { manager, registered: Vec::new(), map })
    }

    /// Re-registers the hotkeys from the settings. Returns one user-facing
    /// message per shortcut that could not be parsed or registered (typically
    /// because another app already owns it).
    pub fn apply(&mut self, s: &Settings) -> Vec<String> {
        // Release everything first: a changed key must free the old one.
        self.suspend();
        let mut map = self.map.lock().unwrap();
        let mut errors = Vec::new();
        // Recording, plus the instant clip (last seconds of a recording in
        // progress) if it is enabled: otherwise its key stays free for games.
        let clip = if s.instant_clip { s.hotkey_save_replay.as_str() } else { "" };
        // Players overlay in game, Mini Lookout otherwise.
        let mini = s.hotkey_mini.as_str();
        for (txt, action) in [(s.hotkey_toggle_record.as_str(), Action::ToggleRecord), (clip, Action::SaveReplay), (mini, Action::ToggleMini)] {
            if txt.trim().is_empty() {
                continue;
            }
            match parse(txt) {
                Ok(hk) => match self.manager.register(hk.clone()) {
                    Ok(()) => {
                        map.insert(hk.id(), action);
                        self.registered.push(hk);
                    }
                    Err(e) => errors.push(trf("Shortcut \"{key}\" unavailable: {e}", &[("key", &txt), ("e", &e)])),
                },
                Err(e) => errors.push(trf("Shortcut \"{key}\" invalid: {e}", &[("key", &txt), ("e", &e)])),
            }
        }
        errors
    }

    /// Unregisters every shortcut until the next `apply`. Windows never sends
    /// a registered key to the window, so this is needed while a new shortcut
    /// is being captured (otherwise F9 would start a recording instead).
    pub fn suspend(&mut self) {
        for hk in self.registered.drain(..) {
            let _ = self.manager.unregister(hk);
        }
        self.map.lock().unwrap().clear();
    }
}
