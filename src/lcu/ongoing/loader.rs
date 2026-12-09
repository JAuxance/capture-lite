//! Loading of the players' data on worker threads (§4).
//!
//! Two queues, `history` (match histories, Riot-server timelines) and
//! `misc` (everything else), each running at most "concurrent requests"
//! jobs at once. Jobs have an id (no duplicates while queued or running),
//! a priority (higher first, then first come) and a tag used to cancel
//! them: queued jobs of a player who left are dropped, and results that
//! arrive late are discarded thanks to two counters:
//! - the view's `epoch`, bumped when everything is cleared or refreshed;
//! - a generation per (player, data kind), bumped by every new request,
//!   so only the latest request of a kind may write its result.
//!
//! Priorities (Akari's `context.ts`): games met before 100, summoner 30,
//! match history 25, local records 20, ranked 15, mastery 10, timelines 5.
//!
//! Ported from League Akari (MIT): `main/shards/ongoing-game/{context,
//! match-history-loader,player-data-loader}.ts`.

use super::roster::{Roster, Stage};
use crate::i18n::tr;
use super::{edit_view, effective_filter, view, Config, Load, Player};
use crate::lcu::history::{self, Game, QueueFilter, Source};
use crate::lcu::players;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

/// Games met before whose record is loaded per player (Akari loads the
/// whole first page of 40; 20 keeps the shared game cache useful).
const MET_GAMES_LOADED: usize = 20;

/// Kind of player data.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Scope {
    Summoner,
    Ranked,
    Saved,
    Mastery,
    History,
}

impl Scope {
    /// Every kind (the card's reload button).
    pub const ALL: [Scope; 5] = [Scope::Summoner, Scope::History, Scope::Saved, Scope::Ranked, Scope::Mastery];

    /// Queue priority (higher runs first).
    fn priority(self) -> i32 {
        match self {
            Scope::Summoner => 30,
            Scope::History => 25,
            Scope::Saved => 20,
            Scope::Ranked => 15,
            Scope::Mastery => 10,
        }
    }

    /// Short name used in job ids and tags.
    fn key(self) -> &'static str {
        match self {
            Scope::Summoner => "summoner",
            Scope::Ranked => "ranked",
            Scope::Saved => "saved",
            Scope::Mastery => "mastery",
            Scope::History => "history",
        }
    }

    /// Load state of this kind in a player.
    fn is_idle(self, p: &Player) -> bool {
        match self {
            Scope::Summoner => matches!(p.summoner, Load::Idle),
            Scope::Ranked => matches!(p.ranked, Load::Idle),
            Scope::Saved => matches!(p.saved, Load::Idle),
            Scope::Mastery => matches!(p.mastery, Load::Idle),
            Scope::History => matches!(p.history, Load::Idle),
        }
    }

    /// Marks this kind as loading in a player.
    fn set_loading(self, p: &mut Player) {
        match self {
            Scope::Summoner => p.summoner = Load::Loading,
            Scope::Ranked => p.ranked = Load::Loading,
            Scope::Saved => p.saved = Load::Loading,
            Scope::Mastery => p.mastery = Load::Loading,
            Scope::History => p.history = Load::Loading,
        }
    }
}

// ---------------------------------------------------------------- Queues

/// The two queues.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum QueueKind {
    History,
    Misc,
}

/// A queued job.
struct Job {
    /// Unique id (duplicates are ignored).
    id: String,
    /// Cancellation tag.
    tag: String,
    priority: i32,
    /// Arrival order, for ties.
    seq: u64,
    run: Box<dyn FnOnce() + Send>,
}

/// State of one queue.
#[derive(Default)]
struct Queue {
    pending: Vec<Job>,
    /// Ids of the running jobs.
    running: HashSet<String>,
    seq: u64,
}

fn queue(k: QueueKind) -> MutexGuard<'static, Queue> {
    static H: OnceLock<Mutex<Queue>> = OnceLock::new();
    static M: OnceLock<Mutex<Queue>> = OnceLock::new();
    let cell = match k {
        QueueKind::History => &H,
        QueueKind::Misc => &M,
    };
    cell.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}

/// Queues a job (ignored when the same id is queued or running).
fn submit(k: QueueKind, id: String, tag: String, priority: i32, run: impl FnOnce() + Send + 'static) {
    {
        let mut q = queue(k);
        if q.running.contains(&id) || q.pending.iter().any(|j| j.id == id) {
            return;
        }
        q.seq += 1;
        let seq = q.seq;
        q.pending.push(Job { id, tag, priority, seq, run: Box::new(run) });
    }
    pump(k);
}

/// Starts queued jobs while the queue is below its limit.
fn pump(k: QueueKind) {
    let limit = crate::lcu::config::get().ongoing.concurrency();
    loop {
        let job = {
            let mut q = queue(k);
            if q.running.len() >= limit || q.pending.is_empty() {
                return;
            }
            // Highest priority, then oldest.
            let best = (0..q.pending.len())
                .max_by(|&a, &b| {
                    let (x, y) = (&q.pending[a], &q.pending[b]);
                    x.priority.cmp(&y.priority).then(y.seq.cmp(&x.seq))
                })
                .expect("not empty");
            let job = q.pending.remove(best);
            q.running.insert(job.id.clone());
            job
        };
        let id = job.id.clone();
        let spawned = std::thread::Builder::new().name("ongoing".into()).spawn(move || {
            // A panicking job still frees its slot, or the queue stalls for good.
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job.run));
            queue(k).running.remove(&id);
            pump(k);
        });
        if spawned.is_err() {
            // Out of threads: give up on this job rather than block the queue.
            return;
        }
    }
}

/// Drops queued jobs whose tag matches (running jobs finish; their
/// results are discarded by the generation / epoch checks).
fn cancel(pred: impl Fn(&str) -> bool) {
    for k in [QueueKind::History, QueueKind::Misc] {
        queue(k).pending.retain(|j| !pred(&j.tag));
    }
}

// ---------------------------------------------------------------- Bookkeeping

/// Requests in flight and what was asked for.
#[derive(Default)]
struct Book {
    /// Monotonic counter behind every generation.
    next_gen: u64,
    /// Current generation per `"{puuid}|{scope}"`.
    gens: HashMap<String, u64>,
    /// Source, count and filter of each player's requested history.
    history_key: HashMap<String, (Source, usize, QueueFilter)>,
    /// Timelines requested (or loaded) by game id.
    timelines: HashSet<i64>,
    /// Met-before games requested by game id.
    extra: HashSet<i64>,
    /// Tag authors requested by PUUID.
    authors: HashSet<String>,
}

impl Book {
    /// New generation for a key.
    fn bump(&mut self, key: &str) -> u64 {
        self.next_gen += 1;
        self.gens.insert(key.to_string(), self.next_gen);
        self.next_gen
    }
}

fn book() -> MutexGuard<'static, Book> {
    static B: OnceLock<Mutex<Book>> = OnceLock::new();
    B.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}

/// Generation key and cancellation tag of a player's data kind.
fn gen_key(puuid: &str, scope: Scope) -> String {
    format!("{puuid}|{}", scope.key())
}

/// Writes a result if its request is still the latest one (same epoch and
/// generation). Lock order: book, then view.
fn store(epoch: u64, key: &str, gen: u64, f: impl FnOnce(&mut View)) {
    let book = book();
    if book.gens.get(key) != Some(&gen) {
        return;
    }
    edit_view(|v| {
        if v.epoch == epoch {
            f(v);
        }
    });
    drop(book);
}

use super::View;

/// `Result` to [`Load`].
fn to_load<T, E: std::fmt::Display>(r: Result<T, E>) -> Load<T> {
    match r {
        Ok(v) => Load::Ready(v),
        Err(e) => Load::Failed(e.to_string()),
    }
}

// ---------------------------------------------------------------- Public entry points

/// Empties everything (stage unavailable, disconnect): cancels the queues
/// and resets the view (the queue filter override included).
pub(super) fn clear() {
    cancel(|_| true);
    let mut b = book();
    *b = Book { next_gen: b.next_gen, ..Default::default() };
    edit_view(|v| {
        let (epoch, rev) = (v.epoch + 1, v.rev + 1);
        *v = View { epoch, rev, analysed_rev: rev, ..Default::default() };
    });
}

/// Refresh: drops every loaded result but keeps the roster and the queue
/// filter override; the next sync loads everything again.
pub(super) fn reset_data() {
    cancel(|_| true);
    let mut b = book();
    *b = Book { next_gen: b.next_gen, ..Default::default() };
    edit_view(|v| {
        v.epoch += 1;
        v.rev += 1;
        for p in v.players.values_mut() {
            *p = Player {
                puuid: std::mem::take(&mut p.puuid),
                team: std::mem::take(&mut p.team),
                champion_id: p.champion_id,
                assignment: p.assignment.take(),
                spells: p.spells,
                ..Default::default()
            };
        }
        v.timelines.clear();
        v.extra_games.clear();
        v.authors.clear();
        v.premades.clear();
        v.team_stats.clear();
        v.kda_bounds = None;
    });
}

/// Applies a new roster: players who left are removed (their jobs
/// cancelled), new ones added, and every missing piece of data requested.
pub(super) fn sync(stage: &Stage, roster: &Roster, cfg: &Config, source: Source, me: &str) {
    let present: Vec<String> = roster.puuids();
    let mut removed: Vec<String> = Vec::new();
    {
        let mut b = book();
        edit_view(|v| {
            removed = v.players.keys().filter(|p| !present.contains(p)).cloned().collect();
            for r in &removed {
                v.players.remove(r);
            }
            let changed = v.teams != roster.teams || v.party_groups != roster.party_groups || !removed.is_empty();
            v.stage = stage.clone();
            v.teams = roster.teams.clone();
            v.party_groups = roster.party_groups.clone();
            v.self_puuid = me.to_string();
            v.source = Some(source);
            v.filter = effective_filter(stage, cfg, v.queue_override, source);
            for (team, members) in &roster.teams {
                for p in members {
                    let e = v.players.entry(p.clone()).or_insert_with(|| Player { puuid: p.clone(), ..Default::default() });
                    e.team = team.clone();
                    e.champion_id = roster.champions.get(p).copied().unwrap_or(0);
                    e.assignment = roster.assignments.get(p).cloned();
                    e.spells = roster.spells.get(p).copied();
                }
            }
            if changed {
                v.rev += 1;
            }
        });
        for r in &removed {
            let prefix = format!("{r}|");
            b.gens.retain(|k, _| !k.starts_with(&prefix));
            b.history_key.remove(r);
        }
    }
    for r in &removed {
        let prefix = format!("{r}|");
        cancel(|t| t.starts_with(&prefix));
    }
    for p in &present {
        schedule(p, &Scope::ALL, false);
    }
    schedule_timelines();
}

/// Requests `scopes` of a player: only what was never requested, unless
/// `force` (which also cancels the queued older requests).
pub(super) fn schedule(puuid: &str, scopes: &[Scope], force: bool) {
    let cfg = crate::lcu::config::get().ongoing;
    let v = view();
    let Some(p) = v.players.get(puuid) else { return };
    let (epoch, me) = (v.epoch, v.self_puuid.clone());
    let (source, filter) = (v.source.unwrap_or(Source::Lcu), v.filter);
    let count = cfg.history_count();
    let todo: Vec<Scope> = {
        let b = book();
        scopes
            .iter()
            .copied()
            .filter(|&s| {
                force
                    || match s {
                        // A history is reloaded when its parameters changed.
                        Scope::History => s.is_idle(p) || b.history_key.get(puuid) != Some(&(source, count, filter)),
                        _ => s.is_idle(p),
                    }
            })
            .collect()
    };
    drop(v);
    if todo.is_empty() {
        return;
    }
    let mut b = book();
    for scope in todo {
        let key = gen_key(puuid, scope);
        let gen = b.bump(&key);
        if scope == Scope::History {
            b.history_key.insert(puuid.to_string(), (source, count, filter));
        }
        cancel(|t| t == key);
        edit_view(|v| {
            if let Some(p) = v.players.get_mut(puuid) {
                scope.set_loading(p);
            }
        });
        let (puuid, me, k2) = (puuid.to_string(), me.clone(), key.clone());
        let kind = if scope == Scope::History { QueueKind::History } else { QueueKind::Misc };
        submit(kind, format!("{key}|{gen}"), key, scope.priority(), move || run(scope, epoch, &k2, gen, &puuid, &me, source, count, filter));
    }
}

/// Body of a player job.
#[allow(clippy::too_many_arguments)]
fn run(scope: Scope, epoch: u64, key: &str, gen: u64, puuid: &str, me: &str, source: Source, count: usize, filter: QueueFilter) {
    let at = |v: &mut View, f: &mut dyn FnMut(&mut Player)| {
        if let Some(p) = v.players.get_mut(puuid) {
            f(p);
        }
    };
    match scope {
        Scope::Summoner => {
            let r = to_load(history::summoner(puuid));
            store(epoch, key, gen, |v| at(v, &mut |p| p.summoner = r.clone()));
        }
        Scope::Ranked => {
            let r = to_load(history::ranked(puuid));
            store(epoch, key, gen, |v| at(v, &mut |p| p.ranked = r.clone()));
        }
        Scope::Mastery => {
            let r = to_load(history::mastery(puuid).map(Arc::new));
            store(epoch, key, gen, |v| at(v, &mut |p| p.mastery = r.clone()));
        }
        Scope::Saved => {
            let r = if me.is_empty() {
                Err(tr("Not connected to the League client").to_string())
            } else {
                players::with(|s| s.player_with_games(puuid, me, None)).map(Arc::new)
            };
            if let Ok(saved) = &r {
                let ids: Vec<i64> = saved.games.items.iter().take(MET_GAMES_LOADED).map(|g| g.game_id).collect();
                let authors: Vec<String> = saved.tags.iter().filter(|t| !t.marked_by_self).map(|t| t.self_puuid.clone()).collect();
                schedule_extras(epoch, &ids, &authors);
            }
            let r = to_load(r);
            store(epoch, key, gen, |v| {
                at(v, &mut |p| p.saved = r.clone());
                v.rev += 1;
            });
        }
        Scope::History => {
            let r = to_load(history::match_history_from(source, puuid, 0, count, filter).map(|page| Arc::new(page.games)));
            store(epoch, key, gen, |v| {
                at(v, &mut |p| p.history = r.clone());
                v.rev += 1;
            });
            schedule_timelines();
        }
    }
}

/// Loads the records of games met before and the summoners of tag authors.
fn schedule_extras(epoch: u64, ids: &[i64], authors: &[String]) {
    let mut b = book();
    for &id in ids {
        if id == 0 || !b.extra.insert(id) {
            continue;
        }
        submit(QueueKind::Misc, format!("extra|{id}|{epoch}"), format!("extra|{id}"), 100, move || {
            if let Ok(g) = history::game(id, None) {
                edit_view(|v| {
                    if v.epoch == epoch {
                        v.extra_games.insert(id, g);
                        v.rev += 1;
                    }
                });
            }
        });
    }
    for a in authors {
        if a.is_empty() || !b.authors.insert(a.clone()) {
            continue;
        }
        let a = a.clone();
        submit(QueueKind::Misc, format!("author|{a}|{epoch}"), format!("author|{a}"), Scope::Summoner.priority(), move || {
            if let Ok(s) = history::summoner(&a) {
                edit_view(|v| {
                    if v.epoch == epoch {
                        v.authors.insert(a.clone(), s);
                    }
                });
            }
        });
    }
}

/// Game ids whose timeline should be loaded: the first `n` games of every
/// loaded history, merged (§4.5).
pub(super) fn wanted_timelines(v: &View, n: usize) -> Vec<Arc<Game>> {
    let mut out: Vec<Arc<Game>> = Vec::new();
    let mut players: Vec<&Player> = v.players.values().collect();
    players.sort_by(|a, b| a.puuid.cmp(&b.puuid));
    for p in players {
        for g in p.history.get().map(|h| h.iter().take(n)).into_iter().flatten() {
            if !out.iter().any(|x| x.id == g.id) {
                out.push(g.clone());
            }
        }
    }
    out
}

/// Requests the wanted timelines and forgets those no longer wanted.
fn schedule_timelines() {
    let n = crate::lcu::config::get().ongoing.details_count();
    let v = view();
    let epoch = v.epoch;
    let wanted = wanted_timelines(&v, n);
    let ids: HashSet<i64> = wanted.iter().map(|g| g.id).collect();
    let stale = v.timelines.keys().any(|id| !ids.contains(id));
    drop(v);
    let mut b = book();
    b.timelines.retain(|id| ids.contains(id));
    cancel(|t| t.strip_prefix("timeline|").and_then(|id| id.parse::<i64>().ok()).is_some_and(|id| !ids.contains(&id)));
    if stale {
        edit_view(|v| {
            v.timelines.retain(|id, _| ids.contains(id));
            v.rev += 1;
        });
    }
    for g in wanted {
        if !b.timelines.insert(g.id) {
            continue;
        }
        // Riot-server details go through the history queue, client
        // timelines through the misc queue (Akari's split).
        let kind = if g.source == Some(Source::Sgp) { QueueKind::History } else { QueueKind::Misc };
        let id = g.id;
        submit(kind, format!("timeline|{id}|{epoch}"), format!("timeline|{id}"), 5, move || {
            let Ok(t) = history::timeline(&g) else { return };
            let b = book();
            if !b.timelines.contains(&id) {
                return;
            }
            edit_view(|v| {
                if v.epoch == epoch {
                    v.timelines.insert(id, t);
                    v.rev += 1;
                }
            });
            drop(b);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn game(id: i64) -> Arc<Game> {
        Arc::new(Game { id, ..Default::default() })
    }

    #[test]
    fn timelines_merge_the_first_games_of_each_history() {
        let mut v = View::default();
        let a = Player { puuid: "a".into(), history: Load::Ready(Arc::new(vec![game(1), game(2), game(3)])), ..Default::default() };
        let b = Player { puuid: "b".into(), history: Load::Ready(Arc::new(vec![game(2), game(4)])), ..Default::default() };
        let c = Player { puuid: "c".into(), history: Load::Loading, ..Default::default() };
        v.players = [("a".to_string(), a), ("b".to_string(), b), ("c".to_string(), c)].into_iter().collect();
        let ids: Vec<i64> = wanted_timelines(&v, 2).iter().map(|g| g.id).collect();
        assert_eq!(ids, vec![1, 2, 4]);
        assert!(wanted_timelines(&v, 0).is_empty());
    }

    #[test]
    fn idle_scopes() {
        let mut p = Player::default();
        assert!(Scope::History.is_idle(&p));
        Scope::History.set_loading(&mut p);
        assert!(!Scope::History.is_idle(&p));
        assert!(Scope::Summoner.is_idle(&p));
        assert!(Scope::Summoner.priority() > Scope::History.priority());
    }
}
