//! Mode Coach : un coach regarde, depuis son Lookout, les vidéos stockées
//! sur le PC d'un joueur, sans téléchargement ni serveur de stockage.
//!
//! Connexion pair à pair avec iroh (QUIC chiffré, identités ed25519, traversée
//! des NAT, relais publics de n0 en dernier recours). Le joueur est joignable
//! par son code (sa clé publique) ; il doit accepter chaque nouveau coach.
//!
//! Protocole (ALPN `capture-lite/coach/1`) : un flux bidirectionnel par requête.
//! Le client écrit une `Request` en JSON puis ferme son côté ; le serveur répond
//! par un octet d'état (0 = succès, 1 = erreur + message) suivi de la charge
//! utile (JSON ou octets bruts).
//!
//! - `host`   : côté joueur, sert la bibliothèque en lecture seule.
//! - `client` : côté coach, se connecte, liste, met les miniatures en cache.
//! - `proxy`  : côté coach, serveur HTTP local qui traduit les requêtes `Range`
//!   du lecteur (FFmpeg) en lectures distantes, avec un cache de blocs.

pub mod client;
pub mod host;
pub mod notice;
pub mod offline;
pub mod proxy;

use crate::db::{GameEvent, VideoRow};
use crate::recorder::AppEvent;
use iroh::endpoint::presets;
use iroh::{Endpoint, EndpointId, SecretKey};
use serde::{Deserialize, Serialize};
use std::sync::mpsc::Sender;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

pub const ALPN: &[u8] = b"capture-lite/coach/1";
/// Taille maximale d'une lecture (et des blocs du cache côté coach).
pub const BLOCK: u64 = 1 << 20;
const MAX_REQUEST: usize = 64 * 1024;
const MAX_LIST: usize = 64 * 1024 * 1024;
/// Délai laissé au joueur pour accepter une demande.
pub const DECISION_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(tag = "t")]
pub enum Request {
    Hello { name: String, version: String },
    List,
    Thumb { uuid: String },
    Read { uuid: String, offset: u64, len: u32 },
    /// Le coach dessine sur une vidéo du joueur (seule écriture autorisée).
    Annotate { a: crate::annotate::Annotation },
    /// Le coach retire une de ses annotations.
    Unannotate { id: String },
    /// Visionnage ensemble (1.5.0) : message du coach au joueur.
    Live { m: LiveMsg },
    /// Le coach marque son analyse de la vidéo comme terminée, ou l'inverse (1.5.2).
    /// `homework` : devoir pour la prochaine partie (1.6.0, vide = aucun).
    Review {
        uuid: String,
        done: bool,
        #[serde(default)]
        homework: String,
    },
    /// Le coach ajoute ou modifie une de ses notes (1.6.0).
    Note { n: crate::notes::Note },
    /// Le coach retire une de ses notes (1.6.0).
    Unnote { id: String },
    /// Le coach juge le devoir d'une analyse précédente : tenu ou non (1.6.0).
    HomeworkKept { uuid: String, kept: Option<bool> },
}

/// Messages du visionnage ensemble. Coach → joueur : une requête `Live` par
/// message. Joueur → coach : un flux unidirectionnel par message. Les flux
/// pouvant arriver dans le désordre, l'état et le pointeur portent un numéro.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(tag = "t")]
pub enum LiveMsg {
    /// Coach → joueur : propose de regarder `uuid` ensemble.
    Start { uuid: String },
    /// Réponses du joueur à `Start`.
    Accepted,
    Refused {
        #[serde(default)]
        why: String,
    },
    /// Lecture : position, pause. `hb` : simple rappel périodique (pas une action).
    State { seq: u64, uuid: String, at: f64, paused: bool, hb: bool },
    /// Pointeur sur l'image (coordonnées relatives), `None` quand il en sort.
    Pointer { seq: u64, p: Option<[f32; 2]>, laser: bool },
    /// Joueur → coach : annotation ajoutée ou retirée chez le joueur.
    Annot { a: crate::annotate::Annotation },
    Unannot { id: String },
    /// Fin du visionnage ensemble.
    Stop,
    /// Joueur → coach (1.6.0) : note ajoutée, modifiée ou retirée chez le joueur.
    Note { n: crate::notes::Note },
    Unnote { id: String },
    /// Joueur → coach (1.5.1) : la bibliothèque a changé (vidéo supprimée,
    /// restaurée, ajoutée, renommée), à recharger.
    LibraryChanged,
    /// Joueur → coach (1.6.0) : toutes les notes du joueur sur `video`, après
    /// une modification chez lui (remplacent celles connues du coach).
    PlayerNotes { video: String, notes: Vec<crate::notes::Note> },
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(tag = "t")]
pub enum HelloReply {
    Accepted { name: String },
    Refused,
    NoAnswer,
}

/// Bibliothèque envoyée au coach : vidéos (sans chemin local) et événements de
/// jeu utiles à leurs titres et moments forts.
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct Library {
    pub videos: Vec<VideoRow>,
    pub events: Vec<GameEvent>,
    /// Absent chez un joueur en 1.3.0 ; formes inconnues ignorées.
    #[serde(default, deserialize_with = "crate::annotate::lenient_list")]
    pub annotations: Vec<crate::annotate::Annotation>,
    /// Analyses terminées par ce coach (absent avant la 1.5.2).
    #[serde(default)]
    pub reviews: Vec<crate::db::Review>,
    /// Notes du joueur et de ce coach sur les vidéos partagées (1.6.0).
    #[serde(default)]
    pub notes: Vec<crate::notes::Note>,
    /// Demandes de review en attente (1.6.0).
    #[serde(default)]
    pub requests: Vec<crate::notes::ReviewRequest>,
}

/// Notes du joueur envoyées au plus par vidéo (`LiveMsg::PlayerNotes`).
pub const MAX_PLAYER_NOTES: usize = 300;
/// Plafonds d'une bibliothèque reçue (données hostiles).
const MAX_LIB_NOTES: usize = 50_000;
const MAX_LIB_VIDEOS: usize = 50_000;
const MAX_LIB_EVENTS: usize = 200_000;
pub(crate) const MAX_LIB_ANNOTATIONS: usize = 50_000;
const MAX_LIB_REQUESTS: usize = 5_000;

/// Note reçue d'un autre PC, acceptable ? (le nom d'auteur est nettoyé).
pub(crate) fn accept_note(n: &mut crate::notes::Note) -> bool {
    n.author = crate::notes::clean(&n.author, 40);
    crate::notes::validate(n).is_ok() && crate::notes::valid_uuid(&n.video) && n.created_ms.is_finite() && n.author_id.len() <= 64
}

impl Library {
    /// Côté coach : retire ce qui est invalide et plafonne les listes.
    pub(crate) fn sanitize(&mut self) {
        use crate::notes::{clean, valid_uuid};
        // L'uuid sert de nom de fichier dans le cache du coach (miniatures,
        // vidéos téléchargées) : jamais de « ..\ » ni de chemin (H1).
        self.videos.retain(|v| valid_uuid(&v.uuid) && v.created_ms.is_finite() && v.duration.is_finite());
        self.videos.truncate(MAX_LIB_VIDEOS);
        for v in &mut self.videos {
            v.path = String::new(); // remplacé par l'adresse du lecteur local
            v.kind = clean(&v.kind, 16);
            v.name = v.name.as_deref().map(|n| clean(n, 120));
            v.game = v.game.as_deref().map(|g| clean(g, 60));
            v.size = v.size.max(0);
            v.recycled_ms = v.recycled_ms.filter(|x| x.is_finite());
            v.start_ms = v.start_ms.filter(|x| x.is_finite());
        }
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
        self.requests.retain(|r| {
            crate::notes::valid_uuid(&r.video) && r.question == crate::notes::clean(&r.question, crate::notes::MAX_QUESTION) && r.created_ms.is_finite()
        });
        self.requests.truncate(MAX_LIB_REQUESTS);
        for r in &mut self.reviews {
            r.homework = crate::notes::clean(&r.homework, crate::notes::MAX_QUESTION);
        }
    }
}

/// Événements envoyés à l'interface.
#[derive(Debug, Clone)]
pub enum CoachEvent {
    /// Côté joueur : un coach inconnu demande l'accès.
    Request { id: String, name: String },
    /// Côté joueur : la demande n'attend plus de réponse (expirée, coach parti).
    RequestClosed { id: String },
    /// Côté joueur : un coach s'est connecté ou déconnecté.
    SessionsChanged,
    /// Côté coach : l'état de la connexion au joueur a changé.
    RemoteChanged,
    /// Côté joueur : un coach a ajouté (`by`) ou retiré une annotation.
    AnnotationsChanged { video: String, by: Option<String> },
    /// Côté joueur : un coach a marqué (ou démarqué) son analyse comme terminée.
    ReviewChanged { video: String, by: String, done: bool },
    /// Côté joueur : un coach propose de regarder une vidéo ensemble.
    LiveRequest { id: String, name: String, uuid: String },
    /// Visionnage ensemble : message de l'autre (`from` = son identité).
    Live { from: String, m: LiveMsg },
    /// Notes d'une vidéo modifiées par l'autre (1.6.0). Côté joueur : `by` =
    /// nom du coach qui a ajouté une note ; côté coach : notes du joueur.
    NotesChanged { video: String, by: Option<String> },
    /// Côté joueur : un coach a jugé le devoir d'une analyse (1.6.0).
    HomeworkJudged { video: String },
    /// Côté coach : un joueur suivi demande une review (avis reçu).
    ReviewAsked { from: String, video: String, title: String, question: String },
}

/// Nom annoncé par l'autre PC : une ligne, sans caractères de contrôle ni
/// d'inversion du sens d'écriture, 40 caractères au plus.
pub(crate) fn clean_name(s: &str, fallback: &str) -> String {
    let n = crate::notes::clean(&s.replace(['\n', '\r'], " "), 40);
    if n.is_empty() { fallback.into() } else { n }
}

/// Envoie un événement à l'interface et la redessine.
#[derive(Clone)]
pub struct Notify(pub Sender<AppEvent>);

impl Notify {
    pub fn send(&self, ev: CoachEvent) {
        let _ = self.0.send(AppEvent::Coach(ev));
        crate::window::repaint();
    }
    pub fn app(&self, ev: AppEvent) {
        let _ = self.0.send(ev);
        crate::window::repaint();
    }
}

// ---------------------------------------------------------------- Runtime + identité

pub fn runtime() -> &'static tokio::runtime::Runtime {
    static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("coach-net")
            .enable_all()
            .build()
            .expect("runtime réseau")
    })
}

/// Identité du PC, gardée en mémoire : un seul thread la crée au premier usage
/// (sinon le code affiché et l'endpoint pourraient avoir deux clés différentes).
static KEY: Mutex<Option<SecretKey>> = Mutex::new(None);

fn load_or_create_key() -> SecretKey {
    let mut slot = KEY.lock().unwrap();
    if let Some(k) = slot.as_ref() {
        return k.clone();
    }
    let path = &crate::paths::get().identity;
    let key = std::fs::read(path)
        .ok()
        .and_then(|b| <[u8; 32]>::try_from(b.as_slice()).ok())
        .map(|arr| SecretKey::from_bytes(&arr))
        .unwrap_or_else(|| {
            // Fichier illisible : mis de côté plutôt qu'écrasé.
            if path.exists() {
                let _ = std::fs::rename(path, path.with_extension("key.bad"));
            }
            let k = SecretKey::generate();
            // Écriture atomique (L9) : une coupure ne laisse jamais une clé
            // tronquée, qui changerait l'identité aux yeux des joueurs.
            let tmp = path.with_extension("key.tmp");
            if std::fs::write(&tmp, k.to_bytes()).is_ok() {
                let _ = std::fs::rename(&tmp, path);
            }
            k
        });
    *slot = Some(key.clone());
    key
}

static ENDPOINT: Mutex<Option<Endpoint>> = Mutex::new(None);

/// Endpoint réseau de l'app (créé au premier besoin). À appeler hors du runtime.
pub fn endpoint() -> Result<Endpoint, String> {
    let mut slot = ENDPOINT.lock().unwrap();
    if let Some(ep) = slot.as_ref() {
        return Ok(ep.clone());
    }
    let key = load_or_create_key();
    let ep = runtime()
        .block_on(Endpoint::builder(presets::N0).secret_key(key).alpns(vec![ALPN.to_vec(), notice::ALPN.to_vec()]).bind())
        .map_err(|e| format!("Réseau indisponible : {e}"))?;
    runtime().spawn(host::accept_loop(ep.clone()));
    *slot = Some(ep.clone());
    Ok(ep)
}

/// Code à donner au coach (identité publique, en base32).
pub fn my_code() -> String {
    encode_code(&load_or_create_key().public())
}

/// Nouvelle identité : l'ancien code et les autorisations ne valent plus.
pub fn reset_identity() {
    let old = ENDPOINT.lock().unwrap().take();
    if let Some(ep) = old {
        runtime().block_on(ep.close());
    }
    let _ = std::fs::remove_file(&crate::paths::get().identity);
    KEY.lock().unwrap().take();
    let _ = load_or_create_key();
}

const B32: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";

/// Clé publique → 52 caractères base32 (RFC 4648, minuscules, sans remplissage).
pub fn encode_code(id: &EndpointId) -> String {
    let mut out = String::with_capacity(52);
    let (mut buf, mut bits) = (0u32, 0u32);
    for &b in id.as_bytes() {
        buf = (buf << 8) | b as u32;
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(B32[((buf >> bits) & 31) as usize] as char);
        }
    }
    if bits > 0 {
        out.push(B32[((buf << (5 - bits)) & 31) as usize] as char);
    }
    out
}

/// Code collé par l'utilisateur → identité (espaces, tirets et casse tolérés).
pub fn parse_code(code: &str) -> Option<EndpointId> {
    let clean: String = code.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>().to_ascii_lowercase();
    clean.parse::<EndpointId>().ok()
}

pub fn id_string(id: &EndpointId) -> String {
    encode_code(id)
}

// ---------------------------------------------------------------- Encodage

pub(crate) fn encode<T: Serialize>(v: &T) -> Vec<u8> {
    serde_json::to_vec(v).unwrap_or_default()
}

pub(crate) fn decode<T: for<'a> Deserialize<'a>>(b: &[u8]) -> Result<T, String> {
    serde_json::from_slice(b).map_err(|e| format!("Message illisible : {e}"))
}

/// Réponse : octet d'état puis charge utile.
pub(crate) fn ok_frame(payload: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(payload.len() + 1);
    v.push(0);
    v.extend_from_slice(payload);
    v
}

pub(crate) fn err_frame(msg: &str) -> Vec<u8> {
    let mut v = vec![1];
    v.extend_from_slice(msg.as_bytes());
    v
}

pub(crate) fn split_frame(mut v: Vec<u8>) -> Result<Vec<u8>, String> {
    match v.first() {
        Some(0) => {
            v.remove(0);
            Ok(v)
        }
        Some(1) => Err(String::from_utf8_lossy(&v[1..]).into_owned()),
        _ => Err("Réponse vide".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_round_trip() {
        let id = SecretKey::generate().public();
        let code = encode_code(&id);
        assert_eq!(code.len(), 52);
        assert_eq!(parse_code(&code), Some(id));
        assert_eq!(parse_code(&format!("  {}  ", code.to_uppercase())), Some(id));
        assert_eq!(parse_code("pas un code"), None);
    }

    #[test]
    fn requests_round_trip() {
        for r in [
            Request::Hello { name: "Coach".into(), version: "1.3.0".into() },
            Request::List,
            Request::Thumb { uuid: "u".into() },
            Request::Read { uuid: "u".into(), offset: 42, len: 1024 },
            Request::Unannotate { id: "a".into() },
            Request::Live { m: LiveMsg::State { seq: 3, uuid: "u".into(), at: 12.5, paused: true, hb: false } },
            Request::Live { m: LiveMsg::Pointer { seq: 4, p: Some([0.5, 0.25]), laser: true } },
            Request::Live { m: LiveMsg::Refused { why: String::new() } },
            Request::Review { uuid: "u".into(), done: true, homework: "Ward avant 3:00".into() },
            Request::Unnote { id: "n".into() },
            Request::HomeworkKept { uuid: "u".into(), kept: Some(false) },
            Request::Live { m: LiveMsg::PlayerNotes { video: "u".into(), notes: vec![] } },
        ] {
            assert_eq!(decode::<Request>(&encode(&r)).unwrap(), r);
        }
    }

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

    #[test]
    fn old_versions_stay_compatible() {
        // Coach 1.5.x : `Review` sans devoir.
        let r: Request = decode(br#"{"t":"Review","uuid":"u","done":true}"#).unwrap();
        assert_eq!(r, Request::Review { uuid: "u".into(), done: true, homework: String::new() });
        // Joueur 1.5.x : bibliothèque sans notes ni demandes.
        let l: Library = decode(br#"{"videos":[],"events":[]}"#).unwrap();
        assert!(l.notes.is_empty() && l.requests.is_empty());
        // Un 1.5.x ne comprend pas les nouvelles requêtes : « Message illisible ».
        #[derive(Deserialize)]
        #[serde(tag = "t")]
        #[allow(dead_code)]
        enum Old {
            List,
        }
        let e = decode::<Old>(&encode(&Request::Unnote { id: "n".into() })).err().unwrap();
        assert!(e.starts_with("Message illisible"));
    }

    #[test]
    fn libraries_are_sanitized() {
        let mut l = Library {
            notes: vec![note("ok", "bien"), note("../x", "chemin"), note("vide", ""), crate::notes::Note { t: f64::INFINITY, ..note("inf", "x") }],
            requests: vec![
                crate::notes::ReviewRequest { video: "v".into(), question: "Pourquoi ?".into(), created_ms: 0.0, to: vec![] },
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
        assert!(!l.notes.iter().any(|n| n.id == "../x" || n.id == "vide" || n.id == "inf"));
        assert_eq!(l.requests.len(), 1);
    }

    #[test]
    fn frames() {
        assert_eq!(split_frame(ok_frame(b"abc")).unwrap(), b"abc");
        assert_eq!(split_frame(err_frame("non")).unwrap_err(), "non");
        assert!(split_frame(vec![]).is_err());
    }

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
