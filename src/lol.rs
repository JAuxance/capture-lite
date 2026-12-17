//! League of Legends game events, read from the local Live Client Data API
//! (https://127.0.0.1:2999, only available while a game is running).
//!
//! Two consumers:
//! - the video library: kills, deaths, objectives and the game result are
//!   stored in the database with an absolute timestamp, so they can be placed
//!   on the timeline of any video (replay, recording, clip);
//! - the in-game overlay and the minimap beep: [`live`] exposes the latest
//!   snapshot of the game (players, summoner spells, runes).
//!
//! [`spawn`] starts the single background thread that polls the API.

use crate::db::{Db, GameEvent};
use crate::i18n::{tr, trf};
use crate::{paths, titles};
use serde_json::Value;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Endpoint returning the whole game state in one JSON document (data: a URL).
const URL: &str = "https://127.0.0.1:2999/liveclientdata/allgamedata";

/// HTTP agent for the local API. Short timeout: the API answers in a few
/// milliseconds when it is up, and we poll every second.
fn agent() -> Option<ureq::Agent> {
    let tls = native_tls::TlsConnector::builder()
        .danger_accept_invalid_certs(true) // Riot's self-signed certificate, local loopback only
        .build()
        .ok()?;
    Some(ureq::AgentBuilder::new().tls_connector(Arc::new(tls)).timeout(Duration::from_millis(900)).build())
}

/// Normalises a player name for comparison: drops the "#TAG" of a Riot ID,
/// trims and lowercases. The API uses several name formats depending on the field.
fn base_name(s: &str) -> String {
    s.split('#').next().unwrap_or("").trim().to_lowercase()
}

/// String field `k` of a JSON object, or "" when missing or not a string.
fn str_of<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or("")
}

/// Champion name in English. `championName` follows the client language (in
/// Chinese it rendered as empty squares with our font); `rawChampionName`
/// holds the internal id, e.g. "game_character_displayname_MissFortune".
fn champion_name(p: &Value) -> String {
    let id = str_of(p, "rawChampionName").strip_prefix("game_character_displayname_").unwrap_or("");
    // Older or modded clients may not send the raw name: use the localised one.
    if id.is_empty() {
        return str_of(p, "championName").to_string();
    }
    pretty_champion(id)
}

/// Turns an internal champion id into its display name.
fn pretty_champion(id: &str) -> String {
    // Names that cannot be derived by splitting on capitals (apostrophes,
    // internal ids that differ from the marketing name…).
    let special = match id {
        "MonkeyKing" => "Wukong",
        "KogMaw" => "Kog'Maw",
        "Kaisa" => "Kai'Sa",
        "Khazix" => "Kha'Zix",
        "Chogath" => "Cho'Gath",
        "Velkoz" => "Vel'Koz",
        "RekSai" => "Rek'Sai",
        "KSante" => "K'Sante",
        "Belveth" => "Bel'Veth",
        "Nunu" => "Nunu & Willump",
        "Renata" => "Renata Glasc",
        "DrMundo" => "Dr. Mundo",
        "JarvanIV" => "Jarvan IV",
        "FiddleSticks" => "Fiddlesticks",
        "Leblanc" => "LeBlanc",
        _ => "",
    };
    if !special.is_empty() {
        return special.into();
    }
    // "MissFortune" → "Miss Fortune": insert a space at each lower→upper boundary.
    let mut out = String::new();
    let mut prev_lower = false;
    for ch in id.chars() {
        if ch.is_uppercase() && prev_lower {
            out.push(' ');
        }
        prev_lower = ch.is_lowercase();
        out.push(ch);
    }
    out
}

/// A player of the current game, reduced to what the overlay needs.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LivePlayer {
    /// Champion name in English (see [`champion_name`]).
    pub champion: String,
    /// "ORDER" (blue side) or "CHAOS" (red side), as sent by the API.
    pub team: String,
    /// "TOP", "JUNGLE", "MIDDLE", "BOTTOM", "UTILITY", or empty (game mode without roles).
    pub position: String,
    /// Summoner spells, in game order (D then F).
    pub spells: Vec<LiveSpell>,
    /// Ionian Boots of Lucidity: they reduce summoner spell cooldowns.
    pub ionian: bool,
    /// Inspiration rune tree (primary or secondary): Cosmic Insight is likely
    /// (the rune itself is not exposed by the API for other players).
    pub inspiration: bool,
    /// Champion level (1 when the API does not report it).
    pub level: u32,
    /// Internal id ("MonkeyKing"): the name of the Data Dragon images.
    pub champ_id: String,
    /// Name in the game's language ("飞斯"): the one used in chat messages.
    pub local_name: String,
    /// Riot ID ("Name#TAG"), empty when the API does not send it.
    pub riot_id: String,
    /// Keystone rune, primary and secondary rune trees (0 when unknown).
    pub runes: [i64; 3],
    /// True for the local player (`activePlayer`).
    pub is_me: bool,
    /// Item IDs currently held (including trinket slot).
    pub items: Vec<i64>,
}

/// A player's summoner spell.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LiveSpell {
    /// Game key: "SummonerFlash", "SummonerDot"…
    pub key: String,
    /// Name in the game's language ("闪现"): the one used in chat messages.
    pub name: String,
}

/// Last known state of the current game.
#[derive(Clone, Debug)]
pub struct LiveSnapshot {
    /// Game time, in seconds, at the moment of the API read.
    pub game_time: f64,
    /// When the API was read (used to extrapolate and to detect staleness).
    pub at: Instant,
    /// Team of the local player ("ORDER"/"CHAOS"), empty if it could not be matched.
    pub my_team: String,
    /// All ten players.
    pub players: Vec<LivePlayer>,
    /// The game has sent its "GameStart" event. The API already answers
    /// during the loading screen (with a still clock, see
    /// `crate::mini::spawn_watcher`): this and a running clock are what
    /// tell the game from its loading screen.
    pub game_start: bool,
}

impl LiveSnapshot {
    /// Game time extrapolated from the last API read.
    pub fn now(&self) -> f64 {
        self.game_time + self.at.elapsed().as_secs_f64()
    }

    /// Players of the opposing team (none while the local team is unknown).
    pub fn enemies(&self) -> impl Iterator<Item = &LivePlayer> {
        let mine = self.my_team.clone();
        self.players.iter().filter(move |p| !mine.is_empty() && p.team != mine)
    }

    /// The local player, if matched in `allPlayers`.
    pub fn me(&self) -> Option<&LivePlayer> {
        self.players.iter().find(|p| p.is_me)
    }
}

/// Latest snapshot, written by the poller thread and read by the overlay and the beep.
static LIVE: Mutex<Option<LiveSnapshot>> = Mutex::new(None);

/// State of the current game; `None` out of game or when the API has stopped
/// answering (a snapshot older than 5 s is considered stale).
pub fn live() -> Option<LiveSnapshot> {
    LIVE.lock().ok()?.clone().filter(|s| s.at.elapsed() < Duration::from_secs(5))
}

/// Replaces the shared snapshot (`None` when leaving a game).
fn set_live(s: Option<LiveSnapshot>) {
    if let Ok(mut g) = LIVE.lock() {
        *g = s;
    }
}

/// Item id of Ionian Boots of Lucidity.
const IONIAN_BOOTS: i64 = 3158;
/// Id of the Inspiration rune tree (Cosmic Insight).
const INSPIRATION: i64 = 8300;

/// Every normalised name the API gives for a player. The active player and the
/// `allPlayers` entries do not always fill the same fields, so all are collected
/// and matched by intersection.
fn names_of(p: &Value) -> Vec<String> {
    ["riotIdGameName", "summonerName", "riotId"].iter().map(|k| base_name(str_of(p, k))).filter(|s| !s.is_empty()).collect()
}

/// Extracts from `allgamedata` what the overlay needs. `None` when the document
/// has no game time (loading screen, API not ready).
pub fn parse_snapshot(data: &Value) -> Option<LiveSnapshot> {
    let game_time = data.pointer("/gameData/gameTime").and_then(Value::as_f64)?;
    let me = data.get("activePlayer").map(names_of).unwrap_or_default();
    let mut my_team = String::new();
    let mut players = Vec::new();
    for p in data.get("allPlayers").and_then(Value::as_array).into_iter().flatten() {
        let team = str_of(p, "team").to_string();
        let n = names_of(p);
        let is_me = n.iter().any(|x| me.contains(x));
        // The first player sharing a name with `activePlayer` is the local one.
        if my_team.is_empty() && is_me {
            my_team = team.clone();
        }
        let spells = ["summonerSpellOne", "summonerSpellTwo"]
            .iter()
            .filter_map(|k| {
                let s = p.pointer(&format!("/summonerSpells/{k}"))?;
                // A spell with no recognisable key (placeholder) is skipped.
                let key = spell_key(str_of(s, "rawDisplayName"))?;
                Some(LiveSpell { key, name: str_of(s, "displayName").to_string() })
            })
            .collect();
        let inspiration = ["primaryRuneTree", "secondaryRuneTree"]
            .iter()
            .any(|t| p.pointer(&format!("/runes/{t}/id")).and_then(Value::as_i64) == Some(INSPIRATION));
        let level = p.get("level").and_then(Value::as_u64).unwrap_or(1) as u32;
        let items: Vec<i64> = p
            .get("items")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(|i| i.get("itemID").and_then(Value::as_i64)).collect())
            .unwrap_or_default();
        let ionian = items.contains(&IONIAN_BOOTS);
        // The API says "NONE" in modes without roles (ARAM…).
        let position = match str_of(p, "position") {
            "NONE" => "",
            x => x,
        }
        .to_string();
        let champ_id = str_of(p, "rawChampionName").strip_prefix("game_character_displayname_").unwrap_or("").to_string();
        let local_name = str_of(p, "championName").to_string();
        let rune = |k: &str| p.pointer(&format!("/runes/{k}/id")).and_then(Value::as_i64).unwrap_or(0);
        let runes = [rune("keystone"), rune("primaryRuneTree"), rune("secondaryRuneTree")];
        let riot_id = match (str_of(p, "riotId"), str_of(p, "riotIdGameName"), str_of(p, "riotIdTagLine")) {
            (id, _, _) if id.contains('#') => id.to_string(),
            (_, name, tag) if !name.is_empty() && !tag.is_empty() => format!("{name}#{tag}"),
            _ => String::new(),
        };
        players.push(LivePlayer {
            champion: champion_name(p),
            team: team.clone(),
            position,
            spells,
            ionian,
            inspiration,
            level,
            champ_id,
            local_name,
            riot_id,
            runes,
            is_me,
            items,
        });
    }
    let game_start = data
        .pointer("/events/Events")
        .and_then(Value::as_array)
        .is_some_and(|a| a.iter().any(|e| str_of(e, "EventName") == "GameStart"));
    Some(LiveSnapshot { game_time, at: Instant::now(), my_team, players, game_start })
}

/// "GeneratedTip_SummonerSpell_SummonerFlash_DisplayName" → "SummonerFlash".
fn spell_key(raw: &str) -> Option<String> {
    let k = raw.strip_prefix("GeneratedTip_SummonerSpell_")?;
    let k = k.strip_suffix("_DisplayName").unwrap_or(k);
    (!k.is_empty()).then(|| k.to_string())
}

/// Wall-clock time (ms, a whole second) of game second 0, given the previous
/// anchor of this game, the current time and the game time read with it.
///
/// Measured each poll the anchor moves by a few ms (request latency), so the
/// timestamps of an event read again after Lookout restarted mid-game never
/// matched the stored ones and the database's UNIQUE(ts, kind, label) let
/// them in twice. Rounded to the second and kept while it stays within 2 s,
/// it is the same for a given game across polls and restarts; a pause or a
/// stall of the game clock still moves it.
fn stable_anchor(prev: Option<f64>, now_ms: f64, game_time: f64) -> f64 {
    let measured = ((now_ms - game_time * 1000.0) / 1000.0).round() * 1000.0;
    match prev {
        Some(p) if (p - measured).abs() <= 2000.0 => p,
        _ => measured,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The anchor ignores polling jitter but follows a real shift.
    #[test]
    fn anchor_is_stable_across_polls_and_restarts() {
        let start = 1_700_000_000_000.0;
        let a = stable_anchor(None, start + 600_013.0, 600.0);
        assert_eq!(a, start);
        // Later poll, different latency: same anchor.
        assert_eq!(stable_anchor(Some(a), start + 601_047.0, 601.0), a);
        // Restart (no previous anchor), other latency: same anchor.
        assert_eq!(stable_anchor(None, start + 900_120.0, 900.0), a);
        // The game clock stalled 30 s: the anchor follows.
        assert_eq!(stable_anchor(Some(a), start + 960_000.0, 930.0), start + 30_000.0);
    }

    /// Full snapshot from a realistic API document. The player names "Moi" and
    /// "Eux" ("me", "them") are arbitrary fixture data.
    #[test]
    fn snapshot_reads_players_and_objectives() {
        let data = serde_json::json!({
            "gameData": { "gameTime": 812.5 },
            "activePlayer": { "riotIdGameName": "Moi" },
            "allPlayers": [
                { "riotIdGameName": "Moi", "team": "ORDER", "position": "MIDDLE",
                  "rawChampionName": "game_character_displayname_Ahri",
                  "summonerSpells": { "summonerSpellOne": { "rawDisplayName": "GeneratedTip_SummonerSpell_SummonerFlash_DisplayName" },
                                      "summonerSpellTwo": { "rawDisplayName": "GeneratedTip_SummonerSpell_SummonerDot_DisplayName" } },
                  "items": [] },
                { "riotIdGameName": "Eux", "riotIdTagLine": "EUW", "team": "CHAOS", "position": "NONE",
                  "rawChampionName": "game_character_displayname_KogMaw", "championName": "大嘴",
                  "summonerSpells": { "summonerSpellOne": { "rawDisplayName": "GeneratedTip_SummonerSpell_SummonerHeal_DisplayName" },
                                      "summonerSpellTwo": { "rawDisplayName": "GeneratedTip_SummonerSpell_SummonerFlash_DisplayName", "displayName": "闪现" } },
                  "runes": { "keystone": { "id": 8005 }, "primaryRuneTree": { "id": 8000 }, "secondaryRuneTree": { "id": 8300 } },
                  "level": 7,
                  "items": [ { "itemID": 3158 } ] }
            ],
            "events": { "Events": [
                { "EventID": 0, "EventName": "GameStart", "EventTime": 0.0 },
                { "EventID": 1, "EventName": "TurretKilled", "EventTime": 400.0, "TurretKilled": "Turret_T1_C_01_A", "KillerName": "Eux" },
                { "EventID": 2, "EventName": "InhibKilled", "EventTime": 800.0, "InhibKilled": "Barracks_T2_C1", "KillerName": "Moi" }
            ] }
        });
        let s = parse_snapshot(&data).unwrap();
        assert_eq!(s.game_time, 812.5);
        assert!(s.game_start);
        // Loading screen: the API answers, its clock is still, no event yet.
        let loading = serde_json::json!({ "gameData": { "gameTime": 0.0 }, "events": { "Events": [] } });
        assert!(!parse_snapshot(&loading).unwrap().game_start);
        assert_eq!(s.my_team, "ORDER");
        let e: Vec<_> = s.enemies().collect();
        assert_eq!(e.len(), 1);
        assert_eq!(e[0].champion, "Kog'Maw");
        assert_eq!((e[0].champ_id.as_str(), e[0].local_name.as_str()), ("KogMaw", "大嘴"));
        assert!(e[0].ionian && e[0].inspiration);
        assert_eq!(e[0].runes, [8005, 8000, 8300]);
        assert_eq!(s.players[0].runes, [0, 0, 0]);
        assert_eq!((s.players[0].riot_id.as_str(), e[0].riot_id.as_str()), ("", "Eux#EUW"));
        assert_eq!(e[0].level, 7);
        let keys: Vec<_> = e[0].spells.iter().map(|s| (s.key.as_str(), s.name.as_str())).collect();
        assert_eq!(keys, [("SummonerHeal", ""), ("SummonerFlash", "闪现")]);
        let me = s.players.iter().find(|p| p.team == "ORDER").unwrap();
        assert!(!me.inspiration && me.level == 1);
        assert_eq!(spell_key("GeneratedTip_SummonerSpell_S12_SummonerTeleportUpgrade_DisplayName").as_deref(), Some("S12_SummonerTeleportUpgrade"));
        assert_eq!(spell_key(""), None);
        assert_eq!(e[0].position, "");
    }

    /// Internal ids become readable English names whatever the client language.
    #[test]
    fn champion_names_are_readable() {
        let p = |raw: &str, name: &str| serde_json::json!({ "rawChampionName": raw, "championName": name });
        assert_eq!(champion_name(&p("game_character_displayname_MissFortune", "好运姐")), "Miss Fortune");
        assert_eq!(champion_name(&p("game_character_displayname_Kalista", "克黎思妲")), "Kalista");
        assert_eq!(champion_name(&p("game_character_displayname_KogMaw", "")), "Kog'Maw");
        assert_eq!(champion_name(&p("game_character_displayname_MasterYi", "")), "Master Yi");
        assert_eq!(champion_name(&p("", "Ezreal")), "Ezreal");
    }
}

/// State of the event poller between two ticks.
struct Poller {
    /// HTTP agent for the local API.
    agent: ureq::Agent,
    /// Highest `EventID` already processed, so events are stored only once.
    last_id: i64,
    /// Game time at the previous tick, to detect that a new game has started.
    last_game_time: f64,
    /// Wall-clock time of game second 0 for the current game (see
    /// [`stable_anchor`]); `None` until the first read of a game.
    anchor: Option<f64>,
    /// Whether the local player's champion has been stored for this game.
    champion_saved: bool,
    /// Kills, deaths and assists of the local player at the previous tick.
    scores: (i64, i64, i64),
    /// Score changes not matched to an event yet (see `tick`).
    credit: (i64, i64, i64),
}

impl Poller {
    /// Reads the API once: refreshes the live snapshot and returns the new
    /// events to store. `None` when the API is not answering.
    fn tick(&mut self) -> Option<Vec<GameEvent>> {
        let data: Value = self.agent.get(URL).call().ok()?.into_json().ok()?;
        set_live(parse_snapshot(&data));
        let game_time = data.pointer("/gameData/gameTime").and_then(Value::as_f64)?;
        // Game time going backwards means a new game without the process
        // having been seen closed (e.g. practice tool restart).
        if game_time + 5.0 < self.last_game_time {
            self.last_id = -1; // new game
            self.anchor = None;
            self.champion_saved = false;
            self.scores = (0, 0, 0);
            self.credit = (0, 0, 0);
        }
        self.last_game_time = game_time;
        // Wall-clock time of game second 0: events carry a game time, the
        // database wants absolute timestamps.
        let anchor = stable_anchor(self.anchor, crate::util::now_ms(), game_time);
        self.anchor = Some(anchor);

        let active = data.get("activePlayer")?;
        let me_names: Vec<String> = ["riotIdGameName", "summonerName", "riotId"]
            .iter()
            .map(|k| base_name(str_of(active, k)))
            .filter(|s| !s.is_empty())
            .collect();
        let is_me = |n: &str| {
            let n = base_name(n);
            !n.is_empty() && me_names.contains(&n)
        };
        // The events only carry the game name, without the tag. When another
        // player of the game has the same name, a kill, death or assist is
        // only ours if our own score (found by full Riot ID) moved as well.
        let all = data.get("allPlayers").and_then(Value::as_array).cloned().unwrap_or_default();
        let same_name = |p: &Value| ["riotIdGameName", "summonerName", "riotId"].iter().any(|k| is_me(str_of(p, k)));
        let my_id = str_of(active, "riotId").trim().to_lowercase();
        let me_entry = all
            .iter()
            .find(|p| my_id.contains('#') && str_of(p, "riotId").trim().to_lowercase() == my_id)
            .or_else(|| all.iter().find(|p| same_name(p)));
        let ambiguous = all.iter().filter(|p| same_name(p)).count() > 1;
        let score = |k: &str| me_entry.and_then(|p| p.pointer(&format!("/scores/{k}"))).and_then(Value::as_i64).unwrap_or(0);
        let now_scores = (score("kills"), score("deaths"), score("assists"));
        self.credit.0 += (now_scores.0 - self.scores.0).max(0);
        self.credit.1 += (now_scores.1 - self.scores.1).max(0);
        self.credit.2 += (now_scores.2 - self.scores.2).max(0);
        self.scores = now_scores;
        let mut credit = self.credit;
        // True when the event is ours: always with a unique name, otherwise
        // only while a score change is left to explain it.
        let take = |c: &mut i64| {
            if !ambiguous {
                return true;
            }
            let ok = *c > 0;
            *c -= ok as i64;
            ok
        };
        // name → champion
        let players: Vec<(Vec<String>, String)> = data
            .get("allPlayers")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .map(|p| {
                        let names = ["riotIdGameName", "summonerName", "riotId"]
                            .iter()
                            .map(|k| base_name(str_of(p, k)))
                            .filter(|s| !s.is_empty())
                            .collect();
                        (names, champion_name(p))
                    })
                    .collect()
            })
            .unwrap_or_default();
        // Champion of a player name; falls back to the raw name (e.g. a turret
        // or minion as killer).
        let champ = |n: &str| {
            let b = base_name(n);
            players.iter().find(|(names, _)| names.contains(&b)).map(|(_, c)| c.clone()).unwrap_or_else(|| n.to_string())
        };

        let events = data.pointer("/events/Events").and_then(Value::as_array).cloned().unwrap_or_default();
        let mut out = Vec::new();
        // Record once per game which champion the local player is on (used for
        // automatic video titles).
        if !self.champion_saved {
            let mine = me_entry.map(champion_name).filter(|c| !c.is_empty());
            if let Some(c) = mine {
                out.push(GameEvent { ts: crate::util::now_ms(), kind: titles::KIND_CHAMPION.into(), label: c });
                // Skin number, for the splash art of the library thumbnail.
                if let Some(n) = me_entry.and_then(|p| p.get("skinID")).and_then(Value::as_u64).filter(|n| *n > 0) {
                    out.push(GameEvent { ts: crate::util::now_ms(), kind: titles::KIND_SKIN.into(), label: n.to_string() });
                }
                self.champion_saved = true;
            }
        }
        // Event labels below are shown on the video timeline and in automatic
        // titles: they are stored in the interface language of the moment.
        // The `kind` strings are database values: never change them.
        for e in &events {
            let id = e.get("EventID").and_then(Value::as_i64).unwrap_or(-1);
            if id <= self.last_id {
                continue;
            }
            self.last_id = id;
            let t = e.get("EventTime").and_then(Value::as_f64).unwrap_or(0.0);
            let ts = anchor + (t * 1000.0).round();
            let killer = str_of(e, "KillerName");
            let ev = |kind: &str, label: String| GameEvent { ts, kind: kind.into(), label };
            match str_of(e, "EventName") {
                // Champion kills are only kept when the local player is involved.
                "ChampionKill" => {
                    let victim = str_of(e, "VictimName");
                    let assisted = e
                        .get("Assisters")
                        .and_then(Value::as_array)
                        .map(|a| a.iter().any(|x| x.as_str().is_some_and(&is_me)))
                        .unwrap_or(false);
                    if is_me(killer) && take(&mut credit.0) {
                        out.push(ev("kill", trf("Kill · {champion}", &[("champion", &champ(victim))])));
                    } else if is_me(victim) && take(&mut credit.1) {
                        out.push(ev("death", trf("Death · {champion}", &[("champion", &champ(killer))])));
                    } else if assisted && take(&mut credit.2) {
                        out.push(ev("assist", trf("Assist · {champion}", &[("champion", &champ(victim))])));
                    }
                }
                "Multikill" if is_me(killer) => {
                    let label = match e.get("KillStreak").and_then(Value::as_i64).unwrap_or(2) {
                        2 => tr("Double kill"),
                        3 => tr("Triple kill"),
                        4 => tr("Quadra kill"),
                        _ => tr("Penta kill"),
                    };
                    out.push(ev("multikill", label.into()));
                }
                "FirstBlood" if is_me(str_of(e, "Recipient")) => out.push(ev("multikill", tr("First blood").into())),
                "Ace" if is_me(str_of(e, "Acer")) => out.push(ev("multikill", "Ace".into())),
                "DragonKill" => {
                    let kind = str_of(e, "DragonType");
                    // The API gives the element in English ("Fire", "Earth"…):
                    // data, matched to a translated label.
                    let label = match kind {
                        "" => "Dragon".to_string(),
                        "Elder" => tr("Elder dragon").to_string(),
                        "Fire" => tr("Dragon fire").to_string(),
                        "Earth" => tr("Dragon earth").to_string(),
                        "Water" => tr("Dragon water").to_string(),
                        "Air" => tr("Dragon air").to_string(),
                        "Hextech" => tr("Dragon hextech").to_string(),
                        "Chemtech" => tr("Dragon chemtech").to_string(),
                        // Unknown (new) element: its English name.
                        k => format!("Dragon {}", k.to_lowercase()),
                    };
                    out.push(ev("objective", label));
                }
                "BaronKill" => out.push(ev("objective", "Baron Nashor".into())),
                "HeraldKill" => out.push(ev("objective", tr("Rift Herald").into())),
                "HordeKill" => out.push(ev("objective", tr("Voidgrubs").into())),
                "AtakhanKill" => out.push(ev("objective", "Atakhan".into())),
                "TurretKilled" if is_me(killer) => out.push(ev("objective", tr("Turret").into())),
                "InhibKilled" if is_me(killer) => out.push(ev("objective", tr("Inhibitor").into())),
                "GameEnd" => match str_of(e, "Result") {
                    "Win" => out.push(ev(titles::KIND_RESULT, tr("Victory").into())),
                    "Lose" => out.push(ev(titles::KIND_RESULT, tr("Defeat").into())),
                    _ => {}
                },
                _ => {}
            }
        }
        // With a unique name nothing is pending: the credit only matters between
        // a score change and its event when two players share the name.
        self.credit = if ambiguous { credit } else { (0, 0, 0) };
        Some(out)
    }
}

/// Background thread: polls the API every second while a game is running
/// (faster at its very start, see the loop).
pub fn spawn() {
    std::thread::spawn(|| {
        let Some(agent) = agent() else { return };
        let mut poller =
            Poller { agent, last_id: -1, last_game_time: 0.0, anchor: None, champion_saved: false, scores: (0, 0, 0), credit: (0, 0, 0) };
        loop {
            // Process name is data (compared against the process list).
            let in_game = crate::games::running_exes().contains("league of legends.exe");
            if !in_game {
                // Out of game: poll the process list slowly. The event counter is
                // kept: the game client restarting in the same match (crash,
                // reconnect) must not read every event again. A new game is
                // detected by its game time going backwards (see `tick`).
                set_live(None);
                std::thread::sleep(Duration::from_secs(3));
                continue;
            }
            if let Some(evs) = poller.tick() {
                if !evs.is_empty() {
                    // Opened per batch: events are rare, and this avoids keeping
                    // a second long-lived connection next to the UI's.
                    if let Ok(db) = Db::open(&paths::get().db) {
                        let _ = db.insert_events(&evs);
                    }
                }
            }
            // Four times a second while the clock reads the first seconds:
            // the API already answers during the loading screen, with a still
            // clock, and the loading screen stats are hidden on the first
            // reading that shows it running. This sets how long they can
            // linger over the game. Once a second afterwards.
            let starting = live().is_some_and(|s| s.game_time < 5.0);
            std::thread::sleep(Duration::from_millis(if starting { 250 } else { 1000 }));
        }
    });
}
