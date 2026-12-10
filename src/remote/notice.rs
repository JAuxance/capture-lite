//! Notices between a player and their coaches, with no server: each notice
//! goes straight from one Lookout to the other (same encrypted connection as
//! Coach mode, separate protocol). Today there is one kind, the "review
//! request", so the coach is told without having to open the player's library.
//!
//! Only contacts already linked through Coach mode (accepted coaches, followed
//! players) can send each other notices. A notice for someone whose Lookout is
//! closed waits here, in the local database, and leaves as soon as they become
//! reachable (retried every minute while Lookout is open).
//!
//! Protocol (ALPN `lookout/notice/1`): the sender opens a bidirectional
//! stream, writes a `Batch` as JSON and closes its side; the recipient answers
//! with one frame (0 = received, 1 = refused + reason).
//!
//! Incoming connections are routed here by the shared endpoint in
//! `remote::mod`; received notices reach the UI as `CoachEvent`s.

use super::{decode, encode, err_frame, id_string, ok_frame, parse_code, runtime, split_frame, CoachEvent, Notify};
use crate::db::{Db, OutNotice};
use crate::paths;
use iroh::endpoint::Connection;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

/// ALPN of the notice protocol. Wire identifier: never change it.
pub const ALPN: &[u8] = b"lookout/notice/1";
/// Maximum length of a video title inside a notice.
const MAX_TITLE: usize = 200;
/// Maximum number of notices per send.
const MAX_BATCH: usize = 100;
/// Largest batch (in bytes) a recipient agrees to read from one stream.
const MAX_FRAME: usize = 1 << 20;
/// Delay between two attempts at delivering the pending notices.
const RETRY: Duration = Duration::from_secs(60);
/// How long to wait for a peer before deciding it is offline for now.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// Content of a notice. Serialized as JSON with a `t` tag: wire format.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "t", rename_all = "lowercase")]
pub enum Notice {
    /// Player → coach: new review request.
    // `video` is the video id (a UUID, never a path), `title` its display
    // title and `question` what the player asks about it.
    Review { video: String, title: String, question: String },
}

/// One queued notice as it travels on the wire.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
struct WireMsg {
    /// Unique id of the notice (UUID), used by the sender to mark it delivered.
    id: String,
    /// The `Notice`, as JSON. Kept as an opaque string so an older Lookout can
    /// still acknowledge a notice kind it does not know.
    body: String,
    /// When the notice was created, in milliseconds since the Unix epoch.
    created_ms: f64,
}

/// What a sender writes on a stream: up to `MAX_BATCH` notices for one peer.
#[derive(Serialize, Deserialize, Debug, PartialEq)]
struct Batch {
    /// The notices, oldest first.
    msgs: Vec<WireMsg>,
}

/// Channel to the UI, set once by `start`. `None` until then: notices that
/// arrive earlier are acknowledged but not shown.
static NOTIFY: Mutex<Option<Notify>> = Mutex::new(None);
/// True once the endpoint and the outbox loop have been launched.
static RUNNING: AtomicBool = AtomicBool::new(false);
/// Number of the current outbox loop: `restart` bumps it so the loop bound
/// to a closed endpoint stops.
static OUTBOX_GEN: AtomicU64 = AtomicU64::new(0);

/// Signal that wakes the outbox loop before its next scheduled retry.
fn kick_signal() -> &'static tokio::sync::Notify {
    static K: OnceLock<tokio::sync::Notify> = OnceLock::new();
    K.get_or_init(tokio::sync::Notify::new)
}

/// Called when the app opens: starts receiving and sending pending notices,
/// but only if there is at least one contact (otherwise nothing is opened on
/// the network).
pub fn start(n: Notify, has_contacts: bool) {
    *NOTIFY.lock().unwrap() = Some(n);
    if has_contacts {
        ensure_running();
    }
}

/// Starts the endpoint (receiving) and the sending loop, only once.
pub fn ensure_running() {
    // Already running: a second call just asks for an immediate retry.
    if RUNNING.swap(true, Ordering::SeqCst) {
        kick();
        return;
    }
    let gen = OUTBOX_GEN.load(Ordering::SeqCst);
    // Opening the endpoint blocks (network binding), so it gets its own thread
    // instead of stalling the caller, which is usually the UI.
    std::thread::spawn(move || match super::endpoint() {
        Ok(ep) => {
            runtime().spawn(outbox(ep, gen));
        }
        // Clear the flag so a later call can try again.
        Err(_) => RUNNING.store(false, Ordering::SeqCst),
    });
}

/// The endpoint was replaced (new identity, see `remote::reset_identity`):
/// the outbox loop bound to the old, closed one stops, and if notices were
/// running they start again on a new endpoint, which also receives them
/// (whether Coach mode is on or not).
pub(super) fn restart() {
    if !RUNNING.swap(false, Ordering::SeqCst) {
        return;
    }
    OUTBOX_GEN.fetch_add(1, Ordering::SeqCst);
    // Wake the old loop so it sees it is outdated (without leaving a permit
    // that the new loop would consume).
    kick_signal().notify_waiters();
    ensure_running();
}

/// Retries the pending notices right away.
pub fn kick() {
    kick_signal().notify_one();
}

/// Sends a notice to `peer`: stored here, delivered as soon as possible.
/// Fails if `peer` is not a known contact.
pub fn send(db: &Db, peer: &str, notice: &Notice) -> Result<(), String> {
    if !db.contacts().iter().any(|(id, _)| id == peer) {
        return Err("Unknown contact".into());
    }
    // Queue first, deliver later: the peer may well be offline right now.
    let body = serde_json::to_string(notice).map_err(|e| e.to_string())?;
    let n = OutNotice { id: crate::notes::new_id(), peer: peer.to_string(), body, created_ms: crate::db::now_ms() };
    db.queue_notice(&n).map_err(|e| e.to_string())?;
    ensure_running();
    kick();
    Ok(())
}

/// Sending loop: delivers everything pending, then sleeps until someone
/// calls `kick` or the retry delay elapses. Stops when `restart` replaces it.
async fn outbox(ep: iroh::Endpoint, gen: u64) {
    let current = || OUTBOX_GEN.load(Ordering::SeqCst) == gen;
    while current() {
        deliver_all(&ep).await;
        // Checked again before waiting, so an outdated loop never takes a kick
        // meant for its replacement.
        if !current() {
            return;
        }
        tokio::select! {
            _ = kick_signal().notified() => {}
            _ = tokio::time::sleep(RETRY) => {}
        }
    }
}

/// Sends the pending notices, one delivery per contact, in parallel.
async fn deliver_all(ep: &iroh::Endpoint) {
    // SQLite access is blocking, so it is kept off the async worker threads.
    let pending = tokio::task::spawn_blocking(|| Db::open(&paths::get().db).map(|db| db.pending_notices()).unwrap_or_default())
        .await
        .unwrap_or_default();
    let mut by_peer: BTreeMap<String, Vec<OutNotice>> = BTreeMap::new();
    for m in pending {
        by_peer.entry(m.peer.clone()).or_default().push(m);
    }
    let mut tasks = Vec::new();
    for (peer, msgs) in by_peer {
        let ep = ep.clone();
        tasks.push(tokio::spawn(async move {
            // Within one peer the batches go in order; stop at the first failure
            // so nothing is delivered out of order.
            for chunk in msgs.chunks(MAX_BATCH) {
                let batch = Batch { msgs: chunk.iter().map(|m| WireMsg { id: m.id.clone(), body: m.body.clone(), created_ms: m.created_ms }).collect() };
                if deliver(&ep, &peer, &batch).await.is_err() {
                    return; // reachable later
                }
                // Only notices the peer acknowledged are marked as delivered.
                let ids: Vec<String> = chunk.iter().map(|m| m.id.clone()).collect();
                let _ = tokio::task::spawn_blocking(move || Db::open(&paths::get().db).and_then(|db| db.mark_delivered(&ids))).await;
            }
        }));
    }
    for t in tasks {
        let _ = t.await;
    }
}

/// Delivers one batch to `peer`. `Ok` means the peer acknowledged it.
async fn deliver(ep: &iroh::Endpoint, peer: &str, batch: &Batch) -> Result<(), String> {
    let id = parse_code(peer).ok_or("Invalid identity")?;
    let conn = tokio::time::timeout(CONNECT_TIMEOUT, ep.connect(id, ALPN))
        .await
        .map_err(|_| "unreachable".to_string())?
        .map_err(|e| e.to_string())?;
    let exchange = async {
        let (mut send, mut recv) = conn.open_bi().await.map_err(|e| e.to_string())?;
        send.write_all(&encode(batch)).await.map_err(|e| e.to_string())?;
        send.finish().map_err(|e| e.to_string())?;
        // The reply is a single small frame: status byte plus an optional reason.
        let reply = recv.read_to_end(4096).await.map_err(|e| e.to_string())?;
        split_frame(reply).map(|_| ())
    };
    let r = tokio::time::timeout(Duration::from_secs(20), exchange).await.map_err(|_| "timed out".to_string()).and_then(|r| r);
    conn.close(0u32.into(), b"bye");
    r
}

/// Is this received notice acceptable? Returns the event to forward to the UI.
/// Everything that comes from the other PC is checked and cleaned.
fn accept(from: &str, w: &WireMsg) -> Option<CoachEvent> {
    if !crate::notes::valid_uuid(&w.id) {
        return None;
    }
    match serde_json::from_str::<Notice>(&w.body).ok()? {
        Notice::Review { video, title, question } => {
            // The video must be named by id: a path here could be used to make
            // the UI point at arbitrary files.
            if !crate::notes::valid_uuid(&video) {
                return None;
            }
            let title = crate::notes::clean(&title, MAX_TITLE);
            let question = crate::notes::clean(&question, crate::notes::MAX_QUESTION);
            Some(CoachEvent::ReviewAsked { from: from.to_string(), video, title, question })
        }
    }
}

/// Recipient side: one incoming connection.
pub(super) async fn serve(conn: Connection) {
    let from = id_string(&conn.remote_id());
    let f = from.clone();
    // Notices are only accepted from known contacts; strangers are dropped
    // before anything is read from them.
    let known = tokio::task::spawn_blocking(move || Db::open(&paths::get().db).map(|db| db.contacts().iter().any(|(id, _)| *id == f)).unwrap_or(false))
        .await
        .unwrap_or(false);
    if !known {
        conn.close(3u32.into(), b"unknown");
        return;
    }
    // A few sends per connection at most.
    for _ in 0..4 {
        let Ok(Ok((mut send, mut recv))) = tokio::time::timeout(Duration::from_secs(30), conn.accept_bi()).await else { break };
        let reply = match recv.read_to_end(MAX_FRAME).await {
            Ok(bytes) => match decode::<Batch>(&bytes) {
                Ok(batch) => {
                    // An unreadable notice (newer version) is ignored but still
                    // acknowledged: the sender will not resend it forever.
                    if let Some(n) = NOTIFY.lock().unwrap().as_ref() {
                        for ev in batch.msgs.iter().take(MAX_BATCH).filter_map(|w| accept(&from, w)) {
                            n.send(ev);
                        }
                    }
                    ok_frame(b"")
                }
                Err(e) => err_frame(&e),
            },
            // Stream cut short or oversized: give up on this connection.
            Err(_) => break,
        };
        let _ = send.write_all(&reply).await;
        let _ = send.finish();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds a wire message with a valid-looking id around `body`.
    fn wire(body: &str) -> WireMsg {
        WireMsg { id: "abc-1".into(), body: body.into(), created_ms: 1.0 }
    }

    /// Notices from the network are validated and their text cleaned.
    #[test]
    fn incoming_notices_are_checked() {
        let n = Notice::Review { video: "v-1".into(), title: " My game \u{202e}".into(), question: "Why?\u{7}".into() };
        let ev = accept("player", &wire(&serde_json::to_string(&n).unwrap())).unwrap();
        match ev {
            CoachEvent::ReviewAsked { from, video, title, question } => {
                assert_eq!((from.as_str(), video.as_str(), title.as_str(), question.as_str()), ("player", "v-1", "My game", "Why?"));
            }
            _ => panic!("unexpected event"),
        }
        // Video named by a path, invalid id, free text from the old messaging, unknown kind: all refused.
        assert!(accept("player", &wire(r#"{"t":"review","video":"../x","title":"","question":""}"#)).is_none());
        assert!(accept("player", &WireMsg { id: "../x".into(), ..wire(r#"{"t":"review","video":"v","title":"","question":""}"#) }).is_none());
        assert!(accept("player", &wire("Hello")).is_none());
        assert!(accept("player", &wire(r#"{"t":"unknown"}"#)).is_none());
    }

    /// A batch survives the encode/decode round trip unchanged.
    #[test]
    fn batch_round_trip() {
        let b = Batch { msgs: vec![wire(r#"{"t":"review"}"#)] };
        assert_eq!(decode::<Batch>(&encode(&b)).unwrap(), b);
    }
}
