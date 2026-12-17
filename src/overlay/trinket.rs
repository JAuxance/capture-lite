//! In-game trinket swap reminders for all 5 roles, adapted to each champion's
//! pro / Challenger archetype.
//!
//! Uses Riot's local Live Client Data API (`crate::lol::LiveSnapshot`) so there
//! are zero false positives:
//! - Only triggers while the player still holds **Stealth Ward (`3340`)**.
//! - Skips champions whose kit replaces or relies on yellow wards (Fiddlesticks,
//!   Lee Sin, Jax, and pure melee top splitpushers).
//! - **Support**: Oracle Lens as soon as the support quest finishes (`3866`+).
//! - **ADC**: Farsight Alteration at level 9.
//! - **Jungle**: Oracle Lens at level 5 or 5:00 (2nd recall / first objectives).
//! - **Mid**: Oracle Lens on assassins/roamers, Farsight on mages at level 9.
//! - **Top**: Oracle Lens on teamfight flankers, Farsight on frontline tanks &
//!   ranged tops at level 9 (splitpushers keep yellow).
//!
//! Renders a compact, click-through banner that slides in smoothly from the
//! top-left edge of the game window and disappears immediately once swapped.

use super::gfx::{Align, Canvas, Image};
use crate::i18n::tr;
use crate::lcu::config::TrinketReminder;
use crate::lol::{LivePlayer, LiveSnapshot};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// Riot item IDs.
const STEALTH_WARD: i64 = 3340;
const WORLD_ATLAS: i64 = 3865;
/// Upgraded support items (quest completed -> item now provides stealth wards).
const SUPPORT_UPGRADED: &[i64] = &[3866, 3867, 3869, 3870, 3871, 3876, 3877];

/// How long the banner stays visible per trigger.
const DISPLAY_SECS: u64 = 9;
/// Delay before the single follow-up reminder if the player still has yellow ward.
const REPEAT_SECS: u64 = 120;
/// Slide-in / slide-out animation durations.
pub const SLIDE_IN_SECS: f32 = 0.26;
pub const SLIDE_OUT_SECS: f32 = 0.22;

/// Compact banner dimensions (logical pixels).
pub const WIDTH: i32 = 236;
pub const HEIGHT: i32 = 52;

/// Target trinket to buy.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Trinket {
    OracleLens,
    Farsight,
}

/// Short contextual reason shown on the second line of the compact banner.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Reason {
    QuestCompleted,
    Level9,
    ObjectivesAndGanks,
    RoamsAndFlanks,
    FlanksAndTeamfights,
}

/// A concrete trinket reminder to display.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Alert {
    pub trinket: Trinket,
    pub reason: Reason,
}

/// Manual preview slot triggered from the Assistant page (`0` = none, `1` = Oracle, `2` = Farsight).
static PREVIEW_KIND: AtomicU8 = AtomicU8::new(0);

/// Triggers a 5-second slide-in preview of the trinket banner.
pub fn preview(trinket: Trinket) {
    PREVIEW_KIND.store(
        match trinket {
            Trinket::OracleLens => 1,
            Trinket::Farsight => 2,
        },
        Ordering::Relaxed,
    );
}

/// Normalizes a champion key (`champ_id` or `champion`) to lowercase ASCII letters
/// so `"MonkeyKing"`, `"Lee Sin"`, `"K'Sante"` all match reliably.
fn norm_champ(me: &LivePlayer) -> String {
    let raw = if !me.champ_id.is_empty() { &me.champ_id } else { &me.champion };
    raw.chars().filter(|c| c.is_ascii_alphanumeric()).flat_map(|c| c.to_lowercase()).collect()
}

/// Champions that should never receive a swap reminder (unique trinket or
/// core ward-hop kit).
fn never_swap(champ: &str) -> bool {
    matches!(champ, "fiddlesticks" | "leesin" | "jax")
}

/// Mid-lane assassins, roamers and flankers who want Oracle Lens at level 9.
fn is_mid_oracle(champ: &str) -> bool {
    matches!(
        champ,
        "ahri"
            | "akali"
            | "akshan"
            | "ambessa"
            | "aurora"
            | "diana"
            | "ekko"
            | "fizz"
            | "galio"
            | "kassadin"
            | "katarina"
            | "leblanc"
            | "lissandra"
            | "naafiri"
            | "neeko"
            | "nocturne"
            | "pantheon"
            | "pyke"
            | "qiyana"
            | "rumble"
            | "sylas"
            | "talon"
            | "vex"
            | "zed"
            | "zoe"
    )
}

/// Top-lane teamfight flankers and divers who want Oracle Lens at level 9.
fn is_top_oracle(champ: &str) -> bool {
    matches!(
        champ,
        "akali"
            | "ambessa"
            | "aurora"
            | "gragas"
            | "hecarim"
            | "kennen"
            | "monkeyking"
            | "wukong"
            | "pantheon"
            | "renekton"
            | "rengar"
            | "rumble"
            | "sylas"
            | "zac"
    )
}

/// Top-lane frontline tanks and ranged champions who want Farsight Alteration at level 9.
/// Pure melee splitpushers (Fiora, Tryndamere, Yorick, Camille, Garen, Darius, etc.)
/// intentionally keep Stealth Ward for deep unseen jungle vision.
fn is_top_farsight(champ: &str) -> bool {
    matches!(
        champ,
        "cassiopeia"
            | "chogath"
            | "gangplank"
            | "gnar"
            | "heimerdinger"
            | "jayce"
            | "karma"
            | "ksante"
            | "malphite"
            | "maokai"
            | "ornn"
            | "poppy"
            | "quinn"
            | "ryze"
            | "sejuani"
            | "smolder"
            | "swain"
            | "tahmkench"
            | "teemo"
            | "varus"
            | "vayne"
            | "viktor"
            | "vladimir"
    )
}

/// Pure check: does `me` currently need a trinket reminder under `cfg`?
pub fn needed(me: &LivePlayer, game_time: f64, cfg: &TrinketReminder) -> Option<Alert> {
    if !me.items.contains(&STEALTH_WARD) {
        return None;
    }
    let champ = norm_champ(me);
    if never_swap(&champ) {
        return None;
    }

    // 1. Support: quest finished (World Atlas upgraded to Runic Compass or final form).
    let has_upgraded_support = me.items.iter().any(|id| SUPPORT_UPGRADED.contains(id));
    if cfg.support_oracle && has_upgraded_support {
        return Some(Alert { trinket: Trinket::OracleLens, reason: Reason::QuestCompleted });
    }
    let is_support_item = has_upgraded_support || me.items.contains(&WORLD_ATLAS);
    if is_support_item {
        return None;
    }

    // 2. Jungle: Oracle Lens around 2nd recall / first Voidgrubs & Dragon (lvl 5 or 5:00).
    let has_smite = me.spells.iter().any(|s| s.key.starts_with("SummonerSmite"));
    if me.position == "JUNGLE" || (me.position.is_empty() && has_smite) {
        if cfg.jungle_oracle && (me.level >= 5 || game_time >= 300.0) {
            return Some(Alert { trinket: Trinket::OracleLens, reason: Reason::ObjectivesAndGanks });
        }
        return None;
    }

    // 3. ADC (Bottom): Farsight Alteration at level 9.
    if me.position == "BOTTOM" {
        if cfg.adc_farsight && me.level >= 9 {
            return Some(Alert { trinket: Trinket::Farsight, reason: Reason::Level9 });
        }
        return None;
    }

    // 4. Mid: Oracle Lens on assassins/roamers, Farsight Alteration on mages/scaling at level 9.
    if me.position == "MIDDLE" {
        if cfg.mid && me.level >= 9 {
            return if is_mid_oracle(&champ) {
                Some(Alert { trinket: Trinket::OracleLens, reason: Reason::RoamsAndFlanks })
            } else {
                Some(Alert { trinket: Trinket::Farsight, reason: Reason::Level9 })
            };
        }
        return None;
    }

    // 5. Top: Oracle Lens on flankers/divers, Farsight on frontline tanks/ranged at level 9;
    //    pure melee splitpushers keep Stealth Ward.
    if me.position == "TOP" {
        if cfg.top && me.level >= 9 {
            if is_top_oracle(&champ) {
                return Some(Alert { trinket: Trinket::OracleLens, reason: Reason::FlanksAndTeamfights });
            }
            if is_top_farsight(&champ) {
                return Some(Alert { trinket: Trinket::Farsight, reason: Reason::Level9 });
            }
        }
        return None;
    }

    None
}

/// Output of `Tracker::step`: the alert to paint, its slide progress (`0.0` = hidden
/// off left edge, `1.0` = fully visible), and whether to play the subtle beep.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Frame {
    pub alert: Alert,
    pub progress: f32,
}

/// Per-game state machine tracking triggers, auto-hide and smooth slide animation.
#[derive(Default)]
pub struct Tracker {
    last_game_time: f64,
    shown_count: u8,
    last_trigger: Option<Instant>,
    visible_until: Option<Instant>,
    active: Option<Alert>,
    /// Last displayed alert (kept briefly during slide-out).
    displayed: Option<Alert>,
    /// Slide animation progress in `0.0..=1.0`.
    slide: f32,
    last_tick: Option<Instant>,
    preview_until: Option<Instant>,
    preview_alert: Option<Alert>,
}

impl Tracker {
    /// Steps the state machine; returns `(Option<Frame>, should_beep)`.
    pub fn step(&mut self, live: Option<&LiveSnapshot>, cfg: &TrinketReminder, now: Instant) -> (Option<Frame>, bool) {
        let dt = self
            .last_tick
            .map(|t| now.saturating_duration_since(t).as_secs_f32().clamp(0.0, 0.08))
            .unwrap_or(0.016);
        self.last_tick = Some(now);

        let mut beep = false;

        // Handle manual preview button from Assistant.
        let req = PREVIEW_KIND.swap(0, Ordering::Relaxed);
        if req != 0 {
            let alert = if req == 1 {
                Alert { trinket: Trinket::OracleLens, reason: Reason::QuestCompleted }
            } else {
                Alert { trinket: Trinket::Farsight, reason: Reason::Level9 }
            };
            self.preview_alert = Some(alert);
            self.preview_until = Some(now + Duration::from_secs(5));
            beep = cfg.sound;
        }

        let target = if let Some(until) = self.preview_until {
            if now < until {
                self.preview_alert
            } else {
                self.preview_until = None;
                self.preview_alert = None;
                None
            }
        } else if let Some(snap) = live {
            if snap.game_time + 30.0 < self.last_game_time {
                self.reset_game();
            }
            self.last_game_time = snap.game_time;

            if !snap.game_start {
                None
            } else if let Some(me) = snap.me() {
                if let Some(alert) = needed(me, snap.game_time, cfg) {
                    let should_trigger = match self.shown_count {
                        0 => true,
                        1 => self.last_trigger.is_some_and(|t| now.saturating_duration_since(t) >= Duration::from_secs(REPEAT_SECS)),
                        _ => false,
                    };
                    if should_trigger {
                        self.shown_count += 1;
                        self.last_trigger = Some(now);
                        self.visible_until = Some(now + Duration::from_secs(DISPLAY_SECS));
                        self.active = Some(alert);
                        beep = cfg.sound;
                    } else if self.visible_until.is_some_and(|u| now >= u) {
                        self.active = None;
                        self.visible_until = None;
                    }
                    self.active
                } else {
                    self.active = None;
                    self.visible_until = None;
                    None
                }
            } else {
                None
            }
        } else {
            self.reset_game();
            None
        };

        if let Some(a) = target {
            self.displayed = Some(a);
            self.slide = (self.slide + dt / SLIDE_IN_SECS).min(1.0);
        } else if self.slide > 0.0 {
            self.slide = (self.slide - dt / SLIDE_OUT_SECS).max(0.0);
            if self.slide == 0.0 {
                self.displayed = None;
            }
        }

        let frame = self.displayed.filter(|_| self.slide > 0.001).map(|alert| {
            // Cubic ease-out for smooth entrance / exit.
            let inv = 1.0 - self.slide;
            let eased = 1.0 - inv * inv * inv;
            Frame { alert, progress: eased }
        });
        (frame, beep)
    }

    fn reset_game(&mut self) {
        self.last_game_time = 0.0;
        self.shown_count = 0;
        self.last_trigger = None;
        self.visible_until = None;
        self.active = None;
    }
}

/// Embedded official Riot Data Dragon PNG icons for Oracle Lens (3364) and
/// Farsight Alteration (3363), decoded once on first use.
fn icon_of(trinket: Trinket) -> Option<&'static Image> {
    match trinket {
        Trinket::OracleLens => {
            static IMG: OnceLock<Option<Image>> = OnceLock::new();
            IMG.get_or_init(|| Image::from_bytes(include_bytes!("../../assets/icons/trinket-oracle.png"))).as_ref()
        }
        Trinket::Farsight => {
            static IMG: OnceLock<Option<Image>> = OnceLock::new();
            IMG.get_or_init(|| Image::from_bytes(include_bytes!("../../assets/icons/trinket-farsight.png"))).as_ref()
        }
    }
}

/// Paints the minimal, compact Lookout trinket alert onto a transparent `Canvas`.
pub fn paint(alert: Alert) -> Option<Canvas> {
    let cv = Canvas::new(WIDTH, HEIGHT)?;
    let w = WIDTH as f32;
    let h = HEIGHT as f32;

    // Flat monochrome dark surface with subtle border.
    cv.fill_round(0.5, 0.5, w - 1.0, h - 1.0, 9.0, 0xEC121214);
    cv.stroke_round(0.5, 0.5, w - 1.0, h - 1.0, 9.0, 1.0, 0xFF2B2B31);

    let (icon_border, title) = match alert.trinket {
        Trinket::OracleLens => (0x99EF5350, tr("Oracle Lens")),
        Trinket::Farsight => (0x995CA4FF, tr("Farsight Alteration")),
    };
    let sub = match alert.reason {
        Reason::QuestCompleted => tr("Quest completed"),
        Reason::Level9 => tr("Level 9"),
        Reason::ObjectivesAndGanks => tr("Objectives and ganks"),
        Reason::RoamsAndFlanks => tr("Roams and flanks"),
        Reason::FlanksAndTeamfights => tr("Flanks and teamfights"),
    };

    // Real Riot trinket icon (32x32).
    let ix = 10.0;
    let iy = (h - 32.0) / 2.0;
    if let Some(img) = icon_of(alert.trinket) {
        cv.image_round(img, ix, iy, 32.0, 7.0);
        cv.stroke_round(ix, iy, 32.0, 32.0, 7.0, 1.0, icon_border);
    }

    // Two light, clean lines: trinket name + short timing hint.
    let tx = ix + 32.0 + 10.0;
    let tw = (w - tx - 10.0).max(60.0);
    cv.text(title, tx, 9.0, tw, 17.0, "Segoe UI", 13.0, true, Align::Left, 0xFFF3F3F5);
    cv.text(sub, tx, 27.0, tw, 15.0, "Segoe UI", 11.0, false, Align::Left, 0xFF9E9EA8);

    Some(cv)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn player(champ: &str, pos: &str, level: u32, items: Vec<i64>) -> LivePlayer {
        LivePlayer {
            champion: champ.into(),
            champ_id: champ.into(),
            position: pos.into(),
            level,
            is_me: true,
            items,
            ..Default::default()
        }
    }

    #[test]
    fn support_and_adc_rules() {
        let cfg = TrinketReminder::default();
        // Support before quest complete: none.
        assert_eq!(needed(&player("Thresh", "UTILITY", 6, vec![3865, 3340]), 400.0, &cfg), None);
        // Support after quest complete: Oracle Lens.
        assert_eq!(
            needed(&player("Thresh", "UTILITY", 7, vec![3866, 3340]), 540.0, &cfg),
            Some(Alert { trinket: Trinket::OracleLens, reason: Reason::QuestCompleted })
        );
        // Already swapped: none.
        assert_eq!(needed(&player("Thresh", "UTILITY", 7, vec![3866, 3364]), 540.0, &cfg), None);
        // ADC level 8 vs level 9.
        assert_eq!(needed(&player("Jinx", "BOTTOM", 8, vec![3340]), 700.0, &cfg), None);
        assert_eq!(
            needed(&player("Jinx", "BOTTOM", 9, vec![3340]), 820.0, &cfg),
            Some(Alert { trinket: Trinket::Farsight, reason: Reason::Level9 })
        );
    }

    #[test]
    fn jungle_mid_and_top_champion_rules() {
        let cfg = TrinketReminder::default();
        // Jungle: Vi at level 5 -> Oracle Lens; Lee Sin & Fiddlesticks -> skipped.
        assert_eq!(needed(&player("Vi", "JUNGLE", 4, vec![3340]), 240.0, &cfg), None);
        assert_eq!(
            needed(&player("Vi", "JUNGLE", 5, vec![3340]), 310.0, &cfg),
            Some(Alert { trinket: Trinket::OracleLens, reason: Reason::ObjectivesAndGanks })
        );
        assert_eq!(needed(&player("LeeSin", "JUNGLE", 6, vec![3340]), 400.0, &cfg), None);
        assert_eq!(needed(&player("Fiddlesticks", "JUNGLE", 6, vec![3340]), 400.0, &cfg), None);

        // Mid: Zed -> Oracle Lens; Syndra -> Farsight Alteration at level 9.
        assert_eq!(
            needed(&player("Zed", "MIDDLE", 9, vec![3340]), 800.0, &cfg),
            Some(Alert { trinket: Trinket::OracleLens, reason: Reason::RoamsAndFlanks })
        );
        assert_eq!(
            needed(&player("Syndra", "MIDDLE", 9, vec![3340]), 800.0, &cfg),
            Some(Alert { trinket: Trinket::Farsight, reason: Reason::Level9 })
        );

        // Top: Kennen -> Oracle Lens; Ornn -> Farsight; Fiora & Jax -> keep yellow!
        assert_eq!(
            needed(&player("Kennen", "TOP", 9, vec![3340]), 800.0, &cfg),
            Some(Alert { trinket: Trinket::OracleLens, reason: Reason::FlanksAndTeamfights })
        );
        assert_eq!(
            needed(&player("Ornn", "TOP", 9, vec![3340]), 800.0, &cfg),
            Some(Alert { trinket: Trinket::Farsight, reason: Reason::Level9 })
        );
        assert_eq!(needed(&player("Fiora", "TOP", 11, vec![3340]), 900.0, &cfg), None);
        assert_eq!(needed(&player("Jax", "TOP", 11, vec![3340]), 900.0, &cfg), None);
    }

    #[test]
    fn tracker_slides_repeats_once_and_hides_on_swap() {
        let cfg = TrinketReminder { sound: true, ..Default::default() };
        let t0 = Instant::now();
        let mut trk = Tracker::default();
        let snap = |items: Vec<i64>, gt: f64| LiveSnapshot {
            game_time: gt,
            at: t0,
            my_team: "ORDER".into(),
            players: vec![player("Jinx", "BOTTOM", 9, items)],
            game_start: true,
        };
        let (f, beep) = trk.step(Some(&snap(vec![3340], 600.0)), &cfg, t0);
        assert!(f.is_some() && beep);
        // After display duration + slide-out, hidden.
        let (f, _) = trk.step(Some(&snap(vec![3340], 612.0)), &cfg, t0 + Duration::from_secs(12));
        let _ = f;
        for step in 1..=10 {
            trk.step(Some(&snap(vec![3340], 612.0)), &cfg, t0 + Duration::from_secs(12) + Duration::from_millis(step * 40));
        }
        assert_eq!(trk.step(Some(&snap(vec![3340], 613.0)), &cfg, t0 + Duration::from_secs(13)), (None, false));
        // Single repeat after 2 minutes.
        let (f2, beep2) = trk.step(Some(&snap(vec![3340], 725.0)), &cfg, t0 + Duration::from_secs(125));
        assert!(f2.is_some() && beep2);
        // Never triggers a 3rd time.
        let (_, beep3) = trk.step(Some(&snap(vec![3340], 1100.0)), &cfg, t0 + Duration::from_secs(500));
        assert!(!beep3);
    }
}
