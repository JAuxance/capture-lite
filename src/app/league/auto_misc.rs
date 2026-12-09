//! Chat & status tab of the Automation page: auto reply, chat status and
//! offline lock, status message, ranked badge, scheduled friend invites and
//! the respawn timer. The automations run on the `lcu` thread
//! ([`crate::lcu::misc`], [`crate::lcu::gameflow`], [`crate::lcu::respawn`]);
//! buttons here call the client from short-lived threads.
//!
//! Ported from League Akari (MIT): `AutoMisc.vue`, the toolkit's chat
//! status, signature and fake ranked panels, and the respawn timer setting.

use crate::i18n::{tr, trf};
use crate::lcu::config::Config;
use crate::lcu::misc::{self, AVAILABILITIES, DIVISIONS, RANKED_QUEUES, TIERS};
use crate::lcu::state::{i, s};
use crate::lcu::{self, gameflow, respawn, Conn};
use crate::theme::{self, p, Kind};
use eframe::egui::{self, Ui};
use egui_phosphor::regular as ic;
use serde_json::Value;
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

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

/// UI state of the tab.
#[derive(Default)]
pub struct State {
    /// Auto-reply text being edited (`None` = shows the saved one).
    reply_draft: Option<String>,
    /// Status message being edited (`None` = shows the saved one).
    status_draft: Option<String>,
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

/// Single-line text field with a fixed width.
fn text_field(ui: &mut Ui, value: &mut String, hint: &str, width: f32) -> egui::Response {
    ui.add(egui::TextEdit::singleline(value).hint_text(hint).desired_width(width).margin(egui::vec2(8.0, 6.0)))
}

/// Draws the tab; edits `cfg`, which the page saves.
pub fn ui(ui: &mut Ui, width: f32, cfg: &mut Config, st: &mut State) {
    let connected = lcu::shared().conn == Conn::Connected;
    auto_reply(ui, width, cfg, st);
    mute_chat(ui, width, cfg, connected);
    chat_status(ui, width, cfg, st, connected);
    ranked_badge(ui, width, cfg, connected);
    friend_invites(ui, width, st, connected);
    respawn_timer(ui, width, cfg, connected);
}

/// Chat muting card. The in-game switch is applied at once when connected.
fn mute_chat(ui: &mut Ui, width: f32, cfg: &mut Config, connected: bool) {
    let m = &mut cfg.mute;
    theme::group(ui, tr("Mute chat"), Some(tr("Applies to every game. Pings and voice are not affected.")), width, |g| {
        g.row(tr("Mute champion select"), Some(tr("Mutes the other players as soon as they appear in champion select")), |ui| {
            theme::toggle(ui, &mut m.champ_select);
        });
        g.row(tr("Hide the chat in game"), Some(tr("Turns off the game's \"Show allied chat\" and \"Show all chat\" settings")), |ui| {
            let before = m.in_game;
            theme::toggle(ui, &mut m.in_game);
            if m.in_game != before && connected {
                let show = !m.in_game;
                lcu::spawn_call(tr("Chat in game"), move |api| lcu::mute::set_game_chat(api, show));
            }
        });
    });
}

/// Auto reply card.
fn auto_reply(ui: &mut Ui, width: f32, cfg: &mut Config, st: &mut State) {
    let m = &mut cfg.misc;
    theme::group(
        ui,
        tr("Auto reply"),
        Some(tr("Only answers private messages, at most once a minute per person. Lobby and champion select chats are never answered.")),
        width,
        |g| {
            g.row(tr("Reply automatically"), Some(tr("Answers new private messages with your text")), |ui| {
                theme::toggle(ui, &mut m.auto_reply);
            });
            g.row(tr("Only when Away"), Some(tr("Replies only while your chat status is Away")), |ui| {
                theme::toggle(ui, &mut m.reply_only_away);
            });
            g.row(tr("Reply text"), None, |ui| {
                let draft = st.reply_draft.get_or_insert_with(|| m.reply_text.clone());
                let dirty = *draft != m.reply_text;
                if ui.add_enabled_ui(dirty, |ui| theme::button(ui, Kind::Primary, None, tr("Save"))).inner.clicked() {
                    m.reply_text = draft.trim().to_string();
                    st.reply_draft = None;
                    return;
                }
                text_field(ui, draft, tr("I'm away, back soon"), 240.0);
            });
        },
    );
}

/// Availability, offline lock and status message card.
fn chat_status(ui: &mut Ui, width: f32, cfg: &mut Config, st: &mut State, connected: bool) {
    let m = &mut cfg.misc;
    let snap = lcu::snapshot();
    let current = snap.chat_me().map(|v| s(v, "availability").to_string()).unwrap_or_default();
    theme::group(ui, tr("Chat status"), None, width, |g| {
        if connected {
            g.row(tr("Availability"), None, |ui| {
                // "" when the status is not one the control offers (dnd...).
                let mut v: &'static str = AVAILABILITIES.iter().find(|a| a.0 == current).map(|a| a.0).unwrap_or("");
                let options = AVAILABILITIES.map(|(a, label)| (a, tr(label)));
                if theme::segmented(ui, &mut v, &options) {
                    misc::set_availability(v);
                    // Picking Online or Away by hand means the user no longer
                    // wants to stay offline.
                    if v != "offline" {
                        m.lock_offline = false;
                    }
                }
            });
        }
        g.row(tr("Stay offline"), Some(tr("Switches back to Offline when the client sets you Online or Away by itself")), |ui| {
            theme::toggle(ui, &mut m.lock_offline);
        });
        g.row(tr("Status message"), Some(tr("Saved and applied now; empty removes it")), |ui| {
            let draft = st.status_draft.get_or_insert_with(|| m.status_message.clone());
            if ui.add_enabled_ui(connected, |ui| theme::button(ui, Kind::Primary, None, tr("Apply"))).inner.clicked() {
                m.status_message = draft.clone();
                misc::apply_status_message(draft.clone());
                st.status_draft = None;
                return;
            }
            text_field(ui, draft, tr("Status message"), 240.0);
        });
        g.row(tr("Reapply at sign-in"), Some(tr("Sets the saved status message every time the client signs in")), |ui| {
            theme::toggle(ui, &mut m.status_message_on_login);
        });
    });
}

/// Ranked badge card.
fn ranked_badge(ui: &mut Ui, width: f32, cfg: &mut Config, connected: bool) {
    let r = &mut cfg.misc.ranked;
    let on_login = &mut cfg.misc.ranked_on_login;
    theme::group(
        ui,
        tr("Ranked badge"),
        Some(tr("Changes the rank shown on your chat card in the client, which other players can see. Your real rank does not change.")),
        width,
        |g| {
            g.row(tr("Queue"), None, |ui| {
                let shown = RANKED_QUEUES.iter().find(|q| q.0 == r.queue).map(|q| tr(q.1)).unwrap_or(&r.queue).to_string();
                egui::ComboBox::from_id_salt("ranked_queue").selected_text(shown).width(200.0).show_ui(ui, |ui| {
                    for (k, label) in RANKED_QUEUES {
                        ui.selectable_value(&mut r.queue, k.to_string(), tr(label));
                    }
                });
            });
            g.row(tr("Rank"), None, |ui| {
                if !misc::is_apex(&r.tier) {
                    egui::ComboBox::from_id_salt("ranked_division").selected_text(r.division.clone()).width(70.0).show_ui(ui, |ui| {
                        for d in DIVISIONS {
                            ui.selectable_value(&mut r.division, d.to_string(), d);
                        }
                    });
                }
                egui::ComboBox::from_id_salt("ranked_tier").selected_text(tier_label(&r.tier)).width(140.0).show_ui(ui, |ui| {
                    for t in TIERS {
                        ui.selectable_value(&mut r.tier, t.to_string(), tier_label(t));
                    }
                });
            });
            g.row(tr("Show this rank"), None, |ui| {
                if ui.add_enabled_ui(connected, |ui| theme::button(ui, Kind::Primary, None, tr("Apply"))).inner.clicked() {
                    misc::apply_ranked_status(r.clone());
                }
            });
            g.row(tr("Reapply at sign-in"), Some(tr("Sets this badge every time the client signs in")), |ui| {
                theme::toggle(ui, on_login);
            });
        },
    );
}

/// Display name of a tier ("GRANDMASTER" → "Grandmaster"); unknown tiers
/// are title-cased.
fn tier_label(tier: &str) -> String {
    let label = match tier {
        "IRON" => tr("Iron"),
        "BRONZE" => tr("Bronze"),
        "SILVER" => tr("Silver"),
        "GOLD" => tr("Gold"),
        "PLATINUM" => tr("Platinum"),
        "EMERALD" => tr("Emerald"),
        "DIAMOND" => tr("Diamond"),
        "MASTER" => tr("Master"),
        "GRANDMASTER" => tr("Grandmaster"),
        "CHALLENGER" => tr("Challenger"),
        _ => return title_case(tier),
    };
    label.to_string()
}

/// "GRANDMASTER" → "Grandmaster".
fn title_case(s: &str) -> String {
    let lower = s.to_lowercase();
    let mut c = lower.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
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

/// Respawn timer card, with the live countdown during games.
fn respawn_timer(ui: &mut Ui, width: f32, cfg: &mut Config, connected: bool) {
    let r = &mut cfg.respawn;
    let live = if connected && r.enabled { respawn::status() } else { None };
    if live.is_some() {
        ui.ctx().request_repaint_after(Duration::from_millis(200));
    }
    theme::group(ui, tr("Respawn timer"), Some(tr("Read from the game's own local data API while a game is running.")), width, |g| {
        g.row(tr("Track respawn time"), Some(tr("Counts down to your respawn while you are dead")), |ui| {
            theme::toggle(ui, &mut r.enabled);
        });
        if r.enabled {
            g.row(tr("Notify on respawn"), Some(tr("Shows a notification in Lookout when you are back")), |ui| {
                theme::toggle(ui, &mut r.notify);
            });
        }
        if let Some((left, total)) = live {
            g.row(&trf("Respawn in {n} s", &[("n", &(left.ceil() as u32))]), Some(&trf("Death timer: {n} s", &[("n", &(total.round() as u32))])), |_| {});
        }
    });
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
        assert_eq!(title_case("GRANDMASTER"), "Grandmaster");
    }
}
