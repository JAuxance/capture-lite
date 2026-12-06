//! Côté joueur : notes et thèmes sur une vidéo, revue des morts.
//! (Périmètre de l'agent « Revue joueur ».)

use super::*;

#[derive(Default)]
pub(super) struct NotesUi {}

impl App {
    /// Boutons de la barre d'outils du lecteur (vidéo locale, non recyclée).
    pub(super) fn review_toolbar(&mut self, _ui: &mut Ui, _pl: &mut Player, _v: &VideoRow) {}

    /// Contenu du panneau latéral du lecteur, sous la partie coaching.
    pub(super) fn notes_panel(&mut self, _ui: &mut Ui, _pl: &mut Player, _v: &VideoRow) {}

    /// Les notes d'une vidéo ont changé (coach, autre fenêtre) : à recharger.
    pub(super) fn notes_changed(&mut self, _video: &str) {}

    /// Appelé à chaque image du lecteur (revue des morts : enchaînement).
    pub(super) fn notes_tick(&mut self, _pl: &mut Player, _v: &VideoRow) {}
}
