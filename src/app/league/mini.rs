//! Content of the Mini Lookout window and of the players overlay of the
//! game (`crate::mini` shows and hides them).
//! - Mini Lookout: the client phase, quick switches for the automation, the
//!   planned picks and bans, and the players of the champion select.
//! - Players overlay: both teams of the game, side by side.
//!
//! Both run as deferred egui viewports: the main window may be hidden and
//! not painting (in game), so everything is read from the shared client
//! state, never from the app.

use super::ongoing::premade_color;
use crate::i18n::{tr, trf};
use crate::lcu::ongoing::roster::Phase;
use crate::lcu::ongoing::{self, Player, View};
use crate::lcu::{self, assets, select, Conn};
use crate::theme::{self, p};
use eframe::egui::{self, vec2, Align, Layout, Margin, Rounding, Sense, Ui};
use egui_phosphor::regular as ic;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Viewport of the window.
fn viewport_id() -> egui::ViewportId {
    egui::ViewportId::from_hash_of("lookout-mini")
}

/// Keeps the window alive for this frame of the main window (to be called
/// every frame while the feature is on). `pos`: saved position.
pub fn keep(ctx: &egui::Context, pos: Option<[f32; 2]>) {
    let mut b = egui::ViewportBuilder::default()
        .with_title(crate::mini::MINI.title)
        .with_inner_size([340.0, 560.0])
        .with_min_inner_size([280.0, 220.0])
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

/// Last position seen, to report moves only.
static LAST_POS: Mutex<Option<[f32; 2]>> = Mutex::new(None);

fn window(ctx: &egui::Context) {
    // Closing only hides it.
    if ctx.input(|i| i.viewport().close_requested()) {
        ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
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
    egui::CentralPanel::default().frame(egui::Frame::none().fill(c.bg).inner_margin(Margin::same(12.0))).show(ctx, |ui| {
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, body);
    });
}

/// Text of a gameflow phase.
fn phase_label(phase: &str) -> &'static str {
    match phase {
        "Lobby" => tr("In lobby"),
        "Matchmaking" => tr("In queue"),
        "ReadyCheck" => tr("Match found"),
        "ChampSelect" => tr("Champion select"),
        "GameStart" | "InProgress" | "Reconnect" => tr("In game"),
        "WaitingForStats" | "PreEndOfGame" | "EndOfGame" => tr("End of game"),
        _ => tr("Waiting for a game"),
    }
}

fn body(ui: &mut Ui) {
    let c = p();
    let snap = lcu::snapshot();
    let connected = lcu::shared().conn == Conn::Connected;
    let v = ongoing::view();
    ui.horizontal(|ui| {
        ui.label(theme::bold("Lookout", 15.0));
        let mut sub = phase_label(snap.phase()).to_string();
        if connected && v.stage.queue_id > 0 && v.stage.phase != Phase::Unavailable {
            sub = format!("{sub}  ·  {}", assets::queue(v.stage.queue_id));
        }
        ui.label(theme::secondary(if connected { sub } else { tr("Not connected").to_string() }, 12.0));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if theme::icon_button(ui, ic::ARROW_SQUARE_OUT, false, tr("Open Lookout")).clicked() {
                crate::window::show();
            }
        });
    });
    ui.add_space(10.0);
    if !connected {
        ui.label(theme::secondary(tr("Start the League client: Lookout connects to it by itself."), 12.5));
        return;
    }
    switches(ui);
    let status = select::status();
    if status.in_champ_select && !status.pending.is_empty() {
        ui.add_space(10.0);
        let now = Instant::now();
        for pd in &status.pending {
            let left = pd.fire_at.saturating_duration_since(now).as_secs_f32();
            ui.horizontal(|ui| {
                super::widgets::asset_image(ui, &assets::champion_icon(pd.champion), 20.0, 5.0);
                let text = trf(pd.kind.sentence(), &[("champion", &select::champion_name(pd.champion)), ("s", &format!("{left:.1}"))]);
                ui.label(theme::text(text, 12.5).color(c.text));
            });
        }
    }
    players(ui, &v);
}

/// One switch line; returns true when it was flipped.
fn switch(ui: &mut Ui, label: &str, on: &mut bool) -> bool {
    ui.horizontal(|ui| {
        ui.label(theme::text(label, 13.0));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| theme::toggle(ui, on).changed()).inner
    })
    .inner
}

/// Quick switches of the automation (saved in the client settings).
fn switches(ui: &mut Ui) {
    let cfg = lcu::config::get();
    let status = select::status();
    let group = status.group;
    theme::card().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 6.0;
        let mut accept = cfg.gameflow.auto_accept;
        if switch(ui, tr("Auto accept"), &mut accept) {
            lcu::config::update(|c| c.gameflow.auto_accept = accept);
        }
        // Pick and ban settings belong to the game mode of the champion select.
        if let Some(g) = group {
            let (mut pick, mut ban) = (cfg.select.pick_of(g), cfg.select.ban_of(g));
            if switch(ui, tr("Auto pick"), &mut pick.enabled) {
                lcu::config::update(|c| {
                    c.select.pick.insert(g.to_string(), pick.clone());
                });
            }
            if switch(ui, tr("Auto ban"), &mut ban.enabled) {
                lcu::config::update(|c| {
                    c.select.ban.insert(g.to_string(), ban.clone());
                });
            }
            // Pause of the auto pick and ban, for this champion select only.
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
        let mut mute = cfg.mute.champ_select;
        if switch(ui, tr("Mute the other players"), &mut mute) {
            lcu::config::update(|c| c.mute.champ_select = mute);
        }
    });
}

/// Viewport of the players overlay.
fn players_id() -> egui::ViewportId {
    egui::ViewportId::from_hash_of("lookout-players")
}

/// Keeps the players overlay alive for this frame of the main window (to
/// be called every frame).
pub fn keep_players(ctx: &egui::Context) {
    let b = egui::ViewportBuilder::default()
        .with_title(crate::mini::PLAYERS.title)
        .with_inner_size([980.0, 560.0])
        .with_decorations(false)
        .with_resizable(false)
        .with_always_on_top()
        .with_taskbar(false)
        // Shown by `crate::mini` only.
        .with_visible(false);
    ctx.show_viewport_deferred(players_id(), b, |ctx, _| players_window(ctx));
}

fn players_window(ctx: &egui::Context) {
    if ctx.input(|i| i.viewport().close_requested()) {
        ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        crate::mini::PLAYERS.hide();
    }
    ctx.request_repaint_after(Duration::from_millis(500));
    let c = p();
    let frame = egui::Frame::none().fill(c.bg).stroke(egui::Stroke::new(1.0_f32, c.separator)).inner_margin(Margin::same(18.0));
    egui::CentralPanel::default().frame(frame).show(ctx, |ui| {
        let v = ongoing::view();
        ui.horizontal(|ui| {
            ui.label(theme::bold("Lookout", 16.0));
            if v.stage.queue_id > 0 {
                ui.label(theme::secondary(assets::queue(v.stage.queue_id), 13.0));
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let key = crate::mini::hotkey();
                if !key.is_empty() {
                    ui.label(theme::secondary(trf("{key} to hide", &[("key", &key)]), 12.0));
                }
            });
        });
        ui.add_space(12.0);
        let teams: Vec<&(String, Vec<String>)> = v.teams.iter().filter(|(_, m)| !m.is_empty()).collect();
        if teams.is_empty() || v.stage.phase == Phase::Unavailable {
            ui.label(theme::secondary(tr("The teams appear when the game has loaded."), 13.0));
            return;
        }
        // The user's team first.
        let mut teams = teams;
        teams.sort_by_key(|(_, m)| !m.iter().any(|p| *p == v.self_puuid));
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            let n = teams.len().clamp(1, 2);
            ui.columns(n, |cols| {
                for (i, (key, members)) in teams.iter().enumerate() {
                    let ui = &mut cols[i % n];
                    let title = match (teams.len() == 2, i) {
                        (true, 0) => tr("Your team"),
                        (true, _) => tr("Enemy team"),
                        _ => super::ongoing::team_name(key),
                    };
                    ui.label(theme::bold(title, 14.0).color(if i == 0 { c.accent } else { c.red }));
                    ui.add_space(6.0);
                    for puuid in members {
                        if let Some(pl) = v.players.get(puuid) {
                            player_row(ui, &v, pl, 38.0);
                        }
                    }
                }
            });
        });
    });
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
        for puuid in members {
            if let Some(pl) = v.players.get(puuid) {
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
                    ui.label(theme::bold(name, 13.0));
                    if is_self {
                        ui.label(theme::secondary(tr("You"), 11.5));
                    }
                });
                ui.label(theme::secondary(form_line(pl), 11.5));
            });
        });
    });
    ui.add_space(4.0);
}

/// "Solo Gold II · 54% (20) · KDA 3.1", with whatever is loaded.
fn form_line(pl: &Player) -> String {
    let mut parts: Vec<String> = Vec::new();
    match &pl.ranked {
        ongoing::Load::Ready(r) => parts.push(trf("Solo {rank}", &[("rank", &r.solo().short())])),
        ongoing::Load::Failed(_) => {}
        _ => parts.push(tr("Loading…").to_string()),
    }
    if let Some(a) = pl.analysis.as_deref() {
        let wl = a.win_loss.all;
        if wl.count > 0 {
            parts.push(format!("{:.0}% ({})", wl.win_rate * 100.0, wl.count));
            parts.push(format!("KDA {:.1}", a.summary.avg_kda));
        }
    }
    parts.join("  ·  ")
}

