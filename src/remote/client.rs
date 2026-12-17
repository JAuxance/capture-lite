//! Coach side: connection to a player, remote library, cached thumbnails and
//! playback proxy.
//!
//! One `Session` per followed player. It keeps the last library received (or
//! re-read from disk when the player is offline), applies the coach's writes
//! optimistically (annotations, notes, reviews) and rolls them back if the
//! player refuses, and hands the video player `http://127.0.0.1` URLs served
//! by `proxy`, which fetches the bytes from the player's PC on demand.
//! The UI is told about every change through `CoachEvent`s.

use super::proxy::{Fetch, Proxy};
use super::{decode, encode, parse_code, runtime, split_frame, CoachEvent, HelloReply, Library, LiveMsg, MatchSnapshotReply, Notify, Request, ALPN, DECISION_TIMEOUT, MAX_LIST};
use crate::db::{Db, GameEvent, VideoRow};
use crate::i18n::{tr, trf};
use crate::paths;
use crate::recorder::AppEvent;
use iroh::endpoint::Connection;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// State of the connection to a player, as shown in the UI.
#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    /// Looking for the player on the network.
    Connecting,
    /// Connected, waiting for the player to accept.
    Waiting,
    /// Accepted: the library can be listed and the videos played.
    Connected,
    /// The player refused access.
    Refused,
    /// The player did not answer the request in time.
    NoAnswer,
    /// The attempt failed; the text is the message shown to the user.
    Failed(String),
    /// The connection dropped (player gone, access revoked).
    Lost,
}

impl Status {
    /// Text shown to the user for this status.
    pub fn label(&self) -> String {
        match self {
            Status::Connecting => tr("Connecting…").into(),
            Status::Waiting => tr("Waiting for the player to accept…").into(),
            Status::Connected => tr("Connected").into(),
            Status::Refused => tr("The player refused access").into(),
            Status::NoAnswer => tr("No answer from the player").into(),
            Status::Failed(e) => e.clone(),
            Status::Lost => tr("Connection lost").into(),
        }
    }
    /// True while an attempt is in progress (no point starting another one).
    pub fn busy(&self) -> bool {
        matches!(self, Status::Connecting | Status::Waiting)
    }
}

/// The coach's view of one player: connection, library and local player.
pub struct Session {
    /// The player's identity (their code), used as key everywhere.
    pub id: String,
    /// The player's display name (last known, then the one they announce).
    pub name: Mutex<String>,
    /// Current connection status; change it through `set` so the UI is told.
    pub status: Mutex<Status>,
    /// The player's library as displayed, pending offline writes included.
    library: Mutex<Library>,
    /// Open connection to the player, if any.
    conn: Mutex<Option<Connection>>,
    /// Local HTTP server the video player reads from. Dropped on disconnect.
    proxy: Mutex<Option<Proxy>>,
    /// Size of each video by uuid, shared with the proxy (it needs them to
    /// answer `Range` requests without asking the player).
    sizes: Arc<Mutex<HashMap<String, u64>>>,
    /// Set by `disconnect`: the session is going away, nothing may restart it.
    closing: AtomicBool,
    /// The user was told the player is in a game (once, until playback resumes).
    in_game_warned: Arc<AtomicBool>,
    /// Channel to the UI.
    notify: Notify,
    // 1.6.0 offline: reconnection on the same session, offline library.
    /// The player's endpoint id (parsed form of `id`).
    peer: iroh::EndpointId,
    /// Name this coach announces to the player.
    my_name: String,
    /// Two-way sharing requested when connecting.
    mutual: bool,
    /// Endpoint used by this session, kept for reconnections.
    endpoint: Mutex<Option<iroh::Endpoint>>,
    /// Number of the current connection attempt (older ones go quiet).
    gen: AtomicU64,
    /// A library can be displayed (received, or re-read from disk).
    has_library: AtomicBool,
    /// The last connection had to wait for the player's approval.
    asked: AtomicBool,
    /// One library reload at a time (`reload`); `reload_again`: the player
    /// changed it again in the meantime.
    reloading: AtomicBool,
    /// See `reloading`.
    reload_again: AtomicBool,
    /// Video being watched together right now (the player's drawings are accepted).
    live_uuid: Mutex<Option<String>>,
    /// Channel to the task that sends the online writes in order (see `write`).
    writes: Mutex<Option<tokio::sync::mpsc::UnboundedSender<Write>>>,
    /// Fetched match snapshots by Riot `game_id` (in-memory cache for this session).
    match_cache: Mutex<HashMap<i64, Result<MatchSnapshotReply, String>>>,
    /// `game_id`s currently being fetched from the player.
    match_inflight: Mutex<std::collections::HashSet<i64>>,
}

/// Received thumbnail: 256 KiB at most, JPEG only.
const MAX_THUMB: usize = 256 << 10;
/// Maximum disk space for one player's thumbnails.
const MAX_THUMBS_BYTES: u64 = 200 << 20;
/// Library reloads requested by the player: one per second at most.
const RELOAD_EVERY: Duration = Duration::from_secs(1);

/// Is this a plausible thumbnail? Checks the size and the JPEG magic bytes,
/// since the file comes from another PC and is handed to the image decoder.
fn thumb_ok(b: &[u8]) -> bool {
    b.len() <= MAX_THUMB && b.starts_with(&[0xFF, 0xD8, 0xFF])
}

/// Removes the thumbnails of videos missing from `known`; returns the space
/// used by the others.
fn prune_thumbs(dir: &std::path::Path, known: &std::collections::HashSet<&str>) -> u64 {
    let mut total = 0;
    let Ok(rd) = std::fs::read_dir(dir) else { return 0 };
    for f in rd.flatten() {
        let name = f.file_name().to_string_lossy().to_string();
        // Only `<uuid>.jpg` files are thumbnails; the folder also holds other
        // files of the offline cache, which must be left alone.
        let Some(u) = name.strip_suffix(".jpg") else { continue };
        if !known.contains(u) {
            let _ = std::fs::remove_file(f.path());
        } else if let Ok(m) = f.metadata() {
            total += m.len();
        }
    }
    total
}

/// A player on 1.3.0 does not understand annotations.
///
/// "Message illisible" is the error an older Lookout sends back for a request
/// it cannot parse. It is matched as protocol data (French on purpose, see
/// `remote::decode`), here and in the functions below.
fn annotation_error(e: &str) -> String {
    if e.starts_with("Message illisible") {
        trf("The player must update {app} to receive annotations", &[("app", &crate::util::APP_NAME)])
    } else {
        trf("Annotation not sent: {e}", &[("e", &e)])
    }
}

/// Note refused by the player (1.6.0).
fn note_error(e: &str) -> String {
    if e.starts_with("Message illisible") {
        trf("The player must update {app} (1.6.0) to receive your notes", &[("app", &crate::util::APP_NAME)])
    } else {
        trf("Note not sent: {e}", &[("e", &e)])
    }
}

/// Sends a write request to the player. With no connection it is handed to
/// the offline queue (`offline::queue`) and will leave on reconnection;
/// otherwise `on_err` receives the error.
pub(super) fn send_or_queue(s: &Arc<Session>, req: Request, on_err: impl FnOnce(&Arc<Session>, String) + Send + 'static) {
    // 1.6.0 offline: a non-empty queue means we go behind it (writes stay in order).
    // A connection still waiting for the player's approval cannot write yet: queue.
    let conn = s.conn.lock().unwrap().clone().filter(|_| matches!(s.status(), Status::Connected));
    let Some(conn) = conn.filter(|_| super::offline::pending(&s.id) == 0) else {
        if !super::offline::queue(&s.id, &req) {
            on_err(s, tr("Not connected to the player").into());
        // Queued while a connection is actually open (the queue was just
        // not empty yet): ask for it to be flushed shortly.
        } else if s.connection().is_some() {
            super::offline::flush_soon(s);
        }
        return;
    };
    s.write(conn, req, Box::new(on_err));
}

/// A write on its way to the player: connection, request, and what to do if
/// the player refuses it.
type Write = (Connection, Request, Box<dyn FnOnce(&Arc<Session>, String) + Send>);

/// One request/reply exchange on its own stream. `limit` caps the reply size;
/// an error frame from the player comes back as `Err` with its message.
async fn request(conn: &Connection, req: &Request, limit: usize) -> Result<Vec<u8>, String> {
    let (mut send, mut recv) = conn.open_bi().await.map_err(|e| e.to_string())?;
    send.write_all(&encode(req)).await.map_err(|e| e.to_string())?;
    send.finish().map_err(|e| e.to_string())?;
    let bytes = recv.read_to_end(limit).await.map_err(|e| e.to_string())?;
    split_frame(bytes)
}

impl Session {
    /// Hands a write to the session's single sending task. Writes go out one
    /// after the other, each after the player's answer to the previous one:
    /// on separate streams the player could apply a drawing and its undo, or
    /// two edits of a note, in the wrong order.
    fn write(self: &Arc<Self>, conn: Connection, req: Request, on_err: Box<dyn FnOnce(&Arc<Self>, String) + Send>) {
        let mut writes = self.writes.lock().unwrap();
        let mut item = (conn, req, on_err);
        if let Some(tx) = writes.as_ref() {
            match tx.send(item) {
                Ok(()) => return,
                Err(e) => item = e.0,
            }
        }
        // First write of the session (or its sending task is gone): start the task.
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<Write>();
        let _ = tx.send(item);
        *writes = Some(tx);
        runtime().spawn(Self::send_writes(Arc::downgrade(self), rx));
    }

    /// The sending task of `write`. It holds the session weakly (the session
    /// owns the channel): it ends when the session is dropped.
    async fn send_writes(weak: std::sync::Weak<Self>, mut rx: tokio::sync::mpsc::UnboundedReceiver<Write>) {
        while let Some((conn, req, on_err)) = rx.recv().await {
            let res = request(&conn, &req, 1024).await;
            let Some(me) = weak.upgrade() else { return };
            if let Err(e) = res {
                // Dropped while sending: the write waits for the reconnection.
                if conn.close_reason().is_some() && super::offline::queue(&me.id, &req) {
                    continue;
                }
                on_err(&me, e);
            }
        }
    }

    /// Current connection status.
    pub fn status(&self) -> Status {
        self.status.lock().unwrap().clone()
    }

    /// Changes the status and tells the UI.
    fn set(&self, s: Status) {
        *self.status.lock().unwrap() = s;
        self.notify.send(CoachEvent::RemoteChanged);
    }

    /// Folder of this player's thumbnails.
    pub fn thumb_dir(&self) -> PathBuf {
        // A prefix of the id is enough to tell players apart and keeps paths short.
        paths::get().remote_cache.join(&self.id[..16.min(self.id.len())])
    }

    /// The player's videos, ready for the video player (path = local proxy URL).
    pub fn rows(&self) -> Vec<VideoRow> {
        let proxy = self.proxy.lock().unwrap();
        let Some(p) = proxy.as_ref() else { return vec![] };
        self.library
            .lock()
            .unwrap()
            .videos
            .iter()
            .map(|v| VideoRow { path: p.url(&v.uuid), ..v.clone() })
            .collect()
    }

    /// Game events of the player's videos.
    pub fn events(&self) -> Vec<GameEvent> {
        self.library.lock().unwrap().events.clone()
    }

    /// Cached `(ended_ms, game_id)` index of the player's League match snapshots.
    pub fn match_snapshots(&self) -> Vec<(f64, i64)> {
        self.library.lock().unwrap().match_snapshots.clone()
    }

    /// Returns a cached match snapshot (memory or local disk cache) if available.
    pub fn poll_match_snapshot(&self, game_id: i64) -> Option<Result<MatchSnapshotReply, String>> {
        if let Some(res) = self.match_cache.lock().unwrap().get(&game_id).cloned() {
            return Some(res);
        }
        let path = self.thumb_dir().join(format!("match-{game_id}.json"));
        if let Ok(bytes) = std::fs::read(&path) {
            if let Ok(reply) = serde_json::from_slice::<MatchSnapshotReply>(&bytes) {
                self.match_cache.lock().unwrap().insert(game_id, Ok(reply.clone()));
                return Some(Ok(reply));
            }
        }
        None
    }

    /// Fetches a match snapshot from the player on the background runtime if not
    /// already cached or in flight; notifies the UI when done.
    pub fn request_match_snapshot(self: &Arc<Self>, game_id: i64) {
        if self.poll_match_snapshot(game_id).is_some() {
            return;
        }
        {
            let mut inflight = self.match_inflight.lock().unwrap();
            if !inflight.insert(game_id) {
                return;
            }
        }
        let Some(conn) = self.connection() else {
            self.match_inflight.lock().unwrap().remove(&game_id);
            self.match_cache.lock().unwrap().insert(game_id, Err(tr("Not connected to the player").into()));
            return;
        };
        let me = self.clone();
        runtime().spawn(async move {
            let res = match request(&conn, &Request::MatchSnapshot { game_id }, 2 * 1024 * 1024).await {
                Ok(bytes) => match decode::<MatchSnapshotReply>(&bytes) {
                    Ok(reply) => {
                        let dir = me.thumb_dir();
                        let _ = std::fs::create_dir_all(&dir);
                        if let Ok(raw) = serde_json::to_vec(&reply) {
                            let _ = std::fs::write(dir.join(format!("match-{game_id}.json")), raw);
                        }
                        Ok(reply)
                    }
                    Err(e) => Err(e),
                },
                Err(e) => Err(e),
            };
            me.match_cache.lock().unwrap().insert(game_id, res);
            me.match_inflight.lock().unwrap().remove(&game_id);
            me.notify.send(CoachEvent::RemoteChanged);
        });
    }

    /// Annotations of one of the player's videos.
    pub fn annotations(&self, video: &str) -> Vec<crate::annotate::Annotation> {
        self.library.lock().unwrap().annotations.iter().filter(|a| a.video == video).cloned().collect()
    }

    /// Sends an annotation to the player (shown right away, removed if refused).
    pub fn annotate(self: &Arc<Self>, a: crate::annotate::Annotation) {
        self.library.lock().unwrap().annotations.push(a.clone());
        // 1.6.0 offline: when offline, the annotation waits for the reconnection.
        let id = a.id.clone();
        send_or_queue(self, Request::Annotate { a }, move |me, e| {
            me.library.lock().unwrap().annotations.retain(|x| x.id != id);
            me.notify.send(CoachEvent::RemoteChanged);
            me.notify.app(AppEvent::Error(annotation_error(&e)));
        });
    }

    /// Notes of one of the player's videos: theirs and this coach's.
    pub fn notes(&self, video: &str) -> Vec<crate::notes::Note> {
        self.library.lock().unwrap().notes.iter().filter(|n| n.video == video).cloned().collect()
    }

    /// All the notes received (per-theme sheet).
    pub fn all_notes(&self) -> Vec<crate::notes::Note> {
        self.library.lock().unwrap().notes.clone()
    }

    /// Review requests pending at this player's.
    pub fn requests(&self) -> Vec<crate::notes::ReviewRequest> {
        self.library.lock().unwrap().requests.clone()
    }

    /// This coach's reviews at this player's (homework included).
    pub fn reviews(&self) -> Vec<crate::db::Review> {
        self.library.lock().unwrap().reviews.clone()
    }

    /// Is this player asking for a review of this video?
    pub fn has_request(&self, uuid: &str) -> bool {
        self.library.lock().unwrap().requests.iter().any(|r| r.video == uuid)
    }

    /// Adds or edits one of this coach's notes: shown right away, undone (with
    /// a message) if the player refuses it.
    pub fn upsert_note(self: &Arc<Self>, n: crate::notes::Note) {
        // Keep the previous version so a refusal can put it back.
        let before = {
            let mut lib = self.library.lock().unwrap();
            let before = lib.notes.iter().find(|x| x.id == n.id).cloned();
            lib.notes.retain(|x| x.id != n.id);
            lib.notes.push(n.clone());
            before
        };
        let (id, video) = (n.id.clone(), n.video.clone());
        send_or_queue(self, Request::Note { n }, move |me, e| {
            {
                let mut lib = me.library.lock().unwrap();
                lib.notes.retain(|x| x.id != id);
                lib.notes.extend(before);
            }
            me.notify.send(CoachEvent::NotesChanged { video, by: None });
            me.notify.app(AppEvent::Error(note_error(&e)));
        });
    }

    /// Removes one of this coach's notes (put back if the player refuses).
    pub fn remove_note(self: &Arc<Self>, id: &str) {
        let before = {
            let mut lib = self.library.lock().unwrap();
            let before = lib.notes.iter().find(|x| x.id == id).cloned();
            lib.notes.retain(|x| x.id != id);
            before
        };
        send_or_queue(self, Request::Unnote { id: id.to_string() }, move |me, e| {
            if let Some(n) = before {
                let video = n.video.clone();
                me.library.lock().unwrap().notes.push(n);
                me.notify.send(CoachEvent::NotesChanged { video, by: None });
            }
            me.notify.app(AppEvent::Error(note_error(&e)));
        });
    }

    /// Has this coach marked its review of this video as done?
    pub fn reviewed(&self, uuid: &str) -> bool {
        self.library.lock().unwrap().reviews.iter().any(|r| r.video == uuid)
    }

    /// Marks the review as done (or not) at the player's: shown right away,
    /// undone if the player refuses.
    pub fn set_reviewed(self: &Arc<Self>, uuid: &str, done: bool) {
        self.finish_review(uuid, done, String::new());
    }

    /// Review finished with homework for the next game (empty = none), or
    /// undone (`done` false). The player's review request is closed.
    pub fn finish_review(self: &Arc<Self>, uuid: &str, done: bool, homework: String) {
        let before = {
            let mut lib = self.library.lock().unwrap();
            let before = lib.reviews.iter().find(|r| r.video == uuid).cloned();
            lib.reviews.retain(|r| r.video != uuid);
            if done {
                // Optimistic local copy; the player's own record replaces it on
                // the next reload (it fills in the coach name and the flags).
                lib.reviews.push(crate::db::Review {
                    video: uuid.to_string(),
                    coach_id: super::my_code(),
                    coach_name: String::new(),
                    done_ms: crate::db::now_ms(),
                    seen: false,
                    homework: homework.clone(),
                    homework_read: false,
                    homework_kept: None,
                });
                // A finished review answers the request.
                lib.requests.retain(|r| r.video != uuid);
            }
            before
        };
        let uuid = uuid.to_string();
        let req = Request::Review { uuid: uuid.clone(), done, homework };
        send_or_queue(self, req, move |me, e| {
            {
                let mut lib = me.library.lock().unwrap();
                lib.reviews.retain(|r| r.video != uuid);
                lib.reviews.extend(before);
            }
            me.notify.send(CoachEvent::RemoteChanged);
            let msg = if e.starts_with("Message illisible") {
                trf("The player must update {app} (1.5.2) to receive your review", &[("app", &crate::util::APP_NAME)])
            } else {
                trf("Review not sent: {e}", &[("e", &e)])
            };
            me.notify.app(AppEvent::Error(msg));
            // The request removed in advance comes back with the player's list.
            if me.status() == Status::Connected {
                me.refresh();
            }
        });
    }

    /// The coach judges the homework of one of its reviews: kept, not kept, or
    /// not judged yet (`None`).
    pub fn homework_kept(self: &Arc<Self>, uuid: &str, kept: Option<bool>) {
        let before = {
            let mut lib = self.library.lock().unwrap();
            let Some(r) = lib.reviews.iter_mut().find(|r| r.video == uuid) else { return };
            std::mem::replace(&mut r.homework_kept, kept)
        };
        let uuid = uuid.to_string();
        send_or_queue(self, Request::HomeworkKept { uuid: uuid.clone(), kept }, move |me, e| {
            if let Some(r) = me.library.lock().unwrap().reviews.iter_mut().find(|r| r.video == uuid) {
                r.homework_kept = before;
            }
            me.notify.send(CoachEvent::RemoteChanged);
            let msg = if e.starts_with("Message illisible") {
                trf("The player must update {app} (1.6.0) for homework tracking", &[("app", &crate::util::APP_NAME)])
            } else {
                trf("Homework verdict not sent: {e}", &[("e", &e)])
            };
            me.notify.app(AppEvent::Error(msg));
        });
    }

    /// Offers the player to watch `uuid` together. The answer arrives as
    /// `CoachEvent::Live { m: Accepted | Refused }`.
    pub fn live_start(self: &Arc<Self>, uuid: &str) {
        let me = self.clone();
        let Some(conn) = self.conn.lock().unwrap().clone() else {
            return me.live_event(LiveMsg::Refused { why: tr("Not connected to the player").into() });
        };
        let req = Request::Live { m: LiveMsg::Start { uuid: uuid.to_string() } };
        let uuid = uuid.to_string();
        runtime().spawn(async move {
            // The player has `DECISION_TIMEOUT` to answer; the margin covers the
            // network round trip so their own timeout fires first.
            let reply = tokio::time::timeout(DECISION_TIMEOUT + Duration::from_secs(15), request(&conn, &req, 1024)).await;
            let m = match reply {
                Ok(Ok(b)) => match decode::<LiveMsg>(&b) {
                    // The reason is the player's free text: cleaned like an error.
                    Ok(LiveMsg::Refused { why }) => LiveMsg::Refused { why: super::clean_peer_error(&why) },
                    Ok(m) => m,
                    Err(_) => LiveMsg::Refused { why: tr("Unreadable reply").into() },
                },
                Ok(Err(e)) if e.starts_with("Message illisible") => {
                    LiveMsg::Refused { why: trf("The player must update {app} (1.5.0) to watch together", &[("app", &crate::util::APP_NAME)]) }
                }
                Ok(Err(e)) => LiveMsg::Refused { why: e },
                // No answer at all: refused without a reason.
                Err(_) => LiveMsg::Refused { why: String::new() },
            };
            if m == LiveMsg::Accepted {
                *me.live_uuid.lock().unwrap() = Some(uuid);
            }
            me.live_event(m);
        });
    }

    /// Watch-together message to the player (fire and forget).
    pub fn live(&self, m: LiveMsg) {
        if m == LiveMsg::Stop {
            self.live_uuid.lock().unwrap().take();
        }
        let Some(conn) = self.conn.lock().unwrap().clone() else { return };
        runtime().spawn(async move {
            let _ = request(&conn, &Request::Live { m }, 1024).await;
        });
    }

    /// Forwards a watch-together message to the UI as coming from this player.
    fn live_event(&self, m: LiveMsg) {
        self.notify.send(CoachEvent::Live { from: self.id.clone(), m });
    }

    /// Messages from the player during a watch-together session (unidirectional streams).
    async fn live_inbox(self: Arc<Self>, conn: Connection) {
        while let Ok(mut recv) = conn.accept_uni().await {
            let me = self.clone();
            // One task per stream, so a slow or stalled one does not hold the others.
            tokio::spawn(async move {
                // 1 MB: list of the player's notes on one video (capped).
                let Ok(bytes) = recv.read_to_end(1 << 20).await else { return };
                let Ok(m) = decode::<LiveMsg>(&bytes) else { return };
                // The player's annotations join the cached library, checked
                // like a received library (`Library::sanitize`).
                let m = match m {
                    // 1.6.0: the player's notes (never a coach's).
                    LiveMsg::PlayerNotes { video, notes } => {
                        if !crate::notes::valid_uuid(&video) {
                            return;
                        }
                        let fresh: Vec<_> = notes
                            .into_iter()
                            .filter(|n| n.video == video && n.author_id.is_empty())
                            .take(super::MAX_PLAYER_NOTES)
                            .filter_map(|mut n| super::accept_note(&mut n).then_some(n))
                            .collect();
                        {
                            let mut lib = me.library.lock().unwrap();
                            if !lib.videos.iter().any(|v| v.uuid == video) {
                                return;
                            }
                            lib.notes.retain(|n| !(n.video == video && n.author_id.is_empty()));
                            lib.notes.extend(fresh);
                        }
                        return me.notify.send(CoachEvent::NotesChanged { video, by: None });
                    }
                    // A single note from the player, added or edited.
                    LiveMsg::Note { mut n } => {
                        if !n.author_id.is_empty() || !super::accept_note(&mut n) {
                            return;
                        }
                        let video = n.video.clone();
                        {
                            let mut lib = me.library.lock().unwrap();
                            if !accept_player_note(&lib, &n) {
                                return;
                            }
                            lib.notes.retain(|x| x.id != n.id);
                            lib.notes.push(n);
                        }
                        return me.notify.send(CoachEvent::NotesChanged { video, by: None });
                    }
                    // Only the player's own notes can be removed this way.
                    LiveMsg::Unnote { id } => {
                        let video = {
                            let mut lib = me.library.lock().unwrap();
                            let Some(video) = lib.notes.iter().find(|x| x.id == id && x.author_id.is_empty()).map(|x| x.video.clone()) else { return };
                            lib.notes.retain(|x| x.id != id);
                            video
                        };
                        return me.notify.send(CoachEvent::NotesChanged { video, by: None });
                    }
                    // The player's drawings: only during a watch-together session.
                    LiveMsg::Annot { mut a } => {
                        if me.live_uuid.lock().unwrap().as_deref() != Some(a.video.as_str()) {
                            return;
                        }
                        a.author = super::clean_name(&a.author, "Player");
                        a.author_id = String::new(); // a drawing by the player, never by a coach
                        let mut lib = me.library.lock().unwrap();
                        if !accept_player_annotation(&lib, &a) {
                            return;
                        }
                        lib.annotations.push(a.clone());
                        LiveMsg::Annot { a }
                    }
                    LiveMsg::Unannot { id } => {
                        if me.live_uuid.lock().unwrap().is_none() {
                            return;
                        }
                        let mut lib = me.library.lock().unwrap();
                        let before = lib.annotations.len();
                        lib.annotations.retain(|x| !(x.id == id && x.author_id.is_empty()));
                        if lib.annotations.len() == before {
                            return;
                        }
                        LiveMsg::Unannot { id }
                    }
                    // Not forwarded to the UI: the reload it triggers tells it instead.
                    LiveMsg::LibraryChanged => return me.refresh(),
                    LiveMsg::Stop => {
                        me.live_uuid.lock().unwrap().take();
                        LiveMsg::Stop
                    }
                    m => m,
                };
                me.live_event(m);
            });
        }
    }

    /// Removes one of this coach's annotations, here and at the player's.
    pub fn unannotate(self: &Arc<Self>, id: &str) {
        self.library.lock().unwrap().annotations.retain(|x| x.id != id);
        // 1.6.0 offline: when offline, the removal waits for the reconnection.
        send_or_queue(self, Request::Unannotate { id: id.to_string() }, |me, e| {
            me.notify.app(AppEvent::Error(annotation_error(&e)));
        });
    }

    /// Closes the session for good: connection and local player are dropped.
    pub fn disconnect(&self) {
        self.closing.store(true, Ordering::Relaxed);
        if let Some(c) = self.conn.lock().unwrap().take() {
            c.close(0u32.into(), b"bye");
        }
        self.proxy.lock().unwrap().take();
        // 1.6.0 offline: the thumbnails stay (offline library); they go with
        // "Forget this player" (`offline::forget`).
    }

    // ------------------------------------------------ 1.6.0 offline

    /// Player unreachable but library known: downloaded videos stay playable,
    /// annotations and reviews leave on reconnection.
    pub fn offline(&self) -> bool {
        self.status() != Status::Connected && self.has_library.load(Ordering::Relaxed)
    }

    /// The last connection had to wait for the player's approval (not "Always accept").
    pub fn asked(&self) -> bool {
        self.asked.load(Ordering::Relaxed)
    }

    /// Has `disconnect` been called?
    pub fn is_closing(&self) -> bool {
        self.closing.load(Ordering::Relaxed)
    }

    /// Open connection to the player, if there is one.
    pub(super) fn connection(&self) -> Option<Connection> {
        self.conn.lock().unwrap().clone().filter(|c| c.close_reason().is_none())
    }

    /// Copy of the displayed library (for the offline module).
    pub(super) fn library_clone(&self) -> Library {
        self.library.lock().unwrap().clone()
    }

    /// Sends an app event to the UI (for the offline module).
    pub(super) fn notify_app(&self, ev: AppEvent) {
        self.notify.app(ev);
    }

    /// Displayed library: `lib` (+ pending writes), plus the sizes the proxy serves.
    fn set_library(&self, mut lib: Library) {
        lib.sanitize(); // 1.6.0 coaching: data from the player (or from the disk snapshot) is checked
        super::offline::apply_pending(&self.id, &mut lib);
        {
            let mut sizes = self.sizes.lock().unwrap();
            sizes.clear();
            sizes.extend(lib.videos.iter().map(|v| (v.uuid.clone(), v.size.max(0) as u64)));
        }
        *self.library.lock().unwrap() = lib.clone();
        self.has_library.store(true, Ordering::Relaxed);
        // Persist the peer's League identity and merge their LP history into
        // our local DB so Match History shows their daily LP and lists them in `+`.
        if lib.account.is_some() || !lib.lp_history.is_empty() {
            if let Ok(db) = Db::open(&paths::get().db) {
                if let Some(acc) = &lib.account {
                    let peer_name = self.name.lock().unwrap().clone();
                    let _ = db.save_peer_account(&crate::db::PeerAccountRow {
                        peer_id: self.id.clone(),
                        peer_name,
                        puuid: acc.puuid.clone(),
                        game_name: acc.game_name.clone(),
                        tag_line: acc.tag_line.clone(),
                        profile_icon: acc.profile_icon,
                    });
                }
                if !lib.lp_history.is_empty() {
                    db.merge_lp_entries(&lib.lp_history);
                }
            }
        }
    }

    /// New connection attempt on this same session (library, video player and
    /// downloaded videos stay available in the meantime).
    pub fn reconnect(self: &Arc<Self>) {
        if self.is_closing() || self.connection().is_some() || self.status().busy() {
            return;
        }
        self.set(Status::Connecting);
        let me = self.clone();
        // `super::endpoint` blocks, hence the thread.
        std::thread::spawn(move || {
            // The endpoint kept is closed after "Change my code" (`reset_identity`):
            // the app's current one is used then.
            let ep = me.endpoint.lock().unwrap().clone().filter(|e| !e.is_closed()).map(Ok).unwrap_or_else(super::endpoint);
            match ep {
                Ok(ep) => me.start(ep),
                Err(e) => me.set(Status::Failed(e)),
            }
        });
    }

    /// Starts a connection attempt with a new generation number.
    fn start(self: Arc<Self>, ep: iroh::Endpoint) {
        *self.endpoint.lock().unwrap() = Some(ep.clone());
        let gen = self.gen.fetch_add(1, Ordering::SeqCst) + 1;
        runtime().spawn(self.run(ep, gen));
    }

    /// Is `gen` still the current attempt of a session that is not closing?
    fn current(&self, gen: u64) -> bool {
        self.gen.load(Ordering::SeqCst) == gen && !self.is_closing()
    }

    /// One connection attempt, then the session until it drops.
    async fn run(self: Arc<Self>, ep: iroh::Endpoint, gen: u64) {
        let me = self;
        let peer = me.peer;
        // The player's address may not be published yet (they just opened
        // Lookout): we retry for 30 s.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        let conn = loop {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            match tokio::time::timeout(left, ep.connect(peer, ALPN)).await {
                Ok(Ok(c)) => break c,
                Ok(Err(_)) if tokio::time::Instant::now() + Duration::from_secs(2) < deadline && me.current(gen) => {
                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
                _ => {
                    if me.current(gen) {
                        me.set(Status::Failed(trf("Player unreachable: {app} closed, Coach mode off or network blocked", &[("app", &crate::util::APP_NAME)])));
                    }
                    return;
                }
            }
        };
        if !me.current(gen) {
            conn.close(0u32.into(), b"bye");
            return;
        }
        *me.conn.lock().unwrap() = Some(conn.clone());
        me.set(Status::Waiting);
        let hello = Request::Hello { name: me.my_name.clone(), version: crate::updater::VERSION.into(), mutual: me.mutual };
        let t = std::time::Instant::now();
        let reply = tokio::time::timeout(DECISION_TIMEOUT + Duration::from_secs(15), request(&conn, &hello, 64 * 1024)).await;
        // Slow answer: the player must have accepted by hand.
        me.asked.store(t.elapsed() > Duration::from_secs(3), Ordering::Relaxed);
        let reply = match reply {
            Ok(Ok(b)) => decode::<HelloReply>(&b),
            Ok(Err(e)) => Err(e),
            Err(_) => Ok(HelloReply::NoAnswer),
        };
        if !me.current(gen) {
            conn.close(0u32.into(), b"bye");
            return;
        }
        match reply {
            Ok(HelloReply::Accepted { name }) => {
                let name = super::clean_name(&name, "Player");
                *me.name.lock().unwrap() = name.clone();
                let (id, n, mutual) = (me.id.clone(), name, me.mutual);
                let _ = tokio::task::spawn_blocking(move || {
                    Db::open(&paths::get().db).and_then(|db| {
                        db.remember_peer(&id, &n)?;
                        if mutual {
                            // Update the pre-allowed entry with the peer's real name.
                            let _ = db.allow_coach(&id, &n);
                        }
                        Ok(())
                    })
                })
                .await;
                me.in_game_warned.store(false, Ordering::Relaxed);
                me.set(Status::Connected);
                runtime().spawn(me.clone().live_inbox(conn.clone()));
                // Writes made offline first, then the up-to-date library.
                super::offline::flush(&me).await;
                me.reload().await;
            }
            Ok(HelloReply::Refused) => return me.not_accepted(&conn, Status::Refused),
            Ok(HelloReply::NoAnswer) => return me.not_accepted(&conn, Status::NoAnswer),
            Err(e) => return me.not_accepted(&conn, Status::Failed(trf("Connection refused: {e}", &[("e", &e)]))),
        }
        // Stay here for the whole life of the connection, so the cleanup
        // below runs exactly once per attempt.
        conn.closed().await;
        if me.current(gen) {
            me.conn.lock().unwrap().take();
            me.live_uuid.lock().unwrap().take();
            if me.status() == Status::Connected {
                me.set(Status::Lost);
            }
        }
    }

    /// End of an attempt the player did not accept: the connection is of no
    /// further use. It is dropped before the status changes, so "Retry"
    /// (`reconnect`) does not find it still open and give up.
    fn not_accepted(&self, conn: &Connection, st: Status) {
        conn.close(0u32.into(), b"bye");
        self.conn.lock().unwrap().take();
        self.set(st);
    }

    /// Reloads the list of the player's videos.
    pub fn refresh(self: &Arc<Self>) {
        let me = self.clone();
        runtime().spawn(async move { me.reload().await });
    }

    /// One reload at a time: a request made during it triggers a single one
    /// afterwards, at least a second later (a player flooding us with
    /// `LibraryChanged`).
    async fn reload(self: &Arc<Self>) {
        if self.reloading.swap(true, Ordering::SeqCst) {
            self.reload_again.store(true, Ordering::SeqCst);
            return;
        }
        loop {
            self.reload_again.store(false, Ordering::SeqCst);
            let t = tokio::time::Instant::now();
            if let Err(e) = self.load_library().await {
                self.notify.app(AppEvent::Error(trf("Player's library: {e}", &[("e", &e)])));
            }
            if !self.reload_again.load(Ordering::SeqCst) {
                self.reloading.store(false, Ordering::SeqCst);
                // A request arrived just before: take over again unless someone else did.
                if !self.reload_again.load(Ordering::SeqCst) || self.reloading.swap(true, Ordering::SeqCst) {
                    return;
                }
            }
            tokio::time::sleep_until(t + RELOAD_EVERY).await;
        }
    }

    /// Fetches the library, shows it, then fills the thumbnail cache.
    async fn load_library(self: &Arc<Self>) -> Result<(), String> {
        let conn = self.conn.lock().unwrap().clone().ok_or(tr("Not connected"))?;
        let mut lib: Library = decode(&request(&conn, &Request::List, MAX_LIST).await?)?;
        lib.sanitize(); // before any use of the uuids as file names (H1)
        let uuids: Vec<String> = lib.videos.iter().map(|v| v.uuid.clone()).collect();
        // 1.6.0 offline: kept on disk for offline mode.
        super::offline::on_library(&self.id, &lib);
        self.set_library(lib);
        self.notify.send(CoachEvent::RemoteChanged);
        // Thumbnails: cached locally, one at a time (they are small), bounded
        // in size and in space; those of videos that are gone are removed.
        let dir = self.thumb_dir();
        let _ = std::fs::create_dir_all(&dir);
        let mut total = prune_thumbs(&dir, &uuids.iter().map(String::as_str).collect());
        for uuid in uuids {
            // Library changed in the meantime: the next reload will carry on.
            if self.reload_again.load(Ordering::SeqCst) || total + MAX_THUMB as u64 > MAX_THUMBS_BYTES {
                break;
            }
            let path = dir.join(format!("{uuid}.jpg"));
            if path.exists() {
                continue;
            }
            match request(&conn, &Request::Thumb { uuid: uuid.clone() }, MAX_THUMB + 1).await {
                Ok(bytes) if thumb_ok(&bytes) => {
                    if std::fs::write(&path, &bytes).is_ok() {
                        total += bytes.len() as u64;
                        self.notify.app(AppEvent::ThumbReady(uuid));
                    }
                }
                _ => {}
            }
        }
        // 1.6.0 offline: downloads ahead of time (requests, picks, new games).
        super::offline::kick(self);
        Ok(())
    }
}

/// Note from the player received outside a listing: known video, per-video cap.
fn accept_player_note(lib: &Library, n: &crate::notes::Note) -> bool {
    // The id must not belong to a coach's note, nor to a note of another video.
    if lib.notes.iter().any(|x| x.id == n.id && (!x.author_id.is_empty() || x.video != n.video)) {
        return false;
    }
    let replaces = lib.notes.iter().any(|x| x.id == n.id);
    lib.videos.iter().any(|v| v.uuid == n.video)
        && (replaces || lib.notes.iter().filter(|x| x.video == n.video && x.author_id.is_empty()).count() < super::MAX_PLAYER_NOTES)
}

/// Drawing from the player received while watching together: valid, known
/// video, new, capped per video.
fn accept_player_annotation(lib: &Library, a: &crate::annotate::Annotation) -> bool {
    crate::annotate::validate(a).is_ok()
        && crate::notes::valid_uuid(&a.video)
        && a.created_ms.is_finite()
        && lib.videos.iter().any(|v| v.uuid == a.video)
        && !lib.annotations.iter().any(|x| x.id == a.id)
        && lib.annotations.iter().filter(|x| x.video == a.video && x.author_id.is_empty()).count() < super::host::MAX_COACH_ANNOTATIONS
}

/// Connects to the player whose code was pasted. The outcome arrives through
/// `CoachEvent::RemoteChanged` (see `Session::status`).
pub fn connect(code: &str, my_name: String, notify: Notify) -> Result<Arc<Session>, String> {
    connect_with(code, my_name, false, notify)
}

/// Connects to the player with two-way sharing requested.
pub fn connect_mutual(code: &str, my_name: String, notify: Notify) -> Result<Arc<Session>, String> {
    connect_with(code, my_name, true, notify)
}

fn connect_with(code: &str, my_name: String, mutual: bool, notify: Notify) -> Result<Arc<Session>, String> {
    let peer = parse_code(code).ok_or(tr("Invalid code"))?;
    if super::id_string(&peer) == super::my_code() {
        return Err(tr("That's your own code").into());
    }
    connect_on_with(super::endpoint, peer, my_name, mutual, notify)
}

/// Same as `connect`, with the local endpoint to use supplied by `endpoint`
/// (called from outside the runtime), so tests can use a second identity.
pub(super) fn connect_on(
    endpoint: impl FnOnce() -> Result<iroh::Endpoint, String> + Send + 'static,
    peer: iroh::EndpointId,
    my_name: String,
    notify: Notify,
) -> Result<Arc<Session>, String> {
    connect_on_with(endpoint, peer, my_name, false, notify)
}

fn connect_on_with(
    endpoint: impl FnOnce() -> Result<iroh::Endpoint, String> + Send + 'static,
    peer: iroh::EndpointId,
    my_name: String,
    mutual: bool,
    notify: Notify,
) -> Result<Arc<Session>, String> {
    let id = super::id_string(&peer);
    let known_name = Db::open(&paths::get().db)
        .ok()
        .and_then(|db| db.coach_peers().into_iter().find(|(i, _)| *i == id).map(|(_, n)| n))
        .unwrap_or_else(|| "Player".into());
    let s = Arc::new(Session {
        id: id.clone(),
        name: Mutex::new(known_name),
        status: Mutex::new(Status::Connecting),
        library: Mutex::new(Library::default()),
        conn: Mutex::new(None),
        proxy: Mutex::new(None),
        sizes: Arc::new(Mutex::new(HashMap::new())),
        closing: AtomicBool::new(false),
        in_game_warned: Arc::new(AtomicBool::new(false)),
        notify,
        peer,
        my_name,
        mutual,
        endpoint: Mutex::new(None),
        gen: AtomicU64::new(0),
        has_library: AtomicBool::new(false),
        asked: AtomicBool::new(false),
        reloading: AtomicBool::new(false),
        reload_again: AtomicBool::new(false),
        live_uuid: Mutex::new(None),
        writes: Mutex::new(None),
        match_cache: Mutex::new(HashMap::new()),
        match_inflight: Mutex::new(std::collections::HashSet::new()),
    });
    // 1.6.0 offline: last known library right away, and a local player that
    // serves the downloaded videos even without the player.
    if let Some(lib) = super::offline::library(&id) {
        s.set_library((*lib).clone());
    }
    // The fetch closure lives in the proxy, which the session owns: a weak
    // reference avoids a cycle that would keep the session alive forever.
    let weak = Arc::downgrade(&s);
    let (warned, n) = (s.in_game_warned.clone(), s.notify.clone());
    let fetch: Fetch = Arc::new(move |uuid: &str, offset: u64, len: u32| {
        let me = weak.upgrade().ok_or("Session closed")?;
        let c = me.connection().ok_or("Player offline: video not downloaded")?;
        let req = Request::Read { uuid: uuid.to_string(), offset, len };
        // Called from the proxy's own threads, never from the runtime, so
        // blocking on it is fine.
        let r = runtime().block_on(async move { request(&c, &req, len as usize + 16).await });
        match &r {
            // The player suspended playback while in a game: say so once, not
            // for every block the video player asks for.
            Err(e) if e == super::host::IN_GAME => {
                if !warned.swap(true, Ordering::Relaxed) {
                    // The wire text stays French (older versions match it); show English.
                    n.app(AppEvent::Error(tr("The player is in a game: playback is paused until it ends").into()));
                }
            }
            Ok(_) => warned.store(false, Ordering::Relaxed),
            Err(_) => {}
        }
        r
    });
    let proxy = Proxy::start_local(fetch, s.sizes.clone(), super::offline::videos_dir(&id)).map_err(|e| trf("Local player unavailable: {e}", &[("e", &e)]))?;
    *s.proxy.lock().unwrap() = Some(proxy);
    if s.has_library.load(Ordering::Relaxed) {
        s.notify.send(CoachEvent::RemoteChanged);
    }
    let me = s.clone();
    std::thread::spawn(move || match endpoint() {
        Ok(ep) => me.start(ep),
        Err(e) => me.set(Status::Failed(e)),
    });
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::NewVideo;
    use std::io::{Read, Write};
    use std::time::Instant;

    /// Polls `f` until it returns a value, failing the test after `secs` seconds.
    fn wait<T>(what: &str, secs: u64, mut f: impl FnMut() -> Option<T>) -> T {
        let end = Instant::now() + Duration::from_secs(secs);
        loop {
            if let Some(v) = f() {
                return v;
            }
            assert!(Instant::now() < end, "timed out: {what}");
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// Next watch-together message that satisfies `want`.
    fn next_live(rx: &std::sync::mpsc::Receiver<AppEvent>, what: &str, want: impl Fn(&LiveMsg) -> bool) -> (String, LiveMsg) {
        wait(what, 20, || match rx.try_recv() {
            Ok(AppEvent::Coach(CoachEvent::Live { from, m })) if want(&m) => Some((from, m)),
            _ => None,
        })
    }

    /// Thumbnails must be small JPEGs, and pruning only touches `.jpg` files.
    #[test]
    fn thumbs_are_small_jpegs_of_known_videos() {
        assert!(thumb_ok(&[0xFF, 0xD8, 0xFF, 0xE0, 1, 2]));
        assert!(!thumb_ok(b"<svg>"));
        let mut big = vec![0xFF, 0xD8, 0xFF];
        big.resize(MAX_THUMB + 1, 0);
        assert!(!thumb_ok(&big));
        let dir = std::env::temp_dir().join(format!("cl-thumbs-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.jpg"), [0u8; 10]).unwrap();
        std::fs::write(dir.join("gone.jpg"), [0u8; 20]).unwrap();
        std::fs::write(dir.join("state.json"), b"{}").unwrap();
        assert_eq!(prune_thumbs(&dir, &["a"].into()), 10);
        assert!(!dir.join("gone.jpg").exists() && dir.join("state.json").exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Notes and drawings pushed by the player are validated and capped.
    #[test]
    fn player_live_writes_are_checked_and_capped() {
        use crate::annotate::{Annotation, Shape};
        use crate::notes::{Note, NoteKind};
        let v = crate::db::VideoRow {
            uuid: "v".into(),
            kind: "recording".into(),
            created_ms: 0.0,
            duration: 1.0,
            path: String::new(),
            size: 1,
            name: None,
            game: None,
            favorite: false,
            recycled_ms: None,
            start_ms: None,
        };
        let mut lib = Library { videos: vec![v], ..Default::default() };
        let a = |id: &str, video: &str| Annotation {
            id: id.into(),
            video: video.into(),
            t: 1.0,
            author: String::new(),
            author_id: String::new(),
            created_ms: 0.0,
            shape: Shape::Arrow { c: 0, a: [0.1, 0.1], b: [0.2, 0.2] },
        };
        assert!(accept_player_annotation(&lib, &a("a1", "v")));
        assert!(!accept_player_annotation(&lib, &a("a1", "unknown")));
        assert!(!accept_player_annotation(&lib, &Annotation { t: f64::NAN, ..a("a1", "v") }));
        lib.annotations = (0..super::super::host::MAX_COACH_ANNOTATIONS).map(|i| a(&format!("x{i}"), "v")).collect();
        assert!(!accept_player_annotation(&lib, &a("a1", "v")));
        assert!(!accept_player_annotation(&lib, &a("x1", "v")), "already there");

        let n = |id: &str, author_id: &str| Note {
            id: id.into(),
            video: "v".into(),
            t: 1.0,
            author: String::new(),
            author_id: author_id.into(),
            kind: NoteKind::Death,
            tag: "Vision".into(),
            text: String::new(),
            created_ms: 0.0,
        };
        assert!(accept_player_note(&lib, &n("n1", "")));
        assert!(!accept_player_note(&lib, &Note { video: "unknown".into(), ..n("n1", "") }));
        lib.notes.push(n("c1", "coach"));
        assert!(!accept_player_note(&lib, &n("c1", "")), "a coach's note");
        lib.notes.extend((0..super::super::MAX_PLAYER_NOTES).map(|i| n(&format!("p{i}"), "")));
        assert!(!accept_player_note(&lib, &n("n1", "")));
        assert!(accept_player_note(&lib, &n("p1", "")), "edit");
    }

    /// Proxy URL of the first video of the session.
    fn url2_of(s: &Session) -> String {
        s.rows()[0].path.clone()
    }

    /// Minimal HTTP client: body of a `Range` request to the local proxy.
    fn http_range(url: &str, a: u64, b: u64) -> Vec<u8> {
        let rest = url.strip_prefix("http://").unwrap();
        let (addr, path) = rest.split_once('/').unwrap();
        let mut s = std::net::TcpStream::connect(addr).unwrap();
        write!(s, "GET /{path} HTTP/1.1\r\nHost: {addr}\r\nRange: bytes={a}-{b}\r\nConnection: close\r\n\r\n").unwrap();
        let mut out = Vec::new();
        s.read_to_end(&mut out).unwrap();
        let split = out.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        out[split + 4..].to_vec()
    }

    /// Player and coach in the same process, over a real iroh connection.
    /// `CL_TEST_VIDEO`: MP4 to serve; `CL_FFMPEG`: ffmpeg.exe for the check.
    #[test]
    #[ignore = "network + test files"]
    fn coach_watches_a_player_video() {
        let dir = std::env::temp_dir().join(format!("cl-e2e-{}", std::process::id()));
        std::env::set_var("CAPTURE_LITE_DATA", &dir);
        let p = paths::get();
        // 1.6.0 offline: network playback is tested here, no local copy.
        super::super::offline::configure(false, 20.0);
        let src = PathBuf::from(std::env::var("CL_TEST_VIDEO").expect("CL_TEST_VIDEO"));
        let video = dir.join("v.mp4");
        std::fs::copy(&src, &video).unwrap();
        let bytes = std::fs::read(&video).unwrap();
        let db = Db::open(&p.db).unwrap();
        db.insert_video(&NewVideo {
            uuid: "vid-1",
            kind: "recording",
            created_ms: crate::db::now_ms(),
            duration: 1.0,
            path: &video.to_string_lossy(),
            size: bytes.len() as i64,
            game: Some("Test"),
            clip_of: None,
            start_ms: None,
        })
        .unwrap();

        // Player: global endpoint, Coach mode on.
        let (tx, rx) = std::sync::mpsc::channel();
        super::super::host::configure(Notify(tx), true, "Player");
        let player_code = super::super::my_code();
        let player = parse_code(&player_code).unwrap();
        let player_ep = wait("player endpoint", 30, || super::super::ENDPOINT.lock().unwrap().clone());
        runtime().block_on(async { tokio::time::timeout(Duration::from_secs(20), player_ep.online()).await }).expect("player online");
        std::thread::sleep(Duration::from_secs(3)); // address publication
        assert_eq!(player_ep.id(), player, "the code must be the endpoint's");

        // Coach: another identity.
        let coach_ep = runtime()
            .block_on(iroh::Endpoint::builder(iroh::endpoint::presets::N0).secret_key(iroh::SecretKey::generate()).alpns(vec![ALPN.to_vec()]).bind())
            .unwrap();
        let (ctx, crx) = std::sync::mpsc::channel();
        let ep = coach_ep.clone();
        let t0 = Instant::now();
        let s = connect_on(move || Ok(ep), player, "Coach".into(), Notify(ctx.clone())).unwrap();

        // The player receives the request and always accepts.
        let id = wait("request", 60, || match rx.try_recv() {
            Ok(AppEvent::Coach(CoachEvent::Request { id, name, .. })) => {
                assert_eq!(name, "Coach");
                Some(id)
            }
            Ok(other) => {
                eprintln!("player: {other:?}");
                None
            }
            Err(_) => {
                eprintln!("coach: {:?}", s.status());
                std::thread::sleep(Duration::from_millis(900));
                None
            }
        });
        eprintln!("request received in {:?}", t0.elapsed());
        super::super::host::decide(&id, super::super::host::Decision::Always);
        wait("connection", 30, || (s.status() == Status::Connected).then_some(()));
        let rows = wait("library", 30, || Some(s.rows()).filter(|r| !r.is_empty()));
        assert_eq!(rows.len(), 1);
        assert_eq!(s.name.lock().unwrap().as_str(), "Player");
        let url = rows[0].path.clone();
        assert!(url.starts_with("http://127.0.0.1:"));

        // Identical bytes, in the middle and at the end of the file.
        let n = bytes.len() as u64;
        let mid = n / 2;
        assert_eq!(http_range(&url, mid, mid + 99_999), bytes[mid as usize..(mid + 100_000) as usize]);
        assert_eq!(http_range(&url, n - 1000, n - 1), bytes[(n - 1000) as usize..]);

        // FFmpeg reads the video through the proxy like a local file.
        if let Ok(ff) = std::env::var("CL_FFMPEG") {
            let ff = PathBuf::from(ff);
            let local = crate::ffmpeg::probe(&ff, &video).unwrap();
            let t = Instant::now();
            let remote = crate::ffmpeg::probe(&ff, std::path::Path::new(&url)).expect("remote probe");
            eprintln!("remote probe in {:?}", t.elapsed());
            assert_eq!((remote.width, remote.height), (local.width, local.height));
            assert!((remote.duration - local.duration).abs() < 0.05);
            let st = std::process::Command::new(&ff)
                .args(["-hide_banner", "-loglevel", "error", "-ss", "0.5", "-i", &url, "-frames:v", "1", "-f", "null", "-"])
                .status()
                .unwrap();
            assert!(st.success(), "remote decoding after a seek");
        }

        // Always accepted: reconnection without a new request.
        s.disconnect();
        assert!(Db::open(&p.db).unwrap().coaches_allowed().iter().any(|(i, _)| *i == id));
        assert!(Db::open(&p.db).unwrap().coach_peers().iter().any(|(i, n)| *i == super::super::id_string(&player) && n == "Player"));
        let ep = coach_ep.clone();
        let s2 = connect_on(move || Ok(ep), player, "Coach".into(), Notify(ctx)).unwrap();
        wait("reconnection", 30, || (s2.status() == Status::Connected).then_some(()));
        assert!(!rx.try_iter().any(|e| matches!(e, AppEvent::Coach(CoachEvent::Request { .. }))));

        // Annotations: saved at the player's, under the connection's name.
        let coach_id = super::super::id_string(&coach_ep.id());
        let shape = crate::annotate::Shape::Arrow { c: 0, a: [0.1, 0.2], b: [0.6, 0.7] };
        let ann = |id: &str, video: &str| crate::annotate::Annotation {
            id: id.into(),
            video: video.into(),
            t: 0.5,
            author: "Fake name".into(),
            author_id: "fake".into(),
            created_ms: 0.0,
            shape: shape.clone(),
        };
        s2.annotate(ann("a-1", "vid-1"));
        let saved = wait("annotation saved", 15, || Db::open(&p.db).unwrap().annotations_of("vid-1").into_iter().next());
        assert_eq!((saved.author_id.as_str(), saved.author.as_str(), &saved.shape), (coach_id.as_str(), "Coach", &shape));
        let got = wait("annotation event", 10, || match rx.try_recv() {
            Ok(AppEvent::Coach(CoachEvent::AnnotationsChanged { video, by })) => Some((video, by)),
            _ => None,
        });
        assert_eq!(got, ("vid-1".to_string(), Some("Coach".to_string())));
        // Unknown video: refused, and removed from the coach's display.
        s2.annotate(ann("a-2", "unknown"));
        wait("refusal", 10, || s2.annotations("unknown").is_empty().then_some(()));
        // The reloaded library contains the annotation (local copy emptied
        // first, to really wait for the player's answer).
        s2.library.lock().unwrap().annotations.clear();
        s2.refresh();
        wait("list", 10, || (s2.annotations("vid-1").len() == 1).then_some(()));
        // Removal by the coach.
        s2.unannotate("a-1");
        wait("annotation removed", 10, || Db::open(&p.db).unwrap().annotations_of("vid-1").is_empty().then_some(()));
        // In a game: playback allowed by default; suspended only if the
        // player chose so.
        let n = bytes.len() as u64;
        super::super::host::set_in_game(true);
        super::super::host::set_pause_in_game(true);
        let q = n / 4;
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| http_range(&url2_of(&s2), q, q + 99)));
        assert!(r.map(|b| b.is_empty()).unwrap_or(true), "playback refused in game if the player chose so");
        super::super::host::set_pause_in_game(false);
        // Still in a game, default setting: playback goes through.
        assert_eq!(http_range(&url2_of(&s2), n - 100, n - 1), bytes[(n - 100) as usize..]);
        super::super::host::set_in_game(false);
        assert_eq!(http_range(&url2_of(&s2), n - 100, n - 1), bytes[(n - 100) as usize..]);

        // Review finished: saved at the player's under the coach's name,
        // found again after a reload, then unchecked.
        s2.set_reviewed("vid-1", true);
        let r = wait("review saved", 15, || Db::open(&p.db).unwrap().reviews().into_iter().next());
        assert_eq!((r.video.as_str(), r.coach_id.as_str(), r.coach_name.as_str(), r.seen), ("vid-1", coach_id.as_str(), "Coach", false));
        let got = wait("review event", 10, || match rx.try_recv() {
            Ok(AppEvent::Coach(CoachEvent::ReviewChanged { video, by, done })) => Some((video, by, done)),
            _ => None,
        });
        assert_eq!(got, ("vid-1".to_string(), "Coach".to_string(), true));
        s2.library.lock().unwrap().reviews.clear();
        s2.refresh();
        wait("review in the list", 10, || s2.reviewed("vid-1").then_some(()));
        s2.set_reviewed("vid-1", false);
        wait("review unchecked", 10, || Db::open(&p.db).unwrap().reviews().is_empty().then_some(()));

        // 1.6.0: the coach's notes, under the connection's name.
        use crate::notes::{Note, NoteKind};
        let note = |id: &str, kind: NoteKind, author_id: &str| Note {
            id: id.into(),
            video: "vid-1".into(),
            t: 12.0,
            author: "Fake name".into(),
            author_id: author_id.into(),
            kind,
            tag: "Vision".into(),
            text: "No ward".into(),
            created_ms: 0.0,
        };
        let db_note = |id: &str| Db::open(&p.db).unwrap().notes_of("vid-1").into_iter().find(|n| n.id == id);
        s2.upsert_note(note("n-1", NoteKind::Note, "fake"));
        let saved = wait("note saved", 15, || db_note("n-1"));
        assert_eq!((saved.author_id.as_str(), saved.author.as_str(), saved.kind), (coach_id.as_str(), "Coach", NoteKind::Note));
        let got = wait("note event", 10, || match rx.try_recv() {
            Ok(AppEvent::Coach(CoachEvent::NotesChanged { video, by })) => Some((video, by)),
            _ => None,
        });
        assert_eq!(got, ("vid-1".to_string(), Some("Coach".to_string())));
        // Edit: same note, new text.
        s2.upsert_note(Note { text: "Ward in the bush".into(), ..note("n-1", NoteKind::Note, "") });
        wait("note edited", 15, || db_note("n-1").filter(|n| n.text == "Ward in the bush"));
        // Question (reserved to the player): refused, removed from the coach's display.
        s2.upsert_note(note("n-ask", NoteKind::Ask, ""));
        wait("question refused", 15, || (!s2.notes("vid-1").iter().any(|n| n.id == "n-ask")).then_some(()));
        assert!(db_note("n-ask").is_none());
        // The player's note: the coach cannot replace it.
        Db::open(&p.db).unwrap().upsert_note(&Note { text: "My death".into(), kind: NoteKind::Death, ..note("p-n1", NoteKind::Death, "") }).unwrap();
        s2.upsert_note(Note { text: "Overwritten".into(), ..note("p-n1", NoteKind::Note, "") });
        wait("replacement refused", 15, || (!s2.notes("vid-1").iter().any(|n| n.id == "p-n1")).then_some(()));
        assert_eq!(db_note("p-n1").unwrap().text, "My death");
        // Cap: 300 notes per coach and per video.
        {
            let db = Db::open(&p.db).unwrap();
            for i in 0..299 {
                let mut n = note(&format!("cap-{i}"), NoteKind::Note, &coach_id);
                n.author = "Coach".into();
                db.upsert_note(&n).unwrap();
            }
        }
        s2.upsert_note(note("n-cap", NoteKind::Note, ""));
        wait("cap", 15, || (!s2.notes("vid-1").iter().any(|n| n.id == "n-cap")).then_some(()));
        assert!(db_note("n-cap").is_none());
        Db::open(&p.db).unwrap().conn.execute("DELETE FROM note WHERE id LIKE 'cap-%'", []).unwrap();

        // Notes and drawings by another coach: never shown to this coach.
        Db::open(&p.db).unwrap().upsert_note(&note("other-1", NoteKind::Note, "other-coach")).unwrap();
        Db::open(&p.db).unwrap().add_annotation(&crate::annotate::Annotation { author_id: "other-coach".into(), ..ann("other-a1", "vid-1") }).unwrap();
        Db::open(&p.db).unwrap().add_annotation(&crate::annotate::Annotation { author_id: String::new(), ..ann("player-a1", "vid-1") }).unwrap();
        s2.library.lock().unwrap().notes.clear();
        s2.refresh();
        let seen = wait("notes in the list", 10, || Some(s2.notes("vid-1")).filter(|v| v.len() >= 2));
        let ids: Vec<&str> = seen.iter().map(|n| n.id.as_str()).collect();
        assert!(ids.contains(&"n-1") && ids.contains(&"p-n1") && !ids.contains(&"other-1"), "{ids:?}");
        let anns: Vec<String> = s2.annotations("vid-1").into_iter().map(|a| a.id).collect();
        assert!(anns.contains(&"player-a1".to_string()) && !anns.contains(&"other-a1".to_string()), "{anns:?}");

        // The player's notes pushed to the connected coach.
        Db::open(&p.db).unwrap().upsert_note(&note("p-n2", NoteKind::Death, "")).unwrap();
        super::super::host::notes_changed("vid-1");
        wait("player's note on the coach's side", 10, || s2.notes("vid-1").iter().any(|n| n.id == "p-n2").then_some(()));
        Db::open(&p.db).unwrap().delete_note_by("p-n2", "");
        super::super::host::notes_changed("vid-1");
        wait("player's note removed", 10, || (!s2.notes("vid-1").iter().any(|n| n.id == "p-n2")).then_some(()));
        assert!(s2.notes("vid-1").iter().any(|n| n.id == "n-1"), "the coach's notes stay");
        // Removal by the coach.
        s2.remove_note("n-1");
        wait("note removed", 10, || db_note("n-1").is_none().then_some(()));

        // The player's review request, seen by the coach, closed by the review.
        Db::open(&p.db).unwrap().set_review_request("vid-1", "How do I farm better?", &[]).unwrap();
        Db::open(&p.db).unwrap().upsert_note(&Note { text: "What should I have done?".into(), ..note("ask-1", NoteKind::Ask, "") }).unwrap();
        super::super::host::library_changed();
        wait("request on the coach's side", 10, || s2.has_request("vid-1").then_some(()));
        assert!(s2.notes("vid-1").iter().any(|n| n.id == "ask-1" && n.kind == NoteKind::Ask));
        s2.upsert_note(note("key-1", NoteKind::Key, ""));
        s2.finish_review("vid-1", true, "Ward before 3:00".into());
        let r = wait("review with homework", 15, || Db::open(&p.db).unwrap().reviews().into_iter().find(|r| r.homework == "Ward before 3:00"));
        assert_eq!((r.coach_id.as_str(), r.homework_read, r.homework_kept), (coach_id.as_str(), false, None));
        wait("request closed", 10, || Db::open(&p.db).unwrap().review_requests().is_empty().then_some(()));
        wait("key point", 10, || db_note("key-1").filter(|n| n.kind == NoteKind::Key));
        s2.library.lock().unwrap().reviews.clear();
        s2.refresh();
        wait("list reloaded", 10, || s2.reviewed("vid-1").then_some(()));
        assert!(!s2.has_request("vid-1"));
        assert_eq!(s2.reviews()[0].homework, "Ward before 3:00");
        // The player reads the homework, the coach sees it; then judges it kept or not.
        Db::open(&p.db).unwrap().set_homework_read("vid-1", &coach_id, true).unwrap();
        s2.refresh();
        wait("homework read", 10, || s2.reviews().first().is_some_and(|r| r.homework_read).then_some(()));
        s2.homework_kept("vid-1", Some(false));
        wait("homework judged", 15, || Db::open(&p.db).unwrap().reviews().into_iter().find(|r| r.homework_kept == Some(false)));
        // Homework of an unknown review: refused, put back as before on the coach's side.
        s2.library.lock().unwrap().reviews.push(crate::db::Review { video: "unknown".into(), ..r.clone() });
        s2.homework_kept("unknown", Some(true));
        wait("verdict refused", 15, || s2.reviews().iter().any(|r| r.video == "unknown" && r.homework_kept.is_none()).then_some(()));
        s2.set_reviewed("vid-1", false);
        wait("review undone", 10, || Db::open(&p.db).unwrap().reviews().is_empty().then_some(()));
        s2.refresh();

        // Watching together: offer, acceptance, messages both ways.
        let player_id = super::super::id_string(&player);
        s2.live_start("vid-1");
        let (lid, lname, luuid) = wait("offer", 20, || match rx.try_recv() {
            Ok(AppEvent::Coach(CoachEvent::LiveRequest { id, name, uuid })) => Some((id, name, uuid)),
            _ => None,
        });
        assert_eq!((lid.as_str(), lname.as_str(), luuid.as_str()), (coach_id.as_str(), "Coach", "vid-1"));
        super::super::host::live_answer(&lid, true);
        let (from, _) = next_live(&crx, "acceptance", |m| *m == LiveMsg::Accepted);
        assert_eq!(from, player_id);
        let t = Instant::now();
        let state = LiveMsg::State { seq: 1, uuid: "vid-1".into(), at: 42.5, paused: false, hb: false };
        s2.live(state.clone());
        let (from, got) = next_live(&rx, "state on the player's side", |m| matches!(m, LiveMsg::State { .. }));
        eprintln!("coach → player in {:?}", t.elapsed());
        assert_eq!((from.as_str(), got), (coach_id.as_str(), state));
        let t = Instant::now();
        let ptr = LiveMsg::Pointer { seq: 1, p: Some([0.25, 0.75]), laser: true };
        super::super::host::live_send(ptr.clone());
        let (_, got) = next_live(&crx, "pointer on the coach's side", |m| matches!(m, LiveMsg::Pointer { .. }));
        eprintln!("player → coach in {:?}", t.elapsed());
        assert_eq!(got, ptr);
        // The player's drawing: added to the coach's library.
        let mut mine = ann("p-1", "vid-1");
        mine.shape = crate::annotate::Shape::Text { c: 1, p: [0.5, 0.5], s: "Ward here".into() };
        super::super::host::live_send(LiveMsg::Annot { a: mine.clone() });
        next_live(&crx, "player's drawing", |m| matches!(m, LiveMsg::Annot { .. }));
        assert!(s2.annotations("vid-1").iter().any(|a| a.id == "p-1"));
        // The coach leaves: the player is told and sends nothing more.
        s2.live(LiveMsg::Stop);
        next_live(&rx, "end on the player's side", |m| *m == LiveMsg::Stop);
        assert!(super::super::host::live_peer_for_test().is_none());
        // Refusal, then unknown video.
        s2.live_start("vid-1");
        let lid = wait("2nd offer", 20, || match rx.try_recv() {
            Ok(AppEvent::Coach(CoachEvent::LiveRequest { id, .. })) => Some(id),
            _ => None,
        });
        super::super::host::live_answer(&lid, false);
        next_live(&crx, "refusal", |m| matches!(m, LiveMsg::Refused { .. }));
        s2.live_start("unknown");
        let (_, m) = next_live(&crx, "unknown video", |m| matches!(m, LiveMsg::Refused { .. }));
        assert_eq!(m, LiveMsg::Refused { why: "Unknown video".into() });

        // Video moved to the bin: it disappears on the coach's side and is no
        // longer readable, even through an already known path; restored, it comes back.
        let url = url2_of(&s2);
        let mid = n / 2;
        Db::open(&p.db).unwrap().set_recycled("vid-1", true).unwrap();
        super::super::host::library_changed();
        wait("coach's list without the video", 10, || s2.rows().is_empty().then_some(()));
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| http_range(&url, mid, mid + 99)));
        assert!(r.map(|b| b.is_empty()).unwrap_or(true), "deleted video still readable");
        Db::open(&p.db).unwrap().set_recycled("vid-1", false).unwrap();
        super::super::host::library_changed();
        wait("coach's list with the video", 10, || (s2.rows().len() == 1).then_some(()));

        // Access revoked: the coach loses the connection.
        let _ = Db::open(&p.db).unwrap().revoke_coach(&id);
        super::super::host::disconnect(&id);
        wait("disconnection", 30, || (s2.status() == Status::Lost).then_some(()));
        s2.disconnect();
        let _ = std::fs::remove_dir_all(dir);
    }
}
