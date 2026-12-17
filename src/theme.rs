//! "Lookout" visual identity: monochrome. Neutral near-black (or paper)
//! surfaces and one bone-white (or ink) accent that only marks state: the
//! active tab, a switch that is on, the main button. Colour is kept for
//! meaning: coral for deaths, enemies, errors and a running recording, green
//! and yellow for results and warnings. Rules instead of boxes, underlined
//! tabs, settings laid out as rows of "title + explanation". Phosphor icons.
//!
//! This module holds the two colour palettes, the font and egui style setup,
//! the shared animation helpers and every custom-painted widget (buttons,
//! toggle, slider, segmented control, tabs, settings cards…). The rest of
//! the UI only draws through these so the whole app looks consistent.

use eframe::egui::{
    self, pos2, vec2, Align2, Color32, FontData, FontDefinitions, FontFamily, FontId, Margin, Rect, Response,
    RichText, Rounding, Sense, Shadow, Stroke, TextStyle, Ui,
};
use std::sync::atomic::{AtomicBool, Ordering};
use crate::i18n::tr;

/// Filled Phosphor icons (selected / active state). Draw with `fill_family()`.
pub use egui_phosphor::fill as icf;
/// Regular (outline) Phosphor icons.
pub use egui_phosphor::regular as ic;

/// Every colour used by the UI. One instance per theme (`DARK`, `LIGHT`);
/// get the active one with `p()`.
#[allow(dead_code)]
pub struct Palette {
    /// Window background.
    pub bg: Color32,
    /// Sidebar background.
    pub sidebar: Color32,
    /// Cards and settings groups (slightly raised from `bg`).
    pub group: Color32,
    /// Resting fill of controls (buttons, fields).
    pub control: Color32,
    /// Hovered / pressed fill of controls.
    pub control_hi: Color32,
    /// Hover highlight for rows and plain buttons.
    pub hover: Color32,
    /// Selected row.
    pub selected: Color32,
    /// Thin divider lines and popup outlines.
    pub separator: Color32,
    /// Thumbnail placeholder.
    pub thumb: Color32,
    /// Primary text.
    pub text: Color32,
    /// Secondary text (descriptions, idle icons).
    pub text2: Color32,
    /// Tertiary text (hints, footnotes).
    pub text3: Color32,
    /// Accent colour (bone white, ink in the light theme): selection,
    /// primary buttons, focus. Neutral on purpose: it marks state, it does
    /// not decorate.
    pub accent: Color32,
    /// Text placed on the accent colour (primary buttons).
    pub on_accent: Color32,
    /// Deaths, enemies, destructive actions, errors and a running recording
    /// (coral).
    pub red: Color32,
    /// Success.
    pub green: Color32,
    /// Warnings.
    pub yellow: Color32,
    /// Extra category colour (event markers, tags): a pink.
    pub purple: Color32,
    /// Extra category colour. Despite the name it is a sky blue.
    pub teal: Color32,
    /// Selected segment of a segmented control.
    pub segment_on: Color32,
    /// Rail of a switch that is off.
    pub switch_off: Color32,
    /// Background of floating windows (dialogs, notifications, menus).
    pub popup: Color32,
    /// Drop shadows.
    pub shadow: Color32,
}

/// Dark theme (the default): neutral near-black, bone white accent.
pub const DARK: Palette = Palette {
    bg: Color32::from_rgb(0x0F, 0x0F, 0x10),
    sidebar: Color32::from_rgb(0x09, 0x09, 0x0A),
    group: Color32::from_rgb(0x15, 0x15, 0x16),
    control: Color32::from_rgb(0x1C, 0x1C, 0x1E),
    control_hi: Color32::from_rgb(0x29, 0x29, 0x2C),
    hover: Color32::from_rgb(0x18, 0x18, 0x1A),
    selected: Color32::from_rgb(0x1C, 0x1C, 0x1E),
    separator: Color32::from_rgb(0x24, 0x24, 0x27),
    thumb: Color32::from_rgb(0x16, 0x16, 0x18),
    text: Color32::from_rgb(0xF2, 0xF1, 0xEE),
    text2: Color32::from_rgb(0xA3, 0xA1, 0x9B),
    text3: Color32::from_rgb(0x84, 0x82, 0x7C),
    accent: Color32::from_rgb(0xED, 0xEB, 0xE4),
    on_accent: Color32::from_rgb(0x11, 0x11, 0x12),
    red: Color32::from_rgb(0xFF, 0x7A, 0x6B),
    green: Color32::from_rgb(0x5B, 0xD6, 0x9A),
    yellow: Color32::from_rgb(0xF0, 0xC4, 0x52),
    purple: Color32::from_rgb(0xF2, 0x8B, 0xD0),
    teal: Color32::from_rgb(0x5C, 0xB8, 0xF5),
    segment_on: Color32::from_rgb(0x2C, 0x2C, 0x30),
    switch_off: Color32::from_rgb(0x3A, 0x3A, 0x3E),
    popup: Color32::from_rgb(0x18, 0x18, 0x1A),
    shadow: Color32::from_black_alpha(150),
};

/// Light theme: neutral paper, ink accent.
pub const LIGHT: Palette = Palette {
    bg: Color32::from_rgb(0xF5, 0xF4, 0xF1),
    sidebar: Color32::from_rgb(0xEC, 0xEA, 0xE6),
    group: Color32::from_rgb(0xFF, 0xFF, 0xFF),
    control: Color32::from_rgb(0xE8, 0xE6, 0xE1),
    control_hi: Color32::from_rgb(0xDB, 0xD8, 0xD2),
    hover: Color32::from_rgb(0xE4, 0xE2, 0xDD),
    selected: Color32::from_rgb(0xFF, 0xFF, 0xFF),
    separator: Color32::from_rgb(0xDD, 0xDA, 0xD4),
    thumb: Color32::from_rgb(0xE3, 0xE1, 0xDC),
    text: Color32::from_rgb(0x15, 0x15, 0x14),
    text2: Color32::from_rgb(0x5A, 0x58, 0x53),
    text3: Color32::from_rgb(0x6C, 0x69, 0x63),
    accent: Color32::from_rgb(0x1C, 0x1C, 0x1A),
    on_accent: Color32::from_rgb(0xFF, 0xFF, 0xFF),
    red: Color32::from_rgb(0xB9, 0x32, 0x22),
    green: Color32::from_rgb(0x17, 0x79, 0x4A),
    yellow: Color32::from_rgb(0x8A, 0x61, 0x00),
    purple: Color32::from_rgb(0xA8, 0x32, 0x7A),
    teal: Color32::from_rgb(0x1A, 0x6F, 0xB0),
    segment_on: Color32::from_rgb(0xFF, 0xFF, 0xFF),
    switch_off: Color32::from_rgb(0xCF, 0xCC, 0xC5),
    popup: Color32::from_rgb(0xFF, 0xFF, 0xFF),
    shadow: Color32::from_black_alpha(35),
};

/// Which palette is active. Global because widgets are free functions
/// called from everywhere; only written by `apply`.
static IS_DARK: AtomicBool = AtomicBool::new(true);

/// The active palette.
pub fn p() -> &'static Palette {
    if IS_DARK.load(Ordering::Relaxed) { &DARK } else { &LIGHT }
}

/// True when the dark theme is active.
pub fn is_dark() -> bool {
    IS_DARK.load(Ordering::Relaxed)
}

/// Semibold UI font family (registered in `setup_fonts`).
pub fn bold_family() -> FontFamily {
    FontFamily::Name("semibold".into())
}

/// Font family whose first font is the filled Phosphor icons.
pub fn fill_family() -> FontFamily {
    FontFamily::Name("icons-fill".into())
}

/// Semibold text in the primary colour.
pub fn bold(text: impl Into<String>, size: f32) -> RichText {
    RichText::new(text).family(bold_family()).size(size).color(p().text)
}

/// Regular text in the primary colour.
pub fn text(text: impl Into<String>, size: f32) -> RichText {
    RichText::new(text).size(size).color(p().text)
}

/// Regular text in the secondary colour.
pub fn secondary(text: impl Into<String>, size: f32) -> RichText {
    RichText::new(text).size(size).color(p().text2)
}

/// Reads the first font file found among `names`, looking in the system
/// fonts folder then in the per-user one (fonts installed "for me only").
fn read_font(names: &[&str]) -> Option<Vec<u8>> {
    let mut dirs = vec![std::path::PathBuf::from(r"C:\Windows\Fonts")];
    if let Some(l) = dirs::data_local_dir() {
        dirs.push(l.join(r"Microsoft\Windows\Fonts"));
    }
    names.iter().find_map(|n| dirs.iter().find_map(|d| std::fs::read(d.join(n)).ok()))
}

/// System fonts read once for the whole run: SF Mono, then the Chinese and
/// Korean fallbacks. They are leaked on purpose to be `'static`: epaint copies
/// owned font bytes for every fonts instance (one per pixels-per-point, rebuilt
/// when the atlas fills), about 33 MB each for the CJK files, while borrowed
/// bytes are shared. The `OnceLock` makes sure they are leaked only once.
fn system_fonts() -> &'static [Option<&'static [u8]>; 3] {
    static FONTS: std::sync::OnceLock<[Option<&'static [u8]>; 3]> = std::sync::OnceLock::new();
    FONTS.get_or_init(|| {
        let leak = |b: Vec<u8>| -> &'static [u8] { Box::leak(b.into_boxed_slice()) };
        [
            read_font(&["SF-Mono-Medium.otf", "SF-Mono-Regular.otf"]).map(leak),
            read_font(&["msyh.ttc", "simsun.ttc"]).map(leak),
            read_font(&["malgun.ttf"]).map(leak),
        ]
    })
}

/// Is Windows in dark mode? (AppsUseLightTheme registry value.)
/// Defaults to dark when the value cannot be read or on other systems.
pub fn system_dark() -> bool {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
        let key: Vec<u16> = "Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize\0".encode_utf16().collect();
        let val: Vec<u16> = "AppsUseLightTheme\0".encode_utf16().collect();
        // `data` only counts when the call succeeds (r == 0): 0 there means
        // apps use the dark theme.
        let mut data: u32 = 1;
        let mut size = 4u32;
        let r = RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            val.as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            &mut data as *mut u32 as *mut core::ffi::c_void,
            &mut size,
        );
        if r == 0 {
            return data == 0;
        }
    }
    true
}

/// Inter Tight Regular, the interface font (also used by the in-game overlay).
pub const FONT_REGULAR: &[u8] = include_bytes!("../assets/fonts/InterTight-Regular.ttf");
/// Inter Tight SemiBold, for titles and emphasis.
pub const FONT_SEMIBOLD: &[u8] = include_bytes!("../assets/fonts/InterTight-SemiBold.ttf");

/// Registers the fonts: UI text, semibold, monospace, icons and CJK fallbacks.
/// Call once at start-up.
pub fn setup_fonts(ctx: &egui::Context) {
    // Inter Tight (embedded, SIL Open Font License, see assets/fonts) for all
    // text, its private use area removed so the Phosphor icons there show;
    // SF Mono for digits if installed, read from the system at run time.
    let mut fonts = FontDefinitions::default();
    egui_phosphor::add_to_fonts(&mut fonts, egui_phosphor::Variant::Regular);
    // The regular Phosphor variant is appended to the default families by
    // the crate; the filled variant is registered by hand for `fill_family`.
    fonts.font_data.insert("phosphor-fill".into(), egui_phosphor::Variant::Fill.font_data());

    // Static bytes, borrowed by every fonts instance instead of copied.
    let [mono, zh, ko] = *system_fonts();

    // A found font is put first; egui's built-in fonts stay as fallbacks.
    let mut prop = fonts.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    fonts.font_data.insert("ui".into(), FontData::from_static(FONT_REGULAR));
    prop.insert(0, "ui".into());
    let mut semi = prop.clone();
    fonts.font_data.insert("ui-semibold".into(), FontData::from_static(FONT_SEMIBOLD));
    semi.insert(0, "ui-semibold".into());
    let mut monof = fonts.families.get(&FontFamily::Monospace).cloned().unwrap_or_default();
    if let Some(b) = mono {
        fonts.font_data.insert("mono".into(), FontData::from_static(b));
        monof.insert(0, "mono".into());
    }
    // Fallback for Chinese, Japanese and Korean (otherwise: empty squares),
    // e.g. for player names. Appended last so Latin text is unaffected.
    for (name, bytes) in [("cjk-zh", zh), ("cjk-ko", ko)] {
        if let Some(b) = bytes {
            fonts.font_data.insert(name.into(), FontData::from_static(b));
            prop.push(name.into());
            semi.push(name.into());
        }
    }
    // Filled icons first, then the normal chain so mixed icon + text still renders.
    let mut fill = vec!["phosphor-fill".to_string()];
    fill.extend(prop.iter().cloned());
    fonts.families.insert(FontFamily::Proportional, prop);
    fonts.families.insert(bold_family(), semi);
    fonts.families.insert(FontFamily::Monospace, monof);
    fonts.families.insert(fill_family(), fill);
    ctx.set_fonts(fonts);
}

/// Switches to the dark or light theme: palette, native title bar, egui
/// visuals and spacing. Call at start-up and whenever the theme changes.
pub fn apply(ctx: &egui::Context, dark: bool) {
    IS_DARK.store(dark, Ordering::Relaxed);
    // egui keeps a dark and a light style and picks one from the theme
    // Windows reports, which can differ from ours (or arrive after this
    // call): the styles set below would then go to the unused one and the
    // pages fall back to egui's white panels. Our setting decides.
    ctx.set_theme(if dark { egui::Theme::Dark } else { egui::Theme::Light });
    // Keep the native Windows title bar in the same tone as the app.
    crate::window::title_bar(dark);
    crate::mini::title_bars(dark);
    let c = p();
    let mut v = if dark { egui::Visuals::dark() } else { egui::Visuals::light() };
    v.panel_fill = c.bg;
    v.window_fill = c.popup;
    v.extreme_bg_color = c.control;
    v.faint_bg_color = c.group;
    v.code_bg_color = c.control;
    v.override_text_color = None;
    v.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, c.text);
    v.selection.bg_fill = c.accent.gamma_multiply(0.45);
    v.selection.stroke = Stroke::new(1.0_f32, c.accent);
    v.hyperlink_color = c.accent;
    v.window_rounding = Rounding::same(10.0);
    v.menu_rounding = Rounding::same(8.0);
    v.window_stroke = Stroke::new(1.0_f32, c.separator);
    v.window_shadow = Shadow { offset: vec2(0.0, 12.0), blur: 36.0, spread: 0.0, color: c.shadow };
    v.popup_shadow = Shadow { offset: vec2(0.0, 8.0), blur: 24.0, spread: 0.0, color: c.shadow };
    v.slider_trailing_fill = true;
    v.handle_shape = egui::style::HandleShape::Circle;
    v.striped = false;
    v.text_cursor.stroke = Stroke::new(2.0_f32, c.accent);
    // Same rounding for every widget state, no outline, and no "expansion"
    // (egui otherwise grows hovered widgets by a pixel, which makes layouts jitter).
    let r = Rounding::same(8.0);
    let w = &mut v.widgets;
    for s in [&mut w.noninteractive, &mut w.inactive, &mut w.hovered, &mut w.active, &mut w.open] {
        s.rounding = r;
        s.expansion = 0.0;
        s.bg_stroke = Stroke::NONE;
    }
    w.noninteractive.bg_fill = c.group;
    w.noninteractive.weak_bg_fill = c.group;
    w.noninteractive.bg_stroke = Stroke::new(1.0_f32, c.separator);
    w.noninteractive.fg_stroke = Stroke::new(1.0_f32, c.text);
    w.inactive.bg_fill = c.control;
    w.inactive.weak_bg_fill = c.control;
    w.inactive.fg_stroke = Stroke::new(1.0_f32, c.text);
    w.hovered.bg_fill = c.control_hi;
    w.hovered.weak_bg_fill = c.control_hi;
    w.hovered.fg_stroke = Stroke::new(1.0_f32, c.text);
    // Neutral, not the accent: the pressed label keeps the text colour,
    // which would vanish on the bone-white accent.
    w.active.bg_fill = c.control_hi;
    w.active.weak_bg_fill = c.control_hi;
    w.active.fg_stroke = Stroke::new(1.0_f32, c.text);
    w.open.bg_fill = c.control;
    w.open.weak_bg_fill = c.control_hi;
    w.open.fg_stroke = Stroke::new(1.0_f32, c.text);
    // Text fields: same fill as controls, accent outline when focused.
    w.inactive.bg_stroke = Stroke::NONE;
    w.hovered.bg_stroke = Stroke::new(1.0_f32, c.control_hi);
    w.active.bg_stroke = Stroke::new(1.0_f32, c.accent);
    ctx.set_visuals(v);

    let mut style = (*ctx.style()).clone();
    style.spacing.item_spacing = vec2(8.0, 6.0);
    style.spacing.button_padding = vec2(12.0, 5.0);
    style.spacing.interact_size.y = 30.0;
    style.spacing.slider_width = 200.0;
    style.spacing.slider_rail_height = 4.0;
    style.spacing.combo_width = 220.0;
    style.spacing.menu_margin = Margin::same(6.0);
    // Thin scroll bars floating over the content instead of taking layout space.
    style.spacing.scroll = egui::style::ScrollStyle::floating();
    style.spacing.scroll.bar_width = 8.0;
    style.text_styles.insert(TextStyle::Body, FontId::proportional(13.5));
    style.text_styles.insert(TextStyle::Button, FontId::proportional(13.5));
    style.text_styles.insert(TextStyle::Small, FontId::proportional(11.5));
    style.text_styles.insert(TextStyle::Monospace, FontId::monospace(12.0));
    style.text_styles.insert(TextStyle::Heading, FontId::new(22.0, bold_family()));
    // Labels are not selectable: a drag on the UI must not start a text selection.
    style.interaction.selectable_labels = false;
    ctx.set_style(style);
}

// ---------------------------------------------------------------- Buttons

/// Visual style of a `button`.
#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    /// Main action of a view: accent fill.
    Primary,
    /// Ordinary action: neutral fill.
    Secondary,
    /// Low-emphasis action: no fill until hovered.
    Plain,
    /// Dangerous action (delete): red text on a red tint.
    Destructive,
    /// Record button: neutral fill with a filled icon.
    Record,
}

/// Animations: durations and curves shared by the whole interface.
pub mod anim {
    use eframe::egui;

    /// Duration of hover feedback, in seconds.
    pub const FAST: f32 = 0.12;
    /// Default duration (toggles, selections, appearing elements).
    pub const BASE: f32 = 0.18;
    /// Duration of larger movements.
    pub const SLOW: f32 = 0.28;

    /// Fast start, gentle landing (cubic ease-out). `t` is clamped to 0..=1.
    pub fn ease_out(t: f32) -> f32 {
        1.0 - (1.0 - t.clamp(0.0, 1.0)).powi(3)
    }

    /// 0 → 1 when `on` becomes true (and back), smoothed (smoothstep).
    pub fn flag(ctx: &egui::Context, id: egui::Id, on: bool, secs: f32) -> f32 {
        let t = ctx.animate_bool_with_time(id, on, secs);
        t * t * (3.0 - 2.0 * t)
    }

    /// 0 → 1 from the moment an element appears (dialog, panel).
    /// Call on every frame while the element is shown.
    pub fn appear(ctx: &egui::Context, id: impl std::hash::Hash) -> f32 {
        let id = egui::Id::new(("appear", id));
        // No explicit "it disappeared" signal exists: the element is known to
        // have been hidden when a frame went by without this call, in which
        // case the animation starts over.
        let now = ctx.input(|i| i.time);
        let pass = ctx.cumulative_pass_nr();
        let (start, _) = ctx.data_mut(|d| {
            let e = d.get_temp_mut_or_insert_with::<(f64, u64)>(id, || (now, pass));
            if pass > e.1 + 1 {
                e.0 = now;
            }
            e.1 = pass;
            *e
        });
        let t = ((now - start) / BASE as f64) as f32;
        if t < 1.0 {
            ctx.request_repaint();
        }
        ease_out(t)
    }

    /// Value that eases toward its target (positions, widths).
    pub fn value(ctx: &egui::Context, id: egui::Id, target: f32, secs: f32) -> f32 {
        ctx.animate_value_with_time(id, target, secs)
    }
}

/// Button (height 32, corner radius 8, icon + text). Primary: accent fill.
/// Pass an empty `label` for an icon-only button.
pub fn button(ui: &mut Ui, kind: Kind, icon: Option<&str>, label: &str) -> Response {
    let c = p();
    let font = FontId::new(13.5, if kind == Kind::Primary { bold_family() } else { FontFamily::Proportional });
    let (fg, icon_col) = match kind {
        Kind::Primary => (c.on_accent, c.on_accent),
        Kind::Destructive => (c.red, c.red),
        Kind::Record => (c.text, c.text),
        _ => (c.text, c.text2),
    };
    // Laid out by hand (not egui's Button) to control the icon font, the
    // exact padding and the animated background.
    let tg = ui.painter().layout_no_wrap(label.to_string(), font.clone(), fg);
    let ig = icon.map(|i| {
        let fam = if kind == Kind::Record { fill_family() } else { FontFamily::Proportional };
        ui.painter().layout_no_wrap(i.to_string(), FontId::new(16.0, fam), icon_col)
    });
    let pad = if label.is_empty() { 8.0 } else { 14.0 };
    let gap = if ig.is_some() && !label.is_empty() { 7.0 } else { 0.0 };
    let w = pad * 2.0 + tg.size().x + gap + ig.as_ref().map(|g| g.size().x).unwrap_or(0.0);
    let (rect, resp) = ui.allocate_exact_size(vec2(w.max(32.0), 32.0), Sense::click());
    let enabled = ui.is_enabled();
    let hov = anim::flag(ui.ctx(), resp.id.with("hov"), resp.hovered() && enabled, anim::FAST);
    let down = anim::flag(ui.ctx(), resp.id.with("down"), resp.is_pointer_button_down_on() && enabled, 0.07);
    let (idle, over, pressed) = match kind {
        Kind::Primary => (c.accent, lerp_color(c.accent, c.bg, 0.12), lerp_color(c.accent, c.bg, 0.24)),
        Kind::Plain => (Color32::TRANSPARENT, c.hover, c.control_hi),
        Kind::Destructive => (c.red.gamma_multiply(0.14), c.red.gamma_multiply(0.22), c.red.gamma_multiply(0.3)),
        _ => (c.control, c.control_hi, lerp_color(c.control_hi, c.text, 0.08)),
    };
    let bg = lerp_color(lerp_color(idle, over, hov), pressed, down);
    // Slight sink on click.
    let rect = rect.shrink(down * 1.2);
    let painter = ui.painter();
    painter.rect_filled(rect, Rounding::same(8.0), bg);
    // Centre the icon + text block in the (possibly wider) rectangle.
    let mut x = rect.center().x - (w - pad * 2.0) / 2.0;
    if let Some(g) = ig {
        let sz = g.size();
        painter.galley(pos2(x, rect.center().y - sz.y / 2.0), g, icon_col);
        x += sz.x + gap;
    }
    let sz = tg.size();
    painter.galley(pos2(x, rect.center().y - sz.y / 2.0), tg, fg);
    if enabled {
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        resp
    }
}

/// Icon-only button (toolbar), 32 px square. `active`: toggled-on state
/// (accent tint, filled icon).
pub fn icon_button(ui: &mut Ui, icon: &str, active: bool, tooltip: &str) -> Response {
    let c = p();
    let (rect, resp) = ui.allocate_exact_size(vec2(32.0, 32.0), Sense::click());
    let hov = anim::flag(ui.ctx(), resp.id.with("hov"), resp.hovered(), anim::FAST);
    let down = anim::flag(ui.ctx(), resp.id.with("down"), resp.is_pointer_button_down_on(), 0.07);
    let on = anim::flag(ui.ctx(), resp.id.with("on"), active, anim::BASE);
    let idle = lerp_color(Color32::TRANSPARENT, c.accent.gamma_multiply(0.14), on);
    let bg = lerp_color(lerp_color(idle, c.control, hov), c.control_hi, down);
    ui.painter().rect_filled(rect.shrink(down * 1.5), Rounding::same(8.0), bg);
    let fam = if active { fill_family() } else { FontFamily::Proportional };
    let col = lerp_color(lerp_color(c.text2, c.text, hov), c.accent, on);
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, icon, FontId::new(17.0 - down, fam), col);
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    if tooltip.is_empty() { resp } else { resp.on_hover_text(tooltip) }
}

/// Switch: accent rail when on. The knob is white when off and takes the
/// "on accent" colour when on, so it stays visible on the bone-white rail.
/// Flips `on` when clicked.
pub fn toggle(ui: &mut Ui, on: &mut bool) -> Response {
    let c = p();
    let (rect, mut resp) = ui.allocate_exact_size(vec2(40.0, 22.0), Sense::click());
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    let t = anim::flag(ui.ctx(), resp.id, *on, anim::BASE);
    let hov = anim::flag(ui.ctx(), resp.id.with("hov"), resp.hovered(), anim::FAST);
    let down = resp.is_pointer_button_down_on();
    let bg = lerp_color(lerp_color(c.switch_off, c.accent, t), c.text, 0.08 * hov * (1.0 - t));
    let painter = ui.painter();
    painter.rect_filled(rect, Rounding::same(11.0), bg);
    // The knob stretches a little while pressed, like a physical switch.
    let stretch = if down { 3.0 } else { 0.0 };
    let x = egui::lerp(rect.left() + 11.0..=rect.right() - 11.0, t);
    let knob = Rect::from_center_size(pos2(x + stretch * (0.5 - t), rect.center().y), vec2(17.0 + stretch, 17.0));
    painter.rect_filled(knob, Rounding::same(8.5), lerp_color(Color32::WHITE, c.on_accent, t));
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Slider: thin rail, filled part and knob in the accent colour.
/// `log`: logarithmic scale (sizes in GB).
pub fn slider<N: egui::emath::Numeric>(ui: &mut Ui, value: &mut N, range: std::ops::RangeInclusive<N>, log: bool) -> Response {
    let c = p();
    let width = ui.spacing().slider_width;
    let (rect, mut resp) = ui.allocate_exact_size(vec2(width, 24.0), Sense::click_and_drag());
    let (lo, hi) = (range.start().to_f64(), range.end().to_f64());
    // Value ↔ 0..1 position along the rail, linear or logarithmic.
    let to_t = |v: f64| -> f32 {
        let t = if log && lo > 0.0 { (v.max(lo).ln() - lo.ln()) / (hi.ln() - lo.ln()) } else { (v - lo) / (hi - lo) };
        t.clamp(0.0, 1.0) as f32
    };
    let from_t = |t: f32| -> f64 {
        let t = t.clamp(0.0, 1.0) as f64;
        if log && lo > 0.0 { (lo.ln() + t * (hi.ln() - lo.ln())).exp() } else { lo + t * (hi - lo) }
    };
    // Knob radius; the rail is inset so the knob never overflows the widget.
    let r = 7.5;
    let x0 = rect.left() + r + 2.0;
    let x1 = rect.right() - r - 2.0;
    // Click or drag anywhere: the value jumps to the pointer.
    if let Some(pos) = resp.interact_pointer_pos() {
        let t = (pos.x - x0) / (x1 - x0);
        let nv = N::from_f64(from_t(t));
        if nv.to_f64() != value.to_f64() {
            *value = nv;
            resp.mark_changed();
        }
    }
    let t = to_t(value.to_f64());
    let cy = rect.center().y;
    let hov = anim::flag(ui.ctx(), resp.id.with("hov"), resp.hovered() || resp.dragged(), anim::FAST);
    let grab = anim::flag(ui.ctx(), resp.id.with("grab"), resp.dragged(), anim::FAST);
    let half = 2.0 + 0.5 * hov;
    let rail = Rect::from_min_max(pos2(x0, cy - half), pos2(x1, cy + half));
    let painter = ui.painter();
    painter.rect_filled(rail, Rounding::same(half), c.control_hi);
    let kx = egui::lerp(x0..=x1, t);
    painter.rect_filled(Rect::from_min_max(rail.min, pos2(kx, rail.max.y)), Rounding::same(half), c.accent);
    let kr = r + 1.5 * hov;
    // Halo while dragging.
    if grab > 0.0 {
        painter.circle_filled(pos2(kx, cy), kr + 5.0 * grab, c.accent.gamma_multiply(0.18 * grab));
    }
    // A ring in the page colour detaches the knob from the rail.
    painter.circle_filled(pos2(kx, cy), kr + 2.0, c.bg);
    painter.circle_filled(pos2(kx, cy), kr - 1.0, c.accent);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Blend of two colours (alpha included). `t` is clamped to 0..=1.
pub fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgba_premultiplied(l(a.r(), b.r()), l(a.g(), b.g()), l(a.b(), b.b()), l(a.a(), b.a()))
}

/// Exclusive choice as pills; the pill slides to the chosen option. Returns true if the value changed.
/// `options`: (value, label) pairs.
pub fn segmented<T: PartialEq + Copy>(ui: &mut Ui, value: &mut T, options: &[(T, &str)]) -> bool {
    let c = p();
    let font = FontId::proportional(13.0);
    let widths: Vec<f32> =
        options.iter().map(|(_, l)| ui.painter().layout_no_wrap(l.to_string(), font.clone(), c.text).size().x + 26.0).collect();
    let total: f32 = widths.iter().sum::<f32>() + 6.0;
    let (rect, _) = ui.allocate_exact_size(vec2(total, 32.0), Sense::hover());
    ui.painter().rect_filled(rect, Rounding::same(7.0), c.control);
    // Id derived from all the labels so two controls in the same Ui do not
    // share their animation state.
    let base = ui.id().with(("seg", options.iter().map(|o| o.1).collect::<Vec<_>>()));
    // Selection pill: animated position and width.
    let mut off = 3.0;
    for ((v, _), w) in options.iter().zip(&widths) {
        if *value == *v {
            let x = anim::value(ui.ctx(), base.with("x"), off, anim::BASE);
            let pw = anim::value(ui.ctx(), base.with("w"), *w, anim::BASE);
            let r = Rect::from_min_size(pos2(rect.left() + x, rect.top() + 3.0), vec2(pw, 26.0));
            ui.painter().rect_filled(r, Rounding::same(5.0), c.segment_on);
        }
        off += w;
    }
    // Second pass: labels and clicks, drawn over the pill.
    let mut x = rect.left() + 3.0;
    let mut changed = false;
    for ((v, label), w) in options.iter().zip(widths) {
        let r = Rect::from_min_size(pos2(x, rect.top() + 3.0), vec2(w, 26.0));
        let resp = ui.interact(r, base.with(label), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
        let selected = *value == *v;
        let hov = anim::flag(ui.ctx(), resp.id.with("hov"), resp.hovered() && !selected, anim::FAST);
        let on = anim::flag(ui.ctx(), resp.id.with("on"), selected, anim::BASE);
        ui.painter().text(
            r.center(),
            Align2::CENTER_CENTER,
            *label,
            font.clone(),
            lerp_color(c.text2, c.text, hov.max(on)),
        );
        if resp.clicked() && !selected {
            *value = *v;
            changed = true;
        }
        x += w;
    }
    changed
}

/// Tab bar (text only; icons when the labels do not fit); the underline slides to the chosen tab.
/// `options`: (value, icon, label). Returns true if the value changed.
pub fn tabs<T: PartialEq + Copy>(ui: &mut Ui, value: &mut T, options: &[(T, &str, &str)]) -> bool {
    let c = p();
    let mut changed = false;
    let base = ui.id().with("tabs");
    // When the labels do not fit, the other tabs show their icon only (the
    // label in a tooltip); if even that is too wide, every tab does.
    let font = FontId::new(14.0, bold_family());
    let full: f32 = options.iter().map(|(_, i, l)| {
        let iw = ui.painter().layout_no_wrap(i.to_string(), FontId::new(16.0, FontFamily::Proportional), c.text2).size().x;
        let lw = ui.painter().layout_no_wrap(l.to_string(), font.clone(), c.text2).size().x;
        let _ = iw;
        lw + 28.0
    }).sum();
    let avail = ui.available_width();
    let icon_w = 16.0 + 24.0 + 4.0;
    let sel_w = options.iter().find(|o| *value == o.0).map(|(_, _, l)| ui.painter().layout_no_wrap(l.to_string(), font.clone(), c.text2).size().x + 7.0).unwrap_or(0.0);
    let compact = full > avail;
    let all_icons = compact && icon_w * options.len() as f32 + sel_w > avail;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 26.0;
        let mut bar: Option<Rect> = None;
        for (v, icon, label) in options {
            let selected = *value == *v;
            let show_label = !compact || (selected && !all_icons);
            let ig = ui.painter().layout_no_wrap(icon.to_string(), FontId::new(16.0, if selected { fill_family() } else { FontFamily::Proportional }), c.text2);
            let tg = ui.painter().layout_no_wrap(if show_label { label.to_string() } else { String::new() }, font.clone(), c.text2);
            let w = if show_label { tg.size().x } else { ig.size().x + 12.0 };
            let (rect, resp) = ui.allocate_exact_size(vec2(w, 40.0), Sense::click());
            let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
            let resp = if show_label { resp } else { resp.on_hover_text(*label) };
            let hov = anim::flag(ui.ctx(), resp.id.with("hov"), resp.hovered() && !selected, anim::FAST);
            let on = anim::flag(ui.ctx(), resp.id.with("on"), selected, anim::BASE);
            // The label alone says which tab is on: full-strength text and
            // the accent rule under it. Icons only stand in when labels do not fit.
            let col = lerp_color(c.text2, c.text, hov.max(on));
            let cy = rect.center().y - 1.0;
            if show_label {
                let tsz = tg.size();
                ui.painter().galley_with_override_text_color(pos2(rect.left(), cy - tsz.y / 2.0), tg, col);
            } else {
                let isz = ig.size();
                ui.painter().galley_with_override_text_color(pos2(rect.center().x - isz.x / 2.0, cy - isz.y / 2.0), ig, col);
            }
            if selected {
                bar = Some(Rect::from_min_max(pos2(rect.left(), rect.bottom() - 2.0), pos2(rect.right(), rect.bottom())));
            }
            if resp.clicked() && !selected {
                // Start of the content fade (see `tab_content`).
                let now = ui.input(|i| i.time);
                ui.ctx().data_mut(|d| d.insert_temp(tab_change_id(), now));
                *value = *v;
                changed = true;
            }
        }
        // Drawn after the loop: the selected tab's rectangle is only known then.
        if let Some(b) = bar {
            let l = anim::value(ui.ctx(), base.with("l"), b.left(), anim::BASE);
            let r = anim::value(ui.ctx(), base.with("r"), b.right(), anim::BASE);
            ui.painter().rect_filled(Rect::from_min_max(pos2(l, b.top()), pos2(r, b.bottom())), Rounding::ZERO, c.accent);
        }
    });
    changed
}

/// Time of the last tab change, shared by every tab bar: a single
/// tabbed page is shown at a time.
fn tab_change_id() -> egui::Id {
    egui::Id::new("tab_change")
}

/// Length of the content fade after a tab change.
const TAB_FADE_SECS: f64 = 0.2;

/// Content of a tabbed page. Right after a tab change it fades in; the
/// header and tab bar stay still.
pub fn tab_content<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    let now = ui.input(|i| i.time);
    let at = ui.ctx().data(|d| d.get_temp::<f64>(tab_change_id())).unwrap_or(f64::MIN);
    let t = ((now - at) / TAB_FADE_SECS) as f32;
    if !(0.0..1.0).contains(&t) {
        return add(ui);
    }
    ui.ctx().request_repaint();
    ui.scope(|ui| {
        ui.multiply_opacity(t * t * (3.0 - 2.0 * t));
        add(ui)
    })
    .inner
}

/// Shortcut key (keycap). `active`: highlighted with an accent outline and text.
pub fn keycap(ui: &mut Ui, label: &str, active: bool) -> Response {
    let c = p();
    let g = ui.painter().layout_no_wrap(label.to_string(), FontId::new(12.5, bold_family()), if active { c.accent } else { c.text });
    let (rect, resp) = ui.allocate_exact_size(vec2(g.size().x + 22.0, 30.0), Sense::click());
    let hov = anim::flag(ui.ctx(), resp.id.with("hov"), resp.hovered(), anim::FAST);
    let down = anim::flag(ui.ctx(), resp.id.with("down"), resp.is_pointer_button_down_on(), 0.07);
    // The key sinks toward its shadow.
    let face = rect.translate(vec2(0.0, 1.6 * down));
    ui.painter().rect_filled(rect.translate(vec2(0.0, 2.0)), Rounding::same(7.0), c.shadow.gamma_multiply(0.7));
    ui.painter().rect_filled(face, Rounding::same(7.0), lerp_color(c.control, c.control_hi, hov));
    if active {
        ui.painter().rect_stroke(face, Rounding::same(7.0), Stroke::new(1.5_f32, c.accent));
    }
    let sz = g.size();
    ui.painter().galley(face.center() - sz / 2.0, g, c.text);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Rounded search field with a magnifying glass; accent outline while typing in it.
/// Returns the response of the text field itself.
pub fn search_field(ui: &mut Ui, value: &mut String, width: f32) -> Response {
    let c = p();
    let out = egui::Frame::none()
        .fill(c.control)
        .rounding(Rounding::same(8.0))
        .inner_margin(Margin::symmetric(10.0, 0.0))
        .show(ui, |ui| {
            ui.set_height(32.0);
            ui.horizontal_centered(|ui| {
                ui.label(RichText::new(ic::MAGNIFYING_GLASS).size(15.0).color(c.text2));
                ui.add(
                    egui::TextEdit::singleline(value)
                        .frame(false)
                        .hint_text(RichText::new(tr("Search")).color(c.text3))
                        .desired_width(width - 44.0)
                        .vertical_align(egui::Align::Center),
                )
            })
            .inner
        });
    let focus = anim::flag(ui.ctx(), out.inner.id.with("focus"), out.inner.has_focus(), anim::BASE);
    if focus > 0.0 {
        ui.painter().rect_stroke(out.response.rect, Rounding::same(8.0), Stroke::new(1.2_f32, c.accent.gamma_multiply(0.8 * focus)));
    }
    out.inner
}

/// Page title (large, bold). `_icon` is the page's sidebar icon, no longer
/// repeated here: the sidebar already shows which page is open.
pub fn page_title(ui: &mut Ui, _icon: &str, title: &str) {
    ui.label(bold(title, 22.0));
}

/// Card: slightly raised background, corner radius 12, no border.
#[allow(dead_code)]
pub fn card() -> egui::Frame {
    egui::Frame::none().fill(p().group).rounding(Rounding::same(12.0)).inner_margin(Margin::same(18.0))
}

/// Small coloured label ("Main", "Fill", "3/5"…): semibold text in `color`,
/// no capsule behind it. The colour alone carries the meaning; a tinted
/// lozenge around every tag only added noise.
pub fn pill(ui: &mut Ui, text: &str, color: Color32) -> Response {
    let g = ui.painter().layout_no_wrap(text.to_string(), FontId::new(12.0, bold_family()), color);
    let (rect, resp) = ui.allocate_exact_size(vec2(g.size().x + 4.0, 20.0), Sense::hover());
    let sz = g.size();
    ui.painter().galley(pos2(rect.left(), rect.center().y - sz.y / 2.0), g, color);
    resp
}

// ---------------------------------------------------------------- Settings sections

/// A settings section being filled in: handed to the closure of `group`.
pub struct Group<'a> {
    /// The section's Ui, for anything that is not a standard row.
    pub ui: &'a mut Ui,
    /// Rows added so far (a faint divider is drawn before every row but the first).
    rows: usize,
    /// Width of the rows.
    width: f32,
}

/// Space above the text of a settings row; the section title in the rail
/// uses the same value so both sit on one line.
const ROW_PAD_Y: f32 = 15.0;

/// Width of the rail holding the section titles, left of the rows. Zero in a
/// narrow column: the title then goes above its rows.
fn rail_width(width: f32) -> f32 {
    if width >= 620.0 { 196.0 } else { 0.0 }
}

impl Group<'_> {
    /// Faint line between two rows of a section.
    fn divider(&mut self) {
        if self.rows > 0 {
            let y = self.ui.cursor().top();
            let x0 = self.ui.min_rect().left();
            self.ui.painter().hline(x0..=x0 + self.width, y, Stroke::new(1.0_f32, p().separator.gamma_multiply(0.55)));
        }
        self.rows += 1;
    }

    /// Row: title and explanation (on several lines if needed) on the left,
    /// control on the right. `add` builds the control, right-aligned.
    pub fn row(&mut self, label: &str, sub: Option<&str>, add: impl FnOnce(&mut Ui)) {
        let c = p();
        self.divider();
        // Text on the left over ~58 % of the width; control on the right.
        let text_w = (self.width * 0.58).max(160.0);
        let title = (!label.is_empty()).then(|| {
            self.ui.painter().layout(label.to_string(), FontId::proportional(14.0), c.text, text_w)
        });
        let desc = sub.filter(|s| !s.is_empty()).map(|s| {
            self.ui.painter().layout(s.to_string(), FontId::proportional(12.5), c.text2, text_w)
        });
        // The row height depends on the wrapped text, so the text is laid
        // out first and painted by hand from the top of the row.
        let text_h = title.as_ref().map_or(0.0, |g| g.size().y)
            + desc.as_ref().map_or(0.0, |g| g.size().y + 2.0);
        let h = (text_h + ROW_PAD_Y * 2.0).max(48.0);
        let (rect, _) = self.ui.allocate_exact_size(vec2(self.width, h), egui::Sense::hover());
        check_spotlight(self.ui, label, rect);
        let painter = self.ui.painter();
        let mut y = rect.top() + ROW_PAD_Y;
        if let Some(g) = title {
            let gh = g.size().y;
            painter.galley(pos2(rect.left(), y), g, c.text);
            y += gh + 2.0;
        }
        if let Some(g) = desc {
            painter.galley(pos2(rect.left(), y), g, c.text2);
        }
        // The control is centred on the first line pair, not on a tall wrapped row.
        let band = h.min(text_h.min(40.0) + ROW_PAD_Y * 2.0).max(48.0);
        let ctrl = egui::Rect::from_min_max(egui::pos2(rect.left() + text_w + 12.0, rect.top()), egui::pos2(rect.right(), rect.top() + band));
        let mut child = self.ui.new_child(egui::UiBuilder::new().max_rect(ctrl).layout(egui::Layout::right_to_left(egui::Align::Center)));
        add(&mut child);
    }

    /// Free-form full-width row.
    pub fn custom(&mut self, add: impl FnOnce(&mut Ui)) {
        self.divider();
        egui::Frame::none().inner_margin(Margin::symmetric(0.0, 12.0)).show(self.ui, |ui| {
            ui.set_width(self.width);
            add(ui);
        });
    }
}

/// Width and side margin of the content column, at most `max` wide. The
/// column starts under the page title (same left margin) instead of floating
/// in the middle of the window.
pub fn column(available: f32, max: f32) -> (f32, f32) {
    let pad = 30.0;
    ((available - 2.0 * pad).clamp(120.0, max + 120.0), pad)
}

/// Settings section: a rule across the column, the title in a rail on the
/// left and the rows on the right; optional note under the rows. No box: the
/// rule and the rail are what separate one section from the next.
pub fn group(ui: &mut Ui, title: &str, footer: Option<&str>, width: f32, add: impl FnOnce(&mut Group)) {
    let c = p();
    let rail = if title.is_empty() { 0.0 } else { rail_width(width) };
    let top = ui.cursor().top();
    let left = ui.cursor().left();
    // The first section of a page sits right under the header's own rule.
    if top - ui.min_rect().top() > 1.0 {
        ui.painter().hline(left..=left + width, top, Stroke::new(1.0_f32, c.separator));
    }
    if rail == 0.0 && !title.is_empty() {
        ui.add_space(ROW_PAD_Y);
        ui.label(bold(title, 14.0));
        ui.add_space(-6.0);
    }
    let resp = ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        if rail > 0.0 {
            let (r, _) = ui.allocate_exact_size(vec2(rail, 48.0), Sense::hover());
            let g = ui.painter().layout(title.to_string(), FontId::new(14.0, bold_family()), c.text, rail - 24.0);
            ui.painter().galley(pos2(r.left(), r.top() + ROW_PAD_Y), g, c.text);
        }
        ui.vertical(|ui| {
            let w = width - rail;
            ui.set_width(w);
            ui.spacing_mut().item_spacing.y = 0.0;
            let mut g = Group { ui, rows: 0, width: w };
            add(&mut g);
            if let Some(f) = footer {
                g.ui.add_space(4.0);
                g.ui.add(egui::Label::new(RichText::new(f).size(12.0).color(c.text3)).wrap());
                g.ui.add_space(10.0);
            }
        });
    });
    if !title.is_empty() {
        check_spotlight(ui, title, resp.response.rect);
    }
    ui.add_space(22.0);
}

struct Spotlight {
    label: String,
    at: std::time::Instant,
    scrolled: bool,
}

fn spotlight_cell() -> &'static std::sync::Mutex<Option<Spotlight>> {
    static CELL: std::sync::OnceLock<std::sync::Mutex<Option<Spotlight>>> = std::sync::OnceLock::new();
    CELL.get_or_init(|| std::sync::Mutex::new(None))
}

/// Scrolls to and briefly highlights the setting row or group whose displayed
/// title matches `label` (used when jumping from the `Ctrl+K` search palette).
pub fn spotlight(label: impl Into<String>) {
    *spotlight_cell().lock().unwrap() = Some(Spotlight {
        label: label.into(),
        at: std::time::Instant::now(),
        scrolled: false,
    });
}

fn check_spotlight(ui: &mut Ui, label: &str, rect: Rect) {
    if label.is_empty() {
        return;
    }
    let mut guard = spotlight_cell().lock().unwrap();
    let Some(sp) = guard.as_mut() else { return };
    let elapsed = sp.at.elapsed().as_secs_f32();
    if elapsed >= 2.2 {
        *guard = None;
        return;
    }
    if sp.label != label {
        return;
    }
    let need_scroll = !sp.scrolled;
    if need_scroll {
        sp.scrolled = true;
    }
    drop(guard);

    if need_scroll {
        ui.scroll_to_rect(rect.expand(48.0), Some(egui::Align::Center));
    }
    let c = p();
    let fade = (1.0 - elapsed / 2.2).clamp(0.0, 1.0).powf(1.25);
    let pulse = fade * (0.72 + 0.28 * (elapsed * 7.5).sin().abs());
    let hl = rect.expand2(vec2(10.0, 2.0));
    ui.painter().rect_filled(hl, Rounding::same(8.0), c.accent.gamma_multiply(0.11 * pulse));
    ui.painter().rect_stroke(hl, Rounding::same(8.0), Stroke::new(1.5_f32, c.accent.gamma_multiply(0.65 * pulse)));
    let bar = Rect::from_min_size(pos2(hl.left(), hl.top() + 6.0), vec2(3.0, (hl.height() - 12.0).max(8.0)));
    ui.painter().rect_filled(bar, Rounding::same(1.5), c.accent.gamma_multiply(0.95 * pulse));
    ui.ctx().request_repaint();
}

// ---------------------------------------------------------------- Misc


/// Background of floating windows (dialogs, notifications, banners).
pub fn popup_fill() -> Color32 {
    p().popup
}

/// Frame of floating windows: corner radius 14, subtle outline, drop shadow.
pub fn popup_frame() -> egui::Frame {
    let c = p();
    egui::Frame::none()
        .fill(popup_fill())
        .rounding(Rounding::same(10.0))
        .stroke(Stroke::new(1.0_f32, c.separator))
        .shadow(Shadow { offset: vec2(0.0, 14.0), blur: 44.0, spread: 0.0, color: c.shadow })
        .inner_margin(Margin::same(22.0))
}

/// Restores clean horizontal padding and rounded hover fills inside an egui
/// context menu (`egui::menu` otherwise zeroes horizontal button padding so
/// labels touch the left edge of the hover rectangle).
pub fn menu_style(ui: &mut Ui) {
    let c = p();
    let s = ui.style_mut();
    s.spacing.button_padding = vec2(10.0, 6.0);
    s.spacing.item_spacing = vec2(0.0, 2.0);
    for w in [&mut s.visuals.widgets.inactive, &mut s.visuals.widgets.hovered, &mut s.visuals.widgets.active] {
        w.rounding = Rounding::same(6.0);
        w.bg_stroke = Stroke::NONE;
        w.expansion = 0.0;
    }
    s.visuals.widgets.hovered.weak_bg_fill = c.control;
    s.visuals.widgets.hovered.bg_fill = c.control;
    s.visuals.widgets.active.weak_bg_fill = c.selected;
    s.visuals.widgets.active.bg_fill = c.selected;
}
/// Faint shapes behind every page, in the spirit of the icon: a large
/// "lookout" disc with two eyes peeking from the bottom-right corner, a thick
/// rounded stroke and a ring. They sit one small step away from the
/// background colour so text and controls stay readable on top of them.
pub fn backdrop(ui: &Ui, rect: Rect) {
    let c = p();
    let tone = lerp_color(c.bg, c.text, 0.035);
    let eye = lerp_color(c.bg, c.text, 0.075);
    let painter = ui.painter().with_clip_rect(rect);
    // Sized from the window, within limits: a small window is not filled
    // with shapes and a large one does not leave them tiny.
    let u = (rect.width().min(rect.height()) / 800.0).clamp(0.7, 1.3);
    // Disc cut by the corner, with its two eyes.
    let o = pos2(rect.right() - 90.0 * u, rect.bottom() - 60.0 * u);
    painter.circle_filled(o, 150.0 * u, tone);
    painter.circle_filled(o + vec2(-52.0, -28.0) * u, 20.0 * u, eye);
    painter.circle_filled(o + vec2(22.0, -45.0) * u, 20.0 * u, eye);
    // Thick stroke with round ends, upper right.
    let a = pos2(rect.right() - 110.0 * u, rect.top() + 270.0 * u);
    let b = a + vec2(60.0, -100.0) * u;
    painter.line_segment([a, b], Stroke::new(28.0 * u, tone));
    painter.circle_filled(a, 14.0 * u, tone);
    painter.circle_filled(b, 14.0 * u, tone);
    // Ring cut by the bottom edge, on the left.
    painter.circle_stroke(pos2(rect.left() + 110.0 * u, rect.bottom() - 20.0 * u), 55.0 * u, Stroke::new(18.0 * u, tone));
}

/// Horizontal divider at height `y` across the range `x`.
pub fn separator_h(ui: &Ui, y: f32, x: std::ops::RangeInclusive<f32>) {
    ui.painter().hline(x, y, Stroke::new(1.0_f32, p().separator));
}

/// App icon: the Lookout mark on a night rounded tile.
pub fn app_icon() -> egui::IconData {
    let n = 64;
    egui::IconData { rgba: crate::icon_px::icon_rgba(n), width: n as u32, height: n as u32 }
}

/// Subtle vertical divider between groups of actions in a toolbar.
pub fn separator_v(ui: &mut Ui, height: f32) {
    let (rect, _) = ui.allocate_exact_size(vec2(10.0, height), Sense::hover());
    let x = rect.center().x;
    let pad = (height - 18.0).max(0.0) / 2.0;
    ui.painter().vline(x, (rect.top() + pad)..=(rect.bottom() - pad), Stroke::new(1.0_f32, p().separator));
}

#[cfg(test)]
mod icon_tests {
    /// Dumps the icon as PNGs (into `LOOKOUT_PNG_DIR`), to check the drawing.
    #[test]
    #[ignore]
    fn icon_png() {
        let dir = std::env::var("LOOKOUT_PNG_DIR").expect("LOOKOUT_PNG_DIR");
        for n in [16, 32, 64, 256] {
            let img = image::RgbaImage::from_raw(n as u32, n as u32, crate::icon_px::icon_rgba(n)).unwrap();
            img.save(format!("{dir}/icon-{n}.png")).unwrap();
        }
    }
}
