//! Toolkit, "Rewards" tab: claim pending reward grants, event-hub reward
//! tracks and mission rewards, listed first and claimed on click.
//!
//! Ported from League Akari (MIT): `toolkit/claim-tools/*`. Akari picked
//! the rewards of a choice at random; here the first ones are preselected
//! and the user can change the choice before claiming.

use super::{conn_key, note, refresh_button, Fetch};
use crate::i18n::{tr, trf};
use crate::lcu::{self, api, state, tools};
use crate::theme::{self, p, Kind};
use eframe::egui::{self, RichText, Ui};
use egui_phosphor::regular as ic;
use serde_json::Value;
use std::collections::HashMap;

/// UI state of the tab.
#[derive(Default)]
pub struct State {
    /// Reward grants waiting for a selection.
    grants: Fetch<Vec<Value>>,
    /// Chosen reward ids by grant id (defaults to the first allowed ones).
    choices: HashMap<String, Vec<String>>,
    /// Event-hub events with unclaimed rewards.
    events: Fetch<Vec<Value>>,
    /// Missions waiting for a reward selection.
    missions: Fetch<Vec<Value>>,
}

/// Pending reward grants.
fn load_grants(api: &api::Lcu) -> api::Result<Vec<Value>> {
    let v = api.get("/lol-rewards/v1/grants?status=PENDING_SELECTION")?;
    // Filter again: some client versions ignore the status parameter.
    Ok(v.as_array().into_iter().flatten().filter(|g| g.pointer("/info/status").and_then(Value::as_str) == Some("PENDING_SELECTION")).cloned().collect())
}

/// Events with unclaimed rewards.
fn load_events(api: &api::Lcu) -> api::Result<Vec<Value>> {
    Ok(tools::claimable_events(&api.get("/lol-event-hub/v1/events")?))
}

/// Missions to claim.
fn load_missions(api: &api::Lcu) -> api::Result<Vec<Value>> {
    Ok(tools::claimable_missions(&api.get("/lol-missions/v1/missions")?))
}

/// Draws the tab.
pub fn ui(ui: &mut Ui, width: f32, st: &mut State) {
    let key = conn_key();
    st.grants.ensure(key.clone(), load_grants);
    st.events.ensure(key.clone(), load_events);
    st.missions.ensure(key, load_missions);
    grants_group(ui, width, st);
    events_group(ui, width, st);
    missions_group(ui, width, st);
}

/// Card header with a title, a count and a refresh button.
fn header(ui: &mut Ui, title: &str, busy: bool) -> bool {
    let mut refresh = false;
    ui.horizontal(|ui| {
        ui.label(theme::bold(title, 13.5));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| refresh = refresh_button(ui, busy));
    });
    refresh
}

/// Small reward chip: icon (client assets only) and name. `selected` draws
/// it highlighted; returns its response for clicks.
fn chip(ui: &mut Ui, icon: &str, name: &str, selected: bool) -> egui::Response {
    let c = p();
    let fill = if selected { c.accent.gamma_multiply(0.16) } else { c.control };
    egui::Frame::none()
        .fill(fill)
        .rounding(8.0)
        .inner_margin(egui::Margin::symmetric(8.0, 4.0))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                if icon.starts_with('/') {
                    super::super::widgets::asset_image(ui, icon, 22.0, 4.0);
                }
                ui.label(RichText::new(name).size(12.5).color(if selected { c.accent } else { c.text }));
            });
        })
        .response
        .interact(egui::Sense::click())
}

/// Reward grants.
fn grants_group(ui: &mut Ui, width: f32, st: &mut State) {
    theme::group(ui, tr("Reward grants"), Some(tr("Rewards Riot granted you that wait for you to open or choose them.")), width, |g| {
        g.custom(|ui| {
            if header(ui, tr("Pending"), st.grants.loading()) {
                st.grants.load(conn_key(), load_grants);
            }
            let Some(list) = super::slot_ui(ui, &st.grants) else { return };
            if list.is_empty() {
                note(ui, tr("Nothing to claim."));
                return;
            }
            let mut claim: Vec<(Value, Vec<String>)> = Vec::new();
            for grant in list.iter() {
                let gid = grant.pointer("/info/id").and_then(Value::as_str).unwrap_or("").to_string();
                let (ids, max) = tools::grant_rewards(grant);
                let choice = st.choices.entry(gid.clone()).or_insert_with(|| tools::default_grant_choice(grant)).clone();
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    let title = grant.pointer("/rewardGroup/localizations/title").and_then(Value::as_str).unwrap_or(tr("Reward"));
                    ui.label(theme::bold(title, 13.0));
                    if ids.len() > max {
                        ui.label(theme::secondary(trf("choose {n}", &[("n", &max)]), 12.0));
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if theme::button(ui, Kind::Secondary, Some(ic::GIFT), tr("Claim")).clicked() {
                            claim.push((grant.clone(), choice.clone()));
                        }
                    });
                });
                ui.horizontal_wrapped(|ui| {
                    for r in grant.pointer("/rewardGroup/rewards").and_then(Value::as_array).into_iter().flatten() {
                        let rid = state::s(r, "id").to_string();
                        let name = r.pointer("/localizations/title").and_then(Value::as_str).unwrap_or("");
                        let icon = r.pointer("/media/iconUrl").and_then(Value::as_str).unwrap_or("");
                        let selected = choice.contains(&rid);
                        if chip(ui, icon, name, selected).clicked() && ids.len() > max {
                            let ch = st.choices.get_mut(&gid).unwrap();
                            if selected {
                                ch.retain(|x| *x != rid);
                            } else {
                                if ch.len() >= max {
                                    ch.remove(0);
                                }
                                ch.push(rid);
                            }
                        }
                    }
                });
            }
            ui.add_space(10.0);
            if theme::button(ui, Kind::Primary, Some(ic::GIFT), tr("Claim all")).clicked() {
                claim = list.iter().map(|g| {
                    let gid = g.pointer("/info/id").and_then(Value::as_str).unwrap_or("");
                    (g.clone(), st.choices.get(gid).cloned().unwrap_or_else(|| tools::default_grant_choice(g)))
                }).collect();
            }
            if !claim.is_empty() {
                st.grants.load(conn_key(), move |api| {
                    let mut n = 0;
                    for (grant, chosen) in &claim {
                        if chosen.is_empty() {
                            continue;
                        }
                        let id = grant.pointer("/info/id").and_then(Value::as_str).unwrap_or("");
                        api.post(&format!("/lol-rewards/v1/grants/{}/select", api::enc(id)), Some(&tools::grant_selection(grant, chosen)))?;
                        n += 1;
                    }
                    lcu::toast(false, if n == 1 { trf("{n} reward claimed", &[("n", &n)]) } else { trf("{n} rewards claimed", &[("n", &n)]) });
                    load_grants(api)
                });
            }
        });
    });
}

/// Event-hub reward tracks.
fn events_group(ui: &mut Ui, width: f32, st: &mut State) {
    theme::group(ui, tr("Events"), Some(tr("Claims every unlocked reward of an event's reward track.")), width, |g| {
        g.custom(|ui| {
            if header(ui, tr("Events with unclaimed rewards"), st.events.loading()) {
                st.events.load(conn_key(), load_events);
            }
            let Some(list) = super::slot_ui(ui, &st.events) else { return };
            if list.is_empty() {
                note(ui, tr("Nothing to claim."));
                return;
            }
            let mut claim: Vec<(String, String)> = Vec::new();
            for e in list.iter() {
                let id = state::s(e, "eventId").to_string();
                let name = e.pointer("/eventInfo/eventName").and_then(Value::as_str).unwrap_or(tr("Event")).to_string();
                let n = e.pointer("/eventInfo/unclaimedRewardCount").and_then(Value::as_i64).unwrap_or(0);
                ui.horizontal(|ui| {
                    ui.set_min_height(36.0);
                    ui.label(theme::text(&name, 13.5));
                    ui.label(theme::secondary(trf("{n} unclaimed", &[("n", &n)]), 12.0));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if theme::button(ui, Kind::Secondary, Some(ic::GIFT), tr("Claim all")).clicked() {
                            claim.push((id.clone(), name.clone()));
                        }
                    });
                });
            }
            if !claim.is_empty() {
                st.events.load(conn_key(), move |api| {
                    for (id, name) in &claim {
                        api.post(&format!("/lol-event-hub/v1/events/{}/reward-track/claim-all", api::enc(id)), None)?;
                        lcu::toast(false, trf("Rewards claimed: {name}", &[("name", name)]));
                    }
                    load_events(api)
                });
            }
        });
    });
}

/// Mission rewards.
fn missions_group(ui: &mut Ui, width: f32, st: &mut State) {
    theme::group(ui, tr("Missions"), Some(tr("Completed missions whose rewards were never collected. Some only unlock a follow-up mission.")), width, |g| {
        g.custom(|ui| {
            if header(ui, tr("Completed missions"), st.missions.loading()) {
                st.missions.load(conn_key(), load_missions);
            }
            let Some(list) = super::slot_ui(ui, &st.missions) else { return };
            if list.is_empty() {
                note(ui, tr("Nothing to claim."));
                return;
            }
            let mut claim: Vec<Value> = Vec::new();
            for m in list.iter() {
                let title = [state::s(m, "title"), state::s(m, "internalName")].into_iter().find(|t| !t.is_empty()).unwrap_or(tr("Mission")).to_string();
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label(theme::bold(&title, 13.0));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if theme::button(ui, Kind::Secondary, Some(ic::GIFT), tr("Claim")).clicked() {
                            claim.push(m.clone());
                        }
                    });
                });
                ui.horizontal_wrapped(|ui| {
                    for r in m.get("rewards").and_then(Value::as_array).into_iter().flatten() {
                        chip(ui, state::s(r, "iconUrl"), state::s(r, "description"), false);
                    }
                });
            }
            ui.add_space(10.0);
            if theme::button(ui, Kind::Primary, Some(ic::GIFT), tr("Claim all")).clicked() {
                claim = list.to_vec();
            }
            if !claim.is_empty() {
                st.missions.load(conn_key(), move |api| {
                    for m in &claim {
                        api.put(&format!("/lol-missions/v1/player/{}", api::enc(state::s(m, "id"))), &tools::mission_claim(m))?;
                    }
                    lcu::toast(false, if claim.len() == 1 { trf("{n} mission claimed", &[("n", &claim.len())]) } else { trf("{n} missions claimed", &[("n", &claim.len())]) });
                    load_missions(api)
                });
            }
        });
    });
}
