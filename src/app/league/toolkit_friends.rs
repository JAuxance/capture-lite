//! Toolkit, "Friends" tab: friend list by group, spectate a friend in game,
//! and bulk removal behind a strong confirmation.
//!
//! Ported from League Akari (MIT): `toolkit/friend-tools/FriendTools.vue`
//! and the spectate button of its player search sidebar.

use super::{conn_key, refresh_button, run, Fetch};
use crate::i18n::{tr, trf};
use crate::lcu::{self, api, state, tools};
use crate::theme::{self, p, Kind};
use eframe::egui::{self, RichText, Ui};
use egui_phosphor::regular as ic;
use serde_json::Value;
use std::collections::HashSet;

/// Word to type before a bulk removal.
const CONFIRM_WORD: &str = "DELETE";

/// Friends and friend groups.
type Friends = (Vec<Value>, Vec<Value>);

/// UI state of the tab.
#[derive(Default)]
pub struct State {
    /// Friend list and groups.
    list: Fetch<Friends>,
    /// Filter on names and notes.
    search: String,
    /// Ids of the selected friends (`id` field, `puuid@server`).
    selected: HashSet<String>,
    /// Confirmation text typed by the user.
    confirm: String,
}

/// Loads friends and groups.
fn load(api: &api::Lcu) -> api::Result<Friends> {
    let friends = api.get("/lol-chat/v1/friends")?.as_array().cloned().unwrap_or_default();
    let groups = api.get("/lol-chat/v1/friend-groups").ok().and_then(|v| v.as_array().cloned()).unwrap_or_default();
    Ok((friends, groups))
}

/// Short status of a friend.
fn status(f: &Value) -> (String, eframe::egui::Color32) {
    let c = p();
    let game = f.pointer("/lol/gameStatus").and_then(Value::as_str).unwrap_or("");
    match state::s(f, "availability") {
        "chat" | "online" => (tr("Online").into(), c.green),
        "away" => (tr("Away").into(), c.yellow),
        "mobile" => (tr("Mobile").into(), c.text3),
        "dnd" => (
            match game.to_ascii_lowercase().as_str() {
                "ingame" => tr("In game").into(),
                "championselect" => tr("In champion select").into(),
                "inqueue" => tr("In queue").into(),
                _ => tr("Busy").into(),
            },
            c.accent,
        ),
        _ => (tr("Offline").into(), c.text3),
    }
}

/// Draws the tab.
pub fn ui(ui: &mut Ui, width: f32, st: &mut State) {
    st.list.ensure(conn_key(), load);
    let data = st.list.ready();
    if let Some(d) = &data {
        // Forget selected friends that are gone.
        st.selected.retain(|id| d.0.iter().any(|f| state::s(f, "id") == id));
    }
    delete_group(ui, width, st);
    theme::group(ui, tr("Friends"), None, width, |g| {
        g.custom(|ui| {
            ui.horizontal(|ui| {
                theme::search_field(ui, &mut st.search, 260.0);
                if let Some(d) = &data {
                    ui.label(theme::secondary(trf("{n} friends", &[("n", &d.0.len())]), 12.5));
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if refresh_button(ui, st.list.loading()) {
                        st.list.load(conn_key(), load);
                    }
                    if !st.selected.is_empty() && theme::button(ui, Kind::Plain, None, tr("Clear selection")).clicked() {
                        st.selected.clear();
                    }
                });
            });
            let Some(d) = super::slot_ui(ui, &st.list) else { return };
            let q = st.search.trim().to_lowercase();
            let shown: Vec<&Value> = d
                .0
                .iter()
                .filter(|f| q.is_empty() || tools::friend_name(f).to_lowercase().contains(&q) || state::s(f, "note").to_lowercase().contains(&q))
                .collect();
            // Groups by priority, plus any group id only seen on friends.
            let mut groups: Vec<(i64, String, i64)> =
                d.1.iter().map(|g| (state::i(g, "id"), state::s(g, "name").to_string(), state::i(g, "priority"))).collect();
            for f in &shown {
                let gid = state::i(f, "groupId");
                if !groups.iter().any(|g| g.0 == gid) {
                    groups.push((gid, state::s(f, "groupName").to_string(), i64::MAX));
                }
            }
            groups.sort_by_key(|g| g.2);
            for (gid, gname, _) in groups {
                let mut members: Vec<&Value> = shown.iter().copied().filter(|f| state::i(f, "groupId") == gid).collect();
                if members.is_empty() {
                    continue;
                }
                members.sort_by_key(|f| tools::friend_name(f).to_lowercase());
                ui.add_space(12.0);
                let all = members.iter().all(|f| st.selected.contains(state::s(f, "id")));
                ui.horizontal(|ui| {
                    let mut on = all;
                    if ui.checkbox(&mut on, "").changed() {
                        for f in &members {
                            let id = state::s(f, "id").to_string();
                            if on {
                                st.selected.insert(id);
                            } else {
                                st.selected.remove(&id);
                            }
                        }
                    }
                    let name = match gname.as_str() {
                        "**Default" | "" => tr("General"),
                        "OFFLINE" => tr("Offline"),
                        n => n,
                    };
                    ui.label(theme::bold(name, 13.5));
                    ui.label(theme::secondary(members.len().to_string(), 12.0));
                });
                for f in members {
                    friend_row(ui, st, f);
                }
            }
        });
    });
}

/// One friend: selection box, name, status and spectate button.
fn friend_row(ui: &mut Ui, st: &mut State, f: &Value) {
    let id = state::s(f, "id").to_string();
    ui.horizontal(|ui| {
        ui.set_min_height(32.0);
        ui.add_space(18.0);
        let mut on = st.selected.contains(&id);
        if ui.checkbox(&mut on, "").changed() {
            if on {
                st.selected.insert(id.clone());
            } else {
                st.selected.remove(&id);
            }
        }
        ui.label(theme::text(tools::friend_name(f), 13.5));
        let (text, color) = status(f);
        ui.label(RichText::new(text).size(12.0).color(color));
        let note_text = state::s(f, "note");
        if !note_text.is_empty() {
            ui.label(theme::secondary(note_text, 12.0));
        }
        if tools::friend_spectatable(f) {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if theme::button(ui, Kind::Plain, Some(ic::EYE), tr("Spectate")).clicked() {
                    let (body, name) = (tools::spectate_body(f), tools::friend_name(f));
                    run(tr("Spectate"), trf("Spectating {name}", &[("name", &name)]), move |api| api.post("/lol-spectator/v1/spectate/launch", Some(&body)).map(|_| ()));
                }
            });
        }
    });
}

/// Bulk removal of the selected friends.
fn delete_group(ui: &mut Ui, width: f32, st: &mut State) {
    let n = st.selected.len();
    if n == 0 {
        st.confirm.clear();
        return;
    }
    let title = if n == 1 { trf("Remove {n} friend", &[("n", &n)]) } else { trf("Remove {n} friends", &[("n", &n)]) };
    theme::group(ui, &title, None, width, |g| {
        g.custom(|ui| {
            ui.label(RichText::new(trf("This removes the selected friends from your friend list for good. To add them back you will have to send new friend requests. Type {word} to confirm.", &[("word", &CONFIRM_WORD)])).size(13.0).color(p().red));
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut st.confirm).hint_text(CONFIRM_WORD).desired_width(140.0));
                let ok = st.confirm.trim() == CONFIRM_WORD;
                let clicked = ui.add_enabled_ui(ok, |ui| theme::button(ui, Kind::Destructive, Some(ic::USER_MINUS), &title).clicked()).inner;
                if clicked {
                    let ids: Vec<String> = st.selected.drain().collect();
                    st.confirm.clear();
                    st.list.load(conn_key(), move |api| {
                        let mut done = 0;
                        let mut err = None;
                        for id in &ids {
                            match api.delete(&format!("/lol-chat/v1/friends/{}", api::enc(id))) {
                                Ok(_) => done += 1,
                                Err(e) => err = Some(e),
                            }
                        }
                        match err {
                            Some(e) => lcu::toast(true, trf("Removed {done} of {total} friends; last error: {e}", &[("done", &done), ("total", &ids.len()), ("e", &e)])),
                            None if done == 1 => lcu::toast(false, trf("{n} friend removed", &[("n", &done)])),
                            None => lcu::toast(false, trf("{n} friends removed", &[("n", &done)])),
                        }
                        load(api)
                    });
                }
                if theme::button(ui, Kind::Plain, None, tr("Cancel")).clicked() {
                    st.selected.clear();
                    st.confirm.clear();
                }
            });
        });
    });
}
