//! Match history analysis: per-game and aggregated stats, the player score,
//! jungle profile, team analysis, "recently played with" and premade
//! inference.
//!
//! Everything here is a pure function of [`Game`]s and [`Timeline`]s, so it
//! runs anywhere (UI thread for small inputs, workers for big ones) and is
//! unit tested below. The formulas, thresholds and quirks follow League
//! Akari's analysis exactly unless a comment says otherwise; the score is
//! Akari's "Akari score", shown as "score" in Lookout's UI.
//!
//! Entry points:
//! - [`analyze_games`]: aggregate analysis of one player over a history.
//! - [`analyze_game`]: one game for one player.
//! - [`analyze_team`]: team-level numbers from several players' analyses.
//! - [`relationships`]: players met in a history (allies / opponents).
//! - [`premade_matches`], [`infer_premades`], [`merge_premade_groups`]:
//!   premade detection from the loaded histories.
//! - [`jungle_preference`]: lane preference of a jungler.
//!
//! Ported from League Akari (MIT): `shared/data-adapter/analysis/**`,
//! `shared/data-adapter/utils.ts`, `shared/utils/team-up-calc.ts`,
//! `renderer-shared/components/jungle-pathing-analysis/preference.ts`.

// Shared API: parts are only used by the ongoing game page (built separately).
#![allow(dead_code)]

use super::history::{Game, Outcome, Participant, Point, Timeline, EMPTY_PUUID, FLASH, SMITE};
use crate::i18n::{tr, trk};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

// ---------------------------------------------------------------- Constants

/// Minutes of the game the jungle analysis looks at.
pub const ANALYSIS_MINUTES: usize = 14;
/// Frame used for the first-clear camp (1 = position at 1:00).
pub const FIRST_CLEAR_FRAME: usize = 1;
/// Weight of a takedown participation in the zone weights (a minute frame counts 1).
pub const KILL_WEIGHT: f64 = 5.0;
/// Early-death window for "deaths with the enemy jungler involved" (ms).
pub const EARLY_JUNGLE_INVOLVEMENT_LIMIT_MS: i64 = 15 * 60 * 1000;
/// Active session: the latest game must have ended less than this ago (ms).
pub const ACTIVE_SESSION_LATEST_WINDOW_MS: i64 = 4 * 60 * 60 * 1000;
/// Active session: largest gap between two consecutive games (ms).
pub const ACTIVE_SESSION_GAP_MS: i64 = 8 * 60 * 60 * 1000;

/// Score: KDA above which the KDA component starts counting.
pub const SCORE_KDA_BASELINE: f64 = 2.0;
/// Score: KDA component weight.
pub const SCORE_KDA_WEIGHT: f64 = 3.0 / 7.0;
/// Score: KDA component maximum.
pub const SCORE_KDA_MAX: f64 = 1.0;
/// Score: win rate where the win-rate component starts.
pub const SCORE_WIN_RATE_BASELINE: f64 = 0.5;
/// Score: win-rate component maximum.
pub const SCORE_WIN_RATE_WEIGHT: f64 = 1.0;
/// Score: damage component maximum.
pub const SCORE_DAMAGE_WEIGHT: f64 = 3.0;
/// Score: damage-taken component maximum.
pub const SCORE_DAMAGE_TAKEN_WEIGHT: f64 = 2.0;
/// Score: healing ratio (to the team's average damage taken) where healing starts counting.
pub const SCORE_HEALING_MIN_RATIO: f64 = 0.2;
/// Score: healing ratio for the full healing score in a team.
pub const SCORE_HEALING_FULL_RATIO: f64 = 1.4;
/// Score: healing ratio for the full healing score when alone in the team.
pub const SCORE_HEALING_SOLO_FULL_RATIO: f64 = 1.0;
/// Score: healing component maximum.
pub const SCORE_HEALING_MAX: f64 = 2.0;
/// Score: CS per minute for the full CS score.
pub const SCORE_CS_FULL_PER_MINUTE: f64 = 10.0;
/// Score: CS per minute where the CS component starts.
pub const SCORE_CS_MIN_PER_MINUTE: f64 = 5.0;
/// Score: CS component maximum.
pub const SCORE_CS_MAX: f64 = 2.0;
/// Score: gold component maximum.
pub const SCORE_GOLD_WEIGHT: f64 = 2.0;
/// Score: kill participation where the participation component starts.
pub const SCORE_PARTICIPATION_MIN: f64 = 0.3;
/// Score: participation component maximum.
pub const SCORE_PARTICIPATION_WEIGHT: f64 = 2.0;
/// Score: expected-contribution ratio for full damage / damage taken / vision scores.
pub const SCORE_STANDARD_FULL_RATIO: f64 = 2.0;
/// Score: expected-contribution ratio where those components start.
pub const SCORE_EXPECTED_BASELINE: f64 = 1.0;
/// Score: expected-contribution ratio for the full gold score.
pub const SCORE_GOLD_FULL_RATIO: f64 = 1.5;
/// Score: vision component maximum.
pub const SCORE_VISION_MAX: f64 = 2.0;
/// Maximum total score (17).
pub const SCORE_MAX: f64 = SCORE_KDA_MAX
    + SCORE_WIN_RATE_WEIGHT
    + SCORE_DAMAGE_WEIGHT
    + SCORE_DAMAGE_TAKEN_WEIGHT
    + SCORE_HEALING_MAX
    + SCORE_CS_MAX
    + SCORE_GOLD_WEIGHT
    + SCORE_PARTICIPATION_WEIGHT
    + SCORE_VISION_MAX;
/// Aggregate score for the "Outstanding" flag...
pub const OUTSTANDING_THRESHOLD: f64 = 6.5;
/// ...over at least this many games.
pub const OUTSTANDING_MIN_COUNT: usize = 5;
/// Aggregate score for the "Extraordinary" flag...
pub const EXTRAORDINARY_THRESHOLD: f64 = 8.0;
/// ...over at least this many games.
pub const EXTRAORDINARY_MIN_COUNT: usize = 8;

/// Jungle camp kinds used for the first clear.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Camp {
    Blue,
    Wolves,
    Red,
    Raptors,
}

/// Side of the map (blue = team 100 = bottom-left).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Side {
    Blue,
    Red,
}

/// Lane / map third.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Lane {
    Top,
    Mid,
    Bot,
}

/// Camp coordinates on Summoner's Rift.
const CAMPS: [(f64, f64, Camp, Side); 8] = [
    (3830.0, 7880.0, Camp::Blue, Side::Blue),
    (3800.0, 6440.0, Camp::Wolves, Side::Blue),
    (7760.0, 4010.0, Camp::Red, Side::Blue),
    (6970.0, 5460.0, Camp::Raptors, Side::Blue),
    (10990.0, 7000.0, Camp::Blue, Side::Red),
    (11020.0, 8440.0, Camp::Wolves, Side::Red),
    (7060.0, 10870.0, Camp::Red, Side::Red),
    (7850.0, 9420.0, Camp::Raptors, Side::Red),
];

// ---------------------------------------------------------------- Math helpers

/// `x || 1`: zero (or NaN) becomes 1, to divide safely.
pub fn no_zero(x: f64) -> f64 {
    if x == 0.0 || x.is_nan() {
        1.0
    } else {
        x
    }
}

/// Coefficient of variation (population std / mean); -1 when empty or
/// when the mean is 0 (Akari's convention).
pub fn coefficient_of_variation(v: &[f64]) -> f64 {
    if v.is_empty() {
        return -1.0;
    }
    let mean = v.iter().sum::<f64>() / v.len() as f64;
    if mean == 0.0 {
        return -1.0;
    }
    let var = v.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / v.len() as f64;
    var.sqrt() / mean
}

/// Min-max standardisation to [0, 1]; all zeros when every value is equal.
pub fn standardize(v: &[f64]) -> Vec<f64> {
    if v.is_empty() {
        return Vec::new();
    }
    let min = v.iter().copied().fold(f64::INFINITY, f64::min);
    let max = v.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let range = max - min;
    if range == 0.0 {
        return vec![0.0; v.len()];
    }
    v.iter().map(|x| (x - min) / range).collect()
}

/// Linear-interpolated percentile `p` (0..=1) of sorted values.
fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = p * (sorted.len() - 1) as f64;
    let lower = idx.floor() as usize;
    let frac = idx - lower as f64;
    if lower == sorted.len() - 1 {
        return sorted[lower];
    }
    sorted[lower] + frac * (sorted[lower + 1] - sorted[lower])
}

/// IQR outlier bounds `(below, above)`: values below the first bound or
/// above the second are outliers (`q1 - t·iqr`, `q3 + t·iqr`). The ongoing
/// game colours a KDA with `t = 0.65` when at least 5 players are analysed.
pub fn iqr_bounds(values: &[f64], threshold: f64) -> (f64, f64) {
    let mut s = values.to_vec();
    s.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let (q1, q3) = (percentile(&s, 0.25), percentile(&s, 0.75));
    let iqr = q3 - q1;
    (q1 - threshold * iqr, q3 + threshold * iqr)
}

fn avg_or(v: &[f64], empty: f64) -> f64 {
    if v.is_empty() {
        empty
    } else {
        v.iter().sum::<f64>() / v.len() as f64
    }
}

fn avg_or_none(v: &[f64]) -> Option<f64> {
    (!v.is_empty()).then(|| v.iter().sum::<f64>() / v.len() as f64)
}

/// Average only when every value is present (SGP-only stats).
fn avg_if_all(v: &[Option<f64>]) -> Option<f64> {
    if v.is_empty() || v.iter().any(Option::is_none) {
        return None;
    }
    Some(v.iter().flatten().sum::<f64>() / v.len() as f64)
}

fn clamp(v: f64, min: f64, max: f64) -> f64 {
    v.min(max).max(min)
}

/// `(clamp(v) - min) / (max - min) · max_score`.
pub fn linear(v: f64, min: f64, max: f64, max_score: f64) -> f64 {
    (clamp(v, min, max) - min) / (max - min) * max_score
}

// ---------------------------------------------------------------- Scoring

/// KDA component: `clamp(sqrt(max(kda - 2, 0)) · 3/7, 0, 1)`.
pub fn score_kda(kda: f64) -> f64 {
    clamp((kda - SCORE_KDA_BASELINE).max(0.0).sqrt() * SCORE_KDA_WEIGHT, 0.0, SCORE_KDA_MAX)
}

/// Win-rate component: `linear(wr, 0.5, 1, 1)`.
pub fn score_win_rate(wr: f64) -> f64 {
    linear(wr, SCORE_WIN_RATE_BASELINE, 1.0, SCORE_WIN_RATE_WEIGHT)
}

/// Expected-contribution component: `linear(ratio, 1, full, max)`.
pub fn score_expected(ratio: f64, full: f64, max: f64) -> f64 {
    linear(ratio, SCORE_EXPECTED_BASELINE, full, max)
}

/// Healing component: `linear(ratio, 0.2, 1.4 (1.0 alone), 2)`.
pub fn score_healing(ratio: f64, team_size: usize) -> f64 {
    let full = if team_size == 1 { SCORE_HEALING_SOLO_FULL_RATIO } else { SCORE_HEALING_FULL_RATIO };
    linear(ratio, SCORE_HEALING_MIN_RATIO, full, SCORE_HEALING_MAX)
}

/// CS component: `linear(cs/min, 5, 10, 2)`.
pub fn score_cs(cs_per_minute: f64) -> f64 {
    linear(cs_per_minute, SCORE_CS_MIN_PER_MINUTE, SCORE_CS_FULL_PER_MINUTE, SCORE_CS_MAX)
}

/// Participation component: `linear(kp, 0.3, 1, 2)`.
pub fn score_participation(kp: f64) -> f64 {
    linear(kp, SCORE_PARTICIPATION_MIN, 1.0, SCORE_PARTICIPATION_WEIGHT)
}

/// Player score ("Akari score") and its breakdown. Maximum 17.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Score {
    pub kda: f64,
    pub win_rate: f64,
    pub damage: f64,
    pub damage_taken: f64,
    pub healing: f64,
    pub cs: f64,
    pub gold: f64,
    pub participation: f64,
    pub vision: f64,
    pub total: f64,
    /// Always [`SCORE_MAX`].
    pub max: f64,
    /// Aggregate total ≥ 6.5 over ≥ 5 games.
    pub outstanding: bool,
    /// Aggregate total ≥ 8 over ≥ 8 games.
    pub extraordinary: bool,
}

impl Score {
    fn with_total(mut self) -> Score {
        self.total = self.kda + self.win_rate + self.damage + self.damage_taken + self.healing + self.cs + self.gold + self.participation + self.vision;
        self.max = SCORE_MAX;
        self
    }

    /// Components with their label (English: the UI passes it to `tr`) and
    /// maximum, for breakdown popups.
    pub fn breakdown(&self) -> [(&'static str, f64, f64); 9] {
        [
            ("KDA", self.kda, SCORE_KDA_MAX),
            (trk("Win rate"), self.win_rate, SCORE_WIN_RATE_WEIGHT),
            (trk("Damage"), self.damage, SCORE_DAMAGE_WEIGHT),
            (trk("Damage taken"), self.damage_taken, SCORE_DAMAGE_TAKEN_WEIGHT),
            (trk("Healing"), self.healing, SCORE_HEALING_MAX),
            ("CS", self.cs, SCORE_CS_MAX),
            (trk("Gold"), self.gold, SCORE_GOLD_WEIGHT),
            (trk("Participation"), self.participation, SCORE_PARTICIPATION_WEIGHT),
            (trk("Vision"), self.vision, SCORE_VISION_MAX),
        ]
    }
}

/// Score of one game.
pub fn single_score(s: &GameSummary) -> Score {
    Score {
        kda: score_kda(s.kda),
        win_rate: score_win_rate(if s.win { 1.0 } else { 0.0 }),
        damage: score_expected(s.champion_damage_ratio_to_expected, SCORE_STANDARD_FULL_RATIO, SCORE_DAMAGE_WEIGHT),
        damage_taken: score_expected(s.damage_taken_ratio_to_expected, SCORE_STANDARD_FULL_RATIO, SCORE_DAMAGE_TAKEN_WEIGHT),
        healing: score_healing(s.healing_ratio_to_team_avg_damage_taken, s.team_size),
        cs: score_cs(s.cs_per_minute),
        gold: score_expected(s.gold_ratio_to_expected, SCORE_GOLD_FULL_RATIO, SCORE_GOLD_WEIGHT),
        participation: score_participation(s.kill_participation),
        vision: score_expected(s.vision_ratio_to_expected, SCORE_STANDARD_FULL_RATIO, SCORE_VISION_MAX),
        ..Default::default()
    }
    .with_total()
}

/// Aggregate score: KDA from the average KDA, win rate from the aggregate
/// win rate, every other component the average of per-game components.
pub fn aggregate_score(count: usize, summary: &AggregateSummary, games: &[&GameSummary]) -> Score {
    let avg = |f: &dyn Fn(&GameSummary) -> f64| avg_or(&games.iter().map(|g| f(g)).collect::<Vec<_>>(), 0.0);
    let mut s = Score {
        kda: score_kda(summary.avg_kda),
        win_rate: score_win_rate(summary.win_rate),
        damage: avg(&|g| score_expected(g.champion_damage_ratio_to_expected, SCORE_STANDARD_FULL_RATIO, SCORE_DAMAGE_WEIGHT)),
        damage_taken: avg(&|g| score_expected(g.damage_taken_ratio_to_expected, SCORE_STANDARD_FULL_RATIO, SCORE_DAMAGE_TAKEN_WEIGHT)),
        healing: avg(&|g| score_healing(g.healing_ratio_to_team_avg_damage_taken, g.team_size)),
        cs: avg(&|g| score_cs(g.cs_per_minute)),
        gold: avg(&|g| score_expected(g.gold_ratio_to_expected, SCORE_GOLD_FULL_RATIO, SCORE_GOLD_WEIGHT)),
        participation: avg(&|g| score_participation(g.kill_participation)),
        vision: avg(&|g| score_expected(g.vision_ratio_to_expected, SCORE_STANDARD_FULL_RATIO, SCORE_VISION_MAX)),
        ..Default::default()
    }
    .with_total();
    s.outstanding = s.total >= OUTSTANDING_THRESHOLD && count >= OUTSTANDING_MIN_COUNT;
    s.extraordinary = s.total >= EXTRAORDINARY_THRESHOLD && count >= EXTRAORDINARY_MIN_COUNT;
    s
}

// ---------------------------------------------------------------- Single game

/// Per-game summary numbers of one player (§6.2).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct GameSummary {
    pub champion_damage_ratio_to_team_max: f64,
    /// `dmg / teamDmg / (1 / teamSize)` (0 when alone).
    pub champion_damage_ratio_to_expected: f64,
    pub champion_damage_ratio_to_max: f64,
    pub champion_damage_percentage_of_team: f64,
    pub champion_damage_per_minute: f64,
    pub damage_taken_ratio_to_team_max: f64,
    pub damage_taken_ratio_to_expected: f64,
    pub damage_taken_ratio_to_max: f64,
    pub damage_taken_percentage_of_team: f64,
    /// Healing / average damage taken of the team.
    pub healing_ratio_to_team_avg_damage_taken: f64,
    pub team_size: usize,
    pub gold_ratio_to_team_max: f64,
    pub gold_ratio_to_expected: f64,
    pub gold_ratio_to_max: f64,
    pub gold_percentage_of_team: f64,
    pub cs_ratio_to_team_max: f64,
    pub cs_ratio_to_max: f64,
    pub cs_percentage_of_team: f64,
    pub cs_per_minute: f64,
    pub tower_damage_ratio_to_team_max: f64,
    pub tower_damage_ratio_to_max: f64,
    pub tower_damage_percentage_of_team: f64,
    pub vision_percentage_of_team: f64,
    pub vision_ratio_to_expected: f64,
    /// SGP only.
    pub shielding_ratio_to_team_max: Option<f64>,
    /// SGP only.
    pub shielding_ratio_to_max: Option<f64>,
    /// SGP only.
    pub shielding_percentage_of_team: Option<f64>,
    /// `(K / teamKills) / (dmg / teamDmg)`; 1 when the team has no kills or no damage.
    pub kill_damage_efficiency: f64,
    pub kda: f64,
    pub win: bool,
    pub kill_participation: f64,
    /// Champion damage / gold.
    pub damage_gold_efficiency: f64,
}

/// Computes [`GameSummary`] of `me` in `game`.
pub fn game_summary(game: &Game, me: &Participant) -> GameSummary {
    let team: Vec<&Participant> = game.participants.iter().filter(|p| p.team_key == me.team_key).collect();
    let all: Vec<&Participant> = game.participants.iter().collect();
    let n = team.len();
    let expected = |v: f64, total: f64| if n <= 1 { 0.0 } else { v / no_zero(total) / (1.0 / n as f64) };
    let max = |ps: &[&Participant], f: &dyn Fn(&Participant) -> f64| ps.iter().map(|p| f(p)).fold(f64::NEG_INFINITY, f64::max);
    let sum = |ps: &[&Participant], f: &dyn Fn(&Participant) -> f64| ps.iter().map(|p| f(p)).sum::<f64>();
    let dmg = |p: &Participant| p.damage_to_champions as f64;
    let taken = |p: &Participant| p.damage_taken as f64;
    let gold = |p: &Participant| p.gold_earned as f64;
    let cs = |p: &Participant| p.cs as f64;
    let tower = |p: &Participant| p.damage_to_towers as f64;
    let vision = |p: &Participant| p.vision_score as f64;
    let shield = |p: &Participant| p.shielded_on_teammates.unwrap_or(0) as f64;

    let team_dmg = sum(&team, &dmg);
    let team_taken = sum(&team, &taken);
    let team_gold = sum(&team, &gold);
    let team_kills = sum(&team, &|p| p.kills as f64);
    // Akari divides by the raw duration; a 0-second record would give
    // infinity, so the minutes are guarded like every other divisor.
    let minutes = no_zero(game.duration_s as f64 / 60.0);
    let shield_of_me = me.shielded_on_teammates.map(|x| x as f64);

    GameSummary {
        champion_damage_ratio_to_team_max: dmg(me) / no_zero(max(&team, &dmg)),
        champion_damage_ratio_to_expected: expected(dmg(me), team_dmg),
        champion_damage_ratio_to_max: dmg(me) / no_zero(max(&all, &dmg)),
        champion_damage_percentage_of_team: dmg(me) / no_zero(team_dmg),
        champion_damage_per_minute: dmg(me) / minutes,
        damage_taken_ratio_to_team_max: taken(me) / no_zero(max(&team, &taken)),
        damage_taken_ratio_to_expected: expected(taken(me), team_taken),
        damage_taken_ratio_to_max: taken(me) / no_zero(max(&all, &taken)),
        damage_taken_percentage_of_team: taken(me) / no_zero(team_taken),
        healing_ratio_to_team_avg_damage_taken: me.heal as f64 / no_zero(team_taken / no_zero(n as f64)),
        team_size: n,
        gold_ratio_to_team_max: gold(me) / no_zero(max(&team, &gold)),
        gold_ratio_to_expected: expected(gold(me), team_gold),
        gold_ratio_to_max: gold(me) / no_zero(max(&all, &gold)),
        gold_percentage_of_team: gold(me) / no_zero(team_gold),
        cs_ratio_to_team_max: cs(me) / no_zero(max(&team, &cs)),
        cs_ratio_to_max: cs(me) / no_zero(max(&all, &cs)),
        cs_percentage_of_team: cs(me) / no_zero(sum(&team, &cs)),
        cs_per_minute: cs(me) / minutes,
        tower_damage_ratio_to_team_max: tower(me) / no_zero(max(&team, &tower)),
        tower_damage_ratio_to_max: tower(me) / no_zero(max(&all, &tower)),
        tower_damage_percentage_of_team: tower(me) / no_zero(sum(&team, &tower)),
        vision_percentage_of_team: vision(me) / no_zero(sum(&team, &vision)),
        vision_ratio_to_expected: expected(vision(me), sum(&team, &vision)),
        shielding_ratio_to_team_max: shield_of_me.map(|v| v / no_zero(max(&team, &shield))),
        shielding_ratio_to_max: shield_of_me.map(|v| v / no_zero(max(&all, &shield))),
        shielding_percentage_of_team: shield_of_me.map(|v| v / no_zero(sum(&team, &shield))),
        kill_damage_efficiency: if team_kills == 0.0 || team_dmg == 0.0 {
            1.0
        } else {
            me.kills as f64 / team_kills / (dmg(me) / no_zero(team_dmg))
        },
        kda: me.kda,
        win: me.outcome == Outcome::Win,
        kill_participation: (me.kills + me.assists) as f64 / no_zero(team_kills),
        damage_gold_efficiency: dmg(me) / no_zero(gold(me)),
    }
}

/// Team objectives of one game, from the timeline.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Objectives {
    /// The player's team took the first dragon (`None`: no dragon at all).
    pub got_first_dragon: Option<bool>,
    pub dragons: u32,
    /// Dragons the player killed alone (no assist).
    pub solo_dragons: u32,
    /// Time of the team's first dragon, seconds.
    pub first_dragon_time: Option<f64>,
    pub voidgrubs: u32,
    pub first_voidgrub_time: Option<f64>,
    pub heralds: u32,
    pub first_herald_time: Option<f64>,
    pub barons: u32,
    pub first_baron_time: Option<f64>,
}

/// Map point tagged with its lane.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LanePoint {
    pub x: f64,
    pub y: f64,
    pub lane: Lane,
    /// Minute of the frame (0 for takedown points).
    pub minute: usize,
}

/// Jungle analysis of one game (jungler on Summoner's Rift only).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct JungleGame {
    /// Zone weights over the first 14 minutes (1 per minute frame + 5 per takedown).
    pub top_weight: f64,
    pub mid_weight: f64,
    pub bot_weight: f64,
    pub total_weight: f64,
    pub top_ganks: u32,
    pub mid_ganks: u32,
    pub bot_ganks: u32,
    /// Camp nearest the player at 1:00 and its side.
    pub start_camp: Option<(Camp, Side)>,
    pub level3_gank: bool,
    pub level4_gank: bool,
    pub level3_kill_positions: Vec<LanePoint>,
    pub level4_kill_positions: Vec<LanePoint>,
    pub gank_positions: Vec<LanePoint>,
    pub minute_positions: Vec<LanePoint>,
}

/// Analysis that needs the timeline.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct GameDetails {
    pub objectives: Objectives,
    /// Deaths before 15:00 with the enemy jungler as killer or assister
    /// (Summoner's Rift matchmade classic games, non-junglers only).
    pub early_deaths_with_enemy_jungler: Option<u32>,
    pub jungle: Option<JungleGame>,
}

/// Analysis of one game for one player.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct GameAnalysis {
    pub game_id: i64,
    pub summary: GameSummary,
    pub details: Option<GameDetails>,
    pub score: Score,
}

/// Classifies any point into a map third (top / mid / bot).
pub fn map_zone(p: Point) -> Lane {
    let (x, y) = (p.x, p.y);
    if x < 5000.0 && y > 9000.0 {
        return Lane::Top;
    }
    if x > 9000.0 && y < 5000.0 {
        return Lane::Bot;
    }
    if (y - x).abs() <= 3500.0 {
        return Lane::Mid;
    }
    if y > x {
        Lane::Top
    } else {
        Lane::Bot
    }
}

/// Stricter lane classification for ganks (`None` off the lanes).
pub fn gank_lane(p: Point) -> Option<Lane> {
    let (x, y) = (p.x, p.y);
    if x < 5000.0 && y > 9000.0 {
        return Some(Lane::Top);
    }
    if x > 9000.0 && y < 5000.0 {
        return Some(Lane::Bot);
    }
    let mid = (x + y) / 2.0;
    ((y - x).abs() < 4000.0 && mid > 3000.0 && mid < 12000.0).then_some(Lane::Mid)
}

/// Nearest jungle camp to a point.
pub fn start_camp(p: Point) -> (Camp, Side) {
    let mut best = (f64::INFINITY, Camp::Blue, Side::Blue);
    for (cx, cy, camp, side) in CAMPS {
        let d = (p.x - cx).powi(2) + (p.y - cy).powi(2);
        if d < best.0 {
            best = (d, camp, side);
        }
    }
    (best.1, best.2)
}

/// Jungler: JUNGLE position or Smite.
pub fn is_jungler(p: &Participant) -> bool {
    p.position.as_deref() == Some("JUNGLE") || p.spells.contains(&SMITE)
}

/// Enemy junglers of `me` (by position, then by Smite).
fn enemy_junglers(me: &Participant, game: &Game) -> Vec<i64> {
    let enemies: Vec<&Participant> = game.participants.iter().filter(|p| p.team_id != me.team_id).collect();
    let by_pos: Vec<i64> = enemies.iter().filter(|p| p.position.as_deref() == Some("JUNGLE")).map(|p| p.participant_id).collect();
    if !by_pos.is_empty() {
        return by_pos;
    }
    enemies.iter().filter(|p| p.spells.contains(&SMITE)).map(|p| p.participant_id).collect()
}

/// Objectives of `me`'s team from a timeline.
pub fn objectives(tl: &Timeline, me: &Participant) -> Objectives {
    let mut o = Objectives::default();
    let mut first_dragon_team = None;
    for e in tl.frames.iter().flat_map(|f| &f.events) {
        if e.kind != "ELITE_MONSTER_KILL" {
            continue;
        }
        // Without an explicit team, participants 1-5 are team 100.
        let team = e.killer_team_id.unwrap_or(if (1..=5).contains(&e.killer_id) { 100 } else { 200 });
        let ours = team == me.team_id;
        let t = e.timestamp_ms as f64 / 1000.0;
        match e.monster_type.as_str() {
            "DRAGON" => {
                first_dragon_team.get_or_insert(team);
                if ours {
                    o.dragons += 1;
                    if e.killer_id == me.participant_id && e.assisting_ids.is_empty() {
                        o.solo_dragons += 1;
                    }
                    o.first_dragon_time.get_or_insert(t);
                }
            }
            "HORDE" if ours => {
                o.voidgrubs += 1;
                o.first_voidgrub_time.get_or_insert(t);
            }
            "RIFTHERALD" if ours => {
                o.heralds += 1;
                o.first_herald_time.get_or_insert(t);
            }
            "BARON_NASHOR" if ours => {
                o.barons += 1;
                o.first_baron_time.get_or_insert(t);
            }
            _ => {}
        }
    }
    o.got_first_dragon = first_dragon_team.map(|t| t == me.team_id);
    o
}

/// Early deaths with the enemy jungler involved (see [`GameDetails`]).
pub fn early_deaths_with_enemy_jungler(tl: &Timeline, game: &Game, me: &Participant) -> Option<u32> {
    if game.map_id != 11 || game.mode != "CLASSIC" || game.game_type != "MATCHED_GAME" || is_jungler(me) {
        return None;
    }
    let junglers: HashSet<i64> = enemy_junglers(me, game).into_iter().collect();
    if junglers.is_empty() {
        return None;
    }
    let count = tl
        .frames
        .iter()
        .flat_map(|f| &f.events)
        .filter(|e| e.kind == "CHAMPION_KILL" && e.timestamp_ms <= EARLY_JUNGLE_INVOLVEMENT_LIMIT_MS && e.victim_id == me.participant_id)
        .filter(|e| junglers.contains(&e.killer_id) || e.assisting_ids.iter().any(|a| junglers.contains(a)))
        .count();
    Some(count as u32)
}

/// Jungle analysis of one game (§6.6).
pub fn jungle_game(tl: &Timeline, me: &Participant) -> JungleGame {
    let id = me.participant_id;
    let frames = &tl.frames;
    let mut j = JungleGame::default();
    let mut total_frames = 0.0;
    let (mut top, mut mid, mut bot) = (0.0, 0.0, 0.0);
    for (i, fr) in frames.iter().enumerate().take(ANALYSIS_MINUTES + 1).skip(1) {
        let Some(pos) = fr.participants.get(&id).and_then(|pf| pf.position) else { continue };
        total_frames += 1.0;
        let zone = map_zone(pos);
        j.minute_positions.push(LanePoint { x: pos.x, y: pos.y, lane: zone, minute: i });
        match zone {
            Lane::Top => top += 1.0,
            Lane::Mid => mid += 1.0,
            Lane::Bot => bot += 1.0,
        }
    }
    let takedowns = || {
        frames
            .iter()
            .flat_map(|f| &f.events)
            .filter(move |e| e.kind == "CHAMPION_KILL" && (e.killer_id == id || e.assisting_ids.contains(&id)))
    };
    let limit = ANALYSIS_MINUTES as i64 * 60 * 1000;
    let (mut k_total, mut k_top, mut k_mid, mut k_bot) = (0.0, 0.0, 0.0, 0.0);
    for e in takedowns().filter(|e| e.timestamp_ms <= limit) {
        let pos = e.position.unwrap_or_default();
        k_total += KILL_WEIGHT;
        match map_zone(pos) {
            Lane::Top => k_top += KILL_WEIGHT,
            Lane::Mid => k_mid += KILL_WEIGHT,
            Lane::Bot => k_bot += KILL_WEIGHT,
        }
        if let Some(lane) = gank_lane(pos) {
            match lane {
                Lane::Top => j.top_ganks += 1,
                Lane::Mid => j.mid_ganks += 1,
                Lane::Bot => j.bot_ganks += 1,
            }
            j.gank_positions.push(LanePoint { x: pos.x, y: pos.y, lane, minute: 0 });
        }
    }
    if frames.len() > FIRST_CLEAR_FRAME {
        if let Some(pos) = frames[FIRST_CLEAR_FRAME].participants.get(&id).and_then(|pf| pf.position) {
            j.start_camp = Some(start_camp(pos));
        }
    }
    for e in takedowns().filter(|e| e.timestamp_ms <= 240_000) {
        let pos = e.position.unwrap_or_default();
        let pt = LanePoint { x: pos.x, y: pos.y, lane: gank_lane(pos).unwrap_or_else(|| map_zone(pos)), minute: 0 };
        if e.timestamp_ms <= 180_000 {
            j.level3_kill_positions.push(pt);
        } else {
            j.level4_kill_positions.push(pt);
        }
    }
    if frames.len() > 3 {
        if let Some(pf3) = frames[3].participants.get(&id) {
            let cs3 = pf3.minions_killed + pf3.jungle_minions_killed;
            // Detailed (SGP) frames carry cumulative champion damage; the
            // client's frames do not, so a takedown by 3:00 stands in for it.
            let dmg3 = pf3.damage_to_champions.unwrap_or(0.0);
            let has_dmg3 = match pf3.damage_to_champions {
                Some(d) => d > 0.0,
                None => !j.level3_kill_positions.is_empty(),
            };
            if (12..20).contains(&cs3) && pf3.level == 3 && has_dmg3 {
                j.level3_gank = true;
            }
            if frames.len() > 4 {
                if let Some(pf4) = frames[4].participants.get(&id) {
                    let has_dmg4 = match pf4.damage_to_champions {
                        Some(d) => d > dmg3 || !j.level4_kill_positions.is_empty(),
                        None => !j.level4_kill_positions.is_empty(),
                    };
                    j.level4_gank = has_dmg4;
                }
            }
        }
    }
    j.top_weight = top + k_top;
    j.mid_weight = mid + k_mid;
    j.bot_weight = bot + k_bot;
    j.total_weight = total_frames + k_total;
    j
}

/// Timeline analysis of one game for `me`.
pub fn game_details(tl: &Timeline, game: &Game, me: &Participant) -> GameDetails {
    GameDetails {
        objectives: objectives(tl, me),
        early_deaths_with_enemy_jungler: early_deaths_with_enemy_jungler(tl, game, me),
        jungle: (game.map_id == 11 && is_jungler(me)).then(|| jungle_game(tl, me)),
    }
}

/// Analysis of one game for `puuid` (`None` when they did not play it).
pub fn analyze_game(game: &Game, timeline: Option<&Timeline>, puuid: &str) -> Option<GameAnalysis> {
    let me = game.participant(puuid)?;
    let summary = game_summary(game, me);
    Some(GameAnalysis {
        game_id: game.id,
        score: single_score(&summary),
        details: timeline.map(|t| game_details(t, game, me)),
        summary,
    })
}

// ---------------------------------------------------------------- Aggregates

/// Averages and totals over the analysed games (§6.3).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AggregateSummary {
    pub avg_champion_damage_ratio_to_team_max: f64,
    pub avg_champion_damage_ratio_to_max: f64,
    pub avg_champion_damage_percentage_of_team: f64,
    pub avg_champion_damage_per_minute: f64,
    pub avg_damage_taken_ratio_to_team_max: f64,
    pub avg_damage_taken_ratio_to_max: f64,
    pub avg_damage_taken_percentage_of_team: f64,
    pub avg_gold_ratio_to_team_max: f64,
    pub avg_gold_ratio_to_max: f64,
    pub avg_gold_percentage_of_team: f64,
    pub avg_cs_ratio_to_team_max: f64,
    pub avg_cs_ratio_to_max: f64,
    pub avg_cs_percentage_of_team: f64,
    pub avg_cs_per_minute: f64,
    pub avg_tower_damage_ratio_to_team_max: f64,
    pub avg_tower_damage_ratio_to_max: f64,
    pub avg_tower_damage_percentage_of_team: f64,
    pub avg_vision_score: f64,
    pub avg_vision_percentage_of_team: f64,
    pub avg_damage_gold_efficiency: f64,
    pub avg_kill_participation: f64,
    /// 1 when there are no games.
    pub avg_kill_damage_efficiency: f64,
    pub kills: i64,
    pub deaths: i64,
    pub assists: i64,
    /// `(ΣK + ΣA) / max(ΣD, 1)`.
    pub avg_kda: f64,
    /// Coefficient of variation of the per-game KDA.
    pub kda_cv: f64,
    pub win_rate: f64,
    /// SGP only (every game must have it).
    pub avg_solo_kills: Option<f64>,
    /// SGP only.
    pub avg_enemy_missing_pings: Option<f64>,
    /// SGP only.
    pub avg_pings: Option<f64>,
}

/// One analysed game with its context.
struct Prepared<'a> {
    game: &'a Game,
    me: &'a Participant,
    single: GameAnalysis,
}

fn aggregate_summary(games: &[&Prepared]) -> AggregateSummary {
    let s: Vec<&GameSummary> = games.iter().map(|g| &g.single.summary).collect();
    let avg = |f: &dyn Fn(&GameSummary) -> f64| avg_or(&s.iter().map(|x| f(x)).collect::<Vec<_>>(), 0.0);
    let kills: i64 = games.iter().map(|g| g.me.kills).sum();
    let deaths: i64 = games.iter().map(|g| g.me.deaths).sum();
    let assists: i64 = games.iter().map(|g| g.me.assists).sum();
    let wins = games.iter().filter(|g| g.me.outcome == Outcome::Win).count();
    AggregateSummary {
        avg_champion_damage_ratio_to_team_max: avg(&|x| x.champion_damage_ratio_to_team_max),
        avg_champion_damage_ratio_to_max: avg(&|x| x.champion_damage_ratio_to_max),
        avg_champion_damage_percentage_of_team: avg(&|x| x.champion_damage_percentage_of_team),
        avg_champion_damage_per_minute: avg(&|x| x.champion_damage_per_minute),
        avg_damage_taken_ratio_to_team_max: avg(&|x| x.damage_taken_ratio_to_team_max),
        avg_damage_taken_ratio_to_max: avg(&|x| x.damage_taken_ratio_to_max),
        avg_damage_taken_percentage_of_team: avg(&|x| x.damage_taken_percentage_of_team),
        avg_gold_ratio_to_team_max: avg(&|x| x.gold_ratio_to_team_max),
        avg_gold_ratio_to_max: avg(&|x| x.gold_ratio_to_max),
        avg_gold_percentage_of_team: avg(&|x| x.gold_percentage_of_team),
        avg_cs_ratio_to_team_max: avg(&|x| x.cs_ratio_to_team_max),
        avg_cs_ratio_to_max: avg(&|x| x.cs_ratio_to_max),
        avg_cs_percentage_of_team: avg(&|x| x.cs_percentage_of_team),
        avg_cs_per_minute: avg(&|x| x.cs_per_minute),
        avg_tower_damage_ratio_to_team_max: avg(&|x| x.tower_damage_ratio_to_team_max),
        avg_tower_damage_ratio_to_max: avg(&|x| x.tower_damage_ratio_to_max),
        avg_tower_damage_percentage_of_team: avg(&|x| x.tower_damage_percentage_of_team),
        avg_vision_score: avg_or(&games.iter().map(|g| g.me.vision_score as f64).collect::<Vec<_>>(), 0.0),
        avg_vision_percentage_of_team: avg(&|x| x.vision_percentage_of_team),
        avg_damage_gold_efficiency: avg(&|x| x.damage_gold_efficiency),
        avg_kill_participation: avg(&|x| x.kill_participation),
        avg_kill_damage_efficiency: avg_or(&s.iter().map(|x| x.kill_damage_efficiency).collect::<Vec<_>>(), 1.0),
        kills,
        deaths,
        assists,
        avg_kda: (kills + assists) as f64 / no_zero(deaths as f64),
        kda_cv: coefficient_of_variation(&games.iter().map(|g| g.me.kda).collect::<Vec<_>>()),
        win_rate: wins as f64 / no_zero(games.len() as f64),
        avg_solo_kills: avg_if_all(&games.iter().map(|g| g.me.solo_kills.map(|x| x as f64)).collect::<Vec<_>>()),
        avg_enemy_missing_pings: avg_if_all(&games.iter().map(|g| g.me.pings.map(|p| p.enemy_missing as f64)).collect::<Vec<_>>()),
        avg_pings: avg_if_all(&games.iter().map(|g| g.me.pings.map(|p| p.total() as f64)).collect::<Vec<_>>()),
    }
}

/// Wins, losses, streaks and the active session (§6.4).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct WinLoss {
    pub count: usize,
    pub wins: usize,
    pub losses: usize,
    pub win_rate: f64,
    /// Wins in a row from the latest game.
    pub winning_streak: usize,
    /// Non-wins in a row from the latest game.
    pub losing_streak: usize,
    /// Wins of the current play session (latest game ended < 4 h ago,
    /// games at most 8 h apart).
    pub session_wins: usize,
    pub session_losses: usize,
}

/// Arena extras on top of [`WinLoss`].
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct CherryWinLoss {
    pub base: WinLoss,
    pub top1s: usize,
    /// Finishes in the winning half.
    pub top_half: usize,
    pub top1_rate: f64,
    pub top_half_rate: f64,
    pub avg_placement: f64,
}

/// Win/loss for all games, non-Arena games and Arena games.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct WinLossMap {
    pub all: WinLoss,
    pub normal: WinLoss,
    pub cherry: CherryWinLoss,
}

/// [`WinLoss`] of games sorted newest first.
fn win_loss(games: &[&Prepared], now_ms: i64) -> WinLoss {
    let count = games.len();
    if count == 0 {
        return WinLoss::default();
    }
    let mut w = WinLoss { count, ..Default::default() };
    for g in games {
        match g.me.outcome {
            Outcome::Win => w.wins += 1,
            Outcome::Loss => w.losses += 1,
            _ => {}
        }
    }
    for g in games {
        // Akari counts anything that is not a win as a loss for streaks.
        if g.me.outcome == Outcome::Win {
            if w.losing_streak > 0 {
                break;
            }
            w.winning_streak += 1;
        } else {
            if w.winning_streak > 0 {
                break;
            }
            w.losing_streak += 1;
        }
    }
    let latest = games[0];
    let mut last_end = latest.game.ended_ms();
    if now_ms - last_end < ACTIVE_SESSION_LATEST_WINDOW_MS {
        let tally = |w: &mut WinLoss, o: Outcome| match o {
            Outcome::Win => w.session_wins += 1,
            Outcome::Loss => w.session_losses += 1,
            _ => {}
        };
        tally(&mut w, latest.me.outcome);
        for g in &games[1..] {
            if last_end - g.game.created_ms > ACTIVE_SESSION_GAP_MS {
                break;
            }
            tally(&mut w, g.me.outcome);
            last_end = g.game.ended_ms();
        }
    }
    w.win_rate = w.wins as f64 / no_zero(count as f64);
    w
}

/// Number of Arena teams in a game (Akari's `getCherryTeamCount`).
fn cherry_team_count(game: &Game) -> usize {
    let mut ids: HashSet<String> = HashSet::new();
    for p in &game.participants {
        // Players without a placement did not finish in a team.
        if p.subteam_placement <= 0 {
            continue;
        }
        if p.subteam_id > 0 {
            ids.insert(p.subteam_id.to_string());
        } else if p.team_key.starts_with("CHERRY-") {
            ids.insert(p.team_key.clone());
        }
    }
    ids.len()
}

fn cherry_win_loss(games: &[&Prepared], now_ms: i64) -> CherryWinLoss {
    if games.is_empty() {
        return CherryWinLoss::default();
    }
    let base = win_loss(games, now_ms);
    let mut c = CherryWinLoss { base, ..Default::default() };
    let (mut sum, mut samples) = (0i64, 0usize);
    for g in games {
        let placement = g.me.subteam_placement;
        let teams = cherry_team_count(g.game) as i64;
        if placement == 1 {
            c.top1s += 1;
        }
        if placement > 0 && placement <= teams / 2 {
            c.top_half += 1;
        }
        if placement > 0 {
            sum += placement;
            samples += 1;
        }
    }
    c.top1_rate = c.top1s as f64 / no_zero(base.count as f64);
    c.top_half_rate = c.top_half as f64 / no_zero(base.count as f64);
    c.avg_placement = if samples > 0 { sum as f64 / samples as f64 } else { 0.0 };
    c
}

fn win_loss_map(games: &[&Prepared], now_ms: i64) -> WinLossMap {
    let cherry: Vec<&Prepared> = games.iter().copied().filter(|g| g.game.is_cherry()).collect();
    let normal: Vec<&Prepared> = games.iter().copied().filter(|g| !g.game.is_cherry()).collect();
    WinLossMap { all: win_loss(games, now_ms), normal: win_loss(&normal, now_ms), cherry: cherry_win_loss(&cherry, now_ms) }
}

/// Games per lane position (SGP only: `None` when the latest game has no position).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Positions {
    pub top: usize,
    pub jungle: usize,
    pub middle: usize,
    pub bottom: usize,
    pub utility: usize,
}

impl Positions {
    /// Count of a position name (`TOP`...).
    pub fn get(&self, pos: &str) -> usize {
        match pos {
            "TOP" => self.top,
            "JUNGLE" => self.jungle,
            "MIDDLE" => self.middle,
            "BOTTOM" => self.bottom,
            "UTILITY" => self.utility,
            _ => 0,
        }
    }

    /// Positions played at least once, most played first.
    pub fn ranked(&self) -> Vec<(&'static str, usize)> {
        let mut v: Vec<(&'static str, usize)> =
            [("TOP", self.top), ("JUNGLE", self.jungle), ("MIDDLE", self.middle), ("BOTTOM", self.bottom), ("UTILITY", self.utility)]
                .into_iter()
                .filter(|(_, c)| *c > 0)
                .collect();
        v.sort_by(|a, b| b.1.cmp(&a.1));
        v
    }
}

fn positions(games: &[&Prepared]) -> Option<Positions> {
    games.first()?.me.position.as_ref()?;
    let mut p = Positions::default();
    for g in games {
        match g.me.position.as_deref() {
            Some("TOP") => p.top += 1,
            Some("JUNGLE") => p.jungle += 1,
            Some("MIDDLE") => p.middle += 1,
            Some("BOTTOM") => p.bottom += 1,
            Some("UTILITY") => p.utility += 1,
            _ => {}
        }
    }
    Some(p)
}

/// Flash key placement (a player with both is "SusFlash").
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Spells {
    /// Games with Flash in the first slot (D).
    pub flash_on_d: usize,
    /// Games with Flash in the second slot (F).
    pub flash_on_f: usize,
}

/// Games on each side.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct TeamSide {
    pub blue: usize,
    pub red: usize,
}

/// Objectives averaged over jungle games.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct JungleObjectives {
    pub first_dragon_rate: f64,
    pub solo_dragon_rate: f64,
    pub avg_dragons: f64,
    pub avg_first_dragon_time: Option<f64>,
    pub avg_voidgrubs: f64,
    pub avg_first_voidgrub_time: Option<f64>,
    pub avg_heralds: f64,
    pub avg_first_herald_time: Option<f64>,
    pub avg_barons: f64,
    pub avg_first_baron_time: Option<f64>,
}

/// First-clear camps, by side (`*_invade` = started on the enemy side).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct FirstClear {
    pub blue: BTreeMap<Camp, usize>,
    pub red: BTreeMap<Camp, usize>,
    pub blue_invade: BTreeMap<Camp, usize>,
    pub red_invade: BTreeMap<Camp, usize>,
    pub blue_games: usize,
    pub red_games: usize,
}

/// Early ganks over jungle games.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct EarlyGanks {
    pub level3_rate: f64,
    pub level3_count: usize,
    pub level4_rate: f64,
    pub level4_count: usize,
    pub level3_kill_positions: Vec<LanePoint>,
    pub level4_kill_positions: Vec<LanePoint>,
    pub blue_games: usize,
    pub red_games: usize,
    pub blue_level3_rate: f64,
    pub blue_level4_rate: f64,
    pub red_level3_rate: f64,
    pub red_level4_rate: f64,
}

/// Jungle profile over every jungle game with a timeline.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct JungleProfile {
    pub games: usize,
    pub top_weight: f64,
    pub mid_weight: f64,
    pub bot_weight: f64,
    pub total_weight: f64,
    pub top_share: f64,
    pub mid_share: f64,
    pub bot_share: f64,
    pub top_ganks: u32,
    pub mid_ganks: u32,
    pub bot_ganks: u32,
    pub avg_top_ganks: f64,
    pub avg_mid_ganks: f64,
    pub avg_bot_ganks: f64,
    pub objectives: JungleObjectives,
    pub first_clear: FirstClear,
    pub early_ganks: EarlyGanks,
    pub gank_positions: Vec<LanePoint>,
    pub minute_positions: Vec<LanePoint>,
}

fn jungle_profile(games: &[&Prepared]) -> Option<JungleProfile> {
    let samples: Vec<(&JungleGame, &Objectives, bool)> = games
        .iter()
        .filter_map(|g| {
            let d = g.single.details.as_ref()?;
            Some((d.jungle.as_ref()?, &d.objectives, g.me.team_key == "TEAM-100"))
        })
        .collect();
    if samples.is_empty() {
        return None;
    }
    let n = samples.len() as f64;
    let mut j = JungleProfile { games: samples.len(), ..Default::default() };
    let (mut l3, mut l4, mut bl3, mut bl4, mut rl3, mut rl4) = (0usize, 0usize, 0usize, 0usize, 0usize, 0usize);
    let (mut fd_total, mut fd_count, mut dragons, mut solo, mut grubs, mut heralds, mut barons) = (0usize, 0usize, 0u32, 0u32, 0u32, 0u32, 0u32);
    let (mut t_dragon, mut t_grub, mut t_herald, mut t_baron) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for (jg, o, blue) in &samples {
        j.top_weight += jg.top_weight;
        j.mid_weight += jg.mid_weight;
        j.bot_weight += jg.bot_weight;
        j.total_weight += jg.total_weight;
        j.top_ganks += jg.top_ganks;
        j.mid_ganks += jg.mid_ganks;
        j.bot_ganks += jg.bot_ganks;
        l3 += jg.level3_gank as usize;
        l4 += jg.level4_gank as usize;
        j.early_ganks.level3_kill_positions.extend(jg.level3_kill_positions.iter().copied());
        j.early_ganks.level4_kill_positions.extend(jg.level4_kill_positions.iter().copied());
        if *blue {
            j.early_ganks.blue_games += 1;
            bl3 += jg.level3_gank as usize;
            bl4 += jg.level4_gank as usize;
        } else {
            j.early_ganks.red_games += 1;
            rl3 += jg.level3_gank as usize;
            rl4 += jg.level4_gank as usize;
        }
        if let Some((camp, side)) = jg.start_camp {
            let fc = &mut j.first_clear;
            let map = match (blue, side) {
                (true, Side::Blue) => &mut fc.blue,
                (true, Side::Red) => &mut fc.blue_invade,
                (false, Side::Red) => &mut fc.red,
                (false, Side::Blue) => &mut fc.red_invade,
            };
            *map.entry(camp).or_insert(0) += 1;
            if *blue {
                fc.blue_games += 1;
            } else {
                fc.red_games += 1;
            }
        }
        if let Some(first) = o.got_first_dragon {
            fd_total += 1;
            fd_count += first as usize;
        }
        dragons += o.dragons;
        solo += o.solo_dragons;
        grubs += o.voidgrubs;
        heralds += o.heralds;
        barons += o.barons;
        t_dragon.extend(o.first_dragon_time);
        t_grub.extend(o.first_voidgrub_time);
        t_herald.extend(o.first_herald_time);
        t_baron.extend(o.first_baron_time);
        j.gank_positions.extend(jg.gank_positions.iter().copied());
        j.minute_positions.extend(jg.minute_positions.iter().copied());
    }
    let share = |w: f64| if j.total_weight > 0.0 { w / j.total_weight } else { 0.0 };
    j.top_share = share(j.top_weight);
    j.mid_share = share(j.mid_weight);
    j.bot_share = share(j.bot_weight);
    j.avg_top_ganks = j.top_ganks as f64 / n;
    j.avg_mid_ganks = j.mid_ganks as f64 / n;
    j.avg_bot_ganks = j.bot_ganks as f64 / n;
    j.objectives = JungleObjectives {
        first_dragon_rate: if fd_total > 0 { fd_count as f64 / fd_total as f64 } else { 0.0 },
        solo_dragon_rate: if dragons > 0 { solo as f64 / dragons as f64 } else { 0.0 },
        avg_dragons: dragons as f64 / n,
        avg_first_dragon_time: avg_or_none(&t_dragon),
        avg_voidgrubs: grubs as f64 / n,
        avg_first_voidgrub_time: avg_or_none(&t_grub),
        avg_heralds: heralds as f64 / n,
        avg_first_herald_time: avg_or_none(&t_herald),
        avg_barons: barons as f64 / n,
        avg_first_baron_time: avg_or_none(&t_baron),
    };
    let e = &mut j.early_ganks;
    let rate = |c: usize, g: usize| if g > 0 { c as f64 / g as f64 } else { 0.0 };
    e.level3_count = l3;
    e.level4_count = l4;
    e.level3_rate = l3 as f64 / n;
    e.level4_rate = l4 as f64 / n;
    e.blue_level3_rate = rate(bl3, e.blue_games);
    e.blue_level4_rate = rate(bl4, e.blue_games);
    e.red_level3_rate = rate(rl3, e.red_games);
    e.red_level4_rate = rate(rl4, e.red_games);
    Some(j)
}

/// Lane preference of a jungler, from the zone shares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JunglePreference {
    Top,
    Mid,
    Bot,
    TopMid,
    MidBot,
    Balanced,
}

impl JunglePreference {
    /// Label for the UI.
    pub fn label(self) -> &'static str {
        match self {
            JunglePreference::Top => tr("Top side"),
            JunglePreference::Mid => tr("Mid"),
            JunglePreference::Bot => tr("Bot side"),
            JunglePreference::TopMid => tr("Top & mid"),
            JunglePreference::MidBot => tr("Mid & bot"),
            JunglePreference::Balanced => tr("Balanced"),
        }
    }
}

/// Preference and its percentage (`None` for balanced): mid+bot ≥ 70 % and
/// top ≤ 28 % → mid/bot; top+mid ≥ 70 % and bot ≤ 28 % → top/mid; one zone
/// ≥ 40 % and ≥ 8 points ahead of the next → that zone; else balanced.
pub fn jungle_preference(top: f64, mid: f64, bot: f64) -> (JunglePreference, Option<u32>) {
    let pct = |v: f64| Some((v * 100.0).round() as u32);
    if mid + bot >= 0.7 && top <= 0.28 {
        return (JunglePreference::MidBot, pct(mid + bot));
    }
    if top + mid >= 0.7 && bot <= 0.28 {
        return (JunglePreference::TopMid, pct(top + mid));
    }
    let mut ranked = [(JunglePreference::Top, top), (JunglePreference::Mid, mid), (JunglePreference::Bot, bot)];
    // Stable sort keeps Akari's top > mid > bot order on ties.
    ranked.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    if ranked[0].1 >= 0.4 && ranked[0].1 - ranked[1].1 >= 0.08 {
        return (ranked[0].0, pct(ranked[0].1));
    }
    (JunglePreference::Balanced, None)
}

/// Stats of one champion within the history.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ChampionStats {
    pub champion_id: i64,
    pub count: usize,
    pub summary: AggregateSummary,
    pub win_loss: WinLossMap,
    pub score: Score,
    pub positions: Option<Positions>,
    pub jungle: Option<JungleProfile>,
}

/// Aggregate analysis of one player over a history.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Analysis {
    /// Games analysed (after filtering).
    pub count: usize,
    pub summary: AggregateSummary,
    /// Average early deaths with the enemy jungler involved (`None`
    /// without timelines or without eligible games).
    pub avg_early_deaths_with_enemy_jungler: Option<f64>,
    /// True when at least one analysed game had a timeline.
    pub has_details: bool,
    pub score: Score,
    /// Per-game analyses by game id.
    pub games: HashMap<i64, GameAnalysis>,
    pub team_side: TeamSide,
    pub win_loss: WinLossMap,
    pub spells: Spells,
    pub positions: Option<Positions>,
    /// Per champion id (champion 0 excluded).
    pub champions: HashMap<i64, ChampionStats>,
    pub jungle: Option<JungleProfile>,
    /// Analysed games that had a timeline.
    pub details_count: usize,
}

impl Analysis {
    /// Champions sorted by games played (then win rate).
    pub fn champions_by_games(&self) -> Vec<&ChampionStats> {
        let mut v: Vec<&ChampionStats> = self.champions.values().collect();
        v.sort_by(|a, b| {
            b.count.cmp(&a.count).then(b.win_loss.all.win_rate.partial_cmp(&a.win_loss.all.win_rate).unwrap_or(std::cmp::Ordering::Equal))
        });
        v
    }
}

/// Options of [`analyze_games`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Options {
    /// Drop non-matchmade and PvE games (default true).
    pub skip_pve_and_unmatched: bool,
    /// Drop remakes and aborted games (default true).
    pub skip_remakes_and_aborts: bool,
    /// "Now" for the active session, Unix ms (0 = the current time).
    pub now_ms: i64,
}

impl Default for Options {
    fn default() -> Self {
        Options { skip_pve_and_unmatched: true, skip_remakes_and_aborts: true, now_ms: 0 }
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// Aggregate analysis of `puuid` over `games` (any order; sorted newest
/// first internally). `timelines` gives the details available by game id.
/// `None` when no game is left after filtering (§6.1).
pub fn analyze_games(games: &[Arc<Game>], timelines: &HashMap<i64, Arc<Timeline>>, puuid: &str, opts: Options) -> Option<Analysis> {
    let mut prepared: Vec<Prepared> = Vec::new();
    for g in games {
        if opts.skip_pve_and_unmatched && g.is_pve_or_unmatched() {
            continue;
        }
        let Some(me) = g.participant(puuid) else { continue };
        if opts.skip_remakes_and_aborts && matches!(me.outcome, Outcome::Remake | Outcome::Abort) {
            continue;
        }
        let summary = game_summary(g, me);
        let tl = timelines.get(&g.id);
        prepared.push(Prepared {
            game: g,
            me,
            single: GameAnalysis {
                game_id: g.id,
                score: single_score(&summary),
                details: tl.map(|t| game_details(t, g, me)),
                summary,
            },
        });
    }
    if prepared.is_empty() {
        return None;
    }
    prepared.sort_by_key(|p| std::cmp::Reverse(p.game.created_ms));
    // Same game twice (two pages overlapping): keep one.
    let mut seen = HashSet::new();
    prepared.retain(|p| seen.insert(p.game.id));
    let now = if opts.now_ms == 0 { now_ms() } else { opts.now_ms };
    let all: Vec<&Prepared> = prepared.iter().collect();
    Some(aggregate(&all, now, true))
}

/// Aggregates prepared games (`with_champions` = also per champion).
fn aggregate(games: &[&Prepared], now: i64, with_champions: bool) -> Analysis {
    let count = games.len();
    let summary = aggregate_summary(games);
    let singles: Vec<&GameSummary> = games.iter().map(|g| &g.single.summary).collect();
    let early: Vec<f64> = games
        .iter()
        .filter_map(|g| g.single.details.as_ref()?.early_deaths_with_enemy_jungler)
        .map(|v| v as f64)
        .collect();
    let details_count = games.iter().filter(|g| g.single.details.is_some()).count();
    let mut a = Analysis {
        count,
        score: aggregate_score(count, &summary, &singles),
        summary,
        avg_early_deaths_with_enemy_jungler: avg_or_none(&early),
        has_details: details_count > 0,
        games: games.iter().map(|g| (g.game.id, g.single.clone())).collect(),
        team_side: TeamSide {
            blue: games.iter().filter(|g| g.me.team_key == "TEAM-100").count(),
            red: games.iter().filter(|g| g.me.team_key == "TEAM-200").count(),
        },
        win_loss: win_loss_map(games, now),
        spells: Spells {
            flash_on_d: games.iter().filter(|g| g.me.spells[0] == FLASH).count(),
            flash_on_f: games.iter().filter(|g| g.me.spells[1] == FLASH).count(),
        },
        positions: positions(games),
        champions: HashMap::new(),
        jungle: jungle_profile(games),
        details_count,
    };
    if with_champions {
        let mut by: BTreeMap<i64, Vec<&Prepared>> = BTreeMap::new();
        for g in games {
            if g.me.champion_id != 0 {
                by.entry(g.me.champion_id).or_default().push(g);
            }
        }
        for (id, list) in by {
            let sub = aggregate(&list, now, false);
            a.champions.insert(
                id,
                ChampionStats {
                    champion_id: id,
                    count: sub.count,
                    summary: sub.summary,
                    win_loss: sub.win_loss,
                    score: sub.score,
                    positions: sub.positions,
                    jungle: sub.jungle,
                },
            );
        }
    }
    a
}

// ---------------------------------------------------------------- Team

/// Team-level numbers from the analyses of its players (§6.8).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct TeamAnalysis {
    pub wins: usize,
    pub losses: usize,
    pub games: usize,
    /// `Σwins / Σgames`.
    pub avg_win_rate: f64,
    pub kills: i64,
    pub deaths: i64,
    pub assists: i64,
    /// `(ΣK + ΣA) / ΣD`.
    pub avg_kda: f64,
    pub avg_score: f64,
    /// CV of the min-max standardised player scores (-1 when undefined).
    pub score_cv: f64,
    /// `avg / (1 + cv)`, computed but not shown (Akari's "BSI").
    pub score_bsi: f64,
}

/// Team analysis of several players (`None` when empty).
pub fn analyze_team(players: &[&Analysis]) -> Option<TeamAnalysis> {
    if players.is_empty() {
        return None;
    }
    let kills = players.iter().map(|a| a.summary.kills).sum::<i64>();
    let deaths = players.iter().map(|a| a.summary.deaths).sum::<i64>();
    let assists = players.iter().map(|a| a.summary.assists).sum::<i64>();
    let wins = players.iter().map(|a| a.win_loss.all.wins).sum::<usize>();
    let losses = players.iter().map(|a| a.win_loss.all.losses).sum::<usize>();
    let games = players.iter().map(|a| a.count).sum::<usize>();
    let avg_score = players.iter().map(|a| a.score.total).sum::<f64>() / players.len() as f64;
    let cv = coefficient_of_variation(&standardize(&players.iter().map(|a| a.score.total).collect::<Vec<_>>()));
    Some(TeamAnalysis {
        wins,
        losses,
        games,
        avg_win_rate: wins as f64 / no_zero(games as f64),
        kills,
        deaths,
        assists,
        avg_kda: (kills + assists) as f64 / no_zero(deaths as f64),
        avg_score,
        score_cv: cv,
        // Akari divides by (1 + cv), which is 0 when cv = -1 (all equal
        // scores); keep the average then instead of an infinity.
        score_bsi: if 1.0 + cv == 0.0 { avg_score } else { avg_score / (1.0 + cv) },
    })
}

// ---------------------------------------------------------------- Relationships

/// One shared game with another player.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SharedGame {
    pub game_id: i64,
    pub created_ms: i64,
    /// Outcome for the history's owner.
    pub outcome: Outcome,
    /// The other player was on the enemy team.
    pub opponent: bool,
    pub self_champion: i64,
    pub other_champion: i64,
}

/// A player met in a history.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Relationship {
    pub puuid: String,
    pub game_name: String,
    pub tag_line: String,
    pub profile_icon: i64,
    /// Newest first.
    pub games: Vec<SharedGame>,
}

impl Relationship {
    /// Games played on the same team.
    pub fn as_ally(&self) -> usize {
        self.games.iter().filter(|g| !g.opponent).count()
    }

    /// Games played against.
    pub fn as_opponent(&self) -> usize {
        self.games.iter().filter(|g| g.opponent).count()
    }

    /// Wins of the owner in games together on the same team.
    pub fn wins_together(&self) -> usize {
        self.games.iter().filter(|g| !g.opponent && g.outcome == Outcome::Win).count()
    }
}

/// Every other player met in `games` by `puuid`, most games first (Akari's
/// `analyzeRelationship`, used by "Recently played with").
pub fn relationships(games: &[Arc<Game>], puuid: &str) -> Vec<Relationship> {
    let mut map: HashMap<String, Relationship> = HashMap::new();
    let mut sorted: Vec<&Arc<Game>> = games.iter().collect();
    sorted.sort_by_key(|g| std::cmp::Reverse(g.created_ms));
    let mut seen = HashSet::new();
    for g in sorted {
        if !seen.insert(g.id) {
            continue;
        }
        let Some(me) = g.participant(puuid) else { continue };
        for p in &g.participants {
            if p.puuid.is_empty() || p.puuid == EMPTY_PUUID || p.puuid == me.puuid {
                continue;
            }
            let r = map.entry(p.puuid.clone()).or_insert_with(|| Relationship {
                puuid: p.puuid.clone(),
                game_name: p.game_name.clone(),
                tag_line: p.tag_line.clone(),
                profile_icon: p.profile_icon,
                games: Vec::new(),
            });
            r.games.push(SharedGame {
                game_id: g.id,
                created_ms: g.created_ms,
                outcome: me.outcome,
                opponent: p.team_key != me.team_key,
                self_champion: me.champion_id,
                other_champion: p.champion_id,
            });
        }
    }
    let mut v: Vec<Relationship> = map.into_values().collect();
    v.sort_by(|a, b| b.games.len().cmp(&a.games.len()).then(b.games[0].created_ms.cmp(&a.games[0].created_ms)));
    v
}

// ---------------------------------------------------------------- Premades

/// A set of current players seen together on the same team.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Together {
    pub players: Vec<String>,
    /// Games together (minimum over every pair).
    pub times: usize,
    /// Ids of the games of the weakest pair.
    pub ids: Vec<String>,
}

/// Same-team groups (≥ 2 players) of every game, deduplicated: the input
/// of [`together_times`]. Each item is `(id, puuids)`.
///
/// Akari keyed the deduplication by game id only, so when both teams of a
/// game qualified only one survived; here the key is game id + team.
pub fn premade_matches<'a>(games: impl IntoIterator<Item = &'a Game>) -> Vec<(String, Vec<String>)> {
    let mut out: Vec<(String, Vec<String>)> = Vec::new();
    let mut seen = HashSet::new();
    for g in games {
        for key in g.team_keys() {
            let id = format!("{}:{key}", g.id);
            if seen.contains(&id) {
                continue;
            }
            let members: Vec<String> =
                g.team_members(&key).iter().map(|p| p.puuid.clone()).filter(|p| !p.is_empty() && p != EMPTY_PUUID).collect();
            if members.len() >= 2 {
                seen.insert(id.clone());
                out.push((id, members));
            }
        }
    }
    out
}

/// Every subset (as index lists) of `n` items, in Akari's backtracking order.
fn subsets(n: usize) -> Vec<Vec<usize>> {
    fn rec(n: usize, start: usize, cur: &mut Vec<usize>, out: &mut Vec<Vec<usize>>) {
        out.push(cur.clone());
        for i in start..n {
            cur.push(i);
            rec(n, i + 1, cur, out);
            cur.pop();
        }
    }
    let mut out = Vec::new();
    rec(n, 0, &mut Vec::new(), &mut out);
    out
}

/// Akari's `calculateTogetherTimes`: for every subset (≥ 2) of `players`,
/// the number of games where every pair was on the same team (minimum
/// pairwise count); subsets below `threshold` are dropped, and subsets
/// coming from the same set of games keep only their largest superset.
pub fn together_times(matches: &[(String, Vec<String>)], players: &[String], threshold: usize) -> Vec<Together> {
    let index: HashMap<&String, usize> = players.iter().enumerate().map(|(i, p)| (p, i)).collect();
    let n = players.len();
    // Match indices of every pair of current players (upper triangle used).
    let mut edges: Vec<Vec<Vec<usize>>> = vec![vec![Vec::new(); n]; n];
    for (m, (_, members)) in matches.iter().enumerate() {
        let mut idx: Vec<usize> = members.iter().filter_map(|p| index.get(p).copied()).collect();
        idx.sort_unstable();
        idx.dedup();
        for i in 0..idx.len() {
            for k in i + 1..idx.len() {
                edges[idx[i]][idx[k]].push(m);
            }
        }
    }
    // Players with no edge at all only form 0-times subsets: leave them out
    // of the subset enumeration (2^n) to keep it small.
    let linked: Vec<usize> = (0..n).filter(|&i| (0..n).any(|k| !edges[i.min(k)][i.max(k)].is_empty())).collect();
    let mut results: Vec<Together> = Vec::new();
    let mut by_ids: HashMap<Vec<usize>, usize> = HashMap::new();
    for subset in subsets(linked.len()).into_iter().filter(|s| s.len() > 1) {
        let group: Vec<usize> = subset.iter().map(|&i| linked[i]).collect();
        // Minimum pairwise count; the ids are those of the first weakest pair.
        let mut times = usize::MAX;
        let mut ids: &[usize] = &[];
        'pairs: for i in 0..group.len() {
            for k in i + 1..group.len() {
                let e = &edges[group[i]][group[k]];
                if e.is_empty() {
                    times = 0;
                    break 'pairs;
                }
                if e.len() < times {
                    times = e.len();
                    ids = e;
                }
            }
        }
        if times == usize::MAX || times < threshold {
            continue;
        }
        let mut key = ids.to_vec();
        key.sort_unstable();
        let names: Vec<String> = group.iter().map(|&i| players[i].clone()).collect();
        match by_ids.get(&key) {
            Some(&at) => {
                // Same games: keep the largest superset.
                let item = &mut results[at];
                if names.len() > item.players.len() && item.players.iter().all(|p| names.contains(p)) {
                    item.players = names;
                }
            }
            None => {
                by_ids.insert(key, results.len());
                results.push(Together { players: names, times, ids: ids.iter().map(|&m| matches[m].0.clone()).collect() });
            }
        }
    }
    results
}

/// Drops every group contained in another (equal groups keep the first).
pub fn remove_subsets(groups: &[Vec<String>]) -> Vec<Vec<String>> {
    let sets: Vec<HashSet<&String>> = groups.iter().map(|g| g.iter().collect()).collect();
    groups
        .iter()
        .enumerate()
        .filter(|(i, _)| {
            let cur = &sets[*i];
            !sets.iter().enumerate().any(|(o, other)| {
                if o == *i || other.len() < cur.len() {
                    return false;
                }
                let contained = cur.iter().all(|e| other.contains(e));
                if other.len() == cur.len() {
                    o < *i && contained
                } else {
                    contained
                }
            })
        })
        .map(|(_, g)| g.clone())
        .collect()
}

/// Merges groups sharing a member (union-find), keeping first-seen order.
pub fn merge_overlapping(groups: &[Vec<String>]) -> Vec<Vec<String>> {
    let mut idx: HashMap<&String, usize> = HashMap::new();
    let mut parent: Vec<usize> = Vec::new();
    for g in groups {
        for e in g {
            if !idx.contains_key(e) {
                idx.insert(e, parent.len());
                parent.push(parent.len());
            }
        }
    }
    fn find(parent: &mut [usize], x: usize) -> usize {
        let mut r = x;
        while parent[r] != r {
            r = parent[r];
        }
        let mut c = x;
        while parent[c] != r {
            let next = parent[c];
            parent[c] = r;
            c = next;
        }
        r
    }
    for g in groups {
        for w in g.windows(2) {
            let (a, b) = (find(&mut parent, idx[&w[0]]), find(&mut parent, idx[&w[1]]));
            if a != b {
                parent[b] = a;
            }
        }
    }
    let mut out: Vec<(usize, Vec<String>)> = Vec::new();
    for g in groups {
        let Some(first) = g.first() else { continue };
        let root = find(&mut parent, idx[first]);
        let at = match out.iter().position(|(r, _)| *r == root) {
            Some(at) => at,
            None => {
                out.push((root, Vec::new()));
                out.len() - 1
            }
        };
        for e in g {
            if !out[at].1.contains(e) {
                out[at].1.push(e.clone());
            }
        }
    }
    out.into_iter().map(|(_, g)| g).collect()
}

/// Premade groups inferred from history (§8 step 2): together-times over
/// the current players, then [`remove_subsets`], then [`merge_overlapping`].
/// `threshold` is the setting "premade inference match count" (default 5).
pub fn infer_premades(matches: &[(String, Vec<String>)], current: &[String], threshold: usize) -> Vec<Vec<String>> {
    let groups: Vec<Vec<String>> = together_times(matches, current, threshold).into_iter().map(|t| t.players).collect();
    merge_overlapping(&remove_subsets(&groups))
}

/// Final premade groups (§8 step 3): Riot's party groups and the inferred
/// ones, groups of one dropped, subsets removed, groups spanning two teams
/// discarded. `team_of` gives a player's team in the current game. The
/// index of a group is its letter ([`premade_letter`]).
pub fn merge_premade_groups(riot: &[Vec<String>], inferred: &[Vec<String>], team_of: impl Fn(&str) -> Option<String>) -> Vec<Vec<String>> {
    let all: Vec<Vec<String>> = riot.iter().chain(inferred).filter(|g| g.len() > 1).cloned().collect();
    remove_subsets(&all)
        .into_iter()
        .filter(|g| {
            let first = team_of(&g[0]);
            first.is_some() && g.iter().all(|p| team_of(p) == first)
        })
        .collect()
}

/// Letter of the `index`-th premade group (A, B, ... Z, then `?`).
pub fn premade_letter(index: usize) -> char {
    if index < 26 {
        (b'A' + index as u8) as char
    } else {
        '?'
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lcu::history::{Frame, Participant, ParticipantFrame, TimelineEvent};

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    /// Participant with the stats the formulas look at.
    fn p(id: i64, team: i64, puuid: &str) -> Participant {
        Participant {
            puuid: puuid.into(),
            participant_id: id,
            team_id: team,
            team_key: format!("TEAM-{team}"),
            champion_id: 10 + id,
            kills: 2,
            deaths: 2,
            assists: 2,
            kda: 2.0,
            damage_to_champions: 10_000,
            damage_taken: 10_000,
            gold_earned: 10_000,
            cs: 150,
            vision_score: 20,
            heal: 1000,
            spells: [4, 14],
            outcome: if team == 100 { Outcome::Win } else { Outcome::Loss },
            win: team == 100,
            ..Default::default()
        }
    }

    fn game(id: i64, created: i64, mut ps: Vec<Participant>) -> Game {
        for q in &mut ps {
            q.kda = (q.kills + q.assists) as f64 / q.deaths.max(1) as f64;
        }
        Game {
            id,
            created_ms: created,
            duration_s: 1800,
            queue_id: 420,
            map_id: 11,
            mode: "CLASSIC".into(),
            game_type: "MATCHED_GAME".into(),
            participants: ps,
            ..Default::default()
        }
    }

    fn ten(id: i64, created: i64) -> Game {
        let ps = (1..=10).map(|i| p(i, if i <= 5 { 100 } else { 200 }, &format!("p{i}"))).collect();
        game(id, created, ps)
    }

    #[test]
    fn scoring_formulas() {
        assert!(close(score_kda(2.0), 0.0));
        assert!(close(score_kda(6.0), (4.0f64).sqrt() * 3.0 / 7.0));
        assert!(close(score_kda(100.0), 1.0));
        assert!(close(score_win_rate(0.75), 0.5));
        assert!(close(score_win_rate(0.2), 0.0));
        assert!(close(score_expected(1.5, 2.0, 3.0), 1.5));
        assert!(close(score_healing(0.8, 5), 1.0));
        assert!(close(score_healing(0.6, 1), 1.0));
        assert!(close(score_cs(7.5), 1.0));
        assert!(close(score_participation(0.65), 1.0));
        assert!(close(SCORE_MAX, 17.0));
    }

    #[test]
    fn single_game_summary() {
        let mut g = ten(1, 0);
        g.participants[0].damage_to_champions = 20_000; // p1 does double damage
        g.participants[0].kills = 5;
        g.participants[0].kda = (5 + 2) as f64 / 2.0;
        let me = g.participants[0].clone();
        let s = game_summary(&g, &me);
        // Team damage 60k, 5 players: 20k / 60k / (1/5) = 5/3.
        assert!(close(s.champion_damage_ratio_to_expected, 20_000.0 / 60_000.0 * 5.0));
        assert!(close(s.champion_damage_ratio_to_team_max, 1.0));
        assert!(close(s.champion_damage_percentage_of_team, 1.0 / 3.0));
        assert!(close(s.cs_per_minute, 5.0));
        assert!(close(s.champion_damage_per_minute, 20_000.0 / 30.0));
        // Team kills 5 + 4·2 = 13.
        assert!(close(s.kill_participation, 7.0 / 13.0));
        assert!(close(s.kill_damage_efficiency, (5.0 / 13.0) / (1.0 / 3.0)));
        assert!(close(s.healing_ratio_to_team_avg_damage_taken, 0.1));
        assert!(s.win);
        let score = single_score(&s);
        assert!(close(score.damage, score_expected(5.0 / 3.0, 2.0, 3.0)));
        assert!(close(score.win_rate, 1.0));
        assert!(close(
            score.total,
            score.kda + score.win_rate + score.damage + score.damage_taken + score.healing + score.cs + score.gold + score.participation + score.vision
        ));
    }

    #[test]
    fn alone_in_team_has_no_expected_contribution() {
        let g = game(1, 0, vec![p(1, 100, "a")]);
        let s = game_summary(&g, &g.participants[0]);
        assert_eq!(s.champion_damage_ratio_to_expected, 0.0);
        assert_eq!(s.team_size, 1);
    }

    #[test]
    fn filters_and_aggregates() {
        let mut games: Vec<Arc<Game>> = Vec::new();
        let base = 1_000_000_000_000i64;
        for i in 0..6 {
            games.push(Arc::new(ten(i, base + i * 3_600_000)));
        }
        // A remake, a custom game and a bot game are skipped.
        let mut remake = ten(100, base);
        for q in &mut remake.participants {
            q.outcome = Outcome::Remake;
        }
        games.push(Arc::new(remake));
        let mut custom = ten(101, base);
        custom.game_type = "CUSTOM_GAME".into();
        games.push(Arc::new(custom));
        let mut bots = ten(102, base);
        bots.queue_id = 830;
        games.push(Arc::new(bots));
        let now = base + 6 * 3_600_000;
        let a = analyze_games(&games, &HashMap::new(), "p1", Options { now_ms: now, ..Default::default() }).unwrap();
        assert_eq!(a.count, 6);
        assert_eq!(a.win_loss.all.wins, 6);
        assert_eq!(a.win_loss.all.winning_streak, 6);
        assert_eq!(a.summary.kills, 12);
        assert!(close(a.summary.avg_kda, 2.0));
        assert_eq!(a.spells.flash_on_d, 6);
        assert_eq!(a.team_side.blue, 6);
        assert_eq!(a.champions.len(), 1);
        assert!(a.positions.is_none(), "no positions without SGP data");
        assert!(a.summary.avg_solo_kills.is_none());
        assert!(analyze_games(&games, &HashMap::new(), "nobody", Options::default()).is_none());
    }

    #[test]
    fn streaks_and_sessions() {
        let hour = 3_600_000i64;
        let base = 1_000_000_000_000i64;
        // Newest first: W W L W, games 1 h apart, then one 20 h older.
        let outcomes = [Outcome::Win, Outcome::Win, Outcome::Loss, Outcome::Win, Outcome::Loss];
        let created = [base + 10 * hour, base + 9 * hour, base + 8 * hour, base + 7 * hour, base - 20 * hour];
        let games: Vec<Arc<Game>> = outcomes
            .iter()
            .zip(created)
            .enumerate()
            .map(|(i, (o, c))| {
                let mut g = ten(i as i64, c);
                g.participants[0].outcome = *o;
                Arc::new(g)
            })
            .collect();
        let now = base + 10 * hour + 1800 * 1000 + hour; // 1 h after the latest ended
        let a = analyze_games(&games, &HashMap::new(), "p1", Options { now_ms: now, ..Default::default() }).unwrap();
        let w = a.win_loss.all;
        assert_eq!((w.wins, w.losses), (3, 2));
        assert_eq!((w.winning_streak, w.losing_streak), (2, 0));
        assert_eq!((w.session_wins, w.session_losses), (3, 1), "the 20 h older game is another session");
        // Too long ago: no active session.
        let a = analyze_games(&games, &HashMap::new(), "p1", Options { now_ms: now + 10 * hour, ..Default::default() }).unwrap();
        assert_eq!(a.win_loss.all.session_wins, 0);
    }

    #[test]
    fn score_flags_need_enough_games() {
        let s = AggregateSummary { avg_kda: 20.0, win_rate: 1.0, ..Default::default() };
        let great = GameSummary {
            champion_damage_ratio_to_expected: 2.0,
            damage_taken_ratio_to_expected: 2.0,
            healing_ratio_to_team_avg_damage_taken: 2.0,
            team_size: 5,
            cs_per_minute: 10.0,
            gold_ratio_to_expected: 1.5,
            kill_participation: 1.0,
            vision_ratio_to_expected: 2.0,
            ..Default::default()
        };
        let v: Vec<&GameSummary> = vec![&great; 8];
        let sc = aggregate_score(4, &s, &v);
        assert!(close(sc.total, 17.0));
        assert!(!sc.outstanding && !sc.extraordinary);
        let sc = aggregate_score(5, &s, &v);
        assert!(sc.outstanding && !sc.extraordinary);
        let sc = aggregate_score(8, &s, &v);
        assert!(sc.outstanding && sc.extraordinary);
    }

    #[test]
    fn positions_only_with_data() {
        let mut g = ten(1, 0);
        g.participants[0].position = Some("JUNGLE".into());
        let mut h = ten(2, 1);
        h.participants[0].position = Some("TOP".into());
        let games = vec![Arc::new(g), Arc::new(h)];
        let a = analyze_games(&games, &HashMap::new(), "p1", Options { now_ms: 1, ..Default::default() }).unwrap();
        let pos = a.positions.unwrap();
        assert_eq!((pos.top, pos.jungle), (1, 1));
    }

    fn kill(t: i64, killer: i64, victim: i64, assists: Vec<i64>, x: f64, y: f64) -> TimelineEvent {
        TimelineEvent {
            kind: "CHAMPION_KILL".into(),
            timestamp_ms: t,
            killer_id: killer,
            victim_id: victim,
            assisting_ids: assists,
            position: Some(Point { x, y }),
            ..Default::default()
        }
    }

    #[test]
    fn early_deaths_and_objectives() {
        let mut g = ten(1, 0);
        g.participants[6].spells = [4, SMITE]; // p7 is the enemy jungler
        let tl = Timeline {
            game_id: 1,
            source: None,
            frames: vec![Frame {
                timestamp_ms: 0,
                participants: HashMap::new(),
                events: vec![
                    kill(60_000, 7, 1, vec![], 0.0, 0.0),
                    kill(120_000, 8, 1, vec![7], 0.0, 0.0),
                    kill(130_000, 8, 1, vec![9], 0.0, 0.0),
                    kill(16 * 60_000, 7, 1, vec![], 0.0, 0.0),
                    TimelineEvent { kind: "ELITE_MONSTER_KILL".into(), timestamp_ms: 300_000, killer_id: 8, monster_type: "DRAGON".into(), ..Default::default() },
                    TimelineEvent {
                        kind: "ELITE_MONSTER_KILL".into(),
                        timestamp_ms: 600_000,
                        killer_id: 1,
                        killer_team_id: Some(100),
                        monster_type: "DRAGON".into(),
                        ..Default::default()
                    },
                    TimelineEvent { kind: "ELITE_MONSTER_KILL".into(), timestamp_ms: 400_000, killer_id: 2, monster_type: "HORDE".into(), ..Default::default() },
                ],
            }],
        };
        let me = g.participants[0].clone();
        assert_eq!(early_deaths_with_enemy_jungler(&tl, &g, &me), Some(2));
        let o = objectives(&tl, &me);
        assert_eq!(o.got_first_dragon, Some(false));
        assert_eq!(o.dragons, 1);
        assert_eq!(o.solo_dragons, 1);
        assert_eq!(o.first_dragon_time, Some(600.0));
        assert_eq!(o.voidgrubs, 1);
        // A jungler gets no early-death figure.
        let mut jg = me.clone();
        jg.spells = [SMITE, 4];
        assert_eq!(early_deaths_with_enemy_jungler(&tl, &g, &jg), None);
    }

    #[test]
    fn jungle_game_profile() {
        // p2 jungles: minute frames in top side, a level-3 gank top.
        let mut frames = vec![Frame::default()];
        for m in 1..=15 {
            let mut f = Frame { timestamp_ms: m * 60_000, ..Default::default() };
            let pos = if m == 1 { Point { x: 3830.0, y: 7800.0 } } else { Point { x: 2000.0, y: 12000.0 } };
            f.participants.insert(
                2,
                ParticipantFrame {
                    level: if m == 3 { 3 } else { 4 },
                    minions_killed: 0,
                    jungle_minions_killed: if m == 3 { 14 } else { 30 },
                    position: Some(pos),
                    damage_to_champions: Some(if m >= 3 { 300.0 } else { 0.0 }),
                    ..Default::default()
                },
            );
            frames.push(f);
        }
        frames[3].events.push(kill(170_000, 2, 6, vec![1], 1500.0, 12500.0));
        let tl = Timeline { game_id: 1, source: None, frames };
        let mut me = p(2, 100, "p2");
        me.spells = [4, SMITE];
        let j = jungle_game(&tl, &me);
        assert_eq!(j.start_camp, Some((Camp::Blue, Side::Blue)));
        assert_eq!(j.top_ganks, 1);
        assert!(j.level3_gank);
        assert!(!j.level4_gank, "no new damage at 4:00 and no takedown");
        // 14 minute frames, all in the top third (the blue buff lies above
        // the mid band), plus one takedown top.
        assert_eq!(j.total_weight, 14.0 + KILL_WEIGHT);
        assert_eq!(j.top_weight, 14.0 + KILL_WEIGHT);
        // Akari checks the two-lane rules first, so 100 % top reads "top & mid".
        assert_eq!(jungle_preference(j.top_weight / j.total_weight, j.mid_weight / j.total_weight, j.bot_weight / j.total_weight).0, JunglePreference::TopMid);
    }

    #[test]
    fn jungle_preferences() {
        assert_eq!(jungle_preference(0.2, 0.4, 0.4), (JunglePreference::MidBot, Some(80)));
        assert_eq!(jungle_preference(0.4, 0.35, 0.25), (JunglePreference::TopMid, Some(75)));
        assert_eq!(jungle_preference(0.45, 0.25, 0.30).0, JunglePreference::Top);
        assert_eq!(jungle_preference(0.42, 0.37, 0.21).0, JunglePreference::TopMid);
        assert_eq!(jungle_preference(0.30, 0.31, 0.39).0, JunglePreference::Balanced);
        assert_eq!(jungle_preference(0.30, 0.25, 0.45).0, JunglePreference::Bot);
    }

    #[test]
    fn map_zones() {
        assert_eq!(map_zone(Point { x: 1000.0, y: 14000.0 }), Lane::Top);
        assert_eq!(map_zone(Point { x: 14000.0, y: 1000.0 }), Lane::Bot);
        assert_eq!(map_zone(Point { x: 7000.0, y: 7500.0 }), Lane::Mid);
        assert_eq!(map_zone(Point { x: 2000.0, y: 7000.0 }), Lane::Top);
        assert_eq!(gank_lane(Point { x: 2000.0, y: 7000.0 }), None);
        assert_eq!(gank_lane(Point { x: 7000.0, y: 7500.0 }), Some(Lane::Mid));
        assert_eq!(start_camp(Point { x: 7000.0, y: 10800.0 }), (Camp::Red, Side::Red));
    }

    #[test]
    fn team_analysis() {
        let mut a = Analysis { count: 10, ..Default::default() };
        a.summary.kills = 10;
        a.summary.deaths = 5;
        a.summary.assists = 10;
        a.win_loss.all.wins = 6;
        a.win_loss.all.losses = 4;
        a.score.total = 8.0;
        let mut b = a.clone();
        b.score.total = 4.0;
        b.win_loss.all.wins = 4;
        b.win_loss.all.losses = 6;
        let t = analyze_team(&[&a, &b]).unwrap();
        assert_eq!(t.games, 20);
        assert!(close(t.avg_win_rate, 0.5));
        assert!(close(t.avg_kda, 4.0));
        assert!(close(t.avg_score, 6.0));
        // Standardised scores [1, 0]: mean 0.5, std 0.5 → cv 1.
        assert!(close(t.score_cv, 1.0));
        assert!(close(t.score_bsi, 3.0));
        let same = analyze_team(&[&a, &a]).unwrap();
        assert_eq!(same.score_cv, -1.0);
        assert!(close(same.score_bsi, 8.0));
        assert!(analyze_team(&[]).is_none());
    }

    #[test]
    fn math_helpers() {
        assert_eq!(coefficient_of_variation(&[]), -1.0);
        assert_eq!(coefficient_of_variation(&[0.0, 0.0]), -1.0);
        assert!(close(coefficient_of_variation(&[1.0, 3.0]), 0.5));
        assert_eq!(standardize(&[2.0, 2.0]), vec![0.0, 0.0]);
        assert_eq!(standardize(&[1.0, 3.0, 2.0]), vec![0.0, 1.0, 0.5]);
        let (lo, hi) = iqr_bounds(&[1.0, 2.0, 3.0, 4.0, 5.0], 1.5);
        assert!(close(lo, 2.0 - 3.0) && close(hi, 4.0 + 3.0));
        assert_eq!(no_zero(0.0), 1.0);
        assert_eq!(no_zero(2.0), 2.0);
    }

    #[test]
    fn relationships_count_allies_and_opponents() {
        let games: Vec<Arc<Game>> = vec![Arc::new(ten(1, 10)), Arc::new(ten(2, 20)), Arc::new(ten(2, 20))];
        let r = relationships(&games, "p1");
        assert_eq!(r.len(), 9);
        let p2 = r.iter().find(|x| x.puuid == "p2").unwrap();
        assert_eq!((p2.as_ally(), p2.as_opponent(), p2.wins_together()), (2, 0, 2), "duplicate game counted once");
        let p6 = r.iter().find(|x| x.puuid == "p6").unwrap();
        assert_eq!(p6.as_opponent(), 2);
        assert_eq!(p6.games[0].game_id, 2, "newest first");
    }

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn premade_groups_from_history() {
        // a, b, c together 5 times; d and e together 5 times but on
        // different teams in the current game; f with a only 3 times.
        let mut matches = Vec::new();
        for i in 0..5 {
            matches.push((format!("g{i}:T"), s(&["a", "b", "c", "x"])));
            matches.push((format!("h{i}:T"), s(&["d", "e"])));
        }
        for i in 0..3 {
            matches.push((format!("k{i}:T"), s(&["a", "f"])));
        }
        let current = s(&["a", "b", "c", "d", "e", "f"]);
        let t = together_times(&matches, &current, 5);
        // {a,b}, {a,c}, {b,c}, {a,b,c} share the same 5 games: one entry, the superset.
        assert!(t.iter().any(|x| x.players == s(&["a", "b", "c"]) && x.times == 5));
        let inferred = infer_premades(&matches, &current, 5);
        assert_eq!(inferred, vec![s(&["a", "b", "c"]), s(&["d", "e"])]);
        let team = |p: &str| Some(if matches!(p, "a" | "b" | "c" | "d") { "TEAM-100".to_string() } else { "TEAM-200".to_string() });
        let merged = merge_premade_groups(&[s(&["a", "b"]), s(&["f"])], &inferred, team);
        assert_eq!(merged, vec![s(&["a", "b", "c"])], "subset dropped, single dropped, cross-team dropped");
        assert_eq!(premade_letter(0), 'A');
        assert_eq!(premade_letter(25), 'Z');
    }

    #[test]
    fn premade_threshold_and_missing_edges() {
        let matches = vec![("1:T".to_string(), s(&["a", "b"])), ("2:T".to_string(), s(&["a", "b"])), ("3:T".to_string(), s(&["b", "c"]))];
        assert!(infer_premades(&matches, &s(&["a", "b", "c"]), 3).is_empty());
        assert_eq!(infer_premades(&matches, &s(&["a", "b", "c"]), 2), vec![s(&["a", "b"])]);
        // {a,b,c} has no a-c edge: never a group.
        let t = together_times(&matches, &s(&["a", "b", "c"]), 1);
        assert!(!t.iter().any(|x| x.players.len() == 3));
    }

    #[test]
    fn subset_removal_and_merging() {
        let g = vec![s(&["a", "b"]), s(&["a", "b", "c"]), s(&["b", "a"]), s(&["d", "e"]), s(&["e", "f"])];
        assert_eq!(remove_subsets(&g), vec![s(&["a", "b", "c"]), s(&["d", "e"]), s(&["e", "f"])]);
        assert_eq!(remove_subsets(&[s(&["a", "b"]), s(&["b", "a"])]), vec![s(&["a", "b"])]);
        assert_eq!(merge_overlapping(&[s(&["d", "e"]), s(&["e", "f"]), s(&["x", "y"])]), vec![s(&["d", "e", "f"]), s(&["x", "y"])]);
    }

    #[test]
    fn premade_matches_keep_both_teams() {
        let g = ten(1, 0);
        let m = premade_matches([&g, &g]);
        assert_eq!(m.len(), 2, "both teams kept, the duplicate game dropped");
        assert_eq!(m[0].1.len(), 5);
    }
}
