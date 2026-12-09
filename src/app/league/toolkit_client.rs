//! Toolkit, "Client" tab: launch the client, restart or quit its interface,
//! fix its window size, stop the game process, lock the game settings file
//! and clear the item sets Lookout wrote.
//!
//! Ported from League Akari (MIT): `toolkit/client/Client.vue`, the
//! client-installation shard and `fixWindowMethodA`.

use super::{confirm_button, conn_key, connected, note, post, Fetch, Slot};
use crate::i18n::{tr, trf};
use crate::lcu::{self, api, tools};
use crate::theme::{self, Kind};
use eframe::egui::{self, Ui};
use egui_phosphor::regular as ic;
use std::path::PathBuf;

/// UI state of the tab.
pub struct State {
    /// Base width for the window fix (scaled by the client zoom).
    base_w: i32,
    /// Base height for the window fix.
    base_h: i32,
    /// Last check of the client process: (time, running). Process listing is
    /// too slow for every frame.
    running: (f64, bool),
    /// Installs found on this computer; `None` until the first scan.
    installs: Option<Vec<tools::Install>>,
    /// Config folder and lock state of the game settings files.
    lock: Fetch<(PathBuf, Option<bool>)>,
    /// Recommended folder and number of Lookout/Akari item sets in it.
    item_sets: Fetch<(PathBuf, usize)>,
}

impl Default for State {
    fn default() -> Self {
        State {
            base_w: tools::BASE_WIDTH,
            base_h: tools::BASE_HEIGHT,
            running: (f64::NEG_INFINITY, false),
            installs: None,
            lock: Fetch::default(),
            item_sets: Fetch::default(),
        }
    }
}

/// Converts a file-system error into an API error for the notifications.
fn io_err(e: std::io::Error) -> api::Error {
    api::Error::Net(e.to_string())
}

/// Draws the tab.
pub fn ui(ui: &mut Ui, width: f32, st: &mut State) {
    let on = connected();
    launch_group(ui, width, st, on);
    ui.add_enabled_ui(on, |ui| interface_group(ui, width, st));
    game_group(ui, width, st, on);
    ui.add_enabled_ui(on, |ui| item_sets_group(ui, width, st));
}

/// Client process: launch when installed but not running.
fn launch_group(ui: &mut Ui, width: f32, st: &mut State, on: bool) {
    let now = ui.input(|i| i.time);
    if now - st.running.0 > 2.0 {
        st.running = (now, lcu::discover::client_running());
    }
    let running = st.running.1;
    if !running {
        // Notice the client starting without waiting for another event.
        ui.ctx().request_repaint_after(std::time::Duration::from_secs(2));
    }
    if st.installs.is_none() {
        st.installs = Some(tools::find_installs());
    }
    let footer = if on { None } else { Some(tr("The other tools need the connection to the League client.")) };
    theme::group(ui, tr("League client"), footer, width, |g| {
        if running {
            g.row(
                tr("The League client is running"),
                Some(if on { tr("Lookout is connected to it.") } else { tr("Lookout will connect to it as soon as it is ready.") }),
                |ui| {
                    ui.label(egui::RichText::new(ic::CHECK_CIRCLE).size(20.0).color(theme::p().green));
                },
            );
            return;
        }
        let installs = st.installs.clone().unwrap_or_default();
        if installs.is_empty() {
            g.row(tr("No League of Legends install found"), Some(tr("Lookout looks for the Riot Client's list of installs.")), |ui| {
                if theme::button(ui, Kind::Secondary, Some(ic::ARROWS_CLOCKWISE), tr("Search again")).clicked() {
                    st.installs = None;
                }
            });
        }
        for inst in installs {
            let kind = match inst.kind {
                tools::InstallKind::Riot => "Riot Client",
                tools::InstallKind::Tencent => tr("Tencent launcher"),
            };
            let sub = format!("{} · {kind}", inst.dir.display());
            g.row(tr("Launch League of Legends"), Some(&sub), |ui| {
                if theme::button(ui, Kind::Primary, Some(ic::PLAY), tr("Launch")).clicked() {
                    match tools::launch(&inst) {
                        Ok(()) => lcu::toast(false, tr("Starting League of Legends…")),
                        Err(e) => lcu::toast(true, trf("Launch: {e}", &[("e", &e)])),
                    }
                }
            });
        }
    });
}

/// Client interface process and window.
fn interface_group(ui: &mut Ui, width: f32, st: &mut State) {
    theme::group(
        ui,
        tr("Client interface"),
        Some(tr("Restarting the interface does not leave a lobby or a game; quitting closes the whole client.")),
        width,
        |g| {
            g.row(tr("Restart the interface"), Some(tr("Fixes a frozen or blank client window")), |ui| {
                if theme::button(ui, Kind::Secondary, Some(ic::ARROWS_CLOCKWISE), tr("Restart")).clicked() {
                    post(tr("Restart the interface"), tr("Restarting the client interface"), "/riotclient/kill-and-restart-ux");
                }
            });
            g.row(tr("Close or reopen the interface"), Some(tr("The client keeps running in the background while its window is closed")), |ui| {
                if theme::button(ui, Kind::Secondary, Some(ic::APP_WINDOW), tr("Reopen")).clicked() {
                    post(tr("Reopen the interface"), tr("Opening the client interface"), "/riotclient/launch-ux");
                }
                if theme::button(ui, Kind::Secondary, Some(ic::X_SQUARE), tr("Close")).clicked() {
                    post(tr("Close the interface"), tr("Client interface closed"), "/riotclient/kill-ux");
                }
            });
            g.row(tr("Quit the client"), Some(tr("Closes the League client completely")), |ui| {
                if confirm_button(ui, ic::POWER, tr("Quit"), tr("Confirm quit")) {
                    post(tr("Quit the client"), tr("Closing the League client"), "/process-control/v1/process/quit");
                }
            });
            let sub = match tools::client_window_size() {
                Some((w, h)) => trf("Current window: {w} × {h} px. Resizes the window to this size times the client zoom and centres it. Use it when the window is stuck at a wrong size after a resolution change; may need Lookout to run as administrator.", &[("w", &w), ("h", &h)]),
                None => tr("Resizes the window to this size times the client zoom and centres it. Use it when the window is stuck at a wrong size after a resolution change; may need Lookout to run as administrator.").to_string(),
            };
            g.row(tr("Fix the window size"), Some(&sub), |ui| {
                if confirm_button(ui, ic::FRAME_CORNERS, tr("Fix"), tr("Confirm resize")) {
                    let (w, h) = (st.base_w, st.base_h);
                    super::run(tr("Fix the window size"), "", move |api| {
                        let zoom = tools::zoom_scale(api)?;
                        let (w, h) = tools::fix_window(zoom, w, h).map_err(api::Error::Net)?;
                        lcu::toast(false, trf("Client window resized to {w} × {h}", &[("w", &w), ("h", &h)]));
                        Ok(())
                    });
                }
                ui.add(egui::DragValue::new(&mut st.base_h).range(480..=2160).suffix(" px"));
                ui.label(theme::secondary("×", 13.0));
                ui.add(egui::DragValue::new(&mut st.base_w).range(800..=3840).suffix(" px"));
            });
        },
    );
}

/// Game process and settings file.
fn game_group(ui: &mut Ui, width: f32, st: &mut State, on: bool) {
    if on {
        st.lock.ensure(conn_key(), |api| {
            let dir = tools::config_dir(&tools::install_dir(api)?, &tools::region());
            let locked = tools::settings_locked(&dir);
            Ok((dir, locked))
        });
    }
    theme::group(
        ui,
        tr("Game"),
        Some(tr("Locking makes PersistedSettings.json and game.cfg read-only, so the game cannot change your settings (useful when several accounts share a computer). Unlock before changing settings in game, or they will not be kept.")),
        width,
        |g| {
            g.row(tr("Stop the game"), Some(tr("Ends the League of Legends game process right away (you will be disconnected from the match)")), |ui| {
                if confirm_button(ui, ic::STOP_CIRCLE, tr("Stop game"), tr("Confirm stop")) {
                    match tools::kill_processes(tools::GAME_EXE) {
                        Ok(n) => lcu::toast(false, trf("Game process stopped ({n})", &[("n", &n)])),
                        Err(e) => lcu::toast(true, trf("Stop the game: {e}", &[("e", &e)])),
                    }
                }
            });
            let slot = if on { st.lock.get() } else { Slot::Idle };
            let (sub, state) = match &slot {
                Slot::Ready(v) => match v.1 {
                    Some(locked) => {
                        let dir = v.0.display();
                        let text = if locked { trf("Locked · {dir}", &[("dir", &dir)]) } else { trf("Not locked · {dir}", &[("dir", &dir)]) };
                        (text, Some(locked))
                    }
                    None => (trf("No settings file yet in {dir}", &[("dir", &v.0.display())]), None),
                },
                Slot::Loading => (tr("Checking…").to_string(), None),
                Slot::Failed(e) => (trf("Unavailable: {e}", &[("e", e)]), None),
                Slot::Idle => (tr("Needs the connection to the League client").to_string(), None),
            };
            g.row(tr("Lock the game settings"), Some(&sub), |ui| {
                let mut locked = state.unwrap_or(false);
                let enabled = state.is_some() && !matches!(slot, Slot::Loading);
                if ui.add_enabled_ui(enabled, |ui| theme::toggle(ui, &mut locked)).inner.changed() {
                    st.lock.load(conn_key(), move |api| {
                        let dir = tools::config_dir(&tools::install_dir(api)?, &tools::region());
                        tools::set_settings_locked(&dir, locked).map_err(io_err)?;
                        lcu::toast(false, if locked { tr("Game settings locked") } else { tr("Game settings unlocked") });
                        Ok((dir.clone(), tools::settings_locked(&dir)))
                    });
                }
            });
        },
    );
}

/// Item sets written to the client's Recommended folder.
fn item_sets_group(ui: &mut Ui, width: f32, st: &mut State) {
    if connected() {
        st.item_sets.ensure(conn_key(), |api| {
            let dir = tools::recommended_dir(&tools::install_dir(api)?, &tools::region());
            let n = tools::count_item_sets(&dir);
            Ok((dir, n))
        });
    }
    theme::group(ui, tr("Item sets"), Some(tr("Only the item sets written by Lookout (or League Akari) are removed; your own sets stay.")), width, |g| {
        let sub = match st.item_sets.get() {
            Slot::Ready(v) => {
                let args: [(&str, &dyn std::fmt::Display); 2] = [("n", &v.1), ("dir", &v.0.display())];
                if v.1 == 1 { trf("{n} set in {dir}", &args) } else { trf("{n} sets in {dir}", &args) }
            }
            Slot::Loading => tr("Checking…").into(),
            Slot::Failed(e) => trf("Unavailable: {e}", &[("e", &e)]),
            Slot::Idle => tr("Needs the connection to the League client").into(),
        };
        g.row(tr("Remove Lookout item sets"), Some(&sub), |ui| {
            let any = st.item_sets.ready().is_some_and(|v| v.1 > 0);
            let clicked = ui.add_enabled_ui(any, |ui| confirm_button(ui, ic::TRASH, tr("Remove||delete"), tr("Confirm removal"))).inner;
            if clicked {
                st.item_sets.load(conn_key(), |api| {
                    let dir = tools::recommended_dir(&tools::install_dir(api)?, &tools::region());
                    let n = tools::clear_item_sets(&dir).map_err(io_err)?;
                    lcu::toast(false, if n == 1 { trf("{n} item set removed", &[("n", &n)]) } else { trf("{n} item sets removed", &[("n", &n)]) });
                    Ok((dir.clone(), tools::count_item_sets(&dir)))
                });
            }
        });
        g.custom(|ui| note(ui, tr("The client reads these sets when a game starts: changes apply to the next game.")));
    });
}
