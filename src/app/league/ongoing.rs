//! Ongoing game page.
//!
//! Stub: implemented in its own change.

use eframe::egui::Ui;

/// UI state of the page.
#[derive(Default)]
pub struct State {}

/// Draws the page.
pub fn ui(ui: &mut Ui, _st: &mut State) {
    super::widgets::header(ui, super::Page::Ongoing, |_| {});
    if !super::require_connection(ui) {
        return;
    }
}

/// Ongoing-game section of the "League client" settings tab.
pub fn settings(_ui: &mut Ui, _width: f32, _cfg: &mut crate::lcu::config::Config) {}
