//! Côté joueur : journal de progression (thèmes récurrents, objectif de partie).
//! (Périmètre de l'agent « Revue joueur ».)

use super::*;

#[derive(Default)]
pub(super) struct JournalUi {}

impl App {
    /// Une vidéo vient d'être enregistrée (objectif de partie à rattacher).
    pub(super) fn on_video_saved(&mut self, _uuid: &str, _kind: &str) {}

    /// Page « Progression ».
    pub(super) fn journal_view(&mut self, ui: &mut Ui) {
        empty_state(ui, ic::CHART_LINE_UP, "Progression", "Bientôt");
    }
}
