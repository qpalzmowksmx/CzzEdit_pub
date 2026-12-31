use rusqlite::Connection;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::error::{AppError, Result};

pub const SCHEMA_VERSION: i64 = 4;

const V4_SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS sessions (
    id TEXT PRIMARY KEY, video_id TEXT NOT NULL, title TEXT NOT NULL,
    duration_ms INTEGER NOT NULL, reported_duration_ms INTEGER NOT NULL,
    salt TEXT NOT NULL, auth_mode TEXT NOT NULL, state TEXT NOT NULL,
    cursor INTEGER NOT NULL DEFAULT 0, pages INTEGER NOT NULL DEFAULT 0,
    issues TEXT NOT NULL DEFAULT '[]', error TEXT,
    created REAL NOT NULL, updated REAL NOT NULL
);
CREATE TABLE IF NOT EXISTS pages (
    id INTEGER PRIMARY KEY, session_id TEXT NOT NULL REFERENCES sessions(id),
    cursor INTEGER NOT NULL, digest TEXT NOT NULL, body TEXT NOT NULL,
    received REAL NOT NULL, UNIQUE(session_id, cursor, digest)
);
CREATE TABLE IF NOT EXISTS events (
    seq INTEGER PRIMARY KEY, session_id TEXT NOT NULL REFERENCES sessions(id),
    event_id TEXT NOT NULL, time_ms INTEGER NOT NULL, author_key TEXT,
    content TEXT NOT NULL, page_id INTEGER NOT NULL REFERENCES pages(id),
    UNIQUE(session_id, event_id)
);
CREATE INDEX IF NOT EXISTS event_time ON events(session_id, time_ms, seq);
CREATE TABLE IF NOT EXISTS runs (
    id TEXT PRIMARY KEY, session_id TEXT NOT NULL REFERENCES sessions(id),
    created REAL NOT NULL, config TEXT NOT NULL, result TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS records (
    id TEXT PRIMARY KEY, kind TEXT NOT NULL, source TEXT NOT NULL,
    created REAL NOT NULL, body TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS record_source ON records(kind, source, created);
CREATE TABLE IF NOT EXISTS viewer_samples (
    seq INTEGER PRIMARY KEY, monitor_id TEXT NOT NULL, body TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS live_sessions (
    id TEXT PRIMARY KEY, created REAL NOT NULL, updated REAL NOT NULL,
    salt TEXT NOT NULL, body TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS live_segments (
    seq INTEGER PRIMARY KEY, session_id TEXT NOT NULL REFERENCES live_sessions(id),
    body TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS live_events (
    seq INTEGER PRIMARY KEY, session_id TEXT NOT NULL REFERENCES live_sessions(id),
    event_id TEXT NOT NULL UNIQUE, time_ms INTEGER NOT NULL, event_time_ms INTEGER,
    received_at_ms INTEGER NOT NULL, author_key TEXT, content TEXT NOT NULL,
    generation INTEGER NOT NULL, late INTEGER NOT NULL, time_quality TEXT NOT NULL,
    provider_key TEXT, history_kind TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS live_time ON live_events(session_id, time_ms, seq);
CREATE INDEX IF NOT EXISTS live_provider ON live_events(session_id, provider_key, generation);
CREATE TABLE IF NOT EXISTS live_candidates (
    session_id TEXT NOT NULL REFERENCES live_sessions(id),
    id TEXT NOT NULL, revision INTEGER NOT NULL, body TEXT NOT NULL,
    PRIMARY KEY(session_id, id)
);
CREATE TABLE IF NOT EXISTS live_changes (
    revision INTEGER PRIMARY KEY,
    session_id TEXT NOT NULL REFERENCES live_sessions(id),
    candidate_id TEXT NOT NULL, body TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS editor_revisions (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    op_id TEXT NOT NULL UNIQUE,
    request_hash TEXT NOT NULL,
    item_id TEXT NOT NULL,
    version INTEGER NOT NULL CHECK (version >= 1),
    kind TEXT NOT NULL CHECK (kind IN ('mark','cut')),
    live_sid TEXT REFERENCES live_sessions(id),
    vod_sid TEXT REFERENCES sessions(id),
    deleted INTEGER NOT NULL DEFAULT 0 CHECK (deleted IN (0,1)),
    recorded_ms INTEGER NOT NULL,
    body TEXT NOT NULL,
    UNIQUE (item_id, version),
    CHECK (live_sid IS NOT NULL OR vod_sid IS NOT NULL),
    CHECK (kind = 'cut' OR live_sid IS NULL OR vod_sid IS NULL)
);
CREATE INDEX IF NOT EXISTS editor_live ON editor_revisions(live_sid, seq);
CREATE INDEX IF NOT EXISTS editor_vod ON editor_revisions(vod_sid, seq);
CREATE VIEW IF NOT EXISTS editor_current AS
    SELECT r.* FROM editor_revisions r
    WHERE NOT EXISTS (SELECT 1 FROM editor_revisions n
                      WHERE n.item_id = r.item_id AND n.version > r.version);
"#;

pub fn db_path(workspace: &Path) -> PathBuf {
    workspace.join("data").join("czzedit.sqlite")
}

pub fn open_db(workspace: &Path, busy_timeout_ms: u64, initialize: bool) -> Result<Connection> {
    let data_dir = workspace.join("data");
    if initialize {
        std::fs::create_dir_all(&data_dir)?;
    }
    let path = db_path(workspace);
    let conn = Connection::open(&path)?;
    conn.busy_timeout(Duration::from_millis(busy_timeout_ms))?;
    conn.execute_batch(
        "PRAGMA foreign_keys=ON; PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; PRAGMA cache_size=-1024; PRAGMA temp_store=FILE;",
    )?;

    let version: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if version > SCHEMA_VERSION {
        return Err(AppError::new(
            "SCHEMA_VERSION",
            "이 저장소는 더 새로운 앱 버전이 필요합니다.",
        ));
    }
    if initialize && version == 0 {
        conn.execute_batch(V4_SCHEMA_SQL)?;
        conn.execute_batch(&format!("PRAGMA user_version={};", SCHEMA_VERSION))?;
    } else if version != 0 && version < SCHEMA_VERSION {
        return Err(AppError::new(
            "SCHEMA_VERSION",
            "구버전 스키마입니다. Python v0.4에서 먼저 v4로 마이그레이션해 주세요.",
        ));
    }
    Ok(conn)
}

pub fn open_editor_db(workspace: &Path) -> Result<Connection> {
    open_db(workspace, 250, true)
}

pub fn open_general_db(workspace: &Path) -> Result<Connection> {
    open_db(workspace, 15_000, true)
}

pub fn hidden_sessions(conn: &Connection, kind: &str) -> Result<std::collections::HashSet<String>> {
    let prefix = format!("{}:", kind);
    let like = format!("{}%", prefix);
    let mut stmt =
        conn.prepare("SELECT source FROM records WHERE kind='hidden_session' AND source LIKE ?1")?;
    let rows = stmt.query_map([like], |row| row.get::<_, String>(0))?;
    let mut out = std::collections::HashSet::new();
    for row in rows {
        let src = row?;
        if let Some(id) = src.strip_prefix(&prefix) {
            out.insert(id.to_string());
        }
    }
    Ok(out)
}
