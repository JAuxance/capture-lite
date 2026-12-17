//! In-game overlay (League of Legends): a small panel of the enemy summoner
//! spells, drawn in the app's own style.
//!
//! One Win32 layered window with per-pixel transparency (anti-aliased GDI+
//! drawing, see `gfx`), always on top, run by its own thread: the main (egui)
//! window is hidden during games and stops painting, so the overlay cannot
//! depend on it. The panel is clickable but never takes focus
//! (`WS_EX_NOACTIVATE`), so the game keeps the keyboard; it is moved by
//! dragging it anywhere outside the spell icons. Its size is chosen in the
//! app's settings.
//!
//! A spell timer starts only when the player clicks its icon: nothing is read
//! from the screen or the chat.
//!
//! The file is split in two halves: platform-independent logic that turns
//! the game state into a [`Scene`] (tested at the bottom), and the `win`
//! module that owns the window and paints the scene.
//!
//! The game must run in "borderless windowed" mode: in exclusive fullscreen
//! no window can be shown on top of it.

pub mod icons;
pub mod timers;
#[cfg(windows)]
mod gfx;
#[cfg(windows)]
pub mod setup;
#[cfg(windows)]
pub mod trinket;

use crate::i18n;
use crate::lol::{LivePlayer, LiveSnapshot};
use crate::recorder::Shared;
use crate::settings::Settings;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use timers::Spell;

/// Deadline of the placement preview requested from the settings page.
static PREVIEW_UNTIL: Mutex<Option<Instant>> = Mutex::new(None);
/// Actions received by the panel's window procedure, handled on the next step.
static INPUT: Mutex<Vec<Input>> = Mutex::new(Vec::new());
/// What is on screen, read by the window procedure for hit-testing.
static SCENE: Mutex<Option<Scene>> = Mutex::new(None);

/// A user action on the panel, queued from the window procedure.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Input {
    /// Click on an enemy row (row index, spell slot, right button?): on a
    /// spell icon (slot), or a right-click anywhere on the row (Cosmic Insight).
    Row(usize, Option<usize>, bool),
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
    /// Panel only while Tab is held.
    tab_only: bool,
    /// Index into `SIZES`.
    size: usize,
}

impl Cfg {
    /// Extracts the overlay settings from the app settings.
    fn from(s: &Settings) -> Self {
        Self { enabled: s.overlay_enabled, tab_only: s.overlay_flash_tab_only, size: s.overlay_size.min(SIZES.len() - 1) }
    }
}

/// Scale factors of the small / medium / large sizes (`Settings::overlay_size`).
pub const SIZES: [f32; 3] = [0.8, 1.0, 1.3];

/// Position chosen in game, kept in `overlay.json`. The field names are that
/// file's JSON keys: data, never rename them.
#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default)]
struct Layout {
    /// Top-left corner of the panel, in % of the game window (x).
    panel_x_pct: f32,
    /// Top-left corner of the panel, in % of the game window (y).
    panel_y_pct: f32,
    /// Index into `SIZES`, from the app settings (older versions saved it
    /// here: that key is now ignored).
    #[serde(skip)]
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
    /// Enemy key of the timers (see `enemy_key`), empty for an info row.
    pub key: String,
    /// Data Dragon id of the portrait.
    pub champ_id: String,
    /// "Mid"; empty when the game has no roles.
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
    /// Rows, top to bottom.
    pub rows: Vec<PanelRow>,
}

/// Panel width at scale 1 (1080p, medium size). All the constants below are
/// in the same unit.
pub const PANEL_W: i32 = 256;
/// Width of each of the two spell cells, at the right of every row.
pub const CELL_W: i32 = 42;
/// Gap between the last spell cell and the panel's right edge.
pub const CELLS_RIGHT: i32 = 8;
/// Height of an enemy row.
pub const ROW_H: i32 = 46;
/// Height of an info row.
pub const INFO_ROW_H: i32 = 34;
/// Padding above the first row and under the last one.
pub const PANEL_PAD: i32 = 6;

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

    /// Height in pixels: padding, rows, padding.
    pub fn height(&self) -> i32 {
        let rows: i32 = self.rows.iter().map(|r| row_h(r.key.is_empty(), self.scale)).sum();
        rows + 2 * px(PANEL_PAD, self.scale)
    }
}

/// Part of the panel under the mouse (coordinates relative to the panel).
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Hit {
    /// Icon of a tracked spell: (row, slot).
    Spell(usize, usize),
    /// Elsewhere on a row (including an untracked spell): drag handle, and
    /// right-click target.
    Row(usize),
    /// Padding around the rows: drag handle.
    Edge,
    /// Outside the panel.
    Nothing,
}

/// Finds what lies at (x, y) in the panel. Pure geometry, shared by the
/// window procedure and the tests so both agree with the drawing code.
pub fn hit_test(p: &Panel, x: i32, y: i32) -> Hit {
    if x < 0 || y < 0 || x >= p.width() || y >= p.height() {
        return Hit::Nothing;
    }
    let mut top = px(PANEL_PAD, p.scale);
    for (i, r) in p.rows.iter().enumerate() {
        let h = row_h(r.key.is_empty(), p.scale);
        if y >= top && y < top + h {
            let slot = (0..r.spells.len().min(2)).find(|&s| x >= px(cell_x(s), p.scale) && x < px(cell_x(s) + CELL_W, p.scale));
            return match slot {
                Some(s) if r.spells[s].tracked => Hit::Spell(i, s),
                _ => Hit::Row(i),
            };
        }
        top += h;
    }
    Hit::Edge
}

/// Everything the overlay shows at one instant. Comparing two scenes tells
/// whether anything needs repainting.
#[derive(Clone, PartialEq, Debug)]
pub struct Scene {
    /// Spell panel contents.
    pub panel: Panel,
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
}

/// Enemy spell timers of the current game.
#[derive(Default)]
struct Tracker {
    /// One timer per (enemy key, spell), see [`enemy_key`].
    spells: HashMap<(String, Spell), SpellState>,
    /// Cosmic Insight per enemy key, corrected by right-click; otherwise
    /// assumed from the Inspiration rune tree.
    cosmic: HashMap<String, bool>,
}

impl Tracker {
    /// Whether `p` (keyed `key`) is considered to have Cosmic Insight.
    fn cosmic(&self, key: &str, p: &LivePlayer) -> bool {
        self.cosmic.get(key).copied().unwrap_or(p.inspiration)
    }

    /// Cooldown of `p`'s spell if used at game time `used_at`.
    fn cooldown(&self, key: &str, p: &LivePlayer, spell: Spell, used_at: f64) -> f64 {
        timers::spell_cooldown(spell.base_cooldown(used_at, p.level), p.ionian, self.cosmic(key, p))
    }

    /// Whether the spell is currently on cooldown.
    fn running(&self, key: &str, spell: Spell, now: f64) -> bool {
        self.spells.get(&(key.to_string(), spell)).is_some_and(|s| s.back_at.is_some_and(|t| t > now))
    }

    /// Starts the timer of a spell used at `used_at`.
    fn start(&mut self, key: &str, p: &LivePlayer, spell: Spell, used_at: f64) {
        let total = self.cooldown(key, p, spell, used_at);
        self.spells.insert((key.to_string(), spell), SpellState { back_at: Some(used_at + total), total });
    }
}

/// Identity of an enemy for the timers: their Riot ID, else their champion
/// and place in the API's list. Not the champion alone: two enemies can play
/// the same one (One for All, custom games).
fn enemy_key(index: usize, p: &LivePlayer) -> String {
    if p.riot_id.is_empty() {
        format!("{}/{index}", p.champion)
    } else {
        p.riot_id.clone()
    }
}

/// Enemies with their key, in the API's order.
fn keyed_enemies(snap: &LiveSnapshot) -> impl Iterator<Item = (String, &LivePlayer)> {
    snap.enemies().enumerate().map(|(i, p)| (enemy_key(i, p), p))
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
        // In 60 steps: a value changing on every tick would repaint the panel 30 times a second.
        progress: left.map(|l| ((l / st.total.max(1.0)) as f32 * 60.0).round() / 60.0).unwrap_or(0.0).clamp(0.0, 1.0),
    }
}

/// Rows of the panel: one enemy per row with their two spells, or a message
/// when there is no enemy (Practice Tool) to show that the overlay is running.
fn spell_rows(snap: &LiveSnapshot, tr: &Tracker, now: f64) -> Vec<PanelRow> {
    let mut enemies: Vec<(String, &LivePlayer)> = keyed_enemies(snap).collect();
    enemies.sort_by_key(|(_, p)| role_order(p));
    if enemies.is_empty() {
        return vec![info_row(i18n::tr("No enemies in the game"))];
    }
    enemies
        .into_iter()
        .map(|(key, p)| PanelRow {
            champ_id: p.champ_id.clone(),
            role: timers::role_name(&p.position).unwrap_or_default().to_string(),
            name: p.champion.clone(),
            ionian: p.ionian,
            cosmic: tr.cosmic(&key, p),
            spells: p
                .spells
                .iter()
                .take(2)
                .map(|s| match Spell::from_key(&s.key) {
                    Some(sp) => spell_cell(sp, tr.spells.get(&(key.clone(), sp)), now),
                    // Untracked spell (Smite…): show its icon, greyed out.
                    None => SpellCell { icon: format!("spell-{}", s.key), tracked: false, right: String::new(), down: false, progress: 0.0 },
                })
                .collect(),
            key,
        })
        .collect()
}

/// Builds the panel at the saved position, converted from % to pixels.
fn panel_at(layout: &Layout, game: Area, rows: Vec<PanelRow>) -> Panel {
    let scale = ui_scale(layout, game);
    let mut p = Panel { x: 0, y: 0, scale, rows };
    let x = game.x + (game.w as f32 * layout.panel_x_pct / 100.0) as i32;
    let y = game.y + (game.h as f32 * layout.panel_y_pct / 100.0) as i32;
    // Always entirely inside the game window.
    p.x = x.clamp(game.x, (game.x + game.w - p.width()).max(game.x));
    p.y = y.clamp(game.y, (game.y + game.h - p.height()).max(game.y));
    p
}

/// Sample scene for the placement preview: plausible timers and enemies.
/// Champion names, roles and clock values are sample data.
fn preview_scene(layout: &Layout, game: Area) -> Scene {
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
        row("Top", "Garen", "Garen", false, false, vec![cell(Spell::Flash, "", 0.0), cell(Spell::Teleport, "16:05", 0.85)]),
        row("Jungle", "LeeSin", "Lee Sin", false, true, vec![cell(Spell::Flash, "", 0.0), smite]),
        row("Mid", "Ahri", "Ahri", true, false, vec![cell(Spell::Flash, "14:32", 0.7), cell(Spell::Ignite, "", 0.0)]),
        row("Bot", "Jinx", "Jinx", false, false, vec![cell(Spell::Flash, "", 0.0), cell(Spell::Heal, "", 0.0)]),
        row("Support", "Thresh", "Thresh", false, true, vec![cell(Spell::Flash, "12:08", 0.19), cell(Spell::Ignite, "13:40", 0.6)]),
    ];
    Scene { panel: panel_at(layout, game, rows), icons: icons::generation() }
}

/// Scene for the running game.
fn game_scene(layout: &Layout, game: Area, snap: &LiveSnapshot, tr: &Tracker) -> Scene {
    Scene { panel: panel_at(layout, game, spell_rows(snap, tr, snap.now())), icons: icons::generation() }
}

/// Click on a panel row. Left on an icon: the spell was used just now (or the
/// timer is cancelled if it was already running). Right: toggles Cosmic
/// Insight, which recomputes this enemy's running timers.
fn handle_click(snap: &LiveSnapshot, rows: &[PanelRow], tr: &mut Tracker, row: usize, slot: Option<usize>, right: bool) {
    let Some(r) = rows.get(row) else { return };
    let Some((key, p)) = keyed_enemies(snap).find(|(k, _)| *k == r.key) else { return };
    let now = snap.now();
    if right {
        let cosmic = !tr.cosmic(&key, p);
        tr.cosmic.insert(key.clone(), cosmic);
        // Recompute from the moment each spell was used.
        for (_, spell) in tracked_spells(p) {
            let id = (key.clone(), spell);
            let Some(st) = tr.spells.get(&id).copied() else { continue };
            let Some(back) = st.back_at.filter(|t| *t > now) else { continue };
            let used = back - st.total;
            let total = tr.cooldown(&key, p, spell, used);
            tr.spells.insert(id, SpellState { back_at: Some(used + total), total });
        }
        return;
    }
    let Some(spell) = slot.and_then(|s| tracked_spells(p).into_iter().find(|(i, _)| *i == s)).map(|(_, sp)| sp) else { return };
    if tr.running(&key, spell, now) {
        tr.spells.remove(&(key, spell));
        return;
    }
    tr.start(&key, p, spell, now);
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
        setup::spawn(shared.clone());
        std::thread::spawn(move || win::run(shared));
    }
    #[cfg(not(windows))]
    let _ = shared;
}

/// State of the overlay loop. One `step`: read the state, handle the
/// actions, compute the scene to show.
struct Driver {
    /// Last settings read (kept when the settings lock is busy).
    cfg: Option<Cfg>,
    /// Panel position and size.
    layout: Layout,
    /// Enemy spell timers.
    tracker: Tracker,
    /// Game time at the previous step, to detect a new game.
    last_time: f64,
    /// Last known game area (to convert moves to %).
    last_game: Option<Area>,
    /// Rows currently shown, so a click's row index can be resolved.
    rows: Vec<PanelRow>,
}

impl Driver {
    /// Fresh state, with the layout loaded from disk.
    fn new() -> Self {
        Self { cfg: None, layout: Layout::load(), tracker: Tracker::default(), last_time: 0.0, last_game: None, rows: Vec::new() }
    }

    /// `game`: area of the game on screen, `None` if the game is not visible.
    /// `screen` is the fallback area for the preview; `tab` tells whether Tab
    /// is held; `live` is the game's snapshot (`crate::lol::live()`, read once
    /// per tick by the caller). Returns the scene to show, `None` to hide the panel.
    fn step(&mut self, shared: &Shared, live: Option<&LiveSnapshot>, game: Option<Area>, screen: Area, tab: bool) -> Option<Scene> {
        // Settings: keep the last known ones if the lock is busy.
        if let Ok(r) = shared.try_lock() {
            self.cfg = Some(Cfg::from(&r.settings));
        }
        let cfg = self.cfg.clone()?;
        self.layout.size = cfg.size;
        // Drain the queue even when nothing will be shown, so stale clicks
        // do not pile up.
        let inputs: Vec<Input> = INPUT.lock().map(|mut c| std::mem::take(&mut *c)).unwrap_or_default();
        let area = game.unwrap_or(screen);
        let mut clicks = Vec::new();
        for i in inputs {
            match i {
                Input::Moved(x, y) => {
                    self.layout = moved_layout(self.layout, self.last_game.unwrap_or(area), x, y);
                    self.layout.save();
                }
                Input::Row(row, slot, right) => clicks.push((row, slot, right)),
            }
        }
        self.last_game = Some(area);

        if previewing() {
            return Some(preview_scene(&self.layout, area));
        }
        // No fresh snapshot (the API stalls for a few seconds on a hitch): the
        // running timers are kept, only a new game clears them (below).
        let snap = live?;
        // Game time going backwards: a new game started without the API
        // going silent in between.
        if snap.game_time + 5.0 < self.last_time {
            self.tracker = Tracker::default();
        }
        self.last_time = snap.game_time;
        for (row, slot, right) in clicks {
            handle_click(snap, &self.rows, &mut self.tracker, row, slot, right);
        }
        take_returned(&mut self.tracker, snap.now());
        // Past this point only drawing remains: timers keep being tracked
        // above even while the panel is hidden. Like the scoreboard, it can
        // show only while Tab is held.
        if !cfg.enabled || (cfg.tab_only && !tab) {
            return None;
        }
        let scene = game_scene(&self.layout, game?, snap, &self.tracker);
        self.rows = scene.panel.rows.clone();
        Some(scene)
    }
}

/// Win32 side: the panel window, its message loop and its drawing.
#[cfg(windows)]
mod win {
    use super::gfx::{argb, Align, Canvas, Image};
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
    use windows_sys::Win32::Graphics::Gdi::ScreenToClient;
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, ReleaseCapture, SetCapture, VK_TAB};
    use windows_sys::Win32::UI::WindowsAndMessaging::*;

    /// Handle of the spell panel window (0 until created).
    static PANEL: AtomicIsize = AtomicIsize::new(0);
    /// Panel being dragged: its position is no longer imposed.
    static DRAGGING: AtomicBool = AtomicBool::new(false);
    /// A drag just ended: the panel must be presented at its (clamped)
    /// position even if the scene did not change.
    static REPRESENT: AtomicBool = AtomicBool::new(false);
    /// Offset between the mouse and the panel's corner during a drag.
    static GRAB: Mutex<(i32, i32)> = Mutex::new((0, 0));

    // The app's dark palette (`theme::DARK`), as GDI+ colours.
    /// Panel background (`bg`), slightly translucent.
    const BG: u32 = argb(242, 0x11, 0x0E, 0x18);
    /// Panel border (`control_hi`).
    const BORDER: u32 = argb(255, 0x2A, 0x23, 0x36);
    /// Empty portrait or icon (`control`).
    const CONTROL: u32 = argb(255, 0x1E, 0x19, 0x28);
    /// Main text.
    const TEXT: u32 = argb(255, 0xF4, 0xF1, 0xFA);
    /// Secondary text.
    const TEXT2: u32 = argb(255, 0x9B, 0x94, 0xAB);
    /// Tertiary text.
    const TEXT3: u32 = argb(255, 0x6E, 0x67, 0x82);
    /// Accent: spells on cooldown, Cosmic Insight.
    const ACCENT: u32 = argb(255, 0xA7, 0x8B, 0xFF);
    /// Lucidity boots.
    const TEAL: u32 = argb(255, 0x5C, 0xB8, 0xF5);
    /// Interface font, as in the app (embedded, see `gfx`). Font names are data.
    const FONT: &str = "Inter Tight";
    /// Emphasis font.
    const FONT_SEMI: &str = "Inter Tight SemiBold";

    /// NUL-terminated UTF-16 copy of `s` for Win32 APIs.
    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    /// Overlay thread: creates the window, then loops forever pumping its
    /// messages, stepping the driver and repainting when the scene changes.
    pub fn run(shared: Shared) {
        let panel = unsafe { create_window() };
        if panel.is_null() {
            return;
        }
        PANEL.store(panel as isize, Ordering::Relaxed);
        let trinket_win = unsafe { create_trinket_window() };
        let mut trinket_tracker = super::trinket::Tracker::default();
        let mut trinket_shown: Option<(super::trinket::Alert, i32, i32)> = None;
        let mut trinket_canvas: Option<(super::trinket::Alert, super::gfx::Canvas)> = None;
        let mut driver = Driver::new();
        // Scene currently on screen, to repaint only on change.
        let mut shown: Option<Scene> = None;
        // Last status written to `overlay.log`.
        let mut last_status: Option<Status> = None;
        let mut images = Images::default();
        loop {
            unsafe {
                let mut msg: MSG = std::mem::zeroed();
                while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            // Read once per tick: every read clones the whole snapshot.
            let live = crate::lol::live();
            let in_game = live.is_some() || previewing();
            let screen = unsafe { screen_area() };
            let mut trinket_area = None;
            let scene = if in_game {
                // The overlay only shows while the game (or the overlay
                // itself) is the foreground window; the preview shows anyway.
                let gw = unsafe { game_window(panel) };
                let visible = gw.area.filter(|_| gw.foreground || previewing());
                trinket_area = visible;
                let scene = driver.step(&shared, live.as_ref(), visible, screen, tab_held());
                // No value that changes every second in the status: one log
                // line per real change, formatted only then.
                let status = Status::of(&gw, live.as_ref(), &scene);
                if last_status.as_ref() != Some(&status) && !previewing() {
                    log(&status.line());
                    last_status = Some(status);
                }
                scene
            } else {
                if last_status.take().is_some() {
                    log("game ended");
                }
                driver.step(&shared, None, None, screen, false)
            };
            unsafe { apply(panel, &scene, shown.as_ref(), &mut images) };
            shown = scene;

            // Trinket reminder banner (click-through, slides in from the top-left edge).
            let mut trinket_animating = false;
            if !trinket_win.is_null() {
                let cfg = crate::lcu::config::shared().trinket.clone();
                let (frame, do_beep) = trinket_tracker.step(live.as_ref(), &cfg, Instant::now());
                if do_beep {
                    crate::beep::play_test(0.35);
                }
                let area = trinket_area.or_else(|| if live.is_none() { Some(screen) } else { None });
                if let (Some(f), Some(a)) = (frame, area) {
                    trinket_animating = f.progress < 0.999;
                    let start_x = a.x - super::trinket::WIDTH;
                    let end_x = a.x + 20;
                    let tx = start_x + ((end_x - start_x) as f32 * f.progress).round() as i32;
                    let ty = a.y + 60;
                    if trinket_shown != Some((f.alert, tx, ty)) {
                        if trinket_canvas.as_ref().map(|(al, _)| *al) != Some(f.alert) {
                            trinket_canvas = super::trinket::paint(f.alert).map(|cv| (f.alert, cv));
                        }
                        if let Some((_, cv)) = &trinket_canvas {
                            cv.present(trinket_win, tx, ty);
                            unsafe { ShowWindow(trinket_win, SW_SHOWNOACTIVATE) };
                            trinket_shown = Some((f.alert, tx, ty));
                        }
                    }
                } else if trinket_shown.take().is_some() {
                    trinket_canvas = None;
                    unsafe { ShowWindow(trinket_win, SW_HIDE) };
                }
            }

            // Sleep until the next tick or the next window message.
            let wait = if DRAGGING.load(Ordering::Relaxed) || trinket_animating {
                15
            } else if in_game || trinket_shown.is_some() {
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

    /// Registers the window class and creates the panel window, hidden.
    /// Returns a null handle on failure.
    unsafe fn create_window() -> HWND {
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
        CreateWindowExW(ex, class.as_ptr(), title.as_ptr(), WS_POPUP, 0, 0, 10, 10, std::ptr::null_mut(), std::ptr::null_mut(), hinst, std::ptr::null())
    }

    /// Creates a click-through layered window for the trinket reminder banner.
    unsafe fn create_trinket_window() -> HWND {
        let hinst = GetModuleHandleW(std::ptr::null());
        let class = wide(&format!("{}Trinket", crate::util::APP_ID));
        let wc = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(DefWindowProcW),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: std::ptr::null_mut(),
            hCursor: std::ptr::null_mut(),
            hbrBackground: std::ptr::null_mut(),
            lpszMenuName: std::ptr::null(),
            lpszClassName: class.as_ptr(),
        };
        RegisterClassW(&wc);
        let ex = WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
        let title = [0u16];
        CreateWindowExW(ex, class.as_ptr(), title.as_ptr(), WS_POPUP, 0, 0, 10, 10, std::ptr::null_mut(), std::ptr::null_mut(), hinst, std::ptr::null())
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
    unsafe fn game_window(panel: HWND) -> GameWindow {
        use windows_sys::Win32::Graphics::Gdi::ClientToScreen;
        let mut gw = GameWindow { pid: None, area: None, foreground: false, minimized: false };
        // Looked up once a second: it walks the whole process list.
        static PID: std::sync::Mutex<Option<(std::time::Instant, Option<u32>)>> = std::sync::Mutex::new(None);
        let pid = {
            let mut last = PID.lock().unwrap();
            match *last {
                Some((at, pid)) if at.elapsed() < std::time::Duration::from_secs(1) => pid,
                _ => {
                    let pid = crate::games::pid_of("league of legends.exe");
                    *last = Some((std::time::Instant::now(), pid));
                    pid
                }
            }
        };
        let Some(pid) = pid else { return gw };
        gw.pid = Some(pid);
        let h = find_game_window(pid);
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
        gw.foreground = fg_pid == pid || fg == panel;
        gw
    }

    /// Largest visible window of process `pid`. Walking every top-level
    /// window is costly at the loop's rate, so the last one found is reused
    /// while it is still a visible window of that process, and searched for
    /// again every 2 s (the game swaps its loading window for the real one).
    unsafe fn find_game_window(pid: u32) -> HWND {
        // (window, its process, when it was found); the handle as an integer
        // so the static is `Sync`.
        static CACHE: Mutex<Option<(isize, u32, Instant)>> = Mutex::new(None);
        let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((h, p, at)) = *cache {
            let h = h as HWND;
            let mut owner = 0u32;
            if p == pid && at.elapsed() < Duration::from_secs(2) && IsWindow(h) != 0 && IsWindowVisible(h) != 0 {
                GetWindowThreadProcessId(h, &mut owner);
                if owner == pid {
                    return h;
                }
            }
        }
        let mut s = Search { pid, best: std::ptr::null_mut(), area: 0 };
        EnumWindows(Some(enum_cb), &mut s as *mut Search as LPARAM);
        *cache = (!s.best.is_null()).then(|| (s.best as isize, pid, Instant::now()));
        s.best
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

    /// Summary of the overlay's state for the diagnostic log, compared on
    /// every tick and formatted only when it changed.
    #[derive(Clone, PartialEq, Debug)]
    struct Status {
        game: GameWindow,
        /// Snapshot: (team, players, enemies), `None` when the API is silent.
        api: Option<(String, usize, usize)>,
        /// Rows of the panel shown, `None` when it is hidden.
        rows: Option<usize>,
    }

    impl Status {
        fn of(gw: &GameWindow, live: Option<&LiveSnapshot>, scene: &Option<Scene>) -> Self {
            Status {
                game: gw.clone(),
                api: live.map(|s| (s.my_team.clone(), s.players.len(), s.enemies().count())),
                rows: scene.as_ref().map(|sc| sc.panel.rows.len()),
            }
        }

        /// One-line form written to the log.
        fn line(&self) -> String {
            let api = match &self.api {
                Some((team, players, enemies)) => format!("API ok, team {team:?}, {players} players, {enemies} enemies"),
                None => "API silent".into(),
            };
            let shown = match self.rows {
                Some(n) => format!("panel shown, {n} rows"),
                None => "panel hidden".into(),
            };
            let gw = &self.game;
            format!("game pid {:?}, window {:?}, foreground {}, minimized {} | {api} | {shown}", gw.pid, gw.area, gw.foreground, gw.minimized)
        }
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

    /// Brings the window in line with `scene`: repaint if it changed since
    /// `shown`, show or hide, and re-assert topmost.
    unsafe fn apply(panel: HWND, scene: &Option<Scene>, shown: Option<&Scene>, images: &mut Images) {
        // A drop clamped back to the previous position leaves the scene
        // unchanged: present it anyway, or the window stays where it was dropped.
        let changed = REPRESENT.swap(false, Ordering::Relaxed) || scene.as_ref() != shown;
        // Publish the scene for hit-testing in the window procedure.
        if let Ok(mut s) = SCENE.lock() {
            *s = scene.clone();
        }
        // When topmost was last re-asserted.
        static TOPMOST_AT: Mutex<Option<Instant>> = Mutex::new(None);
        match scene {
            Some(sc) => {
                let p = &sc.panel;
                if changed {
                    if let Some(c) = draw_panel(p, images) {
                        // During a drag, the window stays where the user put it.
                        let (x, y) = if DRAGGING.load(Ordering::Relaxed) { window_pos(panel) } else { (p.x, p.y) };
                        c.present(panel, x, y);
                    }
                }
                // Re-asserted often: the game regularly puts itself back on
                // top. Twice a second is enough, and at once when shown.
                let mut at = TOPMOST_AT.lock().unwrap_or_else(|e| e.into_inner());
                if shown.is_none() || at.is_none_or(|t| t.elapsed() >= Duration::from_millis(500)) {
                    ShowWindow(panel, SW_SHOWNOACTIVATE);
                    SetWindowPos(panel, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
                    *at = Some(Instant::now());
                }
            }
            None => {
                if IsWindowVisible(panel) != 0 {
                    ShowWindow(panel, SW_HIDE);
                }
            }
        }
    }

    /// Top-left corner of a window, in screen coordinates.
    unsafe fn window_pos(h: HWND) -> (i32, i32) {
        let mut r: RECT = std::mem::zeroed();
        GetWindowRect(h, &mut r);
        (r.left, r.top)
    }

    /// Paints the spell panel: the app's dark surface, one row per enemy
    /// (portrait, name, role and rune hints, then the two spells).
    fn draw_panel(p: &Panel, images: &mut Images) -> Option<Canvas> {
        let s = p.scale;
        let (w, h) = (p.width(), p.height());
        let c = Canvas::new(w, h)?;
        let (wf, hf) = (w as f32, h as f32);
        // Design units → pixels.
        let u = |v: f32| v * s;

        c.fill_round(0.0, 0.0, wf, hf, u(10.0), BG);
        c.stroke_round(0.5, 0.5, wf - 1.0, hf - 1.0, u(10.0), 1.0, BORDER);

        let mut top = px(PANEL_PAD, s) as f32;
        for r in &p.rows {
            let rh = row_h(r.key.is_empty(), s) as f32;
            // Info row: just a line of dim text.
            if r.key.is_empty() {
                c.text(&r.name, u(12.0), top, wf - u(24.0), rh, FONT, u(12.0), false, Align::Left, TEXT3);
                top += rh;
                continue;
            }
            // Rows with a spell on cooldown are tinted with the accent.
            if r.down() {
                c.fill_round(u(4.0), top + u(1.0), wf - u(8.0), rh - u(2.0), u(8.0), argb(24, 0xA7, 0x8B, 0xFF));
            }

            // Portrait: rounded square, as the champion images in the app.
            let size = u(32.0);
            let (ix, iy) = (u(10.0), top + (rh - size) / 2.0);
            c.fill_round(ix, iy, size, size, u(8.0), CONTROL);
            match images.get(&r.champ_id) {
                Some(img) => c.image_round(img, ix, iy, size, u(8.0)),
                // Portrait not downloaded yet: the champion's initial.
                None => {
                    let initial: String = r.name.chars().take(1).collect();
                    c.text(&initial, ix, iy, size, size, FONT_SEMI, u(13.0), false, Align::Center, TEXT2);
                }
            }

            // Name, then role · Lucidity · Cosmic, up to the spell cells.
            let tx = ix + size + u(10.0);
            let text_w = px(cell_x(0), s) as f32 - tx - u(4.0);
            c.text(&r.name, tx, top + u(6.0), text_w, u(18.0), FONT_SEMI, u(13.5), false, Align::Left, TEXT);
            let mut parts: Vec<(&str, u32)> = Vec::new();
            if !r.role.is_empty() {
                parts.push((&r.role, TEXT3));
            }
            for (on, label, color) in [(r.ionian, i18n::tr("Lucidity"), TEAL), (r.cosmic, i18n::tr("Cosmic"), ACCENT)] {
                if on {
                    if !parts.is_empty() {
                        parts.push((" · ", TEXT3));
                    }
                    parts.push((label, color));
                }
            }
            let (sy, sh, sz) = (top + u(24.0), u(15.0), u(11.0));
            let mut x = tx;
            for (text, color) in parts {
                c.text(text, x, sy, (tx + text_w - x).max(0.0), sh, FONT, sz, false, Align::Left, color);
                x += c.measure(text, FONT, sz, false);
            }

            // The two spells: plain icon when available; on cooldown, a
            // darkened icon with the remaining sweep, an accent ring and,
            // below it, the come-back time in game time (to type in chat).
            for (slot, cell) in r.spells.iter().take(2).enumerate() {
                let (x0, cw) = (px(cell_x(slot), s) as f32, px(CELL_W, s) as f32);
                let isz = u(26.0);
                let rad = u(7.0);
                // Centred in the row, unless a come-back time must fit below.
                let iy = if r.down() { top + u(4.0) } else { top + (rh - isz) / 2.0 };
                let ix = x0 + (cw - isz) / 2.0;
                match images.get(&cell.icon) {
                    Some(img) => c.image_round(img, ix, iy, isz, rad),
                    None => c.fill_round(ix, iy, isz, isz, rad, CONTROL),
                }
                if !cell.tracked {
                    c.fill_round(ix, iy, isz, isz, rad, argb(160, 0x11, 0x0E, 0x18));
                } else if cell.down {
                    c.fill_round(ix, iy, isz, isz, rad, argb(120, 0x0C, 0x0A, 0x11));
                    c.pie(ix + isz / 2.0, iy + isz / 2.0, isz * 0.42, cell.progress, argb(90, 0xA7, 0x8B, 0xFF));
                    c.stroke_round(ix, iy, isz, isz, rad, u(1.5), ACCENT);
                    c.text(&cell.right, x0, iy + isz + u(1.0), cw, u(13.0), FONT_SEMI, u(11.0), false, Align::Center, ACCENT);
                }
            }
            top += rh;
        }
        Some(c)
    }

    /// Part of the panel under the point (client coordinates).
    fn panel_hit(x: i32, y: i32) -> Hit {
        match SCENE.lock().ok().and_then(|s| s.clone()) {
            Some(sc) => hit_test(&sc.panel, x, y),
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
            REPRESENT.store(true, Ordering::Relaxed);
        }
    }

    /// Window procedure of the panel.
    unsafe extern "system" fn wndproc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        match msg {
            // A click must never activate the overlay: the game keeps focus.
            WM_MOUSEACTIVATE => MA_NOACTIVATE as LRESULT,
            WM_SETCURSOR => {
                let mut pt = POINT { x: 0, y: 0 };
                GetCursorPos(&mut pt);
                ScreenToClient(h, &mut pt);
                let cursor = match panel_hit(pt.x, pt.y) {
                    Hit::Spell(..) => IDC_HAND,
                    Hit::Row(_) | Hit::Edge => IDC_SIZEALL,
                    Hit::Nothing => IDC_ARROW,
                };
                SetCursor(LoadCursorW(std::ptr::null_mut(), cursor));
                1
            }
            WM_LBUTTONDOWN | WM_RBUTTONDOWN => {
                let (x, y) = client_point(lp);
                let right = msg == WM_RBUTTONDOWN;
                match panel_hit(x, y) {
                    Hit::Spell(row, slot) => push_input(Input::Row(row, Some(slot), right)),
                    Hit::Row(row) if right => push_input(Input::Row(row, None, true)),
                    // Anywhere else: start dragging. Remember where the panel
                    // was grabbed, and capture the mouse to follow it
                    // outside the window.
                    Hit::Row(_) | Hit::Edge if !right => {
                        let mut pt = POINT { x: 0, y: 0 };
                        GetCursorPos(&mut pt);
                        let (wx, wy) = window_pos(h);
                        if let Ok(mut g) = GRAB.lock() {
                            *g = (pt.x - wx, pt.y - wy);
                        }
                        DRAGGING.store(true, Ordering::Relaxed);
                        SetCapture(h);
                    }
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
    /// three sizes, over a grey-green background close to the game's map
    /// (`cargo test --release panel_png -- --ignored`, folder `LOOKOUT_PNG_DIR`).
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
        for (size, name) in ["S", "M", "L"].iter().enumerate() {
            let layout = Layout { size, ..Layout::default() };
            let p = preview_scene(&layout, game).panel;
            let c = draw_panel(&p, &mut Images::default()).unwrap();
            let mut px = c.pixels();
            for q in px.chunks_exact_mut(4) {
                let a = q[3] as u32;
                let bg = [40u32, 60, 50];
                let out = [q[2] as u32 + bg[0] * (255 - a) / 255, q[1] as u32 + bg[1] * (255 - a) / 255, q[0] as u32 + bg[2] * (255 - a) / 255];
                q.copy_from_slice(&[out[0].min(255) as u8, out[1].min(255) as u8, out[2].min(255) as u8, 255]);
            }
            image::RgbaImage::from_raw(c.w as u32, c.h as u32, px).unwrap().save(dir.join(format!("panel-{name}.png"))).unwrap();
        }
    }

    /// Visual test: shows the preview on top of the screen for 25 s
    /// (`cargo test --release overlay_look -- --ignored`).
    #[test]
    #[ignore]
    fn overlay_look() {
        unsafe {
            let panel = create_window();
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
                    if let Input::Moved(x, y) = i {
                        layout = moved_layout(layout, screen, x, y);
                    }
                }
                let scene = Some(preview_scene(&layout, screen));
                apply(panel, &scene, shown.as_ref(), &mut images);
                shown = scene;
                MsgWaitForMultipleObjects(0, std::ptr::null(), 0, 30, QS_ALLINPUT);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
            game_start: true,
        }
    }

    /// Come-back time of a champion's spell, if its timer is running (the
    /// fixture has no Riot IDs: keys are "champion/index").
    fn back(tr: &Tracker, champion: &str, spell: Spell) -> Option<f64> {
        let prefix = format!("{champion}/");
        tr.spells.iter().find(|((k, sp), _)| k.starts_with(&prefix) && *sp == spell).and_then(|(_, s)| s.back_at)
    }

    /// Enemies only, sorted by role, with their spells and assumed runes.
    #[test]
    fn rows_are_all_enemies_in_role_order() {
        let rows = spell_rows(&snap(), &Tracker::default(), 600.0);
        let names: Vec<_> = rows.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["Garen", "Lee Sin", "Jinx"]);
        assert_eq!((rows[0].role.as_str(), rows[0].ionian), ("Top", true));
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

    /// Two enemies on the same champion (One for All) have their own timers
    /// and their own level, boots and runes.
    #[test]
    fn same_champion_enemies_are_tracked_apart() {
        let mut s = snap();
        for p in s.players.iter_mut().filter(|p| p.team == "CHAOS") {
            p.champion = "Garen".into();
        }
        s.players[2].riot_id = "Top#EUW".into();
        let mut tr = Tracker::default();
        let rows = spell_rows(&s, &tr, s.now());
        assert_eq!(rows.iter().filter(|r| r.key == "Top#EUW").count(), 1);
        // Garen with Ionian boots (row 0): only their Flash starts.
        handle_click(&s, &rows, &mut tr, 0, Some(0), false);
        let rows = spell_rows(&s, &tr, s.now());
        assert_eq!(rows.iter().filter(|r| r.down()).count(), 1);
        let b = tr.spells[&("Top#EUW".to_string(), Spell::Flash)].back_at.unwrap();
        assert!((b - s.now() - timers::spell_cooldown(300.0, true, false)).abs() < 0.5);
        // Cosmic Insight toggled on one row only.
        handle_click(&s, &rows, &mut tr, 2, None, true);
        let rows = spell_rows(&s, &tr, s.now());
        assert_eq!(rows.iter().map(|r| r.cosmic).collect::<Vec<_>>(), [false, true, true]);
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

    /// Hit zones scale with the chosen size: spells are clickable, the rest
    /// of the panel is a drag handle.
    #[test]
    fn panel_hit_zones_follow_size() {
        let game = Area { x: 0, y: 0, w: 1920, h: 1080 };
        for size in 0..3 {
            let layout = Layout { size, ..Layout::default() };
            let p = panel_at(&layout, game, spell_rows(&snap(), &Tracker::default(), 600.0));
            let s = p.scale;
            let pad = px(PANEL_PAD, s);
            let row = px(ROW_H, s);
            assert_eq!(hit_test(&p, 5, 1), Hit::Edge);
            assert_eq!(hit_test(&p, 20, pad + 1), Hit::Row(0));
            assert_eq!(hit_test(&p, 20, pad + row + 1), Hit::Row(1));
            assert_eq!(hit_test(&p, px(cell_x(1) + 5, s), pad + 1), Hit::Spell(0, 1));
            assert_eq!(hit_test(&p, px(cell_x(0) + 5, s), pad + 1), Hit::Spell(0, 0));
            // Lee Sin's Smite: not tracked, only the row.
            assert_eq!(hit_test(&p, px(cell_x(0) + 5, s), pad + row + 1), Hit::Row(1));
            assert_eq!(hit_test(&p, 20, p.height() - 1), Hit::Edge);
            assert_eq!(hit_test(&p, 20, p.height()), Hit::Nothing);
            assert_eq!(hit_test(&p, -1, pad + 1), Hit::Nothing);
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
        // Size out of range: no panic.
        assert_eq!(Layout { size: 9, ..Layout::default() }.scale(), SIZES[2]);
    }

    /// `overlay.json`: missing keys take their default; the size saved by
    /// older versions is ignored (it now comes from the settings).
    #[test]
    fn layout_reads_partial_json() {
        let l: Layout = serde_json::from_str(r#"{"panel_x_pct":5.0,"size":0}"#).unwrap();
        assert_eq!(l, Layout { panel_x_pct: 5.0, ..Layout::default() });
        assert!(!serde_json::to_string(&l).unwrap().contains("size"));
    }

    /// The size comes from the settings, clamped to the known sizes.
    #[test]
    fn size_comes_from_settings() {
        let s = Settings { overlay_size: 7, ..Settings::default() };
        assert_eq!(Cfg::from(&s).size, SIZES.len() - 1);
        assert_eq!(Cfg::from(&Settings::default()).size, 1);
    }
}
