//! Côté joueur : accepte les coachs et sert la bibliothèque en lecture seule.
//!
//! Seuls les fichiers des vidéos de la base (hors corbeille) sont servis, par
//! leur uuid : un coach ne peut jamais demander un chemin. Toute requête autre
//! que `Hello` exige une session acceptée sur cette connexion.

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

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Decision {
    Refuse,
    Once,
    Always,
}

#[derive(Default)]
struct Host {
    enabled: AtomicBool,
    /// Une partie est en cours : la lecture des vidéos est suspendue.
    in_game: AtomicBool,
    /// Le joueur a choisi de suspendre la lecture pendant ses parties.
    pause_in_game: AtomicBool,
    notify: Mutex<Option<Notify>>,
    name: Mutex<String>,
    /// Par coach : (n° de connexion, …). Le numéro évite qu'une ancienne
    /// connexion qui se termine efface la nouvelle du même coach.
    pending: Mutex<HashMap<String, (u64, oneshot::Sender<Decision>)>>,
    sessions: Mutex<HashMap<String, (u64, String, Connection)>>,
    /// Demandes de visionnage ensemble en attente (coach → (n° de connexion, réponse)).
    live_pending: Mutex<HashMap<String, (u64, oneshot::Sender<bool>)>>,
    /// Visionnage ensemble en cours : (coach, n° de connexion, connexion).
    live: Mutex<Option<(String, u64, Connection)>>,
    /// Version de la bibliothèque : change à chaque modification, ce qui vide
    /// les chemins mémorisés par les connexions.
    library_gen: AtomicU64,
}

fn host() -> &'static Host {
    static H: OnceLock<Host> = OnceLock::new();
    H.get_or_init(Host::default)
}

fn notify(ev: CoachEvent) {
    if let Some(n) = host().notify.lock().unwrap().as_ref() {
        n.send(ev);
    }
}

/// Réglages venant de l'app : canal d'événements, activation, nom affiché.
/// Désactiver coupe les sessions en cours.
pub fn configure(n: Notify, enabled: bool, name: &str) {
    let h = host();
    *h.notify.lock().unwrap() = Some(n);
    *h.name.lock().unwrap() = name.to_string();
    let was = h.enabled.swap(enabled, Ordering::Relaxed);
    if enabled && !was {
        // L'endpoint publie l'adresse du joueur : il doit exister pour être joignable.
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
        for (id, (_, tx)) in h.pending.lock().unwrap().drain() {
            let _ = tx.send(Decision::Refuse);
            notify(CoachEvent::RequestClosed { id });
        }
        notify(CoachEvent::SessionsChanged);
    }
}

fn notify_error(e: &str) {
    if let Some(n) = host().notify.lock().unwrap().as_ref() {
        n.app(crate::recorder::AppEvent::Error(e.to_string()));
    }
}

/// Message renvoyé au coach pendant une partie du joueur.
pub const IN_GAME: &str = "Le joueur est en partie : lecture en pause jusqu'à la fin";

pub fn set_in_game(on: bool) {
    host().in_game.store(on, Ordering::Relaxed);
}

/// Réglage du joueur : suspendre la lecture pendant ses parties (désactivé par
/// défaut, la lecture coûte très peu au jeu).
pub fn set_pause_in_game(on: bool) {
    host().pause_in_game.store(on, Ordering::Relaxed);
}

fn reads_paused() -> bool {
    let h = host();
    h.in_game.load(Ordering::Relaxed) && h.pause_in_game.load(Ordering::Relaxed)
}

/// Réponse du joueur à une proposition de visionnage ensemble.
pub fn live_answer(id: &str, yes: bool) {
    if let Some((_, tx)) = host().live_pending.lock().unwrap().remove(id) {
        let _ = tx.send(yes);
    }
}

/// Envoie un message au coach du visionnage en cours (sans attendre).
pub fn live_send(m: LiveMsg) {
    let Some((_, _, conn)) = host().live.lock().unwrap().clone() else { return };
    super::runtime().spawn(async move {
        if let Ok(mut s) = conn.open_uni().await {
            let _ = s.write_all(&encode(&m)).await;
            let _ = s.finish();
        }
    });
}

#[cfg(test)]
pub fn live_peer_for_test() -> Option<String> {
    host().live.lock().unwrap().as_ref().map(|(id, ..)| id.clone())
}

/// Termine le visionnage ensemble (prévient le coach).
pub fn live_stop() {
    live_send(LiveMsg::Stop);
    host().live.lock().unwrap().take();
}

/// Réponse du joueur à une demande.
pub fn decide(id: &str, d: Decision) {
    if let Some((_, tx)) = host().pending.lock().unwrap().remove(id) {
        let _ = tx.send(d);
    }
}

/// Coachs connectés : (id, nom).
pub fn sessions() -> Vec<(String, String)> {
    let mut v: Vec<_> = host().sessions.lock().unwrap().iter().map(|(id, (_, n, _))| (id.clone(), n.clone())).collect();
    v.sort();
    v
}

pub fn disconnect(id: &str) {
    if let Some((_, _, conn)) = host().sessions.lock().unwrap().remove(id) {
        conn.close(2u32.into(), b"bye");
    }
    notify(CoachEvent::SessionsChanged);
}

pub fn disconnect_all() {
    let ids: Vec<String> = host().sessions.lock().unwrap().keys().cloned().collect();
    for id in ids {
        disconnect(&id);
    }
}

/// Bornes contre l'inondation (M2) : connexions ouvertes, requêtes en cours
/// par connexion, demandes d'accès affichées.
const MAX_CONNS: usize = 64;
const MAX_STREAMS: usize = 16;
const MAX_PENDING: usize = 3;

pub(super) async fn accept_loop(ep: Endpoint) {
    static CONNS: AtomicUsize = AtomicUsize::new(0);
    struct Slot;
    impl Drop for Slot {
        fn drop(&mut self) {
            CONNS.fetch_sub(1, Ordering::Relaxed);
        }
    }
    while let Some(incoming) = ep.accept().await {
        if CONNS.fetch_add(1, Ordering::Relaxed) >= MAX_CONNS {
            CONNS.fetch_sub(1, Ordering::Relaxed);
            drop(incoming); // refusée
            continue;
        }
        let slot = Slot;
        tokio::spawn(async move {
            let _slot = slot;
            let Ok(conn) = incoming.await else { return };
            // Avis : indépendants du mode Coach (contacts déjà liés).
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

/// État d'une connexion de coach.
struct Peer {
    id: String,
    /// Numéro unique de la connexion.
    n: u64,
    conn: Connection,
    accepted: AtomicBool,
    /// Le coach comprend les formes ajoutées en 1.4.2 (texte, rectangle, ligne).
    new_shapes: AtomicBool,
    /// Chemins des vidéos déjà servies, valables pour une version de la bibliothèque.
    files: Mutex<(u64, HashMap<String, PathBuf>)>,
}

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
    loop {
        tokio::select! {
            s = conn.accept_bi() => {
                let Ok((mut send, mut recv)) = s else { break };
                let Ok(permit) = streams.clone().try_acquire_owned() else {
                    // Trop de requêtes en même temps : flux abandonné, sans attendre.
                    drop((send, recv));
                    continue;
                };
                let peer = peer.clone();
                tokio::spawn(async move {
                    let _permit = permit;
                    let reply = match recv.read_to_end(MAX_REQUEST).await {
                        Ok(bytes) => match decode::<Request>(&bytes) {
                            Ok(req) => handle(&peer, req).await,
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
    // Connexion terminée : session, demandes et visionnage éventuels retirés.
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

/// Retire `id` seulement si l'entrée appartient bien à cette connexion.
fn remove_if<V>(map: &Mutex<HashMap<String, V>>, id: &str, mine: impl Fn(&V) -> bool) -> bool {
    let mut m = map.lock().unwrap();
    if m.get(id).is_some_and(mine) {
        m.remove(id);
        return true;
    }
    false
}

async fn handle(peer: &Arc<Peer>, req: Request) -> Vec<u8> {
    match req {
        Request::Hello { name, version } => {
            peer.new_shapes.store(at_least(&version, [1, 4, 2]), Ordering::Relaxed);
            ok_frame(&encode(&hello(peer, clean_name(&name)).await))
        }
        _ if !peer.accepted.load(Ordering::Relaxed) => err_frame("Accès non autorisé"),
        // Mode Coach coupé entre-temps : plus rien n'est servi (M1).
        _ if !host().enabled.load(Ordering::Relaxed) => {
            peer.conn.close(1u32.into(), b"disabled");
            err_frame("Mode Coach désactivé")
        }
        Request::List => {
            let mut lib = tokio::task::spawn_blocking(library).await.unwrap_or_default();
            // Une 1.4.0/1.4.1 refuserait toute la liste à cause d'une forme inconnue.
            if !peer.new_shapes.load(Ordering::Relaxed) {
                lib.annotations.retain(|a| a.shape.is_v1());
            }
            // Chaque coach ne voit que ses propres analyses, notes et dessins
            // (et ceux du joueur), jamais ceux des autres coachs.
            lib.reviews.retain(|r| r.coach_id == peer.id);
            lib.notes.retain(|n| n.author_id.is_empty() || n.author_id == peer.id);
            lib.annotations.retain(|a| a.author_id.is_empty() || a.author_id == peer.id);
            // Demandes de review : seulement celles adressées à ce coach (ou à
            // tous), sans la liste des autres destinataires ; les questions
            // horodatées d'une demande qui ne le vise pas restent cachées.
            let hidden = hidden_requests(&lib.requests, &peer.id);
            lib.requests.retain(|r| !hidden.contains(&r.video));
            for r in &mut lib.requests {
                r.to.clear();
            }
            lib.notes.retain(|n| !(n.kind == crate::notes::NoteKind::Ask && n.author_id.is_empty() && hidden.contains(&n.video)));
            ok_frame(&encode(&lib))
        }
        Request::Thumb { uuid } => match file_of(peer, &uuid) {
            Some(_) => match tokio::fs::read(paths::get().thumbs.join(format!("{uuid}.jpg"))).await {
                Ok(b) => ok_frame(&b),
                Err(_) => err_frame("Pas de miniature"),
            },
            None => err_frame("Vidéo inconnue"),
        },
        Request::Read { .. } if reads_paused() => err_frame(IN_GAME),
        Request::Read { uuid, offset, len } => match file_of(peer, &uuid) {
            Some(path) => {
                let len = (len as u64).min(BLOCK) as usize;
                match tokio::task::spawn_blocking(move || read_at(&path, offset, len)).await {
                    Ok(Ok(b)) => ok_frame(&b),
                    _ => err_frame("Lecture impossible"),
                }
            }
            None => err_frame("Vidéo inconnue"),
        },
        Request::Annotate { mut a } => {
            if file_of(peer, &a.video).is_none() {
                return err_frame("Vidéo inconnue");
            }
            if let Err(e) = crate::annotate::validate(&a) {
                return err_frame(e);
            }
            // L'auteur est celui de la connexion, jamais celui annoncé.
            let name = session_name(peer);
            a.author_id = peer.id.clone();
            a.author = name.clone();
            a.created_ms = crate::db::now_ms();
            let video = a.video.clone();
            // Nombre d'annotations borné par coach et par vidéo (M3).
            let saved = tokio::task::spawn_blocking(move || {
                let db = Db::open(&paths::get().db).map_err(|_| "Annotation non enregistrée")?;
                if db.annotation_count(&a.video, &a.author_id) >= MAX_COACH_ANNOTATIONS {
                    return Err("Trop d'annotations sur cette vidéo (500 au maximum)");
                }
                db.add_annotation(&a).map_err(|_| "Annotation non enregistrée")
            })
            .await
            .unwrap_or(Err("Annotation non enregistrée"));
            if let Err(e) = saved {
                return err_frame(e);
            }
            notify(CoachEvent::AnnotationsChanged { video, by: Some(name) });
            ok_frame(b"")
        }
        Request::Unannotate { id } => {
            let author = peer.id.clone();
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
                return err_frame("Vidéo inconnue");
            }
            let name = session_name(peer);
            let homework = notes::clean(&homework, notes::MAX_QUESTION);
            let (id, video, n2) = (peer.id.clone(), uuid.clone(), name.clone());
            let saved = tokio::task::spawn_blocking(move || {
                let db = Db::open(&paths::get().db)?;
                db.set_review(&video, &id, &n2, done)?;
                if done {
                    // 1.6.0 : devoir, et la demande de review du joueur est close
                    // au nom de ce coach : rouverte s'il annule son analyse.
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
                _ => err_frame("Enregistrement impossible chez le joueur"),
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
                let db = Db::open(&paths::get().db).map_err(|_| "Enregistrement impossible chez le joueur")?;
                // Seulement le devoir d'une analyse de ce coach.
                if !db.reviews().iter().any(|r| r.video == video && r.coach_id == id) {
                    return Err("Analyse inconnue");
                }
                db.set_homework_kept(&video, &id, kept).map_err(|_| "Enregistrement impossible chez le joueur")
            })
            .await;
            match saved {
                Ok(Ok(())) => {
                    notify(CoachEvent::HomeworkJudged { video: uuid });
                    ok_frame(b"")
                }
                Ok(Err(e)) => err_frame(e),
                Err(_) => err_frame("Enregistrement impossible chez le joueur"),
            }
        }
    }
}

/// Nom de session du coach (celui accepté par le joueur).
fn session_name(peer: &Peer) -> String {
    host().sessions.lock().unwrap().get(&peer.id).map(|(_, n, _)| n.clone()).unwrap_or_else(|| "Coach".into())
}

/// Note d'un coach (1.6.0) : vérifiée, signée du nom de la connexion,
/// limitée aux notes libres et points clés, plafonnée par vidéo.
async fn note(peer: &Arc<Peer>, mut n: Note) -> Vec<u8> {
    if let Err(e) = notes::validate(&n) {
        return err_frame(e);
    }
    if !matches!(n.kind, NoteKind::Note | NoteKind::Key) {
        return err_frame("Type de note non autorisé");
    }
    if file_of(peer, &n.video).is_none() {
        return err_frame("Vidéo inconnue");
    }
    let name = session_name(peer);
    n.author_id = peer.id.clone();
    n.author = name.clone();
    n.created_ms = crate::db::now_ms();
    let video = n.video.clone();
    let saved = tokio::task::spawn_blocking(move || {
        let db = Db::open(&paths::get().db).map_err(|_| "Note non enregistrée")?;
        match db.note_owner(&n.id) {
            Some((author, v)) if author != n.author_id || v != n.video => return Err("Note inconnue"),
            Some(_) => {}
            None if db.note_count(&n.video, &n.author_id) >= MAX_COACH_NOTES => return Err("Trop de notes sur cette vidéo (300 au maximum)"),
            None => {}
        }
        db.upsert_note(&n).map_err(|_| "Note non enregistrée")
    })
    .await;
    match saved {
        Ok(Ok(())) => {
            notify(CoachEvent::NotesChanged { video, by: Some(name) });
            ok_frame(b"")
        }
        Ok(Err(e)) => err_frame(e),
        Err(_) => err_frame("Note non enregistrée"),
    }
}

/// Notes au plus par coach et par vidéo.
pub const MAX_COACH_NOTES: usize = 300;
pub const MAX_COACH_ANNOTATIONS: usize = 500;

impl Db {
    fn annotation_count(&self, video: &str, author_id: &str) -> usize {
        self.conn
            .query_row("SELECT COUNT(*) FROM annotation WHERE video_uuid = ?1 AND author_id = ?2", [video, author_id], |r| r.get::<_, i64>(0))
            .unwrap_or(0) as usize
    }

    /// Auteur et vidéo d'une note existante.
    fn note_owner(&self, id: &str) -> Option<(String, String)> {
        use rusqlite::OptionalExtension;
        self.conn
            .query_row("SELECT author_id, video_uuid FROM note WHERE id = ?1", [id], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()
            .ok()
            .flatten()
    }
}

/// Le joueur a modifié ses notes sur `video` (ajout, modification, retrait) :
/// les coachs connectés reçoivent la nouvelle liste de ses notes sur cette
/// vidéo. À appeler après chaque écriture locale de notes du joueur.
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
            // Vidéo à la corbeille : plus servie, rien à envoyer.
            db.list().iter().find(|x| x.uuid == v && !x.recycled())?;
            Some((player_notes(db.notes_of(&v)), db.review_requests().into_iter().filter(|r| r.video == v).collect::<Vec<_>>()))
        })
        .await
        .ok()
        .flatten();
        let Some((notes, requests)) = notes else { return };
        for (id, conn) in conns {
            // Questions d'une demande adressée à d'autres coachs : cachées.
            let notes = if hidden_requests(&requests, &id).is_empty() {
                notes.clone()
            } else {
                notes.iter().filter(|n| n.kind != crate::notes::NoteKind::Ask).cloned().collect()
            };
            let msg = encode(&LiveMsg::PlayerNotes { video: video.clone(), notes });
            tokio::spawn(async move {
                // Un coach en 1.5 ignore ce message.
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

/// Vidéos dont la demande de review ne vise pas le coach `peer`.
fn hidden_requests(requests: &[crate::notes::ReviewRequest], peer: &str) -> std::collections::HashSet<String> {
    requests.iter().filter(|r| !r.to.is_empty() && !r.to.iter().any(|t| t == peer)).map(|r| r.video.clone()).collect()
}

/// Notes du joueur (pas celles des coachs), plafonnées.
fn player_notes(all: Vec<Note>) -> Vec<Note> {
    all.into_iter().filter(|n| n.author_id.is_empty()).take(super::MAX_PLAYER_NOTES).collect()
}

/// Visionnage ensemble, côté joueur.
async fn live(peer: &Arc<Peer>, m: LiveMsg) -> Vec<u8> {
    let h = host();
    match m {
        LiveMsg::Start { uuid } => {
            if h.in_game.load(Ordering::Relaxed) {
                return err_frame(IN_GAME);
            }
            if file_of(peer, &uuid).is_none() {
                return err_frame("Vidéo inconnue");
            }
            let name = h.sessions.lock().unwrap().get(&peer.id).map(|(_, n, _)| n.clone()).unwrap_or_else(|| "Coach".into());
            let (tx, rx) = oneshot::channel();
            h.live_pending.lock().unwrap().insert(peer.id.clone(), (peer.n, tx));
            notify(CoachEvent::LiveRequest { id: peer.id.clone(), name, uuid });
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
                return err_frame("Pas de visionnage en cours");
            }
            if m == LiveMsg::Stop {
                h.live.lock().unwrap().take();
            }
            notify(CoachEvent::Live { from: peer.id.clone(), m });
            ok_frame(b"")
        }
        // Le coach annote par `Annotate` ; le reste ne vient que du joueur.
        _ => err_frame("Message inattendu"),
    }
}

fn clean_name(s: &str) -> String {
    super::clean_name(s, "Coach")
}

async fn hello(peer: &Arc<Peer>, name: String) -> HelloReply {
    let me = host().name.lock().unwrap().clone();
    let id = peer.id.clone();
    // Coach « toujours accepté » : nom enregistré à l'acceptation, jamais celui
    // annoncé à la connexion (sinon il pourrait se faire passer pour un autre).
    let known = {
        let id = id.clone();
        tokio::task::spawn_blocking(move || Db::open(&paths::get().db).ok().and_then(|db| db.coaches_allowed().into_iter().find(|(i, _)| *i == id).map(|(_, n)| n)))
            .await
            .ok()
            .flatten()
    };
    let name = match known {
        Some(ref n) => clean_name(n),
        None => name,
    };
    let decision = if known.is_some() {
        Decision::Once
    } else {
        let (tx, rx) = oneshot::channel();
        {
            // Une identité de coach ne coûte rien : on borne les demandes
            // affichées en même temps (M2).
            let mut p = host().pending.lock().unwrap();
            if p.len() >= MAX_PENDING && !p.contains_key(&id) {
                return HelloReply::NoAnswer;
            }
            p.insert(id.clone(), (peer.n, tx));
        }
        notify(CoachEvent::Request { id: id.clone(), name: name.clone() });
        match tokio::time::timeout(DECISION_TIMEOUT, rx).await {
            Ok(Ok(d)) => d,
            _ => {
                remove_if(&host().pending, &id, |(n, _)| *n == peer.n);
                notify(CoachEvent::RequestClosed { id: id.clone() });
                return HelloReply::NoAnswer;
            }
        }
    };
    match decision {
        Decision::Refuse => {
            let conn = peer.conn.clone();
            tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                conn.close(3u32.into(), b"refused");
            });
            HelloReply::Refused
        }
        d => {
            if d == Decision::Always {
                let (id, name) = (id.clone(), name.clone());
                let _ = tokio::task::spawn_blocking(move || Db::open(&paths::get().db).and_then(|db| db.allow_coach(&id, &name))).await;
            }
            if !host().enabled.load(Ordering::Relaxed) {
                return HelloReply::Refused;
            }
            peer.accepted.store(true, Ordering::Relaxed);
            if let Some((_, _, old)) = host().sessions.lock().unwrap().insert(id, (peer.n, name, peer.conn.clone())) {
                old.close(2u32.into(), b"replaced");
            }
            notify(CoachEvent::SessionsChanged);
            HelloReply::Accepted { name: me }
        }
    }
}

/// Version `a.b.c` au moins égale à `min`.
fn at_least(version: &str, min: [u32; 3]) -> bool {
    let mut v = [0u32; 3];
    for (slot, part) in v.iter_mut().zip(version.trim().split('.')) {
        *slot = part.chars().take_while(|c| c.is_ascii_digit()).collect::<String>().parse().unwrap_or(0);
    }
    v >= min
}

/// Vidéos hors corbeille, sans chemin local, et les événements de jeu qui les
/// concernent (deux heures avant leur début pour retrouver le champion).
pub fn library() -> Library {
    let Ok(db) = Db::open(&paths::get().db) else { return Library::default() };
    let videos: Vec<VideoRow> = db
        .list()
        .into_iter()
        .filter(|v| !v.recycled())
        .map(|mut v| {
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
    Library { videos, events, annotations, reviews, notes, requests }
}

/// Chemin d'une vidéo servie (uuid connu, hors corbeille), mis en cache par connexion.
/// Fichier d'une vidéo servie (hors corbeille). Les chemins sont mémorisés
/// jusqu'à la prochaine modification de la bibliothèque : une vidéo mise à la
/// corbeille n'est plus lisible, même si le coach l'avait déjà ouverte.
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
    // Lecture de la base : bloquante, on prévient le runtime (2 fils
    // seulement) pour qu'il ne gèle pas les autres connexions (L7).
    let lookup = || {
        let db = Db::open(&paths::get().db).ok()?;
        db.list().into_iter().find(|v| v.uuid == uuid && !v.recycled()).map(|v| PathBuf::from(v.path))
    };
    let multi = tokio::runtime::Handle::try_current().is_ok_and(|h| h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread);
    let p = if multi { tokio::task::block_in_place(lookup)? } else { lookup()? };
    let mut f = peer.files.lock().unwrap();
    if f.0 == gen {
        f.1.insert(uuid.to_string(), p.clone());
    }
    Some(p)
}

/// La bibliothèque a changé : les coachs connectés la rechargent, et plus
/// aucune lecture ne passe par un chemin mémorisé avant.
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
                // Un coach en 1.4 n'accepte pas ces flux : on n'insiste pas.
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

    #[test]
    fn requests_only_reach_their_coaches() {
        let r = |video: &str, to: &[&str]| crate::notes::ReviewRequest { video: video.into(), question: "?".into(), created_ms: 0.0, to: to.iter().map(|s| s.to_string()).collect() };
        let reqs = [r("tous", &[]), r("lea", &["lea"]), r("max-lea", &["max", "lea"])];
        assert!(hidden_requests(&reqs, "lea").is_empty());
        assert_eq!(hidden_requests(&reqs, "max"), ["lea".to_string()].into_iter().collect());
        assert_eq!(hidden_requests(&reqs, "autre").len(), 2);
    }

    #[test]
    fn versions() {
        assert!(at_least("1.4.2", [1, 4, 2]));
        assert!(at_least("1.10.0", [1, 4, 2]));
        assert!(at_least("2.0", [1, 4, 2]));
        assert!(!at_least("1.4.1", [1, 4, 2]));
        assert!(!at_least("", [1, 4, 2]));
    }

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

    #[test]
    fn names_are_cleaned() {
        assert_eq!(clean_name("  Max\u{0}\n  "), "Max");
        assert_eq!(clean_name(""), "Coach");
        assert_eq!(clean_name(&"x".repeat(100)).len(), 40);
    }
}
