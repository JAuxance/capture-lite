//! Toolkit, "Friends" tab: scheduled friend invites. The friends picked
//! here are invited once, as soon as they are available, by the `lcu`
//! thread ([`crate::lcu::gameflow`]).
//!
//! Ported from League Akari (MIT): the invite panel of `AutoMisc.vue`.

use crate::i18n::{tr, trf};
use crate::lcu::state::{i, s};
use crate::lcu::{self, gameflow};
use crate::theme::{self, p, Kind};
use eframe::egui::{self, Ui};
use egui_phosphor::regular as ic;
use serde_json::Value;
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

/// One friend of the invite picker.
#[derive(Clone, Debug)]
pub struct Friend {
    /// Stable id used for invites.
    pub puuid: String,
    /// `gameName#tagLine`.
    pub name: String,
    /// Chat availability (`chat`, `away`, `dnd`, `offline`...).
    pub availability: String,
}

/// Friend list loaded on demand from `GET /lol-chat/v1/friends`.
#[derive(Default)]
pub struct Friends {
    /// A load is running.
    pub loading: bool,
    /// Last load error.
    pub error: Option<String>,
    /// Friends, online ones first.
    pub list: Vec<Friend>,
}

/// UI state of the invite card.
#[derive(Default)]
pub struct State {
    /// Friend list, filled by a background thread.
    friends: Arc<Mutex<Friends>>,
    /// Friends ticked in the picker (PUUIDs).
    selected: BTreeSet<String>,
    /// Name filter of the picker.
    filter: String,
}

/// Starts loading the friend list in the background.
fn load_friends(friends: &Arc<Mutex<Friends>>) {
    let Some(api) = lcu::api() else {
        friends.lock().unwrap().error = Some(tr("Not connected to the League client").into());
        return;
    };
    friends.lock().unwrap().loading = true;
    let out = friends.clone();
    std::thread::spawn(move || {
        let res = api.get("/lol-chat/v1/friends");
        let mut f = out.lock().unwrap();
        f.loading = false;
        match res {
            Ok(v) => {
                f.error = None;
                f.list = parse_friends(&v);
            }
            Err(e) => f.error = Some(e.to_string()),
        }
        drop(f);
        lcu::repaint();
    });
}

/// Friends of a `/lol-chat/v1/friends` answer, online first, then by name.
fn parse_friends(v: &Value) -> Vec<Friend> {
    let mut list: Vec<Friend> = v
        .as_array()
        .into_iter()
        .flatten()
        .filter(|f| !s(f, "puuid").is_empty() && i(f, "summonerId") != 0)
        .map(|f| Friend {
            puuid: s(f, "puuid").to_string(),
            name: format!("{}#{}", s(f, "gameName"), s(f, "gameTag")),
            availability: s(f, "availability").to_string(),
        })
        .collect();
    list.sort_by_key(|f| (availability_rank(&f.availability), f.name.to_lowercase()));
    list
}

/// Sort key of an availability (available first, offline last).
fn availability_rank(a: &str) -> u8 {
    match a {
        "chat" => 0,
        "away" | "dnd" | "mobile" => 1,
        "offline" | "" => 3,
        _ => 2,
    }
}

/// Colour of an availability dot.
fn availability_color(a: &str) -> egui::Color32 {
    let c = p();
    match a {
        "chat" => c.green,
        "away" => c.red,
        "dnd" => c.yellow,
        "mobile" => c.teal,
        _ => c.text3,
    }
}

/// Draws the card.
pub fn ui(ui: &mut Ui, width: f32, st: &mut State) {
    friend_invites(ui, width, st, super::connected());
}

/// Scheduled friend invites card.
fn friend_invites(ui: &mut Ui, width: f32, st: &mut State, connected: bool) {
    let c = p();
    let scheduled = gameflow::friends_to_invite();
    theme::group(
        ui,
        tr("Invite friends"),
        Some(tr("One-shot: each friend is invited once, as soon as they are available (Online) and you are in a lobby you can invite to. The list is cleared when the lobby closes.")),
        width,
        |g| {
            if !scheduled.is_empty() {
                let names: Vec<String> = {
                    let f = st.friends.lock().unwrap();
                    scheduled
                        .iter()
                        .map(|p| f.list.iter().find(|x| x.puuid == *p).map(|x| x.name.clone()).unwrap_or_else(|| tr("Friend").into()))
                        .collect()
                };
                let title = if scheduled.len() > 1 { trf("Waiting for {n} friends", &[("n", &scheduled.len())]) } else { tr("Waiting for 1 friend").to_string() };
                g.row(&title, Some(&names.join(", ")), |ui| {
                    if theme::button(ui, Kind::Secondary, Some(ic::X), tr("Clear")).clicked() {
                        gameflow::set_friends_to_invite(Vec::new());
                    }
                });
            }
            if !connected {
                g.row(tr("Not connected"), Some(tr("Connect to the League client to pick friends")), |_| {});
                return;
            }
            g.custom(|ui| {
                let (loading, error, list) = {
                    let f = st.friends.lock().unwrap();
                    (f.loading, f.error.clone(), f.list.clone())
                };
                ui.horizontal(|ui| {
                    theme::search_field(ui, &mut st.filter, 220.0);
                    if loading {
                        ui.spinner();
                    } else if theme::button(ui, Kind::Secondary, Some(ic::ARROWS_CLOCKWISE), if list.is_empty() { tr("Load friends") } else { tr("Refresh") }).clicked()
                    {
                        load_friends(&st.friends);
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let n = st.selected.len();
                        let label = if n > 0 { trf("Invite {n} when available", &[("n", &n)]) } else { tr("Invite when available").to_string() };
                        if ui.add_enabled_ui(n > 0, |ui| theme::button(ui, Kind::Primary, Some(ic::USER_PLUS), &label)).inner.clicked() {
                            gameflow::set_friends_to_invite(st.selected.iter().cloned().collect());
                            st.selected.clear();
                        }
                    });
                });
                if let Some(e) = error {
                    ui.add_space(6.0);
                    ui.label(egui::RichText::new(e).size(12.0).color(c.red));
                }
                if list.is_empty() {
                    return;
                }
                ui.add_space(8.0);
                let filter = st.filter.to_lowercase();
                egui::ScrollArea::vertical().id_salt("friend_picker").max_height(260.0).auto_shrink([false, true]).show(ui, |ui| {
                    for f in list.iter().filter(|f| filter.is_empty() || f.name.to_lowercase().contains(&filter)) {
                        let mut on = st.selected.contains(&f.puuid);
                        ui.horizontal(|ui| {
                            ui.set_min_height(28.0);
                            if ui.checkbox(&mut on, "").changed() {
                                if on {
                                    st.selected.insert(f.puuid.clone());
                                } else {
                                    st.selected.remove(&f.puuid);
                                }
                            }
                            ui.label(egui::RichText::new("●").size(10.0).color(availability_color(&f.availability)));
                            ui.label(theme::text(&f.name, 13.5));
                            if scheduled.contains(&f.puuid) {
                                theme::pill(ui, tr("Waiting"), c.accent);
                            }
                        });
                    }
                });
            });
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn friends_sorted_online_first() {
        let v = json!([
            {"puuid": "a", "summonerId": 1, "gameName": "zed", "gameTag": "EUW", "availability": "offline"},
            {"puuid": "b", "summonerId": 2, "gameName": "Bob", "gameTag": "EUW", "availability": "chat"},
            {"puuid": "", "summonerId": 3, "gameName": "nopuuid", "gameTag": "X", "availability": "chat"}
        ]);
        let list = parse_friends(&v);
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].name, "Bob#EUW");
    }
}
