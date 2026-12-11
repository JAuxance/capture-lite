//! Widgets shared by the client pages.

use super::Page;
use eframe::egui::Ui;

/// Page header (icon, flying title, then `add` for the toolbar) with the
/// separator line, like every other page of the app.
pub fn header(ui: &mut Ui, page: Page, add: impl FnOnce(&mut Ui)) {
    crate::app::page_header(ui, page.icon(), crate::i18n::tr(page.label()), add);
}

/// Square image of a client asset (champion, spell, rune...), with a dim
/// placeholder while it loads.
pub fn asset_image(ui: &mut Ui, path: &str, size: f32, rounding: f32) -> eframe::egui::Response {
    let (rect, resp) = ui.allocate_exact_size(eframe::egui::vec2(size, size), eframe::egui::Sense::click());
    match crate::lcu::assets::texture(ui.ctx(), path) {
        Some(t) => {
            eframe::egui::Image::new(&t).rounding(rounding).paint_at(ui, rect);
        }
        None => {
            // A faint tint of the text colour: visible on any surface (page,
            // card, popup), unlike a fixed fill that can match the background.
            ui.painter().rect_filled(rect, rounding, crate::theme::p().text.gamma_multiply(0.07));
        }
    }
    resp
}
