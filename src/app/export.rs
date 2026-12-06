//! Lecteur et capture côté joueur : export pour Discord, clip instantané,
//! codec d'enregistrement et allègement des vieilles parties.
//! (Périmètre de l'agent « Capture & export ».)

use super::*;

#[derive(Default)]
pub(super) struct ExportUi {}

impl App {
    /// Boutons de la barre d'outils du lecteur (vidéo locale, non recyclée).
    pub(super) fn export_toolbar(&mut self, _ui: &mut Ui, _pl: &mut Player, _v: &VideoRow) {}

    /// Appelé à chaque image (suivi des exports en cours).
    pub(super) fn export_tick(&mut self) {}
}

/// Réglages : codec, clip instantané, allègement (groupe ajouté sous « Vidéo »).
pub(super) fn settings_group(_ui: &mut Ui, _d: &mut Settings, _width: f32) {}
