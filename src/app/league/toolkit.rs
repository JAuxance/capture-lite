//! Toolkit page: the connection to the client and one-shot client tools,
//! one tab per family.
//!
//! Ported from League Akari (MIT): the Toolkit views (client, in-process,
//! lobby, misc, claim tools, friend tools) and the champion-select tools of
//! its secondary "Activity" window (bench swap, skin picker, dodge, ready
//! check). Each tool calls the client API once, on click, from a short-lived
//! thread ([`lcu::spawn_call`]); results and errors show as notifications.
//! Destructive tools ask for a confirmation first ([`confirm_button`]).
//!
//! The back end (payloads, paths, Win32 and file helpers) lives in
//! [`crate::lcu::tools`].

#[path = "toolkit_champ.rs"]
mod champ;
#[path = "toolkit_client.rs"]
mod client;
#[path = "toolkit_flow.rs"]
mod flow;
#[path = "toolkit_friends.rs"]
mod friends;
#[path = "toolkit_invites.rs"]
mod invites;
#[path = "toolkit_lobby.rs"]
mod lobby;
#[path = "toolkit_profile.rs"]
mod profile;
#[path = "toolkit_rewards.rs"]
mod rewards;

use crate::i18n::{tr, trf, trk};
use crate::lcu::{self, api, api::Lcu};
use crate::theme::{self, Kind};
use eframe::egui::{self, Margin, Ui};
use egui_phosphor::regular as ic;
use std::sync::{Arc, Mutex};

/// Tabs of the page.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum Tab {
    /// Connection, client process, window and install.
    #[default]
    Client,
    /// Ready check, matchmaking, lobby, post-game, queue lobbies and Swarm tools.
    Queue,
    /// Dodge, bench swap, skin picker, session summary.
    Champ,
    /// Profile background, cosmetics and ranked badge.
    Profile,
    /// Friend list: invites, spectate, bulk delete.
    Friends,
    /// Reward grants, event hub, missions.
    Rewards,
}

/// Tab bar entries: tab, icon, label.
const TABS: [(Tab, &str, &str); 6] = [
    (Tab::Client, ic::DESKTOP, trk("Client")),
    (Tab::Queue, ic::PLAY_CIRCLE, trk("Queue & lobby")),
    (Tab::Champ, ic::USERS_THREE, trk("Champion select")),
    (Tab::Profile, ic::USER_CIRCLE, trk("Profile")),
    (Tab::Friends, ic::ADDRESS_BOOK, trk("Friends")),
    (Tab::Rewards, ic::GIFT, trk("Rewards")),
];

/// UI state of the page (kept while switching pages).
#[derive(Default)]
pub struct State {
    /// Selected tab.
    pub tab: Tab,
    /// Client tab.
    client: client::State,
    /// Champion-select tab.
    champ: champ::State,
    /// Queue & lobby tab (lobby tools).
    lobby: lobby::State,
    /// Profile tab.
    profile: profile::State,
    /// Rewards tab.
    rewards: rewards::State,
    /// Friends tab.
    friends: friends::State,
    /// Friends tab (scheduled invites).
    invites: invites::State,
}

/// Draws the page. The Client tab works while disconnected (it can launch
/// the client); every other tab needs the connection.
pub fn ui(ui: &mut Ui, st: &mut State) {
    let mut tab = st.tab;
    super::widgets::header(ui, super::Page::Toolkit, |ui| {
        let tabs = TABS.map(|(t, icon, label)| (t, icon, tr(label)));
        theme::tabs(ui, &mut tab, &tabs);
    });
    st.tab = tab;
    if st.tab != Tab::Client && !super::require_connection(ui) {
        return;
    }
    // After a tab change the content fades in; the header stays still.
    theme::tab_content(ui, |ui| {
        egui::ScrollArea::vertical().id_salt(("toolkit", st.tab as u8)).auto_shrink([false, false]).show(ui, |ui| {
            let (width, pad) = theme::column(ui.available_width(), 820.0);
            egui::Frame::none().inner_margin(Margin { left: pad, right: pad, top: 26.0, bottom: 48.0 }).show(ui, |ui| {
                ui.set_width(width);
                match st.tab {
                    Tab::Client => client::ui(ui, width, &mut st.client),
                    Tab::Queue => {
                        flow::ui(ui, width);
                        lobby::ui(ui, width, &mut st.lobby);
                    }
                    Tab::Champ => champ::ui(ui, width, &mut st.champ),
                    Tab::Profile => profile::ui(ui, width, &mut st.profile),
                    Tab::Friends => {
                        invites::ui(ui, width, &mut st.invites);
                        friends::ui(ui, width, &mut st.friends);
                    }
                    Tab::Rewards => rewards::ui(ui, width, &mut st.rewards),
                }
            });
        });
    });
}

// ---------------------------------------------------------------- Shared helpers

/// True when connected to the client.
pub(super) fn connected() -> bool {
    lcu::shared().conn == lcu::Conn::Connected
}

/// Identifies the current connection, so cached data is reloaded after a
/// reconnection (another account may be logged in).
pub(super) fn conn_key() -> String {
    lcu::shared().creds.as_ref().map(|c| format!("{}:{}", c.pid, c.port)).unwrap_or_default()
}

/// Runs a tool on a background thread: `f` calls the client; on success a
/// green notification says `ok`, on failure a red one starts with `what`.
fn run(what: &'static str, ok: impl Into<String>, f: impl FnOnce(&Lcu) -> api::Result<()> + Send + 'static) {
    let ok = ok.into();
    lcu::spawn_call(what, move |api| {
        f(api)?;
        if !ok.is_empty() {
            lcu::toast(false, ok);
        }
        Ok(())
    });
}

/// Same as [`run`] for a single POST without a body.
fn post(what: &'static str, ok: &'static str, path: &'static str) {
    run(what, ok, move |api| api.post(path, None).map(|_| ()));
}

/// How long an armed confirmation button waits for its second click.
const CONFIRM_SECS: f64 = 4.0;

/// Two-step button for destructive tools, like the app's "Delete" button:
/// the first click arms it (red, `confirm` label), a second click within a
/// few seconds returns true. It disarms by itself after that.
fn confirm_button(ui: &mut Ui, icon: &str, label: &str, confirm: &str) -> bool {
    let id = ui.id().with(("confirm", label));
    let now = ui.input(|i| i.time);
    let armed_at: Option<f64> = ui.ctx().data(|d| d.get_temp(id));
    let armed = armed_at.is_some_and(|t| now - t < CONFIRM_SECS);
    let clicked = if armed {
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
        theme::button(ui, Kind::Destructive, Some(ic::WARNING), confirm).clicked()
    } else {
        theme::button(ui, Kind::Secondary, Some(icon), label).clicked()
    };
    if clicked {
        if armed {
            ui.ctx().data_mut(|d| d.remove::<f64>(id));
            return true;
        }
        ui.ctx().data_mut(|d| d.insert_temp(id, now));
    } else if armed_at.is_some() && !armed {
        ui.ctx().data_mut(|d| d.remove::<f64>(id));
    }
    false
}

/// Muted explanation line inside a card.
fn note(ui: &mut Ui, text: &str) {
    ui.add(egui::Label::new(theme::secondary(text, 12.5)).wrap());
}

/// Loading state of data fetched for the page.
pub enum Slot<T> {
    /// Never requested.
    Idle,
    /// Request in flight.
    Loading,
    /// Loaded (shared, cheap to clone every frame).
    Ready(Arc<T>),
    /// The request failed: message for the user.
    Failed(String),
}

impl<T> Clone for Slot<T> {
    fn clone(&self) -> Self {
        match self {
            Slot::Idle => Slot::Idle,
            Slot::Loading => Slot::Loading,
            Slot::Ready(v) => Slot::Ready(v.clone()),
            Slot::Failed(e) => Slot::Failed(e.clone()),
        }
    }
}

/// Shared part of a [`Fetch`]: the slot plus what identifies its request.
struct FetchInner<T> {
    /// Incremented by every request; a late answer of an older request is dropped.
    generation: u64,
    /// Key of the last request (connection, champion id...).
    key: String,
    /// Current state.
    slot: Slot<T>,
}

/// Data loaded from the client on a background thread, for the UI.
pub struct Fetch<T> {
    /// State shared with the loading thread.
    inner: Arc<Mutex<FetchInner<T>>>,
}

impl<T> Default for Fetch<T> {
    fn default() -> Self {
        Fetch { inner: Arc::new(Mutex::new(FetchInner { generation: 0, key: String::new(), slot: Slot::Idle })) }
    }
}

impl<T: Send + Sync + 'static> Fetch<T> {
    /// Starts loading with `f` (replaces any request in flight).
    pub(super) fn load(&self, key: impl Into<String>, f: impl FnOnce(&Lcu) -> api::Result<T> + Send + 'static) {
        let gen = {
            let mut g = self.inner.lock().unwrap();
            g.generation += 1;
            g.key = key.into();
            g.slot = Slot::Loading;
            g.generation
        };
        let inner = self.inner.clone();
        let Some(api) = lcu::api() else {
            inner.lock().unwrap().slot = Slot::Failed(tr("Not connected to the League client").into());
            return;
        };
        std::thread::spawn(move || {
            let res = f(&api);
            let mut g = inner.lock().unwrap();
            if g.generation == gen {
                g.slot = match res {
                    Ok(v) => Slot::Ready(Arc::new(v)),
                    Err(e) => Slot::Failed(e.to_string()),
                };
            }
            drop(g);
            lcu::repaint();
        });
    }

    /// Loads when never loaded or when `key` changed since the last load.
    pub(super) fn ensure(&self, key: impl Into<String>, f: impl FnOnce(&Lcu) -> api::Result<T> + Send + 'static) {
        let key = key.into();
        let stale = {
            let g = self.inner.lock().unwrap();
            matches!(g.slot, Slot::Idle) || g.key != key
        };
        if stale {
            self.load(key, f);
        }
    }

    /// Current state (cheap clone).
    pub(super) fn get(&self) -> Slot<T> {
        self.inner.lock().unwrap().slot.clone()
    }

    /// Loaded data, if any.
    fn ready(&self) -> Option<Arc<T>> {
        match self.get() {
            Slot::Ready(v) => Some(v),
            _ => None,
        }
    }

    /// True while a request is in flight.
    fn loading(&self) -> bool {
        matches!(self.get(), Slot::Loading)
    }

    /// Forgets the data (next `ensure` reloads).
    fn clear(&self) {
        let mut g = self.inner.lock().unwrap();
        g.generation += 1;
        g.slot = Slot::Idle;
        g.key.clear();
    }
}

/// Shows a spinner while `fetch` loads and its error when it failed;
/// returns the data when ready.
fn slot_ui<T: Send + Sync + 'static>(ui: &mut Ui, fetch: &Fetch<T>) -> Option<Arc<T>> {
    match fetch.get() {
        Slot::Ready(v) => Some(v),
        Slot::Loading => {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(theme::secondary(tr("Loading…"), 13.0));
            });
            None
        }
        Slot::Failed(e) => {
            ui.label(egui::RichText::new(trf("Could not load: {e}", &[("e", &e)])).size(12.5).color(theme::p().red));
            None
        }
        Slot::Idle => None,
    }
}

/// Refresh icon button; returns true when clicked.
fn refresh_button(ui: &mut Ui, busy: bool) -> bool {
    ui.add_enabled_ui(!busy, |ui| theme::icon_button(ui, ic::ARROWS_CLOCKWISE, false, tr("Refresh")).clicked()).inner
}
