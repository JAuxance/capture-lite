//! Built-in auto-select groups: which pick/ban configuration applies to
//! which game mode.
//!
//! Ported from League Akari (MIT), `main/shards/akari-api/builtin.ts`. Akari
//! refreshes this table from its own web API; Lookout keeps the built-in copy
//! only. Every built-in group targets every server ("*"), so the SGP server
//! filter of the original is not needed.

/// A family of game modes sharing one pick and one ban configuration.
#[derive(Debug, PartialEq, Eq)]
pub struct Group {
    /// Stable key, used in `client.json` (`ranked`, `aram`...).
    pub id: &'static str,
    /// Name shown in the UI.
    pub name: &'static str,
    /// Applies to custom games only (and the other groups to matchmade games only).
    pub custom: bool,
    /// Matching modes: (`gameflow.gameData.queue.gameMode`, accepted
    /// `queue.type` values, `"*"` = any).
    pub targets: &'static [(&'static str, &'static [&'static str])],
    /// Position keys with their own champion list (`default` = one list for
    /// every position).
    pub positions: &'static [&'static str],
    /// Special entries offered in pick lists (`-3` = Arena "Bravery").
    pub additional_picks: &'static [i64],
    /// Entries that cannot be added to pick lists (`-1` "None").
    pub excluded_picks: &'static [i64],
}

/// The five lane positions of Summoner's Rift ranked.
const LANES: &[&str] = &["top", "jungle", "middle", "bottom", "utility"];
/// One list for every position.
const DEFAULT: &[&str] = &["default"];
/// Picks never accept the "None" entry.
const NO_NONE: &[i64] = &[super::computed::NONE_CHAMPION];

/// Every group, in priority order: the first matching one wins.
pub const GROUPS: &[Group] = &[
    Group {
        id: "ranked",
        name: "Ranked",
        custom: false,
        targets: &[("CLASSIC", &["RANKED_SOLO_5x5", "RANKED_FLEX_SR"])],
        positions: LANES,
        additional_picks: &[],
        excluded_picks: NO_NONE,
    },
    Group {
        id: "normal",
        name: "Normal",
        custom: false,
        targets: &[("CLASSIC", &["NORMAL"])],
        positions: DEFAULT,
        additional_picks: &[],
        excluded_picks: NO_NONE,
    },
    Group {
        id: "aram",
        name: "ARAM-like",
        custom: false,
        targets: &[("ARAM", &["*"]), ("KIWI", &["*"])],
        positions: DEFAULT,
        additional_picks: &[],
        excluded_picks: NO_NONE,
    },
    Group {
        id: "cherry",
        name: "Arena",
        custom: false,
        targets: &[("CHERRY", &["*"])],
        positions: DEFAULT,
        additional_picks: &[super::computed::BRAVERY],
        excluded_picks: NO_NONE,
    },
    Group {
        id: "urf",
        name: "URF",
        custom: false,
        targets: &[("URF", &["*"])],
        positions: DEFAULT,
        additional_picks: &[],
        excluded_picks: NO_NONE,
    },
    Group {
        id: "oneforall",
        name: "One for All",
        custom: false,
        targets: &[("ONEFORALL", &["*"])],
        positions: DEFAULT,
        additional_picks: &[],
        excluded_picks: NO_NONE,
    },
    Group {
        id: "ultbook",
        name: "Ultbook",
        custom: false,
        targets: &[("ULTBOOK", &["*"])],
        positions: DEFAULT,
        additional_picks: &[],
        excluded_picks: NO_NONE,
    },
    Group {
        id: "bot",
        name: "Bot",
        custom: false,
        targets: &[("SWIFTPLAY", &["RIOTSCRIPT_BOT"])],
        positions: DEFAULT,
        additional_picks: &[],
        excluded_picks: NO_NONE,
    },
    Group {
        id: "custom",
        name: "Custom",
        custom: true,
        targets: &[("CLASSIC", &["NORMAL"]), ("PRACTICETOOL", &["NORMAL"])],
        positions: LANES,
        additional_picks: &[],
        excluded_picks: NO_NONE,
    },
];

/// Group by its id.
pub fn by_id(id: &str) -> Option<&'static Group> {
    GROUPS.iter().find(|g| g.id == id)
}

/// Group that applies to a game: the first one whose `custom` flag matches
/// and that targets `game_mode` with `queue_type` (or any queue type).
/// `None` when the mode or queue type is unknown (empty).
pub fn active(game_mode: &str, queue_type: &str, custom: bool) -> Option<&'static Group> {
    if game_mode.is_empty() || queue_type.is_empty() {
        return None;
    }
    GROUPS.iter().find(|g| {
        g.custom == custom
            && g.targets.iter().any(|(mode, types)| *mode == game_mode && types.iter().any(|t| *t == "*" || *t == queue_type))
    })
}

/// UI name of a position key.
pub fn position_label(key: &str) -> &'static str {
    match key {
        "top" => "Top",
        "jungle" => "Jungle",
        "middle" => "Middle",
        "bottom" => "Bottom",
        "utility" => "Support",
        _ => "Any position",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_the_first_matching_group() {
        assert_eq!(active("CLASSIC", "RANKED_SOLO_5x5", false).map(|g| g.id), Some("ranked"));
        assert_eq!(active("CLASSIC", "RANKED_FLEX_SR", false).map(|g| g.id), Some("ranked"));
        assert_eq!(active("CLASSIC", "NORMAL", false).map(|g| g.id), Some("normal"));
        assert_eq!(active("ARAM", "ARAM_UNRANKED_5x5", false).map(|g| g.id), Some("aram"));
        assert_eq!(active("KIWI", "anything", false).map(|g| g.id), Some("aram"));
        assert_eq!(active("CHERRY", "CHERRY", false).map(|g| g.id), Some("cherry"));
        assert_eq!(active("SWIFTPLAY", "RIOTSCRIPT_BOT", false).map(|g| g.id), Some("bot"));
    }

    #[test]
    fn custom_games_only_match_custom_groups() {
        assert_eq!(active("CLASSIC", "NORMAL", true).map(|g| g.id), Some("custom"));
        assert_eq!(active("PRACTICETOOL", "NORMAL", true).map(|g| g.id), Some("custom"));
        assert_eq!(active("ARAM", "NORMAL", true), None);
        assert_eq!(active("PRACTICETOOL", "NORMAL", false), None);
    }

    #[test]
    fn unknown_mode_or_queue_gives_no_group() {
        assert_eq!(active("", "NORMAL", false), None);
        assert_eq!(active("CLASSIC", "", false), None);
        assert_eq!(active("TUTORIAL", "NORMAL", false), None);
        assert_eq!(active("SWIFTPLAY", "NORMAL", false), None);
    }

    #[test]
    fn ids_are_unique() {
        for g in GROUPS {
            assert_eq!(by_id(g.id), Some(g));
        }
    }
}
