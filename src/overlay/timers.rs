//! Summoner spell timers: which spells are tracked, their cooldown, and the
//! clock format shown on the overlay. Pure logic, no window: it is tested below.

/// Summoner spell haste granted by Ionian Boots of Lucidity (LoL wiki, V14.15+).
pub const IONIAN_HASTE: f64 = 10.0;
/// Summoner spell haste granted by the Cosmic Insight rune.
pub const COSMIC_HASTE: f64 = 18.0;
/// Teleport becomes "Unleashed" at 10:00.
pub const UNLEASHED_TP_AT: f64 = 600.0;

/// Summoner spell tracked by the overlay (Smite, Clarity, Mark: not tracked).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Spell {
    /// Flash.
    Flash,
    /// Ignite.
    Ignite,
    /// Teleport, including its Unleashed upgrade.
    Teleport,
    /// Ghost.
    Ghost,
    /// Heal.
    Heal,
    /// Barrier.
    Barrier,
    /// Exhaust.
    Exhaust,
    /// Cleanse.
    Cleanse,
}

impl Spell {
    /// Game key (`LiveSpell::key`) → tracked spell. The keys are Riot's
    /// internal names (data): Ignite is "Dot", Ghost "Haste", Cleanse "Boost".
    pub fn from_key(key: &str) -> Option<Self> {
        Some(match key {
            "SummonerFlash" => Spell::Flash,
            "SummonerDot" => Spell::Ignite,
            "SummonerTeleport" | "S12_SummonerTeleportUpgrade" => Spell::Teleport,
            "SummonerHaste" => Spell::Ghost,
            "SummonerHeal" => Spell::Heal,
            "SummonerBarrier" => Spell::Barrier,
            "SummonerExhaust" => Spell::Exhaust,
            "SummonerBoost" => Spell::Cleanse,
            _ => return None,
        })
    }

    /// Data Dragon image (cache name used by `icons`).
    pub fn icon(self) -> &'static str {
        match self {
            Spell::Flash => "spell-SummonerFlash",
            Spell::Ignite => "spell-SummonerDot",
            Spell::Teleport => "spell-SummonerTeleport",
            Spell::Ghost => "spell-SummonerHaste",
            Spell::Heal => "spell-SummonerHeal",
            Spell::Barrier => "spell-SummonerBarrier",
            Spell::Exhaust => "spell-SummonerExhaust",
            Spell::Cleanse => "spell-SummonerBoost",
        }
    }

    /// Base cooldown in seconds (LoL wiki). Unleashed Teleport (after 10:00)
    /// goes from 330 s at level 1 down to 240 s at level 18, linearly.
    pub fn base_cooldown(self, game_time: f64, level: u32) -> f64 {
        match self {
            Spell::Flash => 300.0,
            Spell::Ignite | Spell::Barrier => 180.0,
            Spell::Teleport if game_time >= UNLEASHED_TP_AT => {
                let l = level.clamp(1, 18) as f64;
                330.0 - 90.0 * (l - 1.0) / 17.0
            }
            Spell::Teleport => 300.0,
            Spell::Ghost | Spell::Heal | Spell::Exhaust | Spell::Cleanse => 240.0,
        }
    }
}

/// Actual cooldown of a spell given summoner spell haste. Haste stacks
/// additively and reduces the cooldown to `100 / (100 + haste)` of its base.
pub fn spell_cooldown(base: f64, ionian: bool, cosmic: bool) -> f64 {
    let haste = if ionian { IONIAN_HASTE } else { 0.0 } + if cosmic { COSMIC_HASTE } else { 0.0 };
    base * 100.0 / (100.0 + haste)
}

/// Role shown under the champion's name, `None` if the game mode has no
/// roles. League jargon, the same in every language.
pub fn role_name(position: &str) -> Option<&'static str> {
    Some(match position {
        "TOP" => "Top",
        "JUNGLE" => "Jungle",
        "MIDDLE" => "Mid",
        "BOTTOM" => "Bot",
        "UTILITY" => "Support",
        _ => return None,
    })
}

/// "14:32" (game time), rounded up to the next second.
pub fn fmt_clock(secs: f64) -> String {
    let s = secs.max(0.0).ceil() as u64;
    format!("{}:{:02}", s / 60, s % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Base cooldowns, haste formula and the Teleport upgrade.
    #[test]
    fn spell_cooldowns() {
        let flash = Spell::Flash.base_cooldown(100.0, 1);
        assert_eq!(spell_cooldown(flash, false, false), 300.0);
        assert!((spell_cooldown(flash, true, false) - 272.727).abs() < 0.01);
        assert!((spell_cooldown(flash, false, true) - 254.237).abs() < 0.01);
        assert!((spell_cooldown(flash, true, true) - 234.375).abs() < 0.01);
        assert_eq!(Spell::Ignite.base_cooldown(100.0, 1), 180.0);
        assert_eq!(Spell::Ghost.base_cooldown(100.0, 1), 240.0);
        // Teleport: 300 s, then Unleashed at 10:00 (330 → 240 s depending on level).
        assert_eq!(Spell::Teleport.base_cooldown(599.0, 9), 300.0);
        assert_eq!(Spell::Teleport.base_cooldown(600.0, 1), 330.0);
        assert_eq!(Spell::Teleport.base_cooldown(900.0, 18), 240.0);
        assert_eq!(Spell::from_key("S12_SummonerTeleportUpgrade"), Some(Spell::Teleport));
        assert_eq!(Spell::from_key("SummonerBoost"), Some(Spell::Cleanse));
        assert_eq!(Spell::from_key("SummonerSmite"), None);
    }


    /// Clock formatting and role names.
    #[test]
    fn clock_and_roles() {
        assert_eq!(fmt_clock(872.2), "14:33");
        assert_eq!(fmt_clock(5.0), "0:05");
        assert_eq!(role_name("UTILITY"), Some("Support"));
        assert_eq!(role_name(""), None);
    }
}
