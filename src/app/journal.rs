//! Côté joueur : journal de progression (thèmes récurrents, objectif de partie).
//! (Périmètre de l'agent « Revue joueur ».)

use super::*;

#[derive(Default)]
pub(super) struct JournalUi {}

impl App {
    /// Page « Progression ».
    pub(super) fn journal_view(&mut self, ui: &mut Ui) {
        empty_state(ui, ic::CHART_LINE_UP, "Progression", "Bientôt");
    }
}
