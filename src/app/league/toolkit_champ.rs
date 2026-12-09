//! Toolkit, "Champion select" tab: dodge, ARAM bench swap, skin picker for
//! the current champion and a summary of the session.
//!
//! Ported from League Akari (MIT): the "Champion Bench", skin picker and
//! session views of the secondary window's "Activity" page. Players are
//! shown by champion and position only: no names, so nothing Riot hides in
//! ranked champion select is revealed.

use super::{confirm_button, conn_key, note, run, Fetch};
use super::super::widgets::asset_image;
use crate::i18n::{tr, trf, trk};
use crate::lcu::{self, assets, state, tools};
use crate::theme::{self, p};
use eframe::egui::{self, RichText, Ui};
use egui_phosphor::regular as ic;
use serde_json::{json, Value};

/// UI state of the tab.
#[derive(Default)]
pub struct State {
    /// Owned skins of the current champion, keyed by connection + champion.
    skins: Fetch<Vec<tools::CarouselSkin>>,
}

/// Draws the tab.
pub fn ui(ui: &mut Ui, width: f32, st: &mut State) {
    let snap = lcu::snapshot();
    let Some(cs) = snap.champ_select().cloned() else {
        st.skins.clear();
        theme::group(ui, tr("Champion select"), None, width, |g| {
            g.custom(|ui| note(ui, tr("These tools appear during champion select: dodge, ARAM bench swap, skin picker and a summary of your team.")));
        });
        return;
    };
    bench_group(ui, width, &cs);
    skins_group(ui, width, st, &cs);
    summary_group(ui, width, &cs);
    dodge_group(ui, width);
}

/// Dodge: leave champion select without closing the client.
fn dodge_group(ui: &mut Ui, width: f32) {
    theme::group(
        ui,
        tr("Dodge"),
        Some(tr("Dodging leaves champion select for everyone: it costs LP in ranked and adds a queue delay, like closing the client.")),
        width,
        |g| {
            g.row(tr("Dodge"), Some(tr("Leave champion select without closing the client")), |ui| {
                if confirm_button(ui, ic::DOOR_OPEN, tr("Dodge"), tr("Confirm dodge")) {
                    run(tr("Dodge"), tr("Left champion select"), tools::dodge);
                }
            });
        },
    );
}

/// Clickable champion icon with its name as tooltip.
fn champion_tile(ui: &mut Ui, id: i64, size: f32) -> egui::Response {
    asset_image(ui, &assets::champion_icon(id), size, 8.0).on_hover_text(assets::champion(id)).on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// ARAM bench: click a champion to swap with it.
fn bench_group(ui: &mut Ui, width: f32, cs: &Value) {
    let bench = tools::bench_champions(cs);
    if !state::b(cs, "benchEnabled") {
        return;
    }
    theme::group(ui, tr("Bench"), Some(tr("Click a champion to swap yours with it. The client's own swap cooldown applies.")), width, |g| {
        g.custom(|ui| {
            if bench.is_empty() {
                note(ui, tr("The bench is empty."));
                return;
            }
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = egui::vec2(8.0, 8.0);
                for id in bench {
                    if champion_tile(ui, id, 52.0).clicked() {
                        let name = assets::champion(id);
                        run(tr("Bench swap"), trf("Swapped for {name}", &[("name", &name)]), move |api| {
                            api.post(&format!("/lol-champ-select/v1/session/bench/swap/{id}"), None).map(|_| ())
                        });
                    }
                }
            });
        });
    });
}

/// Skins of the current champion.
fn skins_group(ui: &mut Ui, width: f32, st: &mut State, cs: &Value) {
    let champ = tools::my_champion(cs);
    if champ <= 0 {
        return;
    }
    st.skins.ensure(format!("{}:{champ}", conn_key()), |api| Ok(tools::carousel_skins(&api.get("/lol-champ-select/v1/skin-carousel-skins")?)));
    let current = tools::my_cell(cs).map(|m| state::i(m, "selectedSkinId")).unwrap_or(0);
    let title = trf("Skins · {champion}", &[("champion", &assets::champion(champ))]);
    theme::group(ui, &title, Some(tr("Only the skins and chromas you own are listed.")), width, |g| {
        g.custom(|ui| {
            let Some(skins) = super::slot_ui(ui, &st.skins) else { return };
            if skins.is_empty() {
                note(ui, tr("No skin available for this champion."));
                return;
            }
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = egui::vec2(8.0, 8.0);
                for sk in skins.iter() {
                    let size = if sk.chroma { 40.0 } else { 64.0 };
                    let r = asset_image(ui, &sk.tile, size, 8.0).on_hover_text(&sk.name).on_hover_cursor(egui::CursorIcon::PointingHand);
                    if sk.id == current {
                        ui.painter().rect_stroke(r.rect.expand(2.0), 9.0, egui::Stroke::new(2.0_f32, p().accent));
                    }
                    if r.clicked() && sk.id != current {
                        let (id, name) = (sk.id, sk.name.clone());
                        run(tr("Skin"), trf("Skin set: {name}", &[("name", &name)]), move |api| {
                            api.patch("/lol-champ-select/v1/session/my-selection", &json!({ "selectedSkinId": id })).map(|_| ())
                        });
                    }
                }
            });
        });
    });
}

/// Name of a champion-select position, in English (pass it to `tr` to draw it).
fn position_label(pos: &str) -> &'static str {
    match pos.to_ascii_lowercase().as_str() {
        "top" => trk("Top"),
        "jungle" => trk("Jungle"),
        "middle" | "mid" => trk("Mid"),
        "bottom" | "bot" => trk("Bot"),
        "utility" | "support" => trk("Support"),
        _ => "",
    }
}

/// Picks and bans of both teams, by champion and position only.
fn summary_group(ui: &mut Ui, width: f32, cs: &Value) {
    let timer_phase = cs.pointer("/timer/phase").and_then(Value::as_str).unwrap_or("");
    let me = state::i(cs, "localPlayerCellId");
    let team = |key: &str| -> Vec<(i64, String, bool)> {
        cs.get(key)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|m| {
                let champ = match state::i(m, "championId") {
                    0 => state::i(m, "championPickIntent"),
                    c => c,
                };
                (champ, tr(position_label(state::s(m, "assignedPosition"))).to_string(), key == "myTeam" && state::i(m, "cellId") == me)
            })
            .collect()
    };
    let bans = |key: &str| -> Vec<i64> {
        cs.pointer(&format!("/bans/{key}")).and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_i64).filter(|&c| c > 0).collect()
    };
    let phase = match timer_phase {
        "PLANNING" => tr("Declaring intents"),
        "BAN_PICK" => tr("Bans and picks"),
        "FINALIZATION" => tr("Finalization"),
        "GAME_STARTING" => tr("Game starting"),
        _ => "",
    };
    theme::group(ui, tr("Session"), if phase.is_empty() { None } else { Some(phase) }, width, |g| {
        for (label, list, ban_key) in [(tr("Your team"), team("myTeam"), "myTeamBans"), (tr("Enemy team"), team("theirTeam"), "theirTeamBans")] {
            g.custom(|ui| {
                ui.label(theme::bold(label, 13.5));
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = egui::vec2(10.0, 8.0);
                    if list.is_empty() {
                        note(ui, tr("Hidden until the game starts."));
                    }
                    for (champ, pos, mine) in &list {
                        ui.vertical(|ui| {
                            if *champ > 0 {
                                let r = asset_image(ui, &assets::champion_icon(*champ), 44.0, 8.0).on_hover_text(assets::champion(*champ));
                                if *mine {
                                    ui.painter().rect_stroke(r.rect.expand(2.0), 9.0, egui::Stroke::new(2.0_f32, p().accent));
                                }
                            } else {
                                let (r, _) = ui.allocate_exact_size(egui::vec2(44.0, 44.0), egui::Sense::hover());
                                ui.painter().rect_filled(r, 8.0, p().group.gamma_multiply(1.6));
                            }
                            let tag = if *mine { tr("You").to_string() } else { pos.clone() };
                            ui.label(RichText::new(tag).size(11.5).color(if *mine { p().accent } else { p().text3 }));
                        });
                    }
                });
                let banned = bans(ban_key);
                if !banned.is_empty() {
                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.label(theme::secondary(tr("Bans"), 12.0));
                        for c in banned {
                            asset_image(ui, &assets::champion_icon(c), 24.0, 5.0).on_hover_text(assets::champion(c));
                        }
                    });
                }
            });
        }
    });
}

#[cfg(test)]
mod tests {
    #[test]
    fn positions() {
        assert_eq!(super::position_label("UTILITY"), "Support");
        assert_eq!(super::position_label("middle"), "Mid");
        assert_eq!(super::position_label(""), "");
    }
}
