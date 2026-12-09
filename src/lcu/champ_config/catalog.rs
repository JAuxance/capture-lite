//! Rune and summoner spell catalog for the preset editor, plus the pure
//! editing rules of a rune page.
//!
//! Ported from League Akari (MIT), `RuneV2Edit.vue` / `SummonerSpellEdit.vue`.
//!
//! The rune paths come from `GET /lol-perks/v1/styles` (each path with its
//! slots: keystones, three regular rows and three stat-shard rows) and the
//! spells from the game data `summoner-spells.json` (for the game modes each
//! spell is usable in). Names and icons of perks come from
//! [`crate::lcu::assets`]. The catalog is loaded once, lazily, on a
//! background thread when the editor first asks for it.

use super::RunePage;
use crate::lcu::state::{i, s};
use serde_json::Value;
use std::sync::{Arc, Mutex, OnceLock};

/// Kind of a rune slot (row).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SlotKind {
    /// Keystone row (first row of the primary path).
    Keystone,
    /// One of the three regular rows (usable as secondary too).
    Regular,
    /// Stat shard row.
    Shard,
}

/// One row of perks of a path.
#[derive(Clone, Debug)]
pub struct Slot {
    /// What the row is for.
    pub kind: SlotKind,
    /// Perk ids of the row, in display order.
    pub perks: Vec<i64>,
}

/// A rune path (Precision, Domination...).
#[derive(Clone, Debug)]
pub struct Style {
    /// Path id (8000, 8100...).
    pub id: i64,
    /// Display name.
    pub name: String,
    /// Client asset path of its icon.
    pub icon: String,
    /// Paths allowed as secondary with this one as primary.
    pub allowed_sub: Vec<i64>,
    /// Rows in client order.
    pub slots: Vec<Slot>,
}

impl Style {
    /// Rows of one kind, in order.
    pub fn rows(&self, kind: SlotKind) -> Vec<&Slot> {
        self.slots.iter().filter(|s| s.kind == kind).collect()
    }
}

/// A summoner spell with the modes it can be taken in.
#[derive(Clone, Debug)]
pub struct Spell {
    /// Spell id (4 = Flash...).
    pub id: i64,
    /// Display name.
    pub name: String,
    /// Client asset path of its icon.
    pub icon: String,
    /// Game modes (`CLASSIC`, `ARAM`...) the spell is usable in; empty when
    /// the data does not say.
    pub modes: Vec<String>,
}

/// Everything the editor needs.
#[derive(Clone, Debug, Default)]
pub struct Catalog {
    /// Rune paths in client order.
    pub styles: Vec<Style>,
    /// Summoner spells that can be picked by players, by id.
    pub spells: Vec<Spell>,
}

impl Catalog {
    /// Path by id.
    pub fn style(&self, id: i64) -> Option<&Style> {
        self.styles.iter().find(|s| s.id == id)
    }

    /// Spells usable in `game_mode` (`CLASSIC`, `ARAM`...). Falls back to
    /// every spell when none lists the mode (unknown mode, missing data).
    pub fn spells_for(&self, game_mode: &str) -> Vec<&Spell> {
        let v: Vec<&Spell> = self.spells.iter().filter(|s| s.modes.iter().any(|m| m == game_mode)).collect();
        if v.is_empty() { self.spells.iter().collect() } else { v }
    }
}

/// Loading state of the catalog.
#[derive(Clone, Default)]
pub enum Load {
    /// Not requested yet (or reset after a failure).
    #[default]
    Idle,
    /// A background load is running.
    Loading,
    /// Loaded.
    Ready(Arc<Catalog>),
    /// The last load failed (message for the UI).
    Failed(String),
}

fn cell() -> &'static Mutex<Load> {
    static C: OnceLock<Mutex<Load>> = OnceLock::new();
    C.get_or_init(Default::default)
}

/// Current state of the catalog; starts loading it in the background when it
/// was never loaded and the client is connected. Cheap: call every frame.
pub fn get() -> Load {
    let mut g = cell().lock().unwrap();
    if matches!(*g, Load::Idle) {
        if let Some(api) = crate::lcu::api() {
            *g = Load::Loading;
            std::thread::spawn(move || {
                let res = load(&api);
                *cell().lock().unwrap() = match res {
                    Ok(c) => Load::Ready(Arc::new(c)),
                    Err(e) => Load::Failed(e),
                };
                crate::lcu::repaint();
            });
        }
    }
    g.clone()
}

/// Forgets a failed load so the next [`get`] tries again.
pub fn retry() {
    let mut g = cell().lock().unwrap();
    if matches!(*g, Load::Failed(_)) {
        *g = Load::Idle;
    }
}

/// Loads the styles and spells from the client.
fn load(api: &crate::lcu::api::Lcu) -> Result<Catalog, String> {
    let styles = api.get("/lol-perks/v1/styles").map_err(|e| crate::i18n::trf("Could not load the rune paths: {e}", &[("e", &e)]))?;
    let spells = api.get("/lol-game-data/assets/v1/summoner-spells.json").unwrap_or(Value::Null);
    let cat = Catalog { styles: parse_styles(&styles), spells: parse_spells(&spells) };
    if cat.styles.is_empty() {
        return Err(crate::i18n::tr("The client returned no rune paths").into());
    }
    Ok(cat)
}

/// Parses `/lol-perks/v1/styles`.
pub fn parse_styles(v: &Value) -> Vec<Style> {
    let mut out: Vec<Style> = v
        .as_array()
        .into_iter()
        .flatten()
        .map(|st| Style {
            id: i(st, "id"),
            name: s(st, "name").to_string(),
            icon: s(st, "iconPath").to_string(),
            allowed_sub: ids(st.get("allowedSubStyles")),
            slots: st
                .get("slots")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|sl| {
                    let kind = match s(sl, "type") {
                        "kKeyStone" => SlotKind::Keystone,
                        "kMixedRegularSplashable" => SlotKind::Regular,
                        "kStatMod" => SlotKind::Shard,
                        _ => return None,
                    };
                    Some(Slot { kind, perks: ids(sl.get("perks")) })
                })
                .collect(),
        })
        .filter(|st| st.id > 0)
        .collect();
    // Client order is by id already (8000 Precision ... 8400 Resolve); keep
    // it stable whatever the server returns.
    out.sort_by_key(|s| s.id);
    out
}

/// Parses `summoner-spells.json`, keeping spells that players can pick (the
/// table also lists placeholder and tutorial spells without a mode).
pub fn parse_spells(v: &Value) -> Vec<Spell> {
    let mut out: Vec<Spell> = v
        .as_array()
        .into_iter()
        .flatten()
        .map(|sp| Spell {
            id: i(sp, "id"),
            name: s(sp, "name").to_string(),
            icon: s(sp, "iconPath").to_string(),
            modes: sp
                .get("gameModes")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect(),
        })
        .filter(|sp| sp.id > 0 && !sp.modes.is_empty())
        .collect();
    if out.is_empty() {
        // No mode data: show every spell the shared asset table knows.
        let d = crate::lcu::assets::data();
        out = d.spells.iter().filter(|(id, _)| **id > 0).map(|(id, e)| Spell { id: *id, name: e.name.clone(), icon: e.icon.clone(), modes: Vec::new() }).collect();
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// Integer list of a JSON array.
fn ids(v: Option<&Value>) -> Vec<i64> {
    v.and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_i64).collect()).unwrap_or_default()
}

// ---------------------------------------------------------------- Editing

/// Index in `selectedPerkIds` of the first stat shard.
pub const SHARD_START: usize = 6;

/// A page with 9 empty perks (helper for the editor).
fn perks9(page: &RunePage) -> Vec<i64> {
    let mut p = page.selected_perk_ids.clone();
    p.resize(9, 0);
    p
}

/// A fresh page on the first path, with an allowed secondary path and the
/// first shard of each shard row (sensible defaults, like the client).
pub fn new_page(cat: &Catalog) -> RunePage {
    let Some(st) = cat.styles.first() else { return RunePage { selected_perk_ids: vec![0; 9], ..Default::default() } };
    let mut page = RunePage { selected_perk_ids: vec![0; 9], ..Default::default() };
    set_primary(&mut page, cat, st.id);
    for (k, row) in st.rows(SlotKind::Shard).iter().take(3).enumerate() {
        page.selected_perk_ids[SHARD_START + k] = row.perks.first().copied().unwrap_or(0);
    }
    page
}

/// Changes the primary path: its 4 perks are cleared, and the secondary path
/// changes to the first allowed one when the current one is not allowed
/// (same path, or not in `allowedSubStyles`). Stat shards are kept.
pub fn set_primary(page: &mut RunePage, cat: &Catalog, style: i64) {
    let mut perks = perks9(page);
    if page.primary_style_id != style {
        perks[..4].fill(0);
    }
    page.primary_style_id = style;
    let allowed = cat.style(style).map(|s| s.allowed_sub.clone()).unwrap_or_default();
    let sub_ok = page.sub_style_id != style && (allowed.is_empty() || allowed.contains(&page.sub_style_id)) && page.sub_style_id > 0;
    if !sub_ok {
        page.sub_style_id = allowed.first().copied().unwrap_or(0);
        perks[4..6].fill(0);
    }
    page.selected_perk_ids = perks;
}

/// Changes the secondary path (its 2 picks are cleared).
pub fn set_sub(page: &mut RunePage, style: i64) {
    let mut perks = perks9(page);
    if page.sub_style_id != style {
        perks[4..6].fill(0);
    }
    page.sub_style_id = style;
    page.selected_perk_ids = perks;
}

/// Picks a perk of the primary path or a stat shard; `index` is its place in
/// `selectedPerkIds` (0 keystone, 1-3 rows, 6-8 shards).
pub fn set_perk(page: &mut RunePage, index: usize, perk: i64) {
    let mut perks = perks9(page);
    if index < 9 {
        perks[index] = perk;
    }
    page.selected_perk_ids = perks;
}

/// Picks a secondary perk: two of the three regular rows of the secondary
/// path. A pick in a row that already has one replaces it; a pick in a third
/// row drops the row picked least recently. `history` holds the rows in the
/// order they were picked (kept by the editor across clicks). The two picks
/// are stored in row order, as the client does.
pub fn pick_secondary(page: &mut RunePage, rows: &[Vec<i64>], perk: i64, history: &mut Vec<usize>) {
    let row_of = |p: i64| rows.iter().position(|r| r.contains(&p));
    let Some(row) = row_of(perk) else { return };
    let mut perks = perks9(page);
    // Current picks by row (ignoring stale ids not on this path).
    let mut picks: Vec<(usize, i64)> = perks[4..6].iter().filter_map(|&p| row_of(p).map(|r| (r, p))).collect();
    picks.retain(|(r, _)| *r != row);
    history.retain(|r| *r != row && picks.iter().any(|(pr, _)| pr == r));
    if picks.len() >= 2 {
        // Oldest row in the history, else the first pick.
        let drop = history.first().copied().unwrap_or(picks[0].0);
        picks.retain(|(r, _)| *r != drop);
        history.retain(|r| *r != drop);
    }
    picks.push((row, perk));
    history.push(row);
    picks.sort_by_key(|(r, _)| *r);
    perks[4] = picks.first().map(|p| p.1).unwrap_or(0);
    perks[5] = picks.get(1).map(|p| p.1).unwrap_or(0);
    page.selected_perk_ids = perks;
}

/// True when every perk of the page sits in the right row of the right path.
pub fn is_valid(page: &RunePage, cat: &Catalog) -> bool {
    if !page.is_complete() || page.primary_style_id == page.sub_style_id {
        return false;
    }
    let (Some(p), Some(sub)) = (cat.style(page.primary_style_id), cat.style(page.sub_style_id)) else { return false };
    let ids = &page.selected_perk_ids;
    let primary_rows: Vec<&Slot> = p.slots.iter().filter(|s| s.kind != SlotKind::Shard).collect();
    let shards = p.rows(SlotKind::Shard);
    let sub_rows = sub.rows(SlotKind::Regular);
    let in_rows = primary_rows.len() == 4 && (0..4).all(|k| primary_rows[k].perks.contains(&ids[k]));
    let sub_ok = ids[4..6].iter().all(|id| sub_rows.iter().any(|r| r.perks.contains(id)))
        && sub_rows.iter().position(|r| r.perks.contains(&ids[4])) != sub_rows.iter().position(|r| r.perks.contains(&ids[5]));
    let shards_ok = shards.len() == 3 && (0..3).all(|k| shards[k].perks.contains(&ids[SHARD_START + k]));
    in_rows && sub_ok && shards_ok
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fixture() -> Catalog {
        let shards = json!([
            {"type": "kStatMod", "perks": [5008, 5005, 5007]},
            {"type": "kStatMod", "perks": [5008, 5010, 5001]},
            {"type": "kStatMod", "perks": [5011, 5013, 5001]}
        ]);
        let style = |id: i64, base: i64, allowed: Vec<i64>| {
            let mut slots = vec![
                json!({"type": "kKeyStone", "perks": [base + 1, base + 2]}),
                json!({"type": "kMixedRegularSplashable", "perks": [base + 10, base + 11]}),
                json!({"type": "kMixedRegularSplashable", "perks": [base + 20, base + 21]}),
                json!({"type": "kMixedRegularSplashable", "perks": [base + 30, base + 31]}),
            ];
            slots.extend(shards.as_array().unwrap().iter().cloned());
            json!({"id": id, "name": format!("S{id}"), "iconPath": "", "allowedSubStyles": allowed, "slots": slots})
        };
        let v = json!([style(8100, 100, vec![8000, 8200]), style(8000, 0, vec![8100, 8200]), style(8200, 200, vec![8000, 8100])]);
        let spells = json!([
            {"id": 4, "name": "Flash", "iconPath": "f", "gameModes": ["CLASSIC", "ARAM"]},
            {"id": 11, "name": "Smite", "iconPath": "s", "gameModes": ["CLASSIC"]},
            {"id": 32, "name": "Mark", "iconPath": "m", "gameModes": ["ARAM"]},
            {"id": 54, "name": "Placeholder", "iconPath": "", "gameModes": []}
        ]);
        Catalog { styles: parse_styles(&v), spells: parse_spells(&spells) }
    }

    #[test]
    fn parses_styles_and_spells() {
        let c = fixture();
        assert_eq!(c.styles.iter().map(|s| s.id).collect::<Vec<_>>(), vec![8000, 8100, 8200]);
        let st = c.style(8000).unwrap();
        assert_eq!(st.rows(SlotKind::Keystone).len(), 1);
        assert_eq!(st.rows(SlotKind::Regular).len(), 3);
        assert_eq!(st.rows(SlotKind::Shard).len(), 3);
        assert_eq!(c.spells.len(), 3);
        assert_eq!(c.spells_for("ARAM").iter().map(|s| s.id).collect::<Vec<_>>(), vec![4, 32]);
        assert_eq!(c.spells_for("NOPE").len(), 3);
    }

    #[test]
    fn builds_a_valid_page() {
        let c = fixture();
        let mut p = new_page(&c);
        assert_eq!((p.primary_style_id, p.sub_style_id), (8000, 8100));
        assert_eq!(&p.selected_perk_ids[6..], &[5008, 5008, 5011]);
        for (k, perk) in [1, 10, 21, 30].into_iter().enumerate() {
            set_perk(&mut p, k, perk);
        }
        let rows: Vec<Vec<i64>> = c.style(8100).unwrap().rows(SlotKind::Regular).iter().map(|r| r.perks.clone()).collect();
        let mut h = Vec::new();
        pick_secondary(&mut p, &rows, 131, &mut h);
        pick_secondary(&mut p, &rows, 110, &mut h);
        assert_eq!(&p.selected_perk_ids[4..6], &[110, 131]);
        assert!(is_valid(&p, &c));
        // Same row replaces.
        pick_secondary(&mut p, &rows, 111, &mut h);
        assert_eq!(&p.selected_perk_ids[4..6], &[111, 131]);
        // Third row drops the oldest pick (row 2, picked first).
        pick_secondary(&mut p, &rows, 120, &mut h);
        assert_eq!(&p.selected_perk_ids[4..6], &[111, 120]);
        // A perk of another path is ignored.
        pick_secondary(&mut p, &rows, 999, &mut h);
        assert_eq!(&p.selected_perk_ids[4..6], &[111, 120]);
        assert!(is_valid(&p, &c));
    }

    #[test]
    fn primary_change_fixes_secondary() {
        let c = fixture();
        let mut p = new_page(&c);
        set_perk(&mut p, 0, 1);
        set_primary(&mut p, &c, 8100);
        // Secondary 8100 is now the primary: replaced by the first allowed.
        assert_eq!((p.primary_style_id, p.sub_style_id), (8100, 8000));
        assert_eq!(p.selected_perk_ids[0], 0);
        assert_eq!(p.selected_perk_ids[6], 5008);
        set_sub(&mut p, 8200);
        assert_eq!(p.sub_style_id, 8200);
        assert!(!is_valid(&p, &c));
    }
}
