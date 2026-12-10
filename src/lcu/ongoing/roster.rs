//! Query stage and rosters of the ongoing game, computed from the client
//! state mirror ([`State`]).
//!
//! The stage says what the page looks at (lobby, champion select, game in
//! progress, or nothing), the roster says who is in it: teams, champions,
//! lane assignments, summoner spells and Riot's party groups.
//!
//! Hidden names stay hidden: in champion select, members whose
//! `nameVisibilityType` is `HIDDEN` (ranked enemies and, in some queues,
//! allies) or who have no visible PUUID are skipped. Nothing here tries to
//! recover a hidden identity, and there is no hand-off of champion-select
//! data into the game: the in-game roster comes only from the gameflow
//! session the client itself publishes.
//!
//! Ported from League Akari (MIT): `main/shards/ongoing-game/computed-state.ts`
//! (without the deobfuscation, the hand-off snapshot and the GSM lookup),
//! `shared/utils/ranked.ts` (`parseSelectedRole`).

use crate::i18n::{tr, trk};
use crate::lcu::history::EMPTY_PUUID;
use crate::lcu::state::{b, i, s, State};
use serde_json::Value;
use std::collections::HashMap;

/// Gameflow phases that count as "in game" (the loading screen included).
pub const IN_GAME_PHASES: [&str; 6] = ["GameStart", "InProgress", "WaitingForStats", "PreEndOfGame", "EndOfGame", "Reconnect"];

/// Team key of the Arena roster (every player in one block).
pub const TEAM_ALL: &str = "TEAM-ALL";
/// Team key of the lobby roster.
pub const TEAM_LOBBY: &str = "LOBBY";

/// What the ongoing game page is looking at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Phase {
    /// Nothing to show (feature off, or no lobby / champion select / game).
    #[default]
    Unavailable,
    /// In a lobby (only with "Query in lobby phase").
    Lobby,
    /// In champion select.
    ChampSelect,
    /// Loading screen, game in progress, or its end screens.
    InGame,
}

/// Human-readable gameflow phase (the client's raw `/lol-gameflow` phase),
/// in English: pass it to `tr` to draw it. The single table of phase
/// wordings; screens with less room fold some phases together but take the
/// shared wording from here wherever it matches.
pub fn phase_label(phase: &str) -> &'static str {
    match phase {
        "Lobby" => trk("In a lobby"),
        "Matchmaking" => trk("Looking for a match"),
        "CheckedIntoTournament" => trk("Checked into a tournament"),
        "ReadyCheck" => trk("Match found"),
        "ChampSelect" => trk("Champion select"),
        "GameStart" => trk("Game starting"),
        "FailedToLaunch" => trk("Game failed to launch"),
        "InProgress" => trk("In game"),
        "Reconnect" => trk("Reconnect needed"),
        "WaitingForStats" => trk("Waiting for stats"),
        "PreEndOfGame" | "EndOfGame" => trk("Post-game"),
        "TerminatedInError" => trk("Game ended with an error"),
        _ => trk("Idle"),
    }
}

impl Phase {
    /// Label for the UI.
    pub fn label(self) -> &'static str {
        match self {
            // The page's own states, with no gameflow phase of the same name.
            Phase::Unavailable => tr("No game"),
            Phase::Lobby => tr("Lobby"),
            Phase::ChampSelect => tr(phase_label("ChampSelect")),
            Phase::InGame => tr(phase_label("InProgress")),
        }
    }

    /// Champion select or in game (the phases with real opponents).
    pub fn is_game(self) -> bool {
        matches!(self, Phase::ChampSelect | Phase::InGame)
    }
}

/// Query stage (Akari's `QueryStage`): the phase and the game it is about.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Stage {
    /// What is shown.
    pub phase: Phase,
    /// Queue id (0 or -1 when unknown, e.g. custom games).
    pub queue_id: i64,
    /// Queue type (`RANKED_SOLO_5x5`, `CHERRY`...); in lobby, the game mode.
    pub queue_type: String,
    /// Game mode (`CLASSIC`, `ARAM`, `CHERRY`...).
    pub game_mode: String,
    /// Game id (0 in lobby).
    pub game_id: i64,
    /// Map id (11 = Summoner's Rift), 0 when unknown.
    pub map_id: i64,
    /// Raw gameflow phase (`ChampSelect`, `InProgress`...).
    pub gameflow_phase: String,
    /// Spectating a champion select (`isSpectating`): the roster is delayed.
    pub spectating: bool,
}

impl Stage {
    /// Arena (every player in one block, teams of two).
    pub fn is_cherry(&self) -> bool {
        self.queue_type == "CHERRY" || self.game_mode == "CHERRY"
    }
}

/// Gameflow phase, from the session when it has one (Akari reads
/// `gameflow.session.phase`), else from the phase resource.
fn gameflow_phase(st: &State) -> String {
    let p = st.gameflow().map(|g| s(g, "phase")).unwrap_or("");
    if p.is_empty() { st.phase().to_string() } else { p.to_string() }
}

/// Query stage (§2): the first matching rule wins: disabled → unavailable;
/// champion select with a session → champ select; an in-game phase → in
/// game; a lobby with `query_in_lobby` → lobby; otherwise unavailable.
pub fn stage(st: &State, enabled: bool, query_in_lobby: bool) -> Stage {
    if !enabled {
        return Stage::default();
    }
    let phase = gameflow_phase(st);
    let from_gameflow = |p: Phase| {
        let gd = st.gameflow().and_then(|g| g.get("gameData"));
        let q = gd.and_then(|g| g.get("queue"));
        Stage {
            phase: p,
            queue_id: q.map(|q| i(q, "id")).unwrap_or(0),
            queue_type: q.map(|q| s(q, "type").to_string()).unwrap_or_default(),
            game_mode: q.map(|q| s(q, "gameMode").to_string()).unwrap_or_default(),
            game_id: gd.map(|g| i(g, "gameId")).unwrap_or(0),
            map_id: st
                .gameflow()
                .and_then(|g| g.pointer("/map/id"))
                .and_then(Value::as_i64)
                .or_else(|| q.map(|q| i(q, "mapId")))
                .unwrap_or(0),
            gameflow_phase: phase.clone(),
            spectating: st.champ_select().map(|c| b(c, "isSpectating")).unwrap_or(false),
        }
    };
    if phase == "ChampSelect" && st.champ_select().is_some() {
        return from_gameflow(Phase::ChampSelect);
    }
    if IN_GAME_PHASES.contains(&phase.as_str()) {
        let mut s = from_gameflow(Phase::InGame);
        s.spectating = false;
        return s;
    }
    if query_in_lobby {
        if let Some(l) = st.lobby() {
            let gc = l.get("gameConfig");
            return Stage {
                phase: Phase::Lobby,
                queue_id: gc.map(|g| i(g, "queueId")).unwrap_or(0),
                queue_type: gc.map(|g| s(g, "gameMode").to_string()).unwrap_or_default(),
                game_mode: gc.map(|g| s(g, "gameMode").to_string()).unwrap_or_default(),
                game_id: 0,
                map_id: gc.map(|g| i(g, "mapId")).unwrap_or(0),
                gameflow_phase: phase,
                spectating: false,
            };
        }
    }
    Stage::default()
}

/// Parsed `selectedRole` of the gameflow session:
/// `CURRENT.REASON.PRIMARY.SECONDARY[.FILL]`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Role {
    /// Position played (`TOP`...).
    pub current: String,
    /// Why: `PRIMARY`, `SECONDARY`, `FILL_PRIMARY`, `FILL_SECONDARY`, `AUTOFILL`...
    pub reason: String,
    /// The player's first choice.
    pub primary: String,
    /// The player's second choice.
    pub secondary: String,
    /// Fill position (`NONE` when absent).
    pub fill: String,
}

/// Parses a `selectedRole` string; `None` when empty or not 4–5 segments
/// (Akari then shows every field as `NONE`).
pub fn parse_selected_role(role: &str) -> Option<Role> {
    let parts: Vec<&str> = role.split('.').collect();
    if role.is_empty() || !(parts.len() == 4 || parts.len() == 5) {
        return None;
    }
    Some(Role {
        current: parts[0].to_string(),
        reason: parts[1].to_string(),
        primary: parts[2].to_string(),
        secondary: parts[3].to_string(),
        fill: parts.get(4).map(|s| s.to_string()).unwrap_or_else(|| "NONE".into()),
    })
}

/// Lane assignment of a player.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Assignment {
    /// Assigned position in upper case (`TOP`, `JUNGLE`, `MIDDLE`, `BOTTOM`,
    /// `UTILITY`), empty or `NONE` when there is none.
    pub position: String,
    /// In game only: the parsed `selectedRole`.
    pub role: Option<Role>,
    /// Autofilled (champ select flag, or role reason `AUTOFILL`).
    pub autofilled: bool,
}

/// Who is in the ongoing game.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Roster {
    /// Teams in display order: `(key, puuids)`. Keys are `TEAM-100`,
    /// `TEAM-200`, `TEAM-ALL` (Arena) or `LOBBY`.
    pub teams: Vec<(String, Vec<String>)>,
    /// Champion of each player (picked, else the pick intent).
    pub champions: HashMap<String, i64>,
    /// Lane assignment of each player.
    pub assignments: HashMap<String, Assignment>,
    /// Summoner spells of each player, when the client shows them.
    pub spells: HashMap<String, [i64; 2]>,
    /// Riot's party groups (`teamParticipantId`, in game only).
    pub party_groups: Vec<Vec<String>>,
}

impl Roster {
    /// Every player, team after team.
    pub fn puuids(&self) -> Vec<String> {
        self.teams.iter().flat_map(|(_, m)| m.iter().cloned()).collect()
    }

}

/// A usable, visible PUUID (not empty, not the empty-slot PUUID).
pub fn valid_puuid(p: &str) -> bool {
    !p.is_empty() && p != EMPTY_PUUID
}

/// Adds `puuid` to team `key`, creating the team in first-seen order.
fn push_team(teams: &mut Vec<(String, Vec<String>)>, key: &str, puuid: &str) {
    match teams.iter_mut().find(|(k, _)| k == key) {
        Some((_, m)) => {
            if !m.iter().any(|p| p == puuid) {
                m.push(puuid.to_string());
            }
        }
        None => teams.push((key.to_string(), vec![puuid.to_string()])),
    }
}

/// Roster of the stage (§3). Empty when unavailable.
pub fn roster(st: &State, stage: &Stage) -> Roster {
    match stage.phase {
        Phase::Unavailable => Roster::default(),
        Phase::Lobby => st.lobby().map(lobby_roster).unwrap_or_default(),
        Phase::ChampSelect => st.champ_select().map(|cs| champ_select_roster(cs, stage)).unwrap_or_default(),
        Phase::InGame => st.gameflow().map(|g| in_game_roster(g, stage)).unwrap_or_default(),
    }
}

/// Lobby (§3.1): one `LOBBY` team of the members with a PUUID.
pub fn lobby_roster(lobby: &Value) -> Roster {
    let members: Vec<String> = lobby
        .get("members")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|m| s(m, "puuid"))
        .filter(|p| valid_puuid(p))
        .map(str::to_string)
        .collect();
    Roster { teams: vec![(TEAM_LOBBY.to_string(), members)], ..Default::default() }
}

/// Champion select (§3.2), visible members only: a member whose
/// `nameVisibilityType` is `HIDDEN`, or who has no PUUID, is skipped.
pub fn champ_select_roster(cs: &Value, stage: &Stage) -> Roster {
    let mut r = Roster::default();
    for side in ["myTeam", "theirTeam"] {
        for m in cs.get(side).and_then(Value::as_array).into_iter().flatten() {
            let puuid = s(m, "puuid");
            // Never reveal: hidden members are left out entirely, even when
            // the client happens to fill some PUUID-like field for them.
            if s(m, "nameVisibilityType") == "HIDDEN" || !valid_puuid(puuid) {
                continue;
            }
            let team = if stage.is_cherry() {
                TEAM_ALL
            } else if matches!(i(m, "team"), 1 | 100) {
                "TEAM-100"
            } else {
                "TEAM-200"
            };
            push_team(&mut r.teams, team, puuid);
            let champ = match i(m, "championId") {
                0 => i(m, "championPickIntent"),
                c => c,
            };
            r.champions.insert(puuid.to_string(), champ);
            r.assignments.insert(
                puuid.to_string(),
                Assignment { position: s(m, "assignedPosition").to_uppercase(), role: None, autofilled: b(m, "isAutofilled") },
            );
            let spells = [i(m, "spell1Id"), i(m, "spell2Id")];
            if spells != [0, 0] {
                r.spells.insert(puuid.to_string(), spells);
            }
        }
    }
    r
}

/// In game (§3.4), from the gameflow session: `teamOne` → `TEAM-100`,
/// `teamTwo` → `TEAM-200` (Arena: one `TEAM-ALL` of the players that have a
/// champion selection). The loading phase `GameStart` gives no teams yet.
pub fn in_game_roster(gf: &Value, stage: &Stage) -> Roster {
    let mut r = Roster::default();
    let Some(gd) = gf.get("gameData") else { return r };
    let list = |k: &str| gd.get(k).and_then(Value::as_array).cloned().unwrap_or_default();
    let (one, two, selections) = (list("teamOne"), list("teamTwo"), list("playerChampionSelections"));

    // Champions and spells: selections first, then the team entries' champion.
    for sel in &selections {
        let p = s(sel, "puuid");
        if valid_puuid(p) {
            r.champions.insert(p.to_string(), i(sel, "championId"));
            let spells = [i(sel, "spell1Id"), i(sel, "spell2Id")];
            if spells != [0, 0] {
                r.spells.insert(p.to_string(), spells);
            }
        }
    }
    for m in one.iter().chain(two.iter()) {
        let p = s(m, "puuid");
        if !valid_puuid(p) {
            continue;
        }
        if i(m, "championId") != 0 {
            r.champions.insert(p.to_string(), i(m, "championId"));
        }
        let role = parse_selected_role(s(m, "selectedRole"));
        let autofilled = role.as_ref().is_some_and(|r| r.reason == "AUTOFILL");
        r.assignments.insert(p.to_string(), Assignment { position: s(m, "selectedPosition").to_uppercase(), role, autofilled });
    }

    // Riot's party groups, in first-seen order.
    let mut groups: Vec<(String, Vec<String>)> = Vec::new();
    for m in one.iter().chain(two.iter()) {
        let p = s(m, "puuid");
        let id = match m.get("teamParticipantId") {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Number(n)) => n.to_string(),
            _ => String::new(),
        };
        if !valid_puuid(p) || id.is_empty() || id == "0" {
            continue;
        }
        match groups.iter_mut().find(|(k, _)| *k == id) {
            Some((_, g)) => g.push(p.to_string()),
            None => groups.push((id, vec![p.to_string()])),
        }
    }
    r.party_groups = groups.into_iter().map(|(_, g)| g).collect();

    let phase = s(gf, "phase");
    if phase == "GameStart" {
        return r;
    }
    let ids = |v: &[Value]| -> Vec<String> { v.iter().map(|m| s(m, "puuid")).filter(|p| valid_puuid(p)).map(str::to_string).collect() };
    if stage.is_cherry() {
        let real: Vec<&str> = selections.iter().map(|x| s(x, "puuid")).collect();
        let mut all = ids(&one);
        all.extend(ids(&two));
        all.retain(|p| real.contains(&p.as_str()));
        all.dedup();
        r.teams = vec![(TEAM_ALL.to_string(), all)];
    } else {
        r.teams = vec![("TEAM-100".to_string(), ids(&one)), ("TEAM-200".to_string(), ids(&two))];
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn team_of<'a>(r: &'a Roster, puuid: &str) -> Option<&'a str> {
        r.teams.iter().find(|(_, m)| m.iter().any(|p| p == puuid)).map(|(k, _)| k.as_str())
    }

    fn state(pairs: &[(&str, Value)]) -> State {
        let mut st = State::default();
        for (k, v) in pairs {
            st.set(k, Some(v.clone()));
        }
        st
    }

    #[test]
    fn stage_rules_in_order() {
        // Disabled wins over everything.
        let st = state(&[("/lol-gameflow/v1/gameflow-phase", json!("InProgress"))]);
        assert_eq!(stage(&st, false, true).phase, Phase::Unavailable);
        assert_eq!(stage(&st, true, true).phase, Phase::InGame);

        // Champ select needs a session.
        let gf = json!({"phase": "ChampSelect", "map": {"id": 11}, "gameData": {"gameId": 77, "queue": {"id": 420, "type": "RANKED_SOLO_5x5", "gameMode": "CLASSIC"}}});
        let st = state(&[("/lol-gameflow/v1/session", gf.clone())]);
        assert_eq!(stage(&st, true, false).phase, Phase::Unavailable);
        let st = state(&[("/lol-gameflow/v1/session", gf), ("/lol-champ-select/v1/session", json!({"myTeam": [], "isSpectating": true}))]);
        let s = stage(&st, true, false);
        assert_eq!(s.phase, Phase::ChampSelect);
        assert_eq!((s.queue_id, s.game_id, s.map_id), (420, 77, 11));
        assert_eq!(s.queue_type, "RANKED_SOLO_5x5");
        assert!(s.spectating);

        // Lobby only with the setting.
        let lobby = json!({"gameConfig": {"queueId": 440, "gameMode": "CLASSIC", "mapId": 11}, "members": []});
        let st = state(&[("/lol-gameflow/v1/gameflow-phase", json!("Lobby")), ("/lol-lobby/v2/lobby", lobby)]);
        assert_eq!(stage(&st, true, false).phase, Phase::Unavailable);
        let s = stage(&st, true, true);
        assert_eq!((s.phase, s.queue_id), (Phase::Lobby, 440));

        // Every in-game phase counts.
        for p in IN_GAME_PHASES {
            let st = state(&[("/lol-gameflow/v1/gameflow-phase", json!(p))]);
            assert_eq!(stage(&st, true, false).phase, Phase::InGame, "{p}");
        }
        let st = state(&[("/lol-gameflow/v1/gameflow-phase", json!("Matchmaking"))]);
        assert_eq!(stage(&st, true, false).phase, Phase::Unavailable);
    }

    #[test]
    fn selected_role_parsing() {
        let r = parse_selected_role("JUNGLE.AUTOFILL.MIDDLE.TOP").unwrap();
        assert_eq!((r.current.as_str(), r.reason.as_str(), r.primary.as_str(), r.secondary.as_str(), r.fill.as_str()), ("JUNGLE", "AUTOFILL", "MIDDLE", "TOP", "NONE"));
        let r = parse_selected_role("TOP.FILL_SECONDARY.MIDDLE.BOTTOM.TOP").unwrap();
        assert_eq!(r.fill, "TOP");
        assert_eq!(r.reason, "FILL_SECONDARY");
        assert!(parse_selected_role("").is_none());
        assert!(parse_selected_role("TOP.PRIMARY").is_none());
        assert!(parse_selected_role("a.b.c.d.e.f").is_none());
    }

    #[test]
    fn lobby_skips_empty_puuids() {
        let r = lobby_roster(&json!({"members": [{"puuid": "a"}, {"puuid": ""}, {"puuid": EMPTY_PUUID}, {"puuid": "b"}]}));
        assert_eq!(r.teams, vec![("LOBBY".to_string(), vec!["a".to_string(), "b".to_string()])]);
    }

    #[test]
    fn champ_select_skips_hidden_members() {
        let cs = json!({
            "myTeam": [
                {"puuid": "me", "team": 1, "championId": 0, "championPickIntent": 64, "assignedPosition": "jungle", "isAutofilled": true, "spell1Id": 4, "spell2Id": 11, "nameVisibilityType": "VISIBLE"},
                {"puuid": "ally", "team": 1, "championId": 103, "assignedPosition": "middle", "nameVisibilityType": "HIDDEN", "obfuscatedPuuid": "xyz"},
                {"puuid": "", "team": 1, "championId": 12, "nameVisibilityType": "UNHIDDEN"},
            ],
            "theirTeam": [
                {"puuid": "enemy", "team": 2, "championId": 1, "assignedPosition": "", "nameVisibilityType": "VISIBLE"},
                {"puuid": "hidden", "team": 2, "championId": 2, "nameVisibilityType": "HIDDEN"},
                {"puuid": EMPTY_PUUID, "team": 2, "championId": 3},
            ]
        });
        let r = champ_select_roster(&cs, &Stage { phase: Phase::ChampSelect, ..Default::default() });
        assert_eq!(r.puuids(), vec!["me".to_string(), "enemy".to_string()]);
        assert_eq!(team_of(&r, "me"), Some("TEAM-100"));
        assert_eq!(team_of(&r, "enemy"), Some("TEAM-200"));
        assert_eq!(r.champions["me"], 64);
        assert_eq!(r.assignments["me"].position, "JUNGLE");
        assert!(r.assignments["me"].autofilled);
        assert_eq!(r.spells["me"], [4, 11]);
        assert!(!r.champions.contains_key("ally") && !r.champions.contains_key("hidden"));

        // Arena: one block.
        let r = champ_select_roster(&cs, &Stage { phase: Phase::ChampSelect, queue_type: "CHERRY".into(), ..Default::default() });
        assert_eq!(r.teams.len(), 1);
        assert_eq!(r.teams[0].0, TEAM_ALL);
    }

    #[test]
    fn in_game_teams_roles_and_parties() {
        let gf = json!({
            "phase": "InProgress",
            "gameData": {
                "teamOne": [
                    {"puuid": "a", "championId": 1, "selectedPosition": "TOP", "selectedRole": "TOP.PRIMARY.TOP.MIDDLE", "teamParticipantId": 7},
                    {"puuid": "b", "championId": 0, "selectedPosition": "JUNGLE", "selectedRole": "JUNGLE.AUTOFILL.MIDDLE.TOP", "teamParticipantId": 7},
                    {"puuid": EMPTY_PUUID, "championId": 5},
                ],
                "teamTwo": [
                    {"puuid": "c", "championId": 3, "selectedPosition": "", "selectedRole": "", "teamParticipantId": 9},
                ],
                "playerChampionSelections": [
                    {"puuid": "b", "championId": 64, "spell1Id": 11, "spell2Id": 4},
                    {"puuid": "a", "championId": 99, "spell1Id": 4, "spell2Id": 12},
                ]
            }
        });
        let stage = Stage { phase: Phase::InGame, ..Default::default() };
        let r = in_game_roster(&gf, &stage);
        assert_eq!(r.teams[0], ("TEAM-100".to_string(), vec!["a".to_string(), "b".to_string()]));
        assert_eq!(r.teams[1], ("TEAM-200".to_string(), vec!["c".to_string()]));
        // Team entry overrides the selection when non-zero.
        assert_eq!(r.champions["a"], 1);
        assert_eq!(r.champions["b"], 64);
        assert!(r.assignments["b"].autofilled);
        assert!(!r.assignments["a"].autofilled);
        assert_eq!(r.spells["b"], [11, 4]);
        assert_eq!(r.party_groups, vec![vec!["a".to_string(), "b".to_string()], vec!["c".to_string()]]);

        // Loading screen: no teams yet.
        let mut gs = gf.clone();
        gs["phase"] = json!("GameStart");
        assert!(in_game_roster(&gs, &stage).teams.is_empty());

        // Arena: only players with a selection.
        let cherry = Stage { phase: Phase::InGame, queue_type: "CHERRY".into(), ..Default::default() };
        let r = in_game_roster(&gf, &cherry);
        assert_eq!(r.teams, vec![(TEAM_ALL.to_string(), vec!["a".to_string(), "b".to_string()])]);
    }
}
