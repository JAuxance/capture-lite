//! Coaching : synthèse et devoir à la fin d'une analyse, demandes de review,
//! notes du coach par thème, fiche du joueur.
//! (Périmètre de l'agent « Coaching ».)

use super::*;

#[derive(Default)]
pub(super) struct CoachingUi {}

impl App {
    /// Boutons de la barre d'outils du lecteur liés au coaching (vidéo locale
    /// ou vidéo d'un joueur suivi).
    pub(super) fn coaching_toolbar(&mut self, ui: &mut Ui, _pl: &mut Player, v: &VideoRow) {
        if is_remote(v) {
            // Case cochée par le coach : le joueur voit « Analysée » sur la vidéo.
            if let Some(s) = self.coach.remote.clone() {
                let done = s.reviewed(&v.uuid);
                let (kind, icon) = if done { (Kind::Primary, icf::CHECK_SQUARE) } else { (Kind::Secondary, ic::SQUARE) };
                if theme::button(ui, kind, Some(icon), "Analyse terminée")
                    .on_hover_text("Coche quand tu as fini : le joueur voit « Analysée » sur la vidéo")
                    .clicked()
                {
                    s.set_reviewed(&v.uuid, !done);
                }
            }
        }
    }

    /// Haut du panneau latéral du lecteur (synthèse, devoir, demande).
    pub(super) fn coaching_panel(&mut self, _ui: &mut Ui, _pl: &mut Player, _v: &VideoRow) {}

    /// Icônes en bas à gauche de la miniature (demande de review…).
    pub(super) fn coaching_badges(&self, _v: &VideoRow) -> Vec<&'static str> {
        vec![]
    }
}
