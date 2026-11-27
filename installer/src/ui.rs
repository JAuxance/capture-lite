//! Interface de l'installeur : fond aurore flouté et panneaux en verre dépoli.
//! Le verre est dessiné par l'app, il rend donc pareil sur toutes les cartes
//! graphiques et sur Windows 10 comme 11.

use crate::{icon_px, install, install_dir, set, uninstall, Phase, Shared, VERSION};
use eframe::egui::{self, epaint::Shadow, pos2, vec2, Align2, Color32, FontId, Rect, Rounding, Sense, Stroke, Vec2};
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const WINDOW: [f32; 2] = [520.0, 470.0];

const TEXT: Color32 = Color32::from_rgb(0xFB, 0xFB, 0xFF);
const TEXT2: Color32 = Color32::from_rgb(0xC6, 0xCA, 0xE2);
const BLUE: Color32 = Color32::from_rgb(0x2B, 0x86, 0xFF);
const GREEN: Color32 = Color32::from_rgb(0x34, 0xC7, 0x59);
const RED: Color32 = Color32::from_rgb(0xFF, 0x6B, 0x63);
const FULL_UV: Rect = Rect { min: pos2(0.0, 0.0), max: pos2(1.0, 1.0) };

/// Blanc translucide, en alpha direct (`from_white_alpha` le rend bien plus opaque).
fn white(alpha: u8) -> Color32 {
    Color32::from_rgba_premultiplied(alpha, alpha, alpha, alpha)
}

fn bold(size: f32) -> FontId {
    FontId::new(size, egui::FontFamily::Name("bold".into()))
}

fn regular(size: f32) -> FontId {
    FontId::proportional(size)
}

fn setup_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    for (name, file, fam) in [("segoe", "segoeui.ttf", egui::FontFamily::Proportional), ("semibold", "seguisb.ttf", egui::FontFamily::Name("bold".into()))] {
        if let Ok(data) = std::fs::read(Path::new(r"C:\Windows\Fonts").join(file)) {
            fonts.font_data.insert(name.into(), egui::FontData::from_owned(data));
            fonts.families.entry(fam).or_default().insert(0, name.into());
        }
    }
    // la famille « bold » retombe sur la police normale si seguisb manque
    let fallback = fonts.families.get(&egui::FontFamily::Proportional).cloned().unwrap_or_default();
    fonts.families.entry(egui::FontFamily::Name("bold".into())).or_default().extend(fallback);
    ctx.set_fonts(fonts);
}

/// Coins arrondis natifs de Windows 11 (sans effet sur Windows 10).
fn round_window_corners(cc: &eframe::CreationContext) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND};
    let Ok(handle) = cc.window_handle() else { return };
    if let RawWindowHandle::Win32(w) = handle.as_raw() {
        let pref = DWMWCP_ROUND;
        unsafe {
            DwmSetWindowAttribute(w.hwnd.get() as _, DWMWA_WINDOW_CORNER_PREFERENCE as _, &pref as *const _ as *const _, 4);
        }
    }
}

/// Fond : taches de couleur très floues, avec un léger grain contre les bandes.
fn aurora(w: usize, h: usize) -> egui::ColorImage {
    let blobs: [(f32, f32, f32, [f32; 3]); 5] = [
        (0.12, 0.10, 0.55, [40.0, 105.0, 255.0]),
        (0.92, 0.16, 0.50, [176.0, 62.0, 245.0]),
        (0.50, 0.58, 0.42, [38.0, 62.0, 190.0]),
        (0.05, 0.98, 0.52, [0.0, 190.0, 200.0]),
        (0.98, 0.95, 0.55, [245.0, 55.0, 140.0]),
    ];
    let mut seed: u32 = 0x2F6E_2B1D;
    let mut pixels = Vec::with_capacity(w * h);
    for y in 0..h {
        for x in 0..w {
            let (u, v) = (x as f32 / w as f32, y as f32 / h as f32);
            let mut c = [13.0_f32, 15.0, 38.0];
            for (bx, by, r, col) in blobs {
                let d2 = (u - bx).powi(2) + (v - by).powi(2);
                let k = (-d2 / (r * r) * 2.4).exp() * 0.82;
                for i in 0..3 {
                    c[i] += (col[i] - c[i]) * k;
                }
            }
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let grain = ((seed >> 24) as f32 / 255.0 - 0.5) * 2.2;
            let px = |i: usize| (c[i] * 0.86 + grain).clamp(0.0, 255.0) as u8;
            pixels.push(Color32::from_rgb(px(0), px(1), px(2)));
        }
    }
    egui::ColorImage { size: [w, h], pixels }
}

/// Panneau de verre : voile clair, reflet vers le haut, liseré lumineux, ombre.
fn glass(ui: &egui::Ui, rect: Rect, radius: f32, fill: u8) {
    let painter = ui.painter();
    let rounding = Rounding::same(radius);
    painter.add(Shadow { offset: vec2(0.0, 10.0), blur: 28.0, spread: 0.0, color: Color32::from_black_alpha(42) }.as_shape(rect, rounding));
    painter.rect_filled(rect, rounding, white(fill));
    const STEPS: usize = 12;
    for i in 0..STEPS {
        let t = i as f32 / STEPS as f32;
        let height = (rect.height() * 0.62 * (1.0 - t)).max(radius * 2.0);
        let top = Rect::from_min_size(rect.min, vec2(rect.width(), height));
        painter.rect_filled(top, rounding, white(2));
    }
    painter.rect_stroke(rect, rounding, Stroke::new(1.0_f32, white(52)));
    painter.hline(rect.left() + radius..=rect.right() - radius, rect.top() + 0.5, Stroke::new(1.0_f32, white(120)));
}

fn pill(ui: &egui::Ui, rect: Rect, id: &str, label: &str, primary: bool) -> egui::Response {
    let resp = ui.interact(rect, ui.id().with(id), Sense::click());
    let hover = ui.ctx().animate_bool(resp.id, resp.hovered());
    let radius = rect.height() / 2.0;
    if primary {
        let painter = ui.painter();
        painter.add(Shadow { offset: vec2(0.0, 7.0), blur: 22.0, spread: 0.0, color: Color32::from_rgba_unmultiplied(30, 110, 255, 120) }.as_shape(rect, Rounding::same(radius)));
        painter.rect_filled(rect, Rounding::same(radius), BLUE);
        let gloss = Rect::from_min_size(rect.min, vec2(rect.width(), rect.height() * 0.54));
        painter.rect_filled(gloss, Rounding { nw: radius, ne: radius, sw: 6.0, se: 6.0 }, white(16));
        painter.rect_filled(rect, Rounding::same(radius), white((hover * 26.0) as u8));
        painter.rect_stroke(rect, Rounding::same(radius), Stroke::new(1.0_f32, white(90)));
    } else {
        glass(ui, rect, radius, 22 + (hover * 18.0) as u8);
    }
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, label, bold(14.5), Color32::WHITE);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn toggle_row(ui: &egui::Ui, rect: Rect, id: &str, label: &str, on: &mut bool) {
    let resp = ui.interact(rect, ui.id().with(id), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
    if resp.clicked() {
        *on = !*on;
    }
    let painter = ui.painter();
    if resp.hovered() {
        painter.rect_filled(rect.shrink(4.0), Rounding::same(10.0), white(10));
    }
    painter.text(rect.left_center() + vec2(18.0, 0.0), Align2::LEFT_CENTER, label, regular(14.5), TEXT);
    let track = Rect::from_center_size(pos2(rect.right() - 40.0, rect.center().y), vec2(44.0, 26.0));
    let t = ui.ctx().animate_bool(resp.id, *on);
    painter.rect_filled(track, Rounding::same(13.0), white(46));
    painter.rect_filled(track, Rounding::same(13.0), GREEN.gamma_multiply(t));
    let x = egui::lerp(track.left() + 13.0..=track.right() - 13.0, t);
    painter.circle_filled(pos2(x, track.center().y + 1.0), 11.0, Color32::from_black_alpha(50));
    painter.circle_filled(pos2(x, track.center().y), 11.0, Color32::WHITE);
}

pub struct Setup {
    uninstall_mode: bool,
    phase: Shared,
    desktop: bool,
    launch: bool,
    opened: bool,
    wipe: bool,
    icon: egui::TextureHandle,
    backdrop: egui::TextureHandle,
    preview: bool,
}

impl Setup {
    pub fn new(cc: &eframe::CreationContext, uninstall_mode: bool) -> Self {
        setup_fonts(&cc.egui_ctx);
        cc.egui_ctx.set_visuals(egui::Visuals::dark());
        round_window_corners(cc);
        let n = 192;
        let img = egui::ColorImage::from_rgba_unmultiplied([n, n], &icon_px::icon_rgba(n));
        let icon = cc.egui_ctx.load_texture("icon", img, egui::TextureOptions::LINEAR);
        let backdrop = cc.egui_ctx.load_texture("backdrop", aurora(WINDOW[0] as usize, WINDOW[1] as usize), egui::TextureOptions::LINEAR);
        // Build d'aperçu uniquement : affiche un écran sans rien installer.
        let (mut phase, mut preview) = (Phase::Welcome, false);
        if cfg!(feature = "preview") {
            preview = true;
            match std::env::var("CL_PREVIEW").as_deref() {
                Ok("working") => phase = Phase::Working(0.62, "Copie de ffmpeg.exe…".into()),
                Ok("done") => phase = Phase::Done,
                Ok("failed") => phase = Phase::Failed("Impossible d'écrire dans le dossier d'installation.".into()),
                _ => {}
            }
        }
        Self { uninstall_mode, phase: Arc::new(Mutex::new(phase)), desktop: true, launch: true, opened: false, wipe: false, icon, backdrop, preview }
    }

    fn start(&self, ctx: &egui::Context) {
        if self.preview {
            return;
        }
        let (st, ctx, desktop, wipe, un) = (self.phase.clone(), Some(ctx.clone()), self.desktop, self.wipe, self.uninstall_mode);
        set(&st, Phase::Working(0.0, "Préparation…".into()), &ctx);
        std::thread::spawn(move || {
            let r = if un { uninstall(&st, &ctx, wipe) } else { install(&st, &ctx, desktop) };
            if let Err(e) = r {
                set(&st, Phase::Failed(e), &ctx);
            }
        });
    }

    fn open_app(&self) {
        if !self.preview {
            let _ = Command::new(install_dir().join("CaptureLite.exe")).spawn();
        }
    }

    /// Boutons de fenêtre. La fermeture est bloquée pendant la copie des fichiers.
    fn window_buttons(&self, ui: &egui::Ui, ctx: &egui::Context, full: Rect, busy: bool) {
        let y = full.top() + 20.0;
        let group = Rect::from_min_size(pos2(full.left() + 12.0, y - 10.0), vec2(48.0, 20.0));
        let group_hover = ui.rect_contains_pointer(group);
        let dot = |x: f32, id: &str, color: Color32, glyph: &str, enabled: bool| {
            let c = pos2(full.left() + x, y);
            let resp = ui.interact(Rect::from_center_size(c, Vec2::splat(18.0)), ui.id().with(id), Sense::click());
            ui.painter().circle_filled(c, 6.5, if enabled { color } else { white(46) });
            if group_hover && enabled {
                ui.painter().text(c, Align2::CENTER_CENTER, glyph, bold(11.0), Color32::from_black_alpha(165));
            }
            enabled && resp.clicked()
        };
        if dot(22.0, "close", Color32::from_rgb(0xFF, 0x5F, 0x57), "×", !busy) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        if dot(44.0, "minimize", Color32::from_rgb(0xFE, 0xBC, 0x2E), "−", true) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
        }
    }
}

impl eframe::App for Setup {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        let phase = self.phase.lock().unwrap().clone();
        egui::CentralPanel::default().frame(egui::Frame::none()).show(ctx, |ui| {
            let full = ui.max_rect();
            ui.painter().image(self.backdrop.id(), full, FULL_UV, Color32::WHITE);
            let drag = ui.interact(Rect::from_min_size(full.min, vec2(full.width(), 44.0)), ui.id().with("drag"), Sense::drag());
            if drag.drag_started() {
                ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
            }
            self.window_buttons(ui, ctx, full, matches!(phase, Phase::Working(..)));

            // ---- En-tête
            let cx = full.center().x;
            let tile = Rect::from_center_size(pos2(cx, full.top() + 92.0), Vec2::splat(96.0));
            ui.painter().add(Shadow { offset: vec2(0.0, 8.0), blur: 46.0, spread: 4.0, color: Color32::from_rgba_unmultiplied(90, 140, 255, 95) }.as_shape(tile, Rounding::same(25.0)));
            glass(ui, tile, 25.0, 30);
            ui.painter().image(self.icon.id(), tile.shrink(13.0), FULL_UV, Color32::WHITE);

            let title = match (&phase, self.uninstall_mode) {
                (Phase::Done, false) => "Capture Lite est installé",
                (Phase::Done, true) => "Capture Lite a été désinstallé",
                (_, true) => "Désinstaller Capture Lite",
                _ => "Capture Lite",
            };
            let sub = match (&phase, self.uninstall_mode) {
                (Phase::Done, false) => "Il se lance avec Windows et enregistre tes parties tout seul.",
                (Phase::Done, true) => "Tes vidéos sont conservées dans le dossier Vidéos.",
                (_, true) => "Tes vidéos ne seront pas supprimées.",
                _ => "Enregistre tes parties, garde tes meilleurs moments.",
            };
            ui.painter().text(pos2(cx, full.top() + 166.0), Align2::CENTER_CENTER, title, bold(27.0), TEXT);
            ui.painter().text(pos2(cx, full.top() + 200.0), Align2::CENTER_CENTER, sub, regular(14.0), TEXT2);

            // ---- Contenu
            let left = full.left() + 40.0;
            let width = full.width() - 80.0;
            let card_top = full.top() + 232.0;
            let main_btn = Rect::from_min_size(pos2(left, full.bottom() - 96.0), vec2(width, 46.0));
            let note_y = full.bottom() - 28.0;

            match &phase {
                Phase::Welcome => {
                    let rows = if self.uninstall_mode { 1.0 } else { 2.0 };
                    let card = Rect::from_min_size(pos2(left, card_top), vec2(width, 52.0 * rows));
                    glass(ui, card, 16.0, 24);
                    let row = |i: f32| Rect::from_min_size(pos2(left, card_top + 52.0 * i), vec2(width, 52.0));
                    if self.uninstall_mode {
                        toggle_row(ui, row(0.0), "wipe", "Supprimer aussi mes réglages", &mut self.wipe);
                    } else {
                        toggle_row(ui, row(0.0), "desktop", "Raccourci sur le Bureau", &mut self.desktop);
                        ui.painter().hline(left + 18.0..=left + width, card_top + 52.0, Stroke::new(0.7_f32, white(34)));
                        toggle_row(ui, row(1.0), "launch", "Ouvrir après l'installation", &mut self.launch);
                    }
                    let label = if self.uninstall_mode { "Désinstaller" } else { "Installer" };
                    if pill(ui, main_btn, "main", label, true).clicked() {
                        self.start(ctx);
                    }
                    let note = if self.uninstall_mode { format!("Version {VERSION}") } else { format!("Version {VERSION}  ·  Sans droits administrateur") };
                    ui.painter().text(pos2(cx, note_y), Align2::CENTER_CENTER, note, regular(12.0), TEXT2);
                }
                Phase::Working(f, step) => {
                    let card = Rect::from_min_size(pos2(left, card_top), vec2(width, 118.0));
                    glass(ui, card, 16.0, 24);
                    let shown = ctx.animate_value_with_time(egui::Id::new("progress"), *f, 0.25).clamp(0.0, 1.0);
                    let painter = ui.painter();
                    painter.text(card.left_top() + vec2(20.0, 31.0), Align2::LEFT_CENTER, "Installation", bold(15.0), TEXT);
                    painter.text(card.right_top() + vec2(-20.0, 31.0), Align2::RIGHT_CENTER, format!("{:.0} %", shown * 100.0), bold(15.0), TEXT);
                    let bar = Rect::from_min_size(card.left_top() + vec2(20.0, 56.0), vec2(width - 40.0, 8.0));
                    painter.rect_filled(bar, Rounding::same(4.0), white(36));
                    let fill = Rect::from_min_size(bar.min, vec2((bar.width() * shown).max(8.0), bar.height()));
                    painter.rect_filled(fill, Rounding::same(4.0), BLUE);
                    painter.rect_filled(Rect::from_min_size(fill.min, vec2(fill.width(), 3.0)), Rounding::same(2.0), white(70));
                    painter.text(card.left_top() + vec2(20.0, 90.0), Align2::LEFT_CENTER, step, regular(13.0), TEXT2);
                    ctx.request_repaint_after(Duration::from_millis(33));
                }
                Phase::Done => {
                    let card = Rect::from_min_size(pos2(left, card_top), vec2(width, 72.0));
                    glass(ui, card, 16.0, 24);
                    let c = card.left_center() + vec2(38.0, 0.0);
                    let painter = ui.painter();
                    painter.circle_filled(c, 17.0, GREEN);
                    let check = Stroke::new(3.0_f32, Color32::WHITE);
                    painter.line_segment([c + vec2(-7.5, 0.5), c + vec2(-2.0, 6.0)], check);
                    painter.line_segment([c + vec2(-2.0, 6.0), c + vec2(8.0, -6.0)], check);
                    let message = if self.uninstall_mode { "Désinstallation terminée" } else { "Tout est prêt" };
                    painter.text(card.left_center() + vec2(70.0, 0.0), Align2::LEFT_CENTER, message, bold(15.5), TEXT);
                    if !self.uninstall_mode && self.launch && !self.opened {
                        self.opened = true;
                        self.open_app();
                    }
                    if self.uninstall_mode || self.opened {
                        if pill(ui, main_btn, "finish", "Terminer", true).clicked() {
                            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                        }
                    } else {
                        let w = (width - 12.0) / 2.0;
                        let close = Rect::from_min_size(main_btn.min, vec2(w, main_btn.height()));
                        let open = Rect::from_min_size(main_btn.min + vec2(w + 12.0, 0.0), vec2(w, main_btn.height()));
                        if pill(ui, close, "close-done", "Fermer", false).clicked() {
                            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                        }
                        if pill(ui, open, "open", "Ouvrir", true).clicked() {
                            self.open_app();
                            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                        }
                    }
                }
                Phase::Failed(e) => {
                    let card = Rect::from_min_size(pos2(left, card_top), vec2(width, 112.0));
                    glass(ui, card, 16.0, 24);
                    let painter = ui.painter();
                    painter.text(card.left_top() + vec2(20.0, 26.0), Align2::LEFT_CENTER, "L'opération a échoué", bold(15.0), RED);
                    let galley = painter.layout(e.clone(), regular(12.5), TEXT2, width - 40.0);
                    painter.galley(card.left_top() + vec2(20.0, 46.0), galley, TEXT2);
                    if pill(ui, main_btn, "retry", "Réessayer", true).clicked() {
                        self.start(ctx);
                    }
                }
            }
        });
    }
}
