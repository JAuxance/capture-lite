//! Toolkit, "Lobby" tab: create a lobby for any eligible queue (or a queue
//! id typed by hand) and the Swarm map / difficulty / champion tools.
//!
//! Ported from League Akari (MIT): `toolkit/lobby/LobbyTool.vue` and
//! `toolkit/lobby/StrawberryTool.vue`.

use super::{conn_key, note, refresh_button, run, Fetch};
use crate::i18n::{tr, trf};
use crate::lcu::{self, assets, tools};
use crate::theme::{self, Kind};
use eframe::egui::{self, Ui};
use egui_phosphor::regular as ic;
use serde_json::{json, Value};

/// Swarm data: maps (name, contentId, itemId) and the account loadout id.
type Swarm = (Vec<(String, String, i64)>, Option<String>);

/// UI state of the tab.
pub struct State {
    /// Queue ids the player (or party) may queue for.
    queues: Fetch<Vec<i64>>,
    /// Queue id typed by hand.
    queue_id: i64,
    /// Swarm maps and loadout.
    swarm: Fetch<Swarm>,
    /// Chosen Swarm map (index in the list).
    map: usize,
    /// Chosen Swarm difficulty (1-3).
    difficulty: i64,
    /// Chosen Swarm champion id (0 = none).
    champion: i64,
}

impl Default for State {
    fn default() -> Self {
        State { queues: Fetch::default(), queue_id: 420, swarm: Fetch::default(), map: 0, difficulty: 1, champion: 0 }
    }
}

/// Loads the eligible queues: the party's when in a lobby, the player's own otherwise.
fn load_queues(api: &lcu::api::Lcu) -> lcu::api::Result<Vec<i64>> {
    let party = api.post("/lol-lobby/v2/eligibility/party", None).map(|v| tools::eligible_queues(&v)).unwrap_or_default();
    if !party.is_empty() {
        return Ok(party);
    }
    Ok(tools::eligible_queues(&api.post("/lol-lobby/v2/eligibility/self", None)?))
}

/// Creates a lobby for `queue`.
fn create_lobby(queue: i64) {
    let name = assets::queue(queue);
    run(tr("Create lobby"), trf("Lobby created: {name}", &[("name", &name)]), move |api| api.post("/lol-lobby/v2/lobby", Some(&json!({ "queueId": queue }))).map(|_| ()));
}

/// Draws the tab.
pub fn ui(ui: &mut Ui, width: f32, st: &mut State) {
    queues_group(ui, width, st);
    swarm_group(ui, width, st);
}

/// Queue lobbies.
fn queues_group(ui: &mut Ui, width: f32, st: &mut State) {
    st.queues.ensure(conn_key(), load_queues);
    theme::group(
        ui,
        tr("Create a lobby"),
        Some(tr("Creating a lobby leaves the current one. Queues the client hides from its menus can still be opened by id when you are eligible.")),
        width,
        |g| {
            g.row(tr("Queue id"), Some(tr("Any queue id, for example 420 (ranked solo), 450 (ARAM) or 1700 (Arena)")), |ui| {
                if theme::button(ui, Kind::Primary, Some(ic::PLUS), tr("Create")).clicked() && st.queue_id > 0 {
                    create_lobby(st.queue_id);
                }
                ui.add(egui::DragValue::new(&mut st.queue_id).range(0..=99999).speed(0.0));
            });
            g.custom(|ui| {
                ui.horizontal(|ui| {
                    ui.label(theme::bold(tr("Eligible queues"), 13.5));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if refresh_button(ui, st.queues.loading()) {
                            st.queues.load(conn_key(), load_queues);
                        }
                    });
                });
                let Some(list) = super::slot_ui(ui, &st.queues) else { return };
                if list.is_empty() {
                    note(ui, tr("The client reports no eligible queue right now."));
                }
                for &q in list.iter() {
                    ui.horizontal(|ui| {
                        ui.set_min_height(34.0);
                        ui.label(theme::text(assets::queue(q), 13.5));
                        ui.label(theme::secondary(format!("#{q}"), 12.0));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if theme::button(ui, Kind::Secondary, None, tr("Create")).clicked() {
                                create_lobby(q);
                            }
                        });
                    });
                }
            });
        },
    );
}

/// Loads the Swarm hub (maps) and the account loadout.
fn load_swarm(api: &lcu::api::Lcu) -> lcu::api::Result<Swarm> {
    let hub = api.get_opt("/lol-game-data/assets/v1/strawberry-hub.json")?.unwrap_or(Value::Null);
    let loadout = api
        .get("/lol-loadouts/v4/loadouts/scope/account")
        .ok()
        .and_then(|v| v.get(0).and_then(|l| l.get("id")).and_then(Value::as_str).map(str::to_string));
    Ok((tools::strawberry_maps(&hub), loadout))
}

/// Swarm ("strawberry") map, difficulty and champion.
fn swarm_group(ui: &mut Ui, width: f32, st: &mut State) {
    st.swarm.ensure(conn_key(), load_swarm);
    let Some(data) = st.swarm.ready() else { return };
    let (maps, loadout) = (&data.0, &data.1);
    if maps.is_empty() {
        // The mode is not in this client version: nothing to show.
        return;
    }
    let in_lobby = lcu::snapshot().lobby().is_some();
    theme::group(ui, tr("Swarm"), Some(tr("Works in a Swarm lobby. Settings are sent to the client as is: it may refuse a map or difficulty you have not unlocked.")), width, |g| {
        let st_map = st.map.min(maps.len() - 1);
        g.row(tr("Map"), None, |ui| {
            ui.add_enabled_ui(in_lobby, |ui| {
                if theme::button(ui, Kind::Secondary, None, tr("Set")).clicked() {
                    let (name, content, item) = maps[st_map].clone();
                    run(tr("Swarm map"), trf("Map set: {name}", &[("name", &name)]), move |api| {
                        api.put("/lol-lobby/v2/lobby/strawberryMapId", &json!({ "contentId": content, "itemId": item })).map(|_| ())
                    });
                }
            });
            egui::ComboBox::from_id_salt("swarm_map").selected_text(maps[st_map].0.clone()).width(220.0).show_ui(ui, |ui| {
                for (k, m) in maps.iter().enumerate() {
                    ui.selectable_value(&mut st.map, k, &m.0);
                }
            });
        });
        g.row(tr("Difficulty"), None, |ui| {
            ui.add_enabled_ui(loadout.is_some(), |ui| {
                if theme::button(ui, Kind::Secondary, None, tr("Set")).clicked() {
                    let (id, d) = (loadout.clone().unwrap_or_default(), st.difficulty);
                    run(tr("Swarm difficulty"), trf("Difficulty set to {d}", &[("d", &d)]), move |api| {
                        api.patch(&format!("/lol-loadouts/v4/loadouts/{}", lcu::api::enc(&id)), &tools::strawberry_difficulty(d)).map(|_| ())
                    });
                }
            });
            theme::segmented(ui, &mut st.difficulty, &[(1, tr("Easy")), (2, tr("Medium")), (3, tr("Hard"))]);
        });
        g.row(tr("Champion"), None, |ui| {
            ui.add_enabled_ui(in_lobby && st.champion > 0, |ui| {
                if theme::button(ui, Kind::Secondary, None, tr("Set")).clicked() {
                    let (champ, item, d) = (st.champion, maps[st_map].2, st.difficulty);
                    let name = assets::champion(champ);
                    run(tr("Swarm champion"), trf("Champion set: {name}", &[("name", &name)]), move |api| {
                        api.put("/lol-lobby/v1/lobby/members/localMember/player-slots", &tools::strawberry_slots(champ, item, d)).map(|_| ())
                    });
                }
            });
            let data = assets::data();
            let mut list: Vec<(i64, String)> =
                data.champions.iter().filter(|(id, _)| tools::is_swarm_champion(**id)).map(|(id, e)| (*id, e.name.clone())).collect();
            list.sort_by(|a, b| a.1.cmp(&b.1));
            let shown = if st.champion > 0 { assets::champion(st.champion) } else { tr("Choose…").into() };
            egui::ComboBox::from_id_salt("swarm_champ").selected_text(shown).width(220.0).show_ui(ui, |ui| {
                for (id, name) in &list {
                    ui.selectable_value(&mut st.champion, *id, name);
                }
            });
        });
    });
}
