//! Messagerie entre un joueur et ses coachs, sans serveur : chaque message va
//! directement d'un Lookout à l'autre (même connexion chiffrée que le mode
//! Coach, protocole à part) et n'est gardé que sur les deux PC.
//!
//! Seuls les contacts déjà liés par le mode Coach (coachs acceptés, joueurs
//! suivis) peuvent s'écrire. Un message écrit pendant que l'autre a Lookout
//! fermé attend ici et part dès qu'il devient joignable (nouvel essai chaque
//! minute tant que Lookout est ouvert).
//!
//! Protocole (ALPN `lookout/msg/1`) : l'expéditeur ouvre un flux
//! bidirectionnel, écrit un `Batch` en JSON et ferme son côté ; le
//! destinataire répond par une trame (0 = reçu, 1 = refusé + raison).

use super::{decode, encode, err_frame, id_string, ok_frame, parse_code, runtime, split_frame, CoachEvent, Notify};
use crate::db::{ChatMessage, Db};
use crate::paths;
use iroh::endpoint::Connection;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

pub const ALPN: &[u8] = b"lookout/msg/1";
/// Longueur maximale d'un message (caractères).
pub const MAX_TEXT: usize = 2000;
/// Messages au plus par envoi.
const MAX_BATCH: usize = 100;
const MAX_FRAME: usize = 1 << 20;
/// Nouvel essai des messages en attente.
const RETRY: Duration = Duration::from_secs(60);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
struct WireMsg {
    id: String,
    text: String,
    created_ms: f64,
}

#[derive(Serialize, Deserialize, Debug, PartialEq)]
struct Batch {
    msgs: Vec<WireMsg>,
}

static NOTIFY: Mutex<Option<Notify>> = Mutex::new(None);
static RUNNING: AtomicBool = AtomicBool::new(false);

fn kick_signal() -> &'static tokio::sync::Notify {
    static K: OnceLock<tokio::sync::Notify> = OnceLock::new();
    K.get_or_init(tokio::sync::Notify::new)
}

fn notify_ui() {
    if let Some(n) = NOTIFY.lock().unwrap().as_ref() {
        n.send(CoachEvent::Messages);
    }
}

/// À l'ouverture de l'app : réception et envoi en attente, seulement s'il y a
/// au moins un contact (sinon rien n'est ouvert sur le réseau).
pub fn start(n: Notify, has_contacts: bool) {
    *NOTIFY.lock().unwrap() = Some(n);
    if has_contacts {
        ensure_running();
    }
}

/// Lance l'endpoint (réception) et la boucle d'envoi, une seule fois.
pub fn ensure_running() {
    if RUNNING.swap(true, Ordering::SeqCst) {
        kick();
        return;
    }
    std::thread::spawn(|| match super::endpoint() {
        Ok(ep) => {
            runtime().spawn(outbox(ep));
        }
        Err(_) => RUNNING.store(false, Ordering::SeqCst),
    });
}

/// Réessaie tout de suite les messages en attente.
pub fn kick() {
    kick_signal().notify_one();
}

/// Texte propre à envoyer : sans caractères de contrôle (sauf retours à la
/// ligne) ni inversion du sens d'écriture, borné.
pub fn clean_text(s: &str) -> String {
    crate::notes::clean(&s.replace("\r\n", "\n"), MAX_TEXT)
}

/// Écrit un message à `peer` : gardé ici, envoyé dès que possible.
pub fn send(db: &Db, peer: &str, text: &str) -> Result<ChatMessage, String> {
    let text = clean_text(text);
    if text.is_empty() {
        return Err("Message vide".into());
    }
    if !db.contacts().iter().any(|(id, _)| id == peer) {
        return Err("Contact inconnu".into());
    }
    let m = ChatMessage {
        id: crate::notes::new_id(),
        peer: peer.to_string(),
        outgoing: true,
        text,
        created_ms: crate::db::now_ms(),
        delivered: false,
        read: true,
    };
    db.add_message(&m).map_err(|e| e.to_string())?;
    ensure_running();
    kick();
    Ok(m)
}

async fn outbox(ep: iroh::Endpoint) {
    loop {
        deliver_all(&ep).await;
        tokio::select! {
            _ = kick_signal().notified() => {}
            _ = tokio::time::sleep(RETRY) => {}
        }
    }
}

/// Envoie les messages en attente, un envoi par contact, en parallèle.
async fn deliver_all(ep: &iroh::Endpoint) {
    let pending = tokio::task::spawn_blocking(|| Db::open(&paths::get().db).map(|db| db.pending_messages()).unwrap_or_default())
        .await
        .unwrap_or_default();
    let mut by_peer: BTreeMap<String, Vec<ChatMessage>> = BTreeMap::new();
    for m in pending {
        by_peer.entry(m.peer.clone()).or_default().push(m);
    }
    let mut tasks = Vec::new();
    for (peer, msgs) in by_peer {
        let ep = ep.clone();
        tasks.push(tokio::spawn(async move {
            for chunk in msgs.chunks(MAX_BATCH) {
                let batch = Batch { msgs: chunk.iter().map(|m| WireMsg { id: m.id.clone(), text: m.text.clone(), created_ms: m.created_ms }).collect() };
                if deliver(&ep, &peer, &batch).await.is_err() {
                    return; // joignable plus tard
                }
                let ids: Vec<String> = chunk.iter().map(|m| m.id.clone()).collect();
                let _ = tokio::task::spawn_blocking(move || Db::open(&paths::get().db).and_then(|db| db.mark_delivered(&ids))).await;
                notify_ui();
            }
        }));
    }
    for t in tasks {
        let _ = t.await;
    }
}

async fn deliver(ep: &iroh::Endpoint, peer: &str, batch: &Batch) -> Result<(), String> {
    let id = parse_code(peer).ok_or("Identité invalide")?;
    let conn = tokio::time::timeout(CONNECT_TIMEOUT, ep.connect(id, ALPN))
        .await
        .map_err(|_| "injoignable".to_string())?
        .map_err(|e| e.to_string())?;
    let exchange = async {
        let (mut send, mut recv) = conn.open_bi().await.map_err(|e| e.to_string())?;
        send.write_all(&encode(batch)).await.map_err(|e| e.to_string())?;
        send.finish().map_err(|e| e.to_string())?;
        let reply = recv.read_to_end(4096).await.map_err(|e| e.to_string())?;
        split_frame(reply).map(|_| ())
    };
    let r = tokio::time::timeout(Duration::from_secs(20), exchange).await.map_err(|_| "délai dépassé".to_string()).and_then(|r| r);
    conn.close(0u32.into(), b"bye");
    r
}

/// Message reçu acceptable ? Renvoie le message à garder.
fn accept(from: &str, w: WireMsg, now_ms: f64) -> Option<ChatMessage> {
    if !crate::notes::valid_uuid(&w.id) {
        return None;
    }
    let text = clean_text(&w.text);
    if text.is_empty() {
        return None;
    }
    // Horloge de l'autre PC : pas de message daté du futur.
    let created_ms = if w.created_ms.is_finite() && w.created_ms > 0.0 { w.created_ms.min(now_ms) } else { now_ms };
    Some(ChatMessage { id: w.id, peer: from.to_string(), outgoing: false, text, created_ms, delivered: true, read: false })
}

/// Côté destinataire : une connexion de messagerie entrante.
pub(super) async fn serve(conn: Connection) {
    let from = id_string(&conn.remote_id());
    let f = from.clone();
    let known = tokio::task::spawn_blocking(move || Db::open(&paths::get().db).map(|db| db.contacts().iter().any(|(id, _)| *id == f)).unwrap_or(false))
        .await
        .unwrap_or(false);
    if !known {
        conn.close(3u32.into(), b"unknown");
        return;
    }
    // Quelques envois par connexion au plus.
    for _ in 0..4 {
        let Ok(Ok((mut send, mut recv))) = tokio::time::timeout(Duration::from_secs(30), conn.accept_bi()).await else { break };
        let reply = match recv.read_to_end(MAX_FRAME).await {
            Ok(bytes) => match decode::<Batch>(&bytes) {
                Ok(batch) => {
                    let from = from.clone();
                    let new = tokio::task::spawn_blocking(move || {
                        let db = Db::open(&paths::get().db).ok()?;
                        let now = crate::db::now_ms();
                        let mut new = 0;
                        for w in batch.msgs.into_iter().take(MAX_BATCH) {
                            if let Some(m) = accept(&from, w, now) {
                                new += db.add_message(&m).unwrap_or(false) as usize;
                            }
                        }
                        Some(new)
                    })
                    .await
                    .ok()
                    .flatten();
                    match new {
                        Some(n) => {
                            if n > 0 {
                                notify_ui();
                            }
                            ok_frame(b"")
                        }
                        None => err_frame("Enregistrement impossible"),
                    }
                }
                Err(e) => err_frame(&e),
            },
            Err(_) => break,
        };
        let _ = send.write_all(&reply).await;
        let _ = send.finish();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn incoming_messages_are_checked() {
        let w = |id: &str, text: &str, t: f64| WireMsg { id: id.into(), text: text.into(), created_ms: t };
        let m = accept("coach", w("abc-1", "  Salut\r\nça va ? \u{202e}", 1_000.0), 5_000.0).unwrap();
        assert_eq!((m.text.as_str(), m.created_ms, m.outgoing, m.read), ("Salut\nça va ?", 1_000.0, false, false));
        // Daté du futur : ramené à maintenant.
        assert_eq!(accept("coach", w("abc-2", "x", 9e15), 5_000.0).unwrap().created_ms, 5_000.0);
        assert!(accept("coach", w("../x", "x", 1.0), 5_000.0).is_none());
        assert!(accept("coach", w("abc-3", " \u{7} ", 1.0), 5_000.0).is_none());
        let long = "é".repeat(MAX_TEXT + 50);
        assert_eq!(accept("coach", w("abc-4", &long, 1.0), 5_000.0).unwrap().text.chars().count(), MAX_TEXT);
    }

    /// Deux Lookout dans le même processus, vraie connexion iroh : un contact
    /// peut écrire, un inconnu est refusé.
    #[test]
    #[ignore = "réseau"]
    fn contact_delivers_and_stranger_is_refused() {
        let dir = std::env::temp_dir().join(format!("cl-msg-{}", std::process::id()));
        std::env::set_var("CAPTURE_LITE_DATA", &dir);
        let p = paths::get();
        let coach_key = iroh::SecretKey::generate();
        let coach_code = super::super::encode_code(&coach_key.public());
        Db::open(&p.db).unwrap().allow_coach(&coach_code, "Coach").unwrap();

        // Destinataire : l'endpoint global de l'app.
        let (tx, rx) = std::sync::mpsc::channel();
        start(Notify(tx), true);
        let me = parse_code(&super::super::my_code()).unwrap();
        let end = std::time::Instant::now() + Duration::from_secs(30);
        let ep = loop {
            if let Some(ep) = super::super::ENDPOINT.lock().unwrap().clone() {
                break ep;
            }
            assert!(std::time::Instant::now() < end, "endpoint");
            std::thread::sleep(Duration::from_millis(100));
        };
        runtime().block_on(async { tokio::time::timeout(Duration::from_secs(20), ep.online()).await }).expect("en ligne");
        std::thread::sleep(Duration::from_secs(3));

        let bind = |k: iroh::SecretKey| runtime().block_on(iroh::Endpoint::builder(iroh::endpoint::presets::N0).secret_key(k).alpns(vec![ALPN.to_vec()]).bind()).unwrap();
        let coach = bind(coach_key);
        let batch = Batch { msgs: vec![WireMsg { id: "m-1".into(), text: "Bien joué hier".into(), created_ms: 1.0 }] };
        let target = super::super::encode_code(&me);
        runtime().block_on(deliver(&coach, &target, &batch)).expect("message remis");
        let got = Db::open(&p.db).unwrap().messages_with(&coach_code);
        assert_eq!(got.len(), 1);
        assert_eq!((got[0].text.as_str(), got[0].outgoing, got[0].read), ("Bien joué hier", false, false));
        assert!(matches!(rx.recv_timeout(Duration::from_secs(5)), Ok(crate::recorder::AppEvent::Coach(CoachEvent::Messages))));
        // Renvoi du même message : pas de doublon.
        runtime().block_on(deliver(&coach, &target, &batch)).unwrap();
        assert_eq!(Db::open(&p.db).unwrap().messages_with(&coach_code).len(), 1);

        let stranger = bind(iroh::SecretKey::generate());
        assert!(runtime().block_on(deliver(&stranger, &target, &batch)).is_err(), "inconnu refusé");
        assert_eq!(Db::open(&p.db).unwrap().contacts().len(), 1);
    }

    #[test]
    fn batch_round_trip() {
        let b = Batch { msgs: vec![WireMsg { id: "a".into(), text: "hey".into(), created_ms: 1.0 }] };
        assert_eq!(decode::<Batch>(&encode(&b)).unwrap(), b);
    }
}
