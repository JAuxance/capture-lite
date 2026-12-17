//! Match history page: any player's recent games, profile and stats.
//!
//! Players open in tabs (the connected player first); a Riot ID search
//! (`name#tag`) opens more. Each tab shows a header (profile icon, level,
//! Riot ID, ranked solo / flex), a side column (recent performance and
//! score, champions with mastery, players met recently, games met in
//! Lookout's local records, and the tag editor) and the match list, with a
//! queue filter, "Load more", and a details panel when a game is clicked.
//!
//! All data comes from [`crate::lcu::history`] (SGP or the client, per the
//! "Match history source" setting) and is analysed with
//! [`crate::lcu::analysis`]; every request runs on a worker thread
//! ([`Task`]) so the page never blocks.
//!
//! Ported from League Akari (MIT): `renderer/src-main-window/views/player-tabs`.

#[path = "history_details.rs"]
mod details;
#[path = "history_list.rs"]
mod list;
#[path = "history_lp.rs"]
mod lp;
#[path = "history_side.rs"]
mod side;

use crate::i18n::{tr, trf};
use crate::lcu::analysis::{self, Analysis, Relationship};
use crate::lcu::history::{self, Game, MatchPage, Mastery, QueueFilter, Ranked, Source, Summoner, Task};
use crate::lcu::players::{self, PlayerWithGames};
use crate::lcu::{self, assets, config::PinnedPlayer};
use crate::theme::{self, p, Kind};
use eframe::egui::{self, pos2, vec2, Align, Align2, Color32, FontId, Layout, Margin, Order, Rect, RichText, Rounding, Sense, Stroke, Ui};
use egui_phosphor::{fill as icf, regular as ic};
use std::collections::HashMap;
use std::sync::Arc;

/// One entry from `/lol-chat/v1/friends` shown in the `+` picker.
#[derive(Clone, Debug)]
struct Friend {
    puuid: String,
    game_name: String,
    tag_line: String,
    icon: i64,
    availability: String,
    game_status: String,
}

impl Friend {
    fn riot_id(&self) -> String {
        if self.tag_line.is_empty() {
            self.game_name.clone()
        } else {
            format!("{}#{}", self.game_name, self.tag_line)
        }
    }

    fn is_online(&self) -> bool {
        !matches!(self.availability.as_str(), "offline" | "mobile" | "")
    }

    fn sort_rank(&self) -> u8 {
        if !self.is_online() {
            return if self.availability == "mobile" { 2 } else { 3 };
        }
        match self.game_status.as_str() {
            "inGame" | "champSelect" | "inQueue" => 0,
            s if s.starts_with("hosting_") => 0,
            _ => 1,
        }
    }

    fn status_badge(&self) -> (&'static str, Color32) {
        let c = p();
        if !self.is_online() {
            return match self.availability.as_str() {
                "mobile" => (tr("Mobile"), c.text3),
                _ => (tr("Offline"), c.text3),
            };
        }
        match self.game_status.as_str() {
            "inGame" => (tr("In game"), Color32::from_rgb(0x4F, 0x9C, 0xF9)),
            "champSelect" => (tr("Champ select"), c.yellow),
            "inQueue" => (tr("In queue"), c.yellow),
            _ => match self.availability.as_str() {
                "dnd" => (tr("Busy"), c.red),
                "away" => (tr("Away"), c.yellow),
                _ => (tr("Online"), c.green),
            },
        }
    }
}

/// Fetches the connected account's League friends list from the client.
fn fetch_friends() -> Result<Vec<Friend>, String> {
    let api = lcu::api().ok_or_else(|| tr("Not connected").to_string())?;
    let v = api.get("/lol-chat/v1/friends").map_err(|e| e.to_string())?;
    let mut out: Vec<Friend> = v
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|f| {
            let puuid = f.get("puuid").and_then(|x| x.as_str()).unwrap_or("").to_string();
            if puuid.is_empty() {
                return None;
            }
            let mut game_name = f.get("gameName").and_then(|x| x.as_str()).unwrap_or("").to_string();
            let tag_line = f.get("gameTag").and_then(|x| x.as_str()).unwrap_or("").to_string();
            if game_name.is_empty() {
                game_name = f.get("name").and_then(|x| x.as_str()).unwrap_or("").to_string();
            }
            if game_name.is_empty() {
                return None;
            }
            let icon = f.get("icon").and_then(|x| x.as_i64()).unwrap_or(0);
            let availability = f.get("availability").and_then(|x| x.as_str()).unwrap_or("offline").to_string();
            let game_status = f.pointer("/lol/gameStatus").and_then(|x| x.as_str()).unwrap_or("").to_string();
            Some(Friend { puuid, game_name, tag_line, icon, availability, game_status })
        })
        .collect();
    out.sort_by(|a, b| a.sort_rank().cmp(&b.sort_rank()).then_with(|| a.game_name.to_lowercase().cmp(&b.game_name.to_lowercase())));
    Ok(out)
}

/// Games requested per page.
const PAGE: usize = 20;

/// Request to open a player in a tab (from a name click anywhere).
#[derive(Clone, Debug, PartialEq)]
pub(super) struct OpenPlayer {
    pub puuid: String,
    /// Riot ID shown in the tab until the profile loads.
    pub label: String,
}

/// Everything shown for one player.
pub(super) struct PlayerTab {
    pub puuid: String,
    pub summoner: Option<Summoner>,
    summoner_task: Option<Task<Summoner>>,
    pub ranked: Option<Ranked>,
    ranked_task: Option<Task<Ranked>>,
    pub mastery: Vec<Mastery>,
    mastery_task: Option<Task<Vec<Mastery>>>,
    /// Local records (tags, games met).
    pub saved: Option<PlayerWithGames>,
    saved_task: Option<Task<PlayerWithGames>>,
    /// Text of the tag editor (`None` until the records loaded).
    pub tag_text: Option<String>,
    pub filter: QueueFilter,
    /// Loaded games, newest first.
    pub games: Vec<Arc<Game>>,
    pub next_start: usize,
    pub has_more: bool,
    pub source: Option<Source>,
    /// Why SGP was not used for the last page (shown as a hint).
    pub fallback: Option<String>,
    page_task: Option<Task<MatchPage>>,
    pub page_error: Option<String>,
    pub analysis: Option<Analysis>,
    pub relations: Vec<Relationship>,
    /// Game whose details are open.
    pub expanded: Option<i64>,
    /// A game opened from the "met" records, shown above the list.
    pub inspected: Option<Arc<Game>>,
    inspect_task: Option<Task<Arc<Game>>>,
    pub inspect_error: Option<String>,
    /// LP tracker filter: 0 = Solo/Duo, 1 = Flex.
    pub(super) lp_queue: u8,
    /// LP tracker range: 0 = Today, 1 = 7d, 2 = 30d.
    pub(super) lp_range: u8,
    /// Cached LP history entries for the selected queue/range.
    pub(super) lp_entries: Vec<crate::db::LpEntry>,
    /// Cached `game_id -> (lp_delta, tier, division, lp)` map for match row LP column.
    pub(super) lp_by_game: HashMap<i64, (i32, String, String, i32)>,
    /// Last refresh timestamp for LP data.
    pub(super) lp_loaded_at: Option<std::time::Instant>,
}

impl PlayerTab {
    /// New tab; starts every load.
    fn new(puuid: String, summoner: Option<Summoner>) -> PlayerTab {
        let mut t = PlayerTab {
            puuid,
            summoner,
            summoner_task: None,
            ranked: None,
            ranked_task: None,
            mastery: Vec::new(),
            mastery_task: None,
            saved: None,
            saved_task: None,
            tag_text: None,
            filter: QueueFilter::All,
            games: Vec::new(),
            next_start: 0,
            has_more: false,
            source: None,
            fallback: None,
            page_task: None,
            page_error: None,
            analysis: None,
            relations: Vec::new(),
            expanded: None,
            inspected: None,
            inspect_task: None,
            inspect_error: None,
            lp_queue: 0,
            lp_range: 0,
            lp_entries: Vec::new(),
            lp_by_game: HashMap::new(),
            lp_loaded_at: None,
        };
        t.reload();
        t
    }

    /// Label of the tab.
    pub fn label(&self) -> String {
        self.summoner.as_ref().map(Summoner::riot_id).filter(|s| !s.is_empty()).unwrap_or_else(|| tr("Loading…").into())
    }

    /// True for the connected player.
    pub fn is_self(&self) -> bool {
        self.puuid == lcu::snapshot().my_puuid()
    }

    /// Reloads everything (profile, ranked, mastery, records, first page).
    pub fn reload(&mut self) {
        let p = self.puuid.clone();
        self.summoner_task = Some(Task::spawn(move || history::summoner(&p)));
        let p = self.puuid.clone();
        self.ranked_task = Some(Task::spawn(move || history::ranked(&p)));
        let p = self.puuid.clone();
        self.mastery_task = Some(Task::spawn(move || history::mastery(&p)));
        self.reload_saved();
        self.load_page(true);
        lp::refresh(self, true);
    }

    /// Reloads the local records of the player (tags, games met).
    pub fn reload_saved(&mut self) {
        let me = lcu::snapshot().my_puuid().to_string();
        let p = self.puuid.clone();
        self.saved_task = Some(Task::spawn(move || players::with(|s| s.player_with_games(&p, &me, None))));
    }

    /// Loads the next page, or the first one again with `reset`.
    pub fn load_page(&mut self, reset: bool) {
        if reset {
            self.games.clear();
            self.next_start = 0;
            self.has_more = false;
            self.analysis = None;
            self.relations.clear();
            self.expanded = None;
        }
        self.page_error = None;
        let (p, start, filter) = (self.puuid.clone(), self.next_start, self.filter);
        self.page_task = Some(Task::spawn(move || history::match_history(&p, start, PAGE, filter)));
    }

    /// A page is loading.
    pub fn page_loading(&self) -> bool {
        self.page_task.as_ref().is_some_and(Task::is_pending)
    }

    /// Opens a game from the local records above the list.
    pub fn inspect(&mut self, game_id: i64) {
        self.inspect_error = None;
        self.inspected = None;
        self.inspect_task = Some(Task::spawn(move || history::game(game_id, None)));
    }

    /// The inspected game is loading.
    pub fn inspect_loading(&self) -> bool {
        self.inspect_task.as_ref().is_some_and(Task::is_pending)
    }

    /// Takes finished results.
    fn poll(&mut self) {
        if let Some(r) = self.summoner_task.as_mut().and_then(Task::poll) {
            // A failed lookup keeps whatever name was already known.
            if let Ok(s) = r {
                self.summoner = Some(s);
            }
        }
        if let Some(r) = self.ranked_task.as_mut().and_then(Task::poll) {
            self.ranked = r.ok();
            self.record_lp_from_tab();
        }
        if let Some(r) = self.mastery_task.as_mut().and_then(Task::poll) {
            self.mastery = r.unwrap_or_default();
        }
        if let Some(r) = self.saved_task.as_mut().and_then(Task::poll) {
            if let Ok(s) = r {
                let own = s.tags.iter().find(|t| t.marked_by_self).map(|t| t.tag.clone()).unwrap_or_default();
                self.tag_text = Some(own);
                self.saved = Some(s);
            }
        }
        if let Some(r) = self.inspect_task.as_mut().and_then(Task::poll) {
            match r {
                Ok(g) => {
                    self.expanded = Some(g.id);
                    self.inspected = Some(g);
                }
                Err(e) => self.inspect_error = Some(e),
            }
        }
        if let Some(r) = self.page_task.as_mut().and_then(Task::poll) {
            match r {
                Ok(page) => {
                    for g in page.games {
                        if !self.games.iter().any(|x| x.id == g.id) {
                            self.games.push(g);
                        }
                    }
                    self.games.sort_by_key(|g| std::cmp::Reverse(g.created_ms));
                    self.next_start = page.next_start;
                    self.has_more = page.has_more;
                    self.source = page.source;
                    self.fallback = page.fallback;
                    // Analysis without timelines: fast enough for a few
                    // hundred games, done once per page.
                    self.analysis = analysis::analyze_games(&self.games, &HashMap::new(), &self.puuid, analysis::Options::default());
                    self.relations = analysis::relationships(&self.games, &self.puuid);
                    self.record_lp_from_tab();
                }
                Err(e) => self.page_error = Some(e),
            }
        }
    }

    /// Snapshots this tab's current ranked LP into local SQLite so any viewed or
    /// pinned player builds their own daily LP counter and chart.
    fn record_lp_from_tab(&mut self) {
        let Some(ranked) = &self.ranked else { return };
        let Ok(db) = crate::db::Db::open(&crate::paths::get().db) else { return };
        let ranked_games: Vec<(i64, i64, f64, Option<bool>, String)> = self
            .games
            .iter()
            .filter(|g| g.id > 0 && matches!(g.queue_id, 420 | 440))
            .filter_map(|g| {
                let me = g.participant(&self.puuid)?;
                let win = match me.outcome {
                    history::Outcome::Win => Some(true),
                    history::Outcome::Loss => Some(false),
                    history::Outcome::Remake | history::Outcome::Abort => None,
                };
                Some((g.id, g.queue_id, g.ended_ms() as f64, win, assets::champion(me.champion_id)))
            })
            .collect();
        if db.record_lp_snapshot(&self.puuid, ranked, &ranked_games) {
            lp::refresh(self, true);
        }
    }
}

/// UI state of the page.
#[derive(Default)]
pub struct State {
    /// Text of the Riot ID search field.
    search: String,
    /// Search in progress.
    lookup: Option<Task<Summoner>>,
    /// Error of the last search.
    lookup_error: Option<String>,
    tabs: Vec<PlayerTab>,
    active: usize,
    /// A sample player is shown without the client (snapshot mode).
    demo: bool,
    /// PUUID the self tab was opened for (reopened after an account change).
    self_puuid: String,
    /// True once persisted pinned tabs have been restored for this session.
    pins_loaded: bool,
    /// True while the `+` friends picker popover is open.
    friends_open: bool,
    /// Focus the search input inside the friends popover on the next frame.
    friends_focus: bool,
    /// Filter text inside the friends popover.
    friends_filter: String,
    /// Loaded League friends, sorted online/in-game first.
    friends: Vec<Friend>,
    /// In-flight friends fetch.
    friends_task: Option<Task<Vec<Friend>>>,
    /// Last friends fetch error, if any.
    friends_error: Option<String>,
}

impl State {
    /// Opens (or focuses) a player's tab.
    /// Shows the user's own tab (the first one once the account is known).
    pub fn show_self(&mut self) {
        self.active = self.tabs.iter().position(|t| t.puuid == self.self_puuid).unwrap_or(0);
    }

    pub fn open(&mut self, puuid: &str, summoner: Option<Summoner>) {
        if puuid.is_empty() {
            return;
        }
        if let Some(i) = self.tabs.iter().position(|t| t.puuid == puuid) {
            self.active = i;
            return;
        }
        self.tabs.push(PlayerTab::new(puuid.to_string(), summoner));
        self.active = self.tabs.len() - 1;
    }

    /// Restores pinned player tabs from `client.json` without changing the active tab.
    fn restore_pinned(&mut self) {
        if self.pins_loaded {
            return;
        }
        self.pins_loaded = true;
        let pinned = lcu::config::get().pinned_players;
        if pinned.is_empty() {
            return;
        }
        let active_puuid = self.tabs.get(self.active).map(|t| t.puuid.clone());
        let mut insert_at = usize::from(self.tabs.first().is_some_and(|t| t.puuid == self.self_puuid));
        for pp in pinned {
            if pp.puuid.is_empty() || pp.puuid == self.self_puuid || self.tabs.iter().any(|t| t.puuid == pp.puuid) {
                continue;
            }
            let sm = (!pp.game_name.is_empty()).then(|| Summoner {
                puuid: pp.puuid.clone(),
                game_name: pp.game_name,
                tag_line: pp.tag_line,
                profile_icon: pp.profile_icon,
                ..Default::default()
            });
            self.tabs.insert(insert_at, PlayerTab::new(pp.puuid, sm));
            insert_at += 1;
        }
        if let Some(cur) = active_puuid {
            if let Some(pos) = self.tabs.iter().position(|t| t.puuid == cur) {
                self.active = pos;
            }
        }
    }

    /// Refreshes the friends list in the background.
    fn refresh_friends(&mut self) {
        self.friends_error = None;
        self.friends_task = Some(Task::spawn(fetch_friends));
    }

    /// Starts a Riot ID search from an external caller (e.g. command palette).
    pub fn search_riot_id(&mut self, query: String) {
        self.search = query;
        self.search();
    }

    /// Starts a Riot ID search.
    fn search(&mut self) {
        let q = self.search.trim().to_string();
        if history::parse_riot_id(&q).is_none() {
            self.lookup_error = Some(tr("Enter a Riot ID as name#tag").into());
            return;
        }
        self.lookup_error = None;
        self.lookup = Some(Task::spawn(move || history::lookup(&q)));
    }
}

/// Renders the full 10-player match scoreboard (identical to Match history)
/// inside a standalone container such as the recording stats modal.
/// Returns `(puuid, label)` if the user clicked a player's name.
pub fn match_details(ui: &mut Ui, g: &Game, me: &str, width: f32) -> Option<(String, String)> {
    let mut open: Option<OpenPlayer> = None;
    details::meta(ui, g, true);
    ui.add_space(14.0);
    details::details(ui, g, me, width, &mut open);
    open.map(|o| (o.puuid, o.label))
}

/// Draws the page.
pub fn ui(ui: &mut Ui, st: &mut State) {
    let mut go = false;
    super::widgets::header(ui, super::Page::History, |ui| {
        let r = theme::search_field(ui, &mut st.search, 260.0);
        if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
            go = true;
        }
        if st.lookup.as_ref().is_some_and(Task::is_pending) {
            ui.spinner();
        } else if theme::button(ui, Kind::Secondary, Some(ic::MAGNIFYING_GLASS), tr("Find player")).clicked() {
            go = true;
        }
    });
    if !st.demo && !super::require_connection(ui) {
        return;
    }
    if go {
        st.search();
    }
    if let Some(r) = st.lookup.as_mut().and_then(Task::poll) {
        match r {
            Ok(s) => {
                let puuid = s.puuid.clone();
                st.open(&puuid, Some(s));
                st.search.clear();
            }
            Err(e) => st.lookup_error = Some(e),
        }
    }
    // The connected player always has the first tab.
    let snap = lcu::snapshot();
    let me = snap.my_puuid().to_string();
    if !me.is_empty() && st.self_puuid != me {
        st.self_puuid = me.clone();
        // The tab being looked at stays the active one (a player opened from
        // another page before this one was ever drawn).
        let current = st.tabs.get(st.active).map(|t| t.puuid.clone());
        st.tabs.retain(|t| t.puuid != me);
        // Local records (tags, games met) are per account: those loaded under
        // the previous one would be shown, and saved, under the new one.
        for t in &mut st.tabs {
            t.saved = None;
            t.tag_text = None;
            t.reload_saved();
        }
        let sm = snap.me().and_then(Summoner::parse);
        st.tabs.insert(0, PlayerTab::new(me.clone(), sm));
        st.active = current.and_then(|p| st.tabs.iter().position(|t| t.puuid == p)).unwrap_or(0);
    }
    if !st.demo {
        st.restore_pinned();
    }
    if let Some(r) = st.friends_task.as_mut().and_then(Task::poll) {
        match r {
            Ok(list) => st.friends = list,
            Err(e) => st.friends_error = Some(e),
        }
    }
    for t in &mut st.tabs {
        let had = t.summoner.is_some();
        t.poll();
        // Keep cached name/icon of pinned players up to date for instant display next launch.
        if !had {
            if let Some(sm) = &t.summoner {
                let puuid = t.puuid.clone();
                let (gn, tl, icon) = (sm.game_name.clone(), sm.tag_line.clone(), sm.profile_icon);
                if lcu::config::shared().pinned_players.iter().any(|p| p.puuid == puuid) {
                    lcu::config::update(|c| {
                        if let Some(p) = c.pinned_players.iter_mut().find(|p| p.puuid == puuid) {
                            p.game_name = gn;
                            p.tag_line = tl;
                            p.profile_icon = icon;
                        }
                    });
                }
            }
        }
    }

    let mut open: Option<OpenPlayer> = None;
    egui::ScrollArea::vertical().id_salt("history").auto_shrink([false, false]).show(ui, |ui| {
        egui::Frame::none().inner_margin(Margin { left: 28.0, right: 28.0, top: 16.0, bottom: 40.0 }).show(ui, |ui| {
            if let Some(e) = &st.lookup_error {
                ui.label(RichText::new(e).size(12.5).color(p().red));
                ui.add_space(6.0);
            }
            tab_strip(ui, st);
            ui.add_space(14.0);
            let Some(tab) = st.tabs.get_mut(st.active) else {
                ui.label(theme::secondary(tr("Search a player by Riot ID to see their games."), 13.5));
                return;
            };
            player_header(ui, tab);
            ui.add_space(14.0);
            let width = ui.available_width();
            if lp::ui(ui, tab, width) {
                ui.add_space(16.0);
            }
            // Side column next to the list on wide windows, above it otherwise.
            if width >= 880.0 {
                let side_w = 310.0;
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = 18.0;
                    ui.allocate_ui_with_layout(vec2(side_w, 0.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                        ui.set_width(side_w);
                        side::ui(ui, tab, side_w, &mut open);
                    });
                    let list_w = ui.available_width();
                    ui.allocate_ui_with_layout(vec2(list_w, 0.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                        ui.set_width(list_w);
                        list::ui(ui, tab, list_w, &mut open);
                    });
                });
            } else {
                side::ui(ui, tab, width, &mut open);
                ui.add_space(16.0);
                list::ui(ui, tab, width, &mut open);
            }
        });
    });
    if let Some(o) = open {
        let label = o.label.clone();
        let sm = history::parse_riot_id(&label).map(|(n, t)| Summoner { puuid: o.puuid.clone(), game_name: n, tag_line: t, ..Default::default() });
        st.open(&o.puuid, sm);
    }
}

/// True when `puuid` is currently pinned in `client.json`.
fn is_pinned(puuid: &str) -> bool {
    lcu::config::shared().pinned_players.iter().any(|p| p.puuid == puuid)
}

/// Toggles pin state for tab `idx`, persisting in `client.json` and keeping
/// pinned tabs grouped right after the self tab.
fn toggle_pin(st: &mut State, idx: usize) {
    let Some(t) = st.tabs.get(idx) else { return };
    if t.puuid == st.self_puuid {
        return;
    }
    let puuid = t.puuid.clone();
    let active_puuid = st.tabs.get(st.active).map(|x| x.puuid.clone());
    if is_pinned(&puuid) {
        lcu::config::update(|c| c.pinned_players.retain(|p| p.puuid != puuid));
    } else {
        let (game_name, tag_line, profile_icon) = t
            .summoner
            .as_ref()
            .map(|s| (s.game_name.clone(), s.tag_line.clone(), s.profile_icon))
            .unwrap_or_default();
        lcu::config::update(|c| {
            if !c.pinned_players.iter().any(|p| p.puuid == puuid) {
                c.pinned_players.push(PinnedPlayer { puuid: puuid.clone(), game_name, tag_line, profile_icon });
            }
        });
        // Move the newly pinned tab right after the existing pinned tabs.
        let tab = st.tabs.remove(idx);
        let pinned_ids: Vec<String> = lcu::config::shared().pinned_players.iter().map(|p| p.puuid.clone()).collect();
        let mut target = usize::from(st.tabs.first().is_some_and(|x| x.puuid == st.self_puuid));
        while target < st.tabs.len() && pinned_ids.iter().any(|id| *id == st.tabs[target].puuid) {
            target += 1;
        }
        st.tabs.insert(target, tab);
    }
    if let Some(cur) = active_puuid {
        if let Some(pos) = st.tabs.iter().position(|x| x.puuid == cur) {
            st.active = pos;
        }
    }
}

/// Player tabs with pin/close buttons and a `+` quick-open friends picker.
fn tab_strip(ui: &mut Ui, st: &mut State) {
    let c = p();
    let pinned_set: Vec<String> = lcu::config::shared().pinned_players.iter().map(|p| p.puuid.clone()).collect();
    let mut close = None;
    let mut pin_toggle = None;
    let mut plus_rect = Rect::NOTHING;
    let mut plus_clicked = false;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
        for (i, t) in st.tabs.iter().enumerate() {
            let selected = i == st.active;
            let is_self = t.puuid == st.self_puuid;
            let pinned = !is_self && pinned_set.iter().any(|id| *id == t.puuid);
            let label = if is_self { trf("{name}  ·  You", &[("name", &t.label())]) } else { t.label() };
            let fill = if selected { c.selected } else { c.control };
            let mut pin_rect = None;
            let mut close_rect = None;
            let r = egui::Frame::none()
                .fill(fill)
                .rounding(Rounding::same(8.0))
                .stroke(Stroke::new(1.0_f32, if selected { c.accent.gamma_multiply(0.6) } else { c.separator }))
                .inner_margin(Margin::symmetric(10.0, 5.0))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        let icon = t.summoner.as_ref().map(|s| s.profile_icon).unwrap_or(0);
                        if icon > 0 {
                            super::widgets::asset_image(ui, &assets::profile_icon(icon), 18.0, 9.0);
                        }
                        ui.label(if selected { theme::bold(label, 13.0) } else { theme::text(label, 13.0) });
                        if t.page_loading() {
                            ui.add(egui::Spinner::new().size(12.0));
                        }
                        if !is_self {
                            let pin_col = if pinned { c.accent } else { c.text3 };
                            let pin_glyph = if pinned {
                                RichText::new(icf::PUSH_PIN).font(FontId::new(12.0, theme::fill_family())).color(pin_col)
                            } else {
                                RichText::new(ic::PUSH_PIN).size(12.0).color(pin_col)
                            };
                            pin_rect = Some(ui.label(pin_glyph).rect.expand(3.0));
                            close_rect = Some(ui.label(RichText::new(ic::X).size(12.0).color(c.text3)).rect.expand(3.0));
                        }
                    });
                });
            let tab = r.response.interact(Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
            if !is_self {
                tab.context_menu(|ui| {
                    theme::menu_style(ui);
                    let pin_label = if pinned { tr("Unpin tab") } else { tr("Pin tab") };
                    if ui.button(format!("{}  {pin_label}", ic::PUSH_PIN)).clicked() {
                        pin_toggle = Some(i);
                        ui.close_menu();
                    }
                    if ui.button(format!("{}  {}", ic::X, tr("Close"))).clicked() {
                        close = Some(i);
                        ui.close_menu();
                    }
                });
            }
            // Pin and close buttons are registered after the tab so they sit on top.
            let pbtn = pin_rect.map(|rect| {
                ui.interact(rect, egui::Id::new(("player-tab-pin", &t.puuid)), Sense::click())
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .on_hover_text(if pinned { tr("Unpin tab") } else { tr("Pin tab") })
            });
            if let Some(pb) = &pbtn {
                if pb.hovered() && !pinned {
                    ui.painter().text(pb.rect.center(), Align2::CENTER_CENTER, ic::PUSH_PIN, FontId::proportional(12.0), c.text);
                }
            }
            let x = close_rect.map(|rect| {
                ui.interact(rect, egui::Id::new(("player-tab-close", &t.puuid)), Sense::click())
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
            });
            if let Some(x) = &x {
                if x.hovered() {
                    ui.painter().text(x.rect.center(), Align2::CENTER_CENTER, ic::X, FontId::proportional(12.0), c.text);
                }
            }
            if pbtn.as_ref().is_some_and(|p| p.clicked()) {
                pin_toggle = Some(i);
            } else if x.as_ref().is_some_and(|x| x.clicked()) || (!is_self && tab.middle_clicked()) {
                close = Some(i);
            } else if tab.clicked() {
                st.active = i;
            }
        }
        // Small `+` button right next to the tabs: opens the League friends picker.
        if !st.demo {
            let plus = egui::Frame::none()
                .fill(if st.friends_open { c.selected } else { c.control })
                .rounding(Rounding::same(8.0))
                .stroke(Stroke::new(1.0_f32, if st.friends_open { c.accent.gamma_multiply(0.6) } else { c.separator }))
                .inner_margin(Margin::symmetric(9.0, 5.0))
                .show(ui, |ui| {
                    ui.label(RichText::new(ic::PLUS).size(13.0).color(if st.friends_open { c.text } else { c.text2 }));
                });
            let presp = plus
                .response
                .interact(Sense::click())
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .on_hover_text(tr("Open a friend's stats"));
            plus_rect = presp.rect;
            if presp.clicked() {
                plus_clicked = true;
            }
        }
    });
    if plus_clicked {
        st.friends_open = !st.friends_open;
        if st.friends_open {
            st.friends_filter.clear();
            st.friends_focus = true;
            st.refresh_friends();
        }
    }
    if st.friends_open {
        friends_popover(ui, st, plus_rect, plus_clicked);
    }
    if let Some(i) = pin_toggle {
        toggle_pin(st, i);
    }
    if let Some(i) = close {
        let puuid = st.tabs[i].puuid.clone();
        if is_pinned(&puuid) {
            lcu::config::update(|c| c.pinned_players.retain(|p| p.puuid != puuid));
        }
        st.tabs.remove(i);
        if st.active > i || st.active >= st.tabs.len() {
            st.active = st.active.saturating_sub(1);
        }
    }
}

/// Floating friends list popover anchored under the `+` tab button.
fn friends_popover(ui: &mut Ui, st: &mut State, anchor: Rect, just_opened: bool) {
    let c = p();
    let popup_w = 304.0;
    let screen = ui.ctx().screen_rect();
    let x = anchor.left().min(screen.right() - popup_w - 16.0).max(screen.left() + 12.0);
    let y = anchor.bottom() + 6.0;
    let mut pick: Option<Friend> = None;
    let area = egui::Area::new(egui::Id::new("history_friends_popup"))
        .order(Order::Foreground)
        .fixed_pos(pos2(x, y))
        .show(ui.ctx(), |ui| {
            theme::popup_frame().inner_margin(Margin::same(12.0)).show(ui, |ui| {
                let inner_w = popup_w - 24.0;
                ui.set_width(inner_w);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    // Allocate the refresh button on the right first so it can
                    // never overlap the search field's rounded border.
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if st.friends_task.as_ref().is_some_and(Task::is_pending) {
                            let (r, _) = ui.allocate_exact_size(vec2(32.0, 32.0), Sense::hover());
                            ui.put(r, egui::Spinner::new().size(14.0));
                        } else if theme::icon_button(ui, ic::ARROW_CLOCKWISE, false, tr("Refresh")).clicked() {
                            st.refresh_friends();
                        }
                        let search_w = ui.available_width().max(120.0);
                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                            let sr = theme::search_field(ui, &mut st.friends_filter, search_w);
                            if st.friends_focus {
                                sr.request_focus();
                                st.friends_focus = false;
                            }
                        });
                    });
                });
                ui.add_space(8.0);
                let q = st.friends_filter.trim().to_lowercase();
                // Connected Lookout peers with a linked League account (from local SQLite).
                let my_puuid = lcu::snapshot().my_puuid().to_string();
                let peers: Vec<crate::db::PeerAccountRow> = crate::db::Db::open(&crate::paths::get().db)
                    .map(|db| db.peer_accounts())
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|p| !p.puuid.is_empty() && p.puuid != my_puuid)
                    .filter(|p| {
                        if q.is_empty() {
                            return true;
                        }
                        let rid = format!("{}#{}", p.game_name, p.tag_line).to_lowercase();
                        rid.contains(&q) || p.peer_name.to_lowercase().contains(&q)
                    })
                    .collect();
                let peer_puuids: std::collections::HashSet<&str> = peers.iter().map(|p| p.puuid.as_str()).collect();
                let filtered: Vec<Friend> = st
                    .friends
                    .iter()
                    .filter(|f| !peer_puuids.contains(f.puuid.as_str()))
                    .filter(|f| q.is_empty() || f.riot_id().to_lowercase().contains(&q))
                    .cloned()
                    .collect();
                if peers.is_empty() && filtered.is_empty() {
                    if let Some(err) = &st.friends_error {
                        ui.label(RichText::new(err).size(12.0).color(c.red));
                        return;
                    }
                    let msg = if st.friends_task.as_ref().is_some_and(Task::is_pending) {
                        tr("Loading…")
                    } else if st.friends.is_empty() {
                        tr("No friends found.")
                    } else {
                        tr("No matching friend.")
                    };
                    ui.label(theme::secondary(msg, 12.5));
                    return;
                }
                let has_online = filtered.iter().any(Friend::is_online);
                let has_offline = filtered.iter().any(|f| !f.is_online());
                let show_headers = (has_online && has_offline) || (!peers.is_empty() && !filtered.is_empty());
                egui::ScrollArea::vertical().id_salt("history_friends_scroll").max_height(340.0).auto_shrink([false, true]).show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    if !peers.is_empty() {
                        ui.label(theme::secondary(tr("Connected in Lookout"), 11.0));
                        ui.add_space(2.0);
                        for peer in &peers {
                            let already_open = st.tabs.iter().any(|t| t.puuid == peer.puuid);
                            let row_h = 34.0;
                            let (row, rresp) = ui.allocate_exact_size(vec2(ui.available_width(), row_h), Sense::click());
                            if rresp.hovered() {
                                ui.painter().rect_filled(row, Rounding::same(6.0), c.control);
                            }
                            let icon_rect = Rect::from_min_size(pos2(row.left() + 6.0, row.center().y - 11.0), vec2(22.0, 22.0));
                            if peer.profile_icon > 0 {
                                let mut ic_ui = ui.new_child(egui::UiBuilder::new().max_rect(icon_rect));
                                super::widgets::asset_image(&mut ic_ui, &assets::profile_icon(peer.profile_icon), 22.0, 11.0);
                            } else {
                                ui.painter().circle_filled(icon_rect.center(), 11.0, c.separator);
                            }
                            let dot_pos = pos2(icon_rect.right() - 2.0, icon_rect.bottom() - 2.0);
                            ui.painter().circle(dot_pos, 3.8, c.accent, Stroke::new(1.5_f32, c.popup));

                            let badge = if peer.peer_name.is_empty() { "Lookout".to_string() } else { peer.peer_name.clone() };
                            let status_g = ui.painter().layout_no_wrap(badge, FontId::proportional(11.0), c.text2);
                            let status_x = row.right() - 8.0 - status_g.size().x;
                            ui.painter().galley(pos2(status_x, row.center().y - status_g.size().y / 2.0), status_g, Color32::WHITE);

                            let name_left = icon_rect.right() + 8.0;
                            let name_w = (status_x - name_left - 8.0).max(20.0);
                            let name_rect = Rect::from_min_size(pos2(name_left, row.top()), vec2(name_w, row_h));
                            let mut nchild = ui.new_child(egui::UiBuilder::new().max_rect(name_rect).layout(Layout::left_to_right(Align::Center)));
                            nchild.spacing_mut().item_spacing.x = 4.0;
                            let display_name = if peer.game_name.is_empty() { &peer.peer_name } else { &peer.game_name };
                            nchild.add(egui::Label::new(RichText::new(display_name).size(12.5).color(c.text)).truncate());
                            if !peer.tag_line.is_empty() {
                                nchild.add(egui::Label::new(RichText::new(format!("#{}", peer.tag_line)).size(11.5).color(c.text3)).truncate());
                            }
                            if already_open {
                                nchild.label(RichText::new("•").size(12.0).color(c.accent));
                            }
                            if rresp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                                pick = Some(Friend {
                                    puuid: peer.puuid.clone(),
                                    game_name: peer.game_name.clone(),
                                    tag_line: peer.tag_line.clone(),
                                    icon: peer.profile_icon,
                                    availability: "chat".into(),
                                    game_status: String::new(),
                                });
                            }
                        }
                        if !filtered.is_empty() {
                            ui.add_space(6.0);
                        }
                    }
                    let mut in_offline = false;
                    if show_headers && has_online {
                        ui.label(theme::secondary(tr("Online"), 11.0));
                        ui.add_space(2.0);
                    }
                    for f in &filtered {
                        if show_headers && !in_offline && !f.is_online() {
                            in_offline = true;
                            ui.add_space(6.0);
                            ui.label(theme::secondary(tr("Offline"), 11.0));
                            ui.add_space(2.0);
                        }
                        let already_open = st.tabs.iter().any(|t| t.puuid == f.puuid);
                        let (status_text, dot_col) = f.status_badge();
                        let row_h = 34.0;
                        let (row, rresp) = ui.allocate_exact_size(vec2(ui.available_width(), row_h), Sense::click());
                        if rresp.hovered() {
                            ui.painter().rect_filled(row, Rounding::same(6.0), c.control);
                        }
                        let icon_rect = Rect::from_min_size(pos2(row.left() + 6.0, row.center().y - 11.0), vec2(22.0, 22.0));
                        if f.icon > 0 {
                            let mut ic_ui = ui.new_child(egui::UiBuilder::new().max_rect(icon_rect));
                            super::widgets::asset_image(&mut ic_ui, &assets::profile_icon(f.icon), 22.0, 11.0);
                        } else {
                            ui.painter().circle_filled(icon_rect.center(), 11.0, c.separator);
                        }
                        // Status dot overlapping bottom-right of avatar.
                        let dot_pos = pos2(icon_rect.right() - 2.0, icon_rect.bottom() - 2.0);
                        ui.painter().circle(dot_pos, 3.8, dot_col, Stroke::new(1.5_f32, c.popup));

                        // Right-side status text.
                        let status_g = ui.painter().layout_no_wrap(
                            status_text.to_string(),
                            FontId::proportional(11.0),
                            if f.is_online() { dot_col } else { c.text3 },
                        );
                        let status_x = row.right() - 8.0 - status_g.size().x;
                        ui.painter().galley(pos2(status_x, row.center().y - status_g.size().y / 2.0), status_g, Color32::WHITE);

                        // Name#TAG truncated to leave room for the status label.
                        let name_left = icon_rect.right() + 8.0;
                        let name_w = (status_x - name_left - 8.0).max(20.0);
                        let name_rect = Rect::from_min_size(pos2(name_left, row.top()), vec2(name_w, row_h));
                        let mut nchild = ui.new_child(egui::UiBuilder::new().max_rect(name_rect).layout(Layout::left_to_right(Align::Center)));
                        nchild.spacing_mut().item_spacing.x = 4.0;
                        let name_col = if f.is_online() { c.text } else { c.text2 };
                        nchild.add(egui::Label::new(RichText::new(&f.game_name).size(12.5).color(name_col)).truncate());
                        if !f.tag_line.is_empty() {
                            nchild.add(egui::Label::new(RichText::new(format!("#{}", f.tag_line)).size(11.5).color(c.text3)).truncate());
                        }
                        if already_open {
                            nchild.label(RichText::new("•").size(12.0).color(c.accent));
                        }
                        if rresp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                            pick = Some(f.clone());
                        }
                    }
                });
            });
        });
    if let Some(f) = pick {
        let sm = Summoner {
            puuid: f.puuid.clone(),
            game_name: f.game_name,
            tag_line: f.tag_line,
            profile_icon: f.icon,
            ..Default::default()
        };
        st.open(&f.puuid, Some(sm));
        st.friends_open = false;
        return;
    }
    let esc = ui.input(|i| i.key_pressed(egui::Key::Escape));
    let outside_click = !just_opened
        && ui.input(|i| i.pointer.any_pressed())
        && ui
            .input(|i| i.pointer.interact_pos())
            .is_some_and(|pos| !area.response.rect.contains(pos) && !anchor.contains(pos));
    if esc || outside_click {
        st.friends_open = false;
    }
}

/// Profile icon, level, Riot ID, ranked lines and the refresh button.
fn player_header(ui: &mut Ui, tab: &mut PlayerTab) {
    let c = p();
    theme::card().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 16.0;
            let (icon, level, private) = tab
                .summoner
                .as_ref()
                .map(|s| (s.profile_icon, s.level, s.privacy == "PRIVATE"))
                .unwrap_or((0, 0, false));
            let r = super::widgets::asset_image(ui, &assets::profile_icon(icon), 64.0, 14.0);
            if level > 0 {
                // Level badge straddling the bottom edge of the icon.
                let g = ui.painter().layout_no_wrap(level.to_string(), egui::FontId::new(11.0, theme::bold_family()), c.text);
                let badge = egui::Rect::from_center_size(r.rect.center_bottom(), vec2(g.size().x + 14.0, 18.0));
                ui.painter().rect_filled(badge, Rounding::same(9.0), c.control);
                ui.painter().rect_stroke(badge, Rounding::same(9.0), egui::Stroke::new(1.0_f32, c.separator));
                let gs = g.size();
                ui.painter().galley(badge.center() - gs / 2.0, g, c.text);
            }
            ui.vertical(|ui| {
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    let (name, tag) = tab.summoner.as_ref().map(|s| (s.game_name.clone(), s.tag_line.clone())).unwrap_or_default();
                    ui.label(theme::bold(if name.is_empty() { tr("Loading…").to_string() } else { name }, 20.0));
                    if !tag.is_empty() {
                        ui.label(theme::secondary(format!("#{tag}"), 16.0));
                    }
                    if private {
                        theme::pill(ui, tr("Private profile"), c.yellow);
                    }
                });
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 22.0;
                    match &tab.ranked {
                        Some(r) => {
                            for (label, q) in [(tr("Solo/Duo"), r.solo()), (tr("Flex"), r.flex())] {
                                ui.vertical(|ui| {
                                    ui.label(theme::secondary(label, 11.5));
                                    ui.label(theme::bold(q.label(), 13.5));
                                    if q.losses > 0 {
                                        ui.label(theme::secondary(
                                            trf("{w}W {l}L · {rate}%", &[("w", &q.wins), ("l", &q.losses), ("rate", &format!("{:.0}", q.win_rate() * 100.0))]),
                                            11.5,
                                        ));
                                    } else if q.wins > 0 {
                                        ui.label(theme::secondary(trf("{n} wins", &[("n", &q.wins)]), 11.5));
                                    }
                                });
                            }
                        }
                        None => {
                            ui.label(theme::secondary(tr("Ranked: loading…"), 12.5));
                        }
                    }
                });
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if theme::button(ui, Kind::Secondary, Some(ic::ARROW_CLOCKWISE), tr("Refresh")).clicked() {
                    tab.reload();
                }
            });
        });
    });
}

/// Details of a game (score, both teams, stats, damage bars), for other
/// pages of the section. `me` is highlighted. Returns the PUUID of a
/// player whose name was clicked ("Open match history").
pub(super) fn game_details_panel(ui: &mut Ui, g: &Game, me: &str, width: f32) -> Option<String> {
    let mut open = None;
    details::details(ui, g, me, width, &mut open);
    open.map(|o: OpenPlayer| o.puuid)
}

/// Date, length, patch and number of a game on one line, for the title of
/// a details dialog.
pub(super) fn game_meta(ui: &mut Ui, g: &Game) {
    details::meta(ui, g, false);
}

// ---------------------------------------------------------------- Snapshot samples

/// Sample game for the snapshot scenes. Names and numbers are invented.
pub(super) fn demo_game() -> Game {
    use crate::lcu::history::{Objective, Outcome, Participant, Team};
    // (name, tag, champion, level, k, d, a, damage, taken, gold, cs, vision, items)
    type Demo = (&'static str, &'static str, i64, i64, i64, i64, i64, i64, i64, i64, i64, i64, [i64; 7]);
    const PLAYERS: [Demo; 10] = [
        ("Oakshield", "EUW", 86, 18, 7, 6, 6, 36_000, 25_900, 14_700, 276, 16, [6631, 3047, 3053, 3071, 6333, 3026, 3340]),
        ("Nightglass", "EUW", 64, 18, 12, 5, 11, 43_100, 42_300, 19_100, 274, 31, [6692, 3111, 3071, 3156, 6333, 3026, 3364]),
        ("Paper Crane", "0001", 103, 16, 8, 7, 6, 36_500, 25_100, 13_500, 202, 36, [6655, 3020, 4645, 3089, 3135, 3157, 3363]),
        ("Lumen", "4ever", 222, 17, 9, 6, 9, 30_900, 22_700, 17_900, 263, 29, [3031, 3006, 3094, 3036, 3072, 3046, 3363]),
        ("Tidecaller with a long name", "EUW", 89, 15, 2, 6, 19, 12_400, 25_700, 9_700, 18, 88, [3190, 3111, 3109, 3050, 3860, 2055, 3364]),
        ("Redwind", "6969", 122, 18, 5, 9, 4, 21_000, 46_200, 12_900, 224, 29, [6630, 3047, 3053, 3742, 3075, 1028, 3340]),
        ("Velvet", "777", 254, 17, 4, 9, 12, 24_700, 60_400, 14_700, 251, 39, [6692, 3111, 3071, 3053, 3026, 3742, 3364]),
        ("Starling", "EUW", 134, 17, 7, 7, 5, 31_000, 18_800, 14_500, 206, 11, [6655, 3020, 3089, 3135, 3157, 4645, 3363]),
        ("Kitsune", "fvh", 145, 17, 13, 7, 4, 36_300, 29_000, 18_300, 285, 10, [3031, 3006, 3094, 3036, 3072, 0, 3363]),
        ("Anchor", "EUW", 111, 15, 1, 6, 20, 6_500, 27_700, 9_500, 34, 100, [3190, 3111, 3109, 3050, 3860, 0, 3364]),
    ];
    let participants = PLAYERS
        .iter()
        .enumerate()
        .map(|(i, &(name, tag, champion_id, level, kills, deaths, assists, damage, taken, gold, cs, vision, items))| {
            let blue = i < 5;
            Participant {
                puuid: format!("p{}", i + 1),
                participant_id: i as i64 + 1,
                game_name: name.into(),
                tag_line: tag.into(),
                champion_id,
                team_id: if blue { 100 } else { 200 },
                team_key: if blue { "TEAM-100" } else { "TEAM-200" }.into(),
                items,
                spells: [4, if i % 5 == 1 { 11 } else { 14 }],
                level,
                kills,
                deaths,
                assists,
                kda: (kills + assists) as f64 / deaths.max(1) as f64,
                kill_participation: (kills + assists) as f64 / if blue { 38.0 } else { 30.0 },
                damage_to_champions: damage,
                damage_taken: taken,
                gold_earned: gold,
                cs,
                vision_score: vision,
                win: blue,
                outcome: if blue { Outcome::Win } else { Outcome::Loss },
                ..Default::default()
            }
        })
        .collect();
    let team = |team_id: i64, towers: i64, dragons: i64, barons: i64, grubs: i64, bans: &[i64]| Team {
        team_id,
        win: team_id == 100,
        bans: bans.iter().enumerate().map(|(i, c)| (*c, i as i64 + 1)).collect(),
        tower: Objective { kills: towers, ..Default::default() },
        dragon: Objective { kills: dragons, ..Default::default() },
        baron: Objective { kills: barons, ..Default::default() },
        horde: Objective { kills: grubs, ..Default::default() },
        ..Default::default()
    };
    Game {
        id: 8_072_461_760,
        created_ms: 1_796_935_740_000,
        duration_s: 1972,
        queue_id: 420,
        map_id: 11,
        version: "16.24.1".into(),
        participants,
        teams: vec![team(100, 11, 4, 0, 0, &[157, 238, 555, 84, 91]), team(200, 4, 1, 2, 3, &[119, 67, 412, 53])],
        ..Default::default()
    }
}

impl State {
    /// Shows a sample player (snapshot scene `league-history-demo`), or goes
    /// back to the real tabs.
    pub fn set_demo(&mut self, on: bool) {
        self.demo = on;
        self.tabs.retain(|t| t.puuid != "p2");
        if !on {
            return;
        }
        let base = demo_game();
        let games: Vec<Arc<Game>> = (0..6)
            .map(|k| {
                let mut g = base.clone();
                g.id += k;
                g.created_ms = players::now_ms() - (k * 5 + 1) * 3_600_000;
                // Every other game is lost: both results show up in the list.
                if k % 2 == 1 {
                    for p in &mut g.participants {
                        p.win = !p.win;
                        p.outcome = if p.win { history::Outcome::Win } else { history::Outcome::Loss };
                    }
                }
                Arc::new(g)
            })
            .collect();
        let mut tab = PlayerTab {
            puuid: "p2".into(),
            summoner: Some(Summoner { puuid: "p2".into(), game_name: "Nightglass".into(), tag_line: "EUW".into(), level: 412, ..Default::default() }),
            summoner_task: None,
            ranked: Some(Ranked {
                queues: vec![history::RankedQueue { queue: "RANKED_SOLO_5x5".into(), tier: "DIAMOND".into(), division: "II".into(), lp: 50, wins: 124, losses: 90, ..Default::default() }],
            }),
            ranked_task: None,
            mastery: vec![Mastery { champion_id: 64, level: 37, points: 412_000, ..Default::default() }],
            mastery_task: None,
            saved: None,
            saved_task: None,
            tag_text: None,
            filter: QueueFilter::All,
            analysis: analysis::analyze_games(&games, &HashMap::new(), "p2", analysis::Options::default()),
            relations: analysis::relationships(&games, "p2"),
            expanded: games.first().map(|g| g.id),
            games,
            next_start: 0,
            has_more: false,
            source: Some(Source::Sgp),
            fallback: None,
            page_task: None,
            page_error: None,
            inspected: None,
            inspect_task: None,
            inspect_error: None,
            lp_queue: 0,
            lp_range: 0,
            lp_entries: Vec::new(),
            lp_by_game: HashMap::new(),
            lp_loaded_at: None,
        };
        tab.tag_text = Some(String::new());
        self.tabs.push(tab);
        self.active = self.tabs.len() - 1;
    }
}

// ---------------------------------------------------------------- Shared formatting

/// `MM-DD HH:MM` in local time.
pub(super) fn fmt_date(ms: i64) -> String {
    use chrono::TimeZone;
    chrono::Local.timestamp_millis_opt(ms).single().map(|d| d.format("%m-%d %H:%M").to_string()).unwrap_or_default()
}

/// "5 min ago", "3 h ago", "2 d ago".
pub(super) fn fmt_ago(ms: i64) -> String {
    let now = players::now_ms();
    let s = ((now - ms) / 1000).max(0);
    match s {
        0..=59 => tr("just now").into(),
        60..=3599 => trf("{n} min ago", &[("n", &(s / 60))]),
        3600..=86_399 => trf("{n} h ago", &[("n", &(s / 3600))]),
        _ => trf("{n} d ago", &[("n", &(s / 86_400))]),
    }
}

/// `mm:ss` (or `h:mm:ss`).
pub(super) fn fmt_duration(secs: i64) -> String {
    let secs = secs.max(0);
    if secs >= 3600 {
        format!("{}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60)
    } else {
        format!("{}:{:02}", secs / 60, secs % 60)
    }
}

/// `12.3k` for thousands, plain below.
pub(super) fn fmt_k(n: i64) -> String {
    if n.abs() >= 1000 {
        format!("{:.1}k", n as f64 / 1000.0)
    } else {
        n.to_string()
    }
}

/// Colour of a result.
pub(super) fn outcome_color(o: history::Outcome) -> egui::Color32 {
    let c = p();
    match o {
        history::Outcome::Win => c.green,
        history::Outcome::Loss => c.red,
        _ => c.text3,
    }
}

/// UI name of a lane position.
pub(super) fn position_name(pos: &str) -> &'static str {
    match pos {
        "TOP" => tr("Top"),
        "JUNGLE" => tr("Jungle"),
        "MIDDLE" => tr("Mid"),
        "BOTTOM" => tr("Bot"),
        "UTILITY" => tr("Support"),
        _ => "",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats() {
        assert_eq!(fmt_duration(1805), "30:05");
        assert_eq!(fmt_duration(3725), "1:02:05");
        assert_eq!(fmt_k(12_345), "12.3k");
        assert_eq!(fmt_k(950), "950");
        assert_eq!(position_name("UTILITY"), "Support");
    }
}
