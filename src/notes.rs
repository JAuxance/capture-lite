//! Timestamped notes on a video: the player's notes (deaths, markers), the
//! coach's notes and key points, questions of a review request.
//!
//! A note is attached to a moment of the video and can carry a theme
//! (`tag`): this is what feeds the player's progress journal and the coach's
//! per-theme sheet.
//!
//! These types are stored in the database and exchanged with coaches over
//! the network, so their serde names are a wire format.

use serde::{Deserialize, Serialize};

/// Suggested themes (the player and the coach can also type their own).
/// These are UI suggestions, but the chosen text is stored on the note:
/// notes saved by earlier versions keep the theme name they were given.
pub const TAGS: [&str; 8] = ["Vision", "Positioning", "Wave", "Tempo", "Fighting", "Objectives", "Mechanics", "Mental"];
/// Maximum length of a note's text (characters).
pub const MAX_NOTE: usize = 500;
/// Maximum length of a theme.
pub const MAX_TAG: usize = 24;
/// Maximum length of a review-request question or of a homework item.
pub const MAX_QUESTION: usize = 300;

/// What a note is for. Serialized in lower case ("note", "key", "ask",
/// "death"): these values are data.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[serde(rename_all = "lowercase")]
pub enum NoteKind {
    /// Free-form note.
    Note,
    /// Key point of a finished review (coach).
    Key,
    /// Question from the player in a review request.
    Ask,
    /// Death reviewed by the player (theme = cause).
    Death,
}

/// One timestamped note on a video.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Note {
    /// Unique identifier (uuid).
    pub id: String,
    /// uuid of the video.
    pub video: String,
    /// Moment, in seconds from the start of the video.
    pub t: f64,
    /// Display name of the author.
    pub author: String,
    /// Identity of the coach; empty = the owner of the video (the player).
    pub author_id: String,
    /// What the note is for.
    pub kind: NoteKind,
    /// Theme, empty if none.
    #[serde(default)]
    pub tag: String,
    /// Text of the note; may be empty when a theme alone says enough.
    #[serde(default)]
    pub text: String,
    /// Creation time, Unix milliseconds.
    pub created_ms: f64,
}

/// Review request for a video, made by the player (the timestamped questions
/// are `Ask` notes).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct ReviewRequest {
    /// uuid of the video to review.
    pub video: String,
    /// Overall question for the coach.
    pub question: String,
    /// Creation time, Unix milliseconds.
    pub created_ms: f64,
    /// Coaches the request is addressed to (identities); empty = all. Never
    /// sent to coaches: each one only sees the requests aimed at them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub to: Vec<String>,
}

/// Removes control characters and writing-direction overrides, and limits
/// the length. Line breaks are kept: notes can span several lines.
pub fn clean(s: &str, max: usize) -> String {
    let bidi = |c: &char| matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{200e}' | '\u{200f}');
    s.chars().filter(|c| (!c.is_control() || *c == '\n') && !bidi(c)).take(max).collect::<String>().trim().to_string()
}

/// New random identifier for a note.
pub fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// Checks a note received from another PC. Everything coming from the
/// network is untrusted; the error is a short message for the user or the log.
pub fn validate(n: &Note) -> Result<(), &'static str> {
    if n.id.is_empty() || n.id.len() > 64 || !n.id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        return Err("Invalid note identifier");
    }
    if !n.t.is_finite() || n.t < 0.0 {
        return Err("Invalid timestamp");
    }
    // The text must already be clean: the sender is not allowed to rely on
    // the receiver to strip or shorten it.
    if n.tag != clean(&n.tag, MAX_TAG) || n.text != clean(&n.text, MAX_NOTE) {
        return Err("Invalid text");
    }
    if n.text.is_empty() && n.tag.is_empty() {
        return Err("Empty note");
    }
    Ok(())
}

/// Acceptable video identifier (uuid): it is also used as a cache file name.
pub fn valid_uuid(s: &str) -> bool {
    // Letters, digits and dashes only: no path separator, dot or drive colon
    // can sneak into a file path built from it.
    !s.is_empty() && s.len() <= 64 && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') && !windows_device(s)
}

/// Windows device name (CON, NUL, COM1…), even followed by an extension:
/// never a usable file name.
fn windows_device(s: &str) -> bool {
    let stem = s.split('.').next().unwrap_or(s).to_ascii_uppercase();
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ((stem.starts_with("COM") || stem.starts_with("LPT")) && stem.len() == 4 && stem.as_bytes()[3].is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A valid note, used as the base for the cases below.
    fn note() -> Note {
        Note {
            id: new_id(),
            video: "v".into(),
            t: 12.0,
            author: "a".into(),
            author_id: String::new(),
            kind: NoteKind::Death,
            tag: "Vision".into(),
            text: "no ward".into(),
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
