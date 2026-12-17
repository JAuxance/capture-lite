//! Main window of Lookout: the `App` state and nearly all of its egui UI.
//!
//! `App` is the `eframe::App` created by `main.rs`. It owns the database handle,
//! the settings, the recorder's shared state and event channel, and draws the
//! three top-level views: the library (sidebar + video grid), the player (video,
//! timeline, trimming, game events, YouTube upload) and the settings tabs. It
//! also runs the per-frame housekeeping: recorder events, toasts, global
//! hotkeys, the tray icon, updates and page/hero animations.
//!
//! Larger features live in the child modules declared below (`coach`, `coaching`,
//! `draw`, `export`, `inbox`, `live`, `notes_panel`, `snap`); each adds its own
//! `impl App` block and keeps its UI state in a dedicated struct held by `App`.

use crate::db::{Db, GameEvent, VideoRow};
use crate::i18n::{tr, trf, trk};
use crate::youtube::{self, Upload};
use std::sync::{Arc, Mutex};
use crate::hotkeys::{self, Hotkeys};
use crate::player::Player;
use crate::recorder::{self, Action, AppEvent, Shared};
use crate::settings::*;
use crate::theme::{self, ic, icf, p, Kind};
use crate::updater::{self, State as UpdateState};
use crate::remote::{self, client, host};
use crate::{audio, ffmpeg, highlight, paths, titles, util, window};
use eframe::egui::{
    self, pos2, vec2, Align, Align2, Color32, FontFamily, FontId, Layout, Margin, Rect, RichText, Rounding, Sense,
    Stroke, TextureHandle, TextureId, Ui,
};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

/// Collection shown in the library: one sidebar entry = one filter over the videos.
#[derive(Clone, PartialEq)]
enum Coll {
    /// Every video that is not in the trash.
    All,
    /// Videos starred by the user.
    Favorites,
    /// Recently deleted videos, kept until they are purged.
    Trash,
    /// Videos of one game, by game name.
    Game(String),
    /// Library of the followed player (Coach mode).
    Remote,
}

impl Coll {
    /// Icon (filled variant) of the page title.
    fn icon(&self) -> &'static str {
        match self {
            Coll::All => icf::MONITOR_PLAY,
            Coll::Favorites => icf::STAR,
            Coll::Trash => icf::TRASH,
            Coll::Game(_) => icf::GAME_CONTROLLER,
            Coll::Remote => icf::USER,
        }
    }

    /// Page title shown above the grid.
    fn title(&self) -> String {
        match self {
            Coll::All => tr("All videos").into(),
            Coll::Favorites => tr("Favorites").into(),
            Coll::Trash => tr("Recently deleted").into(),
            Coll::Game(g) => g.clone(),
            Coll::Remote => tr("Player").into(),
        }
    }

    /// Whether video `v` belongs to this collection. Trashed videos only ever
    /// show up in `Trash`. The `kind` strings are database values.
    fn matches(&self, v: &VideoRow) -> bool {
        match self {
            Coll::Trash => v.recycled(),
            _ if v.recycled() => false,
            Coll::All => true,
            Coll::Favorites => v.favorite,
            Coll::Game(g) => v.game.as_deref() == Some(g.as_str()),
            Coll::Remote => true,
        }
    }
}

/// Type filter of the library toolbar, on top of the collection.
#[derive(Clone, Copy, PartialEq, Default, Hash)]
enum KindFilter {
    #[default]
    All,
    Recordings,
    /// Excerpts cut in the player and instant clips.
    Clips,
}

impl KindFilter {
    /// The `kind` strings are database values: an instant clip is stored
    /// as "replay", an excerpt as "clip".
    fn matches(self, v: &VideoRow) -> bool {
        match self {
            KindFilter::All => true,
            KindFilter::Recordings => v.kind == "recording",
            KindFilter::Clips => v.kind == "clip" || v.kind == "replay",
        }
    }
}

/// Top-level page shown in the central area.
#[derive(Clone, Copy, PartialEq)]
enum View {
    /// Video grid of the current collection.
    Library,
    /// Video player for `App::player_video`.
    Player,
    /// Settings tabs.
    Settings,
    /// A page of the League client section.
    Client(league::Page),
}

/// Settings tabs.
#[derive(Clone, Copy, PartialEq, Default)]
enum SettingsTab {
    /// Appearance, language, startup, updates.
    #[default]
    General,
    /// Video and audio capture, automatic recording, recording shortcuts.
    Recording,
    /// Videos folder, storage, slimming, YouTube account.
    Library,
    /// Coaching over the network.
    Coach,
}

impl SettingsTab {
    /// Every tab in display order, with its icon and label (translated where drawn).
    /// League settings live on the League pages (see `league::Page`).
    const ALL: [(SettingsTab, &'static str, &'static str); 4] = [
        (SettingsTab::General, ic::SLIDERS_HORIZONTAL, trk("General")),
        (SettingsTab::Recording, ic::VIDEO_CAMERA, trk("Recording")),
        (SettingsTab::Library, ic::FILM_STRIP, trk("Library & storage")),
        (SettingsTab::Coach, ic::CHALKBOARD_TEACHER, trk("Coaching")),
    ];

    /// Short name used by snapshot mode (`settings-<name>`). Unknown names fall
    /// back to the General tab.
    fn from_snapshot(name: &str) -> Self {
        match name {
            "recording" | "capture" | "video" | "audio" | "advanced" => Self::Recording,
            "library" | "storage" => Self::Library,
            "coach" => Self::Coach,
            _ => Self::General,
        }
    }
}

/// What a library card shows about a video beyond its row (see `App::video_meta`).
#[derive(Clone)]
struct VideoMeta {
    /// Name and duration the entry was computed for.
    name: Option<String>,
    duration: f64,
    title: String,
    #[allow(dead_code)]
    kda: Option<(usize, usize, usize)>,
    /// League game: champion played and outcome, when known.
    champion: Option<String>,
    result: Option<titles::GameResult>,
    /// Skin played (0 = base skin), for the splash art.
    skin: u32,
    /// Best kill streak of the video, translated ("Triple kill").
    multikill: Option<String>,
}

/// Largest thumbnail side accepted, in pixels (local ones are 640 px wide).
const MAX_THUMB_SIDE: u32 = 2048;
/// Width thumbnails are scaled down to on load: the largest tile is about
/// this wide, and a followed player's thumbnails can be bigger.
const THUMB_LOAD_W: u32 = 640;
/// Thumbnail textures kept in memory; the ones not drawn for the longest
/// time are freed beyond this (each is about 0.5-0.9 MB of GPU memory).
const THUMB_CACHE: usize = 150;

/// What the library page's rows depend on (see `App::lib_cache`).
type LibKey = (u64, Coll, KindFilter, String);

/// Cached thumbnail of a video (see `App::thumbs`).
struct Thumb {
    /// `None` = no thumbnail could be loaded.
    tex: Option<TextureHandle>,
    /// Frame it was last drawn, for the eviction of the oldest ones.
    used: u64,
    /// Generating a missing thumbnail was already considered for this entry.
    gen_checked: bool,
}

/// Loads a thumbnail file into an image, scaled down to `THUMB_LOAD_W`.
/// Runs on the thumbnail thread: decoding a JPEG takes a few milliseconds,
/// too long for the UI thread while scrolling.
fn load_thumb(path: &std::path::Path) -> Option<egui::ColorImage> {
    // Dimensions are checked before decoding: a followed player's thumbnail
    // comes from another PC, and a texture larger than the GPU limit panics.
    let sane = image::ImageReader::open(path)
        .ok()
        .and_then(|r| r.with_guessed_format().ok())
        .and_then(|r| r.into_dimensions().ok())
        .is_some_and(|(w, h)| w > 0 && h > 0 && w <= MAX_THUMB_SIDE && h <= MAX_THUMB_SIDE);
    if !sane {
        return None;
    }
    let mut img = image::open(path).ok()?;
    if img.width() > THUMB_LOAD_W {
        img = img.resize(THUMB_LOAD_W, MAX_THUMB_SIDE, image::imageops::FilterType::Triangle);
    }
    let img = img.to_rgba8();
    let size = [img.width() as usize, img.height() as usize];
    Some(egui::ColorImage::from_rgba_unmultiplied(size, img.as_raw()))
}

/// Index of the instant clip hotkey for `App::capturing_hotkey`.
pub(crate) const HOTKEY_CLIP: usize = 0;
/// Index of the start / stop recording hotkey.
pub(crate) const HOTKEY_RECORD: usize = 1;
/// Index of the Mini Lookout / players overlay hotkey.
pub(crate) const HOTKEY_MINI: usize = 3;

/// Settings row with a keycap: a click starts capturing the next key press
/// for the hotkey `index` (`App::handle_hotkey_capture` stores it in the
/// draft), a second click cancels.
pub(crate) fn hotkey_row(g: &mut theme::Group<'_>, label: &str, sub: Option<&str>, index: usize, value: &str, capturing: &mut Option<usize>) {
    g.row(label, sub, |ui| {
        let active = *capturing == Some(index);
        let shown = if active { tr("Press a key…").to_string() } else if value.is_empty() { tr("None").into() } else { value.to_string() };
        if theme::keycap(ui, &shown, active).clicked() {
            *capturing = if active { None } else { Some(index) };
        }
        if !value.is_empty() && hotkeys::parse(value).is_err() {
            ui.label(RichText::new(tr("invalid")).size(11.0).color(p().red));
        }
    });
}

/// Which end of the trim range is being dragged on the timeline.
#[derive(Clone, Copy, PartialEq)]
enum TrimHandle {
    /// Start of the range.
    Start,
    /// End of the range.
    End,
}

/// Thumbnail flying from the tile to the player (opening) or back (closing).
struct Hero {
    /// Video the animation belongs to.
    uuid: String,
    /// Thumbnail texture; `None` if it was not loaded (nothing is drawn then).
    tex: Option<TextureId>,
    /// Rectangle of the tile in the grid (start when opening, target when closing).
    from: Rect,
    /// When the animation started.
    at: Instant,
    /// `true` for the player-to-tile direction.
    closing: bool,
}

/// Duration of the hero animation, in seconds.
const HERO_SECS: f32 = 0.30;

/// Champion images drawn over a League thumbnail (see `App::champ_texture`).
struct BandArt {
    /// Square champion portrait.
    portrait: Option<TextureId>,
    /// Centered splash art (16:9) of the skin played, with the horizontal
    /// position of the champion in it (0 = left edge, 1 = right edge).
    splash: Option<(TextureId, f32)>,
}

/// Paints `color` over the four corners of `rect` that fall outside a
/// rounding of `radius`, so square layers drawn on it look rounded.
fn mask_corners(painter: &egui::Painter, rect: Rect, radius: f32, color: Color32) {
    const STEPS: usize = 8;
    let mut mesh = egui::Mesh::default();
    // Each corner: the square corner point, then the arc that bounds it.
    for (corner, centre, start) in [
        (rect.left_top(), rect.left_top() + vec2(radius, radius), std::f32::consts::PI),
        (rect.right_top(), rect.right_top() + vec2(-radius, radius), -std::f32::consts::FRAC_PI_2),
        (rect.right_bottom(), rect.right_bottom() + vec2(-radius, -radius), 0.0),
        (rect.left_bottom(), rect.left_bottom() + vec2(radius, -radius), std::f32::consts::FRAC_PI_2),
    ] {
        let base = mesh.vertices.len() as u32;
        // The corner is pushed half a pixel out so anti-aliased edges are covered.
        let out = (corner - centre).normalized() * 0.5;
        mesh.colored_vertex(corner + out, color);
        for i in 0..=STEPS {
            let a = start + std::f32::consts::FRAC_PI_2 * i as f32 / STEPS as f32;
            mesh.colored_vertex(centre + vec2(a.cos(), a.sin()) * radius, color);
        }
        for i in 0..STEPS as u32 {
            mesh.add_triangle(base, base + 1 + i, base + 2 + i);
        }
    }
    painter.add(egui::Shape::mesh(mesh));
}

/// "Cinema" overlay of a League thumbnail: the splash art of the skin played
/// comes in from the right, the bottom darkens, and the portrait, champion
/// name and K/D/A sit on it; the result is a pill in the top-right corner and
/// the best multikill a yellow pill on the right. Every size follows the
/// thumbnail width (clamped), so small and large tiles keep the same look;
/// below 240 px the ratio and the multikill are left out.
/// `alpha` fades the whole overlay (0 = not drawn).
fn paint_game_band(painter: &egui::Painter, trect: Rect, meta: &VideoMeta, art: &BandArt, alpha: f32) {
    if alpha <= 0.0 {
        return;
    }
    let c = p();
    let fade = |col: Color32| col.gamma_multiply(alpha);
    let w = trect.width();
    let sz = |frac: f32, lo: f32, hi: f32| (w * frac).clamp(lo, hi);
    let roomy = w >= 240.0;
    let bold = |size: f32| FontId::new(size, theme::bold_family());

    // Splash art on the right 62 %, fading in over its left half.
    if let Some((tex, focus)) = art.splash {
        // Slight zoom centred on the champion (its place varies between
        // skins), keeping the area's aspect ratio; the source is 16:9.
        let area = Rect::from_min_max(pos2(trect.left() + w * 0.38, trect.top()), trect.max);
        let uv_h = 0.82_f32;
        let uv_w = (uv_h * area.aspect_ratio() * 9.0 / 16.0).min(1.0);
        let uv = Rect::from_min_size(pos2((focus - uv_w / 2.0).clamp(0.0, 1.0 - uv_w), 0.04), vec2(uv_w, uv_h));
        let mut mesh = egui::Mesh::with_texture(tex);
        let clear = Color32::from_white_alpha(0);
        let shown = Color32::WHITE.gamma_multiply(alpha);
        for (t, col) in [(0.0, clear), (0.5, shown), (1.0, shown)] {
            let x = area.left() + area.width() * t;
            let u = uv.left() + uv.width() * t;
            mesh.vertices.push(egui::epaint::Vertex { pos: pos2(x, area.top()), uv: pos2(u, uv.top()), color: col });
            mesh.vertices.push(egui::epaint::Vertex { pos: pos2(x, area.bottom()), uv: pos2(u, uv.bottom()), color: col });
        }
        for i in [0, 2] {
            mesh.add_triangle(i, i + 1, i + 3);
            mesh.add_triangle(i, i + 3, i + 2);
        }
        painter.add(egui::Shape::mesh(mesh));
    }

    // Bottom shade under the text: clear at a third, near black at the edge.
    let mut shade = egui::Mesh::default();
    let h = trect.height();
    for (t, a) in [(0.30, 0.0), (0.64, 0.62), (1.0, 0.94)] {
        let col = Color32::from_black_alpha((a * 255.0 * alpha) as u8);
        let y = trect.top() + h * t;
        shade.colored_vertex(pos2(trect.left(), y), col);
        shade.colored_vertex(pos2(trect.right(), y), col);
    }
    for i in [0, 2] {
        shade.add_triangle(i, i + 1, i + 3);
        shade.add_triangle(i, i + 3, i + 2);
    }
    painter.add(egui::Shape::mesh(shade));

    // Result pill, top right.
    let pad = sz(0.034, 7.0, 20.0);
    let edge = sz(0.026, 6.0, 14.0);
    if let Some(res) = meta.result {
        let (label, color) = match res {
            titles::GameResult::Victory => (tr("Victory"), c.green),
            titles::GameResult::Defeat => (tr("Defeat"), c.red),
            titles::GameResult::Remake => (tr("Remake"), Color32::from_rgb(0x9E, 0xA3, 0xAE)),
            titles::GameResult::Afk => (tr("AFK"), c.yellow),
            titles::GameResult::Ban => (tr("Ban"), Color32::from_rgb(0xC0, 0x84, 0xFC)),
        };
        let g = painter.layout_no_wrap(label.to_uppercase(), bold(sz(0.026, 9.0, 13.0)), fade(Color32::from_rgb(0x0C, 0x0B, 0x10)));
        let (px, py) = (sz(0.022, 6.0, 11.0), sz(0.009, 2.0, 5.0));
        let pill = Rect::from_min_size(pos2(trect.right() - edge - g.size().x - 2.0 * px, trect.top() + edge), g.size() + vec2(2.0 * px, 2.0 * py));
        painter.rect_filled(pill, Rounding::same(pill.height() / 2.0), fade(color));
        painter.galley(pill.min + vec2(px, py), g, Color32::WHITE);
    }

    // Portrait, bottom left: a rounded square, initials until it is downloaded.
    let side = sz(0.14, 26.0, 70.0);
    let portrait = Rect::from_min_size(pos2(trect.left() + pad, trect.bottom() - pad - side), vec2(side, side));
    let corner = Rounding::same(side * 0.22);
    match art.portrait {
        Some(tex) => {
            let mut img = egui::epaint::RectShape::filled(portrait, corner, fade(Color32::WHITE));
            img.fill_texture_id = tex;
            // The Data Dragon squares have a thin dark border: trimmed.
            img.uv = Rect::from_min_max(pos2(0.06, 0.06), pos2(0.94, 0.94));
            painter.add(img);
        }
        None => {
            painter.rect_filled(portrait, corner, fade(c.accent));
            let initials: String = meta.champion.as_deref().unwrap_or("?").chars().filter(|ch| ch.is_alphanumeric()).take(2).collect::<String>().to_uppercase();
            painter.text(portrait.center(), Align2::CENTER_CENTER, initials, bold(side * 0.36), fade(c.on_accent));
        }
    }

    // Name over the K/D/A, both bottom-aligned with the portrait.
    let x = portrait.right() + sz(0.026, 6.0, 14.0);
    let mut bottom = portrait.bottom();
    let mut right = x;
    if let Some((k, d, a)) = meta.kda {
        use egui::text::{LayoutJob, TextFormat};
        let big = |col: Color32| TextFormat { font_id: bold(sz(0.05, 11.0, 24.0)), color: fade(col), ..Default::default() };
        let sep = TextFormat { font_id: bold(sz(0.044, 10.0, 21.0)), color: fade(Color32::from_white_alpha(115)), ..Default::default() };
        let mut job = LayoutJob::default();
        job.append(&k.to_string(), 0.0, big(Color32::WHITE));
        job.append(" / ", 0.0, sep.clone());
        job.append(&d.to_string(), 0.0, big(c.red));
        job.append(" / ", 0.0, sep);
        job.append(&a.to_string(), 0.0, big(Color32::WHITE));
        if roomy {
            // Ratio as League shows it: (kills + assists) / deaths, "Perfect" without deaths.
            let ratio = if d == 0 { tr("Perfect").to_string() } else { format!("{:.2} KDA", (k + a) as f32 / d as f32) };
            job.append(&ratio, sz(0.016, 4.0, 10.0), TextFormat { font_id: bold(sz(0.028, 10.0, 14.0)), color: fade(Color32::from_white_alpha(180)), ..Default::default() });
        }
        let g = painter.layout_job(job);
        let top = bottom - g.size().y;
        right = right.max(x + g.size().x);
        painter.galley(pos2(x, top), g, Color32::WHITE);
        bottom = top + sz(0.006, 0.0, 3.0);
    }
    let name = util::truncate(meta.champion.as_deref().unwrap_or("League of Legends"), 14).to_uppercase();
    let name_g = painter.layout_no_wrap(name, bold(sz(0.064, 11.0, 32.0)), fade(Color32::WHITE));
    right = right.max(x + name_g.size().x);
    painter.galley(pos2(x, bottom - name_g.size().y), name_g, Color32::WHITE);

    // Best multikill: yellow pill on the right, when it does not run into the text.
    if let (Some(m), true) = (&meta.multikill, roomy) {
        let g = painter.layout_no_wrap(m.clone(), bold(sz(0.026, 9.0, 13.0)), fade(Color32::from_rgb(0x1A, 0x13, 0x05)));
        let (px, py) = (sz(0.022, 6.0, 11.0), sz(0.009, 2.0, 5.0));
        let size = g.size() + vec2(2.0 * px, 2.0 * py);
        let pill = Rect::from_min_size(pos2(trect.right() - pad - size.x, portrait.bottom() - size.y), size);
        if pill.left() > right + 8.0 {
            painter.rect_filled(pill, Rounding::same(sz(0.012, 4.0, 6.0)), fade(crate::theme::DARK.yellow));
            painter.galley(pill.min + vec2(px, py), g, Color32::WHITE);
        }
    }
}

/// Paints the flying thumbnail above the page, interpolated between `from` and
/// `to` by the eased progress `e`, with opacity `alpha`.
fn paint_hero(ctx: &egui::Context, tex: TextureId, from: Rect, to: Rect, e: f32, alpha: f32) {
    let rect = Rect::from_min_max(from.min + (to.min - from.min) * e, from.max + (to.max - from.max) * e);
    // Foreground layer: the thumbnail must pass over both the grid and the player.
    let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::new("hero")));
    let c = p();
    let shadow = egui::epaint::Shadow { offset: vec2(0.0, 10.0), blur: 30.0, spread: 0.0, color: c.shadow.gamma_multiply(alpha) };
    painter.add(shadow.as_shape(rect, Rounding::same(12.0)));
    let mut img = egui::epaint::RectShape::filled(rect, Rounding::same(12.0), Color32::WHITE.gamma_multiply(alpha));
    img.fill_texture_id = tex;
    img.uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
    painter.add(img);
    // Keep animating: egui only repaints on input unless asked to.
    ctx.request_repaint();
}

/// Transient message shown in a corner of the window.
struct Toast {
    /// Message text.
    text: String,
    /// Error styling (and a longer display time).
    error: bool,
    /// Start of the display period; drives expiry.
    at: Instant,
    /// Creation time (entry animation); `at` is pushed back when the message repeats.
    born: Instant,
}

/// Snapshot of the recorder state, copied out of `Shared` once per frame.
struct Status {
    /// The replay buffer is running.
    buffer: bool,
    /// Manual recording in progress: elapsed seconds and the game name, if known.
    recording: Option<(f64, Option<String>)>,
    /// FFmpeg is available.
    ffmpeg: bool,
}

/// Recording match-stats modal state (local snapshots open immediately; remote
/// snapshots fetch on demand over the peer connection).
#[derive(Clone)]
struct MatchModal {
    title: String,
    state: MatchModalState,
}

#[derive(Clone)]
enum MatchModalState {
    Loading(i64),
    Ready(Arc<crate::lcu::history::Game>, String),
    Error(String),
}

/// State of the main window. See the module header for the overall layout.
pub struct App {
    /// Snapshot mode (`LOOKOUT_SNAPSHOT`): see `snapshot.rs`.
    snap: Option<crate::snapshot::State>,
    /// Snapshot scene `league-overlay`: a sample game drawn in place of the app.
    overlay_demo: Option<(crate::lcu::ongoing::View, crate::lol::LiveSnapshot)>,
    /// Snapshot scene `league-loading`: the sample game as loading screen cards.
    loading_demo: bool,
    /// Settings tab currently shown.
    settings_tab: SettingsTab,
    /// UI state of the League client pages.
    league: league::ClientUi,
    /// Global smart search / command palette (`Ctrl+K`).
    palette: palette::PaletteState,
    /// egui context, kept so background threads and helpers can request repaints.
    ctx: egui::Context,
    /// Video database.
    db: Db,
    /// State shared with the recorder thread.
    shared: Shared,
    /// Events sent by the recorder and other background workers.
    rx: Receiver<AppEvent>,
    /// Registered global hotkeys; `None` until registered (or in snapshot mode).
    hotkeys: Option<Hotkeys>,
    /// Settings in effect.
    settings: Settings,
    /// Copy edited by the settings page; compared with `settings` to detect changes.
    draft: Settings,
    /// Current top-level page.
    view: View,
    /// Current library collection.
    coll: Coll,
    /// Library search text.
    search: String,
    /// Type filter of "All videos" (and of a game picked there).
    kind_filter: KindFilter,
    /// Every video of the database, trash included, as last loaded.
    videos: Vec<VideoRow>,
    /// Bumped whenever `videos` or what their titles depend on changes.
    lib_gen: u64,
    /// Library page rows and game filter entries, kept while the generation,
    /// collection, type filter and search are unchanged: building them clones
    /// every matching row, too much for each frame.
    lib_cache: Option<(LibKey, std::rc::Rc<Vec<VideoRow>>, std::rc::Rc<Vec<(String, usize)>>)>,
    /// Thumbnail textures by video UUID.
    thumbs: HashMap<String, Thumb>,
    /// UUIDs whose thumbnail generation was started, to start it only once.
    thumb_requested: HashSet<String>,
    /// Cache keys being decoded by the thumbnail thread.
    thumb_loading: HashSet<String>,
    /// Sends (cache key, file) to the thumbnail thread; started on first use.
    thumb_tx: Option<std::sync::mpsc::Sender<(String, PathBuf)>>,
    /// Images decoded by the thumbnail thread, waiting to become textures.
    thumb_inbox: Arc<Mutex<Vec<(String, Option<egui::ColorImage>)>>>,
    /// Messages currently on screen.
    toasts: Vec<Toast>,
    // Player
    /// Decoder/playback engine of the open video.
    player: Option<Player>,
    /// Video open in the player.
    player_video: Option<VideoRow>,
    /// Position being dragged on the timeline, in seconds.
    scrub: Option<f64>,
    /// Last seek sent to the player, to throttle seeks while scrubbing.
    last_seek: Instant,
    /// Trim range (start, end) in seconds while trim mode is on.
    trim: Option<(f64, f64)>,
    /// Trim handle being dragged.
    trim_drag: Option<TrimHandle>,
    /// New title being typed (`None` = not renaming).
    rename: Option<String>,
    /// Request focus on the rename field once when entering rename mode.
    rename_focus: bool,
    /// Playback speed popup is open in the player control bar.
    speed_menu_open: bool,
    /// Coach's video being opened (see `poll_opening`) and the slot its probe
    /// result arrives in.
    opening: Option<(VideoRow, Arc<Mutex<Option<Option<ffmpeg::Probe>>>>)>,
    /// The player is in fullscreen.
    fullscreen: bool,
    /// Fullscreen pull-down event timeline is expanded.
    fs_timeline_open: bool,
    /// Current animated/dragged open fraction (`0.0..=1.0`) of the fullscreen timeline.
    fs_timeline_t: f32,
    /// True while dragging the fullscreen pull-down handle.
    fs_timeline_dragging: bool,
    /// Volume and mute last chosen in the player, carried to the next video
    /// (for the session only).
    player_audio: (f32, bool),
    /// Last mouse movement, to auto-hide the controls in fullscreen.
    last_mouse_move: Instant,
    /// The delete confirmation dialog is open.
    confirm_delete: bool,
    /// Library selection mode ("Group delete" in a tile's menu): the uuids
    /// ticked so far. `None` when the mode is off.
    select: Option<HashSet<String>>,
    /// In the trash, the group "Delete" button was clicked once (armed).
    confirm_group_delete: bool,
    // Settings
    /// Audio output devices, for the settings combo box.
    outputs: Vec<String>,
    /// Audio input devices, for the settings combo box.
    inputs: Vec<String>,
    /// Apps currently producing sound (the "Recorded apps" setting).
    sound_apps: Vec<crate::appsound::SoundApp>,
    /// Index of the hotkey waiting for a key press, if any.
    capturing_hotkey: Option<usize>,
    /// The global hotkeys are unregistered for the capture (see `sync_hotkey_suspend`).
    hotkeys_suspended: bool,
    /// When to restart the capture after a settings change (debounce).
    restart_at: Option<Instant>,
    /// The FFmpeg status must be re-checked.
    ffmpeg_dirty: bool,
    // Game events + YouTube
    /// Game events (kills, deaths…) of the open video.
    events: Vec<GameEvent>,
    /// Cached `(ended_ms, game_id)` index of full League match snapshots stored in SQLite.
    match_snapshots: Vec<(f64, i64)>,
    /// Recording match-stats modal (local or remote).
    match_modal: Option<MatchModal>,
    /// YouTube URL of each uploaded video, by UUID.
    yt_urls: HashMap<String, String>,
    /// Uploads in progress, by video UUID.
    uploads: HashMap<String, Arc<Mutex<Upload>>>,
    /// "Publish to YouTube" dialog, when open.
    yt_dialog: Option<YtDialog>,
    /// Result slot of a YouTube sign-in in progress, filled by its thread.
    yt_connect: Option<Arc<Mutex<Option<Result<(String, String), String>>>>>,
    // Updates
    /// Updater state, shared with its worker thread.
    update: updater::Handle,
    /// Notification-area icon; `None` until created.
    tray: Option<window::Tray>,
    /// Coach mode UI state.
    coach: coach::CoachUi,
    /// Player annotations (drawing over the video).
    ann: draw::AnnUi,
    /// Reviews completed by coaches (player side).
    reviews: Vec<crate::db::Review>,
    /// Watch together: session in progress.
    live: Option<live::Live>,
    /// Watch together: invitations received (id, name, video).
    live_requests: Vec<(String, String, String)>,
    /// Title and KDA of the videos already shown, by uuid: both walk every game
    /// event, too much for each card on each frame. Emptied when the events,
    /// the settings or the language change.
    video_meta: std::cell::RefCell<HashMap<String, VideoMeta>>,
    /// Champion portraits and splash arts by icon-cache key (`champ-…`,
    /// `splash-…`); `None` = the file could not be decoded.
    champ_tex: HashMap<String, Option<(egui::TextureHandle, f32)>>,
    /// The player's side panel (notes, coaching) is open.
    panel_open: bool,
    /// Last page shown and the time it changed (entry animation).
    page: Option<((View, Coll), f64)>,
    /// Thumbnail of the tile clicked during this frame (start of the opening animation).
    hero_from: Option<(Rect, Option<TextureId>)>,
    /// Thumbnail in flight between the tile and the player.
    hero: Option<Hero>,
    /// Last rectangle of the video in the player.
    player_rect: Rect,
    /// Video preview of the hovered tile.
    preview: Option<crate::preview::Preview>,
    /// Hovered tile and since when (the preview starts after a short delay).
    hover_since: Option<(String, Instant)>,
    /// The preview's tile was hovered during this frame.
    hover_seen: bool,
    // 1.6.0: one state struct per module, each owned by its own file.
    /// Export dialog state (`app/export.rs`).
    export: export::ExportUi,
    /// Notes panel state (`app/notes_panel.rs`).
    notes: notes_panel::NotesUi,
    /// Coaching panel state (`app/coaching.rs`).
    coaching: coaching::CoachingUi,
    /// Review inbox state (`app/inbox.rs`).
    inbox: inbox::InboxUi,
}

/// Contents of the "Publish to YouTube" dialog.
struct YtDialog {
    /// Video to upload.
    uuid: String,
    /// YouTube title.
    title: String,
    /// YouTube description.
    description: String,
    /// YouTube privacy status, as the API value.
    privacy: &'static str,
}

/// Width of the expanded sidebar.
const SIDEBAR_W: f32 = 236.0;
/// Below this window width the sidebar folds to icons by itself.
const NARROW_W: f32 = 1000.0;
/// Width of the collapsed sidebar: icons only.
const SIDEBAR_FOLDED_W: f32 = 64.0;

mod account;
mod coach;
mod coaching;
mod draw;
mod export;
mod inbox;
mod live;
mod notes_panel;
mod snap;
mod league;
mod palette;

impl App {
    /// Builds the app: fonts and theme, initial state, then (outside snapshot
    /// mode) the background services.
    pub fn new(cc: &eframe::CreationContext, db: Db, shared: Shared, rx: Receiver<AppEvent>, settings: Settings) -> Self {
        theme::setup_fonts(&cc.egui_ctx);
        theme::apply(&cc.egui_ctx, Self::wants_dark(&settings));
        shared.lock().unwrap().ctx = Some(cc.egui_ctx.clone());
        let mut app = Self {
            ctx: cc.egui_ctx.clone(),
            // Filled by the `reload` below (both paths call it).
            videos: Vec::new(),
            lib_gen: 0,
            lib_cache: None,
            reviews: db.reviews(),
            db,
            hotkeys: None,
            draft: settings.clone(),
            settings,
            rx,
            view: View::Library,
            coll: Coll::All,
            search: String::new(),
            kind_filter: KindFilter::All,
            thumbs: HashMap::new(),
            thumb_requested: HashSet::new(),
            thumb_loading: HashSet::new(),
            thumb_tx: None,
            thumb_inbox: Default::default(),
            toasts: Vec::new(),
            player: None,
            player_video: None,
            scrub: None,
            last_seek: Instant::now(),
            trim: None,
            trim_drag: None,
            rename: None,
            rename_focus: false,
            speed_menu_open: false,
            opening: None,
            fullscreen: false,
            fs_timeline_open: false,
            fs_timeline_t: 0.0,
            fs_timeline_dragging: false,
            player_audio: (1.0, false),
            last_mouse_move: Instant::now(),
            confirm_delete: false,
            select: None,
            confirm_group_delete: false,
            outputs: Vec::new(),
            inputs: Vec::new(),
            sound_apps: Vec::new(),
            capturing_hotkey: None,
            hotkeys_suspended: false,
            restart_at: None,
            ffmpeg_dirty: false,
            events: Vec::new(),
            match_snapshots: Vec::new(),
            match_modal: None,
            yt_urls: HashMap::new(),
            uploads: HashMap::new(),
            yt_dialog: None,
            yt_connect: None,
            update: updater::new_handle(),
            tray: None,
            coach: coach::CoachUi::default(),
            ann: draw::AnnUi::default(),
            live: None,
            live_requests: Vec::new(),
            video_meta: Default::default(),
            champ_tex: HashMap::new(),
            panel_open: false,
            page: None,
            hero_from: None,
            hero: None,
            player_rect: Rect::NOTHING,
            preview: None,
            hover_since: None,
            hover_seen: false,
            export: Default::default(),
            notes: Default::default(),
            coaching: Default::default(),
            inbox: Default::default(),
            shared,
            snap: crate::snapshot::active().then(Default::default),
            overlay_demo: None,
            loading_demo: false,
            settings_tab: SettingsTab::General,
            league: Default::default(),
            palette: Default::default(),
        };
        window::init(cc);
        // Snapshot mode: no tray, updater, hotkeys or network; just load the data.
        if app.snap.is_some() {
            app.reload();
            return app;
        }
        crate::lcu::spawn(cc.egui_ctx.clone());
        match window::create_tray(app.shared.clone()) {
            Ok(t) => app.tray = Some(t),
            Err(e) => app.toast(trf("Notification area icon unavailable: {e}", &[("e", &e)]), true),
        }
        updater::spawn_auto(&app.update, &app.ctx);
        relaunch_watch(app.shared.clone(), app.update.clone());
        crate::mini::bind(app.shared.clone(), app.ctx.clone());
        crate::mini::spawn_watcher();
        match Hotkeys::new(app.shared.clone()) {
            Ok(mut hk) => {
                for e in hk.apply(&app.settings) {
                    app.toast(e, true);
                }
                app.hotkeys = Some(hk);
            }
            Err(e) => app.toast(trf("Global hotkeys unavailable: {e}", &[("e", &e)]), true),
        }
        if app.shared.lock().unwrap().ffmpeg.is_none() {
            app.toast(tr("FFmpeg not found: set its path in Settings › Recording.").into(), true);
        }
        app.reload();
        app.coach_init();
        crate::remote::notice::start(app.notify(), !app.db.contacts().is_empty());
        // Re-register on every launch so the autostart entry follows the
        // executable if it was moved or reinstalled.
        if app.settings.launch_at_startup {
            util::set_autostart(true);
        }
        if std::env::args().any(|a| a == "--minimized") {
            if app.settings.close_to_tray && app.tray.is_some() {
                window::hide(); // launched at Windows startup: straight to the background
            } else {
                app.ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
            }
        }
        app
    }

    /// Game events that fall inside the video, in seconds from its start.
    fn video_events(&self, v: &VideoRow) -> Vec<(f64, GameEvent)> {
        let Some(start) = v.start_ms else { return vec![] };
        highlight::video_events(self.events_for(v), start, v.duration)
    }

    /// Title and KDA of a video, computed once (see `video_meta`).
    fn meta_of(&self, v: &VideoRow) -> VideoMeta {
        if let Some(m) = self.video_meta.borrow().get(&v.uuid) {
            if m.name == v.name && m.duration == v.duration {
                return m.clone();
            }
        }
        let (champion, result) = self.champion_and_result(v);
        let events: Vec<GameEvent> = self.video_events(v).into_iter().map(|(_, e)| e).collect();
        let m = VideoMeta {
            multikill: titles::best_multikill(&events).map(|m| tr(m).to_string()),
            name: v.name.clone(),
            duration: v.duration,
            title: self.compute_title(v),
            kda: self.compute_kda(v),
            champion: champion.map(str::to_string),
            result: result.and_then(titles::parse_result),
            skin: self.skin_of(v),
        };
        self.video_meta.borrow_mut().insert(v.uuid.clone(), m.clone());
        m
    }

    /// Displayed name: the one chosen by hand, otherwise the automatic title.
    fn title_of(&self, v: &VideoRow) -> String {
        self.meta_of(v).title
    }

    fn compute_title(&self, v: &VideoRow) -> String {
        let has_custom_name = v.name.as_ref().is_some_and(|n| !n.trim().is_empty());
        if has_custom_name || !self.settings.auto_titles {
            return v.display_name();
        }
        let (champion, result) = self.champion_and_result(v);
        let events: Vec<GameEvent> = self.video_events(v).into_iter().map(|(_, e)| e).collect();
        titles::auto_title(util::kind_label(&v.kind), v.kind == "recording", v.game.as_deref(), champion, result, &events, &util::fmt_date_long(v.created_ms))
    }

    /// Champion played and stored result label of a League video, when recorded.
    fn champion_and_result(&self, v: &VideoRow) -> (Option<&str>, Option<&str>) {
        let (Some(start), Some("League of Legends")) = (v.start_ms, v.game.as_deref()) else { return (None, None) };
        let end = start + v.duration * 1000.0;
        // A clip can start after the champion was announced: look back into the
        // game (up to two hours before the video).
        let earliest = start - 2.0 * 3_600_000.0;
        let events = self.events_for(v);
        let champion = events.iter().rev().find(|e| e.kind == titles::KIND_CHAMPION && e.ts <= end && e.ts >= earliest).map(|e| e.label.as_str());
        // End-of-game results from the League client can land shortly after the
        // recording stopped; allow a grace window after `end`.
        let result_grace = if v.kind == "recording" { 120_000.0 } else { 15_000.0 };
        let result = events
            .iter()
            .find(|e| e.kind == titles::KIND_RESULT && e.ts >= start && e.ts <= end + result_grace)
            .map(|e| e.label.as_str());
        (champion, result)
    }

    /// Skin played in a League video's game (0 = base skin or not recorded),
    /// looked up like the champion.
    fn skin_of(&self, v: &VideoRow) -> u32 {
        let Some(start) = v.start_ms else { return 0 };
        let end = start + v.duration * 1000.0;
        let earliest = start - 2.0 * 3_600_000.0;
        self.events_for(v)
            .iter()
            .rev()
            .find(|e| e.kind == titles::KIND_SKIN && e.ts <= end && e.ts >= earliest)
            .and_then(|e| e.label.parse().ok())
            .unwrap_or(0)
    }

    /// Kills, deaths and assists counted from the video's game events; `None`
    /// when the video has no events at all.
    fn compute_kda(&self, v: &VideoRow) -> Option<(usize, usize, usize)> {
        let evs = self.video_events(v);
        if evs.is_empty() {
            return None;
        }
        let n = |k: &str| evs.iter().filter(|(_, e)| e.kind == k).count();
        Some((n("kill"), n("death"), n("assist")))
    }

    // ================================================================ YouTube

    /// Opens the "Publish to YouTube" dialog for `v`, pre-filled with its title.
    /// Requires a connected YouTube account.
    fn open_yt_dialog(&mut self, v: &VideoRow) {
        if self.settings.yt_refresh_token.is_empty() {
            self.toast(tr("Connect your YouTube account in Settings first").into(), true);
            return;
        }
        self.yt_dialog = Some(YtDialog { uuid: v.uuid.clone(), title: self.title_of(v), description: String::new(), privacy: "unlisted" });
    }

    /// Starts the upload described by dialog `d` on a worker thread; progress
    /// and the result are shared through `self.uploads`.
    fn start_upload(&mut self, d: YtDialog) {
        let Some(v) = self.videos.iter().find(|v| v.uuid == d.uuid).cloned() else { return };
        let state = Arc::new(Mutex::new(Upload::Running(0.0)));
        self.uploads.insert(v.uuid.clone(), state.clone());
        let req = youtube::Request {
            client_id: self.settings.yt_client_id.clone(),
            client_secret: self.settings.yt_client_secret.clone(),
            refresh_token: self.settings.yt_refresh_token.clone(),
            title: d.title,
            description: d.description,
            privacy: d.privacy,
        };
        let ctx = self.ctx.clone();
        let uuid = v.uuid.clone();
        std::thread::spawn(move || {
            let res = youtube::upload(&req, std::path::Path::new(&v.path), &state);
            *state.lock().unwrap() = match res {
                Ok(url) => {
                    // Persist the URL from the worker with its own connection, so
                    // it is saved even if the window is closed before the UI
                    // polls the result.
                    if let Ok(db) = Db::open(&paths::get().db) {
                        let _ = db.set_youtube(&uuid, &url);
                    }
                    Upload::Done(url)
                }
                Err(e) => Upload::Failed(e),
            };
            ctx.request_repaint();
        });
    }

    /// Tracks the uploads in progress (toast when one ends) and the YouTube
    /// sign-in, if one is pending.
    fn poll_uploads(&mut self) {
        // Collect first: `self.uploads` cannot be modified while iterating it.
        let mut finished = Vec::new();
        for (uuid, st) in &self.uploads {
            match &*st.lock().unwrap() {
                Upload::Done(url) => finished.push((uuid.clone(), Ok(url.clone()))),
                Upload::Failed(e) => finished.push((uuid.clone(), Err(e.clone()))),
                _ => {}
            }
        }
        for (uuid, r) in finished {
            self.uploads.remove(&uuid);
            match r {
                Ok(url) => {
                    self.ctx.copy_text(url.clone());
                    self.yt_urls.insert(uuid, url.clone());
                    self.toast(trf("Live on YouTube · link copied\n{url}", &[("url", &url)]), false);
                }
                Err(e) => self.toast(trf("YouTube upload failed: {e}", &[("e", &e)]), true),
            }
        }
        if let Some(c) = self.yt_connect.clone() {
            let done = c.lock().unwrap().take();
            if let Some(r) = done {
                self.yt_connect = None;
                match r {
                    Ok((token, channel)) => {
                        self.draft.yt_refresh_token = token;
                        self.draft.yt_channel = channel.clone();
                        self.apply_settings();
                        self.toast(trf("Connected to {channel}", &[("channel", &channel)]), false);
                    }
                    Err(e) => self.toast(trf("YouTube sign-in: {e}", &[("e", &e)]), true),
                }
            }
        }
        // Worker threads only fill shared slots: poll them a few times a second
        // while something is pending.
        if !self.uploads.is_empty() || self.yt_connect.is_some() {
            self.ctx.request_repaint_after(Duration::from_millis(300));
        }
    }

    /// Draws the "Publish to YouTube" dialog, if open.
    fn yt_dialog_ui(&mut self, ctx: &egui::Context) {
        // Taken out of `self` for the frame and put back at the end unless the
        // dialog was closed or submitted.
        let Some(mut d) = self.yt_dialog.take() else { return };
        let mut keep = true;
        let mut send = false;
        // Dimming veil behind the dialog; clicking it closes the dialog.
        egui::Area::new(egui::Id::new("yt-veil")).order(egui::Order::Foreground).fixed_pos(pos2(0.0, 0.0)).show(ctx, |ui| {
            let r = ctx.screen_rect();
            ui.painter().rect_filled(r, Rounding::ZERO, Color32::from_black_alpha((110.0 * theme::anim::appear(ctx, egui::Id::new("yt-dlg"))) as u8));
            if ui.allocate_rect(r, Sense::click()).clicked() {
                keep = false;
            }
        });
        egui::Area::new(egui::Id::new("yt-sheet")).order(egui::Order::Tooltip).anchor(Align2::CENTER_CENTER, vec2(0.0, 14.0 * (1.0 - theme::anim::appear(ctx, egui::Id::new("yt-dlg"))))).show(ctx, |ui| {
            theme::popup_frame()
                .multiply_with_opacity(theme::anim::appear(ctx, egui::Id::new("yt-dlg")))
                .show(ui, |ui| {
                    ui.multiply_opacity(theme::anim::appear(ctx, egui::Id::new("yt-dlg")));
                    ui.set_width(420.0);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(ic::YOUTUBE_LOGO).size(22.0).color(Color32::from_rgb(0xFF, 0x30, 0x30)));
                        ui.label(theme::bold(tr("Publish to YouTube"), 16.0));
                    });
                    ui.add_space(14.0);
                    ui.label(theme::secondary(tr("Title"), 12.0));
                    // YouTube rejects titles longer than 100 characters.
                    ui.add(egui::TextEdit::singleline(&mut d.title).desired_width(f32::INFINITY).char_limit(100).margin(vec2(8.0, 6.0)));
                    ui.add_space(8.0);
                    ui.label(theme::secondary(tr("Description"), 12.0));
                    ui.add(egui::TextEdit::multiline(&mut d.description).desired_width(f32::INFINITY).desired_rows(3).margin(vec2(8.0, 6.0)));
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        ui.label(theme::secondary(tr("Visibility"), 12.0));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            // The first element of each pair is the YouTube API value.
                            theme::segmented(ui, &mut d.privacy, &[("private", tr("Private||video")), ("unlisted", tr("Unlisted")), ("public", tr("Public"))]);
                        });
                    });
                    ui.add_space(16.0);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if theme::button(ui, Kind::Primary, Some(ic::UPLOAD_SIMPLE), tr("Publish")).clicked() {
                            send = true;
                        }
                        if theme::button(ui, Kind::Secondary, None, tr("Cancel")).clicked() {
                            keep = false;
                        }
                    });
                });
        });
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            keep = false;
        }
        if send {
            self.start_upload(d);
        } else if keep {
            self.yt_dialog = Some(d);
        }
    }

    /// Returns the cached Riot `game_id` corresponding to recording `v`, if any
    /// (works for both local recordings and a connected player's library).
    pub(super) fn match_game_id_of(&self, v: &VideoRow) -> Option<i64> {
        if let Some(g) = v.game.as_deref() {
            if !g.eq_ignore_ascii_case("League of Legends") {
                return None;
            }
        }
        let start = v.start_ms.unwrap_or(v.created_ms - v.duration * 1000.0);
        let end = start + v.duration * 1000.0;
        let lo = start - 120_000.0;
        let hi = end + 240_000.0;
        let pick = |snaps: &[(f64, i64)]| {
            snaps
                .iter()
                .filter(|&&(ended_ms, _)| ended_ms >= lo && ended_ms <= hi)
                .min_by(|a, b| (a.0 - end).abs().total_cmp(&(b.0 - end).abs()))
                .map(|&(_, id)| id)
        };
        if is_remote(v) {
            let snaps = self.coach.remote.as_ref()?.match_snapshots();
            pick(&snaps)
        } else {
            pick(&self.match_snapshots)
        }
    }

    /// Loads the saved match snapshot for `v` (from local SQLite or from the
    /// connected peer) and opens the stats modal.
    pub(super) fn open_match_stats(&mut self, v: &VideoRow) {
        let Some(game_id) = self.match_game_id_of(v) else { return };
        let title = self.title_of(v);
        if is_remote(v) {
            let Some(session) = self.coach.remote.clone() else { return };
            let state = match session.poll_match_snapshot(game_id) {
                Some(Ok(reply)) => match serde_json::from_str::<serde_json::Value>(&reply.json)
                    .ok()
                    .and_then(|val| crate::lcu::history::parse_lcu_game(&val))
                {
                    Some(game) => MatchModalState::Ready(Arc::new(game), reply.puuid),
                    None => MatchModalState::Error(tr("Not available").into()),
                },
                Some(Err(e)) => MatchModalState::Error(e),
                None => {
                    session.request_match_snapshot(game_id);
                    MatchModalState::Loading(game_id)
                }
            };
            self.match_modal = Some(MatchModal { title, state });
            return;
        }
        let Some((puuid, json)) = self.db.match_snapshot(game_id) else { return };
        let Ok(val) = serde_json::from_str::<serde_json::Value>(&json) else { return };
        let Some(game) = crate::lcu::history::parse_lcu_game(&val) else { return };
        self.match_modal = Some(MatchModal {
            title,
            state: MatchModalState::Ready(Arc::new(game), puuid),
        });
    }

    /// Centered modal showing the full 10-player scoreboard of a recording.
    fn match_modal_ui(&mut self, ctx: &egui::Context) {
        let Some(mut modal) = self.match_modal.clone() else { return };
        // Poll pending remote fetch.
        if let MatchModalState::Loading(game_id) = modal.state {
            if let Some(res) = self.coach.remote.as_ref().and_then(|s| s.poll_match_snapshot(game_id)) {
                modal.state = match res {
                    Ok(reply) => match serde_json::from_str::<serde_json::Value>(&reply.json)
                        .ok()
                        .and_then(|val| crate::lcu::history::parse_lcu_game(&val))
                    {
                        Some(game) => MatchModalState::Ready(Arc::new(game), reply.puuid),
                        None => MatchModalState::Error(tr("Not available").into()),
                    },
                    Err(e) => MatchModalState::Error(e),
                };
                self.match_modal = Some(modal.clone());
            } else {
                ctx.request_repaint_after(Duration::from_millis(80));
            }
        }
        let mut keep = true;
        let mut open_player: Option<String> = None;
        let appear = theme::anim::appear(ctx, egui::Id::new("match-dlg"));
        // Dimming veil behind the modal; clicking outside closes it.
        egui::Area::new(egui::Id::new("match-veil"))
            .order(egui::Order::Foreground)
            .fixed_pos(pos2(0.0, 0.0))
            .show(ctx, |ui| {
                let r = ctx.screen_rect();
                ui.painter().rect_filled(r, Rounding::ZERO, Color32::from_black_alpha((128.0 * appear) as u8));
                if ui.allocate_rect(r, Sense::click()).clicked() {
                    keep = false;
                }
            });
        // Modal on the same Foreground order (submitted after the veil so it sits
        // on top), leaving `Order::Tooltip` free for item/rune hover tooltips.
        let screen = ctx.screen_rect();
        let modal_w = (screen.width() - 80.0).clamp(640.0, 1140.0);
        let modal_h = (screen.height() - 80.0).clamp(380.0, 820.0);
        egui::Area::new(egui::Id::new("match-sheet"))
            .order(egui::Order::Foreground)
            .anchor(Align2::CENTER_CENTER, vec2(0.0, 14.0 * (1.0 - appear)))
            .show(ctx, |ui| {
                theme::popup_frame().multiply_with_opacity(appear).show(ui, |ui| {
                    ui.multiply_opacity(appear);
                    ui.set_width(modal_w);
                    ui.set_max_height(modal_h);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(ic::CHART_BAR).size(18.0).color(p().text));
                        ui.add_space(4.0);
                        ui.label(theme::bold(&modal.title, 15.0));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if theme::icon_button(ui, ic::X, false, tr("Close")).clicked() {
                                keep = false;
                            }
                        });
                    });
                    ui.add_space(10.0);
                    match &modal.state {
                        MatchModalState::Loading(_) => {
                            ui.vertical_centered(|ui| {
                                ui.add_space(48.0);
                                ui.add(egui::Spinner::new().size(22.0));
                                ui.add_space(8.0);
                                ui.label(theme::secondary(tr("Loading…"), 12.5));
                                ui.add_space(48.0);
                            });
                        }
                        MatchModalState::Error(msg) => {
                            ui.vertical_centered(|ui| {
                                ui.add_space(36.0);
                                ui.label(theme::secondary(msg, 13.0));
                                ui.add_space(36.0);
                            });
                        }
                        MatchModalState::Ready(game, me) => {
                            egui::ScrollArea::vertical()
                                .id_salt("match-modal-scroll")
                                .max_height((modal_h - 56.0).max(200.0))
                                .auto_shrink([false, true])
                                .show(ui, |ui| {
                                    if let Some((puuid, _label)) = league::history::match_details(ui, game, me, modal_w - 14.0) {
                                        open_player = Some(puuid);
                                    }
                                });
                        }
                    }
                });
            });
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            keep = false;
        }
        if let Some(puuid) = open_player {
            self.match_modal = None;
            self.close_player();
            self.league.history.open(&puuid, None);
            self.view = View::Client(league::Page::History);
        } else if !keep {
            self.match_modal = None;
        }
    }

    /// Whether the dark theme should be used, resolving "System" against the
    /// current Windows setting.
    fn wants_dark(s: &Settings) -> bool {
        match s.appearance {
            Appearance::Dark => true,
            Appearance::Light => false,
            Appearance::System => theme::system_dark(),
        }
    }

    /// Shows a transient message (`error` selects the error style). At most
    /// four are kept; the oldest is dropped.
    fn toast(&mut self, text: String, error: bool) {
        // Same message already on screen: extend it instead of stacking another one.
        if let Some(t) = self.toasts.iter_mut().find(|t| t.text == text) {
            t.at = Instant::now();
            return;
        }
        self.toasts.push(Toast { text, error, at: Instant::now(), born: Instant::now() });
        if self.toasts.len() > 4 {
            self.toasts.remove(0);
        }
    }

    /// Re-reads everything the UI caches from the database (videos, events,
    /// reviews, YouTube links, annotations).
    fn reload(&mut self) {
        // Connected coaches see the change right away (trash…).
        host::library_changed();
        self.videos = self.db.list();
        self.events = self.db.all_events();
        self.match_snapshots = self.db.match_snapshot_index();
        self.video_meta.borrow_mut().clear();
        self.lib_gen += 1;
        self.reviews = self.db.reviews();
        self.yt_urls = self.db.youtube_urls();
        self.ann.annotated = self.db.annotated_videos();
        // Keep the open video's row in sync (renamed, starred…).
        if let Some(pv) = &self.player_video {
            if let Some(v) = self.videos.iter().find(|v| v.uuid == pv.uuid) {
                self.player_video = Some(v.clone());
            }
        }
    }

    /// Reads the recorder status under a short lock.
    fn status(&self) -> Status {
        let r = self.shared.lock().unwrap();
        Status {
            buffer: r.is_running(),
            recording: r.recording.as_ref().map(|s| (s.started.elapsed().as_secs_f64(), s.game.clone())),
            ffmpeg: r.ffmpeg.is_some(),
        }
    }

    /// Drains the events sent by the recorder and the other background workers.
    fn process_events(&mut self) {
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                AppEvent::VideoSaved { uuid, kind, open } => {
                    // Forget any cached "no thumbnail" so it is loaded again.
                    self.thumbs.remove(&uuid);
                    self.reload();
                    // End of a game: the video opens, so the message would be redundant.
                    let opened = open
                        && self.player.is_none()
                        && match self.videos.iter().find(|v| v.uuid == uuid).cloned() {
                            Some(v) => {
                                self.open_player(v);
                                self.player.is_some()
                            }
                            None => false,
                        };
                    if !opened {
                        // One sentence per kind (`kind` is a database value).
                        let msg = match kind.as_str() {
                            "replay" => tr("Replay saved to the library"),
                            "recording" => tr("Recording saved to the library"),
                            "clip" => tr("Clip saved to the library"),
                            _ => tr("Video saved to the library"),
                        };
                        self.toast(msg.into(), false);
                    }
                }
                AppEvent::ThumbReady(uuid) => {
                    // Drop both cache entries (local and `r:` remote key) so the
                    // new file is read on the next frame.
                    self.thumbs.remove(&uuid);
                    self.thumbs.remove(&format!("r:{uuid}"));
                }
                AppEvent::LibraryChanged => self.reload(),
                AppEvent::Error(e) => self.toast(e, true),
                AppEvent::Info(i) => self.toast(i, false),
                // Free the decoder (and the GPU/CPU it uses) while a game runs.
                AppEvent::GameStarted => self.close_player(),
                AppEvent::Coach(ev) => self.coach_event(ev),
            }
        }
    }

    // ================================================================ Thumbnails

    /// Texture of the video's thumbnail, loaded from disk on first use and
    /// cached. For a local video without a thumbnail file, one is generated in
    /// the background (once) and `ThumbReady` invalidates the cache entry.
    fn thumb(&mut self, v: &VideoRow) -> Option<TextureId> {
        let remote = is_remote(v);
        // Remote videos get an `r:` prefix so a followed player's UUIDs can
        // never collide with local ones in the cache.
        let key = if remote { format!("r:{}", v.uuid) } else { v.uuid.clone() };
        // A player's video: its thumbnail comes with their library, never generated here.
        let path = match (&self.coach.remote, remote) {
            (Some(s), true) => s.thumb_dir().join(format!("{}.jpg", v.uuid)),
            _ => paths::get().thumbs.join(format!("{}.jpg", v.uuid)),
        };
        self.receive_thumbs();
        let frame = self.ctx.cumulative_pass_nr();
        let Some(t) = self.thumbs.get_mut(&key) else {
            // Not loaded yet: decoded on the thumbnail thread, placeholder meanwhile.
            if self.thumb_loading.insert(key.clone()) {
                let (inbox, ctx) = (self.thumb_inbox.clone(), self.ctx.clone());
                let tx = self.thumb_tx.get_or_insert_with(|| {
                    let (tx, rx) = std::sync::mpsc::channel::<(String, PathBuf)>();
                    std::thread::spawn(move || {
                        for (key, path) in rx {
                            let img = load_thumb(&path);
                            inbox.lock().unwrap().push((key, img));
                            ctx.request_repaint();
                        }
                    });
                    tx
                });
                let _ = tx.send((key, path));
            }
            return None;
        };
        t.used = frame;
        if t.tex.is_none() && !t.gen_checked && !remote {
            // `None` is cached too, so a missing file is not re-read every
            // frame; generating it is considered once per entry (the entry is
            // dropped when FFmpeg is located again, see `maybe_restart`).
            t.gen_checked = true;
            if !self.thumb_requested.contains(&v.uuid) {
                if let Some(job) = self.shared.lock().unwrap().job_ctx() {
                    // Marked only once a job really starts: without FFmpeg it is
                    // tried again when FFmpeg is found.
                    self.thumb_requested.insert(v.uuid.clone());
                    let (uuid, src) = (v.uuid.clone(), PathBuf::from(&v.path));
                    let at = highlight::thumb_time(v.duration, &self.video_events(v));
                    std::thread::spawn(move || {
                        if ffmpeg::thumbnail(&job.ffmpeg, &src, &path, at).is_ok() {
                            job.send(AppEvent::ThumbReady(uuid));
                        }
                    });
                }
            }
        }
        self.thumbs.get(&key).and_then(|t| t.tex.as_ref()).map(|t| t.id())
    }

    /// Texture of a champion image from the icon cache (`key`: `champ-<name>`
    /// or `splash-<name>`, see `icons::champion_key`), with the horizontal
    /// position of its subject (see `icons::subject_x`; 0.5 for portraits).
    /// Downloaded in the background on first use; `None` until then, with
    /// redraws while it runs.
    fn champ_texture(&mut self, key: &str) -> Option<(TextureId, f32)> {
        if let Some(t) = self.champ_tex.get(key) {
            return t.as_ref().map(|(t, x)| (t.id(), *x));
        }
        let Some(path) = crate::overlay::icons::path(key) else {
            if crate::overlay::icons::pending() {
                self.ctx.request_repaint_after(Duration::from_millis(300));
            }
            return None;
        };
        // Splash arts are 1280 px wide: scaled down, the band is far smaller.
        let tex = std::fs::read(&path).ok().and_then(|b| image::load_from_memory(&b).ok()).map(|img| {
            let img = if img.width() > 640 { img.resize(640, 640, image::imageops::FilterType::Triangle) } else { img };
            let focus = if key.starts_with("splash-") { crate::overlay::icons::subject_x(&img, 0.34) } else { 0.5 };
            let rgba = img.to_rgba8();
            let ci = egui::ColorImage::from_rgba_unmultiplied([rgba.width() as usize, rgba.height() as usize], rgba.as_raw());
            (self.ctx.load_texture(key, ci, egui::TextureOptions::LINEAR), focus)
        });
        let out = tex.as_ref().map(|(t, x)| (t.id(), *x));
        self.champ_tex.insert(key.to_string(), tex);
        out
    }

    /// Takes the thumbnails of `videos` again at their best game moment, one
    /// after the other on a background thread. Each file is overwritten in
    /// place, so a failure keeps the old thumbnail. With `only_highlights`,
    /// videos without a game moment are skipped: their frame would not change.
    /// Returns how many were queued (0 without FFmpeg).
    fn regenerate_thumbs(&mut self, videos: &[VideoRow], only_highlights: bool) -> usize {
        let Some(job) = self.shared.lock().unwrap().job_ctx() else {
            self.toast(tr("FFmpeg not found").into(), true);
            return 0;
        };
        let dir = paths::get().thumbs.clone();
        let jobs: Vec<(String, PathBuf, PathBuf, f64)> = videos
            .iter()
            .filter(|v| !is_remote(v) && std::path::Path::new(&v.path).exists())
            .filter_map(|v| {
                let events = self.video_events(v);
                if only_highlights && highlight::best_moment(&events).is_none() {
                    return None;
                }
                let at = highlight::thumb_time(v.duration, &events);
                Some((v.uuid.clone(), PathBuf::from(&v.path), dir.join(format!("{}.jpg", v.uuid)), at))
            })
            .collect();
        let n = jobs.len();
        if n > 0 {
            std::thread::spawn(move || {
                for (uuid, src, out, at) in jobs {
                    if ffmpeg::thumbnail(&job.ffmpeg, &src, &out, at).is_ok() {
                        job.send(AppEvent::ThumbReady(uuid));
                    }
                }
            });
        }
        n
    }

    /// Turns the images decoded by the thumbnail thread into textures, then
    /// frees the textures not drawn for the longest time beyond `THUMB_CACHE`.
    fn receive_thumbs(&mut self) {
        let ready = std::mem::take(&mut *self.thumb_inbox.lock().unwrap());
        if ready.is_empty() {
            return;
        }
        let frame = self.ctx.cumulative_pass_nr();
        for (key, img) in ready {
            self.thumb_loading.remove(&key);
            let tex = img.map(|img| self.ctx.load_texture(&key, img, egui::TextureOptions::LINEAR));
            self.thumbs.insert(key, Thumb { tex, used: frame, gen_checked: false });
        }
        if self.thumbs.len() > THUMB_CACHE {
            // Never the ones drawn during this frame or the previous one.
            let mut old: Vec<(u64, String)> = self.thumbs.iter().filter(|(_, t)| t.used + 1 < frame).map(|(k, t)| (t.used, k.clone())).collect();
            old.sort_unstable();
            for (_, k) in old.into_iter().take(self.thumbs.len() - THUMB_CACHE) {
                self.thumbs.remove(&k);
            }
        }
    }

    /// Paints a thumbnail in `rect`, or a placeholder with a film icon when
    /// there is no texture.
    fn paint_image(ui: &Ui, rect: Rect, tex: Option<TextureId>, rounding: Rounding) {
        match tex {
            Some(id) => {
                egui::Image::new((id, rect.size())).rounding(rounding).paint_at(ui, rect);
            }
            None => {
                ui.painter().rect_filled(rect, rounding, p().thumb);
            }
        }
    }

    // ================================================================ Sidebar

    /// Draws the left sidebar: collections with their counts, games, the Coach
    /// section, then at the bottom the capture status card, the update entry,
    /// the collapse toggle and Settings.
    fn sidebar(&mut self, ctx: &egui::Context) {
        let c = p();
        let st = self.status();
        // Counts are computed up front: the borrow of `self.videos` must end
        // before the panel closure borrows `self` mutably.
        let live: Vec<&VideoRow> = self.videos.iter().filter(|v| !v.recycled()).collect();
        let count = |f: &dyn Fn(&VideoRow) -> bool| live.iter().filter(|v| f(v)).count();
        let counts = [
            count(&|_| true),
            count(&|v| v.favorite),
            self.videos.iter().filter(|v| v.recycled()).count(),
        ];
        drop(live);

        // 0 = expanded, 1 = collapsed; animated so the width slides.
        // Also folded while the window is narrow, without changing the saved choice.
        let narrow = ctx.screen_rect().width() < NARROW_W;
        let fold = theme::anim::flag(ctx, egui::Id::new("side_fold"), self.settings.sidebar_collapsed || narrow, theme::anim::SLOW);
        egui::SidePanel::left("sidebar")
            .exact_width(egui::lerp(SIDEBAR_W..=SIDEBAR_FOLDED_W, fold))
            .resizable(false)
            .show_separator_line(false)
            .frame(egui::Frame::none().fill(c.sidebar).inner_margin(Margin { left: 10.0, right: 10.0, top: 16.0, bottom: 12.0 }))
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                self.account_header(ui);
                ui.add_space(10.0);
                self.sidebar_search_button(ui, fold > 0.5);
                ui.add_space(12.0);

                // ---- Bottom (capture status, Settings): its height is needed first,
                // so the list above can scroll in a short window.
                // Based on the actual width, so the layout switches partway
                // through the collapse animation.
                let folded = ui.available_width() < 120.0;
                let coach_line = if self.coach_watched() { 24.0 } else { 0.0 };
                let (dot, title) = match &st.recording {
                    Some(_) => (c.red, tr("Recording")),
                    None if st.buffer => (c.green, tr("Capturing")),
                    None => (c.text3, tr("Ready to record")),
                };
                let line2 = match &st.recording {
                    Some((t, g)) => format!("{} · {}", util::fmt_dur(*t), g.clone().unwrap_or_else(|| tr("manual").into())),
                    None if !st.ffmpeg => tr("FFmpeg not found").into(),
                    // Automatic recording is the normal state: the title says it all.
                    None if self.settings.auto_record => String::new(),
                    None => trf("{key} to record", &[("key", &self.settings.hotkey_toggle_record)]),
                };
                let card_h = if folded { 36.0 } else if line2.is_empty() { 48.0 + coach_line } else { 72.0 + coach_line };
                // Height of everything below, to push it against the bottom
                // edge with a spacer.
                // Collapsed by choice: "Expand sidebar" takes a row of its own.
                let expand_row = self.settings.sidebar_collapsed && !narrow;
                let bottom_h = card_h + 8.0 + if expand_row { 80.0 } else { 40.0 };
                // That is an estimate (the coach line, the fonts): the height really
                // used last frame wins, or Settings ends up below the window edge.
                let bottom_id = egui::Id::new("side_bottom_h");
                let bottom_h = ui.ctx().data(|d| d.get_temp::<f32>(bottom_id)).unwrap_or(bottom_h);
                let list_h = (ui.available_height() - bottom_h - 8.0).max(48.0);
                egui::ScrollArea::vertical().id_salt("side_list").max_height(list_h).auto_shrink([false, true]).show(ui, |ui| {
                    let items: [(Coll, &str, &str, usize); 3] = [
                        (Coll::All, ic::MONITOR_PLAY, tr("All videos"), counts[0]),
                        (Coll::Favorites, ic::STAR, tr("Favorites"), counts[1]),
                        (Coll::Trash, ic::TRASH, tr("Recently deleted"), counts[2]),
                    ];
                    side_header(ui, tr("Library"));
                    for (coll, icon, label, n) in items {
                        // Stays highlighted in the player too: the video was opened from it.
                        // "All videos" also stands for a game picked with the library's filter.
                        let shown = self.coll == coll || (coll == Coll::All && matches!(self.coll, Coll::Game(_)));
                        let sel = matches!(self.view, View::Library | View::Player) && shown;
                        let item = side_item(ui, icon, label, Some(n), sel);
                        if item.clicked() {
                            self.go_collection(coll);
                        }
                    }

                    ui.add_space(12.0);
                    side_header(ui, tr("League"));
                    for (pg, icon, label) in league::Page::ALL {
                        let item = side_item(ui, icon, tr(label), None, self.view == View::Client(pg));
                        if item.clicked() {
                            self.open_client(pg);
                        }
                    }

                    self.coach_sidebar(ui);
                });

                ui.add_space((ui.available_height() - bottom_h).max(8.0));
                let bottom_top = ui.cursor().top();
                // Status dot: a halo that breathes while recording.
                let rec = theme::anim::flag(ui.ctx(), egui::Id::new("rec_card"), st.recording.is_some(), theme::anim::SLOW);
                let pulse = if st.recording.is_some() {
                    // 4 fps is enough for a slow breath: at 20 fps the whole UI
                    // repainted all game long just for this dot.
                    ui.ctx().request_repaint_after(Duration::from_millis(250));
                    (ui.input(|i| i.time) * 2.4).sin() as f32 * 0.5 + 0.5
                } else {
                    0.0
                };
                let status_dot = |ui: &mut Ui, at: egui::Pos2| {
                    if st.recording.is_some() || st.buffer {
                        ui.painter().circle_filled(at, 6.0 + 2.5 * pulse, dot.gamma_multiply(0.28 - 0.14 * pulse));
                    }
                    ui.painter().circle_filled(at, 3.5, dot);
                };
                // No box at rest; a coral tint while recording.
                let card_fill = theme::lerp_color(Color32::TRANSPARENT, c.red.gamma_multiply(0.12), rec);
                if folded {
                    // Collapsed: only the dot, with the text as a tooltip.
                    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 36.0), Sense::hover());
                    ui.painter().rect_filled(r, Rounding::same(6.0), card_fill);
                    status_dot(ui, r.center());
                    resp.on_hover_text(format!("{title}\n{line2}"));
                } else {
                egui::Frame::none()
                    .fill(card_fill)
                    .rounding(Rounding::same(6.0))
                    .inner_margin(Margin { left: 19.0, right: 10.0, top: 10.0, bottom: 10.0 })
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            let (r, _) = ui.allocate_exact_size(vec2(10.0, 16.0), Sense::hover());
                            status_dot(ui, r.center());
                            ui.add_space(2.0);
                            ui.label(theme::bold(title, 13.0));
                        });
                        if !line2.is_empty() {
                            ui.horizontal(|ui| {
                                ui.add_space(20.0);
                                ui.label(RichText::new(&line2).size(12.0).color(if st.recording.is_some() { c.text } else { c.text2 }));
                            });
                        }
                        self.coach_status(ui);
                    });
                }
                ui.add_space(8.0);
                // Collapsed: a row of its own to expand again. Hidden while the
                // window is narrow: the sidebar is folded anyway.
                let mut toggle_fold = expand_row && side_item(ui, ic::CARET_DOUBLE_RIGHT, tr("Expand sidebar"), None, false).clicked();
                let item = side_item(ui, ic::SLIDERS_HORIZONTAL, tr("Settings"), None, self.view == View::Settings);
                // Expanded: the collapse button sits at the end of the Settings
                // row. Added after the row, so it is on top and takes its clicks.
                let mut on_fold = false;
                if !self.settings.sidebar_collapsed && !narrow && !folded {
                    let r = Rect::from_center_size(item.rect.right_center() - vec2(19.0, 0.0), vec2(28.0, 28.0));
                    let resp = ui.interact(r, ui.id().with("side_fold_btn"), Sense::click()).on_hover_text(tr("Collapse sidebar")).on_hover_cursor(egui::CursorIcon::PointingHand);
                    let hov = theme::anim::flag(ui.ctx(), resp.id.with("hov"), resp.hovered(), theme::anim::FAST);
                    ui.painter().rect_filled(r, Rounding::same(6.0), theme::lerp_color(Color32::TRANSPARENT, c.hover, hov));
                    ui.painter().text(r.center(), Align2::CENTER_CENTER, ic::CARET_DOUBLE_LEFT, FontId::proportional(15.0), theme::lerp_color(c.text3, c.text, hov));
                    on_fold = resp.hovered();
                    toggle_fold |= resp.clicked();
                }
                let used = item.rect.bottom() - bottom_top;
                if (used - bottom_h).abs() > 0.5 {
                    ui.ctx().data_mut(|d| d.insert_temp(bottom_id, used));
                    ui.ctx().request_repaint();
                }
                if toggle_fold {
                    // Saved immediately, and mirrored in the draft so the
                    // settings page does not see it as a pending change.
                    self.settings.sidebar_collapsed = !self.settings.sidebar_collapsed;
                    self.draft.sidebar_collapsed = self.settings.sidebar_collapsed;
                    let _ = self.db.save_settings(&self.settings);
                } else if item.clicked() && !on_fold {
                    self.open_settings();
                }
            });
    }

    /// Opens a page of the League section, leaving the player if it was open.
    fn open_client(&mut self, page: league::Page) {
        self.close_player();
        if page == league::Page::Assistant {
            // The Assistant page edits the settings draft, like the settings page.
            self.draft = self.settings.clone();
        }
        self.view = View::Client(page);
    }

    /// Opens the settings page on `tab`.
    fn open_settings_at(&mut self, tab: SettingsTab) {
        self.open_settings();
        self.settings_tab = tab;
    }

    /// A dialog is shown over the page (publish, stats link, Coach requests...).
    fn modal_open(&self) -> bool {
        self.yt_dialog.is_some()
            || self.match_modal.is_some()
            || self.palette.open
            || !self.live_requests.is_empty()
            || self.coach_modal_open()
            || self.coaching_modal_open()
    }

    /// True on the pages that edit the settings draft (applied as it changes).
    fn editing_settings(&self) -> bool {
        matches!(self.view, View::Settings | View::Client(league::Page::Assistant))
    }

    /// Switches the library to `coll`, leaving the player if it was open.
    fn go_collection(&mut self, coll: Coll) {
        self.close_player();
        self.coll = coll;
        self.view = View::Library;
    }

    /// Deletes the library videos `uuids`: to "Recently deleted", or for good
    /// when the trash is shown. Leaves selection mode.
    fn delete_videos(&mut self, uuids: &[String]) {
        let forever = self.coll == Coll::Trash;
        let rows: Vec<VideoRow> = self.videos.iter().filter(|v| uuids.contains(&v.uuid)).cloned().collect();
        for v in &rows {
            if forever {
                let _ = self.db.delete_forever(v, false);
                self.thumbs.remove(&v.uuid);
            } else {
                let _ = self.db.set_recycled(&v.uuid, true);
            }
        }
        self.select = None;
        self.confirm_group_delete = false;
        if rows.is_empty() {
            return;
        }
        self.reload();
        let n = rows.len();
        let msg = match (forever, n) {
            (false, 1) => tr("Moved to \"Recently deleted\"").to_string(),
            (false, _) => trf("{n} videos moved to \"Recently deleted\"", &[("n", &n)]),
            (true, 1) => tr("Video deleted").to_string(),
            (true, _) => trf("{n} videos deleted", &[("n", &n)]),
        };
        self.toast(msg, false);
    }

    /// Opens the settings page with a fresh draft and up-to-date device lists.
    fn open_settings(&mut self) {
        self.close_player();
        self.draft = self.settings.clone();
        self.outputs = audio::list_outputs();
        self.inputs = audio::list_inputs();
        self.sound_apps = crate::appsound::apps_with_sound();
        self.view = View::Settings;
    }

    // ================================================================ Library

    /// The type filter only applies where its control is shown.
    fn kind_filtered(&self) -> bool {
        matches!(self.coll, Coll::All | Coll::Game(_))
    }

    /// Videos of the current collection that match the search (on the
    /// displayed title or the game name, case-insensitive).
    fn filtered(&self) -> Vec<VideoRow> {
        let q = self.search.trim().to_lowercase();
        let source = if self.coll == Coll::Remote { &self.coach.videos } else { &self.videos };
        source
            .iter()
            .filter(|v| self.coll.matches(v))
            .filter(|v| !self.kind_filtered() || self.kind_filter.matches(v))
            .filter(|v| {
                q.is_empty()
                    || self.title_of(v).to_lowercase().contains(&q)
                    || v.game.as_deref().unwrap_or("").to_lowercase().contains(&q)
            })
            .cloned()
            .collect()
    }

    /// `filtered` and the game filter's entries (games of the library with
    /// their number of videos), cached in `lib_cache`. Not for the followed
    /// player's library, whose rows change without `lib_gen`.
    fn library_rows(&mut self) -> (std::rc::Rc<Vec<VideoRow>>, std::rc::Rc<Vec<(String, usize)>>) {
        let key: LibKey = (self.lib_gen, self.coll.clone(), self.kind_filter, self.search.clone());
        if let Some((k, rows, games)) = &self.lib_cache {
            if *k == key {
                return (rows.clone(), games.clone());
            }
        }
        let rows = std::rc::Rc::new(self.filtered());
        let mut games: Vec<(String, usize)> = Vec::new();
        // Counted with the type filter on: the number is what picking the game shows.
        for g in self.videos.iter().filter(|v| !v.recycled() && self.kind_filter.matches(v)).filter_map(|v| v.game.as_ref()) {
            match games.iter_mut().find(|(name, _)| name == g) {
                Some(e) => e.1 += 1,
                None => games.push((g.clone(), 1)),
            }
        }
        games.sort();
        let games = std::rc::Rc::new(games);
        self.lib_cache = Some((key, rows.clone(), games.clone()));
        (rows, games)
    }

    /// Frame (margins) shared by the page toolbars, so titles line up across pages.
    fn toolbar_frame() -> egui::Frame {
        egui::Frame::none().inner_margin(Margin { left: 30.0, right: 24.0, top: 14.0, bottom: 10.0 })
    }

    /// Draws the library page: toolbar (title, stats link, search, tile size,
    /// record button), then the grid or an empty state.
    fn library(&mut self, ui: &mut Ui) {
        let c = p();
        // A followed player's library has its own page (see `app/coach.rs`).
        if self.coll == Coll::Remote {
            let rows = self.filtered();
            return self.remote_library(ui, rows);
        }
        // Games of the library with their number of videos, for the filter.
        let (rows, games) = self.library_rows();
        let st = self.status();
        let mut pick_game: Option<Coll> = None;
        Self::toolbar_frame().show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.set_min_height(44.0);
                theme::page_title(ui, self.coll.icon(), &self.coll_title());
                ui.add_space(6.0);
                // Right-to-left layout: widgets are added from the right edge inwards.
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if let Some((t, _)) = st.recording {
                        if theme::button(ui, Kind::Destructive, Some(icf::STOP), &util::fmt_dur(t))
                            .on_hover_text(trf("Stop recording ({key})", &[("key", &self.settings.hotkey_toggle_record)]))
                            .clicked()
                        {
                            // Asynchronous: starting/stopping FFmpeg must not block the UI thread.
                            recorder::dispatch_async(&self.shared, Action::ToggleRecord);
                        }
                    } else if theme::button(ui, Kind::Record, Some(icf::RECORD), tr("Record"))
                        .on_hover_text(trf("Start recording ({key})", &[("key", &self.settings.hotkey_toggle_record)]))
                        .clicked()
                    {
                        recorder::dispatch_async(&self.shared, Action::ToggleRecord);
                    }
                    // Selection mode takes the place of the filters.
                    if self.select.is_some() {
                        self.selection_bar(ui, &rows);
                        return;
                    }
                    if self.coll == Coll::Trash && !rows.is_empty() {
                        if theme::button(ui, Kind::Destructive, None, tr("Delete all")).clicked() {
                            for v in rows.iter() {
                                let _ = self.db.delete_forever(v, false);
                                self.thumbs.remove(&v.uuid);
                            }
                            self.reload();
                        }
                    }
                    ui.add_space(4.0);
                    // Tile size: small, medium, large. The first control to go in
                    // a narrow window, where the filters would run into the title.
                    let mut size = self.settings.tile_size.min(2);
                    if ui.available_width() >= 470.0 && theme::segmented(ui, &mut size, &[(0u8, ic::DOTS_NINE), (1u8, ic::GRID_FOUR), (2u8, ic::SQUARE)]) {
                        self.settings.tile_size = size;
                        self.draft.tile_size = size;
                        let _ = self.db.save_settings(&self.settings);
                        if let Some(p) = self.page.as_mut() {
                            p.1 = ui.input(|i| i.time); // replay the tiles' entry animation
                        }
                    }
                    ui.add_space(4.0);
                    // The search field gives up width first when the filters on its
                    // left would run into the title.
                    let current = match &self.coll {
                        Coll::Game(g) => Some(g.clone()),
                        _ => None,
                    };
                    // What is left here is the room between the title and the tile
                    // sizes. The game filter is the first to go when it is short
                    // (never while a game is picked: it is the way back).
                    let room = ui.available_width() - 16.0;
                    let kinds_w = if self.kind_filtered() { 200.0 } else { 0.0 };
                    let games_on = matches!(self.coll, Coll::All | Coll::Game(_)) && (current.is_some() || (games.len() > 1 && room >= kinds_w + 160.0 + 110.0));
                    let filters = kinds_w + if games_on { 160.0 } else { 0.0 };
                    let search_w = (room - filters).clamp(110.0, 200.0);
                    theme::search_field(ui, &mut self.search, search_w);
                    // Type filter: recordings or clips, where the sidebar used to
                    // have one entry for each.
                    if self.kind_filtered() {
                        ui.add_space(4.0);
                        let kinds = [(KindFilter::All, tr("All")), (KindFilter::Recordings, tr("Rec.")), (KindFilter::Clips, tr("Clips"))];
                        // The list is filtered in place: no page transition.
                        theme::segmented(ui, &mut self.kind_filter, &kinds);
                    }
                    // Game filter: only worth showing with several games, or to
                    // leave a game picked earlier.
                    if games_on {
                        ui.add_space(4.0);
                        let shown = current.clone().unwrap_or_else(|| tr("All games").to_string());
                        egui::ComboBox::from_id_salt("library-game").selected_text(util::truncate(&shown, 22)).width(150.0).show_ui(ui, |ui| {
                            if ui.selectable_label(current.is_none(), tr("All games")).clicked() {
                                pick_game = Some(Coll::All);
                            }
                            for (g, n) in games.iter() {
                                if ui.selectable_label(current.as_deref() == Some(g.as_str()), format!("{g} · {n}")).clicked() {
                                    pick_game = Some(Coll::Game(g.clone()));
                                }
                            }
                        });
                    }
                });
            });
        });
        if let Some(coll) = pick_game {
            self.go_collection(coll);
            return;
        }
        let r = ui.max_rect();
        theme::separator_h(ui, ui.cursor().top(), r.left()..=r.right());

        if rows.is_empty() {
            let (icon, t, s) = match self.coll {
                Coll::Trash => (ic::TRASH, tr("Nothing deleted"), ""),
                Coll::Favorites => (ic::STAR, tr("No favorites"), tr("Add a video to your favorites from the player.")),
                _ if !self.search.is_empty() => (ic::MAGNIFYING_GLASS, tr("No results"), tr("Try another name.")),
                // The type filter hides everything: say so, the library is not empty.
                _ if self.kind_filtered() && self.kind_filter == KindFilter::Recordings => (ic::FILM_STRIP, tr("No recordings"), tr("Pick All to see your clips.")),
                _ if self.kind_filtered() && self.kind_filter == KindFilter::Clips => (ic::FILM_STRIP, tr("No clips"), tr("Pick All to see your recordings.")),
                _ => (ic::FILM_STRIP, tr("No videos"), ""),
            };
            // The default text names the recording shortcut actually set.
            let key = self.settings.hotkey_toggle_record.trim();
            let days = self.settings.purge_trash_days;
            let hint = if self.coll == Coll::Trash {
                // The delay is a setting: never a fixed number of days.
                if days == 0 { tr("Deleted videos stay here until you delete them for good.").to_string() } else { trf("Deleted videos stay here for {n} days.", &[("n", &days)]) }
            } else if key.is_empty() { tr("Start a game or click Record.").to_string() } else { trf("Start a game or press {key} to record.", &[("key", &key)]) };
            empty_state(ui, icon, t, if s.is_empty() { &hint } else { s });
            return;
        }

        self.grid(ui, &rows);
        let _ = c;
    }

    /// Toolbar controls of selection mode, in a right-to-left layout: delete
    /// the ticked videos, tick them all, or leave the mode (also Escape).
    fn selection_bar(&mut self, ui: &mut Ui, rows: &[VideoRow]) {
        let Some(sel) = &self.select else { return };
        // Ticked videos still shown (a search may have hidden some).
        let picked: Vec<String> = rows.iter().filter(|v| sel.contains(&v.uuid)).map(|v| v.uuid.clone()).collect();
        let n = picked.len();
        let all = n == rows.len();
        ui.add_space(4.0);
        let trash = self.coll == Coll::Trash;
        let label = if trash && self.confirm_group_delete {
            trf("Confirm deletion ({n})", &[("n", &n)])
        } else {
            trf("Delete ({n})", &[("n", &n)])
        };
        let delete = ui.add_enabled_ui(n > 0, |ui| theme::button(ui, Kind::Destructive, Some(ic::TRASH), &label)).inner;
        if delete.clicked() {
            // In the trash the deletion is final: the first click only arms it.
            if trash && !self.confirm_group_delete {
                self.confirm_group_delete = true;
            } else {
                self.delete_videos(&picked);
                return;
            }
        }
        ui.add_space(4.0);
        let toggle = if all { tr("Select none") } else { tr("Select all") };
        if theme::button(ui, Kind::Secondary, None, toggle).clicked() {
            self.select = Some(if all { HashSet::new() } else { rows.iter().map(|v| v.uuid.clone()).collect() });
            self.confirm_group_delete = false;
        }
        ui.add_space(4.0);
        let cancel = theme::button(ui, Kind::Secondary, Some(ic::X), tr("Cancel")).clicked();
        if cancel || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.select = None;
            self.confirm_group_delete = false;
        }
    }

    /// Draws the scrolling grid of tiles, grouped by day, with a sticky day
    /// header and the staggered entry animation. Opens the player on click.
    fn grid(&mut self, ui: &mut Ui, rows: &[VideoRow]) {
        let c = p();
        let now = ui.input(|i| i.time);
        // Time the page was entered; without one, pretend it was long ago so
        // nothing animates.
        let entered = self.page.as_ref().map_or(now - 10.0, |p| p.1);
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            egui::Frame::none().inner_margin(Margin { left: 28.0, right: 28.0, top: 18.0, bottom: 28.0 }).show(ui, |ui| {
                let gap = 18.0;
                let avail = ui.available_width();
                // `base` is the minimum tile width for the chosen size; tiles then
                // stretch so the columns fill the row exactly.
                let base = [176.0, 232.0, 320.0][self.settings.tile_size.min(2) as usize];
                let cols = ((avail + gap) / (base + gap)).floor().max(1.0) as usize;
                let w = (avail - gap * (cols as f32 - 1.0)) / cols as f32;
                let clip = ui.clip_rect();
                self.hover_seen = false;
                let mut open: Option<VideoRow> = None;
                let mut sticky: Option<(String, usize)> = None;
                let mut drawn = 0usize;
                let mut i = 0;
                // Rows are sorted by date: `i..j` is the run of videos of one day.
                while i < rows.len() {
                    let key = util::day_key(rows[i].created_ms);
                    let mut j = i;
                    while j < rows.len() && util::day_key(rows[j].created_ms) == key {
                        j += 1;
                    }
                    let head = ui
                        .horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 10.0;
                            ui.label(theme::bold(util::day_label(rows[i].created_ms), 14.0));
                            ui.label(RichText::new((j - i).to_string()).size(13.0).color(c.text3));
                        })
                        .response
                        .rect;
                    ui.add_space(8.0);
                    for chunk in rows[i..j].chunks(cols) {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = gap;
                            for v in chunk {
                                // Staggered appearance when the page is entered
                                // (capped at 14 tiles so the last ones do not lag).
                                let delay = drawn.min(14) as f64 * 0.022;
                                let e = theme::anim::ease_out(((now - entered - delay) / 0.26) as f32);
                                drawn += 1;
                                let resp = if e < 1.0 {
                                    ui.ctx().request_repaint();
                                    ui.scope(|ui| {
                                        ui.multiply_opacity(e);
                                        self.tile(ui, v, w, (1.0 - e) * 14.0)
                                    })
                                    .inner
                                } else {
                                    self.tile(ui, v, w, 0.0)
                                };
                                if resp.clicked() && self.match_modal.is_none() {
                                    // Selection mode: the click ticks or unticks the tile.
                                    match self.select.as_mut() {
                                        Some(sel) => {
                                            if !sel.remove(&v.uuid) {
                                                sel.insert(v.uuid.clone());
                                            }
                                            self.confirm_group_delete = false;
                                        }
                                        None => open = Some(v.clone()),
                                    }
                                }
                            }
                        });
                        ui.add_space(14.0);
                    }
                    ui.add_space(14.0);
                    // The day being read stays displayed at the top of the list.
                    if head.top() < clip.top() && ui.cursor().top() > clip.top() + 44.0 {
                        sticky = Some((util::day_label(rows[i].created_ms), j - i));
                    }
                    i = j;
                }
                // Sticky header, painted over the content after the loop.
                if let Some((label, n)) = sticky {
                    let band = Rect::from_min_max(clip.left_top(), pos2(clip.right(), clip.top() + 38.0));
                    let painter = ui.painter().with_clip_rect(clip);
                    painter.rect_filled(band, Rounding::ZERO, c.bg.gamma_multiply(0.94));
                    painter.hline(band.x_range(), band.bottom(), Stroke::new(1.0_f32, c.separator.gamma_multiply(0.6)));
                    let g = painter.layout_no_wrap(label, FontId::new(14.0, theme::bold_family()), c.text);
                    let x = band.left() + 28.0;
                    let gw = g.size().x;
                    painter.galley(pos2(x, band.center().y - g.size().y / 2.0), g, c.text);
                    painter.text(pos2(x + gw + 10.0, band.center().y), Align2::LEFT_CENTER, n.to_string(), FontId::new(11.5, theme::bold_family()), c.text2);
                }
                // No tile hovered this frame: stop the preview (and its FFmpeg).
                if !self.hover_seen {
                    self.hover_since = None;
                    self.preview = None;
                }
                if let Some(v) = open {
                    self.preview = None;
                    self.open_player(v);
                }
            });
        });
    }

    /// Video preview of the hovered tile: starts after the mouse rests briefly,
    /// loops, and never runs during a recording (the game comes first).
    /// Returns the current frame's texture and the loop progress (0..1).
    fn hover_preview(&mut self, ctx: &egui::Context, v: &VideoRow) -> Option<(TextureId, f32)> {
        self.hover_seen = true;
        if self.hover_since.as_ref().map_or(true, |(u, _)| *u != v.uuid) {
            self.hover_since = Some((v.uuid.clone(), Instant::now()));
            self.preview = None;
        }
        let waited = self.hover_since.as_ref().map_or(0.0, |(_, t)| t.elapsed().as_secs_f32());
        if waited < 0.45 {
            ctx.request_repaint_after(Duration::from_millis(60));
            return None;
        }
        // (Re)start when there is no preview yet or the loop reached its end.
        let restart = self.preview.as_ref().map_or(true, |pv| pv.done);
        if restart {
            if is_remote(v) || v.duration < 2.0 || self.status().recording.is_some() {
                return None;
            }
            let ff = self.shared.lock().unwrap().ffmpeg.clone()?;
            // Reuse the previous texture so the picture does not flash between loops.
            let keep = self.preview.as_mut().and_then(|pv| pv.take_texture());
            // Start 30% into the video (usually past menus and loading), while
            // leaving room for a full loop before the end.
            let at = (v.duration * 0.3).min(v.duration - crate::preview::LOOP_SECS as f64).max(0.0);
            self.preview = crate::preview::Preview::start(&ff, std::path::Path::new(&v.path), at, keep);
        }
        let pv = self.preview.as_mut()?;
        let tex = pv.tick(ctx)?;
        Some((tex, pv.progress()))
    }

    /// A video's tile. `dy`: vertical offset of the entry animation.
    fn tile(&mut self, ui: &mut Ui, v: &VideoRow, w: f32, dy: f32) -> egui::Response {
        let c = p();
        // 16:9 thumbnail plus a 50 px text area.
        let th = w * 9.0 / 16.0;
        let (slot, resp) = ui.allocate_exact_size(vec2(w, th + 50.0), Sense::click());
        // Off-screen tiles only reserve their space: no thumbnail load, no painting.
        if !ui.is_rect_visible(slot) {
            return resp;
        }
        let tex = self.thumb(v);
        // Animations are keyed by the video (not by its position in the grid).
        let id = egui::Id::new(("tile", &v.uuid));
        let stats_was_hovered = ui.ctx().memory(|m| m.data.get_temp::<bool>(id.with("stats_hov")).unwrap_or(false));
        let hovered = resp.hovered() || stats_was_hovered;
        let lift = theme::anim::flag(ui.ctx(), id.with("lift"), hovered, theme::anim::BASE);
        let down = theme::anim::flag(ui.ctx(), id.with("down"), resp.is_pointer_button_down_on(), 0.08);
        // No card around the tile: the picture is the object, its two lines
        // of text sit directly on the page. It only sinks a little on click.
        let rect = slot.translate(vec2(0.0, dy + down));
        let trect = Rect::from_min_size(rect.min, vec2(rect.width(), rect.width() * 9.0 / 16.0));
        let rr = Rounding::same(6.0);
        Self::paint_image(ui, trect, tex, rr);
        // Video preview: fades in over the thumbnail, with a thin progress bar.
        // No preview while ticking tiles: the click selects, it does not play.
        let live = if hovered && self.select.is_none() { self.hover_preview(ui.ctx(), v) } else { None };
        let pv = theme::anim::flag(ui.ctx(), id.with("pv"), live.is_some(), theme::anim::SLOW);
        if let Some((tid, progress)) = live {
            let mut img = egui::epaint::RectShape::filled(trect, rr, Color32::WHITE.gamma_multiply(pv));
            img.fill_texture_id = tid;
            img.uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
            ui.painter().add(img);
            // The bar is a pill inset from the edges, so it stays inside the
            // rounded corners of the picture.
            let track = Rect::from_min_max(pos2(trect.left() + 8.0, trect.bottom() - 7.0), pos2(trect.right() - 8.0, trect.bottom() - 4.0));
            let bar = Rect::from_min_max(track.min, pos2(track.left() + track.width() * progress.clamp(0.0, 1.0), track.bottom()));
            ui.painter().rect_filled(track, Rounding::same(1.5), Color32::from_white_alpha(60).gamma_multiply(pv));
            ui.painter().rect_filled(bar, Rounding::same(1.5), c.accent.gamma_multiply(pv));
        }
        let painter = ui.painter();
        let meta = self.meta_of(v);
        // A game with stats gets the League band along the bottom edge.
        let has_band = meta.kda.is_some() || meta.champion.is_some() || meta.result.is_some();
        if !has_band {
            // Bottom gradient so the white badges stay readable.
            let band = Rect::from_min_max(pos2(trect.left(), trect.bottom() - 34.0), trect.max);
            let mut mesh = egui::Mesh::default();
            let clear = Color32::from_black_alpha(0);
            let dark = Color32::from_black_alpha(150);
            mesh.colored_vertex(band.left_top(), clear);
            mesh.colored_vertex(band.right_top(), clear);
            mesh.colored_vertex(band.right_bottom(), dark);
            mesh.colored_vertex(band.left_bottom(), dark);
            mesh.add_triangle(0, 1, 2);
            mesh.add_triangle(0, 2, 3);
            painter.add(egui::Shape::mesh(mesh));
        }
        let kind_icon = match v.kind.as_str() {
            "replay" => ic::ARROW_COUNTER_CLOCKWISE,
            "recording" => ic::VIDEO_CAMERA,
            _ => ic::SCISSORS,
        };
        let annotated = if is_remote(v) {
            self.coach.remote.as_ref().is_some_and(|s| !s.annotations(&v.uuid).is_empty())
        } else {
            self.ann.annotated.contains(&v.uuid)
        };
        let mut icons = vec![kind_icon];
        if annotated {
            icons.push(ic::PENCIL_SIMPLE_LINE);
        }
        // Icons from the modules (review request, downloaded video…).
        icons.extend(self.coaching_badges(v));
        icons.extend(self.offline_badges(v));
        let dur = painter.layout_no_wrap(util::fmt_dur(v.duration), FontId::new(12.0, theme::bold_family()), Color32::WHITE);
        const ICON_STEP: f32 = 21.0;
        let mut chip_rect: Option<Rect> = None;
        if has_band {
            // The band fades out while the hover preview plays, like the play button.
            let key = meta.champion.as_deref().map(crate::overlay::icons::champion_key).filter(|k| !k.is_empty());
            let art = BandArt {
                portrait: key.as_ref().and_then(|k| self.champ_texture(&format!("champ-{k}"))).map(|(t, _)| t),
                splash: key.as_ref().and_then(|k| match meta.skin {
                    0 => self.champ_texture(&format!("splash-{k}")),
                    n => self.champ_texture(&format!("splash-{k}-{n}")),
                }),
            };
            paint_game_band(painter, trect, &meta, &art, 1.0 - pv);
            // The band takes the bottom edge: icons and duration move to a
            // chip in the top-left corner.
            let w = icons.len() as f32 * ICON_STEP + dur.size().x;
            let chip = Rect::from_min_size(trect.left_top() + vec2(8.0, 8.0), vec2(w + 14.0, dur.size().y + 6.0));
            chip_rect = Some(chip);
            painter.rect_filled(chip, Rounding::same(chip.height() / 2.0), Color32::from_black_alpha(150));
            for (i, icon) in icons.iter().enumerate() {
                painter.text(pos2(chip.left() + 7.0 + i as f32 * ICON_STEP, chip.center().y), Align2::LEFT_CENTER, *icon, FontId::proportional(14.0), Color32::WHITE);
            }
            painter.galley(pos2(chip.right() - 7.0 - dur.size().x, chip.top() + 3.0), dur, Color32::WHITE);
        } else {
            for (i, icon) in icons.iter().enumerate() {
                painter.text(trect.left_bottom() + vec2(9.0 + i as f32 * ICON_STEP, -8.0), Align2::LEFT_BOTTOM, *icon, FontId::proportional(14.0), Color32::WHITE);
            }
            painter.galley(trect.right_bottom() - vec2(9.0, 8.0) - dur.size(), dur, Color32::WHITE);
        }
        if v.favorite {
            painter.text(trect.right_top() + vec2(-8.0, 7.0), Align2::RIGHT_TOP, icf::STAR, FontId::new(15.0, theme::fill_family()), Color32::WHITE);
        }
        // Review completed by a coach: green chip, with a dot until the player
        // has opened the video.
        let review = if is_remote(v) {
            self.coach.remote.as_ref().filter(|s| s.reviewed(&v.uuid)).map(|_| (tr("Reviewed").to_string(), true))
        } else {
            self.reviews.iter().find(|r| r.video == v.uuid).map(|r| (trf("Reviewed · {coach}", &[("coach", &util::truncate(&r.coach_name, 14))]), r.seen))
        };
        if let Some((label, seen)) = review {
            let font = FontId::new(11.5, theme::bold_family());
            let galley = painter.layout_no_wrap(format!("{} {label}", icf::CHECK_CIRCLE), font, Color32::WHITE);
            // Extra width for the "unseen" dot; shifted left when the favorite
            // star occupies the corner.
            let extra = if seen { 0.0 } else { 12.0 };
            let x = if v.favorite { 30.0 } else { 8.0 };
            let chip = Rect::from_min_size(
                pos2(trect.right() - x - galley.size().x - 16.0 - extra, trect.top() + 8.0),
                galley.size() + vec2(16.0 + extra, 6.0),
            );
            painter.rect_filled(chip, Rounding::same(chip.height() / 2.0), c.green.gamma_multiply(0.92));
            painter.galley(chip.min + vec2(8.0, 3.0), galley, Color32::WHITE);
            if !seen {
                painter.circle_filled(pos2(chip.right() - 10.0, chip.center().y), 3.5, Color32::WHITE);
            }
        }
        // Already published: YouTube logo in the top-right corner, next to the
        // favorite star if there is one.
        if self.yt_urls.contains_key(&v.uuid) {
            let x = if v.favorite { -28.0 } else { -8.0 };
            painter.text(trect.right_top() + vec2(x, 6.0), Align2::RIGHT_TOP, icf::YOUTUBE_LOGO, FontId::new(16.0, theme::fill_family()), Color32::WHITE);
        }
        // The League band and the preview are square meshes: the page colour
        // is painted back over the corners so every layer follows the rounding.
        mask_corners(painter, trect, 6.0, c.bg);
        // Hover: a thin light outline on the picture, nothing that moves.
        // Painted last so the League band does not cover it, and inset by
        // half its width so it stays inside the picture's rounded edge.
        if lift > 0.0 {
            painter.rect_stroke(trect.shrink(0.5), Rounding::same(5.5), Stroke::new(1.0_f32, c.text.gamma_multiply(0.7 * lift)));
        }
        // Subtle top-left hover pill to inspect the full 10-player scoreboard
        // without opening the video (works for both local and remote libraries).
        let stats_game_id = if self.select.is_none() { self.match_game_id_of(v) } else { None };
        let mut open_stats = false;
        if stats_game_id.is_some() {
            let btn_rect = match chip_rect {
                Some(chip) => Rect::from_min_size(pos2(chip.right() + 6.0, chip.top()), vec2(chip.height() + 4.0, chip.height())),
                None => Rect::from_min_size(trect.left_top() + vec2(8.0, 8.0), vec2(26.0, 22.0)),
            };
            let btn = ui
                .interact(btn_rect, id.with("stats_btn"), Sense::click())
                .on_hover_text(tr("Match stats"))
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            ui.ctx().memory_mut(|m| m.data.insert_temp(id.with("stats_hov"), btn.hovered()));
            let alpha = if btn.hovered() { 1.0 } else { lift };
            if alpha > 0.01 {
                let bg = Color32::from_black_alpha(if btn.hovered() { 220 } else { 165 }).gamma_multiply(alpha);
                ui.painter().rect_filled(btn_rect, Rounding::same(btn_rect.height() / 2.0), bg);
                if btn.hovered() {
                    ui.painter().rect_stroke(
                        btn_rect.shrink(0.5),
                        Rounding::same(btn_rect.height() / 2.0),
                        Stroke::new(1.0_f32, Color32::from_white_alpha(120)),
                    );
                }
                ui.painter().text(
                    btn_rect.center(),
                    Align2::CENTER_CENTER,
                    ic::CHART_BAR,
                    FontId::proportional(13.0),
                    Color32::WHITE.gamma_multiply(alpha),
                );
            }
            if btn.clicked() {
                open_stats = true;
            }
        } else if stats_was_hovered {
            ui.ctx().memory_mut(|m| m.data.insert_temp(id.with("stats_hov"), false));
        }
        // Selection mode: a round box in the top-left corner, filled and
        // ringed in the accent colour once ticked.
        if let Some(sel) = &self.select {
            let on = theme::anim::flag(ui.ctx(), id.with("sel"), sel.contains(&v.uuid), theme::anim::FAST);
            if on > 0.0 {
                painter.rect_stroke(trect.shrink(1.0), Rounding::same(5.0), Stroke::new(2.0_f32, c.accent.gamma_multiply(on)));
            }
            let center = trect.left_top() + vec2(18.0, 18.0);
            painter.circle_filled(center, 11.0, Color32::from_black_alpha(140));
            painter.circle_stroke(center, 10.0, Stroke::new(1.5_f32, Color32::WHITE));
            if on > 0.0 {
                painter.circle_filled(center, 10.0, c.accent.gamma_multiply(on));
                painter.text(center, Align2::CENTER_CENTER, ic::CHECK, FontId::proportional(13.0), c.bg.gamma_multiply(on));
            }
        }
        // Two lines set as a small table: what it is on the left, the figures
        // on the right. A League game shows champion and score; anything else
        // its title and game.
        let title = self.title_of(v);
        let custom = v.name.as_ref().is_some_and(|n| !n.trim().is_empty());
        let date = util::fmt_date_long(v.created_ms);
        let (head, score, detail) = if custom || !self.settings.auto_titles {
            (title, None, String::new())
        } else {
            // The automatic title is a list of facts ("Jinx · 13/7/4 · Triple
            // kill"): the score goes to the right, the name before it stays
            // on the left, and the rest (clip kind, multikill, result) moves
            // to the second line. The date is dropped, the time is shown anyway.
            let parts: Vec<&str> = title.split(" · ").filter(|part| *part != date).collect();
            let is_score = |part: &str| part.split('/').count() == 3 && part.split('/').all(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
            let at = parts.iter().position(|part| is_score(part));
            let head_at = at.map_or(0, |i| i.saturating_sub(1));
            let rest: Vec<&str> = parts.iter().enumerate().filter(|(i, _)| *i != head_at && Some(*i) != at).map(|(_, part)| *part).collect();
            (parts.get(head_at).copied().unwrap_or(title.as_str()).to_string(), at.map(|i| parts[i].replace('/', " / ")), rest.join(", "))
        };
        // The band on the thumbnail already gives the score and the best
        // streak: they are not repeated under it.
        let (score, detail) = if has_band { (None, String::new()) } else { (score, detail) };
        let detail = if detail.is_empty() { v.game.clone().unwrap_or(date) } else { detail };
        let f1 = FontId::new(13.5, theme::bold_family());
        let f2 = FontId::proportional(12.0);
        let (y1, y2) = (rect.top() + th + 9.0, rect.top() + th + 29.0);
        let score_w = score.map_or(0.0, |s| painter.text(pos2(rect.right(), y1), Align2::RIGHT_TOP, s, f1.clone(), c.text).width() + 12.0);
        painter.text(pos2(rect.left(), y1), Align2::LEFT_TOP, fit_text(ui, &head, &f1, w - score_w), f1, c.text);
        let when = format!("{}   {}", util::fmt_time(v.created_ms), util::fmt_size(v.size));
        let when_w = painter.text(pos2(rect.right(), y2), Align2::RIGHT_TOP, when, f2.clone(), c.text3).width() + 12.0;
        painter.text(pos2(rect.left(), y2), Align2::LEFT_TOP, fit_text(ui, &detail, &f2, w - when_w), f2, c.text2);
        // 1.6.0 offline: progress, "Not downloaded", Download menu.
        self.offline_tile(ui, &resp, trect, v);
        if !is_remote(v) {
            resp.context_menu(|ui| {
                theme::menu_style(ui);
                if stats_game_id.is_some() {
                    if ui.button(format!("{}  {}", ic::CHART_BAR, tr("Match stats"))).clicked() {
                        open_stats = true;
                        ui.close_menu();
                    }
                    ui.separator();
                }
                if ui.button(format!("{}  {}", ic::IMAGE, tr("Regenerate thumbnail"))).clicked() {
                    self.regenerate_thumbs(std::slice::from_ref(v), false);
                    ui.close_menu();
                }
                ui.separator();
                let label = if self.coll == Coll::Trash { tr("Delete for good") } else { tr("Delete") };
                if ui.button(format!("{}  {}", ic::TRASH, label)).clicked() {
                    self.delete_videos(std::slice::from_ref(&v.uuid));
                    ui.close_menu();
                }
                if ui.button(format!("{}  {}", ic::CHECK_SQUARE, tr("Group delete"))).clicked() {
                    self.select = Some(HashSet::from([v.uuid.clone()]));
                    self.confirm_group_delete = false;
                    ui.close_menu();
                }
            });
        }
        // Remember where the click happened: `open_player` starts the hero
        // animation from this rectangle.
        if open_stats {
            self.open_match_stats(v);
        } else if resp.clicked() && self.select.is_none() {
            self.hero_from = Some((trect, tex));
        }
        // Back from the player: the video flies back onto its tile.
        if let Some(h) = self.hero.as_ref().filter(|h| h.closing && h.uuid == v.uuid) {
            let t = h.at.elapsed().as_secs_f32() / HERO_SECS;
            if let (Some(tid), true) = (tex, t < 1.0) {
                paint_hero(ui.ctx(), tid, h.from, trect, theme::anim::ease_out(t), 1.0 - t * t * t);
            }
        }
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
    }

    // ================================================================ Player

    /// Opens video `v` in the player and switches to the player view. Shows a
    /// toast and stays on the current page if it cannot be opened.
    fn open_player(&mut self, v: VideoRow) {
        // 1.6.0 offline: the player is offline and the video is not downloaded.
        if self.offline_blocked(&v) {
            return;
        }
        if !is_remote(&v) && !std::path::Path::new(&v.path).exists() {
            self.toast(tr("File not found on disk").into(), true);
            return;
        }
        let Some(ff) = self.shared.lock().unwrap().ffmpeg.clone() else {
            self.toast(tr("FFmpeg not found").into(), true);
            return;
        };
        // A watch-together session is tied to one video: leave it when
        // another one is opened.
        if self.live.as_ref().is_some_and(|l| l.uuid != v.uuid) {
            self.live_stop();
        }
        // A video still being opened is superseded.
        self.opening = None;
        if is_remote(&v) {
            // A coach's video is probed through the proxy, over the network:
            // on a worker thread, the window would freeze otherwise.
            // `poll_opening` finishes the opening when the result arrives.
            let slot: Arc<Mutex<Option<Option<ffmpeg::Probe>>>> = Default::default();
            let (s2, ctx, ff2, path) = (slot.clone(), self.ctx.clone(), ff.clone(), PathBuf::from(&v.path));
            std::thread::spawn(move || {
                let info = ffmpeg::probe(&ff2, &path);
                *s2.lock().unwrap() = Some(info);
                ctx.request_repaint();
            });
            // The tile's flight to the player would start too late to look right.
            self.hero_from = None;
            self.opening = Some((v, slot));
            self.toast(tr("Opening the video…").into(), false);
            return;
        }
        let info = ffmpeg::probe(&ff, std::path::Path::new(&v.path));
        self.finish_open(v, &ff, info);
    }

    /// Opens a coach's video once its probe, started by `open_player`, is done.
    fn poll_opening(&mut self) {
        let Some((_, slot)) = &self.opening else { return };
        let Some(info) = slot.lock().unwrap().take() else { return };
        let Some((v, _)) = self.opening.take() else { return };
        // The FFmpeg path may have changed meanwhile: use the current one.
        let Some(ff) = self.shared.lock().unwrap().ffmpeg.clone() else { return };
        self.finish_open(v, &ff, info);
    }

    /// Second half of `open_player`: creates the player from the probe result
    /// and switches to the player view.
    fn finish_open(&mut self, v: VideoRow, ff: &std::path::Path, info: Option<ffmpeg::Probe>) {
        match Player::open_probed(ff, std::path::Path::new(&v.path), &v.uuid, info) {
            Ok(mut pl) => {
                // Same volume as the previous video of the session.
                pl.set_volume(self.player_audio.0);
                if self.player_audio.1 {
                    pl.toggle_mute();
                }
                // The previous video's review is saved before it is replaced.
                if let Some(old) = self.player_video.clone() {
                    self.review_flush(&old);
                }
                // Opening the video acknowledges its coach reviews (clears the
                // "unseen" dot on the tile).
                if !is_remote(&v) && self.reviews.iter().any(|r| r.video == v.uuid && !r.seen) {
                    let _ = self.db.mark_reviews_seen(&v.uuid);
                    self.reviews = self.db.reviews();
                }
                self.hero = self.hero_from.take().map(|(from, tex)| Hero { uuid: v.uuid.clone(), tex, from, at: Instant::now(), closing: false });
                self.player = Some(pl);
                self.player_video = Some(v);
                self.ann.drawing = None;
                self.load_annotations();
                self.panel_open = false;
                self.view = View::Player;
                self.trim = None;
                self.rename = None;
                self.rename_focus = false;
                self.speed_menu_open = false;
                self.scrub = None;
                self.confirm_delete = false;
            }
            Err(e) => self.toast(e, true),
        }
    }

    /// Closes the player (if any) and returns to the library, starting the
    /// closing hero animation when leaving the player view.
    fn close_player(&mut self) {
        // Back, the sidebar, the trash or a game starting: the review's text
        // field never loses focus, save what it holds now.
        if let Some(v) = self.player_video.clone() {
            self.review_flush(&v);
        }
        // Leaving also abandons a coach's video still being opened.
        self.opening = None;
        if self.fullscreen {
            self.fullscreen = false;
            self.ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
        }
        self.live_stop();
        self.hero = None;
        // The texture is left out on purpose: the tile supplies its own
        // thumbnail when it paints the returning hero (see `tile`).
        if let (View::Player, Some(v)) = (self.view, &self.player_video) {
            if self.player_rect.is_positive() {
                self.hero = Some(Hero { uuid: v.uuid.clone(), tex: None, from: self.player_rect, at: Instant::now(), closing: true });
            }
        }
        self.player_rect = Rect::NOTHING;
        self.player = None;
        self.player_video = None;
        self.trim = None;
        self.ann.drawing = None;
        self.ann.list.clear();
        if self.view == View::Player {
            self.view = View::Library;
        }
    }

    /// Enters or leaves fullscreen (flag + viewport command).
    fn set_fullscreen(&mut self, on: bool) {
        self.fullscreen = on;
        self.speed_menu_open = false;
        if on {
            self.trim = None;
        } else {
            self.fs_timeline_open = false;
            self.fs_timeline_t = 0.0;
            self.fs_timeline_dragging = false;
        }
        self.ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(on));
    }

    /// Draws the player page: keyboard shortcuts, then either the fullscreen
    /// layout or the regular one (toolbar, side panel, video, controls, info).
    fn player_view(&mut self, ui: &mut Ui) {
        let Some(v) = self.player_video.clone() else {
            self.view = View::Library;
            return;
        };
        // The player is taken out of `self` for the whole frame so it can be
        // passed alongside `&mut self`; every exit path must put it back
        // (or deliberately drop it to close).
        let Some(mut pl) = self.player.take() else {
            self.view = View::Library;
            return;
        };
        pl.update(ui.ctx());
        let mut close = false;
        let evs = self.video_events(&v);

        // Keyboard. Shortcuts are disabled while a text field has focus.
        // A dialog over the player takes the keyboard: its Esc must not also close the video.
        let typing = ui.ctx().wants_keyboard_input() || self.modal_open() || self.rename.is_some();
        let mut esc_used = false;
        if !typing && !self.fullscreen {
            esc_used = self.drawing_keys(ui, &mut pl, &v);
        }
        // 1.6.0 review: N (write a note), Esc (leave the death review).
        if !typing && !self.fullscreen && !esc_used {
            esc_used = self.review_keys(ui, &v);
        }
        if !typing {
            let (space, left, right, f, esc, shift, prev_frame, next_frame) = ui.input(|i| {
                (
                    i.key_pressed(egui::Key::Space),
                    i.key_pressed(egui::Key::ArrowLeft),
                    i.key_pressed(egui::Key::ArrowRight),
                    i.key_pressed(egui::Key::F),
                    i.key_pressed(egui::Key::Escape),
                    i.modifiers.shift,
                    i.key_pressed(egui::Key::Comma),
                    i.key_pressed(egui::Key::Period),
                )
            });
            if space {
                pl.toggle_pause();
            }
            // ← →: 5 s; Shift + ← →: 1 s; , .: frame by frame.
            let jump = if shift { 1.0 } else { 5.0 };
            if left {
                pl.seek(pl.position() - jump);
            }
            if right {
                pl.seek(pl.position() + jump);
            }
            if prev_frame {
                pl.step(-1);
            }
            if next_frame {
                pl.step(1);
            }
            if f {
                self.set_fullscreen(!self.fullscreen);
            }
            // Esc peels one layer at a time: fullscreen, then trim mode, then the player.
            if esc && !esc_used {
                if self.fullscreen {
                    self.set_fullscreen(false);
                } else if self.trim.is_some() {
                    self.trim = None;
                } else {
                    close = true;
                }
            }
        }
        if ui.input(|i| i.pointer.delta() != egui::Vec2::ZERO) {
            self.last_mouse_move = Instant::now();
        }
        // Before the fullscreen branch, which returns early: the death review
        // must pause playback there too.
        self.notes_tick(&mut pl, &v);
        // A drag of the seek knob released while the bar was not drawn (hidden
        // in fullscreen) never reports `drag_stopped`: finish it here so the
        // time and the knob do not stay frozen.
        if self.scrub.is_some() && !ui.input(|i| i.pointer.primary_down()) {
            if let Some(t) = self.scrub.take() {
                pl.seek(t);
            }
        }

        // Fullscreen: black background, letterboxed video and a floating top
        // control bar matching the regular player's look, with a compact
        // pull-down drawer for the event lanes.
        if self.fullscreen {
            let c = p();
            let full = ui.max_rect();
            ui.painter().rect_filled(full, Rounding::ZERO, Color32::BLACK);
            let vr = fit(full, pl.aspect());
            let resp = ui.interact(full, ui.id().with("fs-video"), Sense::click());
            if let Some(t) = pl.texture() {
                egui::Image::new((t, vr.size())).paint_at(ui, vr);
            }
            self.annotation_layer(ui, vr, &mut pl, &v, false);
            self.live_frame(ui, vr, &pl, &v);

            let lane_count = event_lanes_of(&evs).len();
            let has_lanes = lane_count > 0;
            let lanes_h = if has_lanes {
                CARD_PAD_TOP + lane_count as f32 * LANE_H + LANE_AXIS_H + CARD_PAD_BOTTOM
            } else {
                0.0
            };

            // Release safety net if the pointer was let go outside the handle.
            if self.fs_timeline_dragging && !ui.input(|i| i.pointer.primary_down()) {
                self.fs_timeline_dragging = false;
                self.fs_timeline_open = if self.fs_timeline_open {
                    self.fs_timeline_t > 0.65
                } else {
                    self.fs_timeline_t > 0.25
                };
            }

            // Smooth exponential ease from the current position (never jumps after a drag).
            if !self.fs_timeline_dragging {
                let target = if has_lanes && self.fs_timeline_open { 1.0 } else { 0.0 };
                let diff = target - self.fs_timeline_t;
                if diff.abs() < 0.002 {
                    self.fs_timeline_t = target;
                } else {
                    let dt = ui.input(|i| i.stable_dt).clamp(0.0, 0.05);
                    self.fs_timeline_t += diff * (1.0 - (-18.0 * dt).exp());
                    ui.ctx().request_repaint();
                }
            }

            // Never hidden in the middle of a seek scrub or timeline pull-down drag.
            let show = self.last_mouse_move.elapsed() < Duration::from_millis(2500)
                || pl.paused
                || self.scrub.is_some()
                || self.fs_timeline_dragging
                || self.speed_menu_open;
            let alpha = theme::anim::flag(ui.ctx(), egui::Id::new("fs_bar_fade"), show, theme::anim::FAST);
            if alpha > 0.0 && alpha < 1.0 {
                ui.ctx().request_repaint();
            }
            let mut panel_hit = self.speed_menu_open;
            if alpha > 0.0 {
                let open_t = self.fs_timeline_t;
                let bar_h = 48.0;
                let handle_h = if has_lanes { 8.0 } else { 0.0 };
                let w = (full.width() - 48.0).max(440.0);
                let revealed_h = lanes_h * open_t;
                let panel_h = bar_h + revealed_h + handle_h;
                let panel = Rect::from_min_size(pos2(full.center().x - w / 2.0, full.bottom() - 14.0 - panel_h), vec2(w, panel_h));
                panel_hit |= ui.rect_contains_pointer(panel);

                // Same flat dark surface as the non-fullscreen player bar.
                ui.painter().rect_filled(panel, Rounding::same(12.0), c.group.gamma_multiply(0.9 * alpha));

                // Compact top pull handle (8 px visual strip, 14 px hit zone):
                // drag up to open the event timeline, drag down to close, or click to toggle.
                if has_lanes {
                    let handle_visual = Rect::from_min_size(panel.min, vec2(w, handle_h));
                    let handle_hit = Rect::from_min_size(panel.min, vec2(w, 14.0));
                    let hresp = ui
                        .interact(handle_hit, ui.id().with("fs_timeline_handle"), Sense::click_and_drag())
                        .on_hover_cursor(egui::CursorIcon::ResizeVertical)
                        .on_hover_text(if self.fs_timeline_open {
                            tr("Drag down or click to hide timeline")
                        } else {
                            tr("Drag up or click to show timeline")
                        });
                    if hresp.drag_started() {
                        self.fs_timeline_dragging = true;
                    }
                    if hresp.dragged() {
                        let dy = hresp.drag_delta().y;
                        // Dragging upward (dy < 0) opens the drawer.
                        self.fs_timeline_t = (self.fs_timeline_t - dy / lanes_h.max(1.0)).clamp(0.0, 1.0);
                        self.last_mouse_move = Instant::now();
                        ui.ctx().request_repaint();
                    }
                    if hresp.drag_stopped() {
                        self.fs_timeline_dragging = false;
                        self.fs_timeline_open = if self.fs_timeline_open {
                            self.fs_timeline_t > 0.65
                        } else {
                            self.fs_timeline_t > 0.25
                        };
                    } else if hresp.clicked() {
                        self.fs_timeline_open = !self.fs_timeline_open;
                    }
                    let pill_col = if hresp.hovered() || hresp.dragged() { c.text2 } else { c.text3 };
                    let pill = Rect::from_center_size(pos2(handle_visual.center().x, handle_visual.center().y + 1.0), vec2(28.0, 2.5));
                    ui.painter().rect_filled(pill, Rounding::same(1.25), pill_col.gamma_multiply(alpha));
                }

                // Bottom controls bar (exact same styling as non-fullscreen).
                let bar = Rect::from_min_size(pos2(panel.left(), panel.bottom() - bar_h), vec2(w, bar_h));
                let mut child = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(bar.shrink2(vec2(12.0, 0.0)))
                        .layout(Layout::left_to_right(Align::Center)),
                );
                child.multiply_opacity(alpha);
                self.controls(&mut child, &mut pl, &v, false);

                // Pull-up transparent event timeline above the controls bar.
                if has_lanes && open_t > 0.01 {
                    let sep_y = bar.top();
                    ui.painter().hline(
                        (panel.left() + 12.0)..=(panel.right() - 12.0),
                        sep_y,
                        Stroke::new(1.0_f32, c.separator.gamma_multiply(alpha * open_t)),
                    );
                    let drawer_top = panel.top() + handle_h;
                    let clip = Rect::from_min_size(pos2(panel.left(), drawer_top), vec2(w, revealed_h));
                    // Anchor lanes to the rising top of the drawer so it slides up with the handle.
                    let lanes_rect = Rect::from_min_size(
                        pos2(panel.left() + 16.0, drawer_top + CARD_PAD_TOP),
                        vec2(w - 32.0, (lanes_h - CARD_PAD_TOP - CARD_PAD_BOTTOM).max(0.0)),
                    );
                    let mut lchild = ui.new_child(egui::UiBuilder::new().max_rect(lanes_rect));
                    lchild.set_clip_rect(clip.intersect(ui.clip_rect()));
                    lchild.multiply_opacity(alpha * open_t);
                    self.event_lanes(&mut lchild, lanes_rect, &mut pl, &evs, false);
                }
            }
            if !show {
                ui.ctx().set_cursor_icon(egui::CursorIcon::None);
            }
            if !panel_hit {
                if resp.double_clicked() {
                    self.set_fullscreen(false);
                } else if resp.clicked() {
                    pl.toggle_pause();
                }
            }
            // Wake up regularly so the bar hides even when no input arrives.
            ui.ctx().request_repaint_after(Duration::from_millis(250));
            self.player = Some(pl);
            return;
        }

        // Player page header: back and the video's title on the left, grouped
        // actions on the right.
        let c = p();
        // Keeps `event_chip` referenced so it does not trigger a dead-code warning.
        let _ = event_chip as fn(&mut Ui, &GameEvent, f64) -> egui::Response;
        let mut toggle_draw = false;
        Self::toolbar_frame().show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.set_min_height(40.0);
                let back = trf("Back to {collection}", &[("collection", &self.coll_title())]);
                if theme::icon_button(ui, ic::ARROW_LEFT, false, &back).clicked() {
                    close = true;
                }
                ui.add_space(8.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    if theme::icon_button(ui, ic::SIDEBAR_SIMPLE, self.panel_open, tr("Notes and coaching")).clicked() {
                        self.panel_open = !self.panel_open;
                    }
                    // Three toolbars: a followed player's video (coach side),
                    // a video in the trash, or a regular local video.
                    if is_remote(&v) {
                        theme::separator_v(ui, 32.0);
                        self.offline_toolbar(ui, &v);
                        self.coaching_toolbar(ui, &mut pl, &v);
                        if self.match_game_id_of(&v).is_some()
                            && theme::icon_button(ui, ic::CHART_BAR, self.match_modal.is_some(), tr("Match stats")).clicked()
                        {
                            self.open_match_stats(&v);
                        }
                        if theme::icon_button(ui, ic::PENCIL_SIMPLE_LINE, self.ann.drawing.is_some(), tr("Annotate: the player will see your drawings (D)")).clicked() {
                            toggle_draw = true;
                        }
                        self.live_toolbar(ui, &v);
                    } else if v.recycled() {
                        theme::separator_v(ui, 32.0);
                        ui.spacing_mut().item_spacing.x = 8.0;
                        // Two-step delete: the first click arms the button, the
                        // second deletes for good.
                        let label = if self.confirm_delete { tr("Confirm deletion") } else { tr("Delete") };
                        if theme::button(ui, Kind::Destructive, None, label).clicked() {
                            if self.confirm_delete {
                                let _ = self.db.delete_forever(&v, false);
                                self.thumbs.remove(&v.uuid);
                                close = true;
                                self.reload();
                            } else {
                                self.confirm_delete = true;
                            }
                        }
                        if theme::button(ui, Kind::Secondary, Some(ic::ARROW_COUNTER_CLOCKWISE), tr("Restore")).clicked() {
                            let _ = self.db.set_recycled(&v.uuid, false);
                            self.reload();
                        }
                    } else {
                        // Compact layout (added right-to-left):
                        // [Cut] [Annotate] [Stats] [★]  |  [Share] [⋯]  |  [Side panel]
                        theme::separator_v(ui, 32.0);

                        // More menu (⋯): Rename, Move to trash.
                        let more_id = ui.make_persistent_id("player_more_menu");
                        let more_open = ui.memory(|m| m.is_popup_open(more_id));
                        let more_resp = theme::icon_button(ui, ic::DOTS_THREE, more_open, tr("More"));
                        if more_resp.clicked() {
                            ui.memory_mut(|m| m.toggle_popup(more_id));
                        }
                        let mut do_rename = false;
                        let mut do_trash = false;
                        egui::popup_below_widget(ui, more_id, &more_resp, egui::PopupCloseBehavior::CloseOnClickOutside, |ui| {
                            ui.set_min_width(190.0);
                            theme::menu_style(ui);
                            ui.style_mut().visuals.widgets.inactive.weak_bg_fill = Color32::TRANSPARENT;
                            ui.style_mut().visuals.widgets.inactive.bg_fill = Color32::TRANSPARENT;
                            ui.with_layout(Layout::top_down_justified(Align::LEFT), |ui| {
                                if ui.button(format!("{}  {}", ic::PENCIL_SIMPLE, tr("Rename"))).clicked() {
                                    do_rename = true;
                                    ui.memory_mut(|m| m.close_popup());
                                }
                                ui.separator();
                                if ui.button(format!("{}  {}", ic::TRASH, tr("Move to trash"))).clicked() {
                                    do_trash = true;
                                    ui.memory_mut(|m| m.close_popup());
                                }
                            });
                        });
                        if do_rename {
                            if let Some(buf) = self.rename.take() {
                                self.rename_focus = false;
                                self.commit_rename(&v, &buf);
                            } else {
                                self.rename = Some(self.title_of(&v));
                                self.rename_focus = true;
                            }
                        }
                        if do_trash {
                            let _ = self.db.set_recycled(&v.uuid, true);
                            self.reload();
                            self.toast(tr("Moved to \"Recently deleted\"").into(), false);
                            close = true;
                        }

                        // Share menu: YouTube, Discord export, File Explorer.
                        let share_id = ui.make_persistent_id("player_share_menu");
                        let discord_id = ui.make_persistent_id("discord_export");
                        let share_open = ui.memory(|m| m.is_popup_open(share_id) || m.is_popup_open(discord_id));
                        let share_resp = theme::icon_button(ui, ic::SHARE_NETWORK, share_open, tr("Share"));
                        if share_resp.clicked() {
                            ui.memory_mut(|m| {
                                if m.is_popup_open(discord_id) {
                                    m.close_popup();
                                } else {
                                    m.toggle_popup(share_id);
                                }
                            });
                        }
                        let uploading = self.uploads.get(&v.uuid).map(|s| match &*s.lock().unwrap() {
                            Upload::Running(f) => *f,
                            _ => 1.0,
                        });
                        let yt_url = self.yt_urls.get(&v.uuid).cloned();
                        let mut open_yt = false;
                        let mut open_discord = false;
                        egui::popup_below_widget(ui, share_id, &share_resp, egui::PopupCloseBehavior::CloseOnClickOutside, |ui| {
                            ui.set_min_width(210.0);
                            theme::menu_style(ui);
                            ui.style_mut().visuals.widgets.inactive.weak_bg_fill = Color32::TRANSPARENT;
                            ui.style_mut().visuals.widgets.inactive.bg_fill = Color32::TRANSPARENT;
                            ui.with_layout(Layout::top_down_justified(Align::LEFT), |ui| {
                                if let Some(url) = yt_url.as_ref() {
                                    if ui.button(format!("{}  {}", icf::YOUTUBE_LOGO, tr("Open on YouTube (already published)"))).clicked() {
                                        util::open_external(url);
                                        ui.memory_mut(|m| m.close_popup());
                                    }
                                } else if uploading.is_none() {
                                    if ui.button(format!("{}  {}", ic::YOUTUBE_LOGO, tr("Publish to YouTube"))).clicked() {
                                        open_yt = true;
                                        ui.memory_mut(|m| m.close_popup());
                                    }
                                }
                                if ui.button(format!("{}  {}", ic::DISCORD_LOGO, tr("Export for Discord"))).clicked() {
                                    open_discord = true;
                                }
                                ui.separator();
                                if ui.button(format!("{}  {}", ic::FOLDER_OPEN, tr("Show in File Explorer"))).clicked() {
                                    util::reveal(&v.path);
                                    ui.memory_mut(|m| m.close_popup());
                                }
                            });
                        });
                        if open_yt {
                            self.open_yt_dialog(&v);
                        }
                        if open_discord {
                            ui.memory_mut(|m| m.open_popup(discord_id));
                        }
                        self.export_popup_ui(ui, &mut pl, &v, &share_resp, discord_id);

                        theme::separator_v(ui, 32.0);

                        // Primary quick actions (right-to-left: ★, Stats, Annotate, Cut).
                        if theme::icon_button(ui, if v.favorite { icf::STAR } else { ic::STAR }, v.favorite, tr("Favorite")).clicked() {
                            let _ = self.db.set_favorite(&v.uuid, !v.favorite);
                            self.reload();
                        }
                        if self.match_game_id_of(&v).is_some()
                            && theme::icon_button(ui, ic::CHART_BAR, self.match_modal.is_some(), tr("Match stats")).clicked()
                        {
                            self.open_match_stats(&v);
                        }
                        if theme::icon_button(ui, ic::PENCIL_SIMPLE_LINE, self.ann.drawing.is_some(), tr("Annotate (D)")).clicked() {
                            toggle_draw = true;
                        }
                        if theme::icon_button(ui, ic::SCISSORS, self.trim.is_some(), tr("Cut a clip")).clicked() {
                            self.trim = if self.trim.is_some() {
                                None
                            } else {
                                // Default range: 15 s starting 5 s before the
                                // playhead, clamped to the video.
                                let pos = pl.position();
                                let d = pl.duration();
                                let start = (pos - 5.0).max(0.0);
                                Some((start, (start + 15.0).min(d)))
                            };
                        }

                        // Active background progress (YouTube upload / Discord export).
                        self.export_status_toolbar(ui, &v);
                        if let Some(f) = uploading {
                            ui.add(egui::Spinner::new().size(14.0));
                            ui.label(theme::secondary(format!("YouTube {:.0}%", f * 100.0), 12.0));
                        }

                        ui.add_space(6.0);
                        ui.spacing_mut().item_spacing.x = 6.0;
                        self.review_toolbar(ui, &mut pl, &v);
                        self.coaching_toolbar(ui, &mut pl, &v);
                        self.live_toolbar(ui, &v);
                    }
                    // What is left between the back button and the actions.
                    ui.add_space(16.0);
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        self.player_title(ui, &v, &pl, &evs);
                    });
                });
            });
        });
        // Deferred until after the toolbar closure, which already borrows `pl`
        // and `self`.
        if toggle_draw {
            self.toggle_drawing(&mut pl, &v);
        }
        let r = ui.max_rect();
        theme::separator_h(ui, ui.cursor().top(), r.left()..=r.right());

        // Side panel made of cards on the page background (coaching, then death review).
        // The panel slides in from the right; the video narrows at the same time.
        let slide = theme::anim::flag(ui.ctx(), egui::Id::new("player_panel_slide"), self.panel_open, theme::anim::SLOW);
        if slide > 0.0 {
            egui::SidePanel::right("player_panel")
                .resizable(false)
                .show_separator_line(false)
                .exact_width(320.0 * slide)
                .frame(egui::Frame::none().fill(c.bg))
                .show_inside(ui, |ui| {
                    ui.multiply_opacity(slide);
                    // Fixed 288 px content width: the cards do not reflow while
                    // the panel slides, they are just revealed.
                    let full = Rect::from_min_size(ui.max_rect().min + vec2(8.0, 20.0), vec2(288.0, (ui.max_rect().height() - 40.0).max(0.0)));
                    let mut inner = ui.new_child(egui::UiBuilder::new().max_rect(full));
                    egui::ScrollArea::vertical().id_salt("player_panel_scroll").auto_shrink([false, false]).show(&mut inner, |ui| {
                        self.coaching_panel(ui, &mut pl, &v);
                        self.notes_panel(ui, &mut pl, &v);
                    });
                });
        }

        let right_margin = egui::lerp(30.0..=16.0, slide);
        // 32 px under the card, so it never touches the bottom of the window.
        egui::Frame::none().inner_margin(Margin { left: 30.0, right: right_margin, top: 20.0, bottom: 32.0 }).show(ui, |ui| {
            let avail = ui.available_rect_before_wrap();
            let lane_count = event_lanes_of(&evs).len();
            let card_h = CARD_PAD_TOP + lane_count as f32 * LANE_H + LANE_AXIS_H + CARD_PAD_BOTTOM;
            // Height of everything under the video (nothing without events);
            // the video gets what is left (at least 160 px) and keeps its
            // aspect ratio.
            let chrome_h = if lane_count == 0 { 0.0 } else { 12.0 + card_h };
            let max_video_h = (avail.height() - chrome_h).max(160.0);
            let fitted = fit(Rect::from_min_size(avail.min, vec2(avail.width(), max_video_h)), pl.aspect());
            let v_size = fitted.size();
            // Leftover vertical space: 35% above, so the block sits slightly
            // above center.
            let top_pad = ((avail.height() - (v_size.y + chrome_h)) * 0.35).max(0.0);
            if top_pad > 0.0 {
                ui.add_space(top_pad);
            }
            let (outer, resp) = ui.allocate_exact_size(vec2(avail.width(), v_size.y), Sense::click());
            let vr = Rect::from_center_size(outer.center(), v_size);
            let v_shadow = egui::Shadow { offset: vec2(0.0, 8.0), blur: 24.0, spread: 0.0, color: c.shadow };
            ui.painter().add(v_shadow.as_shape(vr, Rounding::same(12.0)));
            ui.painter().rect_filled(vr, Rounding::same(12.0), Color32::BLACK);
            if let Some(t) = pl.texture() {
                egui::Image::new((t, vr.size())).rounding(Rounding::same(12.0)).paint_at(ui, vr);
            }
            self.player_rect = vr;
            // Opening: the tile's thumbnail grows up to here, then gives way to the video.
            if let Some(h) = self.hero.as_ref().filter(|h| !h.closing) {
                let t = h.at.elapsed().as_secs_f32() / HERO_SECS;
                // Keep the thumbnail in place until the first decoded frame
                // arrives (bounded, in case decoding never starts).
                let waiting = pl.texture().is_none() && t < 4.0;
                match h.tex {
                    Some(tid) if t < 1.0 || waiting => {
                        let fade = if t < 1.0 || waiting { 1.0 } else { 0.0 };
                        paint_hero(ui.ctx(), tid, h.from, vr, theme::anim::ease_out(t), fade);
                    }
                    _ => self.hero = None,
                }
            }
            let drawing = self.ann.drawing.is_some();
            // Large play glyph over a paused video (not while drawing: it
            // would hide the picture being annotated).
            if pl.paused && !pl.ended && !drawing {
                ui.painter().circle_filled(vr.center(), 30.0, Color32::from_black_alpha(150));
                ui.painter().text(vr.center(), Align2::CENTER_CENTER, icf::PLAY, FontId::new(23.0, theme::fill_family()), Color32::WHITE);
            }
            self.annotation_layer(ui, vr, &mut pl, &v, true);
            self.live_frame(ui, vr, &pl, &v);
            self.drawing_bar(ui, vr, &mut pl, &v);
            if drawing {
                // The click is used for drawing.
            } else if resp.double_clicked() {
                self.set_fullscreen(true);
            } else if resp.clicked() {
                pl.toggle_pause();
            }

            // Control bar floating over the bottom of the video, shown while
            // the mouse moves over it, while paused and during a drag or a
            // trim. Not while drawing: it would cover the picture.
            let hovered = ui.rect_contains_pointer(vr) && self.last_mouse_move.elapsed() < Duration::from_millis(2500);
            let show = !drawing && (hovered || pl.paused || self.scrub.is_some() || self.trim.is_some() || self.speed_menu_open);
            let alpha = theme::anim::flag(ui.ctx(), egui::Id::new("player_controls_fade"), show, theme::anim::FAST);
            if alpha > 0.0 && !drawing {
                let w = (vr.width() - 24.0).max(440.0).min(avail.width());
                let bar = Rect::from_center_size(pos2(vr.center().x, vr.bottom() - 12.0 - 24.0), vec2(w, 48.0));
                // Takes the clicks that fall between the controls, which would
                // otherwise pause the video behind.
                ui.interact(bar, ui.id().with("player_controls"), Sense::click_and_drag());
                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(bar.shrink2(vec2(12.0, 0.0))).layout(Layout::left_to_right(Align::Center)));
                child.multiply_opacity(alpha);
                child.painter().rect_filled(bar, Rounding::same(12.0), c.group.gamma_multiply(0.9));
                self.controls(&mut child, &mut pl, &v, false);
            }
            if show && !pl.paused {
                // Wake up to hide the bar even when no input arrives.
                ui.ctx().request_repaint_after(Duration::from_millis(250));
            }

            // Event lanes in a card aligned with the video (but at least
            // 360 px wide). The title lives in the page header.
            if lane_count == 0 {
                return;
            }
            let col_w = vr.width().max(360.0).min(avail.width());
            let col_x = (vr.center().x - col_w / 2.0).max(avail.left());
            ui.add_space(12.0);
            let card = Rect::from_min_size(pos2(col_x, ui.cursor().top()), vec2(col_w, card_h));
            ui.painter().rect_filled(card, Rounding::same(12.0), c.group);
            let lanes = Rect::from_min_max(card.min + vec2(16.0, CARD_PAD_TOP), card.max - vec2(16.0, CARD_PAD_BOTTOM));
            self.event_lanes(ui, lanes, &mut pl, &evs, false);
            ui.advance_cursor_after_rect(card);
        });

        // Closing drops `pl` (and stops its decoder); otherwise hand it back.
        if close {
            self.close_player();
        } else {
            self.player = Some(pl);
        }
    }

    /// Control bar (play, time, progress or trim bar, volume, speed…).
    /// `overlay`: fullscreen variant, drawn in white on black, without trim.
    fn controls(&mut self, ui: &mut Ui, pl: &mut Player, v: &VideoRow, overlay: bool) {
        let c = p();
        let fg = if overlay { Color32::WHITE } else { c.text };
        let sub_fg = if overlay { Color32::from_white_alpha(185) } else { c.text2 };
        let hover_bg = if overlay { Color32::from_white_alpha(28) } else { c.control };
        let dur = pl.duration();
        // Displayed position: the scrub target while dragging; when paused,
        // the frame actually shown (a seek may still be catching up).
        let pos = self.scrub.unwrap_or_else(|| if pl.paused { pl.shown.max(pl.position()) } else { pl.position() });
        ui.spacing_mut().item_spacing.x = 10.0;

        let play_icon = if pl.paused { icf::PLAY } else { icf::PAUSE };
        let (r, resp) = ui.allocate_exact_size(vec2(32.0, 32.0), Sense::click());
        if resp.hovered() {
            ui.painter().rect_filled(r, Rounding::same(8.0), hover_bg);
        }
        ui.painter().text(r.center(), Align2::CENTER_CENTER, play_icon, FontId::new(16.0, theme::fill_family()), fg);
        if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            pl.toggle_pause();
        }
        ui.label(RichText::new(util::fmt_dur(pos)).monospace().size(12.0).color(fg));

        // Width of the widgets to the right of the bar, as measured on the
        // last frame: it depends on the duration and on the language.
        let trimming = self.trim.is_some() && !overlay;
        let right_id = egui::Id::new(("player_controls_right", trimming));
        let right_w = ui.data(|d| d.get_temp::<f32>(right_id)).unwrap_or(if trimming { 240.0 } else { 208.0 });
        let keep_right_w = |ui: &Ui, bar: Rect| {
            let w = ui.min_rect().right() - bar.right();
            if (w - right_w).abs() > 0.5 {
                ui.data_mut(|d| d.insert_temp(right_id, w));
                ui.ctx().request_repaint();
            }
        };
        let bar_w = (ui.available_width() - right_w).max(80.0);

        if let (Some((mut a, mut b)), false) = (self.trim, overlay) {
            // ---- Trim bar (yellow, QuickTime style)
            let (rect, _) = ui.allocate_exact_size(vec2(bar_w, 30.0), Sense::hover());
            // Time <-> x conversions on the bar.
            let x_of = |t: f64| rect.left() + (t / dur.max(0.001)) as f32 * rect.width();
            let t_of = |x: f32| ((x - rect.left()) / rect.width()).clamp(0.0, 1.0) as f64 * dur;
            let painter = ui.painter();
            painter.rect_filled(rect, Rounding::same(8.0), c.control);
            let sel = Rect::from_min_max(pos2(x_of(a), rect.top()), pos2(x_of(b), rect.bottom()));
            painter.rect_filled(sel, Rounding::same(8.0), c.yellow.gamma_multiply(0.18));
            painter.rect_stroke(sel, Rounding::same(8.0), Stroke::new(2.5_f32, c.yellow));
            for (hx, handle) in [(sel.left(), TrimHandle::Start), (sel.right(), TrimHandle::End)] {
                let hr = Rect::from_center_size(pos2(hx, rect.center().y), vec2(12.0, 30.0));
                painter.rect_filled(hr, Rounding::same(4.0), c.yellow);
                painter.vline(hx, rect.center().y - 6.0..=rect.center().y + 6.0, Stroke::new(1.5_f32, Color32::from_black_alpha(130)));
                let resp = ui.interact(hr.expand(4.0), ui.id().with(("trim", handle as u8)), Sense::drag());
                if resp.drag_started() {
                    self.trim_drag = Some(handle);
                }
                if resp.dragged() {
                    if let Some(px) = resp.interact_pointer_pos() {
                        let t = t_of(px.x);
                        // Handles cannot cross: the clip stays at least 1 s long.
                        match handle {
                            TrimHandle::Start => a = t.min(b - 1.0).max(0.0),
                            TrimHandle::End => b = t.max(a + 1.0).min(dur),
                        }
                        // Throttled preview frames while dragging; the real
                        // seek happens when the drag stops.
                        if self.last_seek.elapsed() > Duration::from_millis(40) {
                            pl.preview(if handle == TrimHandle::Start { a } else { b });
                            self.last_seek = Instant::now();
                        }
                    }
                }
                if resp.drag_stopped() {
                    self.trim_drag = None;
                    pl.seek(if handle == TrimHandle::Start { a } else { b });
                }
                resp.on_hover_cursor(egui::CursorIcon::ResizeHorizontal);
            }
            ui.painter().vline(x_of(pos), rect.top() - 2.0..=rect.bottom() + 2.0, Stroke::new(2.0_f32, c.text));
            self.trim = Some((a, b));
            ui.label(RichText::new(util::fmt_dur(b - a)).monospace().size(12.0).color(c.text2));
            if theme::button(ui, Kind::Secondary, None, tr("Cancel")).clicked() {
                self.trim = None;
            }
            if theme::button(ui, Kind::Primary, None, tr("Create clip")).clicked() {
                self.start_trim(v, a, b);
                self.trim = None;
            }
            keep_right_w(ui, rect);
            return;
        }

        // ---- Progress bar (control_hi track, played part in the accent color)
        let (rect, resp) = ui.allocate_exact_size(vec2(bar_w, 24.0), Sense::click_and_drag());
        let track = Rect::from_center_size(rect.center(), vec2(rect.width(), 5.0));
        let frac = (pos / dur.max(0.001)).clamp(0.0, 1.0) as f32;
        let painter = ui.painter();
        let base = if overlay { Color32::from_white_alpha(70) } else { c.control_hi };
        painter.rect_filled(track, Rounding::same(2.5), base);
        if frac > 0.0 {
            painter.rect_filled(Rect::from_min_size(track.min, vec2((track.width() * frac).max(4.0), 5.0)), Rounding::same(2.5), c.accent);
        }
        // Game event markers on the timeline
        let mut evs = self.video_events(v);
        evs.sort_by(|a, b| a.0.total_cmp(&b.0));
        let event_x = |t: f64| track.left() + track.width() * (t / dur.max(0.001)).clamp(0.0, 1.0) as f32;
        let is_near = |t: f64| resp.hover_pos().is_some_and(|h| (event_x(t) - h.x).abs() <= 7.0);
        let ring_col = if overlay { Color32::from_black_alpha(170) } else { c.group };
        // Two passes so the hovered (enlarged) markers are painted on top.
        for near in [false, true] {
            for (t, e) in evs.iter().filter(|(t, _)| is_near(*t) == near) {
                let center = pos2(event_x(*t), track.center().y);
                let radius = if near { 6.5 } else { 4.5 };
                painter.circle_filled(center, radius, event_color(&e.kind));
                painter.circle_stroke(center, radius, Stroke::new(1.5_f32, ring_col));
            }
        }
        // Annotated moments: small markers above the bar.
        let marks = self.annotation_marks();
        let mark_near = |t: f64| resp.hover_pos().is_some_and(|h| (event_x(t) - h.x).abs() <= 6.0);
        for (t, _) in &marks {
            let x = event_x(*t);
            let big = mark_near(*t);
            let h = if big { 7.0 } else { 5.0 };
            let tip = pos2(x, track.top() - 2.0);
            let col = if overlay { Color32::WHITE } else { c.accent };
            painter.add(egui::Shape::convex_polygon(vec![tip, pos2(x + h * 0.7, tip.y - h), pos2(x - h * 0.7, tip.y - h)], col, Stroke::NONE));
        }
        // Position knob (always visible, enlarged on hover)
        let knob = pos2(track.left() + track.width() * frac, track.center().y);
        let active = resp.hovered() || resp.dragged();
        let kr = if active { 7.5 } else { 6.0 };
        painter.circle_filled(knob + vec2(0.0, 0.8), kr, Color32::from_black_alpha(60));
        painter.circle_filled(knob, kr, Color32::WHITE);
        // A white knob needs an outline on the light theme's pale background.
        if !theme::is_dark() && !overlay {
            painter.circle_stroke(knob, kr, Stroke::new(1.0_f32, c.control_hi));
        }
        painter.circle_filled(knob, 2.4, c.accent);

        // 1.6.0 review: note markers under the bar (click = stop on the note).
        self.note_marks(ui, pl, v, track, dur, overlay);
        let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
        if let Some(px) = resp.interact_pointer_pos() {
            let t = ((px.x - track.left()) / track.width()).clamp(0.0, 1.0) as f64 * dur;
            if resp.dragged() || resp.drag_started() {
                self.scrub = Some(t);
                if self.last_seek.elapsed() > Duration::from_millis(40) {
                    pl.preview(t);
                    self.last_seek = Instant::now();
                }
            }
            // A click on an annotation marker snaps to it and pauses, so the
            // drawing is visible; anywhere else is a plain seek.
            if resp.clicked() {
                match marks.iter().find(|(mt, _)| (event_x(*mt) - px.x).abs() <= 6.0) {
                    Some((mt, _)) => {
                        pl.seek(*mt);
                        pl.set_paused(true);
                    }
                    None => pl.seek(t),
                }
                self.scrub = None;
            }
        }
        if resp.drag_stopped() {
            if let Some(t) = self.scrub.take() {
                pl.seek(t);
            }
        }
        // Tooltip: annotations and game events under the pointer, or just the time.
        if let Some(hp) = resp.hover_pos() {
            let t = ((hp.x - track.left()) / track.width()).clamp(0.0, 1.0) as f64 * dur;
            let near: Vec<&(f64, GameEvent)> = evs.iter().filter(|(et, _)| (event_x(*et) - hp.x).abs() <= 7.0).collect();
            let near_marks: Vec<&(f64, String)> = marks.iter().filter(|(mt, _)| (event_x(*mt) - hp.x).abs() <= 6.0).collect();
            resp.on_hover_ui_at_pointer(|ui| {
                ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
                for (mt, who) in &near_marks {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        ui.label(RichText::new(ic::PENCIL_SIMPLE_LINE).size(13.0).color(c.accent));
                        ui.label(RichText::new(trf("Annotation · {who}", &[("who", who)])).size(12.0).color(c.text));
                        ui.label(RichText::new(util::fmt_dur(*mt)).monospace().size(11.0).color(c.text2));
                    });
                }
                if near.is_empty() && !near_marks.is_empty() {
                    return;
                }
                if near.is_empty() {
                    ui.label(util::fmt_dur(t));
                    return;
                }
                ui.spacing_mut().item_spacing.y = 4.0;
                for (et, e) in near.iter().take(6).map(|ev| (ev.0, &ev.1)) {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        ui.label(RichText::new(event_icon(&e.kind)).font(FontId::new(13.0, theme::fill_family())).color(event_color(&e.kind)));
                        ui.label(RichText::new(&e.label).size(12.0).color(c.text));
                        ui.label(RichText::new(util::fmt_dur(et)).monospace().size(11.0).color(c.text2));
                    });
                }
                if near.len() > 6 {
                    ui.label(RichText::new(trf("+ {n} more", &[("n", &(near.len() - 6))])).size(11.0).color(c.text2));
                }
            });
        }
        ui.label(RichText::new(util::fmt_dur(dur)).monospace().size(12.0).color(sub_fg));

        // Volume
        let vol_icon = if pl.muted || pl.volume() == 0.0 {
            ic::SPEAKER_X
        } else if pl.volume() < 0.5 {
            ic::SPEAKER_LOW
        } else {
            ic::SPEAKER_HIGH
        };
        let (r, vresp) = ui.allocate_exact_size(vec2(30.0, 30.0), Sense::click());
        if vresp.hovered() {
            ui.painter().rect_filled(r, Rounding::same(8.0), hover_bg);
        }
        ui.painter().text(r.center(), Align2::CENTER_CENTER, vol_icon, FontId::proportional(16.0), fg);
        if vresp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            pl.toggle_mute();
            self.player_audio = (pl.volume(), pl.muted);
        }
        let mut vol = pl.volume();
        // The slider's rail is inset already: keep it close to its icon.
        ui.add_space(-8.0);
        ui.spacing_mut().slider_width = 78.0;
        ui.spacing_mut().interact_size.y = 12.0;
        if theme::slider(ui, &mut vol, 0.0..=1.0, false).changed() {
            pl.set_volume(vol);
            self.player_audio = (pl.volume(), pl.muted);
        }
        // Playback speed selector (0.25x .. 4x).
        let cur_speed = pl.speed();
        let speed_label = fmt_speed(cur_speed);
        let speed_col = if (cur_speed - 1.0).abs() > 0.001 { c.accent } else { fg };
        let (sr, sresp) = ui.allocate_exact_size(vec2(44.0, 30.0), Sense::click());
        if sresp.hovered() || self.speed_menu_open {
            ui.painter().rect_filled(sr, Rounding::same(8.0), hover_bg);
        }
        ui.painter().text(
            sr.center(),
            Align2::CENTER_CENTER,
            &speed_label,
            FontId::new(12.0, theme::bold_family()),
            speed_col,
        );
        let sresp = sresp
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text(tr("Playback speed"));
        let mut speed_just_opened = false;
        if sresp.clicked() {
            self.speed_menu_open = !self.speed_menu_open;
            speed_just_opened = self.speed_menu_open;
        } else if sresp.secondary_clicked() || sresp.middle_clicked() {
            pl.set_speed(1.0);
            self.speed_menu_open = false;
        }
        if self.speed_menu_open {
            let menu_w = 82.0;
            let row_h = 26.0;
            let menu_h = crate::player::SPEEDS.len() as f32 * row_h + 12.0;
            let screen = ui.ctx().screen_rect();
            let mx = (sr.center().x - menu_w / 2.0).clamp(screen.left() + 8.0, screen.right() - menu_w - 8.0);
            // Always open above the bottom control bar.
            let my = (sr.top() - menu_h - 8.0).max(screen.top() + 8.0);
            let mut chosen: Option<f64> = None;
            let area = egui::Area::new(egui::Id::new("player_speed_popup"))
                .order(egui::Order::Foreground)
                .fixed_pos(pos2(mx, my))
                .show(ui.ctx(), |ui| {
                    theme::popup_frame().inner_margin(Margin::same(6.0)).show(ui, |ui| {
                        ui.set_width(menu_w - 12.0);
                        ui.spacing_mut().item_spacing.y = 0.0;
                        for &sp in &crate::player::SPEEDS {
                            let active = (sp - cur_speed).abs() < 0.001;
                            let (rr, rresp) = ui.allocate_exact_size(vec2(ui.available_width(), row_h), Sense::click());
                            if active {
                                ui.painter().rect_filled(rr, Rounding::same(6.0), c.selected);
                            } else if rresp.hovered() {
                                ui.painter().rect_filled(rr, Rounding::same(6.0), c.control);
                            }
                            let txt = fmt_speed(sp);
                            let font = if active { FontId::new(12.5, theme::bold_family()) } else { FontId::proportional(12.5) };
                            let col = if active { c.accent } else { c.text };
                            ui.painter().text(rr.center(), Align2::CENTER_CENTER, txt, font, col);
                            if rresp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                                chosen = Some(sp);
                            }
                        }
                    });
                });
            if let Some(sp) = chosen {
                pl.set_speed(sp);
                self.speed_menu_open = false;
            } else if ui.input(|i| i.key_pressed(egui::Key::Escape))
                || (!speed_just_opened
                    && ui.input(|i| i.pointer.any_pressed())
                    && ui
                        .input(|i| i.pointer.interact_pos())
                        .is_some_and(|pos| !area.response.rect.contains(pos) && !sr.contains(pos)))
            {
                self.speed_menu_open = false;
            }
        }
        let fs_icon = if self.fullscreen { ic::CORNERS_IN } else { ic::CORNERS_OUT };
        // As wide as the play button, so both ends of the bar match.
        let (r, fresp) = ui.allocate_exact_size(vec2(32.0, 32.0), Sense::click());
        if fresp.hovered() {
            ui.painter().rect_filled(r, Rounding::same(8.0), hover_bg);
        }
        ui.painter().text(r.center(), Align2::CENTER_CENTER, fs_icon, FontId::proportional(16.0), fg);
        if fresp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(tr("Fullscreen (F)")).clicked() {
            let on = !self.fullscreen;
            self.set_fullscreen(on);
        }
        keep_right_w(ui, rect);
    }

    /// Cuts `start..end` (seconds) out of video `v` into a new clip, on a
    /// worker thread. The clip then goes through the same path as a recording
    /// (`recorder::finish_video`), which reports back with `VideoSaved`.
    fn start_trim(&mut self, v: &VideoRow, start: f64, end: f64) {
        let Some(job) = self.shared.lock().unwrap().job_ctx() else {
            self.toast(tr("FFmpeg not found").into(), true);
            return;
        };
        let src = PathBuf::from(&v.path);
        // The clip is written next to its source video.
        let dir = src.parent().map(|p| p.to_path_buf()).unwrap_or_else(|| self.settings.output_dir.clone());
        let (uuid, game) = (v.uuid.clone(), v.game.clone());
        self.toast(tr("Creating clip…").into(), false);
        std::thread::spawn(move || {
            // "Clip" is the file name stem (data, not UI text).
            let out = util::unique_path(&dir, "Clip", "mp4");
            match ffmpeg::trim(&job.ffmpeg, &src, start, end, &out) {
                Ok(()) => recorder::finish_video(&job, &out, "clip", util::now_ms(), game.as_deref(), Some((&uuid, start, end)), None, false),
                Err(e) => job.send(AppEvent::Error(trf("Clip failed: {e}", &[("e", &e)]))),
            }
        });
    }

    // ================================================================ Settings

    /// Draws the settings page. Widgets edit `self.draft`; actions that need
    /// `&mut self` are recorded in local flags inside the closures and carried
    /// out after them, and the draft is applied at the end if it changed.
    fn settings_view(&mut self, ui: &mut Ui) {
        let mut tab = self.settings_tab;
        let tabs = SettingsTab::ALL.map(|(t, icon, label)| (t, icon, tr(label)));
        page_header(ui, ic::SLIDERS_HORIZONTAL, tr("Settings"), |ui| {
            theme::tabs(ui, &mut tab, &tabs);
        });
        if tab != self.settings_tab {
            self.settings_tab = tab;
            // A hotkey row left waiting belongs to the tab just left.
            self.capturing_hotkey = None;
        }

        let ffmpeg_found = self.shared.lock().unwrap().ffmpeg.clone();
        let used: i64 = self.videos.iter().map(|v| v.size).sum();
        let mut pick_folder = false;
        let mut regen_thumbs = false;
        let mut yt_start = false;
        let yt_busy = self.yt_connect.is_some();
        let update_state = self.update.lock().unwrap().clone();
        let update_ok = !capturing(&self.shared);
        let mut update_action: Option<bool> = None; // Some(true): restart, Some(false): check
        let coach_info = self.coach_settings_info();
        let mut coach_actions = Vec::new();

        // One scroll area per tab (salted id), so each tab keeps its own scroll position.
        // After a tab change the content fades in; the header stays still.
        theme::tab_content(ui, |ui| {
            egui::ScrollArea::vertical().id_salt(("settings", tab as u8)).auto_shrink([false, false]).show(ui, |ui| {
                // Content column capped at 760 px and centered.
                let (width, pad) = theme::column(ui.available_width(), 760.0);
                egui::Frame::none().inner_margin(Margin { left: pad, right: pad, top: 26.0, bottom: 48.0 }).show(ui, |ui| {
                    ui.set_width(width);
                    // Split borrow: the rows below need several fields of `self` at once.
                    let Self { draft: d, outputs, inputs, sound_apps, capturing_hotkey, .. } = self;

                    if tab == SettingsTab::General {
                        theme::group(ui, tr("Application"), None, width, |g| {
                            g.row(tr("Appearance"), None, |ui| {
                                theme::segmented(
                                    ui,
                                    &mut d.appearance,
                                    &[(Appearance::System, tr("Auto")), (Appearance::Light, tr("Light")), (Appearance::Dark, tr("Dark"))],
                                );
                            });
                            g.row(tr("Language"), None, |ui| {
                                use crate::i18n::Language;
                                // Each language is named in its own language.
                                theme::segmented(ui, &mut d.language, &[(Language::System, tr("Auto")), (Language::English, "English"), (Language::French, "Français")]);
                            });
                            g.row(tr("Launch when Windows starts"), None, |ui| {
                                theme::toggle(ui, &mut d.launch_at_startup);
                            });
                            g.row(tr("Close to the notification area"), Some(tr("Quit from the icon's menu")), |ui| {
                                theme::toggle(ui, &mut d.close_to_tray);
                            });
                            g.row(tr("Hide during games"), Some(tr("Shown again on the video when the game ends")), |ui| {
                                theme::toggle(ui, &mut d.hide_during_games);
                            });
                        });
                    }

                    if tab == SettingsTab::Recording {
                        // Footer: what the current settings actually resolve to
                        // (the encoder and screen size come from caches, never
                        // probed from the UI thread).
                        let enc = ffmpeg::resolved_encoder_cached(ffmpeg::RECORD_ENCODER).unwrap_or_default();
                        let v = recorder::video_params(d, &enc, ffmpeg::cached_screen_size(d.monitor));
                        // French writes decimals with a comma; English keeps the point.
                        let dec = |x: f64| {
                            let s = format!("{x:.1}");
                            if crate::i18n::is_french() { s.replace('.', ",") } else { s }
                        };
                        let (mbps, gb) = (dec(v.kbps as f64 / 1000.0), dec(d.estimate_gb_per_hour_at(v.kbps)));
                        let mut foot = trf("{height}p, {fps} fps, {mbps} Mb/s: about {gb} GB per hour.", &[("height", &v.height), ("fps", &v.fps), ("mbps", &mbps), ("gb", &gb)]);
                        if v.gpu {
                            foot.push(' ');
                            foot.push_str(tr("100% GPU capture: native screen resolution."));
                        }
                        if !enc.is_empty() {
                            let label = ffmpeg::encoder_label(&ffmpeg::with_codec(&enc, ffmpeg::RECORD_CODEC));
                            foot.push(' ');
                            foot.push_str(&trf("Encoded with {encoder}.", &[("encoder", &label)]));
                        }
                        theme::group(ui, tr("Video"), Some(&foot), width, |g| {
                            g.row(tr("Quality"), None, |ui| {
                                egui::ComboBox::from_id_salt("preset").selected_text(d.preset.label()).show_ui(ui, |ui| {
                                    for q in QualityPreset::ALL {
                                        ui.selectable_value(&mut d.preset, q, q.label());
                                    }
                                });
                            });
                            if d.preset == QualityPreset::Custom {
                                g.row(tr("Height"), None, |ui| {
                                    ui.add(egui::DragValue::new(&mut d.custom_height).range(360..=2160).suffix(" p"));
                                });
                                g.row(tr("Frames per second"), None, |ui| {
                                    ui.add(egui::DragValue::new(&mut d.custom_fps).range(15..=240));
                                });
                                g.row(tr("Bitrate"), None, |ui| {
                                    ui.add(egui::DragValue::new(&mut d.custom_kbps).range(1000..=100000).speed(100).suffix(" kb/s"));
                                });
                            }
                            g.row(tr("Capture method"), None, |ui| {
                                theme::segmented(ui, &mut d.capture, &[(CaptureMethod::Dda, tr("Duplication")), (CaptureMethod::Gdi, "GDI")]);
                            });
                            // Only Desktop Duplication captures one chosen monitor.
                            if d.capture == CaptureMethod::Dda {
                                g.row(tr("Screen"), None, |ui| {
                                    ui.add(egui::DragValue::new(&mut d.monitor).range(0..=7));
                                });
                            }
                        });
                    }

                    if tab == SettingsTab::Recording {
                        theme::group(
                            ui,
                            tr("Audio"),
                            None,
                            width,
                            |g| {
                                g.row(tr("System sound"), None, |ui| {
                                    theme::toggle(ui, &mut d.system_audio);
                                });
                                if d.system_audio {
                                    g.row(tr("Output"), None, |ui| {
                                        device_combo(ui, "out", &mut d.system_device, outputs);
                                    });
                                    // Volumes go up to 200%: recordings can be boosted.
                                    g.row(tr("System volume"), None, |ui| {
                                        ui.label(theme::secondary(format!("{:.0}%", d.system_volume * 100.0), 12.0));
                                        theme::slider(ui, &mut d.system_volume, 0.0..=2.0, false);
                                    });
                                }
                                g.row(tr("Microphone"), None, |ui| {
                                    theme::toggle(ui, &mut d.mic);
                                });
                                if d.mic {
                                    g.row(tr("Input"), None, |ui| {
                                        device_combo(ui, "in", &mut d.mic_device, inputs);
                                    });
                                    g.row(tr("Microphone volume"), None, |ui| {
                                        ui.label(theme::secondary(format!("{:.0}%", d.mic_volume * 100.0), 12.0));
                                        theme::slider(ui, &mut d.mic_volume, 0.0..=2.0, false);
                                    });
                                    g.row(tr("Noise reduction"), Some(tr("Medium and Strong also remove keyboard clicks (built-in AI, nothing is sent online)")), |ui| {
                                        // "Low" rather than "Light": the key "Light" is the light theme.
                                        theme::segmented(ui, &mut d.mic_denoise, &[(0, tr("Off")), (1, tr("Low")), (2, tr("Medium||noise reduction")), (3, tr("Strong"))]);
                                    });
                                }
                            },
                        );
                    }

                    if tab == SettingsTab::Recording {
                        if d.system_audio {
                            let mut refresh = false;
                            // Apps producing sound, plus those already muted but currently closed.
                            let mut apps = sound_apps.clone();
                            for exe in &d.muted_apps {
                                if !apps.iter().any(|a| &a.exe == exe) {
                                    apps.push(crate::appsound::SoundApp { exe: exe.clone(), name: crate::appsound::display_name(exe) });
                                }
                            }
                            theme::group(
                                ui,
                                tr("Recorded apps"),
                                Some(tr("Sound from apps that are turned off is not recorded; you still hear them. An app shows up here once it has played sound.")),
                                width,
                                |g| {
                                    for app in &apps {
                                        g.row(&app.name, None, |ui| {
                                            let mut on = !d.muted_apps.contains(&app.exe);
                                            if theme::toggle(ui, &mut on).changed() {
                                                if on {
                                                    d.muted_apps.retain(|x| x != &app.exe);
                                                } else {
                                                    d.muted_apps.push(app.exe.clone());
                                                }
                                            }
                                        });
                                    }
                                    g.row(if apps.is_empty() { tr("No app is playing sound") } else { "" }, None, |ui| {
                                        if theme::button(ui, Kind::Secondary, Some(ic::ARROW_CLOCKWISE), tr("Refresh")).clicked() {
                                            refresh = true;
                                        }
                                    });
                                },
                            );
                            if refresh {
                                *sound_apps = crate::appsound::apps_with_sound();
                            }
                        }
                    }

                    if tab == SettingsTab::Recording {
                        theme::group(
                            ui,
                            tr("Automatic recording"),
                            None,
                            width,
                            |g| {
                                g.row(tr("Record my games"), None, |ui| {
                                    theme::toggle(ui, &mut d.auto_record);
                                });
                                if d.auto_record {
                                    for (name, _) in KNOWN_GAMES {
                                        g.row(name, None, |ui| {
                                            let mut on = d.auto_games.iter().any(|x| x == name);
                                            if theme::toggle(ui, &mut on).changed() {
                                                if on {
                                                    d.auto_games.push(name.to_string());
                                                } else {
                                                    d.auto_games.retain(|x| x != name);
                                                }
                                            }
                                        });
                                    }
                                }
                            },
                        );
                    }

                    if tab == SettingsTab::Recording {
                        export::recording_groups(ui, d, width, capturing_hotkey);
                    }

                    if tab == SettingsTab::Library {
                        theme::group(ui, tr("Library"), None, width, |g| {
                            let folder = util::truncate(&d.output_dir.to_string_lossy(), 34);
                            g.row(tr("Videos folder"), Some(&folder), |ui| {
                                if theme::button(ui, Kind::Secondary, None, tr("Choose…")).clicked() {
                                    pick_folder = true;
                                }
                            });
                            g.row(tr("Name videos automatically"), None, |ui| {
                                theme::toggle(ui, &mut d.auto_titles);
                            });
                        });
                    }

                    if tab == SettingsTab::Library {
                        let limit = d.max_storage_gb as f64 * 1e9;
                        theme::group(ui, tr("Storage"), None, width, |g| {
                            // Usage gauge: turns yellow above 75% and red above 90% of the limit.
                            g.custom(|ui| {
                                ui.horizontal(|ui| {
                                    ui.label(theme::text(tr("Space used"), 13.0));
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        ui.label(theme::secondary(trf("{used} of {max} GB", &[("used", &util::fmt_size(used)), ("max", &format!("{:.0}", d.max_storage_gb))]), 12.0));
                                    });
                                });
                                ui.add_space(6.0);
                                let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 8.0), Sense::hover());
                                let frac = (used as f64 / limit.max(1.0)).clamp(0.0, 1.0) as f32;
                                ui.painter().rect_filled(rect, Rounding::same(4.0), p().control);
                                let col = if frac > 0.9 { p().red } else if frac > 0.75 { p().yellow } else { p().accent };
                                ui.painter().rect_filled(Rect::from_min_size(rect.min, vec2((rect.width() * frac).max(4.0), 8.0)), Rounding::same(4.0), col);
                            });
                            g.row(tr("Automatic deletion"), None, |ui| {
                                theme::toggle(ui, &mut d.auto_delete);
                            });
                            if d.auto_delete {
                                g.row(tr("Maximum space"), None, |ui| {
                                    ui.label(theme::secondary(format!("{:.0} GB", d.max_storage_gb), 12.0));
                                    theme::slider(ui, &mut d.max_storage_gb, 5.0..=1000.0, true);
                                });
                                g.row(tr("Delete videos older than"), None, |ui| {
                                    days_combo(ui, "age", &mut d.max_age_days, &[0, 7, 14, 30, 90, 180]);
                                });
                            }
                            g.row(tr("Empty \"Recently deleted\" after"), None, |ui| {
                                days_combo(ui, "trash", &mut d.purge_trash_days, &[0, 1, 7, 30]);
                            });
                            g.row(tr("Thumbnails"), Some(tr("Takes them again at each game's best moment.")), |ui| {
                                if theme::button(ui, Kind::Secondary, Some(ic::IMAGE), tr("Regenerate")).clicked() {
                                    regen_thumbs = true;
                                }
                            });
                        });
                    }

                    if tab == SettingsTab::Library {
                        export::slim_group(ui, d, width);
                    }

                    if tab == SettingsTab::Library {
                        theme::group(ui, "YouTube", None, width, |g| {
                            // Not connected: the user supplies their own Google OAuth
                            // client, then signs in through the browser.
                            if d.yt_refresh_token.is_empty() {
                                g.row(tr("OAuth client ID"), None, |ui| {
                                    ui.add(egui::TextEdit::singleline(&mut d.yt_client_id).hint_text("xxxx.apps.googleusercontent.com").desired_width(260.0));
                                });
                                g.row(tr("Client secret"), None, |ui| {
                                    ui.add(egui::TextEdit::singleline(&mut d.yt_client_secret).password(true).desired_width(260.0));
                                });
                                g.row(tr("Account"), None, |ui| {
                                    if yt_busy {
                                        ui.add(egui::Spinner::new().size(14.0));
                                        ui.label(theme::secondary(tr("Finish signing in in your browser…"), 12.0));
                                    } else if theme::button(ui, Kind::Primary, Some(ic::YOUTUBE_LOGO), tr("Sign in")).clicked() {
                                        yt_start = true;
                                    }
                                });
                            } else {
                                let ch = d.yt_channel.clone();
                                g.row(&ch, Some(tr("Connected")), |ui| {
                                    if theme::button(ui, Kind::Secondary, None, tr("Disconnect")).clicked() {
                                        d.yt_refresh_token.clear();
                                        d.yt_channel.clear();
                                    }
                                });
                            }
                        });
                    }

                    if tab == SettingsTab::General {
                        let up_foot = trf("Installed version: {version}. Updates come from github.com/{repo}.", &[("version", &updater::VERSION), ("repo", &updater::REPO)]);
                        theme::group(ui, tr("Updates"), Some(&up_foot), width, |g| {
                            // Row label and sub-label for each updater state.
                            let (label, sub): (String, Option<String>) = match &update_state {
                                UpdateState::Idle => (tr("No check done yet").into(), None),
                                UpdateState::Checking => (tr("Checking…").into(), None),
                                UpdateState::UpToDate => (trf("{app} is up to date", &[("app", &util::APP_NAME)]), None),
                                UpdateState::Downloading(v, p) => (
                                    trf("Downloading version {version}", &[("version", &v)]),
                                    Some(format!("{:.0}%", p * 100.0)),
                                ),
                                UpdateState::Pending(v) => (
                                    trf("Version {version} installed", &[("version", &v)]),
                                    Some(trf("Active the next time {app} starts", &[("app", &util::APP_NAME)])),
                                ),
                                UpdateState::Failed(e) => (tr("Update failed").into(), Some(util::truncate(e, 70))),
                            };
                            g.row(&label, sub.as_deref(), |ui| match &update_state {
                                UpdateState::Checking | UpdateState::Downloading(..) => {
                                    ui.add(egui::Spinner::new().size(14.0));
                                }
                                UpdateState::Pending(_) => {
                                    // Not during a game or a recording.
                                    if update_ok && theme::button(ui, Kind::Secondary, None, tr("Restart now")).clicked() {
                                        update_action = Some(true);
                                    }
                                }
                                _ => {
                                    if theme::button(ui, Kind::Secondary, None, tr("Check for updates")).clicked() {
                                        update_action = Some(false);
                                    }
                                }
                            });
                        });

                        let support_foot = trf(
                            "{app} is free and open source. Donations first pay for a code-signing certificate (about €70 a year), which removes the Windows warning at install.",
                            &[("app", &util::APP_NAME)],
                        );
                        theme::group(ui, tr("Support the project"), Some(&support_foot), width, |g| {
                            g.row(tr("Buy me a coffee"), Some("buymeacoffee.com/auxance"), |ui| {
                                if theme::button(ui, Kind::Secondary, Some(ic::COFFEE), tr("Donate")).clicked() {
                                    util::open_url(util::SUPPORT_URL);
                                }
                            });
                        });
                    }

                    let found = match &ffmpeg_found {
                        Some(p) => trf("In use: {path}", &[("path", &p.to_string_lossy())]),
                        None => tr("FFmpeg not found").to_string(),
                    };
                    if tab == SettingsTab::Coach {
                        coach_actions = coach::settings_group(ui, d, &coach_info, width);
                    }
                    if tab == SettingsTab::Coach {
                        inbox::settings_group(ui, d, width);
                    }

                    if tab == SettingsTab::Recording {
                        theme::group(ui, tr("Advanced"), Some(&found), width, |g| {
                            g.row(tr("FFmpeg path"), None, |ui| {
                                ui.add(egui::TextEdit::singleline(&mut d.ffmpeg_path).hint_text(tr("automatic")).desired_width(260.0));
                            });
                        });
                    }
                });
            });
        });

        // Deferred actions, now that the closures' borrows of `self` are over.
        self.coach_apply(coach_actions);
        match update_action {
            Some(true) => {
                // Fully closed first, so a failed restart does not leave the
                // player page without a player.
                self.close_player();
                if let Err(e) = relaunch(&self.shared, false) {
                    self.toast(e, true);
                }
            }
            Some(false) => updater::check_async(&self.update, &self.ctx, true),
            None => {}
        }
        // YouTube sign-in blocks until the browser flow finishes: run it on a
        // thread and let `poll_uploads` pick the result up from the slot.
        if yt_start {
            let slot = Arc::new(Mutex::new(None));
            self.yt_connect = Some(slot.clone());
            let (id, secret) = (self.draft.yt_client_id.clone(), self.draft.yt_client_secret.clone());
            let ctx = self.ctx.clone();
            std::thread::spawn(move || {
                let r = youtube::connect(&id, &secret);
                *slot.lock().unwrap() = Some(r);
                ctx.request_repaint();
            });
        }
        // The native folder dialog is modal and blocks this frame, which is
        // fine for a one-off click.
        if pick_folder {
            if let Some(dir) = rfd::FileDialog::new().set_directory(&self.draft.output_dir).pick_folder() {
                self.draft.output_dir = dir;
            }
        }
        if regen_thumbs {
            let videos = self.videos.clone();
            match self.regenerate_thumbs(&videos, true) {
                0 => self.toast(tr("No thumbnail to regenerate").into(), false),
                n => self.toast(trf("Regenerating {n} thumbnail(s)…", &[("n", &n)]), false),
            }
        }
    }

    /// While a hotkey row waits for input, turns the next key press into a
    /// hotkey string ("Ctrl+Alt+F9"). Esc cancels.
    fn handle_hotkey_capture(&mut self, ctx: &egui::Context) {
        let Some(i) = self.capturing_hotkey else { return };
        // Typing in a text field cancels the capture instead of binding the key
        // typed. So does leaving the window: the shortcuts are suspended during
        // a capture and must work again in the game.
        if ctx.wants_keyboard_input() || !ctx.input(|inp| inp.focused) {
            self.capturing_hotkey = None;
            return;
        }
        // Outer `Some`: a key was pressed; inner `None`: it was Esc (cancel).
        let mut result: Option<Option<String>> = None;
        ctx.input(|inp| {
            for ev in &inp.events {
                if let egui::Event::Key { key, pressed: true, repeat: false, modifiers, .. } = ev {
                    if *key == egui::Key::Escape {
                        result = Some(None);
                        break;
                    }
                    // Modifier and key names are the hotkey syntax parsed by
                    // `hotkeys::parse` (data, not UI text).
                    let mut s = String::new();
                    if modifiers.ctrl {
                        s.push_str("Ctrl+");
                    }
                    if modifiers.alt {
                        s.push_str("Alt+");
                    }
                    if modifiers.shift {
                        s.push_str("Shift+");
                    }
                    s.push_str(key.name());
                    result = Some(Some(s));
                    break;
                }
            }
        });
        if let Some(r) = result {
            if let Some(s) = r {
                if hotkeys::parse(&s).is_ok() {
                    match i {
                        HOTKEY_CLIP => self.draft.hotkey_save_replay = s,
                        HOTKEY_RECORD => self.draft.hotkey_toggle_record = s,
                        HOTKEY_MINI => self.draft.hotkey_mini = s,
                        _ => {}
                    }
                } else {
                    self.toast(trf("\"{key}\" cannot be used as a hotkey", &[("key", &s)]), true);
                }
            }
            self.capturing_hotkey = None;
        }
    }

    /// Unregisters the global shortcuts while a hotkey row waits for a key,
    /// and registers the ones of the settings again once it is done. Windows
    /// never sends a registered key to the window: F9 would start a recording
    /// instead of being captured, and two shortcuts could not be swapped.
    fn sync_hotkey_suspend(&mut self) {
        let capturing = self.capturing_hotkey.is_some();
        if capturing == self.hotkeys_suspended {
            return;
        }
        self.hotkeys_suspended = capturing;
        let Some(hk) = self.hotkeys.as_mut() else { return };
        if capturing {
            hk.suspend();
        } else {
            for e in hk.apply(&self.settings) {
                self.toasts.push(Toast { text: e, error: true, at: Instant::now(), born: Instant::now() });
            }
        }
    }

    /// Makes the draft the settings in effect: saves it, hands it to the
    /// recorder, and applies the side effects of whatever changed (hotkeys,
    /// autostart, theme, Coach, capture restart).
    fn apply_settings(&mut self) {
        let new = self.draft.clone();
        let old = std::mem::replace(&mut self.settings, new.clone());
        self.video_meta.borrow_mut().clear();
        // Titles may change (automatic titles, language): search again.
        self.lib_gen += 1;
        if let Err(e) = self.db.save_settings(&new) {
            self.toast(trf("Could not save the settings: {e}", &[("e", &e)]), true);
        }
        self.shared.lock().unwrap().settings = new.clone();
        if old.hotkey_save_replay != new.hotkey_save_replay
            || old.hotkey_mini != new.hotkey_mini
            || old.mini_enabled != new.mini_enabled
            || old.hotkey_toggle_record != new.hotkey_toggle_record
            || old.instant_clip != new.instant_clip // 1.6.0 capture: F8 is released when disabled
        {
            if let Some(hk) = self.hotkeys.as_mut() {
                for e in hk.apply(&new) {
                    self.toasts.push(Toast { text: e, error: true, at: Instant::now(), born: Instant::now() });
                }
            }
        }
        if old.launch_at_startup != new.launch_at_startup {
            util::set_autostart(new.launch_at_startup);
        }
        if old.appearance != new.appearance {
            theme::apply(&self.ctx, Self::wants_dark(&new));
        }
        if old.language != new.language {
            crate::i18n::set(new.language);
        }
        if old.coach_enabled != new.coach_enabled || old.display_name != new.display_name || old.coach_pause_in_game != new.coach_pause_in_game {
            self.coach_configure();
        }
        // Capture settings changed: restart the capture, but only after 1.2 s
        // without further changes, so dragging a slider does not restart FFmpeg
        // on every frame.
        if new.capture_changed(&old) {
            if old.ffmpeg_path != new.ffmpeg_path {
                self.ffmpeg_dirty = true;
            }
            self.restart_at = Some(Instant::now() + Duration::from_millis(1200));
        }
    }

    /// Carries out the capture restart scheduled by `apply_settings`, once the
    /// delay has passed and nothing prevents it.
    fn maybe_restart(&mut self) {
        let Some(at) = self.restart_at else { return };
        // Also wait while a mouse button is held: a slider may still be dragged.
        if Instant::now() < at || self.ctx.input(|i| i.pointer.any_down()) {
            return;
        }
        let (running, recording) = {
            let r = self.shared.lock().unwrap();
            (r.is_running(), r.recording.is_some())
        };
        if recording {
            return; // applied after the recording
        }
        self.restart_at = None;
        // The FFmpeg path changed: locate the executable again.
        if self.ffmpeg_dirty {
            self.ffmpeg_dirty = false;
            let ff = ffmpeg::find_ffmpeg(&self.settings.ffmpeg_path);
            if ff.is_some() {
                // Thumbnails that could not be generated without FFmpeg get
                // another chance.
                self.thumb_requested.clear();
                self.thumbs.retain(|_, t| t.tex.is_some());
            }
            self.shared.lock().unwrap().ffmpeg = ff;
        }
        if running {
            recorder::restart_async(&self.shared);
        }
    }

    // ================================================================ Toasts

    /// Draws the toasts in the bottom-right corner and drops the expired ones.
    fn toasts_ui(&mut self, ctx: &egui::Context) {
        // Errors stay longer (7 s) than regular messages (4 s).
        let life = |t: &Toast| if t.error { 7.0_f32 } else { 4.0 };
        self.toasts.retain(|t| t.at.elapsed().as_secs_f32() < life(t));
        if self.toasts.is_empty() {
            return;
        }
        let c = p();
        let mut moving = false;
        egui::Area::new(egui::Id::new("toasts"))
            .anchor(Align2::RIGHT_BOTTOM, vec2(-16.0, -8.0))
            .order(egui::Order::Foreground)
            .interactable(false)
            .show(ctx, |ui| {
                for t in &self.toasts {
                    // Entry: slides in from the right. Exit: fades out.
                    let enter = theme::anim::ease_out(t.born.elapsed().as_secs_f32() / 0.24);
                    let left = life(t) - t.at.elapsed().as_secs_f32();
                    let exit = (left / 0.3).clamp(0.0, 1.0);
                    moving |= enter < 1.0 || exit < 1.0;
                    let alpha = enter * exit;
                    let shift = egui::emath::TSTransform::from_translation(vec2((1.0 - enter) * 46.0 + (1.0 - exit) * 16.0, 0.0));
                    ui.with_visual_transform(shift, |ui| {
                        ui.multiply_opacity(alpha);
                        egui::Frame::none()
                            .fill(theme::popup_fill())
                            .stroke(Stroke::new(1.0_f32, c.separator))
                            .rounding(Rounding::same(8.0))
                            .shadow(egui::epaint::Shadow { offset: vec2(0.0, 6.0), blur: 20.0, spread: 0.0, color: c.shadow })
                            .inner_margin(Margin::symmetric(12.0, 10.0))
                            .multiply_with_opacity(alpha)
                            .show(ui, |ui| {
                                ui.set_width(300.0);
                                ui.horizontal(|ui| {
                                    let (icon, col) = if t.error { (icf::WARNING_CIRCLE, c.red) } else { (icf::CHECK_CIRCLE, c.accent) };
                                    ui.label(RichText::new(icon).family(theme::fill_family()).size(18.0).color(col));
                                    ui.add(egui::Label::new(RichText::new(&t.text).size(12.5).color(c.text)).wrap());
                                });
                            });
                    });
                    ui.add_space(8.0);
                }
            });
        // Full frame rate while something animates; otherwise wake up often
        // enough to notice expiry.
        if moving {
            ctx.request_repaint();
        } else {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
    }
}

// ==================================================================== Helpers

/// Whether `v` is a followed player's video in Coach mode (served by the local
/// proxy, hence an `http://` path instead of a file path).
fn is_remote(v: &VideoRow) -> bool {
    v.path.starts_with("http://")
}

/// Largest rectangle with the given aspect ratio (width / height) that fits in
/// `area`, centered (letterboxing).
fn fit(area: Rect, aspect: f32) -> Rect {
    let (mut w, mut h) = (area.width(), area.width() / aspect);
    if h > area.height() {
        h = area.height();
        w = h * aspect;
    }
    Rect::from_center_size(area.center(), vec2(w, h))
}

/// 1 when the sidebar is wide, 0 when it is collapsed to icons; in between
/// during the animation (used to fade the labels).
fn side_wide(width: f32) -> f32 {
    ((width - 70.0) / 110.0).clamp(0.0, 1.0)
}

/// Section header of the sidebar: small label, cross-fading to a
/// thin line when the sidebar is collapsed.
fn side_header(ui: &mut Ui, label: &str) {
    let wide = side_wide(ui.available_width());
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 16.0), Sense::hover());
    if wide > 0.0 {
        ui.painter().with_clip_rect(rect).text(
            rect.left_center() + vec2(14.0, 0.0),
            Align2::LEFT_CENTER,
            label,
            FontId::new(12.0, theme::bold_family()),
            p().text3.gamma_multiply(wide),
        );
    }
    if wide < 1.0 {
        let y = rect.center().y;
        ui.painter().hline(rect.left() + 10.0..=rect.right() - 10.0, y, Stroke::new(1.0_f32, p().separator.gamma_multiply(1.0 - wide)));
    }
    ui.add_space(4.0);
}

/// Sidebar item: light pill + accent bar on the left when selected.
/// Collapsed sidebar: icon only, with the name as a tooltip.
fn side_item(ui: &mut Ui, icon: &str, label: &str, count: Option<usize>, selected: bool) -> egui::Response {
    let c = p();
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 38.0), Sense::click());
    let wide = side_wide(rect.width());
    let ctx = ui.ctx().clone();
    // Animated 0..1 factors for hover, selection and press.
    let hov = theme::anim::flag(&ctx, resp.id.with("hov"), resp.hovered(), theme::anim::FAST);
    let on = theme::anim::flag(&ctx, resp.id.with("on"), selected, theme::anim::BASE);
    let down = theme::anim::flag(&ctx, resp.id.with("down"), resp.is_pointer_button_down_on(), 0.07);
    let painter = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
    let bg = theme::lerp_color(theme::lerp_color(Color32::TRANSPARENT, c.hover, hov), c.selected, on);
    if bg.a() > 0 {
        painter.rect_filled(rect.shrink(down), Rounding::same(6.0), bg);
    }
    let fg = theme::lerp_color(c.text2, c.text, hov.max(on));
    let icon_col = theme::lerp_color(fg, c.accent, on);
    let ix = egui::lerp(13.0..=16.0, wide);
    painter.text(rect.left_center() + vec2(ix, 0.0), Align2::LEFT_CENTER, icon, FontId::proportional(18.0), icon_col);
    if wide > 0.0 {
        let font = if selected { FontId::new(13.5, theme::bold_family()) } else { FontId::proportional(13.5) };
        // Leave room for the count on the right, if any.
        let max_w = rect.width() - 46.0 - if count.is_some() { 34.0 } else { 8.0 };
        let shown = fit_text(ui, label, &font, max_w.max(0.0));
        painter.text(rect.left_center() + vec2(44.0, 0.0), Align2::LEFT_CENTER, shown, font, fg.gamma_multiply(wide));
        if let Some(n) = count {
            painter.text(rect.right_center() - vec2(12.0, 0.0), Align2::RIGHT_CENTER, n.to_string(), FontId::proportional(12.0), c.text3.gamma_multiply(wide));
        }
    }
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    if wide < 0.5 {
        resp.on_hover_text(label)
    } else {
        resp
    }
}

/// Truncates `s` with "…" so it fits in `max_w`.
fn fit_text(ui: &Ui, s: &str, font: &FontId, max_w: f32) -> String {
    // Measured with the real font (labels are short, so the linear search is cheap).
    let width = |t: &str| ui.painter().layout_no_wrap(t.to_string(), font.clone(), Color32::WHITE).size().x;
    if width(s) <= max_w {
        return s.to_string();
    }
    let chars: Vec<char> = s.chars().collect();
    let mut n = chars.len();
    while n > 1 {
        n -= 1;
        let t: String = chars[..n].iter().collect::<String>() + "…";
        if width(&t) <= max_w {
            return t;
        }
    }
    "…".into()
}

/// Page header: title on the left, tabs or actions to the right of the title,
/// separator line below.
pub(crate) fn page_header(ui: &mut Ui, icon: &str, title: &str, add: impl FnOnce(&mut Ui)) {
    egui::Frame::none().inner_margin(Margin { left: 30.0, right: 24.0, top: 14.0, bottom: 6.0 }).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.set_min_height(44.0);
            theme::page_title(ui, icon, title);
            ui.add_space(22.0);
            add(ui);
        });
    });
    let r = ui.max_rect();
    theme::separator_h(ui, ui.cursor().top(), r.left()..=r.right());
}

/// Combo box to pick an audio device. An empty `value` means the system default.
fn device_combo(ui: &mut Ui, id: &str, value: &mut String, devices: &[String]) {
    let shown = if value.is_empty() { tr("Default").to_string() } else { util::truncate(value, 30) };
    egui::ComboBox::from_id_salt(id).selected_text(shown).width(240.0).show_ui(ui, |ui| {
        ui.selectable_value(value, String::new(), tr("Default"));
        for d in devices {
            ui.selectable_value(value, d.clone(), d);
        }
    });
}

/// Combo box to pick a number of days among `options`; 0 means never.
fn days_combo(ui: &mut Ui, id: &str, value: &mut u32, options: &[u32]) {
    let label = |d: u32| match d {
        0 => tr("Never").to_string(),
        1 => tr("1 day").to_string(),
        d => trf("{n} days", &[("n", &d)]),
    };
    egui::ComboBox::from_id_salt(id).selected_text(label(*value)).width(120.0).show_ui(ui, |ui| {
        for &d in options {
            ui.selectable_value(value, d, label(d));
        }
    });
}

/// A game, a recording, or a video still being written: restarting now would
/// lose or truncate it.
fn capturing(sh: &recorder::Shared) -> bool {
    let r = sh.lock().unwrap();
    r.recording.is_some() || r.current_game.is_some() || recorder::finalising()
}

/// Nothing the user would notice being interrupted: no capture, no video
/// being slimmed, no coach connected, no download, export or upload.
fn idle(sh: &recorder::Shared) -> bool {
    !capturing(sh)
        && crate::slim::status().current.is_none()
        && crate::remote::host::sessions().is_empty()
        && !crate::remote::offline::any_busy()
        && !updater::ui_busy()
}

/// Finalizes the capture, starts the app again (the version now on disk) and
/// exits. On failure the app keeps running and the error is returned.
fn relaunch(sh: &recorder::Shared, minimized: bool) -> Result<(), String> {
    // The UI thread and `relaunch_watch` can both get here: only the first
    // one to claim the relaunch goes ahead.
    if !updater::claim_relaunch() {
        return Ok(());
    }
    let was_running = sh.lock().unwrap().is_running();
    recorder::shutdown(sh);
    match updater::relaunch(minimized) {
        Ok(()) => std::process::exit(0),
        Err(e) => {
            updater::release_relaunch();
            // The capture was stopped for nothing: start it again.
            if was_running {
                recorder::restart_async(sh);
            }
            Err(e)
        }
    }
}

/// A new version is in place on disk: switch to it when nobody can notice,
/// that is with the window hidden (notification area) or minimized and
/// nothing in progress. With the window on screen the app is left alone; the
/// new version then starts with the next launch.
fn relaunch_watch(sh: recorder::Shared, update: updater::Handle) {
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_secs(5));
        if updater::pending(&update).is_some() && !window::on_screen() && idle(&sh) {
            let _ = relaunch(&sh, true);
        }
    });
}

/// Placeholder for an empty page: what is missing and what to do about it,
/// where the content would start (under the page title). `_icon` is unused:
/// two plain lines read faster than an illustration.
fn empty_state(ui: &mut Ui, _icon: &str, title: &str, sub: &str) {
    egui::Frame::none().inner_margin(Margin { left: 30.0, right: 30.0, top: 26.0, bottom: 0.0 }).show(ui, |ui| {
        ui.set_max_width(520.0);
        ui.label(theme::bold(title, 16.0));
        ui.add_space(2.0);
        ui.add(egui::Label::new(theme::secondary(sub, 13.5)).wrap());
    });
}

impl eframe::App for App {
    /// One frame: housekeeping (events, uploads, settings, updates), then the
    /// sidebar, the current page with its entry animation, and the overlays
    /// (dialogs, toasts).
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // An edit made on the previous frame is applied before anything can change
        // the page (auto-open below), so it is never dropped with the draft.
        if self.editing_settings() && self.draft != self.settings {
            self.apply_settings();
        }
        // Appearance "System": follow a change of the Windows theme while the
        // app runs (a registry read every two seconds).
        if self.snap.is_none() && self.settings.appearance == Appearance::System {
            static CHECKED: std::sync::Mutex<Option<Instant>> = std::sync::Mutex::new(None);
            let mut at = CHECKED.lock().unwrap_or_else(|e| e.into_inner());
            if at.map_or(true, |t| t.elapsed() > Duration::from_secs(2)) {
                *at = Some(Instant::now());
                let dark = theme::system_dark();
                if dark != theme::is_dark() {
                    theme::apply(ctx, dark);
                }
            }
        }
        // Notifications from the League client features.
        // Ongoing game: open its page when a champion select or game starts (setting).
        if crate::lcu::ongoing::take_auto_open() {
            self.close_player();
            self.view = View::Client(league::Page::Ongoing);
        }
        // Apply any setting changes triggered from Mini Lookout.
        let mini_cmds = crate::mini::take_cmds();
        if !mini_cmds.is_empty() {
            for cmd in mini_cmds {
                match cmd {
                    crate::mini::MiniCmd::SetAutoRecord(v) => self.draft.auto_record = v,
                    crate::mini::MiniCmd::SetMic(v) => self.draft.mic = v,
                    crate::mini::MiniCmd::SetMinimapBeep(v) => self.draft.map_beep_enabled = v,
                    crate::mini::MiniCmd::SetEnemySpells(v) => self.draft.overlay_enabled = v,
                    crate::mini::MiniCmd::SetCoachMode(v) => self.draft.coach_enabled = v,
                    crate::mini::MiniCmd::SetShortcuts(list) => self.draft.mini_shortcuts = list,
                }
            }
            self.apply_settings();
        }
        {
            let (recording, buffering) = {
                let r = self.shared.lock().unwrap();
                (r.recording.is_some(), r.buffer_started.is_some())
            };
            crate::mini::sync_app(&self.settings, recording, buffering, &self.coach.code);
        }
        // Mini Lookout: the viewport must be kept alive on every frame,
        // minimized ones included (it lives on while this window is hidden).
        crate::mini::configure(self.settings.mini_enabled && self.snap.is_none(), self.settings.mini_auto_show, self.settings.overlay_loading, &self.settings.hotkey_mini);
        if self.snap.is_none() {
            league::overlay::keep(ctx);
            league::loading::keep(ctx);
        }
        if crate::mini::mini_enabled() {
            league::mini::keep(ctx, self.settings.mini_pos);
            match crate::mini::take_moved() {
                Some(Ok(pos)) => {
                    self.settings.mini_pos = Some(pos);
                    self.draft.mini_pos = Some(pos);
                    let _ = self.db.save_settings(&self.settings);
                }
                // Still moving: saved once it stops.
                Some(Err(wait)) => ctx.request_repaint_after(wait),
                None => {}
            }
        } else {
            league::mini::forget();
        }
        if crate::lcu::take_events_dirty() {
            self.events = self.db.all_events();
            self.match_snapshots = self.db.match_snapshot_index();
            self.video_meta.borrow_mut().clear();
        }
        let lcu_toasts = std::mem::take(&mut crate::lcu::shared().toasts);
        for (error, msg) in lcu_toasts {
            self.toast(msg, error);
        }
        // Closing = going to the background; "Quit" (the icon's menu) really closes.
        if ctx.input(|i| i.viewport().close_requested())
            && self.settings.close_to_tray
            && self.tray.is_some()
            && !window::quitting()
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.close_player();
            // Hidden, the window may not run another frame for a long time:
            // give the shortcuts back now.
            self.capturing_hotkey = None;
            self.sync_hotkey_suspend();
            window::hide();
        }
        self.process_events();
        self.poll_opening();
        // Minimized: nothing to draw. The player pauses and the UI only wakes
        // up for events (resources are left to the game).
        if ctx.input(|i| i.viewport().minimized == Some(true)) {
            if let Some(pl) = self.player.as_mut() {
                pl.set_paused(true);
            }
            self.poll_uploads();
            self.maybe_restart();
            self.inbox_tick(); // 1.6.0 offline: followed players are still polled while minimized
            ctx.request_repaint_after(Duration::from_secs(2));
            return;
        }
        self.poll_uploads();
        self.handle_hotkey_capture(ctx);
        // Before `apply_settings`, which registers a newly captured key itself.
        self.sync_hotkey_suspend();
        // Settings have no "Save" button: any change to the draft applies immediately.
        if self.editing_settings() {
            if self.draft != self.settings {
                self.apply_settings();
            }
        } else {
            // A hotkey row left waiting must not catch keys on another page.
            self.capturing_hotkey = None;
        }
        self.maybe_restart();
        // Work only the UI knows about, which a silent relaunch must not cut.
        updater::set_ui_busy(self.export.running() || !self.uploads.is_empty() || self.live.is_some());
        self.export_tick();
        self.inbox_tick();

        if let Some((v, live)) = &self.overlay_demo {
            if self.loading_demo {
                egui::CentralPanel::default().frame(egui::Frame::none()).show(ctx, |ui| {
                    league::loading::demo_backdrop(ui);
                    league::loading::body(ui, v);
                });
                self.snapshot_tick(ctx);
                return;
            }
            let frame = egui::Frame::none().fill(p().bg).inner_margin(egui::Margin::same(18.0));
            egui::CentralPanel::default().frame(frame).show(ctx, |ui| league::overlay::body(ui, v, Some(live), "F7"));
            self.snapshot_tick(ctx);
            return;
        }
        let fullscreen_player = self.view == View::Player && self.fullscreen;
        if !fullscreen_player {
            self.sidebar(ctx);
        }
        let c = p();
        egui::CentralPanel::default().frame(egui::Frame::none().fill(c.bg)).show(ctx, |ui| {
            if !fullscreen_player {
                let r = ui.max_rect();
                ui.painter().vline(r.left(), r.top()..=r.bottom(), Stroke::new(0.5_f32, c.separator));
                // Not behind the player: nothing should sit around a video.
                if self.view != View::Player {
                    theme::backdrop(ui, r);
                }
            }
            // Page entry: a short fade (200 ms).
            let key = (self.view, self.coll.clone());
            let now = ui.input(|i| i.time);
            if self.page.as_ref().map_or(true, |(k, _)| *k != key) {
                // The very first page is not animated (its start time is put in the past).
                let first = self.page.is_none();
                self.page = Some((key, if first { now - 1.0 } else { now }));
                // The selection belongs to the page it was made on.
                self.select = None;
                self.confirm_group_delete = false;
            }
            let t = ((now - self.page.as_ref().map_or(now, |p| p.1)) / 0.2).clamp(0.0, 1.0) as f32;
            if t < 1.0 {
                ctx.request_repaint();
            }
            // Hover previews only exist in the library: stop any that is running.
            if self.view != View::Library {
                self.preview = None;
                self.hover_since = None;
            }
            ui.scope(|ui| {
                ui.multiply_opacity(t * t * (3.0 - 2.0 * t));
                match self.view {
                    View::Library => self.library(ui),
                    View::Player => self.player_view(ui),
                    View::Settings => self.settings_view(ui),
                    View::Client(league::Page::Assistant) => {
                        league::assistant::ui(ui, &mut self.league.assistant, &mut self.draft, &mut self.capturing_hotkey);
                    }
                    View::Client(pg) => {
                        if let Some(next) = self.league.page(ui, pg) {
                            self.view = View::Client(next);
                        }
                    }
                }
            });
        });
        self.yt_dialog_ui(ctx);
        self.coach_dialogs_ui(ctx);
        self.match_modal_ui(ctx);
        self.palette_ui(ctx);
        self.toasts_ui(ctx);
        // A hotkey row clicked during this frame: free the keys right away.
        self.sync_hotkey_suspend();
        self.snapshot_tick(ctx);
        // Heartbeat: status (recording timer, updater, background events) stays
        // fresh even without input.
        ctx.request_repaint_after(Duration::from_millis(500));
    }

    /// Window closed for good: stop the player and finalize any capture.
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.player = None;
        recorder::shutdown(&self.shared);
    }
}

/// Keeps the `FontFamily` import used.
#[allow(dead_code)]
fn _unused(_: FontFamily) {}

/// Color of a game event, by kind (`kind` is a database value); objectives
/// and anything unknown are neutral.
fn event_color(kind: &str) -> Color32 {
    let c = p();
    match kind {
        "kill" => c.accent,
        "death" => c.red,
        "assist" => c.teal,
        "multikill" => c.yellow,
        _ => c.text2,
    }
}

/// Icon of a game event, by kind; same fallback as `event_color`.
fn event_icon(kind: &str) -> &'static str {
    match kind {
        "kill" => icf::CROSSHAIR,
        "death" => icf::SKULL,
        "assist" => icf::HANDSHAKE,
        "multikill" => icf::FIRE,
        _ => icf::FLAG,
    }
}

/// Clickable chip, e.g. "⚔ Kill · Ahri  12:04".
fn event_chip(ui: &mut Ui, e: &GameEvent, t: f64) -> egui::Response {
    let c = p();
    let col = event_color(&e.kind);
    let icon = ui.painter().layout_no_wrap(event_icon(&e.kind).to_string(), FontId::new(13.0, theme::fill_family()), col);
    let label = ui.painter().layout_no_wrap(e.label.clone(), FontId::proportional(12.0), c.text);
    let time = ui.painter().layout_no_wrap(util::fmt_dur(t), FontId::monospace(11.0), c.text2);
    let w = 10.0 + icon.size().x + 6.0 + label.size().x + 8.0 + time.size().x + 10.0;
    let (rect, resp) = ui.allocate_exact_size(vec2(w, 26.0), Sense::click());
    let fill = if resp.hovered() { c.control_hi } else { c.control };
    ui.painter().rect_filled(rect, Rounding::same(13.0), fill);
    let mut x = rect.left() + 10.0;
    let cy = rect.center().y;
    let iw = icon.size();
    ui.painter().galley(pos2(x, cy - iw.y / 2.0), icon, col);
    x += iw.x + 6.0;
    let lw = label.size();
    ui.painter().galley(pos2(x, cy - lw.y / 2.0), label, c.text);
    x += lw.x + 8.0;
    let tw = time.size();
    ui.painter().galley(pos2(x, cy - tw.y / 2.0), time, c.text2);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Space above the event lanes inside their card (the playhead sticks out).
const CARD_PAD_TOP: f32 = 16.0;
/// Space under the time axis of the event lanes' card.
const CARD_PAD_BOTTOM: f32 = 12.0;
/// Height of one event lane under the video.
const LANE_H: f32 = 24.0;
/// Height of the time axis under the lanes.
const LANE_AXIS_H: f32 = 18.0;

/// Events of a video split into lanes: (event kind, lane name, events), in
/// the order kills, deaths, assists, objectives. Multikills are not a lane:
/// they show as badges next to the title. Empty lanes are left out.
fn event_lanes_of(evs: &[(f64, GameEvent)]) -> Vec<(&'static str, &'static str, Vec<&(f64, GameEvent)>)> {
    let lane = |e: &GameEvent| match e.kind.as_str() {
        "kill" => Some(0),
        "death" => Some(1),
        "assist" => Some(2),
        "multikill" => None,
        _ => Some(3),
    };
    let mut lanes = [("kill", trk("Kills"), vec![]), ("death", trk("Deaths"), vec![]), ("assist", trk("Assists"), vec![]), ("objective", trk("Objectives"), vec![])];
    for e in evs {
        if let Some(i) = lane(&e.1) {
            lanes[i].2.push(e);
        }
    }
    lanes.into_iter().filter(|l| !l.2.is_empty()).collect()
}

/// Multikill labels of a video, each with how many times it happened, in
/// the order they first happened ("Double kill" ×2, "Penta kill" ×1).
fn multikill_badges(evs: &[(f64, GameEvent)]) -> Vec<(String, usize)> {
    let mut out: Vec<(String, usize)> = Vec::new();
    for (_, e) in evs.iter().filter(|(_, e)| e.kind == "multikill") {
        match out.iter_mut().find(|(l, _)| *l == e.label) {
            Some((_, n)) => *n += 1,
            None => out.push((e.label.clone(), 1)),
        }
    }
    out
}

/// Seconds between two labels of the lanes' time axis: the smallest round
/// step that keeps at most 7 labels.
fn axis_step(duration: f64) -> f64 {
    [60.0, 120.0, 300.0, 600.0, 900.0, 1800.0].into_iter().find(|s| duration / s <= 7.0).unwrap_or(3600.0)
}

/// Small yellow capsule in capitals, for a multikill next to the title.
/// Returns false, drawing nothing, when it would not fit in the row.
fn title_badge(ui: &mut Ui, text: &str) -> bool {
    let c = p();
    let g = ui.painter().layout_no_wrap(text.to_uppercase(), FontId::new(10.5, theme::bold_family()), c.yellow);
    let size = g.size() + vec2(14.0, 8.0);
    if size.x > ui.available_width() {
        return false;
    }
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    ui.painter().rect_filled(rect, Rounding::same(5.0), c.yellow.gamma_multiply(0.14));
    ui.painter().galley(rect.min + vec2(7.0, 4.0), g, c.yellow);
    true
}

/// Formats a playback speed nicely (`0.25×`, `0.5×`, `1×`, `1.5×`, `2×`, `4×`).
fn fmt_speed(s: f64) -> String {
    let rounded = (s * 100.0).round() as i64;
    if rounded % 100 == 0 {
        format!("{}×", rounded / 100)
    } else if rounded % 10 == 0 {
        format!("{:.1}×", s)
    } else {
        format!("{:.2}×", s)
    }
}

impl App {
    /// Persists a renamed title for `v` (empty restores the automatic title).
    fn commit_rename(&mut self, v: &VideoRow, name: &str) {
        let trimmed = name.trim();
        let unchanged = v.name.as_deref().map(str::trim) == Some(trimmed)
            || (v.name.is_none() && trimmed == self.title_of(v));
        if !unchanged {
            let _ = self.db.rename(&v.uuid, trimmed);
            self.reload();
        }
    }

    /// Title of the open video, in the player header: the rename field while
    /// renaming, else the title (details on hover) and its multikill badges.
    fn player_title(&mut self, ui: &mut Ui, v: &VideoRow, pl: &Player, evs: &[(f64, GameEvent)]) {
        if let Some(buf) = self.rename.as_mut() {
            let r = ui.add(
                egui::TextEdit::singleline(buf)
                    .font(FontId::new(17.0, theme::bold_family()))
                    .desired_width((ui.available_width() * 0.8).clamp(200.0, 520.0))
                    .margin(vec2(8.0, 4.0)),
            );
            if self.rename_focus {
                r.request_focus();
                self.rename_focus = false;
            }
            let enter = r.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            let esc = ui.input(|i| i.key_pressed(egui::Key::Escape));
            if enter || esc || r.lost_focus() {
                let name = buf.clone();
                self.rename = None;
                self.rename_focus = false;
                if !esc {
                    self.commit_rename(v, &name);
                }
            }
            return;
        }
        let title = self.title_of(v);
        let mut facts = vec![util::kind_label(&v.kind).to_string()];
        facts.extend(v.game.clone());
        facts.push(util::fmt_date_long(v.created_ms));
        facts.push(format!("{}×{}", pl.info.width, pl.info.height));
        facts.push(util::fmt_size(v.size));
        let lbl = ui.add(egui::Label::new(theme::bold(&title, 17.0)).truncate().sense(Sense::click())).on_hover_text(facts.join("  ·  "));
        if !is_remote(v) && !v.recycled() && lbl.double_clicked() {
            self.rename = Some(title.clone());
            self.rename_focus = true;
        }
        ui.spacing_mut().item_spacing.x = 6.0;
        ui.add_space(4.0);
        for (label, n) in multikill_badges(evs) {
            // A single multikill already named by the title adds nothing.
            if n == 1 && title.contains(&label) {
                continue;
            }
            let text = if n > 1 { format!("{label} ×{n}") } else { label };
            // Out of room before the actions: the remaining badges are dropped.
            if !title_badge(ui, &text) {
                break;
            }
        }
    }

    /// Event lanes under the video (or inside the fullscreen transparent top
    /// drawer when `overlay` is true): one row per kind of event laid along
    /// the video, with the playhead across them and a time axis below.
    /// Click a dot to jump 3 s before it, anywhere else on a lane to seek there.
    fn event_lanes(&self, ui: &mut Ui, rect: Rect, pl: &mut Player, evs: &[(f64, GameEvent)], overlay: bool) {
        let c = p();
        let fg = if overlay { Color32::WHITE } else { c.text };
        let muted = if overlay { Color32::from_white_alpha(165) } else { c.text3 };
        let played_bg = if overlay { Color32::from_white_alpha(24) } else { c.control };
        let sep_col = if overlay { Color32::from_white_alpha(26) } else { c.separator };
        let dot_ring = if overlay { Color32::from_black_alpha(200) } else { c.group };
        let playhead_col = if overlay { Color32::WHITE } else { c.accent };
        let lanes = event_lanes_of(evs);
        let dur = pl.duration().max(0.001);
        let painter = ui.painter().clone();
        // Lane names (dot, name, count), laid out first: the lanes start
        // after the widest one.
        let names: Vec<_> = lanes
            .iter()
            .map(|(_, name, items)| {
                let name = painter.layout_no_wrap(tr(name).to_string(), FontId::new(12.0, theme::bold_family()), fg);
                let count = painter.layout_no_wrap(items.len().to_string(), FontId::proportional(12.0), muted);
                (name, count)
            })
            .collect();
        let names_w = names.iter().map(|(n, k)| 14.0 + n.size().x + 6.0 + k.size().x + 12.0).fold(0.0, f32::max);
        let track = Rect::from_min_max(
            pos2(rect.left() + names_w, rect.top()),
            pos2(rect.right(), rect.top() + lanes.len() as f32 * LANE_H),
        );
        let x_of = |t: f64| track.left() + (t / dur).clamp(0.0, 1.0) as f32 * track.width();

        // Registered before the dots, so a dot wins where both overlap.
        let seek = ui.interact(track, ui.id().with(("event_lanes", overlay)), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
        if seek.clicked() {
            if let Some(at) = seek.interact_pointer_pos() {
                pl.seek(((at.x - track.left()) / track.width()).clamp(0.0, 1.0) as f64 * dur);
            }
        }

        // Played part, as on the seek bar.
        let px = x_of(self.scrub.unwrap_or_else(|| pl.position()));
        let played = Rect::from_min_max(track.min, pos2(px, track.bottom()));
        painter.rect_filled(played, Rounding { nw: 6.0, sw: 6.0, ne: 0.0, se: 0.0 }, played_bg);

        for (i, ((kind, _, items), (name, count))) in lanes.iter().zip(names).enumerate() {
            let col = event_color(kind);
            let cy = track.top() + (i as f32 + 0.5) * LANE_H;
            painter.circle_filled(pos2(rect.left() + 4.0, cy), 3.5, col);
            let count_x = rect.left() + 20.0 + name.size().x;
            painter.galley(pos2(rect.left() + 14.0, cy - name.size().y / 2.0), name, fg);
            painter.galley(pos2(count_x, cy - count.size().y / 2.0), count, muted);
            painter.hline(track.left()..=track.right(), track.top() + (i as f32 + 1.0) * LANE_H - 0.5, Stroke::new(1.0_f32, sep_col));
            for (t, e) in items.iter().map(|x| (x.0, &x.1)) {
                let at = pos2(x_of(t), cy);
                let dot = ui
                    .interact(Rect::from_center_size(at, vec2(16.0, 16.0)), ui.id().with(("event_dot", overlay, i, (t * 1000.0) as i64)), Sense::click())
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .on_hover_text(format!("{}  {}", e.label, util::fmt_dur(t)));
                let radius = if dot.hovered() { 7.0 } else { 6.0 };
                painter.circle(at, radius, col, Stroke::new(2.0_f32, dot_ring));
                if dot.clicked() {
                    pl.seek((t - 3.0).max(0.0));
                    pl.set_paused(false);
                }
            }
        }

        // Playhead across the lanes.
        painter.vline(px, (track.top() - 4.0)..=track.bottom(), Stroke::new(2.0_f32, playhead_col));
        painter.circle_filled(pos2(px, track.top() - 4.0), 4.0, playhead_col);

        // Time axis; the end labels are kept inside the track.
        let step = axis_step(dur);
        let mut t = 0.0;
        while t <= dur {
            let x = x_of(t).clamp(track.left() + 14.0, track.right() - 14.0);
            painter.text(pos2(x, track.bottom() + 5.0), Align2::CENTER_TOP, util::fmt_dur(t), FontId::monospace(11.0), muted);
            t += step;
        }
    }
}
