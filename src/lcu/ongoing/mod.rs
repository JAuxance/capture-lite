//! Ongoing game: every player's rank, history, stats and premades, from the
//! lobby or champion select to the end of the game.
//!
//! How it works:
//! - On the connection thread, [`Ongoing`] computes the query stage and the
//!   roster ([`roster`]) from the client state, debounced 300 ms, and keeps
//!   the shared [`View`] in sync with it.
//! - [`loader`] loads each player's summoner, ranked stats, local records,
//!   mastery and match history (then the timelines of the latest games) on
//!   worker threads, through two queues limited to the "concurrent
//!   requests" setting, by priority, without duplicates; jobs of players
//!   who left are cancelled and late results discarded.
//! - [`insight`] analyses the loaded games on its own thread (stats, score,
//!   team numbers, premade inference, games met before) and holds the pure
//!   rules of the page: player order, tags and team chips.
//! - Side effects: at the end of a game the other players are recorded in
//!   the local players database ("met before"), and in champion select a
//!   local notice (only the user sees it) reminds them of tagged players.
//!
//! Privacy: only names the client shows are used. Champion-select members
//! Riot hides are skipped, nothing deobfuscates them, no champion-select
//! data is carried into the game, and there is no spectator or game-server
//! lookup: the in-game roster is the client's own gameflow session.
//!
//! The UI reads [`view`] (an `Arc` snapshot) and calls [`refresh`],
//! [`reload_player`], [`reload_saved`] and [`set_queue_override`].
//!
//! Ported from League Akari (MIT): `main/shards/ongoing-game/*`,
//! `renderer-shared/components/ongoing-game-panel/*`.

pub mod insight;
mod loader;
pub mod roster;

use super::history::{QueueFilter, Source};
use crate::i18n::{tr, trk};
use super::{Cx, Feature};
use crate::lcu::analysis::{Analysis, TeamAnalysis};
use crate::lcu::history::{Game, Mastery, Ranked, Summoner, Timeline};
use crate::lcu::players::{self, PlayerKey, PlayerWithGames};
use roster::{Assignment, Phase, Roster, Stage};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

// ---------------------------------------------------------------- Settings

/// Which games the match history of each player is filtered to.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
#[serde(rename_all = "snake_case")]
pub enum TagPreference {
    /// Games of the current queue (Riot servers only).
    #[default]
    Current,
    /// Every game.
    All,
}

/// Order of the player cards in a team.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
#[serde(rename_all = "snake_case")]
pub enum OrderBy {
    /// Client order.
    #[default]
    Default,
    /// Top, jungle, mid, bot, support.
    Position,
    /// Premade groups first, larger groups first.
    Premade,
    /// Win rate, highest first.
    WinRate,
    /// KDA, highest first.
    Kda,
    /// Score, highest first.
    Score,
}

impl OrderBy {
    /// Choices with their labels (English: the UI passes them to `tr`).
    pub const ALL: [(OrderBy, &'static str); 6] = [
        (OrderBy::Default, trk("Default")),
        (OrderBy::Position, trk("Position")),
        (OrderBy::Premade, trk("Premade team")),
        (OrderBy::WinRate, trk("Win rate")),
        (OrderBy::Kda, "KDA"),
        (OrderBy::Score, "Score"),
    ];

    /// Label for the UI, translated.
    pub fn label(self) -> &'static str {
        Self::ALL.iter().find(|o| o.0 == self).map(|o| tr(o.1)).unwrap_or("")
    }
}

/// Champion strip of the player card.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
#[serde(rename_all = "snake_case")]
pub enum ChampionUsage {
    /// Hidden.
    None,
    /// Champions of the loaded history, most played first.
    #[default]
    Recent,
    /// Highest mastery points.
    Mastery,
}

/// Which tags the player cards show (§7.5; defaults as in Akari).
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(default)]
pub struct TagToggles {
    /// "Self" on the user's own card.
    pub self_tag: bool,
    /// "Tagged": the player has a note in the local database.
    pub tagged: bool,
    /// "Team A"...: premade group letter.
    pub premade: bool,
    /// "High W/R": win rate ≥ 85 % over ≥ 16 games.
    pub win_rate_team: bool,
    /// "Met" / "Last ally" / "Last opponent".
    pub met: bool,
    /// "Private": private profile.
    pub privacy: bool,
    /// "{n} Wins": winning streak of 3 or more.
    pub winning_streak: bool,
    /// "{n} Losses": losing streak of 3 or more.
    pub losing_streak: bool,
    /// "Outstanding" / "Extraordinary" score flags.
    pub great_performance: bool,
    /// "SusFlash": Flash on both keys.
    pub suspicious_flash: bool,
    /// "Easy gank" / "Hard to gank": early deaths with the enemy jungler.
    pub easy_gank: bool,
    /// "{x} Solo kills" (Riot servers only).
    pub solo_kills: bool,
    /// "KS" / "Damage dealer": kill share versus damage share.
    pub kill_damage_efficiency: bool,
    /// "Dmg {%}": share of the team's champion damage.
    pub team_damage: bool,
    /// "Dmg taken {%}": share of the team's damage taken.
    pub team_damage_taken: bool,
    /// "Gold {%}": share of the team's gold.
    pub team_gold: bool,
    /// "{v} CS/min".
    pub cs_per_minute: bool,
    /// "Dmg-gold {%}": champion damage per gold.
    pub damage_gold_efficiency: bool,
    /// "Missing pings {n}" (Riot servers only).
    pub enemy_missing_pings: bool,
    /// "Vision {n}".
    pub vision_score: bool,
    /// "Score {x}": the score total.
    pub score: bool,
}

impl Default for TagToggles {
    fn default() -> Self {
        TagToggles {
            self_tag: true,
            tagged: true,
            premade: true,
            win_rate_team: true,
            met: true,
            privacy: true,
            winning_streak: true,
            losing_streak: true,
            great_performance: true,
            suspicious_flash: true,
            easy_gank: true,
            solo_kills: true,
            kill_damage_efficiency: true,
            team_damage: false,
            team_damage_taken: false,
            team_gold: false,
            cs_per_minute: false,
            damage_gold_efficiency: false,
            enemy_missing_pings: false,
            vision_score: false,
            score: false,
        }
    }
}

/// Settings of this feature (§5).
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(default)]
pub struct Config {
    /// Analyse the players of the lobby, champion select and game.
    pub enabled: bool,
    /// Open the page by itself when a champion select or a game starts.
    pub auto_open: bool,
    /// Games loaded per player (1..=200).
    pub history_count: u32,
    /// Latest games whose timeline is loaded, merged across players
    /// (0..=history_count): early deaths and jungle pathing.
    pub details_count: u32,
    /// Requests running at once in each of the two queues (1..=10).
    pub concurrency: u32,
    /// Filter the histories to the current queue (Riot servers only).
    pub tag_preference: TagPreference,
    /// Also analyse the lobby members.
    pub query_in_lobby: bool,
    /// Games together needed to infer a premade group (2..).
    pub premade_threshold: u32,
    /// Card order.
    pub order_by: OrderBy,
    /// Champion strip of the cards.
    pub champion_usage: ChampionUsage,
    /// Draw a border around the match rows.
    pub history_item_border: bool,
    /// Show the jungle pathing of the current junglers.
    pub show_jungle_pathing: bool,
    /// ...and of every other player too.
    pub jungle_pathing_for_all: bool,
    /// Tags shown on the cards.
    pub tags: TagToggles,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            enabled: true,
            auto_open: false,
            history_count: 50,
            details_count: 20,
            concurrency: 2,
            tag_preference: TagPreference::Current,
            query_in_lobby: true,
            premade_threshold: 5,
            order_by: OrderBy::Default,
            champion_usage: ChampionUsage::Recent,
            history_item_border: false,
            show_jungle_pathing: true,
            jungle_pathing_for_all: false,
            tags: TagToggles::default(),
        }
    }
}

impl Config {
    /// Games per player, clamped to 1..=200.
    pub fn history_count(&self) -> usize {
        self.history_count.clamp(1, 200) as usize
    }

    /// Timelines to load, clamped to 0..=history_count.
    pub fn details_count(&self) -> usize {
        (self.details_count as usize).min(self.history_count())
    }

    /// Queue concurrency, clamped to 1..=10.
    pub fn concurrency(&self) -> usize {
        self.concurrency.clamp(1, 10) as usize
    }

    /// Premade threshold, at least 2.
    pub fn premade_threshold(&self) -> usize {
        self.premade_threshold.max(2) as usize
    }
}

// ---------------------------------------------------------------- Shared view

/// Loading state of one piece of data.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Load<T> {
    /// Not requested yet.
    #[default]
    Idle,
    /// Request queued or running.
    Loading,
    /// Loaded.
    Ready(T),
    /// The request failed (message for the UI).
    Failed(String),
}

impl<T> Load<T> {
    /// The value, when loaded.
    pub fn get(&self) -> Option<&T> {
        match self {
            Load::Ready(v) => Some(v),
            _ => None,
        }
    }

    /// Queued or running.
    pub fn is_loading(&self) -> bool {
        matches!(self, Load::Loading)
    }
}

/// A game played with a player, for the "Met" tag.
#[derive(Clone, Debug, PartialEq)]
pub struct Met {
    pub game_id: i64,
    /// The game record, when loaded (history or local records).
    pub game: Option<Arc<Game>>,
    /// When it was played (or recorded), Unix milliseconds.
    pub when_ms: i64,
}

/// One player of the ongoing game.
#[derive(Clone, Debug, Default)]
pub struct Player {
    pub puuid: String,
    /// Team key (`TEAM-100`, `TEAM-200`, `TEAM-ALL`, `LOBBY`).
    pub team: String,
    /// Current champion (0 when none yet).
    pub champion_id: i64,
    /// Lane assignment, when known.
    pub assignment: Option<Assignment>,
    /// Summoner spells, when the client shows them.
    pub spells: Option<[i64; 2]>,
    pub summoner: Load<Summoner>,
    pub ranked: Load<Ranked>,
    /// Mastery, highest points first.
    pub mastery: Load<Arc<Vec<Mastery>>>,
    /// Local records: tags and games met.
    pub saved: Load<Arc<PlayerWithGames>>,
    /// Loaded history, newest first.
    pub history: Load<Arc<Vec<Arc<Game>>>>,
    /// Analysis of the history (with the loaded timelines).
    pub analysis: Option<Arc<Analysis>>,
    /// Games played with the user, newest first (at most 40).
    pub met: Vec<Met>,
}

impl Player {
    /// `name#tag` once the summoner is loaded.
    pub fn riot_id(&self) -> Option<String> {
        self.summoner.get().map(Summoner::riot_id).filter(|s| !s.is_empty())
    }

    /// Position played now (`JUNGLE`...), empty when unknown.
    pub fn position(&self) -> &str {
        self.assignment.as_ref().map(|a| a.position.as_str()).filter(|p| *p != "NONE").unwrap_or("")
    }

    /// Current jungler: JUNGLE position or Smite.
    pub fn is_current_jungler(&self) -> bool {
        self.position() == "JUNGLE" || self.spells.is_some_and(|s| s.contains(&crate::lcu::history::SMITE))
    }
}

/// Everything the page shows, published as an `Arc` snapshot.
#[derive(Clone, Debug, Default)]
pub struct View {
    /// Stage the view is about.
    pub stage: Stage,
    /// The user's PUUID.
    pub self_puuid: String,
    /// Teams in client order: `(key, puuids)`.
    pub teams: Vec<(String, Vec<String>)>,
    /// Players by PUUID.
    pub players: HashMap<String, Player>,
    /// Riot's party groups (in game).
    pub party_groups: Vec<Vec<String>>,
    /// Final premade groups; the index is the letter (A, B...).
    pub premades: Vec<Vec<String>>,
    /// Team numbers by team key.
    pub team_stats: HashMap<String, TeamAnalysis>,
    /// KDA outlier bounds (below, above) when ≥ 5 players are analysed.
    pub kda_bounds: Option<(f64, f64)>,
    /// Source of the histories.
    pub source: Option<Source>,
    /// Filter the histories are loaded with.
    pub filter: QueueFilter,
    /// Filter chosen in the toolbar (`None` = from the settings).
    pub queue_override: Option<QueueFilter>,
    /// Loaded timelines by game id.
    pub timelines: HashMap<i64, Arc<Timeline>>,
    /// Games met before (from the local records), by id.
    pub extra_games: HashMap<i64, Arc<Game>>,
    /// Summoners of the accounts that wrote tags, by PUUID.
    pub authors: HashMap<String, Summoner>,
    /// Session counter: bumped when the view is cleared, so late results
    /// of an older session are dropped.
    pub epoch: u64,
    /// Data revision: bumped whenever analysed inputs change.
    pub rev: u64,
    /// Revision the published analysis was computed from.
    pub analysed_rev: u64,
}

impl View {
    /// Premade group index (letter) of a player.
    pub fn premade_of(&self, puuid: &str) -> Option<usize> {
        self.premades.iter().position(|g| g.iter().any(|p| p == puuid))
    }

    /// Something is loading or waiting for analysis.
    pub fn busy(&self) -> bool {
        self.rev != self.analysed_rev
            || self.players.values().any(|p| p.history.is_loading() || p.summoner.is_loading() || p.ranked.is_loading())
    }
}

/// The published view.
static VIEW: Mutex<Option<Arc<View>>> = Mutex::new(None);

impl View {
    /// The two rows of five champion cards of the loading screen, blue side
    /// on top like the game draws them. `None` when the game has no such
    /// layout or the cards cannot be told apart (Arena, a custom game with
    /// fewer players, a hidden player in a mode without positions).
    pub fn loading_cards(&self) -> Option<[[Option<&Player>; 5]; 2]> {
        let team = |key: &str| self.teams.iter().find(|t| t.0 == key).and_then(|t| self.card_order(&t.1));
        Some([team("TEAM-100")?, team("TEAM-200")?])
    }

    /// The five cards of a team: by position when the queue assigns
    /// different ones, in client order otherwise. A player the client hides
    /// (not in the roster) leaves their card empty.
    fn card_order(&self, members: &[String]) -> Option<[Option<&Player>; 5]> {
        const POSITIONS: [&str; 5] = ["TOP", "JUNGLE", "MIDDLE", "BOTTOM", "UTILITY"];
        let players: Vec<&Player> = members.iter().filter_map(|m| self.players.get(m)).collect();
        if players.is_empty() || players.len() > 5 {
            return None;
        }
        let ranks: Vec<Option<usize>> = players.iter().map(|pl| POSITIONS.iter().position(|x| x.eq_ignore_ascii_case(pl.position()))).collect();
        let mut out = [None; 5];
        let distinct = ranks.iter().all(Option::is_some) && (0..5).all(|r| ranks.iter().filter(|x| **x == Some(r)).count() <= 1);
        if distinct {
            for (pl, r) in players.iter().zip(&ranks) {
                out[r.expect("checked")] = Some(*pl);
            }
        } else if players.len() == 5 {
            for (slot, pl) in out.iter_mut().zip(&players) {
                *slot = Some(*pl);
            }
        } else {
            return None;
        }
        Some(out)
    }
}

/// Locks the published view (internal: loader and analysis write through it).
fn view_cell() -> std::sync::MutexGuard<'static, Option<Arc<View>>> {
    VIEW.lock().unwrap_or_else(|e| e.into_inner())
}

/// Latest snapshot of the ongoing game.
pub fn view() -> Arc<View> {
    view_cell().get_or_insert_with(Default::default).clone()
}

/// Changes the view in place (copy-on-write when the UI holds a snapshot).
fn edit_view<R>(f: impl FnOnce(&mut View) -> R) -> R {
    let mut g = view_cell();
    let arc = g.get_or_insert_with(Default::default);
    let r = f(Arc::make_mut(arc));
    drop(g);
    super::repaint();
    r
}

/// The page should open itself (set when a champion select or a game
/// starts and "auto open" is on).
static AUTO_OPEN: AtomicBool = AtomicBool::new(false);

/// True once after a champion select or a game started with "auto open"
/// on: the app switches to the page when it sees it.
#[allow(dead_code)] // Polled by the app shell (page switch).
pub fn take_auto_open() -> bool {
    AUTO_OPEN.swap(false, Ordering::SeqCst)
}

/// Short label for the sidebar entry (`None` when there is nothing).
#[allow(dead_code)] // Read by the app shell (sidebar entry).
pub fn status_badge() -> Option<&'static str> {
    if super::shared().conn != super::Conn::Connected {
        return None;
    }
    match view().stage.phase {
        Phase::Unavailable => None,
        Phase::Lobby => Some(tr("Lobby")),
        Phase::ChampSelect => Some(tr("Champ select")),
        Phase::InGame => Some(tr("In game")),
    }
}

/// Requests from the UI, handled on the next tick of the connection thread.
#[derive(Default)]
struct Requests {
    /// Re-sync the roster now (settings or filter changed).
    sync: bool,
}

static REQUESTS: Mutex<Requests> = Mutex::new(Requests { sync: false });

fn request_sync() {
    REQUESTS.lock().unwrap_or_else(|e| e.into_inner()).sync = true;
}

/// Refresh button: drops every loaded result and loads everything again
/// (the queue filter chosen in the toolbar is kept).
pub fn refresh() {
    loader::reset_data();
    request_sync();
}

/// Reloads everything about one player (card's reload button).
pub fn reload_player(puuid: &str) {
    loader::schedule(puuid, &loader::Scope::ALL, true);
}

/// Reloads the local records of a player (after a tag was saved).
pub fn reload_saved(puuid: &str) {
    loader::schedule(puuid, &[loader::Scope::Saved], true);
}

/// Queue filter chosen in the toolbar (`None` = from the settings).
pub fn set_queue_override(f: Option<QueueFilter>) {
    edit_view(|v| v.queue_override = f);
    request_sync();
}

/// Filter of the histories for a stage: the toolbar choice, else the
/// "current queue" preference (`q_{id}` when the queue id is known). The
/// client source cannot filter (Akari ignores the tag there), so it always
/// loads every game.
pub fn effective_filter(stage: &Stage, cfg: &Config, over: Option<QueueFilter>, source: Source) -> QueueFilter {
    if source == Source::Lcu {
        return QueueFilter::All;
    }
    if let Some(f) = over {
        return f;
    }
    match cfg.tag_preference {
        TagPreference::Current if stage.queue_id > 0 => QueueFilter::Queue(stage.queue_id),
        _ => QueueFilter::All,
    }
}

// ---------------------------------------------------------------- Feature

/// Relevant client resources: a change re-computes the roster.
const WATCHED: [&str; 5] = [
    "/lol-gameflow/v1/gameflow-phase",
    "/lol-gameflow/v1/session",
    "/lol-lobby/v2/lobby",
    "/lol-champ-select/v1/session",
    "/lol-summoner/v1/current-summoner",
];

/// Debounce of roster changes and of the analysis (Akari's 300 ms).
const DEBOUNCE: Duration = Duration::from_millis(300);

/// A dirty time old enough to be applied at the next tick.
fn due(now: Instant) -> Instant {
    now.checked_sub(DEBOUNCE).unwrap_or(now)
}

/// Runtime of this feature on the connection thread.
#[derive(Default)]
pub struct Ongoing {
    /// When the roster became dirty (applied after [`DEBOUNCE`]).
    dirty_at: Option<Instant>,
    /// Settings at the last sync.
    last_cfg: Option<Config>,
    /// History source at the last check.
    last_source: Option<Source>,
    /// When the source was last checked.
    source_checked: Option<Instant>,
    /// Stage at the last sync.
    stage: Stage,
    /// Roster at the last sync.
    roster: Roster,
    /// Game already recorded in the players database.
    recorded_game: i64,
    /// Players already reminded in this champion select.
    reminded: HashSet<String>,
    /// Data revision seen last and when it changed (analysis debounce).
    seen_rev: (u64, Option<Instant>),
}

impl Ongoing {
    /// Marks the roster dirty (keeps the first time for the debounce).
    fn dirty(&mut self, now: Instant) {
        self.dirty_at.get_or_insert(now);
    }

    /// Re-computes the stage and roster and syncs the view.
    fn sync(&mut self, cx: &Cx) {
        let cfg = &cx.cfg.ongoing;
        let stage = roster::stage(cx.st, cfg.enabled, cfg.query_in_lobby);
        if stage.phase.is_game() && !self.stage.phase.is_game() && cfg.auto_open {
            AUTO_OPEN.store(true, Ordering::SeqCst);
        }
        if stage.phase == Phase::Unavailable {
            if self.stage.phase != Phase::Unavailable || !view().players.is_empty() {
                loader::clear();
            }
            self.stage = stage;
            self.roster = Roster::default();
            return;
        }
        let mut roster = roster::roster(cx.st, &stage);
        // The loading phase publishes no teams yet: keep the champion-select
        // roster (visible players only) instead of dropping every loaded
        // result and loading it all again seconds later.
        if stage.gameflow_phase == "GameStart" && roster.teams.is_empty() && self.stage.phase.is_game() {
            roster = Roster { party_groups: roster.party_groups, ..self.roster.clone() };
        }
        // A new game (e.g. "Play again" with the lobby query on never goes
        // through `Unavailable`): what was loaded before it misses the game
        // just played (win rate, streaks, games met, premades), so load again.
        let left_game = self.stage.phase == Phase::InGame && matches!(stage.phase, Phase::Lobby | Phase::ChampSelect);
        let other_game = self.stage.game_id != 0 && stage.game_id != 0 && stage.game_id != self.stage.game_id;
        if left_game || other_game {
            loader::reset_data();
        }
        let source = super::history::preferred_source();
        self.last_source = Some(source);
        loader::sync(&stage, &roster, cfg, source, cx.st.my_puuid());
        self.stage = stage;
        self.roster = roster;
    }

    /// End of game: records every other (visible) player of the game in the
    /// local database, once per game.
    fn record_end_of_game(&mut self, cx: &Cx) {
        let phase = cx.st.phase();
        if !matches!(phase, "PreEndOfGame" | "EndOfGame") || self.stage.phase != Phase::InGame {
            return;
        }
        let game_id = self.stage.game_id;
        let me = cx.st.my_puuid().to_string();
        if game_id == 0 || self.recorded_game == game_id || me.is_empty() {
            return;
        }
        self.recorded_game = game_id;
        let all = self.roster.puuids();
        if !all.contains(&me) {
            return;
        }
        let others: Vec<String> = all.into_iter().filter(|p| *p != me).collect();
        let key = PlayerKey { puuid: me.clone(), self_puuid: me, region: cx.creds.region.clone(), rso_platform_id: cx.creds.platform.clone() };
        let queue = self.stage.queue_type.clone();
        // SQLite on a worker: the connection thread never waits for the disk.
        std::thread::spawn(move || {
            if let Err(e) = players::with(|s| s.record_game(&key, &others, game_id, &queue, players::now_ms())) {
                super::state::log::warn(&format!("record game {game_id}: {e}"));
            }
        });
    }

    /// Champion select: a local notice per tagged (visible) player, once
    /// per champion select.
    fn remind_tagged(&mut self, cx: &Cx) {
        if self.stage.phase != Phase::ChampSelect || !cx.st.conversations.contains_key("championSelect") {
            self.reminded.clear();
            return;
        }
        let v = view();
        let me = cx.st.my_puuid();
        for p in v.players.values() {
            if p.puuid == me || self.reminded.contains(&p.puuid) {
                continue;
            }
            let (Some(saved), Some(name)) = (p.saved.get(), p.riot_id()) else { continue };
            if saved.tags.is_empty() {
                continue;
            }
            let tags: Vec<&str> = saved.tags.iter().map(|t| t.tag.as_str()).collect();
            cx.notice("championSelect", &format!("Tagged player {name}: {}", tags.join(" / ")));
            self.reminded.insert(p.puuid.clone());
        }
    }
}

impl Feature for Ongoing {
    fn on_connect(&mut self, cx: &Cx) {
        self.dirty(cx.now);
        // Apply at once: the state is already loaded.
        self.dirty_at = Some(due(cx.now));
    }

    fn on_event(&mut self, cx: &Cx, ev: &super::ws::Event) {
        if WATCHED.contains(&ev.uri.as_str()) {
            self.dirty(cx.now);
        }
    }

    fn tick(&mut self, cx: &Cx) {
        let now = cx.now;
        // Requests from the UI and settings changes apply at once.
        if std::mem::take(&mut REQUESTS.lock().unwrap_or_else(|e| e.into_inner()).sync) {
            self.dirty_at = Some(due(now));
        }
        if self.last_cfg.as_ref() != Some(&cx.cfg.ongoing) {
            // The premade threshold only feeds the analysis, which runs on a
            // data revision change: bump it or the new value waits for data.
            if self.last_cfg.as_ref().is_some_and(|c| c.premade_threshold() != cx.cfg.ongoing.premade_threshold()) {
                edit_view(|v| v.rev += 1);
            }
            self.last_cfg = Some(cx.cfg.ongoing.clone());
            self.dirty_at = Some(due(now));
        }
        // The history source changes when SGP becomes usable (tokens) or
        // the setting changes: reload with the new source.
        if self.source_checked.is_none_or(|t| now.duration_since(t) >= Duration::from_secs(1)) {
            self.source_checked = Some(now);
            if self.stage.phase != Phase::Unavailable && self.last_source != Some(super::history::preferred_source()) {
                self.dirty(now);
            }
        }
        if self.dirty_at.is_some_and(|t| now.duration_since(t) >= DEBOUNCE) {
            self.dirty_at = None;
            self.sync(cx);
        }
        self.record_end_of_game(cx);
        self.remind_tagged(cx);
        // Analysis, debounced after the last data change.
        let rev = view().rev;
        if rev != self.seen_rev.0 {
            self.seen_rev = (rev, Some(now));
        }
        if self.seen_rev.1.is_some_and(|t| now.duration_since(t) >= DEBOUNCE) && insight::start(cx.cfg.ongoing.premade_threshold()) {
            self.seen_rev.1 = None;
        }
    }

    fn on_disconnect(&mut self) {
        loader::clear();
        *self = Ongoing::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_clamps() {
        let c = Config::default();
        assert!(c.enabled && c.query_in_lobby && c.show_jungle_pathing && !c.auto_open && !c.jungle_pathing_for_all);
        assert_eq!((c.history_count(), c.details_count(), c.concurrency(), c.premade_threshold()), (50, 20, 2, 5));
        assert!(c.tags.kill_damage_efficiency && !c.tags.score && !c.tags.team_damage);
        let c = Config { history_count: 500, details_count: 400, concurrency: 0, premade_threshold: 1, ..Default::default() };
        assert_eq!((c.history_count(), c.details_count(), c.concurrency(), c.premade_threshold()), (200, 200, 1, 2));
        // Unknown or missing fields fall back to the defaults.
        let c: Config = serde_json::from_str(r#"{"order_by": "kda", "tags": {"score": true}}"#).unwrap();
        assert_eq!(c.order_by, OrderBy::Kda);
        assert!(c.tags.score && c.tags.self_tag);
    }

    #[test]
    fn history_filter() {
        let cfg = Config::default();
        let st = Stage { phase: Phase::ChampSelect, queue_id: 420, ..Default::default() };
        assert_eq!(effective_filter(&st, &cfg, None, Source::Sgp), QueueFilter::Queue(420));
        assert_eq!(effective_filter(&st, &cfg, Some(QueueFilter::Ranked), Source::Sgp), QueueFilter::Ranked);
        // The client source cannot filter.
        assert_eq!(effective_filter(&st, &cfg, Some(QueueFilter::Ranked), Source::Lcu), QueueFilter::All);
        let all = Config { tag_preference: TagPreference::All, ..Default::default() };
        assert_eq!(effective_filter(&st, &all, None, Source::Sgp), QueueFilter::All);
        let custom = Stage { queue_id: -1, ..st };
        assert_eq!(effective_filter(&custom, &cfg, None, Source::Sgp), QueueFilter::All);
    }
}
