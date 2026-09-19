//! MCP server: `remember` / `recall` / `forget` / `list`.
//!
//! The same tool logic serves two transports. Inside the daemon the store is
//! right there, so tools touch it directly; the stdio shim is a separate
//! process and has to go over the daemon's HTTP API — SQLite has one writer
//! and the daemon owns it.

use crate::api_client::ApiClient;
use crate::config::Config;
use crate::store::{ListFilter, Memory, NewMemory, Store};
use anyhow::Result;
use rmcp::handler::server::{router::tool::ToolRouter, wrapper::Parameters};
use rmcp::model::{CallToolResult, ContentBlock, Implementation, ServerCapabilities, ServerInfo};
use rmcp::transport::stdio;
use rmcp::transport::streamable_http_server::{
    StreamableHttpService, session::local::LocalSessionManager,
};
use rmcp::{ErrorData, ServerHandler, ServiceExt, tool, tool_handler, tool_router};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;
use std::sync::{Arc, Mutex};

/// How many memories `recall` returns when the caller does not say.
///
/// See the comment at the call site: this is where a memory tool most often
/// fails silently, by holding the answer and not returning it.
const RECALL_DEFAULT: i64 = 30;

#[derive(Clone)]
pub enum Backend {
    Direct(Arc<Mutex<Store>>),
    Remote(Arc<ApiClient>),
}

impl Backend {
    pub fn remember(&self, new: NewMemory) -> Result<serde_json::Value> {
        new.validate().map_err(anyhow::Error::msg)?;
        match self {
            Self::Direct(store) => {
                crate::extract::remember(&mut store.lock().unwrap(), new)?.summary()
            }
            Self::Remote(api) => {
                let m = api.post("/api/memories", &serde_json::to_value(&new)?)?;
                Ok(json!({ "id": m["id"], "status": m["outcome"], "replaced": m["replaced"] }))
            }
        }
    }

    pub fn recall(&self, query: &str, filter: ListFilter) -> Result<serde_json::Value> {
        match self {
            Self::Direct(store) => {
                let hits = store.lock().unwrap().search(query, &filter)?;
                Ok(json!({ "memories": hits }))
            }
            Self::Remote(api) => api.get(&format!(
                "/api/search?q={}{}",
                encode(query),
                filter_query(&filter)
            )),
        }
    }

    pub fn forget(&self, id: &str) -> Result<serde_json::Value> {
        match self {
            Self::Direct(store) => {
                let found = store.lock().unwrap().forget(id, false)?;
                if !found {
                    anyhow::bail!("no such memory: {id}");
                }
                Ok(json!({ "ok": true }))
            }
            Self::Remote(api) => api.delete(&format!("/api/memories/{id}")),
        }
    }

    pub fn list(&self, filter: ListFilter) -> Result<serde_json::Value> {
        match self {
            Self::Direct(store) => {
                let memories = store.lock().unwrap().list(&filter)?;
                Ok(json!({ "memories": memories }))
            }
            Self::Remote(api) => {
                let q = filter_query(&filter);
                let q = q
                    .strip_prefix('&')
                    .map(|q| format!("?{q}"))
                    .unwrap_or_default();
                // /api/memories answers with a bare array; both backends must
                // hand back the same {"memories": [...]} shape.
                Ok(json!({ "memories": api.get(&format!("/api/memories{q}"))? }))
            }
        }
    }
}

// ---- MCP tools -----------------------------------------------------------

#[derive(Debug, Deserialize, JsonSchema)]
pub struct RecallParams {
    /// What to look for — keywords or a natural-language question.
    pub query: String,
    /// Maximum memories to return. Defaults to 8.
    #[serde(default)]
    pub limit: Option<i64>,
    /// Restrict to one project path. Global memories are always included too.
    #[serde(default)]
    pub project: Option<String>,
    /// Restrict to one type: episodic, semantic or procedural.
    #[serde(default, rename = "type")]
    pub kind: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct RememberParams {
    /// The fact, decision, preference or rule — one self-contained sentence.
    pub content: String,
    /// episodic (what happened, when) | semantic (facts, preferences) |
    /// procedural (how the user works). Defaults to semantic.
    #[serde(default, rename = "type")]
    pub kind: Option<String>,
    /// Short topic key such as "package manager", so a later fact on the same
    /// topic can replace this one instead of contradicting it.
    #[serde(default)]
    pub subject: Option<String>,
    /// Project path this belongs to. Omit for something true everywhere.
    #[serde(default)]
    pub project: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ForgetParams {
    /// The memory id, as returned by recall or list.
    pub id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ListParams {
    #[serde(default)]
    pub project: Option<String>,
    /// Restrict to one type: episodic, semantic or procedural.
    #[serde(default, rename = "type")]
    pub kind: Option<String>,
    /// Maximum memories to return. Defaults to 20.
    #[serde(default)]
    pub limit: Option<i64>,
}

#[derive(Clone)]
pub struct NoesisMcp {
    backend: Backend,
    /// The project a stdio shim serves (its working directory). The HTTP
    /// endpoint has no single project, so callers there pass one explicitly.
    default_project: Option<String>,
    tool_router: ToolRouter<Self>,
}

impl NoesisMcp {
    pub fn new(backend: Backend, default_project: Option<String>) -> Self {
        Self {
            backend,
            default_project,
            tool_router: Self::tool_router(),
        }
    }

    fn project(&self, given: Option<String>) -> Option<String> {
        given.or_else(|| self.default_project.clone())
    }
}

fn text(body: impl Into<String>) -> CallToolResult {
    CallToolResult::success(vec![ContentBlock::text(body.into())])
}

/// Backend failures are reported as tool errors, not protocol errors: the
/// model can see them and retry (a rejected memory type is model-fixable).
fn failed(e: impl std::fmt::Display) -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(e.to_string())])
}

fn joined(e: tokio::task::JoinError) -> ErrorData {
    ErrorData::internal_error(e.to_string(), None)
}

fn render(value: &serde_json::Value, empty: &str) -> String {
    // Accept both shapes our own code produces: the {"memories": [...]} envelope
    // and the bare array /api/memories answers with. Tolerating both here makes
    // a whole class of "silently renders nothing" bugs impossible.
    let list = if value.is_array() {
        value
    } else {
        &value["memories"]
    };
    let memories: Vec<Memory> = serde_json::from_value(list.clone()).unwrap_or_default();
    if memories.is_empty() {
        return empty.to_string();
    }
    let mut out = format!("{} memories:\n", memories.len());
    for m in &memories {
        out.push_str(&format!(
            "\n{}\n  type={} conf={:.2}",
            m.content, m.kind, m.confidence
        ));
        if let Some(s) = &m.subject {
            out.push_str(&format!(" subject={s}"));
        }
        if let Some(p) = &m.project {
            out.push_str(&format!(" project={p}"));
        }
        out.push_str(&format!(" id={}\n", m.id));
    }
    out
}

#[tool_router(router = tool_router)]
impl NoesisMcp {
    #[tool(
        description = "Search the user's persistent memory for facts, decisions, preferences \
                       and earlier context. Call this before assuming you lack context about \
                       the user or this project — this memory survives session restarts and \
                       context compaction, so it usually knows things this conversation does not.",
        // Marked so an agent can let it run unprompted: an approval dialog on
        // every read of your own local memory is how memory stops being used.
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn recall(
        &self,
        Parameters(p): Parameters<RecallParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let backend = self.backend.clone();
        let filter = ListFilter {
            project: self.project(p.project),
            kind: p.kind,
            // Measured, not guessed: on a benchmark store the fact an agent
            // was asking about reached a window of 8 only 63% of the time,
            // of 30 it reached 86%, and past that the curve flattens while
            // the context keeps growing. Thirty short memories is about 3.5 KB
            // — cheap against what a wrong "I don't know" costs.
            limit: Some(p.limit.unwrap_or(RECALL_DEFAULT)),
            ..Default::default()
        };
        let query = p.query;
        let done = tokio::task::spawn_blocking(move || backend.recall(&query, filter))
            .await
            .map_err(joined)?;
        Ok(match done {
            Ok(v) => text(render(&v, "No memories matched.")),
            Err(e) => failed(e),
        })
    }

    #[tool(
        description = "Store something worth knowing in future sessions: a decision, a stated \
                       preference, a constraint, or a rule about how the user works. Prefer a \
                       few high-value memories over many — do not store transient chatter about \
                       the current task. When a fact replaces an older one, reuse its subject.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            open_world_hint = false
        )
    )]
    async fn remember(
        &self,
        Parameters(p): Parameters<RememberParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let backend = self.backend.clone();
        let mut new = NewMemory::new(p.content);
        new.kind = p.kind.unwrap_or_else(|| "semantic".into());
        new.subject = p.subject;
        new.project = self.project(p.project);
        new.source = "mcp".into();
        // Curated by the agent, so it outranks passively extracted memories.
        new.confidence = 0.95;
        let done = tokio::task::spawn_blocking(move || backend.remember(new))
            .await
            .map_err(joined)?;
        Ok(match done {
            Ok(v) => {
                let id = v["id"].as_str().unwrap_or("?");
                // Said so the agent does not try again, or think it failed.
                text(match (v["status"].as_str(), v["replaced"].as_str()) {
                    (Some("duplicate"), _) => {
                        format!("Already known; recorded as said again. id={id}")
                    }
                    (Some("superseded"), Some(old)) => {
                        format!("Remembered, replacing the older memory {old}. id={id}")
                    }
                    _ => format!("Remembered. id={id}"),
                })
            }
            Err(e) => failed(e),
        })
    }

    #[tool(
        description = "Delete a memory that is wrong or obsolete, by its id.",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            open_world_hint = false
        )
    )]
    async fn forget(
        &self,
        Parameters(p): Parameters<ForgetParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let backend = self.backend.clone();
        let id = p.id;
        let done = tokio::task::spawn_blocking(move || backend.forget(&id))
            .await
            .map_err(joined)?;
        Ok(match done {
            Ok(_) => text("Forgotten."),
            Err(e) => failed(e),
        })
    }

    #[tool(
        description = "Browse stored memories without a search query.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn list(
        &self,
        Parameters(p): Parameters<ListParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let backend = self.backend.clone();
        let filter = ListFilter {
            project: self.project(p.project),
            kind: p.kind,
            limit: Some(p.limit.unwrap_or(20)),
            ..Default::default()
        };
        let done = tokio::task::spawn_blocking(move || backend.list(filter))
            .await
            .map_err(joined)?;
        Ok(match done {
            Ok(v) => text(render(&v, "Nothing stored yet.")),
            Err(e) => failed(e),
        })
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for NoesisMcp {
    fn get_info(&self) -> ServerInfo {
        ServerInfo::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("noesis", env!("CARGO_PKG_VERSION")))
            .with_instructions(
            "Noesis is the user's persistent memory, independent of any single agent or session. \
             Call recall when you need context you do not have; call remember when the user \
             tells you something that will still matter next week.",
        )
    }
}

/// stdio transport, spawned per agent by Claude Code (`noesis mcp`).
pub fn serve_stdio(config: &Config) -> Result<()> {
    let api = ApiClient::new(config);
    api.ensure_daemon()?;
    // Claude Code launches the shim inside the project directory, so the cwd
    // identifies the project — once a worktree has been resolved back to the
    // repository it belongs to.
    let project = std::env::current_dir()
        .ok()
        .map(|p| crate::project::resolve(&p).to_string_lossy().into_owned());
    let handler = NoesisMcp::new(Backend::Remote(Arc::new(api)), project);

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    rt.block_on(async move {
        handler.serve(stdio()).await?.waiting().await?;
        Ok(())
    })
}

/// Streamable HTTP transport, mounted by the daemon at /mcp — the adapter for
/// any MCP client that speaks HTTP.
pub fn http_service(
    store: Arc<Mutex<Store>>,
) -> StreamableHttpService<NoesisMcp, LocalSessionManager> {
    StreamableHttpService::new(
        move || Ok(NoesisMcp::new(Backend::Direct(store.clone()), None)),
        Arc::new(LocalSessionManager::default()),
        Default::default(),
    )
}

/// Percent-encode a query-string value.
fn encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Filter fields as `&k=v` pairs (leading `&`, empty when nothing is set).
fn filter_query(f: &ListFilter) -> String {
    let mut q = String::new();
    if let Some(p) = &f.project {
        q.push_str(&format!("&project={}", encode(p)));
    }
    if let Some(k) = &f.kind {
        q.push_str(&format!("&type={}", encode(k)));
    }
    if let Some(l) = f.limit {
        q.push_str(&format!("&limit={l}"));
    }
    q
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{NewMemory, Store};

    fn store() -> Arc<Mutex<Store>> {
        let dir = std::env::temp_dir().join(format!("noesis-mcp-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join(format!("{}.db", uuid::Uuid::now_v7()));
        Arc::new(Mutex::new(Store::open(&db).unwrap()))
    }

    /// The two backends once disagreed on shape — Direct wrapped the list in
    /// {"memories": …} while /api/memories answers with a bare array — and
    /// `list` silently rendered "nothing stored" against a full database.
    /// Both shapes must now render identically.
    #[test]
    fn render_takes_either_shape_the_backends_produce() {
        let backend = Backend::Direct(store());
        backend
            .remember(NewMemory::new("user prefers pnpm"))
            .unwrap();

        let wrapped = backend.list(ListFilter::default()).unwrap();
        let bare = wrapped["memories"].clone();
        assert!(render(&wrapped, "EMPTY").contains("pnpm"));
        assert_eq!(render(&bare, "EMPTY"), render(&wrapped, "EMPTY"));
    }

    #[test]
    fn render_shows_what_the_model_needs_to_act() {
        let backend = Backend::Direct(store());
        let mut new = NewMemory::new("deploys run on GitHub Actions");
        new.subject = Some("CI provider".into());
        new.project = Some("/tmp/p".into());
        backend.remember(new).unwrap();

        let out = render(&backend.list(ListFilter::default()).unwrap(), "EMPTY");
        assert!(out.contains("deploys run on GitHub Actions"));
        assert!(out.contains("subject=CI provider"));
        assert!(out.contains("project=/tmp/p"));
        assert!(
            out.contains("id="),
            "the model needs an id to forget or supersede"
        );
        assert!(out.starts_with("1 memories"));
    }

    #[test]
    fn render_empty_uses_the_caller_message() {
        assert_eq!(
            render(&json!({"memories": []}), "No memories matched."),
            "No memories matched."
        );
        assert_eq!(
            render(&json!({}), "Nothing stored yet."),
            "Nothing stored yet."
        );
    }

    /// recall returns Hits (memory + score); list returns plain memories.
    /// Both must deserialize back into Memory for rendering.
    #[test]
    fn render_accepts_scored_hits_too() {
        let backend = Backend::Direct(store());
        backend
            .remember(NewMemory::new("the budget is fifty thousand"))
            .unwrap();
        let hits = backend.recall("budget", ListFilter::default()).unwrap();
        assert!(
            hits["memories"][0]["score"].is_number(),
            "recall carries a score"
        );
        assert!(render(&hits, "EMPTY").contains("budget"));
    }

    /// What an agent saves meets the rules extraction does: a repeat lands on
    /// the memory already holding it, a changed fact replaces the old one.
    #[test]
    fn remember_does_not_store_a_repeat_or_keep_a_stale_fact() {
        let backend = Backend::Direct(store());
        let said = || {
            let mut m = NewMemory::new("the user prefers pnpm over npm");
            m.subject = Some("package manager".into());
            m
        };
        assert_eq!(backend.remember(said()).unwrap()["status"], "created");
        assert_eq!(backend.remember(said()).unwrap()["status"], "duplicate");

        let budget = |text: &str| {
            let mut m = NewMemory::new(text);
            m.subject = Some("project budget".into());
            m
        };
        let first = backend
            .remember(budget("the project budget is $50K"))
            .unwrap();
        let second = backend
            .remember(budget("the project budget is now $70K"))
            .unwrap();
        assert_eq!(second["status"], "superseded");
        assert_eq!(second["replaced"], first["id"]);

        let all = backend.list(ListFilter::default()).unwrap();
        assert_eq!(all["memories"].as_array().unwrap().len(), 2, "{all}");
    }

    #[test]
    fn remember_rejects_junk_before_it_reaches_the_store() {
        let backend = Backend::Direct(store());
        let mut bad = NewMemory::new("x");
        bad.kind = "vibes".into();
        assert!(backend.remember(bad).is_err());
        assert!(backend.remember(NewMemory::new("   ")).is_err());
    }

    #[test]
    fn forget_reports_a_missing_id() {
        let backend = Backend::Direct(store());
        let err = backend.forget("nope").unwrap_err().to_string();
        assert!(err.contains("no such memory"), "got: {err}");
    }

    #[test]
    fn filter_query_encodes_and_stays_empty_when_unset() {
        assert_eq!(filter_query(&ListFilter::default()), "");
        let f = ListFilter {
            project: Some("/tmp/my project".into()),
            kind: Some("semantic".into()),
            limit: Some(8),
            ..Default::default()
        };
        assert_eq!(
            filter_query(&f),
            "&project=%2Ftmp%2Fmy%20project&type=semantic&limit=8"
        );
    }
}
