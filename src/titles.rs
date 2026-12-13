//! Automatic video titles, computed at display time from the game data.
//! They change neither the database nor the file: a name chosen by hand
//! keeps priority, and clearing it brings the automatic title back.
//!
//! The library and the player call [`auto_title`] with the events recorded
//! for the video (kills, deaths, multikills, plus the hidden "meta" events
//! declared here).

use crate::db::GameEvent;
use crate::i18n::{tr, trk};

/// Champion played, recorded once per game (never shown on the timeline).
/// The value is an event kind stored in the database: do not change it.
pub const KIND_CHAMPION: &str = "meta_champion";
/// Result of the game (the win/loss label written by the LoL module).
/// The value is an event kind stored in the database: do not change it.
pub const KIND_RESULT: &str = "meta_result";
/// Skin of the champion played (its number, "0" being the base skin),
/// recorded with the champion; used for the splash art of the thumbnail.
/// The value is an event kind stored in the database: do not change it.
pub const KIND_SKIN: &str = "meta_skin";

/// True for the hidden metadata events (champion, result), which carry
/// information about the whole game rather than a moment on the timeline.
pub fn is_meta(kind: &str) -> bool {
    kind.starts_with("meta_")
}

/// Outcome of a League game, displayed as a pill on the video thumbnail.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum GameResult {
    Victory,
    Defeat,
    Remake,
    Afk,
    Ban,
}

/// Outcome of a game from its stored result label.
/// The label may be in whichever language was active when the game ended, so
/// both English and French spellings are recognised.
pub fn parse_result(label: &str) -> Option<GameResult> {
    match label {
        "Victory" | "Victoire" => Some(GameResult::Victory),
        "Defeat" | "Défaite" => Some(GameResult::Defeat),
        "Remake" => Some(GameResult::Remake),
        "AFK" | "Afk" => Some(GameResult::Afk),
        "Ban" | "Vanguard" => Some(GameResult::Ban),
        _ => None,
    }
}

/// Strength of a "multikill" event, from 1 (first blood, ace) to 5 (penta);
/// the label is matched in English and in the language of the moment.
pub fn multikill_rank(label: &str) -> u8 {
    let ladder = [trk("Double kill"), trk("Triple kill"), trk("Quadra kill"), trk("Penta kill")];
    ladder.iter().position(|name| label == *name || label == tr(name)).map_or(1, |i| i as u8 + 2)
}

/// Best kill streak of the video, as its English label (translate it for display).
pub fn best_multikill(events: &[GameEvent]) -> Option<&'static str> {
    // Ordered from best to worst so `find` returns the most impressive one.
    // These labels are the ones stored with "multikill" events (data): in
    // English for older videos, in the interface language of the moment
    // since translation, so both spellings are recognised.
    [trk("Penta kill"), trk("Quadra kill"), trk("Triple kill"), trk("Double kill")]
        .into_iter()
        .find(|name| events.iter().any(|e| e.kind == "multikill" && (e.label == *name || e.label == tr(name))))
}

/// Builds the automatic title of a video.
///
/// Example: "Clip · Ahri · 12/3/5 · Penta kill · Victory".
/// Without statistics, the title ends with the date so it stays distinctive
/// ("Clip · Ezreal · December 8, 2026 at 18:17").
///
/// * `kind_label` – display name of the video kind ("Clip", "Replay"…).
/// * `is_recording` – full recordings omit the kind: it is the default case.
/// * `game` / `champion` – the champion wins over the game name when known.
/// * `result` – win/loss label, if the game ended while recording.
/// * `events` – game events of the video, used for the K/D/A and multikills.
/// * `date` – already formatted date, used as the fallback distinguishing part.
pub fn auto_title(
    kind_label: &str,
    is_recording: bool,
    game: Option<&str>,
    champion: Option<&str>,
    result: Option<&str>,
    events: &[GameEvent],
    date: &str,
) -> String {
    // No game detected at all: only the kind and the date are known.
    let Some(head) = champion.or(game) else {
        return format!("{kind_label} · {date}");
    };
    let mut parts: Vec<String> = Vec::new();
    if !is_recording {
        parts.push(kind_label.to_string());
    }
    parts.push(head.to_string());
    let count = |k: &str| events.iter().filter(|e| e.kind == k).count();
    let (k, d, a) = (count("kill"), count("death"), count("assist"));
    let has_stats = k + d + a > 0;
    if has_stats {
        parts.push(format!("{k}/{d}/{a}"));
    }
    if let Some(best) = best_multikill(events) {
        parts.push(tr(best).to_string());
    }
    if let Some(r) = result {
        // Stored label: "Victory"/"Defeat" in older videos (translated here),
        // already in the interface language in newer ones (kept as is).
        parts.push(match r {
            "Victory" => tr("Victory"),
            "Defeat" => tr("Defeat"),
            other => other,
        }
        .to_string());
    }
    // Two videos of the same game with no stats would otherwise share a title.
    if !has_stats && result.is_none() {
        parts.push(date.to_string());
    }
    parts.join(" · ")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds a test event; only `kind` and `label` matter for titles.
    fn ev(kind: &str, label: &str) -> GameEvent {
        GameEvent { ts: 0.0, kind: kind.into(), label: label.into() }
    }

    #[test]
    fn full_game() {
        let e = [ev("kill", "Kill · Lux"), ev("kill", "Kill · Zed"), ev("death", "Death · Zed"), ev("assist", "Assist · Lux"), ev("multikill", "Double kill")];
        let t = auto_title("Recording", true, Some("League of Legends"), Some("Ahri"), Some("Victory"), &e, "November 22");
        assert_eq!(t, "Ahri · 2/1/1 · Double kill · Victory");
    }

    #[test]
    fn keeps_best_multikill() {
        let e = [ev("kill", "Kill · Lux"), ev("multikill", "Double kill"), ev("multikill", "Penta kill"), ev("multikill", "First blood")];
        let t = auto_title("Clip", false, Some("League of Legends"), Some("Jinx"), None, &e, "d");
        assert_eq!(t, "Clip · Jinx · 1/0/0 · Penta kill");
    }

    #[test]
    fn old_video_without_champion() {
        let e = [ev("kill", "Kill · Lux")];
        let t = auto_title("Recording", true, Some("League of Legends"), None, None, &e, "d");
        assert_eq!(t, "League of Legends · 1/0/0");
    }

    #[test]
    fn game_without_stats_uses_date() {
        let t = auto_title("Recording", true, Some("VALORANT"), None, None, &[], "November 22, 2026 at 18:44");
        assert_eq!(t, "VALORANT · November 22, 2026 at 18:44");
    }

    #[test]
    fn no_game() {
        let t = auto_title("Replay", false, None, None, None, &[], "November 22, 2026 at 18:44");
        assert_eq!(t, "Replay · November 22, 2026 at 18:44");
    }
}
