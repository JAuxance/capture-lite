//! Raccourcis globaux (fonctionnent même quand le jeu a le focus).

use crate::recorder::{self, Action, Shared};
use crate::settings::Settings;
use global_hotkey::{hotkey::HotKey, GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

pub struct Hotkeys {
    manager: GlobalHotKeyManager,
    registered: Vec<HotKey>,
    map: Arc<Mutex<HashMap<u32, Action>>>,
}

pub fn parse(s: &str) -> Result<HotKey, String> {
    s.trim().parse::<HotKey>().map_err(|e| e.to_string())
}

impl Hotkeys {
    /// Doit être créé sur le thread principal (boucle d'évènements Win32).
    pub fn new(shared: Shared) -> Result<Self, String> {
        let manager = GlobalHotKeyManager::new().map_err(|e| e.to_string())?;
        let map: Arc<Mutex<HashMap<u32, Action>>> = Arc::new(Mutex::new(HashMap::new()));
        let m2 = map.clone();
        std::thread::spawn(move || {
            let rx = GlobalHotKeyEvent::receiver();
            while let Ok(ev) = rx.recv() {
                if ev.state != HotKeyState::Pressed {
                    continue;
                }
                let action = m2.lock().unwrap().get(&ev.id).copied();
                if let Some(a) = action {
                    recorder::dispatch(&shared, a);
                }
            }
        });
        Ok(Self { manager, registered: Vec::new(), map })
    }

    pub fn apply(&mut self, s: &Settings) -> Vec<String> {
        for hk in self.registered.drain(..) {
            let _ = self.manager.unregister(hk);
        }
        let mut map = self.map.lock().unwrap();
        map.clear();
        let mut errors = Vec::new();
        // Enregistrement, et clip instantané (dernières secondes d'un enregistrement
        // en cours) s'il est activé : sinon sa touche reste libre pour les jeux.
        let clip = if s.instant_clip { s.hotkey_save_replay.as_str() } else { "" };
        for (txt, action) in [(s.hotkey_toggle_record.as_str(), Action::ToggleRecord), (clip, Action::SaveReplay)] {
            if txt.trim().is_empty() {
                continue;
            }
            match parse(txt) {
                Ok(hk) => match self.manager.register(hk.clone()) {
                    Ok(()) => {
                        map.insert(hk.id(), action);
                        self.registered.push(hk);
                    }
                    Err(e) => errors.push(format!("Raccourci « {txt} » indisponible : {e}")),
                },
                Err(e) => errors.push(format!("Raccourci « {txt} » invalide : {e}")),
            }
        }
        errors
    }
}
