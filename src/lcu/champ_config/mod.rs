//! Auto champion configuration: runes and summoner spells applied for the
//! champion the player holds in champion select, from per-champion presets.
//!
//! Ported from League Akari (MIT), `auto-champ-config` shard.
//!
//! Two behaviours run on the `lcu` thread:
//! - **Apply** (Akari "logic A"): every time the current champion changes
//!   (pick, ARAM reroll, bench swap), the preset matching the champion, the
//!   game mode and (in ranked) the assigned position is applied: a rune page
//!   is created or overwritten and made current, and the summoner spells are
//!   set through `my-selection`. Each step posts a local chat notice.
//! - **Entry notice** (Akari "logic B"): when the champion-select chat room
//!   appears, a local notice lists the champions that have a preset for this
//!   mode, so the player knows the feature is armed.
//!
//! Differences from Akari, on purpose:
//! - Akari derived the ranked *spells* preset key from the *runes* presets,
//!   so position-specific spells were ignored when no position-specific rune
//!   page existed. Here both keys are resolved independently.
//! - Akari created a new rune page on every pick until the inventory was
//!   full. Here an editable page that Lookout created before (its name starts
//!   with [`PAGE_PREFIX`]) is reused first, so presets do not eat page slots.
//!
//! The rune catalog used by the editor lives in [`catalog`]; recommended
//! builds come from OP.GG through [`opgg`].

pub mod catalog;
pub mod opgg;

use super::api::{self, Lcu};
use super::state::{i, s, State};
use super::{assets, Cx};
use crate::i18n::trk;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Mutex, OnceLock};

/// Prefix of the rune pages Lookout creates (also used to find them again).
pub const PAGE_PREFIX: &str = "[Lookout] ";

/// Maximum number of champion names listed in the entry notice (as Akari).
const MAX_LISTED: usize = 16;

/// A saved rune page: the same shape the client uses for its pages.
#[derive(Serialize, Deserialize, Clone, Default, PartialEq, Eq, Debug)]
#[serde(rename_all = "camelCase", default)]
pub struct RunePage {
    /// Primary rune path (Precision, Domination...).
    pub primary_style_id: i64,
    /// Secondary rune path.
    pub sub_style_id: i64,
    /// The 9 perks in client order: 4 primary (keystone first), 2 secondary,
    /// 3 stat shards. A 0 marks an empty slot while editing.
    pub selected_perk_ids: Vec<i64>,
}

impl RunePage {
    /// True when both paths are set and all 9 perks are chosen. Only
    /// complete pages are applied (the client rejects partial ones).
    pub fn is_complete(&self) -> bool {
        self.primary_style_id > 0
            && self.sub_style_id > 0
            && self.selected_perk_ids.len() == 9
            && self.selected_perk_ids.iter().all(|&p| p > 0)
    }
}

/// A saved pair of summoner spells (D then F).
#[derive(Serialize, Deserialize, Clone, Copy, Default, PartialEq, Eq, Debug)]
#[serde(rename_all = "camelCase", default)]
pub struct Spells {
    /// Spell on the first key (D).
    pub spell1_id: i64,
    /// Spell on the second key (F).
    pub spell2_id: i64,
}

impl Spells {
    /// True when both spells are set and different.
    pub fn is_complete(&self) -> bool {
        self.spell1_id > 0 && self.spell2_id > 0 && self.spell1_id != self.spell2_id
    }
}

/// Settings of this feature (section `champ_config` of `client.json`).
/// Defaults (derived): disabled, no presets, as in Akari.
#[derive(Serialize, Deserialize, Clone, Default, PartialEq, Debug)]
#[serde(default)]
pub struct Config {
    /// Apply the presets automatically in champion select. Off by default.
    pub enabled: bool,
    /// Rune presets: champion id → preset key ([`PRESET_KEYS`]) → page.
    pub runes: BTreeMap<i64, BTreeMap<String, RunePage>>,
    /// Summoner spell presets: champion id → preset key → spells.
    pub spells: BTreeMap<i64, BTreeMap<String, Spells>>,
    /// With no free slot and no Lookout page, overwrite one of the player's
    /// own rune pages. Off by default: that page is lost.
    pub overwrite_page: bool,
}

impl Config {
    /// Rune preset of a champion for a key.
    pub fn rune(&self, champion: i64, key: &str) -> Option<&RunePage> {
        self.runes.get(&champion).and_then(|m| m.get(key))
    }

    /// Spells preset of a champion for a key.
    pub fn spell(&self, champion: i64, key: &str) -> Option<&Spells> {
        self.spells.get(&champion).and_then(|m| m.get(key))
    }

    /// Stores (Some) or removes (None) a rune preset; empty champion entries
    /// are dropped so the file stays small.
    pub fn set_rune(&mut self, champion: i64, key: &str, page: Option<RunePage>) {
        set_entry(&mut self.runes, champion, key, page);
    }

    /// Stores (Some) or removes (None) a spells preset.
    pub fn set_spell(&mut self, champion: i64, key: &str, spells: Option<Spells>) {
        set_entry(&mut self.spells, champion, key, spells);
    }

    /// Preset keys (runes or spells) a champion has, sorted, each once.
    pub fn preset_keys(&self, champion: i64) -> Vec<&str> {
        let mut keys: Vec<&str> = self.runes.get(&champion).map(|m| m.keys().map(String::as_str).collect()).unwrap_or_default();
        keys.extend(self.spells.get(&champion).into_iter().flat_map(|m| m.keys().map(String::as_str)));
        keys.sort_unstable();
        keys.dedup();
        keys
    }

    /// Number of presets (runes and spells keys, counted once) of a champion.
    pub fn preset_count(&self, champion: i64) -> usize {
        self.preset_keys(champion).len()
    }
}

/// Inserts or removes `map[champion][key]`, dropping empty inner maps.
fn set_entry<T>(map: &mut BTreeMap<i64, BTreeMap<String, T>>, champion: i64, key: &str, v: Option<T>) {
    match v {
        Some(v) => {
            map.entry(champion).or_default().insert(key.to_string(), v);
        }
        None => {
            if let Some(m) = map.get_mut(&champion) {
                m.remove(key);
                if m.is_empty() {
                    map.remove(&champion);
                }
            }
        }
    }
}

/// Every preset key with its label (a `trk` key, to pass to `tr`), in
/// editor order. Ranked keys end with the client's `assignedPosition` values.
pub const PRESET_KEYS: [(&str, &str); 11] = [
    ("ranked-default", trk("Ranked")),
    ("ranked-top", trk("Ranked Top")),
    ("ranked-jungle", trk("Ranked Jungle")),
    ("ranked-middle", trk("Ranked Mid")),
    ("ranked-bottom", trk("Ranked Bottom")),
    ("ranked-utility", trk("Ranked Support")),
    ("normal", trk("Normal")),
    ("aram", "ARAM"),
    ("urf", "URF"),
    ("nexusblitz", trk("Nexus Blitz")),
    ("ultbook", trk("Ultimate Spellbook")),
];

/// Ranked positions as the client names them (`assignedPosition`) with
/// their display label.
pub const POSITIONS: [(&str, &str); 5] =
    [("top", "Top"), ("jungle", "Jungle"), ("middle", "Mid"), ("bottom", "Bottom"), ("utility", "Support")];

/// Display label of a preset key ("Ranked Mid", "ARAM"...), the key itself
/// when unknown. English: pass it to `tr`.
pub fn preset_label(key: &str) -> &str {
    PRESET_KEYS.iter().find(|p| p.0 == key).map(|p| p.1).unwrap_or(key)
}

/// Display label of an `assignedPosition` ("" when unknown or empty).
pub fn position_label(pos: &str) -> &'static str {
    POSITIONS.iter().find(|p| p.0 == pos).map(|p| p.1).unwrap_or("")
}

/// Preset key of a non-ranked game mode (Akari's `GAME_MODE_TYPE_MAP`).
pub fn mode_key(game_mode: &str) -> Option<&'static str> {
    match game_mode {
        "CLASSIC" => Some("normal"),
        "ARAM" => Some("aram"),
        "URF" => Some("urf"),
        "NEXUSBLITZ" => Some("nexusblitz"),
        "ULTBOOK" => Some("ultbook"),
        _ => None,
    }
}

/// True for ranked queues on Summoner's Rift.
fn is_ranked(game_mode: &str, queue_type: &str) -> bool {
    game_mode == "CLASSIC" && queue_type.starts_with("RANKED_")
}

/// Preset key to apply for one kind of preset (runes or spells).
///
/// In ranked, the position-specific key is used when `has(key)` says a preset
/// exists for it, otherwise `ranked-default`. Called once with the rune
/// presets and once with the spell presets, so each kind falls back on its
/// own (fixes Akari's quirk of deriving the spells key from the runes).
pub fn resolve_key(game_mode: &str, queue_type: &str, position: &str, has: impl Fn(&str) -> bool) -> Option<String> {
    if is_ranked(game_mode, queue_type) {
        let k = format!("ranked-{position}");
        return Some(if !position.is_empty() && has(&k) { k } else { "ranked-default".into() });
    }
    mode_key(game_mode).map(str::to_string)
}

/// Champions that have a runes or spells preset that would apply in this
/// mode (entry notice). In ranked, `ranked-default` presets count too.
pub fn configured_champions(cfg: &Config, game_mode: &str, queue_type: &str, position: &str) -> Vec<i64> {
    let ranked = is_ranked(game_mode, queue_type);
    let key = if ranked { format!("ranked-{position}") } else { mode_key(game_mode).map(str::to_string).unwrap_or_default() };
    if key.is_empty() {
        return Vec::new();
    }
    // Generic over the preset type: runes and spells maps differ.
    fn hit<T>(m: &BTreeMap<String, T>, key: &str, ranked: bool) -> bool {
        m.contains_key(key) || (ranked && m.contains_key("ranked-default"))
    }
    let mut ids: Vec<i64> = cfg.runes.iter().filter(|(_, m)| hit(m, &key, ranked)).map(|(id, _)| *id).collect();
    ids.extend(cfg.spells.iter().filter(|(_, m)| hit(m, &key, ranked)).map(|(id, _)| *id));
    ids.sort_unstable();
    ids.dedup();
    ids
}

/// Rune page name: `[Lookout] Ahri - Mid`, or `[Lookout] Ahri` without a
/// position.
pub fn page_name(champion: &str, position: &str) -> String {
    if position.is_empty() {
        format!("{PAGE_PREFIX}{champion}")
    } else {
        format!("{PAGE_PREFIX}{champion} - {position}")
    }
}

/// Body of `POST /lol-perks/v1/pages/` (the client wants the style id as a
/// string here, as Akari sends it).
pub fn create_body(name: &str, page: &RunePage) -> Value {
    json!({ "name": name, "isEditable": true, "primaryStyleId": page.primary_style_id.to_string() })
}

/// Body of `PUT /lol-perks/v1/pages/{id}` that fills a page.
pub fn put_body(id: i64, name: &str, page: &RunePage) -> Value {
    json!({
        "id": id,
        "isRecommendationOverride": false,
        "isTemporary": false,
        "name": name,
        "primaryStyleId": page.primary_style_id,
        "selectedPerkIds": page.selected_perk_ids,
        "subStyleId": page.sub_style_id,
    })
}

/// Page to overwrite when one cannot (or need not) be created: an editable
/// page Lookout made earlier if any; else, when `can_add` is false and the
/// player allowed it (`overwrite`), the first editable page, else the first
/// page. `None` = create one if possible, otherwise leave the pages alone.
pub fn page_to_reuse(pages: &[Value], can_add: bool, overwrite: bool) -> Option<i64> {
    let editable = |p: &&Value| p.get("isEditable").and_then(Value::as_bool).unwrap_or(true);
    if let Some(p) = pages.iter().filter(editable).find(|p| s(p, "name").starts_with(PAGE_PREFIX)) {
        return Some(i(p, "id"));
    }
    if can_add || !overwrite {
        return None;
    }
    pages.iter().find(editable).or(pages.first()).map(|p| i(p, "id"))
}

/// Creates or overwrites a rune page with `page` and makes it current.
/// Stops before the next request once `live()` turns false (a newer champion
/// superseded this one): `Ok(false)` = stopped.
fn apply_runes(api: &Lcu, name: &str, page: &RunePage, overwrite: bool, live: &dyn Fn() -> bool) -> api::Result<bool> {
    if !live() {
        return Ok(false);
    }
    let can_add = api.get("/lol-perks/v1/inventory")?.get("canAddCustomPage").and_then(Value::as_bool).unwrap_or(false);
    if !live() {
        return Ok(false);
    }
    let pages = api.get("/lol-perks/v1/pages")?;
    let pages = pages.as_array().cloned().unwrap_or_default();
    if !live() {
        return Ok(false);
    }
    let id = match page_to_reuse(&pages, can_add, overwrite) {
        Some(id) => id,
        None if can_add => i(&api.post("/lol-perks/v1/pages/", Some(&create_body(name, page)))?, "id"),
        // No slot left and no page we may overwrite: nothing to write to.
        None => return Err(api::Error::Net("no free rune page".into())),
    };
    if id == 0 {
        return Err(api::Error::Net("the client returned no page id".into()));
    }
    // A page just created is filled even when superseded, so no empty page
    // is left behind (the next apply reuses it through its name).
    api.put(&format!("/lol-perks/v1/pages/{id}"), &put_body(id, name, page))?;
    if !live() {
        return Ok(false);
    }
    api.put("/lol-perks/v1/currentpage", &json!(id))?;
    Ok(true)
}

/// Sets the summoner spells of the local player in champion select.
pub fn apply_spells(api: &Lcu, spells: &Spells) -> api::Result<()> {
    api.patch("/lol-champ-select/v1/session/my-selection", &json!({ "spell1Id": spells.spell1_id, "spell2Id": spells.spell2_id }))
        .map(|_| ())
}

/// The local player's entry in `myTeam` of the champion-select session.
fn me_in_team(cs: &Value) -> Option<&Value> {
    let cell = cs.get("localPlayerCellId")?.as_i64()?;
    cs.get("myTeam")?.as_array()?.iter().find(|m| m.get("cellId").and_then(Value::as_i64) == Some(cell))
}

/// Game mode, queue type and the local player's assigned position, when
/// there is both a gameflow and a champion-select session and the player is
/// in their team.
fn context(st: &State) -> Option<(String, String, String)> {
    let cs = st.champ_select()?;
    st.gameflow()?;
    let me = me_in_team(cs)?;
    let (mode, queue) = st.queue();
    Some((mode, queue, s(me, "assignedPosition").to_string()))
}

/// Champion currently held in champion select (0 = none).
fn current_champion(st: &State) -> i64 {
    st.get("/lol-champ-select/v1/current-champion").and_then(Value::as_i64).unwrap_or(0)
}

/// Notice text after a rune page was applied.
fn runes_message(champion: &str, position: &str, page: &RunePage) -> String {
    let d = assets::data();
    let style = |id: i64| d.styles.get(&id).map(|e| e.name.clone()).unwrap_or_else(|| id.to_string());
    let perks: Vec<String> =
        page.selected_perk_ids.iter().map(|id| d.perks.get(id).map(|e| e.name.clone()).unwrap_or_else(|| id.to_string())).collect();
    format!(
        "{} rune setup has been updated to {} / {} ({})",
        who(champion, position),
        style(page.primary_style_id),
        style(page.sub_style_id),
        perks.join(", ")
    )
}

/// Notice text after the spells were applied.
fn spells_message(champion: &str, position: &str, sp: &Spells) -> String {
    let d = assets::data();
    let name = |id: i64| d.spells.get(&id).map(|e| e.name.clone()).unwrap_or_else(|| id.to_string());
    format!("{} summoner spells have been updated to [{}] [{}]", who(champion, position), name(sp.spell1_id), name(sp.spell2_id))
}

/// "Ahri - Mid" or "Ahri".
fn who(champion: &str, position: &str) -> String {
    if position.is_empty() {
        champion.to_string()
    } else {
        format!("{champion} - {position}")
    }
}

/// Bumped by the connection thread at every change of the current champion
/// (and on disconnect). A job whose generation is no longer current is
/// dropped before its next request, so a quick reroll (X then Y) cannot
/// leave X's runes or spells on Y.
static GENERATION: AtomicU64 = AtomicU64::new(0);

/// One apply, run by the [`worker`].
struct Job {
    generation: u64,
    api: Lcu,
    overwrite: bool,
    /// Champion-select chat room for the notices.
    room: Option<String>,
    champ_name: String,
    pos: String,
    runes: Option<RunePage>,
    spells: Option<Spells>,
}

impl Job {
    fn live(&self) -> bool {
        GENERATION.load(Ordering::SeqCst) == self.generation
    }

    fn notice(&self, text: &str) {
        if let Some(id) = &self.room {
            let _ = super::post_chat(&self.api, id, &format!("{}{text}", super::CHAT_PREFIX), false);
        }
    }

    fn run(&self) {
        let (champ, pos) = (&self.champ_name, &self.pos);
        if let Some(page) = &self.runes {
            match apply_runes(&self.api, &page_name(champ, pos), page, self.overwrite, &|| self.live()) {
                Ok(true) => self.notice(&runes_message(champ, pos, page)),
                Ok(false) => return,
                Err(e) => {
                    super::state::log::warn(&format!("runes: {e}"));
                    self.notice(&format!("Failed to update rune setup for {}", who(champ, pos)));
                }
            }
        }
        if let Some(sp) = &self.spells {
            if !self.live() {
                return;
            }
            match apply_spells(&self.api, sp) {
                Ok(()) => self.notice(&spells_message(champ, pos, sp)),
                Err(e) => {
                    super::state::log::warn(&format!("spells: {e}"));
                    self.notice(&format!("Failed to update summoner spells for {}", who(champ, pos)));
                }
            }
        }
    }
}

/// Sender of the single apply worker, started on first use. One thread runs
/// the jobs one after the other: two applies never interleave, so they
/// cannot both see no Lookout page and each create one.
fn worker() -> &'static Mutex<Sender<Job>> {
    static W: OnceLock<Mutex<Sender<Job>>> = OnceLock::new();
    W.get_or_init(|| {
        let (tx, rx) = channel::<Job>();
        let spawned = std::thread::Builder::new().name("champ-config".into()).spawn(move || {
            while let Ok(mut job) = rx.recv() {
                // Only the latest queued job can still be current.
                while let Ok(next) = rx.try_recv() {
                    job = next;
                }
                if job.live() {
                    job.run();
                }
            }
        });
        if let Err(e) = spawned {
            super::state::log::warn(&format!("champ config worker: {e}"));
        }
        Mutex::new(tx)
    })
}

/// Runtime of this feature on the connection thread.
#[derive(Default)]
pub struct ChampConfig {
    /// Last (current champion, enabled) pair seen: presets are applied when
    /// it changes, like Akari's reaction on the same pair.
    last_pick: (i64, bool),
    /// Last (chat room id, has gameflow session, has champ-select session)
    /// seen: the entry notice is posted when it changes.
    last_entry: (Option<String>, bool, bool),
}

impl ChampConfig {
    /// Applies the presets for `champion` (logic A). The HTTP calls run on
    /// the apply worker so the connection thread keeps handling events;
    /// `generation` is the value of [`GENERATION`] this pick set.
    fn apply(&self, cx: &Cx, champion: i64, generation: u64) {
        let Some((mode, queue, position)) = context(cx.st) else { return };
        let cfg = &cx.cfg.champ_config;
        let runes_key = resolve_key(&mode, &queue, &position, |k| cfg.rune(champion, k).is_some());
        let spells_key = resolve_key(&mode, &queue, &position, |k| cfg.spell(champion, k).is_some());
        let runes = runes_key.and_then(|k| cfg.rune(champion, &k).cloned()).filter(RunePage::is_complete);
        let spells = spells_key.and_then(|k| cfg.spell(champion, &k).copied()).filter(Spells::is_complete);
        if runes.is_none() && spells.is_none() {
            return;
        }
        let job = Job {
            generation,
            api: cx.api.clone(),
            overwrite: cfg.overwrite_page,
            room: cx.st.conversations.get("championSelect").cloned(),
            champ_name: assets::champion(champion),
            pos: position_label(&position).to_string(),
            runes,
            spells,
        };
        let _ = worker().lock().unwrap().send(job);
    }

    /// Posts the entry notice listing the configured champions (logic B).
    fn entry_notice(&self, cx: &Cx) {
        if cx.st.phase() != "ChampSelect" {
            return;
        }
        let Some((mode, queue, position)) = context(cx.st) else { return };
        // Modes without presets (Arena, custom modes...) stay silent.
        if !is_ranked(&mode, &queue) && mode_key(&mode).is_none() {
            return;
        }
        let ids = configured_champions(&cx.cfg.champ_config, &mode, &queue, &position);
        let names: Vec<String> = ids.iter().take(MAX_LISTED).map(|&id| assets::champion(id)).collect();
        if names.is_empty() {
            cx.notice("championSelect", "Auto configuration enabled, but no champion has been configured");
        } else {
            cx.notice("championSelect", &format!("Auto configuration enabled, configured champions: {}", names.join(", ")));
        }
    }
}

impl super::Feature for ChampConfig {
    fn tick(&mut self, cx: &Cx) {
        let enabled = cx.cfg.champ_config.enabled;
        let pick = (current_champion(cx.st), enabled);
        // Champion select not mirrored yet: the pick is not recorded, so the
        // preset is applied on a later tick instead of being skipped for good.
        let ready = !(enabled && pick.0 > 0) || context(cx.st).is_some();
        if pick != self.last_pick && ready {
            self.last_pick = pick;
            // Any change supersedes the apply in progress (ARAM reroll, bench
            // swap, feature turned off).
            let generation = GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
            if enabled && pick.0 > 0 {
                self.apply(cx, pick.0, generation);
            }
        }
        let entry = (cx.st.conversations.get("championSelect").cloned(), cx.st.gameflow().is_some(), cx.st.champ_select().is_some());
        if entry != self.last_entry {
            let ready = entry.0.is_some() && entry.1 && entry.2;
            self.last_entry = entry;
            if enabled && ready {
                self.entry_notice(cx);
            }
        }
    }

    fn on_disconnect(&mut self) {
        // The pending apply targets a client that is gone.
        GENERATION.fetch_add(1, Ordering::SeqCst);
        *self = ChampConfig::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(p: i64) -> RunePage {
        RunePage { primary_style_id: p, sub_style_id: 8200, selected_perk_ids: vec![8005, 9111, 9104, 8014, 8226, 8237, 5005, 5008, 5011] }
    }

    #[test]
    fn ranked_keys_resolve_independently() {
        let mut cfg = Config::default();
        cfg.set_rune(103, "ranked-default", Some(page(8000)));
        cfg.set_spell(103, "ranked-middle", Some(Spells { spell1_id: 4, spell2_id: 14 }));
        let r = resolve_key("CLASSIC", "RANKED_SOLO_5x5", "middle", |k| cfg.rune(103, k).is_some());
        let sp = resolve_key("CLASSIC", "RANKED_SOLO_5x5", "middle", |k| cfg.spell(103, k).is_some());
        // Runes fall back to the default; spells keep the position preset.
        assert_eq!(r.as_deref(), Some("ranked-default"));
        assert_eq!(sp.as_deref(), Some("ranked-middle"));
        // Empty position (should not happen in ranked) → default.
        assert_eq!(resolve_key("CLASSIC", "RANKED_FLEX_SR", "", |_| true).as_deref(), Some("ranked-default"));
    }

    #[test]
    fn mode_keys() {
        let none = |_: &str| false;
        assert_eq!(resolve_key("CLASSIC", "NORMAL", "top", none).as_deref(), Some("normal"));
        assert_eq!(resolve_key("ARAM", "ARAM_UNRANKED_5x5", "", none).as_deref(), Some("aram"));
        assert_eq!(resolve_key("URF", "URF", "", none).as_deref(), Some("urf"));
        assert_eq!(resolve_key("NEXUSBLITZ", "", "", none).as_deref(), Some("nexusblitz"));
        assert_eq!(resolve_key("ULTBOOK", "", "", none).as_deref(), Some("ultbook"));
        assert_eq!(resolve_key("CHERRY", "", "", none), None);
    }

    #[test]
    fn entry_notice_champions() {
        let mut cfg = Config::default();
        cfg.set_rune(1, "ranked-top", Some(page(8000)));
        cfg.set_spell(2, "ranked-default", Some(Spells { spell1_id: 4, spell2_id: 12 }));
        cfg.set_rune(3, "aram", Some(page(8100)));
        cfg.set_spell(1, "ranked-top", Some(Spells { spell1_id: 4, spell2_id: 12 }));
        assert_eq!(configured_champions(&cfg, "CLASSIC", "RANKED_SOLO_5x5", "top"), vec![1, 2]);
        assert_eq!(configured_champions(&cfg, "CLASSIC", "RANKED_SOLO_5x5", "jungle"), vec![2]);
        assert_eq!(configured_champions(&cfg, "ARAM", "", ""), vec![3]);
        assert!(configured_champions(&cfg, "CLASSIC", "NORMAL", "").is_empty());
        assert!(configured_champions(&cfg, "CHERRY", "", "").is_empty());
    }

    #[test]
    fn page_payloads() {
        let p = page(8000);
        assert_eq!(page_name("Ahri", "Mid"), "[Lookout] Ahri - Mid");
        assert_eq!(page_name("Ahri", ""), "[Lookout] Ahri");
        assert_eq!(create_body("n", &p), json!({"name": "n", "isEditable": true, "primaryStyleId": "8000"}));
        let b = put_body(42, "n", &p);
        assert_eq!(b["id"], 42);
        assert_eq!(b["primaryStyleId"], 8000);
        assert_eq!(b["subStyleId"], 8200);
        assert_eq!(b["isTemporary"], false);
        assert_eq!(b["isRecommendationOverride"], false);
        assert_eq!(b["selectedPerkIds"].as_array().unwrap().len(), 9);
    }

    #[test]
    fn reuses_lookout_page_first() {
        let pages = vec![
            json!({"id": 1, "name": "Preset", "isEditable": false}),
            json!({"id": 2, "name": "Mine", "isEditable": true}),
            json!({"id": 3, "name": "[Lookout] Ahri - Mid", "isEditable": true}),
        ];
        assert_eq!(page_to_reuse(&pages, true, false), Some(3));
        assert_eq!(page_to_reuse(&pages[..2], true, true), None);
        assert_eq!(page_to_reuse(&pages[..2], false, true), Some(2));
        // Without the player's consent their own pages are left alone.
        assert_eq!(page_to_reuse(&pages[..2], false, false), None);
        assert_eq!(page_to_reuse(&[], false, true), None);
    }

    #[test]
    fn completeness_and_config_roundtrip() {
        assert!(page(8000).is_complete());
        let mut p = page(8000);
        p.selected_perk_ids[8] = 0;
        assert!(!p.is_complete());
        assert!(!Spells { spell1_id: 4, spell2_id: 4 }.is_complete());
        let mut cfg = Config::default();
        cfg.set_rune(103, "aram", Some(page(8000)));
        cfg.set_spell(103, "normal", Some(Spells { spell1_id: 4, spell2_id: 14 }));
        assert_eq!(cfg.preset_count(103), 2);
        let text = serde_json::to_string(&cfg).unwrap();
        assert!(text.contains("\"103\"") && text.contains("selectedPerkIds"));
        let back: Config = serde_json::from_str(&text).unwrap();
        assert_eq!(back, cfg);
        cfg.set_rune(103, "aram", None);
        cfg.set_spell(103, "normal", None);
        assert!(cfg.runes.is_empty() && cfg.spells.is_empty());
    }

    #[test]
    fn finds_me_in_team() {
        let cs = json!({"localPlayerCellId": 2, "myTeam": [{"cellId": 1, "assignedPosition": "top"}, {"cellId": 2, "assignedPosition": "utility"}]});
        assert_eq!(s(me_in_team(&cs).unwrap(), "assignedPosition"), "utility");
        assert_eq!(position_label("utility"), "Support");
    }
}
