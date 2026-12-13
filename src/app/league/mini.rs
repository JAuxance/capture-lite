//! Content of the Mini Lookout window (`crate::mini` shows and hides it):
//! the client phase, quick switches for the automation, the planned picks
//! and bans, and the players of the champion select or game.
//!
//! It runs as a deferred egui viewport: the main window may be hidden and
//! not painting (in game), so everything is read from the shared client
//! state, never from the app.

use super::ongoing::premade_color;
use crate::i18n::{tr, trf};
use crate::lcu::ongoing::roster::{self, Phase};
use crate::lcu::ongoing::{self, Player, View};
use crate::lcu::{self, assets, select, Conn};
use crate::mini::{AppState, MiniCmd};
use crate::recorder::Action;
use crate::settings::MiniShortcut;
use crate::theme::{self, p};
use eframe::egui::{self, vec2, Align, Layout, Margin, Rounding, Sense, Ui};
use egui_phosphor::regular as ic;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Minimum and maximum inner height (points) for Mini Lookout's auto-sizing.
const MIN_H: f32 = 110.0;
const MAX_H: f32 = 720.0;

/// Viewport of the window.
fn viewport_id() -> egui::ViewportId {
    egui::ViewportId::from_hash_of("lookout-mini")
}

/// Position the window was created at, `None` until it is. eframe compares
/// the builder with the last frame's and moves the window when the position
/// changed: given the saved position, which follows the window, a drag kept
/// sending it back to where it was a few frames before and it shook in every
/// direction. The builder keeps the first one.
static START: Mutex<Option<Option<[f32; 2]>>> = Mutex::new(None);

/// Keeps the window alive for this frame of the main window (to be called
/// every frame while the feature is on). `pos`: saved position, used when
/// the window is created.
pub fn keep(ctx: &egui::Context, pos: Option<[f32; 2]>) {
    let pos = *START.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert(pos);
    let mut b = egui::ViewportBuilder::default()
        .with_title(crate::mini::MINI.title)
        .with_inner_size([340.0, 320.0])
        .with_min_inner_size([280.0, MIN_H])
        .with_always_on_top()
        .with_taskbar(false)
        .with_minimize_button(false)
        .with_maximize_button(false)
        // Shown by `crate::mini` only.
        .with_visible(false);
    if let Some(p) = pos {
        b = b.with_position(p);
    }
    ctx.show_viewport_deferred(viewport_id(), b, |ctx, _| window(ctx));
}

/// The window is gone (feature off): the next one opens at the saved
/// position.
pub fn forget() {
    *START.lock().unwrap_or_else(|e| e.into_inner()) = None;
    *LAST_POS.lock().unwrap_or_else(|e| e.into_inner()) = None;
    *LAST_HEIGHT.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// Last position seen, to report moves only.
static LAST_POS: Mutex<Option<[f32; 2]>> = Mutex::new(None);
/// Last inner height requested, to avoid redundant resize commands.
static LAST_HEIGHT: Mutex<Option<f32>> = Mutex::new(None);
/// True while the inline shortcut editor is open in Mini Lookout.
static EDITING: Mutex<bool> = Mutex::new(false);
/// Timestamp of the last "Copy coach code" click (shows brief "Copied" label).
static COPIED_AT: Mutex<Option<Instant>> = Mutex::new(None);

fn window(ctx: &egui::Context) {
    // Closing only hides it.
    if ctx.input(|i| i.viewport().close_requested()) {
        ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        *EDITING.lock().unwrap_or_else(|e| e.into_inner()) = false;
        crate::mini::MINI.hide();
    }
    if let Some(r) = ctx.input(|i| i.viewport().outer_rect) {
        let pos = [r.min.x, r.min.y];
        let mut last = LAST_POS.lock().unwrap_or_else(|e| e.into_inner());
        if last.is_some_and(|l| l != pos) {
            crate::mini::moved(pos);
        }
        *last = Some(pos);
    }
    // Live data (timers, loading players): a few refreshes a second.
    ctx.request_repaint_after(Duration::from_millis(250));
    let c = p();
    let mut anim_pad = 0.0_f32;
    let mut content_h = 0.0_f32;
    egui::CentralPanel::default().frame(egui::Frame::none().fill(c.bg).inner_margin(Margin::same(12.0))).show(ctx, |ui| {
        let out = egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| body(ui, &mut anim_pad));
        content_h = out.content_size.y;
    });
    // Fit the window height tightly to its content (12 px top + 12 px bottom).
    let target_h = (content_h - anim_pad + 24.0).clamp(MIN_H, MAX_H).ceil();
    if let Some(ir) = ctx.input(|i| i.viewport().inner_rect) {
        let mut last_h = LAST_HEIGHT.lock().unwrap_or_else(|e| e.into_inner());
        let diff_cur = (target_h - ir.height()).abs();
        let diff_sent = last_h.map_or(f32::MAX, |h| (target_h - h).abs());
        if diff_cur > 2.0 && diff_sent > 2.0 {
            let w = ir.width().max(280.0);
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(vec2(w, target_h)));
            *last_h = Some(target_h);
        }
    }
}

/// Text of a gameflow phase. The window is narrow, so it uses shorter
/// wordings and folds the loading and end screens into one state each; the
/// phases it shows as is take their wording from [`roster::phase_label`].
fn phase_label(phase: &str) -> &'static str {
    match phase {
        "Lobby" => tr("In lobby"),
        "Matchmaking" => tr("In queue"),
        "ReadyCheck" | "ChampSelect" => tr(roster::phase_label(phase)),
        "GameStart" | "InProgress" | "Reconnect" => tr(roster::phase_label("InProgress")),
        "WaitingForStats" | "PreEndOfGame" | "EndOfGame" => tr("End of game"),
        _ => tr("Waiting for a game"),
    }
}

fn body(ui: &mut Ui, anim_pad: &mut f32) {
    let c = p();
    let snap = lcu::snapshot();
    let connected = lcu::shared().conn == Conn::Connected;
    let v = ongoing::view();
    let app = crate::mini::app_state();
    let mut editing = *EDITING.lock().unwrap_or_else(|e| e.into_inner());
    ui.horizontal(|ui| {
        ui.label(theme::bold("Lookout", 15.0));
        let mut sub = phase_label(snap.phase()).to_string();
        if connected && v.stage.queue_id > 0 && v.stage.phase != Phase::Unavailable {
            sub = format!("{sub}  ·  {}", assets::queue(v.stage.queue_id));
        }
        let sub = if connected { sub } else { tr("Not connected").to_string() };
        // Buttons first, the subtitle cut to what is left: a long queue
        // name widened the whole window content past its right edge.
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            if theme::icon_button(ui, ic::ARROW_SQUARE_OUT, false, tr("Open Lookout")).clicked() {
                crate::window::show();
            }
            if theme::icon_button(ui, ic::SLIDERS_HORIZONTAL, editing, tr("Customize shortcuts")).clicked() {
                editing = !editing;
                *EDITING.lock().unwrap_or_else(|e| e.into_inner()) = editing;
            }
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                ui.add(egui::Label::new(theme::secondary(&sub, 12.0)).truncate()).on_hover_text(&sub);
            });
        });
    });
    ui.add_space(10.0);
    if editing {
        shortcut_editor(ui, &app);
        return;
    }
    if !connected {
        ui.label(theme::secondary(tr("Start the League client: Lookout connects to it by itself."), 12.5));
        return;
    }
    let in_cs = snap.phase() == "ChampSelect";
    // Smooth fade + gentle slide when switching between lobby and champion select.
    let appear = theme::anim::appear(ui.ctx(), egui::Id::new(("mini-phase", in_cs)));
    if appear < 1.0 {
        ui.ctx().request_repaint();
    }
    let pad = 6.0 * (1.0 - appear);
    *anim_pad = pad;
    ui.add_space(pad);
    ui.scope(|ui| {
        ui.multiply_opacity(appear);
        switches(ui, snap.phase(), &app);
        let status = select::status();
        if status.in_champ_select && !status.pending.is_empty() {
            ui.add_space(10.0);
            let now = Instant::now();
            for pd in &status.pending {
                let left = pd.fire_at.saturating_duration_since(now).as_secs_f32();
                ui.horizontal(|ui| {
                    super::widgets::asset_image(ui, &assets::champion_icon(pd.champion), 20.0, 5.0);
                    let text = trf(pd.kind.sentence(), &[("champion", &select::champion_name(pd.champion)), ("s", &format!("{left:.1}"))]);
                    ui.add(egui::Label::new(theme::text(text, 12.5).color(c.text)).wrap());
                });
            }
        }
        players(ui, &v);
    });
}

/// One switch line; returns true when it was flipped.
fn switch(ui: &mut Ui, label: &str, on: &mut bool) -> bool {
    ui.horizontal(|ui| {
        ui.label(theme::text(label, 13.0));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| theme::toggle(ui, on).changed()).inner
    })
    .inner
}

/// One clickable quick-action row inside the Mini Lookout card.
fn action_row(ui: &mut Ui, icon: &str, label: &str, right_hint: Option<(&str, egui::Color32)>, dot: Option<egui::Color32>, enabled: bool) -> bool {
    let c = p();
    let h = 28.0;
    let w = ui.available_width();
    let (r, resp) = ui.allocate_exact_size(vec2(w, h), if enabled { Sense::click() } else { Sense::hover() });
    if enabled && resp.hovered() {
        ui.painter().rect_filled(r, Rounding::same(6.0), c.control);
    }
    let alpha = if enabled { 1.0 } else { 0.45 };
    let mut x = r.left() + 4.0;
    if let Some(dc) = dot {
        ui.painter().circle_filled(egui::pos2(x + 4.0, r.center().y), 3.5, dc);
        x += 14.0;
    } else {
        ui.painter().text(
            egui::pos2(x + 7.0, r.center().y),
            egui::Align2::CENTER_CENTER,
            icon,
            egui::FontId::new(14.0, egui::FontFamily::Proportional),
            c.text2.gamma_multiply(alpha),
        );
        x += 20.0;
    }
    ui.painter().text(
        egui::pos2(x, r.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        egui::FontId::new(13.0, egui::FontFamily::Proportional),
        c.text.gamma_multiply(alpha),
    );
    if let Some((hint, hc)) = right_hint {
        ui.painter().text(
            egui::pos2(r.right() - 6.0, r.center().y),
            egui::Align2::RIGHT_CENTER,
            hint,
            egui::FontId::new(11.5, egui::FontFamily::Proportional),
            hc.gamma_multiply(alpha),
        );
    }
    if enabled {
        resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
    } else {
        false
    }
}

/// True when `item` is relevant in the current client phase.
fn shortcut_visible(item: MiniShortcut, phase: &str, has_group: bool) -> bool {
    let in_cs = phase == "ChampSelect";
    match item {
        MiniShortcut::AutoAccept | MiniShortcut::AutoQueue => !in_cs,
        MiniShortcut::AutoPick | MiniShortcut::AutoBan => has_group,
        MiniShortcut::FindMatch => matches!(phase, "Lobby" | "Matchmaking"),
        _ => true,
    }
}

/// User's configured switches and quick actions.
fn switches(ui: &mut Ui, phase: &str, app: &AppState) {
    let cfg = lcu::config::get();
    let status = select::status();
    let group = status.group;
    let visible: Vec<MiniShortcut> = app
        .shortcuts
        .iter()
        .copied()
        .filter(|&s| shortcut_visible(s, phase, group.is_some()))
        .collect();
    if visible.is_empty() {
        return;
    }
    let last_pick_ban_idx = visible.iter().rposition(|s| matches!(s, MiniShortcut::AutoPick | MiniShortcut::AutoBan));
    let c = p();
    theme::card().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 6.0;
        for (idx, item) in visible.iter().copied().enumerate() {
            match item {
                MiniShortcut::AutoAccept => {
                    let mut on = cfg.gameflow.auto_accept;
                    if switch(ui, tr("Auto accept"), &mut on) {
                        lcu::config::update(|c| c.gameflow.auto_accept = on);
                    }
                }
                MiniShortcut::AutoQueue => {
                    let mut on = cfg.gameflow.auto_matchmaking;
                    if switch(ui, tr("Auto queue"), &mut on) {
                        lcu::config::update(|c| c.gameflow.auto_matchmaking = on);
                    }
                }
                MiniShortcut::AutoPick => {
                    if let Some(g) = group {
                        let mut pick = cfg.select.pick_of(g);
                        if switch(ui, tr("Auto pick"), &mut pick.enabled) {
                            lcu::config::update(|c| {
                                c.select.pick.insert(g.to_string(), pick.clone());
                            });
                        }
                    }
                }
                MiniShortcut::AutoBan => {
                    if let Some(g) = group {
                        let mut ban = cfg.select.ban_of(g);
                        if switch(ui, tr("Auto ban"), &mut ban.enabled) {
                            lcu::config::update(|c| {
                                c.select.ban.insert(g.to_string(), ban.clone());
                            });
                        }
                    }
                }
                MiniShortcut::MutePlayers => {
                    let mut on = cfg.mute.champ_select;
                    if switch(ui, tr("Mute the other players"), &mut on) {
                        lcu::config::update(|c| c.mute.champ_select = on);
                    }
                }
                MiniShortcut::AutoHonor => {
                    let mut on = cfg.gameflow.auto_honor;
                    if switch(ui, tr("Auto honor"), &mut on) {
                        lcu::config::update(|c| c.gameflow.auto_honor = on);
                    }
                }
                MiniShortcut::PlayAgain => {
                    let mut on = cfg.gameflow.play_again;
                    if switch(ui, tr("Play again"), &mut on) {
                        lcu::config::update(|c| c.gameflow.play_again = on);
                    }
                }
                MiniShortcut::RespawnTimer => {
                    let mut on = cfg.respawn.enabled;
                    if switch(ui, tr("Respawn timer"), &mut on) {
                        lcu::config::update(|c| c.respawn.enabled = on);
                    }
                }
                MiniShortcut::AutoRecord => {
                    let mut on = app.auto_record;
                    if switch(ui, tr("Auto record"), &mut on) {
                        crate::mini::send_cmd(MiniCmd::SetAutoRecord(on));
                    }
                }
                MiniShortcut::RecordMic => {
                    let mut on = app.mic;
                    if switch(ui, tr("Record microphone"), &mut on) {
                        crate::mini::send_cmd(MiniCmd::SetMic(on));
                    }
                }
                MiniShortcut::MinimapBeep => {
                    let mut on = app.map_beep_enabled;
                    if switch(ui, tr("Minimap beep"), &mut on) {
                        crate::mini::send_cmd(MiniCmd::SetMinimapBeep(on));
                    }
                }
                MiniShortcut::EnemySpells => {
                    let mut on = app.overlay_enabled;
                    if switch(ui, tr("Enemy summoner spells"), &mut on) {
                        crate::mini::send_cmd(MiniCmd::SetEnemySpells(on));
                    }
                }
                MiniShortcut::CoachMode => {
                    let mut on = app.coach_enabled;
                    if switch(ui, tr("Coach mode"), &mut on) {
                        crate::mini::send_cmd(MiniCmd::SetCoachMode(on));
                    }
                }
                MiniShortcut::ToggleRecord => {
                    let (label, dot, hint) = if app.recording {
                        (tr("Stop recording"), Some(c.red), Some((tr("Live"), c.red)))
                    } else {
                        (tr("Start recording"), None, None)
                    };
                    if action_row(ui, item.icon(), label, hint, dot, true) {
                        crate::mini::dispatch_recorder(Action::ToggleRecord);
                    }
                }
                MiniShortcut::SaveClip => {
                    let can_clip = app.recording || app.buffering;
                    let hint = (!can_clip).then_some((tr("Idle"), c.text2));
                    if action_row(ui, item.icon(), tr("Save instant clip"), hint, None, can_clip) {
                        crate::mini::dispatch_recorder(Action::SaveReplay);
                    }
                }
                MiniShortcut::CopyCoachCode => {
                    let copied = COPIED_AT
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .is_some_and(|t| t.elapsed() < Duration::from_secs(2));
                    let has_code = !app.coach_code.is_empty();
                    let hint = if copied { Some((tr("Copied"), c.green)) } else { None };
                    if action_row(ui, item.icon(), tr("Copy coach code"), hint, None, has_code) {
                        ui.ctx().copy_text(app.coach_code.clone());
                        *COPIED_AT.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
                    }
                }
                MiniShortcut::FindMatch => {
                    let in_queue = phase == "Matchmaking";
                    let (icon, label, hint) = if in_queue {
                        (ic::STOP, tr("Cancel queue"), Some((tr("In queue"), c.yellow)))
                    } else {
                        (ic::PLAY, tr("Find match"), None)
                    };
                    if action_row(ui, icon, label, hint, None, true) {
                        if in_queue {
                            lcu::spawn_call("cancel queue", |api| api.delete("/lol-lobby/v2/lobby/matchmaking/search").map(|_| ()));
                        } else {
                            lcu::spawn_call("find match", |api| api.post("/lol-lobby/v2/lobby/matchmaking/search", None).map(|_| ()));
                        }
                    }
                }
            }
            // Pause of the auto pick and ban, right below the last pick/ban switch.
            if Some(idx) == last_pick_ban_idx {
                if let Some(g) = group {
                    let (pick, ban) = (cfg.select.pick_of(g), cfg.select.ban_of(g));
                    if status.in_champ_select && (pick.enabled || ban.enabled) {
                        ui.horizontal(|ui| {
                            if status.temporarily_disabled {
                                ui.label(theme::text(tr("Paused for this champion select"), 13.0).color(p().yellow));
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if theme::button(ui, theme::Kind::Primary, Some(ic::PLAY), tr("Re-enable")).clicked() {
                                        select::set_temporarily_disabled(false);
                                    }
                                });
                            } else {
                                ui.label(theme::secondary(tr("Only for this champion select"), 12.0));
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if theme::button(ui, theme::Kind::Secondary, Some(ic::PAUSE), tr("Pause")).clicked() {
                                        select::set_temporarily_disabled(true);
                                    }
                                });
                            }
                        });
                    }
                }
            }
        }
    });
}

/// Inline editor inside Mini Lookout to add, remove and reorder shortcuts.
fn shortcut_editor(ui: &mut Ui, app: &AppState) {
    let mut list = app.shortcuts.clone();
    let mut changed = false;
    theme::card().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 4.0;
        ui.horizontal(|ui| {
            ui.label(theme::bold(tr("Shortcuts"), 13.0));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if theme::button(ui, theme::Kind::Primary, None, tr("Done")).clicked() {
                    *EDITING.lock().unwrap_or_else(|e| e.into_inner()) = false;
                }
                if list != MiniShortcut::defaults()
                    && theme::button(ui, theme::Kind::Secondary, None, tr("Reset")).clicked()
                {
                    list = MiniShortcut::defaults();
                    changed = true;
                }
            });
        });
        ui.add_space(4.0);
        if list.is_empty() {
            ui.label(theme::secondary(tr("No shortcuts selected."), 12.0));
        } else {
            let len = list.len();
            let mut move_up: Option<usize> = None;
            let mut move_down: Option<usize> = None;
            let mut remove: Option<usize> = None;
            for (i, item) in list.iter().copied().enumerate() {
                ui.horizontal(|ui| {
                    ui.label(theme::secondary(item.icon(), 13.0));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 2.0;
                        if theme::icon_button(ui, ic::X, false, tr("Remove")).clicked() {
                            remove = Some(i);
                        }
                        if ui.add_enabled_ui(i + 1 < len, |ui| theme::icon_button(ui, ic::ARROW_DOWN, false, tr("Move down"))).inner.clicked() {
                            move_down = Some(i);
                        }
                        if ui.add_enabled_ui(i > 0, |ui| theme::icon_button(ui, ic::ARROW_UP, false, tr("Move up"))).inner.clicked() {
                            move_up = Some(i);
                        }
                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                            ui.add(egui::Label::new(theme::text(item.label(), 12.5)).truncate());
                        });
                    });
                });
            }
            if let Some(i) = move_up {
                list.swap(i - 1, i);
                changed = true;
            } else if let Some(i) = move_down {
                list.swap(i, i + 1);
                changed = true;
            } else if let Some(i) = remove {
                list.remove(i);
                changed = true;
            }
        }
        let available: Vec<MiniShortcut> = MiniShortcut::ALL.iter().copied().filter(|s| !list.contains(s)).collect();
        if !available.is_empty() {
            ui.add_space(6.0);
            let sep = ui.available_rect_before_wrap();
            theme::separator_h(ui, sep.top(), sep.left()..=sep.right());
            ui.add_space(6.0);
            ui.label(theme::secondary(tr("Add shortcut"), 12.0));
            for item in available {
                ui.horizontal(|ui| {
                    ui.label(theme::secondary(item.icon(), 13.0));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if theme::icon_button(ui, ic::PLUS, false, tr("Add")).clicked() {
                            list.push(item);
                            changed = true;
                        }
                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                            ui.add(egui::Label::new(theme::text(item.label(), 12.5)).truncate());
                        });
                    });
                });
            }
        }
    });
    if changed {
        crate::mini::send_cmd(MiniCmd::SetShortcuts(list));
    }
}

/// Players of the champion select or game, by team.
fn players(ui: &mut Ui, v: &View) {
    if v.stage.phase == Phase::Unavailable || v.teams.iter().all(|(_, m)| m.is_empty()) {
        return;
    }
    let two_teams = v.teams.iter().filter(|(_, m)| !m.is_empty()).count() == 2;
    for (key, members) in &v.teams {
        if members.is_empty() {
            continue;
        }
        ui.add_space(14.0);
        let mine = members.iter().any(|m| *m == v.self_puuid);
        let title = match (two_teams, mine) {
            (true, true) => tr("Your team"),
            (true, false) => tr("Enemy team"),
            _ => super::ongoing::team_name(key),
        };
        ui.label(theme::bold(title, 13.0));
        ui.add_space(4.0);
        let mut first = true;
        for puuid in members {
            if let Some(pl) = v.players.get(puuid) {
                if !first {
                    ui.add_space(4.0);
                }
                first = false;
                player_row(ui, v, pl, 30.0);
            }
        }
    }
}

/// Champion, name, rank and recent form of a player.
fn player_row(ui: &mut Ui, v: &View, pl: &Player, icon_size: f32) {
    let c = p();
    let is_self = pl.puuid == v.self_puuid;
    let frame = egui::Frame::none().fill(if is_self { c.selected } else { c.control }).rounding(Rounding::same(8.0)).inner_margin(Margin::symmetric(8.0, 6.0));
    frame.show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            // No champion yet (lobby): the profile icon instead.
            let icon = pl.summoner.get().map(|s| s.profile_icon).unwrap_or(0);
            if pl.champion_id > 0 {
                super::widgets::asset_image(ui, &assets::champion_icon(pl.champion_id), icon_size, 6.0);
            } else if icon > 0 {
                super::widgets::asset_image(ui, &assets::profile_icon(icon), icon_size, icon_size / 2.0);
            } else {
                let (r, _) = ui.allocate_exact_size(vec2(icon_size, icon_size), Sense::hover());
                ui.painter().rect_filled(r, Rounding::same(6.0), c.separator);
            }
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 1.0;
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 5.0;
                    if let Some(i) = v.premade_of(&pl.puuid) {
                        let (r, _) = ui.allocate_exact_size(vec2(8.0, 8.0), Sense::hover());
                        ui.painter().circle_filled(r.center(), 4.0, premade_color(i));
                    }
                    let pos = pl.position();
                    let name = pl.riot_id().unwrap_or_else(|| {
                        if pos.is_empty() { tr("Hidden player").to_string() } else { tr(select::groups::position_label(&pos.to_lowercase())).to_string() }
                    });
                    if is_self {
                        // "You" kept, the name cut before it.
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.label(theme::secondary(tr("You"), 11.5));
                            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                ui.add(egui::Label::new(theme::bold(&name, 13.0)).truncate()).on_hover_text(&name);
                            });
                        });
                    } else {
                        ui.add(egui::Label::new(theme::bold(&name, 13.0)).truncate()).on_hover_text(&name);
                    }
                });
                ui.add(egui::Label::new(theme::secondary(form_line(v, pl), 11.5)).truncate());
            });
        });
    });
}

/// "Solo Gold II · 54% (20) · KDA 3.1", with whatever is loaded.
fn form_line(v: &View, pl: &Player) -> String {
    let mut parts: Vec<String> = Vec::new();
    match &pl.ranked {
        ongoing::Load::Ready(r) => parts.push(trf("Solo {rank}", &[("rank", &r.solo().short())])),
        ongoing::Load::Failed(_) => {}
        _ => parts.push(tr("Loading…").to_string()),
    }
    if let Some(a) = pl.analysis.as_deref() {
        // Arena games left out outside Arena, like on the Ongoing page.
        let wl = crate::lcu::ongoing::insight::win_loss(a, v.stage.is_cherry());
        if wl.count > 0 {
            parts.push(format!("{:.0}% ({})", wl.win_rate * 100.0, wl.count));
            parts.push(format!("KDA {:.1}", a.summary.avg_kda));
        }
    }
    parts.join("  ·  ")
}

