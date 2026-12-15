//! Players overlay of the game (the Mini Lookout shortcut during a game),
//! laid out like the live game pages of stats sites: both teams side by
//! side, one line per player with champion, spells and runes, the player,
//! the ranked season, the stats on the champion played and the recent form.
//!
//! It is a deferred egui viewport shown and hidden by `crate::mini` (the
//! main window is hidden and does not paint during a game). Everything comes
//! from the shared client state ([`ongoing::view`]) and the live game API
//! ([`crate::lol::live`]), never from the app.

use super::history::{outcome_color, position_name};
use super::ongoing::{premade_color, tone_color};
use crate::i18n::{tr, trf};
use crate::lcu::analysis::ChampionStats;
use crate::lcu::history::{RankedQueue, Ranked};
use crate::lcu::ongoing::insight::{self, TagKind};
use crate::lcu::ongoing::{self, Load, Player, TagToggles, View};
use crate::lcu::{self, assets};
use crate::lol::{LivePlayer, LiveSnapshot};
use crate::theme::{self, p};
use eframe::egui::{self, pos2, vec2, Align, Color32, FontId, Layout, Margin, Rect, Rounding, Sense, Stroke, Ui};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

/// Decodes and caches an embedded PNG icon as an egui texture (loaded once per session).
fn embedded_icon(ctx: &egui::Context, key: &'static str, bytes: &'static [u8]) -> Option<egui::TextureHandle> {
    static CACHE: OnceLock<Mutex<HashMap<&'static str, egui::TextureHandle>>> = OnceLock::new();
    let mut map = CACHE.get_or_init(Default::default).lock().unwrap();
    if let Some(t) = map.get(key) {
        return Some(t.clone());
    }
    let img = image::load_from_memory(bytes).ok()?.to_rgba8();
    let ci = egui::ColorImage::from_rgba_unmultiplied([img.width() as usize, img.height() as usize], img.as_raw());
    let tex = ctx.load_texture(key, ci, egui::TextureOptions::LINEAR);
    map.insert(key, tex.clone());
    Some(tex)
}

fn lookout_icon(ctx: &egui::Context) -> Option<egui::TextureHandle> {
    embedded_icon(ctx, "brand-lookout", include_bytes!("../../../assets/icons/lookout.png"))
}

fn rank_icon(ctx: &egui::Context, tier: &str) -> Option<egui::TextureHandle> {
    let (key, bytes): (&'static str, &'static [u8]) = match tier {
        "IRON" => ("rank-iron", include_bytes!("../../../assets/icons/rank-iron.png")),
        "BRONZE" => ("rank-bronze", include_bytes!("../../../assets/icons/rank-bronze.png")),
        "SILVER" => ("rank-silver", include_bytes!("../../../assets/icons/rank-silver.png")),
        "GOLD" => ("rank-gold", include_bytes!("../../../assets/icons/rank-gold.png")),
        "PLATINUM" => ("rank-platinum", include_bytes!("../../../assets/icons/rank-platinum.png")),
        "EMERALD" => ("rank-emerald", include_bytes!("../../../assets/icons/rank-emerald.png")),
        "DIAMOND" => ("rank-diamond", include_bytes!("../../../assets/icons/rank-diamond.png")),
        "MASTER" => ("rank-master", include_bytes!("../../../assets/icons/rank-master.png")),
        "GRANDMASTER" => ("rank-grandmaster", include_bytes!("../../../assets/icons/rank-grandmaster.png")),
        "CHALLENGER" => ("rank-challenger", include_bytes!("../../../assets/icons/rank-challenger.png")),
        _ => return None,
    };
    embedded_icon(ctx, key, bytes)
}

fn role_icon(ctx: &egui::Context, pos: &str) -> Option<egui::TextureHandle> {
    let (key, bytes): (&'static str, &'static [u8]) = match pos.to_ascii_uppercase().as_str() {
        "TOP" => ("role-top", include_bytes!("../../../assets/icons/role-top.png")),
        "JUNGLE" => ("role-jungle", include_bytes!("../../../assets/icons/role-jungle.png")),
        "MIDDLE" | "MID" => ("role-middle", include_bytes!("../../../assets/icons/role-middle.png")),
        "BOTTOM" | "ADC" => ("role-bottom", include_bytes!("../../../assets/icons/role-bottom.png")),
        "UTILITY" | "SUPPORT" => ("role-utility", include_bytes!("../../../assets/icons/role-utility.png")),
        _ => return None,
    };
    embedded_icon(ctx, key, bytes)
}

/// Height of a player line.
const ROW_H: f32 = 86.0;
/// Space between the two teams.
const TEAM_GAP: f32 = 28.0;
/// Space between two player lines.
const ROW_GAP: f32 = 6.0;
/// Horizontal padding inside a line, and space between its columns.
const PAD: f32 = 12.0;
/// Column widths (the player column takes what is left).
const W_CHAMP: f32 = 54.0;
const W_RANK: f32 = 128.0;
const W_STATS: f32 = 140.0;
const W_FORM: f32 = 112.0;
/// Under this team width the form column is left out.
const MIN_WITH_FORM: f32 = 660.0;

fn viewport_id() -> egui::ViewportId {
    egui::ViewportId::from_hash_of("lookout-players")
}

/// Keeps the overlay alive for this frame of the main window (to be called
/// every frame).
pub fn keep(ctx: &egui::Context) {
    let b = egui::ViewportBuilder::default()
        .with_title(crate::mini::PLAYERS.title)
        .with_inner_size(crate::mini::PLAYERS_SIZE)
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
        crate::mini::PLAYERS.hide();
    }
    // The game clock ticks every second.
    ctx.request_repaint_after(Duration::from_millis(500));
    let c = p();
    let frame = egui::Frame::none().fill(c.bg).stroke(Stroke::new(1.0_f32, c.separator)).inner_margin(Margin::same(18.0));
    egui::CentralPanel::default().frame(frame).show(ctx, |ui| {
        let v = ongoing::view();
        let live = crate::lol::live();
        body(ui, &v, live.as_ref(), &crate::mini::hotkey());
    });
}

/// The whole overlay (also drawn by the snapshot scene `league-overlay`).
pub fn body(ui: &mut Ui, v: &View, live: Option<&LiveSnapshot>, hotkey: &str) {
    header(ui, v, live, hotkey);
    ui.add_space(14.0);
    let teams = teams(v, live);
    if teams.is_empty() {
        ui.add_space(20.0);
        ui.vertical_centered(|ui| ui.label(theme::secondary(tr("The teams appear when the game has loaded."), 13.0)));
        return;
    }
    let tags = lcu::config::get().ongoing.tags;
    // Two columns with a clear gap between the teams.
    let n = teams.len().clamp(1, 2) as f32;
    let width = (ui.available_width() - TEAM_GAP * (n - 1.0)) / n;
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = TEAM_GAP;
        for t in &teams {
            ui.allocate_ui_with_layout(vec2(width, ui.available_height()), Layout::top_down(Align::Min), |ui| {
                ui.set_width(width);
                team(ui, v, t, &tags);
            });
        }
    });
}

// ---------------------------------------------------------------- Header

fn header(ui: &mut Ui, v: &View, _live: Option<&LiveSnapshot>, hotkey: &str) {
    let c = p();
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        if let Some(tex) = lookout_icon(ui.ctx()) {
            let (ir, _) = ui.allocate_exact_size(vec2(22.0, 22.0), Sense::hover());
            egui::Image::new(&tex).rounding(Rounding::same(5.0)).paint_at(ui, ir);
        }
        ui.label(theme::bold("Lookout", 17.0).color(c.accent));
        if v.stage.queue_id > 0 {
            ui.label(theme::secondary(assets::queue(v.stage.queue_id), 13.5));
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if !hotkey.is_empty() {
                ui.label(theme::secondary(trf("{key} to hide", &[("key", &hotkey)]), 12.5));
            }
        });
    });
}

// ---------------------------------------------------------------- Teams

/// A player line: a known player, or one whose Riot ID is hidden (only the
/// live game API knows their champion).
enum Line<'a> {
    Known { pl: &'a Player, position: String },
    Hidden { champion_id: i64, position: String },
}

impl Line<'_> {
    fn position(&self) -> &str {
        match self {
            Line::Known { position, .. } | Line::Hidden { position, .. } => position.as_str(),
        }
    }
}

/// Role order for face-to-face alignment: Top, Jungle, Mid, Bot, Support.
fn role_index(pos: &str) -> Option<usize> {
    match pos.to_ascii_uppercase().as_str() {
        "TOP" => Some(0),
        "JUNGLE" => Some(1),
        "MIDDLE" | "MID" => Some(2),
        "BOTTOM" | "ADC" => Some(3),
        "UTILITY" | "SUPPORT" => Some(4),
        _ => None,
    }
}

/// A team to draw.
struct Team<'a> {
    key: String,
    title: &'static str,
    color: Color32,
    lines: Vec<Line<'a>>,
}

/// Side of the live game API for a team key.
fn live_side(key: &str) -> &'static str {
    match key {
        "TEAM-100" => "ORDER",
        "TEAM-200" => "CHAOS",
        _ => "",
    }
}

/// Champion id of a live game player (the API gives the champion alias).
fn champion_of(lp: &LivePlayer) -> i64 {
    let d = assets::data();
    d.champions.iter().find(|(_, e)| !lp.champ_id.is_empty() && e.extra.eq_ignore_ascii_case(&lp.champ_id)).map(|(id, _)| *id).unwrap_or(0)
}

/// Live game entry of a player: same Riot ID, otherwise same champion on the
/// same side.
fn live_of<'a>(pl: &Player, side: &str, live: Option<&'a LiveSnapshot>) -> Option<&'a LivePlayer> {
    let live = live?;
    let id = pl.riot_id().unwrap_or_default();
    live.players
        .iter()
        .find(|lp| !id.is_empty() && lp.riot_id.eq_ignore_ascii_case(&id))
        .or_else(|| live.players.iter().find(|lp| (side.is_empty() || lp.team == side) && pl.champion_id > 0 && champion_of(lp) == pl.champion_id))
}

/// Teams in display order (the user's first), with hidden players added
/// from the live game API. An Arena lobby is split in two columns.
fn teams<'a>(v: &'a View, live: Option<&'a LiveSnapshot>) -> Vec<Team<'a>> {
    let c = p();
    let mut out: Vec<Team<'a>> = Vec::new();
    for (key, members) in &v.teams {
        let side = live_side(key);
        let mut lines: Vec<Line<'a>> = Vec::new();
        let mut matched: Vec<&LivePlayer> = Vec::new();
        for puuid in members {
            let Some(pl) = v.players.get(puuid) else { continue };
            let lp = live_of(pl, side, live);
            matched.extend(lp);
            let pos = if !pl.position().is_empty() {
                pl.position().to_string()
            } else {
                lp.map(|l| l.position.to_ascii_uppercase()).unwrap_or_default()
            };
            lines.push(Line::Known { pl, position: pos });
        }
        if let Some(l) = live.filter(|_| !side.is_empty()) {
            for lp in l.players.iter().filter(|lp| lp.team == side && !matched.iter().any(|m| std::ptr::eq(*m, *lp))) {
                lines.push(Line::Hidden { champion_id: champion_of(lp), position: lp.position.to_ascii_uppercase() });
            }
        }
        if lines.is_empty() {
            continue;
        }
        // Align both teams face-to-face by role (Top, Jungle, Mid, Bot, Support).
        lines.sort_by_key(|l| role_index(l.position()).unwrap_or(5));
        let mine = members.iter().any(|m| *m == v.self_puuid);
        out.push(Team { key: key.clone(), title: super::ongoing::team_name(key), color: c.text, lines });
        if mine {
            let t = out.last_mut().expect("just pushed");
            t.title = tr("Your team");
            t.color = c.accent;
        }
    }
    // Two teams: the user's on the left, the other one is the enemy.
    if out.len() == 2 {
        if out[1].color == c.accent {
            out.swap(0, 1);
        }
        if out[0].color == c.accent {
            out[1].title = tr("Enemy team");
            out[1].color = c.red;
        }
    }
    // Arena (one big team): two columns.
    if out.len() == 1 && out[0].lines.len() > 5 {
        let mut t = out.pop().expect("one team");
        let right = t.lines.split_off(t.lines.len().div_ceil(2));
        out.push(Team { key: t.key.clone(), title: t.title, color: t.color, lines: t.lines });
        out.push(Team { key: t.key, title: "", color: t.color, lines: right });
    }
    out
}

/// Column layout of a team, from its width.
struct Cols {
    player: f32,
    form: bool,
}

impl Cols {
    fn of(width: f32) -> Cols {
        let form = width >= MIN_WITH_FORM;
        let fixed = W_CHAMP + W_RANK + W_STATS + if form { W_FORM + PAD } else { 0.0 } + PAD * 5.0;
        Cols { player: (width - fixed).max(90.0), form }
    }
}

fn team(ui: &mut Ui, v: &View, t: &Team, tags: &TagToggles) {
    let c = p();
    let cols = Cols::of(ui.available_width());
    // Title and team averages.
    ui.horizontal(|ui| {
        ui.set_min_height(24.0);
        ui.label(theme::bold(t.title, 15.0).color(t.color));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            if t.title.is_empty() {
                return;
            }
            if let Some(s) = v.team_stats.get(&t.key).filter(|s| s.games > 0) {
                ui.label(egui::RichText::new(format!("{:.0}%", s.avg_win_rate * 100.0)).size(12.5).color(rate_color(s.avg_win_rate)));
                ui.label(theme::secondary(tr("Recent form"), 12.5));
                ui.label(theme::secondary("·", 12.5));
            }
            let ranks: Vec<&Ranked> = t.lines.iter().filter_map(|l| if let Line::Known { pl, .. } = l { pl.ranked.get() } else { None }).collect();
            if let Some((tier, div)) = average_rank(&ranks) {
                let q = RankedQueue { tier: tier.to_string(), division: div.to_string(), ..Default::default() };
                ui.label(theme::bold(division_label(&q), 12.5).color(tier_color(tier)));
                if let Some(tex) = rank_icon(ui.ctx(), tier) {
                    let (ir, _) = ui.allocate_exact_size(vec2(17.0, 17.0), Sense::hover());
                    egui::Image::new(&tex).paint_at(ui, ir);
                }
                ui.label(theme::secondary(tr("Average rank"), 12.5));
            }
        });
    });
    ui.add_space(2.0);
    // Column titles.
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 16.0), Sense::hover());
    let mut x = r.left() + PAD + 3.0;
    let mut title = |text: &str, w: f32| {
        ui.painter().text(pos2(x, r.center().y), egui::Align2::LEFT_CENTER, text, FontId::proportional(11.0), c.text3);
        x += w + PAD;
    };
    title(tr("Champion"), W_CHAMP);
    title(tr("Player & pool"), cols.player);
    title(tr("Ranked"), W_RANK);
    title(tr("This champion"), W_STATS);
    if cols.form {
        title(tr("Form"), W_FORM);
    }
    ui.add_space(2.0);
    for l in &t.lines {
        line(ui, v, l, &cols, tags);
        ui.add_space(ROW_GAP);
    }
}

// ---------------------------------------------------------------- Player line

fn line(ui: &mut Ui, v: &View, l: &Line, cols: &Cols, tags: &TagToggles) {
    let c = p();
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), ROW_H), Sense::hover());
    let pl = match l {
        Line::Known { pl, .. } => Some(*pl),
        Line::Hidden { .. } => None,
    };
    let is_self = pl.is_some_and(|pl| pl.puuid == v.self_puuid);
    // A table, not a stack of cards: rows are told apart by a rule; only
    // the player's own row carries a tint.
    if is_self {
        ui.painter().rect_filled(rect, Rounding::same(4.0), c.accent.gamma_multiply(0.10));
    }
    ui.painter().hline(rect.x_range(), rect.bottom() + ROW_GAP / 2.0, Stroke::new(1.0_f32, c.separator));
    // Premade group: a colored bar on the left.
    if let Some(i) = pl.and_then(|pl| v.premade_of(&pl.puuid)) {
        let bar = Rect::from_min_size(rect.left_top() + vec2(0.0, 10.0), vec2(3.0, rect.height() - 20.0));
        ui.painter().rect_filled(bar, Rounding::same(1.5), premade_color(i));
    }
    let mut x = rect.left() + PAD + 3.0;
    let mut cell = |w: f32| {
        let r = Rect::from_min_size(pos2(x, rect.top()), vec2(w, rect.height()));
        x += w + PAD;
        r
    };
    let (champ, player, rank, stats) = (cell(W_CHAMP), cell(cols.player), cell(W_RANK), cell(W_STATS));
    let form = cols.form.then(|| cell(W_FORM));
    match l {
        Line::Known { pl, position, .. } => {
            champion_cell(ui, champ, pl.champion_id);
            player_cell(ui, player, v, pl, position, tags);
            ranked_cell(ui, rank, pl);
            stats_cell(ui, stats, pl, position);
            if let Some(r) = form {
                form_cell(ui, r, v, pl);
            }
        }
        Line::Hidden { champion_id, position, .. } => {
            champion_cell(ui, champ, *champion_id);
            in_cell(ui, player, |ui| {
                ui.label(theme::bold(tr("Hidden player"), 14.0).color(c.text2));
                let mut sub = vec![position_name(position).to_string()];
                if *champion_id > 0 {
                    sub.insert(0, assets::champion(*champion_id));
                }
                ui.label(theme::secondary(sub.into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join("  ·  "), 11.5));
            });
            for r in [Some(rank), Some(stats), form].into_iter().flatten() {
                in_cell(ui, r, |ui| {
                    ui.label(theme::secondary("–", 13.0));
                });
            }
        }
    }
}

/// Runs `add` in a top-down Ui filling the cell, centered vertically on
/// three text lines.
fn in_cell(ui: &mut Ui, r: Rect, add: impl FnOnce(&mut Ui)) -> egui::Response {
    let inner = Rect::from_min_max(pos2(r.left(), r.top() + 9.0), pos2(r.right(), r.bottom() - 6.0));
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(inner).layout(Layout::top_down(Align::Min)));
    child.set_clip_rect(r.intersect(ui.clip_rect()));
    child.spacing_mut().item_spacing = vec2(4.0, 2.0);
    // Compact row height: the app's default 30 px interact height bloated
    // every `ui.horizontal` line and pushed the bottom row out of the cell.
    child.spacing_mut().interact_size.y = 18.0;
    add(&mut child);
    ui.interact(r, child.id().with("cell"), Sense::hover())
}

/// Champion portrait only (account-focused overlay, no in-game spells or runes).
fn champion_cell(ui: &mut Ui, r: Rect, champion_id: i64) {
    let y = r.center().y;
    let icon = Rect::from_min_size(pos2(r.left(), y - 24.0), vec2(48.0, 48.0));
    paint_asset(ui, icon, &if champion_id > 0 { assets::champion_icon(champion_id) } else { String::new() }, 9.0);
}

/// Paints a client image in `r`, or a dim square while it loads.
fn paint_asset(ui: &mut Ui, r: Rect, path: &str, rounding: f32) {
    match (!path.is_empty()).then(|| assets::texture(ui.ctx(), path)).flatten() {
        Some(t) => {
            egui::Image::new(&t).rounding(rounding).paint_at(ui, r);
        }
        None => {
            ui.painter().rect_filled(r, rounding, p().control);
        }
    }
}

/// Name and tag, premade badge, position, level, top-3 champion pool and tags.
fn player_cell(ui: &mut Ui, r: Rect, v: &View, pl: &Player, pos: &str, tags: &TagToggles) {
    let c = p();
    let premade = v.premade_of(&pl.puuid).map(|i| (premade_color(i), v.premades.get(i).map_or(2, Vec::len)));
    in_cell(ui, r, |ui| {
        // Name#tag (tag dimmed) + DUO / TRIO badge when in a premade.
        let (name, tag) = match pl.summoner.get() {
            Some(s) if !s.game_name.is_empty() => (s.game_name.clone(), s.tag_line.clone()),
            _ => (tr("Hidden player").to_string(), String::new()),
        };
        let color = premade.map(|(col, _)| col).unwrap_or(c.text);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 5.0;
            let mut job = egui::text::LayoutJob::default();
            job.append(&name, 0.0, egui::TextFormat { font_id: FontId::new(13.5, theme::bold_family()), color, ..Default::default() });
            if !tag.is_empty() {
                job.append(&format!("#{tag}"), 0.0, egui::TextFormat { font_id: FontId::proportional(11.5), color: c.text3, ..Default::default() });
            }
            let badge_w = if premade.is_some() { 38.0 } else { 0.0 };
            let name_w = (ui.available_width() - badge_w).max(40.0);
            ui.allocate_ui_with_layout(vec2(name_w, 18.0), Layout::left_to_right(Align::Center), |ui| {
                ui.add(egui::Label::new(job).truncate());
            });
            if let Some((col, size)) = premade {
                let label = match size {
                    2 => "DUO",
                    3 => "TRIO",
                    4 => "4x",
                    _ => "5x",
                };
                let g = ui.painter().layout_no_wrap(label.into(), FontId::new(9.5, theme::bold_family()), col);
                let (br, _) = ui.allocate_exact_size(g.size() + vec2(8.0, 3.0), Sense::hover());
                ui.painter().rect_filled(br, Rounding::same(3.0), col.gamma_multiply(0.18));
                ui.painter().galley(br.min + vec2(4.0, 1.5), g, Color32::PLACEHOLDER);
            }
        });
        // Position (with official role icon), autofill, level, you.
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            if let Some(tex) = role_icon(ui.ctx(), pos) {
                let (ir, _) = ui.allocate_exact_size(vec2(13.0, 13.0), Sense::hover());
                egui::Image::new(&tex).tint(c.text2).paint_at(ui, ir);
                ui.add_space(4.0);
            }
            let mut first = true;
            let mut part = |ui: &mut Ui, text: String, color: Color32| {
                if text.is_empty() {
                    return;
                }
                if !first {
                    ui.label(egui::RichText::new("  ·  ").size(11.0).color(c.text3));
                }
                first = false;
                ui.label(egui::RichText::new(text).size(11.0).color(color));
            };
            part(ui, position_name(pos).to_string(), c.text2);
            if pl.assignment.as_ref().is_some_and(|a| a.autofilled) {
                part(ui, tr("Autofill").to_string(), c.yellow);
            }
            if let Some(s) = pl.summoner.get().filter(|s| s.level > 0) {
                part(ui, trf("Level {n}", &[("n", &s.level)]), c.text2);
            }
            if pl.puuid == v.self_puuid {
                part(ui, tr("You").to_string(), c.accent);
            }
        });
        ui.add_space(3.0);
        // Bottom row: top-3 recent champion pool icons + key tags.
        let mut top3: Vec<&ChampionStats> = pl
            .analysis
            .as_deref()
            .map(|a| a.champions.values().filter(|s| s.count > 0).collect())
            .unwrap_or_default();
        top3.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.champion_id.cmp(&b.champion_id)));
        top3.truncate(3);

        let mut list: Vec<(String, Color32, Vec<String>)> = own_tags(pl).into_iter().map(|(t, col)| (t, col, Vec::new())).collect();
        for t in insight::player_tags(v, pl, tags) {
            if matches!(t.kind, TagKind::SelfTag | TagKind::Premade) {
                continue;
            }
            list.push((t.label, tone_color(t.tone), t.hint));
        }
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            for cs in &top3 {
                let (ir, resp) = ui.allocate_exact_size(vec2(20.0, 20.0), Sense::hover());
                paint_asset(ui, ir, &assets::champion_icon(cs.champion_id), 4.0);
                // Small game count in the bottom-right corner of the icon.
                let g = ui.painter().layout_no_wrap(cs.count.to_string(), FontId::new(8.5, theme::bold_family()), c.text2);
                let pill = Rect::from_min_size(pos2(ir.right() - g.size().x - 2.0, ir.bottom() - g.size().y), g.size() + vec2(3.0, 1.0));
                ui.painter().rect_filled(pill, Rounding::same(2.0), c.bg.gamma_multiply(0.88));
                ui.painter().galley(pill.min + vec2(1.5, 0.5), g, Color32::PLACEHOLDER);
                resp.on_hover_ui(|ui| {
                    let wr = cs.win_loss.all.win_rate * 100.0;
                    ui.label(theme::bold(assets::champion(cs.champion_id), 12.5));
                    ui.label(theme::secondary(format!("{}  ·  {:.0}%", trf("{n} games", &[("n", &cs.count)]), wr), 11.5));
                });
            }
            if !top3.is_empty() && !list.is_empty() {
                ui.add_space(2.0);
            }
            let room = ui.available_width();
            let mut used = 0.0;
            for (label, color, hint) in list.into_iter().take(2) {
                let w = ui.fonts(|f| f.layout_no_wrap(label.clone(), FontId::new(11.0, theme::bold_family()), color).size().x) + 16.0;
                if used + w > room {
                    break;
                }
                used += w;
                let resp = theme::pill(ui, &label, color);
                if !hint.is_empty() {
                    resp.on_hover_ui(|ui| {
                        ui.set_max_width(300.0);
                        for (i, line) in hint.iter().enumerate() {
                            ui.label(if i == 0 { theme::text(line, 12.5) } else { theme::secondary(line, 12.0) });
                        }
                    });
                }
            }
        });
    });
}

/// Tags the overlay adds: "Main" (the champion is most of the recent
/// games) and "First time" (never played recently, almost no mastery).
pub(super) fn own_tags(pl: &Player) -> Vec<(String, Color32)> {
    let c = p();
    let mut out = Vec::new();
    let Some(a) = pl.analysis.as_deref().filter(|_| pl.champion_id > 0) else { return out };
    let games = a.champions.get(&pl.champion_id).map(|s| s.count).unwrap_or(0);
    let level = pl.mastery.get().and_then(|m| m.iter().find(|m| m.champion_id == pl.champion_id).map(|m| m.level));
    match main_or_first(games, a.count, level, pl.mastery.get().is_some()) {
        Some(true) => out.push((tr("Main").to_string(), c.accent)),
        Some(false) => out.push((tr("First time").to_string(), c.yellow)),
        None => {}
    }
    out
}

/// `Some(true)` for a main (at least 5 games and 30 % of the recent ones),
/// `Some(false)` for a first time (no recent game, mastery level 1 at most,
/// once the mastery is known).
fn main_or_first(champion_games: usize, games: usize, mastery_level: Option<i64>, mastery_known: bool) -> Option<bool> {
    if champion_games >= 5 && champion_games as f64 >= games as f64 * 0.3 {
        Some(true)
    } else if champion_games == 0 && games >= 10 && mastery_known && mastery_level.unwrap_or(0) <= 1 {
        Some(false)
    } else {
        None
    }
}

/// Ranked season: tier badge, division and LP, win rate and games (Solo,
/// otherwise Flex). Hover: every queue.
fn ranked_cell(ui: &mut Ui, r: Rect, pl: &Player) {
    let c = p();
    match &pl.ranked {
        Load::Ready(ranked) => {
            let (q, flex) = match (ranked.solo(), ranked.flex()) {
                (s, _) if s.is_ranked() => (s.clone(), false),
                (_, f) if f.is_ranked() => (f.clone(), true),
                (s, _) => (s.clone(), false),
            };
            let badge = Rect::from_min_size(pos2(r.left(), r.top() + 11.0), vec2(30.0, 30.0));
            tier_badge(ui, badge, &q.tier);
            let text = Rect::from_min_max(pos2(badge.right() + 8.0, r.top()), r.max);
            in_cell(ui, text, |ui| {
                if q.is_ranked() {
                    ui.label(theme::bold(division_label(&q), 13.5).color(c.text));
                    let lp = if flex { format!("{} LP  ·  {}", q.lp, tr("Flex")) } else { format!("{} LP", q.lp) };
                    ui.label(theme::secondary(lp, 11.5));
                } else {
                    ui.label(theme::bold(tr("Unranked"), 13.5).color(c.text2));
                }
            });
            let games = q.wins + q.losses;
            let y = r.bottom() - 18.0;
            if q.losses > 0 {
                // Both wins and losses are known: show the real win rate.
                let rate = q.wins as f64 / games as f64;
                let g = ui.painter().layout_no_wrap(format!("{:.0}%", rate * 100.0), FontId::new(12.0, theme::bold_family()), rate_color(rate));
                let w = g.size().x;
                ui.painter().galley(pos2(r.left(), y - g.size().y / 2.0), g, Color32::PLACEHOLDER);
                ui.painter().text(pos2(r.left() + w + 5.0, y), egui::Align2::LEFT_CENTER, trf("{n} games", &[("n", &games)]), FontId::proportional(11.5), c.text2);
            } else if q.wins > 0 {
                // Riot's LCU ranked-stats endpoint returns `losses: 0`: never
                // display a bogus 100% win rate.
                ui.painter().text(pos2(r.left(), y), egui::Align2::LEFT_CENTER, trf("{n} wins", &[("n", &q.wins)]), FontId::proportional(11.5), c.text2);
            }
            let resp = ui.interact(r, ui.id().with(("rank", &pl.puuid)), Sense::hover());
            resp.on_hover_ui(|ui| rank_tooltip(ui, ranked));
        }
        Load::Failed(_) => {
            in_cell(ui, r, |ui| {
                ui.label(theme::secondary("–", 13.0));
            });
        }
        _ => spinner(ui, r),
    }
}

fn rank_tooltip(ui: &mut Ui, ranked: &Ranked) {
    for (name, q) in [(tr("Solo/Duo"), ranked.solo()), (tr("Flex"), ranked.flex())] {
        ui.horizontal(|ui| {
            ui.label(theme::bold(name, 12.5));
            ui.label(theme::secondary(q.label(), 12.0));
            if q.losses > 0 {
                ui.label(theme::secondary(trf("{w}W {l}L", &[("w", &q.wins), ("l", &q.losses)]), 12.0));
            } else if q.wins > 0 {
                ui.label(theme::secondary(trf("{n} wins", &[("n", &q.wins)]), 12.0));
            }
        });
    }
}

/// `Diamond II`, `Master` (apex tiers have no division).
pub(super) fn division_label(q: &RankedQueue) -> String {
    match q.division.as_str() {
        "" | "NA" => q.tier_name(),
        d => format!("{} {d}", q.tier_name()),
    }
}

/// Official Riot rank emblem inside `r` (falls back to a dim `–` badge for unranked).
pub(super) fn tier_badge(ui: &mut Ui, r: Rect, tier: &str) {
    if let Some(tex) = rank_icon(ui.ctx(), tier) {
        egui::Image::new(&tex).paint_at(ui, r);
        return;
    }
    let col = tier_color(tier);
    let painter = ui.painter();
    painter.rect_filled(r, Rounding::same(8.0), col.gamma_multiply(0.10));
    painter.rect_stroke(r, Rounding::same(8.0), Stroke::new(1.0_f32, col.gamma_multiply(0.45)));
    painter.text(r.center(), egui::Align2::CENTER_CENTER, "–", FontId::new(14.0, theme::bold_family()), col);
}

/// Stats on the champion played: win rate, avg K/D/A, CS/m (or KP% for
/// Jungle/Support) and mastery. Hover: full averages.
fn stats_cell(ui: &mut Ui, r: Rect, pl: &Player, pos: &str) {
    let c = p();
    let Some(a) = pl.analysis.as_deref() else {
        return if matches!(pl.history, Load::Failed(_)) { dash(ui, r) } else { spinner(ui, r) };
    };
    let s = a.champions.get(&pl.champion_id).filter(|s| s.count > 0);
    let mastery = pl.mastery.get().and_then(|l| l.iter().find(|m| m.champion_id == pl.champion_id));
    let show_kp = matches!(pos.to_ascii_uppercase().as_str(), "JUNGLE" | "UTILITY" | "SUPPORT");
    let resp = in_cell(ui, r, |ui| {
        match s {
            Some(s) => {
                let wl = &s.win_loss.all;
                let n = s.count.max(1) as f64;
                let m = &s.summary;
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 5.0;
                    ui.label(egui::RichText::new(format!("{:.0}%", wl.win_rate * 100.0)).font(FontId::new(13.5, theme::bold_family())).color(rate_color(wl.win_rate)));
                    ui.label(theme::secondary(trf("{n} games", &[("n", &s.count)]), 11.0));
                });
                ui.label(
                    egui::RichText::new(format!("{:.1} / {:.1} / {:.1}", m.kills as f64 / n, m.deaths as f64 / n, m.assists as f64 / n))
                        .size(11.5)
                        .color(c.text),
                );
                let mut sub = if show_kp {
                    format!("{:.0}% KP", m.avg_kill_participation * 100.0)
                } else {
                    format!("{:.1} CS/m", m.avg_cs_per_minute)
                };
                if let Some(ma) = mastery {
                    sub.push_str(&format!("  ·  M{} {}", ma.level, points(ma.points)));
                }
                ui.add(egui::Label::new(egui::RichText::new(sub).size(10.5).color(c.text3)).truncate());
            }
            None => {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 5.0;
                    ui.label(egui::RichText::new("–").font(FontId::new(13.5, theme::bold_family())).color(c.text3));
                    ui.label(theme::secondary(trf("{n} games", &[("n", &0)]), 11.0));
                });
                ui.label(theme::secondary(tr("No recent game"), 11.0));
                if let Some(ma) = mastery {
                    ui.label(egui::RichText::new(trf("Mastery {level}  ·  {points}", &[("level", &ma.level), ("points", &points(ma.points))])).size(10.5).color(c.text3));
                }
            }
        }
    });
    if let Some(s) = s {
        resp.on_hover_ui(|ui| stats_tooltip(ui, s));
    }
}

fn stats_tooltip(ui: &mut Ui, s: &ChampionStats) {
    let n = s.count.max(1) as f64;
    let m = &s.summary;
    ui.label(theme::bold(assets::champion(s.champion_id), 13.0));
    ui.label(theme::secondary(trf("{n} games", &[("n", &s.count)]), 12.0));
    ui.add_space(4.0);
    for (k, val) in [
        ("K / D / A", format!("{:.1} / {:.1} / {:.1}", m.kills as f64 / n, m.deaths as f64 / n, m.assists as f64 / n)),
        (tr("CS per minute"), format!("{:.1}", m.avg_cs_per_minute)),
        (tr("Damage per minute"), format!("{:.0}", m.avg_champion_damage_per_minute)),
        (tr("Kill participation"), format!("{:.0}%", m.avg_kill_participation * 100.0)),
    ] {
        ui.horizontal(|ui| {
            ui.label(theme::secondary(k, 12.0));
            ui.label(theme::text(val, 12.0));
        });
    }
}

/// Recent form: win rate and KDA, the last ten results, a streak.
fn form_cell(ui: &mut Ui, r: Rect, v: &View, pl: &Player) {
    let c = p();
    // Same numbers as the ongoing game page (Arena games left out elsewhere).
    let Some((a, wl)) = pl.analysis.as_deref().map(|a| (a, insight::win_loss(a, v.stage.is_cherry()))).filter(|(_, wl)| wl.count > 0) else {
        return if matches!(pl.history, Load::Failed(_)) || pl.analysis.is_some() { dash(ui, r) } else { spinner(ui, r) };
    };
    in_cell(ui, r, |ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 5.0;
            ui.label(egui::RichText::new(format!("{:.0}%", wl.win_rate * 100.0)).font(FontId::new(14.0, theme::bold_family())).color(rate_color(wl.win_rate)));
            ui.label(egui::RichText::new(format!("{:.1}", a.summary.avg_kda)).size(11.5).color(kda_color(a.summary.avg_kda)));
            ui.label(theme::secondary("KDA", 11.5));
        });
        ui.add_space(3.0);
        // Last ten results, newest on the left.
        let (row, _) = ui.allocate_exact_size(vec2(10.0 * 10.0, 9.0), Sense::hover());
        if let Some(games) = pl.history.get() {
            let results = games.iter().filter_map(|g| g.participant(&pl.puuid).map(|me| me.outcome)).take(10);
            for (i, o) in results.enumerate() {
                let sq = Rect::from_min_size(pos2(row.left() + i as f32 * 10.0, row.top()), vec2(8.0, 9.0));
                ui.painter().rect_filled(sq, Rounding::same(2.0), outcome_color(o));
            }
        }
        ui.add_space(3.0);
        let (text, color) = if wl.session_wins + wl.session_losses > 0 {
            let col = if wl.session_wins >= 3 && wl.session_losses == 0 {
                c.green
            } else if wl.session_losses >= 3 && wl.session_wins == 0 {
                c.red
            } else {
                c.text2
            };
            (trf("Session {w}W {l}L", &[("w", &wl.session_wins), ("l", &wl.session_losses)]), col)
        } else if wl.winning_streak >= 3 {
            (trf("{n} wins in a row", &[("n", &wl.winning_streak)]), c.green)
        } else if wl.losing_streak >= 3 {
            (trf("{n} losses in a row", &[("n", &wl.losing_streak)]), c.red)
        } else {
            (trf("{n} games", &[("n", &wl.count)]), c.text3)
        };
        ui.label(egui::RichText::new(text).size(11.0).color(color));
    });
}

fn spinner(ui: &mut Ui, r: Rect) {
    let s = Rect::from_min_size(pos2(r.left(), r.center().y - 7.0), vec2(14.0, 14.0));
    ui.put(s, egui::Spinner::new().size(14.0).color(p().text3));
}

fn dash(ui: &mut Ui, r: Rect) {
    in_cell(ui, r, |ui| {
        ui.label(theme::secondary("–", 13.0));
    });
}

// ---------------------------------------------------------------- Colors and numbers

/// Tiers from the lowest.
const TIERS: [&str; 10] = ["IRON", "BRONZE", "SILVER", "GOLD", "PLATINUM", "EMERALD", "DIAMOND", "MASTER", "GRANDMASTER", "CHALLENGER"];
/// First apex tier (Master), as an index of `TIERS`.
const APEX: i64 = 7;
/// Divisions from the lowest.
const DIVISIONS: [&str; 4] = ["IV", "III", "II", "I"];

/// Color of a tier.
pub(super) fn tier_color(tier: &str) -> Color32 {
    match tier {
        "IRON" => Color32::from_rgb(0x8C, 0x82, 0x7E),
        "BRONZE" => Color32::from_rgb(0xB9, 0x7A, 0x56),
        "SILVER" => Color32::from_rgb(0x9F, 0xB0, 0xC0),
        "GOLD" => Color32::from_rgb(0xE0, 0xB0, 0x4C),
        "PLATINUM" => Color32::from_rgb(0x4E, 0xC1, 0xB4),
        "EMERALD" => Color32::from_rgb(0x2F, 0xC2, 0x7A),
        "DIAMOND" => Color32::from_rgb(0x6F, 0x9B, 0xF2),
        "MASTER" => Color32::from_rgb(0xB7, 0x6C, 0xE8),
        "GRANDMASTER" => Color32::from_rgb(0xE8, 0x5A, 0x5A),
        "CHALLENGER" => Color32::from_rgb(0xF4, 0xC8, 0x74),
        _ => p().text3,
    }
}

/// Win rate: grey under 50 %, green to 59 %, accent from 60 %.
pub(super) fn rate_color(rate: f64) -> Color32 {
    let c = p();
    match rate {
        r if r >= 0.60 => c.accent,
        r if r >= 0.50 => c.green,
        _ => c.text2,
    }
}

/// KDA: grey under 3, green to 3.99, accent to 4.99, gold from 5.
pub(super) fn kda_color(kda: f64) -> Color32 {
    let c = p();
    match kda {
        k if k >= 5.0 => c.yellow,
        k if k >= 4.0 => c.accent,
        k if k >= 3.0 => c.green,
        _ => c.text2,
    }
}

/// `230k`, `1.2M`.
pub(super) fn points(n: i64) -> String {
    match n {
        n if n >= 1_000_000 => format!("{:.1}M", n as f64 / 1e6),
        n if n >= 1_000 => format!("{}k", n / 1000),
        n => n.to_string(),
    }
}

/// Position of a ranked queue on one scale: 400 points per tier, 100 per
/// division, plus the LP. The apex tiers (no division) count as their
/// floor: their LP go far beyond a division.
fn rank_score(q: &RankedQueue) -> Option<i64> {
    let t = TIERS.iter().position(|t| *t == q.tier)? as i64;
    if t >= APEX {
        return Some(t * 400);
    }
    let d = DIVISIONS.iter().position(|d| *d == q.division).unwrap_or(0) as i64;
    Some(t * 400 + d * 100 + q.lp.clamp(0, 99))
}

/// Average Solo rank of the ranked players (Flex when there is no Solo rank).
fn average_rank(ranks: &[&Ranked]) -> Option<(&'static str, &'static str)> {
    let scores: Vec<i64> = ranks
        .iter()
        .filter_map(|r| {
            let q = if r.solo().is_ranked() { r.solo() } else { r.flex() };
            rank_score(&q)
        })
        .collect();
    if scores.is_empty() {
        return None;
    }
    let avg = scores.iter().sum::<i64>() / scores.len() as i64;
    let tier = TIERS[(avg / 400).clamp(0, 9) as usize];
    let div = if avg / 400 >= APEX { "" } else { DIVISIONS[((avg % 400) / 100) as usize] };
    Some((tier, div))
}

// ---------------------------------------------------------------- Snapshot scene

/// Sample game for the `league-overlay` snapshot scene. Names, ranks and
/// results are invented.
pub fn demo() -> (View, LiveSnapshot) {
    use crate::lcu::analysis::{Analysis, WinLoss, WinLossMap};
    use crate::lcu::history::{Game, Mastery, Outcome, Participant, Summoner};
    use crate::lcu::ongoing::roster::Assignment;
    use std::collections::HashMap;
    use std::sync::Arc;
    // (name, tag, champion, position, spells, tier, division, lp, wins, losses, recent games, recent wins, champion games, champion wins, kda, mastery)
    type Demo = (&'static str, &'static str, i64, &'static str, [i64; 2], &'static str, &'static str, i64, i64, i64, usize, usize, usize, usize, f64, i64);
    const PLAYERS: [Demo; 10] = [
        ("Nightglass", "EUW", 64, "JUNGLE", [4, 11], "DIAMOND", "II", 50, 124, 90, 50, 30, 21, 13, 3.8, 412_000),
        ("Lumen", "4ever", 222, "BOTTOM", [4, 7], "DIAMOND", "III", 38, 92, 88, 50, 21, 33, 16, 3.0, 260_000),
        ("Paper Crane", "0001", 103, "MIDDLE", [4, 14], "EMERALD", "I", 77, 60, 58, 50, 26, 8, 5, 4.4, 95_000),
        ("Oakshield", "EUW", 86, "TOP", [4, 12], "DIAMOND", "IV", 12, 40, 31, 50, 25, 0, 0, 2.1, 3_000),
        ("Tidecaller", "EUW", 89, "UTILITY", [4, 3], "", "", 0, 0, 0, 50, 33, 14, 9, 2.6, 61_000),
        ("Redwind", "EUW", 122, "TOP", [4, 12], "DIAMOND", "II", 71, 101, 95, 50, 22, 30, 17, 2.2, 530_000),
        ("Velvet", "777", 254, "JUNGLE", [4, 11], "DIAMOND", "IV", 97, 70, 66, 50, 24, 6, 2, 1.9, 48_000),
        ("Starling", "EUW", 134, "MIDDLE", [4, 14], "MASTER", "", 64, 140, 120, 50, 29, 19, 12, 5.2, 701_000),
        ("Kitsune", "fvh", 145, "BOTTOM", [4, 7], "EMERALD", "I", 50, 55, 50, 50, 27, 12, 7, 3.4, 120_000),
        ("Anchor", "EUW", 111, "UTILITY", [4, 14], "DIAMOND", "III", 35, 80, 79, 50, 25, 25, 12, 2.8, 210_000),
    ];
    const RUNES: [[i64; 3]; 10] = [
        [8010, 8000, 8100],
        [8008, 8000, 8300],
        [8112, 8100, 8300],
        [8437, 8400, 8000],
        [8439, 8400, 8300],
        [8010, 8000, 8400],
        [8112, 8100, 8000],
        [8229, 8200, 8300],
        [8008, 8000, 8100],
        [8439, 8400, 8200],
    ];
    let mut v = View { self_puuid: "p1".into(), ..Default::default() };
    v.stage.queue_id = 420;
    let mut blue = Vec::new();
    let mut red = Vec::new();
    let mut live = Vec::new();
    for (i, d) in PLAYERS.iter().enumerate() {
        let (name, tag, champ, pos, spells, tier, div, lp, wins, losses, games, gwins, cgames, cwins, kda, points) = *d;
        let puuid = format!("p{}", i % 5 + 1 + if i >= 5 { 5 } else { 0 });
        let team = if i < 5 { "TEAM-100" } else { "TEAM-200" };
        let outcome = |k: usize| if (k * 7 + i * 3) % 10 < (gwins * 10 / games.max(1)) { Outcome::Win } else { Outcome::Loss };
        let history: Vec<Arc<Game>> = (0..10)
            .map(|k| Arc::new(Game { participants: vec![Participant { puuid: puuid.clone(), outcome: outcome(k), ..Default::default() }], ..Default::default() }))
            .collect();
        let wl = |n: usize, w: usize| WinLoss { count: n, wins: w, losses: n - w, win_rate: if n > 0 { w as f64 / n as f64 } else { 0.0 }, winning_streak: if i == 1 || i == 7 { 4 } else { 0 }, ..Default::default() };
        let mut a = Analysis { count: games, win_loss: WinLossMap { all: wl(games, gwins), ..Default::default() }, ..Default::default() };
        a.summary.avg_kda = kda * 0.95;
        a.summary.avg_kill_damage_efficiency = 1.0;
        if cgames > 0 {
            let mut s = ChampionStats { champion_id: champ, count: cgames, win_loss: WinLossMap { all: wl(cgames, cwins), ..Default::default() }, ..Default::default() };
            s.summary.avg_kda = kda;
            s.summary.kills = (cgames as f64 * 6.2) as i64;
            s.summary.deaths = (cgames as f64 * 4.1) as i64;
            s.summary.assists = (cgames as f64 * 7.5) as i64;
            s.summary.avg_cs_per_minute = 6.4;
            s.summary.avg_champion_damage_per_minute = 720.0;
            s.summary.avg_kill_participation = 0.58;
            a.champions.insert(champ, s);
        }
        let ranked = Ranked {
            queues: if tier.is_empty() {
                Vec::new()
            } else {
                vec![RankedQueue { queue: "RANKED_SOLO_5x5".into(), tier: tier.into(), division: div.into(), lp, wins, losses, ..Default::default() }]
            },
        };
        let level = if points < 10_000 { 1 } else { (points / 11_000).clamp(5, 99) };
        let pl = Player {
            puuid: puuid.clone(),
            team: team.into(),
            champion_id: champ,
            assignment: Some(Assignment { position: pos.into(), role: None, autofilled: i == 4 }),
            spells: Some(spells),
            summoner: Load::Ready(Summoner { puuid: puuid.clone(), game_name: name.into(), tag_line: tag.into(), level: 30 + (i as i64 * 37) % 400, ..Default::default() }),
            ranked: Load::Ready(ranked),
            mastery: Load::Ready(Arc::new(vec![Mastery { champion_id: champ, level, points, ..Default::default() }])),
            history: Load::Ready(Arc::new(history)),
            analysis: Some(Arc::new(a)),
            ..Default::default()
        };
        live.push(LivePlayer { riot_id: format!("{name}#{tag}"), team: if i < 5 { "ORDER" } else { "CHAOS" }.into(), runes: RUNES[i], ..Default::default() });
        if i < 5 { blue.push(puuid.clone()) } else { red.push(puuid.clone()) }
        v.players.insert(puuid, pl);
    }
    // A duo on each side.
    v.premades = vec![vec!["p1".into(), "p3".into()], vec!["p7".into(), "p9".into()]];
    // A hidden player: in the live game, not in the roster.
    red.retain(|p| p != "p10");
    v.players.remove("p10");
    live[9].riot_id.clear();
    live[9].champ_id = "Nautilus".into();
    live[9].position = "UTILITY".into();
    v.teams = vec![("TEAM-100".into(), blue), ("TEAM-200".into(), red)];
    let mut team_stats = HashMap::new();
    for (k, rate) in [("TEAM-100", 0.54), ("TEAM-200", 0.51)] {
        team_stats.insert(k.to_string(), crate::lcu::analysis::TeamAnalysis { games: 250, avg_win_rate: rate, ..Default::default() });
    }
    v.team_stats = team_stats;
    let snap = LiveSnapshot { game_time: 872.0, at: std::time::Instant::now(), my_team: "ORDER".into(), players: live, game_start: true };
    (v, snap)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn queue(tier: &str, division: &str, lp: i64) -> Ranked {
        Ranked { queues: vec![RankedQueue { queue: "RANKED_SOLO_5x5".into(), tier: tier.into(), division: division.into(), lp, ..Default::default() }] }
    }

    #[test]
    fn average_rank_of_a_team() {
        let (a, b, c) = (queue("DIAMOND", "II", 50), queue("EMERALD", "I", 10), queue("DIAMOND", "IV", 0));
        assert_eq!(average_rank(&[&a, &b, &c]), Some(("DIAMOND", "IV")));
        let (m, g) = (queue("MASTER", "I", 400), queue("GRANDMASTER", "I", 900));
        assert_eq!(average_rank(&[&m, &g]), Some(("MASTER", "")));
        assert_eq!(average_rank(&[&Ranked::default()]), None);
    }

    #[test]
    fn main_and_first_time() {
        assert_eq!(main_or_first(20, 50, Some(30), true), Some(true));
        assert_eq!(main_or_first(4, 10, Some(30), true), None);
        assert_eq!(main_or_first(0, 50, None, true), Some(false));
        assert_eq!(main_or_first(0, 50, Some(1), true), Some(false));
        assert_eq!(main_or_first(0, 50, Some(7), true), None);
        // Mastery not loaded yet: no guess.
        assert_eq!(main_or_first(0, 50, None, false), None);
    }

    #[test]
    fn thresholds() {
        let c = p();
        assert_eq!(rate_color(0.49), c.text2);
        assert_eq!(rate_color(0.50), c.green);
        assert_eq!(rate_color(0.60), c.accent);
        assert_eq!(kda_color(2.99), c.text2);
        assert_eq!(kda_color(3.0), c.green);
        assert_eq!(kda_color(4.2), c.accent);
        assert_eq!(kda_color(5.0), c.yellow);
        assert_eq!(points(412_345), "412k");
        assert_eq!(points(1_260_000), "1.3M");
    }

    #[test]
    fn role_order_matches_face_to_face() {
        assert_eq!(role_index("TOP"), Some(0));
        assert_eq!(role_index("jungle"), Some(1));
        assert_eq!(role_index("MIDDLE"), Some(2));
        assert_eq!(role_index("BOTTOM"), Some(3));
        assert_eq!(role_index("UTILITY"), Some(4));
        assert_eq!(role_index(""), None);
    }
}
