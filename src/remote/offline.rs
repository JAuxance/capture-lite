//! Coach hors ligne : vidéos téléchargées à l'avance, bibliothèque gardée en
//! cache et file des écritures (notes, annotations, analyses) faites sans
//! connexion. (Périmètre de l'agent « Coach hors ligne ».)

use super::Request;

/// Met une écriture en file pour ce joueur ; `false` si elle ne peut pas
/// attendre (elle est alors signalée comme non envoyée).
pub fn queue(_peer: &str, _req: &Request) -> bool {
    false
}
