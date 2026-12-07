//! Base SQLite locale : vidéos (video, video_favorited_at, video_recycled_at,
//! video_clip), réglages (setting) et colonne `game`.

use crate::settings::Settings;
use rusqlite::{params, Connection, OptionalExtension};
use std::path::Path;
use std::time::Duration;

/// Les modules peuvent ajouter leurs requêtes dans leur propre `impl Db`.
pub struct Db {
    pub(crate) conn: Connection,
}

/// Analyse d'une vidéo marquée terminée par un coach.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Review {
    pub video: String,
    pub coach_id: String,
    pub coach_name: String,
    pub done_ms: f64,
    /// Côté joueur : déjà vue (vidéo ouverte depuis).
    #[serde(default)]
    pub seen: bool,
    /// Devoir pour la prochaine partie, laissé par le coach (1.6.0).
    #[serde(default)]
    pub homework: String,
    /// Le joueur a coché « lu » sur le devoir.
    #[serde(default)]
    pub homework_read: bool,
    /// Bilan du devoir posé par le coach à la review suivante : tenu ou non.
    #[serde(default)]
    pub homework_kept: Option<bool>,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct VideoRow {
    pub uuid: String,
    pub kind: String,
    pub created_ms: f64,
    pub duration: f64,
    pub path: String,
    pub size: i64,
    pub name: Option<String>,
    pub game: Option<String>,
    pub favorite: bool,
    pub recycled_ms: Option<f64>,
    pub start_ms: Option<f64>,
}

impl VideoRow {
    pub fn recycled(&self) -> bool {
        self.recycled_ms.is_some()
    }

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

pub struct NewVideo<'a> {
    pub uuid: &'a str,
    pub kind: &'a str,
    pub created_ms: f64,
    pub duration: f64,
    pub path: &'a str,
    pub size: i64,
    pub game: Option<&'a str>,
    pub clip_of: Option<(&'a str, f64, f64)>,
    pub start_ms: Option<f64>,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct GameEvent {
    pub ts: f64,
    pub kind: String,
    pub label: String,
}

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

pub fn now_ms() -> f64 {
    chrono::Utc::now().timestamp_millis() as f64
}

impl Db {
    pub fn open(path: &Path) -> rusqlite::Result<Self> {
        let conn = Connection::open(path)?;
        conn.busy_timeout(Duration::from_secs(5))?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.execute_batch(SCHEMA)?;
        // Migration : colonne `game`.
        let has_game: bool = conn
            .prepare("SELECT 1 FROM pragma_table_info('video') WHERE name = 'game'")?
            .exists([])?;
        if !has_game {
            conn.execute_batch("ALTER TABLE video ADD COLUMN game TEXT")?;
        }
        let has_start: bool = conn.prepare("SELECT 1 FROM pragma_table_info('video') WHERE name = 'start_ms'")?.exists([])?;
        if !has_start {
            conn.execute_batch("ALTER TABLE video ADD COLUMN start_ms REAL")?;
        }
        // Migrations 1.6.0 : devoirs du coach, vidéos allégées.
        for (table, col, def) in [
            ("coach_review", "homework", "TEXT NOT NULL DEFAULT ''"),
            ("coach_review", "homework_read", "INTEGER NOT NULL DEFAULT 0"),
            ("coach_review", "homework_kept", "INTEGER"),
            ("video", "slim", "INTEGER NOT NULL DEFAULT 0"),
            // Demande close par l'analyse d'un coach (id), rouverte s'il l'annule.
            ("review_request", "closed_by", "TEXT"),
            // 1.7.1 : coachs destinataires (identités séparées par des virgules, vide = tous).
            ("review_request", "to_ids", "TEXT NOT NULL DEFAULT ''"),
        ] {
            let has: bool = conn.prepare(&format!("SELECT 1 FROM pragma_table_info('{table}') WHERE name = '{col}'"))?.exists([])?;
            if !has {
                conn.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {col} {def}"))?;
            }
        }
        Ok(Self { conn })
    }

    pub fn load_settings(&self) -> Settings {
        self.conn
            .query_row("SELECT value FROM setting WHERE path = 'app'", [], |r| r.get::<_, String>(0))
            .optional()
            .ok()
            .flatten()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save_settings(&self, s: &Settings) -> rusqlite::Result<()> {
        let json = serde_json::to_string(s).unwrap_or_default();
        self.conn.execute(
            "INSERT INTO setting(path, value) VALUES('app', ?1)
             ON CONFLICT(path) DO UPDATE SET value = excluded.value",
            params![json],
        )?;
        Ok(())
    }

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

    pub fn start_of(&self, uuid: &str) -> Option<f64> {
        self.conn.query_row("SELECT start_ms FROM video WHERE uuid = ?1", params![uuid], |r| r.get::<_, Option<f64>>(0)).ok().flatten()
    }

    pub fn insert_events(&self, evs: &[GameEvent]) -> rusqlite::Result<()> {
        for e in evs {
            self.conn.execute("INSERT OR IGNORE INTO game_event(ts, kind, label) VALUES(?1, ?2, ?3)", params![e.ts, e.kind, e.label])?;
        }
        Ok(())
    }

    pub fn set_youtube(&self, uuid: &str, url: &str) -> rusqlite::Result<()> {
        self.conn.execute("INSERT OR REPLACE INTO video_youtube(video_uuid, url) VALUES(?1, ?2)", params![uuid, url])?;
        Ok(())
    }

    pub fn youtube_urls(&self) -> std::collections::HashMap<String, String> {
        let Ok(mut stmt) = self.conn.prepare("SELECT video_uuid, url FROM video_youtube") else { return Default::default() };
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).map(|it| it.filter_map(Result::ok).collect()).unwrap_or_default()
    }

    pub fn all_events(&self) -> Vec<GameEvent> {
        let Ok(mut stmt) = self.conn.prepare("SELECT ts, kind, label FROM game_event ORDER BY ts") else { return vec![] };
        stmt.query_map([], |r| Ok(GameEvent { ts: r.get(0)?, kind: r.get(1)?, label: r.get(2)? }))
            .map(|it| it.filter_map(Result::ok).collect())
            .unwrap_or_default()
    }

    // ---------- Mode Coach ----------

    /// Coachs autorisés sans confirmation (côté joueur) : (id, nom).
    pub fn coaches_allowed(&self) -> Vec<(String, String)> {
        self.pairs("SELECT id, name FROM coach_allowed ORDER BY added_ms DESC")
    }

    pub fn allow_coach(&self, id: &str, name: &str) -> rusqlite::Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO coach_allowed(id, name, added_ms) VALUES(?1, ?2, ?3)",
            params![id, name, now_ms()],
        )?;
        Ok(())
    }

    pub fn revoke_coach(&self, id: &str) -> rusqlite::Result<()> {
        self.conn.execute("DELETE FROM coach_allowed WHERE id = ?1", params![id])?;
        Ok(())
    }

    pub fn revoke_all_coaches(&self) -> rusqlite::Result<()> {
        self.conn.execute("DELETE FROM coach_allowed", [])?;
        Ok(())
    }

    // ------------------------------------------------------------ Annotations

    fn annotations_where(&self, sql_where: &str, p: &[&dyn rusqlite::ToSql]) -> Vec<crate::annotate::Annotation> {
        let sql = format!("SELECT id, video_uuid, t, author, author_id, created_ms, shape FROM annotation {sql_where} ORDER BY created_ms");
        let Ok(mut st) = self.conn.prepare(&sql) else { return vec![] };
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

    pub fn annotations_of(&self, video: &str) -> Vec<crate::annotate::Annotation> {
        self.annotations_where("WHERE video_uuid = ?1", &[&video])
    }

    pub fn all_annotations(&self) -> Vec<crate::annotate::Annotation> {
        self.annotations_where("", &[])
    }

    /// Vidéos qui ont au moins une annotation.
    pub fn annotated_videos(&self) -> std::collections::HashSet<String> {
        let Ok(mut st) = self.conn.prepare("SELECT DISTINCT video_uuid FROM annotation") else { return Default::default() };
        st.query_map([], |r| r.get::<_, String>(0)).map(|r| r.flatten().collect()).unwrap_or_default()
    }

    /// Ajoute une annotation ; un identifiant déjà pris est ignoré.
    pub fn add_annotation(&self, a: &crate::annotate::Annotation) -> rusqlite::Result<()> {
        let shape = serde_json::to_string(&a.shape).unwrap_or_default();
        self.conn.execute(
            "INSERT OR IGNORE INTO annotation(id, video_uuid, t, author, author_id, created_ms, shape) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![a.id, a.video, a.t, a.author, a.author_id, a.created_ms, shape],
        )?;
        Ok(())
    }

    pub fn delete_annotation(&self, id: &str) -> rusqlite::Result<()> {
        self.conn.execute("DELETE FROM annotation WHERE id = ?1", params![id])?;
        Ok(())
    }

    /// Supprime une annotation de cet auteur ; renvoie l'uuid de sa vidéo.
    pub fn delete_annotation_by(&self, id: &str, author_id: &str) -> Option<String> {
        let video: String = self
            .conn
            .query_row("SELECT video_uuid FROM annotation WHERE id = ?1 AND author_id = ?2", params![id, author_id], |r| r.get(0))
            .optional()
            .ok()??;
        self.conn.execute("DELETE FROM annotation WHERE id = ?1", params![id]).ok()?;
        Some(video)
    }

    /// Analyses terminées par les coachs, la plus récente d'abord.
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

    /// Le coach marque (ou démarque) son analyse d'une vidéo comme terminée.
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

    /// Devoir laissé par le coach avec son analyse (vide = aucun).
    pub fn set_homework(&self, video: &str, coach_id: &str, homework: &str) -> rusqlite::Result<()> {
        self.conn.execute(
            "UPDATE coach_review SET homework = ?3, homework_read = 0 WHERE video_uuid = ?1 AND coach_id = ?2",
            params![video, coach_id, homework],
        )?;
        Ok(())
    }

    /// Le joueur coche « lu » sur un devoir.
    pub fn set_homework_read(&self, video: &str, coach_id: &str, read: bool) -> rusqlite::Result<()> {
        self.conn.execute(
            "UPDATE coach_review SET homework_read = ?3 WHERE video_uuid = ?1 AND coach_id = ?2",
            params![video, coach_id, read as i64],
        )?;
        Ok(())
    }

    /// Le coach indique si le devoir a été tenu (None = pas encore jugé).
    pub fn set_homework_kept(&self, video: &str, coach_id: &str, kept: Option<bool>) -> rusqlite::Result<()> {
        self.conn.execute(
            "UPDATE coach_review SET homework_kept = ?3 WHERE video_uuid = ?1 AND coach_id = ?2",
            params![video, coach_id, kept.map(|k| k as i64)],
        )?;
        Ok(())
    }

    // ------------------------------------------------------------ Notes

    fn notes_where(&self, sql_where: &str, p: &[&dyn rusqlite::ToSql]) -> Vec<crate::notes::Note> {
        let sql = format!("SELECT id, video_uuid, t, author, author_id, kind, tag, text, created_ms FROM note {sql_where} ORDER BY t");
        let Ok(mut st) = self.conn.prepare(&sql) else { return vec![] };
        st.query_map(p, |r| {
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

    pub fn notes_of(&self, video: &str) -> Vec<crate::notes::Note> {
        self.notes_where("WHERE video_uuid = ?1", &[&video])
    }

    pub fn all_notes(&self) -> Vec<crate::notes::Note> {
        self.notes_where("", &[])
    }

    /// Nombre de notes d'un auteur sur une vidéo (plafond par coach).
    pub fn note_count(&self, video: &str, author_id: &str) -> usize {
        self.conn
            .query_row("SELECT COUNT(*) FROM note WHERE video_uuid = ?1 AND author_id = ?2", params![video, author_id], |r| r.get::<_, i64>(0))
            .unwrap_or(0) as usize
    }

    /// Ajoute ou remplace une note (même identifiant et même auteur).
    pub fn upsert_note(&self, n: &crate::notes::Note) -> rusqlite::Result<()> {
        let kind = serde_json::to_value(n.kind).ok().and_then(|v| v.as_str().map(String::from)).unwrap_or_default();
        let owner: Option<String> = self.conn.query_row("SELECT author_id FROM note WHERE id = ?1", params![n.id], |r| r.get(0)).optional()?;
        if owner.is_some_and(|o| o != n.author_id) {
            return Ok(()); // identifiant d'un autre auteur : ignoré
        }
        self.conn.execute(
            "INSERT OR REPLACE INTO note(id, video_uuid, t, author, author_id, kind, tag, text, created_ms) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![n.id, n.video, n.t, n.author, n.author_id, kind, n.tag, n.text, n.created_ms],
        )?;
        Ok(())
    }

    /// Supprime une note de cet auteur ; renvoie l'uuid de sa vidéo.
    pub fn delete_note_by(&self, id: &str, author_id: &str) -> Option<String> {
        let video: String = self
            .conn
            .query_row("SELECT video_uuid FROM note WHERE id = ?1 AND author_id = ?2", params![id, author_id], |r| r.get(0))
            .optional()
            .ok()??;
        self.conn.execute("DELETE FROM note WHERE id = ?1", params![id]).ok()?;
        Some(video)
    }

    // ------------------------------------------------------------ Demandes de review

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

    /// `to` : coachs destinataires, vide = tous.
    pub fn set_review_request(&self, video: &str, question: &str, to: &[String]) -> rusqlite::Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO review_request(video_uuid, question, created_ms, to_ids) VALUES(?1, ?2, ?3, ?4)",
            params![video, question, now_ms(), to.join(",")],
        )?;
        Ok(())
    }

    pub fn close_review_request(&self, video: &str) -> rusqlite::Result<()> {
        self.conn.execute("DELETE FROM review_request WHERE video_uuid = ?1", params![video])?;
        Ok(())
    }

    /// Analyse terminée par un coach : la demande est close à son nom (gardée,
    /// pour la rouvrir s'il annule son analyse).
    pub fn close_review_request_by(&self, video: &str, coach_id: &str) -> rusqlite::Result<()> {
        self.conn.execute(
            "UPDATE review_request SET closed_by = ?2 WHERE video_uuid = ?1 AND closed_by IS NULL",
            params![video, coach_id],
        )?;
        Ok(())
    }

    /// Le coach qui avait clos la demande annule son analyse : elle est rouverte.
    pub fn reopen_review_request_by(&self, video: &str, coach_id: &str) -> rusqlite::Result<()> {
        self.conn.execute("UPDATE review_request SET closed_by = NULL WHERE video_uuid = ?1 AND closed_by = ?2", params![video, coach_id])?;
        Ok(())
    }

    // ------------------------------------------------------------ Objectifs de partie

    /// (vidéo, objectif, tenu ?) du plus récent au plus ancien.
    pub fn goals(&self) -> Vec<(String, String, Option<bool>)> {
        let Ok(mut st) = self.conn.prepare(
            "SELECT g.video_uuid, g.goal, g.kept FROM video_goal g JOIN video v ON v.uuid = g.video_uuid ORDER BY v.created_at DESC",
        ) else {
            return vec![];
        };
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get::<_, Option<i64>>(2)?.map(|k| k != 0))))
            .map(|r| r.flatten().collect())
            .unwrap_or_default()
    }

    pub fn set_goal(&self, video: &str, goal: &str) -> rusqlite::Result<()> {
        self.conn.execute("INSERT OR REPLACE INTO video_goal(video_uuid, goal, kept) VALUES(?1, ?2, NULL)", params![video, goal])?;
        Ok(())
    }

    pub fn set_goal_kept(&self, video: &str, kept: Option<bool>) -> rusqlite::Result<()> {
        self.conn.execute("UPDATE video_goal SET kept = ?2 WHERE video_uuid = ?1", params![video, kept.map(|k| k as i64)])?;
        Ok(())
    }

    // ------------------------------------------------------------ Vidéos allégées

    /// Vidéos allégées (réencodées plus légères).
    pub fn slim_videos(&self) -> std::collections::HashSet<String> {
        let Ok(mut st) = self.conn.prepare("SELECT uuid FROM video WHERE slim = 1") else { return Default::default() };
        st.query_map([], |r| r.get::<_, String>(0)).map(|r| r.flatten().collect()).unwrap_or_default()
    }

    /// Remplace le fichier d'une vidéo par sa version allégée (même durée).
    /// Nombre de lignes modifiées : 0 si la vidéo a été supprimée entre-temps.
    pub fn set_slim(&self, uuid: &str, path: &str, size: i64) -> rusqlite::Result<usize> {
        self.conn.execute("UPDATE video SET slim = 1, file_path = ?2, size = ?3 WHERE uuid = ?1", params![uuid, path, size])
    }

    /// Le joueur a ouvert la vidéo : ses analyses ne sont plus « nouvelles ».
    pub fn mark_reviews_seen(&self, video: &str) -> rusqlite::Result<usize> {
        self.conn.execute("UPDATE coach_review SET seen = 1 WHERE video_uuid = ?1 AND seen = 0", params![video])
    }

    /// Joueurs déjà suivis (côté coach), le plus récent d'abord : (id, nom).
    pub fn coach_peers(&self) -> Vec<(String, String)> {
        self.pairs(
            "SELECT p.id, COALESCE(a.alias, p.name) FROM coach_peer p LEFT JOIN coach_peer_alias a ON a.id = p.id ORDER BY p.last_ms DESC",
        )
    }

    pub fn remember_peer(&self, id: &str, name: &str) -> rusqlite::Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO coach_peer(id, name, last_ms) VALUES(?1, ?2, ?3)",
            params![id, name, now_ms()],
        )?;
        Ok(())
    }

    /// Nom choisi par le coach pour ce joueur ; vide = nom donné par le joueur.
    pub fn rename_peer(&self, id: &str, alias: &str) -> rusqlite::Result<()> {
        let alias = alias.trim();
        if alias.is_empty() {
            self.conn.execute("DELETE FROM coach_peer_alias WHERE id = ?1", params![id])?;
        } else {
            self.conn.execute("INSERT OR REPLACE INTO coach_peer_alias(id, alias) VALUES(?1, ?2)", params![id, alias])?;
        }
        Ok(())
    }

    pub fn forget_peer(&self, id: &str) -> rusqlite::Result<()> {
        self.conn.execute("DELETE FROM coach_peer_alias WHERE id = ?1", params![id])?;
        self.conn.execute("DELETE FROM coach_peer WHERE id = ?1", params![id])?;
        Ok(())
    }

    fn pairs(&self, sql: &str) -> Vec<(String, String)> {
        let Ok(mut stmt) = self.conn.prepare(sql) else { return vec![] };
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).map(|it| it.filter_map(Result::ok).collect()).unwrap_or_default()
    }

    pub fn rename(&self, uuid: &str, name: &str) -> rusqlite::Result<()> {
        let name = name.trim();
        let value: Option<&str> = if name.is_empty() { None } else { Some(name) };
        self.conn.execute("UPDATE video SET user_provided_name = ?1 WHERE uuid = ?2", params![value, uuid])?;
        Ok(())
    }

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

    /// Supprime fichier, miniature et ligne.
    pub fn delete_forever(&self, v: &VideoRow, auto: bool) -> rusqlite::Result<()> {
        let _ = std::fs::remove_file(&v.path);
        let _ = std::fs::remove_file(crate::paths::get().thumbs.join(format!("{}.jpg", v.uuid)));
        if auto {
            self.conn.execute(
                "INSERT INTO video_auto_deleted(video_uuid, file_path, deleted_at) VALUES(?1, ?2, ?3)",
                params![v.uuid, v.path, now_ms()],
            )?;
        }
        self.conn.execute("DELETE FROM annotation WHERE video_uuid = ?1", params![v.uuid])?;
        self.conn.execute("DELETE FROM coach_review WHERE video_uuid = ?1", params![v.uuid])?;
        self.conn.execute("DELETE FROM note WHERE video_uuid = ?1", params![v.uuid])?;
        self.conn.execute("DELETE FROM review_request WHERE video_uuid = ?1", params![v.uuid])?;
        self.conn.execute("DELETE FROM video_goal WHERE video_uuid = ?1", params![v.uuid])?;
        // Table créée par l'allègement ; absente tant qu'il n'a jamais tourné.
        let _ = self.conn.execute("DELETE FROM slim_job WHERE uuid = ?1", params![v.uuid]);
        self.conn.execute("DELETE FROM video WHERE uuid = ?1", params![v.uuid])?;
        Ok(())
    }

    /// Suppression automatique. Les favoris ne sont jamais supprimés.
    /// Ordre : corbeille expirée, vidéos trop anciennes, puis les plus
    /// anciennes jusqu'à repasser sous la limite d'espace.
    pub fn auto_delete(&self, s: &Settings) -> usize {
        let rows = self.list();
        let now = now_ms();
        let day = 86_400_000.0;
        let mut doomed: Vec<&VideoRow> = Vec::new();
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
            let limit = (s.max_storage_gb.max(1.0) as f64 * 1e9) as i64;
            let mut total: i64 =
                rows.iter().filter(|v| !doomed.iter().any(|d| d.uuid == v.uuid)).map(|v| v.size).sum();
            if total > limit {
                // Corbeille d'abord, puis les plus anciennes.
                let mut candidates: Vec<&VideoRow> = rows
                    .iter()
                    .filter(|v| !v.favorite && !doomed.iter().any(|d| d.uuid == v.uuid))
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

    // ------------------------------------------------------------ Messagerie

    /// Contacts de la messagerie : coachs acceptés et joueurs suivis (identité, nom).
    pub fn contacts(&self) -> Vec<(String, String)> {
        let mut out = self.coach_peers();
        for (id, name) in self.coaches_allowed() {
            if !out.iter().any(|(i, _)| *i == id) {
                out.push((id, name));
            }
        }
        out
    }

    /// Ajoute un message ; `false` s'il était déjà là (même identifiant).
    pub fn add_message(&self, m: &ChatMessage) -> rusqlite::Result<bool> {
        let n = self.conn.execute(
            "INSERT OR IGNORE INTO message(id, peer, outgoing, text, created_ms, delivered, read) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![m.id, m.peer, m.outgoing, m.text, m.created_ms, m.delivered, m.read],
        )?;
        Ok(n > 0)
    }

    fn messages_where(&self, cond: &str, arg: &str) -> Vec<ChatMessage> {
        let sql = format!("SELECT id, peer, outgoing, text, created_ms, delivered, read FROM message WHERE {cond} ORDER BY created_ms, rowid");
        let Ok(mut st) = self.conn.prepare(&sql) else { return vec![] };
        st.query_map([arg], |r| {
            Ok(ChatMessage { id: r.get(0)?, peer: r.get(1)?, outgoing: r.get(2)?, text: r.get(3)?, created_ms: r.get(4)?, delivered: r.get(5)?, read: r.get(6)? })
        })
        .map(|r| r.flatten().collect())
        .unwrap_or_default()
    }

    /// Conversation avec `peer`, de la plus ancienne à la plus récente.
    pub fn messages_with(&self, peer: &str) -> Vec<ChatMessage> {
        self.messages_where("peer = ?1", peer)
    }

    /// Messages envoyés pas encore remis.
    pub fn pending_messages(&self) -> Vec<ChatMessage> {
        self.messages_where("outgoing = 1 AND delivered = 0 AND ?1 = ?1", "")
    }

    pub fn mark_delivered(&self, ids: &[String]) -> rusqlite::Result<()> {
        for id in ids {
            self.conn.execute("UPDATE message SET delivered = 1 WHERE id = ?1 AND outgoing = 1", params![id])?;
        }
        Ok(())
    }

    pub fn mark_read(&self, peer: &str) -> rusqlite::Result<()> {
        self.conn.execute("UPDATE message SET read = 1 WHERE peer = ?1 AND outgoing = 0 AND read = 0", params![peer])?;
        Ok(())
    }

    /// Messages non lus par contact.
    pub fn unread_counts(&self) -> std::collections::HashMap<String, usize> {
        let Ok(mut st) = self.conn.prepare("SELECT peer, COUNT(*) FROM message WHERE outgoing = 0 AND read = 0 GROUP BY peer") else {
            return Default::default();
        };
        st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as usize)))
            .map(|r| r.flatten().collect())
            .unwrap_or_default()
    }

    /// Dernier message de chaque conversation (aperçu, tri).
    pub fn last_messages(&self) -> std::collections::HashMap<String, ChatMessage> {
        let mut out = std::collections::HashMap::new();
        for m in self.messages_where("created_ms = (SELECT MAX(created_ms) FROM message m2 WHERE m2.peer = message.peer) AND ?1 = ?1", "") {
            out.insert(m.peer.clone(), m);
        }
        out
    }

    pub fn delete_conversation(&self, peer: &str) -> rusqlite::Result<()> {
        self.conn.execute("DELETE FROM message WHERE peer = ?1", params![peer])?;
        Ok(())
    }
}

/// Message de la messagerie, gardé seulement sur les deux PC concernés.
#[derive(Clone, Debug, PartialEq)]
pub struct ChatMessage {
    pub id: String,
    /// Identité de l'autre personne.
    pub peer: String,
    /// Écrit ici (sinon reçu).
    pub outgoing: bool,
    pub text: String,
    pub created_ms: f64,
    /// Envoyé : remis à l'autre PC.
    pub delivered: bool,
    /// Reçu : lu ici.
    pub read: bool,
}

#[cfg(test)]
mod peer_tests {
    use super::*;

    /// Dossier de démonstration pour regarder la messagerie dans l'app de dev
    /// (`CAPTURE_LITE_DATA` = `CL_DEMO_DIR`), sans démarrage avec Windows.
    #[test]
    #[ignore = "outil"]
    fn seed_messages_demo() {
        let dir = std::path::PathBuf::from(std::env::var("CL_DEMO_DIR").expect("CL_DEMO_DIR"));
        std::fs::create_dir_all(dir.join("roaming")).unwrap();
        let db = Db::open(&dir.join("roaming").join("db.sqlite3")).unwrap();
        let s = Settings { launch_at_startup: false, ..Settings::default() };
        db.save_settings(&s).unwrap();
        let coach = crate::remote::encode_code(&iroh::SecretKey::generate().public());
        let eleve = crate::remote::encode_code(&iroh::SecretKey::generate().public());
        db.allow_coach(&coach, "Léa (coach)").unwrap();
        db.remember_peer(&eleve, "Max").unwrap();
        let now = now_ms();
        let m = |id: &str, peer: &str, outgoing: bool, text: &str, ago_min: f64, delivered: bool, read: bool| ChatMessage {
            id: id.into(), peer: peer.into(), outgoing, text: text.into(), created_ms: now - ago_min * 60_000.0, delivered, read,
        };
        for x in [
            m("d1", &coach, false, "Salut ! J'ai regardé ta game d'hier, tu peux me dire ce que tu pensais faire à 14:32 ?", 1500.0, true, true),
            m("d2", &coach, true, "Je voulais aller chercher le drake mais j'avais pas la vision", 1490.0, true, true),
            m("d3", &coach, false, "Ok. Ward la rivière avant d'avancer, on en reparle demain.\nPense aussi à regarder la minimap toutes les 5 s.", 30.0, true, false),
            m("d4", &coach, true, "Merci, je regarde ça ce soir", 2.0, false, true),
            m("d5", &eleve, false, "Tu peux regarder ma dernière ranked ?", 300.0, true, true),
        ] {
            db.add_message(&x).unwrap();
        }
    }

    #[test]
    fn messages_are_stored_once_and_tracked() {
        let path = std::env::temp_dir().join(format!("cl-db-msg-{}.sqlite3", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let db = Db::open(&path).unwrap();
        db.allow_coach("coach", "Léa").unwrap();
        db.remember_peer("eleve", "Max").unwrap();
        let ids: Vec<String> = db.contacts().into_iter().map(|c| c.0).collect();
        assert!(ids.contains(&"coach".to_string()) && ids.contains(&"eleve".to_string()));
        let m = |id: &str, peer: &str, outgoing: bool, t: f64| ChatMessage { id: id.into(), peer: peer.into(), outgoing, text: format!("msg {id}"), created_ms: t, delivered: false, read: false };
        assert!(db.add_message(&m("a", "coach", true, 1.0)).unwrap());
        assert!(db.add_message(&m("b", "coach", false, 2.0)).unwrap());
        assert!(!db.add_message(&m("b", "coach", false, 2.0)).unwrap(), "doublon ignoré");
        assert!(db.add_message(&m("c", "eleve", false, 3.0)).unwrap());
        assert_eq!(db.messages_with("coach").iter().map(|x| x.id.as_str()).collect::<Vec<_>>(), ["a", "b"]);
        assert_eq!(db.pending_messages().len(), 1);
        db.mark_delivered(&["a".into()]).unwrap();
        assert!(db.pending_messages().is_empty());
        assert_eq!(db.unread_counts().get("coach"), Some(&1));
        db.mark_read("coach").unwrap();
        assert_eq!(db.unread_counts().get("coach"), None);
        assert_eq!(db.last_messages()["coach"].id, "b");
        drop(db);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn renamed_peer_keeps_its_alias_after_reconnecting() {
        let path = std::env::temp_dir().join(format!("cl-db-{}.sqlite3", std::process::id()));
        let db = Db::open(&path).unwrap();
        db.remember_peer("p1", "Pseudo").unwrap();
        db.rename_peer("p1", "  Max (top)  ").unwrap();
        db.remember_peer("p1", "Pseudo2").unwrap(); // reconnexion : le joueur a changé de pseudo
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
    fn review_request_reopens_when_the_closing_coach_undoes() {
        let path = std::env::temp_dir().join(format!("cl-db-rr-{}.sqlite3", std::process::id()));
        let db = Db::open(&path).unwrap();
        db.set_review_request("v", "Pourquoi ?", &[]).unwrap();
        db.close_review_request_by("v", "c1").unwrap();
        assert!(db.review_requests().is_empty());
        db.reopen_review_request_by("v", "c2").unwrap(); // un autre coach : sans effet
        assert!(db.review_requests().is_empty());
        db.reopen_review_request_by("v", "c1").unwrap();
        assert_eq!(db.review_requests().len(), 1);
        db.close_review_request("v").unwrap(); // retrait par le joueur : définitif
        db.reopen_review_request_by("v", "c1").unwrap();
        assert!(db.review_requests().is_empty());
        drop(db);
        let _ = std::fs::remove_file(path);
    }
}
