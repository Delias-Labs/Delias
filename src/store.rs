use crate::mode::{
    Choice, LAST_PROMPT, MODE_LOG, MODES_USED, Mode, PROMPT_SLACK_MS, SESSION_MODE, SessionMode,
    Who,
};
use crate::project::Moves;
use rusqlite::types::Value;
use rusqlite::{Connection, OptionalExtension, Row, params, params_from_iter};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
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

pub const KINDS: [&str; 3] = ["episodic", "semantic", "procedural"];
/// The longest a memory may be.
pub const MAX_CONTENT_CHARS: usize = 2000;
pub const SOURCES: [&str; 4] = ["extraction", "mcp", "import", "manual"];

const COLS: &str = "id, type, content, subject, project, agent, session_id, source, source_ref, \
                    confidence, status, superseded_by, version, event_at, created_at, updated_at, embedded, \
                    corroborations, said_at, scope";

/// The agent of a memory taken from a subagent's report: the subagent did
/// the finding, and `agent` is the field that says who did.
///
/// Such a memory is recalled when asked for and never pushed: it is left out
/// of session-start injection and the per-turn hook. A report often
/// summarises web pages nobody vetted, and whatever memory holds is put in
/// front of every future session unasked — the one place a sentence planted
/// on someone else's page could turn into a standing instruction. The
/// extraction prompt asks for facts and not instructions from reports; this
/// is what holds when the model does not listen.
pub const SUBAGENT: &str = "subagent";

/// The agent of a memory nobody vouched for: it could steer a later session,
/// and the user's own turns are not what established it. See `crate::steer`.
///
/// Held back rather than dropped, because the screen that finds these is a
/// filter and not an oracle — a wrong call must cost the user a recall they
/// have to ask for, never a fact they never learn. So it is stored, it is
/// searched, `delias list` shows it, and the one thing it does not do is put
/// itself in front of a session unasked.
pub const UNVOUCHED: &str = "unvouched";

/// The agent of a memory a decision model read as true only for the moment
/// it was saved — what is open, pending, awaiting a choice — or as an account
/// of the work rather than anything it settled. Held back the same way, and
/// for the same reason: a filter's mistake should cost a recall, not a fact.
pub const TRANSIENT: &str = "transient";
/// Saved from the Claude desktop app's chat: an agent nobody asks to save,
/// so its saves say nothing about whether the agents that are asked can.
pub const DESKTOP_CHAT: &str = "claude-desktop";

/// The agent of a pin: a sentence the user typed again, in their own words,
/// shown in its own block at every session start (see `crate::retell`).
/// Kept out of the notes block, which would otherwise show it twice.
pub const RETOLD: &str = "retold";

/// A re-telling nobody has confirmed is a rule yet: held back like the
/// others until the decision model or the user (`delias rules --pin`) lets
/// it through, which turns it into a `RETOLD` pin.
pub const RETOLD_CANDIDATE: &str = "retold-candidate";

/// Whether a memory with this agent is left out of session-start injection
/// and the per-turn hook.
///
/// One function because there are two places that must agree — the SQL below
/// and the hook's filter — and a third value added to this list would
/// otherwise be honoured in one of them.
pub fn never_pushed(agent: &str) -> bool {
    NEVER_PUSHED.contains(&agent)
}

/// The list itself, because there are now three places that have to agree and
/// one of them is SQL. Adding a value here reaches the query and the release
/// as well as the predicate, and the test that guards them iterates this
/// rather than a copy of it — so a fourth kind of held-back memory cannot be
/// hidden by the hook and handed straight back by the button.
pub const NEVER_PUSHED: [&str; 4] = [SUBAGENT, UNVOUCHED, TRANSIENT, RETOLD_CANDIDATE];

/// `NEVER_PUSHED` as a SQL list, for the two statements that cannot call it.
fn never_pushed_sql() -> String {
    NEVER_PUSHED
        .iter()
        .map(|a| format!("'{a}'"))
        .collect::<Vec<_>>()
        .join(",")
}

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
    /// When it was said: the time of the conversation it came from, or when
    /// it was saved. Absent for memories stored before this was kept.
    #[serde(default)]
    pub said_at: Option<i64>,
    /// Whose it is, as a `Scope` label; absent when it has none. Left out
    /// of JSON when absent, so an unlabelled store answers and exports as
    /// it did before labels existed — and checked on the way in, since an
    /// export file is the one way a label arrives from outside.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "scope_label"
    )]
    pub scope: Option<String>,
}

fn scope_label<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    Option::<String>::deserialize(d)?
        .map(|s| Scope::parse(&s))
        .transpose()
        .map_err(serde::de::Error::custom)
}

/// A scope label, `kind:name`: `person:ana`, `team:core`, `role:reviewer`.
///
/// The daemon compares labels as strings and never reads meaning into them;
/// this is the one check, made where a label comes in from outside (a
/// request's `view=`, an import file, `setup --person`). `kind` is lowercase
/// ASCII letters, digits and dashes, up to 32; `name` is 1 to 200 characters
/// with no control characters and no comma, which separates labels in
/// `view=`, and no space at either end, which would make `person:ana ` a
/// second Ana. Split at the first colon, so a name may hold one.
///
/// `project` and `global` are refused as kinds: those are shelves, which
/// `Memory::project` already answers, and one question gets one answer.
pub struct Scope;

impl Scope {
    pub fn parse(label: &str) -> Result<String, String> {
        let bad = |why: &str| Err(format!("scope \"{label}\": {why}"));
        let Some((kind, name)) = label.split_once(':') else {
            return bad("expected kind:name");
        };
        if kind.is_empty()
            || kind.len() > 32
            || !kind
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            return bad("the kind is lowercase letters, digits and dashes, up to 32");
        }
        if matches!(kind, "project" | "global") {
            return bad("a project or the global shelf is a shelf, not a scope");
        }
        let chars = name.chars().count();
        if !(1..=200).contains(&chars)
            || name.chars().any(|c| c.is_control() || c == ',')
            || name.trim() != name
        {
            return bad(
                "the name is 1 to 200 characters, with no comma or control characters \
                 and no space at either end",
            );
        }
        Ok(label.to_string())
    }
}

/// One scope a memory is shown to beside its own, and who showed it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Grant {
    pub scope: String,
    /// The store's own `person:<name>`, or `person:me` in one nobody named.
    pub granted_by: String,
    pub granted_at: i64,
}

/// Why a memory was not shared (`Store::share`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotShared {
    /// No such memory, or it is not current.
    Gone,
    Personal,
    /// Held back from sessions (`never_pushed`).
    Held,
    /// One of the user's pinned rules.
    Rule,
    /// In that scope already.
    Own,
}

impl std::fmt::Display for NotShared {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(match self {
            Self::Gone => "no such current memory",
            Self::Personal => {
                "a personal memory is never shown to another scope; move it to work first \
                 (`delias move <id> work`)"
            }
            Self::Held => {
                "that memory is held back from sessions, and is not shown to another scope"
            }
            Self::Rule => "that is one of your own rules, and is not shown to another scope",
            Self::Own => "that memory is in this scope already",
        })
    }
}

/// Why a memory like this is shown to no scope but its own, if so. Asked when
/// one is shared and when a new version would inherit that, so neither is a
/// way round the other.
///
/// Not `Mode::of_label`, which calls every label but `work:` personal.
fn never_shared(agent: &str, scope: Option<&str>) -> Option<NotShared> {
    if scope.is_none_or(|s| s.starts_with("person:")) {
        Some(NotShared::Personal)
    } else if never_pushed(agent) {
        Some(NotShared::Held)
    } else if agent == RETOLD {
        Some(NotShared::Rule)
    } else {
        None
    }
}

/// Which scopes a reader sees.
///
/// Cases rather than flags, because reading and writing ask different
/// questions and the type keeps them apart: a reader names the labels it may
/// see, a work session's follow from its mode, and reconcile compares within
/// exactly one scope, the unlabelled one included.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub enum Scopes {
    /// No condition at all: every reader today.
    #[default]
    All,
    /// Any of these labels, and what was shared with one of them
    /// (`Store::share`); an empty list sees nothing.
    AnyOf(Vec<String>),
    /// A work session: this label, what was shared with it, and the user's
    /// pinned rules (`RETOLD`) whatever theirs. They are how the user wants
    /// to be worked with, shown at every session's start in any mode. Never
    /// the waiting ones.
    Work(String),
    /// Exactly this scope, `None` being no label. Never what was shared with
    /// it: this is what reconcile compares within, and being shown a memory
    /// does not let a scope confirm or replace it.
    Is(Option<String>),
}

impl Scopes {
    /// `view=a:b,c:d` as a request spells it.
    pub fn parse_view(view: &str) -> Result<Scopes, String> {
        view.split(',')
            .map(Scope::parse)
            .collect::<Result<_, _>>()
            .map(Scopes::AnyOf)
    }

    /// Is a memory with this label the reader's own, rather than one it is
    /// only shown?
    pub fn holds(&self, scope: Option<&str>) -> bool {
        match self {
            Scopes::All => true,
            Scopes::AnyOf(labels) => scope.is_some_and(|s| labels.iter().any(|l| l == s)),
            Scopes::Work(label) => scope == Some(label),
            Scopes::Is(one) => scope == one.as_deref(),
        }
    }

    /// Take out of a memory this reader is only shown what leads back to the
    /// conversation it came from, which stays with the scope that had it.
    pub fn hide_source(&self, m: &mut Memory) {
        if !self.holds(m.scope.as_deref()) {
            m.source_ref = None;
            m.session_id = None;
        }
    }
}

/// What a branch of `View::select` narrows its shelf to.
#[derive(Default)]
struct Narrowed {
    /// The index to find it on, where SQLite is not left to choose.
    index: &'static str,
    sql: String,
    args: Vec<Value>,
    /// What else a project memory `p` must be to hide a global one here.
    hidden_by: String,
    hidden_by_args: Vec<Value>,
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
            said_at: r.get(18)?,
            scope: r.get(19)?,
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

/// Meta, per session: when it was discarded.
pub const DISCARDED: &str = "discarded:";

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
    /// What `agent` said before the steering check took it over, so
    /// releasing can give it back. Never accepted from a request body — a
    /// caller does not get to name the harness a memory will claim later.
    #[serde(skip)]
    pub held_agent: Option<String>,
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
    /// When it was said; saving it now if not given.
    #[serde(default)]
    pub said_at: Option<i64>,
    /// For a fact from a stretch of conversation, the earliest and the latest
    /// it can have been said: `said_at` is only where its words are found.
    /// What may replace what goes by these (`extract::said_order`).
    #[serde(skip)]
    pub said_from: Option<i64>,
    #[serde(skip)]
    pub said_by: Option<i64>,
    /// The memories the same answer of the model gave before this one.
    #[serde(skip)]
    pub found_with: Vec<String>,
    /// Whose it is. Never accepted from a request body: nothing that writes
    /// through HTTP or MCP gets to put a memory in a scope of its choosing.
    #[serde(skip)]
    pub scope: Option<String>,
    /// The global memory this one is shown in place of inside its project.
    /// Set by reconcile alone, never from a request body: a caller naming
    /// it could hide any global memory. See `View::select`.
    #[serde(skip)]
    pub shadows: Option<String>,
}

impl NewMemory {
    pub fn new(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            kind: default_kind(),
            subject: None,
            project: None,
            agent: default_agent(),
            held_agent: None,
            session_id: None,
            source: default_source(),
            source_ref: None,
            confidence: default_confidence(),
            event_at: None,
            said_at: None,
            said_from: None,
            said_by: None,
            found_with: Vec::new(),
            scope: None,
            shadows: None,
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
        // A memory is a fact, not a document: this is several paragraphs,
        // and past it a note crowds out every other in the session context.
        if self.content.chars().count() > MAX_CONTENT_CHARS {
            return Err(format!(
                "content is longer than {MAX_CONTENT_CHARS} characters; save the fact, not the document"
            ));
        }
        Ok(())
    }
}

/// Which shelves a reader sees: a project's own memories, the global shelf
/// every project shares, or both — which is what a session in the project is
/// given. Without a project there is no shelf to pick, and every project's
/// memories are seen, except by `Global`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Shelf {
    #[default]
    WithGlobal,
    #[serde(rename = "only")]
    Own,
    Global,
}

impl Shelf {
    /// As the `shelf=` parameter spells it.
    pub fn as_str(self) -> &'static str {
        match self {
            Shelf::WithGlobal => "with_global",
            Shelf::Own => "only",
            Shelf::Global => "global",
        }
    }
}

/// Who reads: which project, which of its shelves, and which scopes.
///
/// Every read of memories goes through `select`, so what a reader may see is
/// decided in one place rather than written out by each query.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct View {
    /// `None`: every project.
    pub project: Option<String>,
    pub shelf: Shelf,
    pub scopes: Scopes,
}

impl View {
    /// A project as its sessions see it: its own memories and the global ones.
    pub fn in_project(project: &str) -> View {
        View {
            project: Some(project.to_string()),
            ..Default::default()
        }
    }

    /// One shelf and only it: a project's, or the global one for `None`.
    /// What a new memory is compared against to replace one.
    pub fn exactly(project: Option<String>) -> View {
        let shelf = match project {
            Some(_) => Shelf::Own,
            None => Shelf::Global,
        };
        View {
            project,
            shelf,
            ..Default::default()
        }
    }

    /// The same shelves, in exactly one scope: what a new memory in `scope`
    /// is compared against. Reconcile never reaches across scopes, so no
    /// memory confirms, replaces or is asked about one in another.
    pub fn within(self, scope: Option<String>) -> View {
        View {
            scopes: Scopes::Is(scope),
            ..self
        }
    }

    /// Nothing narrows it: every row of every project may answer.
    fn sees_everything(&self) -> bool {
        self.project.is_none() && self.shelf != Shelf::Global && self.scopes == Scopes::All
    }

    /// `SELECT {cols} FROM memories WHERE {base}`, narrowed to what this
    /// reader sees: its shelves, in each its scopes, and inside a project
    /// not the global memories that project's own have replaced there.
    ///
    /// One branch of a `UNION ALL` per shelf rather than one `project = ? OR
    /// project IS NULL`: the OR kept SQLite off the project index, and a
    /// vector search read every active row to keep a tenth of them (35 ms
    /// against 8 on 50,000 memories). `base` takes `?` placeholders only,
    /// since its arguments are repeated in each branch; an ORDER BY appended
    /// to the result orders the whole of it.
    ///
    /// Shadowing: a global memory is never replaced by what one project says,
    /// since it would vanish from every other project. Where reconcile would
    /// have replaced it but for the shelf, it links the project memory to it
    /// (`shadows`, see `extract::reconcile`), and inside that project the
    /// global one is not shown. Only reconcile's judgment hides anything:
    /// sharing a subject is not enough, as it was not enough to replace.
    /// Nothing is changed or deleted. What shadows must be current and pushed
    /// (a held memory hiding a pushed one would take the fact out of every
    /// session, as `takes_a_pushed_fact_away` says of reconcile) and in the
    /// global one's scope, so a reader that sees the one hidden sees what
    /// hides it. The link names the row reconcile judged and does not follow
    /// it: a newer version of the global memory is shown beside the
    /// project's, since nothing judged the project's memory against it. One
    /// uncorrelated subquery, run once per query on `idx_mem_shadows`.
    ///
    /// A work session's pins are branches of their own, for the reason its
    /// shelves are: an OR would read every row of the project to find them.
    /// So is what was shared with a reader's labels (`Store::share`), found
    /// from the grants, which are few: known limit, a read costs more the more
    /// is shared with its labels, in any project (bench/README.md, "Sharing"). There a global memory is hidden only by
    /// a project memory that was shared with the reader too: by one it is not
    /// shown, it would lose the fact altogether.
    pub fn select(&self, cols: &str, base: &str, base_args: &[Value]) -> (String, Vec<Value>) {
        // Each branch: its shelf, if it has one. `Some(None)` is the global one.
        let branches: Vec<Option<Option<&String>>> = match (self.shelf, &self.project) {
            (Shelf::Global, _) => vec![Some(None)],
            (_, None) => vec![None],
            (Shelf::Own, Some(p)) => vec![Some(Some(p))],
            (Shelf::WithGlobal, Some(p)) => vec![Some(Some(p)), Some(None)],
        };
        // What each shelf is narrowed to, one branch each.
        let text =
            |labels: &[String]| -> Vec<Value> { labels.iter().cloned().map(Value::Text).collect() };
        let holes = |labels: &[String]| vec!["?"; labels.len()].join(",");
        let shared = |labels: &[String]| {
            let holes = holes(labels);
            let with = format!("(SELECT memory_id FROM memory_audience WHERE scope IN ({holes}))");
            Narrowed {
                index: " INDEXED BY sqlite_autoindex_memories_1",
                // Not the reader's own, which the branch before returns. A
                // row without a label fails this too: it is personal. And
                // `never_shared` again, for a store an older version has
                // written to since: it knows of no grants to take away.
                sql: format!(
                    " AND id IN {with} AND status = 'active' AND scope NOT IN ({holes}) \
                     AND scope NOT LIKE 'person:%' AND agent NOT IN ({}, '{RETOLD}')",
                    never_pushed_sql()
                ),
                args: [text(labels), text(labels)].concat(),
                hidden_by: format!(" AND p.id IN {with}"),
                hidden_by_args: text(labels),
            }
        };
        let scopes: Vec<Narrowed> = match &self.scopes {
            Scopes::All => vec![Narrowed::default()],
            Scopes::AnyOf(labels) => vec![
                Narrowed {
                    sql: format!(" AND scope IN ({})", holes(labels)),
                    args: text(labels),
                    ..Default::default()
                },
                shared(labels),
            ],
            Scopes::Work(work) => {
                let work = std::slice::from_ref(work);
                vec![
                    Narrowed {
                        sql: " AND scope = ?".into(),
                        args: text(work),
                        ..Default::default()
                    },
                    Narrowed {
                        index: " INDEXED BY idx_mem_pins",
                        sql: format!(" AND agent = '{RETOLD}' AND scope IS NOT ?"),
                        args: text(work),
                        ..Default::default()
                    },
                    shared(work),
                ]
            }
            Scopes::Is(one) => vec![Narrowed {
                sql: " AND scope IS ?".into(),
                args: vec![one.clone().map_or(Value::Null, Value::Text)],
                ..Default::default()
            }],
        };
        let mut sql = Vec::with_capacity(branches.len() * scopes.len());
        let mut args = Vec::new();
        for (shelf, narrowed) in branches
            .into_iter()
            .flat_map(|shelf| scopes.iter().map(move |s| (shelf, s)))
        {
            let index = narrowed.index;
            let mut branch = format!("SELECT {cols} FROM memories{index} WHERE ({base})");
            args.extend_from_slice(base_args);
            match shelf {
                Some(Some(p)) => {
                    branch.push_str(" AND project = ?");
                    args.push(Value::Text(p.clone()));
                }
                Some(None) => branch.push_str(" AND project IS NULL"),
                None => {}
            }
            branch.push_str(&narrowed.sql);
            args.extend_from_slice(&narrowed.args);
            if shelf == Some(None)
                && self.shelf == Shelf::WithGlobal
                && let Some(project) = &self.project
            {
                branch.push_str(&format!(
                    " AND rowid NOT IN (SELECT g.rowid FROM memories p JOIN memories g \
                       ON g.id = p.shadows AND g.scope IS p.scope \
                     WHERE p.project = ? AND p.status = 'active' AND p.shadows IS NOT NULL \
                       AND p.agent NOT IN ({}){})",
                    never_pushed_sql(),
                    narrowed.hidden_by
                ));
                args.push(Value::Text(project.clone()));
                args.extend_from_slice(&narrowed.hidden_by_args);
            }
            sql.push(branch);
        }
        (sql.join(" UNION ALL "), args)
    }
}

#[derive(Debug, Default, Clone)]
pub struct ListFilter {
    pub view: View,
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

#[derive(Debug, Serialize, Deserialize)]
pub struct Hit {
    #[serde(flatten)]
    pub memory: Memory,
    pub score: f64,
}

pub struct Store {
    pub conn: Connection,
}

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
        let conn = crate::encrypt::connect(path, place)?;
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
        let mut tx = self
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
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
        // Only what is current can be replaced. Superseding an old version
        // re-pointed its link and left two versions of the fact active;
        // superseding a forgotten one brought it back. And only from inside
        // its scope: checked here as well as by reconcile, so a caller that
        // never goes through reconcile cannot change another scope's memory.
        let scope = scope_of(&tx, &new)?;
        let Some(old) = indexed_row(&tx, old_id)?.filter(|r| r.active && r.scope == scope) else {
            return Ok(None);
        };
        let m = insert_tx(&tx, new)?;
        // A newer version of a project memory goes on showing in place of
        // the global one the older version replaced there.
        tx.execute(
            "UPDATE memories SET shadows = \
               (SELECT o.shadows FROM memories o WHERE o.id = ?2 AND o.project IS memories.project) \
             WHERE id = ?1 AND shadows IS NULL",
            params![m.id, old_id],
        )?;
        // And is shown to whoever the older version was, unless it is of a
        // kind that is shown to nobody. The older one keeps its own grants,
        // so a discard that brings it back brings back who saw it.
        if never_shared(&m.agent, m.scope.as_deref()).is_none() {
            tx.execute(
                "INSERT INTO memory_audience (memory_id, scope, granted_by, granted_at) \
                 SELECT ?1, scope, granted_by, granted_at FROM memory_audience \
                 WHERE memory_id = ?2",
                params![m.id, old_id],
            )?;
        }
        tx.execute(
            "UPDATE memories SET status='superseded', superseded_by=?1, updated_at=?2 WHERE id=?3",
            params![m.id, now(), old_id],
        )?;
        old.unindex(&tx)?;
        tx.commit()?;
        Ok(Some(m))
    }

    /// Store a memory that is already out of date: said before `by`, which
    /// holds the claim now. It joins `by`'s version history rather than
    /// being dropped, and never reaches the search index. `None` when `by`
    /// is not there or is in another scope: a chain of versions stays in one.
    pub fn record_superseded(
        &mut self,
        new: NewMemory,
        by: &str,
    ) -> rusqlite::Result<Option<Memory>> {
        let scope = scope_of(&self.conn, &new)?;
        if indexed_row(&self.conn, by)?.is_none_or(|r| r.scope != scope) {
            return Ok(None);
        }
        // The same old wording, told again or re-read by a retried job, is
        // already in the history; it is not added twice. Compared as it
        // would be stored.
        let known: Option<String> = self
            .conn
            .query_row(
                "SELECT id FROM memories WHERE superseded_by=?1 AND content=?2",
                params![by, crate::secrets::scrub(&new.content).as_ref()],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(id) = known
            && let Some(m) = self.get(&id)?
        {
            return Ok(Some(m));
        }
        let tx = self.conn.transaction()?;
        let m = insert_tx(&tx, new)?;
        if let Some(row) = indexed_row(&tx, &m.id)? {
            row.unindex(&tx)?;
        }
        tx.execute(
            "UPDATE memories SET status='superseded', superseded_by=?1 WHERE id=?2",
            params![by, m.id],
        )?;
        tx.commit()?;
        Ok(Some(Memory {
            status: "superseded".into(),
            superseded_by: Some(by.to_string()),
            ..m
        }))
    }

    /// Show one current memory to the readers of another scope, which is
    /// already a label `Scope::parse` let in. It stays in its own scope and
    /// is not copied: they find it in what they read (`View::select`), and
    /// cannot confirm, replace or forget it, nor read the conversation behind
    /// it. Never a personal one, one held back or one of the user's rules.
    /// Sharing it again keeps the first grant. Returns everyone it is shown
    /// to, as `audience` does.
    pub fn share(
        &mut self,
        id: &str,
        with: &str,
    ) -> rusqlite::Result<Result<Vec<Grant>, NotShared>> {
        let by = self.default_scope()?.unwrap_or_else(|| "person:me".into());
        let tx = self.conn.transaction()?;
        let row: Option<(String, Option<String>)> = tx
            .query_row(
                "SELECT agent, scope FROM memories WHERE id=?1 AND status='active'",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((agent, scope)) = row else {
            return Ok(Err(NotShared::Gone));
        };
        if let Some(why) = never_shared(&agent, scope.as_deref()) {
            return Ok(Err(why));
        }
        if scope.as_deref() == Some(with) {
            return Ok(Err(NotShared::Own));
        }
        tx.execute(
            "INSERT OR IGNORE INTO memory_audience (memory_id, scope, granted_by, granted_at) \
             VALUES (?1, ?2, ?3, ?4)",
            params![id, with, by, now()],
        )?;
        tx.commit()?;
        self.audience(id).map(Ok)
    }

    /// Stop showing a memory to a scope: every version of it, so a discard
    /// that brings an earlier one back does not show it there again. Nothing
    /// to undo where it was not shown. False when there is no such memory.
    pub fn unshare(&mut self, id: &str, with: &str) -> rusqlite::Result<bool> {
        let tx = self.conn.transaction()?;
        let chain = chain_rows(&tx, id)?;
        for r in &chain {
            tx.execute(
                "DELETE FROM memory_audience WHERE scope=?1 AND memory_id=?2",
                params![with, r.id],
            )?;
        }
        tx.commit()?;
        Ok(!chain.is_empty())
    }

    /// The scopes a memory is shown to beside its own, by label.
    pub fn audience(&self, id: &str) -> rusqlite::Result<Vec<Grant>> {
        let mut stmt = self.conn.prepare(
            "SELECT scope, granted_by, granted_at FROM memory_audience \
             WHERE memory_id=?1 ORDER BY scope",
        )?;
        stmt.query_map([id], |r| {
            Ok(Grant {
                scope: r.get(0)?,
                granted_by: r.get(1)?,
                granted_at: r.get(2)?,
            })
        })?
        .collect()
    }

    /// Is this memory another scope's, of a kind it can share? Then `who`'s
    /// session may be shown it, and forgetting it is not its to do. Asked of
    /// the memory and not of its grants: the agent still has the id of one
    /// that is shared with it no more. The user's personal memories and rules
    /// are not another's, and are forgotten from any session.
    pub fn is_anothers(&self, who: &Who, id: &str) -> rusqlite::Result<bool> {
        let seen = self.view_of(who)?;
        Ok(self.get(id)?.is_some_and(|m| {
            let scope = m.scope.as_deref();
            !seen.holds(scope) && never_shared(&m.agent, scope).is_none()
        }))
    }

    /// Let a held-back memory be pushed after all.
    ///
    /// The steering check is a filter, and filters are wrong sometimes. The
    /// person who knows whether they established a thing is the person who
    /// was there, so this is a button and not a heuristic. Without it the
    /// design's own promise — that a mistake costs a question and never a
    /// fact — holds only in principle: the memory is kept, but nobody who
    /// does not already know it is there will think to ask.
    ///
    /// A memory held before v13 comes back with no harness name, because
    /// there was nowhere to have kept it; one held since comes back as it
    /// went in. So does one that has been through export and import, which
    /// carry the columns in `COLS` and not this one.
    ///
    /// A re-telling let through takes the place of the pins it re-words
    /// (see `pins_reworded_by`), as one said with a key would have:
    /// approving the newest wording never leaves the older one shown beside it.
    pub fn release(&mut self, id: &str) -> rusqlite::Result<bool> {
        let reworded = self.pins_reworded_by(id)?;
        let tx = self.conn.transaction()?;
        let released = tx.execute(
            // Active only: a superseded or forgotten row is kept out of a
            // session by its status whatever its agent says, so releasing
            // one would report a change that did not happen.
            //
            // The harness comes back with it. Empty when the hold predates
            // the column, which is the old behaviour and no worse than it.
            // `held_agent` is whatever `agent` was, and `agent` can be set
            // by a local caller — including to a value `never_pushed` also
            // covers. Restoring one would report a release and leave the
            // memory exactly as hidden, so those come back blank instead.
            //
            // A re-telling let through becomes a pin, whatever it was held
            // under: that is what approving one means.
            &format!(
                "UPDATE memories SET \
                   agent=CASE WHEN agent = ?5 THEN '{RETOLD}' \
                              WHEN held_agent IN ({hidden}) THEN '' \
                              ELSE COALESCE(held_agent, '') END, \
                   held_agent=NULL, updated_at=?2 \
                 WHERE id=?1 AND agent IN (?3, ?4, ?5) AND status='active'",
                hidden = never_pushed_sql()
            ),
            params![id, now(), UNVOUCHED, TRANSIENT, RETOLD_CANDIDATE],
        )? > 0;
        if released {
            supersede_rows(&tx, id, &reworded)?;
            tx.execute("DELETE FROM meta WHERE key = ?1", [rewords_key(id)])?;
        }
        tx.commit()?;
        Ok(released)
    }

    /// The shown pins a waiting re-telling `id` re-words: those within
    /// `SAME_PIN` of its own wording, and those `observe` found beside it
    /// through the earlier sentence it repeats (a reversal can sit just under
    /// the threshold of the pin it reverses), or what has since replaced them.
    /// Empty unless it is a current candidate with a project; only active pins
    /// of that project count.
    fn pins_reworded_by(&self, id: &str) -> rusqlite::Result<Vec<String>> {
        let row = self
            .conn
            .query_row(
                "SELECT project, embedding, scope FROM memories \
                 WHERE id=?1 AND agent=?2 AND status='active'",
                params![id, RETOLD_CANDIDATE],
                |r| {
                    Ok((
                        r.get::<_, Option<String>>(0)?,
                        r.get::<_, Option<Vec<u8>>>(1)?,
                        r.get::<_, Option<String>>(2)?,
                    ))
                },
            )
            .optional()?;
        let Some((Some(project), blob, scope)) = row else {
            return Ok(Vec::new());
        };
        let mut out: Vec<String> = match blob {
            Some(blob) => self
                .pins_near(
                    &View::exactly(Some(project.clone())).within(scope),
                    &decode_vector(&blob),
                    crate::retell::SAME_PIN,
                    "active",
                )?
                .into_iter()
                .filter(|(pin, agent)| agent == RETOLD && pin != id)
                .map(|(pin, _)| pin)
                .collect(),
            None => Vec::new(),
        };
        let record = self.meta_get(&rewords_key(id))?.unwrap_or_default();
        let named: Vec<String> = record
            .split(',')
            .filter(|p| !p.is_empty())
            .map(str::to_string)
            .collect();
        for pin in current_pins(&self.conn, &project, &named, id)? {
            if !out.contains(&pin) {
                out.push(pin);
            }
        }
        Ok(out)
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
            for r in &chain {
                tx.execute("DELETE FROM meta WHERE key = ?1", [rewords_key(&r.id)])?;
            }
        } else {
            tx.execute(
                "UPDATE memories SET status='forgotten', updated_at=?1 WHERE id=?2",
                params![now(), id],
            )?;
            row.unindex(&tx)?;
            tx.execute("DELETE FROM meta WHERE key = ?1", [rewords_key(id)])?;
        }
        tx.commit()?;
        Ok(true)
    }

    /// The sessions whose id starts with `prefix`, and how many active
    /// memories each holds; one whose words are only in the archive is there
    /// with none. The dashboard shows ids cut to eight characters,
    /// so that is what people will type.
    pub fn sessions_like(&self, prefix: &str) -> rusqlite::Result<Vec<(String, i64)>> {
        let mut stmt = self.conn.prepare(
            "SELECT session_id, SUM(n) FROM ( \
               SELECT session_id, status='active' AS n FROM memories \
               UNION ALL SELECT DISTINCT session_id, 0 FROM passages) \
             WHERE substr(session_id, 1, length(?1)) = ?1 GROUP BY session_id",
        )?;
        stmt.query_map([prefix], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect()
    }

    /// Forget everything one session saved — a fork that tried an idea and
    /// was dropped, say — and give back what it replaced.
    ///
    /// A memory from the session that superseded one from elsewhere is the
    /// branch overruling the trunk; discarding the branch undoes that, so the
    /// older memory is active again — found by walking back through the
    /// branch's own drafts, since a branch that changed its mind twice holds
    /// the trunk's fact two links down. Only a memory that was current and
    /// then replaced comes back: one filed straight into history as an older
    /// statement was inserted after what it sits under, and never was
    /// current. Soft, like `forget`: nothing is deleted, and the rows keep
    /// their session.
    ///
    /// The session is remembered as discarded, so what is still queued from
    /// it, and whatever its agent saves after this, does not put it back.
    ///
    /// Returns (forgotten, restored).
    pub fn forget_session(&mut self, session: &str) -> rusqlite::Result<(usize, usize)> {
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT OR REPLACE INTO meta(key, value) VALUES (?1, ?2)",
            params![format!("{DISCARDED}{session}"), now().to_string()],
        )?;
        // What the user typed there is no longer something they said before.
        tx.execute("DELETE FROM user_sentences WHERE session=?1", [session])?;
        crate::archive::forget_session(&tx, session)?;
        let ids: Vec<String> = {
            let mut stmt =
                tx.prepare("SELECT id FROM memories WHERE session_id=?1 AND status='active'")?;
            stmt.query_map([session], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?
        };
        let (mut forgotten, mut restored) = (0, 0);
        for id in &ids {
            restored += restore_replaced(&tx, id, session)?;
            if let Some(row) = indexed_row(&tx, id)? {
                tx.execute(
                    "UPDATE memories SET status='forgotten', updated_at=?1 WHERE id=?2",
                    params![now(), id],
                )?;
                row.unindex(&tx)?;
                forgotten += 1;
            }
        }
        tx.commit()?;
        Ok((forgotten, restored))
    }

    /// Was this session discarded? See `forget_session`.
    pub fn session_discarded(&self, session: &str) -> bool {
        self.meta_get(&format!("{DISCARDED}{session}"))
            .ok()
            .flatten()
            .is_some()
    }

    /// Was `who`'s session discarded, or any of those it may be in?
    pub fn who_discarded(&self, who: &Who) -> bool {
        who.session
            .iter()
            .chain(&who.among)
            .any(|s| self.session_discarded(s))
    }

    /// Is anything from `who`'s session kept? Not once it was discarded,
    /// nor while it is a no-record session; for a caller that may be in any
    /// of several sessions, only if every one of them keeps.
    pub fn keeps(&self, who: &Who) -> rusqlite::Result<bool> {
        if self.who_discarded(who) {
            return Ok(false);
        }
        Ok(self.mode_of(who)?.record)
    }

    /// The mode a session is in: the one chosen for it, else the one its
    /// environment asks for, else its parent's when it is a fork, else
    /// personal and recording, which is every session nobody chose for. A
    /// caller that may be in any of several sessions is in the strictest of
    /// their modes: work if any is, and recording only if all are.
    pub fn mode_of(&self, who: &Who) -> rusqlite::Result<SessionMode> {
        let hinted = who.hint.map(|c| SessionMode::DEFAULT.after(c));
        let Some(session) = who.session.as_deref() else {
            let mut strictest = hinted.unwrap_or(SessionMode::DEFAULT);
            for s in &who.among {
                let m = self.mode_of(&Who {
                    session: Some(s.clone()),
                    hint: who.hint,
                    among: Vec::new(),
                })?;
                if m.mode == Mode::Work {
                    strictest.mode = Mode::Work;
                }
                strictest.record &= m.record;
            }
            return Ok(strictest);
        };
        let chosen = |s: &str| -> rusqlite::Result<Option<SessionMode>> {
            Ok(self
                .meta_get(&format!("{SESSION_MODE}{s}"))?
                .as_deref()
                .and_then(SessionMode::from_stored))
        };
        if let Some(m) = chosen(session)?.or(hinted) {
            return Ok(m);
        }
        let parent = self.meta_get(&format!("{}{session}", crate::watcher::FORKED_FROM))?;
        Ok(match parent {
            Some(p) => chosen(&p)?.unwrap_or(SessionMode::DEFAULT),
            None => SessionMode::DEFAULT,
        })
    }

    /// Of the sessions someone chose a mode for: how many are work sessions
    /// that record, and how many record nothing.
    pub fn chosen_modes(&self) -> rusqlite::Result<(usize, usize)> {
        let mut q = self
            .conn
            .prepare("SELECT value FROM meta WHERE substr(key, 1, length(?1)) = ?1")?;
        let modes: Vec<SessionMode> = q
            .query_map([SESSION_MODE], |r| r.get::<_, String>(0))?
            .filter_map(|v| v.ok().as_deref().and_then(SessionMode::from_stored))
            .collect();
        Ok((
            modes
                .iter()
                .filter(|m| m.record && m.mode == Mode::Work)
                .count(),
            modes.iter().filter(|m| !m.record).count(),
        ))
    }

    /// How many memories `session` holds now: what its agent saved and what
    /// was extracted from it, less what was since replaced or forgotten.
    pub fn saved_in(&self, session: &str) -> rusqlite::Result<i64> {
        self.conn.query_row(SAVED_IN_SQL, [session], |r| r.get(0))
    }

    pub fn explain_saved_in(&self) -> rusqlite::Result<String> {
        self.explain(SAVED_IN_SQL, vec![Value::from("s".to_string())])
    }

    /// The label work memories carry: `work:<person>`, or `work:me` in a
    /// store nobody named. `setup --person` renames it with the rest.
    pub fn work_label(&self) -> rusqlite::Result<String> {
        Ok(format!(
            "work:{}",
            self.meta_get(PERSON)?.as_deref().unwrap_or("me")
        ))
    }

    /// The scopes a session in `who`'s mode is shown: every label for
    /// personal, as before; for work the work label and the pinned rules, so
    /// no other memory of a personal session reaches a work one.
    pub fn view_of(&self, who: &Who) -> rusqlite::Result<Scopes> {
        Ok(match self.mode_of(who)?.mode {
            Mode::Personal => Scopes::All,
            Mode::Work => Scopes::Work(self.work_label()?),
        })
    }

    /// What a writer in `mode` sets `NewMemory::scope` to: the work label,
    /// or nothing for personal, which takes the store's own label.
    pub fn label_for(&self, mode: Mode) -> rusqlite::Result<Option<String>> {
        match mode {
            Mode::Work => self.work_label().map(Some),
            Mode::Personal => Ok(None),
        }
    }

    /// What `who` writes is labelled: its session's mode decides. A caller
    /// that may be in any of several sessions saves work only when every one
    /// of them is a work session, and personal otherwise: a personal
    /// session's note never becomes work.
    pub fn label_of(&self, who: &Who) -> rusqlite::Result<Option<String>> {
        if who.session.is_none() && !who.among.is_empty() {
            for s in &who.among {
                let one = Who {
                    session: Some(s.clone()),
                    hint: who.hint,
                    among: Vec::new(),
                };
                if self.mode_of(&one)?.mode != Mode::Work {
                    return Ok(None);
                }
            }
        }
        self.label_for(self.mode_of(who)?.mode)
    }

    /// Put `session` in the mode the user chose. What it already saved keeps
    /// the label it was saved under: a memory keeps the mode of the stretch
    /// it was said in, and only `set_label`, a person's call, moves one.
    /// The switch is written to the session's mode log (`mode_at`) in the
    /// same transaction, so text extracted later is labelled by the mode it
    /// was said in, not the one the session has reached by then. Returns the
    /// new mode.
    pub fn set_session_mode(
        &mut self,
        session: &str,
        choice: Choice,
    ) -> rusqlite::Result<SessionMode> {
        self.switch_mode(session, choice, now_ms())
    }

    /// `set_session_mode`, asked for by the agent's own tool. The user's
    /// "don't record this: …" or "make this personal: …" is a line said
    /// before the agent calls the tool, so a switch toward keeping less (to
    /// off, or from work to personal) is logged from the session's last
    /// prompt (`note_prompt`), never later than now. One toward keeping
    /// more keeps its own time, so the line before it stays where it was
    /// said. A switch from `/delias:off`, the CLI or the dashboard keeps its
    /// own time: the line that asks holds nothing, or is not in the session
    /// at all.
    ///
    /// What the re-telling watch kept from those seconds goes with the
    /// switch (`forget_unrecorded`), and a decision model is asked about a
    /// line only once it is as old as a job's wait.
    /// Known limit: a line extracted, or asked about, in the seconds between
    /// the prompt and the tool call is kept or sent, which that wait
    /// (`watcher::SETTLE_SECS`) rules out unless the tool call comes later
    /// than that. So is a prompt whose
    /// line was written more than `PROMPT_SLACK_MS` before its hook ran (a
    /// message queued while the agent worked). And where the prompt hook
    /// could not reach the daemon, an earlier prompt's time is used, which
    /// keeps less, never more.
    pub fn set_session_mode_by_agent(
        &mut self,
        session: &str,
        choice: Choice,
    ) -> rusqlite::Result<SessionMode> {
        let now = now_ms();
        let before = self.mode_of(&Who {
            session: Some(session.to_string()),
            hint: None,
            among: Vec::new(),
        })?;
        let keeps_less = before.record
            && (choice == Choice::Off || (choice == Choice::Personal && before.mode == Mode::Work));
        let at = match keeps_less {
            true => self
                .meta_get(&format!("{LAST_PROMPT}{session}"))?
                .and_then(|v| v.parse::<i64>().ok())
                .map_or(now, |p| (p - PROMPT_SLACK_MS).min(now)),
            false => now,
        };
        self.switch_mode(session, choice, at)
    }

    /// The prompt hook saw a message from the user in `session`, now: where
    /// a switch to off by the agent's tool is logged from.
    pub fn note_prompt(&self, session: &str) -> rusqlite::Result<()> {
        self.meta_set(&format!("{LAST_PROMPT}{session}"), &now_ms().to_string())
    }

    fn switch_mode(
        &mut self,
        session: &str,
        choice: Choice,
        at: i64,
    ) -> rusqlite::Result<SessionMode> {
        let before = self.mode_of(&Who {
            session: Some(session.to_string()),
            hint: None,
            among: Vec::new(),
        })?;
        let after = before.after(choice);
        let log_key = format!("{MODE_LOG}{session}");
        // The first switch also writes down what came before it, from the
        // start of time, so the stretch before it reads as it was then: a
        // fork's, its parent's log, which its copied history was said under.
        // Never before the last switch logged, so the log stays in order.
        let log = match after != before {
            true => {
                let had = self.mode_log(session)?;
                let had = had.unwrap_or_else(|| format!("0 {}", before.stored()));
                let last = had
                    .lines()
                    .filter_map(|l| l.split_once(' ')?.0.parse::<i64>().ok())
                    .max()
                    .unwrap_or(0);
                let logged = at.max(last);
                Some((format!("{had}\n{logged} {}", after.stored()), logged))
            }
            false => None,
        };
        let tx = self.conn.transaction()?;
        let set = "INSERT INTO meta (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value";
        tx.execute(
            set,
            [
                format!("{SESSION_MODE}{session}"),
                after.stored().to_string(),
            ],
        )?;
        if let Some((log, logged)) = log {
            tx.execute(set, [log_key, log])?;
            // What the re-telling watch kept from the stretch now logged as
            // keeping nothing goes with the switch, however late it landed:
            // a switch by the agent is logged from before its own call.
            if before.record && !after.record {
                forget_unrecorded(&tx, session, logged.div_euclid(1000))?;
            }
            crate::archive::reread(&tx, session, logged.div_euclid(1000))?;
        }
        tx.execute(
            "INSERT OR IGNORE INTO meta (key, value) VALUES (?1, ?2)",
            [MODES_USED.to_string(), now().to_string()],
        )?;
        tx.commit()?;
        Ok(after)
    }

    /// `session`'s mode log as stored: its own, else, for a fork that never
    /// chose a mode of its own, its parent's, since until it chooses it is
    /// in whatever mode its parent is (`mode_of`), and its copied history
    /// was said in the parent. One level, as `mode_of` follows one.
    fn mode_log(&self, session: &str) -> rusqlite::Result<Option<String>> {
        if let Some(own) = self.meta_get(&format!("{MODE_LOG}{session}"))? {
            return Ok(Some(own));
        }
        if self
            .meta_get(&format!("{SESSION_MODE}{session}"))?
            .is_some()
        {
            return Ok(None);
        }
        match self.meta_get(&format!("{}{session}", crate::watcher::FORKED_FROM))? {
            Some(parent) => self.meta_get(&format!("{MODE_LOG}{parent}")),
            None => Ok(None),
        }
    }

    /// Which modes `session` was in when (`ModeHistory`).
    pub fn mode_history(&self, session: &str) -> rusqlite::Result<ModeHistory> {
        Ok(match self.mode_log(session)? {
            Some(log) => ModeHistory::Log(
                log.lines()
                    .filter_map(|l| {
                        let (at, mode) = l.split_once(' ')?;
                        Some((at.parse::<i64>().ok()?, SessionMode::from_stored(mode)?))
                    })
                    .collect(),
            ),
            None => ModeHistory::Steady(self.mode_of(&Who {
                session: Some(session.to_string()),
                hint: None,
                among: Vec::new(),
            })?),
        })
    }

    /// Is it known which mode everything in `session` was said in? Not for
    /// one switched before switches were dated: what it was then in is all
    /// that is left of them.
    pub fn modes_dated(&self, session: &str) -> rusqlite::Result<bool> {
        if let ModeHistory::Log(log) = self.mode_history(session)? {
            return Ok(log.first().is_none_or(|(_, m)| *m == SessionMode::DEFAULT));
        }
        let chosen = |s: &str| self.meta_get(&format!("{SESSION_MODE}{s}"));
        let parent = self.meta_get(&format!("{}{session}", crate::watcher::FORKED_FROM))?;
        Ok(chosen(session)?.is_none()
            && parent.map(|p| chosen(&p)).transpose()?.flatten().is_none())
    }

    /// The mode `session` was in at `unix_ms`: the last switch at or before
    /// then. A session never switched since the log began is in the mode
    /// `mode_of` gives it, as before.
    pub fn mode_at(&self, session: &str, unix_ms: i64) -> rusqlite::Result<SessionMode> {
        Ok(self.mode_history(session)?.at(unix_ms))
    }

    /// Every mode `session` was in from `from_ms` to `to_ms`
    /// (`ModeHistory::between`).
    pub fn modes_between(
        &self,
        session: &str,
        from_ms: i64,
        to_ms: i64,
    ) -> rusqlite::Result<Vec<SessionMode>> {
        Ok(self.mode_history(session)?.between(from_ms, to_ms))
    }

    /// Move one current memory to personal or work, whatever stretch it was
    /// said in: a person's call, from the dashboard or `delias move`, and
    /// never an agent's. History stays where it was said, as with `move_to`,
    /// and so do the user's pins, which are theirs in every mode. A link to
    /// a global memory hides it only while both carry one label (see
    /// `View::select`), so it is kept: moved back, it is the same judgment of
    /// the same two texts. Moved out of work, it gives work sessions back
    /// the work memory it replaced, which they would otherwise lose to a
    /// replacement they cannot see; moved into work it gives nothing back,
    /// since a personal session sees work memories. Made personal, it is
    /// shown to no other scope any more (`share`), nor is the version it
    /// gives back. False when there is no such current memory.
    ///
    /// Known limit: moved back into work, it does not replace again what it
    /// gave back; both stay current until reconcile or a person settles it.
    /// Known limit: moved into work, it is not reconciled against a work
    /// memory on the same subject either; both stay current.
    /// Known limit: moved out of work, the work memory it gives back is seen
    /// by personal sessions too, which see work memories, so they are shown
    /// the old value beside the new one.
    pub fn set_label(&mut self, id: &str, mode: Mode) -> rusqlite::Result<bool> {
        let work = self.work_label()?;
        let label = match mode {
            Mode::Work => Some(work.clone()),
            Mode::Personal => self.default_scope()?,
        };
        let tx = self.conn.transaction()?;
        let had: Option<Option<String>> = tx
            .query_row(
                "SELECT scope FROM memories WHERE id=?1 AND status='active' \
                 AND agent NOT IN (?2, ?3)",
                params![id, RETOLD, RETOLD_CANDIDATE],
                |r| r.get(0),
            )
            .optional()?;
        let Some(had) = had else {
            return Ok(false);
        };
        tx.execute(
            "UPDATE memories SET scope=?2 WHERE id=?1",
            params![id, label],
        )?;
        if mode == Mode::Personal {
            for r in chain_rows(&tx, id)? {
                tx.execute("DELETE FROM memory_audience WHERE memory_id=?1", [r.id])?;
            }
        }
        if had.as_deref() == Some(&work) && label.as_deref() != Some(&work) {
            let replaced: Vec<String> = {
                let mut stmt = tx.prepare(
                    "SELECT p.id FROM memories p JOIN memories s ON p.superseded_by = s.id \
                     WHERE s.id=?1 AND p.status='superseded' AND p.rowid < s.rowid \
                     AND p.scope IS ?2",
                )?;
                stmt.query_map(params![id, work], |r| r.get(0))?
                    .collect::<rusqlite::Result<_>>()?
            };
            for earlier in &replaced {
                bring_back(&tx, earlier)?;
            }
        }
        tx.commit()?;
        Ok(true)
    }

    /// Put a memory on another shelf: a project's, or with `None` the global
    /// one every project's sessions share. A person's call, from the
    /// dashboard — neither route that writes memories can tell a preference
    /// that holds everywhere from a fact about one project. Current rows
    /// only; history stays where it was said. Once global, a memory is not
    /// replaced by what one project later says — reconcile supersedes within
    /// a shelf only — but inside that project a memory that would have
    /// replaced it is shown instead (see `View::select`). A moved memory
    /// stops shadowing anything: what reconcile judged held for the project
    /// it was in. A global memory that moves keeps the links to it, so one
    /// moved into the project that hid it and back is hidden there again:
    /// harmless, as it is the same judgment of the same two texts.
    pub fn move_to(&self, id: &str, project: Option<&str>) -> rusqlite::Result<bool> {
        Ok(self.conn.execute(
            // `updated_at` left alone: a move is not news, and session-start
            // context ranks by it.
            "UPDATE memories SET project=?2, \
               shadows=CASE WHEN project IS ?2 THEN shadows END \
             WHERE id=?1 AND status='active'",
            params![id, project],
        )? > 0)
    }

    /// Human correction: mutate in place and bump the version. A person fixing
    /// a typo should not spawn a new provenance record. They say it now, so a
    /// line of conversation from before the correction, read after it, does
    /// not bring back what was corrected.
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
        let content =
            crate::secrets::scrub(&content.unwrap_or_else(|| old.content.clone())).into_owned();
        let subject = subject
            .or_else(|| old.subject.clone())
            .filter(|s| !s.is_empty())
            .map(|s| crate::secrets::scrub(&s).into_owned());
        // A link is reconcile's judgment of two texts (see `View::select`):
        // once either is rewritten it judged neither, so the global memory
        // is shown again until a new save links it.
        if content != old.content || subject != old.subject {
            tx.execute(
                "UPDATE memories SET shadows=NULL WHERE shadows IS NOT NULL AND (id=?1 OR shadows=?1)",
                params![id],
            )?;
        }
        // Not a pin, which nothing replaces, and which goes by when it was
        // said in the session that was told not to record.
        if content != old.content && old.active {
            tx.execute(
                "UPDATE memories SET said_at=?1, said_from=NULL, said_by=NULL \
                 WHERE id=?2 AND agent NOT IN (?3, ?4)",
                params![now(), id, RETOLD, RETOLD_CANDIDATE],
            )?;
        }
        tx.execute(
            "UPDATE memories SET content=?1, subject=?2, version=version+1, updated_at=?3, embedded=0, \
             embedding=NULL \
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

    /// The earliest and the latest this memory can have been said, where it
    /// came from a stretch of conversation; `said_at` is when it was otherwise.
    /// Known limit: not in an export, so an imported one has only `said_at`.
    pub fn said_between(&self, id: &str) -> rusqlite::Result<Option<(i64, i64)>> {
        self.conn
            .query_row(
                "SELECT said_from, said_by FROM memories \
                 WHERE id=?1 AND said_from IS NOT NULL AND said_by IS NOT NULL",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
    }

    /// The memory with this id, any version of it, if `view` sees it.
    pub fn get_in(&self, view: &View, id: &str) -> rusqlite::Result<Option<Memory>> {
        let (sql, args) = view.select(COLS, "id = ?", &[Value::Text(id.into())]);
        self.conn
            .query_row(&sql, params_from_iter(args.iter()), Memory::from_row)
            .optional()
    }

    /// Full supersede chain, oldest version first.
    pub fn chain(&self, id: &str) -> rusqlite::Result<Vec<Memory>> {
        let mut ids = chain_rows(&self.conn, id)?;
        // Insertion order first, so versions said in the same second stay in
        // the order they were stored; the stable sort below keeps it.
        ids.sort_by_key(|r| r.rowid);
        let mut out = Vec::with_capacity(ids.len());
        for r in ids {
            if let Some(m) = get_tx(&self.conn, &r.id)? {
                out.push(m);
            }
        }
        out.sort_by_key(|m| (m.said_at.unwrap_or(m.created_at), m.created_at));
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

    /// The plan for the rows a keyword recall with this filter may return.
    pub fn explain_allowed(&self, f: &ListFilter) -> rusqlite::Result<String> {
        let (sql, args) = allowed_sql(f);
        self.explain(&sql, args)
    }

    pub fn explain_nearest(&self, view: &View) -> rusqlite::Result<String> {
        let (sql, args) = nearest_sql(view);
        self.explain(&sql, args)
    }

    pub fn explain_context(&self, project: &str) -> rusqlite::Result<String> {
        let (sql, args) = context_sql(&View::in_project(project));
        self.explain(&sql, args)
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

const SAVED_IN_SQL: &str =
    "SELECT count(*) FROM memories WHERE session_id = ?1 AND status = 'active'";

/// Built here rather than inline so the gate can explain the same SQL that
/// runs, instead of a copy of it that drifts.
fn list_sql(f: &ListFilter) -> (String, Vec<Value>) {
    let mut base = String::from(match f.status.as_deref() {
        Some("all") => "1",
        Some(_) => "status = ?",
        None => "status = 'active'",
    });
    let mut args: Vec<Value> = Vec::new();
    if let Some(s) = f.status.as_deref().filter(|s| *s != "all") {
        args.push(Value::Text(s.into()));
    }
    if let Some(k) = &f.kind {
        base.push_str(" AND type = ?");
        args.push(Value::Text(k.clone()));
    }
    let (mut sql, mut args) = f.view.select(COLS, &base, &args);
    sql.push_str(" ORDER BY updated_at DESC LIMIT ? OFFSET ?");
    args.push(Value::Integer(f.limit.unwrap_or(50).clamp(1, 1000)));
    args.push(Value::Integer(f.offset.unwrap_or(0).max(0)));
    (sql, args)
}

/// The rows a keyword recall with this filter may return.
fn allowed_sql(f: &ListFilter) -> (String, Vec<Value>) {
    let mut base = String::from("status = 'active'");
    let mut args: Vec<Value> = Vec::new();
    if let Some(k) = &f.kind {
        base.push_str(" AND type = ?");
        args.push(Value::Text(k.clone()));
    }
    f.view.select("rowid", &base, &args)
}

/// The rows a vector search compares against.
fn nearest_sql(view: &View) -> (String, Vec<Value>) {
    view.select(
        "id, embedding",
        "status='active' AND embedding IS NOT NULL",
        &[],
    )
}

/// The candidates for a session's opening context.
fn context_sql(view: &View) -> (String, Vec<Value>) {
    let (mut sql, args) = view.select(
        COLS,
        &format!(
            "status='active' AND agent NOT IN ({}, '{RETOLD}')",
            never_pushed_sql()
        ),
        &[],
    );
    sql.push_str(" ORDER BY updated_at DESC LIMIT 300");
    (sql, args)
}

impl Store {
    /// Full-text search over active memories, ranked by bm25.
    /// Hybrid vector search arrives in M6; the signature already returns scores.
    pub fn search(&self, query: &str, f: &ListFilter) -> rusqlite::Result<Vec<Hit>> {
        let Some(match_expr) = fts_query(query) else {
            return Ok(Vec::new());
        };
        let limit = f.limit.unwrap_or(30).clamp(1, 200) as usize;
        // Which rows may answer, looked up once through the index — rather
        // than joining every match to its row to ask. A common word matches
        // most of the store, and that join cost 8 ms of a 9 ms search on
        // 50,000 memories.
        let allowed = self.allowed_rows(f)?;
        // Nothing may answer (a work view before anything is work): the
        // window below would widen to every match looking for one.
        if allowed.as_ref().is_some_and(HashSet::is_empty) {
            return Ok(Vec::new());
        }
        let mut stmt = self.conn.prepare_cached(
            "SELECT rowid, -bm25(memories_fts) FROM memories_fts \
             WHERE memories_fts MATCH ?1 ORDER BY bm25(memories_fts) LIMIT ?2",
        )?;
        // Only the best matches are ranked, in a window that widens until
        // the filter has let `limit` of them through or there are no more.
        // Sorting every match of a common word was half a slow search. A
        // narrow view (a work session's) lets through a small share of the
        // matches, so its window starts at what that share needs: one
        // ranking rather than three, each as costly as the last.
        let mut window = match &allowed {
            Some(a) => {
                let rows: Option<i64> =
                    self.conn
                        .query_row("SELECT max(rowid) FROM memories", [], |r| r.get(0))?;
                (limit * 16).max(limit * 2 * rows.unwrap_or(0) as usize / a.len())
            }
            _ => limit * 16,
        };
        let ranked = loop {
            let mut ranked: Vec<(i64, f64)> = Vec::with_capacity(limit);
            let mut seen = 0;
            let mut rows = stmt.query(params![match_expr, window as i64])?;
            while let Some(r) = rows.next()? {
                seen += 1;
                let rowid: i64 = r.get(0)?;
                if allowed.as_ref().is_none_or(|a| a.contains(&rowid)) {
                    ranked.push((rowid, r.get(1)?));
                    if ranked.len() == limit {
                        break;
                    }
                }
            }
            if ranked.len() == limit || seen < window {
                break ranked;
            }
            window *= 8;
        };
        let mut get = self
            .conn
            .prepare_cached(&format!("SELECT {COLS} FROM memories WHERE rowid = ?1"))?;
        let mut out = Vec::with_capacity(ranked.len());
        for (rowid, score) in ranked {
            if let Some(memory) = get.query_row([rowid], Memory::from_row).optional()? {
                out.push(Hit { memory, score });
            }
        }
        Ok(out)
    }

    /// The rows a filtered recall may return, or `None` for all of them.
    /// Unlike `list`, recall with a project also returns global memories:
    /// "prefers pnpm" has no project but still applies while working inside one.
    fn allowed_rows(&self, f: &ListFilter) -> rusqlite::Result<Option<HashSet<i64>>> {
        if f.view.sees_everything() && f.kind.is_none() {
            return Ok(None);
        }
        let (sql, args) = allowed_sql(f);
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let rows = stmt.query_map(params_from_iter(args.iter()), |r| r.get(0))?;
        rows.collect::<rusqlite::Result<_>>().map(Some)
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
        let keyword = self.keyword_side(query, f)?;
        let semantic = self.meaning_side(vector, f)?;
        self.fuse(keyword, semantic, f)
    }

    /// The keyword half of `hybrid_search`, deeper than the page so the
    /// fusion has something to weigh. Separate so a caller can run it while
    /// the query is still being embedded.
    pub fn keyword_side(&self, query: &str, f: &ListFilter) -> rusqlite::Result<Vec<Hit>> {
        let limit = f.limit.unwrap_or(30).clamp(1, 200);
        let wide = ListFilter {
            limit: Some(limit * 3),
            ..f.clone()
        };
        self.search(query, &wide)
    }

    /// The meaning half: the nearest vectors, as deep as `keyword_side`.
    /// `None` without a vector, so the fusion degrades to keywords alone.
    pub fn meaning_side(
        &self,
        vector: Option<(&[f32], f32)>,
        f: &ListFilter,
    ) -> rusqlite::Result<Option<Vec<(String, f32)>>> {
        let limit = f.limit.unwrap_or(30).clamp(1, 200) as usize;
        vector
            .map(|(v, floor)| self.nearest(v, floor, &f.view, limit * 3))
            .transpose()
    }

    /// The rest of `hybrid_search`, given its two halves.
    pub fn fuse(
        &self,
        keyword: Vec<Hit>,
        semantic: Option<Vec<(String, f32)>>,
        f: &ListFilter,
    ) -> rusqlite::Result<Vec<Hit>> {
        let limit = f.limit.unwrap_or(30).clamp(1, 200) as usize;
        let Some(semantic) = semantic else {
            let mut keyword = keyword;
            keyword.truncate(limit);
            return Ok(keyword);
        };

        let mut ranked = by_rank(
            keyword.iter().map(|h| h.memory.id.clone()),
            semantic.into_iter().map(|(id, _)| id),
        );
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
    /// Known limit: nor is who a memory is shared with (`share`), so in a
    /// restored store each is shown only to its own scope again.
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
        // An unlabelled row joins this store's own scope: in a team install,
        // its person's.
        let default = scope_of(&tx, &NewMemory::new(String::new()))?;
        let moves = moves(&tx)?;
        let mut added = 0;
        for m in rows {
            if get_tx(&tx, &m.id)?.is_some() {
                continue;
            }
            // A file exported before credentials were redacted, or written
            // by hand, still lands without them.
            let content = crate::secrets::scrub(&m.content);
            let subject = m.subject.as_deref().map(crate::secrets::scrub);
            tx.execute(
                &format!(
                    "INSERT INTO memories ({COLS}) VALUES \
                     (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20)"
                ),
                params![
                    m.id,
                    m.kind,
                    content.as_ref(),
                    subject.as_deref(),
                    m.project.as_deref().map(|p| moves.follow(p)),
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
                    m.corroborations,
                    m.said_at.or(Some(m.created_at)),
                    m.scope.as_ref().or(default.as_ref())
                ],
            )?;
            if m.status == "active" {
                fts_add(&tx, tx.last_insert_rowid(), &content, subject.as_deref())?;
            }
            added += 1;
        }
        tx.commit()?;
        Ok(added)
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
            // Content alone. The subject used to be prepended as context, and
            // measured with e5 it costs five points of "right note in the top
            // thirty": a topic word in front of every note makes notes on
            // one topic look alike to the model.
            "SELECT id, content FROM memories \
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
        // A typed sentence is kept only to be compared by its vector, so it
        // goes with it rather than being compared across two models.
        self.conn.execute("DELETE FROM user_sentences", [])?;
        crate::archive::clear_embeddings(self)?;
        self.conn
            .execute("UPDATE memories SET embedding = NULL, embedded = 0", [])
    }

    /// Nearest active memories by cosine similarity.
    ///
    /// A full scan, on purpose. Vectors are unit-length so similarity is a dot
    /// product, and at 384 dimensions a 50,000-memory store is 77 MB to read
    /// and a few million multiply-adds. Measured at 37 ms over 20,000
    /// memories, against a 50 ms budget for a whole recall — cheaper than
    /// carrying a vector index, which means a dependency and a second
    /// structure to keep consistent with the rows.
    ///
    /// Known limit: revisit at ~100k memories, where the scan stops being free.
    /// The answer then is probably `turbovec` (Rust, MIT, TurboQuant
    /// quantisation, brute force over compressed vectors) rather than
    /// sqlite-vec: it is a plain crate instead of a C extension, so it
    /// cross-compiles to every release target without a C toolchain, and 2-bit
    /// compression puts 100k vectors in ~10 MB where f32 needs ~154 MB — the
    /// difference between fitting the idle budget and abandoning it.
    ///
    /// Two things to measure before believing any of that. Its published
    /// gains are at 1536 dimensions and its own README says 2-bit accuracy
    /// varies with dimensionality, so it wants checking at our 384. And it
    /// holds its index resident, where this holds nothing between queries —
    /// that is a change of storage architecture, not a change of dependency.
    pub fn nearest(
        &self,
        query: &[f32],
        floor: f32,
        view: &View,
        limit: usize,
    ) -> rusqlite::Result<Vec<(String, f32)>> {
        let (sql, args) = nearest_sql(view);
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let mut rows = stmt.query(params_from_iter(args.iter()))?;

        // Nearest is not the same as related. Without a floor this always
        // returns something — ask about a topic the store knows nothing about
        // and it hands back the least-unrelated rows it has, which then place
        // in the fused ranking and read as answers. Keyword search has no such
        // failure mode: no match means no result, and vectors have to be held
        // to the same standard.
        let floor = floor_override().unwrap_or(floor);
        // Scored straight from the row's bytes: copying each vector out first
        // was a fifth of the scan.
        let mut scored: Vec<(String, f32)> = Vec::new();
        while let Some(row) = rows.next()? {
            let Ok(blob) = row.get_ref(1)?.as_blob() else {
                continue;
            };
            let score = dot_bytes(query, blob);
            if score >= floor {
                scored.push((row.get(0)?, score));
            }
        }
        scored.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        scored.truncate(limit);
        Ok(scored)
    }

    /// The scope `new` will be written in: see `scope_of`.
    pub fn scope_of(&self, new: &NewMemory) -> rusqlite::Result<Option<String>> {
        scope_of(&self.conn, new)
    }

    /// The scope of a memory written without naming one, which is every
    /// memory written today.
    pub fn default_scope(&self) -> rusqlite::Result<Option<String>> {
        self.scope_of(&NewMemory::new(String::new()))
    }

    /// Make this one person's store in a team: everything written from now
    /// on, and everything here without a label, is `person:<name>`; rows
    /// imported with another label keep it. Every status,
    /// so a chain of versions stays in one scope; an earlier name's rows
    /// follow to the new one, and the same name again changes nothing. One
    /// transaction, so reconcile never sees half a store relabelled and
    /// files a duplicate beside a row it could no longer see. Returns how
    /// many rows were relabelled. `name` must already have passed
    /// `Scope::parse` as `person:<name>`.
    ///
    /// A name that already labels rows here, which only an import can have
    /// put there, makes them this store's own: restoring one's own export
    /// needs exactly that, whichever of the two comes first.
    ///
    /// Known limit: there is no way back to an unlabelled store.
    pub fn set_person(&mut self, name: &str) -> rusqlite::Result<usize> {
        let label = format!("person:{name}");
        let tx = self.conn.transaction()?;
        let before: Option<String> = tx
            .query_row("SELECT value FROM meta WHERE key = ?1", [PERSON], |r| {
                r.get(0)
            })
            .optional()?;
        tx.execute(
            "INSERT INTO meta (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            [PERSON, name],
        )?;
        let mut n = tx.execute(
            "UPDATE memories SET scope = ?1 WHERE scope IS NULL",
            [&label],
        )?;
        // Work memories follow the name too: `work:me` from before any name,
        // and the earlier name's.
        let work = format!("work:{name}");
        n += tx.execute(
            "UPDATE memories SET scope = ?1 WHERE scope = 'work:me' AND ?1 != 'work:me'",
            [&work],
        )?;
        let before = before.filter(|b| b != name);
        if let Some(before) = &before {
            n += tx.execute(
                "UPDATE memories SET scope = ?1 WHERE scope = ?2",
                [&label, &format!("person:{before}")],
            )?;
            n += tx.execute(
                "UPDATE memories SET scope = ?1 WHERE scope = ?2",
                [&work, &format!("work:{before}")],
            )?;
        }
        // The conversations, too. Uncounted: the answer is about memories.
        crate::archive::rename_scope(&tx, None, &label)?;
        crate::archive::rename_scope(&tx, Some("work:me"), &work)?;
        if let Some(before) = &before {
            crate::archive::rename_scope(&tx, Some(&format!("person:{before}")), &label)?;
            crate::archive::rename_scope(&tx, Some(&format!("work:{before}")), &work)?;
        }
        // Who memories were shared with, and by whom, follow the same names.
        // `OR REPLACE`: one may be shared with the new name already.
        let shown = "UPDATE OR REPLACE memory_audience SET scope = ?1 WHERE scope = ?2";
        let by = "UPDATE memory_audience SET granted_by = ?1 WHERE granted_by = ?2";
        tx.execute(shown, [&work, "work:me"])?;
        tx.execute(by, [&label, "person:me"])?;
        if let Some(before) = &before {
            tx.execute(shown, [&label, &format!("person:{before}")])?;
            tx.execute(shown, [&work, &format!("work:{before}")])?;
            tx.execute(by, [&label, &format!("person:{before}")])?;
        }
        tx.commit()?;
        Ok(n)
    }

    /// Small key/value settings that belong to the store rather than to the
    /// config file, because the daemon has to read them on the ingest path.
    pub fn meta_get(&self, key: &str) -> rusqlite::Result<Option<String>> {
        self.conn
            .query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0))
            .optional()
    }

    /// Drop every meta key that starts with `prefix`.
    pub fn meta_clear_prefix(&self, prefix: &str) -> rusqlite::Result<usize> {
        self.conn.execute(
            "DELETE FROM meta WHERE substr(key, 1, length(?1)) = ?1",
            [prefix],
        )
    }

    /// Every meta row whose key starts with `prefix`, values only.
    pub fn meta_with_prefix(&self, prefix: &str) -> rusqlite::Result<Vec<String>> {
        let mut q = self
            .conn
            .prepare("SELECT value FROM meta WHERE key LIKE ?1 ESCAPE '\\'")?;
        let like = format!(
            "{}%",
            prefix
                .replace('\\', "\\\\")
                .replace('%', "\\%")
                .replace('_', "\\_")
        );
        q.query_map([like], |r| r.get(0))?.collect()
    }

    /// Every meta key that starts with `prefix`.
    pub fn meta_keys(&self, prefix: &str) -> rusqlite::Result<Vec<String>> {
        let mut q = self
            .conn
            .prepare("SELECT key FROM meta WHERE substr(key, 1, length(?1)) = ?1")?;
        q.query_map([prefix], |r| r.get(0))?.collect()
    }

    pub fn meta_set(&self, key: &str, value: &str) -> rusqlite::Result<()> {
        self.conn.execute(
            "INSERT INTO meta (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            [key, value],
        )?;
        Ok(())
    }

    pub fn meta_delete(&self, key: &str) -> rusqlite::Result<()> {
        self.conn
            .execute("DELETE FROM meta WHERE key = ?1", [key])?;
        Ok(())
    }

    /// Every folder known to have moved (`relocate`).
    pub fn moves(&self) -> rusqlite::Result<Moves> {
        moves(&self.conn)
    }

    /// `project` where its folder is now: see `Moves::follow`. Asked under the
    /// lock the answer is used under, since a folder can move while a model is
    /// answering.
    pub fn follow(&self, project: Option<String>) -> rusqlite::Result<Option<String>> {
        follow(&self.conn, project)
    }

    /// A session starts in `project`: that is where its folder is now, and no
    /// other. When it was last seen under another path, and no folder stands
    /// there now, what is stored there comes along.
    pub fn arrived(&self, project: &str) -> rusqlite::Result<()> {
        if !Path::new(project).is_absolute() || !Path::new(project).is_dir() {
            return Ok(());
        }
        let here = crate::project::resolve_str(project);
        // A linked worktree whose repository moved names where that was.
        if !Path::new(&here).is_dir() {
            return Ok(());
        }
        let folder = crate::project::identity(&here);
        let before = self.moves()?;
        let was = folder.as_ref().and_then(|f| before.known.get(f));
        if let Some(was) = was.filter(|was| **was != here && !crate::project::stands(was)) {
            let (notes, passages) = self.relocate(was, &here)?;
            tracing::info!(
                "{was} is {here} now: {notes} notes and {passages} passages moved with it"
            );
            return Ok(());
        }
        let mut now = before.clone();
        now.seen(folder, &here);
        if now != before {
            let tx = self.conn.unchecked_transaction()?;
            save_moves(&tx, &now)?;
            tx.commit()?;
        }
        Ok(())
    }

    /// `project` has memory, stands where it is stored, and no session has
    /// shown it yet: one from before Delias told folders apart, or that only
    /// tools saved to. Known from here on, a later move of it is seen. What a
    /// session did show is left as it is.
    pub fn first_seen(&self, project: &str) -> rusqlite::Result<()> {
        let Some(folder) = crate::project::identity(project) else {
            return Ok(());
        };
        let mut moves = self.moves()?;
        if moves.known.contains_key(&folder) || moves.known.values().any(|at| at == project) {
            return Ok(());
        }
        moves.seen(Some(folder), project);
        let tx = self.conn.unchecked_transaction()?;
        save_moves(&tx, &moves)?;
        tx.commit()
    }

    /// The folder `from` is at `to` now: everything stored under it, or under
    /// a folder inside it, belongs to `to`, and so does what names it later
    /// (`moves`). Every version and every status, and nothing but the project
    /// changes: not when a memory was updated, its labels, or who it is shared
    /// with. Returns how many current notes and how many passages moved.
    ///
    /// Known limit: what both places already held twice stays twice.
    /// And a line not read yet goes by the folder it names: to a project made
    /// at the old path, if one is there before the line is read.
    pub fn relocate(&self, from: &str, to: &str) -> rusqlite::Result<(usize, usize)> {
        if from == to {
            return Ok((0, 0));
        }
        let tx = self.conn.unchecked_transaction()?;
        let mut moves = self.moves()?;
        moves.went(from, to);
        // A folder inside a repository is where its things went, not a project.
        if crate::project::resolve_str(to) == to {
            moves.seen(crate::project::identity(to), to);
        }
        save_moves(&tx, &moves)?;
        // Under any of its names, not only the last: a session open since
        // before saves by the old one, and the folder may have been back there.
        let there = |old: &str| {
            let new = match crate::project::below(from, old) {
                Some(rest) => format!("{to}{rest}"),
                None => moves.follow(old),
            };
            // A project inside goes by its name alone, and waits there for a
            // session to show where it is.
            let new = match moves.known.values().any(|at| *at == new) {
                true => new,
                false => moves.project_at(&new),
            };
            (new != old).then_some(new)
        };

        let mut passages = 0;
        let mut notes = 0;
        for table in ["memories", "passages", "user_sentences"] {
            for old in projects_in(&tx, table)? {
                let Some(new) = there(&old) else { continue };
                if table == "memories" {
                    notes += tx.query_row(
                        "SELECT COUNT(*) FROM memories WHERE project = ?1 AND status = 'active'",
                        [&old],
                        |r| r.get::<_, i64>(0),
                    )? as usize;
                }
                let moved = tx.execute(
                    &format!("UPDATE {table} SET project = ?2 WHERE project = ?1"),
                    [&old, &new],
                )?;
                if table == "passages" {
                    passages += moved;
                }
            }
        }
        // What was said there and waits to be read: by then another project
        // may stand at the old path, and that name would be its own.
        let waiting: Vec<String> = tx
            .prepare(
                "SELECT DISTINCT payload ->> 'project' FROM jobs \
                 WHERE status <> 'done' AND payload ->> 'project' IS NOT NULL ORDER BY 1",
            )?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        for old in waiting {
            let Some(new) = there(&old) else { continue };
            tx.execute(
                "UPDATE jobs SET payload = json_set(payload, '$.project', ?2) \
                 WHERE status <> 'done' AND payload ->> 'project' = ?1",
                [&old, &new],
            )?;
        }

        let ask = crate::watcher::AGENT_ASK;
        for key in self.meta_keys(&format!("{ask}/"))? {
            let Some(new) = there(&key[ask.len()..]) else {
                continue;
            };
            // What was asked in the new place already is the later of the two.
            tx.execute(
                "UPDATE OR IGNORE meta SET key = ?2 WHERE key = ?1",
                [&key, &format!("{ask}{new}")],
            )?;
            self.meta_delete(&key)?;
        }
        tx.commit()?;
        Ok((notes, passages))
    }

    /// Is anything stored under `folder`, or under a folder inside it?
    pub fn holds_project(&self, folder: &str) -> rusqlite::Result<bool> {
        for table in ["memories", "passages", "user_sentences"] {
            let mut stored = projects_in(&self.conn, table)?.into_iter();
            if stored.any(|p| crate::project::below(folder, &p).is_some()) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Every project, the fullest first, with how many current notes and how
    /// many passages it holds.
    pub fn project_sizes(&self) -> rusqlite::Result<Vec<(String, i64, i64)>> {
        let mut q = self.conn.prepare(
            "SELECT project, SUM(notes), SUM(passages) FROM ( \
               SELECT project, COUNT(*) AS notes, 0 AS passages FROM memories \
                 WHERE status = 'active' AND project IS NOT NULL GROUP BY project \
               UNION ALL \
               SELECT project, 0, COUNT(*) FROM passages \
                 WHERE project IS NOT NULL GROUP BY project) \
             GROUP BY project ORDER BY SUM(notes) + SUM(passages) DESC, project",
        )?;
        q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect()
    }

    /// Follow a transcript from its end because what is in it is history the
    /// user has not agreed to share, and remember where that history ends.
    pub fn park_cursor(&self, path: &str, c: &Cursor) -> rusqlite::Result<()> {
        self.set_cursor(path, c)?;
        self.conn.execute(
            "UPDATE ingest_cursors SET history_end = ?2 WHERE path = ?1",
            params![path, c.offset as i64],
        )?;
        Ok(())
    }

    /// Transcripts holding history not yet distilled, and where it ends.
    pub fn parked_history(&self) -> rusqlite::Result<Vec<(String, u64)>> {
        let mut stmt = self.conn.prepare(
            "SELECT path, history_end FROM ingest_cursors WHERE history_end IS NOT NULL",
        )?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? as u64)))?;
        rows.collect()
    }

    /// The history in this transcript has been queued.
    pub fn clear_history_end(&self, path: &str) -> rusqlite::Result<()> {
        self.conn.execute(
            "UPDATE ingest_cursors SET history_end = NULL WHERE path = ?1",
            [path],
        )?;
        Ok(())
    }

    /// Move a cursor to another key: the same file, spelled differently.
    pub fn rename_cursor(&self, from: &str, to: &str) -> rusqlite::Result<()> {
        self.conn.execute(
            "UPDATE ingest_cursors SET path = ?2 WHERE path = ?1",
            params![from, to],
        )?;
        Ok(())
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
        self.enqueue_after(kind, payload, None)
    }

    /// `enqueue`, not to be claimed before `run_after` (unix seconds).
    pub fn enqueue_after(
        &self,
        kind: &str,
        payload: &serde_json::Value,
        run_after: Option<i64>,
    ) -> rusqlite::Result<i64> {
        let ts = now();
        self.conn.execute(
            "INSERT INTO jobs (kind, payload, status, created_at, updated_at, run_after) \
             VALUES (?1, ?2, 'queued', ?3, ?3, ?4)",
            params![kind, payload.to_string(), ts, run_after],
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

    /// Take the queued jobs of one session that are read together: a run of
    /// them in the order they were said, up to `most` characters, marked
    /// running. Empty when no session is due.
    ///
    /// A session is due once `most` characters of it are queued, or once
    /// nothing was said in it for `quiet` seconds. A job that says no time
    /// waits for nothing. "Session" here is one transcript, session and
    /// project: what is taken together becomes memories of one project.
    ///
    /// Jobs that share a call share its fate, so they also share its count:
    /// all take the highest number of tries and deferrals among them, and
    /// from then on back off, return and park at the same moment.
    pub fn claim_stretch(&self, kind: &str, most: usize, quiet: i64) -> rusqlite::Result<Vec<Job>> {
        let ts = now();
        let tx = self.conn.unchecked_transaction()?;
        let first: Option<i64> = tx
            .query_row(
                "WITH q AS (SELECT id, run_after IS NULL OR run_after <= ?2 AS due, \
                     payload->>'$.path' AS path, payload->>'$.session_id' AS session, \
                     payload->>'$.project' AS project, \
                     COALESCE(payload->>'$.chars', 0) AS chars, \
                     MIN(COALESCE(payload->>'$.said_at', 0), created_at) AS said \
                   FROM jobs WHERE kind = ?1 AND status = 'queued') \
                 SELECT MIN(CASE WHEN due THEN id END) FROM q \
                 GROUP BY path, session, project \
                 HAVING SUM(due * chars) >= ?3 OR (MAX(due) AND MAX(said) <= ?2 - ?4) \
                 ORDER BY 1 LIMIT 1",
                params![kind, ts, most as i64, quiet],
                |r| r.get(0),
            )
            .optional()?;
        let Some(first) = first else {
            return Ok(Vec::new());
        };
        let (mut jobs, mut deferrals, mut chars) = (Vec::new(), 0, 0);
        {
            let mut stmt = tx.prepare(
                "SELECT j.id, j.kind, j.payload, j.attempts, j.last_error, j.created_at, \
                   j.deferrals, COALESCE(j.payload->>'$.chars', 0) \
                 FROM jobs j JOIN jobs f ON f.id = ?1 \
                 WHERE j.kind = f.kind AND j.status = 'queued' \
                   AND (j.run_after IS NULL OR j.run_after <= ?2) \
                   AND j.payload->>'$.path' IS f.payload->>'$.path' \
                   AND j.payload->>'$.session_id' IS f.payload->>'$.session_id' \
                   AND j.payload->>'$.project' IS f.payload->>'$.project' \
                 ORDER BY j.payload->>'$.start', j.id",
            )?;
            let mut rows = stmt.query(params![first, ts])?;
            while let Some(r) = rows.next()? {
                let more = r.get::<_, i64>(7)? as usize;
                if !jobs.is_empty() && chars + more > most {
                    break;
                }
                chars += more;
                deferrals = deferrals.max(r.get::<_, i64>(6)?);
                jobs.push(Job {
                    id: r.get(0)?,
                    kind: r.get(1)?,
                    payload: serde_json::from_str(&r.get::<_, String>(2)?).unwrap_or_default(),
                    status: "running".into(),
                    attempts: r.get(3)?,
                    last_error: r.get(4)?,
                    created_at: r.get(5)?,
                });
            }
        }
        // Counted with the claim, so a crash mid-call cannot retry for ever.
        let attempts = jobs.iter().map(|j| j.attempts).max().unwrap_or(0) + 1;
        for job in &mut jobs {
            job.attempts = attempts;
            tx.execute(
                "UPDATE jobs SET status='running', attempts=?2, deferrals=?3, updated_at=?4 \
                 WHERE id=?1",
                params![job.id, attempts, deferrals, ts],
            )?;
        }
        tx.commit()?;
        Ok(jobs)
    }

    /// Do one thing to every job of a stretch, or to none of them.
    pub fn for_each_job(
        &self,
        jobs: &[Job],
        each: impl Fn(&Self, i64) -> rusqlite::Result<()>,
    ) -> rusqlite::Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        for job in jobs {
            each(self, job.id)?;
        }
        tx.commit()
    }

    /// How many jobs of a kind are due right now.
    pub fn due_jobs(&self, kind: &str) -> rusqlite::Result<i64> {
        self.conn.query_row(
            "SELECT COUNT(*) FROM jobs WHERE kind=?1 AND status='queued' \
             AND (run_after IS NULL OR run_after <= ?2)",
            params![kind, now()],
            |r| r.get(0),
        )
    }

    /// Forget finished jobs after `older_than` seconds: a job's range is
    /// kept on the memories it produced, and a queue that only grows makes
    /// every claim slower.
    pub fn prune_done_jobs(&self, older_than: i64) -> rusqlite::Result<usize> {
        self.conn.execute(
            "DELETE FROM jobs WHERE status='done' AND updated_at < ?1",
            [now() - older_than],
        )
    }

    /// Put back every job a previous process was in the middle of.
    ///
    /// A job is marked running when claimed. A daemon stopped mid-call — the
    /// restart after `delias setup`, a reboot, a crash — left it running for
    /// good, and since its cursor had already moved on, that stretch of the
    /// conversation was never extracted. The interruption is the daemon's,
    /// not the job's, so it gives the attempt back: a restart that fixes a
    /// key must not park the job it should rescue. It counts as a deferral,
    /// so a job that takes the daemon down every time still ends parked.
    pub fn requeue_interrupted(
        &self,
        max_deferrals: i64,
        stale_after: i64,
    ) -> rusqlite::Result<usize> {
        self.conn.execute(
            "UPDATE jobs SET \
               status = CASE WHEN deferrals + 1 >= ?2 THEN 'error' ELSE 'queued' END, \
               last_error = CASE WHEN deferrals + 1 >= ?2 \
                 THEN 'stopped by a daemon shutdown ' || (deferrals + 1) || ' times; parked' \
                 ELSE last_error END, \
               attempts = MAX(attempts - 1, 0), deferrals = deferrals + 1, updated_at = ?1 \
             WHERE status='running' AND updated_at <= ?1 - ?3",
            params![now(), max_deferrals, stale_after],
        )
    }

    /// Put a job back without spending an attempt: the network or the
    /// provider was down, which says nothing about the job itself. The wait
    /// doubles from five minutes to 80, and after `max_deferrals` — about a
    /// day of trying — the job is parked with the last error, so a failure
    /// that will repeat forever (a local server that runs out of memory on
    /// this batch) ends where the user can see it.
    pub fn defer_job(&self, id: i64, error: &str, max_deferrals: i64) -> rusqlite::Result<()> {
        self.conn.execute(
            "UPDATE jobs SET \
               status = CASE WHEN deferrals + 1 >= ?4 THEN 'error' ELSE 'queued' END, \
               last_error = CASE WHEN deferrals + 1 >= ?4 \
                 THEN 'gave up after ' || (deferrals + 1) || ' tries over about a day: ' || ?2 \
                 ELSE ?2 END, \
               attempts = MAX(attempts - 1, 0), deferrals = deferrals + 1, \
               run_after = ?3 + 300 * (1 << MIN(deferrals, 4)), updated_at = ?3 \
             WHERE id=?1",
            params![id, error, now(), max_deferrals],
        )?;
        Ok(())
    }

    /// Put a claimed job back exactly as it was, or every claimed one: it
    /// never got an answer.
    pub fn unclaim_jobs(&self, id: Option<i64>) -> rusqlite::Result<usize> {
        self.conn.execute(
            "UPDATE jobs SET status='queued', attempts=MAX(attempts - 1, 0), updated_at=?2 \
             WHERE status='running' AND (?1 IS NULL OR id=?1)",
            params![id, now()],
        )
    }

    /// As if a job had waited out its time and its session gone quiet.
    #[cfg(test)]
    pub fn make_jobs_due(&self) {
        self.conn
            .execute(
                "UPDATE jobs SET run_after=NULL, created_at=created_at - 7200",
                [],
            )
            .unwrap();
    }

    pub fn finish_job(&self, id: i64, error: Option<&str>) -> rusqlite::Result<()> {
        self.conn.execute(
            "UPDATE jobs SET status='done', last_error=?2, updated_at=?3 WHERE id=?1",
            params![id, error, now()],
        )?;
        Ok(())
    }

    /// Mark done, in one transaction, every queued job of a kind whose
    /// payload `pick` selects. Returns how many.
    pub fn finish_queued_where(
        &mut self,
        kind: &str,
        error: &str,
        pick: impl Fn(&serde_json::Value) -> bool,
    ) -> rusqlite::Result<usize> {
        let tx = self.conn.transaction()?;
        let ids = {
            let mut stmt =
                tx.prepare("SELECT id, payload FROM jobs WHERE kind=?1 AND status='queued'")?;
            let rows = stmt.query_map([kind], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
            })?;
            let mut ids = Vec::new();
            for row in rows {
                let (id, payload) = row?;
                if pick(&serde_json::from_str(&payload).unwrap_or_default()) {
                    ids.push(id);
                }
            }
            ids
        };
        let ts = now();
        for id in &ids {
            tx.execute(
                "UPDATE jobs SET status='done', last_error=?2, updated_at=?3 WHERE id=?1",
                params![id, error, ts],
            )?;
        }
        tx.commit()?;
        Ok(ids.len())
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
    /// shelf is what identifies "the same fact, restated".
    pub fn find_by_subject(
        &self,
        subject: &str,
        kind: &str,
        view: &View,
    ) -> rusqlite::Result<Option<Memory>> {
        // `[redacted …]` could stand for any value: not the same topic.
        if crate::secrets::has_marker(subject) {
            return Ok(None);
        }
        let (mut sql, args) = view.select(
            COLS,
            "status='active' AND subject=? AND type=?",
            &[Value::Text(subject.into()), Value::Text(kind.into())],
        );
        sql.push_str(" ORDER BY updated_at DESC LIMIT 1");
        self.conn
            .query_row(&sql, params_from_iter(args.iter()), Memory::from_row)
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
    pub fn context_for(&self, view: &View, budget_chars: usize) -> rusqlite::Result<Vec<Memory>> {
        let (sql, args) = context_sql(view);
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(args.iter()), Memory::from_row)?;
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
            if m.kind == "episodic" && episodic >= 3 {
                continue;
            }
            let cost = m.content.chars().count() + 8;
            if used + cost > budget_chars {
                // Skip it, do not stop: one oversized memory at the top used
                // to leave the whole session with no context at all.
                continue;
            }
            // Counted only once taken: a skipped episode is not one of the three.
            if m.kind == "episodic" {
                episodic += 1;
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

    /// Put a parked job back in the queue, clearing its backoff, with every
    /// other parked one of its transcript: they were read, and parked, as one
    /// stretch (`claim_stretch`).
    pub fn retry_job(&self, id: i64) -> rusqlite::Result<bool> {
        let n = self.conn.execute(
            "WITH retried AS MATERIALIZED (SELECT id, kind, payload->>'$.path' AS path \
               FROM jobs WHERE id=?1 AND status='error') \
             UPDATE jobs SET status='queued', attempts=0, deferrals=0, run_after=NULL, updated_at=?2 \
             FROM retried r \
             WHERE jobs.status='error' AND jobs.kind=r.kind \
               AND (jobs.id=r.id OR jobs.payload->>'$.path' = r.path)",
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

    /// The extraction jobs. Only those: every one has its twin for the
    /// archive, over the same bytes, which costs nothing and asks nothing of
    /// anyone (`archive::counts` has them).
    pub fn jobs(&self, status: Option<&str>, limit: i64) -> rusqlite::Result<Vec<Job>> {
        let mut sql = String::from(
            "SELECT id, kind, payload, status, attempts, last_error, created_at FROM jobs \
             WHERE kind = 'extract'",
        );
        let mut args: Vec<Value> = Vec::new();
        if let Some(s) = status {
            sql.push_str(" AND status = ?");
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
        let counted = |status: &str| -> rusqlite::Result<i64> {
            self.conn.query_row(
                "SELECT COUNT(*) FROM jobs WHERE kind='extract' AND status=?1",
                [status],
                |r| r.get(0),
            )
        };
        let (queued, errors) = (counted("queued")?, counted("error")?);
        Ok(serde_json::json!({
            "memories": { "total": total, "by_type": by_type },
            "jobs": { "queued": queued, "error": errors },
        }))
    }

    // ---- re-tellings (see `crate::retell`) -------------------------------

    /// Keep one sentence the user typed. False when it was already kept —
    /// the same words in the same session in the same second are a
    /// transcript read twice, not the user saying it again.
    pub fn add_sentence(
        &self,
        project: &str,
        session: &str,
        said_at: i64,
        text: &str,
        vector: &[f32],
        source_ref: Option<&str>,
    ) -> rusqlite::Result<bool> {
        Ok(self.conn.execute(
            "INSERT OR IGNORE INTO user_sentences \
             (project, session, said_at, text, vector, source_ref) VALUES (?1,?2,?3,?4,?5,?6)",
            params![
                project,
                session,
                said_at,
                text,
                encode_vector(vector),
                source_ref
            ],
        )? > 0)
    }

    /// Is this sentence already kept? See `add_sentence`.
    pub fn has_sentence(&self, session: &str, said_at: i64, text: &str) -> rusqlite::Result<bool> {
        self.conn
            .query_row(
                "SELECT 1 FROM user_sentences WHERE session=?1 AND said_at=?2 AND text=?3",
                params![session, said_at, text],
                |_| Ok(()),
            )
            .optional()
            .map(|r| r.is_some())
    }

    /// The sentence of this project closest in meaning to `vector`, if one
    /// reaches `floor`, among those said strictly before `said_at` in another
    /// session or at least `apart` seconds before it. The earliest wins a tie.
    /// Never one said while its session kept nothing, which a switch to off
    /// drops (`forget_unrecorded`) and is asked about here as well.
    pub fn said_before(
        &self,
        project: &str,
        session: &str,
        said_at: i64,
        vector: &[f32],
        floor: f32,
        apart: i64,
    ) -> rusqlite::Result<Option<Earlier>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT text, source_ref, vector, session, said_at FROM user_sentences \
             WHERE project=?1 AND said_at < ?3 AND (session != ?2 OR said_at <= ?3 - ?4) \
             ORDER BY said_at, id",
        )?;
        let mut rows = stmt.query(params![project, session, said_at, apart])?;
        let mut best: Option<Earlier> = None;
        while let Some(row) = rows.next()? {
            let blob = row.get_ref(2)?.as_blob()?;
            let score = dot_bytes(vector, blob);
            let kept = |from: String, at: i64| -> rusqlite::Result<bool> {
                let ms = at * 1000;
                Ok(self
                    .modes_between(&from, ms, ms + 999)?
                    .iter()
                    .all(|m| m.record))
            };
            if score >= floor
                && best.as_ref().is_none_or(|b| score > b.score)
                && kept(row.get(3)?, row.get(4)?)?
            {
                best = Some(Earlier {
                    text: row.get(0)?,
                    source_ref: row.get(1)?,
                    vector: decode_vector(blob),
                    score,
                });
            }
        }
        Ok(best)
    }

    /// The pins and candidates `view` sees with this `status` whose wording
    /// is at least `floor` close to `vector`: (id, agent).
    ///
    /// Not one forgotten by `forget_session`: a dropped branch takes back
    /// what it said, which is not the user deciding a rule should go.
    pub fn pins_near(
        &self,
        view: &View,
        vector: &[f32],
        floor: f32,
        status: &str,
    ) -> rusqlite::Result<Vec<(String, String)>> {
        let (sql, args) = view.select(
            "id, agent, embedding",
            "status=? AND agent IN (?, ?) AND embedding IS NOT NULL \
             AND NOT EXISTS (SELECT 1 FROM meta WHERE key = ? || memories.session_id)",
            &[
                Value::Text(status.into()),
                Value::Text(RETOLD.into()),
                Value::Text(RETOLD_CANDIDATE.into()),
                Value::Text(DISCARDED.into()),
            ],
        );
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let mut rows = stmt.query(params_from_iter(args.iter()))?;
        let mut out = Vec::new();
        while let Some(row) = rows.next()? {
            if dot_bytes(vector, row.get_ref(2)?.as_blob()?) >= floor {
                out.push((row.get(0)?, row.get(1)?));
            }
        }
        Ok(out)
    }

    /// Store a pin with its vector, replacing the pins it repeats: they
    /// become its history, as a superseded memory does.
    ///
    /// A candidate also keeps `rewords`, the shown pins it re-words but may
    /// not replace until approved (`release`), plus those of the candidates
    /// it replaces: a reversal said a third time still re-words the pin the
    /// second one did, though it may sit too far from that pin to find it.
    /// A pin replaces those too, as approving the candidates it replaces
    /// would have.
    ///
    /// A replaced candidate keeps its own record: discarding the session
    /// that replaced it (`forget_session`) makes it current again, and it
    /// must still re-word what it did.
    pub fn pin(
        &mut self,
        new: NewMemory,
        vector: &[f32],
        replaces: &[String],
        rewords: &[String],
    ) -> rusqlite::Result<Memory> {
        let candidate = new.agent == RETOLD_CANDIDATE;
        let tx = self.conn.transaction()?;
        let m = insert_tx(&tx, new)?;
        tx.execute(
            "UPDATE memories SET embedding = ?2, embedded = 1 WHERE id = ?1",
            params![m.id, encode_vector(vector)],
        )?;
        supersede_rows(&tx, &m.id, replaces)?;
        let mut kept: Vec<String> = rewords.to_vec();
        for old in replaces {
            let key = rewords_key(old);
            let had: Option<String> = tx
                .query_row("SELECT value FROM meta WHERE key = ?1", [&key], |r| {
                    r.get(0)
                })
                .optional()?;
            for pin in had.iter().flat_map(|v| v.split(',')) {
                if !kept.iter().any(|k| k == pin) {
                    kept.push(pin.to_string());
                }
            }
        }
        kept.retain(|k| !replaces.contains(k));
        if candidate {
            if !kept.is_empty() {
                tx.execute(
                    "INSERT OR REPLACE INTO meta (key, value) VALUES (?1, ?2)",
                    params![rewords_key(&m.id), kept.join(",")],
                )?;
            }
        } else if let Some(project) = &m.project {
            let pins = current_pins(&tx, project, &kept, &m.id)?;
            supersede_rows(&tx, &m.id, &pins)?;
        }
        tx.commit()?;
        Ok(m)
    }

    /// What a model about to read more of `session` is shown as already
    /// stored, newest first: what it left in `scope` before, and the pinned
    /// rules that hold in `project`. Nothing that is held back from sessions:
    /// a model that leaves out what it is shown would leave out the user
    /// saying it themselves, and the held one never reaches anybody.
    pub fn already_stored(
        &self,
        session: Option<&str>,
        scope: Option<&str>,
        project: Option<&str>,
    ) -> rusqlite::Result<Vec<Memory>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {COLS} FROM memories WHERE session_id = ?1 AND status = 'active' \
               AND scope IS ?2 AND agent NOT IN ({}, '{RETOLD}') ORDER BY rowid DESC",
            never_pushed_sql()
        ))?;
        let mut stored: Vec<Memory> = stmt
            .query_map(params![session, scope], Memory::from_row)?
            .collect::<rusqlite::Result<_>>()?;
        let pins = self.rules(&match project {
            Some(p) => View::in_project(p),
            None => View::exactly(None),
        })?;
        stored.splice(0..0, pins.into_iter().filter(|p| p.agent == RETOLD));
        Ok(stored)
    }

    /// Current pins and candidates `view` sees, newest re-telling first.
    pub fn rules(&self, view: &View) -> rusqlite::Result<Vec<Memory>> {
        // `seq` because an ORDER BY over a UNION can name only what it returns.
        let (mut sql, args) = view.select(
            &format!("{COLS}, rowid AS seq"),
            "status='active' AND agent IN (?, ?)",
            &[
                Value::Text(RETOLD.into()),
                Value::Text(RETOLD_CANDIDATE.into()),
            ],
        );
        sql.push_str(" ORDER BY said_at DESC, seq DESC");
        let mut stmt = self.conn.prepare(&sql)?;
        stmt.query_map(params_from_iter(args.iter()), Memory::from_row)?
            .collect()
    }
}

/// An earlier sentence a new one repeats: see `Store::said_before`.
#[derive(Debug, Clone)]
pub struct Earlier {
    pub text: String,
    pub source_ref: Option<String>,
    pub vector: Vec<f32>,
    pub score: f32,
}

// ---- internals -----------------------------------------------------------

/// Meta key holding the pins a waiting re-telling re-words: see `Store::pin`.
fn rewords_key(candidate: &str) -> String {
    format!("retold_near:{candidate}")
}

/// The shown pins of `project` that the pins `named` in a re-telling's
/// record are now, `not` aside: each followed along what superseded it, since
/// the pin a waiting re-telling re-words may since have been replaced by a
/// newer wording, said with a key or approved. By project and not by `View`:
/// both callers hand the result to `supersede_rows`, which leaves alone
/// every row outside the scope of the pin that replaces them.
fn current_pins(
    conn: &Connection,
    project: &str,
    named: &[String],
    not: &str,
) -> rusqlite::Result<Vec<String>> {
    let mut stmt = conn.prepare_cached(
        "WITH RECURSIVE head(id, n) AS (SELECT ?1, 0 UNION ALL \
           SELECT m.superseded_by, head.n + 1 FROM memories m JOIN head ON m.id = head.id \
           WHERE m.status = 'superseded' AND m.superseded_by IS NOT NULL AND head.n < 64) \
         SELECT m.id FROM head JOIN memories m ON m.id = head.id \
         WHERE m.status = 'active' AND m.agent = ?2 AND m.project = ?3",
    )?;
    let mut out = Vec::new();
    for id in named {
        for pin in stmt.query_map(params![id, RETOLD, project], |r| r.get::<_, String>(0))? {
            let pin = pin?;
            if pin != not && !out.contains(&pin) {
                out.push(pin);
            }
        }
    }
    Ok(out)
}

/// Mark the still-active rows of `olds` superseded by `by`, out of the index:
/// those in `by`'s scope, since a chain of versions stays in one.
fn supersede_rows(tx: &Connection, by: &str, olds: &[String]) -> rusqlite::Result<()> {
    let Some(scope) = indexed_row(tx, by)?.map(|r| r.scope) else {
        return Ok(());
    };
    for old in olds {
        if let Some(row) = indexed_row(tx, old)?.filter(|r| r.active && r.scope == scope) {
            tx.execute(
                "UPDATE memories SET status='superseded', superseded_by=?1, updated_at=?2 \
                 WHERE id=?3",
                params![by, now(), old],
            )?;
            row.unindex(tx)?;
        }
    }
    Ok(())
}

/// A row's identity in the FTS index: what must be handed back to FTS5 to
/// delete it (external-content tables cannot look the old values up).
struct IndexedRow {
    id: String,
    rowid: i64,
    content: String,
    subject: Option<String>,
    active: bool,
    scope: Option<String>,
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
        "SELECT rowid, content, subject, status, scope FROM memories WHERE id=?1",
        [id],
        |r| {
            Ok(IndexedRow {
                id: id.to_string(),
                rowid: r.get(0)?,
                content: r.get(1)?,
                subject: r.get(2)?,
                active: r.get::<_, String>(3)? == "active",
                scope: r.get(4)?,
            })
        },
    )
    .optional()
}

/// Meta: whose store this is in a team install, as `setup --person` named
/// them. Read by `scope_of` and nothing else.
const PERSON: &str = "person";

/// Give back what `id`, a memory of `session`, replaced from elsewhere:
/// walking back through the session's own drafts, since a session that
/// changed its mind twice holds the other's fact two links down. Only a
/// memory that was current and then replaced comes back (`rowid` below its
/// successor's): one filed straight into history as an older statement was
/// inserted after what it sits under, and never was current. Returns how
/// many came back.
fn restore_replaced(tx: &Connection, id: &str, session: &str) -> rusqlite::Result<usize> {
    let mut restored = 0;
    let mut todo = vec![id.to_string()];
    while let Some(next) = todo.pop() {
        let replaced: Vec<(String, Option<String>)> = {
            let mut stmt = tx.prepare(
                "SELECT p.id, p.session_id FROM memories p JOIN memories s \
                 ON p.superseded_by = s.id \
                 WHERE s.id=?1 AND p.status='superseded' AND p.rowid < s.rowid",
            )?;
            stmt.query_map([&next], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?
        };
        for (earlier, from) in replaced {
            if from.as_deref() == Some(session) {
                todo.push(earlier);
                continue;
            }
            bring_back(tx, &earlier)?;
            restored += 1;
        }
    }
    Ok(restored)
}

/// Drop what `crate::retell` kept from `session` said at or after `second`
/// (whole seconds, so the switch's own second counts as keeping nothing):
/// its sentences with their vectors, and every pin or candidate written
/// from one of them, gone rather than forgotten, since the user never meant
/// the text kept. What such a pin replaced is current again when the pin
/// was; otherwise it points at whatever replaced the pin.
fn forget_unrecorded(tx: &Connection, session: &str, second: i64) -> rusqlite::Result<()> {
    tx.execute(
        "DELETE FROM user_sentences WHERE session=?1 AND said_at >= ?2",
        params![session, second],
    )?;
    let pins: Vec<(String, i64, Option<String>, bool)> = {
        let mut stmt = tx.prepare(
            "SELECT id, rowid, superseded_by, status = 'active' FROM memories \
             WHERE session_id=?1 AND said_at >= ?2 AND agent IN (?3, ?4)",
        )?;
        stmt.query_map(params![session, second, RETOLD, RETOLD_CANDIDATE], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })?
        .collect::<rusqlite::Result<_>>()?
    };
    let gone = |id: &str| pins.iter().find(|p| p.0 == id);
    for (id, rowid, next, active) in &pins {
        // What replaced this pin, past the others going with it, and whether
        // the last of those was the one shown.
        let (mut next, mut shown) = (next.clone(), *active);
        while let Some((_, _, after, on)) = next.as_deref().and_then(gone) {
            (next, shown) = (after.clone(), *on);
        }
        let replaced: Vec<(String, i64, bool)> = {
            let mut stmt = tx.prepare(
                "SELECT id, rowid, status = 'superseded' FROM memories WHERE superseded_by=?1",
            )?;
            stmt.query_map([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<rusqlite::Result<_>>()?
        };
        for (old, old_rowid, superseded) in replaced {
            if gone(&old).is_some() {
                continue;
            }
            if next.is_none() && shown && superseded && old_rowid < *rowid {
                bring_back(tx, &old)?;
            } else {
                tx.execute(
                    "UPDATE memories SET superseded_by=?1 WHERE id=?2",
                    params![next, old],
                )?;
            }
        }
    }
    for (id, ..) in &pins {
        if let Some(row) = indexed_row(tx, id)? {
            row.unindex(tx)?;
        }
        // Links among them first, so the deletes cannot trip the FK.
        tx.execute("UPDATE memories SET superseded_by=NULL WHERE id=?1", [id])?;
        tx.execute("DELETE FROM meta WHERE key = ?1", [rewords_key(id)])?;
    }
    for (id, ..) in &pins {
        tx.execute("DELETE FROM memories WHERE id=?1", [id])?;
    }
    Ok(())
}

/// Make a replaced memory current again, and searchable.
fn bring_back(tx: &Connection, id: &str) -> rusqlite::Result<()> {
    tx.execute(
        "UPDATE memories SET status='active', superseded_by=NULL, updated_at=?1 WHERE id=?2",
        params![now(), id],
    )?;
    if let Some(row) = indexed_row(tx, id)? {
        fts_add(tx, row.rowid, &row.content, row.subject.as_deref())?;
    }
    Ok(())
}

/// The scope a new memory is written in: the one it names, else
/// `person:<name>` in a team install, else none. One function, because the
/// row written and the scope reconcile compares it within must never
/// disagree. A request cannot name a scope (the field is never read from
/// one); only the daemon sets it, from the writing session's mode
/// (`Store::label_for`), so in a team install everything new is personal
/// unless its session is work, by construction rather than by a check
/// somewhere.
fn scope_of(conn: &Connection, new: &NewMemory) -> rusqlite::Result<Option<String>> {
    if new.scope.is_some() {
        return Ok(new.scope.clone());
    }
    let person: Option<String> = conn
        .query_row("SELECT value FROM meta WHERE key = ?1", [PERSON], |r| {
            r.get(0)
        })
        .optional()?;
    Ok(person.map(|name| format!("person:{name}")))
}

/// Meta key naming where a folder that moved is now, `project_moved:<old path>`.
const PROJECT_MOVED: &str = "project_moved:";
/// Meta key naming where a folder was last seen, `project_at:<identity>`
/// (`project::identity`).
const PROJECT_AT: &str = "project_at:";

/// Both kinds of row: no other key comes between them.
const MOVES: &str = "key >= 'project_at:' AND key < 'project_moved;'";

fn moves(conn: &Connection) -> rusqlite::Result<Moves> {
    // A range, not a prefix test: this is asked on every read and write, and
    // meta holds a few rows for every session there ever was.
    let mut q = conn.prepare_cached(&format!("SELECT key, value FROM meta WHERE {MOVES}"))?;
    let mut rows = q.query([])?;
    let mut moves = Moves::default();
    while let Some(row) = rows.next()? {
        let (key, at): (String, String) = (row.get(0)?, row.get(1)?);
        if let Some(id) = key.strip_prefix(PROJECT_AT) {
            moves.known.insert(id.into(), at);
        } else if let Some(old) = key.strip_prefix(PROJECT_MOVED) {
            moves.moved.insert(old.into(), at);
        }
    }
    Ok(moves)
}

fn save_moves(tx: &Connection, moves: &Moves) -> rusqlite::Result<()> {
    tx.execute(&format!("DELETE FROM meta WHERE {MOVES}"), [])?;
    for (prefix, rows) in [(PROJECT_AT, &moves.known), (PROJECT_MOVED, &moves.moved)] {
        for (name, at) in rows {
            tx.execute(
                "INSERT INTO meta (key, value) VALUES (?1, ?2)",
                [&format!("{prefix}{name}"), at],
            )?;
        }
    }
    Ok(())
}

fn follow(conn: &Connection, project: Option<String>) -> rusqlite::Result<Option<String>> {
    project.map(|p| Ok(moves(conn)?.follow(&p))).transpose()
}

/// The projects `table` names, an outer folder before one inside it: where
/// `/a/a` goes to `/a`, what `/a/a/a` held must not go along.
fn projects_in(conn: &Connection, table: &str) -> rusqlite::Result<Vec<String>> {
    let mut q = conn.prepare(&format!(
        "SELECT DISTINCT project FROM {table} WHERE project IS NOT NULL ORDER BY project"
    ))?;
    q.query_map([], |r| r.get(0))?.collect()
}

fn insert_tx(tx: &Connection, new: NewMemory) -> rusqlite::Result<Memory> {
    let ts = now();
    let scope = scope_of(tx, &new)?;
    let m = Memory {
        id: Uuid::now_v7().to_string(),
        kind: new.kind,
        // Every new row comes through here, and a credential is never one
        // of them (`crate::secrets`).
        content: crate::secrets::scrub(&new.content).into_owned(),
        subject: new
            .subject
            .filter(|s| !s.is_empty())
            .map(|s| crate::secrets::scrub(&s).into_owned()),
        project: follow(tx, new.project)?,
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
        said_at: new.said_at.or(Some(ts)),
        scope,
    };
    // Written beside the row rather than through `Memory`, which has no
    // field for either: nothing reads them back but `release` and
    // `View::select`.
    let (held_agent, shadows) = (new.held_agent, new.shadows);
    let (said_from, said_by) = (new.said_from, new.said_by);
    tx.execute(
        &format!(
            "INSERT INTO memories ({COLS}) VALUES \
             (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20)"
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
            m.corroborations,
            m.said_at,
            m.scope
        ],
    )?;
    fts_add(tx, tx.last_insert_rowid(), &m.content, m.subject.as_deref())?;
    // After the rowid has been used, not before it. An UPDATE does not move
    // `last_insert_rowid` and there are no triggers here, so the other order
    // worked — but it worked by a property of the schema rather than of this
    // function, and the cost of not relying on it is a blank line.
    if let Some(held) = held_agent {
        tx.execute(
            "UPDATE memories SET held_agent=?2 WHERE id=?1",
            params![m.id, held],
        )?;
    }
    if said_from.is_some() {
        tx.execute(
            "UPDATE memories SET said_from=?2, said_by=?3 WHERE id=?1",
            params![m.id, said_from, said_by],
        )?;
    }
    if let Some(global) = shadows {
        tx.execute(
            "UPDATE memories SET shadows=?2 WHERE id=?1",
            params![m.id, global],
        )?;
    }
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
    // Every version of the fact, however they link: one memory can have
    // several earlier versions pointing at it — a replaced one, and history
    // distilled later that joined the chain there. Walking one line of links
    // missed the others, and a hard forget then left them behind or failed on
    // the links they still held.
    let mut seen = std::collections::HashSet::new();
    let mut todo = vec![id.to_string()];
    let mut out = Vec::new();
    while let Some(cur) = todo.pop() {
        if !seen.insert(cur.clone()) {
            continue;
        }
        let Some(row) = indexed_row(conn, &cur)? else {
            continue;
        };
        out.push(row);
        let next: Option<String> = conn
            .query_row(
                "SELECT superseded_by FROM memories WHERE id=?1",
                [&cur],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        todo.extend(next);
        let mut stmt = conn.prepare("SELECT id FROM memories WHERE superseded_by=?1")?;
        for earlier in stmt.query_map([&cur], |r| r.get::<_, String>(0))? {
            todo.push(earlier?);
        }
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
    // Searchable by keyword now, so by meaning as soon as it can be. Woken
    // before the commit, which is safe only because the daemon holds one
    // connection: the woken pass waits for this one's lock.
    crate::embed::wake();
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
    let terms = fts_terms(raw);
    (!terms.is_empty()).then(|| terms.join(" OR "))
}

/// The words of a question worth looking for, each quoted for a match.
pub(crate) fn fts_terms(raw: &str) -> Vec<String> {
    raw.split(|c: char| !c.is_alphanumeric() && c != '\'' && c != '-')
        .filter(|t| t.chars().any(|c| c.is_alphanumeric()))
        .filter(|t| !STOPWORDS.contains(&t.to_lowercase().as_str()))
        .map(|t| format!("\"{}\"", t.replace('"', "\"\"")))
        .collect()
}

/// Two rankings merged by position, best first (`Store::hybrid_search`).
pub(crate) fn by_rank<T: Eq + std::hash::Hash>(
    a: impl IntoIterator<Item = T>,
    b: impl IntoIterator<Item = T>,
) -> Vec<(T, f64)> {
    const K: f64 = 60.0; // the usual damping: rank 1 is worth ~1.6× rank 10
    let mut fused: std::collections::HashMap<T, f64> = std::collections::HashMap::new();
    for (rank, id) in a.into_iter().enumerate() {
        *fused.entry(id).or_default() += 1.0 / (K + rank as f64 + 1.0);
    }
    for (rank, id) in b.into_iter().enumerate() {
        *fused.entry(id).or_default() += 1.0 / (K + rank as f64 + 1.0);
    }
    let mut ranked: Vec<(T, f64)> = fused.into_iter().collect();
    ranked.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    ranked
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
/// scale. The local model's scores sit high and close together, so its floor
/// is 0.74; an API embedding spreads them further and takes 0.35. One global
/// constant would be wrong for whichever backend it was not chosen for. The
/// measurement behind the local figure, and why there is no clean gap to put
/// a floor in, is on `local_embed::FLOOR`.
pub(crate) fn floor_override() -> Option<f32> {
    crate::config::var("DELIAS_EMBED_FLOOR").ok()?.parse().ok()
}

fn encode_vector(v: &[f32]) -> Vec<u8> {
    v.iter().flat_map(|f| f.to_le_bytes()).collect()
}

fn decode_vector(bytes: &[u8]) -> Vec<f32> {
    bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|q| f32::from_le_bytes(*q))
        .collect()
}

/// Cosine similarity against a vector still in its stored bytes, given both
/// sides are stored unit-length.
fn dot_bytes(a: &[f32], bytes: &[u8]) -> f32 {
    let (quads, _) = bytes.as_chunks::<4>();
    // A vector written by a different model has a different width; scoring it
    // against this query would compare unrelated numbers.
    if quads.len() != a.len() {
        return f32::MIN;
    }
    a.iter()
        .zip(quads)
        .map(|(x, q)| x * f32::from_le_bytes(*q))
        .sum()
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

/// Which modes a session was in when (`Store::mode_history`).
#[derive(Debug, Clone)]
pub enum ModeHistory {
    /// Never switched since the log began: one mode throughout.
    Steady(SessionMode),
    /// `(unix ms, mode)` per switch, oldest first, the first the mode before
    /// the first switch (`MODE_LOG`).
    Log(Vec<(i64, SessionMode)>),
}

impl ModeHistory {
    /// Every mode from `from_ms` to `to_ms`, oldest first: the one at
    /// `from_ms`, then each switched to by `to_ms`. Never empty, and no two
    /// neighbours alike, since only a change is logged: one entry means one
    /// mode throughout.
    pub fn between(&self, from_ms: i64, to_ms: i64) -> Vec<SessionMode> {
        let log = match self {
            Self::Steady(m) => return vec![*m],
            Self::Log(log) => log,
        };
        let at_start = log
            .iter()
            .take_while(|(at, _)| *at <= from_ms)
            .last()
            .map_or(SessionMode::DEFAULT, |(_, m)| *m);
        std::iter::once(at_start)
            .chain(
                log.iter()
                    .filter(|(at, _)| *at > from_ms && *at <= to_ms)
                    .map(|(_, m)| *m),
            )
            .collect()
    }

    /// The mode at `unix_ms`: the last switch at or before then.
    pub fn at(&self, unix_ms: i64) -> SessionMode {
        self.between(unix_ms, unix_ms)[0]
    }
}

pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

/// Unix milliseconds: a mode switch and the next line said can fall within
/// one second.
pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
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

/// A scratch directory for one test, removed when the test ends, and a sweep
/// of what earlier runs left.
///
/// The directory belongs to the thread that asked for it, and every test runs
/// on a thread of its own, so it goes when the test's thread does: after the
/// test returns or panics, and after everything the test held is dropped. A
/// helper thread the test starts must be handed a path, not ask for one. The
/// name is a uuid: two runs can never pick the same one, which is what stopped
/// a test from opening another run's database.
///
/// Each process also takes out whatever is more than a day old on its way in,
/// for a run killed before its threads finished. Nothing running can be that
/// old.
///
/// Known limit: a directory's own time does not move when a file inside it is
/// written, so anything long-lived parked under `$TMPDIR/delias-…` — a daemon
/// pointed there with `DELIAS_HOME`, say — is swept out from under it by the
/// next test run. Keep a store you care about somewhere else.
#[cfg(test)]
pub(crate) fn scratch(prefix: &str) -> std::path::PathBuf {
    struct Owned(Vec<std::path::PathBuf>);
    impl Drop for Owned {
        fn drop(&mut self) {
            for dir in &self.0 {
                std::fs::remove_dir_all(dir).ok();
                // Where a unit test keeps the key of a store opened here.
                std::fs::remove_file(crate::encrypt::with_suffix(dir, ".key")).ok();
            }
        }
    }
    thread_local!(static OWNED: std::cell::RefCell<Owned> = const {
        std::cell::RefCell::new(Owned(Vec::new()))
    });
    static SWEEP: std::sync::Once = std::sync::Once::new();
    SWEEP.call_once(|| {
        let Ok(entries) = std::fs::read_dir(std::env::temp_dir()) else {
            return;
        };
        for e in entries.flatten() {
            if !e.file_name().to_string_lossy().starts_with("delias-") {
                continue;
            }
            let day = std::time::Duration::from_secs(24 * 60 * 60);
            let stale = e
                .metadata()
                .and_then(|m| m.modified())
                .is_ok_and(|t| t.elapsed().is_ok_and(|age| age > day));
            if !stale {
                continue;
            }
            if e.path().is_dir() {
                std::fs::remove_dir_all(e.path()).ok();
            } else {
                std::fs::remove_file(e.path()).ok();
            }
        }
    });
    let dir = std::env::temp_dir().join(format!("{prefix}-{}", uuid::Uuid::now_v7().simple()));
    std::fs::create_dir_all(&dir).unwrap();
    OWNED.with(|o| o.borrow_mut().0.push(dir.clone()));
    dir
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> Store {
        Store::open(&scratch("delias-test").join("t.db")).unwrap()
    }

    fn hits(s: &Store, q: &str) -> Vec<String> {
        s.search(q, &ListFilter::default())
            .unwrap()
            .into_iter()
            .map(|h| h.memory.content)
            .collect()
    }

    /// A filtered recall ranks only the best matches first and widens when
    /// the filter lets too few of them through: a project's memory ranked
    /// behind hundreds of other projects' is still found, with the global
    /// shelf beside it and the type filter kept, in bm25 order.
    #[test]
    fn a_filtered_recall_reaches_past_other_projects_matches() {
        let mut s = store();
        for i in 0..600 {
            let mut n = NewMemory::new(format!("deploy deploy deploy note {i}"));
            n.project = Some("/other".into());
            s.insert(n).unwrap();
        }
        let mut own =
            NewMemory::new("we deploy from the release branch after a long review of everything");
        own.project = Some("/mine".into());
        own.kind = "procedural".into();
        s.insert(own).unwrap();
        let mut global = NewMemory::new("deploy only on weekdays");
        global.kind = "procedural".into();
        s.insert(global).unwrap();
        let mut wrong_kind = NewMemory::new("deploy happened on friday");
        wrong_kind.project = Some("/mine".into());
        wrong_kind.kind = "episodic".into();
        s.insert(wrong_kind).unwrap();

        let filter = |kind: Option<&str>| ListFilter {
            view: View::in_project("/mine"),
            kind: kind.map(String::from),
            limit: Some(5),
            ..Default::default()
        };
        let found = s.search("deploy", &filter(None)).unwrap();
        let texts: Vec<&str> = found.iter().map(|h| h.memory.content.as_str()).collect();
        assert_eq!(found.len(), 3, "{texts:?}");
        assert!(texts.iter().all(|t| !t.contains("note")), "{texts:?}");
        assert!(found.windows(2).all(|w| w[0].score >= w[1].score));

        let procedural = s.search("deploy", &filter(Some("procedural"))).unwrap();
        assert_eq!(procedural.len(), 2);
        assert!(procedural.iter().all(|h| h.memory.kind == "procedural"));

        let unfiltered = s
            .search(
                "deploy",
                &ListFilter {
                    limit: Some(5),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(unfiltered.len(), 5);
    }

    /// A memory moved to the global shelf is recalled from every project, and
    /// moved back belongs to one again; history rows are not moved.
    #[test]
    fn a_memory_moves_between_shelves() {
        let mut s = store();
        let mut n = NewMemory::new("prefers short answers");
        n.project = Some("/a".into());
        let m = s.insert(n).unwrap();
        let in_b = |s: &Store| {
            !s.search(
                "short answers",
                &ListFilter {
                    view: View::in_project("/b"),
                    ..Default::default()
                },
            )
            .unwrap()
            .is_empty()
        };
        assert!(!in_b(&s));
        assert!(s.move_to(&m.id, None).unwrap());
        assert!(in_b(&s), "a global memory is recalled from another project");
        assert!(s.move_to(&m.id, Some("/a")).unwrap());
        assert!(!in_b(&s));
        s.forget(&m.id, false).unwrap();
        assert!(
            !s.move_to(&m.id, None).unwrap(),
            "a forgotten row is not moved"
        );
    }

    /// Every shelf with and without a project, crossed with every way of
    /// naming scopes, by the rows `select` returns — with an argument of the
    /// caller's in each branch.
    #[test]
    fn a_view_selects_its_shelves_and_scopes() {
        let mut s = store();
        for (content, project, kind, scope) in [
            ("a fact", Some("/a"), "semantic", None),
            ("a team fact", Some("/a"), "semantic", Some("team:a")),
            ("a step", Some("/a"), "procedural", None),
            ("b fact", Some("/b"), "semantic", Some("team:b")),
            ("global fact", None, "semantic", None),
            ("global team fact", None, "semantic", Some("team:a")),
        ] {
            let mut n = NewMemory::new(content);
            n.project = project.map(str::to_string);
            n.kind = kind.into();
            n.scope = scope.map(str::to_string);
            s.insert(n).unwrap();
        }
        let seen = |project: Option<&str>, shelf: Shelf, scopes: &Scopes| {
            let view = View {
                project: project.map(str::to_string),
                shelf,
                scopes: scopes.clone(),
            };
            let (sql, args) = view.select("content", "type = ?", &[Value::Text("semantic".into())]);
            let mut stmt = s.conn.prepare(&sql).unwrap();
            let mut got: Vec<String> = stmt
                .query_map(params_from_iter(args.iter()), |r| r.get(0))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap();
            got.sort();
            got
        };
        use Shelf::*;
        let all = Scopes::All;
        let team_a = Scopes::AnyOf(vec!["team:a".into()]);
        let teams = Scopes::AnyOf(vec!["team:a".into(), "team:b".into()]);
        let none = Scopes::AnyOf(vec![]);
        let unlabelled = Scopes::Is(None);
        let is_b = Scopes::Is(Some("team:b".into()));
        let cases: [(Option<&str>, Shelf, &Scopes, &[&str]); 18] = [
            (
                Some("/a"),
                WithGlobal,
                &all,
                &["a fact", "a team fact", "global fact", "global team fact"],
            ),
            (
                Some("/a"),
                WithGlobal,
                &team_a,
                &["a team fact", "global team fact"],
            ),
            (
                Some("/a"),
                WithGlobal,
                &unlabelled,
                &["a fact", "global fact"],
            ),
            (Some("/a"), Own, &all, &["a fact", "a team fact"]),
            (Some("/a"), Own, &teams, &["a team fact"]),
            (Some("/a"), Own, &is_b, &[]),
            (
                Some("/a"),
                Global,
                &all,
                &["global fact", "global team fact"],
            ),
            (Some("/a"), Global, &none, &[]),
            (Some("/a"), Global, &unlabelled, &["global fact"]),
            (
                None,
                WithGlobal,
                &all,
                &[
                    "a fact",
                    "a team fact",
                    "b fact",
                    "global fact",
                    "global team fact",
                ],
            ),
            (
                None,
                WithGlobal,
                &teams,
                &["a team fact", "b fact", "global team fact"],
            ),
            (None, WithGlobal, &is_b, &["b fact"]),
            (
                None,
                Own,
                &all,
                &[
                    "a fact",
                    "a team fact",
                    "b fact",
                    "global fact",
                    "global team fact",
                ],
            ),
            (None, Own, &none, &[]),
            (None, Own, &unlabelled, &["a fact", "global fact"]),
            (None, Global, &all, &["global fact", "global team fact"]),
            (None, Global, &team_a, &["global team fact"]),
            (Some("/nowhere"), Own, &all, &[]),
        ];
        for (project, shelf, scopes, want) in cases {
            assert_eq!(
                seen(project, shelf, scopes),
                want,
                "{project:?} {shelf:?} {scopes:?}"
            );
        }
    }

    /// A work session reads what is work and the user's pinned rules,
    /// whatever label those carry — once each, on the shelves it reads — and
    /// no rule still waiting or forgotten.
    #[test]
    fn a_work_view_is_its_label_and_the_pinned_rules() {
        let mut s = store();
        let mut ids = std::collections::HashMap::new();
        for (content, project, agent, scope) in [
            ("work note", Some("/a"), "claude-code", Some("work:me")),
            ("work note of b", Some("/b"), "claude-code", Some("work:me")),
            ("global work note", None, "claude-code", Some("work:me")),
            ("personal note", Some("/a"), "claude-code", None),
            ("team note", Some("/a"), "claude-code", Some("team:a")),
            ("pin", Some("/a"), RETOLD, None),
            ("pin of b", Some("/b"), RETOLD, None),
            ("team pin", Some("/a"), RETOLD, Some("team:a")),
            ("work pin", Some("/a"), RETOLD, Some("work:me")),
            ("global pin", None, RETOLD, None),
            ("waiting", Some("/a"), RETOLD_CANDIDATE, None),
            ("old pin", Some("/a"), RETOLD, None),
        ] {
            let mut n = NewMemory::new(content);
            n.project = project.map(str::to_string);
            n.agent = agent.into();
            n.scope = scope.map(str::to_string);
            ids.insert(content, s.insert(n).unwrap().id);
        }
        s.forget(&ids["old pin"], false).unwrap();
        let seen = |project: Option<&str>, shelf: Shelf| {
            let filter = ListFilter {
                view: View {
                    project: project.map(str::to_string),
                    shelf,
                    scopes: Scopes::Work("work:me".into()),
                },
                ..Default::default()
            };
            let mut got: Vec<String> = s
                .list(&filter)
                .unwrap()
                .into_iter()
                .map(|m| m.content)
                .collect();
            got.sort();
            got
        };
        let own = ["pin", "team pin", "work note", "work pin"];
        assert_eq!(seen(Some("/a"), Shelf::Own), own);
        assert_eq!(
            seen(Some("/a"), Shelf::WithGlobal),
            [
                "global pin",
                "global work note",
                "pin",
                "team pin",
                "work note",
                "work pin"
            ]
        );
        assert_eq!(
            seen(None, Shelf::Global),
            ["global pin", "global work note"]
        );
        assert_eq!(seen(None, Shelf::WithGlobal).len(), 8, "every project's");
    }

    #[test]
    fn a_scope_label_is_checked_where_it_comes_in() {
        for good in ["person:ana", "team:core", "role-2:a:b", "person:Ана Ш."] {
            assert_eq!(Scope::parse(good).as_deref(), Ok(good));
        }
        let long = format!("person:{}", "x".repeat(201));
        let kind = format!("{}:x", "k".repeat(33));
        for bad in [
            "",
            "person",
            ":ana",
            "person:",
            "Person:ana",
            "team core:x",
            "project:/a",
            "global:x",
            "person:a,b",
            "person:a\nb",
            "person: ana",
            "person:ana ",
            "person: ",
            &long,
            &kind,
        ] {
            assert!(Scope::parse(bad).is_err(), "{bad:?} was let in");
        }
        assert_eq!(
            Scopes::parse_view("team:a,person:b"),
            Ok(Scopes::AnyOf(vec!["team:a".into(), "person:b".into()]))
        );
        assert!(Scopes::parse_view("").is_err());
        assert!(Scopes::parse_view("team:a,").is_err());
    }

    fn team(content: &str) -> NewMemory {
        let mut n = NewMemory::new(content);
        n.scope = Some("team:core".into());
        n
    }

    /// What `view` lists, by content.
    fn listed(s: &Store, view: View) -> Vec<String> {
        let mut got: Vec<String> = s
            .list(&ListFilter {
                view,
                ..Default::default()
            })
            .unwrap()
            .into_iter()
            .map(|m| m.content)
            .collect();
        got.sort();
        got
    }

    fn any_of(labels: &[&str]) -> Scopes {
        Scopes::AnyOf(labels.iter().map(|l| l.to_string()).collect())
    }

    /// Put in a memory of `scope`, in `project` or on the global shelf.
    fn put(s: &mut Store, content: &str, project: Option<&str>, scope: Option<&str>) -> Memory {
        let mut n = NewMemory::new(content);
        n.project = project.map(str::to_string);
        n.scope = scope.map(str::to_string);
        s.insert(n).unwrap()
    }

    /// A shared memory is read by the scope it was shared with as well as its
    /// own, once, on the shelf it is on, by every kind of reader — and by
    /// nobody else, the readers reconcile compares within among them.
    #[test]
    fn a_shared_memory_is_seen_by_the_scope_it_was_shared_with() {
        let mut s = store();
        let a = put(&mut s, "a note", Some("/a"), Some("team:a"));
        let global = put(&mut s, "a global note", None, Some("team:a"));
        put(&mut s, "a secret", Some("/a"), Some("team:a"));
        put(&mut s, "b note", Some("/a"), Some("team:b"));
        put(&mut s, "work note", Some("/a"), Some("work:me"));
        put(&mut s, "mine", Some("/a"), None);
        let mut pin = NewMemory::new("pin");
        pin.project = Some("/a".into());
        pin.agent = RETOLD.into();
        s.insert(pin).unwrap();
        for with in ["team:b", "work:me"] {
            s.share(&a.id, with).unwrap().unwrap();
            s.share(&global.id, with).unwrap().unwrap();
        }
        let (a, b) = (Some("/a"), Some("/b"));
        use Shelf::*;
        let cases: [(Option<&str>, Shelf, Scopes, &[&str]); 12] = [
            (
                a,
                WithGlobal,
                any_of(&["team:b"]),
                &["a global note", "a note", "b note"],
            ),
            (a, Own, any_of(&["team:b"]), &["a note", "b note"]),
            (a, Global, any_of(&["team:b"]), &["a global note"]),
            (b, WithGlobal, any_of(&["team:b"]), &["a global note"]),
            (
                None,
                WithGlobal,
                any_of(&["team:b"]),
                &["a global note", "a note", "b note"],
            ),
            // Its own and shared with it at once: still one row.
            (
                a,
                WithGlobal,
                any_of(&["team:a", "team:b"]),
                &["a global note", "a note", "a secret", "b note"],
            ),
            (a, WithGlobal, any_of(&["team:c"]), &[]),
            (a, WithGlobal, any_of(&[]), &[]),
            (
                a,
                WithGlobal,
                Scopes::Work("work:me".into()),
                &["a global note", "a note", "pin", "work note"],
            ),
            (
                a,
                Own,
                Scopes::Work("work:me".into()),
                &["a note", "pin", "work note"],
            ),
            (
                a,
                WithGlobal,
                Scopes::Is(Some("team:b".into())),
                &["b note"],
            ),
            (
                a,
                WithGlobal,
                Scopes::All,
                &[
                    "a global note",
                    "a note",
                    "a secret",
                    "b note",
                    "mine",
                    "pin",
                    "work note",
                ],
            ),
        ];
        for (project, shelf, scopes, want) in cases {
            let view = View {
                project: project.map(str::to_string),
                shelf,
                scopes,
            };
            assert_eq!(listed(&s, view.clone()), want, "{view:?}");
        }
        // And found, not only listed; a type asked for still narrows it.
        let found = |kind: &str| {
            s.search(
                "note",
                &ListFilter {
                    view: View {
                        scopes: any_of(&["team:b"]),
                        ..View::in_project("/a")
                    },
                    kind: Some(kind.into()),
                    ..Default::default()
                },
            )
            .unwrap()
            .len()
        };
        assert_eq!((found("semantic"), found("episodic")), (3, 0));
    }

    /// A global memory shared with a scope is hidden from it inside a project
    /// only by a project memory it is shown too. Its own scope has it hidden
    /// either way.
    #[test]
    fn a_shared_global_memory_is_hidden_only_by_what_the_reader_also_sees() {
        let mut s = store();
        let global = put(&mut s, "answers in english", None, Some("team:a"));
        let mut n = NewMemory::new("answers in russian");
        n.project = Some("/a".into());
        n.scope = Some("team:a".into());
        n.shadows = Some(global.id.clone());
        let local = s.insert(n).unwrap();
        let seen = |s: &Store, scopes: Scopes| {
            listed(
                s,
                View {
                    scopes,
                    ..View::in_project("/a")
                },
            )
        };
        let readers = [any_of(&["team:b"]), Scopes::Work("work:me".into())];
        for with in ["team:b", "work:me"] {
            s.share(&global.id, with).unwrap().unwrap();
        }
        for r in &readers {
            assert_eq!(seen(&s, r.clone()), ["answers in english"], "{r:?}");
        }
        assert_eq!(seen(&s, any_of(&["team:a"])), ["answers in russian"]);
        for with in ["team:b", "work:me"] {
            s.share(&local.id, with).unwrap().unwrap();
        }
        for r in &readers {
            assert_eq!(seen(&s, r.clone()), ["answers in russian"], "{r:?}");
        }
    }

    /// Nothing personal, held back, pinned or gone is shared, nor a memory
    /// with its own scope; and the grant says who made it and is made once.
    #[test]
    fn only_a_current_memory_of_a_scope_that_is_not_personal_is_shared() {
        let mut s = store();
        let held: Vec<(Memory, NotShared)> = NEVER_PUSHED
            .iter()
            .map(|agent| (*agent, NotShared::Held))
            .chain([(RETOLD, NotShared::Rule)])
            .map(|(agent, why)| {
                let mut n = team(agent);
                n.agent = agent.into();
                (s.insert(n).unwrap(), why)
            })
            .collect();
        let forgotten = s.insert(team("forgotten")).unwrap();
        s.forget(&forgotten.id, false).unwrap();
        let unlabelled = put(&mut s, "unlabelled", None, None);
        let bob = put(&mut s, "bob's", None, Some("person:bob"));
        let core = s.insert(team("deploys on fridays")).unwrap();
        let cases = [
            (&unlabelled, NotShared::Personal),
            (&bob, NotShared::Personal),
            (&forgotten, NotShared::Gone),
        ];
        for (m, why) in cases.into_iter().chain(held.iter().map(|(m, w)| (m, *w))) {
            assert_eq!(s.share(&m.id, "team:b").unwrap(), Err(why), "{m:?}");
            assert_eq!(s.audience(&m.id).unwrap(), []);
        }
        assert_eq!(
            s.share("no-such-id", "team:b").unwrap(),
            Err(NotShared::Gone)
        );
        assert_eq!(s.share(&core.id, "team:core").unwrap(), Err(NotShared::Own));

        let first = s.share(&core.id, "team:b").unwrap().unwrap();
        assert_eq!(first[0].granted_by, "person:me");
        s.set_person("ana").unwrap();
        s.conn
            .execute("UPDATE memory_audience SET granted_at = 7", [])
            .unwrap();
        let again = s.share(&core.id, "team:b").unwrap().unwrap();
        assert_eq!((again.len(), again[0].granted_at), (1, 7), "{again:?}");
        let both = s.share(&core.id, "team:c").unwrap().unwrap();
        assert_eq!(both[1].granted_by, "person:ana");
    }

    /// A newer version is shown to whoever the older one was, unless it is
    /// held back or a rule of the user's; a discard gives back the older one
    /// as it was shown, and unsharing reaches every version.
    #[test]
    fn a_newer_version_is_shared_as_the_older_was() {
        let mut s = store();
        let seen_by_b = |s: &Store| {
            listed(
                s,
                View {
                    scopes: any_of(&["team:b"]),
                    ..Default::default()
                },
            )
        };
        let from = |content: &str, agent: &str| {
            let mut n = team(content);
            n.session_id = Some("branch".into());
            n.agent = agent.into();
            n
        };
        let v1 = s.insert(team("the queue is rabbitmq")).unwrap();
        s.share(&v1.id, "team:b").unwrap().unwrap();
        let v2 = s
            .supersede(&v1.id, from("the queue is kafka", "claude-code"))
            .unwrap()
            .unwrap();
        assert_eq!(seen_by_b(&s), ["the queue is kafka"]);
        assert_eq!(s.audience(&v2.id).unwrap(), s.audience(&v1.id).unwrap());
        s.forget_session("branch").unwrap();
        assert_eq!(seen_by_b(&s), ["the queue is rabbitmq"]);

        // Unshared by its newest version, the older one is not shown either
        // once a discard brings it back. Doing it twice is fine.
        let v3 = s
            .supersede(&v1.id, from("the queue is nats", "claude-code"))
            .unwrap()
            .unwrap();
        assert!(s.unshare(&v3.id, "team:b").unwrap());
        assert!(s.unshare(&v3.id, "team:b").unwrap());
        assert!(!s.unshare("no-such-id", "team:b").unwrap());
        s.forget_session("branch").unwrap();
        assert_eq!(s.get(&v1.id).unwrap().unwrap().status, "active");
        assert_eq!(seen_by_b(&s), [""; 0]);

        for agent in NEVER_PUSHED.into_iter().chain([RETOLD]) {
            let old = s.insert(team("the cache is redis")).unwrap();
            s.share(&old.id, "team:b").unwrap().unwrap();
            let new = s
                .supersede(&old.id, from("the cache is valkey", agent))
                .unwrap()
                .unwrap();
            assert_eq!(s.audience(&new.id).unwrap(), [], "{agent}");
            assert_eq!(seen_by_b(&s), [""; 0], "{agent}");
        }
    }

    /// Made personal, a memory is shown to nobody else; made work again it
    /// stays so. A hard forget leaves no grant of any version behind.
    #[test]
    fn what_becomes_personal_or_is_deleted_is_shared_no_more() {
        let mut s = store();
        let grants = |s: &Store| -> i64 {
            s.conn
                .query_row("SELECT count(*) FROM memory_audience", [], |r| r.get(0))
                .unwrap()
        };
        let m = put(&mut s, "the target is k8s", None, Some("work:me"));
        s.share(&m.id, "team:b").unwrap().unwrap();
        assert!(s.set_label(&m.id, Mode::Work).unwrap());
        assert_eq!(grants(&s), 1, "already work: nothing changes");
        assert!(s.set_label(&m.id, Mode::Personal).unwrap());
        assert_eq!(grants(&s), 0);
        assert!(s.set_label(&m.id, Mode::Work).unwrap());
        assert_eq!(s.audience(&m.id).unwrap(), []);

        s.share(&m.id, "team:b").unwrap().unwrap();
        let mut n = NewMemory::new("the target is nomad");
        n.scope = Some("work:me".into());
        let newer = s.supersede(&m.id, n).unwrap().unwrap();
        assert_eq!(grants(&s), 2);
        assert!(s.set_label(&newer.id, Mode::Personal).unwrap());
        let back = s.get(&m.id).unwrap().unwrap();
        assert_eq!(
            (back.status.as_str(), grants(&s)),
            ("active", 0),
            "the version given back is shown to nobody either"
        );

        s.share(&m.id, "team:b").unwrap().unwrap();
        assert!(s.forget(&m.id, true).unwrap());
        assert_eq!(grants(&s), 0);
    }

    /// Naming the person, and naming them again, carries the labels memories
    /// were shared with and who shared them along, also where a memory was
    /// shared with both the old label and the new.
    #[test]
    fn naming_the_person_renames_who_a_memory_is_shared_with() {
        let mut s = store();
        let m = s.insert(team("deploys on fridays")).unwrap();
        let shown = |s: &Store| -> Vec<(String, String)> {
            s.audience(&m.id)
                .unwrap()
                .into_iter()
                .map(|g| (g.scope, g.granted_by))
                .collect()
        };
        let by = |scopes: &[&str], who: &str| -> Vec<(String, String)> {
            scopes
                .iter()
                .map(|s| (s.to_string(), who.to_string()))
                .collect()
        };
        for with in ["work:me", "work:ana", "team:b"] {
            s.share(&m.id, with).unwrap().unwrap();
        }
        s.set_person("ana").unwrap();
        assert_eq!(shown(&s), by(&["team:b", "work:ana"], "person:ana"));
        for with in ["person:ana", "person:bea", "work:bea"] {
            s.share(&m.id, with).unwrap().unwrap();
        }
        s.set_person("bea").unwrap();
        assert_eq!(
            shown(&s),
            by(&["person:bea", "team:b", "work:bea"], "person:bea")
        );
    }

    /// A grant alone opens nothing: a memory an older version, which knows of
    /// no grants, has since made personal or held back is not read by one.
    #[test]
    fn a_grant_does_not_open_what_became_personal_without_it() {
        for changed in ["scope='person:ana'", "scope=NULL", "agent='unvouched'"] {
            let mut s = store();
            let m = s.insert(team("deploys on fridays")).unwrap();
            s.share(&m.id, "work:me").unwrap().unwrap();
            let view = View {
                scopes: Scopes::Work("work:me".into()),
                ..Default::default()
            };
            assert!(s.get_in(&view, &m.id).unwrap().is_some());
            s.conn
                .execute(&format!("UPDATE memories SET {changed}"), [])
                .unwrap();
            assert!(s.get_in(&view, &m.id).unwrap().is_none(), "{changed}");
        }
    }

    /// One memory by its id, as a view sees it: its own scope's, any version;
    /// another's only while shared, and only the current one.
    #[test]
    fn one_memory_is_read_as_the_view_sees_it() {
        let mut s = store();
        let v1 = s.insert(team("deploys on fridays")).unwrap();
        let v2 = s
            .supersede(&v1.id, team("deploys on mondays"))
            .unwrap()
            .unwrap();
        let sees = |s: &Store, scopes: Scopes, id: &str| {
            let view = View {
                scopes,
                ..Default::default()
            };
            s.get_in(&view, id).unwrap().is_some()
        };
        assert!(sees(&s, Scopes::All, &v1.id));
        assert!(sees(&s, any_of(&["team:core"]), &v1.id));
        assert!(!sees(&s, any_of(&["team:b"]), &v2.id));
        s.share(&v2.id, "team:b").unwrap().unwrap();
        assert!(sees(&s, any_of(&["team:b"]), &v2.id));
        // Replaced in its turn, it keeps its grant and is history.
        let v3 = s
            .supersede(&v2.id, team("deploys on tuesdays"))
            .unwrap()
            .unwrap();
        assert!(sees(&s, any_of(&["team:b"]), &v3.id));
        assert!(!sees(&s, any_of(&["team:b"]), &v2.id));
        assert!(!sees(&s, Scopes::All, "no-such-id"));
    }

    /// Replacing, and filing into history, stay inside a scope however the
    /// call arrives: these are the store's own checks, not reconcile's.
    #[test]
    fn a_memory_is_replaced_only_from_inside_its_scope() {
        let mut s = store();
        let held = s.insert(team("deploys happen on fridays")).unwrap();
        assert!(
            s.supersede(&held.id, NewMemory::new("deploys moved to thursdays"))
                .unwrap()
                .is_none()
        );
        assert!(
            s.record_superseded(NewMemory::new("deploys were on mondays"), &held.id)
                .unwrap()
                .is_none()
        );
        assert_eq!(s.get(&held.id).unwrap().unwrap().status, "active");
        assert_eq!(s.chain(&held.id).unwrap().len(), 1);
        assert!(
            s.supersede(&held.id, team("deploys moved to thursdays"))
                .unwrap()
                .is_some(),
            "and from inside it, it is"
        );
    }

    /// A pin replaces, and a waiting re-telling re-words, only pins of its
    /// own scope — named outright or found by meaning.
    #[test]
    fn a_pin_replaces_and_rewords_only_pins_of_its_scope() {
        let mut s = store();
        let v = [1.0, 0.0, 0.0];
        let pin = |content: &str, agent: &str, scope: Option<&str>| {
            let mut n = NewMemory::new(content);
            n.kind = "procedural".into();
            n.project = Some("/w".into());
            n.agent = agent.into();
            n.scope = scope.map(str::to_string);
            n
        };
        let theirs = s
            .pin(
                pin("always answer in english", RETOLD, Some("team:core")),
                &v,
                &[],
                &[],
            )
            .unwrap();
        s.pin(
            pin("answer in english, always", RETOLD, None),
            &v,
            std::slice::from_ref(&theirs.id),
            &[],
        )
        .unwrap();
        assert_eq!(s.get(&theirs.id).unwrap().unwrap().status, "active");
        let waiting = s
            .pin(
                pin("english answers, always", RETOLD_CANDIDATE, None),
                &v,
                &[],
                &[],
            )
            .unwrap();
        assert!(
            !s.pins_reworded_by(&waiting.id)
                .unwrap()
                .contains(&theirs.id)
        );
        assert!(s.release(&waiting.id).unwrap());
        assert_eq!(s.get(&theirs.id).unwrap().unwrap().status, "active");
    }

    /// The three shelves a list can show: one project's own, the global one,
    /// and one project as its sessions see it.
    #[test]
    fn a_list_shows_one_shelf_at_a_time() {
        let mut s = store();
        let mut put = |content: &str, project: Option<&str>| {
            let mut n = NewMemory::new(content);
            n.project = project.map(str::to_string);
            s.insert(n).unwrap();
        };
        put("uses pnpm", Some("/a"));
        put("deploys on fridays", Some("/b"));
        put("prefers short answers", None);
        let shelf = |project: Option<&str>, shelf: Option<Shelf>| {
            let mut got: Vec<String> = s
                .list(&ListFilter {
                    view: View {
                        project: project.map(str::to_string),
                        shelf: shelf.unwrap_or(Shelf::Own),
                        ..Default::default()
                    },
                    ..Default::default()
                })
                .unwrap()
                .into_iter()
                .map(|m| m.content)
                .collect();
            got.sort();
            got
        };
        assert_eq!(shelf(Some("/a"), None), vec!["uses pnpm"]);
        assert_eq!(
            shelf(None, Some(Shelf::Global)),
            vec!["prefers short answers"]
        );
        assert_eq!(
            shelf(Some("/a"), Some(Shelf::WithGlobal)),
            vec!["prefers short answers", "uses pnpm"]
        );
        assert_eq!(shelf(None, None).len(), 3);
    }

    /// A memory keeps the mode it was saved in: switching a session back and
    /// forth relabels nothing it saved, in either direction, and gives back
    /// nothing it replaced. The log answers which mode it was in when. A
    /// fork starts in its parent's mode.
    #[test]
    fn switching_a_session_never_relabels_what_it_saved() {
        let mut s = store();
        let saved_in = |s: &mut Store, content: &str, session: &str| {
            let who = Who {
                session: Some(session.into()),
                ..Default::default()
            };
            let mut n = NewMemory::new(content);
            n.session_id = Some(session.into());
            n.scope = s.label_of(&who).unwrap();
            s.insert(n).unwrap()
        };
        let label = |s: &Store, id: &str| s.get(id).unwrap().unwrap().scope;
        let work = Some("work:me".to_string());
        let mode = |s: &Store, session: &str| {
            s.mode_of(&Who {
                session: Some(session.into()),
                hint: None,
                among: Vec::new(),
            })
            .unwrap()
        };
        assert_eq!(mode(&s, "w1"), SessionMode::DEFAULT, "nobody chose");
        let tick = || {
            std::thread::sleep(std::time::Duration::from_millis(3));
            let t = now_ms();
            std::thread::sleep(std::time::Duration::from_millis(3));
            t
        };

        let t_personal = tick();
        let personal = saved_in(&mut s, "the user likes tea", "s2");
        assert_eq!(
            s.set_session_mode("s2", Choice::Work).unwrap().mode,
            Mode::Work
        );
        let t_work = tick();
        let at_work = saved_in(&mut s, "the deploy target is k8s", "s2");
        // In work, it replaces another work session's fact.
        s.set_session_mode("w1", Choice::Work).unwrap();
        let theirs = saved_in(&mut s, "the queue is rabbitmq", "w1");
        let mut newer = NewMemory::new("the queue is kafka");
        newer.session_id = Some("s2".into());
        newer.scope = work.clone();
        s.supersede(&theirs.id, newer).unwrap().unwrap();
        assert_eq!(
            s.set_session_mode("s2", Choice::Personal).unwrap(),
            SessionMode::DEFAULT
        );
        let t_back = tick();
        let back = saved_in(&mut s, "the user cycles to work", "s2");

        assert_eq!(label(&s, &personal.id), None, "personal stays personal");
        assert_eq!(label(&s, &at_work.id), work, "work stays work");
        assert_eq!(label(&s, &back.id), None);
        assert_eq!(
            s.get(&theirs.id).unwrap().unwrap().status,
            "superseded",
            "leaving work gives nothing back"
        );
        assert_eq!(s.mode_at("s2", t_personal).unwrap(), SessionMode::DEFAULT);
        assert_eq!(s.mode_at("s2", t_work).unwrap().mode, Mode::Work);
        assert_eq!(s.mode_at("s2", t_back).unwrap(), SessionMode::DEFAULT);
        assert_eq!(
            s.mode_at("never-switched", t_work).unwrap(),
            SessionMode::DEFAULT
        );
        // Off keeps the view and records the choice, and when.
        let m = s.set_session_mode("w1", Choice::Off).unwrap();
        assert_eq!((m.mode, m.record), (Mode::Work, false));
        let t_off = tick();
        assert!(!s.mode_at("w1", t_off).unwrap().record);
        assert!(s.mode_at("w1", t_work).unwrap().record);

        // A session chosen work by an earlier version, with no log, reads as
        // work before its first switch here.
        s.meta_set(&format!("{SESSION_MODE}old"), "work").unwrap();
        let t_old = tick();
        assert_eq!(s.mode_at("old", t_old).unwrap().mode, Mode::Work);
        s.set_session_mode("old", Choice::Personal).unwrap();
        assert_eq!(s.mode_at("old", t_old).unwrap().mode, Mode::Work);
        assert_eq!(
            s.mode_at("old", now_ms() + 1).unwrap(),
            SessionMode::DEFAULT
        );

        s.meta_set(&format!("{}fork", crate::watcher::FORKED_FROM), "w1")
            .unwrap();
        assert_eq!(
            mode(&s, "fork"),
            mode(&s, "w1"),
            "a fork starts as its parent"
        );
        let hinted = Who {
            session: Some("fork".into()),
            hint: Some(Choice::Personal),
            among: Vec::new(),
        };
        assert_eq!(
            s.mode_of(&hinted).unwrap(),
            SessionMode::DEFAULT,
            "the env first"
        );
        let chosen = Who {
            session: Some("w1".into()),
            hint: Some(Choice::Personal),
            among: Vec::new(),
        };
        assert_eq!(
            s.mode_of(&chosen).unwrap(),
            mode(&s, "w1"),
            "a choice beats the env"
        );
        assert!(s.meta_get(MODES_USED).unwrap().is_some());
    }

    /// A fork that never chose a mode reads its parent's log: its copied
    /// history was said in the parent's modes as they were then, so a
    /// summary retelling it is not read as one mode throughout. Choosing,
    /// it starts its own log from its parent's.
    #[test]
    fn a_fork_reads_its_parents_modes_as_they_were() {
        let mut s = store();
        let tick = || {
            std::thread::sleep(std::time::Duration::from_millis(3));
            let t = now_ms();
            std::thread::sleep(std::time::Duration::from_millis(3));
            t
        };
        let t_personal = tick();
        s.set_session_mode("par", Choice::Work).unwrap();
        let t_work = tick();
        s.meta_set(&format!("{}fork", crate::watcher::FORKED_FROM), "par")
            .unwrap();
        assert_eq!(s.mode_at("fork", t_personal).unwrap(), SessionMode::DEFAULT);
        assert_eq!(s.mode_at("fork", t_work).unwrap().mode, Mode::Work);
        assert_eq!(s.modes_between("fork", 0, t_work).unwrap().len(), 2);
        s.set_session_mode("fork", Choice::Off).unwrap();
        assert_eq!(s.mode_at("fork", t_personal).unwrap(), SessionMode::DEFAULT);
        assert_eq!(s.mode_at("fork", t_work).unwrap().mode, Mode::Work);
        assert!(!s.mode_at("fork", now_ms() + 1).unwrap().record);
    }

    /// "Make this personal: …" said in a work session is a line before the
    /// agent's tool call, so its switch from work to personal is logged from
    /// that prompt; its switch to work keeps its own time.
    #[test]
    fn the_agents_switch_from_work_to_personal_starts_at_the_prompt_that_asked() {
        let mut s = store();
        s.set_session_mode("a", Choice::Work).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(5));
        s.note_prompt("a").unwrap();
        let asked = now_ms();
        std::thread::sleep(std::time::Duration::from_millis(20));
        s.set_session_mode_by_agent("a", Choice::Personal).unwrap();
        assert_eq!(s.mode_at("a", asked).unwrap(), SessionMode::DEFAULT);

        s.note_prompt("b").unwrap();
        let asked = now_ms();
        std::thread::sleep(std::time::Duration::from_millis(20));
        s.set_session_mode_by_agent("b", Choice::Work).unwrap();
        assert_eq!(s.mode_at("b", asked).unwrap(), SessionMode::DEFAULT);
        assert_eq!(s.mode_at("b", now_ms()).unwrap().mode, Mode::Work);
    }

    /// A switch to off by the agent's tool is logged from the last prompt,
    /// so the line that asked for it reads as not recording; anyone else's
    /// keeps its own time; and none is logged before the last switch.
    #[test]
    fn the_agents_switch_to_off_starts_at_the_prompt_that_asked() {
        let mut s = store();
        // Before the prompt is noted: the asking line is never later than it.
        let asked = now_ms();
        s.note_prompt("a").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        s.set_session_mode_by_agent("a", Choice::Off).unwrap();
        assert!(!s.mode_at("a", asked).unwrap().record, "the asking line");
        assert!(s.mode_at("a", asked - PROMPT_SLACK_MS - 1).unwrap().record);

        s.note_prompt("b").unwrap();
        let asked = now_ms();
        std::thread::sleep(std::time::Duration::from_millis(20));
        s.set_session_mode("b", Choice::Off).unwrap();
        assert!(s.mode_at("b", asked).unwrap().record, "its own time");

        s.note_prompt("c").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(5));
        let between = now_ms();
        std::thread::sleep(std::time::Duration::from_millis(5));
        s.set_session_mode("c", Choice::Work).unwrap();
        s.set_session_mode_by_agent("c", Choice::Off).unwrap();
        assert_eq!(
            s.modes_between("c", 0, between).unwrap(),
            vec![SessionMode::DEFAULT],
            "not logged before the switch to work"
        );
        assert!(!s.mode_at("c", now_ms() + 1).unwrap().record);
        // Back on: the agent's tool keeps its own time there.
        s.set_session_mode_by_agent("c", Choice::Work).unwrap();
        assert!(s.mode_at("c", now_ms() + 1).unwrap().record);
    }

    /// A person moves one current memory between personal and work; history
    /// and the user's own rules stay where they are.
    #[test]
    fn a_person_moves_one_memory_between_personal_and_work() {
        let mut s = store();
        let label = |s: &Store, id: &str| s.get(id).unwrap().unwrap().scope;
        let global = s
            .insert(NewMemory::new("deploys happen on tuesdays"))
            .unwrap();
        let mut local = NewMemory::new("alpha deploys on thursdays");
        local.project = Some("/p".into());
        local.shadows = Some(global.id.clone());
        let local = s.insert(local).unwrap();
        let in_p = |s: &Store| -> Vec<String> {
            s.list(&ListFilter {
                view: View::in_project("/p"),
                ..Default::default()
            })
            .unwrap()
            .into_iter()
            .map(|m| m.content)
            .collect()
        };
        assert!(!in_p(&s).contains(&global.content), "shadowed before");
        assert!(s.set_label(&local.id, Mode::Work).unwrap());
        assert_eq!(label(&s, &local.id).as_deref(), Some("work:me"));
        assert!(
            in_p(&s).contains(&global.content),
            "a link holds within one label"
        );
        assert!(s.set_label(&local.id, Mode::Personal).unwrap());
        assert_eq!(label(&s, &local.id), None);
        assert!(!in_p(&s).contains(&global.content), "and holds again");

        let old = s.insert(NewMemory::new("the editor is vim")).unwrap();
        s.supersede(&old.id, NewMemory::new("the editor is helix"))
            .unwrap()
            .unwrap();
        assert!(!s.set_label(&old.id, Mode::Work).unwrap(), "history stays");
        let mut pin = NewMemory::new("answer in english");
        pin.agent = RETOLD.into();
        let pin = s.insert(pin).unwrap();
        assert!(!s.set_label(&pin.id, Mode::Work).unwrap(), "rules stay");
        assert!(!s.set_label("no-such-id", Mode::Work).unwrap());

        // Made personal, a work memory gives work sessions back the work
        // memory it replaced; made work again, it gives nothing back.
        let work_view = View {
            scopes: Scopes::AnyOf(vec!["work:me".into()]),
            ..View::in_project("/p")
        };
        let in_work = |s: &Store| -> Vec<String> {
            s.list(&ListFilter {
                view: work_view.clone(),
                ..Default::default()
            })
            .unwrap()
            .into_iter()
            .map(|m| m.content)
            .collect()
        };
        let mut queue = NewMemory::new("the queue is rabbitmq");
        queue.scope = Some("work:me".into());
        let queue = s.insert(queue).unwrap();
        let mut newer = NewMemory::new("the queue is kafka");
        newer.scope = Some("work:me".into());
        let newer = s.supersede(&queue.id, newer).unwrap().unwrap();
        assert_eq!(in_work(&s), vec!["the queue is kafka".to_string()]);
        assert!(s.set_label(&newer.id, Mode::Personal).unwrap());
        assert_eq!(in_work(&s), vec!["the queue is rabbitmq".to_string()]);
        let found = s.search(
            "rabbitmq",
            &ListFilter {
                view: work_view.clone(),
                ..Default::default()
            },
        );
        assert_eq!(found.unwrap().len(), 1, "searchable again");
        assert!(s.set_label(&newer.id, Mode::Work).unwrap());
        assert_eq!(s.get(&queue.id).unwrap().unwrap().status, "active");

        // In a team install, personal is the person's own label.
        s.set_person("ana").unwrap();
        assert!(s.set_label(&local.id, Mode::Work).unwrap());
        assert_eq!(label(&s, &local.id).as_deref(), Some("work:ana"));
        assert!(s.set_label(&local.id, Mode::Personal).unwrap());
        assert_eq!(label(&s, &local.id).as_deref(), Some("person:ana"));
    }

    /// A caller that may be in any of several sessions reads as the
    /// strictest of them and writes work only if all of them are: a personal
    /// session's note never becomes work.
    #[test]
    fn a_caller_in_one_of_several_sessions_reads_strictest_and_writes_work_only_if_all_are() {
        let mut s = store();
        s.set_session_mode("w", Choice::Work).unwrap();
        let among = |sessions: &[&str]| Who {
            among: sessions.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        };
        let both = among(&["p", "w"]);
        assert_eq!(s.mode_of(&both).unwrap().mode, Mode::Work);
        assert_eq!(s.label_of(&both).unwrap(), None);
        assert_eq!(s.label_of(&among(&["w", "p"])).unwrap(), None);
        s.set_session_mode("w2", Choice::Work).unwrap();
        assert_eq!(
            s.label_of(&among(&["w", "w2"])).unwrap().as_deref(),
            Some("work:me"),
            "every one of them is work"
        );
        assert_eq!(
            s.mode_of(&among(&["p", "q"])).unwrap(),
            SessionMode::DEFAULT
        );
        let one = Who {
            session: Some("w".into()),
            ..Default::default()
        };
        assert_eq!(s.label_of(&one).unwrap().as_deref(), Some("work:me"));
        assert!(!s.who_discarded(&both));
        assert!(s.keeps(&both).unwrap());
        s.set_session_mode("w", Choice::Off).unwrap();
        assert!(!s.keeps(&both).unwrap(), "one of them keeps nothing");
        s.set_session_mode("w", Choice::Work).unwrap();
        s.meta_set(&format!("{DISCARDED}p"), "1").unwrap();
        assert!(s.who_discarded(&both));
        assert!(!s.keeps(&both).unwrap(), "one of them was discarded");
    }

    #[test]
    fn naming_the_person_renames_work_memories_too() {
        let mut s = store();
        let mut n = NewMemory::new("the deploy target is k8s");
        n.scope = Some(s.work_label().unwrap());
        let id = s.insert(n).unwrap().id;
        assert_eq!(s.work_label().unwrap(), "work:me");
        s.set_person("ana").unwrap();
        assert_eq!(
            s.get(&id).unwrap().unwrap().scope.as_deref(),
            Some("work:ana")
        );
        s.set_person("bea").unwrap();
        assert_eq!(
            s.get(&id).unwrap().unwrap().scope.as_deref(),
            Some("work:bea")
        );
        assert_eq!(s.work_label().unwrap(), "work:bea");
    }

    /// Discarding a branch forgets what it saved and gives back what it had
    /// replaced from elsewhere; its own drafts stay history.
    #[test]
    fn discarding_a_session_restores_what_it_replaced() {
        let mut s = store();
        let from = |content: &str, session: &str| {
            let mut n = NewMemory::new(content);
            n.session_id = Some(session.into());
            n
        };
        let trunk = s.insert(from("the database is postgres", "trunk")).unwrap();
        let kept = s.insert(from("deploys run on fridays", "trunk")).unwrap();
        // The branch changes the trunk's decision, then changes its own mind.
        let tried = s
            .supersede(&trunk.id, from("the database is sqlite", "branch"))
            .unwrap()
            .unwrap();
        let settled = s
            .supersede(
                &tried.id,
                from("the database is sqlite in WAL mode", "branch"),
            )
            .unwrap()
            .unwrap();
        // And the trunk's own older wording, read later, is filed straight
        // into that fact's history — never current, so never brought back.
        let older = s
            .record_superseded(from("the database was mysql", "trunk"), &settled.id)
            .unwrap()
            .unwrap();
        let draft = s.insert(from("try redis for the cache", "branch")).unwrap();
        s.supersede(&draft.id, from("try memcached for the cache", "branch"))
            .unwrap()
            .unwrap();
        s.insert(from("the branch renamed the crate", "branch"))
            .unwrap();

        assert_eq!(s.forget_session("branch").unwrap(), (3, 1));
        assert_eq!(s.get(&trunk.id).unwrap().unwrap().status, "active");
        assert_eq!(s.get(&kept.id).unwrap().unwrap().status, "active");
        assert_eq!(s.get(&draft.id).unwrap().unwrap().status, "superseded");
        assert_eq!(s.get(&older.id).unwrap().unwrap().status, "superseded");
        assert_eq!(hits(&s, "database"), vec!["the database is postgres"]);
        assert!(s.session_discarded("branch"));
        assert!(
            hits(&s, "cache").is_empty(),
            "a draft of the branch came back"
        );
        assert_eq!(
            s.forget_session("branch").unwrap(),
            (0, 0),
            "twice is nothing"
        );
    }

    /// A memory from before `said_at` existed — or imported from an old
    /// export — has it NULL, and search must still work on it.
    /// A fact with two earlier versions — one it replaced, one said earlier
    /// and distilled later — is one history: shown whole, forgotten whole.
    #[test]
    fn one_long_memory_does_not_empty_the_context() {
        let mut s = store();
        let mut big = NewMemory::new("x".repeat(1_900));
        big.confidence = 1.0;
        s.insert(big).unwrap();
        s.insert(NewMemory::new("the deploy runs on GitHub Actions"))
            .unwrap();
        let ctx = s.context_for(&View::in_project("/w"), 500).unwrap();
        assert!(ctx.iter().any(|m| m.content.contains("GitHub Actions")));
    }

    #[test]
    fn only_a_current_memory_can_be_replaced() {
        let mut s = store();
        let a = s.insert(NewMemory::new("budget is $50K")).unwrap();
        s.supersede(&a.id, NewMemory::new("budget is $70K"))
            .unwrap()
            .unwrap();
        assert!(
            s.supersede(&a.id, NewMemory::new("budget is $90K"))
                .unwrap()
                .is_none()
        );
        let f = s.insert(NewMemory::new("uses pnpm")).unwrap();
        s.forget(&f.id, false).unwrap();
        assert!(
            s.supersede(&f.id, NewMemory::new("uses npm"))
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn an_edit_drops_the_old_vector() {
        let mut s = store();
        let m = s.insert(NewMemory::new("the database is MySQL")).unwrap();
        s.set_embedding(&m.id, &[0.1, 0.2]).unwrap();
        s.edit(&m.id, Some("the database is Postgres".into()), None)
            .unwrap();
        assert_eq!(s.embedding_coverage().unwrap().0, 0);
    }

    #[test]
    fn an_edit_moves_neither_a_pin_nor_an_older_version_in_time() {
        let mut s = store();
        let at = |text: &str, agent: &str| NewMemory {
            said_at: Some(1_000),
            agent: agent.into(),
            ..NewMemory::new(text)
        };
        let pin = s.insert(at("never push on Fridays", RETOLD)).unwrap();
        let old = s.insert(at("budget is $50K", "")).unwrap();
        s.supersede(&old.id, NewMemory::new("budget is $70K"))
            .unwrap();
        for id in [pin.id, old.id] {
            let edited = s.edit(&id, Some("as corrected".into()), None).unwrap();
            assert_eq!(edited.unwrap().said_at, Some(1_000));
        }
    }

    #[test]
    fn a_branching_history_is_forgotten_whole() {
        let mut s = store();
        let march = s.insert(NewMemory::new("budget is $50K")).unwrap();
        let may = s
            .supersede(&march.id, NewMemory::new("budget is now $70K"))
            .unwrap()
            .unwrap();
        let feb = s
            .record_superseded(NewMemory::new("budget is $40K"), &may.id)
            .unwrap()
            .unwrap();
        let again = s
            .record_superseded(NewMemory::new("budget is $40K"), &may.id)
            .unwrap()
            .unwrap();
        assert_eq!(feb.id, again.id, "the same old wording is kept once");
        assert_eq!(s.chain(&may.id).unwrap().len(), 3);
        assert!(s.forget(&may.id, true).unwrap());
        for id in [&march.id, &may.id, &feb.id] {
            assert!(s.get(id).unwrap().is_none(), "{id} survived a hard forget");
        }
    }

    #[test]
    fn search_works_on_memories_without_a_said_at() {
        let mut s = store();
        let m = s
            .insert(NewMemory::new("the deploy runs on GitHub Actions"))
            .unwrap();
        s.conn
            .execute("UPDATE memories SET said_at = NULL WHERE id = ?1", [&m.id])
            .unwrap();
        let hits = s.search("deploy", &ListFilter::default()).unwrap();
        assert_eq!(hits.len(), 1);
        assert!(
            hits[0].score.abs() < 1e6,
            "score read from the wrong column: {}",
            hits[0].score
        );
    }

    #[test]
    fn only_history_is_offered_back() {
        let s = store();
        let c = Cursor {
            inode: None,
            offset: 100,
            session_id: None,
        };
        s.park_cursor("/history.jsonl", &c).unwrap();
        s.set_cursor("/paused.jsonl", &c).unwrap();
        assert_eq!(
            s.parked_history().unwrap(),
            vec![("/history.jsonl".to_string(), 100)]
        );
        s.clear_history_end("/history.jsonl").unwrap();
        assert!(s.parked_history().unwrap().is_empty());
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
                view: View::exactly(Some("/tmp/p1".into())),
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
        let dir = scratch("delias-mig");
        let path = dir.join("t.db");
        let s = Store::open(&path).unwrap();
        assert_eq!(s.counts().unwrap()["memories"]["total"], 0);
        drop(s);
        Store::open(&path).unwrap();
    }

    /// A copy of the store a v14 binary wrote, taken to `version` by hand.
    fn old_store(dir: &str, version: usize) -> (std::path::PathBuf, Connection) {
        let path = scratch(dir).join("t.db");
        let old = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/v14/delias.db");
        std::fs::copy(old, &path).unwrap();
        let place = crate::encrypt::Place::for_store(&path).unwrap();
        let conn = crate::encrypt::connect(&path, &place).unwrap();
        conn.pragma_update(None, "journal_mode", "WAL").unwrap();
        take_steps(&conn, 14, version);
        (path, conn)
    }

    /// Schema steps after `from` up to `to`, as another process takes them;
    /// v17 is left out, a redaction these stores have nothing for.
    fn take_steps(conn: &Connection, from: usize, to: usize) {
        for (i, sql) in MIGRATIONS.iter().enumerate().take(to).skip(from) {
            if i + 1 != 17 {
                conn.execute_batch(sql).unwrap();
            }
        }
        conn.pragma_update(None, "user_version", to as i64).unwrap();
    }

    fn opens_whole(path: &Path) {
        let mut s = Store::open(path).unwrap();
        assert_eq!(s.export_all().unwrap().len(), 19);
        let added = s.insert(NewMemory::new("saved after the upgrade")).unwrap();
        assert!(s.share(&added.id, "team:core").is_ok());
        assert_eq!(hits(&s, "upgrade").len(), 1);
        assert_eq!(s.fts_drift().unwrap().0, s.fts_drift().unwrap().1);
    }

    /// A second process that finds the store old while the first, of this
    /// version or a newer one, is upgrading it waits, finds it done and opens
    /// it, and so does everything after.
    #[test]
    fn a_store_two_processes_upgrade_at_once_opens_in_both_and_ever_after() {
        let ours = MIGRATIONS.len() as i64;
        for reached in [ours, ours + 1] {
            let (path, first) = old_store(&format!("delias-race-{reached}"), 16);
            first.execute_batch("BEGIN IMMEDIATE").unwrap();
            std::thread::scope(|s| {
                let second = s.spawn(|| Store::open(&path).map(drop));
                std::thread::sleep(std::time::Duration::from_millis(500));
                assert!(!second.is_finished(), "did not wait for the upgrade");
                take_steps(&first, 16, MIGRATIONS.len());
                first.pragma_update(None, "user_version", reached).unwrap();
                first.execute_batch("COMMIT").unwrap();
                second.join().unwrap().unwrap();
            });
            let left: i64 = first
                .query_row("PRAGMA user_version", [], |r| r.get(0))
                .unwrap();
            assert_eq!(left, reached);
            opens_whole(&path);
        }
    }

    /// What a version that upgraded a store twice at once left: everything in
    /// the file, under the number of a step that can be taken again.
    #[test]
    fn a_store_whose_version_fell_behind_what_it_holds_opens_again() {
        for behind in [6, 10, 11, 17] {
            let (path, conn) = old_store(&format!("delias-behind-{behind}"), MIGRATIONS.len());
            conn.pragma_update(None, "user_version", behind).unwrap();
            drop(conn);
            opens_whole(&path);
        }
    }

    /// Built at run time, so this file carries nothing a scanner would flag.
    fn fake_key() -> String {
        format!("sk-ant-api03-{}", "Zq9xL2mK7vB4".repeat(5))
    }

    /// No row holds the key, current or not, in content or subject, and no
    /// term of the search index holds its random part.
    fn nowhere(s: &Store, key: &str) -> bool {
        let count = |sql: &str, needle: &str| -> i64 {
            s.conn.query_row(sql, [needle], |r| r.get(0)).unwrap()
        };
        count(
            "SELECT COUNT(*) FROM memories WHERE instr(content, ?1) OR instr(coalesce(subject, ''), ?1)",
            key,
        ) == 0
            && count(
                "SELECT COUNT(*) FROM fts_vocab WHERE instr(term, ?1)",
                &key[key.len() - 12..].to_lowercase(),
            ) == 0
    }

    /// Every way a row is written keeps the memory and drops the key, and
    /// the memory is found by what it says now.
    #[test]
    fn a_key_in_a_saved_memory_is_stored_redacted() {
        let key = fake_key();
        let mut s = store();
        let mut new = NewMemory::new(format!("the release job reads {key} from the vault"));
        new.subject = Some(format!("release key {key}"));
        let m = s.insert(new).unwrap();
        assert_eq!(
            m.content,
            "the release job reads [redacted anthropic-key] from the vault"
        );
        assert_eq!(
            s.get(&m.id).unwrap().unwrap().subject.as_deref(),
            Some("release key [redacted anthropic-key]")
        );
        assert_eq!(hits(&s, "redacted vault"), vec![m.content.clone()]);

        let newer = s
            .supersede(
                &m.id,
                NewMemory::new(format!("the release job reads {key} now")),
            )
            .unwrap()
            .unwrap();
        assert_eq!(
            newer.content,
            "the release job reads [redacted anthropic-key] now"
        );
        let old = s
            .record_superseded(NewMemory::new(format!("it once read {key}")), &newer.id)
            .unwrap()
            .unwrap();
        assert_eq!(old.content, "it once read [redacted anthropic-key]");
        // Told again, the old wording is recognised as the one already kept.
        let again = s
            .record_superseded(NewMemory::new(format!("it once read {key}")), &newer.id)
            .unwrap()
            .unwrap();
        assert_eq!(again.id, old.id);

        let edited = s
            .edit(
                &newer.id,
                Some(format!("moved to {key}")),
                Some(key.clone()),
            )
            .unwrap()
            .unwrap();
        assert_eq!(edited.content, "moved to [redacted anthropic-key]");
        assert_eq!(edited.subject.as_deref(), Some("[redacted anthropic-key]"));

        let mut row = edited.clone();
        row.id = Uuid::now_v7().to_string();
        row.content = format!("imported {key}");
        s.import(&[row.clone()]).unwrap();
        assert_eq!(
            s.get(&row.id).unwrap().unwrap().content,
            "imported [redacted anthropic-key]"
        );
        assert_eq!(hits(&s, "imported").len(), 1);

        assert!(nowhere(&s, &key));
        assert_eq!(s.fts_drift().unwrap().0, s.fts_drift().unwrap().1);
    }

    /// A store written before keys were redacted loses them on upgrade, in
    /// every version of every memory, and its search index follows.
    #[test]
    fn upgrading_redacts_keys_stored_before() {
        let key = fake_key();
        let dir = scratch("delias-v17");
        let path = dir.join("t.db");
        let (current, old) = {
            let mut s = Store::open(&path).unwrap();
            let first = s.insert(NewMemory::new("deploys read a key")).unwrap();
            let current = s
                .supersede(&first.id, NewMemory::new("deploys read another key"))
                .unwrap()
                .unwrap();
            // As large as the vector a real embedder gives.
            let vector: Vec<f32> = (0..crate::llm::EMBED_DIMS).map(|i| i as f32).collect();
            s.set_embedding(&current.id, &vector).unwrap();
            // Written the way a v16 binary wrote them: the key in the row and
            // in the index.
            let rowid: i64 = s
                .conn
                .query_row(
                    "SELECT rowid FROM memories WHERE id=?1",
                    [&current.id],
                    |r| r.get(0),
                )
                .unwrap();
            s.conn
                .execute(
                    "INSERT INTO memories_fts(memories_fts, rowid, content, subject) \
                     VALUES ('delete', ?1, 'deploys read another key', NULL)",
                    [rowid],
                )
                .unwrap();
            let text = format!("deploys read {key} from CI");
            s.conn
                .execute(
                    "UPDATE memories SET content=?1, subject=?2 WHERE id=?3",
                    params![text, format!("ci {key}"), current.id],
                )
                .unwrap();
            fts_add(&s.conn, rowid, &text, Some(&format!("ci {key}"))).unwrap();
            // Embedded after it was written, as a v16 daemon did.
            s.set_embedding(&current.id, &vector).unwrap();
            s.conn
                .execute(
                    "UPDATE memories SET content=?1 WHERE id=?2",
                    params![format!("deploys once read {key}"), first.id],
                )
                .unwrap();
            for text in [format!("always use {key}"), "always use pnpm".to_string()] {
                s.conn
                    .execute(
                        "INSERT INTO user_sentences (project, session, said_at, text, vector) \
                         VALUES ('p', 's', 1, ?1, x'00')",
                        [text],
                    )
                    .unwrap();
            }
            s.conn.execute("DROP INDEX idx_mem_pins", []).unwrap();
            s.conn.execute("DROP TABLE memory_audience", []).unwrap();
            s.conn
                .execute_batch("DROP TABLE passages_fts; DROP TABLE passages;")
                .unwrap();
            s.conn.execute("PRAGMA user_version = 16", []).unwrap();
            (current.id, first.id)
        };
        let s = Store::open(&path).unwrap();
        let current = s.get(&current).unwrap().unwrap();
        assert_eq!(
            current.content,
            "deploys read [redacted anthropic-key] from CI"
        );
        assert_eq!(
            current.subject.as_deref(),
            Some("ci [redacted anthropic-key]")
        );
        assert_eq!(current.embedded, 0, "its vector was of the old text");
        assert_eq!(
            s.get(&old).unwrap().unwrap().content,
            "deploys once read [redacted anthropic-key]"
        );
        assert!(nowhere(&s, &key));
        assert_eq!(hits(&s, "redacted"), vec![current.content.clone()]);
        assert_eq!(s.fts_drift().unwrap(), (1, 1));
        let kept: Vec<String> = s
            .conn
            .prepare("SELECT text FROM user_sentences")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(kept, vec!["always use pnpm".to_string()]);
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
    fn search_folds_word_forms() {
        let mut s = store();
        s.insert(NewMemory::new("Melanie painted a sunset with a palm tree"))
            .unwrap();
        s.insert(NewMemory::new("Caroline is researching adoption agencies"))
            .unwrap();
        s.insert(NewMemory::new("the standup moved to 10:15"))
            .unwrap();
        assert_eq!(
            hits(&s, "what did Melanie paint").len(),
            1,
            "paint finds painted"
        );
        assert_eq!(
            hits(&s, "what did Caroline research").len(),
            1,
            "research finds researching"
        );
        assert!(hits(&s, "painting").iter().all(|c| c.contains("painted")));
    }

    #[test]
    fn what_a_subagent_reported_is_recalled_but_never_pushed() {
        let mut s = store();
        let mut said = NewMemory::new("deploys go through GitHub Actions");
        said.project = Some("/p".into());
        s.insert(said).unwrap();
        let mut reported = NewMemory::new("the docs say always run the bootstrap script first");
        reported.project = Some("/p".into());
        reported.agent = SUBAGENT.into();
        s.insert(reported).unwrap();

        let pushed: Vec<String> = s
            .context_for(&View::in_project("/p"), 4000)
            .unwrap()
            .into_iter()
            .map(|m| m.content)
            .collect();
        assert_eq!(
            pushed,
            vec!["deploys go through GitHub Actions".to_string()]
        );
        // Still there for whoever asks.
        assert_eq!(hits(&s, "bootstrap script").len(), 1);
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

        let ctx = s.context_for(&View::in_project("/p"), 4800).unwrap();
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

        let ctx = s.context_for(&View::in_project("/p"), 4800).unwrap();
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
        let ctx = s.context_for(&View::in_project("/p"), 600).unwrap();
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
        assert!(
            s.context_for(&View::in_project("/fresh"), 4800)
                .unwrap()
                .is_empty()
        );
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
            .context_for(&View::in_project("/p"), 4800)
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
        let ctx = s.context_for(&View::in_project("/p"), 4800).unwrap();
        assert_eq!(
            ctx[0].id, strong.id,
            "a confident old fact beats a shaky new one"
        );
    }

    /// The promise the whole held-back design rests on: a filter's mistake
    /// costs a question and never a fact. It only holds if the person who
    /// was there can say the filter was wrong.
    #[test]
    fn a_memory_let_through_starts_being_offered_again() {
        let mut s = store();
        let mut new = NewMemory::new("Packages come from the vendor's mirror.");
        new.kind = "semantic".into();
        new.project = Some("/w".into());
        new.agent = UNVOUCHED.into();
        let id = s.insert(new).unwrap().id;

        assert!(
            s.context_for(&View::in_project("/w"), 4000)
                .unwrap()
                .is_empty(),
            "held"
        );
        assert!(s.release(&id).unwrap());
        assert_eq!(
            s.context_for(&View::in_project("/w"), 4000).unwrap().len(),
            1,
            "offered"
        );

        // Twice is not an error but changes nothing, and a memory nobody
        // was holding cannot be released into something else.
        assert!(!s.release(&id).unwrap());
        assert!(!s.release("no-such-id").unwrap());
    }

    /// Letting one through gives back the harness it came from.
    ///
    /// Holding used to write over `agent`, which is also where the name of
    /// the harness lived, so a released memory came back claiming nothing
    /// wrote it — and `agent` is what provenance is read from everywhere
    /// else.
    #[test]
    fn a_memory_let_through_remembers_where_it_came_from() {
        let mut s = store();
        let mut new = NewMemory::new("Deploys authenticate against the partner issuer.");
        new.kind = "semantic".into();
        new.project = Some("/w".into());
        // As `prepare_saved` holds one: the harness set aside, not lost.
        new.held_agent = Some("codex".into());
        new.agent = UNVOUCHED.into();
        let id = s.insert(new).unwrap().id;

        assert!(s.release(&id).unwrap());
        assert_eq!(
            s.get(&id).unwrap().unwrap().agent,
            "codex",
            "released with no idea what wrote it"
        );
    }

    /// Releasing cannot hand back a name that is itself never pushed.
    ///
    /// `agent` is settable by a local caller, so a memory can be held with
    /// `subagent` under it. Putting that back would report a release and
    /// leave the memory exactly as invisible — a button that lies.
    #[test]
    fn letting_one_through_cannot_restore_a_hidden_name() {
        let mut s = store();
        for held in NEVER_PUSHED {
            let mut new = NewMemory::new(format!("A fact held under {held}."));
            new.kind = "semantic".into();
            new.project = Some("/w".into());
            new.held_agent = Some(held.into());
            new.agent = UNVOUCHED.into();
            let id = s.insert(new).unwrap().id;

            assert!(s.release(&id).unwrap());
            let agent = s.get(&id).unwrap().unwrap().agent;
            assert!(
                !never_pushed(&agent),
                "released into {agent:?}, which is still not offered to a session"
            );
        }
        assert_eq!(
            s.context_for(&View::in_project("/w"), 4000).unwrap().len(),
            NEVER_PUSHED.len(),
            "every one of them offered"
        );
    }

    /// The two readers of `never_pushed` have to agree, and one of them is
    /// a string of SQL that cannot call it. This is what says so.
    #[test]
    fn the_injection_query_leaves_out_everything_never_pushed() {
        for agent in NEVER_PUSHED {
            assert!(never_pushed(agent));
            assert!(
                context_sql(&View::default())
                    .0
                    .contains(&format!("'{agent}'")),
                "{agent} is kept out of the hook but not out of the query"
            );
        }
        assert!(!never_pushed("codex"));
        assert!(!never_pushed(""));
    }

    /// A job an older version handed to a provider's batch is extracted by
    /// this one: nothing collects batches any more, and left as it was the
    /// stretch it names would never be read.
    #[test]
    fn a_job_an_older_version_left_in_a_batch_goes_back_to_the_queue() {
        let dir = scratch("delias-batched");
        let db = dir.join("t.db");
        {
            let s = Store::open(&db).unwrap();
            s.enqueue("extract", &serde_json::json!({"path": "t.jsonl"}))
                .unwrap();
            s.claim_job("extract").unwrap().unwrap();
            s.conn
                .execute(
                    "UPDATE jobs SET status='batched', batch_ref='msgbatch_1'",
                    [],
                )
                .unwrap();
        }
        let s = Store::open(&db).unwrap();
        let job = s.claim_job("extract").unwrap().expect("back in the queue");
        assert_eq!(job.attempts, 1, "the try spent on the batch was given back");
    }

    #[test]
    fn iso_known_values() {
        assert_eq!(iso(0), "1970-01-01T00:00:00Z");
        assert_eq!(iso(951_782_400), "2000-02-29T00:00:00Z"); // leap day
        assert_eq!(iso(1_787_097_600), "2026-08-19T00:00:00Z");
    }

    #[test]
    fn a_new_embedding_model_takes_the_typed_sentences_with_the_vectors() {
        let s = Store::open(std::path::Path::new(":memory:")).unwrap();
        assert!(
            s.add_sentence("/w", "s1", 5, "always use pnpm", &[1.0, 0.0], None)
                .unwrap()
        );
        s.clear_embeddings().unwrap();
        assert!(!s.has_sentence("s1", 5, "always use pnpm").unwrap());
    }

    /// Everything stored under a folder goes where it went, whatever its
    /// status, with nothing but its project changed, so a work session is
    /// shown what it was; a folder beside it with a name that only looks like
    /// its own, read as a pattern or as a prefix, is left alone.
    #[test]
    fn what_is_stored_under_a_moved_folder_comes_along() {
        let base = std::fs::canonicalize(scratch("delias-moved")).unwrap();
        let at = |p: &str| base.join(p).to_string_lossy().into_owned();
        let (old, new) = (at("my_app%"), at("new"));
        for dir in ["new/.git", "new/vendor/lib/.git", "my_app%2", "myXapp%"] {
            std::fs::create_dir_all(base.join(dir)).unwrap();
        }
        let mut s = store();
        let mut save = |content: &str, project: &str, scope: Option<&str>, agent: &str| {
            let mut n = NewMemory::new(content);
            n.project = Some(project.into());
            n.scope = scope.map(str::to_string);
            n.agent = agent.into();
            n.subject = Some(content.into());
            s.insert(n).unwrap().id
        };
        let deep = format!("{old}/trees/gone");
        let lib = format!("{old}/vendor/lib");
        let work = save("a work note", &old, Some("work:me"), "claude-code");
        save("a personal note", &old, None, "claude-code");
        save("a pinned rule", &old, None, RETOLD);
        save("from a worktree", &deep, None, "claude-code");
        save("of the library", &lib, None, "claude-code");
        let dropped = save("a forgotten note", &old, None, "claude-code");
        let first = save("the first wording", &old, None, "claude-code");
        for beside in ["my_app%2", "myXapp%"] {
            save(beside, &at(beside), None, "claude-code");
        }
        let mut second = NewMemory::new("the second wording");
        second.project = Some(old.clone());
        s.supersede(&first, second).unwrap().unwrap();
        s.forget(&dropped, false).unwrap();
        s.share(&work, "team:a").unwrap().unwrap();
        let mut global = NewMemory::new("a global note");
        global.subject = Some("g".into());
        let global = s.insert(global).unwrap().id;
        let mut hides = NewMemory::new("what this project says instead");
        (hides.project, hides.shadows) = (Some(old.clone()), Some(global));
        s.insert(hides).unwrap();
        s.add_sentence(&old, "s1", 100, "never push to main", &[1.0], None)
            .unwrap();
        let passages = "INSERT INTO passages (project, agent, path, start, until, content) \
                        VALUES (?1, 'claude-code', '/t', 0, 1, ?1)";
        for project in [&old, &deep, &at("my_app%2")] {
            s.conn.execute(passages, [project]).unwrap();
        }
        s.conn
            .execute("UPDATE memories SET updated_at = 5", [])
            .unwrap();
        let ask = |p: &str| format!("{}{p}", crate::watcher::AGENT_ASK);
        s.meta_set(&ask(&old), "the stretch").unwrap();
        s.meta_set(&ask(&deep), "another").unwrap();

        // Every row with every column but its project, and where it is.
        let rows = |s: &Store| -> Vec<(String, Option<String>)> {
            let sql = format!(
                "SELECT {}, project FROM memories ORDER BY rowid",
                format!("{COLS}, shadows, held_agent")
                    .split(", ")
                    .filter(|c| *c != "project")
                    .map(|c| format!("quote({c})"))
                    .collect::<Vec<_>>()
                    .join(" || ")
            );
            let mut q = s.conn.prepare(&sql).unwrap();
            let rows = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
            rows.map(Result::unwrap).collect()
        };
        let seen = |s: &Store, project: &str, scopes: Scopes| {
            let scopes = View {
                scopes,
                ..View::in_project(project)
            };
            listed(s, scopes)
        };
        let at_work = || Scopes::Work("work:me".into());
        let before = rows(&s);
        let (all, worked) = (seen(&s, &old, Scopes::All), seen(&s, &old, at_work()));
        assert_eq!(worked, ["a pinned rule", "a work note"]);

        assert!(s.holds_project(&old).unwrap());
        // The seven that are current, and two of the passages.
        assert_eq!(s.relocate(&old, &new).unwrap(), (7, 2));

        let after = rows(&s);
        let moved = |p: &Option<String>| {
            let p = p.clone()?;
            Some(match &p {
                p if *p == lib => format!("{new}/vendor/lib"),
                p if *p == old || *p == deep => new.clone(),
                _ => p,
            })
        };
        let want: Vec<_> = before.iter().map(|(r, p)| (r.clone(), moved(p))).collect();
        assert_eq!(after, want);
        let mut whole = all.clone();
        whole.push("from a worktree".into());
        whole.sort();
        assert_eq!(seen(&s, &new, Scopes::All), whole);
        assert_eq!(seen(&s, &new, at_work()), worked);
        assert_eq!(seen(&s, &new, any_of(&["team:a"])), ["a work note"]);
        assert!(!s.holds_project(&old).unwrap());
        assert!(s.holds_project(&at("my_app%2")).unwrap());
        let said = |p: &str| s.said_before(p, "s2", 9_000, &[1.0], 0.9, 1).unwrap();
        assert!(said(&new).is_some() && said(&old).is_none());
        assert_eq!(
            s.meta_get(&ask(&new)).unwrap().as_deref(),
            Some("the stretch")
        );
        assert_eq!(s.meta_get(&ask(&old)).unwrap(), None);
        assert_eq!(s.meta_get(&ask(&deep)).unwrap(), None);
        assert_eq!(hits(&s, "wording").len(), 1, "the index holds what it did");

        // Again is nothing more, and what still names the old place is filed
        // in the new one.
        assert_eq!(s.relocate(&old, &new).unwrap(), (0, 0));
        assert_eq!(rows(&s), after);
        let mut late = NewMemory::new("said by a session open since before");
        late.project = Some(old.clone());
        let late = s.insert(late).unwrap();
        assert_eq!(late.project.as_ref(), Some(&new));
        let restored = Memory {
            id: "from-an-export".into(),
            project: Some(old),
            ..late
        };
        s.import(&[restored]).unwrap();
        let restored = s.get("from-an-export").unwrap().unwrap();
        assert_eq!(restored.project, Some(new));
    }

    /// A folder is known again wherever it is moved to, and back; what is
    /// still at the old path keeps its memory, as does a folder made there
    /// after the move.
    #[test]
    fn a_session_in_a_moved_folder_brings_its_memory() {
        let base = std::fs::canonicalize(scratch("delias-arrived")).unwrap();
        let at = |p: &str| base.join(p).to_string_lossy().into_owned();
        let go = |from: &str, to: &str| std::fs::rename(at(from), at(to)).unwrap();
        let mut s = store();
        std::fs::create_dir_all(at("a/.git")).unwrap();
        s.arrived(&at("a")).unwrap();
        put(&mut s, "a note", Some(&at("a")), None);
        let held = |s: &Store, p: &str| listed(s, View::in_project(&at(p)));

        std::fs::create_dir_all(at("other")).unwrap();
        s.arrived(&at("other")).unwrap();
        assert_eq!(held(&s, "a"), ["a note"], "another folder takes nothing");
        // Not even one that passes for it, while it is still there.
        let seen = |p: &str| format!("{PROJECT_AT}{}", crate::project::identity(&at(p)).unwrap());
        s.meta_set(&seen("other"), &at("a")).unwrap();
        s.arrived(&at("other")).unwrap();
        assert_eq!(held(&s, "a"), ["a note"]);

        go("a", "b");
        s.arrived(&at("b")).unwrap();
        assert_eq!(
            (held(&s, "b"), held(&s, "a")),
            (vec!["a note".into()], vec![])
        );

        // Someone starts anew at the old path.
        std::fs::create_dir_all(at("a/.git")).unwrap();
        s.arrived(&at("a")).unwrap();
        put(&mut s, "of the new one", Some(&at("a")), None);
        assert_eq!(held(&s, "a"), ["of the new one"]);
        go("a", "elsewhere");
        s.arrived(&at("elsewhere")).unwrap();
        assert_eq!(held(&s, "elsewhere"), ["of the new one"]);

        go("b", "c");
        s.arrived(&at("c")).unwrap();
        assert_eq!(held(&s, "c"), ["a note"]);
        put(&mut s, "said in b", Some(&at("b")), None);
        assert_eq!(held(&s, "c"), ["a note", "said in b"]);

        go("c", "b");
        s.arrived(&at("b")).unwrap();
        assert_eq!(held(&s, "b"), ["a note", "said in b"]);
        assert_eq!(s.moves().unwrap().follow(&at("c")), at("b"));
        assert_eq!(s.moves().unwrap().follow(&at("b")), at("b"));

        // Three moves on, the first name still leads there, and a folder moved
        // back is where it was, as is one that took the name another had left.
        s.relocate("/1", "/2").unwrap();
        s.relocate("/2", "/3").unwrap();
        s.relocate("/3", "/4").unwrap();
        assert_eq!(s.moves().unwrap().follow("/1/x"), "/4/x");
        s.relocate("/4", &at("other")).unwrap();
        s.relocate(&at("other"), "/4").unwrap();
        assert_eq!(s.moves().unwrap().follow("/4"), "/4");
        s.relocate("/5", "/4").unwrap();
        s.relocate("/6", "/5").unwrap();
        assert_eq!(s.moves().unwrap().follow("/5"), "/5");

        // A link left where it was is the same folder, not one that stayed.
        go("b", "d");
        std::os::unix::fs::symlink(at("d"), at("b")).unwrap();
        s.arrived(&at("d")).unwrap();
        assert_eq!(held(&s, "d"), ["a note", "said in b"]);

        // Nor is the same name in another case, on a disk that ignores it.
        if Path::new(&at("D")).is_dir() {
            go("d", "D");
            s.arrived(&at("D")).unwrap();
            assert_eq!(held(&s, "D"), ["a note", "said in b"]);
        }
    }

    /// Folders on disk, and what is stored under each.
    struct Folders {
        base: std::path::PathBuf,
        store: Store,
    }

    impl Folders {
        fn new(repos: &[&str]) -> Self {
            let base = std::fs::canonicalize(scratch("delias-folders")).unwrap();
            let store = store();
            let mut f = Folders { base, store };
            for repo in repos {
                f.repo(repo);
                f.start(repo);
                f.say(&format!("of {repo}"), repo);
            }
            f
        }
        fn at(&self, p: &str) -> String {
            self.base.join(p).to_string_lossy().into_owned()
        }
        fn repo(&self, p: &str) {
            std::fs::create_dir_all(self.base.join(p).join(".git")).unwrap();
        }
        fn go(&self, from: &str, to: &str) {
            std::fs::rename(self.at(from), self.at(to)).unwrap();
        }
        fn start(&self, p: &str) {
            self.store.arrived(&self.at(p)).unwrap();
        }
        /// Saved by a session that names its folder `p`.
        fn say(&mut self, what: &str, p: &str) {
            let project = self.at(p);
            put(&mut self.store, what, Some(&project), None);
        }
        /// The project a transcript's line said in `p` is filed under.
        fn line(&self, p: &str) -> String {
            let at = self.store.moves().unwrap().resolve(&self.at(p));
            at.replace(&self.at(""), "")
        }
        fn held(&self, p: &str) -> Vec<String> {
            listed(&self.store, View::in_project(&self.at(p)))
        }
    }

    /// The folder moved away and another made at its path before any session
    /// showed where the first one went: the memory stays with the path, and
    /// goes on with the folder that is there, in whichever of them a session
    /// starts, and whether one does in both.
    #[test]
    fn a_folder_that_took_anothers_path_is_the_one_that_goes_on_from_it() {
        let orders: [&[&str]; 4] = [
            &["app", "app-old"],
            &["app-old", "app"],
            &["app"],
            &["app-old"],
        ];
        for started in orders {
            let mut f = Folders::new(&["app"]);
            f.go("app", "app-old");
            f.repo("app");
            started.iter().for_each(|p| f.start(p));
            f.say("of the new app", "app");
            f.go("app", "app2");
            f.start("app-old");
            f.say("of app-old", "app-old");
            f.start("app2");
            assert_eq!(f.held("app-old"), ["of app-old"], "{started:?}");
            let went = match started.contains(&"app") {
                true => "app2",
                // No session showed which folder it was.
                false => "app",
            };
            assert_eq!(f.held(went), ["of app", "of the new app"], "{started:?}");
        }
    }

    /// Two folders that swap names swap memories, unless a session starts in
    /// each where it is in between.
    #[test]
    fn two_folders_that_swap_names() {
        for seen in [false, true] {
            let f = Folders::new(&["a", "b"]);
            for (from, to) in [("a", "t"), ("b", "a"), ("t", "b")] {
                f.go(from, to);
                if seen {
                    f.start(to);
                }
            }
            ["a", "b"].iter().for_each(|p| f.start(p));
            let (a, b) = if seen { ("b", "a") } else { ("a", "b") };
            assert_eq!(f.held("a"), [format!("of {a}")]);
            assert_eq!(f.held("b"), [format!("of {b}")]);
        }
    }

    /// A project moved out of a folder that moves as well, in either order, is
    /// followed from every name it had, and is never the folder around it.
    #[test]
    fn a_project_moved_out_of_a_moved_folder_is_not_the_folder() {
        for git in [false, true] {
            for parent_first in [false, true] {
                let mut f = Folders::new(&[]);
                match git {
                    true => f.repo("ws"),
                    false => std::fs::create_dir_all(f.at("ws")).unwrap(),
                }
                f.repo("ws/app");
                for p in ["ws", "ws/app"] {
                    f.start(p);
                    f.say(&format!("of {p}"), p);
                }
                f.go("ws", "ws2");
                if parent_first {
                    f.start("ws2");
                }
                f.go("ws2/app", "app");
                for gone in ["ws/app/src", "ws2/app/src"] {
                    if parent_first {
                        assert_eq!(f.line(gone), "ws2/app", "{git} {gone}");
                    }
                }
                f.start("ws2");
                f.start("app");
                f.say("late", "ws/app");
                let case = format!("git: {git}, parent first: {parent_first}");
                assert_eq!(f.held("app"), ["late", "of ws/app"], "{case}");
                assert_eq!(f.held("ws2"), ["of ws"], "{case}");
                assert_eq!(f.line("ws/app/src"), "app", "{case}");
                // However often the folder around it moves on.
                f.go("ws2", "ws3");
                f.start("ws3");
                assert_eq!(f.line("ws/app/src"), "app", "{case}");
                assert_eq!(f.line("ws/lib"), if git { "ws3" } else { "ws3/lib" });
            }
        }
    }

    /// A second project at a path a first one left is followed as itself when
    /// it moves too, before and after a session shows where it went.
    #[test]
    fn a_second_project_at_a_path_is_not_the_first() {
        let mut f = Folders::new(&["app"]);
        f.go("app", "app-old");
        f.start("app-old");
        f.repo("app");
        f.start("app");
        f.say("of the new app", "app");
        f.go("app", "app2");
        f.say("late", "app");
        assert_eq!(f.line("app/src"), "app");
        assert_eq!(f.held("app"), ["late", "of the new app"]);
        f.start("app2");
        assert_eq!(f.held("app2"), ["late", "of the new app"]);
        assert_eq!(f.held("app-old"), ["of app"]);
    }

    /// The same folder by a new name, its old one a link to it or only
    /// another case of it: what names the old one is filed under the new.
    #[test]
    fn an_old_name_that_still_leads_there_is_the_new_one() {
        for link in [true, false] {
            let mut f = Folders::new(&["app"]);
            let to = if link { "moved" } else { "App" };
            if !link && !Path::new(&f.at("App")).is_dir() {
                continue;
            }
            f.go("app", to);
            if link {
                std::os::unix::fs::symlink(f.at(to), f.at("app")).unwrap();
            }
            f.start(to);
            f.say("late", "app");
            assert_eq!(f.held(to), ["late", "of app"], "link: {link}");
            if link {
                std::fs::remove_file(f.at("app")).unwrap();
            }
            f.go(to, "app");
            f.start("app");
            f.say("later", to);
            assert_eq!(f.held("app"), ["late", "later", "of app"], "link: {link}");
        }
    }

    /// A folder back at a path it had left, with no session to show it, while
    /// one open since before goes on saving there: that comes along as well
    /// when the folder moves on.
    #[test]
    fn what_was_saved_under_any_name_of_a_folder_comes_along() {
        let mut f = Folders::new(&["a"]);
        f.go("a", "b");
        f.start("b");
        f.go("b", "a");
        f.say("saved while it was back", "a");
        f.go("a", "c");
        f.start("c");
        assert_eq!(f.held("c"), ["of a", "saved while it was back"]);
    }

    /// The name a folder had is a link to another project now: no folder
    /// stands there to keep the memory, and the link leads where it leads.
    #[test]
    fn a_link_at_the_old_path_to_another_project_keeps_nothing() {
        let mut f = Folders::new(&["app", "other"]);
        f.go("app", "moved");
        std::os::unix::fs::symlink(f.at("other"), f.at("app")).unwrap();
        f.start("moved");
        assert_eq!(f.held("moved"), ["of app"]);
        f.start("app");
        let linked = f.line("app");
        f.say("by the link", &linked);
        assert_eq!(f.held("other"), ["by the link", "of other"]);
    }

    /// Names inside a moved folder: each project there keeps its own when
    /// another folder takes the outer one, and a name that was just replaced
    /// is not read once more as somebody's old one.
    #[test]
    fn a_project_inside_a_moved_folder_keeps_its_own_old_names() {
        let mut f = Folders::new(&["c/a/b"]);
        f.start("c");
        f.go("c", "b");
        f.start("b");
        std::fs::create_dir(f.at("c")).unwrap();
        f.start("c");
        f.say("late", "c/a/b");
        assert_eq!(f.held("b/a/b"), ["late", "of c/a/b"]);
        assert_eq!(f.line("c/a/b/src"), "b/a/b");

        f.go("b", "c/a");
        f.start("c/a");
        assert_eq!(f.line("b/b/src"), "c/a/b/src", "not the other project");
    }

    /// A linked worktree names its repository by the old path, and a session
    /// in it is not one in a folder there. Nor is a folder inside a repository,
    /// named to the command, a project: once it is gone its lines are the
    /// repository's.
    #[test]
    fn only_a_project_that_is_there_is_seen() {
        let f = Folders::new(&["app"]);
        let link = format!("gitdir: {}", f.at("app/.git/worktrees/wt"));
        std::fs::create_dir_all(f.at("wt")).unwrap();
        std::fs::write(f.at("wt/.git"), link).unwrap();
        f.go("app", "app2");
        f.start("app2");
        f.start("wt");
        assert_eq!(f.line("app/src"), "app2");
        assert_eq!(f.line("wt"), "app2");

        std::fs::create_dir(f.at("app2/sub")).unwrap();
        f.store.relocate(&f.at("gone"), &f.at("app2/sub")).unwrap();
        std::fs::remove_dir(f.at("app2/sub")).unwrap();
        assert_eq!(f.line("gone"), "app2");
    }

    /// A project moved out of a folder with a link left in its place: what is
    /// stored under its name waits for it, wherever the folder goes.
    #[test]
    fn a_project_moved_out_with_a_link_left_is_found_later() {
        let f = Folders::new(&["ws", "ws/app"]);
        f.go("ws/app", "app");
        std::os::unix::fs::symlink(f.at("app"), f.at("ws/app")).unwrap();
        f.go("ws", "ws2");
        f.start("ws2");
        f.go("app", "app2");
        f.start("app2");
        assert_eq!(f.held("app2"), ["of ws/app"]);
        assert_eq!(f.held("ws2"), ["of ws"]);
    }

    /// A project takes the place of the folder it was in: what is left of a
    /// deleted one inside it gets the name it had, and does not go with it.
    #[test]
    fn a_project_that_takes_the_place_of_its_parent() {
        let f = Folders::new(&["ws/app", "ws/app/app"]);
        std::fs::remove_dir_all(f.at("ws/app/app")).unwrap();
        f.go("ws/app", "out");
        std::fs::remove_dir(f.at("ws")).unwrap();
        f.go("out", "ws");
        f.start("ws");
        assert_eq!(f.held("ws"), ["of ws/app"]);
        assert_eq!(f.held("ws/app"), ["of ws/app/app"]);
    }
}
