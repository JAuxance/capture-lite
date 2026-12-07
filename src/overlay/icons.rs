//! Portraits des champions et icône de Flash (Data Dragon, images publiques de
//! Riot), téléchargés en arrière-plan une seule fois puis gardés en cache dans
//! `%LOCALAPPDATA%\Lookout\ddragon`.

use std::collections::HashSet;
use std::io::Read;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

const CDN: &str = "https://ddragon.leagueoflegends.com";
/// Nom de cache de l'icône de Flash.
pub const FLASH: &str = "spell-SummonerFlash";

/// Augmente à chaque image téléchargée : l'overlay se redessine.
static GENERATION: AtomicU32 = AtomicU32::new(0);
/// Images déjà demandées (téléchargées, en cours ou en échec).
static ASKED: Mutex<Option<HashSet<String>>> = Mutex::new(None);

pub fn generation() -> u32 {
    GENERATION.load(Ordering::Relaxed)
}

fn dir() -> PathBuf {
    crate::paths::get().capture_log.with_file_name("ddragon")
}

fn cache_path(name: &str) -> PathBuf {
    dir().join(format!("{name}.png"))
}

/// Image en cache (`name` : identifiant de champion « MonkeyKing », ou `FLASH`).
/// Absente : téléchargement lancé en arrière-plan, `None` en attendant.
pub fn path(name: &str) -> Option<PathBuf> {
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        return None;
    }
    let p = cache_path(name);
    if p.is_file() {
        return Some(p);
    }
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

fn agent() -> Option<&'static ureq::Agent> {
    static AGENT: OnceLock<Option<ureq::Agent>> = OnceLock::new();
    AGENT
        .get_or_init(|| {
            let tls = native_tls::TlsConnector::new().ok()?;
            Some(ureq::AgentBuilder::new().tls_connector(Arc::new(tls)).timeout(Duration::from_secs(8)).build())
        })
        .as_ref()
}

fn get(url: &str, limit: u64) -> Option<Vec<u8>> {
    let resp = agent()?.get(url).call().ok()?;
    let mut bytes = Vec::new();
    resp.into_reader().take(limit).read_to_end(&mut bytes).ok()?;
    Some(bytes)
}

/// Dernière version de Data Dragon (lue une fois).
fn version() -> Option<String> {
    static V: Mutex<Option<String>> = Mutex::new(None);
    let mut v = V.lock().ok()?;
    if v.is_none() {
        let list: Vec<String> = serde_json::from_slice(&get(&format!("{CDN}/api/versions.json"), 1 << 20)?).ok()?;
        *v = list.into_iter().next();
    }
    v.clone()
}

/// Identifiant Data Dragon d'un champion, si la casse diffère du nom interne
/// (« FiddleSticks » → « Fiddlesticks »).
fn ddragon_id(v: &str, id: &str) -> Option<String> {
    let json: serde_json::Value = serde_json::from_slice(&get(&format!("{CDN}/cdn/{v}/data/en_US/champion.json"), 8 << 20)?).ok()?;
    json.get("data")?.as_object()?.keys().find(|k| k.eq_ignore_ascii_case(id)).cloned()
}

fn is_png(b: &[u8]) -> bool {
    b.starts_with(b"\x89PNG")
}

fn download(name: &str) -> Option<()> {
    let v = version()?;
    let bytes = if let Some(spell) = name.strip_prefix("spell-") {
        get(&format!("{CDN}/cdn/{v}/img/spell/{spell}.png"), 1 << 20).filter(|b| is_png(b))?
    } else {
        match get(&format!("{CDN}/cdn/{v}/img/champion/{name}.png"), 1 << 20).filter(|b| is_png(b)) {
            Some(b) => b,
            None => {
                let id = ddragon_id(&v, name)?;
                get(&format!("{CDN}/cdn/{v}/img/champion/{id}.png"), 1 << 20).filter(|b| is_png(b))?
            }
        }
    };
    std::fs::create_dir_all(dir()).ok()?;
    let tmp = cache_path(&format!("{name}-tmp"));
    std::fs::write(&tmp, &bytes).ok()?;
    std::fs::rename(&tmp, cache_path(name)).ok()
}

#[cfg(test)]
mod tests {
    #[test]
    fn rejects_odd_names() {
        assert!(super::path("../x").is_none());
        assert!(super::path("").is_none());
    }

    /// Essai réel (réseau) : télécharge un portrait et l'icône de Flash.
    #[test]
    #[ignore]
    fn downloads_icons() {
        for n in ["FiddleSticks", super::FLASH] {
            super::download(n).unwrap();
            assert!(super::cache_path(n).is_file());
        }
    }
}
