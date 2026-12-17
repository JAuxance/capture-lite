//! In-game trinket swap reminders (Support -> Oracle Lens, ADC -> Farsight Alteration).
//!
//! Uses Riot's local Live Client Data API (`crate::lol::LiveSnapshot`) to detect
//! the exact meta timing with zero false positives:
//! - **Support**: triggers as soon as the support item upgrades (quest complete,
//!   World Atlas `3865` -> Runic Compass `3866` or final forms) while still
//!   holding Stealth Ward (`3340`).
//! - **ADC**: triggers at level 9 while still holding Stealth Ward (`3340`).
//!
//! Shows a crisp, click-through overlay banner for 10 seconds (hides immediately
//! once the trinket is swapped) with at most one follow-up reminder 2 minutes
//! later if still not swapped.

use super::gfx::{Align, Canvas, Image};
use crate::i18n::tr;
use crate::lcu::config::TrinketReminder;
use crate::lol::{LivePlayer, LiveSnapshot};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// Embedded official Riot Data Dragon PNG icons for Oracle Lens (3364) and
/// Farsight Alteration (3363), decoded once on first use.
fn icon_of(kind: Kind) -> Option<&'static Image> {
    match kind {
        Kind::SupportOracle => {
            static IMG: OnceLock<Option<Image>> = OnceLock::new();
            IMG.get_or_init(|| Image::from_bytes(include_bytes!("../../assets/icons/trinket-oracle.png"))).as_ref()
        }
        Kind::AdcFarsight => {
            static IMG: OnceLock<Option<Image>> = OnceLock::new();
            IMG.get_or_init(|| Image::from_bytes(include_bytes!("../../assets/icons/trinket-farsight.png"))).as_ref()
        }
    }
}

/// Riot item IDs.
const STEALTH_WARD: i64 = 3340;
const WORLD_ATLAS: i64 = 3865;
/// Upgraded support items (quest completed -> item now provides stealth wards).
const SUPPORT_UPGRADED: &[i64] = &[3866, 3867, 3869, 3870, 3871, 3876, 3877];

/// How long the banner stays visible per trigger.
const DISPLAY_SECS: u64 = 10;
/// Delay before the single follow-up reminder if the player still has yellow ward.
const REPEAT_SECS: u64 = 120;

/// Banner dimensions (logical pixels).
pub const WIDTH: i32 = 344;
pub const HEIGHT: i32 = 64;

/// Which trinket swap is being reminded.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    SupportOracle,
    AdcFarsight,
}

/// Manual preview slot triggered from the Assistant page (`0` = none, `1` = Support, `2` = ADC).
static PREVIEW_KIND: AtomicU8 = AtomicU8::new(0);

/// Triggers a 6-second preview of the trinket banner over the screen/game.
pub fn preview(kind: Kind) {
    PREVIEW_KIND.store(
        match kind {
            Kind::SupportOracle => 1,
            Kind::AdcFarsight => 2,
        },
        Ordering::Relaxed,
    );
}

/// Pure check: does `me` currently need a trinket reminder under `cfg`?
pub fn needed(me: &LivePlayer, cfg: &TrinketReminder) -> Option<Kind> {
    if !me.items.contains(&STEALTH_WARD) {
        return None;
    }
    let has_upgraded_support = me.items.iter().any(|id| SUPPORT_UPGRADED.contains(id));
    if cfg.support_oracle && has_upgraded_support {
        return Some(Kind::SupportOracle);
    }
    let is_support_item = has_upgraded_support || me.items.contains(&WORLD_ATLAS);
    if cfg.adc_farsight && me.position == "BOTTOM" && me.level >= 9 && !is_support_item {
        return Some(Kind::AdcFarsight);
    }
    None
}

/// Per-game state machine tracking triggers and auto-hide.
#[derive(Default)]
pub struct Tracker {
    last_game_time: f64,
    shown_count: u8,
    last_trigger: Option<Instant>,
    visible_until: Option<Instant>,
    active: Option<Kind>,
    preview_until: Option<Instant>,
    preview_kind: Option<Kind>,
}

impl Tracker {
    /// Steps the state machine; returns `Some(Kind)` while the banner should be
    /// visible, and `true` on the second element when a fresh trigger should
    /// play the optional beep.
    pub fn step(&mut self, live: Option<&LiveSnapshot>, cfg: &TrinketReminder, now: Instant) -> (Option<Kind>, bool) {
        // Handle manual preview button from Assistant.
        let req = PREVIEW_KIND.swap(0, Ordering::Relaxed);
        if req != 0 {
            let k = if req == 1 { Kind::SupportOracle } else { Kind::AdcFarsight };
            self.preview_kind = Some(k);
            self.preview_until = Some(now + Duration::from_secs(6));
            return (Some(k), cfg.sound);
        }
        if let Some(until) = self.preview_until {
            if now < until {
                return (self.preview_kind, false);
            }
            self.preview_until = None;
            self.preview_kind = None;
        }

        let Some(snap) = live else {
            self.reset();
            return (None, false);
        };
        // New game detection (clock jumped backwards).
        if snap.game_time + 30.0 < self.last_game_time {
            self.reset();
        }
        self.last_game_time = snap.game_time;

        if !snap.game_start {
            return (None, false);
        }
        let Some(me) = snap.me() else {
            return (None, false);
        };

        let want = needed(me, cfg);
        let Some(kind) = want else {
            // Player swapped trinket (or feature disabled): hide immediately.
            self.active = None;
            self.visible_until = None;
            return (None, false);
        };

        let mut beep = false;
        let should_trigger = match self.shown_count {
            0 => true,
            1 => self.last_trigger.is_some_and(|t| now.saturating_duration_since(t) >= Duration::from_secs(REPEAT_SECS)),
            _ => false,
        };
        if should_trigger {
            self.shown_count += 1;
            self.last_trigger = Some(now);
            self.visible_until = Some(now + Duration::from_secs(DISPLAY_SECS));
            self.active = Some(kind);
            beep = cfg.sound;
        } else if self.visible_until.is_some_and(|u| now >= u) {
            self.active = None;
            self.visible_until = None;
        }
        (self.active, beep)
    }

    fn reset(&mut self) {
        self.last_game_time = 0.0;
        self.shown_count = 0;
        self.last_trigger = None;
        self.visible_until = None;
        self.active = None;
    }
}

/// Paints the crisp Lookout-styled trinket reminder banner onto a transparent `Canvas`.
pub fn paint(kind: Kind) -> Option<Canvas> {
    let cv = Canvas::new(WIDTH, HEIGHT)?;
    let w = WIDTH as f32;
    let h = HEIGHT as f32;

    // Surface + border (matching Lookout monochrome dark DA).
    cv.fill_round(0.5, 0.5, w - 1.0, h - 1.0, 10.0, 0xF0121214);
    cv.stroke_round(0.5, 0.5, w - 1.0, h - 1.0, 10.0, 1.0, 0xFF2E2E34);

    // Left colored icon badge (38x38).
    let (icon_bg, icon_border, accent, kicker, title, sub) = match kind {
        Kind::SupportOracle => (
            0xFF2C1418,
            0x88EF5350,
            0xFFEF5350,
            tr("SUPPORT · QUEST COMPLETED"),
            tr("Switch to Oracle Lens"),
            tr("On next recall · replace yellow ward"),
        ),
        Kind::AdcFarsight => (
            0xFF132238,
            0x885CA4FF,
            0xFF5CA4FF,
            tr("ADC · LEVEL 9"),
            tr("Switch to Farsight Alteration"),
            tr("On next recall · blue trinket unlocked"),
        ),
    };
    let ix = 12.0;
    let iy = (h - 38.0) / 2.0;
    if let Some(img) = icon_of(kind) {
        cv.image_round(img, ix, iy, 38.0, 8.0);
        cv.stroke_round(ix, iy, 38.0, 38.0, 8.0, 1.0, icon_border);
    } else {
        cv.fill_round(ix, iy, 38.0, 38.0, 8.0, icon_bg);
        cv.stroke_round(ix, iy, 38.0, 38.0, 8.0, 1.0, icon_border);
        let cx = ix + 19.0;
        let cy = iy + 19.0;
        cv.stroke_round(cx - 8.5, cy - 8.5, 17.0, 17.0, 8.5, 1.8, accent);
        cv.fill_round(cx - 3.2, cy - 3.2, 6.4, 6.4, 3.2, accent);
    }

    // Right 0g pill badge.
    let tag = tr("0g");
    let tag_w = (cv.measure(tag, "Segoe UI", 11.0, true) + 14.0).max(34.0);
    let tag_h = 22.0;
    let tag_x = w - 12.0 - tag_w;
    let tag_y = (h - tag_h) / 2.0;
    cv.fill_round(tag_x, tag_y, tag_w, tag_h, 5.0, 0xFF222226);
    cv.stroke_round(tag_x, tag_y, tag_w, tag_h, 5.0, 1.0, 0xFF2E2E34);
    cv.text(tag, tag_x, tag_y, tag_w, tag_h, "Segoe UI", 11.0, true, Align::Center, 0xFFA0A0A8);

    // Text stack.
    let tx = ix + 38.0 + 12.0;
    let tw = (tag_x - tx - 10.0).max(60.0);
    cv.text(kicker, tx, 9.0, tw, 13.0, "Segoe UI", 10.0, true, Align::Left, 0xFF7A7A85);
    cv.text(title, tx, 23.0, tw, 17.0, "Segoe UI", 13.5, true, Align::Left, 0xFFF3F3F5);
    cv.text(sub, tx, 41.0, tw, 15.0, "Segoe UI", 11.0, false, Align::Left, 0xFFA0A0A8);

    Some(cv)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn player(pos: &str, level: u32, items: Vec<i64>) -> LivePlayer {
        LivePlayer {
            position: pos.into(),
            level,
            is_me: true,
            items,
            ..Default::default()
        }
    }

    #[test]
    fn support_triggers_only_after_quest_and_stops_when_swapped() {
        let cfg = TrinketReminder::default();
        // Before quest complete (World Atlas 3865): no reminder.
        assert_eq!(needed(&player("UTILITY", 6, vec![3865, 3340]), &cfg), None);
        // Quest complete (Runic Compass 3866) + yellow ward: trigger Oracle Lens!
        assert_eq!(needed(&player("UTILITY", 7, vec![3866, 3340]), &cfg), Some(Kind::SupportOracle));
        // Already swapped to Oracle Lens (3364): no reminder.
        assert_eq!(needed(&player("UTILITY", 7, vec![3866, 3364]), &cfg), None);
        // Option disabled: no reminder.
        let off = TrinketReminder { support_oracle: false, ..cfg };
        assert_eq!(needed(&player("UTILITY", 7, vec![3866, 3340]), &off), None);
    }

    #[test]
    fn adc_triggers_at_level_9_and_stops_when_swapped() {
        let cfg = TrinketReminder::default();
        assert_eq!(needed(&player("BOTTOM", 8, vec![3340]), &cfg), None);
        assert_eq!(needed(&player("BOTTOM", 9, vec![3340]), &cfg), Some(Kind::AdcFarsight));
        assert_eq!(needed(&player("BOTTOM", 9, vec![3363]), &cfg), None);
        // Mid lane at level 9 should not trigger ADC reminder.
        assert_eq!(needed(&player("MIDDLE", 9, vec![3340]), &cfg), None);
    }

    #[test]
    fn tracker_repeats_once_after_2_minutes_and_hides_on_swap() {
        let cfg = TrinketReminder { sound: true, ..Default::default() };
        let t0 = Instant::now();
        let mut trk = Tracker::default();
        let snap = |items: Vec<i64>, gt: f64| LiveSnapshot {
            game_time: gt,
            at: t0,
            my_team: "ORDER".into(),
            players: vec![player("BOTTOM", 9, items)],
            game_start: true,
        };
        // Initial trigger at t0.
        assert_eq!(trk.step(Some(&snap(vec![3340], 600.0)), &cfg, t0), (Some(Kind::AdcFarsight), true));
        // Still visible 5 s later, no second beep.
        assert_eq!(trk.step(Some(&snap(vec![3340], 605.0)), &cfg, t0 + Duration::from_secs(5)), (Some(Kind::AdcFarsight), false));
        // Auto-hides after 10 s.
        assert_eq!(trk.step(Some(&snap(vec![3340], 612.0)), &cfg, t0 + Duration::from_secs(12)), (None, false));
        // Single follow-up reminder after 120 s.
        assert_eq!(trk.step(Some(&snap(vec![3340], 725.0)), &cfg, t0 + Duration::from_secs(125)), (Some(Kind::AdcFarsight), true));
        // Hides immediately if swapped to Farsight (3363).
        assert_eq!(trk.step(Some(&snap(vec![3363], 727.0)), &cfg, t0 + Duration::from_secs(127)), (None, false));
        // Never triggers a 3rd time even after another 5 minutes.
        assert_eq!(trk.step(Some(&snap(vec![3340], 1100.0)), &cfg, t0 + Duration::from_secs(500)), (None, false));
    }
}
