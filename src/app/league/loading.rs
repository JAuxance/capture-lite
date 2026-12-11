//! Stats on the loading screen, over each of the ten champion cards the game
//! shows while it loads (five on top, five below): the rank and the tag that
//! matters most in two tabs at the top of the artwork, win rate and KDA on
//! the champion in a band above the name. All of it stays inside the rank
//! border the game draws around the card.
//!
//! It is a deferred egui viewport placed over the game window by
//! `crate::mini`, which also cuts it down to these shapes (a window region):
//! the rest of the loading screen stays visible. Everything comes from the
//! shared client state ([`ongoing::view`]).

use super::overlay::{kda_color, own_tags, rate_color, tier_color};
use crate::i18n::{tr, trf};
use crate::lcu::ongoing::{self, Load, Player, View};
use crate::theme::{self, p};
use eframe::egui::{self, pos2, vec2, Color32, FontId, Rect, Rounding, Stroke, Ui};
use std::time::Duration;

/// Width of a card the sizes below are written for; everything scales with
/// the real width (the cards follow the height of the game window).
const REF_W: f32 = 186.0;

fn viewport_id() -> egui::ViewportId {
    egui::ViewportId::from_hash_of("lookout-loading")
}

/// Keeps the window alive for this frame of the main window (to be called
/// every frame).
pub fn keep(ctx: &egui::Context) {
    let b = egui::ViewportBuilder::default()
        .with_title(crate::mini::CARDS.title)
        .with_inner_size([1280.0, 720.0])
        .with_decorations(false)
        .with_resizable(false)
        .with_always_on_top()
        .with_taskbar(false)
        // Shown by `crate::mini` only.
        .with_visible(false);
    ctx.show_viewport_deferred(viewport_id(), b, |ctx, _| window(ctx));
}

fn window(ctx: &egui::Context) {
    if ctx.input(|i| i.viewport().close_requested()) {
        ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        crate::mini::CARDS.hide();
    }
    // Ranks and stats arrive while the game loads.
    ctx.request_repaint_after(Duration::from_millis(500));
    egui::CentralPanel::default().frame(egui::Frame::none().fill(p().bg)).show(ctx, |ui| {
        let cuts = body(ui, &ongoing::view());
        // The window keeps only these shapes: in pixels, from its top left corner.
        let (k, o) = (ctx.pixels_per_point(), ui.max_rect().min);
        let px = |v: f32| (v * k).round() as i32;
        crate::mini::set_card_cuts(cuts.iter().map(|(r, radius)| [px(r.left() - o.x), px(r.top() - o.y), px(r.width()), px(r.height()), px(*radius)]).collect());
    });
}

/// The stats of the ten cards, each at its place in a window that covers the
/// game (also drawn by the snapshot scene `league-loading`). Returns the
/// shapes drawn.
pub fn body(ui: &mut Ui, v: &View) -> Vec<Cut> {
    let mut pills = Vec::new();
    let Some(rows) = v.loading_cards() else { return pills };
    let area = ui.max_rect();
    let cards = crate::mini::card_rects(area.width(), area.height());
    for (i, pl) in rows.iter().flatten().enumerate() {
        let [x, y, w, h] = cards[i];
        if let Some(pl) = pl {
            card(ui, Rect::from_min_size(area.min + vec2(x, y), vec2(w, h)), v, pl, &mut pills);
        }
    }
    pills
}

/// One piece of text of a tab.
type Part = (String, FontId, Color32);

/// A shape kept over the game: where it is and the radius of its corners.
pub type Cut = (Rect, f32);

/// Inset of everything from the card's edge: the game draws the rank border
/// (highest rank of last season) and its ornaments there.
const INSET: f32 = 10.0;
/// Top of the tabs, below the ornament at the top of the border.
const TAB_TOP: f32 = 16.0;
const TAB_H: f32 = 22.0;
/// The band of stats ends above the ornament over the champion's name.
const BAND_TOP: f32 = 198.0;
const BAND_H: f32 = 40.0;
const RADIUS: f32 = 5.0;

/// Draws a tab made of `parts` on one line, its left edge at `x` (or its
/// right edge when `from_right`), its top at `top`.
fn tab(ui: &Ui, k: f32, x: f32, from_right: bool, top: f32, parts: Vec<Part>, out: &mut Vec<Cut>) -> Rect {
    let painter = ui.painter();
    let (pad, gap, h) = (9.0 * k, 4.0 * k, TAB_H * k);
    let galleys: Vec<_> = parts.into_iter().map(|(t, f, col)| painter.layout_no_wrap(t, f, col)).collect();
    let w = pad * 2.0 + galleys.iter().map(|g| g.size().x).sum::<f32>() + gap * galleys.len().saturating_sub(1) as f32;
    let left = if from_right { x - w } else { x };
    let r = Rect::from_min_size(pos2(left, top), vec2(w, h));
    painter.rect_filled(r, Rounding::same(RADIUS * k), p().bg);
    // Bottoms aligned (close to one baseline), the tallest text centered.
    let bottom = r.center().y + galleys.iter().map(|g| g.size().y).fold(0.0, f32::max) / 2.0;
    let mut cx = r.left() + pad;
    for g in galleys {
        let size = g.size();
        painter.galley(pos2(cx, bottom - size.y), g, Color32::PLACEHOLDER);
        cx += size.x + gap;
    }
    out.push((r, RADIUS * k));
    r
}

/// One half of the band: a big value with a small label under it.
fn band_half(ui: &Ui, k: f32, r: Rect, value: String, color: Color32, label: String) {
    let painter = ui.painter();
    let v = painter.layout_no_wrap(value, FontId::new(15.0 * k, theme::bold_family()), color);
    let l = painter.layout_no_wrap(label, FontId::proportional(10.0 * k), p().text2);
    let h = v.size().y + l.size().y;
    let (x, y) = (r.left() + 10.0 * k, r.center().y - h / 2.0);
    let vh = v.size().y;
    painter.galley(pos2(x, y), v, Color32::PLACEHOLDER);
    painter.galley(pos2(x, y + vh), l, Color32::PLACEHOLDER);
}

/// What one card shows, inside the rank border the game draws: the rank in a
/// tab at the top left, the tag that matters most in a tab at the top right,
/// and a band with win rate and KDA on the champion above the name. Nothing
/// is drawn for what has not loaded: never a placeholder.
fn card(ui: &mut Ui, r: Rect, v: &View, pl: &Player, out: &mut Vec<Cut>) {
    let c = p();
    let k = r.width() / REF_W;
    let bold = |size: f32| FontId::new(size * k, theme::bold_family());
    let plain = |size: f32| FontId::proportional(size * k);
    let (left, right, top) = (r.left() + INSET * k, r.right() - INSET * k, r.top() + TAB_TOP * k);

    // Top left: tier and division in the tier's color, then the LP (your own
    // in the accent color).
    let mut rank_right = left;
    if let Load::Ready(ranked) = &pl.ranked {
        let q = if ranked.solo().is_ranked() || !ranked.flex().is_ranked() { ranked.solo() } else { ranked.flex() };
        let me = pl.puuid == v.self_puuid;
        let own = if me { c.accent } else { c.text };
        let short = q.short();
        let parts: Vec<Part> = match short.split_once(' ').filter(|_| q.is_ranked()) {
            Some((tier, lp)) => vec![(tier.to_string(), bold(12.0), tier_color(&q.tier)), (lp.to_string(), bold(12.0), own), ("LP".to_string(), plain(10.0), c.text2)],
            None => vec![(short, bold(12.0), own)],
        };
        rank_right = tab(ui, k, left, false, top, parts, out).right();
    }

    // Top right: autofilled first, then main or first time on the champion.
    let mut tags = own_tags(pl);
    if pl.assignment.as_ref().is_some_and(|a| a.autofilled) {
        tags.insert(0, (tr("Autofill").to_string(), c.yellow));
    }
    if let Some((text, color)) = tags.into_iter().next() {
        let t = tab(ui, k, right, true, top, vec![(text, bold(10.5), color)], out);
        // A narrow card: the two would touch, the tag goes.
        if t.left() < rank_right + 4.0 * k {
            out.pop();
        }
    }

    // Above the name: win rate over the games on the champion, then the KDA.
    let stats = pl.analysis.as_deref().and_then(|a| a.champions.get(&pl.champion_id)).filter(|s| s.count > 0);
    if let Some(s) = stats {
        let band = Rect::from_min_max(pos2(left, r.top() + BAND_TOP * k), pos2(right, r.top() + (BAND_TOP + BAND_H) * k));
        ui.painter().rect_filled(band, Rounding::same(RADIUS * k), c.bg);
        let (l, rt) = band.split_left_right_at_fraction(0.5);
        let rate = s.win_loss.all.win_rate;
        band_half(ui, k, l, format!("{:.0}%", rate * 100.0), rate_color(rate), trf("{n} games", &[("n", &s.count)]));
        let kda = s.summary.avg_kda;
        band_half(ui, k, rt, format!("{kda:.2}"), kda_color(kda), "KDA".into());
        ui.painter().vline(rt.left(), band.y_range().shrink(9.0 * k), Stroke::new(1.0_f32, c.separator));
        out.push((band, RADIUS * k));
    }
}

/// Backdrop of the snapshot scene: ten empty cards where the game draws its
/// own, with a stand-in rank border, so the stats can be judged in place.
pub fn demo_backdrop(ui: &mut Ui) {
    let area = ui.max_rect();
    ui.painter().rect_filled(area, Rounding::ZERO, Color32::from_rgb(9, 14, 20));
    for [x, y, w, h] in crate::mini::card_rects(area.width(), area.height()) {
        let r = Rect::from_min_size(area.min + vec2(x, y), vec2(w, h));
        let k = w / REF_W;
        let border = Color32::from_rgb(70, 90, 130);
        ui.painter().rect_filled(r, Rounding::ZERO, Color32::from_rgb(24, 30, 44));
        ui.painter().rect_stroke(r.shrink(3.5 * k), Rounding::ZERO, Stroke::new(7.0 * k, border));
        // Ornaments at the top and over the name.
        ui.painter().rect_filled(Rect::from_center_size(pos2(r.center().x, r.top() + 3.5 * k), vec2(70.0, 7.0) * k), Rounding::ZERO, border);
        for cy in [r.top(), r.top() + 251.0 * k] {
            let d = 13.0 * k;
            let pts = vec![pos2(r.center().x, cy - d), pos2(r.center().x + d, cy), pos2(r.center().x, cy + d), pos2(r.center().x - d, cy)];
            ui.painter().add(egui::Shape::convex_polygon(pts, border, Stroke::NONE));
        }
    }
}
