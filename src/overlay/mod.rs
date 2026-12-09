//! In-game overlay (League of Legends): building respawn timers laid over
//! the minimap, and a panel of the enemy summoner spells, styled like the
//! game's own interface.
//!
//! Two Win32 layered windows with per-pixel transparency (anti-aliased GDI+
//! drawing, see `gfx`), always on top, run by their own thread: the main
//! (egui) window is hidden during games and stops painting, so the overlay
//! cannot depend on it.
//! - Minimap: click-through (`WS_EX_TRANSPARENT`), aligned on the game's
//!   minimap according to the game config (`lol_config`).
//! - Spell panel: clickable but never takes focus (`WS_EX_NOACTIVATE`), so
//!   the game keeps the keyboard. It is moved by dragging its header; the
//!   S/M/L button changes the size of the whole overlay.
//!
//! Enemy spell timers start when their icon is clicked, or on their own when
//! an ally calls them out in chat (read on screen by `chat`).
//!
//! The file is split in two halves: platform-independent logic that turns
//! the game state into a [`Scene`] (tested at the bottom), and the `win`
//! module that owns the windows and paints the scene.
//!
//! The game must run in "borderless windowed" mode: in exclusive fullscreen
//! no window can be shown on top of it.

pub mod icons;
pub mod timers;
#[cfg(windows)]
mod gfx;
#[cfg(windows)]
pub mod chat;

use crate::i18n::{self, trk};
use crate::lol::{LivePlayer, LiveSnapshot};
use crate::recorder::Shared;
use crate::settings::Settings;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use timers::{Lane, Obj, PingKind, Spell};

/// Deadline of the placement preview requested from the settings page.
static PREVIEW_UNTIL: Mutex<Option<Instant>> = Mutex::new(None);
/// Actions received by the panel's window procedure, handled on the next step.
static INPUT: Mutex<Vec<Input>> = Mutex::new(Vec::new());
/// What is on screen, read by the window procedure for hit-testing.
static SCENE: Mutex<Option<Scene>> = Mutex::new(None);
/// Latest state of the chat read on screen (wrapped messages re-joined), not
/// processed yet. Written by the chat thread, taken by the overlay thread.
pub static CHAT_LINES: Mutex<Option<Vec<String>>> = Mutex::new(None);

/// A user action on the panel, queued from the window procedure.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Input {
    /// Click on an enemy row (row index, spell slot, right button?): on a
    /// spell icon (slot), or a right-click anywhere on the row (Cosmic Insight).
    Row(usize, Option<usize>, bool),
    /// S/M/L button.
    CycleSize,
    /// Panel dropped at this position (screen coordinates).
    Moved(i32, i32),
}

/// Queues an action for the overlay thread.
fn push_input(i: Input) {
    if let Ok(mut v) = INPUT.lock() {
        v.push(i);
    }
}

/// Shows the overlay for 15 s with sample values, so the user can place it.
pub fn preview() {
    if let Ok(mut p) = PREVIEW_UNTIL.lock() {
        *p = Some(Instant::now() + Duration::from_secs(15));
    }
}

/// Whether the placement preview is currently being shown.
fn previewing() -> bool {
    PREVIEW_UNTIL.lock().ok().and_then(|p| *p).is_some_and(|t| Instant::now() < t)
}

/// The settings the overlay cares about.
#[derive(Clone, PartialEq, Debug)]
struct Cfg {
    /// Master switch of the overlay.
    enabled: bool,
    /// Building timers on the minimap.
    objectives: bool,
    /// Enemy spell panel (the setting is named "flash" for historical reasons).
    flash: bool,
    /// Spell panel only while Tab is held.
    tab_only: bool,
}

impl Cfg {
    /// Extracts the overlay settings from the app settings.
    fn from(s: &Settings) -> Self {
        Self { enabled: s.overlay_enabled, objectives: s.overlay_objectives, flash: s.overlay_flash, tab_only: s.overlay_flash_tab_only }
    }
}

/// Scale factors of the small / medium / large sizes.
pub const SIZES: [f32; 3] = [0.8, 1.0, 1.3];
/// Letter shown on the size button for each entry of `SIZES`.
const SIZE_NAMES: [&str; 3] = [trk("S"), trk("M"), trk("L")];

/// Position and size chosen in game, kept in `overlay.json`. The field names
/// are that file's JSON keys: data, never rename them.
#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default)]
struct Layout {
    /// Top-left corner of the panel, in % of the game window (x).
    panel_x_pct: f32,
    /// Top-left corner of the panel, in % of the game window (y).
    panel_y_pct: f32,
    /// Index into `SIZES`.
    size: usize,
}

impl Default for Layout {
    /// Left edge, a little above mid-height, medium size.
    fn default() -> Self {
        Self { panel_x_pct: 1.0, panel_y_pct: 30.0, size: 1 }
    }
}

impl Layout {
    /// Scale factor of the chosen size (out-of-range indices are clamped).
    fn scale(&self) -> f32 {
        SIZES[self.size.min(SIZES.len() - 1)]
    }

    /// `overlay.json`, next to the capture log in the app's data folder.
    fn path() -> std::path::PathBuf {
        crate::paths::get().capture_log.with_file_name("overlay.json")
    }

    /// Reads the saved layout; defaults if missing or unreadable.
    fn load() -> Self {
        std::fs::read_to_string(Self::path()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
    }

    /// Writes the layout. Best effort: a failure only loses the placement.
    fn save(&self) {
        if let Ok(s) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write(Self::path(), s);
        }
    }
}

/// Interface scale: chosen size × resolution (the panel is designed for 1080p).
fn ui_scale(layout: &Layout, game: Area) -> f32 {
    layout.scale() * (game.h as f32 / 1080.0).clamp(0.7, 2.5)
}

/// An area on screen (x, y, width, height), in physical pixels.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Area {
    /// Left edge.
    pub x: i32,
    /// Top edge.
    pub y: i32,
    /// Width.
    pub w: i32,
    /// Height.
    pub h: i32,
}

/// A timer label drawn on the minimap.
#[derive(Clone, PartialEq, Debug)]
pub struct Label {
    /// Centre of the text, relative to the minimap (x).
    pub x: i32,
    /// Centre of the text, relative to the minimap (y).
    pub y: i32,
    /// Timer text, e.g. "4:12" or "1:48 · 2:05".
    pub text: String,
    /// Less than 30 s left: highlighted.
    pub soon: bool,
}

/// Contents of the minimap window.
#[derive(Clone, PartialEq, Debug)]
pub struct MinimapScene {
    /// Where the game's minimap is on screen.
    pub area: Area,
    /// Timer labels to draw.
    pub labels: Vec<Label>,
    /// Visible frame (preview) to check the alignment.
    pub outline: bool,
    /// User-chosen size factor (text size).
    pub scale: f32,
}

/// Cell of one summoner spell in a panel row.
#[derive(Clone, PartialEq, Debug)]
pub struct SpellCell {
    /// Image name (`icons`).
    pub icon: String,
    /// Tracked spell (clickable); Smite and others: icon only.
    pub tracked: bool,
    /// Time it comes back, in game time ("19:32"); empty if available.
    pub right: String,
    /// Whether the spell is on cooldown.
    pub down: bool,
    /// Share of the cooldown remaining, from 1 (just used) down to 0.
    pub progress: f32,
}

/// A row of the panel: one enemy, or an information message.
#[derive(Clone, PartialEq, Debug)]
pub struct PanelRow {
    /// Enemy champion (key of the timers), empty for an info row.
    pub key: String,
    /// Data Dragon id of the portrait.
    pub champ_id: String,
    /// "MID"; empty when the game has no roles.
    pub role: String,
    /// Text of the row: champion name, or the message of an info row.
    pub name: String,
    /// Has Ionian Boots of Lucidity.
    pub ionian: bool,
    /// Has (or is assumed to have) Cosmic Insight.
    pub cosmic: bool,
    /// Their two spells, in game order.
    pub spells: Vec<SpellCell>,
}

impl PanelRow {
    /// Whether at least one of the enemy's spells is on cooldown.
    fn down(&self) -> bool {
        self.spells.iter().any(|c| c.down)
    }
}

/// Contents of the spell panel window.
#[derive(Clone, PartialEq, Debug)]
pub struct Panel {
    /// Left edge on screen.
    pub x: i32,
    /// Top edge on screen.
    pub y: i32,
    /// Interface scale (see `ui_scale`).
    pub scale: f32,
    /// Letter on the size button.
    pub size_name: &'static str,
    /// Rows, top to bottom.
    pub rows: Vec<PanelRow>,
}

/// Panel width at scale 1 (1080p, medium size). All the constants below are
/// in the same unit.
pub const PANEL_W: i32 = 270;
/// Width of each of the two spell cells, at the right of every row.
pub const CELL_W: i32 = 48;
/// Gap between the last spell cell and the panel's right edge.
pub const CELLS_RIGHT: i32 = 8;
/// Height of the header (title and size button).
pub const HEADER_H: i32 = 30;
/// Height of an enemy row.
pub const ROW_H: i32 = 44;
/// Height of an info row.
pub const INFO_ROW_H: i32 = 30;
/// Padding under the last row.
pub const PANEL_PAD: i32 = 6;
/// Width of the S/M/L button zone, at the right of the header.
pub const SIZE_BTN_W: i32 = 40;

/// Scales a design-unit length to pixels.
fn px(v: i32, scale: f32) -> i32 {
    (v as f32 * scale).round() as i32
}

/// Height in pixels of an enemy row or an info row.
fn row_h(info: bool, scale: f32) -> i32 {
    px(if info { INFO_ROW_H } else { ROW_H }, scale)
}

/// Left edge of the cell of spell `slot` (0 or 1), at scale 1.
fn cell_x(slot: usize) -> i32 {
    PANEL_W - CELLS_RIGHT - (2 - slot.min(1) as i32) * CELL_W
}

impl Panel {
    /// Width in pixels.
    pub fn width(&self) -> i32 {
        px(PANEL_W, self.scale)
    }

    /// Height in pixels: header, rows, bottom padding.
    pub fn height(&self) -> i32 {
        let rows: i32 = self.rows.iter().map(|r| row_h(r.key.is_empty(), self.scale)).sum();
        px(HEADER_H, self.scale) + rows + px(PANEL_PAD, self.scale)
    }
}

/// Part of the panel under the mouse (coordinates relative to the panel).
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Hit {
    /// Header: drag handle.
    Drag,
    /// The S/M/L button.
    SizeButton,
    /// Icon of a tracked spell: (row, slot).
    Spell(usize, usize),
    /// Elsewhere on a row (including an untracked spell).
    Row(usize),
    /// Outside everything.
    Nothing,
}

/// Finds what lies at (x, y) in the panel. Pure geometry, shared by the
/// window procedure and the tests so both agree with the drawing code.
pub fn hit_test(p: &Panel, x: i32, y: i32) -> Hit {
    let header = px(HEADER_H, p.scale);
    if y < header {
        return if x >= px(PANEL_W - SIZE_BTN_W, p.scale) { Hit::SizeButton } else { Hit::Drag };
    }
    let mut top = header;
    for (i, r) in p.rows.iter().enumerate() {
        let h = row_h(r.key.is_empty(), p.scale);
        if y < top + h {
            let slot = (0..r.spells.len().min(2)).find(|&s| x >= px(cell_x(s), p.scale) && x < px(cell_x(s) + CELL_W, p.scale));
            return match slot {
                Some(s) if r.spells[s].tracked => Hit::Spell(i, s),
                _ => Hit::Row(i),
            };
        }
        top += h;
    }
    Hit::Nothing
}

/// Everything the overlay shows at one instant. Comparing two scenes tells
/// whether anything needs repainting.
#[derive(Clone, PartialEq, Debug)]
pub struct Scene {
    /// Minimap window contents, `None` to hide it.
    pub minimap: Option<MinimapScene>,
    /// Spell panel contents, `None` to hide it.
    pub panel: Option<Panel>,
    /// Number of images downloaded so far: forces a repaint when a portrait arrives.
    pub icons: u32,
}

/// Timer of a spell used by an enemy.
#[derive(Clone, Copy, Debug, Default)]
struct SpellState {
    /// Game time at which it comes back, `None` if available.
    back_at: Option<f64>,
    /// Full length of the running cooldown (for the gauge).
    total: f64,
    /// Cooldown given by the game or by a player: not recomputed if the rune changes.
    exact: bool,
}

/// Enemy spell timers of the current game.
#[derive(Default)]
struct Tracker {
    /// One timer per (champion, spell).
    spells: HashMap<(String, Spell), SpellState>,
    /// Cosmic Insight per champion, corrected by right-click; otherwise
    /// assumed from the Inspiration rune tree.
    cosmic: HashMap<String, bool>,
    /// Messages without a timestamp already handled (normalised text → game
    /// time): reopening the chat shows them again.
    chat_seen: HashMap<String, f64>,
}

impl Tracker {
    /// Whether `p` is considered to have Cosmic Insight.
    fn cosmic(&self, p: &LivePlayer) -> bool {
        self.cosmic.get(&p.champion).copied().unwrap_or(p.inspiration)
    }

    /// Cooldown of `p`'s spell if used at game time `used_at`.
    fn cooldown(&self, p: &LivePlayer, spell: Spell, used_at: f64) -> f64 {
        timers::spell_cooldown(spell.base_cooldown(used_at, p.level), p.ionian, self.cosmic(p))
    }

    /// Whether the spell is currently on cooldown.
    fn running(&self, champion: &str, spell: Spell, now: f64) -> bool {
        self.spells.get(&(champion.to_string(), spell)).is_some_and(|s| s.back_at.is_some_and(|t| t > now))
    }

    /// Starts the timer of a spell used at `used_at`.
    fn start(&mut self, p: &LivePlayer, spell: Spell, used_at: f64) {
        let total = self.cooldown(p, spell, used_at);
        self.spells.insert((p.champion.clone(), spell), SpellState { back_at: Some(used_at + total), total, exact: false });
    }
}

/// Tracked spells of a player: (slot, spell).
fn tracked_spells(p: &LivePlayer) -> Vec<(usize, Spell)> {
    p.spells.iter().take(2).enumerate().filter_map(|(slot, s)| Spell::from_key(&s.key).map(|sp| (slot, sp))).collect()
}

/// Sort key putting enemies in the usual top → support order (role names
/// are API values: data). Unknown roles go last.
fn role_order(p: &LivePlayer) -> usize {
    ["TOP", "JUNGLE", "MIDDLE", "BOTTOM", "UTILITY"].iter().position(|r| *r == p.position).unwrap_or(5)
}

/// Non-clickable row (a message): empty key.
fn info_row(text: &str) -> PanelRow {
    PanelRow {
        key: String::new(),
        champ_id: String::new(),
        role: String::new(),
        name: text.into(),
        ionian: false,
        cosmic: false,
        spells: Vec::new(),
    }
}

/// Cell of a spell, from its timer.
fn spell_cell(spell: Spell, st: Option<&SpellState>, now: f64) -> SpellCell {
    let st = st.copied().unwrap_or_default();
    // Seconds left, `None` when available or already back.
    let left = st.back_at.map(|t| t - now).filter(|r| *r > 0.0);
    SpellCell {
        icon: spell.icon().into(),
        tracked: true,
        right: st.back_at.filter(|_| left.is_some()).map(timers::fmt_clock).unwrap_or_default(),
        down: left.is_some(),
        progress: left.map(|l| (l / st.total.max(1.0)) as f32).unwrap_or(0.0).clamp(0.0, 1.0),
    }
}

/// Rows of the panel: one enemy per row with their two spells, or a message
/// when there is no enemy (Practice Tool) to show that the overlay is running.
fn spell_rows(snap: &LiveSnapshot, tr: &Tracker, now: f64) -> Vec<PanelRow> {
    let mut enemies: Vec<&LivePlayer> = snap.enemies().collect();
    enemies.sort_by_key(|p| role_order(p));
    if enemies.is_empty() {
        return vec![info_row(i18n::tr("No enemies in the game"))];
    }
    enemies
        .into_iter()
        .map(|p| PanelRow {
            key: p.champion.clone(),
            champ_id: p.champ_id.clone(),
            role: timers::role_short(&p.position).map(|r| r.to_uppercase()).unwrap_or_default(),
            name: p.champion.clone(),
            ionian: p.ionian,
            cosmic: tr.cosmic(p),
            spells: p
                .spells
                .iter()
                .take(2)
                .map(|s| match Spell::from_key(&s.key) {
                    Some(sp) => spell_cell(sp, tr.spells.get(&(p.champion.clone(), sp)), now),
                    // Untracked spell (Smite…): show its icon, greyed out.
                    None => SpellCell { icon: format!("spell-{}", s.key), tracked: false, right: String::new(), down: false, progress: 0.0 },
                })
                .collect(),
        })
        .collect()
}

/// The game's minimap as set in its options.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct MinimapHud {
    /// `MinimapScale` from the game config.
    pub scale: f32,
    /// `FlipMiniMap`: minimap on the left.
    pub flip: bool,
    /// `ChatScale`: chat size, in %.
    pub chat: f32,
}

/// Side of the minimap as a fraction of the game's height, from `MinimapScale`.
/// Measured: 2.34 → 462 px at 1440p (32.1 %).
fn minimap_frac(scale: f32) -> f32 {
    // Linear fit through the origin; BASE is kept as an explicit term in
    // case more measurements show an offset.
    const BASE: f32 = 0.0;
    const PER_SCALE: f32 = 0.321 / 2.34;
    (BASE + PER_SCALE * scale).clamp(0.05, 0.6)
}

/// Horizontal margin between the minimap and the screen corner, as a
/// fraction of the game's height (measured at 1440p).
const MINIMAP_MARGIN_X: f32 = 10.0 / 1440.0;
/// Vertical margin, same unit.
const MINIMAP_MARGIN_Y: f32 = 21.0 / 1440.0;

/// The game's default values, used when its config cannot be read.
const FALLBACK_HUD: MinimapHud = MinimapHud { scale: 1.0, flip: false, chat: 100.0 };

/// Where the game's minimap is on screen.
fn minimap_area(hud: MinimapHud, game: Area) -> Area {
    let h = game.h as f32;
    let size = (h * minimap_frac(hud.scale)).round().max(40.0) as i32;
    let mx = (h * MINIMAP_MARGIN_X).round() as i32;
    let my = (h * MINIMAP_MARGIN_Y).round() as i32;
    let x = if hud.flip { game.x + mx } else { game.x + game.w - size - mx };
    Area { x, y: game.y + game.h - size - my, w: size, h: size }
}

/// Chat area (bottom left), where the pings are read.
/// Measured with `ChatScale` = 100; the chat grows upwards and to the right.
pub fn chat_area(game: Area, chat_scale: f32) -> Area {
    let h = game.h as f32;
    let k = (chat_scale / 100.0).clamp(0.5, 2.0);
    let bottom = h * 0.86;
    let height = h * 0.31 * k;
    Area { x: game.x, y: game.y + (bottom - height).max(0.0) as i32, w: (h * 0.42 * k) as i32, h: height as i32 }
}

/// Label for a building, placed at its position on the minimap.
fn label_at(area: Area, obj: Obj, text: String, soon: bool) -> Label {
    let (fx, fy) = obj.map_pos();
    Label { x: (fx * area.w as f32) as i32, y: (fy * area.h as f32) as i32, text, soon }
}

/// One label per building slot with a running respawn timer.
fn objective_labels(snap: &LiveSnapshot, area: Area, now: f64) -> Vec<Label> {
    timers::objective_timers(&snap.events, now)
        .into_iter()
        .map(|t| {
            // Both Nexus turrets share a label: "1:48 · 2:05".
            let text = t.at.iter().map(|at| timers::fmt_clock(at - now)).collect::<Vec<_>>().join(" · ");
            let soon = t.at.first().is_some_and(|at| at - now < 30.0);
            label_at(area, t.obj, text, soon)
        })
        .collect()
}

/// Builds the panel at the saved position, converted from % to pixels.
fn panel_at(layout: &Layout, game: Area, rows: Vec<PanelRow>) -> Panel {
    let scale = ui_scale(layout, game);
    let mut p = Panel { x: 0, y: 0, scale, size_name: SIZE_NAMES[layout.size.min(2)], rows };
    let x = game.x + (game.w as f32 * layout.panel_x_pct / 100.0) as i32;
    let y = game.y + (game.h as f32 * layout.panel_y_pct / 100.0) as i32;
    // Always entirely inside the game window.
    p.x = x.clamp(game.x, (game.x + game.w - p.width()).max(game.x));
    p.y = y.clamp(game.y, (game.y + game.h - p.height()).max(game.y));
    p
}

/// Sample scene for the placement preview: plausible timers and enemies.
/// Champion names, roles and clock values are sample data.
fn preview_scene(layout: &Layout, hud: MinimapHud, game: Area) -> Scene {
    let area = minimap_area(hud, game);
    let labels = vec![
        label_at(area, Obj::Inhib { blue: false, lane: Lane::Mid }, "4:12".into(), false),
        label_at(area, Obj::Inhib { blue: false, lane: Lane::Bot }, "0:21".into(), true),
        label_at(area, Obj::NexusTurret { blue: false }, "1:48 · 2:05".into(), false),
    ];
    // (spell, come-back time, share remaining); empty time = available.
    let cell = |spell: Spell, right: &str, progress: f32| SpellCell {
        icon: spell.icon().into(),
        tracked: true,
        right: right.into(),
        down: !right.is_empty(),
        progress,
    };
    let row = |role: &str, id: &str, name: &str, ionian, cosmic, spells: Vec<SpellCell>| PanelRow {
        key: name.into(),
        champ_id: id.into(),
        role: role.into(),
        name: name.into(),
        ionian,
        cosmic,
        spells,
    };
    let smite = SpellCell { icon: "spell-SummonerSmite".into(), tracked: false, right: String::new(), down: false, progress: 0.0 };
    let rows = vec![
        row("TOP", "Garen", "Garen", false, false, vec![cell(Spell::Flash, "", 0.0), cell(Spell::Teleport, "16:05", 0.85)]),
        row("JGL", "LeeSin", "Lee Sin", false, true, vec![cell(Spell::Flash, "", 0.0), smite]),
        row("MID", "Ahri", "Ahri", true, false, vec![cell(Spell::Flash, "14:32", 0.7), cell(Spell::Ignite, "", 0.0)]),
        row("ADC", "Jinx", "Jinx", false, false, vec![cell(Spell::Flash, "", 0.0), cell(Spell::Heal, "", 0.0)]),
        row("SUPP", "Thresh", "Thresh", false, true, vec![cell(Spell::Flash, "12:08", 0.19), cell(Spell::Ignite, "13:40", 0.6)]),
    ];
    Scene {
        minimap: Some(MinimapScene { area, labels, outline: true, scale: layout.scale() }),
        panel: Some(panel_at(layout, game, rows)),
        icons: icons::generation(),
    }
}

/// Scene for the running game, according to which parts are enabled.
fn game_scene(cfg: &Cfg, layout: &Layout, hud: MinimapHud, game: Area, snap: &LiveSnapshot, tr: &Tracker) -> Scene {
    let now = snap.now();
    let minimap = cfg.objectives.then(|| {
        let area = minimap_area(hud, game);
        MinimapScene { area, labels: objective_labels(snap, area, now), outline: false, scale: layout.scale() }
    });
    let panel = cfg.flash.then(|| panel_at(layout, game, spell_rows(snap, tr, now)));
    Scene { minimap, panel, icons: icons::generation() }
}

/// Click on a panel row. Left on an icon: the spell was used just now (or the
/// timer is cancelled if it was already running). Right: toggles Cosmic
/// Insight, which recomputes this enemy's running timers.
fn handle_click(snap: &LiveSnapshot, rows: &[PanelRow], tr: &mut Tracker, row: usize, slot: Option<usize>, right: bool) {
    let Some(r) = rows.get(row) else { return };
    let Some(p) = snap.enemies().find(|p| p.champion == r.key) else { return };
    let now = snap.now();
    if right {
        let cosmic = !tr.cosmic(p);
        tr.cosmic.insert(p.champion.clone(), cosmic);
        // Recompute from the moment each spell was used. Timers given
        // exactly by the game or a player are left alone.
        for (_, spell) in tracked_spells(p) {
            let key = (p.champion.clone(), spell);
            let Some(st) = tr.spells.get(&key).copied() else { continue };
            let Some(back) = st.back_at.filter(|t| *t > now && !st.exact) else { continue };
            let used = back - st.total;
            let total = tr.cooldown(p, spell, used);
            tr.spells.insert(key, SpellState { back_at: Some(used + total), total, exact: false });
        }
        return;
    }
    let Some(spell) = slot.and_then(|s| tracked_spells(p).into_iter().find(|(i, _)| *i == s)).map(|(_, sp)| sp) else { return };
    if tr.running(&p.champion, spell, now) {
        tr.spells.remove(&(p.champion.clone(), spell));
        return;
    }
    tr.start(p, spell, now);
}

/// Lines that appeared in the chat since the previous read (a repeated line
/// counts as many times as it appears in addition).
fn fresh_lines(prev: &[String], current: &[String]) -> Vec<String> {
    // Multiset difference on normalised text: OCR spacing jitter between two
    // reads must not make an old line look new.
    let mut left: HashMap<String, usize> = HashMap::new();
    for l in prev {
        *left.entry(timers::normalize(l)).or_default() += 1;
    }
    current
        .iter()
        .filter(|l| match left.get_mut(&timers::normalize(l)) {
            Some(n) if *n > 0 => {
                *n -= 1;
                false
            }
            _ => true,
        })
        .cloned()
        .collect()
}

/// Chat messages about enemy spells. The same spell is often called out
/// several times: only the first message counts while the timer is running.
/// Returns one log line per message read (`chat.log`).
fn apply_chat(snap: &LiveSnapshot, tr: &mut Tracker, lines: &[String]) -> Vec<String> {
    let enemies: Vec<&LivePlayer> = snap.enemies().collect();
    // Each enemy is matched by its name in the game's language or in English,
    // and each spell likewise.
    let words: Vec<timers::EnemyWords> = enemies
        .iter()
        .map(|p| timers::EnemyWords {
            names: vec![p.local_name.clone(), p.champion.clone()],
            spells: tracked_spells(p).into_iter().map(|(slot, sp)| (slot, vec![p.spells[slot].name.clone(), sp.english_name().to_string()])).collect(),
        })
        .collect();
    let now = snap.now();
    let mut log = Vec::new();
    for line in lines {
        let Some(ping) = timers::parse_spell_ping(line, &words) else {
            // Not a spell ping: logged with a bare "·" marker.
            log.push(format!("{line}  ·"));
            continue;
        };
        let p = enemies[ping.enemy];
        let Some(spell) = Spell::from_key(&p.spells[ping.slot].key) else { continue };
        let what = format!("{} {}", p.champion, spell.english_name());
        let mut note = |s: String| log.push(format!("{line}  →  {what}: {s}"));
        // No timestamps in chat: the message has just appeared, unless it was
        // already read (chat reopened).
        if ping.said_at.is_none() {
            let key = timers::normalize(line);
            if tr.chat_seen.get(&key).is_some_and(|t| now - t < timers::MAX_COOLDOWN) {
                note("already read".into());
                continue;
            }
            tr.chat_seen.insert(key, now);
        }
        let said = ping.said_at.unwrap_or(now);
        // Message from another game, or misread: time in the future.
        if said > now + 5.0 {
            note("time in the future, ignored".into());
            continue;
        }
        let key = (p.champion.clone(), spell);
        let (back, total, exact) = match ping.kind {
            PingKind::Ready => {
                tr.spells.remove(&key);
                note("ready".into());
                continue;
            }
            _ if tr.running(&p.champion, spell, now) => {
                note("already running, ignored".into());
                continue;
            }
            PingKind::Used => {
                let cd = tr.cooldown(p, spell, said);
                (said + cd, cd, false)
            }
            // Exact values from the game or a player. The gauge's total is at
            // least the remaining time so that it never starts above 100 %.
            PingKind::Remaining(r) => (said + r, tr.cooldown(p, spell, said).max(r), true),
            PingKind::BackAt(t) => (t, tr.cooldown(p, spell, said).max(t - said), true),
        };
        if back <= now {
            note(format!("already back at {}, ignored", timers::fmt_clock(back)));
            continue;
        }
        tr.spells.insert(key, SpellState { back_at: Some(back), total, exact });
        note(format!("back at {}", timers::fmt_clock(back)));
    }
    log
}

/// Timers that have run out: reset to "available".
fn take_returned(tr: &mut Tracker, now: f64) {
    tr.spells.retain(|_, st| st.back_at.is_some_and(|t| t > now));
}

/// Position of the panel dropped at screen (x, y), in % of the game window.
fn moved_layout(layout: Layout, game: Area, x: i32, y: i32) -> Layout {
    let pct = |v: i32, origin: i32, len: i32| ((v - origin) as f32 * 100.0 / len.max(1) as f32).clamp(0.0, 100.0);
    Layout { panel_x_pct: pct(x, game.x, game.w), panel_y_pct: pct(y, game.y, game.h), ..layout }
}

/// Starts the overlay threads. They do nothing until LoL is running.
pub fn spawn(shared: Shared) {
    #[cfg(windows)]
    {
        chat::spawn(shared.clone());
        std::thread::spawn(move || win::run(shared));
    }
    #[cfg(not(windows))]
    let _ = shared;
}

/// Minimap according to the game config (re-read for each game).
fn read_hud() -> MinimapHud {
    crate::lol_config::read().map(|h| MinimapHud { scale: h.minimap_scale, flip: h.flip, chat: h.chat_scale }).unwrap_or(FALLBACK_HUD)
}

/// State of the overlay loop. One `step`: read the state, handle the
/// actions, compute the scene to show.
struct Driver {
    /// Last settings read (kept when the settings lock is busy).
    cfg: Option<Cfg>,
    /// Panel position and size.
    layout: Layout,
    /// Game HUD settings, read once per game.
    hud: Option<MinimapHud>,
    /// Enemy spell timers.
    tracker: Tracker,
    /// Last chat state processed.
    prev_chat: Vec<String>,
    /// Lines written to `chat.log` for this game.
    chat_logged: usize,
    /// Game time at the previous step, to detect a new game.
    last_time: f64,
    /// Last known game area (to convert moves to %).
    last_game: Option<Area>,
    /// Rows currently shown, so a click's row index can be resolved.
    rows: Vec<PanelRow>,
    /// Chat area to read (game in progress and visible).
    chat_area: Option<Area>,
}

/// Maximum number of `chat.log` lines per game.
const CHAT_LOG_MAX: usize = 300;

impl Driver {
    /// Fresh state, with the layout loaded from disk.
    fn new() -> Self {
        Self {
            cfg: None,
            layout: Layout::load(),
            hud: None,
            tracker: Tracker::default(),
            prev_chat: Vec::new(),
            chat_logged: 0,
            last_time: 0.0,
            last_game: None,
            rows: Vec::new(),
            chat_area: None,
        }
    }

    /// Forgets everything tied to the previous game.
    fn new_game(&mut self) {
        self.tracker = Tracker::default();
        self.prev_chat.clear();
        self.chat_logged = 0;
    }

    /// `game`: area of the game on screen, `None` if the game is not visible.
    /// `screen` is the fallback area for the preview; `tab` tells whether Tab
    /// is held. Returns the scene to show, `None` to hide everything.
    fn step(&mut self, shared: &Shared, game: Option<Area>, screen: Area, tab: bool) -> Option<Scene> {
        // Settings: keep the last known ones if the lock is busy.
        if let Ok(r) = shared.try_lock() {
            self.cfg = Some(Cfg::from(&r.settings));
        }
        let cfg = self.cfg.clone()?;
        // Drain the queues even when nothing will be shown, so stale clicks
        // and chat lines do not pile up.
        let inputs: Vec<Input> = INPUT.lock().map(|mut c| std::mem::take(&mut *c)).unwrap_or_default();
        let chat: Option<Vec<String>> = CHAT_LINES.lock().ok().and_then(|mut c| c.take());
        let area = game.unwrap_or(screen);
        let mut clicks = Vec::new();
        for i in inputs {
            match i {
                Input::CycleSize => {
                    self.layout.size = (self.layout.size + 1) % SIZES.len();
                    self.layout.save();
                }
                Input::Moved(x, y) => {
                    self.layout = moved_layout(self.layout, self.last_game.unwrap_or(area), x, y);
                    self.layout.save();
                }
                Input::Row(row, slot, right) => clicks.push((row, slot, right)),
            }
        }
        self.last_game = Some(area);
        self.chat_area = None;

        if previewing() {
            let hud = *self.hud.get_or_insert_with(read_hud);
            return Some(preview_scene(&self.layout, hud, area));
        }
        let Some(snap) = crate::lol::live() else {
            self.new_game();
            self.last_time = 0.0;
            self.hud = None; // re-read at the next game
            return None;
        };
        // Game time going backwards: a new game started without the API
        // going silent in between.
        if snap.game_time + 5.0 < self.last_time {
            self.new_game();
        }
        self.last_time = snap.game_time;
        for (row, slot, right) in clicks {
            handle_click(&snap, &self.rows, &mut self.tracker, row, slot, right);
        }
        if let Some(lines) = chat {
            let fresh = fresh_lines(&self.prev_chat, &lines);
            self.prev_chat = lines;
            let log = apply_chat(&snap, &mut self.tracker, &fresh);
            // Cap the diagnostic log per game.
            for l in log.iter().take(CHAT_LOG_MAX.saturating_sub(self.chat_logged)) {
                #[cfg(windows)]
                chat::log(&format!("{} {l}", timers::fmt_clock(snap.now())));
                #[cfg(not(windows))]
                let _ = l;
            }
            self.chat_logged += log.len();
        }
        take_returned(&mut self.tracker, snap.now());
        let hud = *self.hud.get_or_insert_with(read_hud);
        self.chat_area = game.map(|g| chat_area(g, hud.chat));
        // Past this point only drawing remains: timers keep being tracked
        // above even while the overlay is switched off.
        if !cfg.enabled {
            return None;
        }
        let mut cfg = cfg;
        // Like the scoreboard: visible while Tab is held.
        cfg.flash &= !cfg.tab_only || tab;
        let scene = game_scene(&cfg, &self.layout, hud, game?, &snap, &self.tracker);
        self.rows = scene.panel.as_ref().map(|p| p.rows.clone()).unwrap_or_default();
        Some(scene)
    }
}

/// Win32 side: the two layered windows, their message loop and their drawing.
#[cfg(windows)]
mod win {
    use super::gfx::{alpha, argb, Align, Canvas, Image};
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
    use windows_sys::Win32::Graphics::Gdi::ScreenToClient;
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, ReleaseCapture, SetCapture, VK_TAB};
    use windows_sys::Win32::UI::WindowsAndMessaging::*;

    /// Handle of the minimap window (0 until created).
    static MAP: AtomicIsize = AtomicIsize::new(0);
    /// Handle of the spell panel window (0 until created).
    static PANEL: AtomicIsize = AtomicIsize::new(0);
    /// Panel being dragged: its position is no longer imposed.
    static DRAGGING: AtomicBool = AtomicBool::new(false);
    /// Offset between the mouse and the panel's corner during a drag.
    static GRAB: Mutex<(i32, i32)> = Mutex::new((0, 0));

    // Palette of the LoL interface.
    /// Panel background, top of the gradient (night blue, slightly translucent).
    const BG_TOP: u32 = argb(238, 16, 25, 38);
    /// Panel background, bottom of the gradient.
    const BG_BOTTOM: u32 = argb(238, 6, 10, 18);
    /// Main gold: title, borders.
    const GOLD: u32 = argb(255, 200, 170, 110);
    /// Dim gold: secondary borders.
    const GOLD_DIM: u32 = argb(255, 120, 90, 40);
    /// Bright gold: timers about to expire.
    const BRIGHT_GOLD: u32 = argb(255, 240, 210, 130);
    /// Main text.
    const CREAM: u32 = argb(255, 240, 230, 210);
    /// Secondary text.
    const GREY: u32 = argb(255, 160, 155, 140);
    /// Tertiary text.
    const GREY_DARK: u32 = argb(255, 100, 100, 95);
    /// Teal outline of an available spell.
    const TEAL: u32 = argb(255, 10, 200, 185);
    /// Display font (Windows font name: data).
    const FONT: &str = "Bahnschrift SemiBold";
    /// Body font (Windows font name: data).
    const FONT_BODY: &str = "Segoe UI Semibold";

    /// NUL-terminated UTF-16 copy of `s` for Win32 APIs.
    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    /// Overlay thread: creates the windows, then loops forever pumping their
    /// messages, stepping the driver and repainting when the scene changes.
    pub fn run(shared: Shared) {
        let (map, panel) = unsafe { create_windows() };
        if map.is_null() || panel.is_null() {
            return;
        }
        MAP.store(map as isize, Ordering::Relaxed);
        PANEL.store(panel as isize, Ordering::Relaxed);
        let mut driver = Driver::new();
        // Scene currently on screen, to repaint only on change.
        let mut shown: Option<Scene> = None;
        // Last status written to `overlay.log`.
        let mut last_status = String::new();
        let mut images = Images::default();
        loop {
            unsafe {
                let mut msg: MSG = std::mem::zeroed();
                while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            let in_game = crate::lol::live().is_some() || previewing();
            let scene = if in_game {
                // The overlay only shows while the game (or the overlay
                // itself) is the foreground window; the preview shows anyway.
                let gw = unsafe { game_window(map, panel) };
                let visible = gw.area.filter(|_| gw.foreground || previewing());
                let scene = driver.step(&shared, visible, unsafe { screen_area() }, tab_held());
                set_chat_area(driver.chat_area);
                // No value that changes every second in the status line:
                // one log line per real change.
                let status = status_line(&gw, &scene);
                if status != last_status && !previewing() {
                    log(&status);
                    last_status = status;
                }
                scene
            } else {
                set_chat_area(None);
                if !last_status.is_empty() {
                    log("game ended");
                    last_status.clear();
                }
                driver.step(&shared, None, unsafe { screen_area() }, false)
            };
            unsafe { apply(map, panel, &scene, shown.as_ref(), &mut images) };
            shown = scene;
            // Sleep until the next tick or the next window message.
            let wait = if DRAGGING.load(Ordering::Relaxed) {
                15
            } else if in_game {
                // Tab must bring up the panel with no visible delay.
                30
            } else {
                1000
            };
            unsafe {
                MsgWaitForMultipleObjects(0, std::ptr::null(), 0, wait, QS_ALLINPUT);
            }
        }
    }

    /// Tab held (a plain read of the keyboard state, nothing is sent to the
    /// game), or panel being dragged.
    fn tab_held() -> bool {
        DRAGGING.load(Ordering::Relaxed) || unsafe { GetAsyncKeyState(VK_TAB as i32) } < 0
    }

    /// Chat area to read, `None` out of game or when the game is hidden.
    pub static CHAT_AREA: Mutex<Option<Area>> = Mutex::new(None);

    /// Publishes the chat area for the chat thread.
    fn set_chat_area(area: Option<Area>) {
        if let Ok(mut a) = CHAT_AREA.lock() {
            *a = area;
        }
    }

    /// Registers the window class and creates the two overlay windows
    /// (minimap, panel), hidden. Returns null handles on failure.
    unsafe fn create_windows() -> (HWND, HWND) {
        let hinst = GetModuleHandleW(std::ptr::null());
        let class = wide(&format!("{}Overlay", crate::util::APP_ID));
        let wc = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(wndproc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: std::ptr::null_mut(),
            hCursor: LoadCursorW(std::ptr::null_mut(), IDC_HAND),
            hbrBackground: std::ptr::null_mut(),
            lpszMenuName: std::ptr::null(),
            lpszClassName: class.as_ptr(),
        };
        RegisterClassW(&wc);
        // Layered: per-pixel alpha. Topmost: above the borderless game.
        // Tool window: no taskbar button. No-activate: never steals focus.
        let ex = WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
        let title = [0u16];
        let make = |ex_style| {
            CreateWindowExW(
                ex_style,
                class.as_ptr(),
                title.as_ptr(),
                WS_POPUP,
                0,
                0,
                10,
                10,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                hinst,
                std::ptr::null(),
            )
        };
        // Only the minimap window lets clicks through to the game.
        (make(ex | WS_EX_TRANSPARENT), make(ex))
    }

    /// The primary screen, used as the area when the game window is unknown.
    unsafe fn screen_area() -> Area {
        Area { x: 0, y: 0, w: GetSystemMetrics(SM_CXSCREEN), h: GetSystemMetrics(SM_CYSCREEN) }
    }

    /// Search for the largest visible window of a process.
    struct Search {
        /// Process to look for.
        pid: u32,
        /// Best window found so far.
        best: HWND,
        /// Client area of `best`, in pixels².
        area: i64,
    }

    /// `EnumWindows` callback: keeps the largest visible window of the
    /// process. The game also owns small helper windows.
    unsafe extern "system" fn enum_cb(h: HWND, lp: LPARAM) -> i32 {
        let s = &mut *(lp as *mut Search);
        let mut pid = 0u32;
        GetWindowThreadProcessId(h, &mut pid);
        if pid == s.pid && IsWindowVisible(h) != 0 {
            let mut r: RECT = std::mem::zeroed();
            if GetClientRect(h, &mut r) != 0 {
                let a = (r.right - r.left) as i64 * (r.bottom - r.top) as i64;
                if a > s.area {
                    s.area = a;
                    s.best = h;
                }
            }
        }
        1
    }

    /// What the overlay knows about the game window (also written to the log).
    #[derive(Clone, PartialEq, Debug)]
    pub struct GameWindow {
        /// Process id of the game, `None` if it is not running.
        pub pid: Option<u32>,
        /// Client area on screen, `None` if unknown or not ready.
        pub area: Option<Area>,
        /// Whether the game (or the overlay) has the foreground.
        pub foreground: bool,
        /// Whether the game window is minimized.
        pub minimized: bool,
    }

    /// Game window (process "League of Legends.exe"): client area on screen,
    /// and whether it is in the foreground.
    unsafe fn game_window(map: HWND, panel: HWND) -> GameWindow {
        use windows_sys::Win32::Graphics::Gdi::ClientToScreen;
        let mut gw = GameWindow { pid: None, area: None, foreground: false, minimized: false };
        let Some(pid) = crate::games::pid_of("league of legends.exe") else { return gw };
        gw.pid = Some(pid);
        let mut s = Search { pid, best: std::ptr::null_mut(), area: 0 };
        EnumWindows(Some(enum_cb), &mut s as *mut Search as LPARAM);
        let h = s.best;
        if h.is_null() {
            return gw;
        }
        if IsIconic(h) != 0 {
            gw.minimized = true;
            return gw;
        }
        let mut r: RECT = std::mem::zeroed();
        GetClientRect(h, &mut r);
        let mut pt = POINT { x: 0, y: 0 };
        ClientToScreen(h, &mut pt);
        // Tiny window during loading: not the real area yet.
        if r.right - r.left >= 200 && r.bottom - r.top >= 200 {
            gw.area = Some(Area { x: pt.x, y: pt.y, w: r.right - r.left, h: r.bottom - r.top });
        }
        // Clicking the panel may make an overlay window the foreground
        // window: that must not hide the overlay.
        let fg = GetForegroundWindow();
        let mut fg_pid = 0u32;
        GetWindowThreadProcessId(fg, &mut fg_pid);
        gw.foreground = fg_pid == pid || fg == map || fg == panel;
        gw
    }

    /// Diagnostic log (`overlay.log`, next to the capture log): one line per
    /// state change, not per frame.
    pub fn log(line: &str) {
        use std::io::Write;
        let path = crate::paths::get().capture_log.with_file_name("overlay.log");
        // Crude rotation: start over once the file exceeds 256 KB.
        if std::fs::metadata(&path).is_ok_and(|m| m.len() > 256 * 1024) {
            let _ = std::fs::remove_file(&path);
        }
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
            let _ = writeln!(f, "{} {line}", chrono::Local::now().format("%Y-%m-%d %H:%M:%S"));
        }
    }

    /// One-line summary of the overlay's state, for the diagnostic log.
    fn status_line(gw: &GameWindow, scene: &Option<Scene>) -> String {
        let snap = crate::lol::live();
        let api = match &snap {
            Some(s) => format!(
                "API ok, team {:?}, {} players, {} enemies, {} building events",
                s.my_team,
                s.players.len(),
                s.enemies().count(),
                s.events.len()
            ),
            None => "API silent".into(),
        };
        let shown = match scene {
            Some(sc) => format!(
                "shown: minimap {:?} (timers {})",
                sc.minimap.as_ref().map(|m| m.area),
                sc.minimap.as_ref().map_or(0, |m| m.labels.len()),
            ),
            None => "nothing shown".into(),
        };
        format!(
            "game pid {:?}, window {:?}, foreground {}, minimized {} | {api} | {shown}",
            gw.pid, gw.area, gw.foreground, gw.minimized
        )
    }

    /// Decoded portraits and icons, kept for the whole session.
    #[derive(Default)]
    struct Images {
        /// Image name → decoded image; `None` while it is still downloading.
        cache: HashMap<String, Option<Image>>,
    }

    impl Images {
        /// Decoded image `name`. A missing one is retried on each call, since
        /// its download may have finished in the meantime.
        fn get(&mut self, name: &str) -> Option<&Image> {
            if !self.cache.get(name).is_some_and(|i| i.is_some()) {
                let img = icons::path(name).and_then(|p| Image::load(&p));
                self.cache.insert(name.to_string(), img);
            }
            self.cache.get(name).and_then(|i| i.as_ref())
        }
    }

    /// Brings the two windows in line with `scene`: repaint if it changed
    /// since `shown`, show or hide, and re-assert topmost.
    unsafe fn apply(map: HWND, panel: HWND, scene: &Option<Scene>, shown: Option<&Scene>, images: &mut Images) {
        let changed = scene.as_ref() != shown;
        // Publish the scene for hit-testing in the window procedure.
        if let Ok(mut s) = SCENE.lock() {
            *s = scene.clone();
        }
        match scene.as_ref().and_then(|s| s.minimap.as_ref()) {
            Some(m) => {
                if changed {
                    if let Some(c) = draw_map(m) {
                        c.present(map, m.area.x, m.area.y);
                    }
                }
                // Re-asserted every tick: the game regularly puts itself back on top.
                ShowWindow(map, SW_SHOWNOACTIVATE);
                SetWindowPos(map, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            }
            None => {
                ShowWindow(map, SW_HIDE);
            }
        }
        match scene.as_ref().and_then(|s| s.panel.as_ref()) {
            Some(p) => {
                let dragging = DRAGGING.load(Ordering::Relaxed);
                if changed {
                    if let Some(c) = draw_panel(p, images) {
                        // During a drag, the window stays where the user put it.
                        let (x, y) = if dragging { window_pos(panel) } else { (p.x, p.y) };
                        c.present(panel, x, y);
                    }
                }
                ShowWindow(panel, SW_SHOWNOACTIVATE);
                SetWindowPos(panel, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            }
            None => {
                ShowWindow(panel, SW_HIDE);
            }
        }
    }

    /// Top-left corner of a window, in screen coordinates.
    unsafe fn window_pos(h: HWND) -> (i32, i32) {
        let mut r: RECT = std::mem::zeroed();
        GetWindowRect(h, &mut r);
        (r.left, r.top)
    }

    /// Timers laid over the minimap: dark pills with a gold border.
    fn draw_map(m: &MinimapScene) -> Option<Canvas> {
        let c = Canvas::new(m.area.w, m.area.h)?;
        let (w, h) = (m.area.w as f32, m.area.h as f32);
        if m.outline {
            c.stroke_round(1.0, 1.0, w - 2.0, h - 2.0, 4.0, 2.0, GOLD);
        }
        // Text size follows the minimap size and the chosen overlay size.
        let size = (h / 300.0 * 12.5 * m.scale).clamp(10.0, 30.0);
        for l in &m.labels {
            let tw = c.measure(&l.text, FONT, size, false);
            let (bw, bh) = (tw + size * 1.1, size * 1.6);
            // Keep the pill inside the window.
            let x = (l.x as f32 - bw / 2.0).clamp(1.0, (w - bw - 1.0).max(1.0));
            let y = (l.y as f32 - bh / 2.0).clamp(1.0, (h - bh - 1.0).max(1.0));
            c.fill_round(x + 1.0, y + 1.5, bw, bh, bh / 2.0, argb(110, 0, 0, 0)); // shadow
            c.fill_round_v(x, y, bw, bh, bh / 2.0, BG_TOP, BG_BOTTOM);
            c.stroke_round(x + 0.5, y + 0.5, bw - 1.0, bh - 1.0, bh / 2.0, 1.2, if l.soon { BRIGHT_GOLD } else { GOLD_DIM });
            c.text(&l.text, x, y, bw, bh, FONT, size, false, Align::Center, if l.soon { BRIGHT_GOLD } else { CREAM });
        }
        Some(c)
    }

    /// Paints the spell panel.
    fn draw_panel(p: &Panel, images: &mut Images) -> Option<Canvas> {
        let s = p.scale;
        let (w, h) = (p.width(), p.height());
        let c = Canvas::new(w, h)?;
        let (wf, hf) = (w as f32, h as f32);
        // Design units → pixels.
        let u = |v: f32| v * s;

        // Background: night-blue gradient, double gold border.
        c.fill_round_v(0.0, 0.0, wf, hf, u(7.0), BG_TOP, BG_BOTTOM);
        c.stroke_round(0.5, 0.5, wf - 1.0, hf - 1.0, u(7.0), 1.0, alpha(GOLD, 200));
        c.stroke_round(u(2.5), u(2.5), wf - u(5.0), hf - u(5.0), u(5.0), 1.0, alpha(GOLD_DIM, 90));

        // Header: diamond, title, size button.
        let header = px(HEADER_H, s) as f32;
        c.diamond(u(15.0), header / 2.0, u(4.0), GOLD);
        c.text(i18n::tr("ENEMY SPELLS"), u(25.0), 0.0, wf, header, FONT, u(12.0), false, Align::Left, GOLD);
        let (bw, bh) = (u(24.0), u(17.0));
        let (bx, by) = (wf - u(10.0) - bw, (header - bh) / 2.0);
        c.fill_round(bx, by, bw, bh, u(4.0), argb(90, 0, 0, 0));
        c.stroke_round(bx, by, bw, bh, u(4.0), 1.0, GOLD_DIM);
        c.text(i18n::tr(p.size_name), bx, by, bw, bh, FONT, u(10.5), false, Align::Center, GREY);
        c.hline_fade(u(8.0), header - 1.0, wf - u(16.0), 1.0, alpha(GOLD, 150));

        let mut top = header;
        for (i, r) in p.rows.iter().enumerate() {
            let rh = row_h(r.key.is_empty(), s) as f32;
            // Info row: just a line of dim text.
            if r.key.is_empty() {
                c.text(&r.name, u(14.0), top, wf - u(28.0), rh, FONT_BODY, u(11.5), false, Align::Left, GREY_DARK);
                top += rh;
                continue;
            }
            if i > 0 {
                c.hline_fade(u(12.0), top, wf - u(24.0), 1.0, argb(28, 255, 255, 255));
            }
            let down = r.down();
                // Highlight rows with a spell on cooldown.
            if down {
                c.fill_rect(u(3.0), top + 1.0, wf - u(6.0), rh - 2.0, argb(45, 200, 170, 110));
            }
            // Round portrait, gold border.
            let rad = u(15.5);
            let (cx, cy) = (u(14.0) + rad, top + rh / 2.0);
            c.fill_circle(cx, cy, rad, argb(255, 20, 28, 40));
            match images.get(&r.champ_id) {
                Some(img) => c.image_circle(img, cx, cy, rad),
                    // Portrait not downloaded yet: the champion's initial.
                None => {
                    let initial: String = r.name.chars().take(1).collect();
                    c.text(&initial, cx - rad, cy - rad, rad * 2.0, rad * 2.0, FONT, u(14.0), false, Align::Center, GREY);
                }
            }
            c.stroke_circle(cx, cy, rad + u(1.5), u(1.6), GOLD_DIM);

            // Name and details, up to the spell cells.
            let tx = cx + rad + u(10.0);
            let text_w = px(cell_x(0), s) as f32 - tx - u(4.0);
            c.text(&r.name, tx, top + u(5.0), text_w, u(19.0), FONT_BODY, u(13.5), false, Align::Left, CREAM);
            let mut sub = r.role.clone();
            for (on, label) in [(r.ionian, i18n::tr("Lucidity")), (r.cosmic, i18n::tr("Cosmic"))] {
                if on {
                    if !sub.is_empty() {
                        sub.push_str(" · ");
                    }
                    sub.push_str(label);
                }
            }
            c.text(&sub, tx, top + u(23.0), text_w, u(15.0), FONT, u(10.0), false, Align::Left, GREY_DARK);

            // The two spells: icon (teal border = ready), or a darkened
            // icon with the cooldown sweep and, below it, the come-back
            // time in game time (to be typed in chat).
            for (slot, cell) in r.spells.iter().take(2).enumerate() {
                let (x0, cw) = (px(cell_x(slot), s) as f32, px(CELL_W, s) as f32);
                let isz = u(24.0);
                let (ix, iy) = (x0 + (cw - isz) / 2.0, top + u(3.0));
                match images.get(&cell.icon) {
                    Some(img) => c.image_round(img, ix, iy, isz, u(4.0)),
                    None => c.fill_round(ix, iy, isz, isz, u(4.0), argb(255, 30, 36, 48)),
                }
                if !cell.tracked {
                    c.fill_round(ix, iy, isz, isz, u(4.0), argb(150, 0, 0, 0));
                    c.stroke_round(ix, iy, isz, isz, u(4.0), 1.0, argb(255, 60, 60, 60));
                } else if cell.down {
                    c.fill_round(ix, iy, isz, isz, u(4.0), argb(150, 0, 0, 0));
                    c.pie(ix + isz / 2.0, iy + isz / 2.0, isz * 0.42, cell.progress, argb(120, 200, 170, 110));
                    c.stroke_round(ix, iy, isz, isz, u(4.0), 1.2, alpha(GOLD, 220));
                    c.text(&cell.right, x0, iy + isz + u(1.0), cw, u(14.0), FONT, u(11.5), false, Align::Center, GOLD);
                } else {
                    c.stroke_round(ix, iy, isz, isz, u(4.0), 1.2, alpha(TEAL, 220));
                }
            }
            top += rh;
        }
        Some(c)
    }

    /// Part of the panel under the point (client coordinates).
    fn panel_hit(x: i32, y: i32) -> Hit {
        let scene = SCENE.lock().ok().and_then(|s| s.clone());
        match scene.and_then(|s| s.panel) {
            Some(p) => hit_test(&p, x, y),
            None => Hit::Nothing,
        }
    }

    /// Client coordinates packed in a mouse message's `LPARAM` (signed 16-bit
    /// each: they can be negative while the mouse is captured).
    fn client_point(lp: LPARAM) -> (i32, i32) {
        ((lp & 0xffff) as i16 as i32, ((lp >> 16) & 0xffff) as i16 as i32)
    }

    /// Ends a drag, if one is in progress, and reports the final position.
    unsafe fn end_drag(h: HWND) {
        if DRAGGING.swap(false, Ordering::Relaxed) {
            let (x, y) = window_pos(h);
            push_input(Input::Moved(x, y));
        }
    }

    /// Window procedure shared by both overlay windows (only the panel
    /// receives mouse input; the minimap is click-through).
    unsafe extern "system" fn wndproc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        match msg {
            // A click must never activate the overlay: the game keeps focus.
            WM_MOUSEACTIVATE => MA_NOACTIVATE as LRESULT,
            WM_SETCURSOR => {
                let mut pt = POINT { x: 0, y: 0 };
                GetCursorPos(&mut pt);
                ScreenToClient(h, &mut pt);
                let cursor = match panel_hit(pt.x, pt.y) {
                    Hit::Drag => IDC_SIZEALL,
                    Hit::Nothing => IDC_ARROW,
                    _ => IDC_HAND,
                };
                SetCursor(LoadCursorW(std::ptr::null_mut(), cursor));
                1
            }
            WM_LBUTTONDOWN | WM_RBUTTONDOWN => {
                let (x, y) = client_point(lp);
                match panel_hit(x, y) {
                    // Start dragging: remember where the header was grabbed,
                    // and capture the mouse to follow it outside the window.
                    Hit::Drag if msg == WM_LBUTTONDOWN => {
                        let mut pt = POINT { x: 0, y: 0 };
                        GetCursorPos(&mut pt);
                        let (wx, wy) = window_pos(h);
                        if let Ok(mut g) = GRAB.lock() {
                            *g = (pt.x - wx, pt.y - wy);
                        }
                        DRAGGING.store(true, Ordering::Relaxed);
                        SetCapture(h);
                    }
                    Hit::SizeButton if msg == WM_LBUTTONDOWN => push_input(Input::CycleSize),
                    Hit::Spell(row, slot) => push_input(Input::Row(row, Some(slot), msg == WM_RBUTTONDOWN)),
                    Hit::Row(row) if msg == WM_RBUTTONDOWN => push_input(Input::Row(row, None, true)),
                    _ => {}
                }
                0
            }
            WM_MOUSEMOVE => {
                if DRAGGING.load(Ordering::Relaxed) {
                    let mut pt = POINT { x: 0, y: 0 };
                    GetCursorPos(&mut pt);
                    let (gx, gy) = GRAB.lock().map(|g| *g).unwrap_or((0, 0));
                    SetWindowPos(h, std::ptr::null_mut(), pt.x - gx, pt.y - gy, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
                }
                0
            }
            WM_LBUTTONUP => {
                if DRAGGING.load(Ordering::Relaxed) {
                    ReleaseCapture();
                    end_drag(h);
                }
                0
            }
            // Capture lost for any reason (Alt-Tab…): end the drag cleanly.
            WM_CAPTURECHANGED => {
                end_drag(h);
                0
            }
            _ => DefWindowProcW(h, msg, wp, lp),
        }
    }

    /// Visual test without a screen: draws the panel preview to PNG, at the
    /// three sizes, on a dark background (`cargo test --release panel_png --
    /// --ignored`, folder `LOOKOUT_PNG_DIR`).
    #[test]
    #[ignore]
    fn panel_png() {
        let dir = std::path::PathBuf::from(std::env::var("LOOKOUT_PNG_DIR").unwrap_or_else(|_| ".".into()));
        // Icons: downloaded on the first run.
        for n in ["Garen", "LeeSin", "Ahri", "Jinx", "Thresh", "spell-SummonerFlash", "spell-SummonerTeleport", "spell-SummonerSmite", "spell-SummonerDot", "spell-SummonerHeal"] {
            let _ = icons::path(n);
        }
        std::thread::sleep(Duration::from_secs(4));
        let game = Area { x: 0, y: 0, w: 2560, h: 1440 };
        for size in 0..3 {
            let layout = Layout { size, ..Layout::default() };
            let scene = preview_scene(&layout, FALLBACK_HUD, game);
            let p = scene.panel.unwrap();
            let c = draw_panel(&p, &mut Images::default()).unwrap();
            let mut px = c.pixels();
            for q in px.chunks_exact_mut(4) {
                // Composited over a grey-green background close to the map.
                let a = q[3] as u32;
                let bg = [40u32, 60, 50];
                let out = [q[2] as u32 + bg[0] * (255 - a) / 255, q[1] as u32 + bg[1] * (255 - a) / 255, q[0] as u32 + bg[2] * (255 - a) / 255];
                q.copy_from_slice(&[out[0].min(255) as u8, out[1].min(255) as u8, out[2].min(255) as u8, 255]);
            }
            image::RgbaImage::from_raw(c.w as u32, c.h as u32, px).unwrap().save(dir.join(format!("panel-{}.png", SIZE_NAMES[size]))).unwrap();
        }
    }

    /// Visual test: shows the preview on top of the screen for 25 s
    /// (`cargo test --release overlay_look -- --ignored`).
    #[test]
    #[ignore]
    fn overlay_look() {
        unsafe {
            let (map, panel) = create_windows();
            MAP.store(map as isize, Ordering::Relaxed);
            PANEL.store(panel as isize, Ordering::Relaxed);
            let screen = screen_area();
            let mut layout = Layout { panel_x_pct: 30.0, panel_y_pct: 30.0, size: 1 };
            let end = Instant::now() + Duration::from_secs(25);
            let mut shown: Option<Scene> = None;
            let mut images = Images::default();
            while Instant::now() < end {
                let mut msg: MSG = std::mem::zeroed();
                while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                for i in INPUT.lock().map(|mut c| std::mem::take(&mut *c)).unwrap_or_default() {
                    match i {
                        Input::CycleSize => layout.size = (layout.size + 1) % SIZES.len(),
                        Input::Moved(x, y) => layout = moved_layout(layout, screen, x, y),
                        Input::Row(..) => {}
                    }
                }
                let scene = Some(preview_scene(&layout, FALLBACK_HUD, screen));
                apply(map, panel, &scene, shown.as_ref(), &mut images);
                shown = scene;
                MsgWaitForMultipleObjects(0, std::ptr::null(), 0, 30, QS_ALLINPUT);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lol::LiveEvent;

    /// A game at 10:00 with the local player (Ahri, blue side) and three
    /// enemies. Local names and spell names are in Chinese, as the API gives
    /// them on a Chinese client: fixture data, do not translate.
    fn snap() -> LiveSnapshot {
        let p = |c: &str, local: &str, team: &str, pos: &str, sp: [(&str, &str); 2], ionian: bool, inspiration: bool| LivePlayer {
            champion: c.into(),
            team: team.into(),
            position: pos.into(),
            spells: sp.iter().map(|(k, n)| crate::lol::LiveSpell { key: k.to_string(), name: n.to_string() }).collect(),
            ionian,
            inspiration,
            level: 9,
            champ_id: c.replace(' ', ""),
            local_name: local.into(),
            ..Default::default()
        };
        LiveSnapshot {
            game_time: 600.0,
            at: Instant::now(),
            my_team: "ORDER".into(),
            players: vec![
                p("Ahri", "阿狸", "ORDER", "MIDDLE", [("SummonerFlash", "闪现"), ("SummonerDot", "引燃")], false, false),
                p("Jinx", "金克丝", "CHAOS", "BOTTOM", [("SummonerFlash", "闪现"), ("SummonerHeal", "治疗术")], false, false),
                p("Garen", "盖伦", "CHAOS", "TOP", [("SummonerFlash", "闪现"), ("SummonerTeleport", "传送")], true, false),
                p("Lee Sin", "李青", "CHAOS", "JUNGLE", [("SummonerSmite", "惩戒"), ("SummonerFlash", "闪现")], false, true),
            ],
            events: vec![LiveEvent { name: "InhibKilled".into(), time: 500.0, team: "ORDER".into(), detail: "Barracks_T2_C1".into() }],
        }
    }

    /// Default overlay settings.
    fn cfg() -> Cfg {
        Cfg::from(&Settings::default())
    }

    /// Come-back time of a champion's spell, if its timer is running.
    fn back(tr: &Tracker, champion: &str, spell: Spell) -> Option<f64> {
        tr.spells.get(&(champion.to_string(), spell)).and_then(|s| s.back_at)
    }

    /// Enemies only, sorted by role, with their spells and assumed runes.
    #[test]
    fn rows_are_all_enemies_in_role_order() {
        let rows = spell_rows(&snap(), &Tracker::default(), 600.0);
        let keys: Vec<_> = rows.iter().map(|r| r.key.as_str()).collect();
        assert_eq!(keys, ["Garen", "Lee Sin", "Jinx"]);
        assert_eq!((rows[0].role.as_str(), rows[0].ionian), ("TOP", true));
        assert_eq!(rows[0].spells.iter().map(|c| c.icon.as_str()).collect::<Vec<_>>(), ["spell-SummonerFlash", "spell-SummonerTeleport"]);
        // Smite: shown, not tracked. Inspiration tree: rune assumed.
        assert!(!rows[1].spells[0].tracked && rows[1].spells[1].tracked);
        assert!(rows[1].cosmic && !rows[0].cosmic);
        assert!(!rows[2].down());
    }

    /// With no enemy (Practice Tool) the panel shows a single info row.
    #[test]
    fn panel_shows_even_without_enemies() {
        let mut s = snap();
        s.players.retain(|p| p.team == "ORDER");
        let rows = spell_rows(&s, &Tracker::default(), 600.0);
        assert_eq!(rows.len(), 1);
        assert!(rows[0].key.is_empty());
        // Clicking the message does nothing.
        let mut tr = Tracker::default();
        handle_click(&s, &rows, &mut tr, 0, Some(0), false);
        assert!(tr.spells.is_empty());
    }

    /// A left click on a spell icon starts its timer; a second one cancels it.
    #[test]
    fn click_starts_then_cancels_spell() {
        let s = snap();
        let mut tr = Tracker::default();
        let rows = spell_rows(&s, &tr, s.now());
        handle_click(&s, &rows, &mut tr, 2, Some(1), false); // Jinx's Heal
        let b = back(&tr, "Jinx", Spell::Heal).unwrap();
        assert!((b - (s.now() + 240.0)).abs() < 1.0);
        let rows = spell_rows(&s, &tr, s.now());
        assert!(rows[2].spells[1].down && !rows[2].spells[0].down);
        assert!(rows[2].spells[1].progress > 0.95);
        // Come-back time in game time, to be typed in chat.
        assert_eq!(rows[2].spells[1].right, timers::fmt_clock(b));
        handle_click(&s, &rows, &mut tr, 2, Some(1), false);
        assert_eq!(back(&tr, "Jinx", Spell::Heal), None);
        // Left click outside the icons, or on Smite: nothing.
        handle_click(&s, &rows, &mut tr, 1, None, false);
        handle_click(&s, &rows, &mut tr, 1, Some(0), false);
        assert!(tr.spells.is_empty());
    }

    /// A timer disappears once its come-back time has passed.
    #[test]
    fn returned_spell_is_cleared() {
        let s = snap();
        let mut tr = Tracker::default();
        let rows = spell_rows(&s, &tr, s.now());
        handle_click(&s, &rows, &mut tr, 2, Some(0), false);
        let b = back(&tr, "Jinx", Spell::Flash).unwrap();
        take_returned(&mut tr, b - 1.0);
        assert!(back(&tr, "Jinx", Spell::Flash).is_some());
        take_returned(&mut tr, b + 0.1);
        assert!(tr.spells.is_empty());
    }

    /// Cosmic Insight is assumed from the rune tree, and a right click toggles
    /// it and recomputes running timers.
    #[test]
    fn cosmic_is_guessed_then_toggled() {
        let s = snap();
        let mut tr = Tracker::default();
        let rows = spell_rows(&s, &tr, s.now());
        // Lee Sin (Inspiration): Flash at 300 × 100 / 118.
        handle_click(&s, &rows, &mut tr, 1, Some(1), false);
        let b = back(&tr, "Lee Sin", Spell::Flash).unwrap();
        assert!((b - s.now() - timers::spell_cooldown(300.0, false, true)).abs() < 0.5);
        // Garen (Ionian boots): right click = rune added, timer shortened.
        handle_click(&s, &rows, &mut tr, 0, Some(0), false);
        let before = back(&tr, "Garen", Spell::Flash).unwrap();
        handle_click(&s, &rows, &mut tr, 0, None, true);
        let after = back(&tr, "Garen", Spell::Flash).unwrap();
        let expected = timers::spell_cooldown(300.0, true, false) - timers::spell_cooldown(300.0, true, true);
        assert!(((before - after) - expected).abs() < 0.01);
        assert!(spell_rows(&s, &tr, s.now())[0].cosmic);
    }

    /// Chat lines as OCR reads them. FIXTURE DATA: the Chinese and English
    /// lines reproduce the game's own messages ("Ami" is just a player name).
    #[test]
    fn chat_messages_start_spells() {
        let s = snap();
        let mut tr = Tracker::default();
        let lines = |v: &[&str]| v.iter().map(|l| l.to_string()).collect::<Vec<_>>();
        // The game's "Jinx used Flash" message, in Chinese with OCR-inserted spaces.
        let log = apply_chat(&s, &mut tr, &lines(&["09:50 Ami (阿狸): 金 克 丝 使 用 了 闪 现", "09:50 Ami (阿狸): gg"]));
        assert_eq!(back(&tr, "Jinx", Spell::Flash), Some(890.0));
        assert_eq!(log.len(), 2);
        assert!(log[0].contains("Jinx Flash") && log[0].contains("14:50"), "{log:?}");
        // Second call-out: the first one is kept.
        apply_chat(&s, &mut tr, &lines(&["09:58 Ami (阿狸): 金克丝 闪现 - 282秒"]));
        assert_eq!(back(&tr, "Jinx", Spell::Flash), Some(890.0));
        // In English: Garen's Teleport (before 10:00: 300 s, Ionian boots).
        apply_chat(&s, &mut tr, &lines(&["09:51 Ami (Ahri): Garen used Teleport"]));
        assert_eq!(back(&tr, "Garen", Spell::Teleport), Some(591.0 + timers::spell_cooldown(300.0, true, false)));
        // Ready: timer cleared.
        apply_chat(&s, &mut tr, &lines(&["09:59 Ami (阿狸): 金克丝 闪现 - 准备就绪"]));
        assert_eq!(back(&tr, "Jinx", Spell::Flash), None);
        // No timestamp in chat: cooldown counted from the read; read again later (chat reopened): ignored.
        let no_clock = lines(&["Ami (阿狸): 金克丝 治疗术 - 120秒"]);
        apply_chat(&s, &mut tr, &no_clock);
        let b = back(&tr, "Jinx", Spell::Heal).unwrap();
        assert!((b - (s.now() + 120.0)).abs() < 1.0);
        tr.spells.clear();
        let log = apply_chat(&s, &mut tr, &no_clock);
        assert!(tr.spells.is_empty() && log[0].contains("already read"), "{log:?}");
        // Message from another game (time in the future): ignored.
        apply_chat(&s, &mut tr, &lines(&["25:00 Ami (阿狸): 盖伦 闪现"]));
        assert_eq!(back(&tr, "Garen", Spell::Flash), None);
    }

    /// Only lines absent from the previous read are new; spacing is ignored.
    #[test]
    fn only_new_chat_lines_are_read() {
        let v = |x: &[&str]| x.iter().map(|l| l.to_string()).collect::<Vec<_>>();
        assert_eq!(fresh_lines(&v(&["a", "b"]), &v(&["a", "b", "c", "b"])), v(&["c", "b"]));
        assert_eq!(fresh_lines(&v(&["a b"]), &v(&["ab"])), Vec::<String>::new());
        assert_eq!(fresh_lines(&[], &v(&["a"])), v(&["a"]));
    }

    /// The minimap rectangle matches measurements taken in a real game.
    #[test]
    fn minimap_follows_game_config() {
        let game = Area { x: 0, y: 0, w: 2560, h: 1440 };
        let a = minimap_area(MinimapHud { scale: 2.34, flip: false, chat: 100.0 }, game);
        // Measured in a real game: 462 px, 10 px from the right edge, 21 px from the bottom.
        assert!((a.w - 462).abs() <= 1, "{a:?}");
        assert_eq!((game.w - (a.x + a.w), game.h - (a.y + a.h)), (10, 21));
        let left = minimap_area(MinimapHud { scale: 2.34, flip: true, chat: 100.0 }, Area { x: 100, ..game });
        assert_eq!(left.x, 110);
        let small = minimap_area(MinimapHud { scale: 1.0, flip: false, chat: 100.0 }, game);
        assert!(small.w < a.w);
    }

    /// A larger `ChatScale` enlarges the area read.
    #[test]
    fn chat_area_follows_chat_scale() {
        let game = Area { x: 0, y: 0, w: 2560, h: 1440 };
        let n = chat_area(game, 100.0);
        let big = chat_area(game, 150.0);
        // The chat grows upwards; its bottom does not move.
        assert!(big.w > n.w && big.h > n.h);
        assert!(((big.y + big.h) - (n.y + n.h)).abs() <= 1);
        assert!(big.y >= 0);
    }

    /// A destroyed inhibitor yields one label with the time left.
    #[test]
    fn building_label_on_minimap() {
        let s = snap();
        let game = Area { x: 0, y: 0, w: 1920, h: 1080 };
        let scene = game_scene(&cfg(), &Layout::default(), FALLBACK_HUD, game, &s, &Tracker::default());
        let labels = scene.minimap.unwrap().labels;
        assert_eq!(labels.len(), 1);
        assert!(labels[0].text.starts_with("3:"), "{labels:?}"); // inhib killed at 500 s, back at 800 s
    }

    /// Hit zones scale with the chosen size.
    #[test]
    fn panel_hit_zones_follow_size() {
        let game = Area { x: 0, y: 0, w: 1920, h: 1080 };
        for size in 0..3 {
            let layout = Layout { size, ..Layout::default() };
            let p = panel_at(&layout, game, spell_rows(&snap(), &Tracker::default(), 600.0));
            let s = p.scale;
            let header = px(HEADER_H, s);
            assert_eq!(hit_test(&p, 5, 2), Hit::Drag);
            assert_eq!(hit_test(&p, p.width() - 4, 2), Hit::SizeButton);
            assert_eq!(hit_test(&p, 20, header + 1), Hit::Row(0));
            assert_eq!(hit_test(&p, 20, header + px(ROW_H, s) + 1), Hit::Row(1));
            assert_eq!(hit_test(&p, px(cell_x(1) + 5, s), header + 1), Hit::Spell(0, 1));
            assert_eq!(hit_test(&p, px(cell_x(0) + 5, s), header + 1), Hit::Spell(0, 0));
            // Lee Sin's Smite: not tracked, only the row.
            assert_eq!(hit_test(&p, px(cell_x(0) + 5, s), header + px(ROW_H, s) + 1), Hit::Row(1));
            assert_eq!(hit_test(&p, 20, header + px(ROW_H, s) * 3 + 1), Hit::Nothing);
        }
    }

    /// The panel is drawn for 1080p and grows with the game's resolution.
    #[test]
    fn panel_grows_with_resolution() {
        let rows = || vec![info_row("x")];
        let p1080 = panel_at(&Layout::default(), Area { x: 0, y: 0, w: 1920, h: 1080 }, rows());
        let p1440 = panel_at(&Layout::default(), Area { x: 0, y: 0, w: 2560, h: 1440 }, rows());
        assert_eq!(p1080.width(), PANEL_W);
        assert!(p1440.width() > p1080.width());
    }

    /// A dropped position is stored in % and clamped inside the game window.
    #[test]
    fn panel_stays_inside_game_and_remembers_moves() {
        let game = Area { x: 100, y: 50, w: 1920, h: 1080 };
        let l = moved_layout(Layout::default(), game, 100 + 960, 50 + 270);
        assert_eq!((l.panel_x_pct, l.panel_y_pct), (50.0, 25.0));
        let p = panel_at(&l, game, vec![info_row("x")]);
        assert_eq!((p.x, p.y), (1060, 320));
        // Too far right: brought back inside the window.
        let far = Layout { panel_x_pct: 100.0, panel_y_pct: 100.0, size: 2 };
        let p = panel_at(&far, game, vec![info_row("x")]);
        assert_eq!((p.x + p.width(), p.y + p.height()), (game.x + game.w, game.y + game.h));
        // Saved size out of range: no panic.
        assert_eq!(Layout { size: 9, ..Layout::default() }.scale(), SIZES[2]);
    }

    /// Missing keys in `overlay.json` take their default values.
    #[test]
    fn layout_reads_partial_json() {
        let l: Layout = serde_json::from_str(r#"{"size":0}"#).unwrap();
        assert_eq!(l, Layout { size: 0, ..Layout::default() });
    }
}
