//! Tagged players and the games played with them (local database).
//!
//! A small SQLite file, `players.sqlite3`, next to the app database, with
//! two tables:
//! - `saved_players`: one row per (player, local account, region,
//!   platform), holding the user's tag text and when they last met.
//! - `encountered_games`: one row per game played with a player, so the
//!   ongoing game can say "met before" and list those games.
//!
//! Tags written by any of the user's local accounts are shown (each with
//! "tagged by you" or "tagged by another of your accounts"). Tags can be
//! exported to / imported from JSON; files exported by League Akari
//! (`league-akari-tagged-players`) are accepted too.
//!
//! Every function is blocking (SQLite on disk); they are fast enough to
//! call from the UI for single rows, but prefer a worker
//! ([`super::history::Task`]) for pages and imports.
//!
//! Ported from League Akari (MIT): `main/shards/saved-player`,
//! `main/shards/storage/entities/{SavedPlayers,EncounteredGame}.ts`.

// Shared API: parts are only used by the ongoing game page (built separately).
#![allow(dead_code)]

use crate::i18n::tr;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::{Mutex, OnceLock};

/// Error of this module (SQLite or file errors, as text for the UI).
pub type Result<T> = std::result::Result<T, String>;

/// Version of the tables (written in exported files).
pub const DB_VERSION: i64 = 1;
/// `type` of the files Lookout exports.
pub const EXPORT_TYPE: &str = "lookout-tagged-players";
/// `type` of the files League Akari exports (accepted on import).
pub const AKARI_EXPORT_TYPE: &str = "league-akari-tagged-players";
/// Default name of an exported file.
pub const EXPORT_FILE_NAME: &str = "lookout-tagged-players.json";
/// Encountered games per page.
pub const PAGE_SIZE: usize = 40;
/// Most quick tag phrases kept.
pub const MAX_PHRASES: usize = 20;
/// Longest quick tag phrase, in characters.
pub const MAX_PHRASE_LEN: usize = 100;

// ---------------------------------------------------------------- Settings

/// Settings of this feature (section `players` of `client.json`).
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(default)]
pub struct Config {
    /// Quick phrases offered by the tag editor (normalised: trimmed, at
    /// most 100 characters, no empty or duplicate entry, at most 20).
    #[serde(deserialize_with = "phrases_de")]
    pub tag_phrases: Vec<String>,
    /// The quick-phrase panel of the tag editor is expanded.
    pub phrase_panel_expanded: bool,
}

impl Default for Config {
    fn default() -> Self {
        Config { tag_phrases: Vec::new(), phrase_panel_expanded: true }
    }
}

/// Normalises tag phrases (see [`Config::tag_phrases`]).
pub fn normalize_phrases(v: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for p in v {
        let p: String = p.trim().chars().take(MAX_PHRASE_LEN).collect();
        // Cutting can leave trailing spaces: trim again.
        let p = p.trim().to_string();
        if !p.is_empty() && !out.contains(&p) {
            out.push(p);
        }
        if out.len() == MAX_PHRASES {
            break;
        }
    }
    out
}

/// Normalises the phrases when the settings are read.
fn phrases_de<'de, D: Deserializer<'de>>(d: D) -> std::result::Result<Vec<String>, D::Error> {
    let v = Vec::<String>::deserialize(d)?;
    Ok(normalize_phrases(&v))
}

// ---------------------------------------------------------------- Model

/// Identity of a saved player row: who, seen by which local account, where.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PlayerKey {
    pub puuid: String,
    /// The local account (the user's own PUUID).
    pub self_puuid: String,
    /// Client region (`EUW`...).
    pub region: String,
    /// RSO platform (`EUW1`...).
    pub rso_platform_id: String,
}

/// A saved player row.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SavedPlayer {
    pub key: PlayerKey,
    /// The user's note about the player (`None` = not tagged).
    pub tag: Option<String>,
    /// Last change, Unix milliseconds.
    pub update_at: i64,
    /// Last game together, Unix milliseconds.
    pub last_met_at: Option<i64>,
}

/// A game played with a player.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct EncounteredGame {
    pub id: i64,
    pub game_id: i64,
    pub puuid: String,
    pub self_puuid: String,
    pub region: String,
    pub rso_platform_id: String,
    /// When it was recorded, Unix milliseconds.
    pub update_at: i64,
    /// Queue type (`RANKED_SOLO_5x5`...); empty when unknown.
    pub queue_type: String,
}

/// A tag on a player, by one of the local accounts.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PlayerTag {
    /// Account that wrote it.
    pub self_puuid: String,
    pub tag: String,
    /// Written by the account asking.
    pub marked_by_self: bool,
    pub update_at: i64,
}

/// One page of results.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Page<T> {
    pub items: Vec<T>,
    /// Total rows matching (all pages).
    pub total: usize,
    /// 1-based page number.
    pub page: usize,
    pub page_size: usize,
}

/// A player with the first page of games together and every tag.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PlayerWithGames {
    /// The row for the asking account, if any.
    pub player: Option<SavedPlayer>,
    pub games: Page<EncounteredGame>,
    pub tags: Vec<PlayerTag>,
}

/// Current time, Unix milliseconds.
pub fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// Trimmed tag, `None` when empty.
fn clean_tag(tag: Option<&str>) -> Option<String> {
    tag.map(str::trim).filter(|t| !t.is_empty()).map(str::to_string)
}

// ---------------------------------------------------------------- Store

/// The players database.
pub struct Store {
    conn: Connection,
}

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS saved_players (
    puuid TEXT NOT NULL,
    self_puuid TEXT NOT NULL,
    region TEXT NOT NULL,
    rso_platform_id TEXT NOT NULL,
    tag TEXT,
    update_at INTEGER NOT NULL,
    last_met_at INTEGER,
    PRIMARY KEY (puuid, self_puuid, region, rso_platform_id)
);
CREATE INDEX IF NOT EXISTS saved_players_update ON saved_players(update_at);
CREATE INDEX IF NOT EXISTS saved_players_met ON saved_players(last_met_at);
CREATE TABLE IF NOT EXISTS encountered_games (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    game_id INTEGER NOT NULL,
    puuid TEXT NOT NULL,
    self_puuid TEXT NOT NULL,
    region TEXT NOT NULL,
    rso_platform_id TEXT NOT NULL,
    update_at INTEGER NOT NULL,
    queue_type TEXT NOT NULL DEFAULT ''
);
CREATE UNIQUE INDEX IF NOT EXISTS encountered_unique ON encountered_games(game_id, puuid, self_puuid);
CREATE INDEX IF NOT EXISTS encountered_player ON encountered_games(puuid, self_puuid, update_at);
CREATE INDEX IF NOT EXISTS encountered_queue ON encountered_games(queue_type);
CREATE INDEX IF NOT EXISTS encountered_region ON encountered_games(region, rso_platform_id);
";

fn row_player(r: &rusqlite::Row) -> rusqlite::Result<SavedPlayer> {
    Ok(SavedPlayer {
        key: PlayerKey { puuid: r.get(0)?, self_puuid: r.get(1)?, region: r.get(2)?, rso_platform_id: r.get(3)? },
        tag: r.get(4)?,
        update_at: r.get(5)?,
        last_met_at: r.get(6)?,
    })
}

const PLAYER_COLS: &str = "puuid, self_puuid, region, rso_platform_id, tag, update_at, last_met_at";

fn row_game(r: &rusqlite::Row) -> rusqlite::Result<EncounteredGame> {
    Ok(EncounteredGame {
        id: r.get(0)?,
        game_id: r.get(1)?,
        puuid: r.get(2)?,
        self_puuid: r.get(3)?,
        region: r.get(4)?,
        rso_platform_id: r.get(5)?,
        update_at: r.get(6)?,
        queue_type: r.get(7)?,
    })
}

const GAME_COLS: &str = "id, game_id, puuid, self_puuid, region, rso_platform_id, update_at, queue_type";

impl Store {
    /// Opens (or creates) the database file.
    pub fn open(path: &Path) -> Result<Store> {
        Store::init(Connection::open(path).map_err(err)?)
    }

    /// In-memory database (tests).
    pub fn memory() -> Result<Store> {
        Store::init(Connection::open_in_memory().map_err(err)?)
    }

    fn init(conn: Connection) -> Result<Store> {
        conn.execute_batch(SCHEMA).map_err(err)?;
        Ok(Store { conn })
    }

    /// Row of `puuid` for the account `self_puuid` (any region).
    pub fn saved_player(&self, puuid: &str, self_puuid: &str) -> Result<Option<SavedPlayer>> {
        self.conn
            .query_row(
                &format!("SELECT {PLAYER_COLS} FROM saved_players WHERE puuid = ?1 AND self_puuid = ?2 ORDER BY update_at DESC LIMIT 1"),
                params![puuid, self_puuid],
                row_player,
            )
            .optional()
            .map_err(err)
    }

    /// Creates or refreshes a row (`update_at = now`; `last_met_at = now`
    /// too when `encountered`). The tag is left as it is.
    pub fn save_player(&self, key: &PlayerKey, encountered: bool, now: i64) -> Result<()> {
        self.conn
            .execute(
                "INSERT INTO saved_players (puuid, self_puuid, region, rso_platform_id, tag, update_at, last_met_at)
                 VALUES (?1, ?2, ?3, ?4, NULL, ?5, CASE WHEN ?6 THEN ?5 ELSE NULL END)
                 ON CONFLICT(puuid, self_puuid, region, rso_platform_id) DO UPDATE SET
                   update_at = excluded.update_at,
                   last_met_at = CASE WHEN ?6 THEN excluded.update_at ELSE saved_players.last_met_at END",
                params![key.puuid, key.self_puuid, key.region, key.rso_platform_id, now, encountered],
            )
            .map(|_| ())
            .map_err(err)
    }

    /// Deletes a row.
    pub fn delete_player(&self, key: &PlayerKey) -> Result<()> {
        self.conn
            .execute(
                "DELETE FROM saved_players WHERE puuid = ?1 AND self_puuid = ?2 AND region = ?3 AND rso_platform_id = ?4",
                params![key.puuid, key.self_puuid, key.region, key.rso_platform_id],
            )
            .map(|_| ())
            .map_err(err)
    }

    /// Every tag on `puuid` by any local account, newest first.
    pub fn player_tags(&self, puuid: &str, self_puuid: &str) -> Result<Vec<PlayerTag>> {
        let mut st = self
            .conn
            .prepare("SELECT self_puuid, tag, update_at FROM saved_players WHERE puuid = ?1 AND tag IS NOT NULL ORDER BY update_at DESC")
            .map_err(err)?;
        let rows = st
            .query_map(params![puuid], |r| {
                let author: String = r.get(0)?;
                Ok(PlayerTag { marked_by_self: author == self_puuid, self_puuid: author, tag: r.get(1)?, update_at: r.get(2)? })
            })
            .map_err(err)?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(err)
    }

    /// Sets (or clears with `None` / blank) the tag of the account's row
    /// for `puuid`; creates the row when there is none (needs the region
    /// and platform of `key`).
    pub fn update_tag(&self, key: &PlayerKey, tag: Option<&str>, now: i64) -> Result<()> {
        let tag = clean_tag(tag);
        let n = self
            .conn
            .execute(
                "UPDATE saved_players SET tag = ?3, update_at = ?4 WHERE puuid = ?1 AND self_puuid = ?2",
                params![key.puuid, key.self_puuid, tag, now],
            )
            .map_err(err)?;
        if n == 0 {
            if key.region.is_empty() && key.rso_platform_id.is_empty() {
                return Err(tr("region and platform are needed to tag a new player").into());
            }
            self.conn
                .execute(
                    "INSERT INTO saved_players (puuid, self_puuid, region, rso_platform_id, tag, update_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![key.puuid, key.self_puuid, key.region, key.rso_platform_id, tag, now],
                )
                .map_err(err)?;
        }
        Ok(())
    }

    /// Records a game played with `key.puuid` (once per game and player).
    pub fn save_encountered_game(&self, key: &PlayerKey, game_id: i64, queue_type: &str, now: i64) -> Result<()> {
        self.conn
            .execute(
                "INSERT INTO encountered_games (game_id, puuid, self_puuid, region, rso_platform_id, update_at, queue_type)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT(game_id, puuid, self_puuid) DO UPDATE SET update_at = excluded.update_at, queue_type = excluded.queue_type",
                params![game_id, key.puuid, key.self_puuid, key.region, key.rso_platform_id, now, queue_type],
            )
            .map(|_| ())
            .map_err(err)
    }

    /// Records the end of a game: every other player gets an encountered
    /// game and a refreshed row with `last_met_at` (Akari's end-of-game
    /// side effect). One transaction.
    pub fn record_game(&mut self, me: &PlayerKey, others: &[String], game_id: i64, queue_type: &str, now: i64) -> Result<()> {
        let tx = self.conn.transaction().map_err(err)?;
        {
            let store = StoreRef(&tx);
            for p in others.iter().filter(|p| !p.is_empty() && **p != me.self_puuid) {
                let key = PlayerKey { puuid: p.clone(), ..me.clone() };
                store.exec_encounter(&key, game_id, queue_type, now)?;
            }
        }
        tx.commit().map_err(err)
    }

    /// Games played with `puuid` by the account, newest first. `page` is
    /// 1-based; `queue_type` filters when given.
    pub fn encountered_games(&self, puuid: &str, self_puuid: &str, page: usize, page_size: usize, queue_type: Option<&str>) -> Result<Page<EncounteredGame>> {
        let (page, page_size) = (page.max(1), page_size.max(1));
        let q = queue_type.unwrap_or("");
        let filter = "puuid = ?1 AND self_puuid = ?2 AND (?3 = '' OR queue_type = ?3)";
        let total: i64 = self
            .conn
            .query_row(&format!("SELECT COUNT(*) FROM encountered_games WHERE {filter}"), params![puuid, self_puuid, q], |r| r.get(0))
            .map_err(err)?;
        let mut st = self
            .conn
            .prepare(&format!("SELECT {GAME_COLS} FROM encountered_games WHERE {filter} ORDER BY update_at DESC, id DESC LIMIT ?4 OFFSET ?5"))
            .map_err(err)?;
        let items = st
            .query_map(params![puuid, self_puuid, q, page_size as i64, ((page - 1) * page_size) as i64], row_game)
            .map_err(err)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(err)?;
        Ok(Page { items, total: total as usize, page, page_size })
    }

    /// Deletes one encountered game by row id.
    pub fn delete_encountered_game(&self, id: i64) -> Result<()> {
        self.conn.execute("DELETE FROM encountered_games WHERE id = ?1", params![id]).map(|_| ()).map_err(err)
    }

    /// Player row, first page of games together and every tag.
    pub fn player_with_games(&self, puuid: &str, self_puuid: &str, queue_type: Option<&str>) -> Result<PlayerWithGames> {
        Ok(PlayerWithGames {
            player: self.saved_player(puuid, self_puuid)?,
            games: self.encountered_games(puuid, self_puuid, 1, PAGE_SIZE, queue_type)?,
            tags: self.player_tags(puuid, self_puuid)?,
        })
    }

    /// Every saved row.
    pub fn all_players(&self) -> Result<Vec<SavedPlayer>> {
        let mut st = self.conn.prepare(&format!("SELECT {PLAYER_COLS} FROM saved_players ORDER BY update_at DESC")).map_err(err)?;
        let rows = st.query_map([], row_player).map_err(err)?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(err)
    }

    /// Tagged rows, newest first; `filter` matches the tag text or the PUUID.
    pub fn tagged_players(&self, page: usize, page_size: usize, filter: Option<&str>) -> Result<Page<SavedPlayer>> {
        let (page, page_size) = (page.max(1), page_size.max(1));
        let like = format!("%{}%", filter.unwrap_or("").trim().replace('%', "\\%").replace('_', "\\_"));
        let cond = "tag IS NOT NULL AND (tag LIKE ?1 ESCAPE '\\' OR puuid LIKE ?1 ESCAPE '\\')";
        let total: i64 =
            self.conn.query_row(&format!("SELECT COUNT(*) FROM saved_players WHERE {cond}"), params![like], |r| r.get(0)).map_err(err)?;
        let mut st = self
            .conn
            .prepare(&format!("SELECT {PLAYER_COLS} FROM saved_players WHERE {cond} ORDER BY update_at DESC LIMIT ?2 OFFSET ?3"))
            .map_err(err)?;
        let items = st
            .query_map(params![like, page_size as i64, ((page - 1) * page_size) as i64], row_player)
            .map_err(err)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(err)?;
        Ok(Page { items, total: total as usize, page, page_size })
    }

    /// Every tagged row as an export file (JSON text).
    pub fn export_json(&self) -> Result<String> {
        let data: Vec<Value> = self
            .all_players()?
            .into_iter()
            .filter_map(|p| {
                let tag = p.tag?;
                Some(json!({
                    "puuid": p.key.puuid, "selfPuuid": p.key.self_puuid, "region": p.key.region,
                    "rsoPlatformId": p.key.rso_platform_id, "tag": tag,
                }))
            })
            .collect();
        serde_json::to_string_pretty(&json!({ "databaseVersion": DB_VERSION, "type": EXPORT_TYPE, "data": data })).map_err(err)
    }

    /// Imports an export file (Lookout's or League Akari's): every entry is
    /// upserted with `update_at = now`, all in one transaction. Returns the
    /// number of entries.
    pub fn import_json(&mut self, text: &str, now: i64) -> Result<usize> {
        let v: Value = serde_json::from_str(text).map_err(|_| tr("The file is not a valid tagged players file").to_string())?;
        let kind = v.get("type").and_then(Value::as_str).unwrap_or("");
        match kind {
            // Lookout files carry our own table version.
            EXPORT_TYPE => {
                if v.get("databaseVersion").and_then(Value::as_i64).unwrap_or(0) > DB_VERSION {
                    return Err(tr("The file comes from a newer version of Lookout: update Lookout first").into());
                }
            }
            // Akari's database version numbers its own schema; the five
            // exported fields have not changed, so any version is accepted.
            AKARI_EXPORT_TYPE => {}
            _ => return Err(tr("The file is not a valid tagged players file").into()),
        }
        let data = v.get("data").and_then(Value::as_array).ok_or(tr("The file is not a valid tagged players file"))?;
        let fields = ["puuid", "selfPuuid", "region", "rsoPlatformId", "tag"];
        if !data.iter().all(|e| e.is_object() && fields.iter().all(|f| e.get(f).is_some_and(Value::is_string))) {
            return Err(tr("The tagged players file contains invalid entries").into());
        }
        let tx = self.conn.transaction().map_err(err)?;
        for e in data {
            let g = |k: &str| e.get(k).and_then(Value::as_str).unwrap_or("").to_string();
            tx.execute(
                "INSERT INTO saved_players (puuid, self_puuid, region, rso_platform_id, tag, update_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(puuid, self_puuid, region, rso_platform_id) DO UPDATE SET tag = excluded.tag, update_at = excluded.update_at",
                params![g("puuid"), g("selfPuuid"), g("region"), g("rsoPlatformId"), clean_tag(Some(&g("tag"))), now],
            )
            .map_err(err)?;
        }
        tx.commit().map_err(err)?;
        Ok(data.len())
    }
}

/// Borrowed connection or transaction, for helpers shared by both.
struct StoreRef<'a>(&'a Connection);

impl StoreRef<'_> {
    /// Encountered game + refreshed player row with `last_met_at`.
    fn exec_encounter(&self, key: &PlayerKey, game_id: i64, queue_type: &str, now: i64) -> Result<()> {
        self.0
            .execute(
                "INSERT INTO encountered_games (game_id, puuid, self_puuid, region, rso_platform_id, update_at, queue_type)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT(game_id, puuid, self_puuid) DO UPDATE SET update_at = excluded.update_at, queue_type = excluded.queue_type",
                params![game_id, key.puuid, key.self_puuid, key.region, key.rso_platform_id, now, queue_type],
            )
            .map_err(err)?;
        self.0
            .execute(
                "INSERT INTO saved_players (puuid, self_puuid, region, rso_platform_id, tag, update_at, last_met_at)
                 VALUES (?1, ?2, ?3, ?4, NULL, ?5, ?5)
                 ON CONFLICT(puuid, self_puuid, region, rso_platform_id) DO UPDATE SET update_at = excluded.update_at, last_met_at = excluded.update_at",
                params![key.puuid, key.self_puuid, key.region, key.rso_platform_id, now],
            )
            .map(|_| ())
            .map_err(err)
    }
}

// ---------------------------------------------------------------- Global store

fn store_cell() -> &'static Mutex<Option<Store>> {
    static S: OnceLock<Mutex<Option<Store>>> = OnceLock::new();
    S.get_or_init(Default::default)
}

/// Path of the database: `players.sqlite3` next to the app database.
pub fn db_path() -> std::path::PathBuf {
    crate::paths::get().db.with_file_name("players.sqlite3")
}

/// Runs `f` with the app's players database, opening it on first use.
pub fn with<R>(f: impl FnOnce(&mut Store) -> Result<R>) -> Result<R> {
    let mut g = store_cell().lock().map_err(err)?;
    if g.is_none() {
        *g = Some(Store::open(&db_path())?);
    }
    f(g.as_mut().expect("opened above"))
}

/// Key of `puuid` for the connected account (its PUUID, region and
/// platform). `None` when not connected.
pub fn key_for(puuid: &str) -> Option<PlayerKey> {
    let creds = super::shared().creds.clone()?;
    let me = super::snapshot().my_puuid().to_string();
    (!me.is_empty()).then(|| PlayerKey { puuid: puuid.to_string(), self_puuid: me, region: creds.region, rso_platform_id: creds.platform })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(p: &str, me: &str) -> PlayerKey {
        PlayerKey { puuid: p.into(), self_puuid: me.into(), region: "EUW".into(), rso_platform_id: "EUW1".into() }
    }

    #[test]
    fn phrases_are_normalised() {
        let long = "x".repeat(150);
        let v: Vec<String> = vec!["  hi ".into(), "".into(), "hi".into(), long.clone(), "   ".into()];
        let n = normalize_phrases(&v);
        assert_eq!(n, vec!["hi".to_string(), "x".repeat(100)]);
        let many: Vec<String> = (0..30).map(|i| format!("p{i}")).collect();
        assert_eq!(normalize_phrases(&many).len(), MAX_PHRASES);
        let c: Config = serde_json::from_str(r#"{"tag_phrases": [" a ", "a", "b"]}"#).unwrap();
        assert_eq!(c.tag_phrases, vec!["a", "b"]);
        assert!(c.phrase_panel_expanded);
    }

    #[test]
    fn tags_by_every_local_account() {
        let s = Store::memory().unwrap();
        s.update_tag(&key("bob", "me"), Some("  toxic  "), 10).unwrap();
        s.update_tag(&key("bob", "alt"), Some("nice support"), 20).unwrap();
        s.update_tag(&key("eve", "me"), Some("   "), 30).unwrap();
        let tags = s.player_tags("bob", "me").unwrap();
        assert_eq!(tags.len(), 2);
        assert_eq!(tags[0].tag, "nice support");
        assert!(!tags[0].marked_by_self);
        assert_eq!(tags[1].tag, "toxic");
        assert!(tags[1].marked_by_self);
        assert!(s.player_tags("eve", "me").unwrap().is_empty(), "blank tags are cleared");
        // Clearing.
        s.update_tag(&key("bob", "me"), None, 40).unwrap();
        assert_eq!(s.player_tags("bob", "me").unwrap().len(), 1);
        // A new row needs the region.
        let bare = PlayerKey { puuid: "zed".into(), self_puuid: "me".into(), ..Default::default() };
        assert!(s.update_tag(&bare, Some("x"), 1).is_err());
    }

    #[test]
    fn save_player_keeps_tag_and_sets_last_met() {
        let s = Store::memory().unwrap();
        s.update_tag(&key("bob", "me"), Some("t"), 1).unwrap();
        s.save_player(&key("bob", "me"), false, 5).unwrap();
        let p = s.saved_player("bob", "me").unwrap().unwrap();
        assert_eq!((p.tag.as_deref(), p.update_at, p.last_met_at), (Some("t"), 5, None));
        s.save_player(&key("bob", "me"), true, 9).unwrap();
        assert_eq!(s.saved_player("bob", "me").unwrap().unwrap().last_met_at, Some(9));
        s.delete_player(&key("bob", "me")).unwrap();
        assert!(s.saved_player("bob", "me").unwrap().is_none());
    }

    #[test]
    fn encountered_games_paging() {
        let mut s = Store::memory().unwrap();
        for g in 0..45 {
            s.save_encountered_game(&key("bob", "me"), g, if g % 2 == 0 { "RANKED_SOLO_5x5" } else { "" }, g).unwrap();
        }
        // Same game again: no duplicate.
        s.save_encountered_game(&key("bob", "me"), 3, "", 100).unwrap();
        let p1 = s.encountered_games("bob", "me", 1, PAGE_SIZE, None).unwrap();
        assert_eq!((p1.total, p1.items.len()), (45, 40));
        assert_eq!(p1.items[0].game_id, 3, "refreshed game is the newest");
        let p2 = s.encountered_games("bob", "me", 2, PAGE_SIZE, None).unwrap();
        assert_eq!(p2.items.len(), 5);
        let ranked = s.encountered_games("bob", "me", 1, PAGE_SIZE, Some("RANKED_SOLO_5x5")).unwrap();
        assert_eq!(ranked.total, 23);
        let id = p2.items[0].id;
        s.delete_encountered_game(id).unwrap();
        assert_eq!(s.encountered_games("bob", "me", 1, PAGE_SIZE, None).unwrap().total, 44);
        // End-of-game recording.
        s.record_game(&key("", "me"), &["bob".into(), "me".into(), "ann".into(), "".into()], 999, "ARAM", 500).unwrap();
        let w = s.player_with_games("ann", "me", None).unwrap();
        assert_eq!(w.games.total, 1);
        assert_eq!(w.player.unwrap().last_met_at, Some(500));
        assert!(s.saved_player("me", "me").unwrap().is_none(), "self is skipped");
    }

    #[test]
    fn export_import_round_trip() {
        let s = Store::memory().unwrap();
        s.update_tag(&key("bob", "me"), Some("t1"), 1).unwrap();
        s.save_player(&key("ann", "me"), true, 2).unwrap();
        let text = s.export_json().unwrap();
        let v: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(v["type"], EXPORT_TYPE);
        assert_eq!(v["data"].as_array().unwrap().len(), 1, "only tagged players are exported");
        let mut t = Store::memory().unwrap();
        assert_eq!(t.import_json(&text, 50).unwrap(), 1);
        assert_eq!(t.player_tags("bob", "me").unwrap()[0].tag, "t1");
        // Akari's files.
        let akari = r#"{"databaseVersion": 9, "type": "league-akari-tagged-players",
            "data": [{"puuid": "c", "selfPuuid": "me", "region": "EUW", "rsoPlatformId": "EUW1", "tag": "from akari"}]}"#;
        assert_eq!(t.import_json(akari, 60).unwrap(), 1);
        assert_eq!(t.tagged_players(1, 40, Some("akari")).unwrap().total, 1);
        assert_eq!(t.tagged_players(1, 40, None).unwrap().total, 2);
        // Rejections.
        assert!(t.import_json(r#"{"type": "other", "data": []}"#, 0).is_err());
        assert!(t.import_json(r#"{"type": "lookout-tagged-players", "databaseVersion": 99, "data": []}"#, 0).is_err());
        assert!(t.import_json(r#"{"type": "lookout-tagged-players", "data": [{"puuid": 1}]}"#, 0).is_err());
        assert!(t.import_json("not json", 0).is_err());
    }
}
