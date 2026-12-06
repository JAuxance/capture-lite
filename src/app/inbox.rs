//! Coach : vidéos téléchargées à l'avance (review sans le PC du joueur) et
//! boîte de réception de tous les joueurs suivis.
//! (Périmètre de l'agent « Coach hors ligne ».)

use super::*;

#[derive(Default)]
pub(super) struct InboxUi {}

impl App {
    /// Page « Boîte des élèves ».
    pub(super) fn inbox_view(&mut self, ui: &mut Ui) {
        empty_state(ui, ic::TRAY, "Boîte des élèves", "Bientôt");
    }

    /// Icônes en bas à gauche de la miniature (téléchargée…).
    pub(super) fn offline_badges(&self, _v: &VideoRow) -> Vec<&'static str> {
        vec![]
    }

    /// Appelé à chaque image (téléchargements, relève des joueurs suivis).
    pub(super) fn inbox_tick(&mut self) {}
}

/// Réglages coach : téléchargement à l'avance, place maximale.
pub(super) fn settings_group(_ui: &mut Ui, _d: &mut Settings, _width: f32) {}
