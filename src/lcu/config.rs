//! Settings of the League client features, saved in `client.json` next to
//! the database. Kept apart from the app settings so each feature owns its
//! own section (see the `Config` struct of each feature module).

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock, RwLock};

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
    /// In-game trinket swap reminders (Support -> Oracle Lens, ADC -> Farsight).
    pub trinket: TrinketReminder,
    /// Player tabs pinned in Match history (restored on startup).
    pub pinned_players: Vec<PinnedPlayer>,
}

/// In-game trinket reminder settings (all individually toggleable in Assistant).
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
#[serde(default)]
pub struct TrinketReminder {
    /// Support: Oracle Lens once the support item quest finishes.
    pub support_oracle: bool,
    /// ADC: Farsight Alteration at level 9.
    pub adc_farsight: bool,
    /// Jungle: Oracle Lens before first objectives (skips ward-hoppers).
    pub jungle_oracle: bool,
    /// Mid: Oracle Lens on assassins/roamers, Farsight on mages at level 9.
    pub mid: bool,
    /// Top: Oracle Lens on flankers, Farsight on tanks/ranged (splitpushers keep yellow).
    pub top: bool,
    /// Play a short subtle beep alongside the in-game banner.
    pub sound: bool,
}

impl Default for TrinketReminder {
    fn default() -> Self {
        Self {
            support_oracle: true,
            adc_farsight: true,
            jungle_oracle: true,
            mid: true,
            top: true,
            sound: true,
        }
    }
}

/// One player tab pinned in Match history.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug, Default)]
#[serde(default)]
pub struct PinnedPlayer {
    pub puuid: String,
    pub game_name: String,
    pub tag_line: String,
    pub profile_icon: i64,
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

/// The settings behind an `Arc`: readers that only look ([`shared`], the
/// connection thread ten times a second) share them without a deep copy.
fn cell() -> &'static RwLock<Arc<Config>> {
    static CFG: OnceLock<RwLock<Arc<Config>>> = OnceLock::new();
    CFG.get_or_init(|| {
        // A missing file gives the defaults. An invalid section only resets
        // that section; an unreadable file is kept aside before the next save
        // overwrites it.
        let cfg = match std::fs::read_to_string(path()) {
            Ok(t) => crate::util::lenient_json(&t).unwrap_or_else(|| {
                let _ = std::fs::copy(path(), path().with_extension("json.bad"));
                Config::default()
            }),
            Err(_) => Config::default(),
        };
        RwLock::new(Arc::new(cfg))
    })
}

/// Copy of the current settings.
pub fn get() -> Config {
    Config::clone(&cell().read().unwrap())
}

/// The current settings, shared (no copy). A later [`update`] does not change
/// them: take a new one to see it.
pub fn shared() -> Arc<Config> {
    cell().read().unwrap().clone()
}

/// Changes the settings and saves them if anything changed.
pub fn update(f: impl FnOnce(&mut Config)) {
    let mut g = cell().write().unwrap();
    let mut next = Config::clone(&g);
    f(&mut next);
    if next != **g {
        if let Ok(text) = serde_json::to_string_pretty(&next) {
            // Write then rename: a crash never leaves a half-written file.
            let tmp = path().with_extension("json.tmp");
            if std::fs::write(&tmp, text).is_ok() {
                let _ = std::fs::rename(&tmp, path());
            }
        }
        *g = Arc::new(next);
    }
}

/// Saves what a page changed: `before` is the copy it started the frame with,
/// `after` the edited one. Only the sections that differ are written, so a
/// change made meanwhile by another thread to another section is kept.
pub fn commit(before: &Config, after: Config) {
    use serde_json::{from_value, to_value, Value};
    let (Ok(Value::Object(b)), Ok(Value::Object(a))) = (to_value(before), to_value(&after)) else {
        return update(|c| *c = after);
    };
    update(|c| {
        let Ok(Value::Object(mut live)) = to_value(&*c) else { return };
        for (k, v) in a {
            if b.get(&k) != Some(&v) {
                live.insert(k, v);
            }
        }
        if let Ok(merged) = from_value(Value::Object(live)) {
            *c = merged;
        }
    });
}
