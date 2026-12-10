//! Picks the moment a video's thumbnail is taken from: the most striking
//! game event of the video (best multikill, else a kill, an objective, an
//! assist), so the tile shows a fight rather than the opening frame.

use crate::db::GameEvent;
use crate::titles;

/// Seconds taken before the event: the kill is credited at the end of the
/// fight, the frame a moment earlier still shows the action.
const LEAD_SECS: f64 = 1.0;

/// How interesting an event is for a thumbnail; 0 = never used.
fn weight(e: &GameEvent) -> u8 {
    match e.kind.as_str() {
        "multikill" => 3 + titles::multikill_rank(&e.label),
        "kill" => 3,
        "objective" => 2,
        "assist" => 1,
        _ => 0,
    }
}

/// Offset in seconds of the best moment among `events` (offset from the
/// video start, event); the latest one wins a tie. `None` without any.
pub fn best_moment(events: &[(f64, GameEvent)]) -> Option<f64> {
    events
        .iter()
        .filter(|(_, e)| weight(e) > 0)
        .max_by(|a, b| weight(&a.1).cmp(&weight(&b.1)).then(a.0.total_cmp(&b.0)))
        .map(|(t, _)| *t)
}

/// Time to grab the thumbnail at: just before the best moment, else 3 s in
/// (mid-video for very short ones) to avoid a black opening frame.
pub fn thumb_time(duration: f64, events: &[(f64, GameEvent)]) -> f64 {
    match best_moment(events) {
        Some(t) => (t - LEAD_SECS).clamp(0.0, (duration - 0.5).max(0.0)),
        None => (duration / 2.0).min(3.0),
    }
}

/// Events of the video starting at `start_ms` and lasting `duration`
/// seconds, as (offset in seconds, event), from every recorded event.
pub fn video_events(all: &[GameEvent], start_ms: f64, duration: f64) -> Vec<(f64, GameEvent)> {
    let end = start_ms + duration * 1000.0;
    all.iter()
        .filter(|e| !titles::is_meta(&e.kind) && e.ts >= start_ms && e.ts <= end)
        .map(|e| (((e.ts - start_ms) / 1000.0).max(0.0), e.clone()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(t: f64, kind: &str, label: &str) -> (f64, GameEvent) {
        (t, GameEvent { ts: 0.0, kind: kind.into(), label: label.into() })
    }

    #[test]
    fn multikill_beats_kills() {
        let e = [ev(100.0, "kill", "Kill · Lux"), ev(400.0, "multikill", "Triple kill"), ev(900.0, "kill", "Kill · Zed")];
        assert_eq!(best_moment(&e), Some(400.0));
    }

    #[test]
    fn best_streak_wins() {
        let e = [ev(400.0, "multikill", "Penta kill"), ev(500.0, "multikill", "Double kill"), ev(50.0, "multikill", "First blood")];
        assert_eq!(best_moment(&e), Some(400.0));
    }

    #[test]
    fn latest_kill_on_tie() {
        let e = [ev(100.0, "kill", "a"), ev(300.0, "kill", "b"), ev(200.0, "death", "c")];
        assert_eq!(best_moment(&e), Some(300.0));
    }

    #[test]
    fn deaths_alone_are_ignored() {
        assert_eq!(best_moment(&[ev(100.0, "death", "d")]), None);
        assert_eq!(thumb_time(60.0, &[ev(100.0, "death", "d")]), 3.0);
    }

    #[test]
    fn frame_is_taken_before_and_inside() {
        assert_eq!(thumb_time(600.0, &[ev(120.0, "kill", "k")]), 119.0);
        assert_eq!(thumb_time(600.0, &[ev(0.3, "kill", "k")]), 0.0);
        assert_eq!(thumb_time(10.0, &[ev(11.0, "kill", "k")]), 9.5);
    }

    #[test]
    fn short_video_without_events() {
        assert_eq!(thumb_time(4.0, &[]), 2.0);
    }
}
