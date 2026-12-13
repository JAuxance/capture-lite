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
#[path = "history_side.rs"]
mod side;

use crate::i18n::{tr, trf};
use crate::lcu::analysis::{self, Analysis, Relationship};
use crate::lcu::history::{self, Game, MatchPage, Mastery, QueueFilter, Ranked, Source, Summoner, Task};
use crate::lcu::players::{self, PlayerWithGames};
use crate::lcu::{self, assets};
use crate::theme::{self, p, Kind};
use eframe::egui::{self, vec2, Margin, RichText, Rounding, Sense, Ui};
use egui_phosphor::regular as ic;
use std::collections::HashMap;
use std::sync::Arc;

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
                }
                Err(e) => self.page_error = Some(e),
            }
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
    for t in &mut st.tabs {
        t.poll();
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
            ui.add_space(16.0);
            let width = ui.available_width();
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

/// Player tabs with close buttons (the self tab cannot be closed).
fn tab_strip(ui: &mut Ui, st: &mut State) {
    let c = p();
    let mut close = None;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
        for (i, t) in st.tabs.iter().enumerate() {
            let selected = i == st.active;
            let is_self = t.puuid == st.self_puuid;
            let label = if is_self { trf("{name}  ·  You", &[("name", &t.label())]) } else { t.label() };
            let fill = if selected { c.selected } else { c.control };
            let mut close_rect = None;
            let r = egui::Frame::none()
                .fill(fill)
                .rounding(Rounding::same(8.0))
                .stroke(egui::Stroke::new(1.0_f32, if selected { c.accent.gamma_multiply(0.6) } else { c.separator }))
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
                            close_rect = Some(ui.label(RichText::new(ic::X).size(12.0).color(c.text3)).rect.expand(3.0));
                        }
                    });
                });
            let tab = r.response.interact(Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
            // The close button is registered after the tab, so it sits on top
            // of it and gets the click (a label inside the frame never did).
            let x = close_rect.map(|rect| ui.interact(rect, egui::Id::new(("player-tab-close", &t.puuid)), Sense::click()));
            if let Some(x) = &x {
                if x.hovered() {
                    ui.painter().text(x.rect.center(), egui::Align2::CENTER_CENTER, ic::X, egui::FontId::proportional(12.0), c.text);
                }
            }
            if x.as_ref().is_some_and(|x| x.clicked()) || (!is_self && tab.middle_clicked()) {
                close = Some(i);
            } else if tab.clicked() {
                st.active = i;
            }
        }
    });
    if let Some(i) = close {
        st.tabs.remove(i);
        if st.active > i || st.active >= st.tabs.len() {
            st.active = st.active.saturating_sub(1);
        }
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
