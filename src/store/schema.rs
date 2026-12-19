//! The migrations, and opening a store: its key, then whatever steps it is behind.

use super::{Store, now};
use rusqlite::Connection;
use std::path::Path;

/// The version the first entry of `MIGRATIONS` brings a new store to. The
/// steps that led here, one per version, served only development builds from
/// before the first release and were folded into that entry; a store one of
/// them left at an earlier number is refused (`Store::open_keyed`). Every
/// later change to the schema is the next entry, version `BASE + 1` and on.
pub(super) const BASE: i64 = 21;

/// Migrations applied via PRAGMA user_version.
/// Timestamps are unix seconds (INTEGER) — trivial arithmetic for recency
/// scoring; formatted to ISO only at display/export boundaries (`iso`).
pub(super) const MIGRATIONS: &[&str] = &[
    // v21: the whole schema. The order of each table's columns is the order
    // the steps before it added them in, so a new store and one those steps
    // brought here are the same (`tests/fixtures/schema-v21.txt`).
    //
    // `corroborations`: how many times a fact has been independently
    // restated. Confidence alone could not say it. The extractor produces a
    // number per statement, so a thing said once with conviction outranked a
    // thing said four times across four months, which is backwards.
    //
    // `embedding`: deliberately outside COLS: a blob per row would be read by
    // every listing that never looks at it, and listings are the hot path. It
    // is fetched only by the one query that compares vectors.
    //
    // `said_at`: when a memory was said, as opposed to when it was stored.
    // Only a fact said later may replace another: history distilled late, or
    // a backlog read out of order, must not put March's plan over May's
    // decision because it happened to be processed after it. `said_from` and
    // `said_by`: the earliest and the latest a memory from a stretch of
    // conversation can have been said (`Store::said_between`).
    //
    // `held_agent`: what the harness was called, for a memory the steering
    // check is holding. `agent` carries three jobs at once — which harness
    // wrote it, that a subagent reported it, and that this one is held — and
    // holding used to spend the first to say the third. Releasing then handed
    // back a memory with no idea where it came from. Deliberately read by
    // nothing but `release`: the question "is this pushed" stays exactly
    // where it was, so a column cannot quietly become a second answer to it.
    //
    // `scope`: whose a memory is — `person:ana`, `team:core` — beside where
    // it holds, which `project` already says. NULL is no label, which is
    // every row of a store used by one person. See `Scope`.
    //
    // `shadows`: on a project memory, the global memory reconcile would have
    // replaced with it but for the shelf, which that project's sessions are
    // then not shown (see `View::select`). Set only by reconcile, cleared by
    // a move or an edit, read only by that query; its index holds the few
    // rows that have one.
    // Known limit: export and import do not carry it, so in a restored store
    // such a global memory is shown beside the project's again.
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
      embedded      INTEGER NOT NULL DEFAULT 0,
      corroborations INTEGER NOT NULL DEFAULT 0,
      embedding     BLOB,
      said_at       INTEGER,
      held_agent    TEXT,
      scope         TEXT,
      shadows       TEXT,
      said_from     INTEGER,
      said_by       INTEGER
    );
    CREATE INDEX idx_mem_active ON memories(status, project, type);
    -- So the default listing stops reading at LIMIT. idx_mem_active covers
    -- the WHERE but not the ORDER BY, so every listing sorted its whole
    -- result set to return the first page: measured at 50k rows, an
    -- unfiltered list cost 35ms whether it asked for 1 row or 500, because
    -- the cost was the sort rather than the rows. With the ordering in the
    -- index SQLite walks it and stops. Two of them, because a composite
    -- (status, project, updated_at) cannot order by updated_at unless
    -- project is also pinned — for a fixed status its rows are grouped by
    -- project first.
    CREATE INDEX idx_mem_recent ON memories(status, updated_at DESC);
    CREATE INDEX idx_mem_project_recent ON memories(status, project, updated_at DESC);
    -- A reader that names its scopes is answered from the index alone, where
    -- otherwise every row of its shelves is read to check its label
    -- (measured in bench/README.md, \"Memory scopes\").
    CREATE INDEX idx_mem_scope ON memories(status, project, scope);
    CREATE INDEX idx_mem_shadows ON memories(project, shadows, agent, scope)
      WHERE status = 'active' AND shadows IS NOT NULL;
    -- What one session holds, asked about every second by the indicator
    -- (`Store::saved_in`), without reading every row.
    CREATE INDEX idx_mem_session ON memories(session_id, status);
    -- The user's pinned rules, which a work session reads beside its own
    -- label (`Scopes::Work`). A few rows in any store, found without reading
    -- the rest of the project's, and newest first as a list wants them.
    -- Named in the query: with no statistics SQLite ties it with
    -- `idx_mem_project_recent` for a list, takes that, and reads the
    -- project's rows looking for pins.
    CREATE INDEX idx_mem_pins ON memories(status, project, updated_at DESC, scope)
      WHERE agent = 'retold';

    -- Stemmed: with the default tokenizer \"paint\" found two notes and
    -- \"painted\" found seven, and a question about what someone painted saw
    -- two. Porter stemming folds them.
    CREATE VIRTUAL TABLE memories_fts USING fts5(
      content, subject, content='memories', content_rowid='rowid',
      tokenize='porter unicode61'
    );
    -- A window onto the search index itself. Needed because the index
    -- mirrors only the *active* rows while fts5 believes it mirrors the
    -- whole table, so neither `COUNT(*)` (which reads the content table) nor
    -- fts5's own integrity-check can answer \"is the index actually in
    -- step\". This costs no storage — it is a view over data fts5 already
    -- keeps.
    CREATE VIRTUAL TABLE fts_vocab USING fts5vocab('memories_fts', 'instance');

    -- `deferrals`: how often a job was put back through no fault of its own
    -- — the network down, the provider overloaded, the daemon stopped
    -- mid-call. Counted apart from attempts so those never park a job early,
    -- and capped so a failure that repeats forever still ends.
    -- `batch_ref`: which provider batch a development build handed a job
    -- to. Nothing reads it any more; it stays so every store of this version
    -- has one shape.
    CREATE TABLE jobs (
      id         INTEGER PRIMARY KEY,
      kind       TEXT NOT NULL,
      payload    TEXT NOT NULL,
      status     TEXT NOT NULL DEFAULT 'queued',
      attempts   INTEGER NOT NULL DEFAULT 0,
      run_after  INTEGER,
      last_error TEXT,
      created_at INTEGER NOT NULL,
      updated_at INTEGER NOT NULL,
      deferrals  INTEGER NOT NULL DEFAULT 0,
      batch_ref  TEXT
    );
    CREATE INDEX idx_jobs_status ON jobs(status, run_after);

    -- `history_end`: where the history in a transcript ends, for a file
    -- first seen after the install but written before it. Opting into
    -- history queues exactly [0, history_end) and leaves the live cursor
    -- alone: rewinding cursors re-read what capture had skipped while
    -- paused, sent it to a model, and re-extracted everything already read.
    CREATE TABLE ingest_cursors (
      path        TEXT PRIMARY KEY,
      inode       INTEGER,
      offset      INTEGER NOT NULL DEFAULT 0,
      session_id  TEXT,
      updated_at  INTEGER NOT NULL,
      history_end INTEGER
    );

    CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT);
    -- The moment the agent-writes mode began. A session already running is
    -- history to it, and history is not read without being asked. Here
    -- rather than in `open`, because it has to be stamped once in a store's
    -- life: set again later it would move the line, and a session open at
    -- that moment would lose its beginning.
    INSERT INTO meta (key, value)
      VALUES ('agent_writes_at', CAST(strftime('%s','now') AS TEXT));

    -- What the user typed, a sentence at a time, with its vector — so that a
    -- sentence meaning the same as one typed in another session, or hours
    -- before, can be noticed as the user having to say it again (see
    -- `crate::retell`). Only sentences that could be a rule are kept, and
    -- only while the local model can give them a vector: the comparison is
    -- the whole reason the row exists. Unique on where and when it was said,
    -- so a transcript read twice does not count as the user repeating
    -- themselves.
    CREATE TABLE user_sentences (
      id         INTEGER PRIMARY KEY,
      project    TEXT NOT NULL,
      session    TEXT NOT NULL,
      said_at    INTEGER NOT NULL,
      text       TEXT NOT NULL,
      vector     BLOB NOT NULL,
      source_ref TEXT,
      UNIQUE (session, said_at, text)
    );
    CREATE INDEX idx_sentences_project ON user_sentences(project, said_at);

    -- The scopes one memory is shown to beside its own (`Store::share`).
    -- Keyed by the scope first, since every read asks what was shared with
    -- its own labels; the index is for the other way round, which deleting a
    -- memory asks too.
    CREATE TABLE memory_audience (
      memory_id  TEXT NOT NULL REFERENCES memories(id) ON DELETE CASCADE,
      scope      TEXT NOT NULL,
      granted_by TEXT NOT NULL,
      granted_at INTEGER NOT NULL,
      PRIMARY KEY (scope, memory_id)
    ) WITHOUT ROWID;
    CREATE INDEX idx_audience_memory ON memory_audience(memory_id);

    -- The conversation word for word (`crate::archive`), in passages of a
    -- few turns, beside the memories and never among them. `start` and
    -- `until` are the bytes of `path` a passage's turns came from.
    --
    -- A search compares its question with every passage the reader may see,
    -- so `idx_passages_seen` holds what that takes and no more: whose each
    -- is, and its vector, at four bits per dimension (`archive::pack`).
    CREATE TABLE passages (
      id         INTEGER PRIMARY KEY,
      project    TEXT,
      session_id TEXT,
      agent      TEXT NOT NULL,
      scope      TEXT,
      said_at    INTEGER,
      path       TEXT NOT NULL,
      start      INTEGER NOT NULL,
      until      INTEGER NOT NULL,
      content    TEXT NOT NULL,
      embedding  BLOB
    );
    CREATE INDEX idx_passages_range ON passages(path, start);
    CREATE INDEX idx_passages_session ON passages(session_id);
    CREATE INDEX idx_passages_seen ON passages(project, scope, session_id, embedding);
    CREATE INDEX idx_passages_unembedded ON passages(id) WHERE embedding IS NULL;
    CREATE VIRTUAL TABLE passages_fts USING fts5(
      content, content='passages', content_rowid='id', tokenize='porter unicode61'
    );
    -- Deleting a passage takes its words out of the index too, not at some
    -- later merge of it.
    INSERT INTO passages_fts(passages_fts, rank) VALUES ('secure-delete', 1);
    ",
];

/// How long a statement waits for another process's write to finish.
const BUSY_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

impl Store {
    /// Open the store at `path`, with its key from where this system keeps it.
    pub fn open(path: &Path) -> anyhow::Result<Self> {
        Self::open_keyed(path, &crate::encrypt::Place::for_store(path)?)
    }

    /// Open the store at `path` with its key from `place`: the one way into
    /// a store, encrypting it first if an older version left it in plaintext.
    pub fn open_keyed(path: &Path, place: &crate::encrypt::Place) -> anyhow::Result<Self> {
        let mut conn = crate::encrypt::connect(path, place)?;
        // Before anything is written to it.
        let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if (1..BASE).contains(&version) {
            anyhow::bail!(
                "{}: this store was written by a development build from before the first \
                 release (schema {version}); open it once with the build that wrote it or a \
                 build of commit dfddde3, then try again",
                path.display()
            );
        }
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        // What a write replaces or deletes from now on is overwritten with
        // zeros, not left in a free page for anyone who reads the file. Space
        // an older version freed is not revisited, and older page images stay
        // in the write-ahead log until it is checkpointed.
        conn.pragma_update(None, "secure_delete", "ON")?;
        // An import or a CLI command can open the database while the daemon
        // writes: wait for the lock instead of failing on the first try.
        conn.busy_timeout(BUSY_WAIT)?;
        // Nor does SQLite wait for a transaction that has read and then wants
        // to write, so each takes the write lock as it begins.
        conn.set_transaction_behavior(rusqlite::TransactionBehavior::Immediate);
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

    /// Bring the schema up to date, once, whichever process gets here first.
    /// The version is read again under the write lock and every step is taken
    /// under that same lock, so a process that waited finds the work done.
    fn migrate(&mut self) -> rusqlite::Result<()> {
        let version = |c: &Connection| -> rusqlite::Result<i64> {
            c.query_row("PRAGMA user_version", [], |r| r.get(0))
        };
        let latest = BASE - 1 + MIGRATIONS.len() as i64;
        if version(&self.conn)? >= latest {
            return Ok(());
        }
        // Long enough for another process to rewrite a large store.
        self.conn.busy_timeout(std::time::Duration::from_secs(60))?;
        let tx = self.conn.transaction()?;
        let from = version(&tx)?;
        // A new store takes every step; one at `BASE` or later, those after it.
        let taken = (from - (BASE - 1)).max(0) as usize;
        for sql in MIGRATIONS.iter().skip(taken) {
            tx.execute_batch(sql)?;
        }
        // A newer version may be the one that went first.
        tx.pragma_update(None, "user_version", latest.max(from))?;
        tx.commit()?;
        self.conn.busy_timeout(BUSY_WAIT)?;
        Ok(())
    }
}
