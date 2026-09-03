use rusqlite::types::Value;
use rusqlite::{Connection, OptionalExtension, Row, params, params_from_iter};
use serde::{Deserialize, Serialize};
use std::path::Path;
use uuid::Uuid;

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
    // v2: a window onto the search index itself.
    //
    // Needed because the index mirrors only the *active* rows while fts5
    // believes it mirrors the whole table, so neither `COUNT(*)` (which reads
    // the content table) nor fts5's own integrity-check can answer "is the
    // index actually in step". This costs no storage — it is a view over data
    // fts5 already keeps.
    "CREATE VIRTUAL TABLE fts_vocab USING fts5vocab('memories_fts', 'instance');",
    // v3: make the default listing stop reading at LIMIT.
    //
    // idx_mem_active covers the WHERE but not the ORDER BY, so every listing
    // sorted its whole result set to return the first page: measured at 50k
    // rows, an unfiltered list cost 35ms whether it asked for 1 row or 500,
    // because the cost was the sort rather than the rows. With the ordering in
    // the index SQLite walks it and stops.
    //
    // Two of them, because a composite (status, project, updated_at) cannot
    // order by updated_at unless project is also pinned — for a fixed status
    // its rows are grouped by project first.
    "CREATE INDEX idx_mem_recent ON memories(status, updated_at DESC);
     CREATE INDEX idx_mem_project_recent ON memories(status, project, updated_at DESC);",
    // v4: how many times a fact has been independently restated.
    //
    // Confidence alone could not say it. The extractor produces a number per
    // statement, so a thing said once with conviction outranked a thing said
    // four times across four months, which is backwards.
    "ALTER TABLE memories ADD COLUMN corroborations INTEGER NOT NULL DEFAULT 0;",
    // v5: the vector itself.
    //
    // Deliberately outside COLS: a blob per row would be read by every listing
    // that never looks at it, and listings are the hot path. It is fetched
    // only by the one query that compares vectors.
    "ALTER TABLE memories ADD COLUMN embedding BLOB;",
    // v6: the transcript itself, in stretches, under the notes.
    //
    // A note is a pointer into the conversation it came from, and a fact with
    // no note near it is unreachable however deep the reader follows the
    // pointers. These are the same stretches extraction already reads, kept
    // so that recall can reach the source directly. Rebuildable from the
    // transcripts, so not exported; private spans are stripped before they
    // get here, the same as for extraction.
    "
    CREATE TABLE passages (
      id          INTEGER PRIMARY KEY,
      path        TEXT NOT NULL,
      chunk_start INTEGER NOT NULL,
      seq         INTEGER NOT NULL,
      project     TEXT,
      text        TEXT NOT NULL,
      embedding   BLOB,
      created_at  INTEGER NOT NULL,
      UNIQUE (path, chunk_start, seq)
    );
    CREATE INDEX idx_passages_project ON passages(project);
    CREATE VIRTUAL TABLE passages_fts USING fts5(
      text, content='passages', content_rowid='id', tokenize='porter unicode61'
    );
    ",
];

pub const KINDS: [&str; 3] = ["episodic", "semantic", "procedural"];
pub const SOURCES: [&str; 4] = ["extraction", "mcp", "import", "manual"];

const COLS: &str = "id, type, content, subject, project, agent, session_id, source, source_ref, \
                    confidence, status, superseded_by, version, event_at, created_at, updated_at, embedded, \
                    corroborations";

/// The injection query: the hot path at session start, so it is written once
/// and the gate explains this exact string.
const CONTEXT_SQL: &str = "SELECT id, type, content, subject, project, agent, session_id, source, \
     source_ref, confidence, status, superseded_by, version, event_at, created_at, updated_at, \
     embedded, corroborations FROM memories WHERE status='active' AND (project = ?1 OR project IS NULL) \
     ORDER BY updated_at DESC LIMIT 300";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Memory {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub content: String,
    pub subject: Option<String>,
    pub project: Option<String>,
    pub agent: String,
    pub session_id: Option<String>,
    pub source: String,
    pub source_ref: Option<String>,
    pub confidence: f64,
    pub status: String,
    pub superseded_by: Option<String>,
    pub version: i64,
    pub event_at: Option<i64>,
    pub created_at: i64,
    pub updated_at: i64,
    pub embedded: i64,
    /// Independent restatements seen since. Zero means "said once".
    #[serde(default)]
    pub corroborations: i64,
}

impl Memory {
    fn from_row(r: &Row) -> rusqlite::Result<Self> {
        Ok(Self {
            id: r.get(0)?,
            kind: r.get(1)?,
            content: r.get(2)?,
            subject: r.get(3)?,
            project: r.get(4)?,
            agent: r.get(5)?,
            session_id: r.get(6)?,
            source: r.get(7)?,
            source_ref: r.get(8)?,
            confidence: r.get(9)?,
            status: r.get(10)?,
            superseded_by: r.get(11)?,
            version: r.get(12)?,
            event_at: r.get(13)?,
            created_at: r.get(14)?,
            updated_at: r.get(15)?,
            embedded: r.get(16)?,
            corroborations: r.get(17)?,
        })
    }
}

fn default_kind() -> String {
    "semantic".into()
}
fn default_agent() -> String {
    "claude-code".into()
}
fn default_source() -> String {
    "manual".into()
}
fn default_confidence() -> f64 {
    0.7
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewMemory {
    pub content: String,
    #[serde(rename = "type", default = "default_kind")]
    pub kind: String,
    #[serde(default)]
    pub subject: Option<String>,
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default = "default_agent")]
    pub agent: String,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default = "default_source")]
    pub source: String,
    #[serde(default)]
    pub source_ref: Option<String>,
    #[serde(default = "default_confidence")]
    pub confidence: f64,
    #[serde(default)]
    pub event_at: Option<i64>,
}

impl NewMemory {
    pub fn new(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            kind: default_kind(),
            subject: None,
            project: None,
            agent: default_agent(),
            session_id: None,
            source: default_source(),
            source_ref: None,
            confidence: default_confidence(),
            event_at: None,
        }
    }

    /// Trust boundary: HTTP/MCP callers reach this with arbitrary JSON.
    pub fn validate(&self) -> Result<(), String> {
        if self.content.trim().is_empty() {
            return Err("content must not be empty".into());
        }
        if !KINDS.contains(&self.kind.as_str()) {
            return Err(format!("type must be one of {KINDS:?}"));
        }
        if !SOURCES.contains(&self.source.as_str()) {
            return Err(format!("source must be one of {SOURCES:?}"));
        }
        if !(0.0..=1.0).contains(&self.confidence) {
            return Err("confidence must be within 0.0..=1.0".into());
        }
        Ok(())
    }
}

#[derive(Debug, Default, Clone, Deserialize)]
pub struct ListFilter {
    pub project: Option<String>,
    #[serde(rename = "type")]
    pub kind: Option<String>,
    /// None = active only; "all" = any status; otherwise an exact status.
    pub status: Option<String>,
    pub limit: Option<i64>,
    pub offset: Option<i64>,
}

/// How far a transcript file has been read. `inode` catches the file being
/// replaced or truncated underneath us, which would otherwise make the offset
/// point into the middle of unrelated bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cursor {
    pub inode: Option<i64>,
    pub offset: u64,
    pub session_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Job {
    pub id: i64,
    pub kind: String,
    pub payload: serde_json::Value,
    pub status: String,
    pub attempts: i64,
    pub last_error: Option<String>,
    pub created_at: i64,
}

/// A stretch of transcript, findable on its own.
#[derive(Debug, Serialize, Deserialize)]
pub struct Passage {
    pub id: i64,
    pub path: String,
    pub chunk_start: i64,
    pub seq: i64,
    pub text: String,
    pub score: f64,
}

/// The grain of a passage: the same as the evidence a note hands back, so a
/// hit in either reads the same to whoever is answering.
pub const PASSAGE_CHARS: usize = 2_500;

/// Cut a rendered conversation into passages at turn boundaries.
///
/// A turn longer than PASSAGE_CHARS on its own is kept whole rather than cut
/// mid-sentence: a passage is for reading, and a sentence sliced in half is
/// worse than a passage that runs long.
pub fn split_passages(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for turn in text.split("\n\n") {
        if !cur.is_empty() && cur.chars().count() + turn.chars().count() > PASSAGE_CHARS {
            out.push(std::mem::take(&mut cur));
        }
        if !cur.is_empty() {
            cur.push_str("\n\n");
        }
        cur.push_str(turn);
    }
    if !cur.trim().is_empty() {
        out.push(cur);
    }
    out
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Hit {
    #[serde(flatten)]
    pub memory: Memory,
    pub score: f64,
}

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
        // The moment this store came into being. Transcripts older than it are
        // the user's history, which is a different thing from their current
        // work and is not read without being asked.
        store.conn.execute(
            "INSERT OR IGNORE INTO meta (key, value) VALUES ('history_at', ?1)",
            [now().to_string()],
        )?;
        Ok(store)
    }

    fn migrate(&mut self) -> rusqlite::Result<()> {
        let version: i64 = self
            .conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))?;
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

    // ---- mutations -------------------------------------------------------
    // The FTS5 index mirrors exactly the *active* rows. Every mutation below
    // is the single choke point that keeps that invariant (no triggers).

    pub fn insert(&mut self, new: NewMemory) -> rusqlite::Result<Memory> {
        let tx = self.conn.transaction()?;
        let m = insert_tx(&tx, new)?;
        tx.commit()?;
        Ok(m)
    }

    /// Replace `old_id` with a new memory: the old row keeps its content
    /// forever (that is the version history) but leaves the search index.
    pub fn supersede(&mut self, old_id: &str, new: NewMemory) -> rusqlite::Result<Option<Memory>> {
        let tx = self.conn.transaction()?;
        let Some(old) = indexed_row(&tx, old_id)? else {
            return Ok(None);
        };
        let m = insert_tx(&tx, new)?;
        tx.execute(
            "UPDATE memories SET status='superseded', superseded_by=?1, updated_at=?2 WHERE id=?3",
            params![m.id, now(), old_id],
        )?;
        old.unindex(&tx)?;
        tx.commit()?;
        Ok(Some(m))
    }

    /// Soft forget hides the memory; hard forget deletes it and its whole
    /// supersede chain (all versions of the same fact).
    pub fn forget(&mut self, id: &str, hard: bool) -> rusqlite::Result<bool> {
        let tx = self.conn.transaction()?;
        let Some(row) = indexed_row(&tx, id)? else {
            return Ok(false);
        };
        if hard {
            let chain = chain_rows(&tx, id)?;
            let ids: Vec<Value> = chain.iter().map(|r| Value::Text(r.id.clone())).collect();
            let holes = vec!["?"; ids.len()].join(",");
            for r in &chain {
                r.unindex(&tx)?;
            }
            // Break the chain links first so the deletes cannot trip the FK.
            tx.execute(
                &format!("UPDATE memories SET superseded_by=NULL WHERE id IN ({holes})"),
                params_from_iter(ids.iter()),
            )?;
            tx.execute(
                &format!("DELETE FROM memories WHERE id IN ({holes})"),
                params_from_iter(ids.iter()),
            )?;
        } else {
            tx.execute(
                "UPDATE memories SET status='forgotten', updated_at=?1 WHERE id=?2",
                params![now(), id],
            )?;
            row.unindex(&tx)?;
        }
        tx.commit()?;
        Ok(true)
    }

    /// Human correction: mutate in place and bump the version. A person fixing
    /// a typo should not spawn a new provenance record.
    pub fn edit(
        &mut self,
        id: &str,
        content: Option<String>,
        subject: Option<String>,
    ) -> rusqlite::Result<Option<Memory>> {
        let tx = self.conn.transaction()?;
        let Some(old) = indexed_row(&tx, id)? else {
            return Ok(None);
        };
        let content = content.unwrap_or_else(|| old.content.clone());
        let subject = subject
            .or_else(|| old.subject.clone())
            .filter(|s| !s.is_empty());
        tx.execute(
            "UPDATE memories SET content=?1, subject=?2, version=version+1, updated_at=?3, embedded=0 \
             WHERE id=?4",
            params![content, subject, now(), id],
        )?;
        old.unindex(&tx)?;
        if old.active {
            fts_add(&tx, old.rowid, &content, subject.as_deref())?;
        }
        let m = get_tx(&tx, id)?;
        tx.commit()?;
        Ok(m)
    }

    // ---- reads -----------------------------------------------------------

    pub fn get(&self, id: &str) -> rusqlite::Result<Option<Memory>> {
        get_tx(&self.conn, id)
    }

    /// Full supersede chain, oldest version first.
    pub fn chain(&self, id: &str) -> rusqlite::Result<Vec<Memory>> {
        let ids = chain_rows(&self.conn, id)?;
        let mut out = Vec::with_capacity(ids.len());
        for r in ids {
            if let Some(m) = get_tx(&self.conn, &r.id)? {
                out.push(m);
            }
        }
        Ok(out)
    }

    pub fn list(&self, f: &ListFilter) -> rusqlite::Result<Vec<Memory>> {
        let (sql, args) = list_sql(f);
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(args.iter()), Memory::from_row)?;
        rows.collect()
    }

    /// The plan SQLite picks for a listing.
    ///
    /// Exists for the performance gate, which asserts on the plan rather than
    /// on a stopwatch: "does this sort the whole table" is the same answer on
    /// every machine, and it is the question that caught a listing costing the
    /// same for one row as for five hundred.
    pub fn explain_list(&self, f: &ListFilter) -> rusqlite::Result<String> {
        let (sql, args) = list_sql(f);
        self.explain(&sql, args)
    }

    pub fn explain_context(&self, project: &str) -> rusqlite::Result<String> {
        self.explain(CONTEXT_SQL, vec![Value::Text(project.into())])
    }

    /// The values are bound even though the plan does not depend on them:
    /// SQLite will not prepare a statement whose placeholders are unaccounted
    /// for, and binding the real ones keeps this honest anyway.
    fn explain(&self, sql: &str, args: Vec<Value>) -> rusqlite::Result<String> {
        let mut stmt = self.conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))?;
        let rows = stmt.query_map(params_from_iter(args.iter()), |r| r.get::<_, String>(3))?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?.join("\n"))
    }
}

/// Built here rather than inline so the gate can explain the same SQL that
/// runs, instead of a copy of it that drifts.
fn list_sql(f: &ListFilter) -> (String, Vec<Value>) {
    {
        let mut sql = format!("SELECT {COLS} FROM memories WHERE 1=1");
        let mut args: Vec<Value> = Vec::new();
        match f.status.as_deref() {
            Some("all") => {}
            Some(s) => {
                sql.push_str(" AND status = ?");
                args.push(Value::Text(s.into()));
            }
            None => sql.push_str(" AND status = 'active'"),
        }
        if let Some(p) = &f.project {
            sql.push_str(" AND project = ?");
            args.push(Value::Text(p.clone()));
        }
        if let Some(k) = &f.kind {
            sql.push_str(" AND type = ?");
            args.push(Value::Text(k.clone()));
        }
        sql.push_str(" ORDER BY updated_at DESC LIMIT ? OFFSET ?");
        args.push(Value::Integer(f.limit.unwrap_or(50).clamp(1, 1000)));
        args.push(Value::Integer(f.offset.unwrap_or(0).max(0)));
        (sql, args)
    }
}

impl Store {
    /// Full-text search over active memories, ranked by bm25.
    /// Hybrid vector search arrives in M6; the signature already returns scores.
    pub fn search(&self, query: &str, f: &ListFilter) -> rusqlite::Result<Vec<Hit>> {
        let Some(match_expr) = fts_query(query) else {
            return Ok(Vec::new());
        };
        let cols = COLS
            .split(", ")
            .map(|c| format!("m.{c}"))
            .collect::<Vec<_>>()
            .join(", ");
        let mut sql = format!(
            "SELECT {cols}, -bm25(memories_fts) AS score \
             FROM memories_fts JOIN memories m ON m.rowid = memories_fts.rowid \
             WHERE memories_fts MATCH ?"
        );
        let mut args: Vec<Value> = vec![Value::Text(match_expr)];
        if let Some(p) = &f.project {
            // Unlike `list`, recall also returns global memories: "prefers pnpm"
            // has no project but still applies while working inside one.
            sql.push_str(" AND (m.project = ? OR m.project IS NULL)");
            args.push(Value::Text(p.clone()));
        }
        if let Some(k) = &f.kind {
            sql.push_str(" AND m.type = ?");
            args.push(Value::Text(k.clone()));
        }
        sql.push_str(" ORDER BY bm25(memories_fts) LIMIT ?");
        args.push(Value::Integer(f.limit.unwrap_or(30).clamp(1, 200)));

        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(args.iter()), |r| {
            Ok(Hit {
                memory: Memory::from_row(r)?,
                score: r.get(18)?,
            })
        })?;
        rows.collect()
    }

    // ---- ingest cursors --------------------------------------------------
    // One row per transcript file: how far we have read, and which file it was.

    /// How many memories should be searchable, and how many actually are.
    ///
    /// The index mirrors the active rows and is maintained by hand at one
    /// choke point rather than by triggers. That is the right trade for a
    /// mirror that has to follow supersede, but it means a bug anywhere near
    /// that point shows up as memories quietly not being found — which to the
    /// person using it is indistinguishable from having lost them.
    pub fn fts_drift(&self) -> rusqlite::Result<(i64, i64)> {
        let active = self.conn.query_row(
            "SELECT COUNT(*) FROM memories WHERE status = 'active'",
            [],
            |r| r.get(0),
        )?;
        // Not `COUNT(*) FROM memories_fts`: for an external-content table that
        // reads the content table and would report agreement no matter how
        // broken the index is. fts_vocab asks the index itself.
        //
        // A memory whose text tokenises to nothing would not appear here and
        // would read as drift. Rebuilding is cheap and idempotent, so the cost
        // of that is a redundant repair rather than a wrong answer.
        let indexed =
            self.conn
                .query_row("SELECT COUNT(DISTINCT doc) FROM fts_vocab", [], |r| {
                    r.get(0)
                })?;
        Ok((active, indexed))
    }

    /// Throw the index away and build it again from the active rows.
    pub fn fts_repair(&mut self) -> rusqlite::Result<i64> {
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT INTO memories_fts(memories_fts) VALUES ('delete-all')",
            [],
        )?;
        let rows: Vec<(i64, String, Option<String>)> = {
            let mut stmt =
                tx.prepare("SELECT rowid, content, subject FROM memories WHERE status = 'active'")?;
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<rusqlite::Result<_>>()?
        };
        let n = rows.len() as i64;
        for (rowid, content, subject) in rows {
            fts_add(&tx, rowid, &content, subject.as_deref())?;
        }
        tx.commit()?;
        Ok(n)
    }

    /// Keyword and meaning, merged.
    ///
    /// Reciprocal rank fusion rather than a weighted sum of scores: bm25 and
    /// cosine are not on the same scale and never will be, so blending the
    /// numbers means inventing a conversion rate between them. Blending the
    /// *positions* needs no such invention — a result both methods rank highly
    /// wins, and one that only keyword search can find still places.
    ///
    /// With no vectors this degrades to exactly the keyword search it replaced.
    pub fn hybrid_search(
        &self,
        query: &str,
        vector: Option<(&[f32], f32)>,
        f: &ListFilter,
    ) -> rusqlite::Result<Vec<Hit>> {
        const K: f64 = 60.0; // the usual damping: rank 1 is worth ~1.6× rank 10
        let limit = f.limit.unwrap_or(30).clamp(1, 200) as usize;

        let wide = ListFilter {
            limit: Some(limit as i64 * 3),
            ..f.clone()
        };
        let keyword = self.search(query, &wide)?;
        let Some((vector, floor)) = vector else {
            let mut keyword = keyword;
            keyword.truncate(limit);
            return Ok(keyword);
        };

        let semantic = self.nearest(vector, floor, f.project.as_deref(), limit * 3)?;

        let mut fused: std::collections::HashMap<String, f64> = std::collections::HashMap::new();
        for (rank, hit) in keyword.iter().enumerate() {
            *fused.entry(hit.memory.id.clone()).or_default() += 1.0 / (K + rank as f64 + 1.0);
        }
        for (rank, (id, _)) in semantic.iter().enumerate() {
            *fused.entry(id.clone()).or_default() += 1.0 / (K + rank as f64 + 1.0);
        }

        let mut ranked: Vec<(String, f64)> = fused.into_iter().collect();
        ranked.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        ranked.truncate(limit);

        // Rows the keyword pass already read are reused; only what semantics
        // added is fetched.
        let known: std::collections::HashMap<&str, &Hit> =
            keyword.iter().map(|h| (h.memory.id.as_str(), h)).collect();
        let mut out = Vec::with_capacity(ranked.len());
        for (id, score) in ranked {
            match known.get(id.as_str()) {
                Some(hit) => out.push(Hit {
                    memory: hit.memory.clone(),
                    score,
                }),
                None => {
                    if let Some(memory) = self.get(&id)? {
                        out.push(Hit { memory, score });
                    }
                }
            }
        }
        Ok(out)
    }

    /// Every row, every status, oldest first. Vectors are not included: they
    /// belong to one embedding model, and the importing side re-embeds.
    pub fn export_all(&self) -> rusqlite::Result<Vec<Memory>> {
        let mut st = self.conn.prepare(&format!(
            "SELECT {COLS} FROM memories ORDER BY created_at, id"
        ))?;
        let rows = st.query_map([], Memory::from_row)?;
        rows.collect()
    }

    /// Bring rows in as they were — ids, versions, status, supersede links —
    /// skipping any id already here, so importing twice changes nothing.
    /// Returns how many were added.
    ///
    /// Goes through the same choke point as every other write: a row lands in
    /// the search index exactly when it is active, and never otherwise.
    pub fn import(&mut self, rows: &[Memory]) -> rusqlite::Result<usize> {
        let tx = self.conn.transaction()?;
        // A supersede link points at a *later* row; whichever order the file
        // is in, some link is checked before its target exists.
        tx.execute_batch("PRAGMA defer_foreign_keys = ON")?;
        let mut added = 0;
        for m in rows {
            if get_tx(&tx, &m.id)?.is_some() {
                continue;
            }
            tx.execute(
                &format!(
                    "INSERT INTO memories ({COLS}) VALUES \
                     (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18)"
                ),
                params![
                    m.id,
                    m.kind,
                    m.content,
                    m.subject,
                    m.project,
                    m.agent,
                    m.session_id,
                    m.source,
                    m.source_ref,
                    m.confidence,
                    m.status,
                    m.superseded_by,
                    m.version,
                    m.event_at,
                    m.created_at,
                    m.updated_at,
                    0, // re-embedded here, by this store's own model
                    m.corroborations
                ],
            )?;
            if m.status == "active" {
                fts_add(
                    &tx,
                    tx.last_insert_rowid(),
                    &m.content,
                    m.subject.as_deref(),
                )?;
            }
            added += 1;
        }
        tx.commit()?;
        Ok(added)
    }

    /// Index one extraction chunk of a transcript as passages.
    ///
    /// The chunk is split at turn boundaries into pieces of about
    /// PASSAGE_CHARS — the same grain as the evidence a note points at, so a
    /// hit here reads like a hit there. Re-indexing a chunk replaces its
    /// pieces, which keeps a re-ingested transcript from doubling.
    pub fn index_passages(
        &mut self,
        path: &str,
        chunk_start: u64,
        project: Option<&str>,
        text: &str,
    ) -> rusqlite::Result<usize> {
        let tx = self.conn.transaction()?;
        // Old pieces leave the search index before the rows go, or FTS keeps
        // pointing at rowids that no longer exist.
        {
            let mut old =
                tx.prepare("SELECT id, text FROM passages WHERE path=?1 AND chunk_start=?2")?;
            let rows: Vec<(i64, String)> = old
                .query_map(params![path, chunk_start as i64], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })?
                .collect::<Result<_, _>>()?;
            for (id, t) in rows {
                tx.execute(
                    "INSERT INTO passages_fts(passages_fts, rowid, text) VALUES ('delete', ?1, ?2)",
                    params![id, t],
                )?;
            }
        }
        tx.execute(
            "DELETE FROM passages WHERE path=?1 AND chunk_start=?2",
            params![path, chunk_start as i64],
        )?;
        let ts = now();
        let mut n = 0;
        for (seq, piece) in split_passages(text).into_iter().enumerate() {
            tx.execute(
                "INSERT INTO passages (path, chunk_start, seq, project, text, created_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![path, chunk_start as i64, seq as i64, project, piece, ts],
            )?;
            tx.execute(
                "INSERT INTO passages_fts(rowid, text) VALUES (?1, ?2)",
                params![tx.last_insert_rowid(), piece],
            )?;
            n += 1;
        }
        tx.commit()?;
        Ok(n)
    }

    pub fn has_passages(&self, path: &str, chunk_start: u64) -> rusqlite::Result<bool> {
        let n: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM passages WHERE path=?1 AND chunk_start=?2",
            params![path, chunk_start as i64],
            |r| r.get(0),
        )?;
        Ok(n > 0)
    }

    pub fn unembedded_passages(&self, limit: i64) -> rusqlite::Result<Vec<(i64, String)>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, text FROM passages WHERE embedding IS NULL ORDER BY id LIMIT ?1",
        )?;
        let rows = stmt.query_map([limit], |r| Ok((r.get(0)?, r.get(1)?)))?;
        rows.collect()
    }

    pub fn set_passage_embedding(&self, id: i64, vector: &[f32]) -> rusqlite::Result<()> {
        self.conn.execute(
            "UPDATE passages SET embedding = ?2 WHERE id = ?1",
            params![id, encode_vector(vector)],
        )?;
        Ok(())
    }

    /// Passages nearest the question, by words and by meaning, fused the same
    /// way memories are. A floor on the vector side for the same reason as
    /// there: nearest is not the same as related.
    pub fn search_passages(
        &self,
        query: &str,
        vector: Option<(&[f32], f32)>,
        project: Option<&str>,
        limit: usize,
    ) -> rusqlite::Result<Vec<Passage>> {
        const K: f64 = 60.0;
        let wide = (limit * 3) as i64;

        let mut keyword: Vec<i64> = Vec::new();
        if let Some(q) = fts_query(query) {
            let mut sql = String::from(
                "SELECT p.id FROM passages_fts f JOIN passages p ON p.id = f.rowid \
                 WHERE passages_fts MATCH ?1",
            );
            let mut args: Vec<Value> = vec![Value::Text(q)];
            if let Some(pr) = project {
                sql.push_str(" AND (p.project = ?2 OR p.project IS NULL)");
                args.push(Value::Text(pr.into()));
            }
            sql.push_str(" ORDER BY bm25(passages_fts) LIMIT ");
            sql.push_str(&wide.to_string());
            let mut stmt = self.conn.prepare(&sql)?;
            keyword = stmt
                .query_map(params_from_iter(args.iter()), |r| r.get(0))?
                .collect::<Result<_, _>>()?;
        }

        let mut semantic: Vec<i64> = Vec::new();
        if let Some((v, floor)) = vector {
            let mut sql =
                String::from("SELECT id, embedding FROM passages WHERE embedding IS NOT NULL");
            let mut args: Vec<Value> = Vec::new();
            if let Some(pr) = project {
                sql.push_str(" AND (project = ? OR project IS NULL)");
                args.push(Value::Text(pr.into()));
            }
            let mut stmt = self.conn.prepare(&sql)?;
            let floor = floor_override().unwrap_or(floor);
            let mut scored: Vec<(i64, f32)> = stmt
                .query_map(params_from_iter(args.iter()), |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, Vec<u8>>(1)?))
                })?
                .filter_map(|row| {
                    let (id, blob) = row.ok()?;
                    let score = dot(v, &decode_vector(&blob));
                    (score >= floor).then_some((id, score))
                })
                .collect();
            scored.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
            semantic = scored
                .into_iter()
                .take(wide as usize)
                .map(|(id, _)| id)
                .collect();
        }

        let mut fused: std::collections::HashMap<i64, f64> = std::collections::HashMap::new();
        for (rank, id) in keyword.iter().enumerate() {
            *fused.entry(*id).or_default() += 1.0 / (K + rank as f64 + 1.0);
        }
        for (rank, id) in semantic.iter().enumerate() {
            *fused.entry(*id).or_default() += 1.0 / (K + rank as f64 + 1.0);
        }
        let mut ranked: Vec<(i64, f64)> = fused.into_iter().collect();
        ranked.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        ranked.truncate(limit);

        let mut out = Vec::with_capacity(ranked.len());
        for (id, score) in ranked {
            let row = self.conn.query_row(
                "SELECT id, path, chunk_start, seq, text FROM passages WHERE id=?1",
                [id],
                |r| {
                    Ok(Passage {
                        id: r.get(0)?,
                        path: r.get(1)?,
                        chunk_start: r.get(2)?,
                        seq: r.get(3)?,
                        text: r.get(4)?,
                        score,
                    })
                },
            )?;
            out.push(row);
        }
        Ok(out)
    }

    /// How much of the store is searchable by meaning.
    pub fn embedding_coverage(&self) -> rusqlite::Result<(i64, i64)> {
        let total = self.conn.query_row(
            "SELECT COUNT(*) FROM memories WHERE status='active'",
            [],
            |r| r.get(0),
        )?;
        let embedded = self.conn.query_row(
            "SELECT COUNT(*) FROM memories WHERE status='active' AND embedding IS NOT NULL",
            [],
            |r| r.get(0),
        )?;
        Ok((embedded, total))
    }

    /// Memories with no vector yet, oldest first so a backlog drains in the
    /// order it arrived.
    pub fn unembedded(&self, limit: i64) -> rusqlite::Result<Vec<(String, String)>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, COALESCE(subject || '. ', '') || content FROM memories \
             WHERE embedding IS NULL AND status != 'forgotten' ORDER BY created_at LIMIT ?1",
        )?;
        let rows = stmt.query_map([limit], |r| Ok((r.get(0)?, r.get(1)?)))?;
        rows.collect()
    }

    pub fn set_embedding(&self, id: &str, vector: &[f32]) -> rusqlite::Result<()> {
        self.conn.execute(
            "UPDATE memories SET embedding = ?2, embedded = 1 WHERE id = ?1",
            params![id, encode_vector(vector)],
        )?;
        Ok(())
    }

    /// Drop every vector, for when the embedding model changes and the old
    /// ones stop being comparable to the new ones.
    pub fn clear_embeddings(&self) -> rusqlite::Result<usize> {
        self.conn
            .execute("UPDATE passages SET embedding = NULL", [])?;
        self.conn
            .execute("UPDATE memories SET embedding = NULL, embedded = 0", [])
    }

    /// Nearest active memories by cosine similarity.
    ///
    /// A full scan, on purpose. Vectors are unit-length so similarity is a dot
    /// product, and at 256 dimensions a 50,000-memory store is 51 MB to read
    /// and a few million multiply-adds. Measured at 3.5 ms over 20,000
    /// memories, against a 30 ms budget — cheaper than carrying a vector
    /// index, which means a dependency and a second structure to keep
    /// consistent with the rows.
    ///
    /// ponytail: revisit at ~100k memories, where the scan stops being free.
    /// The answer then is probably `turbovec` (Rust, MIT, TurboQuant
    /// quantisation, brute force over compressed vectors) rather than
    /// sqlite-vec: it is a plain crate instead of a C extension, so it
    /// cross-compiles to every release target without a C toolchain, and 2-bit
    /// compression puts 100k vectors in ~6 MB where f32 needs ~98 MB — the
    /// difference between fitting the idle budget and abandoning it.
    ///
    /// Two things to measure before believing any of that. Its published
    /// gains are at 1536 dimensions and its own README says 2-bit accuracy
    /// varies with dimensionality, so it wants checking at our 256. And it
    /// holds its index resident, where this holds nothing between queries —
    /// that is a change of storage architecture, not a change of dependency.
    pub fn nearest(
        &self,
        query: &[f32],
        floor: f32,
        project: Option<&str>,
        limit: usize,
    ) -> rusqlite::Result<Vec<(String, f32)>> {
        let mut sql = String::from(
            "SELECT id, embedding FROM memories WHERE status='active' AND embedding IS NOT NULL",
        );
        let mut args: Vec<Value> = Vec::new();
        if let Some(p) = project {
            // Same rule as recall: a memory with no project still applies.
            sql.push_str(" AND (project = ? OR project IS NULL)");
            args.push(Value::Text(p.into()));
        }
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(args.iter()), |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?))
        })?;

        // Nearest is not the same as related. Without a floor this always
        // returns something — ask about a topic the store knows nothing about
        // and it hands back the least-unrelated rows it has, which then place
        // in the fused ranking and read as answers. Keyword search has no such
        // failure mode: no match means no result, and vectors have to be held
        // to the same standard.
        let floor = floor_override().unwrap_or(floor);
        let mut scored: Vec<(String, f32)> = rows
            .filter_map(|row| {
                let (id, blob) = row.ok()?;
                let score = dot(query, &decode_vector(&blob));
                (score >= floor).then_some((id, score))
            })
            .collect();
        scored.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        scored.truncate(limit);
        Ok(scored)
    }

    /// Small key/value settings that belong to the store rather than to the
    /// config file, because the daemon has to read them on the ingest path.
    pub fn meta_get(&self, key: &str) -> rusqlite::Result<Option<String>> {
        self.conn
            .query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0))
            .optional()
    }

    pub fn meta_set(&self, key: &str, value: &str) -> rusqlite::Result<()> {
        self.conn.execute(
            "INSERT INTO meta (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            [key, value],
        )?;
        Ok(())
    }

    /// Send every cursor back to the start of its file, so transcripts that
    /// were skipped get read from the top on the next pass. Used when someone
    /// opts into distilling history after having declined it.
    pub fn rewind_cursors(&self) -> rusqlite::Result<usize> {
        self.conn
            .execute("UPDATE ingest_cursors SET offset = 0", [])
    }

    pub fn cursor(&self, path: &str) -> rusqlite::Result<Option<Cursor>> {
        self.conn
            .query_row(
                "SELECT inode, offset, session_id FROM ingest_cursors WHERE path=?1",
                [path],
                |r| {
                    Ok(Cursor {
                        inode: r.get(0)?,
                        offset: r.get::<_, i64>(1)? as u64,
                        session_id: r.get(2)?,
                    })
                },
            )
            .optional()
    }

    pub fn set_cursor(&self, path: &str, c: &Cursor) -> rusqlite::Result<()> {
        self.conn.execute(
            "INSERT INTO ingest_cursors (path, inode, offset, session_id, updated_at) \
             VALUES (?1,?2,?3,?4,?5) \
             ON CONFLICT(path) DO UPDATE SET inode=?2, offset=?3, session_id=?4, updated_at=?5",
            params![path, c.inode, c.offset as i64, c.session_id, now()],
        )?;
        Ok(())
    }

    /// Files we are following, oldest touch first.
    pub fn cursors(&self) -> rusqlite::Result<Vec<(String, Cursor, i64)>> {
        let mut stmt = self.conn.prepare(
            "SELECT path, inode, offset, session_id, updated_at FROM ingest_cursors \
             ORDER BY updated_at",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                Cursor {
                    inode: r.get(1)?,
                    offset: r.get::<_, i64>(2)? as u64,
                    session_id: r.get(3)?,
                },
                r.get::<_, i64>(4)?,
            ))
        })?;
        rows.collect()
    }

    // ---- job queue -------------------------------------------------------

    pub fn enqueue(&self, kind: &str, payload: &serde_json::Value) -> rusqlite::Result<i64> {
        let ts = now();
        self.conn.execute(
            "INSERT INTO jobs (kind, payload, status, created_at, updated_at) \
             VALUES (?1, ?2, 'queued', ?3, ?3)",
            params![kind, payload.to_string(), ts],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    /// Take the next due job of a kind and mark it running.
    ///
    /// Claiming and counting the attempt in one statement means a crash mid-job
    /// cannot produce an infinite retry: the attempt is already recorded.
    pub fn claim_job(&self, kind: &str) -> rusqlite::Result<Option<Job>> {
        self.conn
            .query_row(
                "UPDATE jobs SET status='running', attempts=attempts+1, updated_at=?1 \
                 WHERE id = (SELECT id FROM jobs WHERE kind=?2 AND status='queued' \
                             AND (run_after IS NULL OR run_after <= ?1) ORDER BY id LIMIT 1) \
                 RETURNING id, kind, payload, status, attempts, last_error, created_at",
                params![now(), kind],
                |r| {
                    Ok(Job {
                        id: r.get(0)?,
                        kind: r.get(1)?,
                        payload: serde_json::from_str(&r.get::<_, String>(2)?).unwrap_or_default(),
                        status: r.get(3)?,
                        attempts: r.get(4)?,
                        last_error: r.get(5)?,
                        created_at: r.get(6)?,
                    })
                },
            )
            .optional()
    }

    pub fn finish_job(&self, id: i64, error: Option<&str>) -> rusqlite::Result<()> {
        self.conn.execute(
            "UPDATE jobs SET status='done', last_error=?2, updated_at=?3 WHERE id=?1",
            params![id, error, now()],
        )?;
        Ok(())
    }

    /// Push a failed job back onto the queue with exponential backoff, or park
    /// it as an error once it has had enough tries.
    pub fn fail_job(&self, id: i64, error: &str, give_up: bool) -> rusqlite::Result<()> {
        let attempts: i64 =
            self.conn
                .query_row("SELECT attempts FROM jobs WHERE id=?1", [id], |r| r.get(0))?;
        let backoff = 60 * 2i64.saturating_pow(attempts.clamp(0, 8) as u32);
        self.conn.execute(
            "UPDATE jobs SET status=?2, last_error=?3, run_after=?4, updated_at=?5 WHERE id=?1",
            params![
                id,
                if give_up { "error" } else { "queued" },
                error,
                now() + backoff,
                now()
            ],
        )?;
        Ok(())
    }

    /// The active memory on this topic, if there is one. Subject plus type plus
    /// project is what identifies "the same fact, restated".
    pub fn find_by_subject(
        &self,
        subject: &str,
        kind: &str,
        project: Option<&str>,
    ) -> rusqlite::Result<Option<Memory>> {
        let sql = format!(
            "SELECT {COLS} FROM memories WHERE status='active' AND subject=?1 AND type=?2 \
             AND project IS ?3 ORDER BY updated_at DESC LIMIT 1"
        );
        self.conn
            .query_row(&sql, params![subject, kind, project], |r| {
                Memory::from_row(r)
            })
            .optional()
    }

    /// The memories worth putting in front of an agent at the start of a
    /// session, best first.
    ///
    /// Ranking is deterministic and cheap on purpose: this runs while the user
    /// waits for their prompt, so it must never call a model or the network.
    /// Semantic and procedural memories lead because they stay true; episodic
    /// ones follow, newest first, and only a few — what happened in March is
    /// rarely what you need today.
    pub fn context_for(&self, project: &str, budget_chars: usize) -> rusqlite::Result<Vec<Memory>> {
        let mut stmt = self.conn.prepare(CONTEXT_SQL)?;
        let rows = stmt.query_map(params![project], Memory::from_row)?;
        let mut candidates: Vec<Memory> = rows.collect::<rusqlite::Result<_>>()?;

        // Scored in Rust rather than SQL: EXP() needs a SQLite built with math
        // functions, and this way the ranking is directly testable.
        let now = now();
        candidates.sort_by(|a, b| {
            context_score(b, now)
                .partial_cmp(&context_score(a, now))
                .unwrap_or(std::cmp::Ordering::Equal)
        });

        let mut out = Vec::new();
        let mut used = 0;
        let mut episodic = 0;
        for m in candidates {
            // A handful of recent episodes is orientation; a wall of them is
            // noise competing with the facts that stay true.
            if m.kind == "episodic" {
                episodic += 1;
                if episodic > 3 {
                    continue;
                }
            }
            let cost = m.content.chars().count() + 8;
            if used + cost > budget_chars {
                break;
            }
            used += cost;
            out.push(m);
        }
        Ok(out)
    }

    /// Projects that have memories, for the dashboard's filter.
    pub fn projects(&self) -> rusqlite::Result<Vec<String>> {
        let mut stmt = self.conn.prepare(
            "SELECT DISTINCT project FROM memories \
             WHERE status='active' AND project IS NOT NULL ORDER BY project",
        )?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        rows.collect()
    }

    /// Put a parked job back in the queue, clearing its backoff.
    pub fn retry_job(&self, id: i64) -> rusqlite::Result<bool> {
        let n = self.conn.execute(
            "UPDATE jobs SET status='queued', attempts=0, run_after=NULL, updated_at=?2 \
             WHERE id=?1 AND status='error'",
            params![id, now()],
        )?;
        Ok(n > 0)
    }

    /// Seeing the same fact again is weak evidence it is true.
    /// Record that a fact already known was said again, and raise how much it
    /// is trusted.
    ///
    /// Replaces taking the larger of the two numbers, which meant a thing said
    /// once with conviction outranked a thing said four times over four
    /// months. Repetition is evidence; the extractor's per-statement guess is
    /// only ever an opinion about one telling.
    pub fn corroborate(&mut self, id: &str, incoming: f64) -> rusqlite::Result<f64> {
        let tx = self.conn.transaction()?;
        let current: f64 =
            tx.query_row("SELECT confidence FROM memories WHERE id=?1", [id], |r| {
                r.get(0)
            })?;
        let raised = corroborated(current, incoming);
        tx.execute(
            "UPDATE memories SET confidence=?2, corroborations=corroborations+1, updated_at=?3 \
             WHERE id=?1",
            params![id, raised, now()],
        )?;
        tx.commit()?;
        Ok(raised)
    }

    pub fn jobs(&self, status: Option<&str>, limit: i64) -> rusqlite::Result<Vec<Job>> {
        let mut sql = String::from(
            "SELECT id, kind, payload, status, attempts, last_error, created_at FROM jobs",
        );
        let mut args: Vec<Value> = Vec::new();
        if let Some(s) = status {
            sql.push_str(" WHERE status = ?");
            args.push(Value::Text(s.into()));
        }
        sql.push_str(" ORDER BY id LIMIT ?");
        args.push(Value::Integer(limit.clamp(1, 1000)));
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(args.iter()), |r| {
            Ok(Job {
                id: r.get(0)?,
                kind: r.get(1)?,
                payload: serde_json::from_str(&r.get::<_, String>(2)?).unwrap_or_default(),
                status: r.get(3)?,
                attempts: r.get(4)?,
                last_error: r.get(5)?,
                created_at: r.get(6)?,
            })
        })?;
        rows.collect()
    }

    pub fn counts(&self) -> rusqlite::Result<serde_json::Value> {
        let mut by_type = serde_json::Map::new();
        let mut stmt = self
            .conn
            .prepare("SELECT type, COUNT(*) FROM memories WHERE status='active' GROUP BY type")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
        for row in rows {
            let (t, n) = row?;
            by_type.insert(t, n.into());
        }
        let total: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM memories WHERE status='active'",
            [],
            |r| r.get(0),
        )?;
        let queued: i64 =
            self.conn
                .query_row("SELECT COUNT(*) FROM jobs WHERE status='queued'", [], |r| {
                    r.get(0)
                })?;
        let errors: i64 =
            self.conn
                .query_row("SELECT COUNT(*) FROM jobs WHERE status='error'", [], |r| {
                    r.get(0)
                })?;
        Ok(serde_json::json!({
            "memories": { "total": total, "by_type": by_type },
            "jobs": { "queued": queued, "error": errors },
        }))
    }
}

// ---- internals -----------------------------------------------------------

/// A row's identity in the FTS index: what must be handed back to FTS5 to
/// delete it (external-content tables cannot look the old values up).
struct IndexedRow {
    id: String,
    rowid: i64,
    content: String,
    subject: Option<String>,
    active: bool,
}

impl IndexedRow {
    fn unindex(&self, tx: &Connection) -> rusqlite::Result<()> {
        if self.active {
            fts_remove(tx, self.rowid, &self.content, self.subject.as_deref())?;
        }
        Ok(())
    }
}

fn indexed_row(tx: &Connection, id: &str) -> rusqlite::Result<Option<IndexedRow>> {
    tx.query_row(
        "SELECT rowid, content, subject, status FROM memories WHERE id=?1",
        [id],
        |r| {
            Ok(IndexedRow {
                id: id.to_string(),
                rowid: r.get(0)?,
                content: r.get(1)?,
                subject: r.get(2)?,
                active: r.get::<_, String>(3)? == "active",
            })
        },
    )
    .optional()
}

fn insert_tx(tx: &Connection, new: NewMemory) -> rusqlite::Result<Memory> {
    let ts = now();
    let m = Memory {
        id: Uuid::now_v7().to_string(),
        kind: new.kind,
        content: new.content,
        subject: new.subject.filter(|s| !s.is_empty()),
        project: new.project,
        agent: new.agent,
        session_id: new.session_id,
        source: new.source,
        source_ref: new.source_ref,
        confidence: new.confidence,
        status: "active".into(),
        superseded_by: None,
        version: 1,
        event_at: new.event_at,
        created_at: ts,
        updated_at: ts,
        embedded: 0,
        corroborations: 0,
    };
    tx.execute(
        &format!(
            "INSERT INTO memories ({COLS}) VALUES \
             (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18)"
        ),
        params![
            m.id,
            m.kind,
            m.content,
            m.subject,
            m.project,
            m.agent,
            m.session_id,
            m.source,
            m.source_ref,
            m.confidence,
            m.status,
            m.superseded_by,
            m.version,
            m.event_at,
            m.created_at,
            m.updated_at,
            m.embedded,
            m.corroborations
        ],
    )?;
    fts_add(tx, tx.last_insert_rowid(), &m.content, m.subject.as_deref())?;
    Ok(m)
}

fn get_tx(conn: &Connection, id: &str) -> rusqlite::Result<Option<Memory>> {
    conn.query_row(
        &format!("SELECT {COLS} FROM memories WHERE id=?1"),
        [id],
        Memory::from_row,
    )
    .optional()
}

/// Every version of one fact, oldest first: walk back to the root, then forward.
fn chain_rows(conn: &Connection, id: &str) -> rusqlite::Result<Vec<IndexedRow>> {
    let mut root = id.to_string();
    let mut seen = std::collections::HashSet::new();
    while seen.insert(root.clone()) {
        let prev: Option<String> = conn
            .query_row(
                "SELECT id FROM memories WHERE superseded_by=?1",
                [&root],
                |r| r.get(0),
            )
            .optional()?;
        match prev {
            Some(p) => root = p,
            None => break,
        }
    }
    let mut out = Vec::new();
    let mut cursor = Some(root);
    let mut walked = std::collections::HashSet::new();
    while let Some(cur) = cursor {
        if !walked.insert(cur.clone()) {
            break;
        }
        let Some(row) = indexed_row(conn, &cur)? else {
            break;
        };
        cursor = conn
            .query_row(
                "SELECT superseded_by FROM memories WHERE id=?1",
                [&cur],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten();
        out.push(row);
    }
    Ok(out)
}

fn fts_add(
    tx: &Connection,
    rowid: i64,
    content: &str,
    subject: Option<&str>,
) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT INTO memories_fts(rowid, content, subject) VALUES (?1, ?2, ?3)",
        params![rowid, content, subject],
    )?;
    Ok(())
}

fn fts_remove(
    tx: &Connection,
    rowid: i64,
    content: &str,
    subject: Option<&str>,
) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT INTO memories_fts(memories_fts, rowid, content, subject) VALUES ('delete', ?1, ?2, ?3)",
        params![rowid, content, subject],
    )?;
    Ok(())
}

/// User text → a safe FTS5 MATCH expression. Every term is quoted so that
/// FTS5 operators in user input are data, not syntax. OR-joined: bm25 already
/// ranks documents matching more terms higher, and AND returns empty too often
/// for natural-language queries.
/// Words carried by nearly every sentence, which therefore say nothing about
/// which sentence is wanted.
///
/// English only, like the extraction prompt. A stemmer or a stopword-aware
/// tokeniser would be the general answer; this is the version that fits in a
/// constant and fixes the failure that matters.
const STOPWORDS: &[&str] = &[
    "a", "about", "all", "am", "an", "and", "any", "are", "as", "at", "be", "been", "but", "by",
    "can", "did", "do", "does", "for", "from", "get", "had", "has", "have", "how", "i", "if", "in",
    "is", "it", "its", "me", "my", "no", "not", "of", "on", "or", "our", "out", "so", "some",
    "than", "that", "the", "their", "them", "then", "there", "these", "they", "this", "to", "up",
    "us", "was", "we", "were", "what", "when", "where", "which", "who", "why", "will", "with",
    "would", "you", "your",
];

/// Turn a question into an FTS match expression.
///
/// Stopwords are dropped, and that is not tidiness. Joining every token with
/// OR meant "what is the airspeed of a swallow" matched most of the store
/// through "the" and "is" — so a question about something never discussed came
/// back with five confident-looking answers, and "nothing is known about that"
/// was an answer the search could not give. Ranking did not save it: bm25
/// orders the results, it does not decide whether there should be any.
///
/// When nothing but stopwords remains the keyword channel returns nothing,
/// which is correct. Meaning is the vector channel's job.
fn fts_query(raw: &str) -> Option<String> {
    let terms: Vec<String> = raw
        .split(|c: char| !c.is_alphanumeric() && c != '\'' && c != '-')
        .filter(|t| t.chars().any(|c| c.is_alphanumeric()))
        .filter(|t| !STOPWORDS.contains(&t.to_lowercase().as_str()))
        .map(|t| format!("\"{}\"", t.replace('"', "\"\"")))
        .collect();
    (!terms.is_empty()).then(|| terms.join(" OR "))
}

/// How much a memory deserves a place in a session's opening context.
///
/// Confidence dominates, recency tilts, and lasting facts outrank episodes —
/// "prefers pnpm" is worth more at the start of a session than "on Tuesday we
/// debugged the CI cache", however recent the latter is.
/// Confidence after one more independent telling.
///
/// Each corroboration closes a third of the remaining distance to certainty,
/// so the fourth telling adds less than the second and nothing ever reaches
/// 1.0. That ceiling is the honest part: a transcript is evidence that
/// something was said, never proof that it is true, and a memory that claimed
/// certainty would be lying about where it came from.
///
/// Deliberately a ratchet. The counterweight is not a matching decrement —
/// there is no event in this system that means "less true" — it is supersede,
/// which removes the old claim from recall entirely, and recency, which the
/// context score already applies.
fn corroborated(current: f64, incoming: f64) -> f64 {
    const CEILING: f64 = 0.98;
    const STEP: f64 = 1.0 / 3.0;
    let base = current.max(incoming).clamp(0.0, CEILING);
    base + (CEILING - base) * STEP
}

/// A hand-set floor, for trying a different model without a rebuild.
///
/// The floor normally comes from the backend, because the two do not share a
/// scale: an API embedding scores a good match around 0.6–0.8, while averaged
/// token vectors put the same match near 0.3. One global constant would have
/// rejected almost everything the local table ever matched.
fn floor_override() -> Option<f32> {
    std::env::var("NOESIS_EMBED_FLOOR").ok()?.parse().ok()
}

fn encode_vector(v: &[f32]) -> Vec<u8> {
    v.iter().flat_map(|f| f.to_le_bytes()).collect()
}

fn decode_vector(bytes: &[u8]) -> Vec<f32> {
    let (quads, _) = bytes.as_chunks::<4>();
    quads.iter().copied().map(f32::from_le_bytes).collect()
}

/// Cosine similarity, given both sides are stored unit-length.
fn dot(a: &[f32], b: &[f32]) -> f32 {
    // A vector written by a different model has a different width; scoring it
    // against this query would compare unrelated numbers.
    if a.len() != b.len() {
        return f32::MIN;
    }
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

fn context_score(m: &Memory, now: i64) -> f64 {
    const HALF_LIFE_DAYS: f64 = 60.0;
    let age_days = ((now - m.updated_at).max(0) as f64) / 86_400.0;
    let recency = 0.70 + 0.30 * (-age_days / HALF_LIFE_DAYS).exp();
    let kind = match m.kind.as_str() {
        "semantic" | "procedural" => 1.0,
        _ => 0.55,
    };
    // Curated memories outrank passively extracted ones at equal confidence.
    let curated = if m.source == "mcp" || m.source == "manual" {
        1.1
    } else {
        1.0
    };
    m.confidence * recency * kind * curated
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
    use std::sync::atomic::{AtomicU32, Ordering};

    static N: AtomicU32 = AtomicU32::new(0);

    fn store() -> Store {
        let dir = std::env::temp_dir().join(format!(
            "noesis-test-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        Store::open(&dir.join("t.db")).unwrap()
    }

    fn hits(s: &Store, q: &str) -> Vec<String> {
        s.search(q, &ListFilter::default())
            .unwrap()
            .into_iter()
            .map(|h| h.memory.content)
            .collect()
    }

    #[test]
    /// The other half of the performance gate: proof that its assertion can
    /// fail. A check that passes whether or not the thing it guards is present
    /// guards nothing, which is a mistake worth only making once.
    fn the_listing_index_is_what_keeps_the_sort_away() {
        let mut s = store();
        for i in 0..500 {
            s.insert(NewMemory::new(format!("note {i}"))).unwrap();
        }
        let with = s.explain_list(&ListFilter::default()).unwrap();
        assert!(
            !with.contains("TEMP B-TREE"),
            "plan with the index:\n{with}"
        );

        s.conn.execute_batch("DROP INDEX idx_mem_recent").unwrap();
        let without = s.explain_list(&ListFilter::default()).unwrap();
        assert!(
            without.contains("TEMP B-TREE"),
            "dropping the index must bring the sort back, or the gate is \
             asserting something that was never in question:\n{without}"
        );
    }

    #[test]
    /// The point of the change: repetition has to be able to outweigh one
    /// confident telling, because the extractor's number is an opinion about a
    /// single statement and repetition is evidence. It should take several
    /// tellings, though — one confident statement is evidence too.
    fn repetition_eventually_outweighs_one_confident_telling() {
        let mut s = store();
        let mut sure = NewMemory::new("the deploy pipeline runs on GitHub Actions");
        sure.confidence = 0.92;
        let sure = s.insert(sure).unwrap();

        let mut hedged = NewMemory::new("the team stands up at 10:15");
        hedged.confidence = 0.60;
        let hedged = s.insert(hedged).unwrap();
        let sure = s.get(&sure.id).unwrap().unwrap();

        // One restatement is not enough to overtake conviction.
        let after_one = s.corroborate(&hedged.id, 0.60).unwrap();
        assert!(after_one < sure.confidence, "{after_one:.3}");

        // Persistence is.
        let mut told = 1;
        while s.get(&hedged.id).unwrap().unwrap().confidence <= sure.confidence {
            s.corroborate(&hedged.id, 0.60).unwrap();
            told += 1;
            assert!(
                told < 20,
                "repetition never caught up, which defeats the point"
            );
        }
        let hedged = s.get(&hedged.id).unwrap().unwrap();
        assert_eq!(hedged.corroborations, told);
        assert_eq!(
            told, 5,
            "the calibration, pinned so a change to it is deliberate"
        );
    }

    #[test]
    /// A memory extracted from a transcript is evidence that something was
    /// said, never proof that it is true, so certainty is unreachable however
    /// often it is repeated.
    fn corroboration_approaches_certainty_without_arriving() {
        let mut c = 0.5;
        for _ in 0..200 {
            c = corroborated(c, 0.5);
            assert!(c < 1.0, "confidence reached {c}");
        }
        assert!(c > 0.97, "but it should get close: {c}");

        // Diminishing: the second telling adds less than the first.
        let first = corroborated(0.5, 0.5) - 0.5;
        let second = corroborated(corroborated(0.5, 0.5), 0.5) - corroborated(0.5, 0.5);
        assert!(second < first);
    }

    #[test]
    /// Asking about something never discussed has to come back empty. Joining
    /// every token with OR meant "the" and "is" matched most of the store, so
    /// the answer to an unrelated question was five confident-looking rows.
    fn a_question_about_nothing_we_know_returns_nothing() {
        let mut s = store();
        for text in [
            "the deploy pipeline runs on GitHub Actions",
            "the user prefers pnpm over npm",
            "budget is $70K with the deadline in May",
        ] {
            s.insert(NewMemory::new(text)).unwrap();
        }
        assert!(hits(&s, "what is the airspeed of a swallow").is_empty());
        assert!(hits(&s, "what about the thing that is on it").is_empty());

        // And the words that carry meaning still work.
        assert_eq!(hits(&s, "what is the deploy pipeline").len(), 1);
    }

    #[test]
    fn insert_is_searchable() {
        let mut s = store();
        s.insert(NewMemory::new("budget is $50K")).unwrap();
        assert_eq!(hits(&s, "budget"), vec!["budget is $50K"]);
        assert!(hits(&s, "unrelated").is_empty());
    }

    #[test]
    fn supersede_replaces_not_appends() {
        let mut s = store();
        let old = s.insert(NewMemory::new("budget is $50K")).unwrap();
        let new = s
            .supersede(&old.id, NewMemory::new("budget is $70K"))
            .unwrap()
            .unwrap();

        // Only the new fact is findable; the old one survives as history.
        assert_eq!(hits(&s, "budget"), vec!["budget is $70K"]);
        let old = s.get(&old.id).unwrap().unwrap();
        assert_eq!(old.status, "superseded");
        assert_eq!(old.superseded_by.as_deref(), Some(new.id.as_str()));

        // The chain reads oldest → newest from either end.
        let chain: Vec<String> = s
            .chain(&new.id)
            .unwrap()
            .into_iter()
            .map(|m| m.content)
            .collect();
        assert_eq!(chain, vec!["budget is $50K", "budget is $70K"]);
        assert_eq!(s.chain(&old.id).unwrap().len(), 2);
    }

    #[test]
    fn supersede_missing_id_is_none() {
        let mut s = store();
        assert!(s.supersede("nope", NewMemory::new("x")).unwrap().is_none());
    }

    #[test]
    fn forget_soft_hides_but_keeps() {
        let mut s = store();
        let m = s.insert(NewMemory::new("uses pnpm")).unwrap();
        assert!(s.forget(&m.id, false).unwrap());
        assert!(hits(&s, "pnpm").is_empty());
        assert_eq!(s.get(&m.id).unwrap().unwrap().status, "forgotten");
        assert!(!s.forget("nope", false).unwrap());
    }

    #[test]
    fn forget_hard_removes_whole_chain() {
        let mut s = store();
        let a = s.insert(NewMemory::new("budget is $50K")).unwrap();
        let b = s
            .supersede(&a.id, NewMemory::new("budget is $70K"))
            .unwrap()
            .unwrap();
        let c = s
            .supersede(&b.id, NewMemory::new("budget is $90K"))
            .unwrap()
            .unwrap();

        assert!(s.forget(&c.id, true).unwrap());
        for id in [&a.id, &b.id, &c.id] {
            assert!(s.get(id).unwrap().is_none(), "row {id} should be gone");
        }
        assert!(hits(&s, "budget").is_empty());
    }

    #[test]
    fn edit_reindexes_in_place() {
        let mut s = store();
        let m = s.insert(NewMemory::new("prefers npm")).unwrap();
        let edited = s
            .edit(
                &m.id,
                Some("prefers pnpm".into()),
                Some("package manager".into()),
            )
            .unwrap()
            .unwrap();

        assert_eq!(edited.version, 2);
        assert_eq!(edited.embedded, 0);
        assert_eq!(edited.id, m.id, "edit must not spawn a new record");
        assert_eq!(hits(&s, "pnpm"), vec!["prefers pnpm"]);
        assert!(
            hits(&s, "npm").is_empty(),
            "stale text must leave the index"
        );
        assert_eq!(hits(&s, "package manager"), vec!["prefers pnpm"]);
    }

    #[test]
    fn edit_of_forgotten_row_stays_out_of_index() {
        let mut s = store();
        let m = s.insert(NewMemory::new("secret note")).unwrap();
        s.forget(&m.id, false).unwrap();
        s.edit(&m.id, Some("secret redacted".into()), None).unwrap();
        assert!(hits(&s, "secret").is_empty());
    }

    #[test]
    fn list_filters_and_defaults_to_active() {
        let mut s = store();
        let mut a = NewMemory::new("project fact");
        a.project = Some("/tmp/p1".into());
        a.kind = "procedural".into();
        s.insert(a).unwrap();
        let b = s.insert(NewMemory::new("other fact")).unwrap();
        s.forget(&b.id, false).unwrap();

        assert_eq!(s.list(&ListFilter::default()).unwrap().len(), 1);
        assert_eq!(
            s.list(&ListFilter {
                status: Some("all".into()),
                ..Default::default()
            })
            .unwrap()
            .len(),
            2
        );
        assert_eq!(
            s.list(&ListFilter {
                project: Some("/tmp/p1".into()),
                ..Default::default()
            })
            .unwrap()
            .len(),
            1
        );
        assert_eq!(
            s.list(&ListFilter {
                kind: Some("semantic".into()),
                ..Default::default()
            })
            .unwrap()
            .len(),
            0
        );
    }

    #[test]
    /// A drifted index is the worst failure this store has, because it looks
    /// exactly like memory loss: the rows are all there, and search finds
    /// nothing. Doctor has to notice and fix it without touching the rows.
    fn a_drifted_search_index_is_detected_and_rebuilt() {
        let mut s = store();
        s.insert(NewMemory::new("the deploy pipeline runs on GitHub Actions"))
            .unwrap();
        s.insert(NewMemory::new("the user prefers pnpm over npm"))
            .unwrap();
        assert_eq!(s.fts_drift().unwrap(), (2, 2));
        assert_eq!(hits(&s, "pnpm").len(), 1);

        // Corrupt the mirror the way a bug at the choke point would.
        s.conn
            .execute(
                "INSERT INTO memories_fts(memories_fts) VALUES ('delete-all')",
                [],
            )
            .unwrap();
        assert_eq!(s.fts_drift().unwrap(), (2, 0));
        assert!(
            hits(&s, "pnpm").is_empty(),
            "this is what the user would experience as lost memory"
        );

        assert_eq!(s.fts_repair().unwrap(), 2);
        assert_eq!(s.fts_drift().unwrap(), (2, 2));
        assert_eq!(hits(&s, "pnpm").len(), 1);
    }

    #[test]
    fn search_query_is_not_fts_syntax() {
        let mut s = store();
        s.insert(NewMemory::new("deploy uses NEAR protocol"))
            .unwrap();
        // Operators and punctuation in user input must not blow up or inject.
        for q in ["NEAR AND missing", "\"quoted", "deploy OR (", "*", "  "] {
            assert!(
                s.search(q, &ListFilter::default()).is_ok(),
                "query {q:?} errored"
            );
        }
        assert!(
            !hits(&s, "NEAR AND missing").is_empty(),
            "terms are OR-joined"
        );
    }

    #[test]
    fn validation_rejects_junk() {
        assert!(NewMemory::new("ok").validate().is_ok());
        assert!(NewMemory::new("  ").validate().is_err());
        let mut m = NewMemory::new("x");
        m.kind = "vibes".into();
        assert!(m.validate().is_err());
        let mut m = NewMemory::new("x");
        m.confidence = 1.5;
        assert!(m.validate().is_err());
    }

    #[test]
    fn migrate_is_idempotent() {
        let dir = std::env::temp_dir().join(format!("noesis-mig-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.db");
        let s = Store::open(&path).unwrap();
        assert_eq!(s.counts().unwrap()["memories"]["total"], 0);
        drop(s);
        Store::open(&path).unwrap();
        std::fs::remove_dir_all(&dir).ok();
    }

    fn seed(s: &mut Store, content: &str, kind: &str, project: Option<&str>, conf: f64) -> Memory {
        let mut n = NewMemory::new(content);
        n.kind = kind.into();
        n.project = project.map(str::to_string);
        n.confidence = conf;
        n.source = "extraction".into();
        s.insert(n).unwrap()
    }

    #[test]
    fn passages_make_a_fact_reachable_that_no_note_points_at() {
        let mut s = store();
        let convo = "[2023-05-07] user: Caroline: I was born in Sweden, moved here four years ago.\n\n\
                     [2023-05-07] assistant: Melanie: Oh nice! We went camping at the beach.\n\n\
                     [2023-05-07] user: Caroline: My grandmother gave me a necklace there.";
        assert_eq!(
            s.index_passages("/t/a.jsonl", 0, Some("/p"), convo)
                .unwrap(),
            1
        );
        // Re-indexing the same chunk replaces rather than doubles.
        assert_eq!(
            s.index_passages("/t/a.jsonl", 0, Some("/p"), convo)
                .unwrap(),
            1
        );
        let n: i64 = s
            .conn
            .query_row("SELECT COUNT(*) FROM passages", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 1);

        // No note mentions Sweden; the passage is still found by its words.
        let hits = s
            .search_passages("where was Caroline born", None, Some("/p"), 5)
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert!(hits[0].text.contains("Sweden"));
        // Another project sees nothing.
        assert!(
            s.search_passages("Sweden", None, Some("/q"), 5)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn passages_split_at_turns_and_never_mid_sentence() {
        let long = "x".repeat(PASSAGE_CHARS + 10);
        let text = format!("a\n\nb\n\n{long}\n\nc");
        let pieces = split_passages(&text);
        assert_eq!(
            pieces,
            vec!["a\n\nb".to_string(), long.clone(), "c".to_string()]
        );
    }

    #[test]
    fn export_then_import_into_an_empty_store_recalls_the_same() {
        let mut a = store();
        let first = a
            .insert(NewMemory::new("deploys go through GitHub Actions"))
            .unwrap();
        a.insert(NewMemory::new("the standup is at 10:15")).unwrap();
        let newer = a
            .supersede(
                &first.id,
                NewMemory::new("deploys go through GitHub Actions, never CircleCI"),
            )
            .unwrap()
            .unwrap();
        let gone = a.insert(NewMemory::new("an old note about redis")).unwrap();
        a.forget(&gone.id, false).unwrap();

        let dump = a.export_all().unwrap();
        assert_eq!(dump.len(), 4, "every row, every status");

        let mut b = store();
        assert_eq!(b.import(&dump).unwrap(), 4);
        assert_eq!(
            b.import(&dump).unwrap(),
            0,
            "a second import changes nothing"
        );

        // The same rows, byte for byte, apart from the vectors.
        let again = b.export_all().unwrap();
        assert_eq!(
            serde_json::to_string(&dump).unwrap(),
            serde_json::to_string(&again).unwrap()
        );
        // And the same recall: the live version is found, the superseded and
        // forgotten ones are not.
        let ids = |st: &Store, q: &str| -> Vec<String> {
            st.search(q, &ListFilter::default())
                .unwrap()
                .into_iter()
                .map(|h| h.memory.id)
                .collect()
        };
        assert_eq!(ids(&b, "deploys"), vec![newer.id.clone()]);
        assert_eq!(ids(&a, "deploys"), ids(&b, "deploys"));
        assert!(ids(&b, "redis").is_empty());
        assert_eq!(ids(&b, "standup").len(), 1);
    }

    #[test]
    fn context_leads_with_lasting_facts_and_caps_episodes() {
        let mut s = store();
        seed(&mut s, "the user prefers pnpm", "semantic", Some("/p"), 0.9);
        seed(
            &mut s,
            "always run the linter first",
            "procedural",
            Some("/p"),
            0.9,
        );
        for i in 0..6 {
            seed(
                &mut s,
                &format!("on day {i} we debugged the cache"),
                "episodic",
                Some("/p"),
                0.9,
            );
        }

        let ctx = s.context_for("/p", 4800).unwrap();
        let kinds: Vec<&str> = ctx.iter().map(|m| m.kind.as_str()).collect();
        assert_eq!(
            kinds.iter().filter(|k| **k == "episodic").count(),
            3,
            "episodes are capped"
        );
        assert_ne!(kinds[0], "episodic", "lasting facts come first");
        assert!(ctx.iter().any(|m| m.content.contains("pnpm")));
    }

    #[test]
    fn context_includes_global_memories_but_not_other_projects() {
        let mut s = store();
        seed(&mut s, "the user works in Berlin", "semantic", None, 0.9);
        seed(
            &mut s,
            "this project uses Postgres",
            "semantic",
            Some("/p"),
            0.9,
        );
        seed(
            &mut s,
            "the other project uses MySQL",
            "semantic",
            Some("/other"),
            0.9,
        );

        let ctx = s.context_for("/p", 4800).unwrap();
        let text: String = ctx
            .iter()
            .map(|m| m.content.clone())
            .collect::<Vec<_>>()
            .join(" ");
        assert!(text.contains("Berlin"), "global facts apply everywhere");
        assert!(text.contains("Postgres"));
        assert!(
            !text.contains("MySQL"),
            "another project's facts must not leak in"
        );
    }

    #[test]
    fn context_respects_its_budget() {
        let mut s = store();
        for i in 0..50 {
            seed(
                &mut s,
                &format!("fact number {i} {}", "x".repeat(100)),
                "semantic",
                Some("/p"),
                0.9,
            );
        }
        let ctx = s.context_for("/p", 600).unwrap();
        let used: usize = ctx.iter().map(|m| m.content.chars().count()).sum();
        assert!(used <= 600, "used {used}");
        assert!(!ctx.is_empty(), "a tight budget still returns something");
    }

    #[test]
    fn context_is_empty_for_an_unknown_project() {
        let mut s = store();
        seed(
            &mut s,
            "something about another project",
            "semantic",
            Some("/other"),
            0.9,
        );
        assert!(s.context_for("/fresh", 4800).unwrap().is_empty());
    }

    #[test]
    fn forgotten_and_superseded_memories_never_reach_the_context() {
        let mut s = store();
        let old = seed(&mut s, "the budget is $50K", "semantic", Some("/p"), 0.9);
        let mut newer = NewMemory::new("the budget is $70K");
        newer.project = Some("/p".into());
        s.supersede(&old.id, newer).unwrap();
        let gone = seed(&mut s, "a mistaken fact", "semantic", Some("/p"), 0.9);
        s.forget(&gone.id, false).unwrap();

        let text: String = s
            .context_for("/p", 4800)
            .unwrap()
            .iter()
            .map(|m| m.content.clone())
            .collect::<Vec<_>>()
            .join(" ");
        assert!(text.contains("$70K"));
        assert!(
            !text.contains("$50K"),
            "superseded facts are history, not context"
        );
        assert!(!text.contains("mistaken"));
    }

    #[test]
    fn confidence_outranks_recency() {
        let mut s = store();
        let weak = seed(&mut s, "a shaky guess", "semantic", Some("/p"), 0.5);
        let strong = seed(&mut s, "a certain fact", "semantic", Some("/p"), 1.0);
        // Make the weak one newer.
        s.conn
            .execute(
                "UPDATE memories SET updated_at = ?1 WHERE id = ?2",
                params![now() + 100, weak.id],
            )
            .unwrap();
        let ctx = s.context_for("/p", 4800).unwrap();
        assert_eq!(
            ctx[0].id, strong.id,
            "a confident old fact beats a shaky new one"
        );
    }

    #[test]
    fn iso_known_values() {
        assert_eq!(iso(0), "1970-01-01T00:00:00Z");
        assert_eq!(iso(951_782_400), "2000-02-29T00:00:00Z"); // leap day
        assert_eq!(iso(1_787_097_600), "2026-08-19T00:00:00Z");
    }
}
