//! Champion portraits and summoner spell icons for the in-game overlay.
//!
//! The images come from Data Dragon (Riot's public static CDN). Each one is
//! downloaded in the background once, then kept in a disk cache under
//! `%LOCALAPPDATA%\Lookout\ddragon`. The overlay asks for an image with
//! [`path`] every frame; until the file exists it gets `None` and draws a
//! text fallback, and [`generation`] tells it when to redraw.

use std::collections::HashSet;
use std::io::Read;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

/// Base URL of Data Dragon (data: a URL, never shown to the user).
const CDN: &str = "https://ddragon.leagueoflegends.com";

/// Bumped every time an image finishes downloading, so the overlay redraws.
static GENERATION: AtomicU32 = AtomicU32::new(0);
/// Images already requested (downloaded, in progress, or failed), so each one
/// is fetched at most once per run. `None` until first use because a `HashSet`
/// cannot be built in a `static` initializer.
static ASKED: Mutex<Option<HashSet<String>>> = Mutex::new(None);

/// Current download counter; the overlay compares it with the value it last drew.
pub fn generation() -> u32 {
    GENERATION.load(Ordering::Relaxed)
}

/// Cache folder, placed next to the capture log in the app's data directory.
fn dir() -> PathBuf {
    crate::paths::get().capture_log.with_file_name("ddragon")
}

/// Cache file for the image called `name`.
fn cache_path(name: &str) -> PathBuf {
    dir().join(format!("{name}.png"))
}

/// Cached image (`name`: a champion id such as "MonkeyKing", or a spell such as
/// "spell-SummonerFlash"). If it is missing, a background download is started
/// and `None` is returned in the meantime.
pub fn path(name: &str) -> Option<PathBuf> {
    // `name` ends up in a file path and in a URL: accept only plain
    // identifiers so that nothing like "../x" can escape the cache folder.
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        return None;
    }
    let p = cache_path(name);
    if p.is_file() {
        return Some(p);
    }
    // `insert` returns true only the first time: one download thread per image,
    // and no retry storm when the network is down (a failure stays "asked").
    let first = ASKED.lock().map(|mut a| a.get_or_insert_with(HashSet::new).insert(name.to_string())).unwrap_or(false);
    if first {
        let name = name.to_string();
        std::thread::spawn(move || {
            if download(&name).is_some() {
                GENERATION.fetch_add(1, Ordering::Relaxed);
            }
        });
    }
    None
}

/// Shared HTTP agent, built once. Uses the Windows TLS stack (native-tls) with
/// a short timeout: icons are cosmetic and must never stall anything.
fn agent() -> Option<&'static ureq::Agent> {
    static AGENT: OnceLock<Option<ureq::Agent>> = OnceLock::new();
    AGENT
        .get_or_init(|| {
            let tls = native_tls::TlsConnector::new().ok()?;
            Some(ureq::AgentBuilder::new().tls_connector(Arc::new(tls)).timeout(Duration::from_secs(8)).build())
        })
        .as_ref()
}

/// GETs `url` and returns at most `limit` bytes of the body (guards against an
/// unexpectedly large response).
fn get(url: &str, limit: u64) -> Option<Vec<u8>> {
    let resp = agent()?.get(url).call().ok()?;
    let mut bytes = Vec::new();
    resp.into_reader().take(limit).read_to_end(&mut bytes).ok()?;
    Some(bytes)
}

/// Latest Data Dragon version (fetched once, then cached for the whole run).
fn version() -> Option<String> {
    static V: Mutex<Option<String>> = Mutex::new(None);
    let mut v = V.lock().ok()?;
    // A failed fetch leaves the cache empty, so the next call tries again.
    if v.is_none() {
        let list: Vec<String> = serde_json::from_slice(&get(&format!("{CDN}/api/versions.json"), 1 << 20)?).ok()?;
        // The list is sorted newest first.
        *v = list.into_iter().next();
    }
    v.clone()
}

/// Data Dragon id of a champion when its casing differs from the in-game
/// internal name ("FiddleSticks" → "Fiddlesticks"). Costs a download of the
/// whole champion list, so it is only used as a fallback.
fn ddragon_id(v: &str, id: &str) -> Option<String> {
    let json: serde_json::Value = serde_json::from_slice(&get(&format!("{CDN}/cdn/{v}/data/en_US/champion.json"), 8 << 20)?).ok()?;
    json.get("data")?.as_object()?.keys().find(|k| k.eq_ignore_ascii_case(id)).cloned()
}

/// Whether `b` starts with the PNG signature (the CDN answers missing files
/// with an HTML/XML error page, which must not be cached as an image).
fn is_png(b: &[u8]) -> bool {
    b.starts_with(b"\x89PNG")
}

/// Downloads the image `name` into the cache. Runs on a background thread.
fn download(name: &str) -> Option<()> {
    let v = version()?;
    let bytes = if let Some(spell) = name.strip_prefix("spell-") {
        get(&format!("{CDN}/cdn/{v}/img/spell/{spell}.png"), 1 << 20).filter(|b| is_png(b))?
    } else {
        // Try the internal name first; fall back to a case-insensitive lookup.
        match get(&format!("{CDN}/cdn/{v}/img/champion/{name}.png"), 1 << 20).filter(|b| is_png(b)) {
            Some(b) => b,
            None => {
                let id = ddragon_id(&v, name)?;
                get(&format!("{CDN}/cdn/{v}/img/champion/{id}.png"), 1 << 20).filter(|b| is_png(b))?
            }
        }
    };
    std::fs::create_dir_all(dir()).ok()?;
    // Write to a temporary name then rename: the overlay never sees a
    // half-written file.
    let tmp = cache_path(&format!("{name}-tmp"));
    std::fs::write(&tmp, &bytes).ok()?;
    std::fs::rename(&tmp, cache_path(name)).ok()
}

#[cfg(test)]
mod tests {
    #[test]
    /// Names that are not plain identifiers are refused before touching disk or network.
    fn rejects_odd_names() {
        assert!(super::path("../x").is_none());
        assert!(super::path("").is_none());
    }

    /// Real (network) test: downloads a portrait and two spell icons.
    #[test]
    #[ignore]
    fn downloads_icons() {
        for n in ["FiddleSticks", "spell-SummonerFlash", "spell-SummonerDot"] {
            super::download(n).unwrap();
            assert!(super::cache_path(n).is_file());
        }
    }
}
