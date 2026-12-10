//! Game flow automation: accept matches, honor, play again, reconnect,
//! matchmaking, leader transfer, lobby invitations, scheduled friend invites
//! and the ARAM team-side notice.
//!
//! Ported from League Akari (MIT), `auto-gameflow` shard, with its known bugs
//! fixed:
//! - the honor strategy is honoured (Akari ignored it) and a ballot is only
//!   handled once per game;
//! - the "waiting for invitees" and "insufficient members" matchmaking states
//!   cancel the countdown with their own notice (Akari kept counting down);
//! - the leader to promote is picked uniformly (Akari never picked the last
//!   member);
//! - "decline when away" really declines invitations (Akari only skipped them).
//!
//! Everything runs on the `lcu` thread through [`Feature`]. The UI reads the
//! runtime [`status`] and talks back through [`cancel_auto_accept`],
//! [`cancel_matchmaking`] and [`set_friends_to_invite`], which only set
//! shared flags that [`Gameflow::tick`] reads.

use super::state::{b, i, s};
use crate::i18n::{trf, trk};
use super::ws::{Event, Kind};
use super::{Cx, Feature};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

// ---------------------------------------------------------------- Settings

/// Who gets the honor votes at the end of a game.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
#[serde(rename_all = "kebab-case")]
pub enum HonorStrategy {
    /// Party members first, then the other teammates with the votes left.
    #[default]
    PreferLobbyMember,
    /// Party members only.
    OnlyLobbyMember,
    /// Any teammate.
    AllMember,
    /// Teammates first (party first), then opponents with the votes left.
    AllMemberIncludingOpponent,
    /// Nobody: the ballot is submitted empty so the game flow goes on.
    OptOut,
}

impl HonorStrategy {
    /// Every strategy with its UI label.
    pub const ALL: [(HonorStrategy, &'static str); 5] = [
        (HonorStrategy::PreferLobbyMember, trk("Party first, then teammates")),
        (HonorStrategy::OnlyLobbyMember, trk("Party members only")),
        (HonorStrategy::AllMember, trk("Any teammate")),
        (HonorStrategy::AllMemberIncludingOpponent, trk("Any player, opponents included")),
        (HonorStrategy::OptOut, trk("Nobody (skip the vote)")),
    ];
}

/// When auto matchmaking stops a long search to start it again.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
#[serde(rename_all = "kebab-case")]
pub enum Rematch {
    /// Never stop the search.
    #[default]
    Never,
    /// Stop after a fixed time in queue ([`Config::rematch_after_s`]).
    FixedDuration,
    /// Stop once the time in queue exceeds the client's estimate.
    EstimatedDuration,
}

impl Rematch {
    /// Every strategy with its UI label.
    pub const ALL: [(Rematch, &'static str); 3] =
        [(Rematch::Never, trk("Never")), (Rematch::FixedDuration, trk("After a fixed time")), (Rematch::EstimatedDuration, trk("Past the estimated time"))];
}

/// What to do with a lobby invitation of a given queue type.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
#[serde(rename_all = "kebab-case")]
pub enum InviteAction {
    /// Join the lobby.
    Accept,
    /// Decline the invitation.
    Decline,
    /// Leave it to the user.
    #[default]
    Ignore,
}

/// Key of [`Config::invitation_strategies`] used when the queue type has no
/// entry of its own.
pub const DEFAULT_INVITE_KEY: &str = "<DEFAULT>";

/// Invitation queue types the UI offers (`gameConfig.inviteGameType`), with labels
/// (`trk` keys: translate them with `tr` where they are drawn).
pub const INVITE_TYPES: [(&str, &str); 12] = [
    (DEFAULT_INVITE_KEY, trk("Any other queue")),
    ("RANKED_SOLO_5x5", trk("Ranked Solo/Duo")),
    ("RANKED_FLEX_SR", trk("Ranked Flex")),
    ("NORMAL", trk("Normal (Summoner's Rift)")),
    ("ARAM_UNRANKED_5x5", "ARAM"),
    ("KIWI", trk("ARAM: Mayhem")),
    ("CHERRY", trk("Arena")),
    ("URF", "URF"),
    ("NORMAL_TFT", "TFT"),
    ("RANKED_TFT", trk("TFT Ranked")),
    ("RANKED_TFT_TURBO", trk("TFT Hyper Roll")),
    ("RANKED_TFT_DOUBLE_UP", trk("TFT Double Up")),
];

/// UI label of an invitation queue type (the raw key when unknown); an
/// English `trk` key, to pass to `tr`.
pub fn invite_type_label(key: &str) -> &str {
    INVITE_TYPES.iter().find(|e| e.0 == key).map(|e| e.1).unwrap_or(key)
}

/// Settings of this feature (defaults from Akari).
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(default)]
pub struct Config {
    /// Accept the match when one is found.
    pub auto_accept: bool,
    /// Seconds to wait before accepting (0..=10).
    pub accept_delay_s: u32,
    /// Hand out the honor votes at the end of the game.
    pub auto_honor: bool,
    /// Who receives the honor votes.
    pub honor_strategy: HonorStrategy,
    /// Go back to the lobby after the game.
    pub play_again: bool,
    /// Reconnect to a game in progress after a crash or disconnect.
    pub auto_reconnect: bool,
    /// Start the queue when the lobby can start.
    pub auto_matchmaking: bool,
    /// Minimum party size before auto matchmaking starts.
    pub min_members: u32,
    /// Countdown before the queue starts, in seconds.
    pub matchmaking_delay_s: u32,
    /// Do not start while invitations are still pending.
    pub wait_for_invitees: bool,
    /// When to stop a long search (it then restarts by itself).
    pub rematch: Rematch,
    /// Time in queue after which the search restarts with [`Rematch::FixedDuration`], in seconds.
    pub rematch_after_s: u32,
    /// Give the party leadership away when Lookout's player becomes leader.
    pub skip_leader: bool,
    /// Accept or decline lobby invitations according to [`Config::invitation_strategies`].
    pub auto_invitations: bool,
    /// Decline every invitation while the chat status is Away.
    pub decline_when_away: bool,
    /// Action per invitation queue type (`inviteGameType` or [`DEFAULT_INVITE_KEY`]).
    pub invitation_strategies: BTreeMap<String, InviteAction>,
    /// Tell which side (blue/red) the team plays on in ARAM champion select.
    pub aram_side: bool,
    /// Post the ARAM side message so the whole team sees it (otherwise only the player does).
    pub aram_side_visible: bool,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            auto_accept: false,
            accept_delay_s: 0,
            auto_honor: false,
            honor_strategy: HonorStrategy::PreferLobbyMember,
            play_again: false,
            auto_reconnect: false,
            auto_matchmaking: false,
            min_members: 1,
            matchmaking_delay_s: 5,
            wait_for_invitees: true,
            rematch: Rematch::Never,
            rematch_after_s: 300,
            skip_leader: false,
            auto_invitations: false,
            decline_when_away: false,
            invitation_strategies: BTreeMap::new(),
            aram_side: false,
            aram_side_visible: false,
        }
    }
}

// ---------------------------------------------------------------- Shared with the UI

/// Whether auto matchmaking could start the queue right now, and if not why.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MmStatus {
    /// No lobby, a custom game, or the player is not in the member list.
    Unavailable,
    /// Someone else leads the party.
    NotLeader,
    /// A queue-dodge or leaver penalty is running.
    Penalty,
    /// Invitations are still pending (and the setting says to wait).
    WaitingInvitees,
    /// Fewer members than [`Config::min_members`].
    InsufficientMembers,
    /// The queue can start.
    CanStart,
    /// The client refuses to start (missing positions, already searching...).
    CannotStart,
}

impl MmStatus {
    /// Short UI description (a `trk` key, to pass to `tr`).
    pub fn label(self) -> &'static str {
        match self {
            MmStatus::Unavailable => trk("Not in a lobby"),
            MmStatus::NotLeader => trk("You are not the party leader"),
            MmStatus::Penalty => trk("Waiting for the queue penalty"),
            MmStatus::WaitingInvitees => trk("Waiting for invitees"),
            MmStatus::InsufficientMembers => trk("Not enough members"),
            MmStatus::CanStart => trk("Ready to queue"),
            MmStatus::CannotStart => trk("The lobby cannot queue yet"),
        }
    }
}

/// Runtime state the UI shows (published at every tick).
#[derive(Clone, Copy, Default, Debug)]
pub struct Status {
    /// When the pending ready check will be accepted.
    pub accept_at: Option<Instant>,
    /// When auto matchmaking will start the queue.
    pub search_at: Option<Instant>,
    /// When the game will be rejoined.
    pub reconnect_at: Option<Instant>,
    /// When the client will go back to the lobby.
    pub play_again_at: Option<Instant>,
    /// Matchmaking status while auto matchmaking is on.
    pub activity: Option<MmStatus>,
}

/// Published runtime status.
static STATUS: Mutex<Status> = Mutex::new(Status { accept_at: None, search_at: None, reconnect_at: None, play_again_at: None, activity: None });
/// Set by the UI to drop the pending auto-accept.
static CANCEL_ACCEPT: AtomicBool = AtomicBool::new(false);
/// Set by the UI to stop the matchmaking countdown.
static CANCEL_MM: AtomicBool = AtomicBool::new(false);
/// PUUIDs of the friends to invite as soon as they are available.
static FRIENDS: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// The friend list changed: check who is already available.
static FRIENDS_CHECK: AtomicBool = AtomicBool::new(false);

/// Latest runtime status, for the UI.
pub fn status() -> Status {
    *STATUS.lock().unwrap()
}

/// Drops the pending auto-accept (until the next ready check).
pub fn cancel_auto_accept() {
    CANCEL_ACCEPT.store(true, Ordering::Relaxed);
}

/// Stops the matchmaking countdown (until the lobby status changes).
pub fn cancel_matchmaking() {
    CANCEL_MM.store(true, Ordering::Relaxed);
}

/// Friends (by PUUID) to invite to the lobby once each becomes available.
/// One-shot: a friend leaves the list once invited, and the list is cleared
/// when the lobby closes.
pub fn set_friends_to_invite(puuids: Vec<String>) {
    *FRIENDS.lock().unwrap() = puuids;
    FRIENDS_CHECK.store(true, Ordering::Relaxed);
    super::repaint();
}

/// Friends (PUUIDs) still waiting to be invited.
pub fn friends_to_invite() -> Vec<String> {
    FRIENDS.lock().unwrap().clone()
}

// ---------------------------------------------------------------- Pure decision logic

/// Small xorshift generator: enough for picking players, and it keeps the
/// picks testable with a fixed seed (no extra dependency).
pub struct Rng(u64);

impl Rng {
    /// Generator with a fixed seed (tests).
    pub fn new(seed: u64) -> Rng {
        Rng(seed | 1)
    }

    /// Generator seeded from the clock.
    pub fn from_time() -> Rng {
        let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(0x9E37_79B9);
        Rng::new(n)
    }

    /// Uniform index in `0..n` (`n > 0`).
    pub fn below(&mut self, n: usize) -> usize {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        (x.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 11) as usize % n.max(1)
    }

    /// Takes up to `n` items of `from` uniformly at random, without replacement.
    pub fn pick(&mut self, mut from: Vec<String>, n: usize) -> Vec<String> {
        let mut out = Vec::new();
        while out.len() < n && !from.is_empty() {
            let k = self.below(from.len());
            out.push(from.swap_remove(k));
        }
        out
    }
}

/// PUUIDs of the human players of a ballot list (`eligibleAllies` / `eligibleOpponents`).
fn ballot_players(ballot: &Value, key: &str) -> Vec<String> {
    ballot
        .get(key)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|p| !b(p, "botPlayer"))
        .map(|p| s(p, "puuid").to_string())
        .filter(|p| !p.is_empty())
        .collect()
}

/// Chooses who to honor. `lobby` = PUUIDs of the party (end-of-game status).
pub fn pick_honors(strategy: HonorStrategy, ballot: &Value, lobby: &HashSet<String>, rng: &mut Rng) -> Vec<String> {
    let votes = ballot.pointer("/votePool/votes").and_then(Value::as_u64).unwrap_or(0) as usize;
    let allies = ballot_players(ballot, "eligibleAllies");
    let opponents = ballot_players(ballot, "eligibleOpponents");
    let (party, others): (Vec<String>, Vec<String>) = allies.into_iter().partition(|p| lobby.contains(p));
    // Pools in order of preference; each one only fills the votes left.
    let pools: Vec<Vec<String>> = match strategy {
        HonorStrategy::OptOut => vec![],
        HonorStrategy::OnlyLobbyMember => vec![party],
        HonorStrategy::PreferLobbyMember => vec![party, others],
        HonorStrategy::AllMember => vec![party.into_iter().chain(others).collect()],
        HonorStrategy::AllMemberIncludingOpponent => vec![party, others, opponents],
    };
    let mut chosen = Vec::new();
    for pool in pools {
        let pool: Vec<String> = pool.into_iter().filter(|p| !chosen.contains(p)).collect();
        let left = votes.saturating_sub(chosen.len());
        chosen.extend(rng.pick(pool, left));
    }
    chosen
}

/// Matchmaking status of the lobby (see [`MmStatus`]), checked in Akari's order.
pub fn mm_status(lobby: Option<&Value>, custom: bool, me: &str, search: Option<&Value>, wait_invitees: bool, min_members: u32) -> MmStatus {
    let Some(lobby) = lobby else { return MmStatus::Unavailable };
    if custom || lobby.pointer("/gameConfig/isCustom").and_then(Value::as_bool).unwrap_or(false) {
        return MmStatus::Unavailable;
    }
    let members = lobby.get("members").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]);
    let Some(self_member) = members.iter().find(|m| !me.is_empty() && s(m, "puuid") == me) else {
        return MmStatus::Unavailable;
    };
    if !b(self_member, "isLeader") {
        return MmStatus::NotLeader;
    }
    let penalty = search
        .and_then(|s| s.get("errors"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|e| e.get("penaltyTimeRemaining").and_then(Value::as_f64))
        .fold(0.0_f64, f64::max);
    if penalty > 0.0 {
        return MmStatus::Penalty;
    }
    if wait_invitees && lobby.get("invitations").and_then(Value::as_array).into_iter().flatten().any(|v| s(v, "state") == "Pending") {
        return MmStatus::WaitingInvitees;
    }
    if (members.len() as u32) < min_members {
        return MmStatus::InsufficientMembers;
    }
    if b(lobby, "canStartActivity") {
        MmStatus::CanStart
    } else {
        MmStatus::CannotStart
    }
}

/// Lobby-chat notice when the countdown is cancelled because of `why`
/// (`None` = an ordinary cancel).
pub fn cancel_notice(why: Option<MmStatus>, min_members: u32) -> String {
    match why {
        Some(MmStatus::NotLeader) => "Auto matchmaking canceled: you are not the party leader".into(),
        Some(MmStatus::Penalty) => "Auto matchmaking canceled: waiting for the queue penalty".into(),
        Some(MmStatus::WaitingInvitees) => "Auto matchmaking canceled: waiting for invitees".into(),
        Some(MmStatus::InsufficientMembers) => format!("Auto matchmaking canceled: the party needs {min_members} members"),
        _ => "Auto matchmaking canceled".into(),
    }
}

/// True when a running search should be stopped (to start it again).
/// `penalty` = the low-priority penalty recorded when the search started,
/// which counts in `timeInQueue` but is not real search time.
pub fn should_stop_search(strategy: Rematch, fixed_s: u32, search: &Value, penalty: f64) -> bool {
    if strategy == Rematch::Never || s(search, "searchState") != "Searching" || !b(search, "isCurrentlyInQueue") {
        return false;
    }
    let waited = search.get("timeInQueue").and_then(Value::as_f64).unwrap_or(0.0) - penalty;
    match strategy {
        Rematch::FixedDuration => waited >= fixed_s as f64,
        Rematch::EstimatedDuration => {
            let est = search.get("estimatedQueueTime").and_then(Value::as_f64).unwrap_or(0.0);
            est > 0.0 && waited >= est
        }
        Rematch::Never => false,
    }
}

/// What skip-leader looks at: whether the player leads, and the summoner ids
/// of the other non-spectator members, ready ones first.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct LeaderView {
    pub is_leader: bool,
    pub ready: Vec<i64>,
    pub not_ready: Vec<i64>,
}

/// Builds the [`LeaderView`] of a lobby.
pub fn leader_view(lobby: &Value) -> LeaderView {
    let local = lobby.get("localMember").cloned().unwrap_or(Value::Null);
    let me = i(&local, "summonerId");
    let mut v = LeaderView { is_leader: b(&local, "isLeader"), ..Default::default() };
    for m in lobby.get("members").and_then(Value::as_array).into_iter().flatten() {
        let id = i(m, "summonerId");
        if id == 0 || id == me || b(m, "isSpectator") {
            continue;
        }
        if b(m, "ready") {
            v.ready.push(id);
        } else {
            v.not_ready.push(id);
        }
    }
    v
}

/// Member to promote: uniform among the ready ones, else among the others.
pub fn skip_leader_target(v: &LeaderView, rng: &mut Rng) -> Option<i64> {
    let pool = if v.ready.is_empty() { &v.not_ready } else { &v.ready };
    (!pool.is_empty()).then(|| pool[rng.below(pool.len())])
}

/// Invitations to act on, with the action. Only pending invitations the
/// player can accept count. When away and `decline_when_away`, every one is
/// declined; otherwise only the most decisive one (accept, then decline) is
/// handled, as joining a lobby makes the others moot.
pub fn choose_invitations(invites: &Value, strategies: &BTreeMap<String, InviteAction>, decline_away: bool) -> Vec<(String, InviteAction)> {
    let pending: Vec<&Value> = invites
        .as_array()
        .into_iter()
        .flatten()
        .filter(|v| s(v, "state") == "Pending" && b(v, "canAcceptInvitation") && !s(v, "invitationId").is_empty())
        .collect();
    if decline_away {
        return pending.iter().map(|v| (s(v, "invitationId").to_string(), InviteAction::Decline)).collect();
    }
    let rank = |a: InviteAction| match a {
        InviteAction::Accept => 0,
        InviteAction::Decline => 1,
        InviteAction::Ignore => 2,
    };
    pending
        .iter()
        .map(|v| {
            let kind = v.pointer("/gameConfig/inviteGameType").and_then(Value::as_str).unwrap_or("");
            let action = strategies.get(kind).or_else(|| strategies.get(DEFAULT_INVITE_KEY)).copied().unwrap_or(InviteAction::Ignore);
            (s(v, "invitationId").to_string(), action)
        })
        .min_by_key(|(_, a)| rank(*a))
        .filter(|(_, a)| *a != InviteAction::Ignore)
        .into_iter()
        .collect()
}

/// Team (1 = blue, 2 = red) of the player in an ARAM-like champion select
/// (with a bench), or `None`.
pub fn aram_team(champ_select: &Value, map_mode: &str) -> Option<i64> {
    if !b(champ_select, "benchEnabled") || !matches!(map_mode, "ARAM" | "KIWI") {
        return None;
    }
    let cell = i(champ_select, "localPlayerCellId");
    let team = champ_select
        .get("myTeam")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|m| i(m, "cellId") == cell)
        .map(|m| i(m, "team"))?;
    matches!(team, 1 | 2).then_some(team)
}

/// Text of the ARAM side message.
pub fn aram_side_text(team: i64) -> &'static str {
    if team == 1 {
        "Your team is on the 🟦 blue side (↙️ bottom left)"
    } else {
        "Your team is on the 🟥 red side (↗️ top right)"
    }
}

// ---------------------------------------------------------------- Runtime

/// Attempts at submitting the honor ballot before giving up on a game.
const HONOR_TRIES: u32 = 4;

/// Delay before going back to the lobby, by phase (`None`: not a play-again phase).
fn play_again_delay(phase: &str) -> Option<Duration> {
    match phase {
        "WaitingForStats" => Some(Duration::from_millis(10_000)),
        // Fallback for modes that never show a ballot.
        "PreEndOfGame" => Some(Duration::from_millis(3_250)),
        "EndOfGame" => Some(Duration::from_millis(1_575)),
        _ => None,
    }
}

/// Runtime of this feature on the connection thread.
#[derive(Default)]
pub struct Gameflow {
    /// Phase and enabled flags seen at the previous tick, to react on changes.
    last_accept_key: Option<(String, bool)>,
    last_play_key: Option<(String, bool)>,
    last_reconnect_key: Option<(String, bool)>,
    /// Pending timers.
    accept_at: Option<Instant>,
    play_again_at: Option<Instant>,
    reconnect_at: Option<Instant>,
    /// A reconnect attempt failed in the current Reconnect phase (the error
    /// is shown once, retries stay silent).
    reconnect_failed: bool,
    /// Game whose ballot was already handled ("done for gameId" guard).
    honored_game: Option<i64>,
    /// Failed ballot submissions so far: (game id, failures, next try).
    honor_retry: Option<(i64, u32, Instant)>,
    /// Game id of the last ballot seen, to cancel play-again once per ballot.
    last_ballot_game: Option<i64>,
    /// Last matchmaking status (`None` = feature off), to react on changes.
    mm_last: Option<Option<MmStatus>>,
    /// When the queue starts (countdown running).
    search_at: Option<Instant>,
    /// Last countdown notice.
    last_notice: Option<Instant>,
    /// Low-priority penalty of the current search (`None` = no search).
    search_penalty: Option<f64>,
    /// Last time a search was stopped by the rematch rule (avoid repeats).
    last_stop: Option<Instant>,
    /// Last skip-leader input, with the enabled flag.
    last_leader: Option<(bool, LeaderView)>,
    /// Invitations already handled (or deliberately left alone).
    handled_invites: HashSet<String>,
    /// A lobby existed at the previous tick (friend list is cleared when it closes).
    had_lobby: bool,
    /// ARAM side message already sent for (conversation, team).
    aram_sent: Option<(String, i64)>,
}

impl Gameflow {
    /// Cancels the matchmaking countdown; tells the lobby chat if it was running.
    fn mm_cancel(&mut self, cx: &Cx, why: Option<MmStatus>) {
        if self.search_at.take().is_some() {
            cx.notice("customGame", &cancel_notice(why, cx.cfg.gameflow.min_members));
        }
        self.last_notice = None;
    }

    /// Notice with the seconds left before the queue starts.
    fn mm_countdown(&mut self, cx: &Cx, at: Instant) {
        let left = at.saturating_duration_since(cx.now).as_secs_f32().round() as u64;
        cx.notice("customGame", &format!("Auto matchmaking in {left} s"));
        self.last_notice = Some(cx.now);
    }

    /// Auto-accept: arm on ReadyCheck, fire when due, cancel on any change.
    fn tick_accept(&mut self, cx: &Cx) {
        let cfg = &cx.cfg.gameflow;
        let key = (cx.st.phase().to_string(), cfg.auto_accept);
        if self.last_accept_key.as_ref() != Some(&key) {
            self.accept_at = (key.0 == "ReadyCheck" && key.1).then(|| cx.now + Duration::from_secs(cfg.accept_delay_s.min(10) as u64));
            self.last_accept_key = Some(key);
        }
        if CANCEL_ACCEPT.swap(false, Ordering::Relaxed) {
            self.accept_at = None;
        }
        if self.accept_at.is_some_and(|t| cx.now >= t) {
            self.accept_at = None;
            if let Err(e) = cx.api.post("/lol-matchmaking/v1/ready-check/accept", None) {
                super::toast(true, trf("Auto accept failed: {e}", &[("e", &e)]));
            }
        }
    }

    /// Play again: one restartable timer per end-of-game phase.
    fn tick_play_again(&mut self, cx: &Cx) {
        let key = (cx.st.phase().to_string(), cx.cfg.gameflow.play_again);
        if self.last_play_key.as_ref() != Some(&key) {
            self.play_again_at = if key.1 { play_again_delay(&key.0).map(|d| cx.now + d) } else { None };
            self.last_play_key = Some(key);
        }
        // A ballot means the honor screen is up: wait for it (EndOfGame
        // schedules play-again again once it is submitted).
        let ballot_game = cx.st.get("/lol-honor-v2/v1/ballot").map(|v| i(v, "gameId")).filter(|g| *g != 0);
        if ballot_game != self.last_ballot_game {
            if ballot_game.is_some() {
                self.play_again_at = None;
            }
            self.last_ballot_game = ballot_game;
        }
        if self.play_again_at.is_some_and(|t| cx.now >= t) {
            self.play_again_at = None;
            // The honor screen of this game is still up (its ballot arrived before
            // the phase changed, so the edge above was missed): leave it to the
            // player, EndOfGame schedules play-again again.
            let this_game = cx.st.gameflow().and_then(|g| g.pointer("/gameData/gameId")).and_then(Value::as_i64);
            if cx.st.phase() == "PreEndOfGame" && ballot_game.is_some() && ballot_game == this_game && self.honored_game != ballot_game {
                return;
            }
            if let Err(e) = cx.api.post("/lol-lobby/v2/play-again", None) {
                super::state::log::warn(&format!("play again: {e}"));
            }
        }
    }

    /// Auto reconnect, 10 s after entering the Reconnect phase.
    fn tick_reconnect(&mut self, cx: &Cx) {
        let key = (cx.st.phase().to_string(), cx.cfg.gameflow.auto_reconnect);
        if self.last_reconnect_key.as_ref() != Some(&key) {
            self.reconnect_at = (key.0 == "Reconnect" && key.1).then(|| cx.now + Duration::from_secs(10));
            self.reconnect_failed = false;
            self.last_reconnect_key = Some(key);
        }
        if self.reconnect_at.is_some_and(|t| cx.now >= t) {
            self.reconnect_at = None;
            if let Err(e) = cx.api.post("/lol-gameflow/v1/reconnect", None) {
                // The game server is often not ready yet: the phase stays
                // Reconnect (the key does not change), so try again later.
                // Only the first failure is shown.
                self.reconnect_at = Some(cx.now + Duration::from_secs(10));
                if !std::mem::replace(&mut self.reconnect_failed, true) {
                    super::toast(true, trf("Auto reconnect failed: {e}", &[("e", &e)]));
                }
            }
        }
    }

    /// Auto honor, once per game.
    fn tick_honor(&mut self, cx: &Cx) {
        let cfg = &cx.cfg.gameflow;
        let Some(ballot) = cx.st.get("/lol-honor-v2/v1/ballot") else { return };
        let game = i(ballot, "gameId");
        if !cfg.auto_honor || game == 0 || self.honored_game == Some(game) {
            return;
        }
        let failures = match self.honor_retry {
            Some((g, _, at)) if g == game && cx.now < at => return,
            Some((g, n, _)) if g == game => n,
            _ => 0,
        };
        // Votes are cast on the first attempt only (a retry would pick other
        // players). A failed vote must not keep the ballot from being
        // submitted: until it is, the player stays on the honor screen and
        // play-again waits for it.
        if failures == 0 {
            let lobby: HashSet<String> = match cx.api.get("/lol-lobby/v2/party/eog-status") {
                Ok(v) => ["eogPlayers", "leftPlayers", "readyPlayers"]
                    .iter()
                    .flat_map(|k| v.get(*k).and_then(Value::as_array).cloned().unwrap_or_default())
                    .filter_map(|p| p.as_str().map(str::to_string))
                    .collect(),
                Err(_) => HashSet::new(),
            };
            for p in pick_honors(cfg.honor_strategy, ballot, &lobby, &mut Rng::from_time()) {
                if let Err(e) = cx.api.post("/lol-honor/v1/honor", Some(&json!({"honorType": "HEART", "recipientPuuid": p}))) {
                    super::state::log::warn(&format!("honor vote: {e}"));
                }
            }
        }
        match cx.api.post("/lol-honor/v1/ballot", None) {
            Ok(_) => {
                self.honored_game = Some(game);
                self.honor_retry = None;
            }
            Err(e) => {
                let failures = failures + 1;
                if failures >= HONOR_TRIES {
                    // Give up on this game: the player submits it by hand.
                    self.honored_game = Some(game);
                    self.honor_retry = None;
                    super::toast(true, trf("Auto honor failed: {e}", &[("e", &e)]));
                } else {
                    super::state::log::warn(&format!("honor ballot: {e}"));
                    self.honor_retry = Some((game, failures, cx.now + Duration::from_secs(2 * failures as u64)));
                }
            }
        }
    }

    /// Auto matchmaking: status machine, countdown, rematch.
    fn tick_matchmaking(&mut self, cx: &Cx) {
        let cfg = &cx.cfg.gameflow;
        let search = cx.st.get("/lol-matchmaking/v1/search");
        let custom = cx.st.gameflow().and_then(|g| g.pointer("/gameData/isCustomGame")).and_then(Value::as_bool).unwrap_or(false);
        let status =
            cfg.auto_matchmaking.then(|| mm_status(cx.st.lobby(), custom, cx.st.my_puuid(), search, cfg.wait_for_invitees, cfg.min_members));
        if self.mm_last != Some(status) {
            self.mm_last = Some(status);
            match status {
                Some(MmStatus::CanStart) => {
                    let at = cx.now + Duration::from_secs(cfg.matchmaking_delay_s as u64);
                    self.search_at = Some(at);
                    self.mm_countdown(cx, at);
                }
                None | Some(MmStatus::Unavailable | MmStatus::CannotStart) => self.mm_cancel(cx, None),
                Some(other) => self.mm_cancel(cx, Some(other)),
            }
        }
        if CANCEL_MM.swap(false, Ordering::Relaxed) {
            self.mm_cancel(cx, None);
        }
        if let Some(at) = self.search_at {
            if cx.now >= at {
                self.search_at = None;
                self.last_notice = None;
                if let Err(e) = cx.api.post("/lol-lobby/v2/lobby/matchmaking/search", None) {
                    super::toast(true, trf("Auto matchmaking could not start: {e}", &[("e", &e)]));
                }
            } else if self.last_notice.map_or(true, |t| cx.now.duration_since(t) >= Duration::from_secs(1)) {
                self.mm_countdown(cx, at);
            }
        }
        // Rematch: stop a search that lasts too long (auto matchmaking then
        // starts it again, which works as a re-queue).
        match search {
            None => self.search_penalty = None,
            Some(sr) => {
                let penalty = *self
                    .search_penalty
                    .get_or_insert_with(|| sr.pointer("/lowPriorityData/penaltyTime").and_then(Value::as_f64).unwrap_or(0.0));
                let recent = self.last_stop.is_some_and(|t| cx.now.duration_since(t) < Duration::from_secs(3));
                if !recent && should_stop_search(cfg.rematch, cfg.rematch_after_s.max(30), sr, penalty) {
                    self.last_stop = Some(cx.now);
                    if let Err(e) = cx.api.delete("/lol-lobby/v2/lobby/matchmaking/search") {
                        super::state::log::warn(&format!("stop search: {e}"));
                    }
                }
            }
        }
    }

    /// Skip leader: promote someone else when the player becomes leader.
    fn tick_skip_leader(&mut self, cx: &Cx) {
        let enabled = cx.cfg.gameflow.skip_leader;
        let view = cx.st.lobby().map(leader_view).unwrap_or_default();
        let key = (enabled, view);
        if self.last_leader.as_ref() == Some(&key) {
            return;
        }
        let (enabled, view) = key.clone();
        self.last_leader = Some(key);
        if !enabled || !view.is_leader {
            return;
        }
        if let Some(target) = skip_leader_target(&view, &mut Rng::from_time()) {
            cx.notice("customGame", "Passing the party leadership on");
            if let Err(e) = cx.api.post(&format!("/lol-lobby/v2/lobby/members/{target}/promote"), None) {
                super::state::log::warn(&format!("promote: {e}"));
            }
        }
    }

    /// Auto-handle invitations (each one at most once).
    fn tick_invitations(&mut self, cx: &Cx) {
        let cfg = &cx.cfg.gameflow;
        let invites = cx.st.get("/lol-lobby/v2/received-invitations").cloned().unwrap_or(Value::Null);
        let ids: HashSet<String> = invites.as_array().into_iter().flatten().map(|v| s(v, "invitationId").to_string()).collect();
        // Forget invitations that are gone so the set does not grow.
        self.handled_invites.retain(|id| ids.contains(id));
        if !cfg.auto_invitations || ids.is_empty() {
            return;
        }
        let away = cx.st.chat_me().is_some_and(|m| s(m, "availability") == "away");
        let fresh: Vec<Value> = invites
            .as_array()
            .into_iter()
            .flatten()
            .filter(|v| !self.handled_invites.contains(s(v, "invitationId")))
            .cloned()
            .collect();
        if fresh.is_empty() {
            return;
        }
        let actions = choose_invitations(&Value::Array(fresh.clone()), &cfg.invitation_strategies, cfg.decline_when_away && away);
        // Every pending invitation seen now counts as handled: the ones not
        // acted on were deliberately left to the user.
        for v in &fresh {
            if s(v, "state") == "Pending" {
                self.handled_invites.insert(s(v, "invitationId").to_string());
            }
        }
        for (id, action) in actions {
            let verb = match action {
                InviteAction::Accept => "accept",
                InviteAction::Decline => "decline",
                InviteAction::Ignore => continue,
            };
            if let Err(e) = cx.api.post(&format!("/lol-lobby/v2/received-invitations/{}/{verb}", super::api::enc(&id)), None) {
                let msg = if action == InviteAction::Accept {
                    trf("Could not accept the invitation: {e}", &[("e", &e)])
                } else {
                    trf("Could not decline the invitation: {e}", &[("e", &e)])
                };
                super::toast(true, msg);
            }
        }
    }

    /// Invites `friend` if it is on the list and can be invited now.
    fn try_invite(&self, cx: &Cx, friend: &Value) {
        let puuid = s(friend, "puuid");
        if puuid.is_empty() || !FRIENDS.lock().unwrap().iter().any(|p| p == puuid) {
            return;
        }
        let Some(lobby) = cx.st.lobby() else { return };
        let member = lobby.get("members").and_then(Value::as_array).into_iter().flatten().any(|m| s(m, "puuid") == puuid);
        if member {
            FRIENDS.lock().unwrap().retain(|p| p != puuid);
            super::repaint();
            return;
        }
        let can_invite = lobby.pointer("/localMember/allowedInviteOthers").and_then(Value::as_bool).unwrap_or(false);
        if s(friend, "availability") != "chat" || !can_invite {
            return;
        }
        let body = json!([{"toSummonerId": i(friend, "summonerId")}]);
        match cx.api.post("/lol-lobby/v2/lobby/invitations", Some(&body)) {
            Ok(_) => cx.notice("customGame", &format!("Invitation sent to {}#{}", s(friend, "gameName"), s(friend, "gameTag"))),
            Err(e) => super::toast(true, trf("Could not invite {name}: {e}", &[("name", &s(friend, "gameName")), ("e", &e)])),
        }
        // One attempt per friend, whatever the outcome.
        FRIENDS.lock().unwrap().retain(|p| p != puuid);
        super::repaint();
    }

    /// Scheduled friend invites: clear with the lobby, check on demand.
    fn tick_friends(&mut self, cx: &Cx) {
        let has_lobby = cx.st.lobby().is_some();
        if self.had_lobby && !has_lobby {
            FRIENDS.lock().unwrap().clear();
            super::repaint();
        }
        self.had_lobby = has_lobby;
        // A new list: invite the friends who are already available.
        // The request is only consumed once there is a lobby to invite to: a list
        // made before the lobby exists is checked as soon as it is created.
        if has_lobby && !FRIENDS.lock().unwrap().is_empty() && FRIENDS_CHECK.swap(false, Ordering::Relaxed) {
            if let Ok(list) = cx.api.get("/lol-chat/v1/friends") {
                for f in list.as_array().into_iter().flatten() {
                    self.try_invite(cx, f);
                }
            }
        }
    }

    /// ARAM team-side message, once per champion select.
    fn tick_aram(&mut self, cx: &Cx) {
        let cfg = &cx.cfg.gameflow;
        let conv = cx.st.conversations.get("championSelect");
        let mode = cx.st.gameflow().and_then(|g| g.pointer("/map/gameMode")).and_then(Value::as_str).unwrap_or("");
        let team = cx.st.champ_select().and_then(|cs| aram_team(cs, mode));
        let key = match (conv, team) {
            (Some(c), Some(t)) if cfg.aram_side => Some((c.clone(), t)),
            _ => None,
        };
        if key.is_none() {
            if conv.is_none() {
                self.aram_sent = None;
            }
            return;
        }
        if self.aram_sent == key {
            return;
        }
        let (conv, team) = key.clone().unwrap();
        self.aram_sent = key;
        let text = aram_side_text(team);
        let res = if cfg.aram_side_visible {
            super::post_chat(cx.api, &conv, text, true)
        } else {
            super::post_chat(cx.api, &conv, &format!("{}{text}", super::CHAT_PREFIX), false)
        };
        if let Err(e) = res {
            super::state::log::warn(&format!("aram side: {e}"));
        }
    }

    /// Publishes the runtime status for the UI.
    fn publish(&self) {
        let st = Status {
            accept_at: self.accept_at,
            search_at: self.search_at,
            reconnect_at: self.reconnect_at,
            play_again_at: self.play_again_at,
            activity: self.mm_last.flatten(),
        };
        let mut g = STATUS.lock().unwrap();
        let changed = g.accept_at != st.accept_at
            || g.search_at != st.search_at
            || g.reconnect_at != st.reconnect_at
            || g.play_again_at != st.play_again_at
            || g.activity != st.activity;
        *g = st;
        drop(g);
        if changed {
            super::repaint();
        }
    }
}

impl Feature for Gameflow {
    fn on_event(&mut self, cx: &Cx, ev: &Event) {
        let uri = ev.uri.as_str();
        // The user answered the ready check by hand: do not accept on top.
        if uri == "/lol-matchmaking/v1/ready-check" && matches!(s(&ev.data, "playerResponse"), "Accepted" | "Declined") {
            self.accept_at = None;
        }
        // Skip the missions celebration screen that blocks play-again.
        if uri == "/lol-pre-end-of-game/v1/currentSequenceEvent"
            && cx.cfg.gameflow.play_again
            && s(&ev.data, "name") == "missions-celebration"
        {
            if let Err(e) = cx.api.post("/lol-pre-end-of-game/v1/complete/missions-celebration", None) {
                super::state::log::warn(&format!("missions celebration: {e}"));
            }
        }
        // Scheduled friend invites: react to friends' status changes.
        if let Some(id) = uri.strip_prefix("/lol-chat/v1/friends/") {
            if ev.kind == Kind::Delete {
                // The id is the friend's pid (`<puuid>@<server>`).
                let id = super::state::decode(id);
                let puuid = id.split('@').next().unwrap_or("").to_string();
                FRIENDS.lock().unwrap().retain(|p| *p != puuid);
            } else {
                self.try_invite(cx, &ev.data);
            }
        }
    }

    fn tick(&mut self, cx: &Cx) {
        self.tick_accept(cx);
        self.tick_play_again(cx);
        self.tick_reconnect(cx);
        self.tick_honor(cx);
        self.tick_matchmaking(cx);
        self.tick_skip_leader(cx);
        self.tick_invitations(cx);
        self.tick_friends(cx);
        self.tick_aram(cx);
        self.publish();
    }

    fn on_disconnect(&mut self) {
        *self = Gameflow::default();
        FRIENDS.lock().unwrap().clear();
        CANCEL_ACCEPT.store(false, Ordering::Relaxed);
        CANCEL_MM.store(false, Ordering::Relaxed);
        *STATUS.lock().unwrap() = Status::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ballot(votes: u64) -> Value {
        json!({
            "gameId": 42,
            "votePool": {"votes": votes},
            "eligibleAllies": [
                {"puuid": "a1"}, {"puuid": "a2"}, {"puuid": "a3"}, {"puuid": "bot", "botPlayer": true}
            ],
            "eligibleOpponents": [{"puuid": "o1"}, {"puuid": "o2"}]
        })
    }

    fn set(v: &[&str]) -> HashSet<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn honor_strategies() {
        let lobby = set(&["a1"]);
        for seed in 1..50 {
            let mut r = Rng::new(seed);
            // Party member always first, then other teammates.
            let p = pick_honors(HonorStrategy::PreferLobbyMember, &ballot(2), &lobby, &mut r);
            assert_eq!(p.len(), 2);
            assert_eq!(p[0], "a1");
            assert!(p[1] == "a2" || p[1] == "a3");
            // Only the party, even with votes left.
            assert_eq!(pick_honors(HonorStrategy::OnlyLobbyMember, &ballot(3), &lobby, &mut r), vec!["a1"]);
            // Teammates only, never bots or opponents.
            let p = pick_honors(HonorStrategy::AllMember, &ballot(5), &lobby, &mut r);
            assert_eq!(set(&p.iter().map(String::as_str).collect::<Vec<_>>()), set(&["a1", "a2", "a3"]));
            // Opponents fill the votes left.
            let p = pick_honors(HonorStrategy::AllMemberIncludingOpponent, &ballot(4), &lobby, &mut r);
            assert_eq!(p.len(), 4);
            assert_eq!(p[0], "a1");
            assert!(p[3].starts_with('o'));
            assert!(pick_honors(HonorStrategy::OptOut, &ballot(3), &lobby, &mut r).is_empty());
        }
    }

    #[test]
    fn honor_without_votes_picks_nobody() {
        assert!(pick_honors(HonorStrategy::AllMember, &ballot(0), &HashSet::new(), &mut Rng::new(3)).is_empty());
    }

    fn lobby(members: Value, extra: Value) -> Value {
        let mut l = json!({"members": members, "canStartActivity": true, "invitations": []});
        for (k, v) in extra.as_object().unwrap() {
            l[k] = v.clone();
        }
        l
    }

    #[test]
    fn matchmaking_status() {
        let me = json!([{"puuid": "me", "isLeader": true}, {"puuid": "x"}]);
        assert_eq!(mm_status(None, false, "me", None, true, 1), MmStatus::Unavailable);
        let l = lobby(me.clone(), json!({}));
        assert_eq!(mm_status(Some(&l), true, "me", None, true, 1), MmStatus::Unavailable);
        assert_eq!(mm_status(Some(&l), false, "other", None, true, 1), MmStatus::Unavailable);
        assert_eq!(mm_status(Some(&l), false, "me", None, true, 1), MmStatus::CanStart);
        let not_leader = lobby(json!([{"puuid": "me", "isLeader": false}]), json!({}));
        assert_eq!(mm_status(Some(&not_leader), false, "me", None, true, 1), MmStatus::NotLeader);
        let search = json!({"errors": [{"penaltyTimeRemaining": 0.0}, {"penaltyTimeRemaining": 12.5}]});
        assert_eq!(mm_status(Some(&l), false, "me", Some(&search), true, 1), MmStatus::Penalty);
        let inv = lobby(me.clone(), json!({"invitations": [{"state": "Pending"}]}));
        assert_eq!(mm_status(Some(&inv), false, "me", None, true, 1), MmStatus::WaitingInvitees);
        assert_eq!(mm_status(Some(&inv), false, "me", None, false, 1), MmStatus::CanStart);
        assert_eq!(mm_status(Some(&l), false, "me", None, true, 3), MmStatus::InsufficientMembers);
        let blocked = lobby(me, json!({"canStartActivity": false}));
        assert_eq!(mm_status(Some(&blocked), false, "me", None, true, 1), MmStatus::CannotStart);
    }

    #[test]
    fn cancel_notices_cover_every_reason() {
        assert!(cancel_notice(Some(MmStatus::WaitingInvitees), 1).contains("invitees"));
        assert!(cancel_notice(Some(MmStatus::InsufficientMembers), 4).contains('4'));
        assert_eq!(cancel_notice(None, 1), "Auto matchmaking canceled");
    }

    #[test]
    fn rematch_rules() {
        let s = json!({"searchState": "Searching", "isCurrentlyInQueue": true, "timeInQueue": 70.0, "estimatedQueueTime": 60.0});
        assert!(!should_stop_search(Rematch::Never, 1, &s, 0.0));
        assert!(should_stop_search(Rematch::FixedDuration, 60, &s, 0.0));
        assert!(!should_stop_search(Rematch::FixedDuration, 60, &s, 20.0));
        assert!(should_stop_search(Rematch::EstimatedDuration, 0, &s, 5.0));
        assert!(!should_stop_search(Rematch::EstimatedDuration, 0, &s, 15.0));
        let found = json!({"searchState": "Found", "isCurrentlyInQueue": true, "timeInQueue": 999.0});
        assert!(!should_stop_search(Rematch::FixedDuration, 1, &found, 0.0));
    }

    #[test]
    fn skip_leader_picks_uniformly() {
        let l = json!({
            "localMember": {"summonerId": 1, "isLeader": true},
            "members": [
                {"summonerId": 1, "ready": true},
                {"summonerId": 2, "ready": true},
                {"summonerId": 3, "ready": true},
                {"summonerId": 4, "ready": false},
                {"summonerId": 5, "ready": true, "isSpectator": true}
            ]
        });
        let v = leader_view(&l);
        assert!(v.is_leader);
        assert_eq!(v.ready, vec![2, 3]);
        assert_eq!(v.not_ready, vec![4]);
        let mut seen = HashSet::new();
        let mut r = Rng::new(7);
        for _ in 0..200 {
            seen.insert(skip_leader_target(&v, &mut r).unwrap());
        }
        // Both ready members get picked (Akari never picked the last one).
        assert_eq!(seen, [2, 3].into_iter().collect());
        let only_unready = LeaderView { is_leader: true, ready: vec![], not_ready: vec![9] };
        assert_eq!(skip_leader_target(&only_unready, &mut r), Some(9));
        assert_eq!(skip_leader_target(&LeaderView::default(), &mut r), None);
    }

    #[test]
    fn invitation_choice() {
        let invites = json!([
            {"invitationId": "a", "state": "Pending", "canAcceptInvitation": true, "gameConfig": {"inviteGameType": "NORMAL"}},
            {"invitationId": "b", "state": "Pending", "canAcceptInvitation": true, "gameConfig": {"inviteGameType": "RANKED_SOLO_5x5"}},
            {"invitationId": "c", "state": "Declined", "canAcceptInvitation": true, "gameConfig": {"inviteGameType": "RANKED_SOLO_5x5"}},
            {"invitationId": "d", "state": "Pending", "canAcceptInvitation": false, "gameConfig": {"inviteGameType": "RANKED_SOLO_5x5"}}
        ]);
        let mut strat = BTreeMap::new();
        assert!(choose_invitations(&invites, &strat, false).is_empty());
        strat.insert(DEFAULT_INVITE_KEY.to_string(), InviteAction::Decline);
        assert_eq!(choose_invitations(&invites, &strat, false), vec![("a".to_string(), InviteAction::Decline)]);
        strat.insert("RANKED_SOLO_5x5".to_string(), InviteAction::Accept);
        assert_eq!(choose_invitations(&invites, &strat, false), vec![("b".to_string(), InviteAction::Accept)]);
        strat.insert("RANKED_SOLO_5x5".to_string(), InviteAction::Ignore);
        strat.insert(DEFAULT_INVITE_KEY.to_string(), InviteAction::Ignore);
        assert!(choose_invitations(&invites, &strat, false).is_empty());
        // Away: decline every acceptable pending invitation, whatever the strategy.
        assert_eq!(
            choose_invitations(&invites, &strat, true),
            vec![("a".to_string(), InviteAction::Decline), ("b".to_string(), InviteAction::Decline)]
        );
    }

    #[test]
    fn aram_side() {
        let cs = json!({"benchEnabled": true, "localPlayerCellId": 3, "myTeam": [{"cellId": 3, "team": 2}]});
        assert_eq!(aram_team(&cs, "ARAM"), Some(2));
        assert_eq!(aram_team(&cs, "CLASSIC"), None);
        assert!(aram_side_text(1).contains("blue"));
    }

    #[test]
    fn config_defaults_and_serde() {
        let c: Config = serde_json::from_str(r#"{"honor_strategy": "opt-out", "rematch": "estimated-duration"}"#).unwrap();
        assert_eq!(c.honor_strategy, HonorStrategy::OptOut);
        assert_eq!(c.rematch, Rematch::EstimatedDuration);
        assert_eq!(c.matchmaking_delay_s, 5);
        assert!(c.wait_for_invitees);
    }
}
