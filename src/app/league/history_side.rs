//! Side column of a player tab: recent performance and score, champions
//! with mastery, players met recently, games met before (local records)
//! and the tag editor.

use super::{fmt_ago, fmt_date, position_name, OpenPlayer, PlayerTab};
use crate::app::league::widgets::asset_image;
use crate::i18n::{tr, trf};
use crate::lcu::{self, analysis, assets, players};
use crate::theme::{self, p, Kind};
use eframe::egui::{self, vec2, Margin, RichText, Rounding, Sense, Ui};
use egui_phosphor::regular as ic;

/// Draws the column.
pub(super) fn ui(ui: &mut Ui, tab: &mut PlayerTab, width: f32, open: &mut Option<OpenPlayer>) {
    ui.spacing_mut().item_spacing.y = 12.0;
    performance(ui, tab, width);
    champions(ui, tab, width);
    relations(ui, tab, width, open);
    if !tab.is_self() {
        met(ui, tab, width);
        tag_editor(ui, tab, width);
    }
}

/// Card with a title.
fn card(ui: &mut Ui, title: &str, width: f32, add: impl FnOnce(&mut Ui)) {
    egui::Frame::none().fill(p().group).rounding(Rounding::same(12.0)).inner_margin(Margin::same(14.0)).show(ui, |ui| {
        ui.set_width(width - 28.0);
        ui.spacing_mut().item_spacing.y = 6.0;
        ui.label(theme::bold(title, 14.0));
        ui.add_space(2.0);
        add(ui);
    });
}

/// `label ........ value` row.
fn stat(ui: &mut Ui, label: &str, value: RichText) -> egui::Response {
    ui.horizontal(|ui| {
        ui.label(theme::secondary(label, 12.5));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| ui.label(value)).inner
    })
    .inner
}

/// Colour of a win rate (green from 53 %, red up to 47 %).
fn win_rate_color(wr: f64) -> egui::Color32 {
    let c = p();
    if wr >= 0.53 {
        c.green
    } else if wr <= 0.47 {
        c.red
    } else {
        c.text
    }
}

/// Recent performance: win rate, KDA, score, streaks, positions.
fn performance(ui: &mut Ui, tab: &PlayerTab, width: f32) {
    let c = p();
    card(ui, tr("Recent performance"), width, |ui| {
        let Some(a) = &tab.analysis else {
            if tab.page_loading() {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(theme::secondary(tr("Analysing games…"), 12.5));
                });
            } else {
                ui.label(theme::secondary(tr("No matchmade game in the loaded history."), 12.5));
            }
            return;
        };
        let w = a.win_loss.all;
        stat(ui, tr("Win rate"), RichText::new(trf("{rate}%  ({w}W {l}L)", &[("rate", &format!("{:.0}", w.win_rate * 100.0)), ("w", &w.wins), ("l", &w.losses)])).size(13.0).color(win_rate_color(w.win_rate)));
        let n = a.count.max(1) as f64;
        let s = &a.summary;
        stat(ui, "KDA", theme::bold(format!("{:.2}", s.avg_kda), 13.0)).on_hover_text(trf("{k} / {d} / {a} per game\nKDA variation {cv}",
            &[
                ("k", &format!("{:.1}", s.kills as f64 / n)),
                ("d", &format!("{:.1}", s.deaths as f64 / n)),
                ("a", &format!("{:.1}", s.assists as f64 / n)),
                ("cv", &format!("{:.2}", s.kda_cv)),
            ],
        ));
        let score = a.score;
        let r = ui.horizontal(|ui| {
            ui.label(theme::secondary(tr("Score"), 12.5));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(theme::bold(format!("{:.1} / {:.0}", score.total, score.max), 13.0));
                if score.extraordinary {
                    theme::pill(ui, tr("Extraordinary"), c.purple);
                } else if score.outstanding {
                    theme::pill(ui, tr("Outstanding"), c.accent);
                }
            });
        });
        r.response.on_hover_ui(|ui| {
            ui.label(theme::bold(tr("Score breakdown"), 13.0));
            for (label, v, max) in score.breakdown() {
                ui.label(theme::text(trf("{label}: {v} / {max}", &[("label", &tr(label)), ("v", &format!("{v:.2}")), ("max", &format!("{max:.0}"))]), 12.5));
            }
        });
        if w.winning_streak >= 2 {
            stat(ui, tr("Streak"), RichText::new(trf("{n} wins in a row", &[("n", &w.winning_streak)])).size(12.5).color(c.green));
        } else if w.losing_streak >= 2 {
            stat(ui, tr("Streak"), RichText::new(trf("{n} losses in a row", &[("n", &w.losing_streak)])).size(12.5).color(c.red));
        }
        if w.session_wins + w.session_losses > 0 {
            stat(ui, tr("Current session"), theme::text(trf("{w}W {l}L", &[("w", &w.session_wins), ("l", &w.session_losses)]), 12.5))
                .on_hover_text(tr("Games played recently, at most 8 hours apart"));
        }
        stat(ui, "CS / min", theme::text(format!("{:.1}", s.avg_cs_per_minute), 12.5));
        stat(ui, tr("Kill participation"), theme::text(format!("{:.0}%", s.avg_kill_participation * 100.0), 12.5));
        stat(ui, tr("Damage share"), theme::text(format!("{:.0}%", s.avg_champion_damage_percentage_of_team * 100.0), 12.5));
        stat(ui, tr("Vision score"), theme::text(format!("{:.1}", s.avg_vision_score), 12.5));
        if let Some(sk) = s.avg_solo_kills {
            stat(ui, tr("Solo kills"), theme::text(trf("{n} per game", &[("n", &format!("{sk:.1}"))]), 12.5));
        }
        if a.win_loss.cherry.base.count > 0 {
            let ch = a.win_loss.cherry;
            stat(ui, tr("Arena"), theme::text(trf("{rate}% 1st · avg {avg}", &[("rate", &format!("{:.0}", ch.top1_rate * 100.0)), ("avg", &format!("{:.1}", ch.avg_placement))]), 12.5));
        }
        if let Some(pos) = &a.positions {
            let text = pos.ranked().iter().map(|(p, n)| format!("{} {n}", position_name(p))).collect::<Vec<_>>().join(" · ");
            stat(ui, tr("Positions"), theme::text(text, 12.5));
        }
        if a.spells.flash_on_d > 0 && a.spells.flash_on_f > 0 {
            stat(ui, tr("Flash"), RichText::new(format!("D {} · F {}", a.spells.flash_on_d, a.spells.flash_on_f)).size(12.5).color(c.yellow))
                .on_hover_text(tr("Flash was on both keys in these games"));
        }
        if let Some(j) = &a.jungle {
            let (pref, pct) = analysis::jungle_preference(j.top_share, j.mid_share, j.bot_share);
            let v = match pct {
                Some(p) => format!("{} {p}%", pref.label()),
                None => pref.label().to_string(),
            };
            stat(ui, tr("Jungle pathing"), theme::text(v, 12.5));
        }
        ui.label(theme::secondary(trf("Over {n} games, remakes and non-matchmade games excluded.", &[("n", &a.count)]), 11.5));
    });
}

/// Most played champions (with mastery), then the top masteries.
fn champions(ui: &mut Ui, tab: &PlayerTab, width: f32) {
    card(ui, tr("Champions"), width, |ui| {
        let mut shown: Vec<i64> = Vec::new();
        if let Some(a) = &tab.analysis {
            for ch in a.champions_by_games().into_iter().take(6) {
                shown.push(ch.champion_id);
                let m = tab.mastery.iter().find(|m| m.champion_id == ch.champion_id);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    asset_image(ui, &assets::champion_icon(ch.champion_id), 32.0, 7.0);
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        ui.label(theme::bold(assets::champion(ch.champion_id), 12.5));
                        let wr = ch.win_loss.all.win_rate;
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            ui.label(theme::secondary(trf("{n} games ·", &[("n", &ch.count)]), 11.5));
                            ui.label(RichText::new(format!("{:.0}%", wr * 100.0)).size(11.5).color(win_rate_color(wr)));
                            ui.label(theme::secondary(format!("· {:.2} KDA", ch.summary.avg_kda), 11.5));
                        });
                    });
                    if let Some(m) = m {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.label(theme::secondary(format!("M{} · {}", m.level, super::fmt_k(m.points)), 11.5))
                                .on_hover_text(trf("Mastery level {level}, {points} points", &[("level", &m.level), ("points", &m.points)]));
                        });
                    }
                })
                .response
                .on_hover_text(trf("Score {score} · {cs} CS/min · {dmg}% damage share",
                    &[
                        ("score", &format!("{:.1}", ch.score.total)),
                        ("cs", &format!("{:.1}", ch.summary.avg_cs_per_minute)),
                        ("dmg", &format!("{:.0}", ch.summary.avg_champion_damage_percentage_of_team * 100.0)),
                    ],
                ));
            }
        }
        let rest: Vec<&crate::lcu::history::Mastery> = tab.mastery.iter().filter(|m| !shown.contains(&m.champion_id)).take(5).collect();
        if !rest.is_empty() {
            ui.add_space(4.0);
            ui.label(theme::secondary(tr("Highest mastery"), 11.5));
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                for m in rest {
                    asset_image(ui, &assets::champion_icon(m.champion_id), 30.0, 7.0).on_hover_text(format!(
                        "{}{}",
                        trf("{champion} · level {level} · {points} points", &[("champion", &assets::champion(m.champion_id)), ("level", &m.level), ("points", &m.points)]),
                        if m.last_play_ms > 0 { format!("\n{}", trf("Last played {ago}", &[("ago", &fmt_ago(m.last_play_ms))])) } else { String::new() }
                    ));
                }
            });
        }
        if shown.is_empty() && tab.mastery.is_empty() {
            ui.label(theme::secondary(tr("Nothing to show yet."), 12.5));
        }
    });
}

/// Players met at least twice in the loaded games.
fn relations(ui: &mut Ui, tab: &PlayerTab, width: f32, open: &mut Option<OpenPlayer>) {
    let c = p();
    card(ui, tr("Recently played with"), width, |ui| {
        let list: Vec<&analysis::Relationship> = tab.relations.iter().filter(|r| r.games.len() >= 2).take(8).collect();
        if list.is_empty() {
            ui.label(theme::secondary(tr("No player met twice in the loaded games."), 12.5));
            return;
        }
        for r in list {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                asset_image(ui, &assets::profile_icon(r.profile_icon), 26.0, 13.0);
                let name = if r.tag_line.is_empty() { r.game_name.clone() } else { format!("{}#{}", r.game_name, r.tag_line) };
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    let resp = ui.add(egui::Label::new(RichText::new(&name).size(12.5).color(c.text)).sense(Sense::click()).truncate());
                    if resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(tr("Open match history")).clicked() {
                        *open = Some(OpenPlayer { puuid: r.puuid.clone(), label: name.clone() });
                    }
                    let (ally, opp) = (r.as_ally(), r.as_opponent());
                    let mut parts = Vec::new();
                    if ally > 0 {
                        parts.push(trf("{n} with ({won} won)", &[("n", &ally), ("won", &r.wins_together())]));
                    }
                    if opp > 0 {
                        parts.push(trf("{n} against", &[("n", &opp)]));
                    }
                    ui.label(theme::secondary(parts.join(" · "), 11.5));
                });
            });
        }
    });
}

/// Games met before, from Lookout's local records.
fn met(ui: &mut Ui, tab: &mut PlayerTab, width: f32) {
    let mut inspect = None;
    card(ui, tr("Met before"), width, |ui| {
        let Some(saved) = &tab.saved else {
            ui.label(theme::secondary(tr("Loading…"), 12.5));
            return;
        };
        if let Some(t) = saved.player.as_ref().and_then(|pl| pl.last_met_at) {
            ui.label(theme::secondary(trf("Last met {ago}", &[("ago", &fmt_ago(t))]), 12.0));
        }
        if saved.games.items.is_empty() {
            ui.label(theme::secondary(tr("No game together recorded by Lookout."), 12.5));
            return;
        }
        ui.label(theme::secondary(trf("{n} games together", &[("n", &saved.games.total)]), 12.0));
        for g in saved.games.items.iter().take(10) {
            let q = if g.queue_type.is_empty() { String::new() } else { format!(" · {}", g.queue_type) };
            let resp = ui.add(egui::Label::new(theme::text(format!("{}{q}", fmt_date(g.update_at)), 12.5)).sense(Sense::click()));
            if resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(trf("Game {id} · show it", &[("id", &g.game_id)])).clicked() {
                inspect = Some(g.game_id);
            }
        }
    });
    if let Some(id) = inspect {
        tab.inspect(id);
    }
}

/// Tag editor: the user's note on this player, quick phrases, and the tags
/// written from the user's other accounts.
fn tag_editor(ui: &mut Ui, tab: &mut PlayerTab, width: f32) {
    let c = p();
    let mut save: Option<Option<String>> = None;
    card(ui, tr("Tag"), width, |ui| {
        let Some(text) = tab.tag_text.as_mut() else {
            ui.label(theme::secondary(tr("Loading…"), 12.5));
            return;
        };
        if let Some(saved) = &tab.saved {
            for t in saved.tags.iter().filter(|t| !t.marked_by_self) {
                ui.label(RichText::new(format!("{} {}", ic::TAG, t.tag)).size(12.5).color(c.text2)).on_hover_text(tr("Tagged from another of your accounts"));
            }
        }
        let name = tab.summoner.as_ref().map(|s| s.riot_id()).unwrap_or_default();
        ui.add(
            egui::TextEdit::multiline(text)
                .hint_text(trf("Note about {name}", &[("name", &name)]))
                .desired_rows(2)
                .desired_width(f32::INFINITY),
        );
        let mut cfg = lcu::config::get();
        if !cfg.players.tag_phrases.is_empty() {
            ui.label(theme::secondary(tr("Quick phrases"), 11.5));
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(5.0, 5.0);
                for ph in &cfg.players.tag_phrases {
                    let r = egui::Frame::none().fill(c.control).rounding(Rounding::same(6.0)).inner_margin(Margin::symmetric(8.0, 3.0)).show(ui, |ui| {
                        ui.label(theme::text(ph, 12.0));
                    });
                    if r.response.interact(Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        if !text.trim().is_empty() {
                            text.push(' ');
                        }
                        text.push_str(ph);
                    }
                }
            });
        }
        ui.horizontal(|ui| {
            if theme::button(ui, Kind::Primary, Some(ic::FLOPPY_DISK), tr("Save")).clicked() {
                save = Some(Some(text.clone()));
            }
            if theme::button(ui, Kind::Secondary, None, tr("Clear")).clicked() {
                text.clear();
                save = Some(None);
            }
            let can_add = !text.trim().is_empty() && !cfg.players.tag_phrases.iter().any(|x| x == text.trim());
            if can_add && theme::button(ui, Kind::Plain, Some(ic::PLUS), tr("Add as phrase")).clicked() {
                let mut v = cfg.players.tag_phrases.clone();
                v.push(text.clone());
                cfg.players.tag_phrases = players::normalize_phrases(&v);
                let phrases = cfg.players.tag_phrases.clone();
                lcu::config::update(|c| c.players.tag_phrases = phrases);
            }
        });
    });
    if let Some(tag) = save {
        match players::key_for(&tab.puuid) {
            Some(key) => match players::with(|s| s.update_tag(&key, tag.as_deref(), players::now_ms())) {
                Ok(()) => {
                    lcu::toast(false, if tag.as_deref().is_some_and(|t| !t.trim().is_empty()) { tr("Tag saved") } else { tr("Tag cleared") });
                    tab.reload_saved();
                }
                Err(e) => lcu::toast(true, trf("Could not save the tag: {e}", &[("e", &e)])),
            },
            None => lcu::toast(true, tr("Not connected to the League client")),
        }
    }
}
