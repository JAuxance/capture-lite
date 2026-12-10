//! Match list of a player tab: queue filter, game cards, "Load more", and
//! the details panel of a clicked game (both teams, stats, damage bars).

use super::{fmt_ago, fmt_date, fmt_duration, fmt_k, outcome_color, OpenPlayer, PlayerTab};
use crate::app::league::widgets::asset_image;
use crate::i18n::{tr, trf, trk};
use crate::lcu::assets;
use crate::lcu::history::{self, Game, Participant, QueueFilter};
use crate::theme::{self, p, Kind};
use eframe::egui::{self, pos2, vec2, Align2, Color32, FontId, Margin, Rect, RichText, Rounding, Sense, Stroke, Ui};
use egui_phosphor::regular as ic;

/// Draws the list column.
pub(super) fn ui(ui: &mut Ui, tab: &mut PlayerTab, width: f32, open: &mut Option<OpenPlayer>) {
    let c = p();
    ui.horizontal(|ui| {
        let mut f = tab.filter;
        let filters: Vec<(QueueFilter, &str)> = QueueFilter::MAIN.iter().map(|&(q, l)| (q, tr(l))).collect();
        if theme::segmented(ui, &mut f, &filters) {
            tab.filter = f;
            tab.load_page(true);
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if let Some(src) = tab.source {
                let r = ui.label(theme::secondary(trf("Source: {source}", &[("source", &src.label())]), 12.0));
                if let Some(why) = &tab.fallback {
                    r.on_hover_text(trf("Riot servers were not used: {why}", &[("why", why)]));
                }
            }
        });
    });
    ui.add_space(10.0);

    // A game opened from the "met" records.
    if tab.inspect_loading() {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(theme::secondary(tr("Loading the game…"), 12.5));
        });
    }
    if let Some(e) = &tab.inspect_error {
        ui.label(RichText::new(trf("Could not load the game: {e}", &[("e", e)])).size(12.5).color(c.red));
    }
    if let Some(g) = tab.inspected.clone() {
        ui.horizontal(|ui| {
            ui.label(theme::bold(tr("Game met before"), 13.0));
            if ui.add(egui::Label::new(RichText::new(ic::X).size(13.0).color(c.text3)).sense(Sense::click())).clicked() {
                tab.inspected = None;
            }
        });
        ui.add_space(4.0);
        game_card(ui, tab, &g, width, open);
        ui.add_space(14.0);
    }

    if tab.games.is_empty() {
        if tab.page_loading() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(theme::secondary(tr("Loading matches…"), 13.0));
            });
        } else if let Some(e) = &tab.page_error {
            ui.label(RichText::new(trf("Unable to load the match history: {e}", &[("e", e)])).size(13.0).color(c.red));
            if theme::button(ui, Kind::Secondary, Some(ic::ARROW_CLOCKWISE), tr("Retry")).clicked() {
                tab.load_page(true);
            }
        } else {
            ui.label(theme::secondary(tr("No matches found for this queue."), 13.0));
            if tab.has_more && theme::button(ui, Kind::Secondary, None, tr("Load older games")).clicked() {
                tab.load_page(false);
            }
        }
        return;
    }
    let games = tab.games.clone();
    for g in &games {
        game_card(ui, tab, g, width, open);
        ui.add_space(8.0);
    }
    ui.add_space(6.0);
    ui.vertical_centered(|ui| {
        if tab.page_loading() {
            ui.spinner();
        } else if let Some(e) = &tab.page_error {
            ui.label(RichText::new(trf("Unable to load more: {e}", &[("e", e)])).size(12.5).color(c.red));
            if theme::button(ui, Kind::Secondary, Some(ic::ARROW_CLOCKWISE), tr("Retry")).clicked() {
                tab.load_page(false);
            }
        } else if tab.has_more {
            if theme::button(ui, Kind::Secondary, Some(ic::CARET_DOWN), tr("Load more")).clicked() {
                tab.load_page(false);
            }
        } else {
            ui.label(theme::secondary(tr("No older games."), 12.5));
        }
    });
}

/// Icon of a summoner spell (empty when unknown).
fn spell_icon(id: i64) -> String {
    assets::data().spells.get(&id).map(|e| e.icon.clone()).unwrap_or_default()
}

/// Icon of a rune (perk) or rune tree (style).
fn perk_icon(id: i64) -> String {
    let d = assets::data();
    d.perks.get(&id).or_else(|| d.styles.get(&id)).map(|e| e.icon.clone()).unwrap_or_default()
}

/// Small square icon with a hover name; an empty slot is a dim square.
fn icon(ui: &mut Ui, path: &str, size: f32, hover: &str) {
    let r = asset_image(ui, path, size, 4.0);
    if !hover.is_empty() {
        r.on_hover_text(hover);
    }
}

/// Item slots 0..=6 (the trinket last).
pub(super) fn items_row(ui: &mut Ui, items: &[i64; 7], size: f32) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        for &it in items {
            let name = if it > 0 { history::item_name(it) } else { String::new() };
            icon(ui, &history::item_icon(it), size, &name);
        }
    });
}

/// Rounded champion icon with the champion level in a corner badge.
pub(super) fn champion_with_level(ui: &mut Ui, champion: i64, level: i64, size: f32) -> egui::Response {
    let c = p();
    let r = asset_image(ui, &assets::champion_icon(champion), size, 8.0);
    if level > 0 {
        let g = ui.painter().layout_no_wrap(level.to_string(), FontId::new(10.5, theme::bold_family()), c.text);
        let badge = Rect::from_min_size(r.rect.right_bottom() - vec2(g.size().x + 8.0, 16.0), vec2(g.size().x + 8.0, 16.0));
        ui.painter().rect_filled(badge, Rounding::same(5.0), c.bg.gamma_multiply(0.92));
        let gs = g.size();
        ui.painter().galley(badge.center() - gs / 2.0, g, c.text);
    }
    r.on_hover_text(assets::champion(champion))
}

/// One game card; a click toggles the details panel below it.
fn game_card(ui: &mut Ui, tab: &mut PlayerTab, g: &Game, width: f32, open: &mut Option<OpenPlayer>) {
    let c = p();
    let Some(me) = g.participant(&tab.puuid).cloned() else {
        return;
    };
    let expanded = tab.expanded == Some(g.id);
    let color = outcome_color(me.outcome);
    let frame = egui::Frame::none()
        // A list of games: rows under a rule; only the open one is filled.
        .fill(if expanded { c.selected } else { eframe::egui::Color32::TRANSPARENT })
        .rounding(Rounding::same(6.0))
        .inner_margin(Margin { left: 16.0, right: 12.0, top: 10.0, bottom: 10.0 });
    let resp = frame.show(ui, |ui| {
        ui.set_width(width - 28.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 10.0;
            champion_with_level(ui, me.champion_id, me.level, 48.0);
            // Spells and runes.
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 3.0;
                for s in me.spells {
                    let name = assets::data().spells.get(&s).map(|e| e.name.clone()).unwrap_or_default();
                    icon(ui, &spell_icon(s), 21.0, &name);
                }
            });
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 3.0;
                icon(ui, &perk_icon(me.perks.keystone()), 21.0, "");
                icon(ui, &perk_icon(me.perks.sub_style()), 21.0, "");
            });
            // Result, queue, date.
            ui.allocate_ui_with_layout(vec2(150.0, 50.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 1.0;
                    let result = if g.is_cherry() && me.subteam_placement > 0 {
                        place(me.subteam_placement)
                    } else {
                        me.outcome.label().to_string()
                    };
                    ui.label(RichText::new(result).font(FontId::new(14.0, theme::bold_family())).color(color));
                    ui.label(theme::text(assets::queue(g.queue_id), 12.5));
                    ui.label(theme::secondary(format!("{} · {}", fmt_ago(g.created_ms), fmt_duration(g.duration_s)), 11.5))
                        .on_hover_text(fmt_date(g.created_ms));
                });
            });
            // KDA.
            ui.allocate_ui_with_layout(vec2(96.0, 50.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 1.0;
                    ui.label(theme::bold(format!("{} / {} / {}", me.kills, me.deaths, me.assists), 14.0));
                    ui.label(theme::secondary(format!("{:.2} KDA", me.kda), 11.5));
                    ui.label(theme::secondary(trf("{kp}% KP", &[("kp", &format!("{:.0}", me.kill_participation * 100.0))]), 11.5));
                });
            });
            // CS and gold.
            ui.allocate_ui_with_layout(vec2(92.0, 50.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 1.0;
                    let per_min = me.cs as f64 / (g.duration_s.max(60) as f64 / 60.0);
                    ui.label(theme::text(format!("{} CS ({per_min:.1})", me.cs), 12.5));
                    ui.label(theme::text(trf("{gold} gold", &[("gold", &fmt_k(me.gold_earned))]), 12.5));
                    if let Some(pos) = me.position.as_deref() {
                        ui.label(theme::secondary(super::position_name(pos), 11.5));
                    }
                });
            });
            if ui.available_width() > 190.0 {
                items_row(ui, &me.items, 24.0);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(RichText::new(if expanded { ic::CARET_UP } else { ic::CARET_DOWN }).size(15.0).color(c.text3));
            });
        });
    });
    // Result colour strip on the left edge.
    let r = resp.response.rect;
    ui.painter().rect_filled(
        Rect::from_min_size(r.min + vec2(0.0, 8.0), vec2(3.0, r.height() - 16.0)),
        Rounding::ZERO,
        color.gamma_multiply(0.85),
    );
    if !expanded {
        ui.painter().hline(r.x_range(), r.bottom() + ui.spacing().item_spacing.y / 2.0, eframe::egui::Stroke::new(1.0_f32, c.separator));
    }
    let click = resp.response.interact(Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
    if click.clicked() {
        tab.expanded = if expanded { None } else { Some(g.id) };
    }
    if expanded {
        ui.add_space(4.0);
        details(ui, g, &tab.puuid, width, open);
    }
}

/// Arena placement: `1st place`, `2nd place`, `3rd place`, `4th place`... (at most 8).
fn place(n: i64) -> String {
    match n {
        1 => tr("1st place").into(),
        2 => tr("2nd place").into(),
        3 => tr("3rd place").into(),
        _ => trf("{n}th place", &[("n", &n)]),
    }
}

/// Name of a team identifier.
fn team_name(key: &str) -> String {
    match key {
        "TEAM-100" => tr("Blue team").into(),
        "TEAM-200" => tr("Red team").into(),
        k => match k.strip_prefix("CHERRY-") {
            Some(n) => trf("Team {n}", &[("n", &n)]),
            None => k.to_string(),
        },
    }
}

/// Details panel: one table per team with stats and damage bars.
pub(super) fn details(ui: &mut Ui, g: &Game, me: &str, width: f32, open: &mut Option<OpenPlayer>) {
    let c = p();
    let max_dmg = g.participants.iter().map(|p| p.damage_to_champions).max().unwrap_or(1).max(1);
    let max_taken = g.participants.iter().map(|p| p.damage_taken).max().unwrap_or(1).max(1);
    egui::Frame::none().fill(c.group).rounding(Rounding::same(6.0)).inner_margin(Margin::same(14.0)).show(ui, |ui| {
        ui.set_width(width - 28.0);
        ui.horizontal(|ui| {
            ui.label(theme::secondary(
                format!("{} · {} · {} · {}", assets::queue(g.queue_id), fmt_date(g.created_ms), fmt_duration(g.duration_s), trf("Game {id}", &[("id", &g.id)])),
                12.0,
            ));
            if !g.version.is_empty() {
                ui.label(theme::secondary(trf("Patch {version}", &[("version", &g.version.split('.').take(2).collect::<Vec<_>>().join("."))]), 12.0));
            }
        });
        for key in g.team_keys() {
            ui.add_space(10.0);
            let members = g.team_members(&key);
            let Some(first) = members.first() else { continue };
            let (k, d, a) = members.iter().fold((0, 0, 0), |t, p| (t.0 + p.kills, t.1 + p.deaths, t.2 + p.assists));
            let gold: i64 = members.iter().map(|p| p.gold_earned).sum();
            ui.horizontal(|ui| {
                ui.label(RichText::new(first.outcome.label()).font(FontId::new(13.5, theme::bold_family())).color(outcome_color(first.outcome)));
                ui.label(theme::bold(team_name(&key), 13.5));
                ui.label(theme::secondary(trf("{k} / {d} / {a} · {gold} gold", &[("k", &k), ("d", &d), ("a", &a), ("gold", &fmt_k(gold))]), 12.0));
                if let Some(t) = g.team(first.team_id).filter(|_| !g.is_cherry()) {
                    ui.label(theme::secondary(
                        trf("{towers} towers · {dragons} dragons · {barons} barons · {grubs} grubs",
                            &[("towers", &t.tower.kills), ("dragons", &t.dragon.kills), ("barons", &t.baron.kills), ("grubs", &t.horde.kills)],
                        ),
                        12.0,
                    ));
                }
            });
            if let Some(t) = g.team(first.team_id).filter(|t| !t.bans.is_empty() && !g.is_cherry()) {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 3.0;
                    ui.label(theme::secondary(tr("Bans"), 11.5));
                    for (champ, _) in &t.bans {
                        if *champ > 0 {
                            asset_image(ui, &assets::champion_icon(*champ), 18.0, 4.0).on_hover_text(assets::champion(*champ));
                        }
                    }
                });
            }
            ui.add_space(4.0);
            egui::Grid::new(("details", g.id, key.as_str())).num_columns(8).spacing(vec2(12.0, 4.0)).min_row_height(30.0).show(ui, |ui| {
                for h in [trk("Player"), "KDA", trk("Damage"), trk("Taken"), trk("Gold"), "CS", trk("Vision"), trk("Items")] {
                    ui.label(theme::secondary(tr(h), 11.5));
                }
                ui.end_row();
                for p in members {
                    player_row(ui, p, me, max_dmg, max_taken, open);
                    ui.end_row();
                }
            });
        }
    });
}

/// One row of the details table.
fn player_row(ui: &mut Ui, p: &Participant, me: &str, max_dmg: i64, max_taken: i64, open: &mut Option<OpenPlayer>) {
    let c = theme::p();
    ui.horizontal(|ui| {
        // Fixed width: a truncated label in a grid cell otherwise shrinks to "…".
        ui.set_width(190.0);
        ui.spacing_mut().item_spacing.x = 6.0;
        champion_with_level(ui, p.champion_id, p.level, 26.0);
        let name = if p.tag_line.is_empty() { p.game_name.clone() } else { format!("{}#{}", p.game_name, p.tag_line) };
        let shown = if name.is_empty() { assets::champion(p.champion_id) } else { name.clone() };
        let is_me = p.puuid == me;
        let text = RichText::new(shown).size(12.5).color(if is_me { c.accent } else { c.text });
        let clickable = !is_me && !p.puuid.is_empty() && p.puuid != history::EMPTY_PUUID;
        let r = ui.add(egui::Label::new(text).sense(if clickable { Sense::click() } else { Sense::hover() }).truncate());
        if clickable && r.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(tr("Open match history")).clicked() {
            *open = Some(OpenPlayer { puuid: p.puuid.clone(), label: name });
        }
    });
    ui.label(theme::text(format!("{}/{}/{}", p.kills, p.deaths, p.assists), 12.5)).on_hover_text(trf("{kda} KDA · {kp}% KP", &[("kda", &format!("{:.2}", p.kda)), ("kp", &format!("{:.0}", p.kill_participation * 100.0))]));
    bar(ui, p.damage_to_champions, max_dmg, c.red);
    bar(ui, p.damage_taken, max_taken, c.teal);
    ui.label(theme::text(fmt_k(p.gold_earned), 12.5));
    ui.label(theme::text(p.cs.to_string(), 12.5));
    ui.label(theme::text(p.vision_score.to_string(), 12.5));
    items_row(ui, &p.items, 20.0);
}

/// Horizontal bar of `value / max` with the value written on it.
fn bar(ui: &mut Ui, value: i64, max: i64, color: Color32) {
    let c = p();
    let (rect, resp) = ui.allocate_exact_size(vec2(96.0, 16.0), Sense::hover());
    ui.painter().rect_filled(rect, Rounding::same(4.0), c.control);
    let frac = (value as f32 / max.max(1) as f32).clamp(0.0, 1.0);
    let fill = Rect::from_min_size(rect.min, vec2(rect.width() * frac, rect.height()));
    ui.painter().rect_filled(fill, Rounding::same(4.0), color.gamma_multiply(0.55));
    ui.painter().rect_stroke(rect, Rounding::same(4.0), Stroke::new(1.0_f32, c.separator));
    ui.painter().text(pos2(rect.left() + 6.0, rect.center().y), Align2::LEFT_CENTER, fmt_k(value), FontId::proportional(11.0), c.text);
    resp.on_hover_text(value.to_string());
}

#[cfg(test)]
mod tests {
    #[test]
    fn ordinals_and_team_names() {
        assert_eq!(super::place(1), "1st place");
        assert_eq!(super::place(2), "2nd place");
        assert_eq!(super::place(3), "3rd place");
        assert_eq!(super::place(4), "4th place");
        assert_eq!(super::team_name("TEAM-200"), "Red team");
        assert_eq!(super::team_name("CHERRY-3"), "Team 3");
    }
}

