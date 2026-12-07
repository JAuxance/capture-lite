//! Coach hors ligne : vidéos téléchargées à l'avance, bibliothèque gardée en
//! cache et file des écritures (notes, annotations, analyses) faites sans
//! connexion. (Périmètre de l'agent « Coach hors ligne ».)
//!
//! Sur le disque, par joueur suivi (`remote_cache/<id16>/`) :
//! - `<uuid>.jpg` : miniatures (écrites par `client`) ;
//! - `library.json` : dernière bibliothèque reçue (mode hors ligne) ;
//! - `queue.json` : écritures en attente de la reconnexion ;
//! - `state.json` : vidéos choisies, déjà téléchargées, relève automatique ;
//! - `videos/<uuid>.mp4` (+ `.part` pendant le téléchargement, reprenable).
//!
//! Tout ce qui vient du joueur est hostile : un uuid ne devient un nom de
//! fichier qu'après `notes::valid_uuid`, les tailles sont bornées et vérifiées.

use super::client::Session;
use super::{encode, split_frame, Library, Request, BLOCK, MAX_LIST};
use crate::notes::valid_uuid;
use crate::recorder::AppEvent;
use iroh::endpoint::Connection;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Écritures en attente par joueur, au plus.
const MAX_QUEUE: usize = 500;
const MAX_PINNED: usize = 500;
const MAX_FETCHED: usize = 5000;
/// Taille maximale crédible d'une vidéo (au-delà : ignorée).
const MAX_VIDEO: u64 = 64 << 30;
/// Téléchargement automatique : vidéos des 30 derniers jours seulement.
const AUTO_WINDOW_MS: f64 = 30.0 * 86_400_000.0;
/// Joueur en partie (lectures suspendues) : nouvel essai après ce délai.
const IN_GAME_RETRY: Duration = Duration::from_secs(60);
/// Délai maximal d'une requête du téléchargeur ou de la file.
const CALL_TIMEOUT: Duration = Duration::from_secs(60);

// ---------------------------------------------------------------- Chemins

/// Nom du dossier d'un joueur (16 premiers caractères de son identité, comme
/// `Session::thumb_dir`). `None` si l'identité n'est pas un code valide.
fn key(peer: &str) -> Option<String> {
    (!peer.is_empty() && peer.chars().all(|c| c.is_ascii_alphanumeric())).then(|| peer[..16.min(peer.len())].to_string())
}

fn root() -> &'static Path {
    &crate::paths::get().remote_cache
}

fn dir_of(k: &str) -> PathBuf {
    root().join(k)
}

/// Dossier des vidéos téléchargées d'un joueur (servi par le proxy local).
pub fn videos_dir(peer: &str) -> Option<PathBuf> {
    key(peer).map(|k| dir_of(&k).join("videos"))
}

fn final_name(uuid: &str) -> String {
    format!("{uuid}.mp4")
}

fn part_name(uuid: &str) -> String {
    format!("{uuid}.mp4.part")
}

// ---------------------------------------------------------------- État global

#[derive(Serialize, Deserialize, Clone, Debug)]
struct PeerState {
    /// Vidéos demandées à la main par le coach (priorité 2).
    #[serde(default)]
    pinned: Vec<String>,
    /// Vidéos déjà téléchargées une fois : jamais reprises automatiquement.
    #[serde(default)]
    fetched: Vec<String>,
    /// Dernière bibliothèque reçue (ms).
    #[serde(default)]
    last_seen_ms: f64,
    /// Relève automatique permise : la dernière connexion n'a pas eu besoin
    /// de l'accord du joueur.
    #[serde(default = "yes")]
    auto: bool,
}

fn yes() -> bool {
    true
}

impl Default for PeerState {
    fn default() -> Self {
        Self { pinned: vec![], fetched: vec![], last_seen_ms: 0.0, auto: true }
    }
}

/// Téléchargements d'un joueur.
#[derive(Clone, Debug, Default)]
pub struct Job {
    /// Vidéo en cours.
    pub uuid: Option<String>,
    pub done: u64,
    pub total: u64,
    /// Raison d'une pause (joueur en partie, place insuffisante).
    pub paused: Option<String>,
    /// Occupé (bibliothèque reçue, plan en cours ou téléchargement).
    running: bool,
    /// Tâche de téléchargement vivante.
    task: bool,
}

#[derive(Default)]
struct Mgr {
    auto: AtomicBool,
    cap: AtomicU64,
    /// Vidéo ouverte dans le lecteur : (clé du joueur, uuid).
    playing: Mutex<Option<(String, String)>>,
    jobs: Mutex<HashMap<String, Job>>,
    /// Re-planifier au prochain bloc (vidéo choisie, réglages).
    replan: AtomicBool,
    states: Mutex<HashMap<String, PeerState>>,
    queues: Mutex<HashMap<String, Vec<Request>>>,
    flushing: Mutex<HashSet<String>>,
    libs: Mutex<HashMap<String, Option<Arc<Library>>>>,
    /// Vidéos complètes : clé → uuid → taille. `None` : disque pas encore lu.
    have: Mutex<Option<HashMap<String, HashMap<String, u64>>>>,
    /// Octets occupés (complets + `.part`).
    used: AtomicU64,
    version: AtomicU64,
    loaded: Mutex<HashMap<String, Instant>>,
    peers: AtomicUsize,
    /// Écritures des fichiers d'état et de file.
    io: Mutex<()>,
}

fn mgr() -> &'static Mgr {
    static M: OnceLock<Mgr> = OnceLock::new();
    M.get_or_init(|| {
        let m = Mgr::default();
        m.auto.store(true, Ordering::Relaxed);
        m.cap.store(20_000_000_000, Ordering::Relaxed);
        m
    })
}

fn bump() {
    mgr().version.fetch_add(1, Ordering::Relaxed);
    crate::window::repaint();
}

/// Change à chaque modification visible (téléchargement, bibliothèque, file).
pub fn version() -> u64 {
    mgr().version.load(Ordering::Relaxed)
}

/// Réglages : téléchargement automatique, place maximale (Go).
pub fn configure(auto: bool, cap_gb: f32) {
    let m = mgr();
    let cap = (cap_gb.clamp(1.0, 2000.0) as f64 * 1e9) as u64;
    let old_cap = m.cap.swap(cap, Ordering::Relaxed);
    let old_auto = m.auto.swap(auto, Ordering::Relaxed);
    if cap < old_cap {
        std::thread::spawn(enforce_cap);
    }
    if cap != old_cap || auto != old_auto {
        m.replan.store(true, Ordering::Relaxed);
    }
}

/// Place maximale (octets).
pub fn cap_bytes() -> u64 {
    mgr().cap.load(Ordering::Relaxed)
}

/// Nombre de joueurs suivis (les réglages ne s'affichent que pour un coach).
pub fn set_peer_count(n: usize) {
    mgr().peers.store(n, Ordering::Relaxed);
}

pub fn peer_count() -> usize {
    mgr().peers.load(Ordering::Relaxed)
}

/// Vidéo ouverte dans le lecteur : jamais évincée, et les téléchargements de
/// ce joueur lui laissent le débit tant qu'elle est lue par le réseau.
pub fn set_playing(peer_uuid: Option<(&str, &str)>) {
    let new = peer_uuid.and_then(|(p, u)| key(p).map(|k| (k, u.to_string())));
    let mut cur = mgr().playing.lock().unwrap();
    if *cur != new {
        *cur = new;
    }
}

// ---------------------------------------------------------------- Fichiers d'état

fn read_json<T: for<'a> Deserialize<'a>>(path: &Path, max: u64) -> Option<T> {
    let meta = std::fs::metadata(path).ok()?;
    if meta.len() > max {
        return None;
    }
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

/// Écriture atomique (fichier temporaire puis renommage).
fn write_json<T: Serialize>(path: &Path, v: &T) -> std::io::Result<()> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, encode(v))?;
    std::fs::rename(&tmp, path)
}

fn with_state<R>(k: &str, f: impl FnOnce(&mut PeerState) -> R) -> R {
    let m = mgr();
    let mut states = m.states.lock().unwrap();
    let st = states.entry(k.to_string()).or_insert_with(|| {
        let mut s: PeerState = read_json(&dir_of(k).join("state.json"), 4 << 20).unwrap_or_default();
        s.pinned.retain(|u| valid_uuid(u));
        s.pinned.truncate(MAX_PINNED);
        s.fetched.retain(|u| valid_uuid(u));
        s
    });
    f(st)
}

fn save_state(k: &str) {
    let st = with_state(k, |s| s.clone());
    let _g = mgr().io.lock().unwrap();
    let _ = write_json(&dir_of(k).join("state.json"), &st);
}

fn update_state(k: &str, f: impl FnOnce(&mut PeerState)) {
    with_state(k, f);
    save_state(k);
    bump();
}

// ---------------------------------------------------------------- Bibliothèque hors ligne

/// Dernière bibliothèque reçue de ce joueur (brute, sans la file).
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

/// Bornes sur une bibliothèque relue du disque (venue du joueur à l'origine).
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

/// Appelé par `client` à chaque bibliothèque reçue : sauvée pour le mode hors
/// ligne. `lib` est la bibliothèque brute du joueur.
pub(super) fn on_library(peer: &str, lib: &Library) {
    let Some(k) = key(peer) else { return };
    {
        let _g = mgr().io.lock().unwrap();
        let _ = write_json(&dir_of(&k).join("library.json"), lib);
    }
    mgr().libs.lock().unwrap().insert(k.clone(), Some(Arc::new(lib.clone())));
    mgr().loaded.lock().unwrap().insert(k.clone(), Instant::now());
    // Occupé dès maintenant : la relève ne ferme pas la session avant le plan.
    let current = {
        let mut jobs = mgr().jobs.lock().unwrap();
        let j = jobs.entry(k.clone()).or_default();
        j.running = true;
        j.uuid.clone()
    };
    // `.part` d'une vidéo disparue de la bibliothèque : plus jamais repris.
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

/// Bibliothèque reçue depuis `t` (la relève peut alors fermer la session).
pub fn loaded_since(peer: &str, t: Instant) -> bool {
    key(peer).and_then(|k| mgr().loaded.lock().unwrap().get(&k).copied()).is_some_and(|l| l >= t)
}

/// Dernière bibliothèque reçue (ms), 0 si jamais.
pub fn last_seen_ms(peer: &str) -> f64 {
    key(peer).map(|k| with_state(&k, |s| s.last_seen_ms)).unwrap_or(0.0)
}

/// Relève automatique permise pour ce joueur.
pub fn auto_ok(peer: &str) -> bool {
    key(peer).is_some_and(|k| with_state(&k, |s| s.auto))
}

pub fn set_auto(peer: &str, on: bool) {
    let Some(k) = key(peer) else { return };
    if with_state(&k, |s| s.auto) != on {
        update_state(&k, |s| s.auto = on);
    }
}

// ---------------------------------------------------------------- Index des vidéos en cache

/// Parcourt le cache : (clé, uuid, taille, complet).
fn scan() -> Vec<(String, String, u64, bool)> {
    let mut out = vec![];
    let Ok(peers) = std::fs::read_dir(root()) else { return out };
    for p in peers.flatten() {
        let k = p.file_name().to_string_lossy().to_string();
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

/// Relit l'index sur le disque (occupation, vidéos complètes).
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

fn with_have<R>(f: impl FnOnce(&HashMap<String, HashMap<String, u64>>) -> R) -> R {
    if mgr().have.lock().unwrap().is_none() {
        rescan();
    }
    let empty = HashMap::new();
    let g = mgr().have.lock().unwrap();
    f(g.as_ref().unwrap_or(&empty))
}

/// La vidéo est téléchargée en entier (lisible sans le joueur).
pub fn is_local(peer: &str, uuid: &str) -> bool {
    key(peer).is_some_and(|k| with_have(|h| h.get(&k).is_some_and(|m| m.contains_key(uuid))))
}

/// Progression (0..1) si cette vidéo est en cours de téléchargement.
pub fn progress(peer: &str, uuid: &str) -> Option<f32> {
    let k = key(peer)?;
    let jobs = mgr().jobs.lock().unwrap();
    let j = jobs.get(&k)?;
    (j.uuid.as_deref() == Some(uuid) && j.total > 0).then(|| (j.done as f64 / j.total as f64) as f32)
}

/// Téléchargements en cours chez ce joueur.
pub fn job(peer: &str) -> Option<Job> {
    let k = key(peer)?;
    mgr().jobs.lock().unwrap().get(&k).filter(|j| j.running).cloned()
}

/// Le téléchargeur de ce joueur travaille encore.
pub fn busy(peer: &str) -> bool {
    job(peer).is_some()
}

/// Vidéos prêtes et octets occupés pour ce joueur.
pub fn peer_usage(peer: &str) -> (usize, u64) {
    let Some(k) = key(peer) else { return (0, 0) };
    with_have(|h| h.get(&k).map(|m| (m.len(), m.values().sum())).unwrap_or((0, 0)))
}

/// Octets occupés par tout le cache vidéo.
pub fn used_bytes() -> u64 {
    with_have(|_| ());
    mgr().used.load(Ordering::Relaxed)
}

pub fn cached_count() -> usize {
    with_have(|h| h.values().map(|m| m.len()).sum())
}

pub fn is_pinned(peer: &str, uuid: &str) -> bool {
    key(peer).is_some_and(|k| with_state(&k, |s| s.pinned.iter().any(|u| u == uuid)))
}

/// « Télécharger » : la vidéo passe devant les téléchargements automatiques.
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

/// « Supprimer la copie locale » (ou annuler le téléchargement). La vidéo
/// n'est plus reprise automatiquement.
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

fn remember_fetched(st: &mut PeerState, uuid: &str) {
    if !st.fetched.iter().any(|u| u == uuid) {
        st.fetched.push(uuid.to_string());
        if st.fetched.len() > MAX_FETCHED {
            let extra = st.fetched.len() - MAX_FETCHED;
            st.fetched.drain(..extra);
        }
    }
}

/// « Vider le cache » : toutes les copies locales, sauf la vidéo ouverte.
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

/// « Oublier ce joueur » : tout son cache disparaît (vidéos, miniatures,
/// bibliothèque, file).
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

// ---------------------------------------------------------------- Priorités

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Prio {
    /// Demande de review du joueur.
    Request,
    /// Choisie par le coach (« Télécharger »).
    Pinned,
    /// Nouvelle partie (ou clip), téléchargement automatique.
    Auto,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Want {
    pub uuid: String,
    pub size: u64,
    pub created_ms: f64,
    pub prio: Prio,
}

/// Vidéos à télécharger, dans l'ordre : demandes de review (les plus
/// anciennes d'abord), vidéos choisies par le coach, puis (si `auto`) parties
/// récentes jamais téléchargées ni analysées, puis clips. Les vidéos absentes
/// de la bibliothèque (supprimées), déjà là ou à l'uuid invalide sont exclues.
pub fn plan(lib: &Library, pinned: &[String], fetched: &HashSet<String>, have: &HashSet<String>, auto: bool, now_ms: f64) -> Vec<Want> {
    use crate::db::VideoRow;
    let ok = |v: &&VideoRow| valid_uuid(&v.uuid) && v.size > 0 && (v.size as u64) <= MAX_VIDEO && !have.contains(&v.uuid);
    let by_id: HashMap<&str, &VideoRow> = lib.videos.iter().filter(ok).map(|v| (v.uuid.as_str(), v)).collect();
    let mut out: Vec<Want> = vec![];
    let mut seen: HashSet<&str> = HashSet::new();
    let want = |v: &VideoRow, prio| Want { uuid: v.uuid.clone(), size: v.size as u64, created_ms: v.created_ms, prio };
    let mut reqs: Vec<&crate::notes::ReviewRequest> = lib.requests.iter().collect();
    reqs.sort_by(|a, b| a.created_ms.total_cmp(&b.created_ms));
    for r in reqs {
        if let Some(v) = by_id.get(r.video.as_str()) {
            if seen.insert(v.uuid.as_str()) {
                out.push(want(v, Prio::Request));
            }
        }
    }
    for u in pinned {
        if let Some(v) = by_id.get(u.as_str()) {
            if seen.insert(v.uuid.as_str()) {
                out.push(want(v, Prio::Pinned));
            }
        }
    }
    if auto {
        let reviewed: HashSet<&str> = lib.reviews.iter().map(|r| r.video.as_str()).collect();
        let mut rest: Vec<&VideoRow> = by_id
            .values()
            .copied()
            .filter(|v| !seen.contains(v.uuid.as_str()) && !reviewed.contains(v.uuid.as_str()) && !fetched.contains(&v.uuid))
            .filter(|v| now_ms - v.created_ms <= AUTO_WINDOW_MS)
            .collect();
        // Parties d'abord, puis le reste (clips, replays) ; les plus récentes d'abord.
        rest.sort_by(|a, b| (a.kind != "recording").cmp(&(b.kind != "recording")).then(b.created_ms.total_cmp(&a.created_ms)));
        out.extend(rest.into_iter().map(|v| want(v, Prio::Auto)));
    }
    out
}

// ---------------------------------------------------------------- Éviction

#[derive(Clone, Debug)]
pub struct Cached {
    pub key: String,
    pub uuid: String,
    pub size: u64,
    pub created_ms: f64,
    pub reviewed: bool,
    /// Ouverte, choisie par le coach ou demandée par le joueur : jamais évincée.
    pub protected: bool,
    /// Téléchargement interrompu (`.part`) : évincé en premier.
    pub part: bool,
}

/// Ordre d'éviction : téléchargements interrompus, puis les plus anciennes
/// déjà analysées, puis les plus anciennes.
fn eviction_order(files: &[Cached]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..files.len()).filter(|&i| !files[i].protected).collect();
    order.sort_by(|&a, &b| {
        let (fa, fb) = (&files[a], &files[b]);
        (!fa.part).cmp(&!fb.part).then((!fa.reviewed).cmp(&!fb.reviewed)).then(fa.created_ms.total_cmp(&fb.created_ms))
    });
    order
}

/// Indices des fichiers à supprimer pour que `used + need <= cap`.
/// `older_than` (téléchargement automatique) : seules les vidéos analysées ou
/// plus anciennes que celle à télécharger peuvent partir (pas de va-et-vient).
/// `only` (demande de review d'un joueur) : seuls les fichiers de ce joueur
/// peuvent partir, jamais ceux d'un autre. `None` si la place ne peut pas être faite.
pub fn evict_plan(files: &[Cached], used: u64, need: u64, cap: u64, older_than: Option<f64>, only: Option<&str>) -> Option<Vec<usize>> {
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

/// Fichiers du cache, avec ce que la bibliothèque en dit. Les `.part` comptent
/// dans la place occupée : évinçables, sauf le téléchargement en cours de
/// chaque joueur et `keep` (celui qu'on s'apprête à reprendre).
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

/// Libère de la place pour `need` octets ; `false` si impossible. `only` :
/// voir `evict_plan` ; `keep` : `.part` à garder (vidéo qu'on va reprendre).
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

/// Plafond abaissé : évince jusqu'à repasser dessous, au mieux (les vidéos
/// protégées restent).
fn enforce_cap() {
    if make_room(0, None, None, None) {
        return;
    }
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

// ---------------------------------------------------------------- Requêtes

#[derive(Debug, PartialEq)]
pub enum DlError {
    /// Connexion coupée ou réponse absente : reprise à la reconnexion.
    Transport(String),
    /// Le joueur refuse (vidéo supprimée, version trop ancienne…).
    Refused(String),
    /// Le joueur est en partie et suspend les lectures.
    InGame,
    /// Taille différente de celle annoncée.
    BadSize,
    Io(String),
    /// Une vidéo plus prioritaire attend.
    Stopped,
}

/// Requête au joueur, en distinguant coupure (à réessayer) et refus.
async fn call(conn: &Connection, req: &Request, limit: usize) -> Result<Vec<u8>, DlError> {
    let t = DlError::Transport;
    let go = async {
        let (mut send, mut recv) = conn.open_bi().await.map_err(|e| t(e.to_string()))?;
        send.write_all(&encode(req)).await.map_err(|e| t(e.to_string()))?;
        send.finish().map_err(|e| t(e.to_string()))?;
        let bytes = recv.read_to_end(limit).await.map_err(|e| t(e.to_string()))?;
        if bytes.is_empty() {
            return Err(t("Réponse vide".into()));
        }
        split_frame(bytes).map_err(|e| if e == super::host::IN_GAME { DlError::InGame } else { DlError::Refused(e) })
    };
    tokio::time::timeout(CALL_TIMEOUT, go).await.unwrap_or_else(|_| Err(t("Délai dépassé".into())))
}

// ---------------------------------------------------------------- Téléchargement d'un fichier

/// Télécharge `uuid` (taille annoncée `size`) dans `dir`, en reprenant le
/// `.part` éventuel. `read(offset, len)` lit chez le joueur ; `step(fait)`
/// suit chaque bloc et renvoie `false` pour s'arrêter (le `.part` reste).
pub async fn download_file<R, F>(dir: &Path, uuid: &str, size: u64, mut read: R, mut step: impl FnMut(u64) -> bool) -> Result<PathBuf, DlError>
where
    R: FnMut(u64, u32) -> F,
    F: std::future::Future<Output = Result<Vec<u8>, DlError>>,
{
    if !valid_uuid(uuid) || size == 0 || size > MAX_VIDEO {
        return Err(DlError::Refused("Vidéo invalide".into()));
    }
    let io = |e: std::io::Error| DlError::Io(e.to_string());
    std::fs::create_dir_all(dir).map_err(io)?;
    let done = dir.join(final_name(uuid));
    if std::fs::metadata(&done).is_ok_and(|m| m.len() == size) {
        return Ok(done);
    }
    let part = dir.join(part_name(uuid));
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(&part).map_err(io)?;
    let mut offset = f.metadata().map_err(io)?.len();
    if offset > size {
        f.set_len(0).map_err(io)?;
        offset = 0;
    }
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
    // Le fichier du joueur ne doit pas être plus long que la taille annoncée.
    if !read(size, 1).await?.is_empty() {
        return bad(f);
    }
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

// ---------------------------------------------------------------- Téléchargeur par joueur

/// Lance le téléchargeur de ce joueur s'il ne tourne pas déjà : un seul
/// téléchargement à la fois par joueur, un bloc en vol.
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
        let mut jobs = mgr().jobs.lock().unwrap();
        let paused = jobs.get(&k).and_then(|j| j.paused.clone()).filter(|_| s.connection().is_some());
        jobs.insert(k, Job { paused, ..Default::default() });
        drop(jobs);
        bump();
    });
}

fn set_job(k: &str, f: impl FnOnce(&mut Job)) {
    let mut jobs = mgr().jobs.lock().unwrap();
    f(jobs.entry(k.to_string()).or_default());
}

/// Le lecteur lit en ce moment une autre vidéo de ce joueur par le réseau.
fn streaming(k: &str, uuid: &str) -> bool {
    let p = mgr().playing.lock().unwrap().clone();
    p.is_some_and(|(pk, pu)| pk == k && pu != uuid && !with_have(|h| h.get(k).is_some_and(|m| m.contains_key(&pu))))
}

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
        // Première vidéo pour laquelle il y a (ou on peut faire) de la place.
        let mut next = None;
        let mut full = false;
        for w in wants {
            let partial = std::fs::metadata(dir.join(part_name(&w.uuid))).map(|m| m.len()).unwrap_or(0).min(w.size);
            let older = (w.prio == Prio::Auto).then_some(w.created_ms);
            // Ce que le joueur décide (demande de review) ou annonce (dates des
            // nouvelles parties) ne prend jamais la place des vidéos d'un autre
            // joueur : seul un choix du coach le peut.
            let only = (w.prio != Prio::Pinned).then_some(k);
            if make_room(w.size - partial, older, only, Some((k, w.uuid.as_str()))) {
                next = Some(w);
                break;
            }
            full |= w.prio != Prio::Auto;
        }
        set_job(k, |j| j.paused = full.then(|| "Place insuffisante".to_string()));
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
                // Le coach regarde une autre vidéo par le réseau : elle passe d'abord.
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
                // Le joueur a choisi de suspendre les lectures pendant ses parties.
                set_job(k, |j| j.paused = Some("Le joueur est en partie".into()));
                rescan();
                let until = Instant::now() + IN_GAME_RETRY;
                while Instant::now() < until {
                    if s.is_closing() || s.connection().is_none() {
                        return;
                    }
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            }
            Err(DlError::Transport(_)) => {
                rescan();
                return;
            }
            Err(DlError::Refused(_)) | Err(DlError::BadSize) => {
                // Vidéo supprimée ou modifiée chez le joueur : on n'insiste pas.
                let _ = std::fs::remove_file(dir.join(part_name(&w.uuid)));
                update_state(k, |st| {
                    st.pinned.retain(|u| *u != w.uuid);
                    remember_fetched(st, &w.uuid);
                });
                rescan();
            }
            Err(DlError::Io(e)) => {
                set_job(k, |j| j.paused = Some(format!("Écriture impossible : {e}")));
                rescan();
                return;
            }
        }
    }
}

// ---------------------------------------------------------------- File hors ligne

fn queue_path(k: &str) -> PathBuf {
    dir_of(k).join("queue.json")
}

fn with_queue<R>(k: &str, f: impl FnOnce(&mut Vec<Request>) -> R) -> R {
    let m = mgr();
    let mut qs = m.queues.lock().unwrap();
    let q = qs.entry(k.to_string()).or_insert_with(|| {
        let mut q: Vec<Request> = read_json(&queue_path(k), 16 << 20).unwrap_or_default();
        q.retain(queueable);
        q.truncate(MAX_QUEUE);
        q
    });
    f(q)
}

fn save_queue(k: &str) {
    let q = with_queue(k, |q| q.clone());
    let _g = mgr().io.lock().unwrap();
    if q.is_empty() {
        let _ = std::fs::remove_file(queue_path(k));
    } else {
        let _ = write_json(&queue_path(k), &q);
    }
}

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

/// Ajoute une écriture à la file en fusionnant ce qui peut l'être (annotation
/// ajoutée puis retirée = rien ; dernière version d'une note ou d'une analyse).
/// `false` si elle ne peut pas attendre ou si la file est pleine.
pub fn push(q: &mut Vec<Request>, req: Request) -> bool {
    if !queueable(&req) {
        return false;
    }
    match &req {
        Request::Unannotate { id } => {
            if let Some(i) = q.iter().position(|r| matches!(r, Request::Annotate { a } if a.id == *id)) {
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

/// Met une écriture en file pour ce joueur ; `false` si elle ne peut pas
/// attendre (elle est alors signalée comme non envoyée).
pub fn queue(peer: &str, req: &Request) -> bool {
    let Some(k) = key(peer) else { return false };
    let ok = with_queue(&k, |q| push(q, req.clone()));
    if ok {
        save_queue(&k);
        bump();
    }
    ok
}

/// Écritures en attente pour ce joueur.
pub fn pending(peer: &str) -> usize {
    key(peer).map(|k| with_queue(&k, |q| q.len())).unwrap_or(0)
}

/// Reporte les écritures en attente sur une bibliothèque (affichage hors ligne).
pub fn apply_pending(peer: &str, lib: &mut Library) {
    let Some(k) = key(peer) else { return };
    let q = with_queue(&k, |q| q.clone());
    if !q.is_empty() {
        apply(lib, &q, &super::my_code());
    }
}

fn apply(lib: &mut Library, q: &[Request], me: &str) {
    for r in q {
        match r {
            Request::Annotate { a } => {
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

/// Envoie la file au joueur, dans l'ordre. Une écriture refusée (vidéo
/// supprimée) est abandonnée ; une coupure arrête l'envoi (reprise plus tard).
pub(super) async fn flush(s: &Arc<Session>) {
    let Some(k) = key(&s.id) else { return };
    if !mgr().flushing.lock().unwrap().insert(k.clone()) {
        return;
    }
    let mut refused = 0usize;
    loop {
        let Some(conn) = s.connection() else { break };
        let Some(req) = with_queue(&k, |q| q.first().cloned()) else { break };
        let res = call(&conn, &req, 64 * 1024).await;
        let drop_it = matches!(res, Err(DlError::Refused(_)));
        if res.is_err() && !drop_it {
            break;
        }
        refused += drop_it as usize;
        with_queue(&k, |q| {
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
            "Une modification faite hors ligne a été refusée par le joueur (vidéo supprimée ?)".to_string()
        } else {
            format!("{refused} modifications faites hors ligne ont été refusées par le joueur (vidéos supprimées ?)")
        };
        s.notify_app(AppEvent::Info(msg));
    }
}

/// Envoie la file en arrière-plan (écriture ajoutée pendant un envoi).
pub(super) fn flush_soon(s: &Arc<Session>) {
    let s = s.clone();
    super::runtime().spawn(async move { flush(&s).await });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::VideoRow;
    use crate::notes::ReviewRequest;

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

    const DAY: f64 = 86_400_000.0;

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
        // Sans téléchargement automatique : demandes et choix du coach seulement.
        let ids: Vec<String> = plan(&lib, &pinned, &fetched, &have, false, now).into_iter().map(|w| w.uuid).collect();
        assert_eq!(ids, ["asked", "pinned"]);
    }

    fn cached(uuid: &str, size: u64, created_ms: f64, reviewed: bool, protected: bool) -> Cached {
        Cached { key: "k".into(), uuid: uuid.into(), size, created_ms, reviewed, protected, part: false }
    }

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
        // Assez de place : rien à faire.
        assert_eq!(evict_plan(&files, 50, 10, 100, None, None), Some(vec![]));
        // 50 + 25 > 60 : 15 octets à libérer → les deux analysées, la plus ancienne d'abord.
        assert_eq!(names(evict_plan(&files, 50, 25, 60, None, None).unwrap()), ["c-reviewed-old", "b-reviewed-new"]);
        // Plus encore : puis la plus ancienne non analysée.
        assert_eq!(names(evict_plan(&files, 50, 35, 60, None, None).unwrap()), ["c-reviewed-old", "b-reviewed-new", "a-old"]);
        // La vidéo ouverte ne part jamais : impossible.
        assert_eq!(evict_plan(&files, 50, 55, 60, None, None), None);
        // Téléchargement automatique d'une vidéo de t=5 : « e-new » (plus récente) reste.
        assert_eq!(names(evict_plan(&files, 50, 35, 60, Some(5.0), None).unwrap()), ["c-reviewed-old", "b-reviewed-new", "a-old"]);
        assert_eq!(evict_plan(&files, 50, 45, 60, Some(5.0), None), None);
        // Plus grand que le plafond : jamais.
        assert_eq!(evict_plan(&[], 0, 101, 100, None, None), None);
    }

    #[test]
    fn requests_never_evict_another_player_and_parts_go_first() {
        let other = |uuid: &str, size, part: bool| Cached { key: "autre".into(), part, reviewed: !part, ..cached(uuid, size, 1.0, true, false) };
        let files = vec![cached("mine", 10, 5.0, false, false), other("theirs", 10, false), other("orphan", 10, true)];
        let names = |idx: Vec<usize>| idx.into_iter().map(|i| files[i].uuid.clone()).collect::<Vec<_>>();
        // Sans restriction : le `.part` d'abord, puis l'analysée.
        assert_eq!(names(evict_plan(&files, 30, 15, 30, None, None).unwrap()), ["orphan", "theirs"]);
        // Demande de review de « k » : seuls ses fichiers peuvent partir.
        assert_eq!(names(evict_plan(&files, 30, 10, 30, None, Some("k")).unwrap()), ["mine"]);
        assert_eq!(evict_plan(&files, 30, 15, 30, None, Some("k")), None);
        // Un `.part` plus récent que la vidéo automatique part quand même.
        assert_eq!(names(evict_plan(&files, 30, 5, 30, Some(0.0), None).unwrap()), ["orphan"]);
    }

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

    #[test]
    fn queue_merges_and_caps() {
        let mut q = vec![];
        assert!(push(&mut q, Request::Annotate { a: ann("a1") }));
        assert!(push(&mut q, Request::Annotate { a: ann("a2") }));
        // Ajoutée puis retirée hors ligne : rien à envoyer.
        assert!(push(&mut q, Request::Unannotate { id: "a1".into() }));
        assert_eq!(q, vec![Request::Annotate { a: ann("a2") }]);
        // Retrait d'une annotation déjà chez le joueur : gardé.
        assert!(push(&mut q, Request::Unannotate { id: "old".into() }));
        // Analyse cochée puis décochée : seule la dernière part.
        assert!(push(&mut q, Request::Review { uuid: "v".into(), done: true, homework: "x".into() }));
        assert!(push(&mut q, Request::Review { uuid: "v".into(), done: false, homework: String::new() }));
        assert_eq!(q.len(), 3);
        assert_eq!(q[2], Request::Review { uuid: "v".into(), done: false, homework: String::new() });
        // Lecture, liste : ne peuvent pas attendre.
        assert!(!push(&mut q, Request::List));
        assert!(!push(&mut q, Request::Read { uuid: "v".into(), offset: 0, len: 1 }));
        // Plafond.
        let mut q = vec![];
        for i in 0..MAX_QUEUE {
            assert!(push(&mut q, Request::Annotate { a: ann(&format!("x{i}")) }));
        }
        assert!(!push(&mut q, Request::Annotate { a: ann("trop") }));
        assert_eq!(q.len(), MAX_QUEUE);
    }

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

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("cl-offline-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    fn block_on<F: std::future::Future>(f: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(f)
    }

    fn slice(d: &[u8], off: u64, len: u32) -> Vec<u8> {
        let s = (off as usize).min(d.len());
        let e = (s + len as usize).min(d.len());
        d[s..e].to_vec()
    }

    #[test]
    fn downloads_resume_from_part_and_check_size() {
        let dir = tmp("dl");
        let size = (BLOCK * 2 + 777) as usize;
        let data: Vec<u8> = (0..size).map(|i| (i % 253) as u8).collect();
        // Première tentative interrompue après le premier bloc.
        let r = block_on(download_file(&dir, "vid-1", size as u64, |off, len| std::future::ready(Ok(slice(&data, off, len))), |_| false));
        assert_eq!(r, Err(DlError::Stopped));
        assert_eq!(std::fs::metadata(dir.join("vid-1.mp4.part")).unwrap().len(), BLOCK);
        // Reprise : seuls les blocs manquants sont lus (+ la vérification de fin).
        let reads = std::cell::RefCell::new(vec![]);
        let read = |off, len| {
            reads.borrow_mut().push(off);
            std::future::ready(Ok(slice(&data, off, len)))
        };
        let path = block_on(download_file(&dir, "vid-1", size as u64, read, |_| true)).unwrap();
        assert_eq!(*reads.borrow(), [BLOCK, 2 * BLOCK, size as u64]);
        assert_eq!(std::fs::read(&path).unwrap(), data);
        assert!(!dir.join("vid-1.mp4.part").exists());
        // Déjà là : rien n'est relu.
        let r = block_on(download_file(&dir, "vid-1", size as u64, |_, _| std::future::ready(Err(DlError::Stopped)), |_| true));
        assert_eq!(r, Ok(path));

        // Fichier plus long que la taille annoncée : refusé, rien de gardé.
        let r = block_on(download_file(&dir, "vid-2", 100, |off, len| std::future::ready(Ok(slice(&data, off, len))), |_| true));
        assert_eq!(r, Err(DlError::BadSize));
        assert!(!dir.join("vid-2.mp4").exists() && !dir.join("vid-2.mp4.part").exists());
        // Plus court : refusé aussi.
        let short = &data[..1000];
        let r = block_on(download_file(&dir, "vid-3", 5000, |off, len| std::future::ready(Ok(slice(short, off, len))), |_| true));
        assert_eq!(r, Err(DlError::BadSize));
        // Coupure : le .part reste pour la reprise.
        let cut = |off: u64, _| std::future::ready(if off == 0 { Ok(vec![1; BLOCK as usize]) } else { Err(DlError::Transport("coupé".into())) });
        let r = block_on(download_file(&dir, "vid-4", size as u64, cut, |_| true));
        assert_eq!(r, Err(DlError::Transport("coupé".into())));
        assert_eq!(std::fs::metadata(dir.join("vid-4.mp4.part")).unwrap().len(), BLOCK);
        let _ = std::fs::remove_dir_all(dir);
    }

    fn wait<T>(what: &str, secs: u64, mut f: impl FnMut() -> Option<T>) -> T {
        let end = Instant::now() + Duration::from_secs(secs);
        loop {
            if let Some(v) = f() {
                return v;
            }
            assert!(Instant::now() < end, "délai dépassé : {what}");
            std::thread::sleep(Duration::from_millis(100));
        }
    }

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

    fn hash(b: &[u8]) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        b.hash(&mut h);
        h.finish()
    }

    /// Joueur et coach dans le même processus, vraie connexion iroh :
    /// téléchargement complet, lecture locale par le proxy (Range, FFmpeg),
    /// joueur hors ligne → annotation en file → reconnexion → envoyée.
    /// `CL_TEST_VIDEO` : MP4 à servir ; `CL_FFMPEG` : ffmpeg.exe (facultatif).
    #[test]
    #[ignore = "réseau + fichiers de test"]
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

        // Joueur : endpoint global, mode Coach activé.
        let (tx, rx) = std::sync::mpsc::channel();
        host::configure(Notify(tx.clone()), true, "Joueur");
        let player = parse_code(&my_code()).unwrap();
        let player_ep = wait("endpoint joueur", 30, || ENDPOINT.lock().unwrap().clone());
        super::super::runtime().block_on(async { tokio::time::timeout(Duration::from_secs(20), player_ep.online()).await }).expect("joueur en ligne");
        std::thread::sleep(Duration::from_secs(3));

        // Coach : autre identité, accepté une fois pour toutes.
        let coach_ep = super::super::runtime()
            .block_on(iroh::Endpoint::builder(iroh::endpoint::presets::N0).secret_key(iroh::SecretKey::generate()).alpns(vec![ALPN.to_vec()]).bind())
            .unwrap();
        let (ctx, crx) = std::sync::mpsc::channel();
        let ep = coach_ep.clone();
        let s = connect_on(move || Ok(ep), player, "Coach".into(), Notify(ctx)).unwrap();
        let id = wait("demande", 60, || match rx.try_recv() {
            Ok(AppEvent::Coach(CoachEvent::Request { id, .. })) => Some(id),
            _ => None,
        });
        host::decide(&id, host::Decision::Always);
        wait("connexion", 30, || (s.status() == Status::Connected).then_some(()));
        let rows = wait("bibliothèque", 30, || Some(s.rows()).filter(|r| !r.is_empty()));
        let url = rows[0].path.clone();
        assert!(!s.offline());

        // Téléchargement choisi par le coach : fichier identique à la source.
        configure(false, 20.0);
        pin(&s, "vid-1");
        let t = Instant::now();
        wait("téléchargement", 120, || is_local(&s.id, "vid-1").then_some(()));
        eprintln!("téléchargé ({n} octets) en {:?}", t.elapsed());
        let local = videos_dir(&s.id).unwrap().join("vid-1.mp4");
        let copy = std::fs::read(&local).unwrap();
        assert_eq!((copy.len(), hash(&copy)), (bytes.len(), hash(&bytes)), "copie identique");
        assert!(!videos_dir(&s.id).unwrap().join("vid-1.mp4.part").exists());
        assert_eq!(peer_usage(&s.id), (1, n));
        wait("téléchargeur au repos", 10, || (!busy(&s.id)).then_some(()));
        // Bibliothèque gardée sur le disque.
        assert!(p.remote_cache.join(key(&s.id).unwrap()).join("library.json").exists());
        mgr().libs.lock().unwrap().clear();
        assert_eq!(library(&s.id).unwrap().videos.len(), 1);

        // Le joueur coupe le mode Coach : la session passe hors ligne.
        host::configure(Notify(tx.clone()), false, "Joueur");
        wait("coupure", 30, || (s.status() == Status::Lost).then_some(()));
        assert!(s.offline());
        assert_eq!(s.rows().len(), 1, "bibliothèque hors ligne");
        assert_eq!(s.rows()[0].path, url, "même adresse locale");
        // Lecture locale par le proxy, avec Range, sans le joueur.
        let mid = n / 2;
        assert_eq!(http_range(&url, mid, mid + 99_999), bytes[mid as usize..(mid + 100_000) as usize]);
        assert_eq!(http_range(&url, n - 1000, n - 1), bytes[(n - 1000) as usize..]);
        if let Ok(ff) = std::env::var("CL_FFMPEG") {
            let ff = PathBuf::from(ff);
            let probe = crate::ffmpeg::probe(&ff, Path::new(&url)).expect("probe hors ligne");
            let orig = crate::ffmpeg::probe(&ff, &video).unwrap();
            assert_eq!((probe.width, probe.height), (orig.width, orig.height));
            let st = std::process::Command::new(&ff)
                .args(["-hide_banner", "-loglevel", "error", "-ss", "0.5", "-i", &url, "-frames:v", "1", "-f", "null", "-"])
                .status()
                .unwrap();
            assert!(st.success(), "décodage hors ligne après déplacement");
        }

        // Annotations hors ligne : en file (persistée), visibles chez le coach.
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
        s.annotate(ann("off-bad", "inconnue"));
        s.set_reviewed("vid-1", true);
        assert_eq!(pending(&s.id), 3);
        assert!(queue_path(&key(&s.id).unwrap()).exists());
        assert_eq!(s.annotations("vid-1").len(), 1);
        assert!(Db::open(&p.db).unwrap().annotations_of("vid-1").is_empty());

        // Le joueur revient : la file part dans l'ordre, l'écriture refusée est abandonnée.
        host::configure(Notify(tx), true, "Joueur");
        s.reconnect();
        wait("reconnexion", 60, || (s.status() == Status::Connected).then_some(()));
        let saved = wait("annotation arrivée", 20, || Db::open(&p.db).unwrap().annotations_of("vid-1").into_iter().next());
        assert_eq!((saved.id.as_str(), saved.author_id.as_str()), ("off-1", id_string(&coach_ep.id()).as_str()));
        wait("analyse arrivée", 20, || Db::open(&p.db).unwrap().reviews().into_iter().next());
        wait("file vide", 20, || (pending(&s.id) == 0).then_some(()));
        assert!(!queue_path(&key(&s.id).unwrap()).exists());
        let info = wait("refus signalé", 10, || match crx.try_recv() {
            Ok(AppEvent::Info(m)) => Some(m),
            _ => None,
        });
        assert!(info.contains("refusée"), "{info}");

        // « Oublier ce joueur » : tout le cache disparaît.
        s.disconnect();
        forget(&s.id);
        assert!(!p.remote_cache.join(key(&s.id).unwrap()).exists());
        assert_eq!(peer_usage(&s.id), (0, 0));
        let _ = std::fs::remove_dir_all(dir);
    }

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
