//! HTTP client for the League client API (LCU) and other local Riot APIs.
//!
//! The client serves HTTPS on 127.0.0.1 with a self-signed certificate and
//! HTTP Basic auth (`riot:<token>`). Requests never go through a proxy.

use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;

/// Error of an API call.
#[derive(Debug, Clone)]
pub enum Error {
    /// The server answered with an error status (404 usually means "absent").
    Status(u16, String),
    /// No answer: connection refused, timeout, TLS failure...
    Net(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Status(code, body) => {
                // The client returns {"message": "..."} on most errors.
                let msg = serde_json::from_str::<Value>(body)
                    .ok()
                    .and_then(|v| v.get("message").and_then(Value::as_str).map(str::to_string))
                    .unwrap_or_else(|| body.chars().take(160).collect());
                write!(f, "HTTP {code}: {msg}")
            }
            Error::Net(e) => write!(f, "{e}"),
        }
    }
}

impl Error {
    /// True for HTTP 404, which the client uses for "nothing there".
    pub fn not_found(&self) -> bool {
        matches!(self, Error::Status(404, _))
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// Standard base64 (with padding), enough for the Basic auth header.
pub fn base64(input: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = (b[0] as u32) << 16 | (b[1] as u32) << 8 | b[2] as u32;
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(T[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// TLS connector that accepts the client's self-signed certificate. Only
/// ever used for 127.0.0.1.
pub fn local_tls() -> Option<native_tls::TlsConnector> {
    native_tls::TlsConnector::builder()
        .danger_accept_invalid_certs(true)
        .danger_accept_invalid_hostnames(true)
        .build()
        .ok()
}

/// Client for one local Riot API. Cheap to clone (shared agent).
#[derive(Clone)]
pub struct Lcu {
    base: String,
    auth: String,
    agent: ureq::Agent,
}

impl Lcu {
    /// Client for `https://127.0.0.1:<port>` with user `riot` and password `token`.
    pub fn new(port: u16, token: &str) -> Lcu {
        let mut b = ureq::AgentBuilder::new().timeout_connect(Duration::from_secs(3)).timeout(Duration::from_secs(12));
        if let Some(tls) = local_tls() {
            b = b.tls_connector(Arc::new(tls));
        }
        Lcu {
            base: format!("https://127.0.0.1:{port}"),
            auth: format!("Basic {}", base64(format!("riot:{token}").as_bytes())),
            agent: b.build(),
        }
    }

    /// Value of the Authorization header (also used by the WebSocket).
    pub fn auth_header(&self) -> &str {
        &self.auth
    }

    fn url(&self, path: &str) -> String {
        if path.starts_with('/') {
            format!("{}{}", self.base, path)
        } else {
            format!("{}/{}", self.base, path)
        }
    }

    /// Sends a request with an optional JSON body and parses the JSON answer
    /// (`Value::Null` for an empty body, e.g. 204).
    pub fn request(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Value> {
        let req = self.agent.request(method, &self.url(path)).set("Authorization", &self.auth).set("Accept", "application/json");
        let res = match body {
            Some(b) => req.send_json(b),
            None => req.call(),
        };
        match res {
            Ok(r) => {
                let text = r.into_string().map_err(|e| Error::Net(e.to_string()))?;
                if text.trim().is_empty() {
                    Ok(Value::Null)
                } else {
                    // Some endpoints answer plain text: keep it as a JSON string.
                    Ok(serde_json::from_str(&text).unwrap_or(Value::String(text)))
                }
            }
            Err(ureq::Error::Status(code, r)) => Err(Error::Status(code, r.into_string().unwrap_or_default())),
            Err(e) => Err(Error::Net(e.to_string())),
        }
    }

    pub fn get(&self, path: &str) -> Result<Value> {
        self.request("GET", path, None)
    }

    /// GET that maps 404 to `None` (the resource does not exist right now).
    pub fn get_opt(&self, path: &str) -> Result<Option<Value>> {
        match self.get(path) {
            Ok(v) => Ok(Some(v)),
            Err(e) if e.not_found() => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub fn post(&self, path: &str, body: Option<&Value>) -> Result<Value> {
        self.request("POST", path, body)
    }

    pub fn put(&self, path: &str, body: &Value) -> Result<Value> {
        self.request("PUT", path, Some(body))
    }

    pub fn patch(&self, path: &str, body: &Value) -> Result<Value> {
        self.request("PATCH", path, Some(body))
    }

    pub fn delete(&self, path: &str) -> Result<Value> {
        self.request("DELETE", path, None)
    }

    /// Raw bytes of a GET (images from `/lol-game-data/assets/...`).
    pub fn get_bytes(&self, path: &str) -> Result<Vec<u8>> {
        match self.agent.get(&self.url(path)).set("Authorization", &self.auth).call() {
            Ok(r) => {
                let mut buf = Vec::new();
                std::io::Read::read_to_end(&mut r.into_reader(), &mut buf).map_err(|e| Error::Net(e.to_string()))?;
                Ok(buf)
            }
            Err(ureq::Error::Status(code, r)) => Err(Error::Status(code, r.into_string().unwrap_or_default())),
            Err(e) => Err(Error::Net(e.to_string())),
        }
    }
}

/// Percent-encodes a path segment (names with spaces or `#`).
pub fn enc(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn base64_matches_reference() {
        assert_eq!(super::base64(b"riot:abc"), "cmlvdDphYmM=");
        assert_eq!(super::base64(b"ab"), "YWI=");
        assert_eq!(super::base64(b""), "");
    }

    #[test]
    fn encodes_riot_ids() {
        assert_eq!(super::enc("Hide on bush#KR1"), "Hide%20on%20bush%23KR1");
    }
}
