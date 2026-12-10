//! Derived champion-select state and the pure decisions of auto-select.
//!
//! Ported from League Akari (MIT), `main/shards/auto-select/computed-state.ts`
//! and the decision half of its controllers (`ban-pick-controller.ts`,
//! `bench-controller.ts`, `trade-controller.ts`). Everything here is a pure
//! function of the champion-select session (raw `serde_json::Value`), the
//! champion grid, the id lists and the settings, so it can be unit-tested
//! without a client; the feature in `mod.rs` only does timers and requests.

use super::groups::{self, Group};
use super::{BanConfig, Config, PickConfig, Strategy};
use crate::lcu::state::{b, i, s};
use serde_json::Value;
use std::collections::HashMap;

/// "None" entry of ban lists: an empty ban, when the queue allows it.
pub const NONE_CHAMPION: i64 = -1;
/// Arena "Bravery" pick: a random champion, not a real grid entry.
pub const BRAVERY: i64 = -3;

/// Phase timer of the session, corrected for the time elapsed since the
/// client computed it.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Timer {
    /// Time left in the phase, in ms (negative once it ran out).
    pub remaining_ms: f64,
    /// Length of the phase, in ms.
    pub total_ms: f64,
    /// Time spent in the phase, in ms.
    pub elapsed_ms: f64,
}

/// Corrected phase timer: `None` without a timer or when it is infinite
/// (custom games). `now_ms` is the wall clock in Unix milliseconds, the
/// reference of `internalNowInEpochMs`.
pub fn corrected_timer(session: &Value, now_ms: f64) -> Option<Timer> {
    let t = session.get("timer").filter(|t| t.is_object())?;
    if b(t, "isInfinite") {
        return None;
    }
    let f = |k: &str| t.get(k).and_then(Value::as_f64).unwrap_or(0.0);
    let remaining_ms = f("adjustedTimeLeftInPhase") - (now_ms - f("internalNowInEpochMs"));
    let total_ms = f("totalTimeInPhase");
    Some(Timer { remaining_ms, total_ms, elapsed_ms: total_ms - remaining_ms })
}

/// `timer.phase` of the session: `PLANNING`, `BAN_PICK`, `FINALIZATION`...
pub fn phase(session: &Value) -> &str {
    session.pointer("/timer/phase").and_then(Value::as_str).unwrap_or("")
}

/// Delay of a pick or ban aligned on the phase timer.
///
/// Why: the session is re-evaluated on every update and the task re-armed,
/// so a plain "configured delay from now" would drift later on every update.
/// Anchoring on the phase's elapsed time (`target_offset_ms` from the phase
/// start) keeps the action at the same moment, never later than configured
/// and never after the phase ends.
///
/// The request is sent at least [`END_MARGIN_MS`] before the phase ends: one
/// sent on the last instant reaches the server too late and is lost.
pub fn phase_calibrated_delay(configured_ms: f64, target_offset_ms: f64, timer: Option<Timer>) -> f64 {
    match timer {
        None => configured_ms,
        Some(t) => configured_ms.min(target_offset_ms - t.elapsed_ms).min(t.remaining_ms - END_MARGIN_MS).max(0.0),
    }
}

/// Time kept between a scheduled pick or ban and the end of the phase.
pub const END_MARGIN_MS: f64 = 1_500.0;

/// Ban candidates: the list of the assigned position first, then the
/// champions of the other lists ("None" entries excluded), without repeats.
///
/// Why: with only one position filled in, every other position banned
/// nothing, and a champion hovered by a teammate left no fallback.
///
/// "None" in the position's own list ends it: the player asked for no ban
/// past that point, so the other lists are not used. Only the lists of
/// `allowed` positions count (the ones the settings page shows): a key left by
/// an older version would ban a champion nobody can see or remove.
pub fn ban_candidates(lists: &std::collections::BTreeMap<String, Vec<i64>>, position: &str, allowed: &[&str]) -> Vec<i64> {
    // The position itself must be one the settings page shows.
    let mut out: Vec<i64> = if allowed.contains(&position) { list_of(lists, position).to_vec() } else { Vec::new() };
    if out.contains(&NONE_CHAMPION) {
        return out;
    }
    for (pos, list) in lists {
        if pos == position || !allowed.contains(&pos.as_str()) {
            continue;
        }
        for &c in list {
            if c != NONE_CHAMPION && !out.contains(&c) {
                out.push(c);
            }
        }
    }
    out
}

/// Champions that can be swapped from the bench right now: the "subset"
/// (the few champions offered to the player) during `BAN_PICK` when there is
/// one, otherwise the shared bench.
pub fn scoped_bench(subset: &[i64], session: &Value) -> Vec<i64> {
    if !subset.is_empty() && phase(session) == "BAN_PICK" {
        return subset.to_vec();
    }
    session.get("benchChampions").and_then(Value::as_array).into_iter().flatten().map(|c| i(c, "championId")).collect()
}

/// Every action group of the session (`actions` is an array of arrays).
fn action_groups(session: &Value) -> impl Iterator<Item = &Vec<Value>> {
    session.get("actions").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_array)
}

/// Local player's cell id.
fn my_cell(session: &Value) -> i64 {
    i(session, "localPlayerCellId")
}

/// Local player's actions in the first action group that is not entirely
/// completed (the turn in progress).
pub fn current_actions(session: &Value) -> Vec<&Value> {
    let me = my_cell(session);
    action_groups(session)
        .find(|g| !g.iter().all(|a| b(a, "completed")))
        .map(|g| g.iter().filter(|a| i(a, "actorCellId") == me).collect())
        .unwrap_or_default()
}

/// First uncompleted action of [`current_actions`]: what the player must do now.
pub fn active_action<'a>(current: &[&'a Value]) -> Option<&'a Value> {
    current.iter().copied().find(|a| !b(a, "completed"))
}

/// The local player's first pick action not completed yet, in any turn
/// (target of a pick intent / hover).
pub fn first_unfinished_pick_action(session: &Value) -> Option<&Value> {
    let me = my_cell(session);
    action_groups(session).flatten().find(|a| i(a, "actorCellId") == me && s(a, "type") == "pick" && !b(a, "completed"))
}

/// Local player's `myTeam` entry.
pub fn local_member(session: &Value) -> Option<&Value> {
    let me = my_cell(session);
    session.get("myTeam").and_then(Value::as_array)?.iter().find(|m| i(m, "cellId") == me)
}

/// Champion the local player holds (`None` for 0 / no champion).
pub fn current_champion(session: &Value) -> Option<i64> {
    local_member(session).map(|m| i(m, "championId")).filter(|&c| c != 0)
}

/// Assigned position (`top`, `utility`...), `None` outside position queues.
pub fn assigned_position(session: &Value) -> Option<String> {
    local_member(session).map(|m| s(m, "assignedPosition")).filter(|p| !p.is_empty()).map(str::to_string)
}

/// Custom game, according to the gameflow session or the champion select.
pub fn is_custom_game(gameflow: Option<&Value>, session: &Value) -> bool {
    gameflow.and_then(|g| g.pointer("/gameData/isCustomGame")).and_then(Value::as_bool).unwrap_or(false) || b(session, "isCustomGame")
}

/// What auto-select can do at this moment of the champion select.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Move {
    /// Hover a champion before the pick turn (planning, or another player's turn).
    PickIntent,
    /// Our pick turn, nothing shown yet.
    ShowPick,
    /// Our pick turn, a champion is shown: lock it in.
    CompletePick,
    /// Our ban turn, nothing shown yet.
    ShowBan,
    /// Our ban turn, a champion is shown: lock it in.
    CompleteBan,
    /// Vote turn (no automation acts on it).
    Vote,
    /// Pick among the offered subset, nothing shown yet.
    ShowSubsetPick,
    /// Pick among the offered subset, a champion is shown.
    CompleteSubsetPick,
    /// Bench swap restricted to the subset (`BAN_PICK` phase).
    SubsetBenchSwap,
    /// Bench swap (ARAM, URF... after picking).
    BenchSwap,
}

/// Inputs of [`get_move`].
pub struct MoveInput<'a> {
    /// Planning phase, or a pick is left while it is not our pick/ban turn.
    pub pick_intenting: bool,
    /// [`active_action`].
    pub active_action: Option<&'a Value>,
    /// `session.allowSubsetChampionPicks`.
    pub allow_subset: bool,
    /// `session.benchEnabled`.
    pub bench_enabled: bool,
    /// [`current_champion`].
    pub current_champion: Option<i64>,
    /// [`phase`].
    pub phase: &'a str,
}

/// Current move (first matching rule wins), `None` when nothing applies.
pub fn get_move(m: &MoveInput) -> Option<Move> {
    if m.pick_intenting {
        return Some(Move::PickIntent);
    }
    let kind = m.active_action.map(|a| s(a, "type")).unwrap_or("");
    let shown = m.active_action.is_some_and(|a| i(a, "championId") != 0);
    match kind {
        "pick" if m.allow_subset => return Some(if shown { Move::CompleteSubsetPick } else { Move::ShowSubsetPick }),
        "pick" => return Some(if shown { Move::CompletePick } else { Move::ShowPick }),
        "ban" => return Some(if shown { Move::CompleteBan } else { Move::ShowBan }),
        "vote" => return Some(Move::Vote),
        _ => {}
    }
    // Bench modes: swapping needs a champion in hand; during the subset pick
    // only subset champions can be swapped.
    if m.bench_enabled && m.current_champion.is_some() {
        if m.allow_subset && m.phase == "BAN_PICK" {
            return Some(Move::SubsetBenchSwap);
        }
        return Some(Move::BenchSwap);
    }
    None
}

/// Availability of a champion of a pick, ban or swap list.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ChampStatus {
    /// Can be picked.
    Pickable,
    /// Can be picked from the offered subset.
    SubsetPickable,
    /// Not in the champion grid (yet): never used.
    Unknown,
    /// Not owned by the player.
    NotOwned,
    /// Not allowed by the server (or not in the subset).
    Unpickable,
    /// Banned.
    Banned,
    /// A teammate hovers it.
    PickIntented,
    /// Picked by someone else.
    Picked,
    /// Not allowed in a ban.
    Unbannable,
    /// Can be banned.
    Bannable,
    /// Not on the bench (or not pickable).
    Unswappable,
    /// On the bench and in the subset.
    SubsetSwappable,
    /// On the bench but only swappable after the subset phase.
    WaitingOnFinalization,
    /// On the bench, can be swapped.
    Swappable,
}

impl ChampStatus {
    /// Short UI text (a `trk` key, to pass to `tr`).
    pub fn label(self) -> &'static str {
        use crate::i18n::trk;
        match self {
            ChampStatus::Pickable => trk("Available"),
            ChampStatus::SubsetPickable => trk("Available in the offered champions"),
            ChampStatus::Unknown => trk("Unknown"),
            ChampStatus::NotOwned => trk("Not owned"),
            ChampStatus::Unpickable => trk("Not available"),
            ChampStatus::Banned => trk("Banned"),
            ChampStatus::PickIntented => trk("Hovered by a teammate"),
            ChampStatus::Picked => trk("Already picked"),
            ChampStatus::Unbannable => trk("Cannot be banned"),
            ChampStatus::Bannable => trk("Available"),
            ChampStatus::Unswappable => trk("Not on the bench"),
            ChampStatus::SubsetSwappable => trk("On the bench"),
            ChampStatus::WaitingOnFinalization => trk("On the bench after the pick phase"),
            ChampStatus::Swappable => trk("On the bench"),
        }
    }

    /// True for the statuses auto-select may act on (pickable, bannable, swappable).
    pub fn usable(self) -> bool {
        matches!(
            self,
            ChampStatus::Pickable | ChampStatus::SubsetPickable | ChampStatus::Bannable | ChampStatus::Swappable | ChampStatus::SubsetSwappable
        )
    }
}

/// A list entry with its status.
pub type Expected = (i64, ChampStatus);

/// `selectionStatus.<k>` of a grid entry.
fn sel(grid: &Value, k: &str) -> bool {
    grid.get("selectionStatus").is_some_and(|st| b(st, k))
}

/// Inputs of [`expected_picks`].
pub struct PickInput<'a> {
    /// `gameflow.gameData.queue.gameMode`.
    pub game_mode: &'a str,
    /// Champion grid by id.
    pub grid: &'a HashMap<i64, Value>,
    /// `pickable-champion-ids`.
    pub pickable: &'a [i64],
    /// `session.allowDuplicatePicks`.
    pub allow_duplicates: bool,
    /// `session.allowSubsetChampionPicks`.
    pub allow_subset: bool,
    /// Subset champion list.
    pub subset: &'a [i64],
}

/// Status of each champion of a pick list (first matching rule wins).
pub fn expected_picks(list: &[i64], p: &PickInput) -> Vec<Expected> {
    list.iter()
        .map(|&c| {
            // Bravery is not a real champion: the client hardcodes it too.
            if c == BRAVERY && p.game_mode == "CHERRY" {
                return (c, ChampStatus::Pickable);
            }
            let Some(g) = p.grid.get(&c) else { return (c, ChampStatus::Unknown) };
            if !p.pickable.contains(&c) {
                return (c, if b(g, "owned") { ChampStatus::Unpickable } else { ChampStatus::NotOwned });
            }
            if sel(g, "isBanned") {
                return (c, ChampStatus::Banned);
            }
            if !p.allow_duplicates {
                if sel(g, "pickIntented") && !sel(g, "pickIntentedByMe") {
                    return (c, ChampStatus::PickIntented);
                }
                if sel(g, "pickedByOtherOrBanned") && !sel(g, "selectedByMe") {
                    return (c, ChampStatus::Picked);
                }
            }
            if p.allow_subset {
                return (c, if p.subset.contains(&c) { ChampStatus::SubsetPickable } else { ChampStatus::Unpickable });
            }
            (c, ChampStatus::Pickable)
        })
        .collect()
}

/// Champions the session itself says not to ban: already banned by either
/// team, being banned by an ally right now, or wanted or picked by an ally.
/// Read from the session because the champion grid is only loaded when the
/// champion select starts and can be late or missing.
pub fn ban_blocked(session: &Value) -> Vec<Expected> {
    let me = my_cell(session);
    let mut out = Vec::new();
    for key in ["myTeamBans", "theirTeamBans"] {
        for c in session.pointer(&format!("/bans/{key}")).and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_i64).filter(|c| *c > 0) {
            out.push((c, ChampStatus::Banned));
        }
    }
    for a in action_groups(session).flatten().filter(|a| s(a, "type") == "ban" && i(a, "championId") > 0) {
        if b(a, "completed") || (i(a, "actorCellId") != me && b(a, "isAllyAction")) {
            out.push((i(a, "championId"), ChampStatus::Banned));
        }
    }
    for m in session.get("myTeam").and_then(Value::as_array).into_iter().flatten().filter(|m| i(m, "cellId") != me) {
        for key in ["championPickIntent", "championId"] {
            if i(m, key) > 0 {
                out.push((i(m, key), ChampStatus::PickIntented));
            }
        }
    }
    out
}

/// Status of each champion of a ban list. `blocked` comes from
/// [`ban_blocked`] plus the champions the client refused for this turn.
///
/// A champion is bannable unless something says otherwise: an empty
/// `bannable` list or a champion missing from the grid means the data has not
/// arrived, and treating that as "cannot ban" left the turn without any ban.
pub fn expected_bans(list: &[i64], grid: &HashMap<i64, Value>, bannable: &[i64], blocked: &[Expected]) -> Vec<Expected> {
    list.iter()
        .map(|&c| {
            // Blocked first, the empty ban included: the client can refuse it,
            // and it must not be tried again for the rest of the turn.
            if let Some(found) = blocked.iter().find(|e| e.0 == c) {
                return (c, found.1);
            }
            // Otherwise the empty ban is always allowed; several are fine.
            if c == NONE_CHAMPION {
                return (c, ChampStatus::Bannable);
            }
            if !bannable.is_empty() && !bannable.contains(&c) {
                return (c, ChampStatus::Unbannable);
            }
            if let Some(g) = grid.get(&c) {
                if sel(g, "isBanned") {
                    return (c, ChampStatus::Banned);
                }
                if sel(g, "pickIntented") && !sel(g, "pickIntentedByMe") {
                    return (c, ChampStatus::PickIntented);
                }
            }
            (c, ChampStatus::Bannable)
        })
        .collect()
}

/// Status of each champion of the pick list for a bench swap; `None` when
/// the mode has no bench or the bench is empty.
pub fn expected_swaps(list: &[i64], bench_enabled: bool, scoped: &[i64], pickable: &[i64], allow_subset: bool, in_ban_pick: bool, subset: &[i64]) -> Option<Vec<Expected>> {
    if !bench_enabled || scoped.is_empty() {
        return None;
    }
    Some(
        list.iter()
            .map(|&c| {
                if !scoped.contains(&c) || !pickable.contains(&c) {
                    (c, ChampStatus::Unswappable)
                } else if allow_subset && in_ban_pick {
                    (c, if subset.contains(&c) { ChampStatus::SubsetSwappable } else { ChampStatus::WaitingOnFinalization })
                } else {
                    (c, ChampStatus::Swappable)
                }
            })
            .collect(),
    )
}

/// Everything [`derive`] reads.
pub struct Inputs<'a> {
    /// `/lol-champ-select/v1/session`.
    pub session: &'a Value,
    /// `/lol-gameflow/v1/session`.
    pub gameflow: Option<&'a Value>,
    /// Champion grid by id.
    pub grid: &'a HashMap<i64, Value>,
    /// `pickable-champion-ids`.
    pub pickable: &'a [i64],
    /// `bannable-champion-ids`.
    pub bannable: &'a [i64],
    /// `subset-champion-list`.
    pub subset: &'a [i64],
    /// Champions the client refused to ban during this turn.
    pub ban_refused: &'a [i64],
    /// Wall clock, Unix ms.
    pub now_ms: f64,
}

/// The derived champion-select state.
#[derive(Clone, Debug, Default)]
pub struct Derived {
    /// Active group (`None` = auto-select does not apply to this mode).
    pub group: Option<&'static Group>,
    /// Timer phase.
    pub phase: String,
    /// Corrected phase timer.
    pub timer: Option<Timer>,
    /// Action the player must do now.
    pub active_action: Option<Value>,
    /// First pick action left (target of an intent).
    pub first_unfinished_pick: Option<Value>,
    /// Current move.
    pub mv: Option<Move>,
    /// Champion in hand.
    pub current_champion: Option<i64>,
    /// Position key of the lists (`default` outside position queues).
    pub position: String,
    /// Champions that can be swapped from the bench.
    pub scoped_bench: Vec<i64>,
    /// Pick list with statuses (`None` without a group).
    pub expected_picks: Option<Vec<Expected>>,
    /// Ban list with statuses (`None` without a group).
    pub expected_bans: Option<Vec<Expected>>,
    /// Pick list with bench statuses (`None` without bench).
    pub expected_swaps: Option<Vec<Expected>>,
    /// Number of `myTeam` members.
    pub team_size: usize,
}

impl Derived {
    /// True in the `FINALIZATION` phase.
    pub fn in_finalization(&self) -> bool {
        self.phase == "FINALIZATION"
    }
}

/// List of a position, falling back to nothing when the key is missing.
fn list_of<'a>(lists: &'a std::collections::BTreeMap<String, Vec<i64>>, position: &str) -> &'a [i64] {
    lists.get(position).map(Vec::as_slice).unwrap_or(&[])
}

/// Computes the derived state of a champion select.
pub fn derive(inp: &Inputs, cfg: &Config) -> Derived {
    let session = inp.session;
    let q = inp.gameflow.and_then(|g| g.pointer("/gameData/queue"));
    let game_mode = q.map(|q| s(q, "gameMode")).unwrap_or("");
    let queue_type = q.map(|q| s(q, "type")).unwrap_or("");
    let group = groups::active(game_mode, queue_type, is_custom_game(inp.gameflow, session));
    let ph = phase(session);
    let current = current_actions(session);
    let active = active_action(&current);
    let first_pick = first_unfinished_pick_action(session);
    let kind = active.map(|a| s(a, "type")).unwrap_or("");
    let pick_intenting = ph == "PLANNING" || (first_pick.is_some() && kind != "pick" && kind != "ban");
    let allow_subset = b(session, "allowSubsetChampionPicks");
    let bench_enabled = b(session, "benchEnabled");
    let champ = current_champion(session);
    let mv = get_move(&MoveInput { pick_intenting, active_action: active, allow_subset, bench_enabled, current_champion: champ, phase: ph });
    // A position the mode has no list for (a lane where there is one list for
    // everybody, or no lane at all in a custom game) is "default".
    let position = assigned_position(session)
        .filter(|p| group.is_none_or(|g| g.positions.contains(&p.as_str())))
        .unwrap_or_else(|| "default".into());
    let scoped = scoped_bench(inp.subset, session);
    let (mut picks, mut bans, mut swaps) = (None, None, None);
    if let Some(g) = group {
        let pick = cfg.pick_of(g.id);
        let ban = cfg.ban_of(g.id);
        let pick_list = list_of(&pick.champions, &position);
        let pi = PickInput {
            game_mode,
            grid: inp.grid,
            pickable: inp.pickable,
            allow_duplicates: b(session, "allowDuplicatePicks"),
            allow_subset,
            subset: inp.subset,
        };
        picks = Some(expected_picks(pick_list, &pi));
        let mut blocked = ban_blocked(session);
        blocked.extend(inp.ban_refused.iter().map(|&c| (c, ChampStatus::Unbannable)));
        bans = Some(expected_bans(&ban_candidates(&ban.champions, &position, g.positions), inp.grid, inp.bannable, &blocked));
        swaps = expected_swaps(pick_list, bench_enabled, &scoped, inp.pickable, allow_subset, ph == "BAN_PICK", inp.subset);
    }
    Derived {
        group,
        phase: ph.to_string(),
        timer: corrected_timer(session, inp.now_ms),
        active_action: active.cloned(),
        first_unfinished_pick: first_pick.cloned(),
        mv,
        current_champion: champ,
        position,
        scoped_bench: scoped,
        expected_picks: picks,
        expected_bans: bans,
        expected_swaps: swaps,
        team_size: session.get("myTeam").and_then(Value::as_array).map_or(0, Vec::len),
    }
}

// ------------------------------------------------------------ Pick and ban

/// What the pick or ban automation wants to do now. Two equal contexts mean
/// nothing changed (the reaction is skipped, like Akari's shallow compare).
#[derive(Clone, PartialEq, Debug)]
pub struct BanPickCtx {
    /// Current move.
    pub mv: Move,
    /// Action of the turn (pick/ban), `None` for a pick intent outside our turn.
    pub active_action: Option<Value>,
    /// First pick action left (target of intents).
    pub first_unfinished_pick: Option<Value>,
    /// Champion to pick or ban.
    pub champion: i64,
    /// Delay before acting, ms.
    pub delay_ms: f64,
    /// Lock strategy.
    pub strategy: Strategy,
}

/// Ban context; `None` cancels any pending ban.
pub fn ban_context(d: &Derived, ban: &BanConfig, disabled: bool) -> Option<BanPickCtx> {
    d.group?;
    let expected = d.expected_bans.as_ref()?;
    if !ban.enabled || disabled {
        return None;
    }
    let mv = d.mv.filter(|m| matches!(m, Move::ShowBan | Move::CompleteBan))?;
    d.active_action.as_ref()?;
    let champion = expected.iter().find(|e| e.1 == ChampStatus::Bannable)?.0;
    let configured = ban.delay_seconds as f64 * 1000.0;
    let target = if ban.strategy == Strategy::ShowAndLockIn && mv == Move::CompleteBan { configured * 2.0 } else { configured };
    Some(BanPickCtx {
        mv,
        active_action: d.active_action.clone(),
        first_unfinished_pick: None,
        champion,
        delay_ms: phase_calibrated_delay(configured, target, d.timer),
        strategy: ban.strategy,
    })
}

/// Pick context; `None` cancels any pending pick.
pub fn pick_context(d: &Derived, pick: &PickConfig, disabled: bool) -> Option<BanPickCtx> {
    d.group?;
    let expected = d.expected_picks.as_ref()?;
    if !pick.enabled || disabled {
        return None;
    }
    let mv = d.mv.filter(|m| matches!(m, Move::PickIntent | Move::ShowPick | Move::CompletePick | Move::ShowSubsetPick | Move::CompleteSubsetPick))?;
    if mv == Move::PickIntent {
        // Fix (spec bug 7): the original also required an active action, so
        // no intent was ever shown during planning when the player had no
        // action in the first turn. An intent only needs a pick action left.
        if d.first_unfinished_pick.is_none() || !pick.show_intent {
            return None;
        }
    } else {
        d.active_action.as_ref()?;
    }
    let champion = expected
        .iter()
        .find(|e| matches!(e.1, ChampStatus::Pickable | ChampStatus::SubsetPickable) || (pick.ignore_intent && e.1 == ChampStatus::PickIntented))?
        .0;
    let configured = pick.delay_seconds as f64 * 1000.0;
    let target = if pick.strategy == Strategy::ShowAndLockIn && mv == Move::CompletePick { configured * 2.0 } else { configured };
    Some(BanPickCtx {
        mv,
        active_action: d.active_action.clone(),
        first_unfinished_pick: d.first_unfinished_pick.clone(),
        champion,
        delay_ms: phase_calibrated_delay(configured, target, d.timer),
        strategy: pick.strategy,
    })
}

/// The pending pick/ban task, as seen by the reactions.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct TaskInfo {
    /// Target champion.
    pub champion: i64,
    /// The request locks in.
    pub completed: bool,
}

/// Outcome of a pick/ban reaction.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Reaction {
    /// Drop any pending task.
    Cancel,
    /// Leave the pending task as it is.
    Keep,
    /// (Re)arm the task.
    Schedule {
        /// The request locks in.
        completed: bool,
        /// Hover only (`{championId}` on the first pick action).
        intent: bool,
        /// Action to patch.
        action_id: i64,
        /// Post a "Will ..." notice (the target or the kind changed).
        notify: bool,
    },
}

/// Champion of an action (0 = none shown).
fn action_champion(a: &Option<Value>) -> i64 {
    a.as_ref().map(|a| i(a, "championId")).unwrap_or(0)
}

/// Reaction of the ban automation to a new context. `task` is the pending
/// task; `recent` the champion of a ban request sent less than a moment ago
/// (stands for Akari's task still pending while its request runs).
pub fn ban_reaction(ctx: Option<&BanPickCtx>, task: Option<TaskInfo>, recent: Option<i64>) -> Reaction {
    let Some(c) = ctx else { return Reaction::Cancel };
    // "Just show": once something is shown, the turn is the player's. Fix:
    // the original only stopped when a task existed and otherwise went on to
    // replace the player's choice; stop in both cases.
    if c.mv == Move::CompleteBan && c.strategy == Strategy::JustShow && action_champion(&c.active_action) != 0 {
        return Reaction::Cancel;
    }
    // Lock-in-immediately briefly goes through "shown, not locked": ignore it.
    if c.strategy == Strategy::LockInImmediately
        && c.mv == Move::CompleteBan
        && (task.is_some_and(|t| t.champion == c.champion) || recent == Some(c.champion))
    {
        return Reaction::Keep;
    }
    let completed = c.strategy == Strategy::LockInImmediately || (c.strategy == Strategy::ShowAndLockIn && c.mv == Move::CompleteBan);
    let notify = task.map_or(true, |t| t.champion != c.champion || t.completed != completed);
    let action_id = c.active_action.as_ref().map(|a| i(a, "id")).unwrap_or(0);
    Reaction::Schedule { completed, intent: false, action_id, notify }
}

/// Reaction of the pick automation to a new context (see [`ban_reaction`]).
pub fn pick_reaction(ctx: Option<&BanPickCtx>, task: Option<TaskInfo>, recent: Option<i64>) -> Reaction {
    let Some(c) = ctx else { return Reaction::Cancel };
    match c.mv {
        // Never override a champion the player showed.
        Move::CompletePick if c.strategy == Strategy::JustShow && action_champion(&c.active_action) != 0 => return Reaction::Cancel,
        // Never override an existing hover.
        Move::PickIntent if c.first_unfinished_pick.is_none() || action_champion(&c.first_unfinished_pick) != 0 => {
            return Reaction::Cancel
        }
        _ => {}
    }
    if c.strategy == Strategy::LockInImmediately
        && c.mv == Move::CompletePick
        && (task.is_some_and(|t| t.champion == c.champion) || recent == Some(c.champion))
    {
        return Reaction::Keep;
    }
    let intent = c.mv == Move::PickIntent;
    // Subset picks always lock: showing one is not possible in the client UI.
    let completed = !intent
        && (matches!(c.mv, Move::ShowSubsetPick | Move::CompleteSubsetPick)
            || c.strategy == Strategy::LockInImmediately
            || (c.strategy == Strategy::ShowAndLockIn && c.mv == Move::CompletePick));
    let notify = task.map_or(true, |t| t.champion != c.champion || t.completed != completed);
    let source = if intent { &c.first_unfinished_pick } else { &c.active_action };
    let action_id = source.as_ref().map(|a| i(a, "id")).unwrap_or(0);
    Reaction::Schedule { completed, intent, action_id, notify }
}

// ------------------------------------------------------------ Bench and trades

/// Bench swap target and its delay in ms (negative = now), or `None`.
/// `held_ms(id)` is how long the champion has been on the scoped bench.
pub fn bench_target(d: &Derived, pick: &PickConfig, disabled: bool, held_ms: impl Fn(i64) -> Option<f64>) -> Option<(i64, f64)> {
    d.group?;
    let expected = d.expected_swaps.as_ref()?;
    if !pick.enabled || disabled {
        return None;
    }
    let hand = d.current_champion?;
    if !matches!(d.mv, Some(Move::BenchSwap | Move::SubsetBenchSwap)) {
        return None;
    }
    let idx = expected.iter().position(|e| matches!(e.1, ChampStatus::Swappable | ChampStatus::SubsetSwappable))?;
    let hand_idx = expected.iter().position(|e| e.0 == hand);
    // Take the first wanted champion when the one in hand is not wanted at
    // all; otherwise only upgrade to a higher-priority one when asked to.
    let wanted = match hand_idx {
        None => true,
        Some(h) => pick.bench_select_first_available && idx < h,
    };
    if !wanted {
        return None;
    }
    let target = expected[idx].0;
    // The swap waits until the champion has stayed on the bench long enough
    // (others may want it too), but never past the phase end.
    let delay = pick.bench_swap_delay_seconds as f64 * 1000.0 - held_ms(target)?;
    Some((target, d.timer.map_or(delay, |t| delay.min(t.remaining_ms))))
}

/// What to do with a received trade request.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct TradeDecision {
    /// Accept (else decline).
    pub accept: bool,
    /// Trade id.
    pub trade_id: i64,
    /// Champion offered by the requester.
    pub champion: i64,
    /// Delay before answering, ms (negative = now).
    pub delay_ms: f64,
}

/// Decision on the ongoing trade (`ongoing-champion-swap`), received
/// `since_ms` ago. `None` = nothing to do.
pub fn trade_decision(d: &Derived, pick: &PickConfig, disabled: bool, trade: Option<&Value>, since_ms: Option<f64>) -> Option<TradeDecision> {
    let since = since_ms?;
    if d.team_size == 0 || d.group.is_none() || disabled || !pick.bench_handle_trade {
        return None;
    }
    let expected = d.expected_swaps.as_ref()?;
    let trade = trade?;
    let (trade_id, her) = (i(trade, "id"), i(trade, "requesterChampionId"));
    let delay = pick.delay_seconds as f64 * 1000.0 - since;
    let left = match d.timer {
        Some(t) if d.in_finalization() => t.remaining_ms,
        _ => f64::INFINITY,
    };
    let Some(her_idx) = expected.iter().position(|e| e.0 == her) else {
        return Some(TradeDecision { accept: false, trade_id, champion: her, delay_ms: delay.min(left) });
    };
    let hand_idx = expected.iter().position(|e| Some(e.0) == d.current_champion);
    let accept = match hand_idx {
        None => true,
        Some(h) => pick.bench_select_first_available && her_idx < h,
    };
    Some(TradeDecision { accept, trade_id, champion: her, delay_ms: left.min(delay.max(0.0)) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // ---- Fixtures

    /// Session of a ranked draft where cell 2 is the local player.
    fn session(actions: Value, phase: &str) -> Value {
        json!({
            "localPlayerCellId": 2,
            "actions": actions,
            "myTeam": [
                {"cellId": 0, "championId": 0, "assignedPosition": "top"},
                {"cellId": 2, "championId": 0, "assignedPosition": "middle"},
            ],
            "timer": {"phase": phase, "isInfinite": false, "adjustedTimeLeftInPhase": 30000, "internalNowInEpochMs": 1000, "totalTimeInPhase": 30000},
            "benchEnabled": false,
            "allowSubsetChampionPicks": false,
            "allowDuplicatePicks": false,
            "benchChampions": [],
        })
    }

    fn act(id: i64, cell: i64, kind: &str, champ: i64, done: bool) -> Value {
        json!({"id": id, "actorCellId": cell, "type": kind, "championId": champ, "completed": done})
    }

    fn grid_entry(owned: bool, banned: bool, intented: bool, intented_by_me: bool, picked: bool, by_me: bool) -> Value {
        json!({"owned": owned, "selectionStatus": {
            "isBanned": banned, "pickIntented": intented, "pickIntentedByMe": intented_by_me,
            "pickedByOtherOrBanned": picked, "selectedByMe": by_me,
        }})
    }

    fn free() -> Value {
        grid_entry(true, false, false, false, false, false)
    }

    fn ranked() -> Value {
        json!({"gameData": {"isCustomGame": false, "queue": {"gameMode": "CLASSIC", "type": "RANKED_SOLO_5x5"}}})
    }

    fn aram() -> Value {
        json!({"gameData": {"isCustomGame": false, "queue": {"gameMode": "ARAM", "type": "ARAM_UNRANKED_5x5"}}})
    }

    fn cfg_with(group: &str, pick: &[i64], ban: &[i64], position: &str) -> Config {
        let mut c = Config::default();
        let mut p = PickConfig { enabled: true, ..Default::default() };
        p.champions.insert(position.into(), pick.to_vec());
        let mut b = BanConfig { enabled: true, ..Default::default() };
        b.champions.insert(position.into(), ban.to_vec());
        c.pick.insert(group.into(), p);
        c.ban.insert(group.into(), b);
        c
    }

    fn derive_with(session: &Value, gameflow: &Value, grid: &HashMap<i64, Value>, pickable: &[i64], bannable: &[i64], subset: &[i64], cfg: &Config) -> Derived {
        derive(&Inputs { session, gameflow: Some(gameflow), grid, pickable, bannable, subset, ban_refused: &[], now_ms: 1000.0 }, cfg)
    }

    // ---- Phase-calibrated delay (Akari's computed-state.test.ts)

    fn t(remaining: f64, elapsed: f64) -> Option<Timer> {
        Some(Timer { remaining_ms: remaining, total_ms: 30_000.0, elapsed_ms: elapsed })
    }

    #[test]
    fn delay_without_finite_timer_is_the_configured_one() {
        assert_eq!(phase_calibrated_delay(2_000.0, 4_000.0, None), 2_000.0);
    }

    #[test]
    fn rearmed_delay_stays_aligned_on_phase_elapsed_time() {
        assert_eq!(phase_calibrated_delay(2_000.0, 2_000.0, t(28_500.0, 1_500.0)), 500.0);
    }

    #[test]
    fn delay_supports_the_second_target_of_show_and_lock_in() {
        assert_eq!(phase_calibrated_delay(2_000.0, 4_000.0, t(27_900.0, 2_100.0)), 1_900.0);
    }

    #[test]
    fn delay_stops_short_of_the_phase_end() {
        assert_eq!(phase_calibrated_delay(2_000.0, 5_000.0, t(2_000.0, 1_000.0)), 500.0);
        assert_eq!(phase_calibrated_delay(2_000.0, 2_000.0, t(400.0, 1_000.0)), 0.0);
    }

    #[test]
    fn ban_candidates_fall_back_on_the_other_positions() {
        let mut lists = std::collections::BTreeMap::new();
        lists.insert("bottom".to_string(), vec![29, NONE_CHAMPION]);
        lists.insert("top".to_string(), vec![86, 29]);
        let lanes = ["top", "jungle", "middle", "bottom", "utility"];
        assert_eq!(ban_candidates(&lists, "jungle", &lanes), vec![29, 86]);
        assert_eq!(ban_candidates(&lists, "top", &lanes), vec![86, 29]);
        // "None" ends the list: no fallback on the other positions.
        assert_eq!(ban_candidates(&lists, "bottom", &lanes), vec![29, NONE_CHAMPION]);
        // A list the settings page does not show is never used.
        lists.insert("default".to_string(), vec![777]);
        assert_eq!(ban_candidates(&lists, "jungle", &lanes), vec![29, 86]);
        // No lane (custom game): no own list, the shown ones in order.
        assert_eq!(ban_candidates(&lists, "default", &lanes), vec![29, 86]);
    }

    #[test]
    fn delay_is_never_extended() {
        assert_eq!(phase_calibrated_delay(2_000.0, 4_000.0, t(30_000.0, 1_000.0)), 2_000.0);
    }

    #[test]
    fn delay_is_zero_once_a_limit_elapsed() {
        assert_eq!(phase_calibrated_delay(2_000.0, 2_000.0, t(25_000.0, 5_000.0)), 0.0);
        assert_eq!(phase_calibrated_delay(2_000.0, 2_000.0, t(-100.0, 30_100.0)), 0.0);
    }

    // ---- Timer and actions

    #[test]
    fn timer_is_corrected_with_the_wall_clock() {
        let s = session(json!([]), "BAN_PICK");
        let t = corrected_timer(&s, 3_000.0).unwrap();
        assert_eq!(t.remaining_ms, 28_000.0);
        assert_eq!(t.elapsed_ms, 2_000.0);
        let mut inf = s.clone();
        inf["timer"]["isInfinite"] = json!(true);
        assert_eq!(corrected_timer(&inf, 3_000.0), None);
        assert_eq!(corrected_timer(&json!({}), 3_000.0), None);
    }

    #[test]
    fn current_actions_are_mine_in_the_first_open_turn() {
        let s = session(
            json!([
                [act(1, 0, "ban", 1, true), act(2, 2, "ban", 2, true)],
                [act(3, 0, "pick", 0, false), act(4, 2, "pick", 0, false)],
                [act(5, 2, "pick", 0, false)],
            ]),
            "BAN_PICK",
        );
        let cur = current_actions(&s);
        assert_eq!(cur.len(), 1);
        assert_eq!(i(cur[0], "id"), 4);
        assert_eq!(active_action(&cur).map(|a| i(a, "id")), Some(4));
        assert_eq!(first_unfinished_pick_action(&s).map(|a| i(a, "id")), Some(4));
    }

    #[test]
    fn no_current_actions_when_everything_is_done() {
        let s = session(json!([[act(1, 2, "pick", 5, true)]]), "FINALIZATION");
        assert!(current_actions(&s).is_empty());
        assert!(first_unfinished_pick_action(&s).is_none());
        assert!(current_actions(&json!({})).is_empty());
    }

    #[test]
    fn scoped_bench_prefers_the_subset_during_ban_pick() {
        let mut s = session(json!([]), "BAN_PICK");
        s["benchChampions"] = json!([{"championId": 7}, {"championId": 8}]);
        assert_eq!(scoped_bench(&[1, 2], &s), vec![1, 2]);
        assert_eq!(scoped_bench(&[], &s), vec![7, 8]);
        s["timer"]["phase"] = json!("FINALIZATION");
        assert_eq!(scoped_bench(&[1, 2], &s), vec![7, 8]);
    }

    // ---- Move

    fn mv(intenting: bool, action: Option<&Value>, subset: bool, bench: bool, champ: Option<i64>, phase: &str) -> Option<Move> {
        get_move(&MoveInput { pick_intenting: intenting, active_action: action, allow_subset: subset, bench_enabled: bench, current_champion: champ, phase })
    }

    #[test]
    fn move_rules_in_order() {
        let pick0 = act(1, 2, "pick", 0, false);
        let pick5 = act(1, 2, "pick", 5, false);
        let ban0 = act(1, 2, "ban", 0, false);
        let ban5 = act(1, 2, "ban", 5, false);
        let vote = act(1, 2, "vote", 0, false);
        assert_eq!(mv(true, Some(&pick0), false, false, None, "PLANNING"), Some(Move::PickIntent));
        assert_eq!(mv(false, Some(&pick0), false, false, None, "BAN_PICK"), Some(Move::ShowPick));
        assert_eq!(mv(false, Some(&pick5), false, false, None, "BAN_PICK"), Some(Move::CompletePick));
        assert_eq!(mv(false, Some(&pick0), true, false, None, "BAN_PICK"), Some(Move::ShowSubsetPick));
        assert_eq!(mv(false, Some(&pick5), true, false, None, "BAN_PICK"), Some(Move::CompleteSubsetPick));
        assert_eq!(mv(false, Some(&ban0), false, false, None, "BAN_PICK"), Some(Move::ShowBan));
        assert_eq!(mv(false, Some(&ban5), false, false, None, "BAN_PICK"), Some(Move::CompleteBan));
        assert_eq!(mv(false, Some(&vote), false, false, None, "BAN_PICK"), Some(Move::Vote));
        assert_eq!(mv(false, None, false, true, Some(5), "FINALIZATION"), Some(Move::BenchSwap));
        assert_eq!(mv(false, None, true, true, Some(5), "BAN_PICK"), Some(Move::SubsetBenchSwap));
        assert_eq!(mv(false, None, true, true, Some(5), "FINALIZATION"), Some(Move::BenchSwap));
        assert_eq!(mv(false, None, false, true, None, "FINALIZATION"), None);
        assert_eq!(mv(false, None, false, false, Some(5), "FINALIZATION"), None);
    }

    // ---- Expected lists

    #[test]
    fn expected_pick_statuses() {
        let mut grid = HashMap::new();
        grid.insert(1, free());
        grid.insert(2, grid_entry(false, false, false, false, false, false));
        grid.insert(3, grid_entry(true, false, false, false, false, false));
        grid.insert(4, grid_entry(true, true, false, false, true, false));
        grid.insert(5, grid_entry(true, false, true, false, false, false));
        grid.insert(6, grid_entry(true, false, false, false, true, false));
        grid.insert(7, grid_entry(true, false, true, true, false, false));
        grid.insert(8, grid_entry(true, false, false, false, true, true));
        let pickable = [1, 4, 5, 6, 7, 8];
        let p = PickInput { game_mode: "CLASSIC", grid: &grid, pickable: &pickable, allow_duplicates: false, allow_subset: false, subset: &[] };
        let got = expected_picks(&[1, 2, 3, 4, 5, 6, 7, 8, 9, BRAVERY], &p);
        use ChampStatus::*;
        assert_eq!(
            got,
            vec![
                (1, Pickable),
                (2, NotOwned),
                (3, Unpickable),
                (4, Banned),
                (5, PickIntented),
                (6, Picked),
                (7, Pickable),
                (8, Pickable),
                (9, Unknown),
                (BRAVERY, Unknown)
            ]
        );
        // Duplicates allowed: hovers and picks of others do not matter.
        let p = PickInput { allow_duplicates: true, ..p };
        assert_eq!(expected_picks(&[5, 6], &p), vec![(5, Pickable), (6, Pickable)]);
        // Subset picks: only the offered champions.
        let p = PickInput { allow_subset: true, subset: &[1], ..p };
        assert_eq!(expected_picks(&[1, 7], &p), vec![(1, SubsetPickable), (7, Unpickable)]);
        // Bravery in Arena.
        let p = PickInput { game_mode: "CHERRY", ..p };
        assert_eq!(expected_picks(&[BRAVERY], &p), vec![(BRAVERY, Pickable)]);
    }

    #[test]
    fn expected_ban_statuses() {
        use ChampStatus::*;
        let mut grid = HashMap::new();
        grid.insert(1, free());
        grid.insert(2, grid_entry(true, true, false, false, true, false));
        grid.insert(3, grid_entry(true, false, true, false, false, false));
        grid.insert(4, free());
        let bannable = [1, 2, 3, NONE_CHAMPION];
        assert_eq!(
            expected_bans(&[1, 2, 3, 4, 9, NONE_CHAMPION], &grid, &bannable, &[]),
            vec![(1, Bannable), (2, Banned), (3, PickIntented), (4, Unbannable), (9, Unbannable), (NONE_CHAMPION, Bannable)]
        );
        // Nothing received yet (empty grid, empty bannable list): still bannable,
        // the turn must not pass without a ban.
        assert_eq!(expected_bans(&[1, 9], &HashMap::new(), &[], &[]), vec![(1, Bannable), (9, Bannable)]);
        // Refused by the client or taken by an ally: skipped, the next one is used.
        assert_eq!(expected_bans(&[1, 4], &grid, &[1, 4], &[(1, Unbannable)]), vec![(1, Unbannable), (4, Bannable)]);
        assert_eq!(expected_bans(&[NONE_CHAMPION], &grid, &[1], &[]), vec![(NONE_CHAMPION, Bannable)]);
        // A refused empty ban is not tried again.
        assert_eq!(expected_bans(&[NONE_CHAMPION], &grid, &[1], &[(NONE_CHAMPION, Unbannable)]), vec![(NONE_CHAMPION, Unbannable)]);
        // A banned "None" grid entry can still be used again.
        grid.insert(NONE_CHAMPION, grid_entry(true, true, false, false, false, false));
        assert_eq!(expected_bans(&[NONE_CHAMPION], &grid, &bannable, &[]), vec![(NONE_CHAMPION, Bannable)]);
    }

    #[test]
    fn expected_swap_statuses() {
        use ChampStatus::*;
        assert_eq!(expected_swaps(&[1], false, &[1], &[1], false, false, &[]), None);
        assert_eq!(expected_swaps(&[1], true, &[], &[1], false, false, &[]), None);
        assert_eq!(
            expected_swaps(&[1, 2, 3], true, &[1, 2], &[1, 3], false, false, &[]),
            Some(vec![(1, Swappable), (2, Unswappable), (3, Unswappable)])
        );
        assert_eq!(
            expected_swaps(&[1, 2], true, &[1, 2], &[1, 2], true, true, &[1]),
            Some(vec![(1, SubsetSwappable), (2, WaitingOnFinalization)])
        );
    }

    // ---- Derived state and contexts

    #[test]
    fn derive_uses_the_assigned_position_list() {
        let s = session(json!([[act(4, 2, "pick", 0, false)]]), "BAN_PICK");
        let mut grid = HashMap::new();
        grid.insert(103, free());
        let cfg = cfg_with("ranked", &[103], &[], "middle");
        let d = derive_with(&s, &ranked(), &grid, &[103], &[], &[], &cfg);
        assert_eq!(d.group.map(|g| g.id), Some("ranked"));
        assert_eq!(d.position, "middle");
        assert_eq!(d.mv, Some(Move::ShowPick));
        assert_eq!(d.expected_picks, Some(vec![(103, ChampStatus::Pickable)]));
        assert_eq!(d.expected_swaps, None);
        // Another position's list is not used.
        let cfg = cfg_with("ranked", &[103], &[], "top");
        let d = derive_with(&s, &ranked(), &grid, &[103], &[], &[], &cfg);
        assert_eq!(d.expected_picks, Some(vec![]));
    }

    #[test]
    fn no_group_means_no_lists_and_no_context() {
        let s = session(json!([[act(4, 2, "pick", 0, false)]]), "BAN_PICK");
        let gf = json!({"gameData": {"queue": {"gameMode": "TUTORIAL", "type": "X"}}});
        let cfg = cfg_with("ranked", &[103], &[], "middle");
        let d = derive_with(&s, &gf, &HashMap::new(), &[103], &[], &[], &cfg);
        assert!(d.group.is_none() && d.expected_picks.is_none());
        assert_eq!(pick_context(&d, &cfg.pick_of("ranked"), false), None);
    }

    #[test]
    fn ban_context_and_show_then_lock() {
        let mut grid = HashMap::new();
        grid.insert(1, grid_entry(true, true, false, false, true, false));
        grid.insert(2, free());
        let mut cfg = cfg_with("ranked", &[], &[1, 2], "middle");
        cfg.ban.get_mut("ranked").unwrap().delay_seconds = 2.0;
        let s = session(json!([[act(7, 2, "ban", 0, false)]]), "BAN_PICK");
        let d = derive_with(&s, &ranked(), &grid, &[], &[1, 2], &[], &cfg);
        let ban = cfg.ban_of("ranked");
        let ctx = ban_context(&d, &ban, false).unwrap();
        // Phase start (elapsed 0): the full configured delay; champion 1 is banned.
        assert_eq!((ctx.mv, ctx.champion, ctx.delay_ms), (Move::ShowBan, 2, 2_000.0));
        assert_eq!(ban_reaction(Some(&ctx), None, None), Reaction::Schedule { completed: false, intent: false, action_id: 7, notify: true });
        // Shown: show-and-lock-in locks at twice the delay from the phase start.
        let s2 = session(json!([[act(7, 2, "ban", 2, false)]]), "BAN_PICK");
        let d2 = derive(&Inputs { session: &s2, gameflow: Some(&ranked()), grid: &grid, pickable: &[], bannable: &[1, 2], subset: &[], ban_refused: &[], now_ms: 3_000.0 }, &cfg);
        let ctx2 = ban_context(&d2, &ban, false).unwrap();
        assert_eq!((ctx2.mv, ctx2.delay_ms), (Move::CompleteBan, 2_000.0));
        assert_eq!(
            ban_reaction(Some(&ctx2), None, None),
            Reaction::Schedule { completed: true, intent: false, action_id: 7, notify: true }
        );
        // Disabled for this champion select.
        assert_eq!(ban_context(&d, &ban, true), None);
        assert_eq!(ban_reaction(None, Some(TaskInfo { champion: 2, completed: false }), None), Reaction::Cancel);
    }

    #[test]
    fn delay_uses_the_corrected_timer() {
        let mut grid = HashMap::new();
        grid.insert(2, free());
        let mut cfg = cfg_with("ranked", &[], &[2], "middle");
        cfg.ban.get_mut("ranked").unwrap().delay_seconds = 2.0;
        let s = session(json!([[act(7, 2, "ban", 0, false)]]), "BAN_PICK");
        // 1.5 s after the reference: 0.5 s left to reach the 2 s mark.
        let d = derive(&Inputs { session: &s, gameflow: Some(&ranked()), grid: &grid, pickable: &[], bannable: &[2], subset: &[], ban_refused: &[], now_ms: 2_500.0 }, &cfg);
        assert_eq!(ban_context(&d, &cfg.ban_of("ranked"), false).unwrap().delay_ms, 500.0);
    }

    #[test]
    fn ban_just_show_never_overrides_a_shown_champion() {
        let ctx = BanPickCtx {
            mv: Move::CompleteBan,
            active_action: Some(act(7, 2, "ban", 99, false)),
            first_unfinished_pick: None,
            champion: 2,
            delay_ms: 0.0,
            strategy: Strategy::JustShow,
        };
        // With or without a pending task (the original went on without one).
        assert_eq!(ban_reaction(Some(&ctx), None, None), Reaction::Cancel);
        assert_eq!(ban_reaction(Some(&ctx), Some(TaskInfo { champion: 2, completed: false }), None), Reaction::Cancel);
    }

    #[test]
    fn lock_in_immediately_ignores_the_transient_shown_state() {
        let ctx = BanPickCtx {
            mv: Move::CompleteBan,
            active_action: Some(act(7, 2, "ban", 2, false)),
            first_unfinished_pick: None,
            champion: 2,
            delay_ms: 0.0,
            strategy: Strategy::LockInImmediately,
        };
        assert_eq!(ban_reaction(Some(&ctx), Some(TaskInfo { champion: 2, completed: true }), None), Reaction::Keep);
        assert_eq!(ban_reaction(Some(&ctx), None, Some(2)), Reaction::Keep);
        assert!(matches!(ban_reaction(Some(&ctx), None, None), Reaction::Schedule { completed: true, notify: true, .. }));
        let pick = BanPickCtx { mv: Move::CompletePick, active_action: Some(act(8, 2, "pick", 2, false)), ..ctx };
        assert_eq!(pick_reaction(Some(&pick), Some(TaskInfo { champion: 2, completed: true }), None), Reaction::Keep);
    }

    #[test]
    fn notice_only_when_target_or_kind_changes() {
        let ctx = BanPickCtx {
            mv: Move::ShowPick,
            active_action: Some(act(8, 2, "pick", 0, false)),
            first_unfinished_pick: Some(act(8, 2, "pick", 0, false)),
            champion: 3,
            delay_ms: 100.0,
            strategy: Strategy::ShowAndLockIn,
        };
        let same = Some(TaskInfo { champion: 3, completed: false });
        assert_eq!(pick_reaction(Some(&ctx), same, None), Reaction::Schedule { completed: false, intent: false, action_id: 8, notify: false });
        let other = Some(TaskInfo { champion: 4, completed: false });
        assert!(matches!(pick_reaction(Some(&ctx), other, None), Reaction::Schedule { notify: true, .. }));
    }

    #[test]
    fn pick_intent_during_planning_without_active_action() {
        // Planning: my only action is a pick in a later turn; the first turn
        // has no action of mine, so there is no active action (bug 7).
        let s = session(json!([[act(1, 0, "ban", 0, false)], [act(4, 2, "pick", 0, false)]]), "PLANNING");
        let mut grid = HashMap::new();
        grid.insert(103, free());
        let mut cfg = cfg_with("ranked", &[103], &[], "middle");
        cfg.pick.get_mut("ranked").unwrap().show_intent = true;
        let d = derive_with(&s, &ranked(), &grid, &[103], &[], &[], &cfg);
        assert_eq!(d.mv, Some(Move::PickIntent));
        assert!(d.active_action.is_none());
        let ctx = pick_context(&d, &cfg.pick_of("ranked"), false).unwrap();
        assert_eq!(pick_reaction(Some(&ctx), None, None), Reaction::Schedule { completed: false, intent: true, action_id: 4, notify: true });
        // Without "show intent": nothing.
        cfg.pick.get_mut("ranked").unwrap().show_intent = false;
        assert_eq!(pick_context(&d, &cfg.pick_of("ranked"), false), None);
    }

    #[test]
    fn pick_intent_never_overrides_an_existing_hover() {
        let s = session(json!([[act(1, 0, "ban", 0, false)], [act(4, 2, "pick", 55, false)]]), "PLANNING");
        let mut grid = HashMap::new();
        grid.insert(103, free());
        let mut cfg = cfg_with("ranked", &[103], &[], "middle");
        cfg.pick.get_mut("ranked").unwrap().show_intent = true;
        let d = derive_with(&s, &ranked(), &grid, &[103], &[], &[], &cfg);
        let ctx = pick_context(&d, &cfg.pick_of("ranked"), false).unwrap();
        assert_eq!(pick_reaction(Some(&ctx), Some(TaskInfo { champion: 103, completed: false }), None), Reaction::Cancel);
    }

    #[test]
    fn pick_skips_hovered_champions_unless_ignoring_intents() {
        let s = session(json!([[act(4, 2, "pick", 0, false)]]), "BAN_PICK");
        let mut grid = HashMap::new();
        grid.insert(1, grid_entry(true, false, true, false, false, false));
        grid.insert(2, free());
        let mut cfg = cfg_with("ranked", &[1, 2], &[], "middle");
        let d = derive_with(&s, &ranked(), &grid, &[1, 2], &[], &[], &cfg);
        assert_eq!(pick_context(&d, &cfg.pick_of("ranked"), false).unwrap().champion, 2);
        cfg.pick.get_mut("ranked").unwrap().ignore_intent = true;
        assert_eq!(pick_context(&d, &cfg.pick_of("ranked"), false).unwrap().champion, 1);
    }

    #[test]
    fn subset_picks_always_lock() {
        let ctx = BanPickCtx {
            mv: Move::ShowSubsetPick,
            active_action: Some(act(8, 2, "pick", 0, false)),
            first_unfinished_pick: Some(act(8, 2, "pick", 0, false)),
            champion: 3,
            delay_ms: 0.0,
            strategy: Strategy::JustShow,
        };
        assert!(matches!(pick_reaction(Some(&ctx), None, None), Reaction::Schedule { completed: true, intent: false, .. }));
    }

    #[test]
    fn pick_just_show_leaves_the_players_choice() {
        let ctx = BanPickCtx {
            mv: Move::CompletePick,
            active_action: Some(act(8, 2, "pick", 77, false)),
            first_unfinished_pick: Some(act(8, 2, "pick", 77, false)),
            champion: 3,
            delay_ms: 0.0,
            strategy: Strategy::JustShow,
        };
        assert_eq!(pick_reaction(Some(&ctx), None, None), Reaction::Cancel);
    }

    // ---- Bench and trades

    fn aram_session(hand: i64, bench: &[i64], phase: &str) -> Value {
        let mut s = session(json!([[act(1, 2, "pick", hand, true)]]), phase);
        s["benchEnabled"] = json!(true);
        s["myTeam"][1]["championId"] = json!(hand);
        s["myTeam"][1]["assignedPosition"] = json!("");
        s["benchChampions"] = json!(bench.iter().map(|c| json!({"championId": c})).collect::<Vec<_>>());
        s
    }

    #[test]
    fn bench_swap_takes_the_first_wanted_champion() {
        let s = aram_session(50, &[1, 2], "FINALIZATION");
        let cfg = cfg_with("aram", &[2, 1], &[], "default");
        let d = derive_with(&s, &aram(), &HashMap::new(), &[1, 2, 50], &[], &[], &cfg);
        assert_eq!(d.mv, Some(Move::BenchSwap));
        let pick = cfg.pick_of("aram");
        // Champion 2 has been on the bench for 1 s: 1.9 s left of the 2.9 s.
        let got = bench_target(&d, &pick, false, |_| Some(1_000.0)).unwrap();
        assert_eq!(got.0, 2);
        assert!((got.1 - 1_900.0).abs() < 0.01);
        // Unknown first-seen time: wait.
        assert_eq!(bench_target(&d, &pick, false, |_| None), None);
        assert_eq!(bench_target(&d, &pick, true, |_| Some(0.0)), None);
    }

    #[test]
    fn bench_swap_upgrades_only_when_asked() {
        let s = aram_session(2, &[1], "FINALIZATION");
        let mut cfg = cfg_with("aram", &[1, 2], &[], "default");
        let d = derive_with(&s, &aram(), &HashMap::new(), &[1, 2], &[], &[], &cfg);
        assert_eq!(bench_target(&d, &cfg.pick_of("aram"), false, |_| Some(0.0)), None);
        cfg.pick.get_mut("aram").unwrap().bench_select_first_available = true;
        assert_eq!(bench_target(&d, &cfg.pick_of("aram"), false, |_| Some(0.0)).map(|t| t.0), Some(1));
        // Capped by the remaining time of the phase (28.5 s here).
        cfg.pick.get_mut("aram").unwrap().bench_swap_delay_seconds = 100.0;
        let d = derive(&Inputs { session: &s, gameflow: Some(&aram()), grid: &HashMap::new(), pickable: &[1, 2], bannable: &[], subset: &[], ban_refused: &[], now_ms: 2_500.0 }, &cfg);
        assert_eq!(bench_target(&d, &cfg.pick_of("aram"), false, |_| Some(0.0)).map(|t| t.1), Some(28_500.0));
    }

    #[test]
    fn trades_follow_the_list() {
        let s = aram_session(50, &[1], "FINALIZATION");
        let mut cfg = cfg_with("aram", &[1, 2], &[], "default");
        cfg.pick.get_mut("aram").unwrap().bench_handle_trade = true;
        cfg.pick.get_mut("aram").unwrap().delay_seconds = 1.0;
        let d = derive_with(&s, &aram(), &HashMap::new(), &[1, 2, 50], &[], &[], &cfg);
        let pick = cfg.pick_of("aram");
        let wanted = json!({"id": 9, "requesterChampionId": 2, "state": "RECEIVED"});
        let unwanted = json!({"id": 9, "requesterChampionId": 77, "state": "RECEIVED"});
        let got = trade_decision(&d, &pick, false, Some(&wanted), Some(400.0)).unwrap();
        assert_eq!(got, TradeDecision { accept: true, trade_id: 9, champion: 2, delay_ms: 600.0 });
        let got = trade_decision(&d, &pick, false, Some(&unwanted), Some(400.0)).unwrap();
        assert!(!got.accept);
        // Not received by us (no creation time), disabled, or turned off.
        assert_eq!(trade_decision(&d, &pick, false, Some(&wanted), None), None);
        assert_eq!(trade_decision(&d, &pick, true, Some(&wanted), Some(0.0)), None);
        let off = PickConfig { bench_handle_trade: false, ..pick.clone() };
        assert_eq!(trade_decision(&d, &off, false, Some(&wanted), Some(0.0)), None);
        // Holding a wanted champion: decline a lower one, accept a higher one if asked.
        let s = aram_session(2, &[1], "FINALIZATION");
        let d = derive_with(&s, &aram(), &HashMap::new(), &[1, 2], &[], &[], &cfg);
        let higher = json!({"id": 9, "requesterChampionId": 1, "state": "RECEIVED"});
        assert!(!trade_decision(&d, &pick, false, Some(&higher), Some(0.0)).unwrap().accept);
        let eager = PickConfig { bench_select_first_available: true, ..pick };
        assert!(trade_decision(&d, &eager, false, Some(&higher), Some(0.0)).unwrap().accept);
    }

    #[test]
    fn session_blocks_bans_and_ally_picks() {
        use ChampStatus::*;
        let session = serde_json::json!({
            "localPlayerCellId": 0,
            "bans": { "myTeamBans": [5], "theirTeamBans": [] },
            "actions": [[
                { "id": 1, "type": "ban", "championId": 6, "completed": true, "actorCellId": 7, "isAllyAction": false },
                { "id": 2, "type": "ban", "championId": 7, "completed": false, "actorCellId": 2, "isAllyAction": true },
                // Our own hover is not a reason to skip the champion.
                { "id": 3, "type": "ban", "championId": 9, "completed": false, "actorCellId": 0, "isAllyAction": true }
            ]],
            "myTeam": [{ "cellId": 0, "championPickIntent": 10 }, { "cellId": 2, "championPickIntent": 8 }]
        });
        let blocked = ban_blocked(&session);
        assert_eq!(
            expected_bans(&[5, 6, 7, 8, 9, 10], &HashMap::new(), &[], &blocked),
            vec![(5, Banned), (6, Banned), (7, Banned), (8, PickIntented), (9, Bannable), (10, Bannable)]
        );
    }
}
