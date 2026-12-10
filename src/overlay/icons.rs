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

/// Cache file for the image called `name` (splash arts are JPEG).
fn cache_path(name: &str) -> PathBuf {
    let ext = if name.starts_with("splash-") { "jpg" } else { "png" };
    dir().join(format!("{name}.{ext}"))
}

/// Downloads in flight, so a caller waiting for an image knows whether to
/// keep redrawing.
static IN_FLIGHT: AtomicU32 = AtomicU32::new(0);

/// Whether an image is still downloading.
pub fn pending() -> bool {
    IN_FLIGHT.load(Ordering::Relaxed) > 0
}

/// Cache key of a champion from its display name, in English or French
/// ("Kai'Sa" → "KaiSa", "Nunu et Willump" → "NunuetWillump"). Ask for
/// `champ-<key>` (square portrait), `splash-<key>` (centered splash art of the
/// base skin) or `splash-<key>-<num>` (splash art of skin `num`).
pub fn champion_key(display: &str) -> String {
    display.chars().filter(|c| c.is_ascii_alphanumeric()).collect()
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
        IN_FLIGHT.fetch_add(1, Ordering::Relaxed);
        std::thread::spawn(move || {
            if download(&name).is_some() {
                GENERATION.fetch_add(1, Ordering::Relaxed);
            }
            IN_FLIGHT.fetch_sub(1, Ordering::Relaxed);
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

/// Data Dragon id of a champion from a [`champion_key`], matched against the
/// English and French names and the ids. The two champion lists are fetched
/// once per run.
fn id_from_key(v: &str, key: &str) -> Option<String> {
    static TABLE: Mutex<Option<Vec<(String, String)>>> = Mutex::new(None);
    let mut table = TABLE.lock().ok()?;
    if table.is_none() {
        let mut rows = Vec::new();
        for locale in ["en_US", "fr_FR"] {
            let Some(json) = get(&format!("{CDN}/cdn/{v}/data/{locale}/champion.json"), 8 << 20).and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok()) else { continue };
            for (id, c) in json.get("data").and_then(|d| d.as_object()).into_iter().flatten() {
                let name = c.get("name").and_then(|n| n.as_str()).unwrap_or("");
                rows.push((champion_key(name).to_lowercase(), id.clone()));
                rows.push((id.to_lowercase(), id.clone()));
            }
        }
        // A failed fetch leaves the table empty, so the next call tries again.
        if rows.is_empty() {
            return None;
        }
        *table = Some(rows);
    }
    let key = key.to_lowercase();
    table.as_ref()?.iter().find(|(k, _)| *k == key).map(|(_, id)| id.clone())
}

/// Whether `b` starts with the PNG signature (the CDN answers missing files
/// with an HTML/XML error page, which must not be cached as an image).
fn is_png(b: &[u8]) -> bool {
    b.starts_with(b"\x89PNG")
}


/// Horizontal position (0 = left, 1 = right) of the subject of a splash art,
/// so the thumbnail can frame it: splash arts do not all put the champion in
/// the middle. Splash backgrounds are soft (painted depth of field) while the
/// champion is detailed, so the subject is taken as the centre of the
/// `window`-wide band (a fraction of the width) holding the most edge
/// detail, measured on a small grey copy, top three quarters only (the
/// bottom is often effects and ground).
pub fn subject_x(img: &image::DynamicImage, window: f32) -> f32 {
    const W: u32 = 96;
    const H: u32 = 54;
    let g = img.resize_exact(W, H, image::imageops::FilterType::Triangle).to_luma8();
    let px = |x: u32, y: u32| g.get_pixel(x, y)[0] as f32;
    let cols: Vec<f32> = (0..W)
        .map(|x| {
            (1..H * 3 / 4)
                .map(|y| {
                    let dx = if x == 0 || x == W - 1 { 0.0 } else { (px(x + 1, y) - px(x - 1, y)).abs() };
                    dx + (px(x, y + 1) - px(x, y - 1)).abs()
                })
                .sum()
        })
        .collect();
    let win = ((window.clamp(0.05, 1.0) * W as f32).round() as usize).clamp(1, W as usize);
    let sums: Vec<f32> = cols.windows(win).map(|w| w.iter().sum()).collect();
    let best = sums.iter().max_by(|a, b| a.total_cmp(b)).copied().unwrap_or(0.0);
    // Flat image: keep the usual centre. Ties: the middle of the tied starts.
    if best <= 0.0 {
        return 0.5;
    }
    let tied: Vec<usize> = sums.iter().enumerate().filter(|(_, s)| **s >= best * 0.98).map(|(i, _)| i).collect();
    let start = tied[tied.len() / 2];
    (start as f32 + win as f32 / 2.0) / W as f32
}
/// Whether `b` starts with the JPEG signature.
fn is_jpeg(b: &[u8]) -> bool {
    b.starts_with(&[0xFF, 0xD8, 0xFF])
}

/// Downloads the image `name` into the cache. Runs on a background thread.
fn download(name: &str) -> Option<()> {
    let v = version()?;
    let bytes = if let Some(key) = name.strip_prefix("champ-") {
        let id = id_from_key(&v, key)?;
        get(&format!("{CDN}/cdn/{v}/img/champion/{id}.png"), 1 << 20).filter(|b| is_png(b))?
    } else if let Some(rest) = name.strip_prefix("splash-") {
        // `splash-<key>` is the base skin, `splash-<key>-<num>` a skin; a
        // skin without a splash of its own (a chroma) falls back to the base.
        let (key, num) = match rest.rsplit_once('-') {
            Some((k, n)) if n.parse::<u32>().is_ok() => (k, n),
            _ => (rest, "0"),
        };
        let id = id_from_key(&v, key)?;
        let splash = |n: &str| get(&format!("{CDN}/cdn/img/champion/centered/{id}_{n}.jpg"), 4 << 20).filter(|b| is_jpeg(b));
        splash(num).or_else(|| if num == "0" { None } else { splash("0") })?
    } else if let Some(spell) = name.strip_prefix("spell-") {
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
    /// The subject is found where the detail is, not assumed in the middle.
    fn subject_follows_the_detail() {
        let mut img = image::RgbImage::from_pixel(320, 180, image::Rgb([40, 40, 60]));
        // Checkerboard (busy subject) on the left quarter.
        for x in 10..90 {
            for y in 20..120 {
                if (x / 4 + y / 4) % 2 == 0 {
                    img.put_pixel(x, y, image::Rgb([240, 230, 220]));
                }
            }
        }
        let left = super::subject_x(&image::DynamicImage::ImageRgb8(img.clone()), 0.3);
        assert!(left < 0.3, "{left}");
        let flipped = image::imageops::flip_horizontal(&img);
        let right = super::subject_x(&image::DynamicImage::ImageRgb8(flipped), 0.3);
        assert!(right > 0.7, "{right}");
        let flat = image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(320, 180, image::Rgb([9, 9, 9])));
        assert_eq!(super::subject_x(&flat, 0.3), 0.5);
    }
    #[test]
    /// Names that are not plain identifiers are refused before touching disk or network.
    fn rejects_odd_names() {
        assert!(super::path("../x").is_none());
        assert!(super::path("").is_none());
    }

    #[test]
    fn champion_keys_are_plain() {
        assert_eq!(super::champion_key("Kai'Sa"), "KaiSa");
        assert_eq!(super::champion_key("Nunu & Willump"), "NunuWillump");
    }

    /// Real (network) test: portraits and splash looked up by display name.
    #[test]
    #[ignore]
    fn downloads_by_display_name() {
        for n in ["champ-KaiSa", "champ-Wukong", "splash-NunuetWillump"] {
            super::download(n).unwrap();
            assert!(super::cache_path(n).is_file());
        }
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
