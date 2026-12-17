//! The migrations, and opening a store: its key, then whatever steps it is behind.

use super::{Store, now};
use rusqlite::Connection;
use std::path::Path;

/// Numbered migrations applied via PRAGMA user_version.
/// Timestamps are unix seconds (INTEGER) — trivial arithmetic for recency
/// scoring; formatted to ISO only at display/export boundaries (`iso`).
pub(super) const MIGRATIONS: &[&str] = &[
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
    // v6: stem the search index.
    //
    // The index was built with the default tokenizer, which matches words
    // exactly: "paint" found two notes and "painted" found seven, and a
    // question about what someone painted saw two. Porter stemming folds
    // them. Rebuilt from active rows only, the way the mirror is kept —
    // a plain 'rebuild' would index superseded and forgotten rows too.
    "
    DROP TABLE fts_vocab;
    DROP TABLE memories_fts;
    CREATE VIRTUAL TABLE memories_fts USING fts5(
      content, subject, content='memories', content_rowid='rowid',
      tokenize='porter unicode61'
    );
    CREATE VIRTUAL TABLE fts_vocab USING fts5vocab('memories_fts', 'instance');
    INSERT INTO memories_fts(rowid, content, subject)
      SELECT rowid, content, subject FROM memories WHERE status = 'active';
    ",
    // v7: how often a job was put back through no fault of its own — the
    // network down, the provider overloaded, the daemon stopped mid-call.
    // Counted apart from attempts so those never park a job early, and
    // capped so a failure that repeats forever still ends.
    "ALTER TABLE jobs ADD COLUMN deferrals INTEGER NOT NULL DEFAULT 0;",
    // v8: where the history in a transcript ends, for a file first seen
    // after the install but written before it. Opting into history queues
    // exactly [0, history_end) and leaves the live cursor alone: rewinding
    // cursors re-read what capture had skipped while paused, sent it to a
    // model, and re-extracted everything already read.
    //
    // Cursors parked before v8 carry no mark, and nothing stored can tell
    // them from a stretch skipped while paused, so none is guessed at: a
    // wrong guess is a privacy leak, a missed one only history not
    // distilled. (No install predates v8.)
    "ALTER TABLE ingest_cursors ADD COLUMN history_end INTEGER;",
    // v9: when a memory was said, as opposed to when it was stored. Only a
    // fact said later may replace another: history distilled late, or a
    // backlog read out of order, must not put March's plan over May's
    // decision because it happened to be processed after it.
    //
    // Memories stored before v9 take the moment they were stored: the best
    // there is, and without it the rule would skip them altogether.
    "ALTER TABLE memories ADD COLUMN said_at INTEGER;
     UPDATE memories SET said_at = created_at WHERE said_at IS NULL;",
    // v10: the moment the agent-writes mode began. A session already running
    // is history to it, and history is not read without being asked — so on
    // a store that was here before this version, that moment is the upgrade,
    // not the install. Here rather than in `open`, because it has to be
    // stamped once in a store's life: set again later it would move the line,
    // and a session open at that moment would lose its beginning.
    "INSERT OR IGNORE INTO meta (key, value)
     VALUES ('agent_writes_at', CAST(strftime('%s','now') AS TEXT));",
    // v11: the pause that had already ended when this version arrived. Only
    // the last one was ever kept, and the next pause overwrites it — which
    // for capture is harmless, since it reads forward, and for evidence would
    // mean a stretch the user muted becomes readable again the day they pause
    // for something else.
    "INSERT OR IGNORE INTO meta (key, value)
     SELECT 'pause_log',
            (SELECT value FROM meta WHERE key = 'paused_at') || ',' ||
            (SELECT value FROM meta WHERE key = 'resumed_at')
     WHERE EXISTS (SELECT 1 FROM meta WHERE key = 'paused_at')
       AND EXISTS (SELECT 1 FROM meta WHERE key = 'resumed_at')
       -- In that order: while a pause is open, `resumed_at` still holds the
       -- end of the previous one, and the pair would be a window that runs
       -- backwards. The open pause needs no row — it is the one the last-pause
       -- keys already describe.
       AND (SELECT value FROM meta WHERE key = 'resumed_at')
         > (SELECT value FROM meta WHERE key = 'paused_at');",
    // v12: which batch a job was handed to. A job sent to the batch API is
    // neither queued nor running: it is paid for and waiting, for up to the
    // API's 24 hours, which is far past the twenty minutes after which a
    // running job is taken to have been left by a dead daemon. It gets its
    // own status so that sweep cannot claw it back and pay for it twice.
    "ALTER TABLE jobs ADD COLUMN batch_ref TEXT;",
    // v13: what the harness was called, for a memory the steering check is
    // holding. `agent` carries three jobs at once — which harness wrote it,
    // that a subagent reported it, and that this one is held — and holding
    // used to spend the first to say the third. Releasing then handed back a
    // memory with no idea where it came from. Deliberately read by nothing
    // but `release`: the question "is this pushed" stays exactly where it
    // was, so a column cannot quietly become a second answer to it.
    "ALTER TABLE memories ADD COLUMN held_agent TEXT;",
    // v14: what the user typed, a sentence at a time, with its vector — so
    // that a sentence meaning the same as one typed in another session, or
    // hours before, can be noticed as the user having to say it again (see
    // `crate::retell`). Only sentences that could be a rule are kept, and
    // only while the local model can give them a vector: the comparison is
    // the whole reason the row exists. Unique on where and when it was said,
    // so a transcript read twice does not count as the user repeating
    // themselves.
    "CREATE TABLE user_sentences (
       id         INTEGER PRIMARY KEY,
       project    TEXT NOT NULL,
       session    TEXT NOT NULL,
       said_at    INTEGER NOT NULL,
       text       TEXT NOT NULL,
       vector     BLOB NOT NULL,
       source_ref TEXT,
       UNIQUE (session, said_at, text)
     );
     CREATE INDEX idx_sentences_project ON user_sentences(project, said_at);",
    // v15: whose a memory is — `person:ana`, `team:core` — beside where it
    // holds, which `project` already says. NULL is no label, which is every
    // row of a store used by one person. See `Scope`.
    //
    // `idx_mem_scope` answers a reader that names its scopes from the index
    // alone, where otherwise every row of its shelves is read to check its
    // label (measured in bench/README.md, "Memory scopes").
    //
    // `shadows`: on a project memory, the global memory reconcile would have
    // replaced with it but for the shelf, which that project's sessions are
    // then not shown (see `View::select`). Set only by reconcile, cleared
    // by a move or an edit, read only by that query; its index holds the
    // few rows that have one.
    // Known limit: export and import do not carry it, so in a restored store
    // such a global memory is shown beside the project's again.
    "ALTER TABLE memories ADD COLUMN scope TEXT;
     CREATE INDEX idx_mem_scope ON memories(status, project, scope);
     ALTER TABLE memories ADD COLUMN shadows TEXT;
     CREATE INDEX idx_mem_shadows ON memories(project, shadows, agent, scope)
       WHERE status = 'active' AND shadows IS NOT NULL;",
    // v16: what one session holds, asked about every second by the
    // indicator (`Store::saved_in`), without reading every row.
    "CREATE INDEX idx_mem_session ON memories(session_id, status);",
    // v17: credentials out of what was stored before they were redacted on
    // the way in (`crate::secrets`, applied by `delias_scrub`, which `open`
    // registers). Every row, current or not: an old version is still read
    // by `chain` and by export. A changed row is embedded again from its new
    // text, a sentence kept for `crate::retell` that held one is dropped
    // with its vector, and the search index is rebuilt from the active rows
    // the way v6 built it.
    "UPDATE memories SET content = delias_scrub(content), subject = delias_scrub(subject),
            embedding = NULL, embedded = 0
      WHERE content IS NOT delias_scrub(content) OR subject IS NOT delias_scrub(subject);
     DELETE FROM user_sentences WHERE text IS NOT delias_scrub(text);
     INSERT INTO memories_fts(memories_fts) VALUES ('delete-all');
     INSERT INTO memories_fts(rowid, content, subject)
       SELECT rowid, content, subject FROM memories WHERE status = 'active';",
    // v18: the user's pinned rules, which a work session reads beside its own
    // label (`Scopes::Work`). A few rows in any store, found without reading
    // the rest of the project's, and newest first as a list wants them.
    // Named in the query: with no statistics SQLite ties it with
    // `idx_mem_project_recent` for a list, takes that, and reads the
    // project's rows looking for pins.
    "CREATE INDEX idx_mem_pins ON memories(status, project, updated_at DESC, scope)
       WHERE agent = 'retold';",
    // v19: the scopes one memory is shown to beside its own (`Store::share`).
    // Keyed by the scope first, since every read asks what was shared with
    // its own labels; the index is for the other way round, which deleting a
    // memory asks too.
    "CREATE TABLE memory_audience (
       memory_id  TEXT NOT NULL REFERENCES memories(id) ON DELETE CASCADE,
       scope      TEXT NOT NULL,
       granted_by TEXT NOT NULL,
       granted_at INTEGER NOT NULL,
       PRIMARY KEY (scope, memory_id)
     ) WITHOUT ROWID;
     CREATE INDEX idx_audience_memory ON memory_audience(memory_id);",
    // v20: the conversation word for word (`crate::archive`), in passages of
    // a few turns, beside the memories and never among them. `start` and
    // `until` are the bytes of `path` a passage's turns came from.
    //
    // A search compares its question with every passage the reader may see,
    // so `idx_passages_seen` holds what that takes and no more: whose each is,
    // and its vector, at four bits per dimension (`archive::pack`).
    "CREATE TABLE passages (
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
     -- What was read before there was an archive, the newest last, since what
     -- is written last gets its vector first (`archive::unembedded`): each
     -- transcript up to its cursor, from where history nobody said yes to
     -- ends. Looked at only when a job runs (`watcher::kept_from`).
     INSERT INTO jobs (kind, payload, created_at, updated_at)
       SELECT 'archive_past',
         json_object('path', path, 'session_id', session_id, 'inode', inode,
                     'start', coalesce(history_end, 0), 'end', offset),
         unixepoch(), unixepoch()
       FROM ingest_cursors WHERE offset > coalesce(history_end, 0)
       ORDER BY updated_at;",
    // v21: the earliest and the latest a memory from a stretch of
    // conversation can have been said (`Store::said_between`).
    "ALTER TABLE memories ADD COLUMN said_from INTEGER;
     ALTER TABLE memories ADD COLUMN said_by INTEGER;",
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
        conn.create_scalar_function(
            "delias_scrub",
            1,
            rusqlite::functions::FunctionFlags::SQLITE_UTF8
                | rusqlite::functions::FunctionFlags::SQLITE_DETERMINISTIC,
            |ctx| {
                let text: Option<String> = ctx.get(0)?;
                Ok(text.map(|t| crate::secrets::scrub(&t).into_owned()))
            },
        )?;
        let mut store = Self { conn };
        store.migrate()?;
        // An older version handed jobs to a provider's batch, which nothing
        // collects any more: they go back to the queue, the try given back.
        store.conn.execute(
            "UPDATE jobs SET status='queued', attempts=MAX(attempts - 1, 0), batch_ref=NULL \
             WHERE status='batched'",
            [],
        )?;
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
        let latest = MIGRATIONS.len() as i64;
        if version(&self.conn)? >= latest {
            return Ok(());
        }
        // Long enough for another process to rewrite a large store.
        self.conn.busy_timeout(std::time::Duration::from_secs(60))?;
        let mut tx = self.conn.transaction()?;
        let from = version(&tx)?;
        for (i, sql) in MIGRATIONS.iter().enumerate().skip(from as usize) {
            let step = tx.savepoint()?;
            match step.execute_batch(sql) {
                Ok(()) => step.commit()?,
                // Versions that took each step under a lock of its own could
                // write an older number over a newer one, and then no version
                // opened the store. Steps are whole or absent, so one that
                // finds its own table, index or column there was taken. A new
                // store has nothing to find: there it is a mistake in a step.
                Err(
                    rusqlite::Error::SqlInputError { msg: why, .. }
                    | rusqlite::Error::SqliteFailure(_, Some(why)),
                ) if from > 0
                    && (why.ends_with("already exists")
                        || why.starts_with("duplicate column name")) =>
                {
                    tracing::warn!("schema step {} was already taken: {why}", i + 1);
                }
                Err(e) => return Err(e),
            }
        }
        // A newer version may be the one that went first.
        tx.pragma_update(None, "user_version", latest.max(from))?;
        tx.commit()?;
        self.conn.busy_timeout(BUSY_WAIT)?;
        // The pages a migration replaced are still in the write-ahead log
        // until it is copied into the file and emptied; v17's are the
        // credentials it redacted. A reader holding the log open keeps them
        // there until a later checkpoint, which is not worth failing over.
        let busy: i64 = self
            .conn
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0))?;
        if busy != 0 {
            tracing::warn!("the write-ahead log was busy; it is emptied at a later checkpoint");
        }
        Ok(())
    }
}
