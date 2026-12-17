//! Local SQLite database: videos (video, video_favorited_at,
//! video_recycled_at, video_clip), settings (setting) and the `game` column.
//!
//! This is the app's only persistent store besides the video files
//! themselves: the library, the game events placed on the timeline, the
//! Coach-mode data (allowed coaches, followed players, annotations, notes,
//! reviews, review requests, queued notices) and the settings blob all live
//! here. Each thread opens its own `Db` (SQLite handles the locking, with a
//! 5 s busy timeout).
//!
//! Table and column names, and the values stored in them ("recording",
//! "replay", "clip"…), are data shared with existing installs: never rename
//! or translate them.

use crate::settings::Settings;
use rusqlite::{params, Connection, OptionalExtension};
use std::path::Path;
use std::time::Duration;

/// A connection to the app database.
/// Modules can add their queries in their own `impl Db` (see `slim.rs`).
pub struct Db {
    /// The SQLite connection, visible to the crate for those per-module queries.
    pub(crate) conn: Connection,
}

/// A coach's review of a video, marked as finished by that coach.
/// Serialised as is over the Coach protocol: field names are part of it.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Review {
    /// Uuid of the reviewed video.
    pub video: String,
    /// Network identity of the coach.
    pub coach_id: String,
    /// Display name of the coach at the time of the review.
    pub coach_name: String,
    /// When the review was marked done, in ms since the Unix epoch.
    pub done_ms: f64,
    /// Player side: already seen (the video was opened since).
    #[serde(default)]
    pub seen: bool,
    /// Homework for the next game, left by the coach (1.6.0).
    #[serde(default)]
    pub homework: String,
    /// The player ticked "read" on the homework.
    #[serde(default)]
    pub homework_read: bool,
    /// Outcome of the homework, set by the coach at the next review: kept or not.
    #[serde(default)]
    pub homework_kept: Option<bool>,
}

/// One video of the library, as listed by `Db::list`.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct VideoRow {
    /// Primary key.
    pub uuid: String,
    /// Database value: "recording", "replay" or "clip".
    pub kind: String,
    /// Creation time, in ms since the Unix epoch.
    pub created_ms: f64,
    /// Duration in seconds.
    pub duration: f64,
    /// Absolute path of the video file.
    pub path: String,
    /// File size in bytes.
    pub size: i64,
    /// Title typed by the user, if any.
    pub name: Option<String>,
    /// Game detected while recording, if any.
    pub game: Option<String>,
    /// Marked as a favorite (never deleted automatically).
    pub favorite: bool,
    /// When it was moved to "Recently deleted" (ms), None if it is not there.
    pub recycled_ms: Option<f64>,
    /// Wall-clock time of the first frame (ms), used to place game events.
    pub start_ms: Option<f64>,
}

impl VideoRow {
    /// The video is in "Recently deleted".
    pub fn recycled(&self) -> bool {
        self.recycled_ms.is_some()
    }

    /// Title to show: the user's name if set, otherwise the file name
    /// without its extension.
    pub fn display_name(&self) -> String {
        if let Some(n) = self.name.as_ref().filter(|n| !n.trim().is_empty()) {
            return n.clone();
        }
        Path::new(&self.path)
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.path.clone())
    }
}

/// A video to insert (see `Db::insert_video`). Same fields as `VideoRow`.
pub struct NewVideo<'a> {
    /// Primary key.
    pub uuid: &'a str,
    /// Database value: "recording", "replay" or "clip".
    pub kind: &'a str,
    /// Creation time, in ms since the Unix epoch.
    pub created_ms: f64,
    /// Duration in seconds.
    pub duration: f64,
    /// Absolute path of the video file.
    pub path: &'a str,
    /// File size in bytes.
    pub size: i64,
    /// Game detected while recording, if any.
    pub game: Option<&'a str>,
    /// For a clip: (source video uuid, start, end in seconds within the source).
    pub clip_of: Option<(&'a str, f64, f64)>,
    /// Wall-clock time of the first frame (ms).
    pub start_ms: Option<f64>,
}

/// Something that happened in a game (kill, death, objective…), on the
/// wall clock so it can be mapped onto any video covering that moment.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct GameEvent {
    /// Wall-clock time, in ms since the Unix epoch.
    pub ts: f64,
    /// Event type (data, produced by the game integration).
    pub kind: String,
    /// Text shown on the timeline.
    pub label: String,
}

/// Tables created on first run. Later additions are made by the migrations in
/// `Db::open`, since `CREATE TABLE IF NOT EXISTS` never alters an existing
/// table. The `message` table is a leftover of the old chat feature, now used
/// as the outgoing notice queue.
const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS video (
    uuid TEXT NOT NULL PRIMARY KEY,
    type TEXT NOT NULL,
    created_at REAL NOT NULL,
    duration REAL NOT NULL,
    file_path TEXT NOT NULL,
    size INTEGER NOT NULL,
    user_provided_name TEXT
);
CREATE TABLE IF NOT EXISTS video_favorited_at (
    video_uuid TEXT NOT NULL PRIMARY KEY REFERENCES video(uuid) ON DELETE CASCADE,
    favorited_at REAL NOT NULL
);
CREATE TABLE IF NOT EXISTS video_recycled_at (
    video_uuid TEXT NOT NULL PRIMARY KEY REFERENCES video(uuid) ON DELETE CASCADE,
    recycled_at REAL NOT NULL
);
CREATE TABLE IF NOT EXISTS video_clip (
    video_uuid TEXT NOT NULL REFERENCES video(uuid) ON DELETE CASCADE,
    source_video_uuid TEXT REFERENCES video(uuid) ON DELETE SET NULL,
    start_time REAL NOT NULL,
    end_time REAL NOT NULL
);
CREATE TABLE IF NOT EXISTS video_auto_deleted (
    video_uuid TEXT NOT NULL,
    file_path TEXT NOT NULL,
    deleted_at REAL NOT NULL
);
CREATE TABLE IF NOT EXISTS setting (
    path TEXT NOT NULL PRIMARY KEY,
    value TEXT
);
CREATE INDEX IF NOT EXISTS video_created_at ON video(created_at);
CREATE TABLE IF NOT EXISTS game_event (
    ts REAL NOT NULL,
    kind TEXT NOT NULL,
    label TEXT NOT NULL,
    UNIQUE(ts, kind, label)
);
CREATE INDEX IF NOT EXISTS game_event_ts ON game_event(ts);
CREATE TABLE IF NOT EXISTS coach_allowed (
    id TEXT NOT NULL PRIMARY KEY,
    name TEXT NOT NULL,
    added_ms REAL NOT NULL
);
CREATE TABLE IF NOT EXISTS annotation (
    id TEXT NOT NULL PRIMARY KEY,
    video_uuid TEXT NOT NULL,
    t REAL NOT NULL,
    author TEXT NOT NULL,
    author_id TEXT NOT NULL,
    created_ms REAL NOT NULL,
    shape TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS annotation_video ON annotation(video_uuid);
CREATE TABLE IF NOT EXISTS coach_review (
    video_uuid TEXT NOT NULL,
    coach_id TEXT NOT NULL,
    coach_name TEXT NOT NULL,
    done_ms REAL NOT NULL,
    seen INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (video_uuid, coach_id)
);
CREATE TABLE IF NOT EXISTS coach_peer_alias (
    id TEXT NOT NULL PRIMARY KEY,
    alias TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS coach_peer (
    id TEXT NOT NULL PRIMARY KEY,
    name TEXT NOT NULL,
    last_ms REAL NOT NULL
);
CREATE TABLE IF NOT EXISTS note (
    id TEXT NOT NULL PRIMARY KEY,
    video_uuid TEXT NOT NULL,
    t REAL NOT NULL,
    author TEXT NOT NULL,
    author_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    tag TEXT NOT NULL DEFAULT '',
    text TEXT NOT NULL DEFAULT '',
    created_ms REAL NOT NULL
);
CREATE INDEX IF NOT EXISTS note_video ON note(video_uuid);
CREATE TABLE IF NOT EXISTS review_request (
    video_uuid TEXT NOT NULL PRIMARY KEY,
    question TEXT NOT NULL,
    created_ms REAL NOT NULL
);
CREATE TABLE IF NOT EXISTS video_goal (
    video_uuid TEXT NOT NULL PRIMARY KEY,
    goal TEXT NOT NULL,
    kept INTEGER
);
CREATE TABLE IF NOT EXISTS video_youtube (
    video_uuid TEXT NOT NULL PRIMARY KEY REFERENCES video(uuid) ON DELETE CASCADE,
    url TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS message (
    id TEXT NOT NULL PRIMARY KEY,
    peer TEXT NOT NULL,
    outgoing INTEGER NOT NULL,
    text TEXT NOT NULL,
    created_ms REAL NOT NULL,
    delivered INTEGER NOT NULL DEFAULT 0,
    read INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS message_peer ON message(peer, created_ms);
"#;

/// One LP history point recorded by Lookout after a ranked game (or as a
/// session baseline when `game_id == 0` and `delta == 0`).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct LpEntry {
    pub puuid: String,
    pub queue: String,
    pub game_id: i64,
    pub at_ms: f64,
    pub tier: String,
    pub division: String,
    pub lp: i32,
    pub delta: i32,
    pub win: Option<bool>,
    pub champion: String,
}

impl Default for LpEntry {
    fn default() -> Self {
        Self {
            puuid: String::new(),
            queue: String::new(),
            game_id: 0,
            at_ms: 0.0,
            tier: String::new(),
            division: String::new(),
            lp: 0,
            delta: 0,
            win: None,
            champion: String::new(),
        }
    }
}

/// League account linked to a connected Lookout peer (used in the Match History
/// `+` picker to open any connected peer's stats in one click).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerAccountRow {
    pub peer_id: String,
    pub peer_name: String,
    pub puuid: String,
    pub game_name: String,
    pub tag_line: String,
    pub profile_icon: i64,
}

/// Converts a Riot rank `(tier, division, lp)` into a continuous integer score
/// so promotions and demotions produce exact LP deltas across tiers/divisions.
/// Returns `None` for unranked / unknown tiers.
pub fn rank_score(tier: &str, division: &str, lp: i32) -> Option<i32> {
    let tier_u = tier.trim().to_ascii_uppercase();
    if tier_u.is_empty() || tier_u == "NONE" || tier_u == "UNRANKED" {
        return None;
    }
    if matches!(tier_u.as_str(), "MASTER" | "GRANDMASTER" | "CHALLENGER") {
        return Some(7 * 400 + lp);
    }
    let t = match tier_u.as_str() {
        "IRON" => 0,
        "BRONZE" => 1,
        "SILVER" => 2,
        "GOLD" => 3,
        "PLATINUM" => 4,
        "EMERALD" => 5,
        "DIAMOND" => 6,
        _ => return None,
    };
    let d = match division.trim().to_ascii_uppercase().as_str() {
        "IV" | "4" => 0,
        "III" | "3" => 1,
        "II" | "2" => 2,
        "I" | "1" => 3,
        _ => 0,
    };
    Some(t * 400 + d * 100 + lp)
}

/// Current time in ms since the Unix epoch (the unit of every `*_ms` /
/// `*_at` column).
pub fn now_ms() -> f64 {
    chrono::Utc::now().timestamp_millis() as f64
}

impl Db {
    /// Opens (and creates or migrates if needed) the database at `path`.
    pub fn open(path: &Path) -> rusqlite::Result<Self> {
        let conn = Connection::open(path)?;
        // Several threads and background jobs write to the same file: wait
        // for the lock instead of failing immediately with SQLITE_BUSY.
        // Foreign keys are off by default in SQLite; the ON DELETE CASCADE
        // clauses of the schema need them.
        conn.busy_timeout(Duration::from_secs(5))?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.execute_batch(SCHEMA)?;
        // Migration: `game` column.
        let has_game: bool = conn
            .prepare("SELECT 1 FROM pragma_table_info('video') WHERE name = 'game'")?
            .exists([])?;
        if !has_game {
            conn.execute_batch("ALTER TABLE video ADD COLUMN game TEXT")?;
        }
        // Migration: `start_ms` column.
        let has_start: bool = conn.prepare("SELECT 1 FROM pragma_table_info('video') WHERE name = 'start_ms'")?.exists([])?;
        if !has_start {
            conn.execute_batch("ALTER TABLE video ADD COLUMN start_ms REAL")?;
        }
        // 1.6.0 migrations: coach homework, slimmed videos.
        for (table, col, def) in [
            ("coach_review", "homework", "TEXT NOT NULL DEFAULT ''"),
            ("coach_review", "homework_read", "INTEGER NOT NULL DEFAULT 0"),
            ("coach_review", "homework_kept", "INTEGER"),
            ("video", "slim", "INTEGER NOT NULL DEFAULT 0"),
            // Request closed by a coach's review (id), reopened if they undo it.
            ("review_request", "closed_by", "TEXT"),
            // 1.7.1: recipient coaches (comma-separated identities, empty = all).
            ("review_request", "to_ids", "TEXT NOT NULL DEFAULT ''"),
        ] {
            // SQLite has no "ADD COLUMN IF NOT EXISTS": look the column up first.
            let has: bool = conn.prepare(&format!("SELECT 1 FROM pragma_table_info('{table}') WHERE name = '{col}'"))?.exists([])?;
            if !has {
                conn.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {col} {def}"))?;
            }
        }
        // Files of deleted videos that could not be removed yet (still open).
        conn.execute_batch("CREATE TABLE IF NOT EXISTS pending_file_delete(path TEXT PRIMARY KEY)")?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS match_snapshot (
                game_id  INTEGER PRIMARY KEY,
                ended_ms REAL NOT NULL,
                puuid    TEXT NOT NULL,
                json     TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS lp_history (
                id       INTEGER PRIMARY KEY AUTOINCREMENT,
                puuid    TEXT NOT NULL,
                queue    TEXT NOT NULL,
                game_id  INTEGER NOT NULL DEFAULT 0,
                at_ms    REAL NOT NULL,
                tier     TEXT NOT NULL,
                division TEXT NOT NULL DEFAULT '',
                lp       INTEGER NOT NULL,
                delta    INTEGER NOT NULL DEFAULT 0,
                win      INTEGER,
                champion TEXT NOT NULL DEFAULT ''
            );
            CREATE INDEX IF NOT EXISTS lp_history_puuid_queue ON lp_history(puuid, queue, at_ms);
            CREATE TABLE IF NOT EXISTS coach_peer_account (
                peer_id      TEXT PRIMARY KEY,
                peer_name    TEXT NOT NULL DEFAULT '',
                puuid        TEXT NOT NULL,
                game_name    TEXT NOT NULL DEFAULT '',
                tag_line     TEXT NOT NULL DEFAULT '',
                profile_icon INTEGER NOT NULL DEFAULT 0
            );",
        )?;
        Ok(Self { conn })
    }

    /// Loads the settings (a JSON blob under the 'app' key); defaults if
    /// missing or unreadable.
    /// A single invalid field (written by another version, say) only resets
    /// that field, never the whole settings.
    pub fn load_settings(&self) -> Settings {
        self.conn
            .query_row("SELECT value FROM setting WHERE path = 'app'", [], |r| r.get::<_, String>(0))
            .optional()
            .ok()
            .flatten()
            .and_then(|s| crate::util::lenient_json(&s))
            .unwrap_or_default()
    }

    /// Saves the settings as JSON under the 'app' key.
    pub fn save_settings(&self, s: &Settings) -> rusqlite::Result<()> {
        let json = serde_json::to_string(s).unwrap_or_default();
        self.conn.execute(
            "INSERT INTO setting(path, value) VALUES('app', ?1)
             ON CONFLICT(path) DO UPDATE SET value = excluded.value",
            params![json],
        )?;
        Ok(())
    }

    /// Adds a video to the library, with its clip link if it is a clip.
    pub fn insert_video(&self, v: &NewVideo) -> rusqlite::Result<()> {
        self.conn.execute(
            "INSERT INTO video(uuid, type, created_at, duration, file_path, size, game, start_ms) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![v.uuid, v.kind, v.created_ms, v.duration, v.path, v.size, v.game, v.start_ms],
        )?;
        if let Some((src, start, end)) = v.clip_of {
            self.conn.execute(
                "INSERT INTO video_clip(video_uuid, source_video_uuid, start_time, end_time) VALUES(?1, ?2, ?3, ?4)",
                params![v.uuid, src, start, end],
            )?;
        }
        Ok(())
    }

    /// Every video, newest first, including the recycled ones.
    pub fn list(&self) -> Vec<VideoRow> {
        let sql = "SELECT v.uuid, v.type, v.created_at, v.duration, v.file_path, v.size, v.user_provided_name, v.game,
                          f.video_uuid IS NOT NULL, r.recycled_at, v.start_ms
                   FROM video v
                   LEFT JOIN video_favorited_at f ON f.video_uuid = v.uuid
                   LEFT JOIN video_recycled_at r ON r.video_uuid = v.uuid
                   ORDER BY v.created_at DESC";
        let Ok(mut stmt) = self.conn.prepare(sql) else { return vec![] };
        let rows = stmt.query_map([], |r| {
            Ok(VideoRow {
                uuid: r.get(0)?,
                kind: r.get(1)?,
                created_ms: r.get(2)?,
                duration: r.get(3)?,
                path: r.get(4)?,
                size: r.get(5)?,
                name: r.get(6)?,
                game: r.get(7)?,
                favorite: r.get(8)?,
                recycled_ms: r.get(9)?,
                start_ms: r.get(10)?,
            })
        });
        match rows {
            Ok(it) => it.filter_map(Result::ok).collect(),
            Err(_) => vec![],
        }
    }

    /// Wall-clock start (ms) of a video, if known.
    pub fn start_of(&self, uuid: &str) -> Option<f64> {
        self.conn.query_row("SELECT start_ms FROM video WHERE uuid = ?1", params![uuid], |r| r.get::<_, Option<f64>>(0)).ok().flatten()
    }

    /// Stores game events; duplicates (same time, kind and label) are ignored.
    pub fn insert_events(&self, evs: &[GameEvent]) -> rusqlite::Result<()> {
        for e in evs {
            self.conn.execute("INSERT OR IGNORE INTO game_event(ts, kind, label) VALUES(?1, ?2, ?3)", params![e.ts, e.kind, e.label])?;
        }
        Ok(())
    }

    /// Remembers the YouTube URL a video was published to.
    pub fn set_youtube(&self, uuid: &str, url: &str) -> rusqlite::Result<()> {
        self.conn.execute("INSERT OR REPLACE INTO video_youtube(video_uuid, url) VALUES(?1, ?2)", params![uuid, url])?;
        Ok(())
    }

    /// Video uuid → YouTube URL, for every published video.
    pub fn youtube_urls(&self) -> std::collections::HashMap<String, String> {
        let Ok(mut stmt) = self.conn.prepare("SELECT video_uuid, url FROM video_youtube") else { return Default::default() };
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).map(|it| it.filter_map(Result::ok).collect()).unwrap_or_default()
    }

    /// Game events between two wall-clock times (ms, inclusive), in order.
    pub fn events_between(&self, from_ms: f64, to_ms: f64) -> Vec<GameEvent> {
        let Ok(mut stmt) = self.conn.prepare("SELECT ts, kind, label FROM game_event WHERE ts BETWEEN ?1 AND ?2 ORDER BY ts") else { return vec![] };
        stmt.query_map(params![from_ms, to_ms], |r| Ok(GameEvent { ts: r.get(0)?, kind: r.get(1)?, label: r.get(2)? }))
            .map(|it| it.filter_map(Result::ok).collect())
            .unwrap_or_default()
    }

    /// Every game event, in chronological order.
    pub fn all_events(&self) -> Vec<GameEvent> {
        let Ok(mut stmt) = self.conn.prepare("SELECT ts, kind, label FROM game_event ORDER BY ts") else { return vec![] };
        stmt.query_map([], |r| Ok(GameEvent { ts: r.get(0)?, kind: r.get(1)?, label: r.get(2)? }))
            .map(|it| it.filter_map(Result::ok).collect())
            .unwrap_or_default()
    }

    // ---------- Coach mode ----------

    /// Coaches allowed without confirmation (player side): (id, name).
    pub fn coaches_allowed(&self) -> Vec<(String, String)> {
        self.pairs("SELECT id, name FROM coach_allowed ORDER BY added_ms DESC")
    }

    /// Allows a coach to connect without asking again.
    pub fn allow_coach(&self, id: &str, name: &str) -> rusqlite::Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO coach_allowed(id, name, added_ms) VALUES(?1, ?2, ?3)",
            params![id, name, now_ms()],
        )?;
        Ok(())
    }

    /// Removes a coach from the allowed list.
    pub fn revoke_coach(&self, id: &str) -> rusqlite::Result<()> {
        self.conn.execute("DELETE FROM coach_allowed WHERE id = ?1", params![id])?;
        Ok(())
    }

    /// Removes every allowed coach.
    pub fn revoke_all_coaches(&self) -> rusqlite::Result<()> {
        self.conn.execute("DELETE FROM coach_allowed", [])?;
        Ok(())
    }

    // ------------------------------------------------------------ Annotations

    /// Annotations matching `sql_where` (a full `WHERE …` clause or empty),
    /// oldest first. Rows whose shape cannot be decoded are skipped.
    fn annotations_where(&self, sql_where: &str, p: &[&dyn rusqlite::ToSql]) -> Vec<crate::annotate::Annotation> {
        let sql = format!("SELECT id, video_uuid, t, author, author_id, created_ms, shape FROM annotation {sql_where} ORDER BY created_ms");
        let Ok(mut st) = self.conn.prepare(&sql) else { return vec![] };
        // The shape is stored as JSON. It is decoded after the query (below)
        // so that one bad row is dropped instead of failing the whole read;
        // the `Pen` here is only a placeholder until then.
        st.query_map(p, |r| {
            let shape: String = r.get(6)?;
            Ok((
                crate::annotate::Annotation {
                    id: r.get(0)?,
                    video: r.get(1)?,
                    t: r.get(2)?,
                    author: r.get(3)?,
                    author_id: r.get(4)?,
                    created_ms: r.get(5)?,
                    shape: crate::annotate::Shape::Pen { c: 0, p: vec![] },
                },
                shape,
            ))
        })
        .map(|rows| {
            rows.flatten()
                .filter_map(|(mut a, s)| {
                    a.shape = serde_json::from_str(&s).ok()?;
                    Some(a)
                })
                .collect()
        })
        .unwrap_or_default()
    }

    /// Annotations drawn on one video.
    pub fn annotations_of(&self, video: &str) -> Vec<crate::annotate::Annotation> {
        self.annotations_where("WHERE video_uuid = ?1", &[&video])
    }

    /// Every annotation in the database.
    pub fn all_annotations(&self) -> Vec<crate::annotate::Annotation> {
        self.annotations_where("", &[])
    }

    /// Videos that have at least one annotation.
    pub fn annotated_videos(&self) -> std::collections::HashSet<String> {
        let Ok(mut st) = self.conn.prepare("SELECT DISTINCT video_uuid FROM annotation") else { return Default::default() };
        st.query_map([], |r| r.get::<_, String>(0)).map(|r| r.flatten().collect()).unwrap_or_default()
    }

    /// Adds an annotation; an identifier already taken is ignored.
    pub fn add_annotation(&self, a: &crate::annotate::Annotation) -> rusqlite::Result<()> {
        let shape = serde_json::to_string(&a.shape).unwrap_or_default();
        self.conn.execute(
            "INSERT OR IGNORE INTO annotation(id, video_uuid, t, author, author_id, created_ms, shape) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![a.id, a.video, a.t, a.author, a.author_id, a.created_ms, shape],
        )?;
        Ok(())
    }

    /// Deletes an annotation whoever its author is (local user).
    pub fn delete_annotation(&self, id: &str) -> rusqlite::Result<()> {
        self.conn.execute("DELETE FROM annotation WHERE id = ?1", params![id])?;
        Ok(())
    }

    /// Deletes an annotation by this author; returns the uuid of its video.
    /// Used for requests coming from the network: a peer can only delete its own.
    pub fn delete_annotation_by(&self, id: &str, author_id: &str) -> Option<String> {
        let video: String = self
            .conn
            .query_row("SELECT video_uuid FROM annotation WHERE id = ?1 AND author_id = ?2", params![id, author_id], |r| r.get(0))
            .optional()
            .ok()??;
        self.conn.execute("DELETE FROM annotation WHERE id = ?1", params![id]).ok()?;
        Some(video)
    }

    /// Reviews finished by coaches, most recent first.
    pub fn reviews(&self) -> Vec<Review> {
        let Ok(mut st) = self
            .conn
            .prepare("SELECT video_uuid, coach_id, coach_name, done_ms, seen, homework, homework_read, homework_kept FROM coach_review ORDER BY done_ms DESC")
        else {
            return vec![];
        };
        st.query_map([], |r| {
            Ok(Review {
                video: r.get(0)?,
                coach_id: r.get(1)?,
                coach_name: r.get(2)?,
                done_ms: r.get(3)?,
                seen: r.get::<_, i64>(4)? != 0,
                homework: r.get(5)?,
                homework_read: r.get::<_, i64>(6)? != 0,
                homework_kept: r.get::<_, Option<i64>>(7)?.map(|k| k != 0),
            })
        })
        .map(|r| r.flatten().collect())
        .unwrap_or_default()
    }

    /// The coach marks (or unmarks) their review of a video as finished.
    pub fn set_review(&self, video: &str, coach_id: &str, coach_name: &str, done: bool) -> rusqlite::Result<()> {
        if done {
            self.conn.execute(
                "INSERT OR REPLACE INTO coach_review(video_uuid, coach_id, coach_name, done_ms, seen) VALUES(?1, ?2, ?3, ?4, 0)",
                params![video, coach_id, coach_name, now_ms()],
            )?;
        } else {
            self.conn.execute("DELETE FROM coach_review WHERE video_uuid = ?1 AND coach_id = ?2", params![video, coach_id])?;
        }
        Ok(())
    }

    /// Homework left by the coach with their review (empty = none).
    /// Changing it resets the player's "read" tick.
    pub fn set_homework(&self, video: &str, coach_id: &str, homework: &str) -> rusqlite::Result<()> {
        self.conn.execute(
            "UPDATE coach_review SET homework = ?3, homework_read = 0 WHERE video_uuid = ?1 AND coach_id = ?2",
            params![video, coach_id, homework],
        )?;
        Ok(())
    }

    /// The player ticks "read" on a homework.
    pub fn set_homework_read(&self, video: &str, coach_id: &str, read: bool) -> rusqlite::Result<()> {
        self.conn.execute(
            "UPDATE coach_review SET homework_read = ?3 WHERE video_uuid = ?1 AND coach_id = ?2",
            params![video, coach_id, read as i64],
        )?;
        Ok(())
    }

    /// The coach says whether the homework was kept (None = not judged yet).
    pub fn set_homework_kept(&self, video: &str, coach_id: &str, kept: Option<bool>) -> rusqlite::Result<()> {
        self.conn.execute(
            "UPDATE coach_review SET homework_kept = ?3 WHERE video_uuid = ?1 AND coach_id = ?2",
            params![video, coach_id, kept.map(|k| k as i64)],
        )?;
        Ok(())
    }

    // ------------------------------------------------------------ Notes

    /// Notes matching `sql_where` (a full `WHERE …` clause or empty), by
    /// position in the video. Rows with an unknown kind are skipped.
    fn notes_where(&self, sql_where: &str, p: &[&dyn rusqlite::ToSql]) -> Vec<crate::notes::Note> {
        let sql = format!("SELECT id, video_uuid, t, author, author_id, kind, tag, text, created_ms FROM note {sql_where} ORDER BY t");
        let Ok(mut st) = self.conn.prepare(&sql) else { return vec![] };
        st.query_map(p, |r| {
        // Same two-step decoding as for annotations: the kind is a serde
        // string, resolved after the query.
            let kind: String = r.get(5)?;
            Ok((
                crate::notes::Note {
                    id: r.get(0)?,
                    video: r.get(1)?,
                    t: r.get(2)?,
                    author: r.get(3)?,
                    author_id: r.get(4)?,
                    kind: crate::notes::NoteKind::Note,
                    tag: r.get(6)?,
                    text: r.get(7)?,
                    created_ms: r.get(8)?,
                },
                kind,
            ))
        })
        .map(|rows| {
            rows.flatten()
                .filter_map(|(mut n, k)| {
                    n.kind = serde_json::from_value(serde_json::Value::String(k)).ok()?;
                    Some(n)
                })
                .collect()
        })
        .unwrap_or_default()
    }

    /// Notes written on one video.
    pub fn notes_of(&self, video: &str) -> Vec<crate::notes::Note> {
        self.notes_where("WHERE video_uuid = ?1", &[&video])
    }

    /// Every note in the database.
    pub fn all_notes(&self) -> Vec<crate::notes::Note> {
        self.notes_where("", &[])
    }

    /// Number of notes by one author on a video (per-coach cap).
    pub fn note_count(&self, video: &str, author_id: &str) -> usize {
        self.conn
            .query_row("SELECT COUNT(*) FROM note WHERE video_uuid = ?1 AND author_id = ?2", params![video, author_id], |r| r.get::<_, i64>(0))
            .unwrap_or(0) as usize
    }

    /// Adds or replaces a note (same identifier and same author).
    pub fn upsert_note(&self, n: &crate::notes::Note) -> rusqlite::Result<()> {
        let kind = serde_json::to_value(n.kind).ok().and_then(|v| v.as_str().map(String::from)).unwrap_or_default();
        let owner: Option<String> = self.conn.query_row("SELECT author_id FROM note WHERE id = ?1", params![n.id], |r| r.get(0)).optional()?;
        if owner.is_some_and(|o| o != n.author_id) {
            return Ok(()); // identifier belongs to another author: ignored
        }
        self.conn.execute(
            "INSERT OR REPLACE INTO note(id, video_uuid, t, author, author_id, kind, tag, text, created_ms) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![n.id, n.video, n.t, n.author, n.author_id, kind, n.tag, n.text, n.created_ms],
        )?;
        Ok(())
    }

    /// Deletes a note by this author; returns the uuid of its video.
    pub fn delete_note_by(&self, id: &str, author_id: &str) -> Option<String> {
        let video: String = self
            .conn
            .query_row("SELECT video_uuid FROM note WHERE id = ?1 AND author_id = ?2", params![id, author_id], |r| r.get(0))
            .optional()
            .ok()??;
        self.conn.execute("DELETE FROM note WHERE id = ?1", params![id]).ok()?;
        Some(video)
    }

    // ------------------------------------------------------------ Review requests

    /// Open review requests (not closed by a coach's review), newest first.
    pub fn review_requests(&self) -> Vec<crate::notes::ReviewRequest> {
        let Ok(mut st) = self.conn.prepare("SELECT video_uuid, question, created_ms, to_ids FROM review_request WHERE closed_by IS NULL ORDER BY created_ms DESC") else {
            return vec![];
        };
        st.query_map([], |r| {
            let to: String = r.get(3)?;
            Ok(crate::notes::ReviewRequest {
                video: r.get(0)?,
                question: r.get(1)?,
                created_ms: r.get(2)?,
                to: to.split(',').filter(|s| !s.is_empty()).map(str::to_string).collect(),
            })
        })
            .map(|r| r.flatten().collect())
            .unwrap_or_default()
    }

    /// Asks coaches to review a video. `to`: recipient coaches, empty = all.
    pub fn set_review_request(&self, video: &str, question: &str, to: &[String]) -> rusqlite::Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO review_request(video_uuid, question, created_ms, to_ids) VALUES(?1, ?2, ?3, ?4)",
            params![video, question, now_ms(), to.join(",")],
        )?;
        Ok(())
    }

    /// The player withdraws the request: it is deleted for good.
    pub fn close_review_request(&self, video: &str) -> rusqlite::Result<()> {
        self.conn.execute("DELETE FROM review_request WHERE video_uuid = ?1", params![video])?;
        Ok(())
    }

    /// Review finished by a coach: the request is closed in their name (kept,
    /// so it can be reopened if they undo their review).
    pub fn close_review_request_by(&self, video: &str, coach_id: &str) -> rusqlite::Result<()> {
        self.conn.execute(
            "UPDATE review_request SET closed_by = ?2 WHERE video_uuid = ?1 AND closed_by IS NULL",
            params![video, coach_id],
        )?;
        Ok(())
    }

    /// The coach who had closed the request undoes their review: it is reopened.
    pub fn reopen_review_request_by(&self, video: &str, coach_id: &str) -> rusqlite::Result<()> {
        self.conn.execute("UPDATE review_request SET closed_by = NULL WHERE video_uuid = ?1 AND closed_by = ?2", params![video, coach_id])?;
        Ok(())
    }

    // ------------------------------------------------------------ Slimmed videos

    /// Slimmed videos (re-encoded to a lighter file, see `slim.rs`).
    pub fn slim_videos(&self) -> std::collections::HashSet<String> {
        let Ok(mut st) = self.conn.prepare("SELECT uuid FROM video WHERE slim = 1") else { return Default::default() };
        st.query_map([], |r| r.get::<_, String>(0)).map(|r| r.flatten().collect()).unwrap_or_default()
    }

    /// Replaces a video's file with its slimmed version (same duration).
    /// Returns the number of rows changed: 0 if the video was deleted in the meantime.
    pub fn set_slim(&self, uuid: &str, path: &str, size: i64) -> rusqlite::Result<usize> {
        self.conn.execute("UPDATE video SET slim = 1, file_path = ?2, size = ?3 WHERE uuid = ?1", params![uuid, path, size])
    }

    /// The player opened the video: its reviews are no longer "new".
    pub fn mark_reviews_seen(&self, video: &str) -> rusqlite::Result<usize> {
        self.conn.execute("UPDATE coach_review SET seen = 1 WHERE video_uuid = ?1 AND seen = 0", params![video])
    }

    /// Players already followed (coach side), in stable order: (id, name).
    /// The name is the coach's alias when one was set.
    pub fn coach_peers(&self) -> Vec<(String, String)> {
        self.pairs(
            "SELECT p.id, COALESCE(a.alias, p.name) FROM coach_peer p LEFT JOIN coach_peer_alias a ON a.id = p.id ORDER BY p.last_ms DESC, p.rowid DESC",
        )
    }

    /// Records a player the coach connected to (or refreshes their display
    /// name without changing their position in the list).
    pub fn remember_peer(&self, id: &str, name: &str) -> rusqlite::Result<()> {
        self.conn.execute(
            "INSERT INTO coach_peer(id, name, last_ms) VALUES(?1, ?2, ?3) ON CONFLICT(id) DO UPDATE SET name = excluded.name",
            params![id, name, now_ms()],
        )?;
        Ok(())
    }

    /// Name chosen by the coach for this player; empty = name given by the player.
    /// Kept in its own table so reconnecting (`remember_peer`) does not erase it.
    pub fn rename_peer(&self, id: &str, alias: &str) -> rusqlite::Result<()> {
        let alias = alias.trim();
        if alias.is_empty() {
            self.conn.execute("DELETE FROM coach_peer_alias WHERE id = ?1", params![id])?;
        } else {
            self.conn.execute("INSERT OR REPLACE INTO coach_peer_alias(id, alias) VALUES(?1, ?2)", params![id, alias])?;
        }
        Ok(())
    }

    /// Forgets a followed player and its alias.
    pub fn forget_peer(&self, id: &str) -> rusqlite::Result<()> {
        self.conn.execute("DELETE FROM coach_peer_alias WHERE id = ?1", params![id])?;
        self.conn.execute("DELETE FROM coach_peer WHERE id = ?1", params![id])?;
        Ok(())
    }

    /// Runs a two-text-column query into a list of pairs.
    fn pairs(&self, sql: &str) -> Vec<(String, String)> {
        let Ok(mut stmt) = self.conn.prepare(sql) else { return vec![] };
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).map(|it| it.filter_map(Result::ok).collect()).unwrap_or_default()
    }

    /// Saves a full League match JSON snapshot (for viewing the 10-player
    /// scoreboard directly from a recording, even when the client is closed).
    pub fn save_match_snapshot(&self, game_id: i64, ended_ms: f64, puuid: &str, json: &str) -> rusqlite::Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO match_snapshot(game_id, ended_ms, puuid, json) VALUES(?1, ?2, ?3, ?4)",
            params![game_id, ended_ms, puuid, json],
        )?;
        Ok(())
    }

    /// Lightweight index of saved match snapshots `(ended_ms, game_id)`.
    pub fn match_snapshot_index(&self) -> Vec<(f64, i64)> {
        let Ok(mut st) = self.conn.prepare("SELECT ended_ms, game_id FROM match_snapshot") else { return vec![] };
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .map(|it| it.filter_map(Result::ok).collect())
            .unwrap_or_default()
    }

    /// Loads the saved match snapshot `(puuid, json)` matching `game_id`.
    pub fn match_snapshot(&self, game_id: i64) -> Option<(String, String)> {
        self.conn
            .query_row("SELECT puuid, json FROM match_snapshot WHERE game_id = ?1", params![game_id], |r| Ok((r.get(0)?, r.get(1)?)))
            .ok()
    }

    /// Most recent LP entry recorded for `(puuid, queue)`.
    pub fn last_lp(&self, puuid: &str, queue: &str) -> Option<LpEntry> {
        self.conn
            .query_row(
                "SELECT puuid, queue, game_id, at_ms, tier, division, lp, delta, win, champion
                 FROM lp_history WHERE puuid = ?1 AND queue = ?2
                 ORDER BY at_ms DESC, id DESC LIMIT 1",
                params![puuid, queue],
                |r| {
                    let w: Option<i64> = r.get(8)?;
                    Ok(LpEntry {
                        puuid: r.get(0)?,
                        queue: r.get(1)?,
                        game_id: r.get(2)?,
                        at_ms: r.get(3)?,
                        tier: r.get(4)?,
                        division: r.get(5)?,
                        lp: r.get(6)?,
                        delta: r.get(7)?,
                        win: w.map(|v| v != 0),
                        champion: r.get(9)?,
                    })
                },
            )
            .ok()
    }

    /// True if an LP entry already exists for `(puuid, queue, game_id)`.
    pub fn has_lp_game(&self, puuid: &str, queue: &str, game_id: i64) -> bool {
        if game_id <= 0 {
            return false;
        }
        self.conn
            .query_row(
                "SELECT 1 FROM lp_history WHERE puuid = ?1 AND queue = ?2 AND game_id = ?3 LIMIT 1",
                params![puuid, queue, game_id],
                |_| Ok(()),
            )
            .is_ok()
    }

    /// Appends one LP history entry.
    pub fn save_lp_entry(&self, e: &LpEntry) -> rusqlite::Result<()> {
        let win: Option<i64> = e.win.map(|b| if b { 1 } else { 0 });
        self.conn.execute(
            "INSERT INTO lp_history(puuid, queue, game_id, at_ms, tier, division, lp, delta, win, champion)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![e.puuid, e.queue, e.game_id, e.at_ms, e.tier, e.division, e.lp, e.delta, win, e.champion],
        )?;
        Ok(())
    }

    /// LP entries for `(puuid, queue)` since `since_ms` (inclusive), oldest first.
    pub fn lp_entries(&self, puuid: &str, queue: &str, since_ms: f64) -> Vec<LpEntry> {
        let Ok(mut st) = self.conn.prepare(
            "SELECT puuid, queue, game_id, at_ms, tier, division, lp, delta, win, champion
             FROM lp_history WHERE puuid = ?1 AND queue = ?2 AND at_ms >= ?3
             ORDER BY at_ms ASC, id ASC",
        ) else {
            return vec![];
        };
        st.query_map(params![puuid, queue, since_ms], |r| {
            let w: Option<i64> = r.get(8)?;
            Ok(LpEntry {
                puuid: r.get(0)?,
                queue: r.get(1)?,
                game_id: r.get(2)?,
                at_ms: r.get(3)?,
                tier: r.get(4)?,
                division: r.get(5)?,
                lp: r.get(6)?,
                delta: r.get(7)?,
                win: w.map(|v| v != 0),
                champion: r.get(9)?,
            })
        })
        .map(|it| it.filter_map(Result::ok).collect())
        .unwrap_or_default()
    }

    /// Map of `game_id -> (delta, tier, division, lp)` for all recorded ranked games of `puuid`.
    pub fn lp_deltas_by_game(&self, puuid: &str) -> std::collections::HashMap<i64, (i32, String, String, i32)> {
        let Ok(mut st) = self.conn.prepare(
            "SELECT game_id, delta, tier, division, lp FROM lp_history WHERE puuid = ?1 AND game_id > 0",
        ) else {
            return std::collections::HashMap::new();
        };
        st.query_map(params![puuid], |r| Ok((r.get::<_, i64>(0)?, (r.get::<_, i32>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?, r.get::<_, i32>(4)?))))
            .map(|it| it.filter_map(Result::ok).collect())
            .unwrap_or_default()
    }

    /// Merges LP history entries received from a connected Lookout peer,
    /// deduplicating by `(puuid, queue, game_id)` or close baseline timestamps.
    pub fn merge_lp_entries(&self, entries: &[LpEntry]) {
        for e in entries {
            if e.puuid.is_empty() || e.queue.is_empty() || !e.at_ms.is_finite() {
                continue;
            }
            if e.game_id > 0 {
                if self.has_lp_game(&e.puuid, &e.queue, e.game_id) {
                    continue;
                }
            } else {
                let exists: bool = self
                    .conn
                    .query_row(
                        "SELECT 1 FROM lp_history
                         WHERE puuid = ?1 AND queue = ?2 AND game_id = 0
                           AND ABS(at_ms - ?3) < 15000.0 AND lp = ?4 AND delta = ?5
                         LIMIT 1",
                        params![e.puuid, e.queue, e.at_ms, e.lp, e.delta],
                        |_| Ok(()),
                    )
                    .is_ok();
                if exists {
                    continue;
                }
            }
            let _ = self.save_lp_entry(e);
        }
    }

    /// Links any previously recorded `game_id = 0` LP deltas (`delta != 0`) to
    /// matching games in `ranked_games` once match history catches up (e.g.
    /// background pinned-player snapshots or EndOfGame race where ranked LP
    /// updated a few seconds before match history indexed the game).
    pub fn link_unmatched_lp(
        &self,
        puuid: &str,
        ranked_games: &[(i64, i64, f64, Option<bool>, String)],
    ) -> bool {
        if puuid.is_empty() || ranked_games.is_empty() {
            return false;
        }
        let Ok(mut st) = self.conn.prepare(
            "SELECT id, queue, at_ms, delta FROM lp_history
             WHERE puuid = ?1 AND game_id = 0 AND delta != 0
             ORDER BY at_ms DESC LIMIT 20",
        ) else {
            return false;
        };
        let rows: Vec<(i64, String, f64, i32)> = st
            .query_map(params![puuid], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .map(|it| it.filter_map(Result::ok).collect())
            .unwrap_or_default();
        let mut changed = false;
        for (row_id, queue, at_ms, delta) in rows {
            let queue_id = if queue == "RANKED_FLEX_SR" { 440 } else { 420 };
            let want_win = delta > 0;
            // Pick the closest unlinked game in the same queue whose outcome
            // matches the sign of `delta` (within 6 hours).
            let best = ranked_games
                .iter()
                .filter(|g| g.1 == queue_id && g.0 > 0 && !self.has_lp_game(puuid, &queue, g.0))
                .filter(|g| g.3 == Some(want_win) && (at_ms - g.2).abs() <= 6.0 * 3_600_000.0)
                .min_by(|a, b| (at_ms - a.2).abs().total_cmp(&(at_ms - b.2).abs()));
            if let Some((gid, _, ended_ms, win, champ)) = best {
                let w: Option<i64> = win.map(|b| if b { 1 } else { 0 });
                if self
                    .conn
                    .execute(
                        "UPDATE lp_history SET game_id = ?1, at_ms = ?2, win = ?3, champion = ?4 WHERE id = ?5",
                        params![gid, ended_ms, w, champ, row_id],
                    )
                    .is_ok()
                {
                    changed = true;
                }
            }
        }
        changed
    }

    /// Snapshots `ranked` Solo/Duo and Flex LP for `puuid` and records exact
    /// per-game deltas (handling promotions/demotions via `rank_score`).
    /// Returns `true` if at least one new or linked entry was saved.
    pub fn record_lp_snapshot(
        &self,
        puuid: &str,
        ranked: &crate::lcu::history::Ranked,
        ranked_games: &[(i64, i64, f64, Option<bool>, String)],
    ) -> bool {
        if puuid.is_empty() {
            return false;
        }
        let now = now_ms();
        let mut changed = self.link_unmatched_lp(puuid, ranked_games);
        for (queue, queue_id, q) in [
            ("RANKED_SOLO_5x5", 420_i64, ranked.solo()),
            ("RANKED_FLEX_SR", 440_i64, ranked.flex()),
        ] {
            let Some(new_score) = rank_score(&q.tier, &q.division, q.lp as i32) else { continue };
            let prev = self.last_lp(puuid, queue);
            match prev {
                None => {
                    let entry = LpEntry {
                        puuid: puuid.to_string(),
                        queue: queue.to_string(),
                        game_id: 0,
                        at_ms: now,
                        tier: q.tier.clone(),
                        division: q.division.clone(),
                        lp: q.lp as i32,
                        delta: 0,
                        win: None,
                        champion: String::new(),
                    };
                    if self.save_lp_entry(&entry).is_ok() {
                        changed = true;
                    }
                }
                Some(prev_e) => {
                    let Some(prev_score) = rank_score(&prev_e.tier, &prev_e.division, prev_e.lp) else {
                        continue;
                    };
                    let delta = new_score - prev_score;
                    let want_win = if delta > 0 { Some(true) } else { Some(false) };
                    let fresh_game = ranked_games
                        .iter()
                        .filter(|g| g.1 == queue_id && g.0 > 0 && !self.has_lp_game(puuid, queue, g.0))
                        .find(|g| g.3 == want_win && (now - g.2).abs() <= 6.0 * 3_600_000.0);
                    if delta != 0 {
                        let (game_id, at_ms, win, champion) = match fresh_game {
                            Some((gid, _, ended_ms, w, champ)) => (*gid, *ended_ms, *w, champ.clone()),
                            None => (0, now, None, String::new()),
                        };
                        let entry = LpEntry {
                            puuid: puuid.to_string(),
                            queue: queue.to_string(),
                            game_id,
                            at_ms,
                            tier: q.tier.clone(),
                            division: q.division.clone(),
                            lp: q.lp as i32,
                            delta,
                            win,
                            champion,
                        };
                        if self.save_lp_entry(&entry).is_ok() {
                            changed = true;
                        }
                    } else if let Some((gid, _, ended_ms, Some(false), champ)) = fresh_game {
                        if q.lp == 0 && (now - ended_ms).abs() < 10.0 * 60_000.0 {
                            let entry = LpEntry {
                                puuid: puuid.to_string(),
                                queue: queue.to_string(),
                                game_id: *gid,
                                at_ms: *ended_ms,
                                tier: q.tier.clone(),
                                division: q.division.clone(),
                                lp: 0,
                                delta: 0,
                                win: Some(false),
                                champion: champ.clone(),
                            };
                            if self.save_lp_entry(&entry).is_ok() {
                                changed = true;
                            }
                        }
                    }
                }
            }
        }
        changed
    }

    /// Saves or updates the League account linked to a connected Lookout peer.
    pub fn save_peer_account(&self, row: &PeerAccountRow) -> rusqlite::Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO coach_peer_account(peer_id, peer_name, puuid, game_name, tag_line, profile_icon)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
            params![row.peer_id, row.peer_name, row.puuid, row.game_name, row.tag_line, row.profile_icon],
        )?;
        Ok(())
    }

    /// Lists League accounts known for connected Lookout peers.
    pub fn peer_accounts(&self) -> Vec<PeerAccountRow> {
        let Ok(mut st) = self.conn.prepare(
            "SELECT peer_id, peer_name, puuid, game_name, tag_line, profile_icon
             FROM coach_peer_account ORDER BY LOWER(game_name), LOWER(peer_name)",
        ) else {
            return vec![];
        };
        st.query_map([], |r| {
            Ok(PeerAccountRow {
                peer_id: r.get(0)?,
                peer_name: r.get(1)?,
                puuid: r.get(2)?,
                game_name: r.get(3)?,
                tag_line: r.get(4)?,
                profile_icon: r.get(5)?,
            })
        })
        .map(|it| it.filter_map(Result::ok).collect())
        .unwrap_or_default()
    }

    /// Sets the user's title for a video; empty goes back to the file name.
    pub fn rename(&self, uuid: &str, name: &str) -> rusqlite::Result<()> {
        let name = name.trim();
        let value: Option<&str> = if name.is_empty() { None } else { Some(name) };
        self.conn.execute("UPDATE video SET user_provided_name = ?1 WHERE uuid = ?2", params![value, uuid])?;
        Ok(())
    }

    /// Adds or removes a video from the favorites.
    pub fn set_favorite(&self, uuid: &str, fav: bool) -> rusqlite::Result<()> {
        if fav {
            self.conn.execute(
                "INSERT OR REPLACE INTO video_favorited_at(video_uuid, favorited_at) VALUES(?1, ?2)",
                params![uuid, now_ms()],
            )?;
        } else {
            self.conn.execute("DELETE FROM video_favorited_at WHERE video_uuid = ?1", params![uuid])?;
        }
        Ok(())
    }

    /// Moves a video to "Recently deleted", or restores it.
    pub fn set_recycled(&self, uuid: &str, recycled: bool) -> rusqlite::Result<()> {
        if recycled {
            self.conn.execute(
                "INSERT OR REPLACE INTO video_recycled_at(video_uuid, recycled_at) VALUES(?1, ?2)",
                params![uuid, now_ms()],
            )?;
        } else {
            self.conn.execute("DELETE FROM video_recycled_at WHERE video_uuid = ?1", params![uuid])?;
        }
        Ok(())
    }

    /// Deletes the file, the thumbnail and the row. `auto`: deleted by the
    /// automatic cleanup, which is recorded in `video_auto_deleted`.
    pub fn delete_forever(&self, v: &VideoRow, auto: bool) -> rusqlite::Result<()> {
        // A file still open (being played, slimmed, sent to a coach) cannot be
        // removed on Windows: it is remembered and removed by a later cleanup.
        if let Err(e) = std::fs::remove_file(&v.path) {
            if e.kind() != std::io::ErrorKind::NotFound {
                let _ = self.conn.execute("INSERT OR IGNORE INTO pending_file_delete(path) VALUES(?1)", params![v.path]);
            }
        }
        let _ = std::fs::remove_file(crate::paths::get().thumbs.join(format!("{}.jpg", v.uuid)));
        if auto {
            self.conn.execute(
                "INSERT INTO video_auto_deleted(video_uuid, file_path, deleted_at) VALUES(?1, ?2, ?3)",
                params![v.uuid, v.path, now_ms()],
            )?;
        }
        // These tables have no foreign key to `video`: clean them by hand.
        self.conn.execute("DELETE FROM annotation WHERE video_uuid = ?1", params![v.uuid])?;
        self.conn.execute("DELETE FROM coach_review WHERE video_uuid = ?1", params![v.uuid])?;
        self.conn.execute("DELETE FROM note WHERE video_uuid = ?1", params![v.uuid])?;
        self.conn.execute("DELETE FROM review_request WHERE video_uuid = ?1", params![v.uuid])?;
        self.conn.execute("DELETE FROM video_goal WHERE video_uuid = ?1", params![v.uuid])?;
        // Table created by the slimming module; absent until it has run once.
        let _ = self.conn.execute("DELETE FROM slim_job WHERE uuid = ?1", params![v.uuid]);
        self.conn.execute("DELETE FROM video WHERE uuid = ?1", params![v.uuid])?;
        Ok(())
    }

    /// Removes the files left behind by `delete_forever`. A path used again by
    /// a video of the library is forgotten, not deleted.
    pub fn purge_pending_files(&self) {
        let paths: Vec<String> = self
            .conn
            .prepare("SELECT path FROM pending_file_delete")
            .and_then(|mut q| q.query_map([], |r| r.get(0))?.collect())
            .unwrap_or_default();
        for p in paths {
            let used = self.conn.query_row("SELECT 1 FROM video WHERE file_path = ?1", params![p], |_| Ok(())).optional().ok().flatten().is_some();
            let gone = used || match std::fs::remove_file(&p) {
                Ok(()) => true,
                Err(e) => e.kind() == std::io::ErrorKind::NotFound,
            };
            if gone {
                let _ = self.conn.execute("DELETE FROM pending_file_delete WHERE path = ?1", params![p]);
            }
        }
    }

    /// Automatic deletion. Favorites are never deleted.
    /// Order: expired trash, videos that are too old, then the oldest ones
    /// until the library is back under the storage limit.
    /// Returns the number of videos deleted.
    pub fn auto_delete(&self, s: &Settings) -> usize {
        self.purge_pending_files();
        let rows = self.list();
        let now = now_ms();
        let day = 86_400_000.0;
        let mut doomed: Vec<&VideoRow> = Vec::new();
        // The trash is purged even when automatic deletion is off.
        if s.purge_trash_days > 0 {
            doomed.extend(rows.iter().filter(|v| v.recycled_ms.is_some_and(|t| t < now - s.purge_trash_days as f64 * day)));
        }
        if s.auto_delete {
            if s.max_age_days > 0 {
                for v in &rows {
                    if !v.favorite && v.created_ms < now - s.max_age_days as f64 * day && !doomed.iter().any(|d| d.uuid == v.uuid) {
                        doomed.push(v);
                    }
                }
            }
        // Storage limit in bytes (decimal GB, at least 1).
            let limit = (s.max_storage_gb.max(1.0) as f64 * 1e9) as i64;
            let mut total: i64 =
                rows.iter().filter(|v| !doomed.iter().any(|d| d.uuid == v.uuid)).map(|v| v.size).sum();
            if total > limit {
                // The newest video is never a candidate: when the favorites alone
                // exceed the limit, the recording just saved would be deleted.
                let newest = rows.iter().filter(|v| !v.recycled()).max_by(|a, b| a.created_ms.total_cmp(&b.created_ms)).map(|v| v.uuid.as_str());
                // Trash first, then the oldest.
                let mut candidates: Vec<&VideoRow> = rows
                    .iter()
                    .filter(|v| !v.favorite && Some(v.uuid.as_str()) != newest && !doomed.iter().any(|d| d.uuid == v.uuid))
                    .collect();
                candidates.sort_by(|a, b| {
                    b.recycled().cmp(&a.recycled()).then(a.created_ms.partial_cmp(&b.created_ms).unwrap())
                });
                for v in candidates {
                    if total <= limit {
                        break;
                    }
                    total -= v.size;
                    doomed.push(v);
                }
            }
        }
        let n = doomed.len();
        for v in doomed {
            let _ = self.delete_forever(v, true);
        }
        n
    }

    // ------------------------------------------------------------ Notices

    /// Contacts linked through Coach mode: followed players and accepted coaches (identity, name).
    pub fn contacts(&self) -> Vec<(String, String)> {
        let mut out = self.coach_peers();
        for (id, name) in self.coaches_allowed() {
            if !out.iter().any(|(i, _)| *i == id) {
                out.push((id, name));
            }
        }
        out
    }

    /// Queues a notice for sending (`message` table, inherited from the old
    /// chat); `false` if it was already there (same identifier).
    pub fn queue_notice(&self, n: &OutNotice) -> rusqlite::Result<bool> {
        let k = self.conn.execute(
            "INSERT OR IGNORE INTO message(id, peer, outgoing, text, created_ms, delivered, read) VALUES(?1, ?2, 1, ?3, ?4, 0, 1)",
            params![n.id, n.peer, n.body, n.created_ms],
        )?;
        Ok(k > 0)
    }

    /// Notices not delivered yet. Old chat messages (free text, not JSON) are
    /// not sent again: only bodies starting with `{` are picked up.
    pub fn pending_notices(&self) -> Vec<OutNotice> {
        let sql = "SELECT id, peer, text, created_ms FROM message WHERE outgoing = 1 AND delivered = 0 AND text LIKE '{%' ORDER BY created_ms, rowid";
        let Ok(mut st) = self.conn.prepare(sql) else { return vec![] };
        st.query_map([], |r| Ok(OutNotice { id: r.get(0)?, peer: r.get(1)?, body: r.get(2)?, created_ms: r.get(3)? }))
            .map(|r| r.flatten().collect())
            .unwrap_or_default()
    }

    /// Marks notices as delivered so they are not sent again.
    pub fn mark_delivered(&self, ids: &[String]) -> rusqlite::Result<()> {
        for id in ids {
            self.conn.execute("UPDATE message SET delivered = 1 WHERE id = ?1 AND outgoing = 1", params![id])?;
        }
        Ok(())
    }
}

/// A notice to deliver to a coach or a player (see `remote::notice`).
#[derive(Clone, Debug, PartialEq)]
pub struct OutNotice {
    /// Unique identifier (deduplication on both sides).
    pub id: String,
    /// Identity of the recipient.
    pub peer: String,
    /// The notice, as JSON.
    pub body: String,
    /// When it was queued, in ms since the Unix epoch.
    pub created_ms: f64,
}

#[cfg(test)]
mod peer_tests {
    use super::*;

    #[test]
    fn notices_wait_until_delivered() {
        let path = std::env::temp_dir().join(format!("cl-db-notice-{}.sqlite3", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let db = Db::open(&path).unwrap();
        let n = |id: &str| OutNotice { id: id.into(), peer: "coach".into(), body: r#"{"t":"review"}"#.into(), created_ms: 1.0 };
        assert!(db.queue_notice(&n("a")).unwrap());
        assert!(!db.queue_notice(&n("a")).unwrap(), "duplicate ignored");
        // Old chat message, never delivered: it is not sent again.
        // ('Salut' is just sample free text, i.e. not JSON.)
        db.conn.execute("INSERT INTO message(id, peer, outgoing, text, created_ms) VALUES('old', 'coach', 1, 'Salut', 0)", []).unwrap();
        assert_eq!(db.pending_notices().iter().map(|x| x.id.as_str()).collect::<Vec<_>>(), ["a"]);
        db.mark_delivered(&["a".into()]).unwrap();
        assert!(db.pending_notices().is_empty());
        drop(db);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn renamed_peer_keeps_its_alias_after_reconnecting() {
        let path = std::env::temp_dir().join(format!("cl-db-{}.sqlite3", std::process::id()));
        let db = Db::open(&path).unwrap();
        db.remember_peer("p1", "Pseudo").unwrap();
        db.rename_peer("p1", "  Max (top)  ").unwrap();
        db.remember_peer("p1", "Pseudo2").unwrap(); // reconnection: the player changed their name
        assert_eq!(db.coach_peers(), vec![("p1".to_string(), "Max (top)".to_string())]);
        db.rename_peer("p1", "").unwrap();
        assert_eq!(db.coach_peers(), vec![("p1".to_string(), "Pseudo2".to_string())]);
        db.rename_peer("p1", "X").unwrap();
        db.forget_peer("p1").unwrap();
        db.remember_peer("p1", "Pseudo").unwrap();
        assert_eq!(db.coach_peers()[0].1, "Pseudo");
        drop(db);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn reconnecting_peer_keeps_its_position() {
        let path = std::env::temp_dir().join(format!("cl-db-order-{}.sqlite3", std::process::id()));
        let db = Db::open(&path).unwrap();
        db.remember_peer("p1", "First").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(5));
        db.remember_peer("p2", "Second").unwrap();
        let before: Vec<String> = db.coach_peers().into_iter().map(|(id, _)| id).collect();
        std::thread::sleep(std::time::Duration::from_millis(5));
        // Clicking / reconnecting to p1 must not move it above p2.
        db.remember_peer("p1", "First (updated)").unwrap();
        let after: Vec<String> = db.coach_peers().into_iter().map(|(id, _)| id).collect();
        assert_eq!(before, after);
        drop(db);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn match_snapshot_round_trip() {
        let path = std::env::temp_dir().join(format!("cl-db-match-{}.sqlite3", std::process::id()));
        let db = Db::open(&path).unwrap();
        db.save_match_snapshot(12345, 9_000_000.0, "puuid-me", r#"{"gameId":12345}"#).unwrap();
        assert_eq!(db.match_snapshot_index(), vec![(9_000_000.0, 12345)]);
        assert_eq!(db.match_snapshot(12345), Some(("puuid-me".into(), r#"{"gameId":12345}"#.into())));
        drop(db);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn review_request_reopens_when_the_closing_coach_undoes() {
        let path = std::env::temp_dir().join(format!("cl-db-rr-{}.sqlite3", std::process::id()));
        let db = Db::open(&path).unwrap();
        db.set_review_request("v", "Why?", &[]).unwrap();
        db.close_review_request_by("v", "c1").unwrap();
        assert!(db.review_requests().is_empty());
        db.reopen_review_request_by("v", "c2").unwrap(); // another coach: no effect
        assert!(db.review_requests().is_empty());
        db.reopen_review_request_by("v", "c1").unwrap();
        assert_eq!(db.review_requests().len(), 1);
        db.close_review_request("v").unwrap(); // withdrawn by the player: final
        db.reopen_review_request_by("v", "c1").unwrap();
        assert!(db.review_requests().is_empty());
        drop(db);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn lp_history_round_trip_and_rank_score() {
        // Promotion across tier boundary: Silver I 88 LP -> Gold IV 12 LP = +24 LP.
        let before = rank_score("SILVER", "I", 88).unwrap();
        let after = rank_score("GOLD", "IV", 12).unwrap();
        assert_eq!(after - before, 24);
        assert_eq!(rank_score("UNRANKED", "", 0), None);
        assert_eq!(rank_score("MASTER", "", 150).unwrap() - rank_score("DIAMOND", "I", 95).unwrap(), 155);

        let path = std::env::temp_dir().join(format!("cl-db-lp-{}.sqlite3", std::process::id()));
        let db = Db::open(&path).unwrap();
        let e1 = LpEntry {
            puuid: "me".into(),
            queue: "RANKED_SOLO_5x5".into(),
            game_id: 0,
            at_ms: 1_000.0,
            tier: "SILVER".into(),
            division: "I".into(),
            lp: 88,
            delta: 0,
            win: None,
            champion: String::new(),
        };
        let e2 = LpEntry {
            puuid: "me".into(),
            queue: "RANKED_SOLO_5x5".into(),
            game_id: 999,
            at_ms: 2_000.0,
            tier: "GOLD".into(),
            division: "IV".into(),
            lp: 12,
            delta: 24,
            win: Some(true),
            champion: "Jinx".into(),
        };
        db.save_lp_entry(&e1).unwrap();
        db.save_lp_entry(&e2).unwrap();
        assert_eq!(db.last_lp("me", "RANKED_SOLO_5x5"), Some(e2.clone()));
        assert!(db.has_lp_game("me", "RANKED_SOLO_5x5", 999));
        assert!(!db.has_lp_game("me", "RANKED_SOLO_5x5", 1000));
        assert_eq!(db.lp_entries("me", "RANKED_SOLO_5x5", 0.0), vec![e1, e2]);
        assert_eq!(db.lp_deltas_by_game("me").get(&999).map(|x| x.0), Some(24));

        // Unlinked delta (game_id == 0) is back-linked when the match later appears.
        let e3 = LpEntry {
            puuid: "me".into(),
            queue: "RANKED_SOLO_5x5".into(),
            game_id: 0,
            at_ms: 5_000.0,
            tier: "GOLD".into(),
            division: "IV".into(),
            lp: 0,
            delta: -12,
            win: None,
            champion: String::new(),
        };
        db.save_lp_entry(&e3).unwrap();
        assert_eq!(db.lp_deltas_by_game("me").get(&1001), None);
        assert!(db.link_unmatched_lp("me", &[(1001, 420, 4_500.0, Some(false), "Kalista".into())]));
        assert_eq!(db.lp_deltas_by_game("me").get(&1001).map(|x| x.0), Some(-12));

        drop(db);
        let _ = std::fs::remove_file(path);
    }
}
