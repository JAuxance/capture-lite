//! Direction artistique « Apple » : palettes système macOS (clair/sombre),
//! accent bleu, contrôles natifs (interrupteurs, contrôles segmentés, listes
//! groupées façon Réglages), icônes Phosphor proches des SF Symbols.

use eframe::egui::{
    self, pos2, vec2, Align2, Color32, FontData, FontDefinitions, FontFamily, FontId, Margin, Rect, Response,
    RichText, Rounding, Sense, Shadow, Stroke, TextStyle, Ui,
};
use std::sync::atomic::{AtomicBool, Ordering};

pub use egui_phosphor::fill as icf;
pub use egui_phosphor::regular as ic;

#[allow(dead_code)]
pub struct Palette {
    pub bg: Color32,
    pub sidebar: Color32,
    pub group: Color32,
    pub control: Color32,
    pub control_hi: Color32,
    pub hover: Color32,
    pub selected: Color32,
    pub separator: Color32,
    pub thumb: Color32,
    pub text: Color32,
    pub text2: Color32,
    pub text3: Color32,
    pub accent: Color32,
    pub red: Color32,
    pub green: Color32,
    pub yellow: Color32,
    pub purple: Color32,
    pub teal: Color32,
    pub segment_on: Color32,
    pub shadow: Color32,
}

pub const DARK: Palette = Palette {
    bg: Color32::from_rgb(0x1E, 0x1E, 0x1E),
    sidebar: Color32::from_rgb(0x28, 0x28, 0x2A),
    group: Color32::from_rgb(0x2A, 0x2A, 0x2C),
    control: Color32::from_rgb(0x3A, 0x3A, 0x3C),
    control_hi: Color32::from_rgb(0x48, 0x48, 0x4A),
    hover: Color32::from_rgb(0x33, 0x33, 0x36),
    selected: Color32::from_rgb(0x3E, 0x3E, 0x42),
    separator: Color32::from_rgb(0x3A, 0x3A, 0x3C),
    thumb: Color32::from_rgb(0x2C, 0x2C, 0x2E),
    text: Color32::from_rgb(0xF5, 0xF5, 0xF7),
    text2: Color32::from_rgb(0xA1, 0xA1, 0xA6),
    text3: Color32::from_rgb(0x6E, 0x6E, 0x73),
    accent: Color32::from_rgb(0x0A, 0x84, 0xFF),
    red: Color32::from_rgb(0xFF, 0x45, 0x3A),
    green: Color32::from_rgb(0x30, 0xD1, 0x58),
    yellow: Color32::from_rgb(0xFF, 0xD6, 0x0A),
    purple: Color32::from_rgb(0xBF, 0x5A, 0xF2),
    teal: Color32::from_rgb(0x40, 0xC8, 0xE0),
    segment_on: Color32::from_rgb(0x63, 0x63, 0x66),
    shadow: Color32::from_black_alpha(120),
};

pub const LIGHT: Palette = Palette {
    bg: Color32::from_rgb(0xFF, 0xFF, 0xFF),
    sidebar: Color32::from_rgb(0xEE, 0xEE, 0xF0),
    group: Color32::from_rgb(0xF5, 0xF5, 0xF7),
    control: Color32::from_rgb(0xE5, 0xE5, 0xEA),
    control_hi: Color32::from_rgb(0xD8, 0xD8, 0xDD),
    hover: Color32::from_rgb(0xE6, 0xE6, 0xEA),
    selected: Color32::from_rgb(0xD9, 0xD9, 0xDE),
    separator: Color32::from_rgb(0xE0, 0xE0, 0xE5),
    thumb: Color32::from_rgb(0xE8, 0xE8, 0xED),
    text: Color32::from_rgb(0x1D, 0x1D, 0x1F),
    text2: Color32::from_rgb(0x6E, 0x6E, 0x73),
    text3: Color32::from_rgb(0xA1, 0xA1, 0xA6),
    accent: Color32::from_rgb(0x00, 0x7A, 0xFF),
    red: Color32::from_rgb(0xFF, 0x3B, 0x30),
    green: Color32::from_rgb(0x34, 0xC7, 0x59),
    yellow: Color32::from_rgb(0xFF, 0xCC, 0x00),
    purple: Color32::from_rgb(0xAF, 0x52, 0xDE),
    teal: Color32::from_rgb(0x30, 0xB0, 0xC7),
    segment_on: Color32::from_rgb(0xFF, 0xFF, 0xFF),
    shadow: Color32::from_black_alpha(40),
};

static IS_DARK: AtomicBool = AtomicBool::new(true);

pub fn p() -> &'static Palette {
    if IS_DARK.load(Ordering::Relaxed) { &DARK } else { &LIGHT }
}

pub fn is_dark() -> bool {
    IS_DARK.load(Ordering::Relaxed)
}

pub fn bold_family() -> FontFamily {
    FontFamily::Name("semibold".into())
}

pub fn fill_family() -> FontFamily {
    FontFamily::Name("icons-fill".into())
}

pub fn bold(text: impl Into<String>, size: f32) -> RichText {
    RichText::new(text).family(bold_family()).size(size).color(p().text)
}

pub fn text(text: impl Into<String>, size: f32) -> RichText {
    RichText::new(text).size(size).color(p().text)
}

pub fn secondary(text: impl Into<String>, size: f32) -> RichText {
    RichText::new(text).size(size).color(p().text2)
}

fn read_font(names: &[&str]) -> Option<Vec<u8>> {
    let mut dirs = vec![std::path::PathBuf::from(r"C:\Windows\Fonts")];
    if let Some(l) = dirs::data_local_dir() {
        dirs.push(l.join(r"Microsoft\Windows\Fonts"));
    }
    names.iter().find_map(|n| dirs.iter().find_map(|d| std::fs::read(d.join(n)).ok()))
}

/// Windows est-il en mode sombre ? (AppsUseLightTheme)
pub fn system_dark() -> bool {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
        let key: Vec<u16> = "Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize\0".encode_utf16().collect();
        let val: Vec<u16> = "AppsUseLightTheme\0".encode_utf16().collect();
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

pub fn setup_fonts(ctx: &egui::Context) {
    // SF Pro si installée, sinon Segoe UI ; SF Mono pour les chiffres.
    let mut fonts = FontDefinitions::default();
    egui_phosphor::add_to_fonts(&mut fonts, egui_phosphor::Variant::Regular);
    fonts.font_data.insert("phosphor-fill".into(), egui_phosphor::Variant::Fill.font_data());

    let regular = read_font(&["SF-Pro-Text-Regular.otf", "SF-Pro-Display-Regular.otf", "segoeui.ttf"]);
    let semibold = read_font(&["SF-Pro-Text-Semibold.otf", "SF-Pro-Display-Semibold.otf", "seguisb.ttf"]);
    let mono = read_font(&["SF-Mono-Medium.otf", "SF-Mono-Regular.otf"]);

    let mut prop = fonts.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    if let Some(b) = regular {
        fonts.font_data.insert("ui".into(), FontData::from_owned(b));
        prop.insert(0, "ui".into());
    }
    let mut semi = prop.clone();
    if let Some(b) = semibold {
        fonts.font_data.insert("ui-semibold".into(), FontData::from_owned(b));
        semi.insert(0, "ui-semibold".into());
    }
    let mut monof = fonts.families.get(&FontFamily::Monospace).cloned().unwrap_or_default();
    if let Some(b) = mono {
        fonts.font_data.insert("mono".into(), FontData::from_owned(b));
        monof.insert(0, "mono".into());
    }
    // Secours pour le chinois, le japonais et le coréen (sinon : carrés vides).
    for (name, files) in [("cjk-zh", &["msyh.ttc", "simsun.ttc"][..]), ("cjk-ko", &["malgun.ttf"][..])] {
        if let Some(b) = read_font(files) {
            fonts.font_data.insert(name.into(), FontData::from_owned(b));
            prop.push(name.into());
            semi.push(name.into());
        }
    }
    let mut fill = vec!["phosphor-fill".to_string()];
    fill.extend(prop.iter().cloned());
    fonts.families.insert(FontFamily::Proportional, prop);
    fonts.families.insert(bold_family(), semi);
    fonts.families.insert(FontFamily::Monospace, monof);
    fonts.families.insert(fill_family(), fill);
    ctx.set_fonts(fonts);
}

pub fn apply(ctx: &egui::Context, dark: bool) {
    IS_DARK.store(dark, Ordering::Relaxed);
    let c = p();
    let mut v = if dark { egui::Visuals::dark() } else { egui::Visuals::light() };
    v.panel_fill = c.bg;
    v.window_fill = if dark { Color32::from_rgb(0x2C, 0x2C, 0x2E) } else { Color32::WHITE };
    v.extreme_bg_color = if dark { Color32::from_rgb(0x1A, 0x1A, 0x1C) } else { Color32::WHITE };
    v.faint_bg_color = c.group;
    v.code_bg_color = c.control;
    v.override_text_color = Some(c.text);
    v.selection.bg_fill = c.accent;
    v.selection.stroke = Stroke::new(1.0_f32, Color32::WHITE);
    v.hyperlink_color = c.accent;
    v.window_rounding = Rounding::same(10.0);
    v.menu_rounding = Rounding::same(8.0);
    v.window_stroke = Stroke::new(0.5_f32, c.separator);
    v.window_shadow = Shadow { offset: vec2(0.0, 10.0), blur: 30.0, spread: 0.0, color: c.shadow };
    v.popup_shadow = Shadow { offset: vec2(0.0, 6.0), blur: 18.0, spread: 0.0, color: c.shadow };
    v.slider_trailing_fill = true;
    v.handle_shape = egui::style::HandleShape::Circle;
    v.striped = false;
    let r = Rounding::same(6.0);
    let w = &mut v.widgets;
    for s in [&mut w.noninteractive, &mut w.inactive, &mut w.hovered, &mut w.active, &mut w.open] {
        s.rounding = r;
        s.expansion = 0.0;
        s.bg_stroke = Stroke::NONE;
    }
    w.noninteractive.bg_fill = c.group;
    w.noninteractive.weak_bg_fill = c.group;
    w.noninteractive.bg_stroke = Stroke::new(0.5_f32, c.separator);
    w.noninteractive.fg_stroke = Stroke::new(1.0_f32, c.text);
    w.inactive.bg_fill = c.control;
    w.inactive.weak_bg_fill = c.control;
    w.inactive.fg_stroke = Stroke::new(1.0_f32, c.text);
    w.hovered.bg_fill = c.control_hi;
    w.hovered.weak_bg_fill = c.control_hi;
    w.hovered.fg_stroke = Stroke::new(1.0_f32, c.text);
    w.active.bg_fill = c.accent;
    w.active.weak_bg_fill = c.control_hi;
    w.active.fg_stroke = Stroke::new(1.0_f32, c.text);
    w.open.bg_fill = c.control;
    w.open.weak_bg_fill = c.control;
    w.open.fg_stroke = Stroke::new(1.0_f32, c.text);
    // Slider : rail gris, poignée blanche
    w.inactive.bg_fill = c.control;
    ctx.set_visuals(v);

    let mut style = (*ctx.style()).clone();
    style.spacing.item_spacing = vec2(8.0, 6.0);
    style.spacing.button_padding = vec2(10.0, 4.0);
    style.spacing.interact_size.y = 26.0;
    style.spacing.slider_width = 200.0;
    style.spacing.slider_rail_height = 4.0;
    style.spacing.combo_width = 220.0;
    style.spacing.menu_margin = Margin::same(5.0);
    style.spacing.scroll = egui::style::ScrollStyle::floating();
    style.text_styles.insert(TextStyle::Body, FontId::proportional(13.0));
    style.text_styles.insert(TextStyle::Button, FontId::proportional(13.0));
    style.text_styles.insert(TextStyle::Small, FontId::proportional(11.0));
    style.text_styles.insert(TextStyle::Monospace, FontId::monospace(12.0));
    style.text_styles.insert(TextStyle::Heading, FontId::new(22.0, bold_family()));
    style.interaction.selectable_labels = false;
    ctx.set_style(style);
}

// ---------------------------------------------------------------- Boutons

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    Primary,
    Secondary,
    Plain,
    Destructive,
    Record,
}

/// Bouton façon macOS (hauteur 28, coins 7, icône + texte).
pub fn button(ui: &mut Ui, kind: Kind, icon: Option<&str>, label: &str) -> Response {
    let c = p();
    let font = FontId::proportional(13.0);
    let (fg, icon_col) = match kind {
        Kind::Primary => (Color32::WHITE, Color32::WHITE),
        Kind::Destructive => (c.red, c.red),
        Kind::Record => (c.text, c.red),
        _ => (c.text, c.text),
    };
    let tg = ui.painter().layout_no_wrap(label.to_string(), font.clone(), fg);
    let ig = icon.map(|i| {
        let fam = if kind == Kind::Record { fill_family() } else { FontFamily::Proportional };
        ui.painter().layout_no_wrap(i.to_string(), FontId::new(15.0, fam), icon_col)
    });
    let pad = if label.is_empty() { 7.0 } else { 12.0 };
    let gap = if ig.is_some() && !label.is_empty() { 6.0 } else { 0.0 };
    let w = pad * 2.0 + tg.size().x + gap + ig.as_ref().map(|g| g.size().x).unwrap_or(0.0);
    let (rect, resp) = ui.allocate_exact_size(vec2(w.max(28.0), 28.0), Sense::click());
    let hov = resp.hovered();
    let down = resp.is_pointer_button_down_on();
    let bg = match kind {
        Kind::Primary => {
            if down { c.accent.gamma_multiply(0.8) } else if hov { c.accent.gamma_multiply(0.92) } else { c.accent }
        }
        Kind::Plain => {
            if down { c.control_hi } else if hov { c.hover } else { Color32::TRANSPARENT }
        }
        _ => {
            if down { c.control_hi } else if hov { c.control_hi } else { c.control }
        }
    };
    let painter = ui.painter();
    painter.rect_filled(rect, Rounding::same(7.0), bg);
    let mut x = rect.center().x - (w - pad * 2.0) / 2.0;
    if let Some(g) = ig {
        let sz = g.size();
        painter.galley(pos2(x, rect.center().y - sz.y / 2.0), g, icon_col);
        x += sz.x + gap;
    }
    let sz = tg.size();
    painter.galley(pos2(x, rect.center().y - sz.y / 2.0), tg, fg);
    resp
}

/// Bouton icône seule (barre d'outils).
pub fn icon_button(ui: &mut Ui, icon: &str, active: bool, tooltip: &str) -> Response {
    let c = p();
    let (rect, resp) = ui.allocate_exact_size(vec2(30.0, 28.0), Sense::click());
    let bg = if resp.is_pointer_button_down_on() {
        c.control_hi
    } else if resp.hovered() {
        c.hover
    } else {
        Color32::TRANSPARENT
    };
    ui.painter().rect_filled(rect, Rounding::same(7.0), bg);
    let (fam, col) = if active { (fill_family(), c.accent) } else { (FontFamily::Proportional, c.text2) };
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, icon, FontId::new(16.0, fam), col);
    if tooltip.is_empty() { resp } else { resp.on_hover_text(tooltip) }
}

/// Interrupteur macOS.
pub fn toggle(ui: &mut Ui, on: &mut bool) -> Response {
    let c = p();
    let (rect, mut resp) = ui.allocate_exact_size(vec2(34.0, 20.0), Sense::click());
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    let t = ui.ctx().animate_bool_with_time(resp.id, *on, 0.15);
    let off_bg = if is_dark() { Color32::from_rgb(0x48, 0x48, 0x4A) } else { Color32::from_rgb(0xE3, 0xE3, 0xE8) };
    let bg = lerp_color(off_bg, c.accent, t);
    let painter = ui.painter();
    painter.rect_filled(rect, Rounding::same(10.0), bg);
    let x = egui::lerp(rect.left() + 10.0..=rect.right() - 10.0, t);
    let center = pos2(x, rect.center().y);
    painter.circle_filled(center + vec2(0.0, 0.6), 8.6, Color32::from_black_alpha(45));
    painter.circle_filled(center, 8.2, Color32::WHITE);
    resp
}

pub fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgb(l(a.r(), b.r()), l(a.g(), b.g()), l(a.b(), b.b()))
}

/// Contrôle segmenté. Retourne true si la valeur a changé.
pub fn segmented<T: PartialEq + Copy>(ui: &mut Ui, value: &mut T, options: &[(T, &str)]) -> bool {
    let c = p();
    let font = FontId::proportional(12.5);
    let widths: Vec<f32> =
        options.iter().map(|(_, l)| ui.painter().layout_no_wrap(l.to_string(), font.clone(), c.text).size().x + 24.0).collect();
    let total: f32 = widths.iter().sum::<f32>() + 4.0;
    let (rect, _) = ui.allocate_exact_size(vec2(total, 26.0), Sense::hover());
    ui.painter().rect_filled(rect, Rounding::same(7.0), c.control);
    let mut x = rect.left() + 2.0;
    let mut changed = false;
    for ((v, label), w) in options.iter().zip(widths) {
        let r = Rect::from_min_size(pos2(x, rect.top() + 2.0), vec2(w, 22.0));
        let resp = ui.interact(r, ui.id().with(("seg", label)), Sense::click());
        let selected = *value == *v;
        if selected {
            ui.painter().rect_filled(r.translate(vec2(0.0, 0.5)), Rounding::same(5.5), c.shadow.gamma_multiply(0.5));
            ui.painter().rect_filled(r, Rounding::same(5.5), c.segment_on);
        } else if resp.hovered() {
            ui.painter().rect_filled(r, Rounding::same(5.5), c.hover.gamma_multiply(0.6));
        }
        ui.painter().text(
            r.center(),
            Align2::CENTER_CENTER,
            *label,
            if selected { FontId::new(12.5, bold_family()) } else { font.clone() },
            if selected { c.text } else { c.text2 },
        );
        if resp.clicked() && !selected {
            *value = *v;
            changed = true;
        }
        x += w;
    }
    changed
}

/// Touche de raccourci (keycap).
pub fn keycap(ui: &mut Ui, label: &str, active: bool) -> Response {
    let c = p();
    let g = ui.painter().layout_no_wrap(label.to_string(), FontId::monospace(12.0), if active { c.accent } else { c.text });
    let (rect, resp) = ui.allocate_exact_size(vec2(g.size().x + 18.0, 24.0), Sense::click());
    let bg = if resp.hovered() { c.control_hi } else { c.control };
    ui.painter().rect_filled(rect.translate(vec2(0.0, 1.0)), Rounding::same(6.0), c.shadow.gamma_multiply(0.6));
    ui.painter().rect_filled(rect, Rounding::same(6.0), bg);
    if active {
        ui.painter().rect_stroke(rect, Rounding::same(6.0), Stroke::new(1.5_f32, c.accent));
    }
    let sz = g.size();
    ui.painter().galley(rect.center() - sz / 2.0, g, c.text);
    resp
}

/// Champ de recherche arrondi avec loupe.
pub fn search_field(ui: &mut Ui, value: &mut String, width: f32) -> Response {
    let c = p();
    egui::Frame::none()
        .fill(c.control)
        .rounding(Rounding::same(7.0))
        .inner_margin(Margin::symmetric(8.0, 0.0))
        .show(ui, |ui| {
            ui.set_height(28.0);
            ui.horizontal_centered(|ui| {
                ui.label(RichText::new(ic::MAGNIFYING_GLASS).size(14.0).color(c.text2));
                ui.add(
                    egui::TextEdit::singleline(value)
                        .frame(false)
                        .hint_text(RichText::new("Rechercher").color(c.text3))
                        .desired_width(width - 40.0)
                        .vertical_align(egui::Align::Center),
                )
            })
            .inner
        })
        .inner
}

// ---------------------------------------------------------------- Listes groupées (Réglages)

pub struct Group<'a> {
    pub ui: &'a mut Ui,
    rows: usize,
    width: f32,
}

impl Group<'_> {
    /// Ligne : libellé (+ sous-titre) à gauche, contrôle à droite.
    pub fn row(&mut self, label: &str, sub: Option<&str>, add: impl FnOnce(&mut Ui)) {
        let c = p();
        if self.rows > 0 {
            let y = self.ui.cursor().top();
            let x0 = self.ui.min_rect().left() + 14.0;
            self.ui.painter().hline(x0..=x0 + self.width - 14.0, y, Stroke::new(0.5_f32, c.separator));
        }
        self.rows += 1;
        let h = if sub.is_some() { 52.0 } else { 42.0 };
        let (rect, _) = self.ui.allocate_exact_size(vec2(self.width, h), egui::Sense::hover());
        let painter = self.ui.painter();
        let left = rect.left() + 14.0;
        match sub {
            Some(s) => {
                painter.text(egui::pos2(left, rect.center().y - 1.0), egui::Align2::LEFT_BOTTOM, label, FontId::proportional(13.0), c.text);
                painter.text(egui::pos2(left, rect.center().y + 2.0), egui::Align2::LEFT_TOP, s, FontId::proportional(11.0), c.text2);
            }
            None => {
                painter.text(egui::pos2(left, rect.center().y), egui::Align2::LEFT_CENTER, label, FontId::proportional(13.0), c.text);
            }
        }
        let ctrl = egui::Rect::from_min_max(egui::pos2(rect.center().x - 60.0, rect.top()), egui::pos2(rect.right() - 14.0, rect.bottom()));
        let mut child = self.ui.new_child(egui::UiBuilder::new().max_rect(ctrl).layout(egui::Layout::right_to_left(egui::Align::Center)));
        add(&mut child);
    }

    /// Ligne libre pleine largeur.
    pub fn custom(&mut self, add: impl FnOnce(&mut Ui)) {
        let c = p();
        if self.rows > 0 {
            let y = self.ui.cursor().top();
            let x0 = self.ui.min_rect().left() + 14.0;
            self.ui.painter().hline(x0..=x0 + self.width - 14.0, y, Stroke::new(0.5_f32, c.separator));
        }
        self.rows += 1;
        egui::Frame::none().inner_margin(Margin::symmetric(14.0, 10.0)).show(self.ui, |ui| {
            ui.set_width(self.width - 28.0);
            add(ui);
        });
    }
}

pub fn group(ui: &mut Ui, title: &str, footer: Option<&str>, width: f32, add: impl FnOnce(&mut Group)) {
    let c = p();
    if !title.is_empty() {
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.add_space(4.0);
            ui.label(bold(title, 13.0).color(c.text));
        });
        ui.add_space(2.0);
    }
    egui::Frame::none()
        .fill(c.group)
        .rounding(Rounding::same(10.0))
        .stroke(Stroke::new(0.5_f32, c.separator))
        .show(ui, |ui| {
            ui.set_width(width);
            ui.spacing_mut().item_spacing.y = 0.0;
            let mut g = Group { ui, rows: 0, width };
            add(&mut g);
        });
    if let Some(f) = footer {
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.add_space(4.0);
            ui.add(egui::Label::new(RichText::new(f).size(11.0).color(c.text2)).wrap());
        });
    }
    ui.add_space(18.0);
}

// ---------------------------------------------------------------- Divers

pub fn separator_h(ui: &Ui, y: f32, x: std::ops::RangeInclusive<f32>) {
    ui.painter().hline(x, y, Stroke::new(0.5_f32, p().separator));
}

/// Icône d'app : longue-vue turquoise sur carré bleu nuit.
pub fn app_icon() -> egui::IconData {
    let n = 64;
    egui::IconData { rgba: crate::icon_px::icon_rgba(n), width: n as u32, height: n as u32 }
}


#[cfg(test)]
mod icon_tests {
    /// Aperçu de l'icône en PNG (`LOOKOUT_PNG_DIR`), pour vérifier le dessin.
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
