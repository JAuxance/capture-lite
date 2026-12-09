//! Chat muting, when turned on: mutes the other players of every champion
//! select, and hides the chat of every game.
//!
//! - Champion select: `GET /lol-champ-select/v1/muted-players` lists who is
//!   muted and `POST /lol-champ-select/v1/toggle-player-muted` toggles one
//!   player. A player is only toggled when that list says they are not
//!   muted, and at most once per champion select, so nobody is unmuted.
//! - In game: the game's own "Show allied chat" and "Show all chat"
//!   settings (`HUD.ShowAlliedChat`, `HUD.ShowAllChannelChat` of
//!   `/lol-game-settings/v1/game-settings`), switched off before each game.
//!   Turning the option off switches them back on.

use super::state::{i, s};
use super::ws::Event;
use super::{api, Cx, Feature, Lcu};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::time::{Duration, Instant};

/// Settings of this feature.
#[derive(Serialize, Deserialize, Clone, Default, PartialEq, Debug)]
#[serde(default)]
pub struct Config {
    /// Mute the other players of each champion select.
    pub champ_select: bool,
    /// Hide the chat in game.
    pub in_game: bool,
}

/// Game settings that show the chat in game.
const CHAT_KEYS: [&str; 2] = ["ShowAlliedChat", "ShowAllChannelChat"];

/// Least time between two passes over the champion select players.
const PASS_INTERVAL: Duration = Duration::from_millis(1500);

/// Shows (`true`) or hides the chat in game. Does nothing when the
/// settings already match.
pub fn set_game_chat(api: &Lcu, show: bool) -> api::Result<()> {
    let current = api.get("/lol-game-settings/v1/game-settings")?;
    let hud = current.get("HUD");
    let mut patch = serde_json::Map::new();
    for key in CHAT_KEYS {
        let old = hud.and_then(|h| h.get(key));
        // Written with the type the client uses for it.
        let new = match old {
            Some(Value::Number(_)) => json!(show as i64),
            Some(Value::String(_)) => json!(if show { "1" } else { "0" }),
            _ => json!(show),
        };
        if old != Some(&new) {
            patch.insert(key.to_string(), new);
        }
    }
    if patch.is_empty() {
        return Ok(());
    }
    api.patch("/lol-game-settings/v1/game-settings", &json!({ "HUD": patch }))?;
    api.post("/lol-game-settings/v1/save", None).map(|_| ())
}

/// Identity of a champion select player, as the mute endpoints take it.
fn identity(m: &Value) -> Value {
    json!({
        "puuid": s(m, "puuid"),
        "summonerId": i(m, "summonerId"),
        "obfuscatedPuuid": s(m, "obfuscatedPuuid"),
        "obfuscatedSummonerId": i(m, "obfuscatedSummonerId"),
    })
}

/// Key of a player: PUUID, or the obfuscated one when Riot hides it.
fn key(m: &Value) -> String {
    let p = s(m, "puuid");
    if p.is_empty() { s(m, "obfuscatedPuuid").to_string() } else { p.to_string() }
}

/// True when `list` (the muted players) contains the player.
fn is_muted(list: &[Value], m: &Value) -> bool {
    let k = key(m);
    list.iter().any(|x| (!k.is_empty() && (s(x, "puuid") == k || s(x, "obfuscatedPuuid") == k)) || (i(m, "summonerId") != 0 && i(x, "summonerId") == i(m, "summonerId")))
}

/// Players of the session other than the local one.
fn others(session: &Value) -> Vec<&Value> {
    let me = i(session, "localPlayerCellId");
    ["myTeam", "theirTeam"]
        .iter()
        .filter_map(|t| session.get(*t).and_then(Value::as_array))
        .flatten()
        .filter(|m| i(m, "cellId") != me && !key(m).is_empty())
        .collect()
}

/// The feature.
#[derive(Default)]
pub struct Mute {
    /// Players already handled in this champion select.
    done: HashSet<String>,
    /// A champion select is in progress.
    in_cs: bool,
    /// The in-game chat was already hidden for this game.
    game_done: bool,
    /// Last pass over the players.
    last_pass: Option<Instant>,
}

impl Mute {
    fn check(&mut self, cx: &Cx) {
        let Some(session) = cx.st.champ_select() else {
            self.in_cs = false;
            return;
        };
        if !self.in_cs {
            self.in_cs = true;
            self.done.clear();
            self.game_done = false;
        }
        if cx.cfg.mute.in_game && !self.game_done {
            self.game_done = true;
            if let Err(e) = set_game_chat(cx.api, false) {
                super::state::log::warn(&format!("hide game chat: {e}"));
            }
        }
        if cx.cfg.mute.champ_select {
            self.mute_players(cx, session);
        }
    }

    /// Mutes the players not handled yet.
    fn mute_players(&mut self, cx: &Cx, session: &Value) {
        let todo: Vec<&Value> = others(session).into_iter().filter(|m| !self.done.contains(&key(m))).collect();
        if todo.is_empty() || self.last_pass.is_some_and(|t| cx.now.duration_since(t) < PASS_INTERVAL) {
            return;
        }
        self.last_pass = Some(cx.now);
        // Without the list nothing is toggled: a toggle could unmute.
        let Ok(Value::Array(muted)) = cx.api.get("/lol-champ-select/v1/muted-players") else { return };
        for m in todo {
            if !is_muted(&muted, m) {
                if let Err(e) = cx.api.post("/lol-champ-select/v1/toggle-player-muted", Some(&identity(m))) {
                    super::state::log::warn(&format!("mute player: {e}"));
                }
            }
            self.done.insert(key(m));
        }
    }
}

impl Feature for Mute {
    fn on_connect(&mut self, cx: &Cx) {
        self.check(cx);
    }

    fn on_event(&mut self, cx: &Cx, ev: &Event) {
        if ev.uri == "/lol-champ-select/v1/session" {
            self.check(cx);
        }
    }

    fn tick(&mut self, cx: &Cx) {
        // Players that showed up while a pass was throttled.
        if self.in_cs && cx.cfg.mute.champ_select {
            self.check(cx);
        }
    }

    fn on_disconnect(&mut self) {
        *self = Mute::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_other_players_with_an_identity_are_muted() {
        let session = json!({
            "localPlayerCellId": 1,
            "myTeam": [{"cellId": 1, "puuid": "me"}, {"cellId": 2, "puuid": "ally"}, {"cellId": 3, "puuid": "", "obfuscatedPuuid": "hidden"}],
            "theirTeam": [{"cellId": 6, "puuid": ""}]
        });
        let keys: Vec<String> = others(&session).into_iter().map(key).collect();
        assert_eq!(keys, vec!["ally", "hidden"]);
    }

    #[test]
    fn muted_list_matches_by_puuid_or_summoner_id() {
        let list = vec![json!({"puuid": "a"}), json!({"summonerId": 7})];
        assert!(is_muted(&list, &json!({"puuid": "a"})));
        assert!(is_muted(&list, &json!({"puuid": "b", "summonerId": 7})));
        assert!(!is_muted(&list, &json!({"puuid": "c", "summonerId": 8})));
    }
}
