//! Runes & spells tab (per-champion presets).
//!
//! Stub: implemented in its own change.

use crate::lcu::config::Config;
use eframe::egui::Ui;

/// UI state of the tab.
#[derive(Default)]
pub struct State {}

/// Draws the tab; edits `cfg`, which the page saves.
pub fn ui(_ui: &mut Ui, _width: f32, _cfg: &mut Config, _st: &mut State) {}
