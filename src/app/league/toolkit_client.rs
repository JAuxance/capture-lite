//! Toolkit, "Client" tab: the connection to the client, launching it,
//! restarting or quitting its interface, fixing its window size and stopping
//! the game process.
//!
//! Ported from League Akari (MIT): `toolkit/client/Client.vue`, the
//! client-installation shard and `fixWindowMethodA`.

use super::{confirm_button, connected, post};
use crate::i18n::{tr, trf};
use crate::lcu::{self, api, tools};
use crate::theme::{self, Kind};
use eframe::egui::{self, Ui};
use egui_phosphor::regular as ic;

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
}

impl Default for State {
    fn default() -> Self {
        State {
            base_w: tools::BASE_WIDTH,
            base_h: tools::BASE_HEIGHT,
            running: (f64::NEG_INFINITY, false),
            installs: None,
        }
    }
}

/// Draws the tab.
pub fn ui(ui: &mut Ui, width: f32, st: &mut State) {
    let on = connected();
    // Connection settings: saved immediately, like the Automation page.
    let mut cfg = lcu::config::get();
    let before = cfg.clone();
    super::super::connection_group(ui, width, &mut cfg);
    if cfg != before {
        lcu::config::commit(&before, cfg);
    }
    launch_group(ui, width, st, on);
    ui.add_enabled_ui(on, |ui| interface_group(ui, width, st));
    game_group(ui, width);
}

/// Client process: launch when installed but not running. Nothing is drawn
/// while it runs: the Connection group above already says so.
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
    if running {
        return;
    }
    let footer = if on { None } else { Some(tr("The other tools need the connection to the League client.")) };
    theme::group(ui, tr("League client"), footer, width, |g| {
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

/// Game process.
fn game_group(ui: &mut Ui, width: f32) {
    theme::group(ui, tr("Game"), None, width, |g| {
        g.row(tr("Stop the game"), Some(tr("Ends the League of Legends game process right away (you will be disconnected from the match)")), |ui| {
            if confirm_button(ui, ic::STOP_CIRCLE, tr("Stop game"), tr("Confirm stop")) {
                match tools::kill_processes(tools::GAME_EXE) {
                    Ok(n) => lcu::toast(false, trf("Game process stopped ({n})", &[("n", &n)])),
                    Err(e) => lcu::toast(true, trf("Stop the game: {e}", &[("e", &e)])),
                }
            }
        });
    });
}
