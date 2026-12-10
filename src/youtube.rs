//! Upload to YouTube through the official YouTube Data API v3.
//!
//! Sign-in: OAuth 2.0 "desktop app" flow with a local redirect
//! (http://127.0.0.1:<port>). The user supplies their own Google Cloud
//! client ID (free). Upload: "resumable" upload in 8 MB chunks.

use crate::i18n::{tr, trf};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::net::TcpListener;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// OAuth scopes requested: upload videos, and read the channel name.
const SCOPES: &str = "https://www.googleapis.com/auth/youtube.upload https://www.googleapis.com/auth/youtube.readonly";
/// Size of one upload chunk. The resumable protocol requires every chunk but
/// the last to be a multiple of 256 KB.
const CHUNK: usize = 8 * 1024 * 1024; // multiple of 256 KB

/// HTTP client for the Google APIs, using the Windows TLS stack.
fn agent() -> Result<ureq::Agent, String> {
    let tls = native_tls::TlsConnector::new().map_err(|e| e.to_string())?;
    Ok(ureq::AgentBuilder::new()
        .tls_connector(Arc::new(tls))
        // Redirects are never followed: the resumable upload answers 308 to
        // mean "chunk received, continue", which must reach our code as is.
        .redirects(0)
        .timeout_connect(Duration::from_secs(15))
        .timeout_read(Duration::from_secs(120))
        // Long write timeout: one 8 MB chunk on a slow uplink takes a while.
        .timeout_write(Duration::from_secs(300))
        .build())
}

/// Percent-encodes a URL query component (RFC 3986 unreserved characters
/// are kept, everything else becomes %XX).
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

/// URL-safe Base64 without padding (RFC 4648 §5).
fn b64url(data: &[u8]) -> String {
    /// The URL-safe alphabet ('-' and '_' instead of '+' and '/').
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        // k input bytes give k + 1 output characters: no padding is emitted.
        for i in 0..=c.len() {
            out.push(A[(n >> (18 - 6 * i) & 63) as usize] as char);
        }
    }
    out
}

/// Decodes a percent-encoded query value ('+' means a space). Works on bytes
/// so that a stray '%' next to a multi-byte character can never panic on a
/// char boundary; invalid sequences are kept literally.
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

/// Turns an HTTP error into a message for the user, preferring the
/// explanation Google puts in the JSON body over the bare status code.
fn err_text(e: ureq::Error) -> String {
    match e {
        ureq::Error::Status(code, resp) => {
            let body = resp.into_string().unwrap_or_default();
            // The API uses {"error":{"message":…}}; the OAuth endpoints use
            // {"error":…,"error_description":…}.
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
            format!("HTTP {code}: {msg}")
        }
        e => e.to_string(),
    }
}

/// Opens the URL in the default browser (through an absolute System32 path).
fn open_browser(url: &str) {
    let mut c = std::process::Command::new(crate::util::system_tool("rundll32.exe"));
    c.args(["url.dll,FileProtocolHandler", url]);
    let _ = c.spawn();
}

/// Signs in to Google in the browser. Blocks until the user finishes (or for
/// 2 minutes). Result of a sign-in: (refresh_token, channel name).
pub fn connect(client_id: &str, client_secret: &str) -> Result<(String, String), String> {
    if client_id.trim().is_empty() {
        return Err(tr("Enter the Google client ID first").into());
    }
    // Port 0: the OS picks a free port, which Google accepts for loopback
    // redirects of desktop apps.
    let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let redirect = format!("http://127.0.0.1:{port}");
    // Random value echoed back by Google: proves the redirect answers *this* request.
    let state = uuid::Uuid::new_v4().simple().to_string();
    // PKCE (RFC 7636): another program that intercepted the code could not
    // exchange it without this secret.
    let verifier = format!("{}{}", uuid::Uuid::new_v4().simple(), uuid::Uuid::new_v4().simple());
    let challenge = b64url(&<sha2::Sha256 as sha2::Digest>::digest(verifier.as_bytes()));
    let url = format!(
        "https://accounts.google.com/o/oauth2/v2/auth?client_id={}&redirect_uri={}&response_type=code&scope={}&access_type=offline&prompt=consent&state={state}&code_challenge={challenge}&code_challenge_method=S256",
        enc(client_id.trim()),
        enc(&redirect),
        enc(SCOPES)
    );
    open_browser(&url);

    // Wait for the redirect (2 min max). A connection without the right
    // `state` (stray tab, other local program) is ignored, not fatal.
    listener.set_nonblocking(true).ok();
    let start = std::time::Instant::now();
    let code = loop {
        // Checked on every pass: repeated local connections do not extend
        // the wait.
        if start.elapsed() >= Duration::from_secs(120) {
            return Err(tr("Sign-in canceled (timed out)").into());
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
        // Only the request line is needed ("GET /?code=…&state=… HTTP/1.1"),
        // and its size is capped so a local client cannot feed us endlessly.
        let mut line = String::new();
        if BufReader::new((&stream).take(8192)).read_line(&mut line).is_err() {
            continue;
        }
        let query = line.split_whitespace().nth(1).and_then(|p| p.split_once('?')).map(|(_, q)| q.to_string()).unwrap_or_default();
        let get = |k: &str| query.split('&').find_map(|kv| kv.split_once('=').filter(|(a, _)| *a == k).map(|(_, v)| dec(v)));
        let state_ok = get("state").as_deref() == Some(state.as_str());
        let code = get("code").filter(|_| state_ok);
        // Page shown in the user's browser tab.
        let page = if code.is_some() {
            format!(
                "<html><meta charset=utf-8><body style=\"font-family:system-ui;text-align:center;padding-top:80px\"><h2>{}</h2><p>{}</p></body></html>",
                tr("Connected to YouTube"),
                trf("You can close this tab and go back to {app}.", &[("app", &crate::util::APP_NAME)])
            )
        } else {
            format!(
                "<html><meta charset=utf-8><body style=\"font-family:system-ui;text-align:center;padding-top:80px\"><h2>{}</h2></body></html>",
                tr("Sign-in refused")
            )
        };
        let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{page}", page.len());
        drop(stream);
        if let Some(c) = code {
            break c;
        }
        // Right `state` but no code: Google reported a refusal (e.g. the
        // user clicked "Cancel"). Anything else was not our redirect.
        if state_ok {
            return Err(get("error").unwrap_or_else(|| tr("Sign-in refused").into()));
        }
    };

    // Exchange the one-time code for tokens.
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
    let refresh = tok.get("refresh_token").and_then(Value::as_str).ok_or(tr("Google did not return a token"))?.to_string();
    let access = tok.get("access_token").and_then(Value::as_str).unwrap_or("");
    // The channel name is only cosmetic: a failure here falls back to a
    // generic label rather than failing the sign-in.
    let channel = a
        .get("https://www.googleapis.com/youtube/v3/channels?part=snippet&mine=true")
        .set("Authorization", &format!("Bearer {access}"))
        .call()
        .ok()
        .and_then(|r| r.into_json::<Value>().ok())
        .and_then(|v| v.pointer("/items/0/snippet/title").and_then(Value::as_str).map(String::from))
        .unwrap_or_else(|| "YouTube channel".into());
    Ok((refresh, channel))
}

/// Gets a short-lived access token from the stored refresh token.
fn access_token(a: &ureq::Agent, id: &str, secret: &str, refresh: &str) -> Result<String, String> {
    let v: Value = a
        .post("https://oauth2.googleapis.com/token")
        .send_form(&[("client_id", id.trim()), ("client_secret", secret.trim()), ("refresh_token", refresh), ("grant_type", "refresh_token")])
        .map_err(err_text)?
        .into_json()
        .map_err(|e| e.to_string())?;
    v.get("access_token").and_then(Value::as_str).map(String::from).ok_or_else(|| tr("YouTube session expired, sign in again").into())
}

/// State of the current upload, shared with the UI.
#[derive(Clone, Debug, Default)]
pub enum Upload {
    /// No upload in progress.
    #[default]
    Idle,
    /// Uploading; the value is the progress (0..1).
    Running(f32),
    /// Finished; the value is the URL of the video.
    Done(String),
    /// Failed; the value is the message to show.
    Failed(String),
}

/// Everything needed for one upload.
pub struct Request {
    /// OAuth client ID of the user's Google Cloud project.
    pub client_id: String,
    /// OAuth client secret of that project.
    pub client_secret: String,
    /// Refresh token obtained by [`connect`].
    pub refresh_token: String,
    /// Title of the video on YouTube.
    pub title: String,
    /// Description of the video.
    pub description: String,
    /// YouTube privacy status: "private", "unlisted" or "public" (API values).
    pub privacy: &'static str,
}

/// Blocking upload; updates `state` as it progresses. Returns the URL.
pub fn upload(req: &Request, file: &Path, state: &Arc<Mutex<Upload>>) -> Result<String, String> {
    let a = agent()?;
    let mut token = access_token(&a, &req.client_id, &req.client_secret, &req.refresh_token)?;
    let mut f = std::fs::File::open(file).map_err(|e| e.to_string())?;
    let total = f.metadata().map_err(|e| e.to_string())?.len();
    // YouTube rejects titles containing '<' or '>' or longer than 100 characters.
    let title: String = req.title.replace(['<', '>'], "").chars().take(100).collect();
    // categoryId 20 is "Gaming".
    let meta = json!({
        "snippet": { "title": if title.trim().is_empty() { "Capture".to_string() } else { title }, "description": req.description, "categoryId": "20" },
        "status": { "privacyStatus": req.privacy, "selfDeclaredMadeForKids": false }
    });
    // Step 1: open the upload session; its URL comes back in `Location`.
    let init = a
        .post("https://www.googleapis.com/upload/youtube/v3/videos?uploadType=resumable&part=snippet,status")
        .set("Authorization", &format!("Bearer {token}"))
        .set("X-Upload-Content-Type", "video/mp4")
        .set("X-Upload-Content-Length", &total.to_string())
        .send_json(meta)
        .map_err(err_text)?;
    let session = init.header("Location").ok_or(tr("YouTube did not open an upload session"))?.to_string();

    // Step 2: send the file chunk by chunk, from wherever YouTube says it is.
    let mut sent: u64 = 0;
    // Chunks in a row that YouTube acknowledged nothing of.
    let mut stalled = 0;
    let mut buf = vec![0u8; CHUNK];
    loop {
        // Seek every time: after a partial acknowledgement, `sent` may be
        // behind what was last read.
        f.seek(SeekFrom::Start(sent)).map_err(|e| e.to_string())?;
        // `read` may return less than asked: fill the chunk completely so
        // its size stays a multiple of 256 KB (except for the last one).
        let mut n = 0;
        while n < CHUNK {
            let r = f.read(&mut buf[n..]).map_err(|e| e.to_string())?;
            if r == 0 {
                break;
            }
            n += r;
        }
        let end = sent + n as u64;
        // An empty chunk with "bytes */total" just asks for the upload status.
        let range = if n == 0 { format!("bytes */{total}") } else { format!("bytes {sent}-{}/{total}", end - 1) };
        let mut tries = 0;
        let mut renewed = false;
        let resp = loop {
            match a.put(&session).set("Authorization", &format!("Bearer {token}")).set("Content-Range", &range).send_bytes(&buf[..n]) {
                Ok(r) => break r,
                // The access token lasts an hour, a long upload outlives it:
                // get a new one and send the same chunk again, once.
                Err(ureq::Error::Status(401, _)) if !renewed => {
                    renewed = true;
                    token = access_token(&a, &req.client_id, &req.client_secret, &req.refresh_token)?;
                }
                // 4xx: the request itself is wrong, retrying cannot help.
                Err(ureq::Error::Status(c, r)) if c < 500 => return Err(err_text(ureq::Error::Status(c, r))),
                Err(e) if tries >= 4 => return Err(err_text(e)),
                // Server or network error: retry the same chunk, waiting longer each time.
                Err(_) => {
                    tries += 1;
                    std::thread::sleep(Duration::from_secs(2 * tries));
                }
            }
        };
        match resp.status() {
            200 | 201 => {
                let v: Value = resp.into_json().map_err(|e| e.to_string())?;
                let id = v.get("id").and_then(Value::as_str).ok_or(tr("Unexpected response from YouTube"))?;
                return Ok(format!("https://youtu.be/{id}"));
            }
            308 => {
                // "Range: bytes=0-N" = bytes received by YouTube. No header
                // means nothing of this chunk was kept: send it again.
                let before = sent;
                sent = resp
                    .header("Range")
                    .and_then(|r| r.rsplit('-').next())
                    .and_then(|n| n.parse::<u64>().ok())
                    .map(|n| n + 1)
                    .unwrap_or(sent);
                // Never the same chunk for ever: give up after a few tries.
                stalled = if sent > before { 0 } else { stalled + 1 };
                if stalled >= 5 {
                    return Err(tr("Unexpected response from YouTube").to_string());
                }
                *state.lock().unwrap() = Upload::Running(sent as f32 / total.max(1) as f32);
            }
            c => return Err(trf("Unexpected status: {c}", &[("c", &c)])),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_challenge_is_base64url_sha256() {
        // Test vector from RFC 7636, appendix B.
        let v = "dBjftJeZ4CVP-mB92K9uhvdojWlZ8Pcuo3t2BLasfJ8";
        assert_eq!(b64url(&<sha2::Sha256 as sha2::Digest>::digest(v.as_bytes())), "eCEeisNzLHcrsE5MLhnrBPoIZbli2vGW3C8XQVQNOfY");
    }

    #[test]
    fn dec_never_panics_on_multibyte() {
        assert_eq!(dec("a%41+b"), "aA b");
        // The accented letter is test data: a multi-byte character right after '%'.
        let _ = dec("%é%");
        let _ = dec("%\u{1F600}x");
    }
}
