//! Settings of the League client features, saved in `client.json` next to
//! the database. Kept apart from the app settings so each feature owns its
//! own section (see the `Config` struct of each feature module).

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::{OnceLock, RwLock};

/// Every client feature's settings.
#[derive(Serialize, Deserialize, Clone, Default, PartialEq, Debug)]
#[serde(default)]
pub struct Config {
    /// Connection to the client.
    pub connection: Connection,
    pub gameflow: super::gameflow::Config,
    pub select: super::select::Config,
    pub champ_config: super::champ_config::Config,
    pub misc: super::misc::Config,
    pub mute: super::mute::Config,
    pub respawn: super::respawn::Config,
    pub players: super::players::Config,
    pub ongoing: super::ongoing::Config,
}

/// How Lookout connects to the League client.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(default)]
pub struct Connection {
    /// Connect by itself when exactly one client is running.
    pub auto_connect: bool,
    /// Match history source: "lcu" (the client) or "sgp" (Riot's servers,
    /// faster and with more details, through the client's session token).
    pub source: String,
}

impl Default for Connection {
    fn default() -> Self {
        Connection { auto_connect: true, source: "sgp".into() }
    }
}

fn path() -> PathBuf {
    crate::paths::get().db.with_file_name("client.json")
}

fn cell() -> &'static RwLock<Config> {
    static CFG: OnceLock<RwLock<Config>> = OnceLock::new();
    CFG.get_or_init(|| {
        // A missing or unreadable file gives the defaults; unknown or invalid
        // fields fall back to their default thanks to #[serde(default)].
        let cfg = std::fs::read_to_string(path()).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        RwLock::new(cfg)
    })
}

/// Copy of the current settings.
pub fn get() -> Config {
    cell().read().unwrap().clone()
}

/// Changes the settings and saves them if anything changed.
pub fn update(f: impl FnOnce(&mut Config)) {
    let mut g = cell().write().unwrap();
    let before = g.clone();
    f(&mut g);
    if *g != before {
        if let Ok(text) = serde_json::to_string_pretty(&*g) {
            // Write then rename: a crash never leaves a half-written file.
            let tmp = path().with_extension("json.tmp");
            if std::fs::write(&tmp, text).is_ok() {
                let _ = std::fs::rename(&tmp, path());
            }
        }
    }
}
