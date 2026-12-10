//! Analysis of the ongoing game and the rules of its page.
//!
//! - [`start`] runs the analysis on its own thread whenever the loaded data
//!   changed (debounced by the caller): each player's [`Analysis`] with the
//!   loaded timelines, the team numbers, the KDA outlier bounds, the premade
//!   groups (Riot's party groups merged with the groups inferred from the
//!   histories) and the games each player played with the user.
//! - [`order`] sorts a team's cards (§7.2), [`player_tags`] builds the tags
//!   of a card (§7.5) and [`team_groups`] the premade chips of a team
//!   header with their "Win-rate team" / "Lose-rate team" flags (§7.3).
//!
//! Every rule is a pure function of a [`View`], so it is unit-tested here.
//!
//! Ported from League Akari (MIT): `main/shards/ongoing-game/analysis-controller.ts`,
//! `renderer-shared/components/ongoing-game-panel/**` (sorting, tags,
//! `TeamTagsArea.vue`).

use super::roster::Phase;
use crate::i18n::{tr, trf};
use super::{edit_view, view, Met, OrderBy, Player, TagToggles, View};
use crate::lcu::analysis::{self, Analysis, TeamAnalysis, WinLoss};
use crate::lcu::history::Game;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// Interquartile-range factor of the KDA colouring.
pub const IQR_THRESHOLD: f64 = 0.65;
/// Players needed before KDA outliers are coloured.
pub const IQR_MIN_PLAYERS: usize = 5;
/// Games met before kept per player.
pub const MET_MAX: usize = 40;

// ---------------------------------------------------------------- Analysis pass

/// Results of one analysis pass.
#[derive(Debug, Default)]
pub struct Output {
    /// Analysis per player (`None` when no game qualifies).
    pub analyses: HashMap<String, Option<Arc<Analysis>>>,
    /// Games met per player.
    pub met: HashMap<String, Vec<Met>>,
    pub premades: Vec<Vec<String>>,
    pub team_stats: HashMap<String, TeamAnalysis>,
    pub kda_bounds: Option<(f64, f64)>,
}

/// An analysis thread is running.
static BUSY: AtomicBool = AtomicBool::new(false);

/// Starts an analysis pass if the data changed since the last one. Returns
/// false when a pass is already running (try again later).
pub fn start(premade_threshold: usize) -> bool {
    let v = view();
    if v.rev == v.analysed_rev {
        return true;
    }
    if BUSY.swap(true, Ordering::SeqCst) {
        return false;
    }
    let spawned = std::thread::Builder::new().name("ongoing-analysis".into()).spawn(move || {
        // A panic in the analysis must not leave the page "busy" for good.
        let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let out = compute(&v, premade_threshold);
            edit_view(|w| {
                if w.epoch == v.epoch {
                    apply(w, out, v.rev);
                }
            });
        }));
        if done.is_err() {
            // This revision is given up, the next change starts a new pass.
            let _ = std::panic::catch_unwind(|| edit_view(|w| w.analysed_rev = v.rev));
        }
        BUSY.store(false, Ordering::SeqCst);
    });
    if spawned.is_err() {
        BUSY.store(false, Ordering::SeqCst);
        return false;
    }
    true
}

/// Writes a pass's results into the view (players who left are skipped).
fn apply(w: &mut View, out: Output, rev: u64) {
    for (puuid, a) in out.analyses {
        if let Some(p) = w.players.get_mut(&puuid) {
            p.analysis = a;
        }
    }
    for (puuid, m) in out.met {
        if let Some(p) = w.players.get_mut(&puuid) {
            p.met = m;
        }
    }
    w.premades = out.premades;
    w.team_stats = out.team_stats;
    w.kda_bounds = out.kda_bounds;
    w.analysed_rev = rev;
}

/// Computes an analysis pass from a snapshot (pure).
pub fn compute(v: &View, premade_threshold: usize) -> Output {
    let mut out = Output::default();
    for p in v.players.values() {
        let a = p
            .history
            .get()
            .and_then(|games| analysis::analyze_games(games, &v.timelines, &p.puuid, analysis::Options::default()))
            .map(Arc::new);
        out.analyses.insert(p.puuid.clone(), a);
        out.met.insert(p.puuid.clone(), met_games(v, p));
    }

    // KDA outliers among the analysed players.
    let kdas: Vec<f64> = out.analyses.values().flatten().map(|a| a.summary.avg_kda).collect();
    if kdas.len() >= IQR_MIN_PLAYERS {
        out.kda_bounds = Some(analysis::iqr_bounds(&kdas, IQR_THRESHOLD));
    }

    // Team numbers.
    for (key, members) in &v.teams {
        let list: Vec<&Analysis> = members.iter().filter_map(|p| out.analyses.get(p).and_then(|a| a.as_deref())).collect();
        if let Some(t) = analysis::analyze_team(&list) {
            out.team_stats.insert(key.clone(), t);
        }
    }

    // Premades: lobby has none (everyone there is a premade by definition).
    if v.stage.phase.is_game() {
        let mut seen = HashSet::new();
        let games: Vec<&Game> =
            v.players.values().filter_map(|p| p.history.get()).flat_map(|h| h.iter()).filter(|g| seen.insert(g.id)).map(|g| g.as_ref()).collect();
        let matches = analysis::premade_matches(games);
        let current: Vec<String> = v.teams.iter().flat_map(|(_, m)| m.iter().cloned()).collect();
        let inferred = analysis::infer_premades(&matches, &current, premade_threshold);
        let team_of = |p: &str| v.teams.iter().find(|(_, m)| m.iter().any(|x| x == p)).map(|(k, _)| k.clone());
        out.premades = analysis::merge_premade_groups(&v.party_groups, &inferred, team_of);
    }
    out
}

/// Games `p` played with the user: games of either loaded history where
/// both played, plus the games of the local records; newest first, at most
/// [`MET_MAX`]. Empty for the user themselves.
pub fn met_games(v: &View, p: &Player) -> Vec<Met> {
    let me = v.self_puuid.as_str();
    if me.is_empty() || p.puuid == me {
        return Vec::new();
    }
    let mut out: Vec<Met> = Vec::new();
    let mine = v.players.get(me).and_then(|x| x.history.get());
    for g in p.history.get().map(|h| h.iter()).into_iter().flatten().chain(mine.map(|h| h.iter()).into_iter().flatten()) {
        if g.participant(me).is_some() && g.participant(&p.puuid).is_some() && !out.iter().any(|m| m.game_id == g.id) {
            out.push(Met { game_id: g.id, game: Some(g.clone()), when_ms: g.created_ms });
        }
    }
    if let Some(saved) = p.saved.get() {
        for e in &saved.games.items {
            if out.iter().any(|m| m.game_id == e.game_id) {
                continue;
            }
            let game = v.extra_games.get(&e.game_id).cloned();
            let when = game.as_ref().map(|g| g.created_ms).unwrap_or(e.update_at);
            out.push(Met { game_id: e.game_id, game, when_ms: when });
        }
    }
    out.sort_by_key(|m| std::cmp::Reverse(m.when_ms));
    out.truncate(MET_MAX);
    out
}

/// "Last ally" / "Last opponent": the latest game met is the latest game
/// of both loaded histories. `Some(true)` = same team.
pub fn last_met(v: &View, p: &Player) -> Option<bool> {
    let m = p.met.first()?;
    let g = m.game.as_ref()?;
    let latest = |x: &Player| x.history.get().and_then(|h| h.first()).map(|g| g.id);
    let me = v.players.get(&v.self_puuid)?;
    if latest(p) != Some(g.id) || latest(me) != Some(g.id) {
        return None;
    }
    let (a, b) = (g.participant(&v.self_puuid)?, g.participant(&p.puuid)?);
    Some(a.team_key == b.team_key)
}

/// Win/loss to judge a player by in the current game: Arena counts a
/// top-half finish as a win, so outside Arena its games are left out
/// (unless the player has played nothing else).
pub fn win_loss(a: &Analysis, arena: bool) -> WinLoss {
    if arena || a.win_loss.normal.count == 0 {
        a.win_loss.all
    } else {
        a.win_loss.normal
    }
}

// ---------------------------------------------------------------- Order

/// Sort rank of a position (§7.2): none 0, top 1, jungle 2, mid 3, bot 4, support 5.
pub fn position_rank(pos: &str) -> u8 {
    match pos {
        "TOP" => 1,
        "JUNGLE" => 2,
        "MIDDLE" => 3,
        "BOTTOM" => 4,
        "UTILITY" => 5,
        _ => 0,
    }
}

/// Team members sorted for display (stable: ties keep the client order).
pub fn order(v: &View, members: &[String], by: OrderBy) -> Vec<String> {
    let mut list: Vec<String> = members.to_vec();
    let get = |p: &String| v.players.get(p);
    let desc = |f: &dyn Fn(&Analysis) -> f64, list: &mut Vec<String>| {
        // Players without analysis go last.
        list.sort_by(|a, b| {
            let x = get(a).and_then(|p| p.analysis.as_deref()).map(f);
            let y = get(b).and_then(|p| p.analysis.as_deref()).map(f);
            match (x, y) {
                (Some(x), Some(y)) => y.partial_cmp(&x).unwrap_or(std::cmp::Ordering::Equal),
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => std::cmp::Ordering::Equal,
            }
        });
    };
    match by {
        OrderBy::Default => {}
        OrderBy::Position => list.sort_by_key(|p| get(p).map(|x| position_rank(x.position())).unwrap_or(0)),
        OrderBy::Premade => list.sort_by_key(|p| match v.premade_of(p) {
            // Grouped first, larger groups first, then by letter.
            Some(i) => (0, std::cmp::Reverse(v.premades[i].len()), i),
            None => (1, std::cmp::Reverse(0), 0),
        }),
        OrderBy::WinRate => desc(&|a| win_loss(a, v.stage.is_cherry()).win_rate, &mut list),
        OrderBy::Kda => desc(&|a| a.summary.avg_kda, &mut list),
        OrderBy::Score => desc(&|a| a.score.total, &mut list),
    }
    list
}

// ---------------------------------------------------------------- Tags

/// Colour family of a tag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    /// Turquoise (self, outstanding).
    Accent,
    /// Green (winning, strong).
    Good,
    /// Red (losing).
    Bad,
    /// Yellow (attention).
    Warn,
    /// Purple (extraordinary, tagged).
    Special,
    /// Grey (informational).
    Neutral,
    /// Colour of premade group `n`.
    Premade(usize),
}

/// Which tag it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TagKind {
    SelfTag,
    Tagged,
    Premade,
    HighWinRate,
    Met,
    Private,
    WinningStreak,
    LosingStreak,
    GreatPerformance,
    SusFlash,
    EasyGank,
    SoloKills,
    KillDamage,
    TeamDamage,
    TeamDamageTaken,
    TeamGold,
    CsPerMinute,
    DamageGold,
    MissingPings,
    Vision,
    Score,
}

/// One tag of a player card.
#[derive(Debug, Clone, PartialEq)]
pub struct Tag {
    pub kind: TagKind,
    pub label: String,
    pub tone: Tone,
    /// Lines of the hover popover.
    pub hint: Vec<String>,
}

fn tag(kind: TagKind, label: impl Into<String>, tone: Tone, hint: Vec<String>) -> Tag {
    Tag { kind, label: label.into(), tone, hint }
}

/// Score breakdown lines.
fn score_lines(a: &Analysis) -> Vec<String> {
    let mut v = vec![trf("Score {score} / {max} over {n} games",
        &[("score", &format!("{:.2}", a.score.total)), ("max", &format!("{:.0}", a.score.max)), ("n", &a.count)],
    )];
    v.extend(
        a.score
            .breakdown()
            .iter()
            .map(|(l, x, m)| trf("{label}: {v} / {max}", &[("label", &tr(l)), ("v", &format!("{x:.2}")), ("max", &format!("{m:.0}"))])),
    );
    v
}

/// Tags of a player card, in Akari's display order (§7.5).
pub fn player_tags(v: &View, p: &Player, t: &TagToggles) -> Vec<Tag> {
    let mut out = Vec::new();
    let is_self = !v.self_puuid.is_empty() && p.puuid == v.self_puuid;
    let a = p.analysis.as_deref();

    if t.self_tag && is_self {
        out.push(tag(TagKind::SelfTag, tr("Self"), Tone::Accent, vec![tr("This is you").into()]));
    }
    if t.tagged && !is_self {
        if let Some(saved) = p.saved.get().filter(|s| !s.tags.is_empty()) {
            let hint = saved
                .tags
                .iter()
                .map(|x| {
                    if x.marked_by_self {
                        trf("Tagged: {tag}", &[("tag", &x.tag)])
                    } else {
                        let by = v.authors.get(&x.self_puuid).map(|s| s.riot_id()).filter(|s| !s.is_empty());
                        trf("Tagged by {author}: {tag}", &[("author", &by.unwrap_or_else(|| tr("another of your accounts").into())), ("tag", &x.tag)])
                    }
                })
                .collect();
            out.push(tag(TagKind::Tagged, tr("Tagged"), Tone::Special, hint));
        }
    }
    if t.premade {
        if let Some(i) = v.premade_of(&p.puuid) {
            let l = analysis::premade_letter(i);
            out.push(tag(
                TagKind::Premade,
                trf("Team {letter}", &[("letter", &l)]),
                Tone::Premade(i),
                vec![trf("They are a premade team. Labeled as Team {letter}.", &[("letter", &l)])],
            ));
        }
    }
    let arena = v.stage.is_cherry();
    if let Some(a) = a {
        let w = win_loss(a, arena);
        if t.win_rate_team && w.count >= 16 && w.win_rate >= 0.85 {
            out.push(tag(
                TagKind::HighWinRate,
                tr("High W/R"),
                Tone::Warn,
                vec![trf("Win rate {rate}% over the last {n} games", &[("rate", &format!("{:.0}", w.win_rate * 100.0)), ("n", &w.count)])],
            ));
        }
    }
    if t.met && !is_self && !p.met.is_empty() {
        let label = match last_met(v, p) {
            Some(true) => tr("Last ally"),
            Some(false) => tr("Last opponent"),
            None => tr("Met"),
        };
        out.push(tag(TagKind::Met, label, Tone::Neutral, vec![trf("Played together in {n} recorded games", &[("n", &p.met.len())])]));
    }
    if t.privacy && p.summoner.get().is_some_and(|s| s.privacy == "PRIVATE") {
        out.push(tag(TagKind::Private, tr("Private"), Tone::Neutral, vec![tr("This player's profile is private").into()]));
    }
    let Some(a) = a else { return out };
    let w = win_loss(a, arena);
    let s = &a.summary;
    if t.winning_streak && w.winning_streak >= 3 {
        out.push(tag(
            TagKind::WinningStreak,
            trf("{n} Wins", &[("n", &w.winning_streak)]),
            Tone::Good,
            vec![trf("{n} wins in a row", &[("n", &w.winning_streak)])],
        ));
    }
    if t.losing_streak && w.losing_streak >= 3 {
        out.push(tag(
            TagKind::LosingStreak,
            trf("{n} Losses", &[("n", &w.losing_streak)]),
            Tone::Bad,
            vec![trf("{n} losses in a row", &[("n", &w.losing_streak)])],
        ));
    }
    if t.great_performance {
        if a.score.extraordinary {
            out.push(tag(TagKind::GreatPerformance, tr("Extraordinary"), Tone::Special, score_lines(a)));
        } else if a.score.outstanding {
            out.push(tag(TagKind::GreatPerformance, tr("Outstanding"), Tone::Accent, score_lines(a)));
        }
    }
    if t.suspicious_flash && a.spells.flash_on_d > 0 && a.spells.flash_on_f > 0 {
        out.push(tag(
            TagKind::SusFlash,
            tr("SusFlash"),
            Tone::Warn,
            vec![trf("Flash on D in {d} games, on F in {f} games", &[("d", &a.spells.flash_on_d), ("f", &a.spells.flash_on_f)])],
        ));
    }
    if t.easy_gank && !p.is_current_jungler() {
        if let Some(x) = a.avg_early_deaths_with_enemy_jungler {
            let label = if x > 2.0 {
                Some((tr("Very easy gank"), Tone::Bad))
            } else if x >= 1.5 {
                Some((tr("Easy gank"), Tone::Warn))
            } else if x < 1.0 {
                Some((tr("Hard to gank"), Tone::Good))
            } else {
                None
            };
            if let Some((l, tone)) = label {
                out.push(tag(TagKind::EasyGank, l, tone, vec![trf("{n} deaths before 15:00 with the enemy jungler involved, per game", &[("n", &format!("{x:.2}"))])]));
            }
        }
    }
    if t.solo_kills {
        if let Some(x) = s.avg_solo_kills.filter(|x| *x > 0.0) {
            out.push(tag(
                TagKind::SoloKills,
                trf("{n} Solo kills", &[("n", &format!("{x:.1}"))]),
                Tone::Good,
                vec![trf("{n} solo kills per game", &[("n", &format!("{x:.2}"))])],
            ));
        }
    }
    if t.kill_damage_efficiency && a.count > 0 {
        let x = s.avg_kill_damage_efficiency;
        let hint = vec![trf("Kill share / damage share: {x}", &[("x", &format!("{x:.2}"))])];
        if x > 1.35 {
            out.push(tag(TagKind::KillDamage, tr("KS"), Tone::Warn, hint));
        } else if x < 0.65 {
            out.push(tag(TagKind::KillDamage, tr("Damage dealer"), Tone::Good, hint));
        }
    }
    let pct = |x: f64| format!("{:.0}%", x * 100.0);
    if t.team_damage {
        out.push(tag(
            TagKind::TeamDamage,
            trf("Dmg {pct}", &[("pct", &pct(s.avg_champion_damage_percentage_of_team))]),
            Tone::Neutral,
            vec![tr("Average share of the team's champion damage").into()],
        ));
    }
    if t.team_damage_taken {
        out.push(tag(
            TagKind::TeamDamageTaken,
            trf("Dmg taken {pct}", &[("pct", &pct(s.avg_damage_taken_percentage_of_team))]),
            Tone::Neutral,
            vec![tr("Average share of the team's damage taken").into()],
        ));
    }
    if t.team_gold {
        out.push(tag(
            TagKind::TeamGold,
            trf("Gold {pct}", &[("pct", &pct(s.avg_gold_percentage_of_team))]),
            Tone::Neutral,
            vec![tr("Average share of the team's gold").into()],
        ));
    }
    if t.cs_per_minute {
        out.push(tag(
            TagKind::CsPerMinute,
            format!("{:.1} CS/min", s.avg_cs_per_minute),
            Tone::Neutral,
            vec![
                trf("{n} CS per minute", &[("n", &format!("{:.2}", s.avg_cs_per_minute))]),
                trf("{pct} of the team's CS", &[("pct", &pct(s.avg_cs_percentage_of_team))]),
            ],
        ));
    }
    if t.damage_gold_efficiency {
        out.push(tag(
            TagKind::DamageGold,
            trf("Dmg-gold {pct}", &[("pct", &pct(s.avg_damage_gold_efficiency))]),
            Tone::Neutral,
            vec![tr("Champion damage per gold earned").into()],
        ));
    }
    if t.enemy_missing_pings {
        if let Some(x) = s.avg_enemy_missing_pings {
            out.push(tag(
                TagKind::MissingPings,
                trf("Missing pings {n}", &[("n", &format!("{x:.1}"))]),
                Tone::Neutral,
                vec![tr("Average \"enemy missing\" pings per game").into()],
            ));
        }
    }
    if t.vision_score {
        out.push(tag(
            TagKind::Vision,
            trf("Vision {n}", &[("n", &format!("{:.1}", s.avg_vision_score))]),
            Tone::Neutral,
            vec![tr("Average vision score").into()],
        ));
    }
    if t.score {
        out.push(tag(TagKind::Score, trf("Score {n}", &[("n", &format!("{:.2}", a.score.total))]), Tone::Accent, score_lines(a)));
    }
    out
}

// ---------------------------------------------------------------- Team header

/// Kind of a premade group in the team header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GroupKind {
    /// A high win-rate member and teammates on winning streaks.
    WinRateTeam,
    /// Every member below 25 % win rate.
    LoseRateTeam,
}

/// A premade group of a team.
#[derive(Debug, Clone, PartialEq)]
pub struct TeamGroup {
    /// Group index (letter).
    pub index: usize,
    pub players: Vec<String>,
    pub kind: Option<GroupKind>,
}

/// Premade groups entirely in `team`, smallest first (Akari's order), with
/// their win-rate / lose-rate flag (the lose-rate flag wins when both
/// apply, as in Akari). Akari stopped counting at the first member without
/// analysis and could still flag the group; here every member must be
/// analysed.
pub fn team_groups(v: &View, team: &str) -> Vec<TeamGroup> {
    let members: Vec<&String> = v.teams.iter().find(|(k, _)| k == team).map(|(_, m)| m.iter().collect()).unwrap_or_default();
    if matches!(v.stage.phase, Phase::Lobby | Phase::Unavailable) {
        return Vec::new();
    }
    let mut out: Vec<TeamGroup> = v
        .premades
        .iter()
        .enumerate()
        .filter(|(_, g)| g.iter().all(|p| members.contains(&p)))
        .map(|(i, g)| {
            let list: Option<Vec<&Analysis>> = g.iter().map(|p| v.players.get(p).and_then(|x| x.analysis.as_deref())).collect();
            let kind = list.and_then(|list| group_kind(&list, v.stage.is_cherry()));
            TeamGroup { index: i, players: g.clone(), kind }
        })
        .collect();
    out.sort_by_key(|g| g.players.len());
    out
}

/// Win-rate / lose-rate flag of a fully analysed group.
pub fn group_kind(list: &[&Analysis], arena: bool) -> Option<GroupKind> {
    if list.len() < 2 {
        return None;
    }
    let w: Vec<WinLoss> = list.iter().map(|a| win_loss(a, arena)).collect();
    let lose = w.iter().all(|w| w.count >= 2 && w.win_rate <= 0.25);
    if lose {
        return Some(GroupKind::LoseRateTeam);
    }
    // The first high win-rate member; the others' winning streaks count.
    let star = w.iter().position(|w| w.win_rate >= 0.9 && w.count >= 13)?;
    let streaks: usize = w.iter().enumerate().filter(|(i, _)| *i != star).map(|(_, w)| w.winning_streak).sum();
    (streaks as f64 / (list.len() - 1) as f64 >= 4.0).then_some(GroupKind::WinRateTeam)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lcu::history::{Participant, Summoner};
    use crate::lcu::ongoing::roster::{Assignment, Stage};
    use crate::lcu::ongoing::Load;

    fn analysis(wr: f64, count: usize, streak: usize, kda: f64) -> Arc<Analysis> {
        let mut a = Analysis { count, ..Default::default() };
        a.win_loss.all = WinLoss { count, win_rate: wr, winning_streak: streak, ..Default::default() };
        a.summary.avg_kda = kda;
        a.summary.avg_kill_damage_efficiency = 1.0;
        Arc::new(a)
    }

    fn player(id: &str, pos: &str, a: Option<Arc<Analysis>>) -> Player {
        Player {
            puuid: id.into(),
            team: "TEAM-100".into(),
            assignment: Some(Assignment { position: pos.into(), ..Default::default() }),
            analysis: a,
            ..Default::default()
        }
    }

    fn view_of(players: Vec<Player>) -> View {
        let ids: Vec<String> = players.iter().map(|p| p.puuid.clone()).collect();
        View {
            stage: Stage { phase: Phase::InGame, ..Default::default() },
            self_puuid: "me".into(),
            teams: vec![("TEAM-100".into(), ids)],
            players: players.into_iter().map(|p| (p.puuid.clone(), p)).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn ordering() {
        let mut v = view_of(vec![
            player("a", "UTILITY", Some(analysis(0.4, 10, 0, 2.0))),
            player("b", "TOP", None),
            player("c", "JUNGLE", Some(analysis(0.6, 10, 0, 5.0))),
            player("d", "", Some(analysis(0.5, 10, 0, 3.0))),
        ]);
        let m: Vec<String> = ["a", "b", "c", "d"].iter().map(|s| s.to_string()).collect();
        assert_eq!(order(&v, &m, OrderBy::Default), m);
        assert_eq!(order(&v, &m, OrderBy::Position), ["d", "b", "c", "a"]);
        assert_eq!(order(&v, &m, OrderBy::WinRate), ["c", "d", "a", "b"]);
        assert_eq!(order(&v, &m, OrderBy::Kda), ["c", "d", "a", "b"]);
        v.premades = vec![vec!["d".into(), "a".into()], vec!["b".into(), "c".into(), "x".into()]];
        assert_eq!(order(&v, &m, OrderBy::Premade), ["b", "c", "a", "d"]);
    }

    #[test]
    fn streak_and_rate_tags() {
        let mut a = (*analysis(0.9, 20, 4, 3.0)).clone();
        a.win_loss.all.losing_streak = 0;
        let mut p = player("x", "TOP", Some(Arc::new(a)));
        p.summoner = Load::Ready(Summoner { privacy: "PRIVATE".into(), ..Default::default() });
        let v = view_of(vec![p.clone(), player("me", "MIDDLE", None)]);
        let kinds: Vec<TagKind> = player_tags(&v, &p, &TagToggles::default()).iter().map(|t| t.kind).collect();
        assert_eq!(kinds, vec![TagKind::HighWinRate, TagKind::Private, TagKind::WinningStreak]);
        // Self tag only on the user's card.
        let me = v.players["me"].clone();
        assert_eq!(player_tags(&v, &me, &TagToggles::default())[0].kind, TagKind::SelfTag);
        // Toggles off.
        let off = TagToggles { win_rate_team: false, privacy: false, winning_streak: false, ..Default::default() };
        assert!(player_tags(&v, &p, &off).is_empty());
    }

    #[test]
    fn arena_games_left_out_of_other_modes() {
        let mut a = (*analysis(0.9, 20, 5, 3.0)).clone();
        a.win_loss.normal = WinLoss { count: 10, win_rate: 0.4, ..Default::default() };
        assert_eq!(win_loss(&a, false).count, 10);
        assert_eq!(win_loss(&a, true).count, 20);
        // Only Arena games: the whole record.
        a.win_loss.normal = WinLoss::default();
        assert_eq!(win_loss(&a, false).count, 20);
        // No "High W/R" or streak from the Arena games in a normal game.
        a.win_loss.normal = WinLoss { count: 20, win_rate: 0.5, ..Default::default() };
        let p = player("x", "TOP", Some(Arc::new(a)));
        let v = view_of(vec![p.clone()]);
        assert!(player_tags(&v, &p, &TagToggles::default()).is_empty());
    }

    #[test]
    fn gank_and_kill_share_tags() {
        let mut a = (*analysis(0.5, 10, 0, 3.0)).clone();
        a.avg_early_deaths_with_enemy_jungler = Some(2.5);
        a.summary.avg_kill_damage_efficiency = 1.5;
        a.spells.flash_on_d = 2;
        a.spells.flash_on_f = 1;
        let p = player("x", "TOP", Some(Arc::new(a.clone())));
        let v = view_of(vec![p.clone()]);
        let tags = player_tags(&v, &p, &TagToggles::default());
        let labels: Vec<&str> = tags.iter().map(|t| t.label.as_str()).collect();
        assert_eq!(labels, vec!["SusFlash", "Very easy gank", "KS"]);
        // The current jungler gets no gank tag.
        let j = player("j", "JUNGLE", Some(Arc::new(a.clone())));
        assert!(!player_tags(&v, &j, &TagToggles::default()).iter().any(|t| t.kind == TagKind::EasyGank));
        // 1.0..1.5 shows nothing; < 1 is hard to gank.
        a.avg_early_deaths_with_enemy_jungler = Some(1.2);
        let p = player("x", "TOP", Some(Arc::new(a.clone())));
        assert!(!player_tags(&v, &p, &TagToggles::default()).iter().any(|t| t.kind == TagKind::EasyGank));
        a.avg_early_deaths_with_enemy_jungler = Some(0.5);
        let p = player("x", "TOP", Some(Arc::new(a)));
        assert!(player_tags(&v, &p, &TagToggles::default()).iter().any(|t| t.label == "Hard to gank"));
    }

    #[test]
    fn premade_tag_and_groups() {
        let mut v = view_of(vec![
            player("a", "", Some(analysis(0.95, 20, 0, 3.0))),
            player("b", "", Some(analysis(0.6, 10, 5, 3.0))),
            player("c", "", Some(analysis(0.2, 10, 0, 3.0))),
        ]);
        v.premades = vec![vec!["a".into(), "b".into()]];
        let a = v.players["a"].clone();
        let t = player_tags(&v, &a, &TagToggles::default());
        assert_eq!(t[0].label, "Team A");
        assert_eq!(t[0].tone, Tone::Premade(0));
        let g = team_groups(&v, "TEAM-100");
        assert_eq!(g.len(), 1);
        assert_eq!(g[0].kind, Some(GroupKind::WinRateTeam));
        // Lose-rate team.
        let l1 = analysis(0.2, 5, 0, 1.0);
        let l2 = analysis(0.25, 4, 0, 1.0);
        assert_eq!(group_kind(&[&l1, &l2], false), Some(GroupKind::LoseRateTeam));
        let l3 = analysis(0.2, 1, 0, 1.0);
        assert_eq!(group_kind(&[&l1, &l3], false), None);
        // No chips in lobby.
        v.stage.phase = Phase::Lobby;
        assert!(team_groups(&v, "TEAM-100").is_empty());
    }

    #[test]
    fn met_games_and_last_ally() {
        let part = |p: &str, team: &str| Participant { puuid: p.into(), team_key: team.into(), ..Default::default() };
        let g1 = Arc::new(Game { id: 1, created_ms: 100, participants: vec![part("me", "TEAM-100"), part("x", "TEAM-100")], ..Default::default() });
        let g2 = Arc::new(Game { id: 2, created_ms: 50, participants: vec![part("me", "TEAM-100"), part("x", "TEAM-200")], ..Default::default() });
        let g3 = Arc::new(Game { id: 3, created_ms: 10, participants: vec![part("x", "TEAM-100")], ..Default::default() });
        let mut x = player("x", "", None);
        x.history = Load::Ready(Arc::new(vec![g1.clone(), g3]));
        let mut me = player("me", "", None);
        me.history = Load::Ready(Arc::new(vec![g1, g2]));
        let mut v = view_of(vec![x.clone(), me]);
        let met = met_games(&v, &x);
        assert_eq!(met.iter().map(|m| m.game_id).collect::<Vec<_>>(), vec![1, 2]);
        x.met = met;
        v.players.insert("x".into(), x.clone());
        assert_eq!(last_met(&v, &x), Some(true));
        assert!(met_games(&v, &v.players["me"].clone()).is_empty());
    }

    #[test]
    fn premades_inferred_in_game_only() {
        let part = |p: &str| Participant { puuid: p.into(), team_key: "TEAM-100".into(), team_id: 100, ..Default::default() };
        let games: Vec<Arc<Game>> =
            (0..5).map(|i| Arc::new(Game { id: i, participants: vec![part("a"), part("b"), part("z")], ..Default::default() })).collect();
        let mut a = player("a", "", None);
        a.history = Load::Ready(Arc::new(games));
        let b = player("b", "", None);
        let mut v = view_of(vec![a, b, player("c", "", None)]);
        let out = compute(&v, 5);
        assert_eq!(out.premades, vec![vec!["a".to_string(), "b".to_string()]]);
        assert!(compute(&v, 6).premades.is_empty());
        v.stage.phase = Phase::Lobby;
        assert!(compute(&v, 5).premades.is_empty());
    }
}
