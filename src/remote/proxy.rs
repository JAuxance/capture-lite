//! Côté coach : serveur HTTP local (127.0.0.1, jeton aléatoire) que le lecteur
//! FFmpeg lit comme un fichier distant. Chaque requête `Range` est découpée en
//! blocs de 1 Mio lus chez le joueur, gardés en mémoire (LRU) : les deux FFmpeg
//! du lecteur (image et son) lisent ainsi les mêmes octets une seule fois.
//! Les blocs suivants sont préchargés pour une lecture fluide.

use super::BLOCK;
use std::collections::{HashMap, VecDeque};
use std::io::Read;
use std::sync::{Arc, Mutex};

/// Lecture distante : (uuid, position, longueur) → octets.
pub type Fetch = Arc<dyn Fn(&str, u64, u32) -> Result<Vec<u8>, String> + Send + Sync>;

const CACHE_BLOCKS: usize = 192;
const READ_AHEAD: u64 = 4;

type Slot = Arc<Mutex<Option<Arc<Vec<u8>>>>>;

struct Cache {
    fetch: Fetch,
    slots: Mutex<HashMap<(String, u64), Slot>>,
    order: Mutex<VecDeque<(String, u64)>>,
}

impl Cache {
    fn slot(&self, key: &(String, u64)) -> Slot {
        let mut map = self.slots.lock().unwrap();
        if let Some(s) = map.get(key) {
            return s.clone();
        }
        let s: Slot = Arc::new(Mutex::new(None));
        map.insert(key.clone(), s.clone());
        let mut order = self.order.lock().unwrap();
        order.push_back(key.clone());
        while order.len() > CACHE_BLOCKS {
            if let Some(old) = order.pop_front() {
                map.remove(&old);
            }
        }
        s
    }

    /// Bloc `idx` de la vidéo (un seul téléchargement même si plusieurs lecteurs le demandent).
    fn block(self: &Arc<Self>, uuid: &str, idx: u64, size: u64, read_ahead: bool) -> Result<Arc<Vec<u8>>, String> {
        let slot = self.slot(&(uuid.to_string(), idx));
        let data = {
            let mut g = slot.lock().unwrap();
            match g.as_ref() {
                Some(d) => d.clone(),
                None => {
                    let d = Arc::new((self.fetch)(uuid, idx * BLOCK, BLOCK as u32)?);
                    *g = Some(d.clone());
                    d
                }
            }
        };
        if read_ahead {
            let last = size.saturating_sub(1) / BLOCK;
            for n in idx + 1..=(idx + READ_AHEAD).min(last) {
                let ready = self.slots.lock().unwrap().get(&(uuid.to_string(), n)).is_some();
                if !ready {
                    let (me, uuid) = (self.clone(), uuid.to_string());
                    std::thread::spawn(move || {
                        let _ = me.block(&uuid, n, size, false);
                    });
                }
            }
        }
        Ok(data)
    }
}

/// Corps de réponse : lit les octets [pos, end) bloc par bloc.
struct BlockReader {
    cache: Arc<Cache>,
    uuid: String,
    size: u64,
    pos: u64,
    end: u64,
}

impl Read for BlockReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.pos >= self.end || buf.is_empty() {
            return Ok(0);
        }
        let idx = self.pos / BLOCK;
        let data = self.cache.block(&self.uuid, idx, self.size, true).map_err(std::io::Error::other)?;
        let off = (self.pos - idx * BLOCK) as usize;
        if off >= data.len() {
            return Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "fichier distant plus court"));
        }
        let n = buf.len().min(data.len() - off).min((self.end - self.pos) as usize);
        buf[..n].copy_from_slice(&data[off..off + n]);
        self.pos += n as u64;
        Ok(n)
    }
}

pub struct Proxy {
    server: Arc<tiny_http::Server>,
    pub base: String,
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.server.unblock();
    }
}

impl Proxy {
    /// `sizes` : taille de chaque vidéo servie (uuid → octets).
    pub fn start(fetch: Fetch, sizes: Arc<Mutex<HashMap<String, u64>>>) -> Result<Self, String> {
        let server = Arc::new(tiny_http::Server::http("127.0.0.1:0").map_err(|e| e.to_string())?);
        let port = server.server_addr().to_ip().map(|a| a.port()).ok_or("Port local indisponible")?;
        let token = uuid::Uuid::new_v4().simple().to_string();
        let cache = Arc::new(Cache { fetch, slots: Mutex::new(HashMap::new()), order: Mutex::new(VecDeque::new()) });
        let srv = server.clone();
        let tok = token.clone();
        std::thread::spawn(move || {
            for req in srv.incoming_requests() {
                let (cache, sizes, tok) = (cache.clone(), sizes.clone(), tok.clone());
                std::thread::spawn(move || respond(req, &cache, &sizes, &tok));
            }
        });
        Ok(Self { server, base: format!("http://127.0.0.1:{port}/{token}") })
    }

    pub fn url(&self, uuid: &str) -> String {
        format!("{}/v/{uuid}.mp4", self.base)
    }
}

/// `bytes=a-b` / `bytes=a-` / `bytes=-n` → [début, fin) borné à la taille.
fn parse_range(h: &str, size: u64) -> Option<(u64, u64)> {
    let spec = h.trim().strip_prefix("bytes=")?.split(',').next()?.trim();
    let (a, b) = spec.split_once('-')?;
    let (start, end) = match (a.trim(), b.trim()) {
        ("", n) => {
            let n: u64 = n.parse().ok()?;
            (size.saturating_sub(n), size)
        }
        (a, "") => (a.parse().ok()?, size),
        (a, b) => (a.parse().ok()?, b.parse::<u64>().ok()?.saturating_add(1).min(size)),
    };
    (start < end && start < size).then_some((start, end))
}

fn respond(req: tiny_http::Request, cache: &Arc<Cache>, sizes: &Mutex<HashMap<String, u64>>, token: &str) {
    use tiny_http::{Header, Response, StatusCode};
    let url = req.url().to_string();
    let uuid = url
        .strip_prefix('/')
        .and_then(|u| u.strip_prefix(token))
        .and_then(|u| u.strip_prefix("/v/"))
        .and_then(|u| u.strip_suffix(".mp4"))
        .map(String::from);
    let size = uuid.as_ref().and_then(|u| sizes.lock().unwrap().get(u).copied());
    let (Some(uuid), Some(size)) = (uuid, size) else {
        let _ = req.respond(Response::empty(StatusCode(404)));
        return;
    };
    let range = req.headers().iter().find(|h| h.field.equiv("Range")).map(|h| h.value.as_str().to_string());
    let (start, end, status) = match range {
        Some(r) => match parse_range(&r, size) {
            Some((s, e)) => (s, e, 206),
            None => {
                let h = Header::from_bytes("Content-Range", format!("bytes */{size}")).unwrap();
                let _ = req.respond(Response::empty(StatusCode(416)).with_header(h));
                return;
            }
        },
        None => (0, size, 200),
    };
    let mut headers = vec![
        Header::from_bytes("Content-Type", "video/mp4").unwrap(),
        Header::from_bytes("Accept-Ranges", "bytes").unwrap(),
    ];
    if status == 206 {
        headers.push(Header::from_bytes("Content-Range", format!("bytes {start}-{}/{size}", end - 1)).unwrap());
    }
    let body = BlockReader { cache: cache.clone(), uuid, size, pos: start, end };
    // Taille annoncée (pas de « chunked ») : FFmpeg en a besoin pour se déplacer.
    let resp = Response::new(StatusCode(status), headers, body, Some((end - start) as usize), None).with_chunked_threshold(usize::MAX);
    let _ = req.respond(resp);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn ranges() {
        assert_eq!(parse_range("bytes=0-", 100), Some((0, 100)));
        assert_eq!(parse_range("bytes=10-19", 100), Some((10, 20)));
        assert_eq!(parse_range("bytes=90-500", 100), Some((90, 100)));
        assert_eq!(parse_range("bytes=-10", 100), Some((90, 100)));
        assert_eq!(parse_range("bytes=100-", 100), None);
        assert_eq!(parse_range("octets=1-2", 100), None);
    }

    fn get(base: &str, path: &str, range: Option<&str>) -> (u16, Vec<u8>) {
        let addr = base.strip_prefix("http://").unwrap().split('/').next().unwrap().to_string();
        let mut s = std::net::TcpStream::connect(&addr).unwrap();
        let mut req = format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n");
        if let Some(r) = range {
            req.push_str(&format!("Range: {r}\r\n"));
        }
        req.push_str("\r\n");
        s.write_all(req.as_bytes()).unwrap();
        let mut out = Vec::new();
        s.read_to_end(&mut out).unwrap();
        let split = out.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        let head = String::from_utf8_lossy(&out[..split]).to_string();
        let status: u16 = head.split_whitespace().nth(1).unwrap().parse().unwrap();
        (status, out[split + 4..].to_vec())
    }

    #[test]
    fn serves_ranges_through_the_block_cache() {
        let size = (BLOCK * 3 + 12345) as usize;
        let data: Arc<Vec<u8>> = Arc::new((0..size).map(|i| (i % 251) as u8).collect());
        let calls = Arc::new(AtomicUsize::new(0));
        let (d, c) = (data.clone(), calls.clone());
        let fetch: Fetch = Arc::new(move |uuid: &str, off: u64, len: u32| {
            assert_eq!(uuid, "abc");
            c.fetch_add(1, Ordering::SeqCst);
            let s = (off as usize).min(d.len());
            let e = (s + len as usize).min(d.len());
            Ok(d[s..e].to_vec())
        });
        let sizes = Arc::new(Mutex::new(HashMap::from([("abc".to_string(), size as u64)])));
        let p = Proxy::start(fetch, sizes).unwrap();
        let path = format!("/{}/v/abc.mp4", p.base.rsplit('/').next().unwrap());
        assert_eq!(format!("{}{}", p.base.rsplit_once('/').unwrap().0, path), p.url("abc"));

        let (st, body) = get(&p.base, &path, None);
        assert_eq!(st, 200);
        assert!(body == *data);

        let a = BLOCK as usize - 10;
        let (st, body) = get(&p.base, &path, Some(&format!("bytes={a}-{}", a + 99)));
        assert_eq!(st, 206);
        assert_eq!(body, data[a..a + 100]);

        // Tout le fichier a déjà été lu : aucun nouveau bloc demandé au joueur.
        let before = calls.load(Ordering::SeqCst);
        let _ = get(&p.base, &path, Some("bytes=0-"));
        assert_eq!(calls.load(Ordering::SeqCst), before);
        assert!(before <= 4, "{before} lectures pour 4 blocs");

        assert_eq!(get(&p.base, "/mauvais-jeton/v/abc.mp4", None).0, 404);
        assert_eq!(get(&p.base, &path, Some(&format!("bytes={size}-"))).0, 416);
    }
}
