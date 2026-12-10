//! Match history and player data, from Riot's servers (SGP) or the League
//! client (LCU), normalised into one model.
//!
//! Both sources describe the same games with different JSON shapes; this
//! module parses either into [`Game`] (summary: teams, participants, stats)
//! and [`Timeline`] (per-minute frames and events, for the details), so the
//! analysis ([`super::analysis`]) and the pages never look at raw JSON.
//!
//! Every fetch function is **blocking**: call it from a worker thread, for
//! example through [`Task::spawn`], which runs a closure on a thread, keeps
//! its result in a shared slot and asks the UI to redraw when it is ready.
//!
//! Source choice ([`preferred_source`]): the "Match history source" setting
//! (`config.connection.source`) picks SGP or the client; SGP is used only
//! when the account's server supports it and the client has published its
//! session tokens ([`super::sgp::Sgp::current`]). Any SGP error falls back
//! to the client for that request ([`MatchPage::fallback`] says why).
//!
//! Game summaries and timelines are cached in memory (LRU, 256 each, keyed
//! by source and game id) for the whole app session.
//!
//! Ported from League Akari (MIT): `shared/data-adapter/match-history/*`,
//! `main/shards/ongoing-game/match-history-loader.ts`,
//! `main/shards/ongoing-game/player-data-loader.ts`.

// Shared API: parts are only used by the ongoing game page (built separately).
#![allow(dead_code)]

use super::api::{enc, Error, Lcu, Result};
use crate::i18n::{tr, trf, trk};
use super::sgp::Sgp;
use super::state::s;
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

/// PUUID the client uses for empty slots (bots, hidden players).
pub const EMPTY_PUUID: &str = "00000000-0000-0000-0000-000000000000";

/// Summoner spell id of Flash.
pub const FLASH: i64 = 4;
/// Summoner spell id of Smite.
pub const SMITE: i64 = 11;

// ---------------------------------------------------------------- JSON helpers

/// Integer field, accepting integers and floats (SGP sometimes sends
/// `12.0`); 0 when missing.
fn n(v: &Value, k: &str) -> i64 {
    match v.get(k) {
        Some(x) => x.as_i64().or_else(|| x.as_f64().map(|f| f as i64)).unwrap_or(0),
        None => 0,
    }
}

/// Float field; 0 when missing.
fn f(v: &Value, k: &str) -> f64 {
    v.get(k).and_then(Value::as_f64).unwrap_or(0.0)
}

/// Boolean field; false when missing.
fn bo(v: &Value, k: &str) -> bool {
    v.get(k).and_then(Value::as_bool).unwrap_or(false)
}

/// Optional integer field (`None` when missing or null).
fn opt_n(v: &Value, k: &str) -> Option<i64> {
    v.get(k).and_then(|x| x.as_i64().or_else(|| x.as_f64().map(|f| f as i64)))
}

/// Optional float field (`None` when missing or null).
fn opt_f(v: &Value, k: &str) -> Option<f64> {
    v.get(k).and_then(Value::as_f64)
}

/// Array field as a slice (empty when missing).
fn arr<'a>(v: &'a Value, k: &str) -> &'a [Value] {
    v.get(k).and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[])
}

/// Map position point `{x, y}`.
fn point(v: Option<&Value>) -> Option<Point> {
    let v = v?;
    if !v.is_object() {
        return None;
    }
    Some(Point { x: f(v, "x"), y: f(v, "y") })
}

// ---------------------------------------------------------------- Model

/// Where a game or a page of games came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Source {
    /// Riot's servers (richer data: positions, pings, solo kills...).
    Sgp,
    /// The League client's local API.
    Lcu,
}

impl Source {
    /// Short key used in cache keys and logs.
    pub fn key(self) -> &'static str {
        match self {
            Source::Sgp => "sgp",
            Source::Lcu => "lcu",
        }
    }

    /// Label for the UI.
    pub fn label(self) -> &'static str {
        match self {
            Source::Sgp => tr("Riot servers"),
            Source::Lcu => tr("Client"),
        }
    }
}

/// Result of a game for one participant (or team).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Win,
    Loss,
    /// Early surrender ("remake"): the game does not count.
    Remake,
    /// The game was aborted (`endOfGameResult` starting with `Abort_`).
    Abort,
}

impl Outcome {
    /// Akari's `computeWinResult`: abort first, then remake, then a team
    /// early surrender counts as a loss, then the `win` flag.
    pub fn compute(end_of_game_result: &str, early_surrender: bool, team_early_surrendered: bool, win: bool) -> Outcome {
        if end_of_game_result.starts_with("Abort_") {
            Outcome::Abort
        } else if early_surrender {
            Outcome::Remake
        } else if team_early_surrendered {
            Outcome::Loss
        } else if win {
            Outcome::Win
        } else {
            Outcome::Loss
        }
    }

    /// One-letter label used in compact lists (W / L / R / Abrt).
    pub fn short(self) -> &'static str {
        match self {
            Outcome::Win => "W",
            Outcome::Loss => "L",
            Outcome::Remake => "R",
            Outcome::Abort => "Abrt",
        }
    }

    /// Word for the UI.
    pub fn label(self) -> &'static str {
        match self {
            Outcome::Win => tr("Victory"),
            Outcome::Loss => tr("Defeat"),
            Outcome::Remake => tr("Remake"),
            Outcome::Abort => tr("Aborted"),
        }
    }
}

/// Map coordinates (Summoner's Rift is about 15000 × 15000).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

/// One rune page style (primary or secondary tree).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PerkStyle {
    /// Style (tree) id, e.g. 8100 Domination.
    pub style: i64,
    /// Selected perks, in order (keystone first for the primary style).
    pub selections: Vec<i64>,
}

/// Runes of a participant.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Perks {
    /// Primary then secondary style.
    pub styles: Vec<PerkStyle>,
    /// Stat shards (offense, flex, defense); SGP only.
    pub stat_perks: Option<[i64; 3]>,
}

impl Perks {
    /// Primary style id (0 when unknown).
    pub fn primary_style(&self) -> i64 {
        self.styles.first().map(|s| s.style).unwrap_or(0)
    }

    /// Secondary style id (0 when unknown).
    pub fn sub_style(&self) -> i64 {
        self.styles.get(1).map(|s| s.style).unwrap_or(0)
    }

    /// Keystone perk id (0 when unknown).
    pub fn keystone(&self) -> i64 {
        self.styles.first().and_then(|s| s.selections.first().copied()).unwrap_or(0)
    }
}

/// Pings of a participant (SGP only).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Pings {
    pub all_in: i64,
    pub assist_me: i64,
    pub basic: i64,
    pub command: i64,
    pub danger: i64,
    pub enemy_missing: i64,
    pub enemy_vision: i64,
    pub get_back: i64,
    pub hold: i64,
    pub need_vision: i64,
    pub on_my_way: i64,
    pub push: i64,
    pub retreat: i64,
    pub vision_cleared: i64,
}

impl Pings {
    /// Sum of every ping kind.
    pub fn total(&self) -> i64 {
        self.all_in
            + self.assist_me
            + self.basic
            + self.command
            + self.danger
            + self.enemy_missing
            + self.enemy_vision
            + self.get_back
            + self.hold
            + self.need_vision
            + self.on_my_way
            + self.push
            + self.retreat
            + self.vision_cleared
    }
}

/// One player of a game, with their end-of-game stats.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Participant {
    pub puuid: String,
    /// 1-based id used by timelines (`participantFrames`, events).
    pub participant_id: i64,
    /// Riot ID game name (or the old summoner name).
    pub game_name: String,
    pub tag_line: String,
    pub profile_icon: i64,
    pub champion_id: i64,
    /// `TOP`, `JUNGLE`, `MIDDLE`, `BOTTOM` or `UTILITY`; SGP only (the client
    /// does not record positions).
    pub position: Option<String>,
    /// Raw team id: 100 (blue) or 200 (red); in Arena the client's team.
    pub team_id: i64,
    /// Arena duo id (0 elsewhere).
    pub subteam_id: i64,
    /// Team identifier: `TEAM-100`, `TEAM-200`, or `CHERRY-{subteam}` in Arena.
    pub team_key: String,
    /// Items in slots 0..=6 (6 is the trinket); 0 = empty slot.
    pub items: [i64; 7],
    /// Extra role item slot (0 when none).
    pub role_bound_item: i64,
    /// Arena augments (non-zero only).
    pub augments: Vec<i64>,
    /// Summoner spells (D, F).
    pub spells: [i64; 2],
    pub perks: Perks,
    pub level: i64,
    pub kills: i64,
    pub deaths: i64,
    pub assists: i64,
    /// `(K + A) / max(D, 1)`.
    pub kda: f64,
    /// `(K + A) / team kills` (team kills counted as 1 when 0).
    pub kill_participation: f64,
    pub damage_to_champions: i64,
    pub physical_damage_to_champions: i64,
    pub magic_damage_to_champions: i64,
    pub true_damage_to_champions: i64,
    pub damage_taken: i64,
    pub physical_damage_taken: i64,
    pub magic_damage_taken: i64,
    pub true_damage_taken: i64,
    pub damage_self_mitigated: i64,
    pub damage_to_towers: i64,
    pub damage_to_objectives: i64,
    pub gold_earned: i64,
    pub gold_spent: i64,
    /// Lane minions.
    pub minions_killed: i64,
    /// Jungle monsters.
    pub neutral_minions_killed: i64,
    /// Minions + monsters.
    pub cs: i64,
    pub heal: i64,
    pub vision_score: i64,
    pub wards_placed: i64,
    pub wards_killed: i64,
    pub control_wards_bought: i64,
    /// Seconds spent crowd-controlling enemies.
    pub time_ccing_others: i64,
    pub win: bool,
    /// Result for this participant (remake and abort included).
    pub outcome: Outcome,
    /// The game ended by a surrender vote (either kind).
    pub surrender: bool,
    pub early_surrender: bool,
    pub team_early_surrendered: bool,
    /// Arena placement (1..=8; 0 elsewhere).
    pub subteam_placement: i64,
    pub double_kills: i64,
    pub triple_kills: i64,
    pub quadra_kills: i64,
    pub penta_kills: i64,
    /// SGP only.
    pub solo_kills: Option<i64>,
    /// SGP only.
    pub shielded_on_teammates: Option<i64>,
    /// SGP only.
    pub effective_heal_and_shielding: Option<f64>,
    /// SGP only.
    pub pings: Option<Pings>,
}

impl Default for Outcome {
    fn default() -> Self {
        Outcome::Loss
    }
}

/// An objective counter of a team.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Objective {
    /// Took the first one (`None` when the source does not say).
    pub first: Option<bool>,
    pub kills: i64,
}

/// One team of a two-team game.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Team {
    /// 100 (blue) or 200 (red).
    pub team_id: i64,
    pub win: bool,
    /// Banned champion ids with their pick turn.
    pub bans: Vec<(i64, i64)>,
    pub baron: Objective,
    pub dragon: Objective,
    /// Voidgrubs.
    pub horde: Objective,
    pub rift_herald: Objective,
    pub tower: Objective,
    pub inhibitor: Objective,
    /// Atakhan (SGP only).
    pub atakhan: Option<Objective>,
    /// Champion kills objective (first blood; SGP only).
    pub champion: Option<Objective>,
}

/// One game (summary), from either source.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Game {
    pub id: i64,
    pub source: Option<Source>,
    /// Platform the game was played on (`EUW1`...).
    pub platform: String,
    /// Creation time, Unix milliseconds.
    pub created_ms: i64,
    /// Duration in seconds.
    pub duration_s: i64,
    pub queue_id: i64,
    pub map_id: i64,
    /// `CLASSIC`, `ARAM`, `CHERRY` (Arena)...
    pub mode: String,
    /// `MATCHED_GAME`, `CUSTOM_GAME`...
    pub game_type: String,
    pub version: String,
    /// `GameComplete`, `Abort_...`; may be empty.
    pub end_of_game_result: String,
    pub mutators: Vec<String>,
    pub participants: Vec<Participant>,
    /// Teams of a two-team game (empty in Arena).
    pub teams: Vec<Team>,
}

/// PvE queues (bots, tutorials, special PvE events): excluded from analysis.
const PVE_QUEUES: &[i64] = &[
    31, 32, 33, 34, 35, 36, 52, 800, 801, 810, 820, 830, 831, 832, 840, 841, 842, 850, 851, 852, 860, 870, 880, 890, 2000, 2010, 2020,
    90, 91, 92, 950, 951, 960, 961, 981, 982, 990, 1030, 1031, 1032, 1040, 1041, 1050, 1051, 1060, 1061, 1070, 1071, 1800, 1810, 1820,
    1830, 1840, 1850, 1860, 1870, 1880, 1890,
];

/// True for PvE queues (bots, tutorials, Swarm...).
pub fn is_pve_queue(queue_id: i64) -> bool {
    PVE_QUEUES.contains(&queue_id)
}

impl Game {
    /// Arena (2v2v2v2...) game.
    pub fn is_cherry(&self) -> bool {
        self.mode == "CHERRY"
    }

    /// End time, Unix milliseconds.
    pub fn ended_ms(&self) -> i64 {
        self.created_ms + self.duration_s * 1000
    }

    /// Participant of `puuid`.
    pub fn participant(&self, puuid: &str) -> Option<&Participant> {
        if puuid.is_empty() {
            return None;
        }
        self.participants.iter().find(|p| p.puuid == puuid)
    }

    /// Participant by timeline id.
    pub fn by_participant_id(&self, id: i64) -> Option<&Participant> {
        self.participants.iter().find(|p| p.participant_id == id)
    }

    /// Team identifiers in display order (blue then red, Arena by subteam).
    pub fn team_keys(&self) -> Vec<String> {
        let mut keys: Vec<String> = Vec::new();
        for p in &self.participants {
            if !keys.contains(&p.team_key) {
                keys.push(p.team_key.clone());
            }
        }
        keys.sort_by_key(|k| (k.starts_with("CHERRY"), k.rsplit('-').next().and_then(|n| n.parse::<i64>().ok()).unwrap_or(0)));
        keys
    }

    /// Participants of a team identifier.
    pub fn team_members(&self, key: &str) -> Vec<&Participant> {
        self.participants.iter().filter(|p| p.team_key == key).collect()
    }

    /// Team info by raw team id (two-team games only).
    pub fn team(&self, team_id: i64) -> Option<&Team> {
        self.teams.iter().find(|t| t.team_id == team_id)
    }

    /// PvE or non-matchmade game (excluded from analysis).
    pub fn is_pve_or_unmatched(&self) -> bool {
        self.game_type != "MATCHED_GAME" || is_pve_queue(self.queue_id)
    }

    /// Kills of every team, by team key.
    fn team_kills(&self) -> HashMap<String, i64> {
        let mut m = HashMap::new();
        for p in &self.participants {
            *m.entry(p.team_key.clone()).or_insert(0) += p.kills;
        }
        m
    }

    /// Fills `kill_participation` once all participants are known.
    fn finish(&mut self) {
        let tk = self.team_kills();
        for p in &mut self.participants {
            let k = tk.get(&p.team_key).copied().unwrap_or(0);
            p.kill_participation = (p.kills + p.assists) as f64 / k.max(1) as f64;
        }
    }
}

/// Team identifier of a participant (Akari's `teamIdentifier`).
fn team_key(cherry: bool, team_id: i64, subteam: i64) -> String {
    if cherry {
        format!("CHERRY-{subteam}")
    } else {
        format!("TEAM-{team_id}")
    }
}

/// Keeps one of the five lane positions; anything else (`""`, `Invalid`) is unknown.
fn position(s: &str) -> Option<String> {
    match s {
        "TOP" | "JUNGLE" | "MIDDLE" | "BOTTOM" | "UTILITY" => Some(s.to_string()),
        _ => None,
    }
}

// ---------------------------------------------------------------- SGP parsing

/// Parses an SGP game summary (`{metadata, json}`, or the `json` object
/// itself). `None` when the game has no `json` body (SGP returns such
/// entries for games it cannot serve).
pub fn parse_sgp_game(v: &Value) -> Option<Game> {
    let j = v.get("json").unwrap_or(v);
    if !j.is_object() || j.get("participants").is_none() {
        return None;
    }
    let mode = s(j, "gameMode").to_string();
    let cherry = mode == "CHERRY";
    let eog = s(j, "endOfGameResult").to_string();
    let mut g = Game {
        id: n(j, "gameId"),
        source: Some(Source::Sgp),
        platform: s(j, "platformId").to_string(),
        created_ms: n(j, "gameCreation"),
        duration_s: n(j, "gameDuration"),
        queue_id: n(j, "queueId"),
        map_id: n(j, "mapId"),
        mode,
        game_type: s(j, "gameType").to_string(),
        version: s(j, "gameVersion").to_string(),
        end_of_game_result: eog.clone(),
        mutators: arr(j, "gameModeMutators").iter().filter_map(Value::as_str).map(str::to_string).collect(),
        participants: Vec::new(),
        teams: Vec::new(),
    };
    // Some old SGP records give the duration in milliseconds.
    if g.duration_s > 100_000 {
        g.duration_s /= 1000;
    }
    for p in arr(j, "participants") {
        let ch = p.get("challenges");
        let perks = p.get("perks");
        let pings = Pings {
            all_in: n(p, "allInPings"),
            assist_me: n(p, "assistMePings"),
            basic: n(p, "basicPings"),
            command: n(p, "commandPings"),
            danger: n(p, "dangerPings"),
            enemy_missing: n(p, "enemyMissingPings"),
            enemy_vision: n(p, "enemyVisionPings"),
            get_back: n(p, "getBackPings"),
            hold: n(p, "holdPings"),
            need_vision: n(p, "needVisionPings"),
            on_my_way: n(p, "onMyWayPings"),
            push: n(p, "pushPings"),
            retreat: n(p, "retreatPings"),
            vision_cleared: n(p, "visionClearedPings"),
        };
        let (early, team_early, win) = (bo(p, "gameEndedInEarlySurrender"), bo(p, "teamEarlySurrendered"), bo(p, "win"));
        let (kills, deaths, assists) = (n(p, "kills"), n(p, "deaths"), n(p, "assists"));
        let (minions, neutral) = (n(p, "totalMinionsKilled"), n(p, "neutralMinionsKilled"));
        let name = [s(p, "riotIdGameName"), s(p, "summonerName")].into_iter().find(|x| !x.is_empty()).unwrap_or("");
        g.participants.push(Participant {
            puuid: s(p, "puuid").to_string(),
            participant_id: n(p, "participantId"),
            game_name: name.to_string(),
            tag_line: s(p, "riotIdTagline").to_string(),
            profile_icon: n(p, "profileIcon"),
            champion_id: n(p, "championId"),
            position: position(s(p, "teamPosition")),
            team_id: n(p, "teamId"),
            subteam_id: n(p, "playerSubteamId"),
            team_key: team_key(cherry, n(p, "teamId"), n(p, "playerSubteamId")),
            items: std::array::from_fn(|k| n(p, &format!("item{k}"))),
            role_bound_item: n(p, "roleBoundItem"),
            augments: (1..=6).map(|k| n(p, &format!("playerAugment{k}"))).filter(|a| *a != 0).collect(),
            spells: [n(p, "spell1Id"), n(p, "spell2Id")],
            perks: perks.map(parse_sgp_perks).unwrap_or_default(),
            level: n(p, "champLevel"),
            kills,
            deaths,
            assists,
            kda: (kills + assists) as f64 / deaths.max(1) as f64,
            kill_participation: 0.0,
            damage_to_champions: n(p, "totalDamageDealtToChampions"),
            physical_damage_to_champions: n(p, "physicalDamageDealtToChampions"),
            magic_damage_to_champions: n(p, "magicDamageDealtToChampions"),
            true_damage_to_champions: n(p, "trueDamageDealtToChampions"),
            damage_taken: n(p, "totalDamageTaken"),
            physical_damage_taken: n(p, "physicalDamageTaken"),
            magic_damage_taken: n(p, "magicDamageTaken"),
            true_damage_taken: n(p, "trueDamageTaken"),
            damage_self_mitigated: n(p, "damageSelfMitigated"),
            damage_to_towers: n(p, "damageDealtToTurrets"),
            damage_to_objectives: n(p, "damageDealtToObjectives"),
            gold_earned: n(p, "goldEarned"),
            gold_spent: n(p, "goldSpent"),
            minions_killed: minions,
            neutral_minions_killed: neutral,
            cs: minions + neutral,
            heal: n(p, "totalHeal"),
            vision_score: n(p, "visionScore"),
            wards_placed: n(p, "wardsPlaced"),
            wards_killed: n(p, "wardsKilled"),
            control_wards_bought: n(p, "visionWardsBoughtInGame"),
            time_ccing_others: n(p, "timeCCingOthers"),
            win,
            outcome: Outcome::compute(&eog, early, team_early, win),
            surrender: bo(p, "gameEndedInSurrender") || early,
            early_surrender: early,
            team_early_surrendered: team_early,
            subteam_placement: n(p, "subteamPlacement"),
            double_kills: n(p, "doubleKills"),
            triple_kills: n(p, "tripleKills"),
            quadra_kills: n(p, "quadraKills"),
            penta_kills: n(p, "pentaKills"),
            solo_kills: ch.and_then(|c| opt_n(c, "soloKills")),
            shielded_on_teammates: opt_n(p, "totalDamageShieldedOnTeammates"),
            effective_heal_and_shielding: ch.and_then(|c| opt_f(c, "effectiveHealAndShielding")),
            pings: Some(pings),
        });
    }
    for t in arr(j, "teams") {
        let o = t.get("objectives");
        let obj = |k: &str| -> Option<Objective> {
            let x = o?.get(k)?;
            Some(Objective { first: x.get("first").and_then(Value::as_bool), kills: n(x, "kills") })
        };
        g.teams.push(Team {
            team_id: n(t, "teamId"),
            win: bo(t, "win"),
            bans: arr(t, "bans").iter().map(|b| (n(b, "championId"), n(b, "pickTurn"))).collect(),
            baron: obj("baron").unwrap_or_default(),
            dragon: obj("dragon").unwrap_or_default(),
            horde: obj("horde").unwrap_or_default(),
            rift_herald: obj("riftHerald").unwrap_or_default(),
            tower: obj("tower").unwrap_or_default(),
            inhibitor: obj("inhibitor").unwrap_or_default(),
            atakhan: obj("atakhan"),
            champion: obj("champion"),
        });
    }
    g.finish();
    Some(g)
}

/// SGP `perks` object (same shape Akari maps the client's runes onto).
fn parse_sgp_perks(v: &Value) -> Perks {
    let styles = arr(v, "styles")
        .iter()
        .map(|st| PerkStyle { style: n(st, "style"), selections: arr(st, "selections").iter().map(|x| n(x, "perk")).collect() })
        .collect();
    let stat_perks = v.get("statPerks").filter(|x| x.is_object()).map(|x| [n(x, "offense"), n(x, "flex"), n(x, "defense")]);
    Perks { styles, stat_perks }
}

// ---------------------------------------------------------------- LCU parsing

/// Parses a client game (`/lol-match-history/v1/games/{id}` or an entry of
/// the matches list, which only contains the requested player).
pub fn parse_lcu_game(j: &Value) -> Option<Game> {
    if !j.is_object() || j.get("participants").is_none() {
        return None;
    }
    let mode = s(j, "gameMode").to_string();
    let cherry = mode == "CHERRY";
    let eog = s(j, "endOfGameResult").to_string();
    let mut g = Game {
        id: n(j, "gameId"),
        source: Some(Source::Lcu),
        platform: s(j, "platformId").to_string(),
        created_ms: n(j, "gameCreation"),
        duration_s: n(j, "gameDuration"),
        queue_id: n(j, "queueId"),
        map_id: n(j, "mapId"),
        mode,
        game_type: s(j, "gameType").to_string(),
        version: s(j, "gameVersion").to_string(),
        end_of_game_result: eog.clone(),
        mutators: arr(j, "gameModeMutators").iter().filter_map(Value::as_str).map(str::to_string).collect(),
        participants: Vec::new(),
        teams: Vec::new(),
    };
    let identities: HashMap<i64, &Value> = arr(j, "participantIdentities").iter().map(|x| (n(x, "participantId"), x)).collect();
    for p in arr(j, "participants") {
        let pid = n(p, "participantId");
        // Akari drops participants without an identity (nothing to show).
        let Some(id) = identities.get(&pid) else { continue };
        let player = id.get("player").unwrap_or(&Value::Null);
        let st = p.get("stats").unwrap_or(&Value::Null);
        let (early, team_early, win) = (bo(st, "gameEndedInEarlySurrender"), bo(st, "teamEarlySurrendered"), bo(st, "win"));
        let (kills, deaths, assists) = (n(st, "kills"), n(st, "deaths"), n(st, "assists"));
        let (minions, neutral) = (n(st, "totalMinionsKilled"), n(st, "neutralMinionsKilled"));
        let name = [s(player, "gameName"), s(player, "summonerName")].into_iter().find(|x| !x.is_empty()).unwrap_or("");
        let perk = |k: usize| n(st, &format!("perk{k}"));
        g.participants.push(Participant {
            puuid: s(player, "puuid").to_string(),
            participant_id: pid,
            game_name: name.to_string(),
            tag_line: s(player, "tagLine").to_string(),
            profile_icon: n(player, "profileIcon"),
            champion_id: n(p, "championId"),
            position: None,
            team_id: n(p, "teamId"),
            subteam_id: n(st, "playerSubteamId"),
            team_key: team_key(cherry, n(p, "teamId"), n(st, "playerSubteamId")),
            items: std::array::from_fn(|k| n(st, &format!("item{k}"))),
            role_bound_item: n(st, "roleBoundItem"),
            augments: (1..=6).map(|k| n(st, &format!("playerAugment{k}"))).filter(|a| *a != 0).collect(),
            spells: [n(p, "spell1Id"), n(p, "spell2Id")],
            perks: Perks {
                styles: vec![
                    PerkStyle { style: n(st, "perkPrimaryStyle"), selections: (0..4).map(perk).collect() },
                    PerkStyle { style: n(st, "perkSubStyle"), selections: (4..6).map(perk).collect() },
                ],
                stat_perks: None,
            },
            level: n(st, "champLevel"),
            kills,
            deaths,
            assists,
            kda: (kills + assists) as f64 / deaths.max(1) as f64,
            kill_participation: 0.0,
            damage_to_champions: n(st, "totalDamageDealtToChampions"),
            physical_damage_to_champions: n(st, "physicalDamageDealtToChampions"),
            magic_damage_to_champions: n(st, "magicDamageDealtToChampions"),
            true_damage_to_champions: n(st, "trueDamageDealtToChampions"),
            damage_taken: n(st, "totalDamageTaken"),
            physical_damage_taken: n(st, "physicalDamageTaken"),
            // The client spells this one "magicalDamageTaken".
            magic_damage_taken: n(st, "magicalDamageTaken"),
            true_damage_taken: n(st, "trueDamageTaken"),
            damage_self_mitigated: n(st, "damageSelfMitigated"),
            damage_to_towers: n(st, "damageDealtToTurrets"),
            damage_to_objectives: n(st, "damageDealtToObjectives"),
            gold_earned: n(st, "goldEarned"),
            gold_spent: n(st, "goldSpent"),
            minions_killed: minions,
            neutral_minions_killed: neutral,
            cs: minions + neutral,
            heal: n(st, "totalHeal"),
            vision_score: n(st, "visionScore"),
            wards_placed: n(st, "wardsPlaced"),
            wards_killed: n(st, "wardsKilled"),
            control_wards_bought: n(st, "visionWardsBoughtInGame"),
            time_ccing_others: n(st, "timeCCingOthers"),
            win,
            outcome: Outcome::compute(&eog, early, team_early, win),
            surrender: bo(st, "gameEndedInSurrender") || early,
            early_surrender: early,
            team_early_surrendered: team_early,
            subteam_placement: n(st, "subteamPlacement"),
            double_kills: n(st, "doubleKills"),
            triple_kills: n(st, "tripleKills"),
            quadra_kills: n(st, "quadraKills"),
            penta_kills: n(st, "pentaKills"),
            solo_kills: None,
            shielded_on_teammates: None,
            effective_heal_and_shielding: None,
            pings: None,
        });
    }
    for t in arr(j, "teams") {
        let objective = |first: Option<&str>, kills: &str| Objective { first: first.and_then(|k| t.get(k)).and_then(Value::as_bool), kills: n(t, kills) };
        g.teams.push(Team {
            team_id: n(t, "teamId"),
            // "Win" / "Fail".
            win: s(t, "win") == "Win" || bo(t, "win"),
            bans: arr(t, "bans").iter().map(|b| (n(b, "championId"), n(b, "pickTurn"))).collect(),
            baron: objective(Some("firstBaron"), "baronKills"),
            // The client really spells it "firstDargon".
            dragon: objective(Some("firstDargon"), "dragonKills"),
            horde: objective(None, "hordeKills"),
            rift_herald: objective(None, "riftHeraldKills"),
            tower: objective(Some("firstTower"), "towerKills"),
            inhibitor: objective(Some("firstInhibitor"), "inhibitorKills"),
            atakhan: None,
            champion: None,
        });
    }
    g.finish();
    Some(g)
}

// ---------------------------------------------------------------- Timelines

/// State of one participant at a frame.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ParticipantFrame {
    pub level: i64,
    pub minions_killed: i64,
    pub jungle_minions_killed: i64,
    pub total_gold: i64,
    pub current_gold: i64,
    pub xp: i64,
    pub position: Option<Point>,
    /// Cumulative damage to champions; only in SGP's detailed frames.
    pub damage_to_champions: Option<f64>,
}

/// One timeline event (kills, objectives, items...). Fields that do not
/// apply to the event kind are 0 / empty.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TimelineEvent {
    /// `CHAMPION_KILL`, `ELITE_MONSTER_KILL`, `BUILDING_KILL`,
    /// `ITEM_PURCHASED`, `WARD_PLACED`, `LEVEL_UP`...
    pub kind: String,
    /// Game time in milliseconds.
    pub timestamp_ms: i64,
    pub killer_id: i64,
    pub victim_id: i64,
    pub assisting_ids: Vec<i64>,
    /// Participant of item / level / skill events.
    pub participant_id: i64,
    pub position: Option<Point>,
    /// `DRAGON`, `HORDE`, `RIFTHERALD`, `BARON_NASHOR`, `ATAKHAN`...
    pub monster_type: String,
    pub monster_sub_type: String,
    /// Team of the killer (elite monsters), when the source gives it.
    pub killer_team_id: Option<i64>,
    /// Team owning the building (building kills).
    pub team_id: i64,
    pub item_id: i64,
    pub building_type: String,
    pub lane_type: String,
}

/// One frame of a timeline (one per minute).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Frame {
    pub timestamp_ms: i64,
    /// By participant id.
    pub participants: HashMap<i64, ParticipantFrame>,
    pub events: Vec<TimelineEvent>,
}

/// A game's timeline ("details").
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Timeline {
    pub game_id: i64,
    pub source: Option<Source>,
    pub frames: Vec<Frame>,
}

/// Parses frames shared by both sources.
fn parse_frames(frames: &[Value]) -> Vec<Frame> {
    frames
        .iter()
        .map(|fr| {
            let mut participants = HashMap::new();
            if let Some(map) = fr.get("participantFrames").and_then(Value::as_object) {
                for (k, pf) in map {
                    let id = k.parse::<i64>().ok().filter(|id| *id > 0).unwrap_or_else(|| n(pf, "participantId"));
                    participants.insert(
                        id,
                        ParticipantFrame {
                            level: n(pf, "level"),
                            minions_killed: n(pf, "minionsKilled"),
                            jungle_minions_killed: n(pf, "jungleMinionsKilled"),
                            total_gold: n(pf, "totalGold"),
                            current_gold: n(pf, "currentGold"),
                            xp: n(pf, "xp"),
                            position: point(pf.get("position")),
                            damage_to_champions: pf.get("damageStats").and_then(|d| opt_f(d, "totalDamageDoneToChampions")),
                        },
                    );
                }
            }
            let events = arr(fr, "events")
                .iter()
                .map(|e| TimelineEvent {
                    kind: s(e, "type").to_string(),
                    timestamp_ms: n(e, "timestamp"),
                    killer_id: n(e, "killerId"),
                    victim_id: n(e, "victimId"),
                    assisting_ids: arr(e, "assistingParticipantIds").iter().filter_map(Value::as_i64).collect(),
                    participant_id: n(e, "participantId"),
                    position: point(e.get("position")),
                    monster_type: s(e, "monsterType").to_string(),
                    monster_sub_type: s(e, "monsterSubType").to_string(),
                    killer_team_id: opt_n(e, "killerTeamId").filter(|t| *t > 0),
                    team_id: n(e, "teamId"),
                    item_id: n(e, "itemId"),
                    building_type: s(e, "buildingType").to_string(),
                    lane_type: s(e, "laneType").to_string(),
                })
                .collect();
            Frame { timestamp_ms: n(fr, "timestamp"), participants, events }
        })
        .collect()
}

/// Parses SGP game details (`{metadata, json: {frames}}`).
pub fn parse_sgp_timeline(v: &Value) -> Option<Timeline> {
    let j = v.get("json").unwrap_or(v);
    let frames = j.get("frames")?.as_array()?;
    Some(Timeline { game_id: n(j, "gameId"), source: Some(Source::Sgp), frames: parse_frames(frames) })
}

/// Parses a client timeline (`/lol-match-history/v1/game-timelines/{id}`).
pub fn parse_lcu_timeline(v: &Value, game_id: i64) -> Option<Timeline> {
    let frames = v.get("frames")?.as_array()?;
    Some(Timeline { game_id, source: Some(Source::Lcu), frames: parse_frames(frames) })
}

// ---------------------------------------------------------------- Caches

/// Small least-recently-used map (O(n) touch, fine for a few hundred
/// entries).
pub struct Lru<V> {
    cap: usize,
    map: HashMap<String, V>,
    order: VecDeque<String>,
}

impl<V: Clone> Lru<V> {
    /// Empty cache holding at most `cap` entries.
    pub fn new(cap: usize) -> Self {
        Lru { cap: cap.max(1), map: HashMap::new(), order: VecDeque::new() }
    }

    /// Value of `key`, marked as most recently used.
    pub fn get(&mut self, key: &str) -> Option<V> {
        let v = self.map.get(key)?.clone();
        self.touch(key);
        Some(v)
    }

    /// Inserts or replaces `key`, evicting the least recently used entry
    /// when full.
    pub fn put(&mut self, key: String, v: V) {
        if self.map.insert(key.clone(), v).is_some() {
            self.touch(&key);
            return;
        }
        self.order.push_back(key);
        while self.order.len() > self.cap {
            if let Some(old) = self.order.pop_front() {
                self.map.remove(&old);
            }
        }
    }

    /// Number of entries.
    pub fn len(&self) -> usize {
        self.map.len()
    }

    /// True when empty.
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    fn touch(&mut self, key: &str) {
        if let Some(i) = self.order.iter().position(|k| k == key) {
            if let Some(k) = self.order.remove(i) {
                self.order.push_back(k);
            }
        }
    }
}

/// Capacity of each cache (Akari's value).
const CACHE_SIZE: usize = 256;

fn summaries() -> &'static Mutex<Lru<Arc<Game>>> {
    static C: OnceLock<Mutex<Lru<Arc<Game>>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(Lru::new(CACHE_SIZE)))
}

fn timelines() -> &'static Mutex<Lru<Arc<Timeline>>> {
    static C: OnceLock<Mutex<Lru<Arc<Timeline>>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(Lru::new(CACHE_SIZE)))
}

fn cache_key(src: Source, id: i64) -> String {
    format!("{}:{id}", src.key())
}

/// Cached summary of a game, if any (either source; SGP preferred).
pub fn cached_game(game_id: i64) -> Option<Arc<Game>> {
    let mut c = summaries().lock().unwrap();
    c.get(&cache_key(Source::Sgp, game_id)).or_else(|| c.get(&cache_key(Source::Lcu, game_id)))
}

/// Cached timeline of a game, if any (either source).
pub fn cached_timeline(game_id: i64) -> Option<Arc<Timeline>> {
    let mut c = timelines().lock().unwrap();
    c.get(&cache_key(Source::Sgp, game_id)).or_else(|| c.get(&cache_key(Source::Lcu, game_id)))
}

fn remember(g: Game) -> Arc<Game> {
    let g = Arc::new(g);
    if let Some(src) = g.source {
        summaries().lock().unwrap().put(cache_key(src, g.id), g.clone());
    }
    g
}

// ---------------------------------------------------------------- Fetching

/// Client API, or a "not connected" error.
fn lcu() -> Result<Lcu> {
    super::api().ok_or_else(|| Error::Net(tr("Not connected to the League client").into()))
}

/// Source to use for the next request: SGP when the setting asks for it
/// and SGP is usable for the connected account, otherwise the client.
pub fn preferred_source() -> Source {
    if super::config::get().connection.source == "sgp" && Sgp::current().is_some() {
        Source::Sgp
    } else {
        Source::Lcu
    }
}

/// Queue filter of a match list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub enum QueueFilter {
    #[default]
    All,
    /// Ranked solo/duo and flex.
    Ranked,
    /// Draft, blind, quickplay and swiftplay.
    Normal,
    /// ARAM (and ARAM variants).
    Aram,
    /// Arena.
    Arena,
    /// One queue id.
    Queue(i64),
}

impl QueueFilter {
    /// Filters offered by the match history page (labels in English: the
    /// page passes them to `tr`).
    pub const MAIN: [(QueueFilter, &'static str); 5] = [
        (QueueFilter::All, trk("All")),
        (QueueFilter::Ranked, trk("Ranked")),
        (QueueFilter::Normal, trk("Normal")),
        (QueueFilter::Aram, trk("ARAM")),
        (QueueFilter::Arena, trk("Arena")),
    ];

    /// SGP tag of the filter (`None` = no filter).
    pub fn tag(self) -> Option<String> {
        match self {
            QueueFilter::All => None,
            QueueFilter::Ranked => Some("ranked".into()),
            QueueFilter::Normal => Some("normal".into()),
            QueueFilter::Aram => Some("q_450".into()),
            QueueFilter::Arena => Some("q_1700".into()),
            QueueFilter::Queue(q) => Some(format!("q_{q}")),
        }
    }

    /// Whether a game of `queue_id` passes the filter (used for the client
    /// source, which cannot filter by itself).
    pub fn matches(self, queue_id: i64) -> bool {
        match self {
            QueueFilter::All => true,
            QueueFilter::Ranked => matches!(queue_id, 420 | 440),
            QueueFilter::Normal => matches!(queue_id, 400 | 430 | 480 | 490),
            QueueFilter::Aram => matches!(queue_id, 450 | 100 | 720 | 2400),
            QueueFilter::Arena => matches!(queue_id, 1700 | 1710),
            QueueFilter::Queue(q) => q == queue_id,
        }
    }
}

/// One page of a player's match history.
#[derive(Debug, Clone, Default)]
pub struct MatchPage {
    /// Games, newest first.
    pub games: Vec<Arc<Game>>,
    /// Source that served the page.
    pub source: Option<Source>,
    /// Index to pass as `start` to get the next page.
    pub next_start: usize,
    /// The source may have older games.
    pub has_more: bool,
    /// SGP was wanted but failed: the error, the page came from the client.
    pub fallback: Option<String>,
}

/// One page of `puuid`'s match history (newest first), from the preferred
/// source with a fallback to the client. `start` and `count` index the
/// unfiltered history; with the client source, `filter` is applied to the
/// returned games, so a page can hold fewer than `count` games.
pub fn match_history(puuid: &str, start: usize, count: usize, filter: QueueFilter) -> Result<MatchPage> {
    match_history_from(preferred_source(), puuid, start, count, filter)
}

/// [`match_history`] from a given source (SGP still falls back to the client).
pub fn match_history_from(source: Source, puuid: &str, start: usize, count: usize, filter: QueueFilter) -> Result<MatchPage> {
    if source == Source::Sgp {
        match Sgp::current() {
            Some(sgp) => match sgp_history(&sgp, puuid, start, count, filter) {
                Ok(p) => return Ok(p),
                Err(e) => {
                    super::state::log::warn(&format!("SGP match history failed, using the client: {e}"));
                    let mut p = lcu_history(puuid, start, count, filter)?;
                    p.fallback = Some(e.to_string());
                    return Ok(p);
                }
            },
            None => {
                let mut p = lcu_history(puuid, start, count, filter)?;
                p.fallback = super::sgp::unavailable_reason().map(str::to_string);
                return Ok(p);
            }
        }
    }
    lcu_history(puuid, start, count, filter)
}

fn sgp_history(sgp: &Sgp, puuid: &str, start: usize, count: usize, filter: QueueFilter) -> Result<MatchPage> {
    let v = sgp.match_history(puuid, start, count, filter.tag().as_deref())?;
    let raw = arr(&v, "games");
    let mut games: Vec<Arc<Game>> = raw.iter().filter_map(parse_sgp_game).map(remember).collect();
    games.sort_by_key(|g| std::cmp::Reverse(g.created_ms));
    Ok(MatchPage { games, source: Some(Source::Sgp), next_start: start + count, has_more: raw.len() >= count, fallback: None })
}

fn lcu_history(puuid: &str, start: usize, count: usize, filter: QueueFilter) -> Result<MatchPage> {
    let api = lcu()?;
    let end = start + count.max(1) - 1;
    let v = api.get(&format!("/lol-match-history/v1/products/lol/{}/matches?begIndex={start}&endIndex={end}", enc(puuid)))?;
    let list = v.pointer("/games/games").and_then(Value::as_array).cloned().unwrap_or_default();
    let has_more = list.len() >= count;
    // The list only carries the requested player: complete each game with
    // its full record (cached), a few requests at a time.
    let wanted: Vec<&Value> = list.iter().filter(|g| filter.matches(n(g, "queueId"))).collect();
    let mut games: Vec<Arc<Game>> = Vec::with_capacity(wanted.len());
    let results: Vec<Option<Arc<Game>>> = std::thread::scope(|sc| {
        let chunks: Vec<Vec<&Value>> = wanted.chunks(wanted.len().div_ceil(4).max(1)).map(|c| c.to_vec()).collect();
        let handles: Vec<_> = chunks
            .into_iter()
            .map(|chunk| {
                let api = api.clone();
                sc.spawn(move || {
                    chunk
                        .into_iter()
                        .map(|partial| {
                            let id = n(partial, "gameId");
                            if let Some(g) = summaries().lock().unwrap().get(&cache_key(Source::Lcu, id)) {
                                return Some(g);
                            }
                            match api.get(&format!("/lol-match-history/v1/games/{id}")).ok().and_then(|full| parse_lcu_game(&full)) {
                                Some(g) => Some(remember(g)),
                                // Keep the partial record rather than nothing.
                                None => parse_lcu_game(partial).map(Arc::new),
                            }
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        handles.into_iter().flat_map(|h| h.join().unwrap_or_default()).collect()
    });
    games.extend(results.into_iter().flatten());
    games.sort_by_key(|g| std::cmp::Reverse(g.created_ms));
    Ok(MatchPage { games, source: Some(Source::Lcu), next_start: start + count, has_more, fallback: None })
}

/// Summary of one game by id (cache first), from `source` or the
/// preferred one. SGP failures fall back to the client.
pub fn game(game_id: i64, source: Option<Source>) -> Result<Arc<Game>> {
    let src = source.unwrap_or_else(preferred_source);
    if let Some(g) = summaries().lock().unwrap().get(&cache_key(src, game_id)) {
        return Ok(g);
    }
    if src == Source::Sgp {
        if let Some(sgp) = Sgp::current() {
            if let Ok(Some(g)) = sgp.game_summary(game_id).map(|v| parse_sgp_game(&v)) {
                return Ok(remember(g));
            }
        }
        if let Some(g) = summaries().lock().unwrap().get(&cache_key(Source::Lcu, game_id)) {
            return Ok(g);
        }
    }
    let v = lcu()?.get(&format!("/lol-match-history/v1/games/{game_id}"))?;
    parse_lcu_game(&v).map(remember).ok_or_else(|| Error::Net(trf("game {id}: unreadable record", &[("id", &game_id)])))
}

/// Timeline of a game (cache first), from the game's own source (SGP
/// details, or the client's timeline), falling back to the other source.
pub fn timeline(game: &Game) -> Result<Arc<Timeline>> {
    let src = game.source.unwrap_or(Source::Lcu);
    if let Some(t) = timelines().lock().unwrap().get(&cache_key(src, game.id)) {
        return Ok(t);
    }
    let store = |t: Timeline| {
        let t = Arc::new(t);
        if let Some(s) = t.source {
            timelines().lock().unwrap().put(cache_key(s, t.game_id), t.clone());
        }
        t
    };
    let mut sgp_err = None;
    if src == Source::Sgp {
        match Sgp::current().ok_or_else(|| Error::Net(tr("SGP unavailable").into())).and_then(|s| s.game_details(game.id)) {
            Ok(v) => {
                if let Some(mut t) = parse_sgp_timeline(&v) {
                    t.game_id = game.id;
                    return Ok(store(t));
                }
            }
            Err(e) => sgp_err = Some(e),
        }
    }
    match lcu().and_then(|api| api.get(&format!("/lol-match-history/v1/game-timelines/{}", game.id))) {
        Ok(v) => parse_lcu_timeline(&v, game.id).map(store).ok_or_else(|| Error::Net(tr("unreadable timeline").into())),
        Err(e) => Err(sgp_err.unwrap_or(e)),
    }
}

// ---------------------------------------------------------------- Players

/// Summoner profile of a player.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Summoner {
    pub puuid: String,
    pub summoner_id: i64,
    pub game_name: String,
    pub tag_line: String,
    pub level: i64,
    pub profile_icon: i64,
    /// `PUBLIC` or `PRIVATE` (match history hidden from others).
    pub privacy: String,
}

impl Summoner {
    /// `name#tag` (just the name when the tag is unknown).
    pub fn riot_id(&self) -> String {
        if self.tag_line.is_empty() {
            self.game_name.clone()
        } else {
            format!("{}#{}", self.game_name, self.tag_line)
        }
    }

    /// Parses the client's summoner object (`/lol-summoner/...`), or SGP's
    /// (`name`, `level`), whichever fields exist.
    pub fn parse(v: &Value) -> Option<Summoner> {
        let puuid = s(v, "puuid");
        if puuid.is_empty() {
            return None;
        }
        let name = [s(v, "gameName"), s(v, "displayName"), s(v, "name")].into_iter().find(|x| !x.is_empty()).unwrap_or("");
        Some(Summoner {
            puuid: puuid.to_string(),
            summoner_id: [n(v, "summonerId"), n(v, "id")].into_iter().find(|x| *x != 0).unwrap_or(0),
            game_name: name.to_string(),
            tag_line: s(v, "tagLine").to_string(),
            level: [n(v, "summonerLevel"), n(v, "level")].into_iter().find(|x| *x != 0).unwrap_or(0),
            profile_icon: n(v, "profileIconId"),
            privacy: s(v, "privacy").to_string(),
        })
    }
}

/// Splits a Riot ID `name#tag` (spaces around are trimmed). `None` when
/// the `#tag` part is missing or either part is empty.
pub fn parse_riot_id(text: &str) -> Option<(String, String)> {
    let (name, tag) = text.trim().rsplit_once('#')?;
    let (name, tag) = (name.trim(), tag.trim());
    (!name.is_empty() && !tag.is_empty()).then(|| (name.to_string(), tag.to_string()))
}

/// Summoner of a PUUID: the client first, then SGP's summoner ledge (which
/// has no Riot ID).
pub fn summoner(puuid: &str) -> Result<Summoner> {
    let first = lcu().and_then(|api| api.get(&format!("/lol-summoner/v2/summoners/puuid/{}", enc(puuid))));
    match first {
        Ok(v) => Summoner::parse(&v).ok_or_else(|| Error::Net(tr("unreadable summoner").into())),
        Err(e) => {
            if let Some(sgp) = Sgp::current() {
                if let Ok(v) = sgp.summoners(&[puuid.to_string()]) {
                    if let Some(sm) = v.as_array().and_then(|a| a.first()).and_then(Summoner::parse) {
                        return Ok(sm);
                    }
                }
            }
            Err(e)
        }
    }
}

/// Finds a player by Riot ID (`name#tag`) on the connected account's server.
pub fn lookup(riot_id: &str) -> Result<Summoner> {
    let (name, tag) = parse_riot_id(riot_id).ok_or_else(|| Error::Net(tr("Enter a Riot ID as name#tag").into()))?;
    let api = lcu()?;
    // 1. Alias lookup (recent clients).
    if let Ok(v) = api.get(&format!("/lol-summoner/v1/alias/lookup?gameName={}&tagLine={}", enc(&name), enc(&tag))) {
        let puuid = s(&v, "puuid");
        if !puuid.is_empty() {
            return summoner(puuid);
        }
    }
    // 2. Batch alias endpoint.
    let body = serde_json::json!([{ "gameName": name, "tagLine": tag }]);
    if let Ok(v) = api.post("/lol-summoner/v1/summoners/aliases", Some(&body)) {
        if let Some(sm) = v.as_array().and_then(|a| a.first()).and_then(Summoner::parse) {
            return Ok(sm);
        }
    }
    // 3. Old by-name endpoint, which accepts `name#tag`.
    match api.get(&format!("/lol-summoner/v1/summoners?name={}", enc(&format!("{name}#{tag}")))) {
        Ok(v) => Summoner::parse(&v).ok_or_else(|| Error::Net(trf("Player {name}#{tag} not found", &[("name", &name), ("tag", &tag)]))),
        Err(e) if e.not_found() => Err(Error::Net(trf("Player {name}#{tag} not found", &[("name", &name), ("tag", &tag)]))),
        Err(e) => Err(e),
    }
}

/// Ranked standing in one queue.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RankedQueue {
    /// `RANKED_SOLO_5x5`, `RANKED_FLEX_SR`, `CHERRY`...
    pub queue: String,
    /// `IRON` .. `CHALLENGER`; empty, `NONE` or `NA` when unranked.
    pub tier: String,
    /// `I` .. `IV`; `NA` for apex tiers.
    pub division: String,
    pub lp: i64,
    pub wins: i64,
    pub losses: i64,
    /// Placement games left.
    pub provisional_left: i64,
}

impl RankedQueue {
    /// Has a tier.
    pub fn is_ranked(&self) -> bool {
        !matches!(self.tier.as_str(), "" | "NONE" | "NA")
    }

    /// Tier name for the UI (`Gold`), translated.
    pub fn tier_name(&self) -> String {
        let known = match self.tier.as_str() {
            "IRON" => tr("Iron"),
            "BRONZE" => tr("Bronze"),
            "SILVER" => tr("Silver"),
            "GOLD" => tr("Gold"),
            "PLATINUM" => tr("Platinum"),
            "EMERALD" => tr("Emerald"),
            "DIAMOND" => tr("Diamond"),
            "MASTER" => tr("Master"),
            "GRANDMASTER" => tr("Grandmaster"),
            "CHALLENGER" => tr("Challenger"),
            _ => "",
        };
        if !known.is_empty() {
            return known.to_string();
        }
        let mut c = self.tier.to_lowercase();
        if let Some(first) = c.get_mut(0..1) {
            first.make_ascii_uppercase();
        }
        c
    }

    /// `Gold II · 45 LP`, or `Unranked`.
    pub fn label(&self) -> String {
        if !self.is_ranked() {
            return tr("Unranked").into();
        }
        let div = if matches!(self.division.as_str(), "" | "NA") { String::new() } else { format!(" {}", self.division) };
        trf("{tier}{division} · {lp} LP", &[("tier", &self.tier_name()), ("division", &div), ("lp", &self.lp)])
    }

    /// Compact `G2 45` form (Akari's card rank line), or `Unranked`.
    pub fn short(&self) -> String {
        if !self.is_ranked() {
            return tr("Unranked").into();
        }
        let t = match self.tier.as_str() {
            "GRANDMASTER" => "GM".to_string(),
            "CHALLENGER" => "C".to_string(),
            "MASTER" => "M".to_string(),
            other => other.chars().next().map(|c| c.to_string()).unwrap_or_default(),
        };
        let d = match self.division.as_str() {
            "I" => "1",
            "II" => "2",
            "III" => "3",
            "IV" => "4",
            _ => "",
        };
        format!("{t}{d} {}", self.lp)
    }

    /// Win rate of the season (0 when no games).
    pub fn win_rate(&self) -> f64 {
        let g = self.wins + self.losses;
        if g == 0 {
            0.0
        } else {
            self.wins as f64 / g as f64
        }
    }
}

/// Ranked standings of a player.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Ranked {
    pub queues: Vec<RankedQueue>,
}

impl Ranked {
    /// Parses `/lol-ranked/v1/ranked-stats/{puuid}` (`queues` array, or `queueMap`).
    pub fn parse(v: &Value) -> Ranked {
        let one = |q: &Value, name: &str| RankedQueue {
            queue: if name.is_empty() { s(q, "queueType").to_string() } else { name.to_string() },
            tier: s(q, "tier").to_string(),
            division: s(q, "division").to_string(),
            lp: n(q, "leaguePoints"),
            wins: n(q, "wins"),
            losses: n(q, "losses"),
            provisional_left: n(q, "provisionalGamesRemaining"),
        };
        let mut queues: Vec<RankedQueue> = arr(v, "queues").iter().map(|q| one(q, "")).collect();
        if queues.is_empty() {
            if let Some(m) = v.get("queueMap").and_then(Value::as_object) {
                queues = m.iter().map(|(k, q)| one(q, k)).collect();
            }
        }
        Ranked { queues }
    }

    /// Standing in a queue type.
    pub fn get(&self, queue: &str) -> Option<&RankedQueue> {
        self.queues.iter().find(|q| q.queue == queue)
    }

    /// Ranked solo/duo.
    pub fn solo(&self) -> RankedQueue {
        self.get("RANKED_SOLO_5x5").cloned().unwrap_or_else(|| RankedQueue { queue: "RANKED_SOLO_5x5".into(), ..Default::default() })
    }

    /// Ranked flex.
    pub fn flex(&self) -> RankedQueue {
        self.get("RANKED_FLEX_SR").cloned().unwrap_or_else(|| RankedQueue { queue: "RANKED_FLEX_SR".into(), ..Default::default() })
    }
}

/// Ranked standings of a player (client API).
pub fn ranked(puuid: &str) -> Result<Ranked> {
    Ok(Ranked::parse(&lcu()?.get(&format!("/lol-ranked/v1/ranked-stats/{}", enc(puuid)))?))
}

/// Mastery of one champion.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Mastery {
    pub champion_id: i64,
    pub level: i64,
    pub points: i64,
    /// Last game on the champion, Unix milliseconds.
    pub last_play_ms: i64,
    /// Best grade of the season (`S+`...), may be empty.
    pub highest_grade: String,
    pub season_milestone: i64,
}

/// Parses the client's mastery list, sorted by points (highest first).
pub fn parse_mastery(v: &Value) -> Vec<Mastery> {
    let mut out: Vec<Mastery> = v
        .as_array()
        .into_iter()
        .flatten()
        .map(|m| Mastery {
            champion_id: n(m, "championId"),
            level: n(m, "championLevel"),
            points: n(m, "championPoints"),
            last_play_ms: n(m, "lastPlayTime"),
            highest_grade: s(m, "highestGrade").to_string(),
            season_milestone: n(m, "championSeasonMilestone"),
        })
        .collect();
    out.sort_by_key(|m| std::cmp::Reverse(m.points));
    out
}

/// Champion mastery of a player (client API), highest points first.
pub fn mastery(puuid: &str) -> Result<Vec<Mastery>> {
    Ok(parse_mastery(&lcu()?.get(&format!("/lol-champion-mastery/v1/{}/champion-mastery", enc(puuid)))?))
}

// ---------------------------------------------------------------- Items

/// Name and icon of an item.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Item {
    pub name: String,
    /// Client asset path of the icon.
    pub icon: String,
    /// Total price in gold.
    pub price: i64,
}

fn items_cell() -> &'static RwLock<Option<Arc<HashMap<i64, Item>>>> {
    static C: OnceLock<RwLock<Option<Arc<HashMap<i64, Item>>>>> = OnceLock::new();
    C.get_or_init(Default::default)
}

/// Item table, loaded from the client on first use (`None` until loaded).
pub fn items() -> Option<Arc<HashMap<i64, Item>>> {
    static LOADING: AtomicBool = AtomicBool::new(false);
    // Start of the last load: called per item and per frame, a failed load
    // (up to 8 s of timeout) must not be followed at once by another.
    static LAST_TRY: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    const RETRY: std::time::Duration = std::time::Duration::from_secs(30);
    if let Some(t) = items_cell().read().unwrap().clone() {
        return Some(t);
    }
    if let Some(api) = super::api() {
        let mut last = LAST_TRY.lock().unwrap_or_else(|e| e.into_inner());
        if last.is_none_or(|t| t.elapsed() >= RETRY) && !LOADING.swap(true, Ordering::SeqCst) {
            *last = Some(std::time::Instant::now());
            std::thread::spawn(move || {
                let table: HashMap<i64, Item> = Some(crate::lcu::assets::game_data(&api, "items.json"))
                    .and_then(|v| v.as_array().cloned())
                    .unwrap_or_default()
                    .iter()
                    .map(|it| (n(it, "id"), Item { name: s(it, "name").into(), icon: s(it, "iconPath").into(), price: n(it, "priceTotal") }))
                    .collect();
                // An empty table (client still loading) is retried on the next call.
                if !table.is_empty() {
                    *items_cell().write().unwrap() = Some(Arc::new(table));
                }
                LOADING.store(false, Ordering::SeqCst);
                super::repaint();
            });
        }
    }
    None
}

/// Icon path of an item (empty until the table is loaded or for slot 0).
pub fn item_icon(id: i64) -> String {
    if id <= 0 {
        return String::new();
    }
    items().and_then(|t| t.get(&id).map(|i| i.icon.clone())).unwrap_or_default()
}

/// Name of an item (`#id` while unknown).
pub fn item_name(id: i64) -> String {
    items().and_then(|t| t.get(&id).map(|i| i.name.clone())).unwrap_or_else(|| format!("#{id}"))
}

// ---------------------------------------------------------------- Async helper

/// Result of a background job, polled by the UI.
///
/// `Task::spawn` runs the closure on a new thread; when it finishes the
/// result is stored and the UI is asked to redraw ([`super::repaint`]).
/// Dropping the task discards the result (the thread still finishes).
pub struct Task<T> {
    slot: Arc<Mutex<Option<std::result::Result<T, String>>>>,
    taken: bool,
}

impl<T: Send + 'static> Task<T> {
    /// Starts `job` on a worker thread.
    pub fn spawn<E: std::fmt::Display>(job: impl FnOnce() -> std::result::Result<T, E> + Send + 'static) -> Task<T> {
        let slot = Arc::new(Mutex::new(None));
        let out = slot.clone();
        std::thread::spawn(move || {
            let r = job().map_err(|e| e.to_string());
            *out.lock().unwrap() = Some(r);
            super::repaint();
        });
        Task { slot, taken: false }
    }

    /// Takes the result once it is ready (`None` while running and after
    /// it was taken).
    pub fn poll(&mut self) -> Option<std::result::Result<T, String>> {
        if self.taken {
            return None;
        }
        let r = self.slot.lock().unwrap().take();
        if r.is_some() {
            self.taken = true;
        }
        r
    }

    /// Still running (the result was not produced yet).
    pub fn is_pending(&self) -> bool {
        !self.taken && self.slot.lock().unwrap().is_none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Minimal SGP participant.
    fn sgp_p(id: i64, team: i64, puuid: &str, k: i64, d: i64, a: i64, win: bool) -> Value {
        json!({
            "participantId": id, "teamId": team, "puuid": puuid, "riotIdGameName": format!("P{id}"), "riotIdTagline": "EUW",
            "championId": 100 + id, "teamPosition": if id % 5 == 2 { "JUNGLE" } else { "TOP" },
            "kills": k, "deaths": d, "assists": a, "win": win, "spell1Id": 4, "spell2Id": 14,
            "item0": 1001, "item6": 3340, "totalMinionsKilled": 150, "neutralMinionsKilled": 10,
            "totalDamageDealtToChampions": 10000 + id, "goldEarned": 9000, "visionScore": 20,
            "challenges": {"soloKills": 2}, "enemyMissingPings": 3, "basicPings": 1,
            "perks": {"statPerks": {"offense": 5008, "flex": 5008, "defense": 5001}, "styles": [
                {"description": "primaryStyle", "style": 8000, "selections": [{"perk": 8005}, {"perk": 9111}, {"perk": 9104}, {"perk": 8299}]},
                {"description": "subStyle", "style": 8400, "selections": [{"perk": 8444}, {"perk": 8451}]}]}
        })
    }

    pub(crate) fn sgp_game() -> Value {
        let mut ps = Vec::new();
        for i in 1..=10 {
            let team = if i <= 5 { 100 } else { 200 };
            ps.push(sgp_p(i, team, &format!("p{i}"), i, 2, 3, team == 100));
        }
        json!({"metadata": {"match_id": "EUW1_1"}, "json": {
            "gameId": 1, "gameCreation": 1_700_000_000_000i64, "gameDuration": 1800, "queueId": 420, "mapId": 11,
            "gameMode": "CLASSIC", "gameType": "MATCHED_GAME", "gameVersion": "14.1", "endOfGameResult": "GameComplete",
            "participants": ps,
            "teams": [{"teamId": 100, "win": true, "bans": [{"championId": 1, "pickTurn": 1}], "objectives": {"dragon": {"first": true, "kills": 3}}},
                      {"teamId": 200, "win": false, "bans": [], "objectives": {"dragon": {"first": false, "kills": 1}}}]
        }})
    }

    #[test]
    fn parses_sgp_summary() {
        let g = parse_sgp_game(&sgp_game()).unwrap();
        assert_eq!(g.id, 1);
        assert_eq!(g.participants.len(), 10);
        let p = g.participant("p1").unwrap();
        assert_eq!(p.team_key, "TEAM-100");
        assert_eq!(p.outcome, Outcome::Win);
        assert_eq!(p.cs, 160);
        assert_eq!(p.solo_kills, Some(2));
        assert_eq!(p.pings.unwrap().enemy_missing, 3);
        assert_eq!(p.pings.unwrap().total(), 4);
        assert_eq!(p.perks.keystone(), 8005);
        assert_eq!(p.perks.sub_style(), 8400);
        assert_eq!(p.perks.stat_perks, Some([5008, 5008, 5001]));
        assert_eq!(p.position.as_deref(), Some("TOP"));
        // Team 100 kills: 1+2+3+4+5 = 15; p1 has 1 kill + 3 assists.
        assert!((p.kill_participation - 4.0 / 15.0).abs() < 1e-9);
        assert!((p.kda - 2.0).abs() < 1e-9);
        assert_eq!(g.team(100).unwrap().dragon, Objective { first: Some(true), kills: 3 });
        assert_eq!(g.team_keys(), vec!["TEAM-100", "TEAM-200"]);
        assert!(parse_sgp_game(&json!({"metadata": {}})).is_none());
    }

    #[test]
    fn parses_lcu_game() {
        let v = json!({
            "gameId": 7, "gameCreation": 1000, "gameDuration": 1500, "queueId": 450, "mapId": 12, "gameMode": "ARAM",
            "gameType": "MATCHED_GAME", "endOfGameResult": "GameComplete",
            "participantIdentities": [{"participantId": 1, "player": {"puuid": "a", "gameName": "A", "tagLine": "1", "profileIcon": 5}},
                                      {"participantId": 2, "player": {"puuid": "b", "gameName": "", "summonerName": "Bee"}}],
            "participants": [
                {"participantId": 1, "teamId": 100, "championId": 1, "spell1Id": 4, "spell2Id": 32,
                 "stats": {"kills": 5, "deaths": 0, "assists": 5, "win": true, "perk0": 8010, "perkPrimaryStyle": 8000, "perkSubStyle": 8100,
                           "magicalDamageTaken": 77, "totalMinionsKilled": 30, "neutralMinionsKilled": 2}},
                {"participantId": 2, "teamId": 200, "championId": 2, "stats": {"kills": 1, "deaths": 5, "gameEndedInEarlySurrender": true}},
                {"participantId": 3, "teamId": 200, "championId": 3, "stats": {}}],
            "teams": [{"teamId": 100, "win": "Win", "firstDargon": true, "dragonKills": 0}, {"teamId": 200, "win": "Fail"}]
        });
        let g = parse_lcu_game(&v).unwrap();
        assert_eq!(g.participants.len(), 2, "participants without identity are dropped");
        let a = g.participant("a").unwrap();
        assert_eq!(a.kda, 10.0);
        assert_eq!(a.magic_damage_taken, 77);
        assert_eq!(a.cs, 32);
        assert_eq!(a.perks.keystone(), 8010);
        assert_eq!(a.position, None);
        assert_eq!(a.pings, None);
        let b = g.participant("b").unwrap();
        assert_eq!(b.game_name, "Bee");
        assert_eq!(b.outcome, Outcome::Remake);
        assert!(g.team(100).unwrap().win);
        assert_eq!(g.team(100).unwrap().dragon.first, Some(true));
        assert!(!g.team(200).unwrap().win);
    }

    #[test]
    fn outcomes() {
        assert_eq!(Outcome::compute("Abort_TooFewPlayers", true, false, true), Outcome::Abort);
        assert_eq!(Outcome::compute("GameComplete", true, false, false), Outcome::Remake);
        assert_eq!(Outcome::compute("", false, true, true), Outcome::Loss);
        assert_eq!(Outcome::compute("", false, false, true), Outcome::Win);
        assert_eq!(Outcome::compute("", false, false, false), Outcome::Loss);
    }

    #[test]
    fn cherry_team_keys() {
        let v = json!({"json": {"gameId": 2, "gameMode": "CHERRY", "participants": [
            {"participantId": 1, "teamId": 100, "playerSubteamId": 3, "puuid": "x", "kills": 2},
            {"participantId": 2, "teamId": 100, "playerSubteamId": 3, "puuid": "y", "kills": 1},
            {"participantId": 3, "teamId": 200, "playerSubteamId": 1, "puuid": "z"}]}});
        let g = parse_sgp_game(&v).unwrap();
        assert!(g.is_cherry());
        assert_eq!(g.participant("x").unwrap().team_key, "CHERRY-3");
        assert_eq!(g.team_keys(), vec!["CHERRY-1", "CHERRY-3"]);
        assert!((g.participant("y").unwrap().kill_participation - 1.0 / 3.0).abs() < 1e-9);
    }

    #[test]
    fn parses_timelines() {
        let v = json!({"json": {"gameId": 9, "frames": [
            {"timestamp": 0, "participantFrames": {"1": {"level": 1, "position": {"x": 100, "y": 200}}}, "events": []},
            {"timestamp": 60000, "participantFrames": {"1": {"level": 3, "minionsKilled": 5, "jungleMinionsKilled": 8,
                "damageStats": {"totalDamageDoneToChampions": 120}}},
             "events": [{"type": "CHAMPION_KILL", "timestamp": 61000, "killerId": 1, "victimId": 6, "assistingParticipantIds": [2],
                         "position": {"x": 3000, "y": 12000}},
                        {"type": "ELITE_MONSTER_KILL", "timestamp": 62000, "killerId": 2, "killerTeamId": 100, "monsterType": "DRAGON"}]}]}});
        let t = parse_sgp_timeline(&v).unwrap();
        assert_eq!(t.frames.len(), 2);
        assert_eq!(t.frames[0].participants[&1].position, Some(Point { x: 100.0, y: 200.0 }));
        assert_eq!(t.frames[1].participants[&1].damage_to_champions, Some(120.0));
        let e = &t.frames[1].events[0];
        assert_eq!((e.kind.as_str(), e.killer_id, e.victim_id, e.assisting_ids.clone()), ("CHAMPION_KILL", 1, 6, vec![2]));
        assert_eq!(t.frames[1].events[1].killer_team_id, Some(100));
        let l = parse_lcu_timeline(&json!({"frames": [{"timestamp": 0, "participantFrames": {"3": {"level": 2}}, "events": []}]}), 5).unwrap();
        assert_eq!(l.game_id, 5);
        assert_eq!(l.frames[0].participants[&3].damage_to_champions, None);
    }

    #[test]
    fn lru_evicts_least_recent() {
        let mut c = Lru::new(2);
        c.put("a".into(), 1);
        c.put("b".into(), 2);
        assert_eq!(c.get("a"), Some(1));
        c.put("c".into(), 3);
        assert_eq!(c.get("b"), None);
        assert_eq!(c.get("a"), Some(1));
        assert_eq!(c.get("c"), Some(3));
        c.put("a".into(), 10);
        assert_eq!(c.len(), 2);
        assert_eq!(c.get("a"), Some(10));
    }

    #[test]
    fn riot_ids() {
        assert_eq!(parse_riot_id(" Hide on bush #KR1 "), Some(("Hide on bush".into(), "KR1".into())));
        assert_eq!(parse_riot_id("a#b#c"), Some(("a#b".into(), "c".into())));
        assert_eq!(parse_riot_id("nobody"), None);
        assert_eq!(parse_riot_id("#tag"), None);
    }

    #[test]
    fn ranked_labels() {
        let r = Ranked::parse(&json!({"queues": [
            {"queueType": "RANKED_SOLO_5x5", "tier": "GOLD", "division": "II", "leaguePoints": 45, "wins": 6, "losses": 4},
            {"queueType": "RANKED_FLEX_SR", "tier": "NONE", "division": "NA"}]}));
        assert_eq!(r.solo().label(), "Gold II · 45 LP");
        assert_eq!(r.solo().short(), "G2 45");
        assert!((r.solo().win_rate() - 0.6).abs() < 1e-9);
        assert_eq!(r.flex().label(), "Unranked");
        let m = Ranked::parse(&json!({"queueMap": {"RANKED_SOLO_5x5": {"tier": "MASTER", "division": "NA", "leaguePoints": 120}}}));
        assert_eq!(m.solo().label(), "Master · 120 LP");
        assert_eq!(m.solo().short(), "M 120");
    }

    #[test]
    fn queue_filters() {
        assert_eq!(QueueFilter::All.tag(), None);
        assert_eq!(QueueFilter::Aram.tag().as_deref(), Some("q_450"));
        assert!(QueueFilter::Ranked.matches(440));
        assert!(!QueueFilter::Ranked.matches(450));
        assert!(QueueFilter::Queue(900).matches(900));
    }

    #[test]
    fn masteries_sorted() {
        let m = parse_mastery(&json!([{"championId": 1, "championPoints": 10}, {"championId": 2, "championPoints": 99, "championLevel": 7}]));
        assert_eq!(m[0].champion_id, 2);
        assert_eq!(m[0].level, 7);
    }

    #[test]
    fn task_delivers_once() {
        let mut t = Task::spawn(|| Ok::<_, String>(42));
        let start = std::time::Instant::now();
        while t.is_pending() && start.elapsed().as_secs() < 5 {
            std::thread::yield_now();
        }
        assert_eq!(t.poll(), Some(Ok(42)));
        assert_eq!(t.poll(), None);
        assert!(!t.is_pending());
    }
}
