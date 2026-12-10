//! Stats on the loading screen: a few pills over each of the ten champion
//! cards the game shows while it loads (five on top, five below). Rank and
//! the main tag at the top of the artwork, win rate and KDA on the champion
//! at its bottom: the artwork stays visible.
//!
//! It is a deferred egui viewport placed over the game window by
//! `crate::mini`, which also cuts it down to the pills (a window region):
//! the rest of the loading screen stays visible. Everything comes from the
//! shared client state ([`ongoing::view`]).

use super::overlay::{kda_color, own_tags, rate_color, tier_badge};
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
        let pills = body(ui, &ongoing::view());
        // The window keeps only the pills: in pixels, from its top left corner.
        let (k, o) = (ctx.pixels_per_point(), ui.max_rect().min);
        let px = |v: f32| (v * k).round() as i32;
        crate::mini::set_card_cuts(pills.iter().map(|r| [px(r.left() - o.x), px(r.top() - o.y), px(r.width()), px(r.height())]).collect());
    });
}

/// The pills of the ten cards, each at its place in a window that covers the
/// game (also drawn by the snapshot scene `league-loading`). Returns where
/// they are.
pub fn body(ui: &mut Ui, v: &View) -> Vec<Rect> {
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

/// One piece of text of a pill.
type Part = (String, FontId, Color32);

/// Draws a pill made of `parts`, its left edge at `x` (or its right edge when
/// `from_right`), centered on `cy`. `icon` reserves a square on the left,
/// returned after the pill's rectangle. `tint` colors the background.
fn pill(ui: &Ui, k: f32, x: f32, from_right: bool, cy: f32, parts: Vec<Part>, tint: Option<Color32>, icon: bool, out: &mut Vec<Rect>) -> (Rect, Rect) {
    let c = p();
    let painter = ui.painter();
    let (pad, gap, h) = (8.0 * k, 4.0 * k, 20.0 * k);
    let galleys: Vec<_> = parts.into_iter().map(|(t, f, col)| painter.layout_no_wrap(t, f, col)).collect();
    let icon_w = if icon { 14.0 * k + gap } else { 0.0 };
    let w = pad * 2.0 + icon_w + galleys.iter().map(|g| g.size().x).sum::<f32>() + gap * galleys.len().saturating_sub(1) as f32;
    let left = if from_right { x - w } else { x };
    let r = Rect::from_min_size(pos2(left, cy - h / 2.0), vec2(w, h));
    painter.rect_filled(r, Rounding::same(h / 2.0), c.bg);
    if let Some(t) = tint {
        painter.rect_filled(r, Rounding::same(h / 2.0), t.gamma_multiply(0.22));
    }
    let mut cx = r.left() + pad;
    let icon_at = Rect::from_center_size(pos2(cx + 7.0 * k, cy), vec2(14.0, 14.0) * k);
    cx += icon_w;
    for g in galleys {
        let gw = g.size().x;
        painter.galley(pos2(cx, cy - g.size().y / 2.0), g, Color32::PLACEHOLDER);
        cx += gw + gap;
    }
    out.push(r);
    (r, icon_at)
}

/// The pills of one card: rank and main tag over the top of the artwork, win
/// rate and KDA on the champion over its bottom. Nothing is drawn for what
/// has not loaded: a pill never shows a placeholder.
fn card(ui: &mut Ui, r: Rect, v: &View, pl: &Player, out: &mut Vec<Rect>) {
    let c = p();
    let k = r.width() / REF_W;
    let bold = |size: f32| FontId::new(size * k, theme::bold_family());
    let plain = |size: f32| FontId::proportional(size * k);
    let (left, right) = (r.left() + 11.0 * k, r.right() - 11.0 * k);
    let (top, bottom) = (r.top() + 24.0 * k, r.top() + 227.0 * k);

    // Top left: tier badge, short rank and LP (your own in the accent color).
    if let Load::Ready(ranked) = &pl.ranked {
        let q = if ranked.solo().is_ranked() || !ranked.flex().is_ranked() { ranked.solo() } else { ranked.flex() };
        let me = pl.puuid == v.self_puuid;
        let mut parts: Vec<Part> = vec![(q.short(), bold(11.5), if me { c.accent } else { c.text })];
        if q.is_ranked() {
            // `short` already ends with the league points.
            parts.push(("LP".to_string(), plain(10.5), c.text2));
        }
        let (_, at) = pill(ui, k, left, false, top, parts, None, q.is_ranked(), out);
        if q.is_ranked() {
            tier_badge(ui, at, &q.tier);
        }
    }

    // Top right: the tag that matters most (autofilled first, then main or
    // first time on the champion).
    let mut tags = own_tags(pl);
    if pl.assignment.as_ref().is_some_and(|a| a.autofilled) {
        tags.insert(0, (tr("Autofill").to_string(), c.yellow));
    }
    if let Some((text, color)) = tags.into_iter().next() {
        pill(ui, k, right, true, top, vec![(text, bold(10.5), color)], Some(color), false, out);
    }

    // Bottom: win rate and games on the champion, KDA on the right.
    let stats = pl.analysis.as_deref().and_then(|a| a.champions.get(&pl.champion_id)).filter(|s| s.count > 0);
    if let Some(s) = stats {
        let rate = s.win_loss.all.win_rate;
        let games = trf("{n} games", &[("n", &s.count)]);
        let (l, _) = pill(ui, k, left, false, bottom, vec![(format!("{:.0}%", rate * 100.0), bold(12.5), rate_color(rate)), (games, plain(10.5), c.text2)], None, false, out);
        let kda = s.summary.avg_kda;
        let (kr, _) = pill(ui, k, right, true, bottom, vec![(format!("{kda:.2}"), bold(12.5), kda_color(kda)), ("KDA".into(), plain(10.5), c.text2)], None, false, out);
        // A narrow card: the two would touch, the KDA goes.
        if kr.left() < l.right() + 2.0 * k {
            out.pop();
        }
    }
}

/// Backdrop of the snapshot scene: ten empty cards where the game draws its
/// own, so the panels can be judged in place.
pub fn demo_backdrop(ui: &mut Ui) {
    let area = ui.max_rect();
    ui.painter().rect_filled(area, Rounding::ZERO, Color32::from_rgb(9, 14, 20));
    for [x, y, w, h] in crate::mini::card_rects(area.width(), area.height()) {
        let r = Rect::from_min_size(area.min + vec2(x, y), vec2(w, h));
        ui.painter().rect_filled(r, Rounding::same(6.0), Color32::from_rgb(24, 30, 44));
        ui.painter().rect_stroke(r, Rounding::same(6.0), Stroke::new(1.5_f32, Color32::from_rgb(70, 90, 130)));
    }
}
