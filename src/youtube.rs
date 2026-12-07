//! Envoi sur YouTube via l'API officielle YouTube Data v3.
//!
//! Connexion : OAuth 2.0 « application de bureau » avec redirection locale
//! (http://127.0.0.1:<port>). L'utilisateur fournit son propre ID client
//! Google Cloud (gratuit). Envoi : upload « resumable » par blocs de 8 Mo.

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::net::TcpListener;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const SCOPES: &str = "https://www.googleapis.com/auth/youtube.upload https://www.googleapis.com/auth/youtube.readonly";
const CHUNK: usize = 8 * 1024 * 1024; // multiple de 256 Ko

fn agent() -> Result<ureq::Agent, String> {
    let tls = native_tls::TlsConnector::new().map_err(|e| e.to_string())?;
    Ok(ureq::AgentBuilder::new()
        .tls_connector(Arc::new(tls))
        .redirects(0)
        .timeout_connect(Duration::from_secs(15))
        .timeout_read(Duration::from_secs(120))
        .timeout_write(Duration::from_secs(300))
        .build())
}

fn enc(s: &str) -> String {
    let mut o = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => o.push(b as char),
            _ => o.push_str(&format!("%{b:02X}")),
        }
    }
    o
}

/// Base64 URL sans remplissage (RFC 4648 §5).
fn b64url(data: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..=c.len() {
            out.push(A[(n >> (18 - 6 * i) & 63) as usize] as char);
        }
    }
    out
}

fn dec(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' if i + 2 < b.len() => {
                if let Some(v) = std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok()) {
                    out.push(v);
                    i += 3;
                    continue;
                }
                out.push(b'%');
            }
            b'+' => out.push(b' '),
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn err_text(e: ureq::Error) -> String {
    match e {
        ureq::Error::Status(code, resp) => {
            let body = resp.into_string().unwrap_or_default();
            let msg = serde_json::from_str::<Value>(&body)
                .ok()
                .and_then(|v| {
                    v.pointer("/error/message")
                        .or_else(|| v.get("error_description"))
                        .or_else(|| v.get("error"))
                        .and_then(Value::as_str)
                        .map(String::from)
                })
                .unwrap_or(body);
            format!("HTTP {code} : {msg}")
        }
        e => e.to_string(),
    }
}

fn open_browser(url: &str) {
    let mut c = std::process::Command::new(crate::util::system_tool("rundll32.exe"));
    c.args(["url.dll,FileProtocolHandler", url]);
    let _ = c.spawn();
}

/// Résultat d'une connexion : (refresh_token, nom de la chaîne).
pub fn connect(client_id: &str, client_secret: &str) -> Result<(String, String), String> {
    if client_id.trim().is_empty() {
        return Err("Renseigne d'abord l'ID client Google".into());
    }
    let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let redirect = format!("http://127.0.0.1:{port}");
    let state = uuid::Uuid::new_v4().simple().to_string();
    // PKCE (RFC 7636) : un autre programme qui intercepterait le code ne peut
    // pas l'échanger sans ce secret.
    let verifier = format!("{}{}", uuid::Uuid::new_v4().simple(), uuid::Uuid::new_v4().simple());
    let challenge = b64url(&<sha2::Sha256 as sha2::Digest>::digest(verifier.as_bytes()));
    let url = format!(
        "https://accounts.google.com/o/oauth2/v2/auth?client_id={}&redirect_uri={}&response_type=code&scope={}&access_type=offline&prompt=consent&state={state}&code_challenge={challenge}&code_challenge_method=S256",
        enc(client_id.trim()),
        enc(&redirect),
        enc(SCOPES)
    );
    open_browser(&url);

    // Attend la redirection (2 min max). Une connexion sans le bon `state`
    // (onglet parasite, autre programme local) est ignorée, pas fatale.
    listener.set_nonblocking(true).ok();
    let start = std::time::Instant::now();
    let code = loop {
        // Vérifié à chaque tour : des connexions locales répétées ne
        // prolongent pas l'attente.
        if start.elapsed() >= Duration::from_secs(120) {
            return Err("Connexion annulée (délai dépassé)".into());
        }
        let mut stream = match listener.accept() {
            Ok((s, _)) => s,
            Err(_) => {
                std::thread::sleep(Duration::from_millis(200));
                continue;
            }
        };
        stream.set_nonblocking(false).ok();
        stream.set_read_timeout(Some(Duration::from_secs(5))).ok();
        let mut line = String::new();
        if BufReader::new((&stream).take(8192)).read_line(&mut line).is_err() {
            continue;
        }
        let query = line.split_whitespace().nth(1).and_then(|p| p.split_once('?')).map(|(_, q)| q.to_string()).unwrap_or_default();
        let get = |k: &str| query.split('&').find_map(|kv| kv.split_once('=').filter(|(a, _)| *a == k).map(|(_, v)| dec(v)));
        let state_ok = get("state").as_deref() == Some(state.as_str());
        let code = get("code").filter(|_| state_ok);
        let page = if code.is_some() {
            format!(
                "<html><meta charset=utf-8><body style=\"font-family:system-ui;text-align:center;padding-top:80px\"><h2>Connecté à YouTube</h2><p>Tu peux fermer cet onglet et revenir dans {}.</p></body></html>",
                crate::util::APP_NAME
            )
        } else {
            "<html><meta charset=utf-8><body style=\"font-family:system-ui;text-align:center;padding-top:80px\"><h2>Connexion refusée</h2></body></html>".into()
        };
        let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{page}", page.len());
        drop(stream);
        if let Some(c) = code {
            break c;
        }
        if state_ok {
            return Err(get("error").unwrap_or_else(|| "Connexion refusée".into()));
        }
    };

    let a = agent()?;
    let tok: Value = a
        .post("https://oauth2.googleapis.com/token")
        .send_form(&[
            ("code", code.as_str()),
            ("client_id", client_id.trim()),
            ("client_secret", client_secret.trim()),
            ("redirect_uri", redirect.as_str()),
            ("grant_type", "authorization_code"),
            ("code_verifier", verifier.as_str()),
        ])
        .map_err(err_text)?
        .into_json()
        .map_err(|e| e.to_string())?;
    let refresh = tok.get("refresh_token").and_then(Value::as_str).ok_or("Google n'a pas renvoyé de jeton")?.to_string();
    let access = tok.get("access_token").and_then(Value::as_str).unwrap_or("");
    let channel = a
        .get("https://www.googleapis.com/youtube/v3/channels?part=snippet&mine=true")
        .set("Authorization", &format!("Bearer {access}"))
        .call()
        .ok()
        .and_then(|r| r.into_json::<Value>().ok())
        .and_then(|v| v.pointer("/items/0/snippet/title").and_then(Value::as_str).map(String::from))
        .unwrap_or_else(|| "Chaîne YouTube".into());
    Ok((refresh, channel))
}

fn access_token(a: &ureq::Agent, id: &str, secret: &str, refresh: &str) -> Result<String, String> {
    let v: Value = a
        .post("https://oauth2.googleapis.com/token")
        .send_form(&[("client_id", id.trim()), ("client_secret", secret.trim()), ("refresh_token", refresh), ("grant_type", "refresh_token")])
        .map_err(err_text)?
        .into_json()
        .map_err(|e| e.to_string())?;
    v.get("access_token").and_then(Value::as_str).map(String::from).ok_or_else(|| "Session YouTube expirée, reconnecte-toi".into())
}

#[derive(Clone, Debug, Default)]
pub enum Upload {
    #[default]
    Idle,
    Running(f32),
    Done(String),
    Failed(String),
}

pub struct Request {
    pub client_id: String,
    pub client_secret: String,
    pub refresh_token: String,
    pub title: String,
    pub description: String,
    pub privacy: &'static str,
}

/// Envoi bloquant ; met à jour `state` au fil de la progression. Renvoie l'URL.
pub fn upload(req: &Request, file: &Path, state: &Arc<Mutex<Upload>>) -> Result<String, String> {
    let a = agent()?;
    let token = access_token(&a, &req.client_id, &req.client_secret, &req.refresh_token)?;
    let mut f = std::fs::File::open(file).map_err(|e| e.to_string())?;
    let total = f.metadata().map_err(|e| e.to_string())?.len();
    let title: String = req.title.replace(['<', '>'], "").chars().take(100).collect();
    let meta = json!({
        "snippet": { "title": if title.trim().is_empty() { "Capture".to_string() } else { title }, "description": req.description, "categoryId": "20" },
        "status": { "privacyStatus": req.privacy, "selfDeclaredMadeForKids": false }
    });
    let init = a
        .post("https://www.googleapis.com/upload/youtube/v3/videos?uploadType=resumable&part=snippet,status")
        .set("Authorization", &format!("Bearer {token}"))
        .set("X-Upload-Content-Type", "video/mp4")
        .set("X-Upload-Content-Length", &total.to_string())
        .send_json(meta)
        .map_err(err_text)?;
    let session = init.header("Location").ok_or("YouTube n'a pas ouvert de session d'envoi")?.to_string();

    let mut sent: u64 = 0;
    let mut buf = vec![0u8; CHUNK];
    loop {
        f.seek(SeekFrom::Start(sent)).map_err(|e| e.to_string())?;
        let mut n = 0;
        while n < CHUNK {
            let r = f.read(&mut buf[n..]).map_err(|e| e.to_string())?;
            if r == 0 {
                break;
            }
            n += r;
        }
        let end = sent + n as u64;
        let range = if n == 0 { format!("bytes */{total}") } else { format!("bytes {sent}-{}/{total}", end - 1) };
        let mut tries = 0;
        let resp = loop {
            match a.put(&session).set("Authorization", &format!("Bearer {token}")).set("Content-Range", &range).send_bytes(&buf[..n]) {
                Ok(r) => break r,
                Err(ureq::Error::Status(c, r)) if c < 500 => return Err(err_text(ureq::Error::Status(c, r))),
                Err(e) if tries >= 4 => return Err(err_text(e)),
                Err(_) => {
                    tries += 1;
                    std::thread::sleep(Duration::from_secs(2 * tries));
                }
            }
        };
        match resp.status() {
            200 | 201 => {
                let v: Value = resp.into_json().map_err(|e| e.to_string())?;
                let id = v.get("id").and_then(Value::as_str).ok_or("Réponse YouTube inattendue")?;
                return Ok(format!("https://youtu.be/{id}"));
            }
            308 => {
                // « Range: bytes=0-N » = octets reçus par YouTube.
                sent = resp
                    .header("Range")
                    .and_then(|r| r.rsplit('-').next())
                    .and_then(|n| n.parse::<u64>().ok())
                    .map(|n| n + 1)
                    .unwrap_or(end);
                *state.lock().unwrap() = Upload::Running(sent as f32 / total.max(1) as f32);
            }
            c => return Err(format!("Statut inattendu : {c}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_challenge_is_base64url_sha256() {
        let v = "dBjftJeZ4CVP-mB92K9uhvdojWlZ8Pcuo3t2BLasfJ8";
        assert_eq!(b64url(&<sha2::Sha256 as sha2::Digest>::digest(v.as_bytes())), "eCEeisNzLHcrsE5MLhnrBPoIZbli2vGW3C8XQVQNOfY");
    }

    #[test]
    fn dec_never_panics_on_multibyte() {
        assert_eq!(dec("a%41+b"), "aA b");
        let _ = dec("%é%");
        let _ = dec("%\u{1F600}x");
    }
}
