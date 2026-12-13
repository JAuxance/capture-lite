//! Player card of the ongoing game page (§7.4), top to bottom: header
//! (champion, summoner level, Riot ID in the premade colour, ⋮ menu,
//! ranked solo / flex), stats (win rate, KDA with outlier colouring,
//! position), jungle pathing, tags, champion strip, and the compact match
//! list (36 px rows; a click opens the details).

use super::{premade_color, tone_color};
use crate::app::league::history::{fmt_date, outcome_color, position_name};
use crate::app::league::widgets::asset_image;
use crate::i18n::{tr, trf};
use crate::lcu::analysis::{self, Analysis, JungleProfile};
use crate::lcu::history::{Game, Outcome, Ranked};
use crate::lcu::ongoing::insight::{self, TagKind};
use crate::lcu::ongoing::{ChampionUsage, Config, Load, Player, View};
use crate::lcu::{analysis::ChampionStats, assets};
use crate::theme::{self, p, Kind};
use eframe::egui::{self, pos2, vec2, Align2, Color32, FontId, Margin, Rect, RichText, Rounding, Sense, Stroke, Ui};
use egui_phosphor::regular as ic;
use std::sync::Arc;

/// Height of a match row.
const ROW_H: f32 = 36.0;

/// What the user asked for on a card.
pub(super) enum Action {
    /// Open the tag editor for a player.
    Tag(String),
    /// Open the player's match history.
    History(String),
    /// Reload everything about the player.
    Reload(String),
    /// Open the details of a game (from the player's card).
    Details(Arc<Game>, String),
    /// Switch the jungle block between this champion and all champions.
    ToggleJungle(String),
}

/// Short label of a position.
fn position_short(pos: &str) -> &'static str {
    match pos {
        "TOP" => "TOP",
        "JUNGLE" => "JG",
        "MIDDLE" => "MID",
        "BOTTOM" => "BOT",
        "UTILITY" => "SUP",
        _ => "",
    }
}

/// UI name of a ranked queue type.
fn ranked_queue_name(q: &str) -> &str {
    match q {
        "RANKED_SOLO_5x5" => tr("Solo/Duo"),
        "RANKED_FLEX_SR" => tr("Flex"),
        "RANKED_TFT" => "TFT",
        "RANKED_TFT_DOUBLE_UP" => "TFT Double Up",
        "RANKED_TFT_TURBO" => "TFT Hyper Roll",
        "CHERRY" => tr("Arena"),
        other => other,
    }
}

/// Arena placement: `1st`, `2nd`, `3rd`, `4th`... (at most 8).
fn ordinal(n: i64) -> String {
    match n {
        1 => tr("1st").into(),
        2 => tr("2nd").into(),
        3 => tr("3rd").into(),
        _ => trf("{n}th", &[("n", &n)]),
    }
}

/// Result text of a match row (W / L / R / Abrt, `-` in the practice tool,
/// the placement in Arena).
pub fn result_text(g: &Game, outcome: Outcome, placement: i64) -> String {
    if g.mode == "PRACTICETOOL" {
        return "-".into();
    }
    if g.is_cherry() && placement > 0 {
        return ordinal(placement);
    }
    match outcome {
        Outcome::Win => tr("W").into(),
        Outcome::Loss => tr("L||loss").into(),
        Outcome::Remake => tr("R").into(),
        Outcome::Abort => tr("Abrt").into(),
    }
}

/// Colour of a win rate (green from 53 %, red up to 47 %).
fn wr_color(wr: f64) -> Color32 {
    let c = p();
    if wr >= 0.53 {
        c.green
    } else if wr <= 0.47 {
        c.red
    } else {
        c.text
    }
}

/// Draws one card in a `w` × `h` area.
pub(super) fn ui(ui: &mut Ui, v: &View, pl: &Player, cfg: &Config, w: f32, h: f32, jungle_all: bool) -> Option<Action> {
    let c = p();
    let mut act = None;
    let is_self = pl.puuid == v.self_puuid;
    let border = if is_self { c.accent.gamma_multiply(0.55) } else { c.separator };
    egui::Frame::none()
        .fill(c.group)
        .rounding(Rounding::same(12.0))
        .stroke(Stroke::new(1.0_f32, border))
        .inner_margin(Margin::same(10.0))
        .show(ui, |ui| {
            ui.set_width(w - 22.0);
            ui.set_height(h - 22.0);
            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
            header(ui, v, pl, is_self, &mut act);
            stats(ui, v, pl);
            if let Some(a) = pl.analysis.as_deref() {
                let show = cfg.show_jungle_pathing && (pl.is_current_jungler() || cfg.jungle_pathing_for_all);
                if show {
                    jungle(ui, pl, a, jungle_all, &mut act);
                }
            }
            tags(ui, v, pl, cfg);
            champion_usage(ui, pl, cfg.champion_usage);
            ui.add_space(2.0);
            matches(ui, pl, cfg.history_item_border, &mut act);
        });
    act
}

/// Champion, summoner level, Riot ID, menu and ranks.
fn header(ui: &mut Ui, v: &View, pl: &Player, is_self: bool, act: &mut Option<Action>) {
    let c = p();
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        let icon = if pl.champion_id > 0 {
            assets::champion_icon(pl.champion_id)
        } else {
            assets::profile_icon(pl.summoner.get().map(|s| s.profile_icon).unwrap_or(0))
        };
        let r = asset_image(ui, &icon, 44.0, 10.0);
        if let Some(level) = pl.summoner.get().map(|s| s.level).filter(|l| *l > 0) {
            let g = ui.painter().layout_no_wrap(level.to_string(), FontId::new(10.0, theme::bold_family()), c.text);
            let badge = Rect::from_center_size(r.rect.center_bottom() - vec2(0.0, 2.0), vec2(g.size().x + 10.0, 15.0));
            ui.painter().rect_filled(badge, Rounding::same(7.5), c.control);
            ui.painter().rect_stroke(badge, Rounding::same(7.5), Stroke::new(1.0_f32, c.separator));
            let gs = g.size();
            ui.painter().galley(badge.center() - gs / 2.0, g, c.text);
        }
        let hover = if pl.champion_id > 0 {
            trf("{champion} · open match history", &[("champion", &assets::champion(pl.champion_id))])
        } else {
            tr("Open match history").into()
        };
        if r.on_hover_text(hover).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            *act = Some(Action::History(pl.puuid.clone()));
        }
        let inner_w = ui.available_width() - 26.0;
        ui.allocate_ui_with_layout(vec2(inner_w, 44.0), egui::Layout::top_down(egui::Align::Min), |ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            ui.set_width(inner_w);
            let premade = v.premade_of(&pl.puuid);
            let name_color = premade.map(premade_color).unwrap_or(c.text);
            let (name, tag) = match pl.summoner.get() {
                Some(s) => (if s.game_name.is_empty() { tr("Unknown").into() } else { s.game_name.clone() }, s.tag_line.clone()),
                None => (if matches!(pl.summoner, Load::Failed(_)) { tr("Unknown player").into() } else { tr("Loading…").into() }, String::new()),
            };
            let mut job = egui::text::LayoutJob::default();
            job.append(&name, 0.0, egui::TextFormat::simple(FontId::new(13.5, theme::bold_family()), name_color));
            if !tag.is_empty() {
                job.append(&format!(" #{tag}"), 0.0, egui::TextFormat::simple(FontId::proportional(12.0), c.text3));
            }
            job.wrap = egui::text::TextWrapping::truncate_at_width(inner_w);
            ui.label(job);
            ranks(ui, &pl.ranked);
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
            ui.menu_button(RichText::new(ic::DOTS_THREE_VERTICAL).size(16.0).color(c.text2), |ui| {
                if !is_self && ui.button(format!("{}  {}", ic::TAG, tr("Tag player"))).clicked() {
                    *act = Some(Action::Tag(pl.puuid.clone()));
                    ui.close_menu();
                }
                if ui.button(format!("{}  {}", ic::CLOCK_COUNTER_CLOCKWISE, tr("Open match history"))).clicked() {
                    *act = Some(Action::History(pl.puuid.clone()));
                    ui.close_menu();
                }
                if ui.button(format!("{}  {}", ic::ARROW_CLOCKWISE, tr("Reload"))).clicked() {
                    *act = Some(Action::Reload(pl.puuid.clone()));
                    ui.close_menu();
                }
            });
        });
    });
}

/// Solo / flex line with the full ranked table on hover.
fn ranks(ui: &mut Ui, r: &Load<Ranked>) {
    match r {
        Load::Ready(r) => {
            let (solo, flex) = (r.solo(), r.flex());
            let resp = ui.label(theme::secondary(trf("Solo {solo}  ·  Flex {flex}", &[("solo", &solo.short()), ("flex", &flex.short())]), 11.5));
            resp.on_hover_ui(|ui| {
                ui.label(theme::bold(tr("Ranked"), 13.0));
                egui::Grid::new("ranked-table").num_columns(3).spacing(vec2(14.0, 3.0)).show(ui, |ui| {
                    for q in &r.queues {
                        if !q.is_ranked() && q.wins + q.losses == 0 {
                            continue;
                        }
                        ui.label(theme::secondary(ranked_queue_name(&q.queue), 12.0));
                        ui.label(theme::text(q.label(), 12.0));
                        let record = if q.losses > 0 {
                            trf("{w}W {l}L · {rate}%", &[("w", &q.wins), ("l", &q.losses), ("rate", &format!("{:.0}", q.win_rate() * 100.0))])
                        } else if q.wins > 0 {
                            trf("{n} wins", &[("n", &q.wins)])
                        } else {
                            String::new()
                        };
                        ui.label(theme::secondary(record, 12.0));
                        ui.end_row();
                    }
                });
                if r.queues.iter().all(|q| !q.is_ranked() && q.wins + q.losses == 0) {
                    ui.label(theme::secondary(tr("No ranked games this season"), 12.0));
                }
            });
        }
        Load::Failed(_) => {
            ui.label(theme::secondary(tr("Ranks unavailable"), 11.5));
        }
        _ => {
            ui.label(theme::secondary(tr("Ranks: loading…"), 11.5));
        }
    }
}

/// Height of the caption and of the value of a stat cell.
const CAPTION_H: f32 = 14.0;
const VALUE_H: f32 = 20.0;

/// Small caption over a value. Both have a fixed height and the value is
/// centred in its line, so the three cells of a card share the same two
/// lines whatever they hold (text, spinner, coloured label).
fn cell(ui: &mut Ui, w: f32, caption: &str, add: impl FnOnce(&mut Ui)) -> egui::Response {
    ui.allocate_ui_with_layout(vec2(w, CAPTION_H + VALUE_H), egui::Layout::top_down(egui::Align::Min), |ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        ui.set_width(w);
        ui.set_height(CAPTION_H + VALUE_H);
        let (cap, _) = ui.allocate_exact_size(vec2(w, CAPTION_H), Sense::hover());
        ui.painter().text(cap.left_center(), Align2::LEFT_CENTER, caption, FontId::proportional(10.5), p().text2);
        ui.allocate_ui_with_layout(vec2(w, VALUE_H), egui::Layout::left_to_right(egui::Align::Center), |ui| {
            ui.set_height(VALUE_H);
            ui.spacing_mut().item_spacing.x = 4.0;
            add(ui);
        });
    })
    .response
}

/// Win rate, KDA and position.
fn stats(ui: &mut Ui, v: &View, pl: &Player) {
    let c = p();
    let w = ((ui.available_width() - 12.0) / 3.0).floor();
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        let a = pl.analysis.as_deref();
        // Win rate.
        let r = cell(ui, w, tr("Win rate"), |ui| match a {
            Some(a) if a.win_loss.cherry.base.count > 0 && v.stage.is_cherry() => {
                let ch = a.win_loss.cherry;
                ui.label(RichText::new(format!("{:.0}%", ch.base.win_rate * 100.0)).font(FontId::new(14.0, theme::bold_family())).color(wr_color(ch.base.win_rate)));
            }
            Some(a) => {
                let wl = insight::win_loss(a, v.stage.is_cherry());
                ui.label(RichText::new(format!("{:.0}%", wl.win_rate * 100.0)).font(FontId::new(14.0, theme::bold_family())).color(wr_color(wl.win_rate)));
                ui.label(theme::secondary(format!("({})", wl.count), 11.0));
            }
            None => placeholder_value(ui, pl),
        });
        if let Some(a) = a {
            let wl = insight::win_loss(a, v.stage.is_cherry());
            let mut text = trf("In the recent {n} games, this player's win rate is {rate}%: {wins} wins and {losses} losses.",
                &[("n", &wl.count), ("rate", &format!("{:.0}", wl.win_rate * 100.0)), ("wins", &wl.wins), ("losses", &wl.losses)],
            );
            let ch = a.win_loss.cherry;
            if ch.base.count > 0 {
                text.push('\n');
                text.push_str(&trf("Arena: {n} games, {half}% in the top half, {first}% first, average place {avg}.",
                    &[
                        ("n", &ch.base.count),
                        ("half", &format!("{:.0}", ch.top_half_rate * 100.0)),
                        ("first", &format!("{:.0}", ch.top1_rate * 100.0)),
                        ("avg", &format!("{:.1}", ch.avg_placement)),
                    ],
                ));
            }
            r.on_hover_text(text);
        }
        // KDA with the outlier colours.
        let r = cell(ui, w, "KDA", |ui| match a {
            Some(a) => {
                let k = a.summary.avg_kda;
                let color = match v.kda_bounds {
                    Some((lo, _)) if k < lo => c.red,
                    Some((_, hi)) if k > hi => c.green,
                    _ => c.text,
                };
                ui.label(RichText::new(format!("{k:.2}")).font(FontId::new(14.0, theme::bold_family())).color(color));
            }
            None => placeholder_value(ui, pl),
        });
        if let Some(a) = a {
            let n = a.count.max(1) as f64;
            let s = &a.summary;
            r.on_hover_text(trf("{k} / {d} / {a} per game\nKDA {kda} · variation {cv}\nColoured when far from the other players' KDA",
                &[
                    ("k", &format!("{:.1}", s.kills as f64 / n)),
                    ("d", &format!("{:.1}", s.deaths as f64 / n)),
                    ("a", &format!("{:.1}", s.assists as f64 / n)),
                    ("kda", &format!("{:.2}", s.avg_kda)),
                    ("cv", &format!("{:.2}", s.kda_cv)),
                ],
            ));
        }
        // Position.
        let r = cell(ui, w, tr("Position"), |ui| {
            {
                // An autofilled player's position is written in the warning
                // colour; "Fill" is spelled out only where the cell has the
                // room (a long word would push the card wider than its row).
                let autofilled = pl.assignment.as_ref().is_some_and(|x| x.autofilled);
                let cur = pl.position();
                let measure = |t: &str, size: f32| ui.painter().layout_no_wrap(t.to_string(), FontId::new(size, theme::bold_family()), c.text).size().x;
                if autofilled && measure(tr("Fill"), 12.0) + 8.0 + measure(position_short(cur), 14.0) <= w {
                    theme::pill(ui, tr("Fill"), c.yellow);
                }
                if !cur.is_empty() {
                    ui.label(RichText::new(position_short(cur)).font(FontId::new(14.0, theme::bold_family())).color(if autofilled { c.yellow } else { c.text }));
                }
                let more = match pl.assignment.as_ref().and_then(|x| x.role.as_ref()) {
                    Some(role) => [role.primary.as_str(), role.secondary.as_str()]
                        .iter()
                        .filter(|p| !p.is_empty() && **p != "NONE" && **p != "UNSELECTED")
                        .map(|p| position_short(p))
                        .filter(|s| !s.is_empty())
                        .collect::<Vec<_>>(),
                    None => a
                        .and_then(|a| a.positions.as_ref())
                        .map(|p| p.ranked().iter().take(3).map(|(p, _)| position_short(p)).collect())
                        .unwrap_or_default(),
                };
                if !more.is_empty() {
                    ui.add(egui::Label::new(theme::secondary(more.join(" "), 11.0)).truncate());
                } else if cur.is_empty() {
                    ui.label(theme::secondary("—", 14.0));
                }
            }
        });
        let mut lines: Vec<String> = Vec::new();
        if let Some(x) = &pl.assignment {
            if !pl.position().is_empty() {
                lines.push(trf("Plays {position}", &[("position", &position_name(pl.position()))]));
            }
            if let Some(role) = &x.role {
                let reason = match role.reason.as_str() {
                    "PRIMARY" => tr("first choice"),
                    "SECONDARY" => tr("second choice"),
                    "FILL_PRIMARY" => tr("fill, first choice"),
                    "FILL_SECONDARY" => tr("fill, second choice"),
                    "AUTOFILL" => tr("autofilled"),
                    _ => "",
                };
                if !reason.is_empty() {
                    lines.push(trf("Assigned: {reason}", &[("reason", &reason)]));
                }
                let (p1, p2) = (position_name(&role.primary), position_name(&role.secondary));
                if !p1.is_empty() {
                    lines.push(if p2.is_empty() {
                        trf("Chose {first}", &[("first", &p1)])
                    } else {
                        trf("Chose {first}, then {second}", &[("first", &p1), ("second", &p2)])
                    });
                }
            } else if x.autofilled {
                lines.push(tr("Autofilled").into());
            }
        }
        if let Some(pos) = a.and_then(|a| a.positions.as_ref()) {
            let t = pos.ranked().iter().map(|(p, n)| format!("{} {n}", position_name(p))).collect::<Vec<_>>().join(" · ");
            if !t.is_empty() {
                lines.push(trf("Recent games: {positions}", &[("positions", &t)]));
            }
        }
        if !lines.is_empty() {
            r.on_hover_text(lines.join("\n"));
        }
    });
}

/// Value shown while there is no analysis.
fn placeholder_value(ui: &mut Ui, pl: &Player) {
    match &pl.history {
        Load::Loading | Load::Idle => {
            ui.add(egui::Spinner::new().size(13.0));
        }
        _ => {
            ui.label(theme::secondary("—", 14.0));
        }
    }
}

/// Jungle pathing block: preference, zone shares, early ganks.
fn jungle(ui: &mut Ui, pl: &Player, a: &Analysis, all: bool, act: &mut Option<Action>) {
    let c = p();
    let this: Option<&JungleProfile> = a.champions.get(&pl.champion_id).and_then(|s| s.jungle.as_ref());
    let profile = if all || this.is_none() { a.jungle.as_ref() } else { this };
    let Some(j) = profile.filter(|j| j.games > 0) else { return };
    egui::Frame::none().fill(c.control).rounding(Rounding::same(8.0)).inner_margin(Margin::symmetric(8.0, 6.0)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 3.0;
        ui.horizontal(|ui| {
            ui.label(theme::bold(tr("Jungle"), 12.0));
            let (pref, pct) = analysis::jungle_preference(j.top_share, j.mid_share, j.bot_share);
            let text = match pct {
                Some(p) => format!("{} {p}%", pref.label()),
                None => pref.label().to_string(),
            };
            ui.label(RichText::new(text).size(12.0).color(c.accent));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if this.is_some() {
                    let label = if all { tr("All") } else { tr("This") };
                    let r = ui.add(egui::Label::new(RichText::new(label).size(11.0).color(c.text2)).sense(Sense::click()));
                    if r.on_hover_text(tr("Switch between this champion and every champion")).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        *act = Some(Action::ToggleJungle(pl.puuid.clone()));
                    }
                }
            });
        });
        // Zone share bar: top / mid / bot.
        let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 7.0), Sense::hover());
        let mut x = rect.left();
        for (share, color) in [(j.top_share, c.purple), (j.mid_share, c.accent), (j.bot_share, c.yellow)] {
            let w = rect.width() * share.clamp(0.0, 1.0) as f32;
            ui.painter().rect_filled(Rect::from_min_size(pos2(x, rect.top()), vec2(w, rect.height())), Rounding::same(2.0), color.gamma_multiply(0.8));
            x += w;
        }
        resp.on_hover_text(trf("Time and takedowns in the first 14 minutes, over {n} games\nTop {top}% · Mid {mid}% · Bot {bot}%\nGanks per game: top {gtop} · mid {gmid} · bot {gbot}",
            &[
                ("n", &j.games),
                ("top", &format!("{:.0}", j.top_share * 100.0)),
                ("mid", &format!("{:.0}", j.mid_share * 100.0)),
                ("bot", &format!("{:.0}", j.bot_share * 100.0)),
                ("gtop", &format!("{:.1}", j.avg_top_ganks)),
                ("gmid", &format!("{:.1}", j.avg_mid_ganks)),
                ("gbot", &format!("{:.1}", j.avg_bot_ganks)),
            ],
        ));
        ui.label(theme::secondary(
            trf("Lvl 3 gank {l3}% · Lvl 4 gank {l4}% · {n} games",
                &[
                    ("l3", &format!("{:.0}", j.early_ganks.level3_rate * 100.0)),
                    ("l4", &format!("{:.0}", j.early_ganks.level4_rate * 100.0)),
                    ("n", &j.games),
                ],
            ),
            11.0,
        ));
    });
}

/// Tag pills with their popovers.
fn tags(ui: &mut Ui, v: &View, pl: &Player, cfg: &Config) {
    let list = insight::player_tags(v, pl, &cfg.tags);
    if list.is_empty() {
        return;
    }
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
        for t in list {
            let r = theme::pill(ui, &t.label, tone_color(t.tone));
            if t.kind == TagKind::Met {
                r.on_hover_ui(|ui| met_popover(ui, v, pl));
            } else {
                r.on_hover_ui(|ui| {
                    ui.set_max_width(300.0);
                    for (i, line) in t.hint.iter().enumerate() {
                        ui.label(if i == 0 { theme::text(line, 12.5) } else { theme::secondary(line, 12.0) });
                    }
                });
            }
        }
    });
}

/// Games played with the user (the "Met" popover).
fn met_popover(ui: &mut Ui, v: &View, pl: &Player) {
    let c = p();
    ui.label(theme::bold(trf("Played together: {n} games", &[("n", &pl.met.len())]), 13.0));
    egui::Grid::new(("met", pl.puuid.as_str())).num_columns(5).spacing(vec2(10.0, 3.0)).show(ui, |ui| {
        for m in pl.met.iter().take(10) {
            ui.label(theme::secondary(super::super::history::fmt_date(m.when_ms), 11.5));
            match &m.game {
                Some(g) => {
                    let (me, them) = (g.participant(&v.self_puuid), g.participant(&pl.puuid));
                    match (me, them) {
                        (Some(me), Some(them)) => {
                            ui.label(RichText::new(result_text(g, me.outcome, me.subteam_placement)).size(12.0).color(outcome_color(me.outcome)));
                            let side = if me.team_key == them.team_key { tr("Ally") } else { tr("Opponent") };
                            ui.label(theme::text(side, 12.0));
                            ui.label(theme::secondary(
                                trf("You {champion} {k}/{d}/{a}",
                                    &[("champion", &assets::champion(me.champion_id)), ("k", &me.kills), ("d", &me.deaths), ("a", &me.assists)],
                                ),
                                11.5,
                            ));
                            ui.label(theme::secondary(
                                trf("Them {champion} {k}/{d}/{a}",
                                    &[("champion", &assets::champion(them.champion_id)), ("k", &them.kills), ("d", &them.deaths), ("a", &them.assists)],
                                ),
                                11.5,
                            ));
                        }
                        _ => {
                            ui.label(theme::secondary(assets::queue(g.queue_id), 11.5));
                            ui.label("");
                            ui.label("");
                            ui.label("");
                        }
                    }
                }
                None => {
                    ui.label(RichText::new(trf("Game {id}", &[("id", &m.game_id)])).size(11.5).color(c.text3));
                    ui.label("");
                    ui.label("");
                    ui.label("");
                }
            }
            ui.end_row();
        }
    });
    if pl.met.len() > 10 {
        ui.label(theme::secondary(trf("and {n} more", &[("n", &(pl.met.len() - 10))]), 11.5));
    }
}

/// Champion strip: recent champions or top masteries.
fn champion_usage(ui: &mut Ui, pl: &Player, mode: ChampionUsage) {
    let c = p();
    let size = ((ui.available_width() - 8.0 * 4.0) / 9.0).clamp(16.0, 24.0);
    let mastery = pl.mastery.get();
    match mode {
        ChampionUsage::None => {}
        ChampionUsage::Recent => {
            let Some(a) = pl.analysis.as_deref() else { return };
            let list: Vec<&ChampionStats> = a.champions_by_games().into_iter().take(9).collect();
            if list.is_empty() {
                return;
            }
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                for s in list {
                    let r = asset_image(ui, &assets::champion_icon(s.champion_id), size, size / 2.0);
                    // Ring: blue when winning at least half the games, red otherwise.
                    let ring = if s.win_loss.all.win_rate >= 0.5 { c.accent } else { c.red };
                    ui.painter().circle_stroke(r.rect.center(), size / 2.0, Stroke::new(1.5_f32, ring));
                    let m = mastery.and_then(|m| m.iter().find(|m| m.champion_id == s.champion_id));
                    if m.is_some_and(|m| m.level >= 60) {
                        ui.painter().text(r.rect.right_top() + vec2(-2.0, 2.0), Align2::CENTER_CENTER, ic::STAR, FontId::proportional(9.0), c.yellow);
                    }
                    r.on_hover_ui(|ui| champion_popover(ui, s, m));
                }
            });
        }
        ChampionUsage::Mastery => {
            let Some(list) = mastery else { return };
            if list.is_empty() {
                return;
            }
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                for m in list.iter().take(9) {
                    let r = asset_image(ui, &assets::champion_icon(m.champion_id), size, size / 2.0);
                    r.on_hover_text(format!(
                        "{}\n{}",
                        assets::champion(m.champion_id),
                        trf("Mastery level {level} · {points} points", &[("level", &m.level), ("points", &m.points)])
                    ));
                }
            });
        }
    }
}

/// Popover of a champion of the strip.
fn champion_popover(ui: &mut Ui, s: &ChampionStats, m: Option<&crate::lcu::history::Mastery>) {
    ui.label(theme::bold(assets::champion(s.champion_id), 13.0));
    let w = s.win_loss.all;
    ui.label(theme::text(
        trf("{n} games · {rate}% win rate ({w}W {l}L)",
            &[("n", &s.count), ("rate", &format!("{:.0}", w.win_rate * 100.0)), ("w", &w.wins), ("l", &w.losses)],
        ),
        12.0,
    ));
    ui.label(theme::text(
        trf("KDA {kda} · {cs} CS/min · {dmg} damage/min",
            &[
                ("kda", &format!("{:.2}", s.summary.avg_kda)),
                ("cs", &format!("{:.1}", s.summary.avg_cs_per_minute)),
                ("dmg", &format!("{:.0}", s.summary.avg_champion_damage_per_minute)),
            ],
        ),
        12.0,
    ));
    ui.label(theme::text(trf("Score {score} / {max}", &[("score", &format!("{:.1}", s.score.total)), ("max", &format!("{:.0}", s.score.max))]), 12.0));
    if let Some(pos) = &s.positions {
        let t = pos.ranked().iter().map(|(p, n)| format!("{} {n}", position_name(p))).collect::<Vec<_>>().join(" · ");
        if !t.is_empty() {
            ui.label(theme::secondary(t, 11.5));
        }
    }
    if s.win_loss.cherry.base.count > 0 {
        ui.label(theme::secondary(
            trf("Arena: average place {avg}, {first}% first",
                &[("avg", &format!("{:.1}", s.win_loss.cherry.avg_placement)), ("first", &format!("{:.0}", s.win_loss.cherry.top1_rate * 100.0))],
            ),
            11.5,
        ));
    }
    if let Some(m) = m {
        ui.label(theme::secondary(trf("Mastery level {level} · {points} points", &[("level", &m.level), ("points", &m.points)]), 11.5));
    }
}

/// Compact match list filling the rest of the card.
fn matches(ui: &mut Ui, pl: &Player, border: bool, act: &mut Option<Action>) {
    let c = p();
    match &pl.history {
        Load::Idle | Load::Loading => {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(theme::secondary(tr("Loading…"), 12.0));
            });
        }
        Load::Failed(e) => {
            ui.label(RichText::new(tr("Unable to load")).size(12.0).color(c.red)).on_hover_text(e);
            if theme::button(ui, Kind::Secondary, Some(ic::ARROW_CLOCKWISE), tr("Reload")).clicked() {
                *act = Some(Action::Reload(pl.puuid.clone()));
            }
        }
        Load::Ready(games) if games.is_empty() => {
            ui.label(theme::secondary(tr("No matches found for this queue"), 12.0));
        }
        Load::Ready(games) => {
            let games = games.clone();
            egui::ScrollArea::vertical().id_salt(("ongoing-matches", pl.puuid.as_str())).auto_shrink([false, false]).show_rows(
                ui,
                ROW_H,
                games.len(),
                |ui, range| {
                    ui.spacing_mut().item_spacing.y = 3.0;
                    for g in &games[range] {
                        if let Some(a) = match_row(ui, pl, g, border) {
                            *act = Some(a);
                        }
                    }
                },
            );
        }
    }
}

/// One match row: champion, queue, date, result, K/D/A.
fn match_row(ui: &mut Ui, pl: &Player, g: &Arc<Game>, border: bool) -> Option<Action> {
    let c = p();
    let me = g.participant(&pl.puuid)?;
    let w = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(vec2(w, ROW_H - 3.0), Sense::click());
    let color = outcome_color(me.outcome);
    let hov = theme::anim::flag(ui.ctx(), resp.id.with("hov"), resp.hovered(), theme::anim::FAST);
    let fill = theme::lerp_color(color.gamma_multiply(0.10), color.gamma_multiply(0.20), hov);
    let painter = ui.painter();
    painter.rect_filled(rect, Rounding::same(6.0), fill);
    if border {
        painter.rect_stroke(rect, Rounding::same(6.0), Stroke::new(1.0_f32, color.gamma_multiply(0.5)));
    }
    let icon = Rect::from_min_size(rect.min + vec2(4.0, 4.0), vec2(rect.height() - 8.0, rect.height() - 8.0));
    match assets::texture(ui.ctx(), &assets::champion_icon(me.champion_id)) {
        Some(t) => {
            egui::Image::new(&t).rounding(5.0).paint_at(ui, icon);
        }
        None => {
            ui.painter().rect_filled(icon, 5.0, c.control);
        }
    }
    let painter = ui.painter();
    let x = icon.right() + 6.0;
    let right = rect.right() - 6.0;
    // Right side: result then K/D/A.
    let result = result_text(g, me.outcome, me.subteam_placement);
    let rg = painter.layout_no_wrap(result, FontId::new(12.5, theme::bold_family()), color);
    let rw = rg.size().x;
    painter.galley(pos2(right - rw, rect.top() + 3.0), rg, color);
    let kda = painter.layout_no_wrap(format!("{}/{}/{}", me.kills, me.deaths, me.assists), FontId::proportional(11.0), c.text2);
    let kw = kda.size().x;
    painter.galley(pos2(right - kw, rect.bottom() - 15.0), kda, c.text2);
    // Left: queue and date, truncated to the room left.
    let room = (right - kw.max(rw) - 8.0 - x).max(20.0);
    let q = painter.layout(assets::queue(g.queue_id), FontId::proportional(12.0), c.text, room);
    let q = if q.rows.len() > 1 {
        let mut job = egui::text::LayoutJob::simple_singleline(assets::queue(g.queue_id), FontId::proportional(12.0), c.text);
        job.wrap = egui::text::TextWrapping::truncate_at_width(room);
        ui.fonts(|f| f.layout_job(job))
    } else {
        q
    };
    let painter = ui.painter();
    painter.galley(pos2(x, rect.top() + 3.0), q, c.text);
    painter.text(pos2(x, rect.bottom() - 4.0), Align2::LEFT_BOTTOM, fmt_date(g.created_ms), FontId::proportional(10.5), c.text3);
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(trf("{champion} · {k}/{d}/{a} · {kp}% KP",
        &[
            ("champion", &assets::champion(me.champion_id)),
            ("k", &me.kills),
            ("d", &me.deaths),
            ("a", &me.assists),
            ("kp", &format!("{:.0}", me.kill_participation * 100.0)),
        ],
    ));
    resp.clicked().then(|| Action::Details(g.clone(), pl.puuid.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn results_and_labels() {
        let g = Game::default();
        assert_eq!(result_text(&g, Outcome::Win, 0), "W");
        assert_eq!(result_text(&g, Outcome::Abort, 0), "Abrt");
        let pt = Game { mode: "PRACTICETOOL".into(), ..Default::default() };
        assert_eq!(result_text(&pt, Outcome::Win, 0), "-");
        assert_eq!(ordinal(2), "2nd");
        assert_eq!(ordinal(12), "12th");
        assert_eq!(position_short("UTILITY"), "SUP");
        assert_eq!(ranked_queue_name("RANKED_FLEX_SR"), "Flex");
    }
}
