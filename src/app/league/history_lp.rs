//! Daily LP counter and evolution graph shown in the Match history page.
//!
//! Reads the local `lp_history` table (populated automatically by
//! `crate::lcu::results` after each ranked game) and renders a compact card
//! with queue (`Solo/Duo` / `Flex`) and range (`Today` / `7d` / `30d`) toggles,
//! a net LP counter, W/L record, and an interactive hoverable curve.

use super::{details, PlayerTab};
use crate::db::{self, Db, LpEntry};
use crate::i18n::{tr, trf};
use crate::theme::{self, p};
use chrono::{Local, TimeZone};
use eframe::egui::{self, pos2, vec2, Align, Align2, Color32, FontId, Layout, Margin, Mesh, RichText, Rounding, Sense, Shape, Stroke, Ui};
use std::time::{Duration, Instant};

const QUEUE_SOLO: &str = "RANKED_SOLO_5x5";
const QUEUE_FLEX: &str = "RANKED_FLEX_SR";

/// Refreshes the tab's cached LP data from SQLite at most every 4 seconds (or
/// immediately when `force` is true, e.g. on queue/range change or tab open).
pub(super) fn refresh(tab: &mut PlayerTab, force: bool) {
    if !force && tab.lp_loaded_at.is_some_and(|t| t.elapsed() < Duration::from_secs(4)) {
        return;
    }
    tab.lp_loaded_at = Some(Instant::now());
    let Ok(db) = Db::open(&crate::paths::get().db) else { return };
    let queue = if tab.lp_queue == 1 { QUEUE_FLEX } else { QUEUE_SOLO };
    let since_ms = range_start_ms(tab.lp_range);
    tab.lp_entries = db.lp_entries(&tab.puuid, queue, since_ms);
    tab.lp_by_game = db.lp_deltas_by_game(&tab.puuid);
}

/// Start timestamp (Unix ms) of the selected range in local time.
fn range_start_ms(range: u8) -> f64 {
    let now = Local::now();
    let start = match range {
        0 => now.date_naive().and_hms_opt(0, 0, 0).and_then(|dt| Local.from_local_datetime(&dt).single()),
        1 => Some(now - chrono::Duration::days(7)),
        _ => Some(now - chrono::Duration::days(30)),
    };
    start.map(|dt| dt.timestamp_millis() as f64).unwrap_or(0.0)
}

/// Formats a tier/division/LP entry cleanly (e.g. `Gold IV · 72 LP` or `Master · 140 LP`).
pub(super) fn fmt_rank(tier: &str, div: &str, lp: i32) -> String {
    let t = match tier.to_ascii_uppercase().as_str() {
        "IRON" => tr("Iron"),
        "BRONZE" => tr("Bronze"),
        "SILVER" => tr("Silver"),
        "GOLD" => tr("Gold"),
        "PLATINUM" => tr("Platinum"),
        "EMERALD" => tr("Emerald"),
        "DIAMOND" => tr("Diamond"),
        "MASTER" => tr("Master"),
        "GRANDMASTER" => tr("Grandmaster"),
        "CHALLENGER" => tr("Challenger"),
        _ => tier,
    };
    let is_apex = matches!(tier.to_ascii_uppercase().as_str(), "MASTER" | "GRANDMASTER" | "CHALLENGER");
    if is_apex || div.is_empty() || div == "NA" {
        format!("{t} · {lp} LP")
    } else {
        format!("{t} {div} · {lp} LP")
    }
}

/// Compact rank label for the right LP column on match rows (e.g. `Gold IV · 67`).
pub(super) fn fmt_rank_compact(tier: &str, div: &str, lp: i32) -> String {
    let t = match tier.to_ascii_uppercase().as_str() {
        "IRON" => tr("Iron"),
        "BRONZE" => tr("Bronze"),
        "SILVER" => tr("Silver"),
        "GOLD" => tr("Gold"),
        "PLATINUM" => tr("Platinum"),
        "EMERALD" => tr("Emerald"),
        "DIAMOND" => tr("Diamond"),
        "MASTER" => tr("Master"),
        "GRANDMASTER" => tr("Grandmaster"),
        "CHALLENGER" => tr("Challenger"),
        _ => tier,
    };
    let is_apex = matches!(tier.to_ascii_uppercase().as_str(), "MASTER" | "GRANDMASTER" | "CHALLENGER");
    if is_apex || div.is_empty() || div == "NA" {
        format!("{t} · {lp}")
    } else {
        format!("{t} {div} · {lp}")
    }
}

/// Formats a signed LP delta (`+24 LP`, `-19 LP`, `0 LP`).
pub(super) fn fmt_delta(delta: i32) -> String {
    if delta > 0 {
        format!("+{delta} LP")
    } else {
        format!("{delta} LP")
    }
}

/// Draws the LP tracker card right under the player profile header (for both
/// the local player and any viewed/pinned/connected player profile).
pub(super) fn ui(ui: &mut Ui, tab: &mut PlayerTab, width: f32) -> bool {
    refresh(tab, false);
    // Show whenever the player has ranked data or any recorded LP history.
    let has_ranked = tab.ranked.as_ref().is_some_and(|r| {
        db::rank_score(&r.solo().tier, &r.solo().division, r.solo().lp as i32).is_some()
            || db::rank_score(&r.flex().tier, &r.flex().division, r.flex().lp as i32).is_some()
    });
    if !tab.is_self() && !has_ranked && tab.lp_entries.is_empty() && tab.lp_by_game.is_empty() {
        return false;
    }

    let c = p();
    let mut changed = false;

    // Net LP & W/L over the selected range.
    let games: Vec<&LpEntry> = tab.lp_entries.iter().filter(|e| e.game_id > 0 || e.delta != 0).collect();
    let net: i32 = games.iter().map(|e| e.delta).sum();
    let wins = games.iter().filter(|e| e.win == Some(true)).count();
    let losses = games.iter().filter(|e| e.win == Some(false)).count();

    // Current rank label (prefer live ranked slot, fallback to last LP entry).
    let current_rank = tab
        .ranked
        .as_ref()
        .map(|r| if tab.lp_queue == 1 { r.flex() } else { r.solo() })
        .filter(|q| db::rank_score(&q.tier, &q.division, q.lp as i32).is_some())
        .map(|q| fmt_rank(&q.tier, &q.division, q.lp as i32))
        .or_else(|| tab.lp_entries.last().map(|e| fmt_rank(&e.tier, &e.division, e.lp)));

    egui::Frame::none()
        .fill(c.group)
        .stroke(Stroke::new(1.0_f32, c.separator))
        .rounding(Rounding::same(10.0))
        .inner_margin(Margin::symmetric(18.0, 14.0))
        .show(ui, |ui| {
            ui.set_width((width - 36.0).max(200.0));

            // Header row: net LP counter + W/L + rank on the left, queue + range toggles on the right.
            ui.horizontal(|ui| {
                let heading = match tab.lp_range {
                    0 => tr("LP today"),
                    1 => tr("LP (7d)"),
                    _ => tr("LP (30d)"),
                };
                ui.label(RichText::new(heading).size(13.0).color(c.text2));
                ui.add_space(6.0);
                let delta_col = if net > 0 {
                    c.green
                } else if net < 0 {
                    c.red
                } else {
                    c.text2
                };
                ui.label(RichText::new(fmt_delta(net)).font(details::bold(21.0)).color(delta_col));
                if wins + losses > 0 {
                    ui.add_space(8.0);
                    ui.label(RichText::new(trf("{w}W {l}L", &[("w", &wins), ("l", &losses)])).font(details::bold(12.5)).color(c.text));
                }
                if let Some(rk) = &current_rank {
                    ui.label(theme::secondary(format!("·  {rk}"), 12.5));
                }

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if theme::segmented(ui, &mut tab.lp_range, &[(0, tr("Today")), (1, tr("7d")), (2, tr("30d"))]) {
                        changed = true;
                    }
                    ui.add_space(8.0);
                    if theme::segmented(ui, &mut tab.lp_queue, &[(0, tr("Solo/Duo")), (1, tr("Flex"))]) {
                        changed = true;
                    }
                });
            });

            if changed {
                refresh(tab, true);
            }

            if tab.lp_entries.len() < 2 {
                ui.add_space(6.0);
                let hint = if tab.is_self() {
                    tr("Play a ranked game to start tracking your LP.")
                } else {
                    tr("No LP change recorded yet for this period.")
                };
                ui.label(theme::secondary(hint, 12.0));
                return;
            }

            ui.add_space(10.0);
            paint_chart(ui, &tab.lp_entries, net, tab.lp_range);
        });

    true
}

/// Draws the interactive LP evolution curve.
fn paint_chart(ui: &mut Ui, entries: &[LpEntry], net: i32, range: u8) {
    let c = p();
    let chart_h = 142.0;
    let w = ui.available_width().max(240.0);
    let (rect, resp) = ui.allocate_exact_size(vec2(w, chart_h), Sense::hover());

    // Build continuous scores; anchor relative to the first entry's tier/division base
    // so the Y-axis stays readable (e.g. actual LP numbers when within one tier).
    let scores: Vec<i32> = entries
        .iter()
        .map(|e| db::rank_score(&e.tier, &e.division, e.lp).unwrap_or(e.lp))
        .collect();
    let Some(&first_score) = scores.first() else { return };
    let base_lp = entries[0].lp;
    let vals: Vec<f32> = scores.iter().map(|&s| (base_lp + (s - first_score)) as f32).collect();

    let min_v = vals.iter().copied().fold(f32::INFINITY, f32::min) - 10.0;
    let max_v = vals.iter().copied().fold(f32::NEG_INFINITY, f32::max) + 10.0;
    let span = (max_v - min_v).max(20.0);

    let pad_l = 42.0;
    let pad_r = 14.0;
    let pad_t = 12.0;
    let pad_b = 22.0;
    let plot_w = (rect.width() - pad_l - pad_r).max(40.0);
    let plot_h = (rect.height() - pad_t - pad_b).max(40.0);
    let n = entries.len();
    let x_of = |i: usize| -> f32 {
        if n <= 1 {
            rect.left() + pad_l + plot_w * 0.5
        } else {
            rect.left() + pad_l + (i as f32 / (n - 1) as f32) * plot_w
        }
    };
    let y_of = |v: f32| -> f32 { rect.top() + pad_t + (1.0 - (v - min_v) / span) * plot_h };

    let painter = ui.painter();
    let axis_font = FontId::proportional(11.0);

    // 4 subtle horizontal gridlines + Y-axis labels.
    for step in 0..=3 {
        let v = min_v + (span * step as f32) / 3.0;
        let y = y_of(v);
        painter.hline((rect.left() + pad_l)..=(rect.right() - pad_r), y, Stroke::new(1.0_f32, c.separator.gamma_multiply(0.55)));
        painter.text(pos2(rect.left() + pad_l - 8.0, y), Align2::RIGHT_CENTER, format!("{}", v.round() as i32), axis_font.clone(), c.text3);
    }

    let pts: Vec<egui::Pos2> = vals.iter().enumerate().map(|(i, &v)| pos2(x_of(i), y_of(v))).collect();
    let bottom_y = rect.top() + pad_t + plot_h;

    // Subtle vertical gradient fill under the curve.
    let accent = if net >= 0 { c.green } else { c.red };
    let top_col = accent.gamma_multiply(0.16);
    let bot_col = Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 0);
    let mut mesh = Mesh::default();
    for seg in pts.windows(2) {
        let base = mesh.vertices.len() as u32;
        mesh.colored_vertex(seg[0], top_col);
        mesh.colored_vertex(seg[1], top_col);
        mesh.colored_vertex(pos2(seg[1].x, bottom_y), bot_col);
        mesh.colored_vertex(pos2(seg[0].x, bottom_y), bot_col);
        mesh.add_triangle(base, base + 1, base + 2);
        mesh.add_triangle(base, base + 2, base + 3);
    }
    painter.add(Shape::mesh(mesh));

    // Main polyline.
    painter.add(Shape::line(pts.clone(), Stroke::new(2.0_f32, c.text.gamma_multiply(0.9))));

    // Detect hovered point (closest within 18 px).
    let hovered_idx = resp.hover_pos().and_then(|hp| {
        pts.iter()
            .enumerate()
            .map(|(i, p)| (i, p.distance(hp)))
            .filter(|&(_, d)| d <= 20.0)
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(i, _)| i)
    });

    // X-axis labels (thin out automatically if many points).
    let label_step = ((n as f32 * 44.0) / plot_w).ceil().max(1.0) as usize;
    for (i, (e, &pt)) in entries.iter().zip(pts.iter()).enumerate() {
        let is_hov = hovered_idx == Some(i);
        let col = if e.delta > 0 {
            c.green
        } else if e.delta < 0 {
            c.red
        } else {
            c.text3
        };
        let r = if is_hov { 6.0 } else { 4.2 };
        painter.circle_filled(pt, r, col);
        painter.circle_stroke(pt, r, Stroke::new(1.8_f32, c.group));

        if i == 0 || i == n - 1 || i % label_step == 0 {
            let lbl = x_label(e, i, range);
            painter.text(pos2(pt.x, rect.bottom() - 4.0), Align2::CENTER_BOTTOM, lbl, axis_font.clone(), c.text3);
        }
    }

    // Hover tooltip on the closest point.
    if let Some(i) = hovered_idx {
        let e = &entries[i];
        egui::show_tooltip_at_pointer(ui.ctx(), ui.layer_id(), resp.id.with(("lp_tip", i)), |ui| {
            ui.horizontal(|ui| {
                let head = if !e.champion.is_empty() {
                    e.champion.clone()
                } else if e.delta == 0 {
                    tr("Start of period").to_string()
                } else {
                    tr("Ranked").to_string()
                };
                ui.label(theme::bold(head, 12.5));
                if e.delta != 0 {
                    let col = if e.delta > 0 { c.green } else { c.red };
                    ui.label(RichText::new(fmt_delta(e.delta)).font(details::bold(12.5)).color(col));
                }
            });
            let when = fmt_point_time(e.at_ms, range);
            ui.label(theme::secondary(format!("{} · {when}", fmt_rank(&e.tier, &e.division, e.lp)), 11.5));
        });
    }
}

fn x_label(e: &LpEntry, idx: usize, range: u8) -> String {
    if idx == 0 && e.delta == 0 && e.game_id == 0 {
        return tr("Start").to_string();
    }
    let dt = Local.timestamp_millis_opt(e.at_ms as i64).single();
    match (range, dt) {
        (0, Some(d)) => d.format("%H:%M").to_string(),
        (_, Some(d)) => d.format("%d/%m").to_string(),
        _ => format!("G{idx}"),
    }
}

fn fmt_point_time(at_ms: f64, range: u8) -> String {
    let Some(d) = Local.timestamp_millis_opt(at_ms as i64).single() else { return String::new() };
    if range == 0 {
        d.format("%H:%M").to_string()
    } else {
        d.format("%d/%m %H:%M").to_string()
    }
}
