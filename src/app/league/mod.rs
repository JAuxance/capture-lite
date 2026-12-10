//! "League" section of the app: ongoing game, match history, in-game
//! assistant, automation and client tools (features ported from League Akari).
//!
//! The pages only read [`crate::lcu`] state and call the client API; all the
//! automation runs on the `lcu` thread, whether a page is open or not.

pub mod assistant;
pub mod auto_champ;
pub mod auto_gameflow;
pub mod auto_misc;
pub mod auto_select;
pub mod automation;
pub mod history;
pub mod mini;
pub mod ongoing;
pub mod overlay;
pub mod loading;
mod tag_editor;
pub mod toolkit;
pub mod widgets;

use crate::i18n::{tr, trf, trk};
use crate::lcu::{self, Conn};
use crate::theme::{self, p, Kind};
use eframe::egui::{RichText, Ui};
use egui_phosphor::regular as ic;

/// Page of the section.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Page {
    /// Players of the game in progress (lobby, champion select, in game).
    Ongoing,
    /// Match history of any player.
    History,
    /// Overlays, alerts and game settings (spell panel, Mini Lookout, beep...).
    Assistant,
    /// Automation settings (accept, pick/ban, runes, chat...).
    Automation,
    /// One-shot client tools.
    Toolkit,
}

impl Page {
    /// Sidebar entries: page, icon, label (English: the code that draws it
    /// passes it to `tr`).
    /// Match history is not listed: it opens from the account header (own
    /// history) and from the player cards.
    pub const ALL: [(Page, &'static str, &'static str); 4] = [
        (Page::Ongoing, ic::BROADCAST, trk("Ongoing game")),
        (Page::Assistant, ic::CROSSHAIR, trk("Assistant")),
        (Page::Automation, ic::LIGHTNING, trk("Automation")),
        (Page::Toolkit, ic::TOOLBOX, trk("Toolkit")),
    ];

    pub fn icon(self) -> &'static str {
        if self == Page::History {
            return ic::CLOCK_COUNTER_CLOCKWISE;
        }
        Self::ALL.iter().find(|e| e.0 == self).map(|e| e.1).unwrap_or(ic::SWORD)
    }

    pub fn label(self) -> &'static str {
        if self == Page::History {
            return trk("Match history");
        }
        Self::ALL.iter().find(|e| e.0 == self).map(|e| e.2).unwrap_or("")
    }
}

/// UI state of every page (kept while switching pages).
#[derive(Default)]
pub struct ClientUi {
    pub ongoing: ongoing::State,
    pub history: history::State,
    pub assistant: assistant::State,
    pub automation: automation::State,
    pub toolkit: toolkit::State,
}

impl ClientUi {
    /// Draws `page` in the central area. Returns the page to switch to when
    /// the user asked for another one (e.g. a player's match history).
    pub fn page(&mut self, ui: &mut Ui, page: Page) -> Option<Page> {
        match page {
            Page::Ongoing => {
                ongoing::ui(ui, &mut self.ongoing);
                if let Some(puuid) = ongoing::take_open_history(&mut self.ongoing) {
                    self.history.open(&puuid, None);
                    return Some(Page::History);
                }
            }
            Page::History => history::ui(ui, &mut self.history),
            Page::Automation => automation::ui(ui, &mut self.automation),
            // Drawn by the app shell (`App::update`): it also edits the app settings.
            Page::Assistant => {}
            Page::Toolkit => toolkit::ui(ui, &mut self.toolkit),
        }
        None
    }
}

/// Connection settings and status (Toolkit, "Client" tab).
pub(super) fn connection_group(ui: &mut Ui, width: f32, cfg: &mut lcu::config::Config) {
    theme::group(
        ui,
        tr("Connection"),
        Some(tr("Lookout talks to the League client through its local API, like the client's own interface. It never reads game memory, never simulates keys, and keeps hidden the names Riot hides in ranked champion select.")),
        width,
        |g| {
            g.row(tr("Connect automatically"), Some(tr("When one League client is running")), |ui| {
                theme::toggle(ui, &mut cfg.connection.auto_connect);
            });
            g.row(tr("Match history source"), Some(tr("Riot servers are faster and give more details; the client works everywhere")), |ui| {
                let mut v = if cfg.connection.source == "lcu" { 1u8 } else { 0 };
                if theme::segmented(ui, &mut v, &[(0, tr("Riot servers")), (1, tr("Client"))]) {
                    cfg.connection.source = if v == 1 { "lcu".into() } else { "sgp".into() };
                }
            });
            g.custom(|ui| status_block(ui));
        },
    );
}

/// Connection status with the list of running clients and connect buttons.
pub fn status_block(ui: &mut Ui) {
    let c = p();
    let (conn, creds, clients, unreadable, error) = {
        let sh = lcu::shared();
        (sh.conn, sh.creds.clone(), sh.clients.clone(), sh.unreadable, sh.error.clone())
    };
    match conn {
        Conn::Connected => {
            let me = lcu::snapshot().me().cloned();
            let name = me
                .as_ref()
                .map(|m| format!("{}#{}", lcu::state::s(m, "gameName"), lcu::state::s(m, "tagLine")))
                .unwrap_or_default();
            ui.horizontal(|ui| {
                ui.label(RichText::new(ic::PLUG_CHARGING).size(16.0).color(c.green));
                ui.label(theme::bold(if name.len() > 1 { trf("Connected as {name}", &[("name", &name)]) } else { tr("Connected").to_string() }, 13.5));
                if let Some(cr) = &creds {
                    ui.label(theme::secondary(cr.region.clone(), 12.5));
                }
                ui.with_layout(eframe::egui::Layout::right_to_left(eframe::egui::Align::Center), |ui| {
                    if theme::button(ui, Kind::Secondary, None, tr("Disconnect")).clicked() {
                        let mut sh = lcu::shared();
                        sh.manual_off = true;
                        sh.wanted = None;
                    }
                });
            });
        }
        Conn::Connecting => {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(theme::text(tr("Connecting to the League client…"), 13.5));
            });
        }
        Conn::Disconnected => {
            let msg = if clients.is_empty() {
                if unreadable {
                    tr("The League client is running as administrator: start Lookout as administrator too to connect.")
                } else {
                    tr("Waiting for the League client to start.")
                }
            } else {
                tr("League client found.")
            };
            ui.add(eframe::egui::Label::new(theme::secondary(msg, 13.5)).wrap());
            for cl in clients {
                ui.horizontal(|ui| {
                    ui.add_space(24.0);
                    ui.label(theme::secondary(trf("{client} · port {port}", &[("client", &if cl.region.is_empty() { tr("Client") } else { &cl.region }), ("port", &cl.port)]), 12.5));
                    if theme::button(ui, Kind::Primary, None, tr("Connect")).clicked() {
                        let mut sh = lcu::shared();
                        sh.manual_off = false;
                        sh.wanted = Some(cl.pid);
                    }
                });
            }
            if let Some(e) = error {
                ui.label(RichText::new(e).size(12.0).color(c.text3));
            }
        }
    }
}

/// Placeholder shown by a page that needs the client while it is not connected.
/// Returns true when connected.
pub fn require_connection(ui: &mut Ui) -> bool {
    require_connection_in(ui, 30.0)
}

/// `require_connection` for a caller already inside the padded content
/// column: `pad` is the left margin still to add (0 there).
pub fn require_connection_in(ui: &mut Ui, pad: f32) -> bool {
    if lcu::shared().conn == Conn::Connected {
        return true;
    }
    // Same place and shape as the other empty pages: two plain lines under
    // the page title.
    eframe::egui::Frame::none().inner_margin(eframe::egui::Margin { left: pad, right: pad, top: 26.0, bottom: 0.0 }).show(ui, |ui| {
        ui.set_max_width(520.0);
        ui.label(theme::bold(tr("Not connected to the League client"), 16.0));
        ui.add_space(2.0);
        status_block(ui);
        // Nothing running: the way out of this page is to start the game.
        // The install list is read once (it scans the Riot Client's files).
        static INSTALLS: std::sync::OnceLock<Vec<lcu::tools::Install>> = std::sync::OnceLock::new();
        let waiting = {
            let sh = lcu::shared();
            sh.conn == Conn::Disconnected && sh.clients.is_empty() && !sh.unreadable
        };
        if let Some(inst) = waiting.then(|| INSTALLS.get_or_init(lcu::tools::find_installs).first()).flatten() {
            ui.add_space(12.0);
            if theme::button(ui, Kind::Secondary, None, tr("Launch League of Legends")).clicked() {
                match lcu::tools::launch(inst) {
                    Ok(()) => lcu::toast(false, tr("Starting League of Legends…")),
                    Err(e) => lcu::toast(true, trf("Launch: {e}", &[("e", &e)])),
                }
            }
        }
    });
    false
}
