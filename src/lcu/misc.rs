//! Chat automation: auto reply, offline lock, status message, ranked badge
//! and availability.
//!
//! Ported from League Akari (MIT), `auto-misc` shard. Unlike Akari, auto
//! reply only answers new messages (Create events) in one-to-one
//! conversations (never in lobby, champion select or other group rooms) and
//! answers the same person at most once per [`REPLY_COOLDOWN`].
//!
//! The UI applies the status message, ranked badge and availability with
//! [`apply_status_message`], [`apply_ranked_status`] and [`set_availability`]
//! (fire-and-forget calls through [`super::spawn_call`]).

use super::state::{i, s};
use crate::i18n::{tr, trf, trk};
use super::ws::{Event, Kind};
use super::{Cx, Feature};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Minimum time between two automatic replies to the same person.
pub const REPLY_COOLDOWN: Duration = Duration::from_secs(60);

/// Wait after the chat comes up before reapplying the status message and
/// the ranked badge (the client overwrites them while it signs in).
const LOGIN_SETTLE: Duration = Duration::from_millis(2000);

/// Ranked queues the badge can show, with labels (`trk` keys).
pub const RANKED_QUEUES: [(&str, &str); 7] = [
    ("RANKED_SOLO_5x5", trk("Ranked Solo/Duo")),
    ("RANKED_FLEX_SR", trk("Ranked Flex")),
    ("RANKED_TFT", trk("TFT Ranked")),
    ("RANKED_FLEX_TT", trk("Twisted Treeline")),
    ("CHERRY", trk("Arena")),
    ("RANKED_TFT_TURBO", trk("TFT Hyper Roll")),
    ("RANKED_TFT_DOUBLE_UP", trk("TFT Double Up")),
];

/// Tiers, lowest first.
pub const TIERS: [&str; 10] = ["IRON", "BRONZE", "SILVER", "GOLD", "PLATINUM", "EMERALD", "DIAMOND", "MASTER", "GRANDMASTER", "CHALLENGER"];

/// Divisions.
pub const DIVISIONS: [&str; 4] = ["I", "II", "III", "IV"];

/// Chat availabilities the UI offers (value, label as a `trk` key).
pub const AVAILABILITIES: [(&str, &str); 4] = [("chat", trk("Online")), ("away", trk("Away")), ("mobile", trk("Mobile")), ("offline", trk("Offline"))];

/// Rank shown on the player's chat card.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(default)]
pub struct RankedStatus {
    /// Queue (see [`RANKED_QUEUES`]).
    pub queue: String,
    /// Tier (see [`TIERS`]).
    pub tier: String,
    /// Division (see [`DIVISIONS`]); ignored for apex tiers.
    pub division: String,
}

impl Default for RankedStatus {
    fn default() -> Self {
        RankedStatus { queue: "RANKED_SOLO_5x5".into(), tier: "CHALLENGER".into(), division: "I".into() }
    }
}

/// True for tiers without divisions.
pub fn is_apex(tier: &str) -> bool {
    matches!(tier, "MASTER" | "GRANDMASTER" | "CHALLENGER")
}

/// Body of `PUT /lol-chat/v1/me` that sets the ranked badge (no division
/// for apex tiers, as the client expects).
pub fn ranked_body(r: &RankedStatus) -> Value {
    let mut lol = json!({"rankedLeagueQueue": r.queue, "rankedLeagueTier": r.tier});
    if !is_apex(&r.tier) {
        lol["rankedLeagueDivision"] = json!(r.division);
    }
    json!({"lol": lol})
}

/// Settings of this feature (defaults from Akari).
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug, Default)]
#[serde(default)]
pub struct Config {
    /// Answer private messages automatically.
    pub auto_reply: bool,
    /// Only answer while the chat status is Away.
    pub reply_only_away: bool,
    /// Text of the automatic answer.
    pub reply_text: String,
    /// Put the status back to Offline when the client switches it to Online or Away.
    pub lock_offline: bool,
    /// Reapply [`Config::status_message`] at every sign-in.
    pub status_message_on_login: bool,
    /// Last saved chat status message.
    pub status_message: String,
    /// Reapply [`Config::ranked`] at every sign-in.
    pub ranked_on_login: bool,
    /// Last saved ranked badge.
    pub ranked: RankedStatus,
}

/// Set by a manual apply from the UI: skip the pending sign-in reapply.
static CANCEL_LOGIN: AtomicBool = AtomicBool::new(false);

/// Sets the chat status message ("" removes it).
pub fn apply_status_message(text: String) {
    CANCEL_LOGIN.store(true, Ordering::Relaxed);
    super::spawn_call(tr("Status message"), move |api| api.put("/lol-chat/v1/me", &json!({"statusMessage": text})).map(|_| ()));
}

/// Sets the ranked badge of the chat card.
pub fn apply_ranked_status(r: RankedStatus) {
    CANCEL_LOGIN.store(true, Ordering::Relaxed);
    super::spawn_call(tr("Ranked badge"), move |api| api.put("/lol-chat/v1/me", &ranked_body(&r)).map(|_| ()));
}

/// Sets the chat availability (`chat`, `away`, `mobile`, `offline`...).
pub fn set_availability(availability: &'static str) {
    super::spawn_call(tr("Chat status"), move |api| api.put("/lol-chat/v1/me", &json!({"availability": availability})).map(|_| ()));
}

/// True for a one-to-one conversation id. Friends' conversations use the
/// friend's pid, `<puuid>@<server>.pvp.net`; group rooms (lobby, champion
/// select, post-game, clubs) live on sub-domains such as
/// `champ-select.<server>.pvp.net` or `sec.<server>.pvp.net`.
pub fn is_peer_conversation(id: &str) -> bool {
    let Some((local, domain)) = id.split_once('@') else { return false };
    if local.is_empty() {
        return false;
    }
    match domain.strip_suffix(".pvp.net") {
        Some(server) => !server.is_empty() && !server.contains('.'),
        // Other chat servers: reject anything that looks like a room.
        None => !["champ-select", "post-game", "custom-game", "lol-", "sec.", "conference", "club"].iter().any(|m| domain.contains(m)),
    }
}

/// Auto-reply decision for one chat event, before the per-sender cooldown.
/// `conversation` is the decoded conversation id of the message uri.
pub fn should_reply(cfg: &Config, kind: Kind, conversation: &str, msg: &Value, my_summoner_id: i64, availability: &str) -> bool {
    cfg.auto_reply
        && kind == Kind::Create
        && !cfg.reply_text.trim().is_empty()
        // The same text coming back is the other side auto-replying: answering
        // it would bounce the two replies forever.
        && s(msg, "body").trim() != cfg.reply_text.trim()
        && s(msg, "type") == "chat"
        && my_summoner_id != 0
        && i(msg, "fromSummonerId") != my_summoner_id
        && !msg.get("isHistorical").and_then(Value::as_bool).unwrap_or(false)
        && is_peer_conversation(conversation)
        && (!cfg.reply_only_away || availability == "away")
}

/// Runtime of this feature on the connection thread.
#[derive(Default)]
pub struct Misc {
    /// Last automatic reply per conversation.
    replied: HashMap<String, Instant>,
    /// Availability at the previous tick (offline lock).
    prev_availability: Option<String>,
    /// When the sign-in reapply runs (chat came up).
    login_at: Option<Instant>,
    /// The sign-in reapply already ran (or was scheduled) this session.
    login_done: bool,
}

impl Misc {
    /// Reapplies the saved status message and ranked badge after sign-in.
    fn run_login(&self, cx: &Cx) {
        let cfg = &cx.cfg.misc;
        // Nothing saved yet: do not wipe the status the player set in the client.
        if cfg.status_message_on_login && !cfg.status_message.trim().is_empty() {
            if let Err(e) = cx.api.put("/lol-chat/v1/me", &json!({"statusMessage": cfg.status_message})) {
                super::state::log::warn(&format!("status message: {e}"));
            }
        }
        if cfg.ranked_on_login {
            if let Err(e) = cx.api.put("/lol-chat/v1/me", &ranked_body(&cfg.ranked)) {
                super::state::log::warn(&format!("ranked badge: {e}"));
            }
        }
    }
}

impl Feature for Misc {
    fn on_event(&mut self, cx: &Cx, ev: &Event) {
        // `/lol-chat/v1/conversations/{conversation}/messages/{message}`
        let Some(rest) = ev.uri.strip_prefix("/lol-chat/v1/conversations/") else { return };
        let Some((conv, _msg)) = rest.split_once("/messages/") else { return };
        let conv = super::state::decode(conv);
        let me = cx.st.me().map(|m| i(m, "summonerId")).unwrap_or(0);
        let availability = cx.st.chat_me().map(|m| s(m, "availability")).unwrap_or("");
        // Group rooms we know of are never answered, whatever their id looks like.
        if cx.st.conversations.values().any(|c| *c == conv) || !should_reply(&cx.cfg.misc, ev.kind, &conv, &ev.data, me, availability) {
            return;
        }
        if self.replied.get(&conv).is_some_and(|t| cx.now.duration_since(*t) < REPLY_COOLDOWN) {
            return;
        }
        self.replied.insert(conv.clone(), cx.now);
        if let Err(e) = super::post_chat(cx.api, &conv, &cx.cfg.misc.reply_text, true) {
            super::toast(true, trf("Auto reply failed: {e}", &[("e", &e)]));
        }
    }

    fn tick(&mut self, cx: &Cx) {
        let chat = cx.st.chat_me();
        // Offline lock: the client switches back to Online/Away by itself.
        let availability = chat.map(|m| s(m, "availability").to_string()).filter(|a| !a.is_empty());
        if availability != self.prev_availability {
            let was_offline = self.prev_availability.as_deref() == Some("offline");
            if cx.cfg.misc.lock_offline && was_offline && matches!(availability.as_deref(), Some("away" | "chat")) {
                if let Err(e) = cx.api.put("/lol-chat/v1/me", &json!({"availability": "offline"})) {
                    super::state::log::warn(&format!("offline lock: {e}"));
                }
            }
            self.prev_availability = availability;
        }
        // Sign-in reapply, once per chat session.
        if chat.is_none() {
            self.login_at = None;
            self.login_done = false;
        } else if !self.login_done {
            self.login_done = true;
            self.login_at = Some(cx.now + LOGIN_SETTLE);
            CANCEL_LOGIN.store(false, Ordering::Relaxed);
        }
        if CANCEL_LOGIN.swap(false, Ordering::Relaxed) {
            self.login_at = None;
        }
        if self.login_at.is_some_and(|t| cx.now >= t) {
            self.login_at = None;
            self.run_login(cx);
        }
        // Keep the cooldown map small.
        if self.replied.len() > 64 {
            let now = cx.now;
            self.replied.retain(|_, t| now.duration_since(*t) < REPLY_COOLDOWN);
        }
    }

    fn on_disconnect(&mut self) {
        *self = Misc::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> Config {
        Config { auto_reply: true, reply_text: "brb".into(), ..Default::default() }
    }

    const FRIEND: &str = "0b3c4d5e-1111-2222-3333-444455556666@eu1.pvp.net";

    #[test]
    fn peer_conversations() {
        assert!(is_peer_conversation(FRIEND));
        assert!(!is_peer_conversation("abc@champ-select.eu1.pvp.net"));
        assert!(!is_peer_conversation("abc@sec.eu1.pvp.net"));
        assert!(!is_peer_conversation("abc@lol-post-game.eu1.pvp.net"));
        assert!(!is_peer_conversation("no-domain"));
        assert!(is_peer_conversation("abc@tencent.example"));
        assert!(!is_peer_conversation("abc@conference.tencent.example"));
    }

    #[test]
    fn auto_reply_filter() {
        let msg = json!({"type": "chat", "fromSummonerId": 7, "body": "hi"});
        assert!(should_reply(&cfg(), Kind::Create, FRIEND, &msg, 1, "chat"));
        // Updates and deletes of a message are not new messages.
        assert!(!should_reply(&cfg(), Kind::Update, FRIEND, &msg, 1, "chat"));
        // Own messages, group rooms and system notices are ignored.
        assert!(!should_reply(&cfg(), Kind::Create, FRIEND, &msg, 7, "chat"));
        assert!(!should_reply(&cfg(), Kind::Create, "x@champ-select.eu1.pvp.net", &msg, 1, "chat"));
        let notice = json!({"type": "celebration", "fromSummonerId": 7});
        assert!(!should_reply(&cfg(), Kind::Create, FRIEND, &notice, 1, "chat"));
        let old = json!({"type": "chat", "fromSummonerId": 7, "isHistorical": true});
        assert!(!should_reply(&cfg(), Kind::Create, FRIEND, &old, 1, "chat"));
        // Only when away.
        let away = Config { reply_only_away: true, ..cfg() };
        assert!(!should_reply(&away, Kind::Create, FRIEND, &msg, 1, "chat"));
        assert!(should_reply(&away, Kind::Create, FRIEND, &msg, 1, "away"));
        // Disabled or empty text.
        assert!(!should_reply(&Config { reply_text: "  ".into(), ..cfg() }, Kind::Create, FRIEND, &msg, 1, "chat"));
        assert!(!should_reply(&Config::default(), Kind::Create, FRIEND, &msg, 1, "chat"));
    }

    #[test]
    fn ranked_body_omits_apex_division() {
        let b = ranked_body(&RankedStatus::default());
        assert_eq!(b["lol"]["rankedLeagueTier"], "CHALLENGER");
        assert!(b["lol"].get("rankedLeagueDivision").is_none());
        let gold = RankedStatus { tier: "GOLD".into(), division: "II".into(), ..Default::default() };
        assert_eq!(ranked_body(&gold)["lol"]["rankedLeagueDivision"], "II");
    }
}
