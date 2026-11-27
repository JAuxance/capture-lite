//! Titres automatiques des vidéos, calculés à l'affichage depuis les données de
//! partie. Ils ne modifient ni la base ni le fichier : un nom choisi à la main
//! reste prioritaire, et l'effacer fait revenir le titre automatique.

use crate::db::GameEvent;

/// Champion joué, enregistré une fois par partie (jamais affiché sur la timeline).
pub const KIND_CHAMPION: &str = "meta_champion";
/// Résultat de la partie (« Victoire » ou « Défaite »).
pub const KIND_RESULT: &str = "meta_result";

pub fn is_meta(kind: &str) -> bool {
    kind.starts_with("meta_")
}

/// Meilleure série de kills de la vidéo.
fn best_multikill(events: &[GameEvent]) -> Option<&'static str> {
    ["Penta kill", "Quadra kill", "Triple kill", "Double kill"]
        .into_iter()
        .find(|name| events.iter().any(|e| e.kind == "multikill" && e.label == *name))
}

/// Exemple : « Clip · Ahri · 12/3/5 · Penta kill · Victoire ».
/// Sans statistiques, le titre se termine par la date pour rester distinctif.
pub fn auto_title(
    kind_label: &str,
    is_recording: bool,
    game: Option<&str>,
    champion: Option<&str>,
    result: Option<&str>,
    events: &[GameEvent],
    date: &str,
) -> String {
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
        parts.push(best.to_string());
    }
    if let Some(r) = result {
        parts.push(r.to_string());
    }
    if !has_stats && result.is_none() {
        parts.push(date.to_string());
    }
    parts.join(" · ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(kind: &str, label: &str) -> GameEvent {
        GameEvent { ts: 0.0, kind: kind.into(), label: label.into() }
    }

    #[test]
    fn full_game() {
        let e = [ev("kill", "Kill · Lux"), ev("kill", "Kill · Zed"), ev("death", "Mort · Zed"), ev("assist", "Assist · Lux"), ev("multikill", "Double kill")];
        let t = auto_title("Enregistrement", true, Some("League of Legends"), Some("Ahri"), Some("Victoire"), &e, "22 novembre");
        assert_eq!(t, "Ahri · 2/1/1 · Double kill · Victoire");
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
        let t = auto_title("Enregistrement", true, Some("League of Legends"), None, None, &e, "d");
        assert_eq!(t, "League of Legends · 1/0/0");
    }

    #[test]
    fn game_without_stats_uses_date() {
        let t = auto_title("Enregistrement", true, Some("VALORANT"), None, None, &[], "22 novembre 2026 à 18:44");
        assert_eq!(t, "VALORANT · 22 novembre 2026 à 18:44");
    }

    #[test]
    fn no_game() {
        let t = auto_title("Replay", false, None, None, None, &[], "22 novembre 2026 à 18:44");
        assert_eq!(t, "Replay · 22 novembre 2026 à 18:44");
    }
}
