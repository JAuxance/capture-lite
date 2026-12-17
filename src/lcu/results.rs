//! Reliable game result (`Victory` / `Defeat`) recording from the League client.
//!
//! `crate::lol` listens to the Live Client Data API during games, which often
//! closes before the 1 s poll sees `GameEnd` (Alt+F4, quick exit). This feature
//! backs it up with the League client:
//! - On `PreEndOfGame` / `EndOfGame`, reads `/lol-end-of-game/v1/eog-stats-block`.
//! - Shortly after a game ends, and once on connect, reads the player's recent
//!   match history from `/lol-match-history/v1/products/lol/{puuid}/matches`
//!   (one request, no per-game fan-out) to fill in any missing `meta_result`
//!   events, including for recent videos already in the library.

use super::api::{self, Lcu};
use super::history::{self, Outcome};
use super::ws::Event;
use super::{Cx, Feature};
use crate::db::{Db, GameEvent, LpEntry};
use crate::titles;
use serde_json::Value;
use std::time::{Duration, Instant};

/// Two `meta_result` events closer than this belong to the same game (3 min).
const DEDUP_WINDOW_MS: f64 = 180_000.0;

/// Background feature: records win/loss from the client's end-of-game data and
/// recent match history.
#[derive(Default)]
pub struct Results {
    last_phase: String,
    /// Deferred match-history sync after a game ends (lets Riot's history settle).
    pending_sync: Option<Instant>,
}

impl Feature for Results {
    fn on_connect(&mut self, cx: &Cx) {
        self.last_phase = cx.st.phase().to_string();
        self.pending_sync = None;
        let puuid = cx.st.my_puuid().to_string();
        if !puuid.is_empty() {
            let api = cx.api.clone();
            std::thread::spawn(move || sync_history(&api, &puuid, 20));
        }
    }

    fn on_event(&mut self, cx: &Cx, _ev: &Event) {
        let phase = cx.st.phase();
        if phase == self.last_phase {
            return;
        }
        let prev = std::mem::replace(&mut self.last_phase, phase.to_string());
        match phase {
            "PreEndOfGame" | "EndOfGame" => {
                let api = cx.api.clone();
                std::thread::spawn(move || sync_eog(&api));
                self.pending_sync = Some(cx.now + Duration::from_secs(5));
            }
            _ if matches!(prev.as_str(), "GameStart" | "InProgress" | "Reconnect") => {
                // Player may have closed the game directly (Alt+F4) and skipped
                // straight to WaitingForStats / Lobby / None.
                self.pending_sync = Some(cx.now + Duration::from_secs(6));
            }
            _ => {}
        }
    }

    fn tick(&mut self, cx: &Cx) {
        if self.pending_sync.is_some_and(|at| cx.now >= at) {
            self.pending_sync = None;
            let puuid = cx.st.my_puuid().to_string();
            if !puuid.is_empty() {
                let api = cx.api.clone();
                std::thread::spawn(move || sync_history(&api, &puuid, 5));
            }
        }
    }

    fn on_disconnect(&mut self) {
        self.last_phase.clear();
        self.pending_sync = None;
    }
}

/// Parses the game outcome (`Victory`, `Defeat`, `Remake`, `AFK`, `Ban`)
/// from `/lol-end-of-game/v1/eog-stats-block`.
fn parse_eog_result(v: &Value) -> Option<&'static str> {
    let eog_res = v.get("endOfGameResult").and_then(Value::as_str).unwrap_or("");
    if eog_res.contains("AntiCheat")
        || eog_res.contains("Vanguard")
        || v.get("vanguardTerminated").and_then(Value::as_bool) == Some(true)
    {
        return Some("Ban");
    }
    let local_leaver = v.pointer("/localPlayer/leaver").and_then(Value::as_bool) == Some(true)
        || v.pointer("/localPlayer/wasAfk").and_then(Value::as_bool) == Some(true)
        || v.pointer("/localPlayer/stats/LEAVER").and_then(Value::as_i64).is_some_and(|n| n > 0);
    if local_leaver {
        return Some("AFK");
    }
    if v.get("gameEndedInEarlySurrender").and_then(Value::as_bool) == Some(true) || eog_res.starts_with("Abort_") {
        return Some("Remake");
    }
    if let Some(stats) = v.pointer("/localPlayer/stats") {
        if stats.get("WIN").and_then(Value::as_i64).is_some_and(|n| n > 0) {
            return Some("Victory");
        }
        if stats.get("LOSE").and_then(Value::as_i64).is_some_and(|n| n > 0) {
            return Some("Defeat");
        }
    }
    let my_team = v.pointer("/localPlayer/teamId").and_then(Value::as_i64)?;
    let teams = v.get("teams")?.as_array()?;
    let win = teams
        .iter()
        .find(|t| t.get("teamId").and_then(Value::as_i64) == Some(my_team))
        .and_then(|t| t.get("isWinningTeam"))
        .and_then(Value::as_bool)?;
    Some(if win { "Victory" } else { "Defeat" })
}

/// Fetches the end-of-game stats block and saves its result.
fn sync_eog(api: &Lcu) {
    let Ok(v) = api.get("/lol-end-of-game/v1/eog-stats-block") else { return };
    let Some(label) = parse_eog_result(&v) else { return };
    save_results(&[(crate::util::now_ms(), label)]);
}

/// True when the raw match-history entry marks the local participant as AFK / leaver.
fn history_participant_afk(entry: &Value, participant_id: i64) -> bool {
    let Some(ps) = entry.get("participants").and_then(Value::as_array) else { return false };
    let Some(p) = ps.iter().find(|p| p.get("participantId").and_then(Value::as_i64) == Some(participant_id)).or_else(|| ps.first()) else {
        return false;
    };
    p.get("leaver").and_then(Value::as_bool) == Some(true)
        || p.get("wasAfk").and_then(Value::as_bool) == Some(true)
        || p.pointer("/stats/leaver").and_then(Value::as_bool) == Some(true)
        || p.pointer("/stats/wasAfk").and_then(Value::as_bool) == Some(true)
}

/// Fetches the player's recent match list (single request), saves missing
/// `meta_result` events, and caches full 10-player match snapshots in SQLite
/// so recordings can display the full scoreboard even offline.
fn sync_history(api: &Lcu, puuid: &str, count: usize) {
    let end = count.max(1) - 1;
    let url = format!("/lol-match-history/v1/products/lol/{}/matches?begIndex=0&endIndex={end}", api::enc(puuid));
    let Ok(v) = api.get(&url) else { return };
    let Some(list) = v.pointer("/games/games").and_then(Value::as_array) else { return };
    let mut candidates: Vec<(f64, &'static str)> = Vec::new();
    let mut games_to_cache: Vec<(i64, f64)> = Vec::new();
    let mut ranked_games: Vec<(i64, i64, f64, Option<bool>, String)> = Vec::new();
    for entry in list {
        let Some(g) = history::parse_lcu_game(entry) else { continue };
        if g.created_ms <= 0 || g.duration_s <= 0 {
            continue;
        }
        let ended = g.ended_ms() as f64;
        if g.id > 0 {
            games_to_cache.push((g.id, ended));
        }
        let Some(me) = g.participant(puuid).or_else(|| g.participants.first()) else { continue };
        if g.id > 0 && matches!(g.queue_id, 420 | 440) {
            let win = match me.outcome {
                Outcome::Win => Some(true),
                Outcome::Loss => Some(false),
                Outcome::Remake | Outcome::Abort => None,
            };
            ranked_games.push((g.id, g.queue_id, ended, win, super::assets::champion(me.champion_id)));
        }
        let label = if g.end_of_game_result.contains("AntiCheat") || g.end_of_game_result.contains("Vanguard") {
            "Ban"
        } else if history_participant_afk(entry, me.participant_id) {
            "AFK"
        } else {
            match me.outcome {
                Outcome::Win => "Victory",
                Outcome::Loss => "Defeat",
                Outcome::Remake | Outcome::Abort => "Remake",
            }
        };
        candidates.push((ended, label));
    }
    if !candidates.is_empty() {
        save_results(&candidates);
    }
    if !games_to_cache.is_empty() {
        cache_match_snapshots(api, puuid, &games_to_cache);
    }
    sync_lp(api, puuid, &ranked_games);
}

/// Snapshots the player's current Solo/Duo and Flex LP from LCU and records
/// exact per-game LP deltas (handling promotions/demotions via `rank_score`).
fn sync_lp(api: &Lcu, puuid: &str, ranked_games: &[(i64, i64, f64, Option<bool>, String)]) {
    let Ok(v) = api.get("/lol-ranked/v1/current-ranked-stats") else { return };
    let ranked = history::Ranked::parse(&v);
    let Ok(db) = Db::open(&crate::paths::get().db) else { return };
    let now = crate::db::now_ms();
    let mut changed = false;

    for (queue, queue_id, q) in [
        ("RANKED_SOLO_5x5", 420_i64, ranked.solo()),
        ("RANKED_FLEX_SR", 440_i64, ranked.flex()),
    ] {
        let Some(new_score) = crate::db::rank_score(&q.tier, &q.division, q.lp as i32) else { continue };
        let prev = db.last_lp(puuid, queue);
        // Most recent ranked game in this queue (list is newest-first).
        let latest = ranked_games.iter().find(|g| g.1 == queue_id);

        match prev {
            None => {
                let entry = LpEntry {
                    puuid: puuid.to_string(),
                    queue: queue.to_string(),
                    game_id: 0,
                    at_ms: now,
                    tier: q.tier.clone(),
                    division: q.division.clone(),
                    lp: q.lp as i32,
                    delta: 0,
                    win: None,
                    champion: String::new(),
                };
                if db.save_lp_entry(&entry).is_ok() {
                    changed = true;
                }
            }
            Some(prev_e) => {
                let Some(prev_score) = crate::db::rank_score(&prev_e.tier, &prev_e.division, prev_e.lp) else {
                    continue;
                };
                let delta = new_score - prev_score;
                let fresh_game = latest.filter(|g| !db.has_lp_game(puuid, queue, g.0) && (now - g.2).abs() < 30.0 * 60_000.0);
                if delta != 0 {
                    let (game_id, at_ms, win, champion) = match fresh_game {
                        Some((gid, _, ended_ms, w, champ)) => (*gid, *ended_ms, *w, champ.clone()),
                        None => (0, now, None, String::new()),
                    };
                    let entry = LpEntry {
                        puuid: puuid.to_string(),
                        queue: queue.to_string(),
                        game_id,
                        at_ms,
                        tier: q.tier.clone(),
                        division: q.division.clone(),
                        lp: q.lp as i32,
                        delta,
                        win,
                        champion,
                    };
                    if db.save_lp_entry(&entry).is_ok() {
                        changed = true;
                    }
                } else if let Some((gid, _, ended_ms, Some(false), champ)) = fresh_game {
                    // Demotion shield at 0 LP: record 0 LP loss so the game still appears.
                    if q.lp == 0 && (now - ended_ms).abs() < 5.0 * 60_000.0 {
                        let entry = LpEntry {
                            puuid: puuid.to_string(),
                            queue: queue.to_string(),
                            game_id: *gid,
                            at_ms: *ended_ms,
                            tier: q.tier.clone(),
                            division: q.division.clone(),
                            lp: 0,
                            delta: 0,
                            win: Some(false),
                            champion: champ.clone(),
                        };
                        if db.save_lp_entry(&entry).is_ok() {
                            changed = true;
                        }
                    }
                }
            }
        }
    }
    if changed {
        super::mark_events_dirty();
    }
}

/// Downloads full 10-player details for any recent game not yet stored in
/// `match_snapshot` and persists them in SQLite.
fn cache_match_snapshots(api: &Lcu, puuid: &str, games: &[(i64, f64)]) {
    let Ok(db) = Db::open(&crate::paths::get().db) else { return };
    let existing: std::collections::HashSet<i64> = db.match_snapshot_index().into_iter().map(|(_, id)| id).collect();
    let mut saved_any = false;
    for &(game_id, ended_ms) in games {
        if existing.contains(&game_id) {
            continue;
        }
        let Ok(full) = api.get(&format!("/lol-match-history/v1/games/{game_id}")) else { continue };
        // Ensure it parses cleanly before storing.
        if history::parse_lcu_game(&full).is_none() {
            continue;
        }
        if let Ok(json) = serde_json::to_string(&full) {
            if db.save_match_snapshot(game_id, ended_ms, puuid, &json).is_ok() {
                saved_any = true;
            }
        }
    }
    if saved_any {
        super::mark_events_dirty();
        crate::remote::host::library_changed();
    }
}

/// Keeps only candidates that do not already have a `meta_result` within
/// [`DEDUP_WINDOW_MS`] of their timestamp.
fn filter_new_results(existing_ts: &[f64], candidates: &[(f64, &str)]) -> Vec<GameEvent> {
    let mut seen: Vec<f64> = existing_ts.to_vec();
    let mut out = Vec::new();
    for &(ts, label) in candidates {
        if seen.iter().any(|&t| (t - ts).abs() < DEDUP_WINDOW_MS) {
            continue;
        }
        seen.push(ts);
        out.push(GameEvent { ts, kind: titles::KIND_RESULT.into(), label: label.into() });
    }
    out
}

/// Persists missing `meta_result` events and notifies the UI when anything changed.
fn save_results(candidates: &[(f64, &str)]) {
    let Ok(db) = Db::open(&crate::paths::get().db) else { return };
    let existing: Vec<f64> = db.all_events().into_iter().filter(|e| e.kind == titles::KIND_RESULT).map(|e| e.ts).collect();
    let new_events = filter_new_results(&existing, candidates);
    if !new_events.is_empty() && db.insert_events(&new_events).is_ok() {
        super::mark_events_dirty();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn eog_win_from_stats() {
        let win = json!({ "localPlayer": { "stats": { "WIN": 1 } } });
        let loss = json!({ "localPlayer": { "stats": { "LOSE": 1 } } });
        assert_eq!(parse_eog_result(&win), Some("Victory"));
        assert_eq!(parse_eog_result(&loss), Some("Defeat"));
    }

    #[test]
    fn eog_win_from_team_fallback() {
        let v = json!({
            "localPlayer": { "teamId": 200, "stats": {} },
            "teams": [
                { "teamId": 100, "isWinningTeam": false },
                { "teamId": 200, "isWinningTeam": true }
            ]
        });
        assert_eq!(parse_eog_result(&v), Some("Victory"));
    }

    #[test]
    fn eog_detects_remake_afk_and_ban() {
        let remake = json!({
            "gameEndedInEarlySurrender": true,
            "localPlayer": { "stats": { "WIN": 1 } }
        });
        let afk = json!({
            "localPlayer": { "leaver": true, "stats": { "LOSE": 1 } }
        });
        let ban = json!({
            "endOfGameResult": "Abort_AntiCheatExit",
            "localPlayer": { "stats": {} }
        });
        assert_eq!(parse_eog_result(&remake), Some("Remake"));
        assert_eq!(parse_eog_result(&afk), Some("AFK"));
        assert_eq!(parse_eog_result(&ban), Some("Ban"));
    }

    #[test]
    fn dedup_skips_nearby_results() {
        let existing = vec![1_000_000.0];
        let candidates = vec![
            (1_050_000.0, "Victory"), // within 3 min of existing
            (2_000_000.0, "Defeat"),  // new game
            (2_010_000.0, "Defeat"),  // duplicate of the one just added
        ];
        let out = filter_new_results(&existing, &candidates);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].ts, 2_000_000.0);
        assert_eq!(out[0].label, "Defeat");
    }
}
