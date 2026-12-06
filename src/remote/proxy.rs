//! Côté coach : serveur HTTP local (127.0.0.1, jeton aléatoire) que le lecteur
//! FFmpeg lit comme un fichier distant. Chaque requête `Range` est découpée en
//! blocs de 512 Kio lus chez le joueur, gardés en mémoire (LRU) : les deux
//! FFmpeg du lecteur (image et son) lisent ainsi les mêmes octets une seule fois.
//! Petits blocs = première image rapide après un saut ; les blocs suivants sont
//! préchargés en parallèle (~6 Mio, quelques secondes de vidéo) pour la fluidité.
//!
//! 1.6.0 : une vidéo téléchargée à l'avance (`offline`) est lue directement
//! depuis le fichier local, sans réseau, avec les mêmes requêtes `Range`.

use std::collections::{HashMap, VecDeque};
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

/// Lecture distante : (uuid, position, longueur) → octets.
pub type Fetch = Arc<dyn Fn(&str, u64, u32) -> Result<Vec<u8>, String> + Send + Sync>;

/// Taille d'un bloc (le joueur accepte jusqu'à `super::BLOCK`).
pub const BLOCK: u64 = 256 * 1024;
const CACHE_BLOCKS: usize = 768;
/// Préchargement devant la position lue (~6 Mio, quelques secondes de vidéo).
const READ_AHEAD: u64 = 24;
/// Téléchargements de préchargement simultanés. Peu nombreux : le bloc dont
/// le lecteur a besoin tout de suite ne doit pas partager le débit avec eux.
const PREFETCH_WORKERS: usize = 2;

type Slot = Arc<Mutex<Option<Arc<Vec<u8>>>>>;

/// Zone à précharger : vidéo, prochain bloc, fin (exclue), taille du fichier.
#[derive(Default)]
struct Want {
    uuid: String,
    next: u64,
    until: u64,
}

struct Cache {
    fetch: Fetch,
    slots: Mutex<HashMap<(String, u64), Slot>>,
    order: Mutex<VecDeque<(String, u64)>>,
    want: Mutex<Want>,
    wake: Condvar,
    closed: AtomicBool,
    /// Dossier des vidéos téléchargées (`<uuid>.mp4`), servies sans réseau.
    local: Option<PathBuf>,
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

    fn cached(&self, uuid: &str, idx: u64) -> bool {
        self.slots.lock().unwrap().get(&(uuid.to_string(), idx)).is_some_and(|s| s.try_lock().map(|g| g.is_some()).unwrap_or(true))
    }

    /// Bloc `idx` (un seul téléchargement même si plusieurs lecteurs le demandent).
    fn load(&self, uuid: &str, idx: u64) -> Result<Arc<Vec<u8>>, String> {
        let slot = self.slot(&(uuid.to_string(), idx));
        let mut g = slot.lock().unwrap();
        if let Some(d) = g.as_ref() {
            return Ok(d.clone());
        }
        let d = Arc::new((self.fetch)(uuid, idx * BLOCK, BLOCK as u32)?);
        *g = Some(d.clone());
        Ok(d)
    }

    /// Lecture demandée par le lecteur : prioritaire, puis préchargement à la suite.
    fn block(&self, uuid: &str, idx: u64, size: u64) -> Result<Arc<Vec<u8>>, String> {
        let last = size.saturating_sub(1) / BLOCK;
        {
            let mut w = self.want.lock().unwrap();
            let until = (idx + 1 + READ_AHEAD).min(last + 1);
            let jumped = w.uuid != uuid || idx > w.until || idx + READ_AHEAD + 1 < w.next;
            if jumped {
                // Saut : le préchargement repart de la nouvelle position.
                *w = Want { uuid: uuid.to_string(), next: idx + 1, until };
            } else {
                // Lecture continue : la zone avance avec le lecteur.
                w.next = w.next.max(idx + 1);
                w.until = w.until.max(until);
            }
            self.wake.notify_all();
        }
        self.load(uuid, idx)
    }

    /// Travailleur de préchargement : blocs suivants, dans l'ordre.
    fn prefetch_loop(self: Arc<Self>) {
        loop {
            let job = {
                let mut w = self.want.lock().unwrap();
                loop {
                    if self.closed.load(Ordering::Relaxed) {
                        return;
                    }
                    while w.next < w.until && self.cached(&w.uuid, w.next) {
                        w.next += 1;
                    }
                    if w.next < w.until {
                        let j = (w.uuid.clone(), w.next);
                        w.next += 1;
                        break j;
                    }
                    w = self.wake.wait_timeout(w, Duration::from_millis(500)).unwrap().0;
                }
            };
            let _ = self.load(&job.0, job.1);
        }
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
        let data = self.cache.block(&self.uuid, idx, self.size).map_err(std::io::Error::other)?;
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
    cache: Arc<Cache>,
    pub base: String,
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.cache.closed.store(true, Ordering::Relaxed);
        self.cache.wake.notify_all();
        self.server.unblock();
    }
}

impl Proxy {
    /// `sizes` : taille de chaque vidéo servie (uuid → octets).
    #[cfg(test)] // 1.6.0 : l'app passe par `start_local`.
    pub fn start(fetch: Fetch, sizes: Arc<Mutex<HashMap<String, u64>>>) -> Result<Self, String> {
        Self::start_local(fetch, sizes, None)
    }

    /// `local` : dossier des copies complètes `<uuid>.mp4`, lues en priorité.
    pub fn start_local(fetch: Fetch, sizes: Arc<Mutex<HashMap<String, u64>>>, local: Option<PathBuf>) -> Result<Self, String> {
        let server = Arc::new(tiny_http::Server::http("127.0.0.1:0").map_err(|e| e.to_string())?);
        let port = server.server_addr().to_ip().map(|a| a.port()).ok_or("Port local indisponible")?;
        let token = uuid::Uuid::new_v4().simple().to_string();
        let cache = Arc::new(Cache {
            fetch,
            slots: Mutex::new(HashMap::new()),
            order: Mutex::new(VecDeque::new()),
            want: Mutex::new(Want::default()),
            wake: Condvar::new(),
            closed: AtomicBool::new(false),
            local,
        });
        for _ in 0..PREFETCH_WORKERS {
            let c = cache.clone();
            std::thread::spawn(move || c.prefetch_loop());
        }
        let srv = server.clone();
        let cache_srv = cache.clone();
        let tok = token.clone();
        std::thread::spawn(move || {
            for req in srv.incoming_requests() {
                let (cache, sizes, tok) = (cache_srv.clone(), sizes.clone(), tok.clone());
                std::thread::spawn(move || respond(req, &cache, &sizes, &tok));
            }
        });
        Ok(Self { server, cache, base: format!("http://127.0.0.1:{port}/{token}") })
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
    // Taille annoncée (pas de « chunked ») : FFmpeg en a besoin pour se déplacer.
    let len = Some((end - start) as usize);
    if let Some(file) = local_file(cache, &uuid, size, start) {
        let body = file.take(end - start);
        let _ = req.respond(Response::new(StatusCode(status), headers, body, len, None).with_chunked_threshold(usize::MAX));
        return;
    }
    let body = BlockReader { cache: cache.clone(), uuid, size, pos: start, end };
    let resp = Response::new(StatusCode(status), headers, body, len, None).with_chunked_threshold(usize::MAX);
    let _ = req.respond(resp);
}

/// Copie locale complète de la vidéo (taille identique), placée à `start`.
fn local_file(cache: &Cache, uuid: &str, size: u64, start: u64) -> Option<std::fs::File> {
    if !crate::notes::valid_uuid(uuid) {
        return None;
    }
    let mut f = std::fs::File::open(cache.local.as_ref()?.join(format!("{uuid}.mp4"))).ok()?;
    if f.metadata().ok()?.len() != size {
        return None;
    }
    f.seek(SeekFrom::Start(start)).ok()?;
    Some(f)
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
        let blocks = (size as u64).div_ceil(BLOCK) as usize;
        assert!(before <= blocks, "{before} lectures pour {blocks} blocs");

        assert_eq!(get(&p.base, "/mauvais-jeton/v/abc.mp4", None).0, 404);
        assert_eq!(get(&p.base, &path, Some(&format!("bytes={size}-"))).0, 416);
    }

    #[test]
    fn serves_complete_local_copies_without_network() {
        let dir = std::env::temp_dir().join(format!("cl-proxy-local-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let size = (BLOCK * 2 + 99) as usize;
        let data: Vec<u8> = (0..size).map(|i| (i % 241) as u8).collect();
        std::fs::write(dir.join("loc-1.mp4"), &data).unwrap();
        // Copie incomplète : le réseau prend le relais.
        std::fs::write(dir.join("part-1.mp4"), &data[..100]).unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let (c, d) = (calls.clone(), data.clone());
        let fetch: Fetch = Arc::new(move |_: &str, off: u64, len: u32| {
            c.fetch_add(1, Ordering::SeqCst);
            let s = (off as usize).min(d.len());
            Ok(d[s..(s + len as usize).min(d.len())].to_vec())
        });
        let sizes = Arc::new(Mutex::new(HashMap::from([("loc-1".to_string(), size as u64), ("part-1".to_string(), size as u64)])));
        let p = Proxy::start_local(fetch, sizes, Some(dir.clone())).unwrap();
        let tok = p.base.rsplit('/').next().unwrap().to_string();
        let path = format!("/{tok}/v/loc-1.mp4");
        assert_eq!(get(&p.base, &path, None), (200, data.clone()));
        let a = BLOCK as usize + 5;
        assert_eq!(get(&p.base, &path, Some(&format!("bytes={a}-{}", a + 999))), (206, data[a..a + 1000].to_vec()));
        assert_eq!(get(&p.base, &path, Some("bytes=-10")), (206, data[size - 10..].to_vec()));
        assert_eq!(calls.load(Ordering::SeqCst), 0, "copie locale : aucune lecture réseau");
        assert_eq!(get(&p.base, &format!("/{tok}/v/part-1.mp4"), Some("bytes=0-9")), (206, data[..10].to_vec()));
        assert!(calls.load(Ordering::SeqCst) > 0);
        drop(p);
        let _ = std::fs::remove_dir_all(dir);
    }
}
