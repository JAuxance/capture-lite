//! Match list of a player tab: queue filter, game cards and "Load more".
//! A clicked game opens its details (see `history_details.rs`) under its card.

use super::{details, fmt_ago, fmt_date, fmt_duration, fmt_k, outcome_color, OpenPlayer, PlayerTab};
use crate::i18n::{tr, trf};
use crate::lcu::assets;
use crate::lcu::history::{Game, QueueFilter};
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

/// Height of a game card.
const CARD_H: f32 = 72.0;
/// Distance between the three text lines of a card.
const CARD_LINE: f32 = 17.0;

/// One game card; a click toggles the details panel below it.
///
/// Painted at fixed positions: the three text lines of every block (result,
/// KDA, farm) sit on the same three heights, and long texts are cut instead
/// of running into the next block.
fn game_card(ui: &mut Ui, tab: &mut PlayerTab, g: &Game, width: f32, open: &mut Option<OpenPlayer>) {
    let c = p();
    let Some(me) = g.participant(&tab.puuid).cloned() else {
        return;
    };
    let expanded = tab.expanded == Some(g.id);
    let color = outcome_color(me.outcome);
    let (rect, resp) = ui.allocate_exact_size(vec2(width, CARD_H), Sense::click());
    let id = resp.id;
    // A list of games: rows under a rule; the open one is filled, the one
    // under the pointer lightly so.
    let hov = theme::anim::flag(ui.ctx(), id.with("hov"), ui.rect_contains_pointer(rect), theme::anim::FAST);
    if expanded {
        ui.painter().rect_filled(rect, Rounding::same(6.0), c.selected);
    } else if hov > 0.0 {
        ui.painter().rect_filled(rect, Rounding::same(6.0), c.text.gamma_multiply(0.035 * hov));
    }
    // Result colour strip on the left edge.
    ui.painter().rect_filled(Rect::from_min_size(rect.min + vec2(0.0, 8.0), vec2(3.0, rect.height() - 16.0)), Rounding::ZERO, color.gamma_multiply(0.85));
    if !expanded {
        ui.painter().hline(rect.x_range(), rect.bottom() + 4.0, Stroke::new(1.0_f32, c.separator));
    }
    let cy = rect.center().y;
    let lines = [cy - CARD_LINE, cy, cy + CARD_LINE];
    let mut x = rect.left() + 16.0;

    // Champion, then spells and runes as a 2 × 2 block of the same height.
    details::champion(ui, Rect::from_min_size(pos2(x, cy - 24.0), vec2(48.0, 48.0)), me.champion_id, me.level, id.with("champ"));
    x += 48.0 + 10.0;
    let slot = |col: f32, line: f32| Rect::from_min_size(pos2(x + col * 25.0, cy - 24.0 + line * 26.0), vec2(22.0, 22.0));
    for (i, s) in me.spells.iter().enumerate() {
        let r = slot(0.0, i as f32);
        details::image(ui, &details::spell_icon(*s), r, 4.0);
        if let Some(name) = assets::data().spells.get(s).map(|e| e.name.clone()).filter(|n| !n.is_empty()) {
            details::tip(ui, r, id.with(("spell", i)), name);
        }
    }
    details::image(ui, &details::perk_icon(me.perks.keystone()), slot(1.0, 0.0), 4.0);
    details::image(ui, &details::perk_icon(me.perks.sub_style()), slot(1.0, 1.0), 4.0);
    x += 47.0 + 16.0;

    // The blocks share what is left with the items and the caret; the
    // result block gives way first on a narrow list.
    const KDA_W: f32 = 96.0;
    const FARM_W: f32 = 104.0;
    const BLOCK_GAP: f32 = 16.0;
    let right = rect.right() - 40.0;
    let items_w = details::items_width(24.0);
    let room = right - x - KDA_W - FARM_W - BLOCK_GAP * 2.0;
    let with_items = room - items_w - BLOCK_GAP >= 120.0;
    let result_w = (if with_items { room - items_w - BLOCK_GAP } else { room }).clamp(60.0, 170.0);
    let line = |x: f32, y: f32, text: String, font: FontId, color: Color32, w: f32| -> Rect {
        let g = details::truncated(ui, &text, font, color, w);
        let r = Rect::from_min_size(pos2(x, y - g.size().y / 2.0), g.size());
        ui.painter().galley(r.min, g, color);
        r
    };

    // Result, queue, date.
    let result = if g.is_cherry() && me.subteam_placement > 0 { place(me.subteam_placement) } else { me.outcome.label().to_string() };
    let res_rect = line(x, lines[0], result, details::bold(14.0), color, result_w);
    // Optional LP delta pill (recorded by Lookout after ranked games).
    if let Some(&delta) = tab.lp_by_game.get(&g.id) {
        let lp_txt = super::lp::fmt_delta(delta);
        let lp_col = if delta > 0 {
            c.green
        } else if delta < 0 {
            c.red
        } else {
            c.text2
        };
        let lp_g = ui.painter().layout_no_wrap(lp_txt, details::bold(12.0), lp_col);
        let pill_w = lp_g.size().x + 14.0;
        let pill_h = 22.0;
        // Place right-aligned before the caret when there is room after items;
        // otherwise tuck cleanly beside the Victory/Defeat label.
        let right_x = rect.right() - 40.0 - pill_w;
        let after_items = x + result_w + BLOCK_GAP + KDA_W + BLOCK_GAP + FARM_W + BLOCK_GAP + if with_items { items_w + 12.0 } else { 0.0 };
        let pill_pos = if right_x >= after_items {
            Some(pos2(right_x, cy - pill_h / 2.0))
        } else if res_rect.right() + 8.0 + pill_w <= x + result_w {
            Some(pos2(res_rect.right() + 8.0, lines[0] - pill_h / 2.0))
        } else {
            None
        };
        if let Some(p0) = pill_pos {
            let pr = Rect::from_min_size(p0, vec2(pill_w, pill_h));
            ui.painter().rect_filled(pr, Rounding::same(6.0), lp_col.gamma_multiply(0.14));
            ui.painter().rect_stroke(pr, Rounding::same(6.0), Stroke::new(1.0_f32, lp_col.gamma_multiply(0.32)));
            ui.painter().galley(pos2(pr.left() + 7.0, pr.center().y - lp_g.size().y / 2.0), lp_g, lp_col);
        }
    }
    line(x, lines[1], assets::queue(g.queue_id), details::regular(12.5), c.text, result_w);
    let when = line(x, lines[2], format!("{} · {}", fmt_ago(g.created_ms), fmt_duration(g.duration_s)), details::regular(11.5), c.text2, result_w);
    details::tip(ui, when, id.with("when"), fmt_date(g.created_ms));
    x += result_w + BLOCK_GAP;

    // KDA.
    line(x, lines[0], format!("{} / {} / {}", me.kills, me.deaths, me.assists), details::bold(14.0), c.text, KDA_W);
    line(x, lines[1], format!("{:.2} KDA", me.kda), details::regular(11.5), c.text2, KDA_W);
    line(x, lines[2], trf("{kp}% KP", &[("kp", &format!("{:.0}", me.kill_participation * 100.0))]), details::regular(11.5), c.text2, KDA_W);
    x += KDA_W + BLOCK_GAP;

    // CS, gold, position.
    let per_min = me.cs as f64 / (g.duration_s.max(60) as f64 / 60.0);
    line(x, lines[0], format!("{} CS ({per_min:.1})", me.cs), details::regular(13.0), c.text, FARM_W);
    line(x, lines[1], trf("{gold} gold", &[("gold", &fmt_k(me.gold_earned))]), details::regular(11.5), c.text2, FARM_W);
    if let Some(pos) = me.position.as_deref() {
        line(x, lines[2], super::position_name(pos).to_string(), details::regular(11.5), c.text2, FARM_W);
    }
    x += FARM_W + BLOCK_GAP;

    if with_items {
        details::items(ui, x, cy, 24.0, &me.items, id);
    }
    ui.painter().text(pos2(rect.right() - 20.0, cy), Align2::CENTER_CENTER, if expanded { ic::CARET_UP } else { ic::CARET_DOWN }, FontId::proportional(15.0), c.text3);

    if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
        tab.expanded = if expanded { None } else { Some(g.id) };
    }
    if expanded {
        ui.add_space(4.0);
        egui::Frame::none().fill(c.group).rounding(Rounding::same(6.0)).inner_margin(Margin::symmetric(16.0, 14.0)).show(ui, |ui| {
            ui.set_width(width - 32.0);
            details::meta(ui, g, true);
            ui.add_space(14.0);
            details::details(ui, g, &tab.puuid, width - 32.0, open);
        });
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

#[cfg(test)]
mod tests {
    #[test]
    fn ordinals() {
        assert_eq!(super::place(1), "1st place");
        assert_eq!(super::place(2), "2nd place");
        assert_eq!(super::place(3), "3rd place");
        assert_eq!(super::place(4), "4th place");
    }
}

