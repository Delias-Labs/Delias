//! The store: a memory's row and its versions, who may see it, and every change
//! to it. What else the database holds, and finding a memory, is in the files
//! beside this one.

mod jobs;
mod pins;
mod places;
mod schema;
mod search;
mod sessions;
#[cfg(test)]
mod tests;
mod transfer;

use crate::mode::Who;
pub use jobs::{Cursor, Job};
pub use pins::Earlier;
use pins::rewords_key;
use places::follow;
use rusqlite::types::Value;
use rusqlite::{Connection, OptionalExtension, Row, params, params_from_iter};
#[cfg(test)]
pub(crate) use search::named_score;
pub use search::{Hit, Words};
pub(crate) use search::{by_rank, floor_override, fts_terms, named_by_id};
use search::{fts_add, fts_remove};
use serde::{Deserialize, Serialize};
pub use sessions::{DISCARDED, ModeHistory};
use uuid::Uuid;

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
/// One function because the places that ask must agree — the SQL below and
/// the hook's filter among them — and a value added to this list would
/// otherwise be honoured in one of them.
pub fn never_pushed(agent: &str) -> bool {
    NEVER_PUSHED.contains(&agent)
}

/// The list itself, because some of the places that have to agree are SQL.
/// Adding a value here reaches the query and the release
/// as well as the predicate, and the test that guards them iterates this
/// rather than a copy of it — so a new kind of held-back memory cannot be
/// hidden by the hook and handed straight back by the button.
pub const NEVER_PUSHED: [&str; 4] = [SUBAGENT, UNVOUCHED, TRANSIENT, RETOLD_CANDIDATE];

/// `NEVER_PUSHED` as a SQL list, for the statements that cannot call it.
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
/// The daemon compares labels as strings and reads meaning into two kinds
/// only, `person:` (`never_shared`) and `work:` (`Mode::of_label`); this is
/// the one check, made where a label comes in from outside (a request's
/// `view=`, a share, an import file, `setup --person`). `kind` is lowercase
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
    /// No condition at all.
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
/// Every listing, search and session start goes through `select`, so what a
/// reader may see is decided in one place rather than written out by each
/// query.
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

impl ListFilter {
    /// The first `limit` of `project`'s shelves in one `scope`: what a new
    /// memory there is compared against (`View::within`).
    pub fn near(project: Option<String>, scope: Option<String>, limit: i64) -> ListFilter {
        ListFilter {
            view: View {
                project,
                ..Default::default()
            }
            .within(scope),
            limit: Some(limit),
            ..Default::default()
        }
    }
}

pub struct Store {
    pub conn: Connection,
}

impl Store {
    // ---- mutations -------------------------------------------------------
    // The FTS5 index mirrors exactly the *active* rows. Every mutation,
    // here and beside this file, keeps that itself: there are no triggers.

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
    /// A memory held before `held_agent` existed comes back with no harness
    /// name, because there was nowhere to have kept it; one held since comes
    /// back as it went in, unless it has been through export and import, which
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
        // Not a pin, which reconcile never replaces, and which goes by when
        // it was said in the session that was told not to record.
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
    /// The scope `new` will be written in: see `scope_of`.
    pub fn scope_of(&self, new: &NewMemory) -> rusqlite::Result<Option<String>> {
        scope_of(&self.conn, new)
    }

    /// Small key/value settings that belong to the store rather than to the
    /// config file, because the daemon has to read them on the ingest path.
    pub fn meta_get(&self, key: &str) -> rusqlite::Result<Option<String>> {
        meta_get(&self.conn, key)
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
            .prepare("SELECT value FROM meta WHERE substr(key, 1, length(?1)) = ?1")?;
        q.query_map([prefix], |r| r.get(0))?.collect()
    }

    /// Every meta key that starts with `prefix`.
    pub fn meta_keys(&self, prefix: &str) -> rusqlite::Result<Vec<String>> {
        let mut q = self
            .conn
            .prepare("SELECT key FROM meta WHERE substr(key, 1, length(?1)) = ?1")?;
        q.query_map([prefix], |r| r.get(0))?.collect()
    }

    pub fn meta_set(&self, key: &str, value: &str) -> rusqlite::Result<()> {
        meta_set(&self.conn, key, value)
    }

    pub fn meta_delete(&self, key: &str) -> rusqlite::Result<()> {
        self.conn
            .execute("DELETE FROM meta WHERE key = ?1", [key])?;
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

    pub fn counts(&self) -> rusqlite::Result<serde_json::Value> {
        let mut by_type = serde_json::Map::new();
        let mut total = 0;
        let mut stmt = self
            .conn
            .prepare("SELECT type, COUNT(*) FROM memories WHERE status='active' GROUP BY type")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
        for row in rows {
            let (t, n) = row?;
            total += n;
            by_type.insert(t, n.into());
        }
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
}

// ---- internals -----------------------------------------------------------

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
/// them.
const PERSON: &str = "person";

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
    Ok(meta_get(conn, PERSON)?.map(|name| format!("person:{name}")))
}

/// `Store::meta_get` on `conn`, for a transaction already open there.
fn meta_get(conn: &Connection, key: &str) -> rusqlite::Result<Option<String>> {
    conn.query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0))
        .optional()
}

/// `Store::meta_set` on `conn`, for a transaction already open there.
fn meta_set(conn: &Connection, key: &str, value: &str) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        [key, value],
    )?;
    Ok(())
}

/// Write `m` as it is, every column of `COLS`.
fn insert_row(tx: &Connection, m: &Memory) -> rusqlite::Result<()> {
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
    Ok(())
}

fn insert_tx(tx: &Connection, new: NewMemory) -> rusqlite::Result<Memory> {
    let ts = now();
    let scope = scope_of(tx, &new)?;
    let m = Memory {
        id: Uuid::now_v7().to_string(),
        kind: new.kind,
        // Every new row but an imported one, which `import` scrubs itself,
        // comes through here, and a credential is never one of them
        // (`crate::secrets`).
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
    // field for them: nothing reads them back but `release`,
    // `View::select`, `supersede` and `said_between`.
    let (held_agent, shadows) = (new.held_agent, new.shadows);
    let (said_from, said_by) = (new.said_from, new.said_by);
    insert_row(tx, &m)?;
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

/// Every version of one fact, in no particular order.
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

/// How much a memory deserves a place in a session's opening context.
///
/// Confidence dominates, recency tilts, and lasting facts outrank episodes —
/// "prefers pnpm" is worth more at the start of a session than "on Tuesday we
/// debugged the CI cache", however recent the latter is.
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
    now_ms() / 1000
}

/// Unix milliseconds: a mode switch and the next line said can fall within
/// one second.
pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

/// Unix seconds → "2026-08-19T12:34:56Z".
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
