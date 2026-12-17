//! Coach mode: a coach watches, from their own Lookout, the videos stored on
//! a player's PC, with no download and no storage server.
//!
//! Peer-to-peer connection with iroh (encrypted QUIC, ed25519 identities, NAT
//! traversal, n0's public relays as a last resort). The player is reachable
//! through their code (their public key); they must accept each new coach.
//!
//! Protocol (ALPN `capture-lite/coach/1`): one bidirectional stream per
//! request. The client writes a `Request` as JSON then closes its side; the
//! server answers with a status byte (0 = success, 1 = error + message)
//! followed by the payload (JSON or raw bytes).
//!
//! - `host`    : player side, serves the library read-only.
//! - `client`  : coach side, connects, lists, caches the thumbnails.
//! - `proxy`   : coach side, local HTTP server that turns the player's
//!   (FFmpeg) `Range` requests into remote reads, with a block cache.
//! - `offline` : coach side, on-disk copy of a player's library and queue of
//!   writes waiting for the next connection.
//! - `notice`  : small notices between contacts (review requests), on their
//!   own ALPN.
//!
//! This file holds what both sides share: the wire types, the network runtime
//! and endpoint, the PC's identity and its code, and the frame helpers.
//! Everything serialized here is read by other versions of the app: variant
//! and field names are part of the protocol and must not change.

pub mod client;
pub mod host;
pub mod notice;
pub mod offline;
pub mod proxy;

use crate::db::{GameEvent, VideoRow};
use crate::i18n::{tr, trf};
use crate::recorder::AppEvent;
use iroh::endpoint::presets;
use iroh::{Endpoint, EndpointId, SecretKey};
use serde::{Deserialize, Serialize};
use std::sync::mpsc::Sender;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

/// ALPN of the Coach protocol. Compatibility identifier (it predates the
/// rename to Lookout): never change it.
pub const ALPN: &[u8] = b"capture-lite/coach/1";
/// Maximum size of one read (and of the blocks in the coach-side cache).
pub const BLOCK: u64 = 1 << 20;
/// Largest request (in bytes) the player agrees to read from a stream.
const MAX_REQUEST: usize = 64 * 1024;
/// Largest library listing (in bytes) the coach agrees to receive.
const MAX_LIST: usize = 64 * 1024 * 1024;
/// Time the player is given to accept a request.
pub const DECISION_TIMEOUT: Duration = Duration::from_secs(120);

/// What a coach asks a player, one per stream. JSON with a `t` tag; the
/// variant and field names are the wire format.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(tag = "t")]
pub enum Request {
    /// First request of a connection: the coach introduces itself (display name
    /// and app version) and waits for the player's decision (`HelloReply`).
    Hello {
        name: String,
        version: String,
        /// Two-way sharing: the caller also allows this peer to view their videos.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        mutual: bool,
    },
    /// Asks for the whole library (`Library`).
    List,
    /// Asks for the JPEG thumbnail of a video.
    Thumb { uuid: String },
    /// Reads `len` bytes (at most `BLOCK`) of a video file from `offset`.
    Read { uuid: String, offset: u64, len: u32 },
    /// The coach draws on one of the player's videos (originally the only write allowed).
    Annotate { a: crate::annotate::Annotation },
    /// The coach removes one of its annotations.
    Unannotate { id: String },
    /// Watching together (1.5.0): message from the coach to the player.
    Live { m: LiveMsg },
    /// The coach marks its review of the video as done, or undoes that (1.5.2).
    /// `homework`: assignment for the next game (1.6.0, empty = none).
    Review {
        uuid: String,
        done: bool,
        #[serde(default)]
        homework: String,
    },
    /// The coach adds or edits one of its notes (1.6.0).
    Note { n: crate::notes::Note },
    /// The coach removes one of its notes (1.6.0).
    Unnote { id: String },
    /// The coach judges the homework of an earlier review: kept or not (1.6.0).
    HomeworkKept { uuid: String, kept: Option<bool> },
    /// Asks for the cached 10-player match JSON snapshot of a League game (2.25.2).
    MatchSnapshot { game_id: i64 },
}

/// Answer to `Request::MatchSnapshot`: the player's PUUID and raw Riot match JSON.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct MatchSnapshotReply {
    pub puuid: String,
    pub json: String,
}

/// Messages of a watch-together session. Coach → player: one `Live` request
/// per message. Player → coach: one unidirectional stream per message. Since
/// streams can arrive out of order, the state and the pointer carry a number.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(tag = "t")]
pub enum LiveMsg {
    /// Coach → player: offers to watch `uuid` together.
    Start { uuid: String },
    /// Player's answers to `Start`.
    Accepted,
    /// The player declined; `why` is an optional reason shown to the coach.
    Refused {
        #[serde(default)]
        why: String,
    },
    /// Playback: position, pause. `hb`: plain periodic reminder (not an action).
    State { seq: u64, uuid: String, at: f64, paused: bool, hb: bool },
    /// Pointer over the picture (relative coordinates), `None` when it leaves.
    Pointer { seq: u64, p: Option<[f32; 2]>, laser: bool },
    /// Player → coach: annotation added on the player's side.
    Annot { a: crate::annotate::Annotation },
    /// Player → coach: annotation removed on the player's side.
    Unannot { id: String },
    /// End of the watch-together session.
    Stop,
    /// Player → coach (1.6.0): note added or edited on the player's side.
    Note { n: crate::notes::Note },
    /// Player → coach (1.6.0): note removed on the player's side.
    Unnote { id: String },
    /// Player → coach (1.5.1): the library changed (video deleted, restored,
    /// added, renamed) and must be reloaded.
    LibraryChanged,
    /// Player → coach (1.6.0): all the player's notes on `video`, after a
    /// change on their side (they replace the ones the coach knows).
    PlayerNotes { video: String, notes: Vec<crate::notes::Note> },
}

/// The player's answer to `Request::Hello`.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(tag = "t")]
pub enum HelloReply {
    /// Access granted; `name` is the player's display name.
    Accepted { name: String },
    /// The player refused this coach.
    Refused,
    /// Nobody answered within `DECISION_TIMEOUT`.
    NoAnswer,
}

/// League account identity of a connected Lookout peer (sent with `Library` so
/// coaches/friends can open their Match History tab in one click).
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
#[serde(default)]
pub struct PeerAccount {
    pub puuid: String,
    pub game_name: String,
    pub tag_line: String,
    pub profile_icon: i64,
}

/// Library sent to the coach: videos (without local paths) and the game
/// events needed for their titles and highlights.
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct Library {
    /// The shared videos. `path` is blanked on receipt (see `sanitize`).
    pub videos: Vec<VideoRow>,
    /// Game events (kills, deaths…) of those videos.
    pub events: Vec<GameEvent>,
    /// Missing from a 1.3.0 player; unknown shapes are skipped.
    #[serde(default, deserialize_with = "crate::annotate::lenient_list")]
    pub annotations: Vec<crate::annotate::Annotation>,
    /// Reviews this coach has finished (missing before 1.5.2).
    #[serde(default)]
    pub reviews: Vec<crate::db::Review>,
    /// Notes by the player and by this coach on the shared videos (1.6.0).
    #[serde(default)]
    pub notes: Vec<crate::notes::Note>,
    /// Pending review requests (1.6.0).
    #[serde(default)]
    pub requests: Vec<crate::notes::ReviewRequest>,
    /// Index of cached League match snapshots `(ended_ms, game_id)` (2.25.2).
    #[serde(default)]
    pub match_snapshots: Vec<(f64, i64)>,
    /// Connected player's League account identity (2.28.0).
    #[serde(default)]
    pub account: Option<PeerAccount>,
    /// Recent LP history of the connected player (2.28.0).
    #[serde(default)]
    pub lp_history: Vec<crate::db::LpEntry>,
}

/// Maximum number of the player's notes sent per video (`LiveMsg::PlayerNotes`).
pub const MAX_PLAYER_NOTES: usize = 300;
/// Caps on a received library (the data may be hostile).
const MAX_LIB_NOTES: usize = 50_000;
/// Cap on the videos (and reviews) of a received library.
const MAX_LIB_VIDEOS: usize = 50_000;
/// Cap on the game events of a received library.
const MAX_LIB_EVENTS: usize = 200_000;
/// Cap on the annotations of a received library.
pub(crate) const MAX_LIB_ANNOTATIONS: usize = 50_000;
/// Cap on the review requests of a received library.
const MAX_LIB_REQUESTS: usize = 5_000;

/// Is this note, received from another PC, acceptable? (the author name is cleaned).
pub(crate) fn accept_note(n: &mut crate::notes::Note) -> bool {
    n.author = crate::notes::clean(&n.author, 40);
    crate::notes::validate(n).is_ok() && crate::notes::valid_uuid(&n.video) && n.created_ms.is_finite() && n.author_id.len() <= 64
}

impl Library {
    /// Coach side: drops what is invalid and caps the lists.
    pub(crate) fn sanitize(&mut self) {
        use crate::notes::{clean, valid_uuid};
        // The uuid is used as a file name in the coach's cache (thumbnails,
        // downloaded videos): never a "..\" nor a path (H1).
        self.videos.retain(|v| valid_uuid(&v.uuid) && v.created_ms.is_finite() && v.duration.is_finite());
        self.videos.truncate(MAX_LIB_VIDEOS);
        for v in &mut self.videos {
            v.path = String::new(); // replaced by the local player's address
            v.kind = clean(&v.kind, 16);
            v.name = v.name.as_deref().map(|n| clean(n, 120));
            v.game = v.game.as_deref().map(|g| clean(g, 60));
            v.size = v.size.max(0);
            v.recycled_ms = v.recycled_ms.filter(|x| x.is_finite());
            v.start_ms = v.start_ms.filter(|x| x.is_finite());
        }
        // Non-finite numbers would break sorting and timeline maths in the UI.
        self.events.retain(|e| e.ts.is_finite());
        self.events.truncate(MAX_LIB_EVENTS);
        for e in &mut self.events {
            e.kind = clean(&e.kind, 24);
            e.label = clean(&e.label, 80);
        }
        self.annotations.retain(|a| valid_uuid(&a.video));
        self.reviews.retain(|r| valid_uuid(&r.video) && r.done_ms.is_finite());
        self.reviews.truncate(MAX_LIB_VIDEOS);
        for r in &mut self.reviews {
            r.coach_name = clean(&r.coach_name, 40);
        }
        self.notes.retain_mut(accept_note);
        self.notes.truncate(MAX_LIB_NOTES);
        self.annotations.retain(|a| crate::annotate::validate(a).is_ok());
        self.annotations.truncate(MAX_LIB_ANNOTATIONS);
        for a in &mut self.annotations {
            a.author = clean_name(&a.author, "");
        }
        // A question that cleaning would alter is dropped rather than repaired.
        self.requests.retain(|r| {
            crate::notes::valid_uuid(&r.video) && r.question == crate::notes::clean(&r.question, crate::notes::MAX_QUESTION) && r.created_ms.is_finite()
        });
        self.requests.truncate(MAX_LIB_REQUESTS);
        for r in &mut self.reviews {
            r.homework = crate::notes::clean(&r.homework, crate::notes::MAX_QUESTION);
        }
        self.match_snapshots.retain(|(ts, _)| ts.is_finite());
        self.match_snapshots.truncate(MAX_LIB_VIDEOS);
        if let Some(a) = &mut self.account {
            a.puuid = clean(&a.puuid, 96);
            a.game_name = clean(&a.game_name, 48);
            a.tag_line = clean(&a.tag_line, 16);
            if a.puuid.is_empty() {
                self.account = None;
            }
        }
        self.lp_history.retain(|e| e.at_ms.is_finite() && !e.puuid.is_empty() && !e.queue.is_empty());
        self.lp_history.truncate(2_000);
        for e in &mut self.lp_history {
            e.puuid = clean(&e.puuid, 96);
            e.queue = clean(&e.queue, 32);
            e.tier = clean(&e.tier, 24);
            e.division = clean(&e.division, 8);
            e.champion = clean(&e.champion, 48);
        }
    }
}

/// Events sent to the UI.
#[derive(Debug, Clone)]
pub enum CoachEvent {
    /// Player side: an unknown coach asks for access.
    Request { id: String, name: String, mutual: bool },
    /// Player side: the request no longer waits for an answer (expired, coach gone).
    RequestClosed { id: String },
    /// Player side: a coach connected or disconnected.
    SessionsChanged,
    /// Coach side: the state of the connection to the player changed.
    RemoteChanged,
    /// Player side: a coach added (`by`) or removed an annotation.
    AnnotationsChanged { video: String, by: Option<String> },
    /// Player side: a coach marked (or unmarked) its review as done.
    ReviewChanged { video: String, by: String, done: bool },
    /// Player side: a coach offers to watch a video together.
    LiveRequest { id: String, name: String, uuid: String },
    /// Watching together: message from the other side (`from` = their identity).
    Live { from: String, m: LiveMsg },
    /// Notes of a video changed by the other side (1.6.0). Player side: `by` =
    /// name of the coach who added a note; coach side: the player's notes.
    NotesChanged { video: String, by: Option<String> },
    /// Player side: a coach judged the homework of a review (1.6.0).
    HomeworkJudged { video: String },
    /// Coach side: a followed player asks for a review (notice received).
    ReviewAsked { from: String, video: String, title: String, question: String },
}

/// Name announced by the other PC: one line, no control characters nor
/// text-direction overrides, 40 characters at most.
pub(crate) fn clean_name(s: &str, fallback: &str) -> String {
    let n = crate::notes::clean(&s.replace(['\n', '\r'], " "), 40);
    if n.is_empty() { fallback.into() } else { n }
}

/// Sends an event to the UI and asks it to repaint.
#[derive(Clone)]
pub struct Notify(pub Sender<AppEvent>);

impl Notify {
    /// Sends a Coach event to the UI thread.
    pub fn send(&self, ev: CoachEvent) {
        let _ = self.0.send(AppEvent::Coach(ev));
        // The UI only repaints on input, so it has to be woken to see the event.
        crate::window::repaint();
    }
    /// Sends any app event (errors, toasts…) to the UI thread.
    pub fn app(&self, ev: AppEvent) {
        let _ = self.0.send(ev);
        crate::window::repaint();
    }
}

// ---------------------------------------------------------------- Runtime + identity

/// The tokio runtime shared by all Coach networking (created on first use).
pub fn runtime() -> &'static tokio::runtime::Runtime {
    static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RT.get_or_init(|| {
        // Two workers are plenty: the traffic is a handful of streams.
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("coach-net")
            .enable_all()
            .build()
            .expect("network runtime")
    })
}

/// Identity of this PC, kept in memory: a single thread creates it on first
/// use (otherwise the displayed code and the endpoint could end up with two
/// different keys).
static KEY: Mutex<Option<SecretKey>> = Mutex::new(None);

/// Returns the PC's secret key, reading it from disk or creating it.
fn load_or_create_key() -> SecretKey {
    let mut slot = KEY.lock().unwrap();
    if let Some(k) = slot.as_ref() {
        return k.clone();
    }
    let path = &crate::paths::get().identity;
    // The file is exactly the 32 raw bytes of the ed25519 secret key.
    let key = std::fs::read(path)
        .ok()
        .and_then(|b| <[u8; 32]>::try_from(b.as_slice()).ok())
        .map(|arr| SecretKey::from_bytes(&arr))
        .unwrap_or_else(|| {
            // Unreadable file: set aside rather than overwritten.
            if path.exists() {
                let _ = std::fs::rename(path, path.with_extension("key.bad"));
            }
            let k = SecretKey::generate();
            // Atomic write (L9): a power cut never leaves a truncated key,
            // which would change the identity in the players' eyes.
            let tmp = path.with_extension("key.tmp");
            if std::fs::write(&tmp, k.to_bytes()).is_ok() {
                let _ = std::fs::rename(&tmp, path);
            }
            k
        });
    *slot = Some(key.clone());
    key
}

/// The app's single iroh endpoint, shared by the Coach and notice protocols.
static ENDPOINT: Mutex<Option<Endpoint>> = Mutex::new(None);

/// Network endpoint of the app (created when first needed). Must be called
/// from outside the runtime, because it blocks on it.
pub fn endpoint() -> Result<Endpoint, String> {
    let mut slot = ENDPOINT.lock().unwrap();
    if let Some(ep) = slot.as_ref() {
        return Ok(ep.clone());
    }
    let key = load_or_create_key();
    let ep = runtime()
        .block_on(Endpoint::builder(presets::N0).secret_key(key).alpns(vec![ALPN.to_vec(), notice::ALPN.to_vec()]).bind())
        .map_err(|e| trf("Network unavailable: {e}", &[("e", &e)]))?;
    // The same endpoint also receives: the accept loop dispatches by ALPN.
    runtime().spawn(host::accept_loop(ep.clone()));
    *slot = Some(ep.clone());
    Ok(ep)
}

/// Code to give to the coach (public identity, in base32).
pub fn my_code() -> String {
    encode_code(&load_or_create_key().public())
}

/// New identity: the old code and the granted accesses are no longer valid.
pub fn reset_identity() {
    // Close the endpoint first: it is bound to the old key.
    let old = ENDPOINT.lock().unwrap().take();
    if let Some(ep) = old {
        runtime().block_on(ep.close());
    }
    let _ = std::fs::remove_file(&crate::paths::get().identity);
    KEY.lock().unwrap().take();
    let _ = load_or_create_key();
    // The notice loop held the closed endpoint: restart it on a new one.
    notice::restart();
}

/// Base32 alphabet of the codes (RFC 4648, lowercase).
const B32: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";

/// Public key → 52 base32 characters (RFC 4648, lowercase, no padding).
pub fn encode_code(id: &EndpointId) -> String {
    let mut out = String::with_capacity(52);
    // Bit accumulator: bytes go in 8 bits at a time, characters come out 5 at a time.
    let (mut buf, mut bits) = (0u32, 0u32);
    for &b in id.as_bytes() {
        buf = (buf << 8) | b as u32;
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(B32[((buf >> bits) & 31) as usize] as char);
        }
    }
    // Leftover bits are padded with zeros on the right.
    if bits > 0 {
        out.push(B32[((buf << (5 - bits)) & 31) as usize] as char);
    }
    out
}

/// Code pasted by the user → identity (spaces, dashes and case are tolerated).
pub fn parse_code(code: &str) -> Option<EndpointId> {
    let clean: String = code.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>().to_ascii_lowercase();
    clean.parse::<EndpointId>().ok()
}

/// Identity as text: the same string as the code, used as key everywhere.
pub fn id_string(id: &EndpointId) -> String {
    encode_code(id)
}

// ---------------------------------------------------------------- Encoding

/// Serializes a wire message as JSON.
pub(crate) fn encode<T: Serialize>(v: &T) -> Vec<u8> {
    serde_json::to_vec(v).unwrap_or_default()
}

/// Parses a wire message.
///
/// The error text is French on purpose: it is sent back to the peer as an
/// error frame, and clients of every version recognise an outdated peer by
/// the prefix "Message illisible" ("unreadable message"). It is protocol
/// data, not UI text.
pub(crate) fn decode<T: for<'a> Deserialize<'a>>(b: &[u8]) -> Result<T, String> {
    serde_json::from_slice(b).map_err(|e| format!("Message illisible : {e}"))
}

/// Reply: status byte then payload.
pub(crate) fn ok_frame(payload: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(payload.len() + 1);
    v.push(0);
    v.extend_from_slice(payload);
    v
}

/// Error reply: status byte 1 then the message as UTF-8.
pub(crate) fn err_frame(msg: &str) -> Vec<u8> {
    let mut v = vec![1];
    v.extend_from_slice(msg.as_bytes());
    v
}

/// Longest error message accepted from the other PC.
const MAX_PEER_ERROR: usize = 300;

/// Error text written by the other PC, made safe to show: it reaches toasts
/// and status lines, so a hostile peer must not be able to fill the screen,
/// break lines or reorder text with direction overrides to fake an app message.
pub(crate) fn clean_peer_error(s: &str) -> String {
    crate::notes::clean(&s.replace(['\n', '\r'], " "), MAX_PEER_ERROR)
}

/// Splits a reply into its payload, or the error message the peer sent.
pub(crate) fn split_frame(mut v: Vec<u8>) -> Result<Vec<u8>, String> {
    match v.first() {
        Some(0) => {
            v.remove(0);
            Ok(v)
        }
        Some(1) => Err(clean_peer_error(&String::from_utf8_lossy(&v[1..]))),
        _ => Err(tr("Empty reply").into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A code parses back to the identity it encodes, whatever its case or spacing.
    #[test]
    fn codes_round_trip() {
        let id = SecretKey::generate().public();
        let code = encode_code(&id);
        assert_eq!(code.len(), 52);
        assert_eq!(parse_code(&code), Some(id));
        assert_eq!(parse_code(&format!("  {}  ", code.to_uppercase())), Some(id));
        assert_eq!(parse_code("not a code"), None);
    }

    /// Every request shape survives the encode/decode round trip.
    #[test]
    fn requests_round_trip() {
        for r in [
            Request::Hello { name: "Coach".into(), version: "1.3.0".into(), mutual: false },
            Request::Hello { name: "Coach".into(), version: "2.19.0".into(), mutual: true },
            Request::List,
            Request::Thumb { uuid: "u".into() },
            Request::Read { uuid: "u".into(), offset: 42, len: 1024 },
            Request::Unannotate { id: "a".into() },
            Request::Live { m: LiveMsg::State { seq: 3, uuid: "u".into(), at: 12.5, paused: true, hb: false } },
            Request::Live { m: LiveMsg::Pointer { seq: 4, p: Some([0.5, 0.25]), laser: true } },
            Request::Live { m: LiveMsg::Refused { why: String::new() } },
            Request::Review { uuid: "u".into(), done: true, homework: "Ward before 3:00".into() },
            Request::Unnote { id: "n".into() },
            Request::HomeworkKept { uuid: "u".into(), kept: Some(false) },
            Request::Live { m: LiveMsg::PlayerNotes { video: "u".into(), notes: vec![] } },
        ] {
            assert_eq!(decode::<Request>(&encode(&r)).unwrap(), r);
        }
    }

    /// A valid note whose author name needs cleaning.
    fn note(id: &str, text: &str) -> crate::notes::Note {
        crate::notes::Note {
            id: id.into(),
            video: "v".into(),
            t: 1.0,
            author: "  Coach\u{0}  ".into(),
            author_id: String::new(),
            kind: crate::notes::NoteKind::Note,
            tag: String::new(),
            text: text.into(),
            created_ms: 0.0,
        }
    }

    /// Messages from older versions still parse, and newer ones fail cleanly.
    #[test]
    fn old_versions_stay_compatible() {
        // Coach 1.5.x: `Review` without homework.
        let r: Request = decode(br#"{"t":"Review","uuid":"u","done":true}"#).unwrap();
        assert_eq!(r, Request::Review { uuid: "u".into(), done: true, homework: String::new() });
        // Player 1.5.x: library without notes nor requests.
        let l: Library = decode(br#"{"videos":[],"events":[]}"#).unwrap();
        assert!(l.notes.is_empty() && l.requests.is_empty());
        // A 1.5.x does not understand the new requests: "Message illisible"
        // (French kept on purpose: this prefix is matched by clients, see `decode`).
        #[derive(Deserialize)]
        #[serde(tag = "t")]
        #[allow(dead_code)]
        enum Old {
            List,
        }
        let e = decode::<Old>(&encode(&Request::Unnote { id: "n".into() })).err().unwrap();
        assert!(e.starts_with("Message illisible"));
    }

    /// Invalid notes and requests are dropped, and the lists are capped.
    #[test]
    fn libraries_are_sanitized() {
        let mut l = Library {
            notes: vec![note("ok", "good"), note("../x", "path"), note("empty", ""), crate::notes::Note { t: f64::INFINITY, ..note("inf", "x") }],
            requests: vec![
                crate::notes::ReviewRequest { video: "v".into(), question: "Why?".into(), created_ms: 0.0, to: vec![] },
                crate::notes::ReviewRequest { video: "..".into(), question: "x".into(), created_ms: 0.0, to: vec![] },
                crate::notes::ReviewRequest { video: "v".into(), question: "a\u{202e}b".into(), created_ms: 0.0, to: vec![] },
            ],
            ..Default::default()
        };
        l.notes.extend((0..MAX_LIB_NOTES + 5).map(|i| note(&format!("n{i}"), "x")));
        l.sanitize();
        assert_eq!(l.notes[0].id, "ok");
        assert_eq!(l.notes[0].author, "Coach");
        assert_eq!(l.notes.len(), MAX_LIB_NOTES);
        assert!(!l.notes.iter().any(|n| n.id == "../x" || n.id == "empty" || n.id == "inf"));
        assert_eq!(l.requests.len(), 1);
    }

    /// Status byte framing: success, error and empty replies.
    #[test]
    fn frames() {
        assert_eq!(split_frame(ok_frame(b"abc")).unwrap(), b"abc");
        assert_eq!(split_frame(err_frame("no")).unwrap_err(), "no");
        assert!(split_frame(vec![]).is_err());
    }

    /// Error text from the other PC is one clean, bounded line, and the texts
    /// matched by string still match after cleaning.
    #[test]
    fn peer_errors_are_cleaned() {
        let e = split_frame(err_frame("Update\u{202e}gnorw\nnow")).unwrap_err();
        assert_eq!(e, "Updategnorw now");
        assert_eq!(split_frame(err_frame(&"x".repeat(5000))).unwrap_err().chars().count(), MAX_PEER_ERROR);
        assert_eq!(split_frame(err_frame(host::IN_GAME)).unwrap_err(), host::IN_GAME);
        let unreadable = decode::<Request>(b"{}").unwrap_err();
        assert!(split_frame(err_frame(&unreadable)).unwrap_err().starts_with("Message illisible"));
    }

    /// Ids that could escape the cache folder are dropped; paths are blanked.
    #[test]
    fn sanitize_drops_unsafe_video_ids() {
        let v = |u: &str| crate::db::VideoRow {
            uuid: u.into(),
            kind: "recording".into(),
            created_ms: 0.0,
            duration: 1.0,
            path: "C:\\Windows\\x.mp4".into(),
            size: -5,
            name: Some("a\u{202e}b".into()),
            game: None,
            favorite: false,
            recycled_ms: None,
            start_ms: None,
        };
        let mut l = Library { videos: vec![v("ok-1"), v("..\\..\\x"), v("a/b")], ..Default::default() };
        l.sanitize();
        assert_eq!(l.videos.len(), 1);
        assert_eq!(l.videos[0].path, "");
        assert_eq!(l.videos[0].size, 0);
        assert_eq!(l.videos[0].name.as_deref(), Some("ab"));
    }
}
