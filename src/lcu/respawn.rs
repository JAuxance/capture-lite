//! Respawn countdown during games, from the game's Live Client Data API
//! (`https://127.0.0.1:2999/liveclientdata/playerlist`, the official local
//! API of the game; nothing reads game memory).
//!
//! Ported from League Akari (MIT), `respawn-timer` shard. While the phase is
//! `InProgress` and the feature is on, the player list is polled once a
//! second on a short-lived thread (so a slow game never blocks the `lcu`
//! thread). The UI reads [`status`].

use super::state::s;
use super::{Cx, Feature};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Time between two polls.
const POLL: Duration = Duration::from_secs(1);

/// Settings of this feature.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug, Default)]
#[serde(default)]
pub struct Config {
    /// Track the respawn countdown during games (Akari's effective default: off).
    pub enabled: bool,
    /// Show an app notification when the player respawns.
    pub notify: bool,
}

/// Death state of the player at the last poll.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Death {
    /// Seconds left at the poll.
    left: f32,
    /// Length of this death, in seconds.
    total: f32,
    /// When the poll answered (the UI counts down from it).
    at: Instant,
}

/// Current death, published for the UI.
static DEATH: Mutex<Option<Death>> = Mutex::new(None);

/// Seconds left before respawning and the length of the death, while the
/// player is dead (and the feature is on).
pub fn status() -> Option<(f32, f32)> {
    DEATH.lock().unwrap().map(|d| ((d.left - d.at.elapsed().as_secs_f32()).max(0.0), d.total))
}

/// Agent for the game's local API (self-signed certificate, short timeouts:
/// the game answers instantly or not at all).
fn agent() -> &'static ureq::Agent {
    static A: OnceLock<ureq::Agent> = OnceLock::new();
    A.get_or_init(|| {
        let mut b = ureq::AgentBuilder::new().timeout_connect(Duration::from_millis(800)).timeout(Duration::from_secs(2));
        if let Some(tls) = super::api::local_tls() {
            b = b.tls_connector(Arc::new(tls));
        }
        b.build()
    })
}

/// Finds the player in the Live Client Data player list: by Riot ID
/// (`gameName#tagLine`), else by the legacy summoner name fields.
pub fn find_self<'a>(players: &'a Value, riot_id: &str, internal_name: &str) -> Option<&'a Value> {
    players.as_array()?.iter().find(|p| {
        let rid = s(p, "riotId");
        let name = s(p, "summonerName");
        if !rid.is_empty() {
            rid == riot_id
        } else if !name.is_empty() {
            name == riot_id || (!internal_name.is_empty() && name == internal_name)
        } else {
            false
        }
    })
}

/// `(isDead, respawnTimer)` of the player in a player list.
pub fn parse_self(players: &Value, riot_id: &str, internal_name: &str) -> Option<(bool, f32)> {
    let p = find_self(players, riot_id, internal_name)?;
    let dead = p.get("isDead").and_then(Value::as_bool).unwrap_or(false);
    let timer = p.get("respawnTimer").and_then(Value::as_f64).unwrap_or(0.0) as f32;
    Some((dead, timer))
}

/// Runtime of this feature on the connection thread.
#[derive(Default)]
pub struct Respawn {
    /// Last poll started.
    last_poll: Option<Instant>,
    /// A poll thread is running.
    busy: Arc<AtomicBool>,
    /// Answer of the last finished poll, waiting to be applied on this thread.
    result: Arc<Mutex<Option<(bool, f32)>>>,
    /// The player was dead at the previous applied poll.
    dead: bool,
    /// Length of the current death.
    total: f32,
}

impl Respawn {
    /// Clears the published state.
    fn reset(&mut self) {
        self.dead = false;
        self.total = 0.0;
        self.last_poll = None;
        // A new cell: a poll still running answers into the old one, so its
        // result never reaches the next game.
        self.result = Arc::new(Mutex::new(None));
        if DEATH.lock().unwrap().take().is_some() {
            super::repaint();
        }
    }

    /// Applies one poll answer: tracks deaths and respawns.
    fn apply(&mut self, cx: &Cx, dead: bool, left: f32) {
        if dead && !self.dead {
            self.total = left;
        }
        if !dead && self.dead && cx.cfg.respawn.notify {
            super::toast(false, crate::i18n::tr("Respawned"));
        }
        self.dead = dead;
        *DEATH.lock().unwrap() = dead.then_some(Death { left, total: self.total.max(left), at: cx.now });
        super::repaint();
    }
}

impl Feature for Respawn {
    fn tick(&mut self, cx: &Cx) {
        if !cx.cfg.respawn.enabled || cx.st.phase() != "InProgress" {
            if self.dead || self.last_poll.is_some() {
                self.reset();
            }
            return;
        }
        let polled = self.result.lock().unwrap().take();
        if let Some((dead, left)) = polled {
            self.apply(cx, dead, left);
        }
        if self.busy.load(Ordering::Relaxed) || self.last_poll.is_some_and(|t| cx.now.duration_since(t) < POLL) {
            return;
        }
        self.last_poll = Some(cx.now);
        let me = cx.st.me();
        let riot_id = me.map(|m| format!("{}#{}", s(m, "gameName"), s(m, "tagLine"))).unwrap_or_default();
        let internal = me.map(|m| s(m, "internalName").to_string()).unwrap_or_default();
        let (busy, result) = (self.busy.clone(), self.result.clone());
        busy.store(true, Ordering::Relaxed);
        let spawned = std::thread::Builder::new().name("lcu-respawn".into()).spawn(move || {
            // Errors (game still loading, spectating...) are ignored: the
            // next poll tries again.
            let list = agent()
                .get("https://127.0.0.1:2999/liveclientdata/playerlist")
                .call()
                .ok()
                .and_then(|r| r.into_json::<Value>().ok());
            if let Some(found) = list.and_then(|l| parse_self(&l, &riot_id, &internal)) {
                *result.lock().unwrap() = Some(found);
            }
            busy.store(false, Ordering::Relaxed);
        });
        if spawned.is_err() {
            self.busy.store(false, Ordering::Relaxed);
        }
    }

    fn on_disconnect(&mut self) {
        self.reset();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn finds_self_by_riot_id_then_name() {
        let list = json!([
            {"riotId": "Other#EUW", "isDead": false, "respawnTimer": 0.0},
            {"riotId": "Me#EUW", "isDead": true, "respawnTimer": 23.5}
        ]);
        assert_eq!(parse_self(&list, "Me#EUW", ""), Some((true, 23.5)));
        let legacy = json!([{"summonerName": "Me#EUW", "isDead": false, "respawnTimer": 0.0}]);
        assert_eq!(parse_self(&legacy, "Me#EUW", ""), Some((false, 0.0)));
        let internal = json!([{"summonerName": "meinternal", "isDead": true, "respawnTimer": 5.0}]);
        assert_eq!(parse_self(&internal, "Me#EUW", "meinternal"), Some((true, 5.0)));
        assert_eq!(parse_self(&list, "Nobody#X", ""), None);
    }
}
