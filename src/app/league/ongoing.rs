//! Ongoing game page: every player of the lobby, champion select or game in
//! progress, one block per team.
//!
//! Each team block has a header (side, team win rate and KDA, premade
//! chips with their "Win-rate team" / "Lose-rate team" flags) and a grid
//! of player cards ([`card`]): champion, Riot ID in the premade colour,
//! ranks, win rate / KDA / position, jungle pathing, tags, champion strip
//! and a compact match list whose rows open the details panel of the
//! match history page.
//!
//! Everything shown comes from [`crate::lcu::ongoing::view`], loaded and
//! analysed in the background by the `lcu` thread; this page only draws
//! it and sends commands (refresh, reload a player, tag a player, queue
//! filter). Names Riot hides in champion select never reach it.
//!
//! The settings ([`settings`]) live in the "League client" tab of the app
//! settings, with the tagged players export / import.
//!
//! Ported from League Akari (MIT): `renderer-shared/components/ongoing-game-panel/*`,
//! `renderer/src-main-window/views/ongoing-game/OngoingGame.vue`,
//! `renderer/src-main-window/components/titlebar/OngoingGameTitle.vue`.

#[path = "ongoing_card.rs"]
mod card;
#[path = "ongoing_settings.rs"]
mod settings_ui;

use crate::i18n::{tr, trf, trk};
use crate::lcu::analysis::{self, TeamAnalysis};
use crate::lcu::history::{Game, QueueFilter, Source};
use crate::lcu::ongoing::insight::{self, GroupKind};
use crate::lcu::ongoing::roster::Phase;
use crate::lcu::ongoing::{self, OrderBy, TagPreference, View};
use crate::lcu::{self, assets};
use crate::theme::{self, p, Kind};
use eframe::egui::{self, vec2, Color32, Margin, RichText, Rounding, Sense, Ui};
use egui_phosphor::regular as ic;
use std::collections::HashSet;
use std::sync::Arc;

/// Minimum width of a player card (Akari's fixed 240 px).
const CARD_W: f32 = 240.0;
/// Height of a player card.
const CARD_H: f32 = 470.0;
/// Gap between cards.
const GAP: f32 = 12.0;

/// Tag editor dialog.
struct TagEditor {
    puuid: String,
    /// Riot ID shown in the title.
    name: String,
    text: String,
}

/// Match details dialog.
struct Details {
    game: Arc<Game>,
    /// Player whose card the game came from (highlighted).
    puuid: String,
}

/// Tabs of the page.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum Tab {
    /// Players of the game in progress.
    #[default]
    Players,
    /// Analysis settings, card tags and tagged players.
    Settings,
}

const TABS: [(Tab, &str, &str); 2] = [(Tab::Players, ic::USERS_THREE, trk("Players")), (Tab::Settings, ic::SLIDERS_HORIZONTAL, trk("Settings"))];

/// UI state of the page.
#[derive(Default)]
pub struct State {
    /// Selected tab.
    pub tab: Tab,
    /// Player whose match history should be opened (set by the card menu
    /// and the details panel; the app switches to the Match history page
    /// and takes it with [`take_open_history`]).
    pub open_history: Option<String>,
    tag_editor: Option<TagEditor>,
    details: Option<Details>,
    /// Cards whose jungle block shows every champion instead of the current one.
    jungle_all: HashSet<String>,
    /// Sample game drawn in place of the real one (snapshot mode).
    demo: Option<Arc<View>>,
}

/// Takes the pending "Open match history" request (a PUUID).
#[allow(dead_code)] // Polled by the app shell (page switch).
pub fn take_open_history(st: &mut State) -> Option<String> {
    st.open_history.take()
}

impl State {
    /// Closes the match details dialog.
    pub fn close_details(&mut self) {
        self.details = None;
    }
}

/// Premade group colours (Akari's palette for dark themes; the last four,
/// too dark on navy, are lightened). Cycles after the 12th group.
pub fn premade_color(i: usize) -> Color32 {
    const C: [(u8, u8, u8); 12] = [
        (0x48, 0xe5, 0xdb),
        (0x62, 0x8a, 0xff),
        (0xd4, 0xde, 0x17),
        (0x2e, 0xda, 0x3e),
        (0xff, 0x9f, 0x1c),
        (0xda, 0x4e, 0x2e),
        (0xbc, 0x2e, 0xbc),
        (0xfa, 0x4e, 0x80),
        (0x5a, 0x86, 0xe0),
        (0xd6, 0x5a, 0x5a),
        (0xc9, 0x8a, 0x4b),
        (0x9a, 0x9a, 0x9a),
    ];
    let (r, g, b) = C[i % C.len()];
    let c = Color32::from_rgb(r, g, b);
    // Light themes need darker inks for the same hues.
    if theme::is_dark() { c } else { theme::lerp_color(c, Color32::BLACK, 0.4) }
}

/// Colour of a tag tone.
pub(super) fn tone_color(t: insight::Tone) -> Color32 {
    let c = p();
    match t {
        insight::Tone::Accent => c.accent,
        insight::Tone::Good => c.green,
        insight::Tone::Bad => c.red,
        insight::Tone::Warn => c.yellow,
        insight::Tone::Special => c.purple,
        insight::Tone::Neutral => c.text2,
        insight::Tone::Premade(i) => premade_color(i),
    }
}

/// Name of a team block.
pub(super) fn team_name(key: &str) -> &'static str {
    match key {
        "TEAM-100" => tr("Blue side"),
        "TEAM-200" => tr("Red side"),
        "TEAM-ALL" => tr("All players"),
        "LOBBY" => tr("Lobby"),
        _ => tr("Team"),
    }
}

/// Number of card columns (§7.1): the largest of 8..3 for which the width
/// holds that many 240 px cards plus a quarter, else 2; never more than
/// the largest team.
pub fn columns(width: f32, largest_team: usize) -> usize {
    let fit = [8, 7, 6, 5, 4, 3].into_iter().find(|&c| width > CARD_W * (c as f32 + 0.25)).unwrap_or(2);
    fit.min(largest_team.max(1))
}

/// Draws the page.
pub fn ui(ui: &mut Ui, st: &mut State) {
    let v = st.demo.clone().unwrap_or_else(ongoing::view);
    let cfg = lcu::config::get().ongoing;
    let mut tab = st.tab;
    super::widgets::header(ui, super::Page::Ongoing, |ui| {
        let tabs = TABS.map(|(t, icon, label)| (t, icon, tr(label)));
        theme::tabs(ui, &mut tab, &tabs);
        if tab == Tab::Players {
            ui.add_space(10.0);
            toolbar(ui, &v, &cfg);
        }
    });
    st.tab = tab;
    if st.tab == Tab::Settings {
        // Editable while disconnected, like the Automation page.
        theme::tab_content(ui, |ui| settings_tab(ui));
        return;
    }
    players_tab(ui, st, &v, &cfg);
    // Dialogs stay open whatever the page shows behind them (the game may
    // end while one is being read).
    tag_editor(ui, st);
    details_window(ui, st);
}

/// "Players" tab: the teams of the game in progress, or why there is none.
fn players_tab(ui: &mut Ui, st: &mut State, v: &View, cfg: &ongoing::Config) {
    if st.demo.is_none() && !super::require_connection(ui) {
        return;
    }
    if !cfg.enabled {
        placeholder(ui, ic::PROHIBIT, tr("Game analysis is off"), tr("Turn it back on to see the players of your games."), |ui| {
            if theme::button(ui, Kind::Primary, None, tr("Turn on")).clicked() {
                lcu::config::update(|c| c.ongoing.enabled = true);
            }
        });
        return;
    }
    if v.stage.phase == Phase::Unavailable {
        let sub = if cfg.query_in_lobby {
            tr("Players appear here as soon as you join a lobby, enter champion select or start a game.")
        } else {
            tr("Players appear here as soon as you enter champion select or start a game.")
        };
        placeholder(ui, ic::SWORD, tr("No ongoing game"), sub, |_| {});
        return;
    }
    if v.stage.spectating {
        placeholder(ui, ic::EYE, tr("Waiting for the spectator delay"), tr("The players show up once the delayed champion select catches up."), |_| {});
        return;
    }
    if v.teams.iter().all(|(_, m)| m.is_empty()) {
        let sub = if v.stage.phase == Phase::ChampSelect {
            tr("No player is visible yet. Names Riot hides in champion select stay hidden.")
        } else {
            tr("The teams appear when the game has loaded.")
        };
        placeholder(ui, ic::HOURGLASS, tr("Waiting for the players"), sub, |_| {});
        return;
    }

    let mut actions: Vec<card::Action> = Vec::new();
    egui::ScrollArea::vertical().id_salt("ongoing").auto_shrink([false, false]).show(ui, |ui| {
        egui::Frame::none().inner_margin(Margin { left: 28.0, right: 28.0, top: 16.0, bottom: 40.0 }).show(ui, |ui| {
            let width = ui.available_width();
            let largest = v.teams.iter().map(|(_, m)| m.len()).max().unwrap_or(1);
            let cols = columns(width, largest);
            for (key, members) in &v.teams {
                if members.is_empty() {
                    continue;
                }
                team_header(ui, v, key);
                ui.add_space(10.0);
                let order = insight::order(v, members, cfg.order_by);
                cards_grid(ui, st, v, cfg, &order, cols, width, &mut actions);
                ui.add_space(26.0);
            }
        });
    });
    for a in actions {
        apply(st, v, a);
    }
}

/// Handles a card action.
fn apply(st: &mut State, v: &View, a: card::Action) {
    match a {
        card::Action::Tag(puuid) => {
            let pl = v.players.get(&puuid);
            let name = pl.and_then(|x| x.riot_id()).unwrap_or_else(|| tr("this player").into());
            let own = pl
                .and_then(|x| x.saved.get())
                .and_then(|s| s.tags.iter().find(|t| t.marked_by_self).map(|t| t.tag.clone()))
                .unwrap_or_default();
            st.tag_editor = Some(TagEditor { puuid, name, text: own });
        }
        card::Action::History(puuid) => st.open_history = Some(puuid),
        card::Action::Reload(puuid) => ongoing::reload_player(&puuid),
        card::Action::Details(game, puuid) => st.details = Some(Details { game, puuid }),
        card::Action::ToggleJungle(puuid) => {
            if !st.jungle_all.remove(&puuid) {
                st.jungle_all.insert(puuid);
            }
        }
    }
}

/// Centred placeholder with an icon, a title, a line and optional controls.
fn placeholder(ui: &mut Ui, icon: &str, title: &str, sub: &str, add: impl FnOnce(&mut Ui)) {
    ui.add_space(70.0);
    ui.vertical_centered(|ui| {
        ui.set_max_width(520.0);
        ui.label(RichText::new(icon).size(40.0).color(p().text3));
        ui.add_space(10.0);
        ui.label(theme::bold(title, 17.0));
        ui.add_space(6.0);
        ui.label(theme::secondary(sub, 13.0));
        ui.add_space(12.0);
        add(ui);
    });
}

/// Toolbar: phase / queue / map label, player order, queue filter, refresh.
fn toolbar(ui: &mut Ui, v: &View, cfg: &ongoing::Config) {
    let c = p();
    let connected = lcu::shared().conn == lcu::Conn::Connected;
    if !connected || !cfg.enabled {
        return;
    }
    if v.stage.phase != Phase::Unavailable {
        theme::pill(ui, v.stage.phase.label(), c.accent);
        let mut bits: Vec<String> = Vec::new();
        if v.stage.queue_id > 0 {
            bits.push(assets::queue(v.stage.queue_id));
        } else if !v.stage.game_mode.is_empty() {
            bits.push(v.stage.game_mode.clone());
        }
        if let Some(m) = map_name(v.stage.map_id) {
            bits.push(m.into());
        }
        if !bits.is_empty() {
            ui.label(theme::secondary(bits.join(" · "), 12.5));
        }
    }
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        if theme::button(ui, Kind::Secondary, Some(ic::ARROW_CLOCKWISE), tr("Refresh")).on_hover_text(tr("Load every player again")).clicked() {
            ongoing::refresh();
        }
        if v.stage.phase == Phase::Unavailable {
            return;
        }
        if v.busy() {
            ui.add(egui::Spinner::new().size(16.0)).on_hover_text(tr("Loading and analysing…"));
        }
        queue_filter(ui, v, cfg);
        let mut order = cfg.order_by;
        egui::ComboBox::from_id_salt("ongoing-order").selected_text(trf("Order: {order}", &[("order", &order.label())])).width(150.0).show_ui(ui, |ui| {
            for (o, label) in OrderBy::ALL {
                ui.selectable_value(&mut order, o, tr(label));
            }
        });
        if order != cfg.order_by {
            lcu::config::update(|c| c.ongoing.order_by = order);
        }
    });
}

/// Map name of a few known map ids.
fn map_name(id: i64) -> Option<&'static str> {
    match id {
        11 => Some(tr("Summoner's Rift")),
        12 => Some(tr("Howling Abyss")),
        30 => Some(tr("Rings of Wrath")),
        21 => Some(tr("Nexus Blitz")),
        _ => None,
    }
}

/// Label of a queue filter.
fn filter_label(f: QueueFilter) -> String {
    match f {
        QueueFilter::All => tr("All queues").into(),
        QueueFilter::Ranked => tr("Ranked").into(),
        QueueFilter::Normal => tr("Normal").into(),
        QueueFilter::Aram => tr("ARAM").into(),
        QueueFilter::Arena => tr("Arena").into(),
        QueueFilter::Queue(q) => assets::queue(q),
    }
}

/// Queue filter of the histories (Riot servers only).
fn queue_filter(ui: &mut Ui, v: &View, cfg: &ongoing::Config) {
    let sgp = v.source == Some(Source::Sgp);
    let default_label = match cfg.tag_preference {
        TagPreference::Current => tr("Current queue"),
        TagPreference::All => tr("All queues"),
    };
    let mut cur = v.queue_override;
    let shown = match cur {
        None => default_label.to_string(),
        Some(f) => filter_label(f),
    };
    let r = ui.add_enabled_ui(sgp, |ui| {
        egui::ComboBox::from_id_salt("ongoing-queue").selected_text(trf("Games: {queue}", &[("queue", &shown)])).width(170.0).show_ui(ui, |ui| {
            ui.selectable_value(&mut cur, None, trf("{queue} (setting)", &[("queue", &default_label)]));
            let mut options = vec![QueueFilter::All, QueueFilter::Ranked, QueueFilter::Normal, QueueFilter::Aram, QueueFilter::Arena];
            if v.stage.queue_id > 0 {
                options.insert(1, QueueFilter::Queue(v.stage.queue_id));
            }
            for f in options {
                ui.selectable_value(&mut cur, Some(f), filter_label(f));
            }
        });
    });
    if !sgp {
        r.response.on_hover_text(tr("Queue filters need the Riot servers as the match history source: the client loads every game."));
    }
    if cur != v.queue_override {
        ongoing::set_queue_override(cur);
    }
}

/// Team header: name, win rate, KDA, premade chips.
fn team_header(ui: &mut Ui, v: &View, key: &str) {
    let c = p();
    let mine = v.teams.iter().find(|(k, _)| k == key).is_some_and(|(_, m)| m.contains(&v.self_puuid));
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 10.0;
        let accent = match key {
            "TEAM-100" => Color32::from_rgb(0x4f, 0x8c, 0xff),
            "TEAM-200" => Color32::from_rgb(0xf0, 0x5a, 0x5a),
            _ => c.accent,
        };
        let (r, _) = ui.allocate_exact_size(vec2(4.0, 20.0), Sense::hover());
        ui.painter().rect_filled(r, Rounding::same(2.0), accent);
        ui.label(theme::bold(team_name(key), 16.0));
        if mine && v.stage.phase.is_game() {
            ui.label(theme::secondary(tr("Your team"), 12.5));
        }
        if let Some(t) = v.team_stats.get(key) {
            team_numbers(ui, t);
        }
        for g in insight::team_groups(v, key) {
            let color = premade_color(g.index);
            let letter = analysis::premade_letter(g.index);
            let r = theme::pill(ui, &trf("Premade {n} · {letter}", &[("n", &g.players.len()), ("letter", &letter)]), color);
            r.on_hover_ui(|ui| {
                ui.label(theme::bold(trf("Premade team {letter}", &[("letter", &letter)]), 13.0));
                for puuid in &g.players {
                    if let Some(pl) = v.players.get(puuid) {
                        let champ = if pl.champion_id > 0 { assets::champion(pl.champion_id) } else { tr("No champion yet").into() };
                        let name = pl.riot_id().unwrap_or_else(|| tr("Loading…").into());
                        ui.label(theme::text(format!("{champ} · {name}"), 12.5));
                    }
                }
            });
            match g.kind {
                Some(GroupKind::WinRateTeam) => {
                    theme::pill(ui, tr("Win-rate team"), c.green)
                        .on_hover_text(tr("A premade with a very high win-rate player and teammates on winning streaks"));
                }
                Some(GroupKind::LoseRateTeam) => {
                    theme::pill(ui, tr("Lose-rate team"), c.red).on_hover_text(tr("Every member of this premade wins at most 25% of their recent games"));
                }
                None => {}
            }
        }
    });
}

/// Team win rate and KDA with their popovers.
fn team_numbers(ui: &mut Ui, t: &TeamAnalysis) {
    let c = p();
    if t.games == 0 {
        return;
    }
    let wr_color = if t.avg_win_rate >= 0.5 { c.green } else { c.red };
    ui.label(RichText::new(trf("{rate}% WR", &[("rate", &format!("{:.0}", t.avg_win_rate * 100.0))])).size(13.0).color(wr_color))
        .on_hover_text(trf("Win rate {rate}% ({wins} / {games})", &[("rate", &format!("{:.2}", t.avg_win_rate * 100.0)), ("wins", &t.wins), ("games", &t.games)]));
    ui.label(theme::text(format!("{:.2} KDA", t.avg_kda), 13.0))
        .on_hover_text(trf("KDA {kda}\nKills {k} · Deaths {d} · Assists {a}",
            &[("kda", &format!("{:.4}", t.avg_kda)), ("k", &t.kills), ("d", &t.deaths), ("a", &t.assists)],
        ));
}

/// Grid of player cards.
#[allow(clippy::too_many_arguments)]
fn cards_grid(
    ui: &mut Ui,
    st: &State,
    v: &View,
    cfg: &ongoing::Config,
    order: &[String],
    cols: usize,
    width: f32,
    actions: &mut Vec<card::Action>,
) {
    let w = ((width - GAP * (cols as f32 - 1.0)) / cols as f32).floor();
    for row in order.chunks(cols) {
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = GAP;
            for puuid in row {
                let Some(pl) = v.players.get(puuid) else { continue };
                ui.allocate_ui_with_layout(vec2(w, CARD_H), egui::Layout::top_down(egui::Align::Min), |ui| {
                    // Cards fade in when they appear (cheap: one value per card).
                    let t = theme::anim::appear(ui.ctx(), ("ongoing-card", puuid.as_str()));
                    ui.multiply_opacity(t);
                    if let Some(a) = card::ui(ui, v, pl, cfg, w, CARD_H, st.jungle_all.contains(puuid)) {
                        actions.push(a);
                    }
                });
            }
        });
        ui.add_space(GAP);
    }
}

/// Tag editor dialog (saved in the local players database).
fn tag_editor(ui: &mut Ui, st: &mut State) {
    let Some(ed) = st.tag_editor.as_mut() else { return };
    let mut close = false;
    let mut save: Option<Option<String>> = None;
    egui::Window::new(tr("Tag player"))
        .id(egui::Id::new("ongoing-tag-editor"))
        .collapsible(false)
        .resizable(false)
        .title_bar(false)
        .frame(theme::popup_frame())
        .anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0))
        .fixed_size(vec2(420.0, 0.0))
        .show(ui.ctx(), |ui| {
            ui.label(theme::bold(trf("Tag {name}", &[("name", &ed.name)]), 16.0));
            ui.add_space(4.0);
            ui.label(theme::secondary(tr("A private note, kept on this computer. It is shown on the player's card in your next games."), 12.5));
            ui.add_space(10.0);
            let opts = super::tag_editor::Options {
                hint: tr("Note about this player"),
                rows: 3,
                gap_phrases: 8.0,
                gap_buttons: 12.0,
                remove_label: tr("Remove tag"),
                // The dialog closes once the tag is removed.
                clear_on_remove: false,
            };
            save = super::tag_editor::ui(ui, &mut ed.text, &opts, |ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if theme::button(ui, Kind::Plain, None, tr("Cancel")).clicked() {
                        close = true;
                    }
                });
            });
        });
    if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
        close = true;
    }
    if let Some(tag) = save {
        if super::tag_editor::store(&ed.puuid, tag.as_deref(), tr("Tag removed")) {
            ongoing::reload_saved(&ed.puuid);
            close = true;
        }
    }
    if close {
        st.tag_editor = None;
    }
}

/// Match details dialog: a title block (queue, date, length, patch) with
/// the close button, then the details of the match history page.
fn details_window(ui: &mut Ui, st: &mut State) {
    let Some(d) = st.details.as_ref() else { return };
    let mut close = false;
    let mut clicked: Option<String> = None;
    let screen = ui.ctx().screen_rect();
    // Side padding of the content; the table takes the rest, up to a width
    // where the eye still follows a row from the name to the items.
    const SIDE: f32 = 28.0;
    let width = (screen.width() - 80.0 - SIDE * 2.0).clamp(380.0, 1000.0);
    // Dim the page: the dialog is the only thing to read.
    let scrim = theme::anim::appear(ui.ctx(), "ongoing-details");
    ui.ctx()
        .layer_painter(egui::LayerId::new(egui::Order::Middle, egui::Id::new("ongoing-details-scrim")))
        .rect_filled(screen, Rounding::ZERO, Color32::from_black_alpha((110.0 * scrim) as u8));
    let win = egui::Window::new("ongoing-details")
        .id(egui::Id::new("ongoing-details"))
        .title_bar(false)
        .collapsible(false)
        .resizable(false)
        .order(egui::Order::Foreground)
        .frame(theme::popup_frame().inner_margin(Margin::same(0.0)))
        .anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0))
        // Room for the whole game; the window then shrinks to its content.
        .default_height(screen.height() - 80.0)
        .show(ui.ctx(), |ui| {
            ui.set_width(width + SIDE * 2.0);
            ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
            egui::Frame::none().inner_margin(Margin { left: SIDE, right: 16.0, top: 18.0, bottom: 16.0 }).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.label(theme::bold(assets::queue(d.game.queue_id), 18.0));
                        ui.add_space(5.0);
                        super::history::game_meta(ui, &d.game);
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                        if theme::icon_button(ui, ic::X, false, tr("Close")).clicked() {
                            close = true;
                        }
                    });
                });
            });
            let r = ui.max_rect();
            theme::separator_h(ui, ui.cursor().top(), r.left()..=r.right());
            // Tall games (Arena, small windows) scroll under the title.
            let max_h = (screen.height() - 80.0 - 90.0).max(200.0);
            egui::ScrollArea::vertical().id_salt("ongoing-details-scroll").max_height(max_h).auto_shrink([false, true]).show(ui, |ui| {
                egui::Frame::none().inner_margin(Margin { left: SIDE, right: SIDE, top: 20.0, bottom: 26.0 }).show(ui, |ui| {
                    clicked = super::history::game_details_panel(ui, &d.game, &d.puuid, width);
                });
            });
        });
    if let Some(puuid) = clicked {
        st.open_history = Some(puuid);
        close = true;
    }
    // A click on the dimmed page closes the dialog, like Escape.
    if win.is_some_and(|w| w.response.clicked_elsewhere()) || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
        close = true;
    }
    if close {
        st.details = None;
    }
}

/// Opens the details dialog on a sample game (snapshot scene
/// `league-details`).
pub fn demo_details(st: &mut State) {
    st.details = Some(Details { game: Arc::new(super::history::demo_game()), puuid: "p2".into() });
}

/// Shows the sample game of the players overlay as cards (snapshot scene
/// `league-ongoing-demo`); `None` goes back to the real game.
pub fn set_demo(st: &mut State, on: bool) {
    st.demo = on.then(|| {
        let (mut v, _) = super::overlay::demo();
        v.stage.phase = Phase::InGame;
        v.stage.map_id = 11;
        Arc::new(v)
    });
}

/// "Settings" tab: the analysis settings card, the card tags card and the
/// tagged players card. Saved immediately in `client.json`.
fn settings_tab(ui: &mut Ui) {
    let mut cfg = lcu::config::get();
    let before = cfg.clone();
    egui::ScrollArea::vertical().id_salt("ongoing-settings").auto_shrink([false, false]).show(ui, |ui| {
        let (width, pad) = theme::column(ui.available_width(), 820.0);
        egui::Frame::none().inner_margin(Margin { left: pad, right: pad, top: 26.0, bottom: 48.0 }).show(ui, |ui| {
            ui.set_width(width);
            settings_ui::ui(ui, width, &mut cfg);
        });
    });
    if cfg != before {
        lcu::config::commit(&before, cfg);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn column_count() {
        // Wide windows: up to 8, never more than the team.
        assert_eq!(columns(2400.0, 5), 5);
        assert_eq!(columns(2400.0, 16), 8);
        // 240 · 5.25 = 1260.
        assert_eq!(columns(1261.0, 10), 5);
        assert_eq!(columns(1260.0, 10), 4);
        // Narrow: 2 columns at most.
        assert_eq!(columns(500.0, 5), 2);
        assert_eq!(columns(500.0, 1), 1);
    }

    #[test]
    fn premade_colours_cycle() {
        assert_eq!(premade_color(0), premade_color(12));
        assert_ne!(premade_color(0), premade_color(1));
    }
}
