//! Notes horodatées sur une vidéo : notes du joueur (morts, repères), notes et
//! points clés du coach, questions d'une demande de review.
//!
//! Une note est rattachée à un instant de la vidéo et peut porter un thème
//! (`tag`) : c'est ce qui alimente le journal de progression du joueur et la
//! fiche par thème du coach.

use serde::{Deserialize, Serialize};

/// Thèmes proposés (le joueur et le coach peuvent aussi en saisir d'autres).
pub const TAGS: [&str; 8] = ["Vision", "Placement", "Vague", "Tempo", "Combat", "Objectifs", "Mécanique", "Mental"];
/// Longueur maximale du texte d'une note (caractères).
pub const MAX_NOTE: usize = 500;
/// Longueur maximale d'un thème.
pub const MAX_TAG: usize = 24;
/// Longueur maximale d'une question de demande de review ou d'un devoir.
pub const MAX_QUESTION: usize = 300;

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[serde(rename_all = "lowercase")]
pub enum NoteKind {
    /// Note libre.
    Note,
    /// Point clé d'une analyse terminée (coach).
    Key,
    /// Question du joueur dans une demande de review.
    Ask,
    /// Mort passée en revue par le joueur (thème = cause).
    Death,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Note {
    pub id: String,
    /// uuid de la vidéo.
    pub video: String,
    /// Instant, en secondes depuis le début de la vidéo.
    pub t: f64,
    pub author: String,
    /// Identité du coach ; vide = le propriétaire de la vidéo (le joueur).
    pub author_id: String,
    pub kind: NoteKind,
    /// Thème, vide si aucun.
    #[serde(default)]
    pub tag: String,
    #[serde(default)]
    pub text: String,
    pub created_ms: f64,
}

/// Demande de review d'une vidéo par le joueur (les questions horodatées sont
/// des notes `Ask`).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct ReviewRequest {
    pub video: String,
    pub question: String,
    pub created_ms: f64,
    /// Coachs à qui la demande est adressée (identités) ; vide = tous. Jamais
    /// envoyé aux coachs : chacun ne voit que les demandes qui le visent.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub to: Vec<String>,
}

/// Retire les caractères de contrôle et d'inversion du sens d'écriture, et
/// limite la longueur.
pub fn clean(s: &str, max: usize) -> String {
    let bidi = |c: &char| matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{200e}' | '\u{200f}');
    s.chars().filter(|c| (!c.is_control() || *c == '\n') && !bidi(c)).take(max).collect::<String>().trim().to_string()
}

pub fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// Vérifie une note reçue d'un autre PC.
pub fn validate(n: &Note) -> Result<(), &'static str> {
    if n.id.is_empty() || n.id.len() > 64 || !n.id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        return Err("Identifiant de note invalide");
    }
    if !n.t.is_finite() || n.t < 0.0 {
        return Err("Instant invalide");
    }
    if n.tag != clean(&n.tag, MAX_TAG) || n.text != clean(&n.text, MAX_NOTE) {
        return Err("Texte invalide");
    }
    if n.text.is_empty() && n.tag.is_empty() {
        return Err("Note vide");
    }
    Ok(())
}

/// Identifiant de vidéo acceptable (uuid) : sert aussi de nom de fichier en cache.
pub fn valid_uuid(s: &str) -> bool {
    !s.is_empty() && s.len() <= 64 && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') && !windows_device(s)
}

/// Nom de périphérique Windows (CON, NUL, COM1…), même suivi d'une extension :
/// jamais un nom de fichier utilisable.
fn windows_device(s: &str) -> bool {
    let stem = s.split('.').next().unwrap_or(s).to_ascii_uppercase();
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ((stem.starts_with("COM") || stem.starts_with("LPT")) && stem.len() == 4 && stem.as_bytes()[3].is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note() -> Note {
        Note {
            id: new_id(),
            video: "v".into(),
            t: 12.0,
            author: "a".into(),
            author_id: String::new(),
            kind: NoteKind::Death,
            tag: "Vision".into(),
            text: "pas de ward".into(),
            created_ms: 0.0,
        }
    }

    #[test]
    fn validates_notes() {
        assert!(validate(&note()).is_ok());
        assert!(validate(&Note { t: f64::NAN, ..note() }).is_err());
        assert!(validate(&Note { id: "../x".into(), ..note() }).is_err());
        assert!(validate(&Note { text: "a\u{202e}b".into(), ..note() }).is_err());
        assert!(validate(&Note { text: "x".repeat(MAX_NOTE + 1), ..note() }).is_err());
        assert!(validate(&Note { text: String::new(), tag: String::new(), ..note() }).is_err());
    }

    #[test]
    fn uuids() {
        assert!(valid_uuid("3f2a-9b"));
        assert!(!valid_uuid("..\\..\\x"));
        assert!(!valid_uuid("C:/x"));
        assert!(!valid_uuid(""));
        for d in ["CON", "con", "Prn", "aux", "NUL", "com1", "COM9", "lpt1", "LPT9"] {
            assert!(!valid_uuid(d), "{d}");
            assert!(windows_device(&format!("{d}.jpg")), "{d}.jpg");
        }
        assert!(!valid_uuid("COM0") && valid_uuid("console") && valid_uuid("com10") && valid_uuid("nul-1"));
    }

    #[test]
    fn kind_serializes_lowercase() {
        assert_eq!(serde_json::to_string(&NoteKind::Death).unwrap(), "\"death\"");
    }
}
