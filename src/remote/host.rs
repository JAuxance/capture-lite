//! Player side: accepts coaches and serves the library read-only.
//!
//! Only the files of the videos in the database (not in the bin) are served,
//! by their uuid: a coach can never ask for a path. Every request other than
//! `Hello` requires a session accepted on this connection.
//!
//! The only writes a coach can make are its own annotations, notes, reviews
//! and homework verdicts; each is validated, capped and signed with the
//! identity of the connection, never with what the coach claims to be.
//! State lives in one process-wide `Host`; the UI drives it through the
//! public functions below and hears back through `CoachEvent`s.

use super::{decode, encode, err_frame, id_string, ok_frame, CoachEvent, HelloReply, Library, LiveMsg, Notify, Request, BLOCK, DECISION_TIMEOUT, MAX_REQUEST};
use crate::db::{Db, GameEvent, VideoRow};
use crate::notes::{self, Note, NoteKind};
use crate::paths;
use iroh::endpoint::Connection;
use iroh::Endpoint;
use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use tokio::sync::oneshot;

/// The player's answer to a coach asking for access.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Decision {
    /// Access denied.
    Refuse,
    /// Access for this connection only; the coach will have to ask again.
    Once,
    /// Access now and for later connections (the coach is remembered).
    Always,
}

/// Process-wide state of the player side.
#[derive(Default)]
struct Host {
    /// Coach mode is switched on in the settings.
    enabled: AtomicBool,
    /// A game is in progress (playback is suspended only if `pause_in_game` too).
    in_game: AtomicBool,
    /// The player chose to suspend playback during their games.
    pause_in_game: AtomicBool,
    /// Channel to the UI, set by `configure`.
    notify: Mutex<Option<Notify>>,
    /// Name announced to the coaches.
    name: Mutex<String>,
    /// Access requests waiting for the player's decision. Per coach:
    /// (connection number, answer channel). The number prevents an old
    /// connection that is ending from erasing the new one of the same coach.
    pending: Mutex<HashMap<String, (u64, oneshot::Sender<Decision>)>>,
    /// Accepted coaches: (connection number, name, connection).
    sessions: Mutex<HashMap<String, (u64, String, Connection)>>,
    /// Pending watch-together offers (coach → (connection number, answer)).
    live_pending: Mutex<HashMap<String, (u64, oneshot::Sender<bool>)>>,
    /// Watch-together session in progress: (coach, connection number, connection).
    live: Mutex<Option<(String, u64, Connection)>>,
    /// Version of the library: it changes on every modification, which empties
    /// the paths remembered by the connections.
    library_gen: AtomicU64,
    /// Open connections per remote identity (see `MAX_CONNS_PER_ID`).
    per_id: Mutex<HashMap<String, usize>>,
}

/// The single `Host`, created on first use.
fn host() -> &'static Host {
    static H: OnceLock<Host> = OnceLock::new();
    H.get_or_init(Host::default)
}

/// Sends a Coach event to the UI, if it is listening yet.
fn notify(ev: CoachEvent) {
    if let Some(n) = host().notify.lock().unwrap().as_ref() {
        n.send(ev);
    }
}

/// Settings coming from the app: event channel, on/off switch, display name.
/// Switching off drops the sessions in progress.
pub fn configure(n: Notify, enabled: bool, name: &str) {
    let h = host();
    *h.notify.lock().unwrap() = Some(n);
    *h.name.lock().unwrap() = name.to_string();
    let was = h.enabled.swap(enabled, Ordering::Relaxed);
    if enabled && !was {
        // The endpoint publishes the player's address: it must exist for them to be reachable.
        std::thread::spawn(|| {
            if let Err(e) = super::endpoint() {
                notify_error(&e);
            }
        });
    }
    if !enabled {
        for (_, (_, _, conn)) in h.sessions.lock().unwrap().drain() {
            conn.close(1u32.into(), b"disabled");
        }
        // Coaches still waiting for an answer are refused, and their
        // prompts are removed from the UI.
        for (id, (_, tx)) in h.pending.lock().unwrap().drain() {
            let _ = tx.send(Decision::Refuse);
            notify(CoachEvent::RequestClosed { id });
        }
        notify(CoachEvent::SessionsChanged);
    }
}

/// Shows an error to the user through the UI's error channel.
fn notify_error(e: &str) {
    if let Some(n) = host().notify.lock().unwrap().as_ref() {
        n.app(crate::recorder::AppEvent::Error(e.to_string()));
    }
}

/// Message sent back to the coach while the player is in a game.
///
/// French on purpose: this exact text travels on the wire and every version
/// of the coach side recognises it by string equality (`client`, `offline`).
/// It is protocol data; translating it would break that detection.
pub const IN_GAME: &str = "Le joueur est en partie : lecture en pause jusqu'à la fin";

/// Tells the host whether a game is in progress.
pub fn set_in_game(on: bool) {
    host().in_game.store(on, Ordering::Relaxed);
}

/// Player's setting: suspend playback during their games (off by default,
/// playback costs the game very little).
pub fn set_pause_in_game(on: bool) {
    host().pause_in_game.store(on, Ordering::Relaxed);
}

/// Are video reads refused right now?
fn reads_paused() -> bool {
    let h = host();
    h.in_game.load(Ordering::Relaxed) && h.pause_in_game.load(Ordering::Relaxed)
}

/// The player's answer to a watch-together offer.
pub fn live_answer(id: &str, yes: bool) {
    if let Some((_, tx)) = host().live_pending.lock().unwrap().remove(id) {
        let _ = tx.send(yes);
    }
}

/// Sends a message to the coach of the current watch-together session (fire and forget).
pub fn live_send(m: LiveMsg) {
    let Some((_, _, conn)) = host().live.lock().unwrap().clone() else { return };
    super::runtime().spawn(async move {
        // One unidirectional stream per message (see `LiveMsg`).
        if let Ok(mut s) = conn.open_uni().await {
            let _ = s.write_all(&encode(&m)).await;
            let _ = s.finish();
        }
    });
}

/// Test hook: identity of the coach currently watching together.
#[cfg(test)]
pub fn live_peer_for_test() -> Option<String> {
    host().live.lock().unwrap().as_ref().map(|(id, ..)| id.clone())
}

/// Ends the watch-together session (tells the coach).
pub fn live_stop() {
    live_send(LiveMsg::Stop);
    host().live.lock().unwrap().take();
}

/// The player's answer to an access request.
pub fn decide(id: &str, d: Decision) {
    if let Some((_, tx)) = host().pending.lock().unwrap().remove(id) {
        let _ = tx.send(d);
    }
}

/// Connected coaches: (id, name).
pub fn sessions() -> Vec<(String, String)> {
    let mut v: Vec<_> = host().sessions.lock().unwrap().iter().map(|(id, (_, n, _))| (id.clone(), n.clone())).collect();
    v.sort();
    v
}

/// Disconnects one coach.
pub fn disconnect(id: &str) {
    if let Some((_, _, conn)) = host().sessions.lock().unwrap().remove(id) {
        conn.close(2u32.into(), b"bye");
    }
    notify(CoachEvent::SessionsChanged);
}

/// Disconnects every coach.
pub fn disconnect_all() {
    let ids: Vec<String> = host().sessions.lock().unwrap().keys().cloned().collect();
    for id in ids {
        disconnect(&id);
    }
}

/// Flood limits (M2): open connections, requests in progress per connection,
/// access requests shown at once.
const MAX_CONNS: usize = 64;
/// See `MAX_CONNS`: requests in progress per connection.
const MAX_STREAMS: usize = 16;
/// See `MAX_CONNS`: access requests shown at once.
const MAX_PENDING: usize = 3;
/// See `MAX_CONNS`: open connections per remote identity, so that one coach
/// (even a refused or revoked one, who still has the code) cannot take every slot.
const MAX_CONNS_PER_ID: usize = 4;
/// A connection whose coach is not accepted by then is closed: without it,
/// QUIC keep-alive would let a silent connection hold its slot forever.
const HELLO_DEADLINE: std::time::Duration = DECISION_TIMEOUT.saturating_add(std::time::Duration::from_secs(15));

/// Accepts every incoming connection of the endpoint and routes it by ALPN
/// (Coach protocol or notices). Runs for the life of the endpoint.
pub(super) async fn accept_loop(ep: Endpoint) {
    static CONNS: AtomicUsize = AtomicUsize::new(0);
    // Guard that gives the connection slot back however the task ends.
    struct Slot;
    impl Drop for Slot {
        fn drop(&mut self) {
            CONNS.fetch_sub(1, Ordering::Relaxed);
        }
    }
    // Same for the slot of one identity (see `MAX_CONNS_PER_ID`).
    struct IdSlot(String);
    impl Drop for IdSlot {
        fn drop(&mut self) {
            let mut m = host().per_id.lock().unwrap();
            if let Some(n) = m.get_mut(&self.0) {
                *n -= 1;
                if *n == 0 {
                    m.remove(&self.0);
                }
            }
        }
    }
    while let Some(incoming) = ep.accept().await {
        if CONNS.fetch_add(1, Ordering::Relaxed) >= MAX_CONNS {
            CONNS.fetch_sub(1, Ordering::Relaxed);
            drop(incoming); // refused
            continue;
        }
        let slot = Slot;
        tokio::spawn(async move {
            let _slot = slot;
            let Ok(conn) = incoming.await else { return };
            // The identity is only known once the handshake is done.
            let id = id_string(&conn.remote_id());
            let _id_slot = {
                let mut m = host().per_id.lock().unwrap();
                let n = m.entry(id.clone()).or_insert(0);
                if *n >= MAX_CONNS_PER_ID {
                    drop(m);
                    conn.close(4u32.into(), b"too many connections");
                    return;
                }
                *n += 1;
                IdSlot(id)
            };
            // Notices: independent of Coach mode (contacts already linked).
            if conn.alpn() == super::notice::ALPN {
                super::notice::serve(conn).await;
                return;
            }
            if !host().enabled.load(Ordering::Relaxed) {
                conn.close(1u32.into(), b"disabled");
                return;
            }
            serve(conn).await;
        });
    }
}

/// State of one coach connection.
struct Peer {
    /// The coach's identity (from the connection, hence authenticated).
    id: String,
    /// Unique number of the connection.
    n: u64,
    /// The connection itself, to close it or open streams towards the coach.
    conn: Connection,
    /// The player accepted this connection: requests other than `Hello` are served.
    accepted: AtomicBool,
    /// The coach understands the shapes added in 1.4.2 (text, rectangle, line).
    new_shapes: AtomicBool,
    /// Paths of the videos already served, valid for one version of the library.
    files: Mutex<(u64, HashMap<String, PathBuf>)>,
}

/// Serves one coach connection until it closes, then cleans up after it.
async fn serve(conn: Connection) {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let peer = Arc::new(Peer {
        id: id_string(&conn.remote_id()),
        n: NEXT.fetch_add(1, Ordering::Relaxed),
        conn: conn.clone(),
        accepted: AtomicBool::new(false),
        new_shapes: AtomicBool::new(false),
        files: Mutex::new((0, HashMap::new())),
    });
    let streams = Arc::new(tokio::sync::Semaphore::new(MAX_STREAMS));
    let deadline = tokio::time::Instant::now() + HELLO_DEADLINE;
    loop {
        tokio::select! {
            // Never accepted in time (silent, refused, unanswered): the slot is given back.
            _ = tokio::time::sleep_until(deadline), if !peer.accepted.load(Ordering::Relaxed) => {
                if !peer.accepted.load(Ordering::Relaxed) {
                    conn.close(5u32.into(), b"no session");
                    break;
                }
            }
            s = conn.accept_bi() => {
                let Ok((mut send, mut recv)) = s else { break };
                let Ok(permit) = streams.clone().try_acquire_owned() else {
                    // Too many requests at once: the stream is dropped, without waiting.
                    drop((send, recv));
                    continue;
                };
                let peer = peer.clone();
                tokio::spawn(async move {
                    let _permit = permit;
                    let reply = match recv.read_to_end(MAX_REQUEST).await {
                        Ok(bytes) => match decode::<Request>(&bytes) {
                            Ok(req) => handle(&peer, req).await,
                            // Unparseable request (newer coach): the error text tells
                            // the coach this Lookout is too old (see `remote::decode`).
                            Err(e) => err_frame(&e),
                        },
                        Err(_) => return,
                    };
                    let _ = send.write_all(&reply).await;
                    let _ = send.finish();
                });
            }
            _ = conn.closed() => break,
        }
    }
    // Connection over: its session, requests and watch-together session, if any, are removed.
    let live_ended = {
        let mut l = host().live.lock().unwrap();
        if l.as_ref().is_some_and(|(id, n, _)| *id == peer.id && *n == peer.n) {
            l.take();
            true
        } else {
            false
        }
    };
    if live_ended {
        notify(CoachEvent::Live { from: peer.id.clone(), m: LiveMsg::Stop });
    }
    if remove_if(&host().live_pending, &peer.id, |(n, _)| *n == peer.n) {
        notify(CoachEvent::RequestClosed { id: peer.id.clone() });
    }
    let removed = remove_if(&host().sessions, &peer.id, |(n, ..)| *n == peer.n);
    if remove_if(&host().pending, &peer.id, |(n, _)| *n == peer.n) {
        notify(CoachEvent::RequestClosed { id: peer.id.clone() });
    }
    if removed {
        notify(CoachEvent::SessionsChanged);
    }
}

/// Removes `id` only if the entry really belongs to this connection.
fn remove_if<V>(map: &Mutex<HashMap<String, V>>, id: &str, mine: impl Fn(&V) -> bool) -> bool {
    let mut m = map.lock().unwrap();
    if m.get(id).is_some_and(mine) {
        m.remove(id);
        return true;
    }
    false
}

/// Answers one request. Returns the whole reply frame.
async fn handle(peer: &Arc<Peer>, req: Request) -> Vec<u8> {
    match req {
        Request::Hello { name, version, mutual } => {
            // The version decides which annotation shapes this coach can parse.
            peer.new_shapes.store(at_least(&version, [1, 4, 2]), Ordering::Relaxed);
            ok_frame(&encode(&hello(peer, clean_name(&name), mutual).await))
        }
        _ if !peer.accepted.load(Ordering::Relaxed) => err_frame("Access not allowed"),
        // Coach mode switched off in the meantime: nothing more is served (M1).
        _ if !host().enabled.load(Ordering::Relaxed) => {
            peer.conn.close(1u32.into(), b"disabled");
            err_frame("Coach mode is off")
        }
        Request::List => {
            let mut lib = tokio::task::spawn_blocking(library).await.unwrap_or_default();
            // A 1.4.0/1.4.1 would reject the whole list because of one unknown shape.
            if !peer.new_shapes.load(Ordering::Relaxed) {
                lib.annotations.retain(|a| a.shape.is_v1());
            }
            // Each coach only sees its own reviews, notes and drawings (and the
            // player's), never those of the other coaches.
            lib.reviews.retain(|r| r.coach_id == peer.id);
            lib.notes.retain(|n| n.author_id.is_empty() || n.author_id == peer.id);
            lib.annotations.retain(|a| a.author_id.is_empty() || a.author_id == peer.id);
            // Review requests: only those addressed to this coach (or to
            // everyone), without the list of the other recipients; the timestamped
            // questions of a request that does not target it stay hidden.
            let hidden = hidden_requests(&lib.requests, &peer.id);
            lib.requests.retain(|r| !hidden.contains(&r.video));
            for r in &mut lib.requests {
                r.to.clear();
            }
            lib.notes.retain(|n| !(n.kind == crate::notes::NoteKind::Ask && n.author_id.is_empty() && hidden.contains(&n.video)));
            ok_frame(&encode(&lib))
        }
        // `file_of` is the access check: the thumbnail is only served for a
        // video this coach may see.
        Request::Thumb { uuid } => match file_of(peer, &uuid) {
            Some(_) => match tokio::fs::read(paths::get().thumbs.join(format!("{uuid}.jpg"))).await {
                Ok(b) => ok_frame(&b),
                Err(_) => err_frame("No thumbnail"),
            },
            None => err_frame("Unknown video"),
        },
        Request::Read { .. } if reads_paused() => err_frame(IN_GAME),
        Request::Read { uuid, offset, len } => match file_of(peer, &uuid) {
            Some(path) => {
                // Never more than one block per request, whatever the coach asks.
                let len = (len as u64).min(BLOCK) as usize;
                match tokio::task::spawn_blocking(move || read_at(&path, offset, len)).await {
                    Ok(Ok(b)) => ok_frame(&b),
                    _ => err_frame("Read failed"),
                }
            }
            None => err_frame("Unknown video"),
        },
        Request::MatchSnapshot { game_id } => {
            let res = tokio::task::spawn_blocking(move || {
                let db = Db::open(&paths::get().db).ok()?;
                db.match_snapshot(game_id)
            })
            .await
            .ok()
            .flatten();
            match res {
                Some((puuid, json)) => ok_frame(&encode(&super::MatchSnapshotReply { puuid, json })),
                None => err_frame("No match stats"),
            }
        }
        Request::Annotate { mut a } => {
            if file_of(peer, &a.video).is_none() {
                return err_frame("Unknown video");
            }
            if let Err(e) = crate::annotate::validate(&a) {
                return err_frame(e);
            }
            // The author is the one of the connection, never the one announced.
            let name = session_name(peer);
            a.author_id = peer.id.clone();
            a.author = name.clone();
            a.created_ms = crate::db::now_ms();
            let video = a.video.clone();
            // Number of annotations capped per coach and per video (M3).
            let saved = tokio::task::spawn_blocking(move || {
                let db = Db::open(&paths::get().db).map_err(|_| "Annotation not saved")?;
                if db.annotation_count(&a.video, &a.author_id) >= MAX_COACH_ANNOTATIONS {
                    return Err("Too many annotations on this video (500 at most)");
                }
                db.add_annotation(&a).map_err(|_| "Annotation not saved")
            })
            .await
            .unwrap_or(Err("Annotation not saved"));
            if let Err(e) = saved {
                return err_frame(e);
            }
            notify(CoachEvent::AnnotationsChanged { video, by: Some(name) });
            ok_frame(b"")
        }
        Request::Unannotate { id } => {
            let author = peer.id.clone();
            // Deleting by (id, author) means a coach can only remove its own drawings.
            let video = tokio::task::spawn_blocking(move || Db::open(&paths::get().db).ok().and_then(|db| db.delete_annotation_by(&id, &author)))
                .await
                .ok()
                .flatten();
            if let Some(video) = video {
                notify(CoachEvent::AnnotationsChanged { video, by: None });
            }
            ok_frame(b"")
        }
        Request::Live { m } => live(peer, m).await,
        Request::Review { uuid, done, homework } => {
            if file_of(peer, &uuid).is_none() {
                return err_frame("Unknown video");
            }
            let name = session_name(peer);
            let homework = notes::clean(&homework, notes::MAX_QUESTION);
            let (id, video, n2) = (peer.id.clone(), uuid.clone(), name.clone());
            let saved = tokio::task::spawn_blocking(move || {
                let db = Db::open(&paths::get().db)?;
                db.set_review(&video, &id, &n2, done)?;
                if done {
                    // 1.6.0: homework, and the player's review request is closed
                    // in this coach's name: reopened if it undoes its review.
                    db.set_homework(&video, &id, &homework)?;
                    db.close_review_request_by(&video, &id)?;
                } else {
                    db.reopen_review_request_by(&video, &id)?;
                }
                Ok::<_, rusqlite::Error>(())
            })
            .await;
            match saved {
                Ok(Ok(())) => {
                    notify(CoachEvent::ReviewChanged { video: uuid, by: name, done });
                    ok_frame(b"")
                }
                _ => err_frame("Could not save on the player's side"),
            }
        }
        Request::Note { n } => note(peer, n).await,
        Request::Unnote { id } => {
            let author = peer.id.clone();
            let video = tokio::task::spawn_blocking(move || Db::open(&paths::get().db).ok().and_then(|db| db.delete_note_by(&id, &author)))
                .await
                .ok()
                .flatten();
            if let Some(video) = video {
                notify(CoachEvent::NotesChanged { video, by: None });
            }
            ok_frame(b"")
        }
        Request::HomeworkKept { uuid, kept } => {
            let id = peer.id.clone();
            let video = uuid.clone();
            let saved = tokio::task::spawn_blocking(move || {
                let db = Db::open(&paths::get().db).map_err(|_| "Could not save on the player's side")?;
                // Only the homework of one of this coach's reviews.
                if !db.reviews().iter().any(|r| r.video == video && r.coach_id == id) {
                    return Err("Unknown review");
                }
                db.set_homework_kept(&video, &id, kept).map_err(|_| "Could not save on the player's side")
            })
            .await;
            match saved {
                Ok(Ok(())) => {
                    notify(CoachEvent::HomeworkJudged { video: uuid });
                    ok_frame(b"")
                }
                Ok(Err(e)) => err_frame(e),
                Err(_) => err_frame("Could not save on the player's side"),
            }
        }
    }
}

/// Session name of the coach (the one the player accepted).
fn session_name(peer: &Peer) -> String {
    host().sessions.lock().unwrap().get(&peer.id).map(|(_, n, _)| n.clone()).unwrap_or_else(|| "Coach".into())
}

/// A coach's note (1.6.0): checked, signed with the connection's name,
/// limited to free notes and key points, capped per video.
async fn note(peer: &Arc<Peer>, mut n: Note) -> Vec<u8> {
    if let Err(e) = notes::validate(&n) {
        return err_frame(e);
    }
    if !matches!(n.kind, NoteKind::Note | NoteKind::Key) {
        return err_frame("Note type not allowed");
    }
    if file_of(peer, &n.video).is_none() {
        return err_frame("Unknown video");
    }
    let name = session_name(peer);
    n.author_id = peer.id.clone();
    n.author = name.clone();
    n.created_ms = crate::db::now_ms();
    let video = n.video.clone();
    let saved = tokio::task::spawn_blocking(move || {
        let db = Db::open(&paths::get().db).map_err(|_| "Note not saved")?;
        // An existing id may only be overwritten by its own author, on the
        // same video; a new id counts against the cap.
        match db.note_owner(&n.id) {
            Some((author, v)) if author != n.author_id || v != n.video => return Err("Unknown note"),
            Some(_) => {}
            None if db.note_count(&n.video, &n.author_id) >= MAX_COACH_NOTES => return Err("Too many notes on this video (300 at most)"),
            None => {}
        }
        db.upsert_note(&n).map_err(|_| "Note not saved")
    })
    .await;
    match saved {
        Ok(Ok(())) => {
            notify(CoachEvent::NotesChanged { video, by: Some(name) });
            ok_frame(b"")
        }
        Ok(Err(e)) => err_frame(e),
        Err(_) => err_frame("Note not saved"),
    }
}

/// Maximum number of notes per coach and per video.
pub const MAX_COACH_NOTES: usize = 300;
/// Maximum number of annotations per coach and per video.
pub const MAX_COACH_ANNOTATIONS: usize = 500;

impl Db {
    /// Number of annotations by `author_id` on `video`.
    fn annotation_count(&self, video: &str, author_id: &str) -> usize {
        self.conn
            .query_row("SELECT COUNT(*) FROM annotation WHERE video_uuid = ?1 AND author_id = ?2", [video, author_id], |r| r.get::<_, i64>(0))
            .unwrap_or(0) as usize
    }

    /// Author and video of an existing note.
    fn note_owner(&self, id: &str) -> Option<(String, String)> {
        use rusqlite::OptionalExtension;
        self.conn
            .query_row("SELECT author_id, video_uuid FROM note WHERE id = ?1", [id], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()
            .ok()
            .flatten()
    }
}

/// The player changed their notes on `video` (added, edited, removed): the
/// connected coaches receive the new list of the player's notes on that
/// video. Call after every local write of the player's notes.
pub fn notes_changed(video: &str) {
    let conns: Vec<(String, Connection)> = host().sessions.lock().unwrap().iter().map(|(id, (_, _, c))| (id.clone(), c.clone())).collect();
    if conns.is_empty() || !notes::valid_uuid(video) {
        return;
    }
    let video = video.to_string();
    super::runtime().spawn(async move {
        let v = video.clone();
        let notes = tokio::task::spawn_blocking(move || {
            let db = Db::open(&paths::get().db).ok()?;
            // Video in the bin: no longer served, nothing to send.
            db.list().iter().find(|x| x.uuid == v && !x.recycled())?;
            Some((player_notes(db.notes_of(&v)), db.review_requests().into_iter().filter(|r| r.video == v).collect::<Vec<_>>()))
        })
        .await
        .ok()
        .flatten();
        let Some((notes, requests)) = notes else { return };
        for (id, conn) in conns {
            // Questions of a request addressed to other coaches: hidden.
            let notes = if hidden_requests(&requests, &id).is_empty() {
                notes.clone()
            } else {
                notes.iter().filter(|n| n.kind != crate::notes::NoteKind::Ask).cloned().collect()
            };
            let msg = encode(&LiveMsg::PlayerNotes { video: video.clone(), notes });
            tokio::spawn(async move {
                // A coach on 1.5 ignores this message.
                let send = async {
                    let mut s = conn.open_uni().await.ok()?;
                    s.write_all(&msg).await.ok()?;
                    s.finish().ok()
                };
                let _ = tokio::time::timeout(std::time::Duration::from_secs(10), send).await;
            });
        }
    });
}

/// Videos whose review request does not target the coach `peer`.
fn hidden_requests(requests: &[crate::notes::ReviewRequest], peer: &str) -> std::collections::HashSet<String> {
    requests.iter().filter(|r| !r.to.is_empty() && !r.to.iter().any(|t| t == peer)).map(|r| r.video.clone()).collect()
}

/// The player's notes (not the coaches'), capped.
fn player_notes(all: Vec<Note>) -> Vec<Note> {
    all.into_iter().filter(|n| n.author_id.is_empty()).take(super::MAX_PLAYER_NOTES).collect()
}

/// Watching together, player side.
async fn live(peer: &Arc<Peer>, m: LiveMsg) -> Vec<u8> {
    let h = host();
    match m {
        LiveMsg::Start { uuid } => {
            // Never interrupt a game with a prompt, whatever the playback setting.
            if h.in_game.load(Ordering::Relaxed) {
                return err_frame(IN_GAME);
            }
            if file_of(peer, &uuid).is_none() {
                return err_frame("Unknown video");
            }
            let name = h.sessions.lock().unwrap().get(&peer.id).map(|(_, n, _)| n.clone()).unwrap_or_else(|| "Coach".into());
            let (tx, rx) = oneshot::channel();
            h.live_pending.lock().unwrap().insert(peer.id.clone(), (peer.n, tx));
            notify(CoachEvent::LiveRequest { id: peer.id.clone(), name, uuid });
            // Wait for the player's click; no answer in time counts as a refusal.
            let yes = matches!(tokio::time::timeout(DECISION_TIMEOUT, rx).await, Ok(Ok(true)));
            if remove_if(&h.live_pending, &peer.id, |(n, _)| *n == peer.n) {
                notify(CoachEvent::RequestClosed { id: peer.id.clone() });
            }
            let reply = if yes {
                *h.live.lock().unwrap() = Some((peer.id.clone(), peer.n, peer.conn.clone()));
                LiveMsg::Accepted
            } else {
                LiveMsg::Refused { why: String::new() }
            };
            ok_frame(&encode(&reply))
        }
        LiveMsg::State { .. } | LiveMsg::Pointer { .. } | LiveMsg::Stop => {
            let mine = h.live.lock().unwrap().as_ref().is_some_and(|(id, n, _)| *id == peer.id && *n == peer.n);
            if !mine {
                return err_frame("No watch-together session in progress");
            }
            if m == LiveMsg::Stop {
                h.live.lock().unwrap().take();
            }
            notify(CoachEvent::Live { from: peer.id.clone(), m });
            ok_frame(b"")
        }
        // The coach annotates through `Annotate`; the rest only comes from the player.
        _ => err_frame("Unexpected message"),
    }
}

/// Cleans a coach's announced name, falling back to "Coach".
fn clean_name(s: &str) -> String {
    super::clean_name(s, "Coach")
}

/// Handles `Hello`: asks the player (unless the coach is already allowed)
/// and registers the session if accepted.
async fn hello(peer: &Arc<Peer>, name: String, mutual: bool) -> HelloReply {
    let me = host().name.lock().unwrap().clone();
    let id = peer.id.clone();
    // "Always accepted" coach: the name saved when accepted, never the one
    // announced on connection (otherwise it could pass itself off as another).
    let known = allowed_name(&id).await;
    let name = match known {
        Some(ref n) => clean_name(n),
        None => name,
    };
    let decision = if known.is_some() {
        Decision::Once
    } else {
        let (tx, rx) = oneshot::channel();
        {
            // A coach identity costs nothing: we cap the requests shown at
            // the same time (M2).
            let mut p = host().pending.lock().unwrap();
            if p.len() >= MAX_PENDING && !p.contains_key(&id) {
                close_after_reply(peer, 5, b"no answer");
                return HelloReply::NoAnswer;
            }
            p.insert(id.clone(), (peer.n, tx));
        }
        notify(CoachEvent::Request { id: id.clone(), name: name.clone(), mutual });
        match tokio::time::timeout(DECISION_TIMEOUT, rx).await {
            Ok(Ok(d)) => d,
            _ => {
                // Only when the request is still ours: a newer connection of the
                // same coach replaced it, and its prompt must stay on screen.
                if remove_if(&host().pending, &id, |(n, _)| *n == peer.n) {
                    notify(CoachEvent::RequestClosed { id: id.clone() });
                }
                // The coach asks again on a new connection ("Retry"): this one is done.
                close_after_reply(peer, 5, b"no answer");
                return HelloReply::NoAnswer;
            }
        }
    };
    match decision {
        Decision::Refuse => {
            close_after_reply(peer, 3, b"refused");
            HelloReply::Refused
        }
        d => {
            if d == Decision::Always {
                let (id, name) = (id.clone(), name.clone());
                let _ = tokio::task::spawn_blocking(move || Db::open(&paths::get().db).and_then(|db| db.allow_coach(&id, &name))).await;
            }
            if mutual {
                // Two-way sharing: remember the caller as a followed player so
                // they appear in our sidebar right away.
                let (id, name) = (id.clone(), name.clone());
                let _ = tokio::task::spawn_blocking(move || Db::open(&paths::get().db).and_then(|db| db.remember_peer(&id, &name))).await;
            }
            // Coach mode may have been switched off while the prompt was open.
            if !host().enabled.load(Ordering::Relaxed) {
                return HelloReply::Refused;
            }
            // A coach has one session: a newer connection replaces the older one.
            if let Some((_, _, old)) = host().sessions.lock().unwrap().insert(id.clone(), (peer.n, name, peer.conn.clone())) {
                old.close(2u32.into(), b"replaced");
            }
            // Checked again now that the session is visible: a `Revoke`, a switch-off
            // or the end of the connection during the awaits above would otherwise
            // leave a revoked coach with access, or a ghost session in the list.
            // Anything that happens from here on finds the session and removes it.
            let revoked = match known {
                Some(_) => allowed_name(&id).await.is_none(),
                None => false,
            };
            if revoked || peer.conn.close_reason().is_some() || !host().enabled.load(Ordering::Relaxed) {
                remove_if(&host().sessions, &id, |(n, ..)| *n == peer.n);
                notify(CoachEvent::SessionsChanged);
                close_after_reply(peer, 3, b"refused");
                return HelloReply::Refused;
            }
            peer.accepted.store(true, Ordering::Relaxed);
            notify(CoachEvent::SessionsChanged);
            HelloReply::Accepted { name: me }
        }
    }
}

/// Name saved for an "always accepted" coach, `None` if it is not (or no longer) allowed.
async fn allowed_name(id: &str) -> Option<String> {
    let id = id.to_string();
    tokio::task::spawn_blocking(move || Db::open(&paths::get().db).ok().and_then(|db| db.coaches_allowed().into_iter().find(|(i, _)| *i == id).map(|(_, n)| n)))
        .await
        .ok()
        .flatten()
}

/// Closes the connection a little after a final `Hello` reply, leaving the
/// reply time to reach the coach.
fn close_after_reply(peer: &Peer, code: u32, reason: &'static [u8]) {
    let conn = peer.conn.clone();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        conn.close(code.into(), reason);
    });
}

/// Is version `a.b.c` at least `min`?
fn at_least(version: &str, min: [u32; 3]) -> bool {
    let mut v = [0u32; 3];
    for (slot, part) in v.iter_mut().zip(version.trim().split('.')) {
        *slot = part.chars().take_while(|c| c.is_ascii_digit()).collect::<String>().parse().unwrap_or(0);
    }
    v >= min
}

/// Videos not in the bin, without their local path, and the game events that
/// concern them (from two hours before their start, to find the champion).
pub fn library() -> Library {
    let Ok(db) = Db::open(&paths::get().db) else { return Library::default() };
    let videos: Vec<VideoRow> = db
        .list()
        .into_iter()
        .filter(|v| !v.recycled())
        .map(|mut v| {
            // Local paths and the player's favorites are private.
            v.path = String::new();
            v.favorite = false;
            v
        })
        .collect();
    let ranges: Vec<(f64, f64)> = videos
        .iter()
        .filter_map(|v| v.start_ms.map(|s| (s - 2.0 * 3_600_000.0, s + v.duration * 1000.0)))
        .collect();
    let events: Vec<GameEvent> = db.all_events().into_iter().filter(|e| ranges.iter().any(|(a, b)| e.ts >= *a && e.ts <= *b)).collect();
    let served: std::collections::HashSet<&str> = videos.iter().map(|v| v.uuid.as_str()).collect();
    let annotations = db.all_annotations().into_iter().filter(|a| served.contains(a.video.as_str())).collect();
    let reviews = db.reviews().into_iter().filter(|r| served.contains(r.video.as_str())).collect();
    let notes = db.all_notes().into_iter().filter(|n| served.contains(n.video.as_str())).collect();
    let requests = db.review_requests().into_iter().filter(|r| served.contains(r.video.as_str())).collect();
    let snap_ranges: Vec<(f64, f64)> = videos
        .iter()
        .map(|v| {
            let start = v.start_ms.unwrap_or(v.created_ms - v.duration * 1000.0);
            let end = start + v.duration * 1000.0;
            (start - 120_000.0, end + 240_000.0)
        })
        .collect();
    let match_snapshots = db
        .match_snapshot_index()
        .into_iter()
        .filter(|(ts, _)| snap_ranges.iter().any(|(a, b)| *ts >= *a && *ts <= *b))
        .collect();
    let snap = crate::lcu::snapshot();
    let account = snap.me().and_then(|m| {
        let puuid = m.get("puuid").and_then(|v| v.as_str()).unwrap_or("").to_string();
        if puuid.is_empty() {
            return None;
        }
        let game_name = m
            .get("gameName")
            .or_else(|| m.get("displayName"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let tag_line = m.get("tagLine").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let profile_icon = m.get("profileIconId").and_then(|v| v.as_i64()).unwrap_or(0);
        Some(super::PeerAccount { puuid, game_name, tag_line, profile_icon })
    });
    let mut lp_history = Vec::new();
    if let Some(acc) = &account {
        let since = crate::db::now_ms() - 30.0 * 86_400_000.0;
        lp_history.extend(db.lp_entries(&acc.puuid, "RANKED_SOLO_5x5", since));
        lp_history.extend(db.lp_entries(&acc.puuid, "RANKED_FLEX_SR", since));
    }
    Library { videos, events, annotations, reviews, notes, requests, match_snapshots, account, lp_history }
}

/// File of a served video (known uuid, not in the bin), cached per
/// connection. The paths are remembered until the next change of the
/// library: a video moved to the bin is no longer readable, even if the coach
/// had already opened it.
fn file_of(peer: &Peer, uuid: &str) -> Option<PathBuf> {
    let gen = host().library_gen.load(Ordering::SeqCst);
    {
        let mut f = peer.files.lock().unwrap();
        if f.0 != gen {
            *f = (gen, HashMap::new());
        }
        if let Some(p) = f.1.get(uuid) {
            return Some(p.clone());
        }
    }
    // Database read: blocking, so we warn the runtime (only 2 threads)
    // so that it does not freeze the other connections (L7).
    let lookup = || {
        let db = Db::open(&paths::get().db).ok()?;
        db.list().into_iter().find(|v| v.uuid == uuid && !v.recycled()).map(|v| PathBuf::from(v.path))
    };
    // `block_in_place` panics on a current-thread runtime (unit tests).
    let multi = tokio::runtime::Handle::try_current().is_ok_and(|h| h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread);
    let p = if multi { tokio::task::block_in_place(lookup)? } else { lookup()? };
    let mut f = peer.files.lock().unwrap();
    // Do not cache a path looked up for a library version that is already stale.
    if f.0 == gen {
        f.1.insert(uuid.to_string(), p.clone());
    }
    Some(p)
}

/// The library changed: the connected coaches reload it, and no read goes
/// through a path remembered before any more.
pub fn library_changed() {
    let h = host();
    h.library_gen.fetch_add(1, Ordering::SeqCst);
    let conns: Vec<Connection> = h.sessions.lock().unwrap().values().map(|(_, _, c)| c.clone()).collect();
    if conns.is_empty() {
        return;
    }
    let msg = encode(&LiveMsg::LibraryChanged);
    super::runtime().spawn(async move {
        for conn in conns {
            let msg = msg.clone();
            tokio::spawn(async move {
                // A coach on 1.4 does not accept these streams: we do not insist.
                let send = async {
                    let mut s = conn.open_uni().await.ok()?;
                    s.write_all(&msg).await.ok()?;
                    s.finish().ok()
                };
                let _ = tokio::time::timeout(std::time::Duration::from_secs(10), send).await;
            });
        }
    });
}

/// Reads up to `len` bytes of `path` from `offset` (fewer at the end of the file).
fn read_at(path: &std::path::Path, offset: u64, len: usize) -> std::io::Result<Vec<u8>> {
    let mut f = std::fs::File::open(path)?;
    f.seek(SeekFrom::Start(offset))?;
    let mut buf = Vec::with_capacity(len);
    f.take(len as u64).read_to_end(&mut buf)?;
    Ok(buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A request addressed to some coaches is hidden from the others.
    #[test]
    fn requests_only_reach_their_coaches() {
        let r = |video: &str, to: &[&str]| crate::notes::ReviewRequest { video: video.into(), question: "?".into(), created_ms: 0.0, to: to.iter().map(|s| s.to_string()).collect() };
        let reqs = [r("all", &[]), r("lea", &["lea"]), r("max-lea", &["max", "lea"])];
        assert!(hidden_requests(&reqs, "lea").is_empty());
        assert_eq!(hidden_requests(&reqs, "max"), ["lea".to_string()].into_iter().collect());
        assert_eq!(hidden_requests(&reqs, "other").len(), 2);
    }

    /// Version comparison is numeric, per component.
    #[test]
    fn versions() {
        assert!(at_least("1.4.2", [1, 4, 2]));
        assert!(at_least("1.10.0", [1, 4, 2]));
        assert!(at_least("2.0", [1, 4, 2]));
        assert!(!at_least("1.4.1", [1, 4, 2]));
        assert!(!at_least("", [1, 4, 2]));
    }

    /// Reads return the requested range, truncated at the end of the file.
    #[test]
    fn reads_ranges_and_end_of_file() {
        let dir = std::env::temp_dir().join(format!("cl-host-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("v.bin");
        std::fs::write(&f, (0u8..=255).collect::<Vec<_>>()).unwrap();
        assert_eq!(read_at(&f, 10, 4).unwrap(), vec![10, 11, 12, 13]);
        assert_eq!(read_at(&f, 254, 10).unwrap(), vec![254, 255]);
        assert!(read_at(&f, 300, 10).unwrap().is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Only the player's own notes are pushed to coaches, up to the cap.
    #[test]
    fn only_player_notes_are_pushed() {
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
        let mut all = vec![n("p", ""), n("c", "coach")];
        all.extend((0..400).map(|i| n(&format!("x{i}"), "")));
        let out = player_notes(all);
        assert_eq!(out.len(), super::super::MAX_PLAYER_NOTES);
        assert!(out.iter().all(|x| x.author_id.is_empty()) && out[0].id == "p");
    }

    /// Announced names are trimmed, stripped of control characters and capped.
    #[test]
    fn names_are_cleaned() {
        assert_eq!(clean_name("  Max\u{0}\n  "), "Max");
        assert_eq!(clean_name(""), "Coach");
        assert_eq!(clean_name(&"x".repeat(100)).len(), 40);
    }
}
