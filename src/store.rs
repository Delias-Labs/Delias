use rusqlite::Connection;
use std::path::Path;

/// Numbered migrations applied via PRAGMA user_version.
/// Timestamps are unix seconds (INTEGER) — trivial arithmetic for recency
/// scoring; formatted to ISO only at display/export boundaries (`iso`).
const MIGRATIONS: &[&str] = &[
    // v1: core schema
    "
    CREATE TABLE memories (
      id            TEXT PRIMARY KEY,
      type          TEXT NOT NULL CHECK (type IN ('episodic','semantic','procedural')),
      content       TEXT NOT NULL,
      subject       TEXT,
      project       TEXT,
      agent         TEXT NOT NULL DEFAULT 'claude-code',
      session_id    TEXT,
      source        TEXT NOT NULL CHECK (source IN ('extraction','mcp','import','manual')),
      source_ref    TEXT,
      confidence    REAL NOT NULL DEFAULT 0.7,
      status        TEXT NOT NULL DEFAULT 'active' CHECK (status IN ('active','superseded','forgotten')),
      superseded_by TEXT REFERENCES memories(id),
      version       INTEGER NOT NULL DEFAULT 1,
      event_at      INTEGER,
      created_at    INTEGER NOT NULL,
      updated_at    INTEGER NOT NULL,
      embedded      INTEGER NOT NULL DEFAULT 0
    );
    CREATE INDEX idx_mem_active ON memories(status, project, type);

    CREATE VIRTUAL TABLE memories_fts USING fts5(
      content, subject, content='memories', content_rowid='rowid'
    );

    CREATE TABLE jobs (
      id         INTEGER PRIMARY KEY,
      kind       TEXT NOT NULL,
      payload    TEXT NOT NULL,
      status     TEXT NOT NULL DEFAULT 'queued',
      attempts   INTEGER NOT NULL DEFAULT 0,
      run_after  INTEGER,
      last_error TEXT,
      created_at INTEGER NOT NULL,
      updated_at INTEGER NOT NULL
    );
    CREATE INDEX idx_jobs_status ON jobs(status, run_after);

    CREATE TABLE ingest_cursors (
      path       TEXT PRIMARY KEY,
      inode      INTEGER,
      offset     INTEGER NOT NULL DEFAULT 0,
      session_id TEXT,
      updated_at INTEGER NOT NULL
    );

    CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT);
    ",
];

pub struct Store {
    pub conn: Connection,
}

impl Store {
    pub fn open(path: &Path) -> rusqlite::Result<Self> {
        let conn = Connection::open(path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        let mut store = Self { conn };
        store.migrate()?;
        Ok(store)
    }

    fn migrate(&mut self) -> rusqlite::Result<()> {
        let version: i64 = self.conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        for (i, sql) in MIGRATIONS.iter().enumerate() {
            let target = (i + 1) as i64;
            if version < target {
                let tx = self.conn.transaction()?;
                tx.execute_batch(sql)?;
                tx.pragma_update(None, "user_version", target)?;
                tx.commit()?;
            }
        }
        Ok(())
    }

    pub fn counts(&self) -> rusqlite::Result<serde_json::Value> {
        let mut by_type = serde_json::Map::new();
        let mut stmt = self.conn.prepare(
            "SELECT type, COUNT(*) FROM memories WHERE status='active' GROUP BY type",
        )?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
        for row in rows {
            let (t, n) = row?;
            by_type.insert(t, n.into());
        }
        let total: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM memories WHERE status='active'", [], |r| r.get(0))?;
        let queued: i64 =
            self.conn.query_row("SELECT COUNT(*) FROM jobs WHERE status='queued'", [], |r| r.get(0))?;
        let errors: i64 =
            self.conn.query_row("SELECT COUNT(*) FROM jobs WHERE status='error'", [], |r| r.get(0))?;
        Ok(serde_json::json!({
            "memories": { "total": total, "by_type": by_type },
            "jobs": { "queued": queued, "error": errors },
        }))
    }
}

pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

/// Unix seconds → "2026-08-19T12:34:56Z". Display/export only.
pub fn iso(secs: i64) -> String {
    let days = secs.div_euclid(86400);
    let tod = secs.rem_euclid(86400);
    let (h, m, s) = (tod / 3600, (tod % 3600) / 60, tod % 60);
    // civil_from_days (Howard Hinnant's algorithm)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if mo <= 2 { y + 1 } else { y };
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{m:02}:{s:02}Z")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrate_and_counts() {
        let dir = std::env::temp_dir().join(format!("noesis-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&dir.join("t.db")).unwrap();
        let c = store.counts().unwrap();
        assert_eq!(c["memories"]["total"], 0);
        // idempotent re-open
        drop(store);
        Store::open(&dir.join("t.db")).unwrap();
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn iso_known_values() {
        assert_eq!(iso(0), "1970-01-01T00:00:00Z");
        assert_eq!(iso(951_782_400), "2000-02-29T00:00:00Z"); // leap day
        assert_eq!(iso(1_787_097_600), "2026-08-19T00:00:00Z");
    }
}
