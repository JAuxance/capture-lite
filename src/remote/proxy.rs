//! Coach side: local HTTP server (127.0.0.1, random token) that the FFmpeg
//! player reads like a remote file. Each `Range` request is cut into 256 KiB
//! blocks read from the player's PC and kept in memory (LRU): the video
//! player's two FFmpeg processes (picture and sound) thus read the same bytes
//! only once. Small blocks = fast first frame after a seek; the following
//! blocks are prefetched in parallel (~6 MiB, a few seconds of video) for
//! smooth playback.
//!
//! 1.6.0: a video downloaded ahead of time (`offline`) is read straight from
//! the local file, with no network, through the same `Range` requests.
//!
//! The proxy knows nothing about iroh: `client` gives it a `Fetch` closure
//! that performs the remote read, and the table of file sizes.

use std::collections::{HashMap, VecDeque};
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;
use crate::i18n::tr;

/// Remote read: (uuid, offset, length) → bytes.
pub type Fetch = Arc<dyn Fn(&str, u64, u32) -> Result<Vec<u8>, String> + Send + Sync>;

/// Size of one block (the player accepts up to `super::BLOCK`).
pub const BLOCK: u64 = 256 * 1024;
/// Blocks kept in memory (768 × 256 KiB = 192 MiB at most).
const CACHE_BLOCKS: usize = 768;
/// Read-ahead in blocks past the position being read (~6 MiB, a few seconds of video).
const READ_AHEAD: u64 = 24;
/// Simultaneous prefetch downloads. Few of them: the block the video player
/// needs right now must not share the bandwidth with them.
const PREFETCH_WORKERS: usize = 2;

/// One cache entry: `None` while its block is being downloaded. Whoever holds
/// the lock is the one downloading; the others wait on it.
type Slot = Arc<Mutex<Option<Arc<Vec<u8>>>>>;

/// Zone to prefetch: video, next block, end (exclusive).
#[derive(Default)]
struct Want {
    /// Video the zone belongs to.
    uuid: String,
    /// Next block index to prefetch.
    next: u64,
    /// Block index where prefetching stops (exclusive).
    until: u64,
}

/// Block cache shared by the HTTP threads and the prefetch workers.
struct Cache {
    /// Performs the remote read.
    fetch: Fetch,
    /// Blocks by (uuid, block index).
    slots: Mutex<HashMap<(String, u64), Slot>>,
    /// Insertion order of the blocks, oldest first, for eviction.
    order: Mutex<VecDeque<(String, u64)>>,
    /// What the prefetch workers should download next.
    want: Mutex<Want>,
    /// Wakes the prefetch workers when `want` changes or the proxy closes.
    wake: Condvar,
    /// Set when the proxy is dropped: the workers exit.
    closed: AtomicBool,
    /// Folder of the downloaded videos (`<uuid>.mp4`), served with no network.
    local: Option<PathBuf>,
}

impl Cache {
    /// Entry for `key`, created empty if missing (evicting the oldest ones).
    fn slot(&self, key: &(String, u64)) -> Slot {
        let mut map = self.slots.lock().unwrap();
        if let Some(s) = map.get(key) {
            return s.clone();
        }
        let s: Slot = Arc::new(Mutex::new(None));
        map.insert(key.clone(), s.clone());
        let mut order = self.order.lock().unwrap();
        order.push_back(key.clone());
        // Eviction is by insertion order, not by last use: good enough for
        // playback, which moves forward through the file.
        while order.len() > CACHE_BLOCKS {
            if let Some(old) = order.pop_front() {
                map.remove(&old);
            }
        }
        s
    }

    /// Is block `idx` already downloaded, or being downloaded right now?
    /// (a locked slot counts as cached so two workers never fetch the same block).
    fn cached(&self, uuid: &str, idx: u64) -> bool {
        self.slots.lock().unwrap().get(&(uuid.to_string(), idx)).is_some_and(|s| s.try_lock().map(|g| g.is_some()).unwrap_or(true))
    }

    /// Block `idx` (a single download even if several readers ask for it).
    fn load(&self, uuid: &str, idx: u64) -> Result<Arc<Vec<u8>>, String> {
        let slot = self.slot(&(uuid.to_string(), idx));
        // The slot's lock is held for the whole download: concurrent readers of
        // the same block wait here and then find it filled.
        let mut g = slot.lock().unwrap();
        if let Some(d) = g.as_ref() {
            return Ok(d.clone());
        }
        let d = Arc::new((self.fetch)(uuid, idx * BLOCK, BLOCK as u32)?);
        *g = Some(d.clone());
        Ok(d)
    }

    /// Read requested by the video player: served first, then prefetching follows on.
    fn block(&self, uuid: &str, idx: u64, size: u64) -> Result<Arc<Vec<u8>>, String> {
        // Index of the last block of the file: nothing is prefetched past it.
        let last = size.saturating_sub(1) / BLOCK;
        {
            let mut w = self.want.lock().unwrap();
            let until = (idx + 1 + READ_AHEAD).min(last + 1);
            let jumped = w.uuid != uuid || idx > w.until || idx + READ_AHEAD + 1 < w.next;
            if jumped {
                // Seek: prefetching restarts from the new position.
                *w = Want { uuid: uuid.to_string(), next: idx + 1, until };
            } else {
                // Continuous playback: the zone moves forward with the reader.
                w.next = w.next.max(idx + 1);
                w.until = w.until.max(until);
            }
            self.wake.notify_all();
        }
        self.load(uuid, idx)
    }

    /// Prefetch worker: the following blocks, in order.
    fn prefetch_loop(self: Arc<Self>) {
        loop {
            let job = {
                let mut w = self.want.lock().unwrap();
                loop {
                    if self.closed.load(Ordering::Relaxed) {
                        return;
                    }
                    // Skip what is already there (or being fetched by the other worker).
                    while w.next < w.until && self.cached(&w.uuid, w.next) {
                        w.next += 1;
                    }
                    if w.next < w.until {
                        let j = (w.uuid.clone(), w.next);
                        w.next += 1;
                        break j;
                    }
                    // The timeout is only a safety net against a missed wake-up.
                    w = self.wake.wait_timeout(w, Duration::from_millis(500)).unwrap().0;
                }
            };
            // Errors are ignored: if the block really matters, the reader will
            // ask for it itself and get the error.
            let _ = self.load(&job.0, job.1);
        }
    }
}

/// Response body: reads the bytes [pos, end) block by block.
struct BlockReader {
    /// The shared block cache.
    cache: Arc<Cache>,
    /// Video being read.
    uuid: String,
    /// Total size of the video file, in bytes.
    size: u64,
    /// Next byte to return.
    pos: u64,
    /// End of the requested range (exclusive).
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
        // The player's file is shorter than the size it announced.
        if off >= data.len() {
            return Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "remote file is shorter"));
        }
        let n = buf.len().min(data.len() - off).min((self.end - self.pos) as usize);
        buf[..n].copy_from_slice(&data[off..off + n]);
        self.pos += n as u64;
        Ok(n)
    }
}

/// The running local server. Dropping it stops the server and its workers.
pub struct Proxy {
    /// The HTTP server, kept to unblock its accept loop on drop.
    server: Arc<tiny_http::Server>,
    /// The block cache, kept to stop the prefetch workers on drop.
    cache: Arc<Cache>,
    /// `http://127.0.0.1:<port>/<token>`: prefix of every video URL.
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
    /// `sizes`: size of each served video (uuid → bytes).
    #[cfg(test)] // 1.6.0: the app goes through `start_local`.
    pub fn start(fetch: Fetch, sizes: Arc<Mutex<HashMap<String, u64>>>) -> Result<Self, String> {
        Self::start_local(fetch, sizes, None)
    }

    /// Starts the server on a free local port.
    /// `sizes`: size of each served video (uuid → bytes).
    /// `local`: folder of the complete copies `<uuid>.mp4`, read in priority.
    pub fn start_local(fetch: Fetch, sizes: Arc<Mutex<HashMap<String, u64>>>, local: Option<PathBuf>) -> Result<Self, String> {
        let server = Arc::new(tiny_http::Server::http("127.0.0.1:0").map_err(|e| e.to_string())?);
        let port = server.server_addr().to_ip().map(|a| a.port()).ok_or(tr("Local port unavailable"))?;
        // Random token in the URL: other programs on this PC cannot guess the
        // address and read the player's videos through the proxy.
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
        // One thread per request: a response lasts as long as FFmpeg keeps
        // reading, and both FFmpeg processes read at the same time.
        std::thread::spawn(move || {
            for req in srv.incoming_requests() {
                let (cache, sizes, tok) = (cache_srv.clone(), sizes.clone(), tok.clone());
                std::thread::spawn(move || respond(req, &cache, &sizes, &tok));
            }
        });
        Ok(Self { server, cache, base: format!("http://127.0.0.1:{port}/{token}") })
    }

    /// URL the video player opens for `uuid`. The `.mp4` suffix lets FFmpeg
    /// pick the right demuxer.
    pub fn url(&self, uuid: &str) -> String {
        format!("{}/v/{uuid}.mp4", self.base)
    }
}

/// `bytes=a-b` / `bytes=a-` / `bytes=-n` → [start, end) clamped to the size.
fn parse_range(h: &str, size: u64) -> Option<(u64, u64)> {
    // Only the first range of a multi-range request is honoured.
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

/// Answers one HTTP request: 404 for anything but a known video behind the
/// token, 416 for an unsatisfiable range, otherwise 200/206 with the bytes.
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
    // Announced length (no "chunked"): FFmpeg needs it to seek.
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

/// Complete local copy of the video (same size), positioned at `start`.
fn local_file(cache: &Cache, uuid: &str, size: u64, start: u64) -> Option<std::fs::File> {
    // The uuid comes from the URL and becomes a file name.
    if !crate::notes::valid_uuid(uuid) {
        return None;
    }
    let mut f = std::fs::File::open(cache.local.as_ref()?.join(format!("{uuid}.mp4"))).ok()?;
    // A partial download has a different size: the network takes over.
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

    /// `Range` header parsing, including suffix ranges and invalid ones.
    #[test]
    fn ranges() {
        assert_eq!(parse_range("bytes=0-", 100), Some((0, 100)));
        assert_eq!(parse_range("bytes=10-19", 100), Some((10, 20)));
        assert_eq!(parse_range("bytes=90-500", 100), Some((90, 100)));
        assert_eq!(parse_range("bytes=-10", 100), Some((90, 100)));
        assert_eq!(parse_range("bytes=100-", 100), None);
        assert_eq!(parse_range("octets=1-2", 100), None);
    }

    /// Minimal HTTP client: (status, body) of a GET on the proxy.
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

    /// Full and partial reads go through the cache, and each block is fetched once.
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

        // The whole file has already been read: no new block is asked from the player.
        let before = calls.load(Ordering::SeqCst);
        let _ = get(&p.base, &path, Some("bytes=0-"));
        assert_eq!(calls.load(Ordering::SeqCst), before);
        let blocks = (size as u64).div_ceil(BLOCK) as usize;
        assert!(before <= blocks, "{before} reads for {blocks} blocks");

        assert_eq!(get(&p.base, "/wrong-token/v/abc.mp4", None).0, 404);
        assert_eq!(get(&p.base, &path, Some(&format!("bytes={size}-"))).0, 416);
    }

    /// A complete local copy is served without touching the network.
    #[test]
    fn serves_complete_local_copies_without_network() {
        let dir = std::env::temp_dir().join(format!("cl-proxy-local-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let size = (BLOCK * 2 + 99) as usize;
        let data: Vec<u8> = (0..size).map(|i| (i % 241) as u8).collect();
        std::fs::write(dir.join("loc-1.mp4"), &data).unwrap();
        // Incomplete copy: the network takes over.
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
        assert_eq!(calls.load(Ordering::SeqCst), 0, "local copy: no network read");
        assert_eq!(get(&p.base, &format!("/{tok}/v/part-1.mp4"), Some("bytes=0-9")), (206, data[..10].to_vec()));
        assert!(calls.load(Ordering::SeqCst) > 0);
        drop(p);
        let _ = std::fs::remove_dir_all(dir);
    }
}
