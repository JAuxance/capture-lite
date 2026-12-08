//! Avis entre un joueur et ses coachs, sans serveur : chaque avis va
//! directement d'un Lookout à l'autre (même connexion chiffrée que le mode
//! Coach, protocole à part). Aujourd'hui : « demande de review », pour que le
//! coach soit prévenu sans avoir à ouvrir la bibliothèque du joueur.
//!
//! Seuls les contacts déjà liés par le mode Coach (coachs acceptés, joueurs
//! suivis) peuvent s'en envoyer. Un avis pour quelqu'un dont Lookout est fermé
//! attend ici et part dès qu'il devient joignable (nouvel essai chaque minute
//! tant que Lookout est ouvert).
//!
//! Protocole (ALPN `lookout/notice/1`) : l'expéditeur ouvre un flux
//! bidirectionnel, écrit un `Batch` en JSON et ferme son côté ; le
//! destinataire répond par une trame (0 = reçu, 1 = refusé + raison).

use super::{decode, encode, err_frame, id_string, ok_frame, parse_code, runtime, split_frame, CoachEvent, Notify};
use crate::db::{Db, OutNotice};
use crate::paths;
use iroh::endpoint::Connection;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

pub const ALPN: &[u8] = b"lookout/notice/1";
/// Longueur maximale d'un titre de vidéo dans un avis.
const MAX_TITLE: usize = 200;
/// Avis au plus par envoi.
const MAX_BATCH: usize = 100;
const MAX_FRAME: usize = 1 << 20;
/// Nouvel essai des avis en attente.
const RETRY: Duration = Duration::from_secs(60);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// Contenu d'un avis.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "t", rename_all = "lowercase")]
pub enum Notice {
    /// Joueur → coach : nouvelle demande de review.
    Review { video: String, title: String, question: String },
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
struct WireMsg {
    id: String,
    /// `Notice` en JSON.
    body: String,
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

/// Réessaie tout de suite les avis en attente.
pub fn kick() {
    kick_signal().notify_one();
}

/// Envoie un avis à `peer` : gardé ici, remis dès que possible.
pub fn send(db: &Db, peer: &str, notice: &Notice) -> Result<(), String> {
    if !db.contacts().iter().any(|(id, _)| id == peer) {
        return Err("Contact inconnu".into());
    }
    let body = serde_json::to_string(notice).map_err(|e| e.to_string())?;
    let n = OutNotice { id: crate::notes::new_id(), peer: peer.to_string(), body, created_ms: crate::db::now_ms() };
    db.queue_notice(&n).map_err(|e| e.to_string())?;
    ensure_running();
    kick();
    Ok(())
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

/// Envoie les avis en attente, un envoi par contact, en parallèle.
async fn deliver_all(ep: &iroh::Endpoint) {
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
            for chunk in msgs.chunks(MAX_BATCH) {
                let batch = Batch { msgs: chunk.iter().map(|m| WireMsg { id: m.id.clone(), body: m.body.clone(), created_ms: m.created_ms }).collect() };
                if deliver(&ep, &peer, &batch).await.is_err() {
                    return; // joignable plus tard
                }
                let ids: Vec<String> = chunk.iter().map(|m| m.id.clone()).collect();
                let _ = tokio::task::spawn_blocking(move || Db::open(&paths::get().db).and_then(|db| db.mark_delivered(&ids))).await;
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

/// Avis reçu acceptable ? Renvoie l'événement à transmettre à l'interface.
/// Tout ce qui vient de l'autre PC est vérifié et nettoyé.
fn accept(from: &str, w: &WireMsg) -> Option<CoachEvent> {
    if !crate::notes::valid_uuid(&w.id) {
        return None;
    }
    match serde_json::from_str::<Notice>(&w.body).ok()? {
        Notice::Review { video, title, question } => {
            if !crate::notes::valid_uuid(&video) {
                return None;
            }
            let title = crate::notes::clean(&title, MAX_TITLE);
            let question = crate::notes::clean(&question, crate::notes::MAX_QUESTION);
            Some(CoachEvent::ReviewAsked { from: from.to_string(), video, title, question })
        }
    }
}

/// Côté destinataire : une connexion entrante.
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
                    // Un avis illisible (version plus récente) est ignoré mais
                    // accusé : l'expéditeur ne le renverra pas sans fin.
                    if let Some(n) = NOTIFY.lock().unwrap().as_ref() {
                        for ev in batch.msgs.iter().take(MAX_BATCH).filter_map(|w| accept(&from, w)) {
                            n.send(ev);
                        }
                    }
                    ok_frame(b"")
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

    fn wire(body: &str) -> WireMsg {
        WireMsg { id: "abc-1".into(), body: body.into(), created_ms: 1.0 }
    }

    #[test]
    fn incoming_notices_are_checked() {
        let n = Notice::Review { video: "v-1".into(), title: " Ma partie \u{202e}".into(), question: "Pourquoi ?\u{7}".into() };
        let ev = accept("joueur", &wire(&serde_json::to_string(&n).unwrap())).unwrap();
        match ev {
            CoachEvent::ReviewAsked { from, video, title, question } => {
                assert_eq!((from.as_str(), video.as_str(), title.as_str(), question.as_str()), ("joueur", "v-1", "Ma partie", "Pourquoi ?"));
            }
            _ => panic!("événement inattendu"),
        }
        // Vidéo désignée par un chemin, identifiant invalide, texte libre de l'ancienne messagerie : refusés.
        assert!(accept("joueur", &wire(r#"{"t":"review","video":"../x","title":"","question":""}"#)).is_none());
        assert!(accept("joueur", &WireMsg { id: "../x".into(), ..wire(r#"{"t":"review","video":"v","title":"","question":""}"#) }).is_none());
        assert!(accept("joueur", &wire("Salut")).is_none());
        assert!(accept("joueur", &wire(r#"{"t":"inconnu"}"#)).is_none());
    }

    #[test]
    fn batch_round_trip() {
        let b = Batch { msgs: vec![wire(r#"{"t":"review"}"#)] };
        assert_eq!(decode::<Batch>(&encode(&b)).unwrap(), b);
    }
}
