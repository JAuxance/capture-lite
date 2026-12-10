//! Champion select automation: auto pick (with pick intent), auto ban,
//! bench swaps (ARAM-like modes) and answers to champion trade requests.
//!
//! Ported from League Akari (MIT), `main/shards/auto-select`. The settings
//! are per group of game modes ([`groups`]); the decisions are pure
//! functions of the champion-select session ([`computed`]); this module runs
//! them on the `lcu` thread, arms one deadline per kind of action (pick,
//! ban, bench swap, trade), checks the deadlines every tick and sends the
//! requests:
//!
//! - pick / ban: `PATCH /lol-champ-select/v1/session/actions/{id}` with
//!   `{type, championId, completed}` (an intent / hover sends only
//!   `{championId}` to the first pick action left);
//! - bench swap: `POST /lol-champ-select/v1/session/bench/swap/{championId}`;
//! - trade: `POST /lol-champ-select/v1/session/champion-swaps/{id}/accept|decline`.
//!
//! Every planned action is announced by a local chat notice ("[Lookout] Will
//! ...", only the player sees it); notices sent before the champion-select
//! chat exists are queued and flushed when it appears.
//!
//! The UI reads [`status`] and pauses the automation for the current
//! champion select with [`set_temporarily_disabled`].

pub mod computed;
pub mod groups;

use super::api::{self, Lcu};
use super::assets;
use super::state::{s, State};
use super::ws::Event;
use super::{Cx, Feature};
use computed::{BanPickCtx, Derived, Expected, Reaction, TaskInfo};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

// ------------------------------------------------------------ Settings

/// How a pick or a ban is made.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default, Hash)]
#[serde(rename_all = "kebab-case")]
pub enum Strategy {
    /// Only show (hover) the champion; the player locks in.
    JustShow,
    /// Show it after the delay, then lock it in after the delay again.
    #[default]
    ShowAndLockIn,
    /// Lock it in directly after the delay.
    LockInImmediately,
}

impl Strategy {
    /// Choices of the UI's segmented control (labels are `trk` keys).
    pub const ALL: [(Strategy, &'static str); 3] = [
        (Strategy::JustShow, crate::i18n::trk("Just show")),
        (Strategy::ShowAndLockIn, crate::i18n::trk("Show and lock in")),
        (Strategy::LockInImmediately, crate::i18n::trk("Lock in immediately")),
    ];
}

/// Ordered champion ids per position key (`default`, `top`, `jungle`,
/// `middle`, `bottom`, `utility`), highest priority first.
pub type Positions = BTreeMap<String, Vec<i64>>;

/// Auto pick settings of one group.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(default)]
pub struct PickConfig {
    /// Auto pick on.
    pub enabled: bool,
    /// Wanted champions per position.
    pub champions: Positions,
    /// Delay before showing / locking, seconds.
    pub delay_seconds: f32,
    /// Also take champions a teammate hovers.
    pub ignore_intent: bool,
    /// Lock strategy.
    pub strategy: Strategy,
    /// Hover the champion before the pick turn.
    pub show_intent: bool,
    /// Bench modes: swap for a higher-priority champion even when holding a wanted one.
    pub bench_select_first_available: bool,
    /// Bench modes: a champion must stay this long on the bench before we take it, seconds.
    pub bench_swap_delay_seconds: f32,
    /// Bench modes: accept or decline trade requests according to the list.
    pub bench_handle_trade: bool,
}

impl Default for PickConfig {
    fn default() -> Self {
        PickConfig {
            enabled: false,
            champions: Positions::new(),
            delay_seconds: 0.0,
            ignore_intent: false,
            strategy: Strategy::ShowAndLockIn,
            show_intent: false,
            bench_select_first_available: false,
            bench_swap_delay_seconds: 2.9,
            bench_handle_trade: false,
        }
    }
}

/// Auto ban settings of one group.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(default)]
pub struct BanConfig {
    /// Auto ban on.
    pub enabled: bool,
    /// Champions to ban per position (`-1` = no ban).
    pub champions: Positions,
    /// Lock strategy.
    pub strategy: Strategy,
    /// Delay before showing / locking, seconds.
    pub delay_seconds: f32,
}

impl Default for BanConfig {
    fn default() -> Self {
        BanConfig { enabled: false, champions: Positions::new(), strategy: Strategy::ShowAndLockIn, delay_seconds: 0.0 }
    }
}

/// Settings of this feature: one pick and one ban configuration per group id.
/// A group without an entry uses the defaults (everything off).
#[derive(Serialize, Deserialize, Clone, Default, PartialEq, Debug)]
#[serde(default)]
pub struct Config {
    /// Pick settings by group id.
    pub pick: BTreeMap<String, PickConfig>,
    /// Ban settings by group id.
    pub ban: BTreeMap<String, BanConfig>,
}

impl Config {
    /// Pick settings of a group (defaults when never edited).
    pub fn pick_of(&self, group: &str) -> PickConfig {
        self.pick.get(group).cloned().unwrap_or_default()
    }

    /// Ban settings of a group (defaults when never edited).
    pub fn ban_of(&self, group: &str) -> BanConfig {
        self.ban.get(group).cloned().unwrap_or_default()
    }
}

// ------------------------------------------------------------ Status for the UI

/// Kind of a planned action.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PendingKind {
    /// Hover a champion before the pick turn.
    Intent,
    /// Show the pick.
    ShowPick,
    /// Lock the pick in.
    LockPick,
    /// Show the ban.
    ShowBan,
    /// Lock the ban in.
    LockBan,
    /// Take a champion from the bench.
    BenchSwap,
    /// Accept a trade request.
    AcceptTrade,
    /// Decline a trade request.
    DeclineTrade,
}

impl PendingKind {
    /// UI sentence ("Will lock Ahri in 3.2 s"): a `trk` key for `trf`, with
    /// the `{champion}` and `{s}` (seconds) placeholders.
    pub fn sentence(self) -> &'static str {
        use crate::i18n::trk;
        match self {
            PendingKind::Intent => trk("Will hover {champion} in {s} s"),
            PendingKind::ShowPick => trk("Will show {champion} in {s} s"),
            PendingKind::LockPick => trk("Will lock {champion} in {s} s"),
            PendingKind::ShowBan => trk("Will show ban {champion} in {s} s"),
            PendingKind::LockBan => trk("Will ban {champion} in {s} s"),
            PendingKind::BenchSwap => trk("Will swap to {champion} in {s} s"),
            PendingKind::AcceptTrade => trk("Will accept the trade for {champion} in {s} s"),
            PendingKind::DeclineTrade => trk("Will decline the trade for {champion} in {s} s"),
        }
    }
}

/// A planned action.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Pending {
    /// What will be done.
    pub kind: PendingKind,
    /// Champion concerned.
    pub champion: i64,
    /// When it will be done.
    pub fire_at: Instant,
}

/// What auto-select is doing, for the UI.
#[derive(Clone, Default, Debug)]
pub struct Status {
    /// A champion select is in progress.
    pub in_champ_select: bool,
    /// Active group id (`None`: auto-select does not apply to this mode).
    pub group: Option<&'static str>,
    /// Paused for this champion select.
    pub temporarily_disabled: bool,
    /// Position key of the lists in use.
    pub position: String,
    /// Planned actions, soonest first.
    pub pending: Vec<Pending>,
    /// Pick list of the active group and position, with statuses.
    pub expected_picks: Vec<Expected>,
    /// Ban list of the active group and position, with statuses.
    pub expected_bans: Vec<Expected>,
}

fn status_cell() -> &'static Mutex<Status> {
    static S: OnceLock<Mutex<Status>> = OnceLock::new();
    S.get_or_init(Default::default)
}

/// Pause flag for the current champion select (reset when it ends).
static DISABLED: AtomicBool = AtomicBool::new(false);

/// Current status (copy).
pub fn status() -> Status {
    let mut st = status_cell().lock().unwrap().clone();
    st.temporarily_disabled = DISABLED.load(Ordering::Relaxed);
    st
}

/// Pauses (true) or resumes the automation for the current champion select.
/// Picked up by the `lcu` thread at its next tick.
pub fn set_temporarily_disabled(on: bool) {
    DISABLED.store(on, Ordering::Relaxed);
    super::repaint();
}

// ------------------------------------------------------------ Runtime

/// A planned pick, intent or ban.
#[derive(Clone, Copy, Debug)]
struct BanPickTask {
    /// Target champion.
    champion: i64,
    /// Locks in.
    completed: bool,
    /// Hover only.
    intent: bool,
    /// Action to patch.
    action_id: i64,
    /// Deadline.
    fire: Instant,
    /// Attempts already failed (the request is tried again a few times).
    failures: u8,
}

/// Extra attempts after a refused pick or ban request.
const RETRIES: u8 = 3;

impl BanPickTask {
    /// The same request, tried again in 400 ms.
    fn retry(self, now: Instant) -> Self {
        BanPickTask { fire: after(now, 400.0), failures: self.failures + 1, ..self }
    }

    /// What the pure reactions need to know about the task.
    fn info(&self) -> TaskInfo {
        TaskInfo { champion: self.champion, completed: self.completed }
    }
}

/// A planned bench swap.
#[derive(Clone, Copy, Debug)]
struct BenchTask {
    /// Champion to take from the bench.
    champion: i64,
    /// Deadline.
    fire: Instant,
}

/// A planned answer to a trade request.
#[derive(Clone, Copy, Debug)]
struct TradeTask {
    /// Accept (else decline).
    accept: bool,
    /// Trade id.
    trade_id: i64,
    /// Champion offered by the requester.
    champion: i64,
    /// Deadline.
    fire: Instant,
}

/// How long a sent pick/ban still counts as pending for the
/// lock-in-immediately transient check (the session may report "shown, not
/// locked" right after our request returns).
const RECENT: Duration = Duration::from_millis(1500);

/// Runtime of this feature on the connection thread.
#[derive(Default)]
pub struct Select {
    /// A champion select was in progress at the last evaluation.
    in_cs: bool,
    /// Settings seen by the last evaluation (re-evaluate when they change).
    last_cfg: Option<Config>,
    /// Pause flag seen by the last evaluation.
    last_disabled: bool,
    /// Planned ban.
    ban_task: Option<BanPickTask>,
    /// Planned pick or intent.
    pick_task: Option<BanPickTask>,
    /// Last ban context (unchanged context = no reaction).
    ban_ctx: Option<BanPickCtx>,
    /// Last pick context.
    pick_ctx: Option<BanPickCtx>,
    /// Ban sent recently: (champion, when).
    ban_sent: Option<(i64, Instant)>,
    /// Pick sent recently: (champion, when).
    pick_sent: Option<(i64, Instant)>,
    /// Planned bench swap.
    bench_task: Option<BenchTask>,
    /// When each champion of the scoped bench was first seen there.
    bench_seen: HashMap<i64, Instant>,
    /// Planned trade answer.
    trade_task: Option<TradeTask>,
    /// When the ongoing trade request was received (None: not one to answer).
    trade_at: Option<Instant>,
    /// Trade request seen by the last event (id), for the "new request" test.
    trade_prev: Option<i64>,
    /// Notices waiting for the champion-select chat.
    queue: Vec<String>,
    /// Last ban request accepted by the client: (action, champion, locked, when).
    ban_done: Option<(i64, i64, bool, Instant)>,
    /// Last pick request accepted by the client: (action, champion).
    pick_done: Option<(i64, i64)>,
    /// Bans the client refused, as (action, champion): the next candidate is
    /// used instead of trying the same one until the turn ends.
    ban_refused: Vec<(i64, i64)>,
    /// Failed attempts of the ban being tried: (action, champion, count).
    ban_fail: Option<(i64, i64, u8)>,
    /// Bannable champions read when our ban turn started: (action, ids). The
    /// list loaded with the champion select is empty before the ban phase.
    ban_fresh: Option<(i64, Vec<i64>)>,
    /// Ban turn already explained in the log (action id).
    ban_logged: Option<i64>,
    /// Decide again on the next tick (a ban was refused).
    force: bool,
}

/// Wall clock in Unix ms (reference of the session timer).
fn now_ms() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64() * 1000.0).unwrap_or(0.0)
}

/// Deadline `ms` from `now` (negative = now).
fn after(now: Instant, ms: f64) -> Instant {
    now + Duration::from_secs_f64((ms.max(0.0) / 1000.0).min(3600.0))
}

/// "Name (id)" of a list entry, as in the notices.
pub fn champion_name(id: i64) -> String {
    match id {
        computed::NONE_CHAMPION => "None".into(),
        computed::BRAVERY => "Bravery".into(),
        _ => assets::champion(id),
    }
}

/// Notice champion text: "Name (id)".
fn name_with_id(id: i64) -> String {
    format!("{} ({id})", champion_name(id))
}

/// URIs whose changes can change a decision.
fn relevant(uri: &str) -> bool {
    uri.starts_with("/lol-champ-select/v1/")
        || uri.starts_with("/lol-lobby-team-builder/champ-select/")
        || uri == "/lol-gameflow/v1/session"
        || uri.starts_with("/lol-chat/v1/conversations")
}

impl Select {
    /// Local notice in the champion-select chat; queued while that chat
    /// does not exist yet, dropped outside champion select.
    fn notify(&mut self, cx: &Cx, msg: String) {
        if cx.st.champ_select().is_none() {
            return;
        }
        if cx.st.conversations.contains_key("championSelect") {
            cx.notice("championSelect", &msg);
        } else {
            self.queue.push(msg);
        }
    }

    /// Sends the queued notices once the chat exists.
    fn flush(&mut self, cx: &Cx) {
        if !self.queue.is_empty() && cx.st.conversations.contains_key("championSelect") {
            for m in std::mem::take(&mut self.queue) {
                cx.notice("championSelect", &m);
            }
        }
    }

    /// Champion select ended (or connection lost): drop everything and
    /// resume the automation for the next one.
    fn reset(&mut self) {
        let keep_cfg = self.last_cfg.take();
        *self = Select { last_cfg: keep_cfg, ..Default::default() };
        DISABLED.store(false, Ordering::Relaxed);
        *status_cell().lock().unwrap() = Status::default();
        super::repaint();
    }

    /// Tracks the ongoing trade: only a request that just appeared in the
    /// RECEIVED state is answered.
    fn track_trade(&mut self, st: &State, now: Instant) {
        let trade = st.get("/lol-champ-select/v1/ongoing-champion-swap");
        let id = trade.map(|t| super::state::i(t, "id"));
        let received = trade.is_some_and(|t| s(t, "state") == "RECEIVED");
        if self.trade_prev.is_none() && received {
            self.trade_at = Some(now);
        } else if !(received && id == self.trade_prev) {
            // Fix: the original dropped the creation time on any update, even
            // a repeated update of the same pending request, so the answer
            // was silently cancelled; keep it while the same request waits.
            self.trade_at = None;
        }
        self.trade_prev = id;
    }

    /// Re-evaluates every decision against the current state.
    fn evaluate(&mut self, cx: &Cx) {
        let Some(session) = cx.st.champ_select() else {
            if self.in_cs {
                self.reset();
            }
            return;
        };
        self.in_cs = true;
        let disabled = DISABLED.load(Ordering::Relaxed);
        let cfg = &cx.cfg.select;
        let pickable = cx.st.ids("/lol-champ-select/v1/pickable-champion-ids");
        let mut bannable = cx.st.ids("/lol-champ-select/v1/bannable-champion-ids");
        // Our ban turn (really started, not the planning before it): ask the
        // client once for what can be banned now.
        let ban_action = {
            let current = computed::current_actions(session);
            computed::active_action(&current).filter(|a| s(a, "type") == "ban" && super::state::b(a, "isInProgress")).map(|a| super::state::i(a, "id"))
        };
        if let Some(id) = ban_action {
            if self.ban_fresh.as_ref().map(|f| f.0) != Some(id) {
                let ids = cx.api.get_opt("/lol-champ-select/v1/bannable-champion-ids").ok().flatten();
                let ids = ids.as_ref().and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|x| x.as_i64()).collect()).unwrap_or_default();
                // An empty answer is asked again on the next event.
                let ids: Vec<i64> = ids;
                if !ids.is_empty() {
                    self.ban_fresh = Some((id, ids));
                }
            }
            if let Some((_, ids)) = self.ban_fresh.as_ref().filter(|f| !f.1.is_empty()) {
                bannable = ids.clone();
            }
        }
        let refused: Vec<i64> = self.ban_refused.iter().filter(|r| Some(r.0) == ban_action).map(|r| r.1).collect();
        let subset = cx.st.ids("/lol-lobby-team-builder/champ-select/v1/subset-champion-list");
        let d = computed::derive(
            &computed::Inputs {
                session,
                gameflow: cx.st.gameflow(),
                grid: &cx.st.grid,
                pickable: &pickable,
                bannable: &bannable,
                subset: &subset,
                ban_refused: &refused,
                now_ms: now_ms(),
            },
            cfg,
        );
        let gid = d.group.map(|g| g.id).unwrap_or("");
        let (pick, ban) = (cfg.pick_of(gid), cfg.ban_of(gid));
        self.react_ban(cx, &d, &ban, disabled);
        self.react_pick(cx, &d, &pick, disabled);
        self.react_bench(cx, &d, &pick, disabled);
        self.react_trade(cx, &d, &pick, disabled);
        self.publish(&d);
    }

    /// Ban automation: reacts when the ban context changes.
    fn react_ban(&mut self, cx: &Cx, d: &Derived, ban: &BanConfig, disabled: bool) {
        let ctx = computed::ban_context(d, ban, disabled);
        let turn = d.active_action.as_ref().filter(|_| matches!(d.mv, Some(computed::Move::ShowBan | computed::Move::CompleteBan))).map(|a| super::state::i(a, "id"));
        // Our turn, the automation is on and nothing will be banned: say why
        // once in the log, with the status of every candidate.
        if let (None, Some(id), true) = (&ctx, turn, ban.enabled && !disabled) {
            if self.ban_logged != Some(id) {
                self.ban_logged = Some(id);
                super::state::log::warn(&format!("auto ban: no champion to ban (position {}, candidates {:?})", d.position, d.expected_bans));
            }
        }
        // Same context as last time: nothing to do (Akari's shallow compare).
        if ctx == self.ban_ctx {
            return;
        }
        self.ban_ctx = ctx.clone();
        if let (Some(c), Some(id)) = (&ctx, turn) {
            let shown = c.active_action.as_ref().map(|a| super::state::i(a, "championId")).unwrap_or(0);
            let ours = self.ban_done.filter(|x| x.0 == id).map(|x| x.1);
            // A champion the player hovered by hand is theirs: never replaced.
            if c.mv == computed::Move::CompleteBan && shown != 0 && shown != c.champion && ours != Some(shown) && self.ban_task.is_none_or(|t| t.champion != shown) {
                self.ban_task = None;
                return;
            }
        }
        let recent = self.ban_sent.filter(|(_, t)| cx.now.duration_since(*t) < RECENT).map(|(c, _)| c);
        match computed::ban_reaction(ctx.as_ref(), self.ban_task.map(|t| t.info()), recent) {
            Reaction::Cancel => self.ban_task = None,
            Reaction::Keep => {}
            Reaction::Schedule { completed, intent, action_id, notify } => {
                let Some(c) = ctx else { return };
                // The very request the client just accepted: the session has not
                // caught up yet, sending it again would only fail.
                if self.ban_done.is_some_and(|x| x.0 == action_id && x.1 == c.champion && x.2 == completed && cx.now.duration_since(x.3) < RECENT) {
                    return;
                }
                if notify {
                    let verb = if completed { "complete" } else { "show" };
                    self.notify(cx, format!("Will {verb} ban {} in {} seconds", name_with_id(c.champion), secs(c.delay_ms)));
                }
                self.ban_task = Some(BanPickTask { champion: c.champion, completed, intent, action_id, fire: after(cx.now, c.delay_ms), failures: 0 });
            }
        }
    }

    /// Pick automation (pick intent included): reacts when the pick context changes.
    fn react_pick(&mut self, cx: &Cx, d: &Derived, pick: &PickConfig, disabled: bool) {
        let ctx = computed::pick_context(d, pick, disabled);
        if ctx == self.pick_ctx {
            return;
        }
        self.pick_ctx = ctx.clone();
        if let Some(c) = ctx.as_ref().filter(|c| c.mv == computed::Move::CompletePick) {
            let (id, shown) = c.active_action.as_ref().map(|a| (super::state::i(a, "id"), super::state::i(a, "championId"))).unwrap_or((0, 0));
            let ours = self.pick_done.filter(|x| x.0 == id).map(|x| x.1);
            // A champion the player hovered by hand is theirs: never replaced.
            if shown != 0 && shown != c.champion && ours != Some(shown) && self.pick_task.is_none_or(|t| t.champion != shown) {
                self.pick_task = None;
                return;
            }
        }
        let recent = self.pick_sent.filter(|(_, t)| cx.now.duration_since(*t) < RECENT).map(|(c, _)| c);
        match computed::pick_reaction(ctx.as_ref(), self.pick_task.map(|t| t.info()), recent) {
            Reaction::Cancel => self.pick_task = None,
            Reaction::Keep => {}
            Reaction::Schedule { completed, intent, action_id, notify } => {
                let Some(c) = ctx else { return };
                if notify {
                    let verb = if intent {
                        "hover"
                    } else if completed {
                        "complete pick"
                    } else {
                        "show pick"
                    };
                    self.notify(cx, format!("Will {verb} {} in {} seconds", name_with_id(c.champion), secs(c.delay_ms)));
                }
                self.pick_task = Some(BanPickTask { champion: c.champion, completed, intent, action_id, fire: after(cx.now, c.delay_ms), failures: 0 });
            }
        }
    }

    /// Bench swaps: tracks how long each champion has been on the bench and
    /// re-arms the swap toward the best wanted one.
    fn react_bench(&mut self, cx: &Cx, d: &Derived, pick: &PickConfig, disabled: bool) {
        let now = cx.now;
        self.bench_seen.retain(|c, _| d.scoped_bench.contains(c));
        for c in &d.scoped_bench {
            self.bench_seen.entry(*c).or_insert(now);
        }
        let seen = &self.bench_seen;
        let target = computed::bench_target(d, pick, disabled, |c| seen.get(&c).map(|t| now.duration_since(*t).as_secs_f64() * 1000.0));
        match target {
            None => self.bench_task = None,
            Some((champion, delay)) => {
                if self.bench_task.map_or(true, |t| t.champion != champion) {
                    self.notify(cx, format!("Will swap {} in {} seconds", name_with_id(champion), secs(delay)));
                }
                self.bench_task = Some(BenchTask { champion, fire: after(now, delay) });
            }
        }
    }

    /// Trade requests: accept those that bring a better champion of the list.
    fn react_trade(&mut self, cx: &Cx, d: &Derived, pick: &PickConfig, disabled: bool) {
        let since = self.trade_at.map(|t| cx.now.duration_since(t).as_secs_f64() * 1000.0);
        let trade = cx.st.get("/lol-champ-select/v1/ongoing-champion-swap");
        match computed::trade_decision(d, pick, disabled, trade, since) {
            None => self.trade_task = None,
            Some(x) => {
                if self.trade_task.map_or(true, |t| t.accept != x.accept || t.trade_id != x.trade_id || t.champion != x.champion) {
                    let verb = if x.accept { "accept" } else { "decline" };
                    self.notify(cx, format!("Will {verb} swap request for {} in {} seconds", name_with_id(x.champion), secs(x.delay_ms)));
                }
                self.trade_task = Some(TradeTask { accept: x.accept, trade_id: x.trade_id, champion: x.champion, fire: after(cx.now, x.delay_ms) });
            }
        }
    }

    /// Sends the requests whose deadline passed.
    fn fire(&mut self, cx: &Cx) {
        let now = cx.now;
        if let Some(t) = self.ban_task.filter(|t| t.fire <= now) {
            self.ban_task = None;
            let body = serde_json::json!({"type": "ban", "championId": t.champion, "completed": t.completed});
            match patch_action(cx.api, t.action_id, &body) {
                Ok(()) => {
                    self.ban_sent = Some((t.champion, Instant::now()));
                    self.ban_done = Some((t.action_id, t.champion, t.completed, Instant::now()));
                    self.ban_fail = None;
                }
                Err(e) => {
                    // Counted per action and champion: a task re-armed by an
                    // unrelated event must not restart the count.
                    let n = self.ban_fail.filter(|f| f.0 == t.action_id && f.1 == t.champion).map_or(1, |f| f.2 + 1);
                    self.ban_fail = Some((t.action_id, t.champion, n));
                    if n <= RETRIES {
                        // The client can refuse while the turn is starting.
                        self.ban_task = Some(t.retry(now));
                    } else {
                        // Refused for good (banned or wanted by someone else
                        // meanwhile): move on to the next champion of the list.
                        super::state::log::warn(&format!("auto ban: {} refused ({e}), trying the next one", name_with_id(t.champion)));
                        self.notify(cx, format!("Failed to auto ban champion, target champion {}: {e}", name_with_id(t.champion)));
                        self.ban_refused.push((t.action_id, t.champion));
                        self.ban_ctx = None;
                        self.force = true;
                    }
                }
            }
        }
        if let Some(t) = self.pick_task.filter(|t| t.fire <= now) {
            self.pick_task = None;
            let body = if t.intent {
                serde_json::json!({"championId": t.champion})
            } else {
                serde_json::json!({"type": "pick", "championId": t.champion, "completed": t.completed})
            };
            match patch_action(cx.api, t.action_id, &body) {
                Ok(()) => {
                    self.pick_sent = Some((t.champion, Instant::now()));
                    // Intents too: the hover the app put there is not the player's.
                    self.pick_done = Some((t.action_id, t.champion));
                }
                Err(_) if t.failures < RETRIES => self.pick_task = Some(t.retry(now)),
                Err(e) => {
                    let what = if t.intent { "intent" } else { "pick" };
                    self.notify(cx, format!("Failed to auto {what} champion, target champion {}: {e}", name_with_id(t.champion)));
                }
            }
        }
        if let Some(t) = self.bench_task.filter(|t| t.fire <= now) {
            self.bench_task = None;
            if let Err(e) = cx.api.post(&format!("/lol-champ-select/v1/session/bench/swap/{}", t.champion), None) {
                super::state::log::warn(&format!("bench swap {}: {e}", t.champion));
            }
        }
        if let Some(t) = self.trade_task.filter(|t| t.fire <= now) {
            self.trade_task = None;
            // Answered: never answer the same request twice.
            self.trade_at = None;
            let verb = if t.accept { "accept" } else { "decline" };
            if let Err(e) = cx.api.post(&format!("/lol-champ-select/v1/session/champion-swaps/{}/{verb}", t.trade_id), None) {
                super::state::log::warn(&format!("trade {verb} {}: {e}", t.trade_id));
            }
        }
    }

    /// Planned actions, soonest first.
    fn pending(&self) -> Vec<Pending> {
        let mut out = Vec::new();
        if let Some(t) = self.ban_task {
            let kind = if t.completed { PendingKind::LockBan } else { PendingKind::ShowBan };
            out.push(Pending { kind, champion: t.champion, fire_at: t.fire });
        }
        if let Some(t) = self.pick_task {
            let kind = match (t.intent, t.completed) {
                (true, _) => PendingKind::Intent,
                (false, true) => PendingKind::LockPick,
                (false, false) => PendingKind::ShowPick,
            };
            out.push(Pending { kind, champion: t.champion, fire_at: t.fire });
        }
        if let Some(t) = self.bench_task {
            out.push(Pending { kind: PendingKind::BenchSwap, champion: t.champion, fire_at: t.fire });
        }
        if let Some(t) = self.trade_task {
            let kind = if t.accept { PendingKind::AcceptTrade } else { PendingKind::DeclineTrade };
            out.push(Pending { kind, champion: t.champion, fire_at: t.fire });
        }
        out.sort_by_key(|p| p.fire_at);
        out
    }

    /// Publishes the status of an evaluation.
    fn publish(&self, d: &Derived) {
        let st = Status {
            in_champ_select: true,
            group: d.group.map(|g| g.id),
            temporarily_disabled: DISABLED.load(Ordering::Relaxed),
            position: d.position.clone(),
            pending: self.pending(),
            expected_picks: d.expected_picks.clone().unwrap_or_default(),
            expected_bans: d.expected_bans.clone().unwrap_or_default(),
        };
        *status_cell().lock().unwrap() = st;
        super::repaint();
    }

    /// Refreshes only the planned actions of the status (after firing).
    fn publish_pending(&self) {
        let pending = self.pending();
        let mut st = status_cell().lock().unwrap();
        if st.pending != pending {
            st.pending = pending;
            super::repaint();
        }
    }
}

/// Patches a champion-select action.
fn patch_action(api: &Lcu, id: i64, body: &serde_json::Value) -> api::Result<()> {
    api.patch(&format!("/lol-champ-select/v1/session/actions/{id}"), body).map(|_| ())
}

/// Seconds with one decimal for the notices (never negative).
fn secs(ms: f64) -> String {
    format!("{:.1}", ms.max(0.0) / 1000.0)
}

impl Feature for Select {
    fn on_connect(&mut self, cx: &Cx) {
        self.trade_prev = None;
        self.track_trade(cx.st, cx.now);
        self.last_cfg = Some(cx.cfg.select.clone());
        self.last_disabled = DISABLED.load(Ordering::Relaxed);
        self.evaluate(cx);
        self.flush(cx);
    }

    fn on_event(&mut self, cx: &Cx, ev: &Event) {
        if ev.uri == "/lol-champ-select/v1/ongoing-champion-swap" {
            self.track_trade(cx.st, cx.now);
        }
        if relevant(&ev.uri) {
            self.evaluate(cx);
            self.flush(cx);
        }
    }

    fn tick(&mut self, cx: &Cx) {
        // Settings or pause changed: decide again (events alone would miss it).
        let disabled = DISABLED.load(Ordering::Relaxed);
        if self.last_cfg.as_ref() != Some(&cx.cfg.select) || disabled != self.last_disabled || std::mem::take(&mut self.force) {
            self.last_cfg = Some(cx.cfg.select.clone());
            self.last_disabled = disabled;
            self.evaluate(cx);
        }
        if self.in_cs {
            self.fire(cx);
            self.flush(cx);
            self.publish_pending();
        }
    }

    fn on_disconnect(&mut self) {
        self.reset();
    }
}

