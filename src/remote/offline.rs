//! Offline coach: videos downloaded ahead of time, library kept in cache and
//! queue of the writes (notes, annotations, reviews) made with no
//! connection. (Scope of the "Offline coach" agent.)
//!
//! On disk, per followed player (`remote_cache/<id16>/`):
//! - `<uuid>.jpg`: thumbnails (written by `client`);
//! - `library.json`: last library received (offline mode);
//! - `queue.json`: writes waiting for the reconnection;
//! - `state.json`: videos picked, already downloaded, automatic pickup;
//! - `videos/<uuid>.mp4` (+ `.part` while downloading, resumable).
//!
//! Everything that comes from the player is hostile: a uuid only becomes a
//! file name after `notes::valid_uuid`, sizes are bounded and checked.
//!
//! The module is a process-wide manager (`Mgr`) used by `client` (library
//! snapshots, write queue), by `proxy` (it serves the files downloaded here)
//! and by the UI (progress, disk usage, per-video actions). The file and
//! field names above are an on-disk format: they must not change.

use super::client::Session;
use super::{encode, split_frame, Library, Request, BLOCK, MAX_LIST};
use crate::notes::valid_uuid;
use crate::i18n::{tr, trf};
use crate::recorder::AppEvent;
use iroh::endpoint::Connection;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Maximum number of pending writes per player.
const MAX_QUEUE: usize = 500;
/// Maximum number of videos a coach can pick by hand per player.
const MAX_PINNED: usize = 500;
/// Maximum number of "already downloaded" uuids remembered per player.
const MAX_FETCHED: usize = 5000;
/// Largest credible size of a video (beyond it: ignored).
const MAX_VIDEO: u64 = 64 << 30;
/// Automatic download: only videos from the last 30 days.
const AUTO_WINDOW_MS: f64 = 30.0 * 86_400_000.0;
/// Player in a game (reads suspended): retried after this delay.
const IN_GAME_RETRY: Duration = Duration::from_secs(60);
/// Maximum duration of one request of the downloader or of the queue.
const CALL_TIMEOUT: Duration = Duration::from_secs(60);

// ---------------------------------------------------------------- Paths

/// Name of a player's folder (first 16 characters of their identity, like
/// `Session::thumb_dir`). `None` if the identity is not a valid code.
fn key(peer: &str) -> Option<String> {
    (!peer.is_empty() && peer.chars().all(|c| c.is_ascii_alphanumeric())).then(|| peer[..16.min(peer.len())].to_string())
}

/// Root of the cache of all followed players.
fn root() -> &'static Path {
    &crate::paths::get().remote_cache
}

/// Folder of the player whose key is `k`.
fn dir_of(k: &str) -> PathBuf {
    root().join(k)
}

/// Folder of a player's downloaded videos (served by the local proxy).
pub fn videos_dir(peer: &str) -> Option<PathBuf> {
    key(peer).map(|k| dir_of(&k).join("videos"))
}

/// File name of a complete download.
fn final_name(uuid: &str) -> String {
    format!("{uuid}.mp4")
}

/// File name of a download in progress.
fn part_name(uuid: &str) -> String {
    format!("{uuid}.mp4.part")
}

// ---------------------------------------------------------------- Global state

/// Per-player state saved in `state.json`. Field names are the file format.
#[derive(Serialize, Deserialize, Clone, Debug)]
struct PeerState {
    /// Videos requested by hand by the coach (priority 2).
    #[serde(default)]
    pinned: Vec<String>,
    /// Videos already downloaded once: never fetched again automatically.
    #[serde(default)]
    fetched: Vec<String>,
    /// When the last library was received (ms since the Unix epoch).
    #[serde(default)]
    last_seen_ms: f64,
    /// Automatic pickup allowed: the last connection did not need the
    /// player's approval.
    #[serde(default = "yes")]
    auto: bool,
}

/// Serde default for `PeerState::auto` (files written before the field existed).
fn yes() -> bool {
    true
}

impl Default for PeerState {
    fn default() -> Self {
        Self { pinned: vec![], fetched: vec![], last_seen_ms: 0.0, auto: true }
    }
}

/// Downloads of one player.
#[derive(Clone, Debug, Default)]
pub struct Job {
    /// Video being downloaded.
    pub uuid: Option<String>,
    /// Bytes of that video already on disk.
    pub done: u64,
    /// Size of that video, in bytes.
    pub total: u64,
    /// Reason for a pause (player in a game, not enough space).
    pub paused: Option<String>,
    /// Busy (library received, plan in progress or downloading).
    running: bool,
    /// A download task is alive.
    task: bool,
}

/// Process-wide state of the offline cache.
#[derive(Default)]
struct Mgr {
    /// Setting: download new games automatically.
    auto: AtomicBool,
    /// Setting: maximum disk space for the video cache, in bytes.
    cap: AtomicU64,
    /// Video open in the video player: (player's key, uuid).
    playing: Mutex<Option<(String, String)>>,
    /// Download state per player key.
    jobs: Mutex<HashMap<String, Job>>,
    /// Re-plan at the next block (video picked, settings changed).
    replan: AtomicBool,
    /// Per-player `state.json`, loaded on first use.
    states: Mutex<HashMap<String, PeerState>>,
    /// Per-player pending writes (`queue.json`), loaded on first use.
    queues: Mutex<HashMap<String, Vec<Request>>>,
    /// Players whose queue is being sent right now (one flush at a time).
    flushing: Mutex<HashSet<String>>,
    /// Per player, the queue entry `flush` is sending right now (always the
    /// head of the queue). Only touched with the `queues` lock held.
    sending: Mutex<HashMap<String, Request>>,
    /// Per-player `library.json`, loaded on first use (`None`: no file).
    libs: Mutex<HashMap<String, Option<Arc<Library>>>>,
    /// Complete videos: key → uuid → size. `None`: disk not read yet.
    have: Mutex<Option<HashMap<String, HashMap<String, u64>>>>,
    /// Bytes used (complete files + `.part`).
    used: AtomicU64,
    /// Change counter the UI polls (see `version`).
    version: AtomicU64,
    /// When each player's library was last received during this run.
    loaded: Mutex<HashMap<String, Instant>>,
    /// Number of followed players.
    peers: AtomicUsize,
    /// Serializes the writes of the state and queue files.
    io: Mutex<()>,
}

/// The single `Mgr`, created on first use with the default settings
/// (automatic download on, 20 GB).
fn mgr() -> &'static Mgr {
    static M: OnceLock<Mgr> = OnceLock::new();
    M.get_or_init(|| {
        let m = Mgr::default();
        m.auto.store(true, Ordering::Relaxed);
        m.cap.store(20_000_000_000, Ordering::Relaxed);
        m
    })
}

/// Marks a visible change and asks the UI to repaint.
fn bump() {
    mgr().version.fetch_add(1, Ordering::Relaxed);
    crate::window::repaint();
}

/// Changes on every visible modification (download, library, queue).
pub fn version() -> u64 {
    mgr().version.load(Ordering::Relaxed)
}

/// Settings: automatic download, maximum space (GB).
pub fn configure(auto: bool, cap_gb: f32) {
    let m = mgr();
    let cap = (cap_gb.clamp(1.0, 2000.0) as f64 * 1e9) as u64;
    let old_cap = m.cap.swap(cap, Ordering::Relaxed);
    let old_auto = m.auto.swap(auto, Ordering::Relaxed);
    // A smaller cap may require deleting files: done off the UI thread.
    if cap < old_cap {
        std::thread::spawn(enforce_cap);
    }
    if cap != old_cap || auto != old_auto {
        m.replan.store(true, Ordering::Relaxed);
    }
}

/// Maximum space (bytes).
pub fn cap_bytes() -> u64 {
    mgr().cap.load(Ordering::Relaxed)
}

/// Number of followed players (the settings only show for a coach).
pub fn set_peer_count(n: usize) {
    mgr().peers.store(n, Ordering::Relaxed);
}

/// Number of followed players.
pub fn peer_count() -> usize {
    mgr().peers.load(Ordering::Relaxed)
}

/// Video open in the video player: never evicted, and this player's
/// downloads leave it the bandwidth as long as it is read over the network.
pub fn set_playing(peer_uuid: Option<(&str, &str)>) {
    let new = peer_uuid.and_then(|(p, u)| key(p).map(|k| (k, u.to_string())));
    let mut cur = mgr().playing.lock().unwrap();
    if *cur != new {
        *cur = new;
    }
}

// ---------------------------------------------------------------- State files

/// Reads a JSON file, refusing anything larger than `max` bytes.
fn read_json<T: for<'a> Deserialize<'a>>(path: &Path, max: u64) -> Option<T> {
    let meta = std::fs::metadata(path).ok()?;
    if meta.len() > max {
        return None;
    }
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

/// Atomic write (temporary file then rename).
fn write_json<T: Serialize>(path: &Path, v: &T) -> std::io::Result<()> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, encode(v))?;
    std::fs::rename(&tmp, path)
}

/// Runs `f` on the state of player `k`, loading it from disk the first time.
fn with_state<R>(k: &str, f: impl FnOnce(&mut PeerState) -> R) -> R {
    let m = mgr();
    let mut states = m.states.lock().unwrap();
    let st = states.entry(k.to_string()).or_insert_with(|| {
        let mut s: PeerState = read_json(&dir_of(k).join("state.json"), 4 << 20).unwrap_or_default();
        // The file may have been edited or corrupted: uuids are re-checked
        // before they are ever used as file names.
        s.pinned.retain(|u| valid_uuid(u));
        s.pinned.truncate(MAX_PINNED);
        s.fetched.retain(|u| valid_uuid(u));
        s
    });
    f(st)
}

/// Writes the state of player `k` to disk.
fn save_state(k: &str) {
    let st = with_state(k, |s| s.clone());
    let _g = mgr().io.lock().unwrap();
    let _ = write_json(&dir_of(k).join("state.json"), &st);
}

/// Changes the state of player `k`, saves it and refreshes the UI.
fn update_state(k: &str, f: impl FnOnce(&mut PeerState)) {
    with_state(k, f);
    save_state(k);
    bump();
}

// ---------------------------------------------------------------- Offline library

/// Last library received from this player (raw, without the queue).
pub fn library(peer: &str) -> Option<Arc<Library>> {
    let k = key(peer)?;
    let m = mgr();
    if let Some(l) = m.libs.lock().unwrap().get(&k) {
        return l.clone();
    }
    let lib = read_json::<Library>(&dir_of(&k).join("library.json"), MAX_LIST as u64).map(|mut l| {
        sanitize(&mut l);
        Arc::new(l)
    });
    m.libs.lock().unwrap().insert(k, lib.clone());
    lib
}

/// Bounds on a library re-read from disk (it came from the player originally).
fn sanitize(l: &mut Library) {
    l.sanitize();
    l.videos.retain(|v| valid_uuid(&v.uuid) && v.created_ms.is_finite() && v.duration.is_finite());
    l.videos.truncate(50_000);
    l.events.truncate(500_000);
    l.annotations.truncate(200_000);
    l.reviews.truncate(50_000);
    l.notes.truncate(200_000);
    l.requests.retain(|r| valid_uuid(&r.video));
    l.requests.truncate(10_000);
}

/// Called by `client` for every library received: saved for offline mode.
/// `lib` is the player's raw library.
pub(super) fn on_library(peer: &str, lib: &Library) {
    let Some(k) = key(peer) else { return };
    {
        let _g = mgr().io.lock().unwrap();
        let _ = write_json(&dir_of(&k).join("library.json"), lib);
    }
    mgr().libs.lock().unwrap().insert(k.clone(), Some(Arc::new(lib.clone())));
    mgr().loaded.lock().unwrap().insert(k.clone(), Instant::now());
    // Busy from now on: the pickup does not close the session before the plan.
    let current = {
        let mut jobs = mgr().jobs.lock().unwrap();
        let j = jobs.entry(k.clone()).or_default();
        j.running = true;
        j.uuid.clone()
    };
    // `.part` of a video gone from the library: never resumed again.
    let known: HashSet<&str> = lib.videos.iter().map(|v| v.uuid.as_str()).collect();
    let mut removed = false;
    for (pk, u, _, complete) in scan() {
        if pk == k && !complete && !known.contains(u.as_str()) && current.as_deref() != Some(u.as_str()) {
            removed |= std::fs::remove_file(dir_of(&k).join("videos").join(part_name(&u))).is_ok();
        }
    }
    if removed {
        rescan();
    }
    update_state(&k, |s| s.last_seen_ms = crate::db::now_ms());
}

/// Library received since `t` (the pickup can then close the session).
pub fn loaded_since(peer: &str, t: Instant) -> bool {
    key(peer).and_then(|k| mgr().loaded.lock().unwrap().get(&k).copied()).is_some_and(|l| l >= t)
}

/// Automatic pickup allowed for this player.
pub fn auto_ok(peer: &str) -> bool {
    key(peer).is_some_and(|k| with_state(&k, |s| s.auto))
}

/// Allows or forbids the automatic pickup for this player.
pub fn set_auto(peer: &str, on: bool) {
    let Some(k) = key(peer) else { return };
    if with_state(&k, |s| s.auto) != on {
        update_state(&k, |s| s.auto = on);
    }
}

// ---------------------------------------------------------------- Index of the cached videos

/// Walks the cache: (key, uuid, size, complete).
fn scan() -> Vec<(String, String, u64, bool)> {
    let mut out = vec![];
    let Ok(peers) = std::fs::read_dir(root()) else { return out };
    for p in peers.flatten() {
        let k = p.file_name().to_string_lossy().to_string();
        // Only folders whose name is a valid player key are ours.
        if key(&k).as_deref() != Some(k.as_str()) {
            continue;
        }
        let Ok(files) = std::fs::read_dir(p.path().join("videos")) else { continue };
        for f in files.flatten() {
            let name = f.file_name().to_string_lossy().to_string();
            let Ok(meta) = f.metadata() else { continue };
            if let Some(u) = name.strip_suffix(".mp4.part").filter(|u| valid_uuid(u)) {
                out.push((k.clone(), u.to_string(), meta.len(), false));
            } else if let Some(u) = name.strip_suffix(".mp4").filter(|u| valid_uuid(u)) {
                out.push((k.clone(), u.to_string(), meta.len(), true));
            }
        }
    }
    out
}

/// Re-reads the index from disk (space used, complete videos).
fn rescan() {
    let files = scan();
    let used = files.iter().map(|f| f.2).sum();
    let mut have: HashMap<String, HashMap<String, u64>> = HashMap::new();
    for (k, u, size, complete) in files {
        if complete {
            have.entry(k).or_default().insert(u, size);
        }
    }
    let m = mgr();
    *m.have.lock().unwrap() = Some(have);
    m.used.store(used, Ordering::Relaxed);
    bump();
}

/// Runs `f` on the index of complete videos, reading the disk the first time.
fn with_have<R>(f: impl FnOnce(&HashMap<String, HashMap<String, u64>>) -> R) -> R {
    if mgr().have.lock().unwrap().is_none() {
        rescan();
    }
    let empty = HashMap::new();
    let g = mgr().have.lock().unwrap();
    f(g.as_ref().unwrap_or(&empty))
}

/// The video is fully downloaded (playable without the player).
pub fn is_local(peer: &str, uuid: &str) -> bool {
    key(peer).is_some_and(|k| with_have(|h| h.get(&k).is_some_and(|m| m.contains_key(uuid))))
}

/// Progress (0..1) if this video is being downloaded.
pub fn progress(peer: &str, uuid: &str) -> Option<f32> {
    let k = key(peer)?;
    let jobs = mgr().jobs.lock().unwrap();
    let j = jobs.get(&k)?;
    (j.uuid.as_deref() == Some(uuid) && j.total > 0).then(|| (j.done as f64 / j.total as f64) as f32)
}

/// Downloads in progress for this player.
pub fn job(peer: &str) -> Option<Job> {
    let k = key(peer)?;
    mgr().jobs.lock().unwrap().get(&k).filter(|j| j.running).cloned()
}

/// This player's downloader is still working.
pub fn busy(peer: &str) -> bool {
    job(peer).is_some()
}

/// Some download is in progress, whoever the player.
pub fn any_busy() -> bool {
    mgr().jobs.lock().unwrap().values().any(|j| j.running)
}

/// Ready videos and bytes used for this player.
pub fn peer_usage(peer: &str) -> (usize, u64) {
    let Some(k) = key(peer) else { return (0, 0) };
    with_have(|h| h.get(&k).map(|m| (m.len(), m.values().sum())).unwrap_or((0, 0)))
}

/// Bytes used by the whole video cache.
pub fn used_bytes() -> u64 {
    with_have(|_| ());
    mgr().used.load(Ordering::Relaxed)
}

/// Number of complete videos in the whole cache.
pub fn cached_count() -> usize {
    with_have(|h| h.values().map(|m| m.len()).sum())
}

/// Did the coach pick this video for download?
pub fn is_pinned(peer: &str, uuid: &str) -> bool {
    key(peer).is_some_and(|k| with_state(&k, |s| s.pinned.iter().any(|u| u == uuid)))
}

/// "Download": the video goes ahead of the automatic downloads.
pub fn pin(s: &Arc<Session>, uuid: &str) {
    let Some(k) = key(&s.id) else { return };
    if !valid_uuid(uuid) {
        return;
    }
    update_state(&k, |st| {
        if !st.pinned.iter().any(|u| u == uuid) && st.pinned.len() < MAX_PINNED {
            st.pinned.push(uuid.to_string());
        }
    });
    mgr().replan.store(true, Ordering::Relaxed);
    kick(s);
}

/// "Delete the local copy" (or cancel the download). The video is no longer
/// fetched automatically.
pub fn remove_local(peer: &str, uuid: &str) {
    let Some(k) = key(peer) else { return };
    if !valid_uuid(uuid) {
        return;
    }
    update_state(&k, |st| {
        st.pinned.retain(|u| u != uuid);
        remember_fetched(st, uuid);
    });
    mgr().replan.store(true, Ordering::Relaxed);
    let dir = dir_of(&k).join("videos");
    let _ = std::fs::remove_file(dir.join(final_name(uuid)));
    let _ = std::fs::remove_file(dir.join(part_name(uuid)));
    rescan();
}

/// Remembers that `uuid` was downloaded once, keeping only the most recent
/// `MAX_FETCHED` entries.
fn remember_fetched(st: &mut PeerState, uuid: &str) {
    if !st.fetched.iter().any(|u| u == uuid) {
        st.fetched.push(uuid.to_string());
        if st.fetched.len() > MAX_FETCHED {
            let extra = st.fetched.len() - MAX_FETCHED;
            st.fetched.drain(..extra);
        }
    }
}

/// "Clear the cache": every local copy, except the open video.
pub fn clear_all() {
    let playing = mgr().playing.lock().unwrap().clone();
    for (k, u, _, _) in scan() {
        if playing.as_ref().is_some_and(|(pk, pu)| *pk == k && *pu == u) {
            continue;
        }
        let dir = dir_of(&k).join("videos");
        let _ = std::fs::remove_file(dir.join(final_name(&u)));
        let _ = std::fs::remove_file(dir.join(part_name(&u)));
        update_state(&k, |st| {
            st.pinned.retain(|x| *x != u);
            remember_fetched(st, &u);
        });
    }
    mgr().replan.store(true, Ordering::Relaxed);
    rescan();
}

/// "Forget this player": their whole cache goes away (videos, thumbnails,
/// library, queue).
pub fn forget(peer: &str) {
    let Some(k) = key(peer) else { return };
    let m = mgr();
    m.states.lock().unwrap().remove(&k);
    m.queues.lock().unwrap().remove(&k);
    m.libs.lock().unwrap().remove(&k);
    m.jobs.lock().unwrap().remove(&k);
    let _ = std::fs::remove_dir_all(dir_of(&k));
    rescan();
}

// ---------------------------------------------------------------- Priorities

/// Why a video is downloaded. The order of the variants is the download
/// order (derived `Ord`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Prio {
    /// The player's review request.
    Request,
    /// Picked by the coach ("Download").
    Pinned,
    /// New game (or clip), automatic download.
    Auto,
}

/// One video to download.
#[derive(Clone, Debug, PartialEq)]
pub struct Want {
    /// The video's id.
    pub uuid: String,
    /// Its size in bytes, as announced by the player.
    pub size: u64,
    /// When it was created (ms since the Unix epoch).
    pub created_ms: f64,
    /// Why it is downloaded.
    pub prio: Prio,
}

/// Videos to download, in order: review requests (oldest first), videos
/// picked by the coach, then (if `auto`) recent games never downloaded nor
/// reviewed, then clips. Videos missing from the library (deleted), already
/// here or with an invalid uuid are left out.
pub fn plan(lib: &Library, pinned: &[String], fetched: &HashSet<String>, have: &HashSet<String>, auto: bool, now_ms: f64) -> Vec<Want> {
    use crate::db::VideoRow;
    let ok = |v: &&VideoRow| valid_uuid(&v.uuid) && v.size > 0 && (v.size as u64) <= MAX_VIDEO && !have.contains(&v.uuid);
    let by_id: HashMap<&str, &VideoRow> = lib.videos.iter().filter(ok).map(|v| (v.uuid.as_str(), v)).collect();
    let mut out: Vec<Want> = vec![];
    let mut seen: HashSet<&str> = HashSet::new();
    let want = |v: &VideoRow, prio| Want { uuid: v.uuid.clone(), size: v.size as u64, created_ms: v.created_ms, prio };
    let mut reqs: Vec<&crate::notes::ReviewRequest> = lib.requests.iter().collect();
    reqs.sort_by(|a, b| a.created_ms.total_cmp(&b.created_ms));
    // 1. Review requests, oldest first.
    for r in reqs {
        if let Some(v) = by_id.get(r.video.as_str()) {
            if seen.insert(v.uuid.as_str()) {
                out.push(want(v, Prio::Request));
            }
        }
    }
    // 2. Videos picked by the coach, in the order they were picked.
    for u in pinned {
        if let Some(v) = by_id.get(u.as_str()) {
            if seen.insert(v.uuid.as_str()) {
                out.push(want(v, Prio::Pinned));
            }
        }
    }
    // 3. Automatic: recent videos never downloaded and not reviewed yet.
    if auto {
        let reviewed: HashSet<&str> = lib.reviews.iter().map(|r| r.video.as_str()).collect();
        let mut rest: Vec<&VideoRow> = by_id
            .values()
            .copied()
            .filter(|v| !seen.contains(v.uuid.as_str()) && !reviewed.contains(v.uuid.as_str()) && !fetched.contains(&v.uuid))
            .filter(|v| now_ms - v.created_ms <= AUTO_WINDOW_MS)
            .collect();
        // Games first, then the rest (clips, replays); most recent first.
        rest.sort_by(|a, b| (a.kind != "recording").cmp(&(b.kind != "recording")).then(b.created_ms.total_cmp(&a.created_ms)));
        out.extend(rest.into_iter().map(|v| want(v, Prio::Auto)));
    }
    out
}

// ---------------------------------------------------------------- Eviction

/// One file of the video cache, with what decides whether it can be evicted.
#[derive(Clone, Debug)]
pub struct Cached {
    /// Key of the player it belongs to.
    pub key: String,
    /// The video's id.
    pub uuid: String,
    /// Size on disk, in bytes.
    pub size: u64,
    /// Creation date of the video (0 when unknown).
    pub created_ms: f64,
    /// The coach has finished reviewing it.
    pub reviewed: bool,
    /// Open, picked by the coach or requested by the player: never evicted.
    pub protected: bool,
    /// Interrupted download (`.part`): evicted first.
    pub part: bool,
}

/// Eviction order: interrupted downloads, then the oldest ones already
/// reviewed, then the oldest ones.
fn eviction_order(files: &[Cached]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..files.len()).filter(|&i| !files[i].protected).collect();
    order.sort_by(|&a, &b| {
        let (fa, fb) = (&files[a], &files[b]);
        (!fa.part).cmp(&!fb.part).then((!fa.reviewed).cmp(&!fb.reviewed)).then(fa.created_ms.total_cmp(&fb.created_ms))
    });
    order
}

/// Indices of the files to delete so that `used + need <= cap`.
/// `older_than` (automatic download): only videos that are reviewed or older
/// than the one to download may go (no back-and-forth).
/// `only` (a player's review request): only this player's files may go,
/// never another's. `None` if the room cannot be made.
pub fn evict_plan(files: &[Cached], used: u64, need: u64, cap: u64, older_than: Option<f64>, only: Option<&str>) -> Option<Vec<usize>> {
    // The video alone exceeds the cap: no amount of eviction helps.
    if need > cap {
        return None;
    }
    let mut total = used;
    let mut out = vec![];
    for i in eviction_order(files) {
        if total + need <= cap {
            break;
        }
        if only.is_some_and(|k| files[i].key != k) {
            continue;
        }
        if !files[i].reviewed && !files[i].part && older_than.is_some_and(|t| files[i].created_ms >= t) {
            continue;
        }
        total = total.saturating_sub(files[i].size);
        out.push(i);
    }
    (total + need <= cap).then_some(out)
}

/// Files of the cache, with what the library says about them. The `.part`
/// files count in the space used: evictable, except each player's current
/// download and `keep` (the one we are about to resume).
fn cached_files(keep: Option<(&str, &str)>) -> Vec<Cached> {
    let playing = mgr().playing.lock().unwrap().clone();
    let current: HashSet<(String, String)> =
        mgr().jobs.lock().unwrap().iter().filter_map(|(k, j)| j.uuid.clone().map(|u| (k.clone(), u))).collect();
    let have = with_have(|h| h.clone());
    let mut out = vec![];
    for (k, vids) in have {
        let lib = library(&k);
        let pinned: HashSet<String> = with_state(&k, |s| s.pinned.iter().cloned().collect());
        for (u, size) in vids {
            // A video gone from the library gets date 0: evicted first among its peers.
            let created_ms = lib.as_ref().and_then(|l| l.videos.iter().find(|v| v.uuid == u)).map(|v| v.created_ms).unwrap_or(0.0);
            let reviewed = lib.as_ref().is_some_and(|l| l.reviews.iter().any(|r| r.video == u));
            let requested = lib.as_ref().is_some_and(|l| l.requests.iter().any(|r| r.video == u));
            let protected = pinned.contains(&u) || requested || playing.as_ref().is_some_and(|(pk, pu)| *pk == k && *pu == u);
            out.push(Cached { key: k.clone(), uuid: u, size, created_ms, reviewed, protected, part: false });
        }
    }
    for (k, u, size, complete) in scan() {
        if complete || current.contains(&(k.clone(), u.clone())) || keep == Some((k.as_str(), u.as_str())) {
            continue;
        }
        out.push(Cached { key: k, uuid: u, size, created_ms: 0.0, reviewed: false, protected: false, part: true });
    }
    out
}

/// Deletes the files at `idx` and remembers them as already downloaded, so
/// the automatic download does not fetch them again.
fn delete(files: &[Cached], idx: &[usize]) {
    for &i in idx {
        let f = &files[i];
        let name = if f.part { part_name(&f.uuid) } else { final_name(&f.uuid) };
        let _ = std::fs::remove_file(dir_of(&f.key).join("videos").join(name));
        update_state(&f.key, |st| remember_fetched(st, &f.uuid));
    }
    if !idx.is_empty() {
        rescan();
    }
}

/// Frees room for `need` bytes; `false` if impossible. `only`: see
/// `evict_plan`; `keep`: `.part` to keep (the video we are about to resume).
fn make_room(need: u64, older_than: Option<f64>, only: Option<&str>, keep: Option<(&str, &str)>) -> bool {
    let cap = cap_bytes();
    let used = used_bytes();
    if used + need <= cap {
        return true;
    }
    let files = cached_files(keep);
    match evict_plan(&files, used, need, cap, older_than, only) {
        Some(idx) => {
            delete(&files, &idx);
            true
        }
        None => false,
    }
}

/// Cap lowered: evicts until back under it, as far as possible (protected
/// videos stay).
fn enforce_cap() {
    if make_room(0, None, None, None) {
        return;
    }
    // Not everything fits even after a full plan: delete whatever is
    // evictable, in order, until under the cap or out of candidates.
    let files = cached_files(None);
    let cap = cap_bytes();
    let mut used = used_bytes();
    let mut del = vec![];
    for i in eviction_order(&files) {
        if used <= cap {
            break;
        }
        used = used.saturating_sub(files[i].size);
        del.push(i);
    }
    delete(&files, &del);
}

// ---------------------------------------------------------------- Requests

/// Why a download (or a queued write) did not go through.
#[derive(Debug, PartialEq)]
pub enum DlError {
    /// Connection dropped or no reply: resumed on reconnection.
    Transport(String),
    /// The player refuses (video deleted, version too old…).
    Refused(String),
    /// The player is in a game and suspends reads.
    InGame,
    /// Size different from the announced one.
    BadSize,
    /// Local disk error.
    Io(String),
    /// A higher-priority video is waiting.
    Stopped,
}

/// Request to the player, telling a drop (to retry) from a refusal.
async fn call(conn: &Connection, req: &Request, limit: usize) -> Result<Vec<u8>, DlError> {
    let t = DlError::Transport;
    let go = async {
        let (mut send, mut recv) = conn.open_bi().await.map_err(|e| t(e.to_string()))?;
        send.write_all(&encode(req)).await.map_err(|e| t(e.to_string()))?;
        send.finish().map_err(|e| t(e.to_string()))?;
        let bytes = recv.read_to_end(limit).await.map_err(|e| t(e.to_string()))?;
        if bytes.is_empty() {
            return Err(t("Empty reply".into()));
        }
        // `IN_GAME` is compared as protocol data (see `host::IN_GAME`).
        split_frame(bytes).map_err(|e| if e == super::host::IN_GAME { DlError::InGame } else { DlError::Refused(e) })
    };
    tokio::time::timeout(CALL_TIMEOUT, go).await.unwrap_or_else(|_| Err(t("Timed out".into())))
}

// ---------------------------------------------------------------- Downloading one file

/// Downloads `uuid` (announced size `size`) into `dir`, resuming the `.part`
/// if there is one. `read(offset, len)` reads from the player; `step(done)`
/// follows each block and returns `false` to stop (the `.part` stays).
pub async fn download_file<R, F>(dir: &Path, uuid: &str, size: u64, mut read: R, mut step: impl FnMut(u64) -> bool) -> Result<PathBuf, DlError>
where
    R: FnMut(u64, u32) -> F,
    F: std::future::Future<Output = Result<Vec<u8>, DlError>>,
{
    if !valid_uuid(uuid) || size == 0 || size > MAX_VIDEO {
        return Err(DlError::Refused("Invalid video".into()));
    }
    let io = |e: std::io::Error| DlError::Io(e.to_string());
    std::fs::create_dir_all(dir).map_err(io)?;
    let done = dir.join(final_name(uuid));
    // Already complete (same size): nothing to do.
    if std::fs::metadata(&done).is_ok_and(|m| m.len() == size) {
        return Ok(done);
    }
    let part = dir.join(part_name(uuid));
    // Append mode: the length of the `.part` is the resume position.
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(&part).map_err(io)?;
    let mut offset = f.metadata().map_err(io)?.len();
    // A `.part` longer than the video cannot be ours: start over.
    if offset > size {
        f.set_len(0).map_err(io)?;
        offset = 0;
    }
    // The player sent something inconsistent with the announced size: the
    // partial file cannot be trusted any more.
    let bad = |f: std::fs::File| {
        drop(f);
        let _ = std::fs::remove_file(&part);
        Err(DlError::BadSize)
    };
    while offset < size {
        let len = (size - offset).min(BLOCK) as u32;
        let data = read(offset, len).await?;
        if data.is_empty() || data.len() > len as usize {
            return bad(f);
        }
        f.write_all(&data).map_err(io)?;
        offset += data.len() as u64;
        if offset < size && !step(offset) {
            return Err(DlError::Stopped);
        }
    }
    // The player's file must not be longer than the announced size.
    if !read(size, 1).await?.is_empty() {
        return bad(f);
    }
    // Flush to disk before the rename, so a complete name always means a
    // complete file, even after a power cut.
    f.sync_all().map_err(io)?;
    drop(f);
    if std::fs::metadata(&part).map_err(io)?.len() != size {
        let _ = std::fs::remove_file(&part);
        return Err(DlError::BadSize);
    }
    std::fs::rename(&part, &done).map_err(io)?;
    step(size);
    Ok(done)
}

// ---------------------------------------------------------------- Per-player downloader

/// Starts this player's downloader if it is not already running: a single
/// download at a time per player, one block in flight.
pub fn kick(s: &Arc<Session>) {
    let Some(k) = key(&s.id) else { return };
    {
        let mut jobs = mgr().jobs.lock().unwrap();
        let j = jobs.entry(k.clone()).or_default();
        if j.task {
            return;
        }
        j.task = true;
        j.running = true;
    }
    let s = s.clone();
    super::runtime().spawn(async move {
        run(&s, &k).await;
        // Task over: reset the job, but keep the pause reason on screen while
        // the player is still connected (it explains why nothing downloads).
        let mut jobs = mgr().jobs.lock().unwrap();
        let paused = jobs.get(&k).and_then(|j| j.paused.clone()).filter(|_| s.connection().is_some());
        jobs.insert(k, Job { paused, ..Default::default() });
        drop(jobs);
        bump();
    });
}

/// Changes the job of player `k`, creating it if needed.
fn set_job(k: &str, f: impl FnOnce(&mut Job)) {
    let mut jobs = mgr().jobs.lock().unwrap();
    f(jobs.entry(k.to_string()).or_default());
}

/// The video player is currently reading another video of this player over the network.
fn streaming(k: &str, uuid: &str) -> bool {
    let p = mgr().playing.lock().unwrap().clone();
    p.is_some_and(|(pk, pu)| pk == k && pu != uuid && !with_have(|h| h.get(k).is_some_and(|m| m.contains_key(&pu))))
}

/// Downloader loop: plans, downloads one video, then plans again, until
/// there is nothing left to do or the connection drops.
async fn run(s: &Arc<Session>, k: &str) {
    let dir = dir_of(k).join("videos");
    loop {
        if s.is_closing() {
            return;
        }
        let Some(conn) = s.connection() else { return };
        mgr().replan.store(false, Ordering::Relaxed);
        let lib = s.library_clone();
        let (pinned, fetched) = with_state(k, |st| (st.pinned.clone(), st.fetched.iter().cloned().collect::<HashSet<_>>()));
        let have: HashSet<String> = with_have(|h| h.get(k).map(|m| m.keys().cloned().collect()).unwrap_or_default());
        let wants = plan(&lib, &pinned, &fetched, &have, mgr().auto.load(Ordering::Relaxed), crate::db::now_ms());
        // First video for which there is (or we can make) room.
        let mut next = None;
        let mut full = false;
        for w in wants {
            // Only the missing part of a resumed download needs room.
            let partial = std::fs::metadata(dir.join(part_name(&w.uuid))).map(|m| m.len()).unwrap_or(0).min(w.size);
            let older = (w.prio == Prio::Auto).then_some(w.created_ms);
            // What the player decides (review request) or announces (dates of
            // the new games) never takes the place of another player's videos:
            // only a choice by the coach can.
            let only = (w.prio != Prio::Pinned).then_some(k);
            if make_room(w.size - partial, older, only, Some((k, w.uuid.as_str()))) {
                next = Some(w);
                break;
            }
            // Only report "not enough space" for videos someone asked for.
            full |= w.prio != Prio::Auto;
        }
        set_job(k, |j| j.paused = full.then(|| tr("Not enough space").to_string()));
        let Some(w) = next else { return };
        set_job(k, |j| {
            j.uuid = Some(w.uuid.clone());
            j.done = 0;
            j.total = w.size;
        });
        bump();
        let read = |offset: u64, len: u32| {
            let (c, u, k2) = (conn.clone(), w.uuid.clone(), k.to_string());
            async move {
                // The coach is watching another video over the network: it goes first.
                if streaming(&k2, &u) {
                    tokio::time::sleep(Duration::from_millis(1500)).await;
                }
                call(&c, &Request::Read { uuid: u, offset, len }, len as usize + 16).await
            }
        };
        let step = |done: u64| {
            set_job(k, |j| {
                j.done = done;
                j.paused = None;
            });
            crate::window::repaint();
            // Stop if the session closes, or if a re-plan was asked: a review
            // request is never interrupted, it is already the top priority.
            !s.is_closing() && !(mgr().replan.load(Ordering::Relaxed) && w.prio != Prio::Request)
        };
        let res = download_file(&dir, &w.uuid, w.size, read, step).await;
        set_job(k, |j| j.uuid = None);
        match res {
            Ok(_) => {
                update_state(k, |st| remember_fetched(st, &w.uuid));
                rescan();
            }
            Err(DlError::Stopped) => rescan(),
            Err(DlError::InGame) => {
                // The player chose to suspend reads during their games.
                set_job(k, |j| j.paused = Some(tr("The player is in a game").into()));
                rescan();
                let until = Instant::now() + IN_GAME_RETRY;
                while Instant::now() < until {
                    if s.is_closing() || s.connection().is_none() {
                        return;
                    }
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            }
            // Connection lost: the `.part` stays and is resumed on reconnection.
            Err(DlError::Transport(_)) => {
                rescan();
                return;
            }
            Err(DlError::Refused(_)) | Err(DlError::BadSize) => {
                // Video deleted or changed at the player's: we do not insist.
                let _ = std::fs::remove_file(dir.join(part_name(&w.uuid)));
                update_state(k, |st| {
                    st.pinned.retain(|u| *u != w.uuid);
                    remember_fetched(st, &w.uuid);
                });
                rescan();
            }
            Err(DlError::Io(e)) => {
                set_job(k, |j| j.paused = Some(trf("Write failed: {e}", &[("e", &e)])));
                rescan();
                return;
            }
        }
    }
}

// ---------------------------------------------------------------- Offline queue

/// Path of the queue file of player `k`.
fn queue_path(k: &str) -> PathBuf {
    dir_of(k).join("queue.json")
}

/// Runs `f` on the queue of player `k`, loading it from disk the first time.
fn with_queue<R>(k: &str, f: impl FnOnce(&mut Vec<Request>) -> R) -> R {
    let m = mgr();
    let mut qs = m.queues.lock().unwrap();
    let q = qs.entry(k.to_string()).or_insert_with(|| {
        let mut q: Vec<Request> = read_json(&queue_path(k), 16 << 20).unwrap_or_default();
        // The file is re-validated: only writes that may wait, and not too many.
        q.retain(queueable);
        q.truncate(MAX_QUEUE);
        q
    });
    f(q)
}

/// Writes the queue of player `k` to disk (the file is removed when empty).
fn save_queue(k: &str) {
    let q = with_queue(k, |q| q.clone());
    let _g = mgr().io.lock().unwrap();
    if q.is_empty() {
        let _ = std::fs::remove_file(queue_path(k));
    } else {
        let _ = write_json(&queue_path(k), &q);
    }
}

/// Can this request wait for a reconnection? Only the coach's writes can;
/// reads and live messages make no sense later.
fn queueable(r: &Request) -> bool {
    matches!(
        r,
        Request::Annotate { .. }
            | Request::Unannotate { .. }
            | Request::Note { .. }
            | Request::Unnote { .. }
            | Request::Review { .. }
            | Request::HomeworkKept { .. }
    )
}

/// Adds a write to the queue, merging what can be merged (annotation added
/// then removed = nothing; last version of a note or of a review).
/// `false` if it cannot wait or if the queue is full. `in_flight`: the entry
/// `flush` is sending right now; it may already be at the player's, so it is
/// never cancelled.
pub fn push(q: &mut Vec<Request>, req: Request, in_flight: Option<&Request>) -> bool {
    if !queueable(&req) {
        return false;
    }
    match &req {
        Request::Unannotate { id } => {
            // An annotation being sent is not cancelled: the removal follows it.
            if let Some(i) = q.iter().position(|r| matches!(r, Request::Annotate { a } if a.id == *id) && Some(r) != in_flight) {
                q.remove(i);
                return true;
            }
        }
        Request::Note { n } => q.retain(|r| !matches!(r, Request::Note { n: x } if x.id == n.id)),
        Request::Unnote { id } => q.retain(|r| !matches!(r, Request::Note { n } if n.id == *id)),
        Request::Review { uuid, .. } => q.retain(|r| !matches!(r, Request::Review { uuid: u, .. } if u == uuid)),
        Request::HomeworkKept { uuid, .. } => q.retain(|r| !matches!(r, Request::HomeworkKept { uuid: u, .. } if u == uuid)),
        _ => {}
    }
    if q.len() >= MAX_QUEUE {
        return false;
    }
    q.push(req);
    true
}

/// Queues a write for this player; `false` if it cannot wait (it is then
/// reported as not sent).
pub fn queue(peer: &str, req: &Request) -> bool {
    let Some(k) = key(peer) else { return false };
    let ok = with_queue(&k, |q| push(q, req.clone(), mgr().sending.lock().unwrap().get(&k)));
    if ok {
        save_queue(&k);
        bump();
    }
    ok
}

/// Number of writes pending for this player.
pub fn pending(peer: &str) -> usize {
    key(peer).map(|k| with_queue(&k, |q| q.len())).unwrap_or(0)
}

/// Applies the pending writes to a library (offline display).
pub fn apply_pending(peer: &str, lib: &mut Library) {
    let Some(k) = key(peer) else { return };
    let q = with_queue(&k, |q| q.clone());
    if !q.is_empty() {
        apply(lib, &q, &super::my_code());
    }
}

/// Replays the queue `q` on `lib` as the player would, so the coach sees its
/// own offline writes. `me` is this coach's identity.
fn apply(lib: &mut Library, q: &[Request], me: &str) {
    for r in q {
        match r {
            Request::Annotate { a } => {
                // Guard against duplicates: `apply` may run twice on the same library.
                if !lib.annotations.iter().any(|x| x.id == a.id) {
                    lib.annotations.push(a.clone());
                }
            }
            Request::Unannotate { id } => lib.annotations.retain(|x| x.id != *id),
            Request::Note { n } => {
                lib.notes.retain(|x| x.id != n.id);
                lib.notes.push(n.clone());
            }
            Request::Unnote { id } => lib.notes.retain(|x| x.id != *id),
            Request::Review { uuid, done, homework } => {
                // Keep the original completion date when the review already existed.
                let old = lib.reviews.iter().find(|x| x.video == *uuid).map(|x| x.done_ms);
                lib.reviews.retain(|x| x.video != *uuid);
                if *done {
                    lib.reviews.push(crate::db::Review {
                        video: uuid.clone(),
                        coach_id: me.to_string(),
                        coach_name: String::new(),
                        done_ms: old.unwrap_or_else(crate::db::now_ms),
                        seen: false,
                        homework: homework.clone(),
                        homework_read: false,
                        homework_kept: None,
                    });
                }
            }
            Request::HomeworkKept { uuid, kept } => {
                for x in lib.reviews.iter_mut().filter(|x| x.video == *uuid) {
                    x.homework_kept = *kept;
                }
            }
            _ => {}
        }
    }
}

/// Sends the queue to the player, in order. A refused write (video deleted)
/// is dropped; a connection drop stops the sending (resumed later).
pub(super) async fn flush(s: &Arc<Session>) {
    let Some(k) = key(&s.id) else { return };
    // One flush at a time per player, or writes could go out of order.
    if !mgr().flushing.lock().unwrap().insert(k.clone()) {
        return;
    }
    let mut refused = 0usize;
    loop {
        let Some(conn) = s.connection() else { break };
        // Marked as in flight under the queue lock, so `queue` never cancels it.
        let Some(req) = with_queue(&k, |q| {
            let head = q.first().cloned();
            if let Some(h) = &head {
                mgr().sending.lock().unwrap().insert(k.clone(), h.clone());
            }
            head
        }) else {
            break;
        };
        // The write is only removed from the queue once the player answered,
        // so a crash or a drop in between sends it again rather than losing it.
        let res = call(&conn, &req, 64 * 1024).await;
        let drop_it = matches!(res, Err(DlError::Refused(_)));
        if res.is_err() && !drop_it {
            with_queue(&k, |_| mgr().sending.lock().unwrap().remove(&k));
            break;
        }
        refused += drop_it as usize;
        with_queue(&k, |q| {
            mgr().sending.lock().unwrap().remove(&k);
            // `push` may have merged or replaced the head while we were waiting.
            if q.first() == Some(&req) {
                q.remove(0);
            }
        });
        save_queue(&k);
    }
    mgr().flushing.lock().unwrap().remove(&k);
    bump();
    if refused > 0 {
        let msg = if refused == 1 {
            tr("A change made offline was refused by the player (video deleted?)").to_string()
        } else {
            trf("{refused} changes made offline were refused by the player (videos deleted?)", &[("refused", &refused)])
        };
        s.notify_app(AppEvent::Info(msg));
    }
}

/// Sends the queue in the background (write added during a flush).
pub(super) fn flush_soon(s: &Arc<Session>) {
    let s = s.clone();
    super::runtime().spawn(async move { flush(&s).await });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::VideoRow;
    use crate::notes::ReviewRequest;

    /// A library video with the fields the planner looks at.
    fn video(uuid: &str, kind: &str, created_ms: f64, size: i64) -> VideoRow {
        VideoRow {
            uuid: uuid.into(),
            kind: kind.into(),
            created_ms,
            duration: 60.0,
            path: String::new(),
            size,
            name: None,
            game: None,
            favorite: false,
            recycled_ms: None,
            start_ms: None,
        }
    }

    /// A finished review of `video`.
    fn review(video: &str) -> crate::db::Review {
        crate::db::Review {
            video: video.into(),
            coach_id: "c".into(),
            coach_name: String::new(),
            done_ms: 0.0,
            seen: false,
            homework: String::new(),
            homework_read: false,
            homework_kept: None,
        }
    }

    /// One day in milliseconds.
    const DAY: f64 = 86_400_000.0;

    /// Download order: requests, picks, then recent games and clips.
    #[test]
    fn plans_requests_then_pinned_then_new_games() {
        let now = 100.0 * DAY;
        let lib = Library {
            videos: vec![
                video("old-game", "recording", now - 2.0 * DAY, 10),
                video("new-game", "recording", now - DAY, 10),
                video("clip", "clip", now - 0.5 * DAY, 10),
                video("asked", "recording", now - 50.0 * DAY, 10),
                video("pinned", "clip", now - 60.0 * DAY, 10),
                video("reviewed", "recording", now - 0.1 * DAY, 10),
                video("fetched", "recording", now - 0.1 * DAY, 10),
                video("here", "recording", now - 0.1 * DAY, 10),
                video("too-old", "recording", now - 40.0 * DAY, 10),
                video("../evil", "recording", now, 10),
                video("empty", "recording", now, 0),
            ],
            reviews: vec![review("reviewed")],
            requests: vec![
                ReviewRequest { video: "asked".into(), question: String::new(), created_ms: 1.0, to: vec![] },
                ReviewRequest { video: "deleted".into(), question: String::new(), created_ms: 0.0, to: vec![] },
            ],
            ..Default::default()
        };
        let pinned = vec!["pinned".to_string(), "missing".to_string()];
        let fetched: HashSet<String> = ["fetched".to_string()].into();
        let have: HashSet<String> = ["here".to_string()].into();
        let p = plan(&lib, &pinned, &fetched, &have, true, now);
        let ids: Vec<&str> = p.iter().map(|w| w.uuid.as_str()).collect();
        assert_eq!(ids, ["asked", "pinned", "new-game", "old-game", "clip"]);
        assert_eq!((p[0].prio, p[1].prio, p[2].prio), (Prio::Request, Prio::Pinned, Prio::Auto));
        // Without automatic download: requests and the coach's picks only.
        let ids: Vec<String> = plan(&lib, &pinned, &fetched, &have, false, now).into_iter().map(|w| w.uuid).collect();
        assert_eq!(ids, ["asked", "pinned"]);
    }

    /// A complete cached file belonging to player "k".
    fn cached(uuid: &str, size: u64, created_ms: f64, reviewed: bool, protected: bool) -> Cached {
        Cached { key: "k".into(), uuid: uuid.into(), size, created_ms, reviewed, protected, part: false }
    }

    /// Eviction takes reviewed videos first, then the oldest, never a protected one.
    #[test]
    fn evicts_reviewed_then_oldest_never_protected() {
        let files = vec![
            cached("a-old", 10, 1.0, false, false),
            cached("b-reviewed-new", 10, 9.0, true, false),
            cached("c-reviewed-old", 10, 2.0, true, false),
            cached("d-playing", 10, 0.0, false, true),
            cached("e-new", 10, 8.0, false, false),
        ];
        let names = |idx: Vec<usize>| idx.into_iter().map(|i| files[i].uuid.clone()).collect::<Vec<_>>();
        // Enough room: nothing to do.
        assert_eq!(evict_plan(&files, 50, 10, 100, None, None), Some(vec![]));
        // 50 + 25 > 60: 15 bytes to free → the two reviewed ones, oldest first.
        assert_eq!(names(evict_plan(&files, 50, 25, 60, None, None).unwrap()), ["c-reviewed-old", "b-reviewed-new"]);
        // More still: then the oldest one not reviewed.
        assert_eq!(names(evict_plan(&files, 50, 35, 60, None, None).unwrap()), ["c-reviewed-old", "b-reviewed-new", "a-old"]);
        // The open video never goes: impossible.
        assert_eq!(evict_plan(&files, 50, 55, 60, None, None), None);
        // Automatic download of a video from t=5: "e-new" (more recent) stays.
        assert_eq!(names(evict_plan(&files, 50, 35, 60, Some(5.0), None).unwrap()), ["c-reviewed-old", "b-reviewed-new", "a-old"]);
        assert_eq!(evict_plan(&files, 50, 45, 60, Some(5.0), None), None);
        // Larger than the cap: never.
        assert_eq!(evict_plan(&[], 0, 101, 100, None, None), None);
    }

    /// A review request only evicts its own player's files; `.part` files go first.
    #[test]
    fn requests_never_evict_another_player_and_parts_go_first() {
        let other = |uuid: &str, size, part: bool| Cached { key: "other".into(), part, reviewed: !part, ..cached(uuid, size, 1.0, true, false) };
        let files = vec![cached("mine", 10, 5.0, false, false), other("theirs", 10, false), other("orphan", 10, true)];
        let names = |idx: Vec<usize>| idx.into_iter().map(|i| files[i].uuid.clone()).collect::<Vec<_>>();
        // No restriction: the `.part` first, then the reviewed one.
        assert_eq!(names(evict_plan(&files, 30, 15, 30, None, None).unwrap()), ["orphan", "theirs"]);
        // Review request from "k": only their files may go.
        assert_eq!(names(evict_plan(&files, 30, 10, 30, None, Some("k")).unwrap()), ["mine"]);
        assert_eq!(evict_plan(&files, 30, 15, 30, None, Some("k")), None);
        // A `.part` more recent than the automatic video goes anyway.
        assert_eq!(names(evict_plan(&files, 30, 5, 30, Some(0.0), None).unwrap()), ["orphan"]);
    }

    /// A valid arrow annotation on video "v".
    fn ann(id: &str) -> crate::annotate::Annotation {
        crate::annotate::Annotation {
            id: id.into(),
            video: "v".into(),
            t: 1.0,
            author: String::new(),
            author_id: String::new(),
            created_ms: 0.0,
            shape: crate::annotate::Shape::Arrow { c: 0, a: [0.0, 0.0], b: [1.0, 1.0] },
        }
    }

    /// The queue merges opposite writes, refuses reads and is capped.
    #[test]
    fn queue_merges_and_caps() {
        let mut q = vec![];
        assert!(push(&mut q, Request::Annotate { a: ann("a1") }, None));
        assert!(push(&mut q, Request::Annotate { a: ann("a2") }, None));
        // Added then removed offline: nothing to send.
        assert!(push(&mut q, Request::Unannotate { id: "a1".into() }, None));
        assert_eq!(q, vec![Request::Annotate { a: ann("a2") }]);
        // Removal of an annotation already at the player's: kept.
        assert!(push(&mut q, Request::Unannotate { id: "old".into() }, None));
        // Review checked then unchecked: only the last one leaves.
        assert!(push(&mut q, Request::Review { uuid: "v".into(), done: true, homework: "x".into() }, None));
        assert!(push(&mut q, Request::Review { uuid: "v".into(), done: false, homework: String::new() }, None));
        assert_eq!(q.len(), 3);
        assert_eq!(q[2], Request::Review { uuid: "v".into(), done: false, homework: String::new() });
        // Read, list: cannot wait.
        assert!(!push(&mut q, Request::List, None));
        assert!(!push(&mut q, Request::Read { uuid: "v".into(), offset: 0, len: 1 }, None));
        // Cap.
        let mut q = vec![];
        for i in 0..MAX_QUEUE {
            assert!(push(&mut q, Request::Annotate { a: ann(&format!("x{i}")) }, None));
        }
        assert!(!push(&mut q, Request::Annotate { a: ann("extra") }, None));
        assert_eq!(q.len(), MAX_QUEUE);
    }

    /// An annotation already being sent is not cancelled by its removal: the
    /// removal is queued behind it.
    #[test]
    fn removal_of_an_annotation_in_flight_is_queued() {
        let mut q = vec![Request::Annotate { a: ann("a1") }];
        let head = q[0].clone();
        assert!(push(&mut q, Request::Unannotate { id: "a1".into() }, Some(&head)));
        assert_eq!(q, vec![Request::Annotate { a: ann("a1") }, Request::Unannotate { id: "a1".into() }]);
        // Another annotation is not in flight: still merged away.
        let mut q = vec![Request::Annotate { a: ann("a1") }, Request::Annotate { a: ann("a2") }];
        assert!(push(&mut q, Request::Unannotate { id: "a2".into() }, Some(&head)));
        assert_eq!(q, vec![Request::Annotate { a: ann("a1") }]);
    }

    /// Queued writes are visible in the library shown offline, without duplicates.
    #[test]
    fn pending_writes_show_in_the_offline_library() {
        let mut lib = Library { annotations: vec![ann("gone")], ..Default::default() };
        let q = vec![
            Request::Annotate { a: ann("new") },
            Request::Unannotate { id: "gone".into() },
            Request::Review { uuid: "v".into(), done: true, homework: "ward".into() },
        ];
        apply(&mut lib, &q, "me");
        apply(&mut lib, &q, "me"); // idempotent
        assert_eq!(lib.annotations.iter().map(|a| a.id.as_str()).collect::<Vec<_>>(), ["new"]);
        assert_eq!(lib.reviews.len(), 1);
        assert_eq!((lib.reviews[0].coach_id.as_str(), lib.reviews[0].homework.as_str()), ("me", "ward"));
    }

    /// Fresh temporary folder path for a test (not created).
    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("cl-offline-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    /// Runs a future on a throwaway single-threaded runtime.
    fn block_on<F: std::future::Future>(f: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(f)
    }

    /// The bytes of `d` a read at (`off`, `len`) would return.
    fn slice(d: &[u8], off: u64, len: u32) -> Vec<u8> {
        let s = (off as usize).min(d.len());
        let e = (s + len as usize).min(d.len());
        d[s..e].to_vec()
    }

    /// Downloads resume from the `.part` and reject files of the wrong size.
    #[test]
    fn downloads_resume_from_part_and_check_size() {
        let dir = tmp("dl");
        let size = (BLOCK * 2 + 777) as usize;
        let data: Vec<u8> = (0..size).map(|i| (i % 253) as u8).collect();
        // First attempt interrupted after the first block.
        let r = block_on(download_file(&dir, "vid-1", size as u64, |off, len| std::future::ready(Ok(slice(&data, off, len))), |_| false));
        assert_eq!(r, Err(DlError::Stopped));
        assert_eq!(std::fs::metadata(dir.join("vid-1.mp4.part")).unwrap().len(), BLOCK);
        // Resume: only the missing blocks are read (+ the end check).
        let reads = std::cell::RefCell::new(vec![]);
        let read = |off, len| {
            reads.borrow_mut().push(off);
            std::future::ready(Ok(slice(&data, off, len)))
        };
        let path = block_on(download_file(&dir, "vid-1", size as u64, read, |_| true)).unwrap();
        assert_eq!(*reads.borrow(), [BLOCK, 2 * BLOCK, size as u64]);
        assert_eq!(std::fs::read(&path).unwrap(), data);
        assert!(!dir.join("vid-1.mp4.part").exists());
        // Already here: nothing is read again.
        let r = block_on(download_file(&dir, "vid-1", size as u64, |_, _| std::future::ready(Err(DlError::Stopped)), |_| true));
        assert_eq!(r, Ok(path));

        // File longer than the announced size: refused, nothing kept.
        let r = block_on(download_file(&dir, "vid-2", 100, |off, len| std::future::ready(Ok(slice(&data, off, len))), |_| true));
        assert_eq!(r, Err(DlError::BadSize));
        assert!(!dir.join("vid-2.mp4").exists() && !dir.join("vid-2.mp4.part").exists());
        // Shorter: refused too.
        let short = &data[..1000];
        let r = block_on(download_file(&dir, "vid-3", 5000, |off, len| std::future::ready(Ok(slice(short, off, len))), |_| true));
        assert_eq!(r, Err(DlError::BadSize));
        // Drop: the .part stays for the resume.
        let cut = |off: u64, _| std::future::ready(if off == 0 { Ok(vec![1; BLOCK as usize]) } else { Err(DlError::Transport("cut".into())) });
        let r = block_on(download_file(&dir, "vid-4", size as u64, cut, |_| true));
        assert_eq!(r, Err(DlError::Transport("cut".into())));
        assert_eq!(std::fs::metadata(dir.join("vid-4.mp4.part")).unwrap().len(), BLOCK);
        let _ = std::fs::remove_dir_all(dir);
    }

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

    /// Minimal HTTP client: body of a `Range` request to the local proxy.
    fn http_range(url: &str, a: u64, b: u64) -> Vec<u8> {
        use std::io::Read;
        let rest = url.strip_prefix("http://").unwrap();
        let (addr, path) = rest.split_once('/').unwrap();
        let mut s = std::net::TcpStream::connect(addr).unwrap();
        write!(s, "GET /{path} HTTP/1.1\r\nHost: {addr}\r\nRange: bytes={a}-{b}\r\nConnection: close\r\n\r\n").unwrap();
        let mut out = Vec::new();
        s.read_to_end(&mut out).unwrap();
        let split = out.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        out[split + 4..].to_vec()
    }

    /// Cheap content fingerprint, to compare large files in assertions.
    fn hash(b: &[u8]) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        b.hash(&mut h);
        h.finish()
    }

    /// Player and coach in the same process, over a real iroh connection:
    /// complete download, local playback through the proxy (Range, FFmpeg),
    /// player offline → annotation queued → reconnection → sent.
    /// `CL_TEST_VIDEO`: MP4 to serve; `CL_FFMPEG`: ffmpeg.exe (optional).
    #[test]
    #[ignore = "network + test files"]
    fn coach_watches_offline_downloads() {
        use super::super::client::{connect_on, Status};
        use super::super::{host, id_string, my_code, parse_code, CoachEvent, Notify, ALPN, ENDPOINT};
        use crate::db::{Db, NewVideo};
        let dir = std::env::temp_dir().join(format!("cl-e2e-off-{}", std::process::id()));
        std::env::set_var("CAPTURE_LITE_DATA", &dir);
        let p = crate::paths::get();
        let video = dir.join("v.mp4");
        std::fs::copy(std::env::var("CL_TEST_VIDEO").expect("CL_TEST_VIDEO"), &video).unwrap();
        let bytes = std::fs::read(&video).unwrap();
        let n = bytes.len() as u64;
        let db = Db::open(&p.db).unwrap();
        db.insert_video(&NewVideo {
            uuid: "vid-1",
            kind: "recording",
            created_ms: crate::db::now_ms(),
            duration: 1.0,
            path: &video.to_string_lossy(),
            size: n as i64,
            game: Some("Test"),
            clip_of: None,
            start_ms: None,
        })
        .unwrap();

        // Player: global endpoint, Coach mode on.
        let (tx, rx) = std::sync::mpsc::channel();
        host::configure(Notify(tx.clone()), true, "Player");
        let player = parse_code(&my_code()).unwrap();
        let player_ep = wait("player endpoint", 30, || ENDPOINT.lock().unwrap().clone());
        super::super::runtime().block_on(async { tokio::time::timeout(Duration::from_secs(20), player_ep.online()).await }).expect("player online");
        std::thread::sleep(Duration::from_secs(3));

        // Coach: another identity, accepted once and for all.
        let coach_ep = super::super::runtime()
            .block_on(iroh::Endpoint::builder(iroh::endpoint::presets::N0).secret_key(iroh::SecretKey::generate()).alpns(vec![ALPN.to_vec()]).bind())
            .unwrap();
        let (ctx, crx) = std::sync::mpsc::channel();
        let ep = coach_ep.clone();
        let s = connect_on(move || Ok(ep), player, "Coach".into(), Notify(ctx)).unwrap();
        let id = wait("request", 60, || match rx.try_recv() {
            Ok(AppEvent::Coach(CoachEvent::Request { id, .. })) => Some(id),
            _ => None,
        });
        host::decide(&id, host::Decision::Always);
        wait("connection", 30, || (s.status() == Status::Connected).then_some(()));
        let rows = wait("library", 30, || Some(s.rows()).filter(|r| !r.is_empty()));
        let url = rows[0].path.clone();
        assert!(!s.offline());

        // Download picked by the coach: file identical to the source.
        configure(false, 20.0);
        pin(&s, "vid-1");
        let t = Instant::now();
        wait("download", 120, || is_local(&s.id, "vid-1").then_some(()));
        eprintln!("downloaded ({n} bytes) in {:?}", t.elapsed());
        let local = videos_dir(&s.id).unwrap().join("vid-1.mp4");
        let copy = std::fs::read(&local).unwrap();
        assert_eq!((copy.len(), hash(&copy)), (bytes.len(), hash(&bytes)), "identical copy");
        assert!(!videos_dir(&s.id).unwrap().join("vid-1.mp4.part").exists());
        assert_eq!(peer_usage(&s.id), (1, n));
        wait("downloader idle", 10, || (!busy(&s.id)).then_some(()));
        // Library kept on disk.
        assert!(p.remote_cache.join(key(&s.id).unwrap()).join("library.json").exists());
        mgr().libs.lock().unwrap().clear();
        assert_eq!(library(&s.id).unwrap().videos.len(), 1);

        // The player switches Coach mode off: the session goes offline.
        host::configure(Notify(tx.clone()), false, "Player");
        wait("disconnection", 30, || (s.status() == Status::Lost).then_some(()));
        assert!(s.offline());
        assert_eq!(s.rows().len(), 1, "offline library");
        assert_eq!(s.rows()[0].path, url, "same local address");
        // Local playback through the proxy, with Range, without the player.
        let mid = n / 2;
        assert_eq!(http_range(&url, mid, mid + 99_999), bytes[mid as usize..(mid + 100_000) as usize]);
        assert_eq!(http_range(&url, n - 1000, n - 1), bytes[(n - 1000) as usize..]);
        if let Ok(ff) = std::env::var("CL_FFMPEG") {
            let ff = PathBuf::from(ff);
            let probe = crate::ffmpeg::probe(&ff, Path::new(&url)).expect("offline probe");
            let orig = crate::ffmpeg::probe(&ff, &video).unwrap();
            assert_eq!((probe.width, probe.height), (orig.width, orig.height));
            let st = std::process::Command::new(&ff)
                .args(["-hide_banner", "-loglevel", "error", "-ss", "0.5", "-i", &url, "-frames:v", "1", "-f", "null", "-"])
                .status()
                .unwrap();
            assert!(st.success(), "offline decoding after a seek");
        }

        // Offline annotations: queued (persisted), visible on the coach's side.
        let ann = |id: &str, video: &str| crate::annotate::Annotation {
            id: id.into(),
            video: video.into(),
            t: 0.5,
            author: String::new(),
            author_id: String::new(),
            created_ms: 0.0,
            shape: crate::annotate::Shape::Arrow { c: 0, a: [0.1, 0.2], b: [0.6, 0.7] },
        };
        s.annotate(ann("off-1", "vid-1"));
        s.annotate(ann("off-bad", "unknown"));
        s.set_reviewed("vid-1", true);
        assert_eq!(pending(&s.id), 3);
        assert!(queue_path(&key(&s.id).unwrap()).exists());
        assert_eq!(s.annotations("vid-1").len(), 1);
        assert!(Db::open(&p.db).unwrap().annotations_of("vid-1").is_empty());

        // The player comes back: the queue leaves in order, the refused write is dropped.
        host::configure(Notify(tx), true, "Player");
        s.reconnect();
        wait("reconnection", 60, || (s.status() == Status::Connected).then_some(()));
        let saved = wait("annotation arrived", 20, || Db::open(&p.db).unwrap().annotations_of("vid-1").into_iter().next());
        assert_eq!((saved.id.as_str(), saved.author_id.as_str()), ("off-1", id_string(&coach_ep.id()).as_str()));
        wait("review arrived", 20, || Db::open(&p.db).unwrap().reviews().into_iter().next());
        wait("queue empty", 20, || (pending(&s.id) == 0).then_some(()));
        assert!(!queue_path(&key(&s.id).unwrap()).exists());
        let info = wait("refusal reported", 10, || match crx.try_recv() {
            Ok(AppEvent::Info(m)) => Some(m),
            _ => None,
        });
        assert!(info.contains("refused"), "{info}");

        // "Forget this player": the whole cache goes away.
        s.disconnect();
        forget(&s.id);
        assert!(!p.remote_cache.join(key(&s.id).unwrap()).exists());
        assert_eq!(peer_usage(&s.id), (0, 0));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Hostile ids never reach the file system.
    #[test]
    fn invalid_uuids_never_become_files() {
        let dir = tmp("uuid");
        for bad in ["../x", "..\\..\\x", "C:/x", "", "a b"] {
            let r = block_on(download_file(&dir, bad, 10, |_, _| std::future::ready(Ok(vec![0u8; 10])), |_| true));
            assert!(matches!(r, Err(DlError::Refused(_))), "{bad}");
        }
        assert!(!dir.exists());
        assert_eq!(key("../../etc"), None);
        assert_eq!(key("abcdefghijklmnopqrstuvwxyz").as_deref(), Some("abcdefghijklmnop"));
    }
}
