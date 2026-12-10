//! Stats on the loading screen: one small panel inside each of the ten
//! champion cards the game shows while it loads (five on top, five below),
//! with the player's rank, win rate, stats on the champion and tags.
//!
//! It is a deferred egui viewport placed over the game window by
//! `crate::mini`, which also cuts it down to the ten panels (a window
//! region): the rest of the loading screen stays visible. Everything comes
//! from the shared client state ([`ongoing::view`]).

use super::overlay::{division_label, kda_color, own_tags, points, rate_color, tier_badge};
use crate::i18n::{tr, trf};
use crate::lcu::ongoing::{self, Load, Player, View};
use crate::theme::{self, p};
use eframe::egui::{self, pos2, vec2, Align2, Color32, FontId, Rect, Rounding, Stroke, Ui};
use std::time::Duration;

/// Width of a panel the sizes below are written for; everything scales with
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
    egui::CentralPanel::default().frame(egui::Frame::none().fill(p().bg)).show(ctx, |ui| body(ui, &ongoing::view()));
}

/// The five cards of a team on the loading screen: by position when the
/// queue assigns different ones, in client order otherwise. A player the
/// client hides (not in the roster) leaves their card empty; `None` when
/// the cards cannot be told apart (a hidden player and no positions).
fn card_order<'a>(v: &'a View, members: &[String]) -> Option<[Option<&'a Player>; 5]> {
    const POSITIONS: [&str; 5] = ["TOP", "JUNGLE", "MIDDLE", "BOTTOM", "UTILITY"];
    let players: Vec<&Player> = members.iter().filter_map(|m| v.players.get(m)).collect();
    if players.is_empty() || players.len() > 5 {
        return None;
    }
    let ranks: Vec<Option<usize>> = players.iter().map(|pl| POSITIONS.iter().position(|x| x.eq_ignore_ascii_case(pl.position()))).collect();
    let mut out = [None; 5];
    let distinct = ranks.iter().all(Option::is_some) && (0..5).all(|r| ranks.iter().filter(|x| **x == Some(r)).count() <= 1);
    if distinct {
        for (pl, r) in players.iter().zip(&ranks) {
            out[r.expect("checked")] = Some(*pl);
        }
    } else if players.len() == 5 {
        for (slot, pl) in out.iter_mut().zip(&players) {
            *slot = Some(*pl);
        }
    } else {
        return None;
    }
    Some(out)
}

/// The two rows of cards, blue side on top like the game draws them.
/// `None` outside a two-team game of five (Arena, a custom game with
/// fewer players): the loading screen is laid out differently there.
pub fn rows(v: &View) -> Option<[[Option<&Player>; 5]; 2]> {
    let team = |key: &str| v.teams.iter().find(|t| t.0 == key).and_then(|t| card_order(v, &t.1));
    Some([team("TEAM-100")?, team("TEAM-200")?])
}

/// The ten panels, each at its place in a window that covers the game (also
/// drawn by the snapshot scene `league-loading`).
pub fn body(ui: &mut Ui, v: &View) {
    let Some(rows) = rows(v) else { return };
    let area = ui.max_rect();
    let slots = crate::mini::card_slots(area.width(), area.height());
    for (i, pl) in rows.iter().flatten().enumerate() {
        let [x, y, w, h] = slots[i];
        let r = Rect::from_min_size(area.min + vec2(x, y), vec2(w, h));
        match pl {
            Some(pl) => card(ui, r, v, pl),
            None => {
                let c = p();
                ui.painter().rect_filled(r, Rounding::ZERO, c.bg);
                ui.painter().rect_stroke(r.shrink(0.5), Rounding::ZERO, Stroke::new(1.0_f32, c.separator));
                ui.painter().text(r.center(), Align2::CENTER_CENTER, tr("Hidden player"), FontId::proportional(12.0 * w / REF_W), c.text2);
            }
        }
    }
}

/// One panel: ranked season, then the champion played, then tags.
fn card(ui: &mut Ui, r: Rect, v: &View, pl: &Player) {
    let c = p();
    let k = r.width() / REF_W;
    let painter = ui.painter().clone();
    let me = pl.puuid == v.self_puuid;
    painter.rect_filled(r, Rounding::ZERO, c.bg);
    painter.rect_stroke(r.shrink(0.5), Rounding::ZERO, Stroke::new(1.0_f32, if me { c.accent } else { c.separator }));
    let bold = |size: f32| FontId::new(size * k, theme::bold_family());
    let plain = |size: f32| FontId::proportional(size * k);
    let (left, right) = (r.left() + 10.0 * k, r.right() - 10.0 * k);

    // Ranked season: badge, division and LP; win rate and games on the right.
    let y1 = r.top() + 24.0 * k;
    match &pl.ranked {
        Load::Ready(ranked) => {
            let q = if ranked.solo().is_ranked() || !ranked.flex().is_ranked() { ranked.solo() } else { ranked.flex() };
            let badge = Rect::from_center_size(pos2(left + 14.0 * k, y1), vec2(28.0, 28.0) * k);
            tier_badge(ui, badge, &q.tier);
            let x = badge.right() + 7.0 * k;
            if q.is_ranked() {
                painter.text(pos2(x, y1 - 7.0 * k), Align2::LEFT_CENTER, division_label(&q), bold(12.5), c.text);
                painter.text(pos2(x, y1 + 8.0 * k), Align2::LEFT_CENTER, format!("{} LP", q.lp), plain(10.5), c.text2);
            } else {
                painter.text(pos2(x, y1), Align2::LEFT_CENTER, tr("Unranked"), bold(12.5), c.text2);
            }
            let games = q.wins + q.losses;
            if games > 0 {
                let rate = q.win_rate();
                painter.text(pos2(right, y1 - 7.0 * k), Align2::RIGHT_CENTER, format!("{:.0}%", rate * 100.0), bold(13.0), rate_color(rate));
                painter.text(pos2(right, y1 + 8.0 * k), Align2::RIGHT_CENTER, trf("{n} games", &[("n", &games)]), plain(10.5), c.text2);
            }
        }
        Load::Failed(_) => {
            painter.text(pos2(left, y1), Align2::LEFT_CENTER, "–", plain(13.0), c.text2);
        }
        _ => {
            painter.text(pos2(left, y1), Align2::LEFT_CENTER, "…", plain(13.0), c.text3);
        }
    }
    let sep = r.top() + 46.0 * k;
    painter.line_segment([pos2(left, sep), pos2(right, sep)], Stroke::new(1.0_f32, c.separator));

    // The champion played: win rate and games, KDA on the right, mastery under.
    let y2 = r.top() + 62.0 * k;
    let stats = pl.analysis.as_deref().map(|a| a.champions.get(&pl.champion_id).filter(|s| s.count > 0));
    match stats {
        Some(Some(s)) => {
            let rate = s.win_loss.all.win_rate;
            let g = painter.layout_no_wrap(format!("{:.0}%", rate * 100.0), bold(15.0), rate_color(rate));
            let w = g.size().x;
            painter.galley(pos2(left, y2 - g.size().y / 2.0), g, Color32::PLACEHOLDER);
            painter.text(pos2(left + w + 5.0 * k, y2 + k), Align2::LEFT_CENTER, trf("{n} games", &[("n", &s.count)]), plain(10.5), c.text2);
            let kda = s.summary.avg_kda;
            let g = painter.layout_no_wrap("KDA".into(), plain(10.5), c.text2);
            let w = g.size().x;
            painter.galley(pos2(right - w, y2 + k - g.size().y / 2.0), g, Color32::PLACEHOLDER);
            painter.text(pos2(right - w - 4.0 * k, y2), Align2::RIGHT_CENTER, format!("{kda:.2}"), bold(13.0), kda_color(kda));
        }
        Some(None) => {
            painter.text(pos2(left, y2), Align2::LEFT_CENTER, tr("No recent game"), plain(11.0), c.text2);
        }
        None => {
            let text = if matches!(pl.history, Load::Failed(_)) { "–" } else { "…" };
            painter.text(pos2(left, y2), Align2::LEFT_CENTER, text, plain(13.0), c.text3);
        }
    }
    let y3 = r.top() + 84.0 * k;
    if let Some(m) = pl.mastery.get().and_then(|l| l.iter().find(|m| m.champion_id == pl.champion_id)) {
        let text = trf("Mastery {level}  ·  {points}", &[("level", &m.level), ("points", &points(m.points))]);
        painter.text(pos2(left, y3), Align2::LEFT_CENTER, text, plain(10.5), c.text3);
    }

    // Tags: autofilled first (the one that matters most before a game), then
    // main or first time on the champion.
    let y4 = r.top() + 108.0 * k;
    let mut x = left;
    let mut tags = own_tags(pl);
    if pl.assignment.as_ref().is_some_and(|a| a.autofilled) {
        tags.insert(0, (tr("Autofill").to_string(), c.yellow));
    }
    for (text, color) in tags {
        let g = painter.layout_no_wrap(text, bold(10.5), color);
        let chip = Rect::from_min_size(pos2(x, y4 - 9.0 * k), vec2(g.size().x + 14.0 * k, 18.0 * k));
        if chip.right() > right {
            break;
        }
        painter.rect_filled(chip, Rounding::same(9.0 * k), color.gamma_multiply(0.18));
        painter.galley(pos2(chip.left() + 7.0 * k, chip.center().y - g.size().y / 2.0), g, Color32::PLACEHOLDER);
        x = chip.right() + 5.0 * k;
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
