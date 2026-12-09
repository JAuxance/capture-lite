//! Mirror of the League client resources the features depend on.
//!
//! Each tracked resource is loaded once on connect, then kept current from
//! the event stream. A resource that does not exist (404, or a Delete event)
//! is absent from the map.

use super::api::Lcu;
use super::ws::{Event, Kind};
use serde_json::Value;
use std::collections::HashMap;

/// Resources loaded on connect and updated from events.
pub const TRACKED: &[&str] = &[
    "/lol-gameflow/v1/gameflow-phase",
    "/lol-gameflow/v1/session",
    "/lol-lobby/v2/lobby",
    "/lol-lobby/v2/received-invitations",
    "/lol-summoner/v1/current-summoner",
    "/lol-chat/v1/me",
    "/lol-matchmaking/v1/ready-check",
    "/lol-matchmaking/v1/search",
    "/lol-champ-select/v1/session",
    "/lol-champ-select/v1/pickable-champion-ids",
    "/lol-champ-select/v1/bannable-champion-ids",
    "/lol-champ-select/v1/current-champion",
    "/lol-champ-select/v1/ongoing-champion-swap",
    "/lol-lobby-team-builder/champ-select/v1/subset-champion-list",
    "/lol-honor-v2/v1/ballot",
    "/entitlements/v1/token",
    "/lol-league-session/v1/league-session-token",
];

/// Snapshot of the client, owned by the connection thread.
#[derive(Default, Clone)]
pub struct State {
    docs: HashMap<String, Value>,
    /// Champion-select grid, by champion id (`grid-champions/{id}`).
    pub grid: HashMap<i64, Value>,
    /// Chat conversation id by conversation type: `championSelect`,
    /// `customGame` (lobby chat) and `postGame`.
    pub conversations: HashMap<String, String>,
}

/// String field of a JSON object ("" when missing).
pub fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or("")
}

/// Integer field of a JSON object (0 when missing).
pub fn i(v: &Value, k: &str) -> i64 {
    v.get(k).and_then(Value::as_i64).unwrap_or(0)
}

/// Boolean field of a JSON object (false when missing).
pub fn b(v: &Value, k: &str) -> bool {
    v.get(k).and_then(Value::as_bool).unwrap_or(false)
}

impl State {
    /// Current value of a tracked resource.
    pub fn get(&self, uri: &str) -> Option<&Value> {
        self.docs.get(uri).filter(|v| !v.is_null())
    }

    /// Gameflow phase: None, Lobby, Matchmaking, ReadyCheck, ChampSelect,
    /// GameStart, InProgress, Reconnect, WaitingForStats, PreEndOfGame, EndOfGame.
    pub fn phase(&self) -> &str {
        self.get("/lol-gameflow/v1/gameflow-phase").and_then(Value::as_str).unwrap_or("None")
    }

    pub fn gameflow(&self) -> Option<&Value> {
        self.get("/lol-gameflow/v1/session")
    }

    pub fn lobby(&self) -> Option<&Value> {
        self.get("/lol-lobby/v2/lobby")
    }

    pub fn champ_select(&self) -> Option<&Value> {
        self.get("/lol-champ-select/v1/session")
    }

    /// Current summoner (`puuid`, `summonerId`, `gameName`, `tagLine`...).
    pub fn me(&self) -> Option<&Value> {
        self.get("/lol-summoner/v1/current-summoner")
    }

    pub fn my_puuid(&self) -> &str {
        self.me().map(|m| s(m, "puuid")).unwrap_or("")
    }

    pub fn chat_me(&self) -> Option<&Value> {
        self.get("/lol-chat/v1/me")
    }

    /// `queue.gameMode` and `queue.type` of the gameflow session.
    pub fn queue(&self) -> (String, String) {
        let q = self.gameflow().and_then(|g| g.pointer("/gameData/queue"));
        (q.map(|q| s(q, "gameMode").to_string()).unwrap_or_default(), q.map(|q| s(q, "type").to_string()).unwrap_or_default())
    }

    /// Integer ids of an id-list resource (pickable/bannable champions).
    pub fn ids(&self, uri: &str) -> Vec<i64> {
        self.get(uri).and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_i64).collect()).unwrap_or_default()
    }

    pub fn set(&mut self, uri: &str, v: Option<Value>) {
        match v {
            Some(v) => {
                self.docs.insert(uri.to_string(), v);
            }
            None => {
                self.docs.remove(uri);
            }
        }
    }

    /// Records a chat conversation if it is one of the rooms we post to.
    fn track_conversation(&mut self, c: &Value) {
        let (id, kind) = (s(c, "id"), s(c, "type"));
        if id.is_empty() {
            return;
        }
        let keep = match kind {
            "championSelect" => id.contains("lol-champ-select"),
            "customGame" | "postGame" => true,
            _ => false,
        };
        if keep {
            self.conversations.insert(kind.to_string(), id.to_string());
        }
    }

    /// Applies an event. Returns true when it changed tracked state.
    pub fn apply(&mut self, ev: &Event) -> bool {
        let uri = ev.uri.as_str();
        if TRACKED.contains(&uri) {
            self.set(uri, (ev.kind != Kind::Delete).then(|| ev.data.clone()));
            if uri == "/lol-champ-select/v1/session" && ev.kind == Kind::Delete {
                self.grid.clear();
            }
            return true;
        }
        if let Some(id) = uri.strip_prefix("/lol-champ-select/v1/grid-champions/") {
            if let Ok(id) = id.parse() {
                if ev.kind == Kind::Delete {
                    self.grid.remove(&id);
                } else {
                    self.grid.insert(id, ev.data.clone());
                }
                return true;
            }
        }
        if let Some(rest) = uri.strip_prefix("/lol-chat/v1/conversations/") {
            if !rest.contains('/') {
                let id = decode(rest);
                if ev.kind == Kind::Delete {
                    self.conversations.retain(|_, v| *v != id);
                } else {
                    self.track_conversation(&ev.data);
                }
                return true;
            }
        }
        false
    }

    /// Loads every tracked resource (on connect). 404s are absent resources.
    pub fn load(&mut self, api: &Lcu) {
        for uri in TRACKED {
            match api.get_opt(uri) {
                Ok(v) => self.set(uri, v),
                Err(e) => log::warn(&format!("{uri}: {e}")),
            }
        }
        self.load_champ_select(api);
        if let Ok(list) = api.get("/lol-chat/v1/conversations") {
            for c in list.as_array().into_iter().flatten() {
                self.track_conversation(c);
            }
        }
    }

    /// Champion-select lists that the client only pushes on change: reloaded
    /// when a champion select starts.
    pub fn load_champ_select(&mut self, api: &Lcu) {
        if self.champ_select().is_none() {
            return;
        }
        for uri in ["/lol-champ-select/v1/pickable-champion-ids", "/lol-champ-select/v1/bannable-champion-ids"] {
            if let Ok(v) = api.get_opt(uri) {
                self.set(uri, v);
            }
        }
        if let Ok(all) = api.get("/lol-champ-select/v1/all-grid-champions") {
            self.grid = all.as_array().into_iter().flatten().map(|c| (i(c, "id"), c.clone())).collect();
        }
    }
}

/// Decodes `%XX` escapes in a URI segment.
pub fn decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut k = 0;
    while k < b.len() {
        if b[k] == b'%' && k + 2 < b.len() {
            // `get`: the two bytes may fall inside a multi-byte character.
            if let Some(v) = s.get(k + 1..k + 3).and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(v);
                k += 3;
                continue;
            }
        }
        out.push(b[k]);
        k += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Minimal log helper shared by the client modules (writes to stderr in
/// debug builds only; the app has no console in release).
pub mod log {
    pub fn warn(msg: &str) {
        if cfg!(debug_assertions) {
            eprintln!("[lcu] {msg}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn tracks_phase_and_conversations() {
        let mut st = State::default();
        st.apply(&Event { uri: "/lol-gameflow/v1/gameflow-phase".into(), kind: Kind::Update, data: json!("ChampSelect") });
        assert_eq!(st.phase(), "ChampSelect");
        st.apply(&Event {
            uri: "/lol-chat/v1/conversations/abc%40lol-champ-select.pvp.net".into(),
            kind: Kind::Create,
            data: json!({"id": "abc@lol-champ-select.pvp.net", "type": "championSelect"}),
        });
        assert_eq!(st.conversations["championSelect"], "abc@lol-champ-select.pvp.net");
        st.apply(&Event { uri: "/lol-chat/v1/conversations/abc%40lol-champ-select.pvp.net".into(), kind: Kind::Delete, data: Value::Null });
        assert!(st.conversations.is_empty());
        st.apply(&Event { uri: "/lol-gameflow/v1/gameflow-phase".into(), kind: Kind::Delete, data: Value::Null });
        assert_eq!(st.phase(), "None");
    }
}
