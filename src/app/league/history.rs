//! Match history page.
//!
//! Stub: implemented in its own change.

use eframe::egui::Ui;

/// UI state of the page.
#[derive(Default)]
pub struct State {}

/// Draws the page.
pub fn ui(ui: &mut Ui, _st: &mut State) {
    super::widgets::header(ui, super::Page::History, |_| {});
    if !super::require_connection(ui) {
        return;
    }
}
