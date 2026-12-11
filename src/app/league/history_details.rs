//! Details of one game: the score of both sides, then one table per team
//! (champion, spells and runes, Riot ID, KDA, damage dealt and taken, gold,
//! CS, vision, items).
//!
//! Everything is painted at computed positions rather than laid out widget
//! by widget: every row shares the same column origins and the same two text
//! lines, so numbers, bars and icons line up whatever the content. The
//! columns adapt to the width (see [`Cols::fit`]); the Riot ID takes what is
//! left.

use super::{fmt_date, fmt_duration, fmt_k, outcome_color, OpenPlayer};
use crate::i18n::{tr, trf, trk};
use crate::lcu::assets;
use crate::lcu::history::{self, Game, Participant};
use crate::theme::{self, p};
use eframe::egui::text::{LayoutJob, TextFormat, TextWrapping};
use eframe::egui::{self, pos2, vec2, Align2, Color32, FontId, Galley, Rect, Rounding, Sense, Stroke, Ui};
use std::sync::Arc;

/// Height of a player row.
const ROW_H: f32 = 46.0;
/// Distance of the two text lines of a row from its centre.
const LINE: f32 = 8.5;
/// Gap between two columns.
const GAP: f32 = 18.0;
/// Padding left and right of a row (room for the hover fill).
const PAD: f32 = 12.0;
/// Champion icon.
const CHAMP: f32 = 32.0;
/// Spell / rune icon (two rows of two).
const SMALL: f32 = 15.0;
/// Column widths.
const KDA_W: f32 = 84.0;
const BAR_W: f32 = 104.0;
const GOLD_W: f32 = 54.0;
const CS_W: f32 = 54.0;
const VISION_W: f32 = 40.0;
/// Width the Riot ID should keep before optional columns are dropped.
const NAME_MIN: f32 = 130.0;

/// Colour of a side (blue, red; neutral for Arena teams).
fn side_color(key: &str) -> Color32 {
    match key {
        "TEAM-100" => Color32::from_rgb(0x4f, 0x8c, 0xff),
        "TEAM-200" => Color32::from_rgb(0xf0, 0x5a, 0x5a),
        _ => p().text3,
    }
}

/// Name of a team identifier.
pub(super) fn team_name(key: &str) -> String {
    match key {
        "TEAM-100" => tr("Blue team").into(),
        "TEAM-200" => tr("Red team").into(),
        k => match k.strip_prefix("CHERRY-") {
            Some(n) => trf("Team {n}", &[("n", &n)]),
            None => k.to_string(),
        },
    }
}

pub(super) fn regular(size: f32) -> FontId {
    FontId::proportional(size)
}

pub(super) fn bold(size: f32) -> FontId {
    FontId::new(size, theme::bold_family())
}

/// One line of text made of runs of different fonts and colours, sharing a
/// baseline. Each part is `(text, space before it, font, colour)`.
fn runs(ui: &Ui, parts: &[(String, f32, FontId, Color32)]) -> Arc<Galley> {
    let mut job = LayoutJob::default();
    for (text, lead, font, color) in parts {
        job.append(text, *lead, TextFormat::simple(font.clone(), *color));
    }
    job.wrap.max_width = f32::INFINITY;
    ui.fonts(|f| f.layout_job(job))
}

/// Single line cut with "…" at `width`.
pub(super) fn truncated(ui: &Ui, text: &str, font: FontId, color: Color32, width: f32) -> Arc<Galley> {
    let mut job = LayoutJob::simple_singleline(text.to_string(), font, color);
    job.wrap = TextWrapping::truncate_at_width(width);
    ui.fonts(|f| f.layout_job(job))
}

/// Paints a galley with its left edge at `x`, centred on `cy`.
fn put(ui: &Ui, x: f32, cy: f32, g: Arc<Galley>) -> Rect {
    let rect = Rect::from_min_size(pos2(x, cy - g.size().y / 2.0), g.size());
    ui.painter().galley(rect.min, g, p().text);
    rect
}

/// Client asset in `rect`; an empty slot (or an image still loading) is a
/// faint square, so a row of icons keeps its shape.
pub(super) fn image(ui: &Ui, path: &str, rect: Rect, rounding: f32) {
    match assets::texture(ui.ctx(), path) {
        Some(t) => {
            egui::Image::new(&t).rounding(rounding).paint_at(ui, rect);
        }
        None => {
            ui.painter().rect_filled(rect, rounding, p().text.gamma_multiply(0.07));
        }
    }
}

/// Champion icon in `rect` with the champion level on its bottom-right
/// corner (a dark chip, readable on any splash) and its name on hover.
pub(super) fn champion(ui: &Ui, rect: Rect, champion_id: i64, level: i64, id: egui::Id) {
    let large = rect.width() >= 40.0;
    image(ui, &assets::champion_icon(champion_id), rect, if large { 10.0 } else { 8.0 });
    if level > 0 {
        let g = ui.painter().layout_no_wrap(level.to_string(), bold(if large { 10.5 } else { 9.5 }), Color32::WHITE);
        let size = if large { vec2((g.size().x + 8.0).max(18.0), 16.0) } else { vec2((g.size().x + 6.0).max(14.0), 13.0) };
        let badge = Rect::from_min_size(rect.right_bottom() - size + vec2(3.0, 3.0), size);
        ui.painter().rect_filled(badge, Rounding::same(4.0), Color32::from_rgb(0x12, 0x12, 0x14));
        ui.painter().galley(badge.center() - g.size() / 2.0, g, Color32::WHITE);
    }
    tip(ui, rect, id, assets::champion(champion_id));
}

/// Item slots 0..=6 starting at `x`, centred on `cy`: six items, a wider
/// gap, the trinket. Empty slots keep their place.
pub(super) fn items(ui: &Ui, x: f32, cy: f32, size: f32, items: &[i64; 7], id: egui::Id) {
    let mut x = x;
    for (i, it) in items.iter().enumerate() {
        if i == 6 {
            x += 6.0;
        }
        let r = Rect::from_min_size(pos2(x, cy - size / 2.0), vec2(size, size));
        image(ui, &history::item_icon(*it), r, 5.0);
        if *it > 0 {
            tip(ui, r, id.with(("item", i)), history::item_name(*it));
        }
        x += size + 2.0;
    }
}

/// Width of [`items`].
pub(super) fn items_width(size: f32) -> f32 {
    size * 7.0 + 2.0 * 5.0 + 8.0
}

/// Tooltip over a painted area.
pub(super) fn tip(ui: &Ui, rect: Rect, id: egui::Id, text: impl Into<egui::WidgetText>) {
    ui.interact(rect, id, Sense::hover()).on_hover_text(text);
}

/// Icon of a summoner spell (empty when unknown).
pub(super) fn spell_icon(id: i64) -> String {
    assets::data().spells.get(&id).map(|e| e.icon.clone()).unwrap_or_default()
}

/// Icon of a rune (perk) or rune tree (style).
pub(super) fn perk_icon(id: i64) -> String {
    let d = assets::data();
    d.perks.get(&id).or_else(|| d.styles.get(&id)).map(|e| e.icon.clone()).unwrap_or_default()
}

/// Which columns are shown, and how wide the flexible ones are.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Cols {
    /// Width of the table.
    width: f32,
    /// Spells and runes next to the champion.
    loadout: bool,
    taken: bool,
    gold: bool,
    cs: bool,
    vision: bool,
    /// Size of an item icon.
    item: f32,
    /// Width of the Riot ID column.
    name: f32,
}

/// Left edge of each column (right edge for the right-aligned numbers).
struct Xs {
    champ: f32,
    loadout: Option<f32>,
    name: f32,
    kda: f32,
    damage: f32,
    taken: Option<f32>,
    gold_right: Option<f32>,
    cs_right: Option<f32>,
    vision_right: Option<f32>,
    items: f32,
}

impl Cols {
    /// Columns for a table `width` wide: optional columns are dropped, least
    /// useful first, until the Riot ID keeps a readable width.
    fn fit(width: f32) -> Cols {
        let mut c = Cols { width, loadout: true, taken: true, gold: true, cs: true, vision: true, item: 24.0, name: 0.0 };
        let steps: [fn(&mut Cols); 6] =
            [|c| c.vision = false, |c| c.item = 20.0, |c| c.taken = false, |c| c.loadout = false, |c| c.cs = false, |c| c.gold = false];
        for step in steps {
            if c.width - c.fixed() >= NAME_MIN {
                break;
            }
            step(&mut c);
        }
        c.name = (c.width - c.fixed()).max(70.0);
        c
    }

    /// Width of the item strip: six items, a wider gap, the trinket.
    fn items_width(&self) -> f32 {
        items_width(self.item)
    }

    /// Width of everything but the Riot ID.
    fn fixed(&self) -> f32 {
        let opt = |on: bool, w: f32| if on { GAP + w } else { 0.0 };
        PAD * 2.0
            + CHAMP
            + if self.loadout { 8.0 + SMALL * 2.0 + 2.0 } else { 0.0 }
            + 10.0
            + GAP
            + KDA_W
            + GAP
            + BAR_W
            + opt(self.taken, BAR_W)
            + opt(self.gold, GOLD_W)
            + opt(self.cs, CS_W)
            + opt(self.vision, VISION_W)
            + GAP
            + self.items_width()
    }

    /// Column origins for a row starting at `left`.
    fn xs(&self, left: f32) -> Xs {
        let mut x = left + PAD;
        let champ = x;
        x += CHAMP;
        let loadout = self.loadout.then(|| {
            x += 8.0;
            let at = x;
            x += SMALL * 2.0 + 2.0;
            at
        });
        x += 10.0;
        let name = x;
        x += self.name + GAP;
        let kda = x;
        x += KDA_W + GAP;
        let damage = x;
        x += BAR_W;
        let taken = self.taken.then(|| {
            x += GAP;
            let at = x;
            x += BAR_W;
            at
        });
        let mut right = |on: bool, w: f32| {
            on.then(|| {
                x += GAP + w;
                x
            })
        };
        let gold_right = right(self.gold, GOLD_W);
        let cs_right = right(self.cs, CS_W);
        let vision_right = right(self.vision, VISION_W);
        x += GAP;
        Xs { champ, loadout, name, kda, damage, taken, gold_right, cs_right, vision_right, items: x }
    }
}

/// Queue, length, date, patch and game number, on one line.
pub(super) fn meta(ui: &mut Ui, g: &Game, with_queue: bool) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 16.0;
        let mut bits: Vec<String> = Vec::new();
        if with_queue {
            bits.push(assets::queue(g.queue_id));
        }
        bits.push(fmt_date(g.created_ms));
        bits.push(fmt_duration(g.duration_s));
        if !g.version.is_empty() {
            bits.push(trf("Patch {version}", &[("version", &g.version.split('.').take(2).collect::<Vec<_>>().join("."))]));
        }
        bits.push(trf("Game {id}", &[("id", &g.id)]));
        for b in bits {
            ui.label(theme::secondary(b, 12.0));
        }
    });
}

/// The details of `g`, `width` wide. `me` is highlighted; a click on another
/// player's name fills `open`.
pub(super) fn details(ui: &mut Ui, g: &Game, me: &str, width: f32, open: &mut Option<OpenPlayer>) {
    let max_dmg = g.participants.iter().map(|p| p.damage_to_champions).max().unwrap_or(1).max(1);
    let max_taken = g.participants.iter().map(|p| p.damage_taken).max().unwrap_or(1).max(1);
    let keys = g.team_keys();
    let cols = Cols::fit(width);
    ui.allocate_ui_with_layout(vec2(width, 0.0), egui::Layout::top_down(egui::Align::Min), |ui| {
        ui.set_width(width);
        ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
        let scored = keys.len() == 2 && !g.is_cherry();
        if scored {
            score(ui, g, &keys, width);
            ui.add_space(22.0);
        }
        for (i, key) in keys.iter().enumerate() {
            if i > 0 {
                ui.add_space(24.0);
            }
            team(ui, g, key, me, &cols, (max_dmg, max_taken), scored, open);
        }
    });
}

/// Score of a two-team game: kills in the middle, each side's name, result
/// and gold at the edges, and the gold split as a thin bar underneath.
fn score(ui: &mut Ui, g: &Game, keys: &[String], width: f32) {
    let c = p();
    let (rect, _) = ui.allocate_exact_size(vec2(width, 64.0), Sense::hover());
    let side = |key: &String| {
        let m = g.team_members(key);
        let kills: i64 = m.iter().map(|p| p.kills).sum();
        let gold: i64 = m.iter().map(|p| p.gold_earned).sum();
        (kills, gold, m.first().map(|p| p.outcome))
    };
    let (a, b) = (side(&keys[0]), side(&keys[1]));
    let cx = rect.center().x;
    let cy = rect.top() + 24.0;
    let painter = ui.painter();
    painter.text(pos2(cx - 22.0, cy), Align2::RIGHT_CENTER, a.0, bold(30.0), c.text);
    painter.text(pos2(cx + 22.0, cy), Align2::LEFT_CENTER, b.0, bold(30.0), c.text);
    painter.hline(cx - 7.0..=cx + 7.0, cy, Stroke::new(2.0_f32, c.text3));
    for (i, (key, s)) in keys.iter().zip([a, b]).enumerate() {
        let name = (team_name(key), 0.0, bold(15.0), c.text);
        let result = s.2.map(|o| (o.label().to_string(), 10.0, bold(13.0), outcome_color(o)));
        // Mirrored on the right: the result first, the name against the edge.
        let parts: Vec<_> = if i == 0 {
            std::iter::once(name).chain(result).collect()
        } else {
            let name = (name.0, if result.is_some() { 10.0 } else { 0.0 }, name.2, name.3);
            result.map(|r| (r.0, 0.0, r.2, r.3)).into_iter().chain(std::iter::once(name)).collect()
        };
        let title = runs(ui, &parts);
        let gold = trf("{gold} gold", &[("gold", &fmt_k(s.1))]);
        if i == 0 {
            put(ui, rect.left(), rect.top() + 15.0, title);
            ui.painter().text(pos2(rect.left(), rect.top() + 37.0), Align2::LEFT_CENTER, gold, regular(12.0), c.text2);
        } else {
            put(ui, rect.right() - title.size().x, rect.top() + 15.0, title);
            ui.painter().text(pos2(rect.right(), rect.top() + 37.0), Align2::RIGHT_CENTER, gold, regular(12.0), c.text2);
        }
    }
    // Gold split.
    let total = (a.1 + b.1).max(1) as f32;
    let split = rect.left() + width * (a.1 as f32 / total).clamp(0.02, 0.98);
    let bar = Rect::from_min_max(pos2(rect.left(), rect.bottom() - 5.0), pos2(rect.right(), rect.bottom() - 1.0));
    let painter = ui.painter();
    painter.rect_filled(Rect::from_min_max(bar.min, pos2(split - 1.5, bar.bottom())), Rounding::same(2.0), side_color(&keys[0]));
    painter.rect_filled(Rect::from_min_max(pos2(split + 1.5, bar.top()), bar.max), Rounding::same(2.0), side_color(&keys[1]));
}

/// One team: its header (name, result, score, objectives, bans), the column
/// titles and the players.
#[allow(clippy::too_many_arguments)]
fn team(ui: &mut Ui, g: &Game, key: &str, me: &str, cols: &Cols, max: (i64, i64), scored: bool, open: &mut Option<OpenPlayer>) {
    let c = p();
    let members = g.team_members(key);
    let Some(first) = members.first() else { return };
    let width = cols.width;
    let (k, d, a) = members.iter().fold((0, 0, 0), |t, p| (t.0 + p.kills, t.1 + p.deaths, t.2 + p.assists));
    let gold: i64 = members.iter().map(|p| p.gold_earned).sum();
    let dmg: i64 = members.iter().map(|p| p.damage_to_champions).sum();
    let taken: i64 = members.iter().map(|p| p.damage_taken).sum();
    let info = g.team(first.team_id).filter(|_| !g.is_cherry());

    // Header: everything on one line when it fits, objectives and bans on a
    // second line otherwise.
    // The result and the gold are in the score strip when there is one.
    let mut parts = vec![(team_name(key), 0.0, bold(14.0), c.text)];
    if !scored {
        parts.push((first.outcome.label().to_string(), 10.0, bold(13.0), outcome_color(first.outcome)));
    }
    parts.push((format!("{k} / {d} / {a}"), 16.0, regular(12.5), c.text2));
    if !scored {
        parts.push((trf("{gold} gold", &[("gold", &fmt_k(gold))]), 14.0, regular(12.5), c.text2));
    }
    let title = runs(ui, &parts);
    let objectives = info.map(|t| {
        let mut parts = Vec::new();
        for (n, label) in [(t.tower.kills, trk("towers")), (t.dragon.kills, trk("dragons")), (t.baron.kills, trk("barons")), (t.horde.kills, trk("grubs"))] {
            parts.push((n.to_string(), if parts.is_empty() { 0.0 } else { 14.0 }, bold(12.5), c.text));
            parts.push((tr(label).to_string(), 4.0, regular(12.0), c.text2));
        }
        runs(ui, &parts)
    });
    let bans: Vec<i64> = info.map(|t| t.bans.iter().map(|b| b.0).filter(|id| *id > 0).collect()).unwrap_or_default();
    let bans_label = (!bans.is_empty()).then(|| runs(ui, &[(tr("Bans").to_string(), 0.0, regular(12.0), c.text2)]));
    const BAN: f32 = 20.0;
    let bans_w = bans_label.as_ref().map(|l| l.size().x + 8.0 + bans.len() as f32 * (BAN + 3.0) - 3.0).unwrap_or(0.0);
    let obj_w = objectives.as_ref().map(|o| o.size().x).unwrap_or(0.0);
    let title_w = PAD + title.size().x;
    let one_line = title_w + 28.0 + obj_w + if bans_w > 0.0 { 24.0 + bans_w } else { 0.0 } <= width;
    let rows = if one_line || (objectives.is_none() && bans.is_empty()) { 1.0 } else { 2.0 };
    let (rect, _) = ui.allocate_exact_size(vec2(width, 30.0 * rows), Sense::hover());
    let cy = rect.top() + 15.0;
    ui.painter().rect_filled(Rect::from_center_size(pos2(rect.left() + 1.5, cy), vec2(3.0, 16.0)), Rounding::same(1.5), side_color(key));
    put(ui, rect.left() + PAD, cy, title);
    let cy = if one_line { cy } else { cy + 30.0 };
    let mut right = rect.right();
    if let Some(label) = bans_label {
        let mut x = right - bans_w;
        let r = put(ui, x, cy, label);
        x = r.right() + 8.0;
        for champ in &bans {
            let r = Rect::from_min_size(pos2(x, cy - BAN / 2.0), vec2(BAN, BAN));
            image(ui, &assets::champion_icon(*champ), r, 5.0);
            tip(ui, r, ui.id().with(("ban", g.id, key, champ)), assets::champion(*champ));
            x += BAN + 3.0;
        }
        right -= bans_w + 24.0;
    }
    if let Some(o) = objectives {
        let x = if one_line { right - o.size().x } else { rect.left() + PAD };
        put(ui, x, cy, o);
    }

    // Column titles over a rule.
    let (rect, _) = ui.allocate_exact_size(vec2(width, 26.0), Sense::hover());
    let xs = cols.xs(rect.left());
    let cy = rect.center().y;
    let head = |x: f32, align: Align2, label: &str| {
        ui.painter().text(pos2(x, cy), align, label, regular(11.5), c.text3);
    };
    head(xs.champ, Align2::LEFT_CENTER, tr("Player"));
    head(xs.kda, Align2::LEFT_CENTER, "KDA");
    head(xs.damage, Align2::LEFT_CENTER, tr("Damage"));
    if let Some(x) = xs.taken {
        head(x, Align2::LEFT_CENTER, tr("Taken"));
    }
    if let Some(x) = xs.gold_right {
        head(x, Align2::RIGHT_CENTER, tr("Gold"));
    }
    if let Some(x) = xs.cs_right {
        head(x, Align2::RIGHT_CENTER, "CS");
    }
    if let Some(x) = xs.vision_right {
        head(x, Align2::RIGHT_CENTER, tr("Vision"));
    }
    head(xs.items, Align2::LEFT_CENTER, tr("Items"));
    ui.painter().hline(rect.x_range(), rect.bottom() - 0.5, Stroke::new(1.0_f32, c.separator));

    let minutes = g.duration_s.max(60) as f64 / 60.0;
    let n = members.len();
    for (i, pl) in members.into_iter().enumerate() {
        let ctx = Row { g, key, cols, minutes, team_dmg: dmg, team_taken: taken, max, is_me: !me.is_empty() && pl.puuid == me, last: i + 1 == n };
        player(ui, pl, &ctx, open);
    }
}

/// What a row needs besides its player.
struct Row<'a> {
    g: &'a Game,
    key: &'a str,
    cols: &'a Cols,
    /// Length of the game, in minutes.
    minutes: f64,
    team_dmg: i64,
    team_taken: i64,
    /// Highest damage dealt and taken of the game (full bars).
    max: (i64, i64),
    is_me: bool,
    last: bool,
}

/// One player row.
fn player(ui: &mut Ui, pl: &Participant, row: &Row, open: &mut Option<OpenPlayer>) {
    let c = p();
    let cols = row.cols;
    let (rect, _) = ui.allocate_exact_size(vec2(cols.width, ROW_H), Sense::hover());
    let id = ui.id().with(("details-row", row.g.id, pl.participant_id, pl.puuid.as_str(), pl.champion_id));
    let xs = cols.xs(rect.left());
    let cy = rect.center().y;
    let (l1, l2) = (cy - LINE, cy + LINE);

    // Background: the highlighted player, then the row under the pointer.
    if row.is_me {
        ui.painter().rect_filled(rect.shrink2(vec2(0.0, 2.0)), Rounding::same(6.0), c.text.gamma_multiply(0.07));
        ui.painter().rect_filled(Rect::from_center_size(pos2(rect.left() + 1.5, cy), vec2(3.0, 18.0)), Rounding::same(1.5), c.accent);
    } else if ui.rect_contains_pointer(rect) {
        ui.painter().rect_filled(rect.shrink2(vec2(0.0, 2.0)), Rounding::same(6.0), c.text.gamma_multiply(0.035));
    }
    if !row.last {
        ui.painter().hline(rect.x_range(), rect.bottom(), Stroke::new(1.0_f32, c.separator.gamma_multiply(0.55)));
    }

    // Champion, with its level on the corner.
    let champ = Rect::from_min_size(pos2(xs.champ, cy - CHAMP / 2.0), vec2(CHAMP, CHAMP));
    champion(ui, champ, pl.champion_id, pl.level, id.with("champ"));

    // Spells on the left, keystone and secondary tree on the right.
    if let Some(x) = xs.loadout {
        let slot = |col: f32, line: f32| Rect::from_min_size(pos2(x + col * (SMALL + 2.0), cy - SMALL - 1.0 + line * (SMALL + 2.0)), vec2(SMALL, SMALL));
        for (i, s) in pl.spells.iter().enumerate() {
            let r = slot(0.0, i as f32);
            image(ui, &spell_icon(*s), r, 3.0);
            if let Some(name) = assets::data().spells.get(s).map(|e| e.name.clone()).filter(|n| !n.is_empty()) {
                tip(ui, r, id.with(("spell", i)), name);
            }
        }
        image(ui, &perk_icon(pl.perks.keystone()), slot(1.0, 0.0), 3.0);
        image(ui, &perk_icon(pl.perks.sub_style()), slot(1.0, 1.0), 3.0);
    }

    // Riot ID: the name, the tag under it.
    let riot_id = if pl.tag_line.is_empty() { pl.game_name.clone() } else { format!("{}#{}", pl.game_name, pl.tag_line) };
    let shown = if pl.game_name.is_empty() { assets::champion(pl.champion_id) } else { pl.game_name.clone() };
    let name = truncated(ui, &shown, if row.is_me { bold(13.0) } else { regular(13.0) }, c.text, cols.name);
    let has_tag = !pl.tag_line.is_empty() && !pl.game_name.is_empty();
    let name_rect = put(ui, xs.name, if has_tag { l1 } else { cy }, name);
    if has_tag {
        let tag = truncated(ui, &format!("#{}", pl.tag_line), regular(11.0), c.text3, cols.name);
        put(ui, xs.name, l2, tag);
    }
    let clickable = !row.is_me && !pl.puuid.is_empty() && pl.puuid != history::EMPTY_PUUID;
    if clickable {
        let r = ui.interact(name_rect.expand(2.0), id.with("name"), Sense::click());
        if r.hovered() {
            ui.painter().hline(name_rect.x_range(), name_rect.bottom() - 1.0, Stroke::new(1.0_f32, c.text2));
        }
        if r.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(tr("Open match history")).clicked() {
            *open = Some(OpenPlayer { puuid: pl.puuid.clone(), label: riot_id });
        }
    }

    // KDA.
    let painter = ui.painter();
    let r1 = painter.text(pos2(xs.kda, l1), Align2::LEFT_CENTER, format!("{} / {} / {}", pl.kills, pl.deaths, pl.assists), bold(13.0), c.text);
    let r2 = painter.text(pos2(xs.kda, l2), Align2::LEFT_CENTER, format!("{:.2} KDA", pl.kda), regular(11.0), c.text3);
    tip(ui, r1.union(r2), id.with("kda"), trf("{kda} KDA · {kp}% KP", &[("kda", &format!("{:.2}", pl.kda)), ("kp", &format!("{:.0}", pl.kill_participation * 100.0))]));

    // Damage dealt and taken: the value, its share of the team, and a bar
    // scaled to the highest value of the game.
    bar(ui, xs.damage, (l1, l2), pl.damage_to_champions, row.team_dmg, row.max.0, side_color(row.key), id.with("dmg"));
    if let Some(x) = xs.taken {
        bar(ui, x, (l1, l2), pl.damage_taken, row.team_taken, row.max.1, c.text2, id.with("taken"));
    }

    // Right-aligned numbers.
    let painter = ui.painter();
    let number = |x: f32, top: String, bottom: Option<String>| {
        painter.text(pos2(x, l1), Align2::RIGHT_CENTER, top, regular(13.0), c.text);
        if let Some(b) = bottom {
            painter.text(pos2(x, l2), Align2::RIGHT_CENTER, b, regular(11.0), c.text3);
        }
    };
    if let Some(x) = xs.gold_right {
        number(x, fmt_k(pl.gold_earned), Some(format!("{:.0}/min", pl.gold_earned as f64 / row.minutes)));
    }
    if let Some(x) = xs.cs_right {
        number(x, pl.cs.to_string(), Some(format!("{:.1}/min", pl.cs as f64 / row.minutes)));
    }
    if let Some(x) = xs.vision_right {
        number(x, pl.vision_score.to_string(), Some(format!("{:.1}/min", pl.vision_score as f64 / row.minutes)));
    }

    items(ui, xs.items, cy, cols.item, &pl.items, id);
}

/// Value over a thin bar: `value` on the first line with its share of
/// `team` at the right, the bar (`value / max`) on the second line.
#[allow(clippy::too_many_arguments)]
fn bar(ui: &Ui, x: f32, lines: (f32, f32), value: i64, team: i64, max: i64, color: Color32, id: egui::Id) {
    let c = p();
    let painter = ui.painter();
    painter.text(pos2(x, lines.0), Align2::LEFT_CENTER, fmt_k(value), regular(13.0), c.text);
    if team > 0 {
        painter.text(pos2(x + BAR_W, lines.0), Align2::RIGHT_CENTER, format!("{:.0}%", value as f64 / team as f64 * 100.0), regular(11.0), c.text3);
    }
    let track = Rect::from_min_size(pos2(x, lines.1 - 2.0), vec2(BAR_W, 4.0));
    painter.rect_filled(track, Rounding::same(2.0), c.text.gamma_multiply(0.09));
    let frac = (value as f32 / max.max(1) as f32).clamp(0.0, 1.0);
    if frac > 0.0 {
        painter.rect_filled(Rect::from_min_size(track.min, vec2((BAR_W * frac).max(4.0), 4.0)), Rounding::same(2.0), color);
    }
    let area = Rect::from_min_max(pos2(x, lines.0 - 8.0), pos2(x + BAR_W, lines.1 + 6.0));
    tip(ui, area, id, value.to_string());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn team_names() {
        assert_eq!(team_name("TEAM-200"), "Red team");
        assert_eq!(team_name("CHERRY-3"), "Team 3");
    }

    #[test]
    fn columns_fit_the_width() {
        // Wide: everything shown, the name takes the rest.
        let wide = Cols::fit(1000.0);
        assert!(wide.loadout && wide.taken && wide.gold && wide.cs && wide.vision);
        assert_eq!(wide.item, 24.0);
        assert!((wide.fixed() + wide.name - 1000.0).abs() < 0.01);
        // Narrower: vision goes first, the name keeps its room.
        let mid = Cols::fit(wide.fixed() + NAME_MIN - 1.0);
        assert!(!mid.vision && mid.taken);
        assert!(mid.name >= NAME_MIN);
        // Very narrow: only the essentials are left.
        let small = Cols::fit(420.0);
        assert!(!small.vision && !small.taken && !small.loadout && !small.cs && !small.gold);
        assert!(small.name >= 70.0);
    }

    #[test]
    fn columns_follow_each_other() {
        let c = Cols::fit(1000.0);
        let x = c.xs(0.0);
        assert!(x.champ < x.loadout.unwrap() && x.loadout.unwrap() < x.name);
        assert!(x.name + c.name < x.kda && x.kda < x.damage && x.damage < x.taken.unwrap());
        assert!(x.gold_right.unwrap() < x.cs_right.unwrap() && x.cs_right.unwrap() < x.vision_right.unwrap());
        // The item strip ends on the right padding.
        assert!((x.items + c.items_width() + PAD - 1000.0).abs() < 0.01);
    }
}
