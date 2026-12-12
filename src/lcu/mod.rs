//! League of Legends client companion (features ported from League Akari).
//!
//! One background thread ("lcu") finds the League client, connects to its
//! local API, mirrors the resources the features need ([`state::State`]) and
//! runs every feature on the same thread: each [`Feature`] sees every event
//! and is ticked ten times a second for its timers.
//!
//! Everything goes through the client's official local API (the same one
//! the client UI uses) and the Live Client Data API during games. Nothing
//! reads or writes game memory, nothing simulates input, and names Riot
//! hides in ranked champion select stay hidden.
//!
//! The UI reads [`shared`] and the published [`snapshot`], and calls the API
//! from its own short-lived threads with [`spawn_call`].

pub mod api;
pub mod assets;
pub mod config;
pub mod discover;
pub mod state;
pub mod ws;

pub mod analysis;
pub mod champ_config;
pub mod gameflow;
pub mod history;
pub mod misc;
pub mod mute;
pub mod ongoing;
pub mod players;
pub mod respawn;
pub mod results;
pub mod select;
pub mod sgp;
pub mod tools;

use crate::i18n::{tr, trf};
use api::Lcu;
use config::Config;
use discover::Creds;
use serde_json::json;
use state::State;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};
use ws::Event;

/// Prefix of the messages Lookout posts in the client chat.
pub const CHAT_PREFIX: &str = "[Lookout] ";

/// Connection state shown in the UI.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Conn {
    #[default]
    Disconnected,
    Connecting,
    Connected,
}

/// State shared with the UI.
#[derive(Default)]
pub struct Shared {
    pub conn: Conn,
    /// Client we are connected (or connecting) to.
    pub creds: Option<Creds>,
    /// Every running client found by the last scan.
    pub clients: Vec<Creds>,
    /// Client chosen by the user when several are running (by pid).
    pub wanted: Option<u32>,
    /// The user disconnected by hand: no automatic reconnection until they
    /// connect again.
    pub manual_off: bool,
    /// Clients are running but none of their command lines could be read
    /// (usually a client started as administrator).
    pub unreadable: bool,
    /// Last connection error.
    pub error: Option<String>,
    /// Messages for the app's notifications, drained by the UI.
    pub toasts: Vec<(bool, String)>,
}

fn shared_cell() -> &'static Mutex<Shared> {
    static S: OnceLock<Mutex<Shared>> = OnceLock::new();
    S.get_or_init(Default::default)
}

/// Locks the shared connection state.
pub fn shared() -> MutexGuard<'static, Shared> {
    shared_cell().lock().unwrap()
}

/// Shows a notification in the app (error = red).
pub fn toast(error: bool, msg: impl Into<String>) {
    shared().toasts.push((error, msg.into()));
    repaint();
}

fn api_cell() -> &'static Mutex<Option<Lcu>> {
    static A: OnceLock<Mutex<Option<Lcu>>> = OnceLock::new();
    A.get_or_init(Default::default)
}

/// API client of the connected League client.
pub fn api() -> Option<Lcu> {
    api_cell().lock().unwrap().clone()
}

fn snap_cell() -> &'static Mutex<Arc<State>> {
    static S: OnceLock<Mutex<Arc<State>>> = OnceLock::new();
    S.get_or_init(Default::default)
}

/// Latest published copy of the client state (empty when disconnected).
pub fn snapshot() -> Arc<State> {
    snap_cell().lock().unwrap().clone()
}

fn ctx_cell() -> &'static OnceLock<eframe::egui::Context> {
    static C: OnceLock<eframe::egui::Context> = OnceLock::new();
    &C
}

/// Asks the UI to redraw (after a change it should show).
pub fn repaint() {
    if let Some(c) = ctx_cell().get() {
        c.request_repaint();
    }
}

/// Set when background LCU tasks wrote new game events (such as `meta_result`)
/// to the database so the UI reloads its cached event list and video metadata.
static EVENTS_DIRTY: AtomicBool = AtomicBool::new(false);

/// Marks the event cache dirty and wakes the UI.
pub(crate) fn mark_events_dirty() {
    EVENTS_DIRTY.store(true, Ordering::Release);
    repaint();
}

/// Returns `true` once if new game events were saved by the LCU thread.
pub fn take_events_dirty() -> bool {
    EVENTS_DIRTY.swap(false, Ordering::AcqRel)
}

/// Runs `f` with the API on a short-lived thread (UI buttons). Errors become
/// a red notification prefixed with `what`.
pub fn spawn_call(what: &'static str, f: impl FnOnce(&Lcu) -> api::Result<()> + Send + 'static) {
    let Some(api) = api() else {
        toast(true, tr("Not connected to the League client"));
        return;
    };
    std::thread::spawn(move || {
        if let Err(e) = f(&api) {
            toast(true, trf("{action}: {e}", &[("action", &what), ("e", &e)]));
        }
        repaint();
    });
}

/// What a feature can use while handling an event or a tick.
pub struct Cx<'a> {
    pub api: &'a Lcu,
    pub st: &'a State,
    pub cfg: &'a Config,
    pub creds: &'a Creds,
    pub now: Instant,
}

impl Cx<'_> {
    /// Posts `body` in the chat room of type `room` (`championSelect`,
    /// `customGame` = lobby, `postGame`). `visible` = a normal message the
    /// room sees; otherwise a local notice only this player sees.
    pub fn chat(&self, room: &str, body: &str, visible: bool) -> api::Result<()> {
        let Some(id) = self.st.conversations.get(room) else {
            return Err(api::Error::Net(format!("no {room} chat")));
        };
        post_chat(self.api, id, body, visible)
    }

    /// Local notice ("[Lookout] ...") in a chat room; failures are ignored.
    pub fn notice(&self, room: &str, text: &str) {
        let _ = self.chat(room, &format!("{CHAT_PREFIX}{text}"), false);
    }
}

/// Sends a chat message to a conversation by id.
pub fn post_chat(api: &Lcu, conversation: &str, body: &str, visible: bool) -> api::Result<()> {
    let msg = json!({
        "body": body, "fromId": null, "fromPid": "", "fromSummonerId": 0, "id": conversation,
        "isHistorical": false, "timestamp": "", "type": if visible { "chat" } else { "celebration" },
    });
    api.post(&format!("/lol-chat/v1/conversations/{}/messages", api::enc(conversation)), Some(&msg)).map(|_| ())
}

/// A client feature run on the connection thread.
pub trait Feature: Send {
    /// Connected and the state is loaded.
    fn on_connect(&mut self, _cx: &Cx) {}
    /// Every client event, after the state was updated with it.
    fn on_event(&mut self, _cx: &Cx, _ev: &Event) {}
    /// Ten times a second (timers, polling).
    fn tick(&mut self, _cx: &Cx) {}
    /// Connection lost: drop timers and per-session state.
    fn on_disconnect(&mut self) {}
}

/// Every feature, in the order they run.
fn features() -> Vec<Box<dyn Feature>> {
    vec![
        Box::new(gameflow::Gameflow::default()),
        Box::new(select::Select::default()),
        Box::new(champ_config::ChampConfig::default()),
        Box::new(misc::Misc::default()),
        Box::new(mute::Mute::default()),
        Box::new(respawn::Respawn::default()),
        Box::new(results::Results::default()),
        Box::new(ongoing::Ongoing::default()),
    ]
}

/// Starts the connection thread (once).
pub fn spawn(ctx: eframe::egui::Context) {
    if ctx_cell().set(ctx).is_err() {
        return;
    }
    std::thread::Builder::new().name("lcu".into()).spawn(run).ok();
}

/// Scan → connect → session, forever.
fn run() {
    let mut feats = features();
    loop {
        let clients = discover::find();
        // The process snapshot is slow: taken before locking `shared()`, which
        // the UI locks every frame.
        let unreadable = clients.is_empty() && crate::games::running_exes().contains("leagueclientux.exe");
        let auto_connect = config::shared().connection.auto_connect;
        let target = {
            let mut sh = shared();
            sh.unreadable = unreadable;
            sh.clients = clients.clone();
            if sh.wanted.is_some_and(|p| !clients.iter().any(|c| c.pid == p)) {
                sh.wanted = None;
            }
            let auto = auto_connect && !sh.manual_off;
            match sh.wanted {
                Some(pid) => clients.iter().find(|c| c.pid == pid).cloned(),
                None if auto && clients.len() == 1 => clients.first().cloned(),
                None => None,
            }
        };
        repaint();
        if let Some(creds) = target {
            session(&creds, &mut feats);
        }
        std::thread::sleep(Duration::from_secs(2));
    }
}

/// One connection to one client, until it closes.
fn session(creds: &Creds, feats: &mut [Box<dyn Feature>]) {
    {
        let mut sh = shared();
        sh.conn = Conn::Connecting;
        sh.creds = Some(creds.clone());
    }
    repaint();
    let api = Lcu::new(creds.port, &creds.token);
    let (tx, rx) = std::sync::mpsc::channel::<Event>();
    // Socket first, so no change is missed between the loads and the stream.
    let closer = match ws::connect(creds.port, &api, tx).and_then(|c| {
        api.get("/riotclient/auth-token").map_err(|e| e.to_string()).map(|_| c)
    }) {
        Ok(c) => c,
        Err(e) => {
            let mut sh = shared();
            sh.conn = Conn::Disconnected;
            // Not connected: nothing may keep using this port and token.
            sh.creds = None;
            sh.error = Some(e);
            return;
        }
    };
    *api_cell().lock().unwrap() = Some(api.clone());
    let mut st = State::default();
    st.load(&api);
    *snap_cell().lock().unwrap() = Arc::new(st.clone());
    assets::load_async(api.clone());
    {
        let mut sh = shared();
        sh.conn = Conn::Connected;
        sh.error = None;
    }
    repaint();

    let cfg = config::shared();
    let cx = Cx { api: &api, st: &st, cfg: &cfg, creds, now: Instant::now() };
    for f in feats.iter_mut() {
        f.on_connect(&cx);
    }
    let mut last_tick = Instant::now();
    // The state changed since the last published snapshot. Publishing deep
    // copies the whole state (champion grid included) and champion select
    // sends dozens of events a second: it is done at most once per tick.
    let mut dirty = false;
    loop {
        // Disconnect requested by the user, or another client chosen.
        let stop = {
            let sh = shared();
            sh.manual_off || sh.wanted.is_some_and(|p| p != creds.pid)
        };
        if stop {
            closer.close();
        }
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(ev) => {
                let was_cs = st.champ_select().is_some();
                if st.apply(&ev) {
                    if !was_cs && st.champ_select().is_some() {
                        st.load_champ_select(&api);
                    }
                    dirty = true;
                }
                let cfg = config::shared();
                let cx = Cx { api: &api, st: &st, cfg: &cfg, creds, now: Instant::now() };
                for f in feats.iter_mut() {
                    f.on_event(&cx, &ev);
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
        if last_tick.elapsed() >= Duration::from_millis(100) {
            last_tick = Instant::now();
            if std::mem::take(&mut dirty) {
                *snap_cell().lock().unwrap() = Arc::new(st.clone());
                repaint();
            }
            let cfg = config::shared();
            let cx = Cx { api: &api, st: &st, cfg: &cfg, creds, now: last_tick };
            for f in feats.iter_mut() {
                f.tick(&cx);
            }
        }
    }
    for f in feats.iter_mut() {
        f.on_disconnect();
    }
    *api_cell().lock().unwrap() = None;
    *snap_cell().lock().unwrap() = Arc::new(State::default());
    {
        let mut sh = shared();
        sh.conn = Conn::Disconnected;
        sh.creds = None;
    }
    repaint();
}
