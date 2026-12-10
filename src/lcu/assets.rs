//! Static game data (champions, summoner spells, runes, queues) and images,
//! all served by the League client itself (`/lol-game-data/assets/...`).

use super::api::Lcu;
use crate::i18n::{tr, trf};
use super::state::{i, s};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

/// Name and image of a game object.
#[derive(Clone, Default, Debug)]
pub struct Entry {
    pub name: String,
    /// Client asset path of its icon (`/lol-game-data/assets/...`).
    pub icon: String,
    /// Extra text: champion alias (`MonkeyKing`), queue description...
    pub extra: String,
    /// Summoner spell cooldown in seconds (0 otherwise).
    #[allow(dead_code)] // kept for spell timers; not displayed yet
    pub cooldown: f32,
}

/// Every table, keyed by id.
#[derive(Default)]
pub struct GameData {
    pub champions: HashMap<i64, Entry>,
    pub spells: HashMap<i64, Entry>,
    pub perks: HashMap<i64, Entry>,
    pub styles: HashMap<i64, Entry>,
    pub queues: HashMap<i64, Entry>,
}

fn cell() -> &'static RwLock<Arc<GameData>> {
    static D: OnceLock<RwLock<Arc<GameData>>> = OnceLock::new();
    D.get_or_init(Default::default)
}

/// Current tables (empty until the first connection finished loading them).
pub fn data() -> Arc<GameData> {
    cell().read().unwrap().clone()
}

/// Champion name, or `#id` when unknown.
pub fn champion(id: i64) -> String {
    data().champions.get(&id).map(|e| e.name.clone()).unwrap_or_else(|| if id <= 0 { tr("None").into() } else { format!("#{id}") })
}

/// Queue name, or `Queue id` when unknown.
pub fn queue(id: i64) -> String {
    data().queues.get(&id).map(|e| e.name.clone()).filter(|n| !n.is_empty()).unwrap_or_else(|| trf("Queue {id}", &[("id", &id)]))
}

/// Icon path of a champion (square portrait).
pub fn champion_icon(id: i64) -> String {
    format!("/lol-game-data/assets/v1/champion-icons/{id}.png")
}

/// Icon path of a profile icon.
pub fn profile_icon(id: i64) -> String {
    format!("/lol-game-data/assets/v1/profile-icons/{id}.jpg")
}

/// Loads every table on a background thread.
pub fn load_async(api: Lcu) {
    // A (re)connection: images that failed with the previous client are
    // fetched again on next use.
    images().lock().unwrap().retain(|_, img| !matches!(img, Img::Failed(_)));
    std::thread::spawn(move || {
        let d = load(&api);
        *cell().write().unwrap() = Arc::new(d);
        super::repaint();
    });
}

/// Items of a table that is either an array or an object keyed by id.
fn items(v: &Value) -> Vec<&Value> {
    match v {
        Value::Array(a) => a.iter().collect(),
        Value::Object(o) => o.values().collect(),
        _ => Vec::new(),
    }
}

fn load(api: &Lcu) -> GameData {
    let get = |p: &str| game_data(api, p);
    let mut d = GameData::default();
    for c in items(&get("champion-summary.json")) {
        d.champions.insert(
            i(c, "id"),
            Entry { name: s(c, "name").into(), icon: s(c, "squarePortraitPath").into(), extra: s(c, "alias").into(), cooldown: 0.0 },
        );
    }
    for c in items(&get("summoner-spells.json")) {
        let cd = c.get("cooldown").and_then(Value::as_f64).unwrap_or(0.0) as f32;
        d.spells.insert(i(c, "id"), Entry { name: s(c, "name").into(), icon: s(c, "iconPath").into(), extra: String::new(), cooldown: cd });
    }
    for c in items(&get("perks.json")) {
        d.perks.insert(i(c, "id"), Entry { name: s(c, "name").into(), icon: s(c, "iconPath").into(), ..Default::default() });
    }
    let styles = get("perkstyles.json");
    for c in items(styles.get("styles").unwrap_or(&styles)) {
        d.styles.insert(i(c, "id"), Entry { name: s(c, "name").into(), icon: s(c, "iconPath").into(), ..Default::default() });
    }
    for c in items(&get("queues.json")) {
        let name = [s(c, "name"), s(c, "shortName"), s(c, "description")].into_iter().find(|n| !n.is_empty()).unwrap_or("");
        d.queues.insert(i(c, "id"), Entry { name: name.into(), extra: s(c, "description").into(), ..Default::default() });
    }
    d
}

/// Loading state of one image.
enum Img {
    Loading,
    Ready(eframe::egui::TextureHandle),
    /// Failed at this time: retried after [`IMG_RETRY`].
    Failed(Instant),
}

/// Delay before a failed image is fetched again.
const IMG_RETRY: Duration = Duration::from_secs(30);

fn images() -> &'static Mutex<HashMap<String, Img>> {
    static I: OnceLock<Mutex<HashMap<String, Img>>> = OnceLock::new();
    I.get_or_init(Default::default)
}

/// Texture of a client asset (`/lol-game-data/assets/...`), fetched and
/// decoded in the background on first use. `None` while loading or when it
/// cannot be fetched. Images stay cached for the whole session; a failure
/// is retried after a while (the client may have been restarting).
pub fn texture(ctx: &eframe::egui::Context, path: &str) -> Option<eframe::egui::TextureHandle> {
    if path.is_empty() {
        return None;
    }
    let mut map = images().lock().unwrap();
    match map.get(path) {
        Some(Img::Ready(t)) => return Some(t.clone()),
        Some(Img::Failed(at)) if at.elapsed() >= IMG_RETRY => {}
        Some(_) => return None,
        None => {}
    }
    let api = super::api()?;
    map.insert(path.to_string(), Img::Loading);
    let (path, ctx) = (path.to_string(), ctx.clone());
    std::thread::spawn(move || {
        let img = api.get_bytes(&path).ok().and_then(|b| image::load_from_memory(&b).ok()).map(|i| i.to_rgba8());
        let state = match img {
            Some(rgba) => {
                let ci = eframe::egui::ColorImage::from_rgba_unmultiplied([rgba.width() as usize, rgba.height() as usize], rgba.as_raw());
                Img::Ready(ctx.load_texture(&path, ci, eframe::egui::TextureOptions::LINEAR))
            }
            None => Img::Failed(Instant::now()),
        };
        images().lock().unwrap().insert(path, state);
        ctx.request_repaint();
    });
    None
}

/// A game-data table (`v1/<file>`) in the interface language (French or
/// English), whatever the client's language. It comes from CommunityDragon
/// (public mirror of the client's game data, same format and icon paths);
/// the client's own copy is the fallback.
pub fn game_data(api: &Lcu, file: &str) -> Value {
    // Names follow the interface language (read when the client connects).
    let locale = if crate::i18n::is_french() { "fr_fr" } else { "en_gb" };
    let url = format!("https://raw.communitydragon.org/latest/plugins/rcp-be-lol-game-data/global/{locale}/v1/{file}");
    let mut b = ureq::AgentBuilder::new().timeout(std::time::Duration::from_secs(8));
    if let Ok(tls) = native_tls::TlsConnector::new() {
        b = b.tls_connector(std::sync::Arc::new(tls));
    }
    let remote = b
        .build()
        .get(&url)
        .call()
        .ok()
        .and_then(|r| r.into_json::<Value>().ok())
        .filter(|v| !v.is_null());
    remote.unwrap_or_else(|| api.get(&format!("/lol-game-data/assets/v1/{file}")).unwrap_or(Value::Null))
}
