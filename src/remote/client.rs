//! Côté coach : connexion à un joueur, bibliothèque distante, miniatures en
//! cache et proxy de lecture.

use super::proxy::{Fetch, Proxy};
use super::{decode, encode, parse_code, runtime, split_frame, CoachEvent, HelloReply, Library, LiveMsg, Notify, Request, ALPN, DECISION_TIMEOUT, MAX_LIST};
use crate::db::{Db, GameEvent, VideoRow};
use crate::paths;
use crate::recorder::AppEvent;
use iroh::endpoint::Connection;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    Connecting,
    /// Connecté, en attente de l'acceptation du joueur.
    Waiting,
    Connected,
    Refused,
    NoAnswer,
    Failed(String),
    /// La connexion s'est coupée (joueur parti, accès retiré).
    Lost,
}

impl Status {
    pub fn label(&self) -> String {
        match self {
            Status::Connecting => "Connexion…".into(),
            Status::Waiting => "En attente de l'acceptation du joueur…".into(),
            Status::Connected => "Connecté".into(),
            Status::Refused => "Le joueur a refusé l'accès".into(),
            Status::NoAnswer => "Pas de réponse du joueur".into(),
            Status::Failed(e) => e.clone(),
            Status::Lost => "Connexion perdue".into(),
        }
    }
    pub fn busy(&self) -> bool {
        matches!(self, Status::Connecting | Status::Waiting)
    }
}

pub struct Session {
    pub id: String,
    pub name: Mutex<String>,
    pub status: Mutex<Status>,
    library: Mutex<Library>,
    conn: Mutex<Option<Connection>>,
    proxy: Mutex<Option<Proxy>>,
    sizes: Arc<Mutex<HashMap<String, u64>>>,
    closing: AtomicBool,
    /// Prévenu que le joueur est en partie (une fois, jusqu'à la reprise).
    in_game_warned: Arc<AtomicBool>,
    notify: Notify,
    // 1.6.0 offline : reconnexion sur la même session, bibliothèque hors ligne.
    peer: iroh::EndpointId,
    my_name: String,
    endpoint: Mutex<Option<iroh::Endpoint>>,
    /// Numéro de la tentative de connexion en cours (les anciennes se taisent).
    gen: AtomicU64,
    /// Une bibliothèque est affichable (reçue ou relue du disque).
    has_library: AtomicBool,
    /// La dernière connexion a attendu l'accord du joueur.
    asked: AtomicBool,
    /// Une relecture de la bibliothèque à la fois (`reload`) ; `reload_again` :
    /// le joueur l'a encore changée pendant ce temps.
    reloading: AtomicBool,
    reload_again: AtomicBool,
    /// Vidéo regardée ensemble en ce moment (dessins du joueur acceptés).
    live_uuid: Mutex<Option<String>>,
}

/// Miniature reçue : 256 Kio au plus, JPEG seulement.
const MAX_THUMB: usize = 256 << 10;
/// Place des miniatures d'un joueur, au plus.
const MAX_THUMBS_BYTES: u64 = 200 << 20;
/// Relectures de la bibliothèque demandées par le joueur : une par seconde au plus.
const RELOAD_EVERY: Duration = Duration::from_secs(1);

fn thumb_ok(b: &[u8]) -> bool {
    b.len() <= MAX_THUMB && b.starts_with(&[0xFF, 0xD8, 0xFF])
}

/// Retire les miniatures des vidéos absentes de `known` ; renvoie la place
/// occupée par les autres.
fn prune_thumbs(dir: &std::path::Path, known: &std::collections::HashSet<&str>) -> u64 {
    let mut total = 0;
    let Ok(rd) = std::fs::read_dir(dir) else { return 0 };
    for f in rd.flatten() {
        let name = f.file_name().to_string_lossy().to_string();
        let Some(u) = name.strip_suffix(".jpg") else { continue };
        if !known.contains(u) {
            let _ = std::fs::remove_file(f.path());
        } else if let Ok(m) = f.metadata() {
            total += m.len();
        }
    }
    total
}

/// Un joueur en 1.3.0 ne comprend pas les annotations.
fn annotation_error(e: &str) -> String {
    if e.starts_with("Message illisible") {
        format!("Le joueur doit mettre {} à jour pour recevoir les annotations", crate::util::APP_NAME)
    } else {
        format!("Annotation non envoyée : {e}")
    }
}

/// Note refusée par le joueur (1.6.0).
fn note_error(e: &str) -> String {
    if e.starts_with("Message illisible") {
        format!("Le joueur doit mettre {} à jour (1.6.0) pour recevoir tes notes", crate::util::APP_NAME)
    } else {
        format!("Note non envoyée : {e}")
    }
}

/// Envoie une requête d'écriture au joueur. Sans connexion, elle est confiée
/// à la file hors ligne (`offline::queue`) et partira à la reconnexion ;
/// `on_err` reçoit l'erreur sinon.
pub(super) fn send_or_queue(s: &Arc<Session>, req: Request, on_err: impl FnOnce(&Arc<Session>, String) + Send + 'static) {
    // 1.6.0 offline : file non vide = on passe derrière (ordre des écritures).
    let conn = s.conn.lock().unwrap().clone();
    let Some(conn) = conn.filter(|_| super::offline::pending(&s.id) == 0) else {
        if !super::offline::queue(&s.id, &req) {
            on_err(s, "Pas connecté au joueur".into());
        } else if s.connection().is_some() {
            super::offline::flush_soon(s);
        }
        return;
    };
    let me = s.clone();
    runtime().spawn(async move {
        if let Err(e) = request(&conn, &req, 1024).await {
            // Coupure pendant l'envoi : l'écriture attend la reconnexion.
            if conn.close_reason().is_some() && super::offline::queue(&me.id, &req) {
                return;
            }
            on_err(&me, e);
        }
    });
}

async fn request(conn: &Connection, req: &Request, limit: usize) -> Result<Vec<u8>, String> {
    let (mut send, mut recv) = conn.open_bi().await.map_err(|e| e.to_string())?;
    send.write_all(&encode(req)).await.map_err(|e| e.to_string())?;
    send.finish().map_err(|e| e.to_string())?;
    let bytes = recv.read_to_end(limit).await.map_err(|e| e.to_string())?;
    split_frame(bytes)
}

impl Session {
    pub fn status(&self) -> Status {
        self.status.lock().unwrap().clone()
    }

    fn set(&self, s: Status) {
        *self.status.lock().unwrap() = s;
        self.notify.send(CoachEvent::RemoteChanged);
    }

    /// Dossier des miniatures de ce joueur.
    pub fn thumb_dir(&self) -> PathBuf {
        paths::get().remote_cache.join(&self.id[..16.min(self.id.len())])
    }

    /// Vidéos du joueur, prêtes pour le lecteur (chemin = URL du proxy local).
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

    pub fn events(&self) -> Vec<GameEvent> {
        self.library.lock().unwrap().events.clone()
    }

    /// Annotations d'une vidéo du joueur.
    pub fn annotations(&self, video: &str) -> Vec<crate::annotate::Annotation> {
        self.library.lock().unwrap().annotations.iter().filter(|a| a.video == video).cloned().collect()
    }

    /// Envoie une annotation au joueur (affichée tout de suite, retirée si refusée).
    pub fn annotate(self: &Arc<Self>, a: crate::annotate::Annotation) {
        self.library.lock().unwrap().annotations.push(a.clone());
        // 1.6.0 offline : hors ligne, l'annotation attend la reconnexion.
        let id = a.id.clone();
        send_or_queue(self, Request::Annotate { a }, move |me, e| {
            me.library.lock().unwrap().annotations.retain(|x| x.id != id);
            me.notify.send(CoachEvent::RemoteChanged);
            me.notify.app(AppEvent::Error(annotation_error(&e)));
        });
    }

    /// Notes d'une vidéo du joueur : les siennes et celles de ce coach.
    pub fn notes(&self, video: &str) -> Vec<crate::notes::Note> {
        self.library.lock().unwrap().notes.iter().filter(|n| n.video == video).cloned().collect()
    }

    /// Toutes les notes reçues (fiche par thème).
    pub fn all_notes(&self) -> Vec<crate::notes::Note> {
        self.library.lock().unwrap().notes.clone()
    }

    /// Demandes de review en attente chez ce joueur.
    pub fn requests(&self) -> Vec<crate::notes::ReviewRequest> {
        self.library.lock().unwrap().requests.clone()
    }

    /// Analyses de ce coach chez ce joueur (devoirs compris).
    pub fn reviews(&self) -> Vec<crate::db::Review> {
        self.library.lock().unwrap().reviews.clone()
    }

    /// Ce joueur demande une review de cette vidéo.
    pub fn has_request(&self, uuid: &str) -> bool {
        self.library.lock().unwrap().requests.iter().any(|r| r.video == uuid)
    }

    /// Ajoute ou modifie une note de ce coach : affichée tout de suite,
    /// annulée (avec un message) si le joueur la refuse.
    pub fn upsert_note(self: &Arc<Self>, n: crate::notes::Note) {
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

    /// Retire une note de ce coach (remise en place si le joueur refuse).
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

    /// Ce coach a marqué son analyse de cette vidéo comme terminée.
    pub fn reviewed(&self, uuid: &str) -> bool {
        self.library.lock().unwrap().reviews.iter().any(|r| r.video == uuid)
    }

    /// Marque l'analyse comme terminée (ou non) chez le joueur : affiché tout
    /// de suite, annulé si le joueur refuse.
    pub fn set_reviewed(self: &Arc<Self>, uuid: &str, done: bool) {
        self.finish_review(uuid, done, String::new());
    }

    /// Analyse terminée avec un devoir pour la prochaine partie (vide = aucun),
    /// ou annulée (`done` faux). La demande de review du joueur est close.
    pub fn finish_review(self: &Arc<Self>, uuid: &str, done: bool, homework: String) {
        let before = {
            let mut lib = self.library.lock().unwrap();
            let before = lib.reviews.iter().find(|r| r.video == uuid).cloned();
            lib.reviews.retain(|r| r.video != uuid);
            if done {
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
                format!("Le joueur doit mettre {} à jour (1.5.2) pour recevoir ton analyse", crate::util::APP_NAME)
            } else {
                format!("Analyse non envoyée : {e}")
            };
            me.notify.app(AppEvent::Error(msg));
            // La demande retirée d'avance revient avec la liste du joueur.
            if me.status() == Status::Connected {
                me.refresh();
            }
        });
    }

    /// Le coach juge le devoir d'une de ses analyses : tenu, pas tenu, ou
    /// pas encore jugé (`None`).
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
                format!("Le joueur doit mettre {} à jour (1.6.0) pour le suivi des devoirs", crate::util::APP_NAME)
            } else {
                format!("Bilan du devoir non envoyé : {e}")
            };
            me.notify.app(AppEvent::Error(msg));
        });
    }

    /// Propose au joueur de regarder `uuid` ensemble. La réponse arrive en
    /// `CoachEvent::Live { m: Accepted | Refused }`.
    pub fn live_start(self: &Arc<Self>, uuid: &str) {
        let me = self.clone();
        let Some(conn) = self.conn.lock().unwrap().clone() else {
            return me.live_event(LiveMsg::Refused { why: "Pas connecté au joueur".into() });
        };
        let req = Request::Live { m: LiveMsg::Start { uuid: uuid.to_string() } };
        let uuid = uuid.to_string();
        runtime().spawn(async move {
            let reply = tokio::time::timeout(DECISION_TIMEOUT + Duration::from_secs(15), request(&conn, &req, 1024)).await;
            let m = match reply {
                Ok(Ok(b)) => decode::<LiveMsg>(&b).unwrap_or(LiveMsg::Refused { why: "Réponse illisible".into() }),
                Ok(Err(e)) if e.starts_with("Message illisible") => {
                    LiveMsg::Refused { why: format!("Le joueur doit mettre {} à jour (1.5.0) pour regarder ensemble", crate::util::APP_NAME) }
                }
                Ok(Err(e)) => LiveMsg::Refused { why: e },
                Err(_) => LiveMsg::Refused { why: String::new() },
            };
            if m == LiveMsg::Accepted {
                *me.live_uuid.lock().unwrap() = Some(uuid);
            }
            me.live_event(m);
        });
    }

    /// Message de visionnage ensemble au joueur (sans attendre).
    pub fn live(&self, m: LiveMsg) {
        if m == LiveMsg::Stop {
            self.live_uuid.lock().unwrap().take();
        }
        let Some(conn) = self.conn.lock().unwrap().clone() else { return };
        runtime().spawn(async move {
            let _ = request(&conn, &Request::Live { m }, 1024).await;
        });
    }

    fn live_event(&self, m: LiveMsg) {
        self.notify.send(CoachEvent::Live { from: self.id.clone(), m });
    }

    /// Messages du joueur pendant un visionnage ensemble (flux unidirectionnels).
    async fn live_inbox(self: Arc<Self>, conn: Connection) {
        while let Ok(mut recv) = conn.accept_uni().await {
            let me = self.clone();
            tokio::spawn(async move {
                // 1 Mo : liste des notes du joueur sur une vidéo (plafonnée).
                let Ok(bytes) = recv.read_to_end(1 << 20).await else { return };
                let Ok(m) = decode::<LiveMsg>(&bytes) else { return };
                // Les annotations du joueur rejoignent la bibliothèque en cache,
                // vérifiées comme une bibliothèque reçue (`Library::sanitize`).
                let m = match m {
                    // 1.6.0 : notes du joueur (jamais celles d'un coach).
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
                    LiveMsg::Unnote { id } => {
                        let video = {
                            let mut lib = me.library.lock().unwrap();
                            let Some(video) = lib.notes.iter().find(|x| x.id == id && x.author_id.is_empty()).map(|x| x.video.clone()) else { return };
                            lib.notes.retain(|x| x.id != id);
                            video
                        };
                        return me.notify.send(CoachEvent::NotesChanged { video, by: None });
                    }
                    // Dessins du joueur : seulement pendant un visionnage ensemble.
                    LiveMsg::Annot { mut a } => {
                        if me.live_uuid.lock().unwrap().as_deref() != Some(a.video.as_str()) {
                            return;
                        }
                        a.author = super::clean_name(&a.author, "Joueur");
                        a.author_id = String::new(); // dessin du joueur, jamais d'un coach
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

    pub fn unannotate(self: &Arc<Self>, id: &str) {
        self.library.lock().unwrap().annotations.retain(|x| x.id != id);
        // 1.6.0 offline : hors ligne, le retrait attend la reconnexion.
        send_or_queue(self, Request::Unannotate { id: id.to_string() }, |me, e| {
            me.notify.app(AppEvent::Error(annotation_error(&e)));
        });
    }

    pub fn disconnect(&self) {
        self.closing.store(true, Ordering::Relaxed);
        if let Some(c) = self.conn.lock().unwrap().take() {
            c.close(0u32.into(), b"bye");
        }
        self.proxy.lock().unwrap().take();
        // 1.6.0 offline : les miniatures restent (bibliothèque hors ligne) ;
        // elles partent avec « Oublier ce joueur » (`offline::forget`).
    }

    // ------------------------------------------------ 1.6.0 offline

    /// Joueur injoignable mais bibliothèque connue : les vidéos téléchargées
    /// restent lisibles, annotations et analyses partent à la reconnexion.
    pub fn offline(&self) -> bool {
        self.status() != Status::Connected && self.has_library.load(Ordering::Relaxed)
    }

    /// La dernière connexion a attendu l'accord du joueur (pas « Toujours accepter »).
    pub fn asked(&self) -> bool {
        self.asked.load(Ordering::Relaxed)
    }

    pub fn is_closing(&self) -> bool {
        self.closing.load(Ordering::Relaxed)
    }

    /// Connexion ouverte au joueur, s'il y en a une.
    pub(super) fn connection(&self) -> Option<Connection> {
        self.conn.lock().unwrap().clone().filter(|c| c.close_reason().is_none())
    }

    pub(super) fn library_clone(&self) -> Library {
        self.library.lock().unwrap().clone()
    }

    pub(super) fn notify_app(&self, ev: AppEvent) {
        self.notify.app(ev);
    }

    /// Bibliothèque affichée : `lib` (+ écritures en attente), tailles servies.
    fn set_library(&self, mut lib: Library) {
        lib.sanitize(); // 1.6.0 coaching : données du joueur (ou de l'instantané disque) vérifiées
        super::offline::apply_pending(&self.id, &mut lib);
        {
            let mut sizes = self.sizes.lock().unwrap();
            sizes.clear();
            sizes.extend(lib.videos.iter().map(|v| (v.uuid.clone(), v.size.max(0) as u64)));
        }
        *self.library.lock().unwrap() = lib;
        self.has_library.store(true, Ordering::Relaxed);
    }

    /// Nouvelle tentative de connexion sur cette même session (bibliothèque,
    /// lecteur et vidéos téléchargées restent disponibles pendant ce temps).
    pub fn reconnect(self: &Arc<Self>) {
        if self.is_closing() || self.connection().is_some() || self.status().busy() {
            return;
        }
        self.set(Status::Connecting);
        let me = self.clone();
        std::thread::spawn(move || {
            let ep = me.endpoint.lock().unwrap().clone().map(Ok).unwrap_or_else(super::endpoint);
            match ep {
                Ok(ep) => me.start(ep),
                Err(e) => me.set(Status::Failed(e)),
            }
        });
    }

    fn start(self: Arc<Self>, ep: iroh::Endpoint) {
        *self.endpoint.lock().unwrap() = Some(ep.clone());
        let gen = self.gen.fetch_add(1, Ordering::SeqCst) + 1;
        runtime().spawn(self.run(ep, gen));
    }

    fn current(&self, gen: u64) -> bool {
        self.gen.load(Ordering::SeqCst) == gen && !self.is_closing()
    }

    /// Une tentative de connexion, puis la session jusqu'à la coupure.
    async fn run(self: Arc<Self>, ep: iroh::Endpoint, gen: u64) {
        let me = self;
        let peer = me.peer;
        // L'adresse du joueur peut ne pas être encore publiée (il vient
        // d'ouvrir Lookout) : on réessaie pendant 30 s.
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
                        me.set(Status::Failed(format!("Joueur injoignable : {} fermé, mode Coach désactivé ou réseau bloqué", crate::util::APP_NAME)));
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
        let hello = Request::Hello { name: me.my_name.clone(), version: crate::updater::VERSION.into() };
        let t = std::time::Instant::now();
        let reply = tokio::time::timeout(DECISION_TIMEOUT + Duration::from_secs(15), request(&conn, &hello, 64 * 1024)).await;
        // Réponse lente : le joueur a dû accepter à la main.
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
                let name = super::clean_name(&name, "Joueur");
                *me.name.lock().unwrap() = name.clone();
                let (id, n) = (me.id.clone(), name);
                let _ = tokio::task::spawn_blocking(move || Db::open(&paths::get().db).and_then(|db| db.remember_peer(&id, &n))).await;
                me.in_game_warned.store(false, Ordering::Relaxed);
                me.set(Status::Connected);
                runtime().spawn(me.clone().live_inbox(conn.clone()));
                // Écritures faites hors ligne d'abord, puis la bibliothèque à jour.
                super::offline::flush(&me).await;
                me.reload().await;
            }
            Ok(HelloReply::Refused) => me.set(Status::Refused),
            Ok(HelloReply::NoAnswer) => me.set(Status::NoAnswer),
            Err(e) => me.set(Status::Failed(format!("Connexion refusée : {e}"))),
        }
        conn.closed().await;
        if me.current(gen) {
            me.conn.lock().unwrap().take();
            me.live_uuid.lock().unwrap().take();
            if me.status() == Status::Connected {
                me.set(Status::Lost);
            }
        }
    }

    /// Recharge la liste des vidéos du joueur.
    pub fn refresh(self: &Arc<Self>) {
        let me = self.clone();
        runtime().spawn(async move { me.reload().await });
    }

    /// Une relecture à la fois : une demande pendant celle-ci en relance une
    /// seule après, une seconde au moins plus tard (inondation de
    /// `LibraryChanged` par un joueur).
    async fn reload(self: &Arc<Self>) {
        if self.reloading.swap(true, Ordering::SeqCst) {
            self.reload_again.store(true, Ordering::SeqCst);
            return;
        }
        loop {
            self.reload_again.store(false, Ordering::SeqCst);
            let t = tokio::time::Instant::now();
            if let Err(e) = self.load_library().await {
                self.notify.app(AppEvent::Error(format!("Bibliothèque du joueur : {e}")));
            }
            if !self.reload_again.load(Ordering::SeqCst) {
                self.reloading.store(false, Ordering::SeqCst);
                // Demande arrivée juste avant : on reprend la main si personne ne l'a fait.
                if !self.reload_again.load(Ordering::SeqCst) || self.reloading.swap(true, Ordering::SeqCst) {
                    return;
                }
            }
            tokio::time::sleep_until(t + RELOAD_EVERY).await;
        }
    }

    async fn load_library(self: &Arc<Self>) -> Result<(), String> {
        let conn = self.conn.lock().unwrap().clone().ok_or("Non connecté")?;
        let mut lib: Library = decode(&request(&conn, &Request::List, MAX_LIST).await?)?;
        lib.sanitize(); // avant tout usage des uuid comme noms de fichiers (H1)
        let uuids: Vec<String> = lib.videos.iter().map(|v| v.uuid.clone()).collect();
        // 1.6.0 offline : gardée sur le disque pour le mode hors ligne.
        super::offline::on_library(&self.id, &lib);
        self.set_library(lib);
        self.notify.send(CoachEvent::RemoteChanged);
        // Miniatures : en cache local, une à la fois (elles sont petites),
        // bornées en taille et en place ; celles des vidéos disparues partent.
        let dir = self.thumb_dir();
        let _ = std::fs::create_dir_all(&dir);
        let mut total = prune_thumbs(&dir, &uuids.iter().map(String::as_str).collect());
        for uuid in uuids {
            // Bibliothèque changée entre-temps : la prochaine relecture reprend.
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
        // 1.6.0 offline : téléchargements à l'avance (demandes, choix, nouvelles parties).
        super::offline::kick(self);
        Ok(())
    }
}

/// Note du joueur reçue hors liste : vidéo connue, plafond par vidéo.
fn accept_player_note(lib: &Library, n: &crate::notes::Note) -> bool {
    if lib.notes.iter().any(|x| x.id == n.id && (!x.author_id.is_empty() || x.video != n.video)) {
        return false;
    }
    let replaces = lib.notes.iter().any(|x| x.id == n.id);
    lib.videos.iter().any(|v| v.uuid == n.video)
        && (replaces || lib.notes.iter().filter(|x| x.video == n.video && x.author_id.is_empty()).count() < super::MAX_PLAYER_NOTES)
}

/// Dessin du joueur reçu pendant un visionnage : valide, vidéo connue, nouveau,
/// plafonné par vidéo.
fn accept_player_annotation(lib: &Library, a: &crate::annotate::Annotation) -> bool {
    crate::annotate::validate(a).is_ok()
        && crate::notes::valid_uuid(&a.video)
        && a.created_ms.is_finite()
        && lib.videos.iter().any(|v| v.uuid == a.video)
        && !lib.annotations.iter().any(|x| x.id == a.id)
        && lib.annotations.iter().filter(|x| x.video == a.video && x.author_id.is_empty()).count() < super::host::MAX_COACH_ANNOTATIONS
}

/// Se connecte au joueur dont on a collé le code. Le résultat arrive par
/// `CoachEvent::RemoteChanged` (voir `Session::status`).
pub fn connect(code: &str, my_name: String, notify: Notify) -> Result<Arc<Session>, String> {
    let peer = parse_code(code).ok_or("Code invalide")?;
    if super::id_string(&peer) == super::my_code() {
        return Err("C'est ton propre code".into());
    }
    connect_on(super::endpoint, peer, my_name, notify)
}

/// `endpoint` : endpoint local à utiliser (appelé hors du runtime).
pub(super) fn connect_on(
    endpoint: impl FnOnce() -> Result<iroh::Endpoint, String> + Send + 'static,
    peer: iroh::EndpointId,
    my_name: String,
    notify: Notify,
) -> Result<Arc<Session>, String> {
    let id = super::id_string(&peer);
    let known_name = Db::open(&paths::get().db)
        .ok()
        .and_then(|db| db.coach_peers().into_iter().find(|(i, _)| *i == id).map(|(_, n)| n))
        .unwrap_or_else(|| "Joueur".into());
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
        endpoint: Mutex::new(None),
        gen: AtomicU64::new(0),
        has_library: AtomicBool::new(false),
        asked: AtomicBool::new(false),
        reloading: AtomicBool::new(false),
        reload_again: AtomicBool::new(false),
        live_uuid: Mutex::new(None),
    });
    // 1.6.0 offline : dernière bibliothèque connue tout de suite, et un lecteur
    // local qui sert les vidéos téléchargées même sans le joueur.
    if let Some(lib) = super::offline::library(&id) {
        s.set_library((*lib).clone());
    }
    let weak = Arc::downgrade(&s);
    let (warned, n) = (s.in_game_warned.clone(), s.notify.clone());
    let fetch: Fetch = Arc::new(move |uuid: &str, offset: u64, len: u32| {
        let me = weak.upgrade().ok_or("Session fermée")?;
        let c = me.connection().ok_or("Joueur hors ligne : vidéo non téléchargée")?;
        let req = Request::Read { uuid: uuid.to_string(), offset, len };
        let r = runtime().block_on(async move { request(&c, &req, len as usize + 16).await });
        match &r {
            Err(e) if e == super::host::IN_GAME => {
                if !warned.swap(true, Ordering::Relaxed) {
                    n.app(AppEvent::Error(e.clone()));
                }
            }
            Ok(_) => warned.store(false, Ordering::Relaxed),
            Err(_) => {}
        }
        r
    });
    let proxy = Proxy::start_local(fetch, s.sizes.clone(), super::offline::videos_dir(&id)).map_err(|e| format!("Lecteur local indisponible : {e}"))?;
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

    /// Prochain message de visionnage ensemble qui vérifie `want`.
    fn next_live(rx: &std::sync::mpsc::Receiver<AppEvent>, what: &str, want: impl Fn(&LiveMsg) -> bool) -> (String, LiveMsg) {
        wait(what, 20, || match rx.try_recv() {
            Ok(AppEvent::Coach(CoachEvent::Live { from, m })) if want(&m) => Some((from, m)),
            _ => None,
        })
    }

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
        assert!(!accept_player_annotation(&lib, &a("a1", "inconnue")));
        assert!(!accept_player_annotation(&lib, &Annotation { t: f64::NAN, ..a("a1", "v") }));
        lib.annotations = (0..super::super::host::MAX_COACH_ANNOTATIONS).map(|i| a(&format!("x{i}"), "v")).collect();
        assert!(!accept_player_annotation(&lib, &a("a1", "v")));
        assert!(!accept_player_annotation(&lib, &a("x1", "v")), "déjà là");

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
        assert!(!accept_player_note(&lib, &Note { video: "inconnue".into(), ..n("n1", "") }));
        lib.notes.push(n("c1", "coach"));
        assert!(!accept_player_note(&lib, &n("c1", "")), "note d'un coach");
        lib.notes.extend((0..super::super::MAX_PLAYER_NOTES).map(|i| n(&format!("p{i}"), "")));
        assert!(!accept_player_note(&lib, &n("n1", "")));
        assert!(accept_player_note(&lib, &n("p1", "")), "modification");
    }

    fn url2_of(s: &Session) -> String {
        s.rows()[0].path.clone()
    }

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

    /// Joueur et coach dans le même processus, vraie connexion iroh.
    /// `CL_TEST_VIDEO` : MP4 à servir ; `CL_FFMPEG` : ffmpeg.exe pour la vérification.
    #[test]
    #[ignore = "réseau + fichiers de test"]
    fn coach_watches_a_player_video() {
        let dir = std::env::temp_dir().join(format!("cl-e2e-{}", std::process::id()));
        std::env::set_var("CAPTURE_LITE_DATA", &dir);
        let p = paths::get();
        // 1.6.0 offline : lecture par le réseau testée ici, pas de copie locale.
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

        // Joueur : endpoint global, mode Coach activé.
        let (tx, rx) = std::sync::mpsc::channel();
        super::super::host::configure(Notify(tx), true, "Joueur");
        let player_code = super::super::my_code();
        let player = parse_code(&player_code).unwrap();
        let player_ep = wait("endpoint joueur", 30, || super::super::ENDPOINT.lock().unwrap().clone());
        runtime().block_on(async { tokio::time::timeout(Duration::from_secs(20), player_ep.online()).await }).expect("joueur en ligne");
        std::thread::sleep(Duration::from_secs(3)); // publication de l'adresse
        assert_eq!(player_ep.id(), player, "le code doit être celui de l'endpoint");

        // Coach : autre identité.
        let coach_ep = runtime()
            .block_on(iroh::Endpoint::builder(iroh::endpoint::presets::N0).secret_key(iroh::SecretKey::generate()).alpns(vec![ALPN.to_vec()]).bind())
            .unwrap();
        let (ctx, crx) = std::sync::mpsc::channel();
        let ep = coach_ep.clone();
        let t0 = Instant::now();
        let s = connect_on(move || Ok(ep), player, "Coach".into(), Notify(ctx.clone())).unwrap();

        // Le joueur reçoit la demande et accepte toujours.
        let id = wait("demande", 60, || match rx.try_recv() {
            Ok(AppEvent::Coach(CoachEvent::Request { id, name })) => {
                assert_eq!(name, "Coach");
                Some(id)
            }
            Ok(other) => {
                eprintln!("joueur : {other:?}");
                None
            }
            Err(_) => {
                eprintln!("coach : {:?}", s.status());
                std::thread::sleep(Duration::from_millis(900));
                None
            }
        });
        eprintln!("demande reçue en {:?}", t0.elapsed());
        super::super::host::decide(&id, super::super::host::Decision::Always);
        wait("connexion", 30, || (s.status() == Status::Connected).then_some(()));
        let rows = wait("bibliothèque", 30, || Some(s.rows()).filter(|r| !r.is_empty()));
        assert_eq!(rows.len(), 1);
        assert_eq!(s.name.lock().unwrap().as_str(), "Joueur");
        let url = rows[0].path.clone();
        assert!(url.starts_with("http://127.0.0.1:"));

        // Octets identiques, au milieu et à la fin du fichier.
        let n = bytes.len() as u64;
        let mid = n / 2;
        assert_eq!(http_range(&url, mid, mid + 99_999), bytes[mid as usize..(mid + 100_000) as usize]);
        assert_eq!(http_range(&url, n - 1000, n - 1), bytes[(n - 1000) as usize..]);

        // FFmpeg lit la vidéo à travers le proxy comme un fichier local.
        if let Ok(ff) = std::env::var("CL_FFMPEG") {
            let ff = PathBuf::from(ff);
            let local = crate::ffmpeg::probe(&ff, &video).unwrap();
            let t = Instant::now();
            let remote = crate::ffmpeg::probe(&ff, std::path::Path::new(&url)).expect("probe distant");
            eprintln!("probe distant en {:?}", t.elapsed());
            assert_eq!((remote.width, remote.height), (local.width, local.height));
            assert!((remote.duration - local.duration).abs() < 0.05);
            let st = std::process::Command::new(&ff)
                .args(["-hide_banner", "-loglevel", "error", "-ss", "0.5", "-i", &url, "-frames:v", "1", "-f", "null", "-"])
                .status()
                .unwrap();
            assert!(st.success(), "décodage distant après déplacement");
        }

        // Toujours accepté : reconnexion sans nouvelle demande.
        s.disconnect();
        assert!(Db::open(&p.db).unwrap().coaches_allowed().iter().any(|(i, _)| *i == id));
        assert!(Db::open(&p.db).unwrap().coach_peers().iter().any(|(i, n)| *i == super::super::id_string(&player) && n == "Joueur"));
        let ep = coach_ep.clone();
        let s2 = connect_on(move || Ok(ep), player, "Coach".into(), Notify(ctx)).unwrap();
        wait("reconnexion", 30, || (s2.status() == Status::Connected).then_some(()));
        assert!(!rx.try_iter().any(|e| matches!(e, AppEvent::Coach(CoachEvent::Request { .. }))));

        // Annotations : enregistrées chez le joueur, au nom de la connexion.
        let coach_id = super::super::id_string(&coach_ep.id());
        let shape = crate::annotate::Shape::Arrow { c: 0, a: [0.1, 0.2], b: [0.6, 0.7] };
        let ann = |id: &str, video: &str| crate::annotate::Annotation {
            id: id.into(),
            video: video.into(),
            t: 0.5,
            author: "Faux nom".into(),
            author_id: "faux".into(),
            created_ms: 0.0,
            shape: shape.clone(),
        };
        s2.annotate(ann("a-1", "vid-1"));
        let saved = wait("annotation enregistrée", 15, || Db::open(&p.db).unwrap().annotations_of("vid-1").into_iter().next());
        assert_eq!((saved.author_id.as_str(), saved.author.as_str(), &saved.shape), (coach_id.as_str(), "Coach", &shape));
        let got = wait("événement annotation", 10, || match rx.try_recv() {
            Ok(AppEvent::Coach(CoachEvent::AnnotationsChanged { video, by })) => Some((video, by)),
            _ => None,
        });
        assert_eq!(got, ("vid-1".to_string(), Some("Coach".to_string())));
        // Vidéo inconnue : refusée, et retirée de l'affichage du coach.
        s2.annotate(ann("a-2", "inconnue"));
        wait("refus", 10, || s2.annotations("inconnue").is_empty().then_some(()));
        // La bibliothèque rechargée contient l'annotation (copie locale vidée
        // d'abord, pour attendre vraiment la réponse du joueur).
        s2.library.lock().unwrap().annotations.clear();
        s2.refresh();
        wait("liste", 10, || (s2.annotations("vid-1").len() == 1).then_some(()));
        // Retrait par le coach.
        s2.unannotate("a-1");
        wait("annotation retirée", 10, || Db::open(&p.db).unwrap().annotations_of("vid-1").is_empty().then_some(()));
        // En partie : lecture possible par défaut ; suspendue seulement si le
        // joueur l'a choisi.
        let n = bytes.len() as u64;
        super::super::host::set_in_game(true);
        super::super::host::set_pause_in_game(true);
        let q = n / 4;
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| http_range(&url2_of(&s2), q, q + 99)));
        assert!(r.map(|b| b.is_empty()).unwrap_or(true), "lecture refusée en partie si le joueur l'a choisi");
        super::super::host::set_pause_in_game(false);
        // Toujours en partie, réglage par défaut : la lecture passe.
        assert_eq!(http_range(&url2_of(&s2), n - 100, n - 1), bytes[(n - 100) as usize..]);
        super::super::host::set_in_game(false);
        assert_eq!(http_range(&url2_of(&s2), n - 100, n - 1), bytes[(n - 100) as usize..]);

        // Analyse terminée : enregistrée chez le joueur au nom du coach,
        // retrouvée après rechargement, puis décochée.
        s2.set_reviewed("vid-1", true);
        let r = wait("analyse enregistrée", 15, || Db::open(&p.db).unwrap().reviews().into_iter().next());
        assert_eq!((r.video.as_str(), r.coach_id.as_str(), r.coach_name.as_str(), r.seen), ("vid-1", coach_id.as_str(), "Coach", false));
        let got = wait("événement analyse", 10, || match rx.try_recv() {
            Ok(AppEvent::Coach(CoachEvent::ReviewChanged { video, by, done })) => Some((video, by, done)),
            _ => None,
        });
        assert_eq!(got, ("vid-1".to_string(), "Coach".to_string(), true));
        s2.library.lock().unwrap().reviews.clear();
        s2.refresh();
        wait("analyse dans la liste", 10, || s2.reviewed("vid-1").then_some(()));
        s2.set_reviewed("vid-1", false);
        wait("analyse décochée", 10, || Db::open(&p.db).unwrap().reviews().is_empty().then_some(()));

        // 1.6.0 : notes du coach, au nom de la connexion.
        use crate::notes::{Note, NoteKind};
        let note = |id: &str, kind: NoteKind, author_id: &str| Note {
            id: id.into(),
            video: "vid-1".into(),
            t: 12.0,
            author: "Faux nom".into(),
            author_id: author_id.into(),
            kind,
            tag: "Vision".into(),
            text: "Pas de ward".into(),
            created_ms: 0.0,
        };
        let db_note = |id: &str| Db::open(&p.db).unwrap().notes_of("vid-1").into_iter().find(|n| n.id == id);
        s2.upsert_note(note("n-1", NoteKind::Note, "faux"));
        let saved = wait("note enregistrée", 15, || db_note("n-1"));
        assert_eq!((saved.author_id.as_str(), saved.author.as_str(), saved.kind), (coach_id.as_str(), "Coach", NoteKind::Note));
        let got = wait("événement note", 10, || match rx.try_recv() {
            Ok(AppEvent::Coach(CoachEvent::NotesChanged { video, by })) => Some((video, by)),
            _ => None,
        });
        assert_eq!(got, ("vid-1".to_string(), Some("Coach".to_string())));
        // Modification : même note, nouveau texte.
        s2.upsert_note(Note { text: "Ward au bush".into(), ..note("n-1", NoteKind::Note, "") });
        wait("note modifiée", 15, || db_note("n-1").filter(|n| n.text == "Ward au bush"));
        // Question (réservée au joueur) : refusée, retirée de l'affichage du coach.
        s2.upsert_note(note("n-ask", NoteKind::Ask, ""));
        wait("question refusée", 15, || (!s2.notes("vid-1").iter().any(|n| n.id == "n-ask")).then_some(()));
        assert!(db_note("n-ask").is_none());
        // Note du joueur : le coach ne peut pas la remplacer.
        Db::open(&p.db).unwrap().upsert_note(&Note { text: "Ma mort".into(), kind: NoteKind::Death, ..note("p-n1", NoteKind::Death, "") }).unwrap();
        s2.upsert_note(Note { text: "Écrasée".into(), ..note("p-n1", NoteKind::Note, "") });
        wait("remplacement refusé", 15, || (!s2.notes("vid-1").iter().any(|n| n.id == "p-n1")).then_some(()));
        assert_eq!(db_note("p-n1").unwrap().text, "Ma mort");
        // Plafond : 300 notes par coach et par vidéo.
        {
            let db = Db::open(&p.db).unwrap();
            for i in 0..299 {
                let mut n = note(&format!("cap-{i}"), NoteKind::Note, &coach_id);
                n.author = "Coach".into();
                db.upsert_note(&n).unwrap();
            }
        }
        s2.upsert_note(note("n-cap", NoteKind::Note, ""));
        wait("plafond", 15, || (!s2.notes("vid-1").iter().any(|n| n.id == "n-cap")).then_some(()));
        assert!(db_note("n-cap").is_none());
        Db::open(&p.db).unwrap().conn.execute("DELETE FROM note WHERE id LIKE 'cap-%'", []).unwrap();

        // Notes et dessins d'un autre coach : jamais montrés à ce coach.
        Db::open(&p.db).unwrap().upsert_note(&note("autre-1", NoteKind::Note, "autre-coach")).unwrap();
        Db::open(&p.db).unwrap().add_annotation(&crate::annotate::Annotation { author_id: "autre-coach".into(), ..ann("autre-a1", "vid-1") }).unwrap();
        Db::open(&p.db).unwrap().add_annotation(&crate::annotate::Annotation { author_id: String::new(), ..ann("joueur-a1", "vid-1") }).unwrap();
        s2.library.lock().unwrap().notes.clear();
        s2.refresh();
        let seen = wait("notes dans la liste", 10, || Some(s2.notes("vid-1")).filter(|v| v.len() >= 2));
        let ids: Vec<&str> = seen.iter().map(|n| n.id.as_str()).collect();
        assert!(ids.contains(&"n-1") && ids.contains(&"p-n1") && !ids.contains(&"autre-1"), "{ids:?}");
        let anns: Vec<String> = s2.annotations("vid-1").into_iter().map(|a| a.id).collect();
        assert!(anns.contains(&"joueur-a1".to_string()) && !anns.contains(&"autre-a1".to_string()), "{anns:?}");

        // Notes du joueur poussées au coach connecté.
        Db::open(&p.db).unwrap().upsert_note(&note("p-n2", NoteKind::Death, "")).unwrap();
        super::super::host::notes_changed("vid-1");
        wait("note du joueur chez le coach", 10, || s2.notes("vid-1").iter().any(|n| n.id == "p-n2").then_some(()));
        Db::open(&p.db).unwrap().delete_note_by("p-n2", "");
        super::super::host::notes_changed("vid-1");
        wait("note du joueur retirée", 10, || (!s2.notes("vid-1").iter().any(|n| n.id == "p-n2")).then_some(()));
        assert!(s2.notes("vid-1").iter().any(|n| n.id == "n-1"), "les notes du coach restent");
        // Retrait par le coach.
        s2.remove_note("n-1");
        wait("note retirée", 10, || db_note("n-1").is_none().then_some(()));

        // Demande de review du joueur, vue par le coach, close par l'analyse.
        Db::open(&p.db).unwrap().set_review_request("vid-1", "Comment mieux farmer ?", &[]).unwrap();
        Db::open(&p.db).unwrap().upsert_note(&Note { text: "Qu'aurais-je dû faire ?".into(), ..note("ask-1", NoteKind::Ask, "") }).unwrap();
        super::super::host::library_changed();
        wait("demande chez le coach", 10, || s2.has_request("vid-1").then_some(()));
        assert!(s2.notes("vid-1").iter().any(|n| n.id == "ask-1" && n.kind == NoteKind::Ask));
        s2.upsert_note(note("key-1", NoteKind::Key, ""));
        s2.finish_review("vid-1", true, "Ward avant 3:00".into());
        let r = wait("analyse avec devoir", 15, || Db::open(&p.db).unwrap().reviews().into_iter().find(|r| r.homework == "Ward avant 3:00"));
        assert_eq!((r.coach_id.as_str(), r.homework_read, r.homework_kept), (coach_id.as_str(), false, None));
        wait("demande close", 10, || Db::open(&p.db).unwrap().review_requests().is_empty().then_some(()));
        wait("point clé", 10, || db_note("key-1").filter(|n| n.kind == NoteKind::Key));
        s2.library.lock().unwrap().reviews.clear();
        s2.refresh();
        wait("liste rechargée", 10, || s2.reviewed("vid-1").then_some(()));
        assert!(!s2.has_request("vid-1"));
        assert_eq!(s2.reviews()[0].homework, "Ward avant 3:00");
        // Le joueur lit le devoir, le coach le voit ; puis le juge tenu ou non.
        Db::open(&p.db).unwrap().set_homework_read("vid-1", &coach_id, true).unwrap();
        s2.refresh();
        wait("devoir lu", 10, || s2.reviews().first().is_some_and(|r| r.homework_read).then_some(()));
        s2.homework_kept("vid-1", Some(false));
        wait("devoir jugé", 15, || Db::open(&p.db).unwrap().reviews().into_iter().find(|r| r.homework_kept == Some(false)));
        // Devoir d'une analyse inconnue : refusé, remis comme avant chez le coach.
        s2.library.lock().unwrap().reviews.push(crate::db::Review { video: "inconnue".into(), ..r.clone() });
        s2.homework_kept("inconnue", Some(true));
        wait("jugement refusé", 15, || s2.reviews().iter().any(|r| r.video == "inconnue" && r.homework_kept.is_none()).then_some(()));
        s2.set_reviewed("vid-1", false);
        wait("analyse annulée", 10, || Db::open(&p.db).unwrap().reviews().is_empty().then_some(()));
        s2.refresh();

        // Regarder ensemble : proposition, acceptation, messages dans les deux sens.
        let player_id = super::super::id_string(&player);
        s2.live_start("vid-1");
        let (lid, lname, luuid) = wait("proposition", 20, || match rx.try_recv() {
            Ok(AppEvent::Coach(CoachEvent::LiveRequest { id, name, uuid })) => Some((id, name, uuid)),
            _ => None,
        });
        assert_eq!((lid.as_str(), lname.as_str(), luuid.as_str()), (coach_id.as_str(), "Coach", "vid-1"));
        super::super::host::live_answer(&lid, true);
        let (from, _) = next_live(&crx, "acceptation", |m| *m == LiveMsg::Accepted);
        assert_eq!(from, player_id);
        let t = Instant::now();
        let state = LiveMsg::State { seq: 1, uuid: "vid-1".into(), at: 42.5, paused: false, hb: false };
        s2.live(state.clone());
        let (from, got) = next_live(&rx, "état chez le joueur", |m| matches!(m, LiveMsg::State { .. }));
        eprintln!("coach → joueur en {:?}", t.elapsed());
        assert_eq!((from.as_str(), got), (coach_id.as_str(), state));
        let t = Instant::now();
        let ptr = LiveMsg::Pointer { seq: 1, p: Some([0.25, 0.75]), laser: true };
        super::super::host::live_send(ptr.clone());
        let (_, got) = next_live(&crx, "pointeur chez le coach", |m| matches!(m, LiveMsg::Pointer { .. }));
        eprintln!("joueur → coach en {:?}", t.elapsed());
        assert_eq!(got, ptr);
        // Dessin du joueur : ajouté à la bibliothèque du coach.
        let mut mine = ann("p-1", "vid-1");
        mine.shape = crate::annotate::Shape::Text { c: 1, p: [0.5, 0.5], s: "Ward ici".into() };
        super::super::host::live_send(LiveMsg::Annot { a: mine.clone() });
        next_live(&crx, "dessin du joueur", |m| matches!(m, LiveMsg::Annot { .. }));
        assert!(s2.annotations("vid-1").iter().any(|a| a.id == "p-1"));
        // Le coach quitte : le joueur est prévenu et n'envoie plus rien.
        s2.live(LiveMsg::Stop);
        next_live(&rx, "fin chez le joueur", |m| *m == LiveMsg::Stop);
        assert!(super::super::host::live_peer_for_test().is_none());
        // Refus, puis vidéo inconnue.
        s2.live_start("vid-1");
        let lid = wait("2e proposition", 20, || match rx.try_recv() {
            Ok(AppEvent::Coach(CoachEvent::LiveRequest { id, .. })) => Some(id),
            _ => None,
        });
        super::super::host::live_answer(&lid, false);
        next_live(&crx, "refus", |m| matches!(m, LiveMsg::Refused { .. }));
        s2.live_start("inconnue");
        let (_, m) = next_live(&crx, "vidéo inconnue", |m| matches!(m, LiveMsg::Refused { .. }));
        assert_eq!(m, LiveMsg::Refused { why: "Vidéo inconnue".into() });

        // Vidéo mise à la corbeille : elle disparaît chez le coach et n'est
        // plus lisible, même par un chemin déjà mémorisé ; restaurée, elle revient.
        let url = url2_of(&s2);
        let mid = n / 2;
        Db::open(&p.db).unwrap().set_recycled("vid-1", true).unwrap();
        super::super::host::library_changed();
        wait("liste du coach sans la vidéo", 10, || s2.rows().is_empty().then_some(()));
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| http_range(&url, mid, mid + 99)));
        assert!(r.map(|b| b.is_empty()).unwrap_or(true), "vidéo supprimée encore lisible");
        Db::open(&p.db).unwrap().set_recycled("vid-1", false).unwrap();
        super::super::host::library_changed();
        wait("liste du coach avec la vidéo", 10, || (s2.rows().len() == 1).then_some(()));

        // Accès retiré : le coach perd la connexion.
        let _ = Db::open(&p.db).unwrap().revoke_coach(&id);
        super::super::host::disconnect(&id);
        wait("coupure", 30, || (s2.status() == Status::Lost).then_some(()));
        s2.disconnect();
        let _ = std::fs::remove_dir_all(dir);
    }
}
