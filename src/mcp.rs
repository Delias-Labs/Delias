//! MCP server: `remember` / `recall` / `forget` / `list`.
//!
//! The same tool logic serves two transports. Inside the daemon the store is
//! right there, so tools touch it directly; the stdio shim is a separate
//! process and has to go over the daemon's HTTP API — SQLite has one writer
//! and the daemon owns it.

use crate::api_client::ApiClient;
use crate::config::Config;
use crate::mode::{Choice, Who};
use crate::store::{ListFilter, Memory, NewMemory, Scopes, Shelf, Store, View};
use anyhow::Result;
use rmcp::handler::server::{router::tool::ToolRouter, wrapper::Parameters};
use rmcp::model::{CallToolResult, ContentBlock, Implementation, ServerCapabilities, ServerConfig};
use rmcp::transport::stdio;
use rmcp::transport::streamable_http_server::{
    StreamableHttpService, session::local::LocalSessionManager,
};
use rmcp::{ErrorData, ServerHandler, ServiceExt, tool, tool_handler, tool_router};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;
use std::sync::{Arc, Mutex, Once};

/// What a shim that names no session says when the daemon cannot tell its
/// session either: its agent process's hooks named none, or more than one
/// (a Codex desktop app runs many threads in one process).
const UNKNOWN_SESSION: &str = "Delias cannot tell which session this is, so it changed nothing. \
     Send `delias work`, `delias personal` or `delias off` as the whole message instead. Until \
     then, recall and list here are as strict as the strictest session this agent process has \
     run (DELIAS_MODE where it has run none Delias saw), and what is saved is personal and tied \
     to no session.";

/// How many memories `recall` returns when the caller does not say.
///
/// See the comment at the call site: this is where a memory tool most often
/// fails silently, by holding the answer and not returning it.
const RECALL_DEFAULT: i64 = 30;

/// How many memories `list` returns when the caller does not say.
const LIST_DEFAULT: i64 = 20;

#[derive(Clone)]
pub enum Backend {
    /// The daemon's own transport, talking to the store in this process. It
    /// carries the voucher because what an agent saves is checked on the
    /// way in, and this is the second door into `remember`: the first is the
    /// HTTP handler the stdio shim posts to.
    Direct(Arc<Mutex<Store>>, Arc<Option<Box<dyn crate::llm::Voucher>>>),
    Remote(Arc<ApiClient>),
}

impl Backend {
    /// `answer` is the agent's (relation, relates_to) after a remember that
    /// asked; `None` on a first call.
    /// `who` decides the label in the daemon's own transport; through the
    /// shim the daemon decides it from what the request carries.
    pub fn remember(
        &self,
        new: NewMemory,
        answer: Option<(String, String)>,
        who: &Who,
    ) -> Result<serde_json::Value> {
        new.validate().map_err(anyhow::Error::msg)?;
        match self {
            Self::Direct(store, extractor) => {
                let answer = answer
                    .map(|(r, id)| crate::extract::verdict(&r, &id))
                    .transpose()?;
                let mut new = new;
                {
                    let locked = store.lock().unwrap();
                    if !locked.keeps(who)? {
                        drop(locked);
                        anyhow::bail!(crate::daemon::not_kept(store, who));
                    }
                    new.scope = locked.label_of(who)?;
                }
                let decider = extractor.as_ref().as_ref().map(|e| e.as_ref());
                crate::extract::prepare_saved(store, &mut new, decider);
                let answer = answer.or_else(|| crate::extract::answer_for(store, &new, decider));
                let mut summary =
                    crate::extract::remember(&mut store.lock().unwrap(), new, answer)?.summary()?;
                if !who.among.is_empty() && summary["status"] != "ask" {
                    summary["note"] = crate::mode::UNSIGNED.into();
                }
                Ok(summary)
            }
            Self::Remote(api) => {
                let mut body = serde_json::to_value(&new)?;
                if let Some((relation, id)) = answer {
                    body["relation"] = json!(relation);
                    body["relates_to"] = json!(id);
                }
                // Longer than the five seconds everything else gets: the
                // daemon may be reading a stretch and asking a model before
                // it can answer. See `ApiClient::post_within`.
                let m =
                    api.post_within("/api/memories", &body, std::time::Duration::from_secs(30))?;
                Ok(match m["outcome"].as_str() {
                    Some("ask") => json!({ "status": "ask", "neighbours": m["neighbours"] }),
                    _ => json!({ "id": m["id"], "status": m["outcome"], "replaced": m["replaced"],
                        "note": m["note"] }),
                })
            }
        }
    }

    /// What `who`'s session sees: decided here in the daemon's own
    /// transport, by the daemon from the session header through the shim.
    pub fn recall(&self, query: &str, filter: ListFilter, who: &Who) -> Result<serde_json::Value> {
        match self {
            Self::Direct(store, _) => {
                let store = store.lock().unwrap();
                let filter = seen(&store, filter, who)?;
                // A type is asked for of memories: a passage has none.
                let passages = match filter.kind {
                    Some(_) => Vec::new(),
                    None => {
                        let ask = crate::archive::Ask::recall(query, &filter.view);
                        ask.found(&store, ask.by_word(&store)?, None)?
                    }
                };
                Ok(json!({ "memories": store.search(query, &filter)?, "passages": passages }))
            }
            Self::Remote(api) => {
                api.as_ref()
                    .clone()
                    .for_session(who.session.clone())
                    .get(&format!(
                        "/api/search?q={}{}",
                        encode(query),
                        filter_query(&filter)
                    ))
            }
        }
    }

    /// Put `session` in the mode the user chose and return the line that
    /// says which, with what the agent must now leave unsaved
    /// (`SessionMode::cautions`). A shim that names no session (Codex's) is
    /// in the one its agent process's hooks named, as the daemon knows it;
    /// where they named more than one, nothing is guessed.
    pub fn set_mode(&self, session: Option<String>, choice: Choice) -> Result<String> {
        match self {
            Self::Direct(store, _) => {
                let session = session.ok_or_else(|| {
                    anyhow::anyhow!("no session named: send it in the X-Delias-Session header")
                })?;
                let mut store = store.lock().unwrap();
                let before = store.mode_of(&Who {
                    session: Some(session.clone()),
                    ..Default::default()
                })?;
                let mode = store.set_session_mode_by_agent(&session, choice)?;
                Ok(std::iter::once(mode.line())
                    .chain(mode.cautions(&[before]))
                    .collect::<Vec<_>>()
                    .join("\n"))
            }
            Self::Remote(api) => {
                let session = match session {
                    Some(s) => s,
                    None => api.get("/api/sessions/own")?["session"]
                        .as_str()
                        .map(str::to_string)
                        .ok_or_else(|| anyhow::anyhow!(UNKNOWN_SESSION))?,
                };
                let out = api.post(
                    &format!("/api/sessions/{}/mode", encode(&session)),
                    &json!({ "mode": choice.as_str(), "told": true }),
                )?;
                Ok(std::iter::once(&out["line"])
                    .chain(out["cautions"].as_array().into_iter().flatten())
                    .filter_map(|l| l.as_str())
                    .collect::<Vec<_>>()
                    .join("\n"))
            }
        }
    }

    /// Not a memory of another scope than `who`'s session reads as its own:
    /// the daemon refuses it, as it does here in its own transport.
    pub fn forget(&self, id: &str, who: &Who) -> Result<serde_json::Value> {
        match self {
            Self::Direct(store, _) => {
                let mut store = store.lock().unwrap();
                if store.is_anothers(who, id)? {
                    anyhow::bail!(crate::daemon::ANOTHERS);
                }
                let found = store.forget(id, false)?;
                if !found {
                    anyhow::bail!("no such memory: {id}");
                }
                Ok(json!({ "ok": true }))
            }
            // Encoded: an id of "x?hard=true" must not turn a forget into a
            // hard delete of the whole history.
            Self::Remote(api) => api
                .as_ref()
                .clone()
                .for_session(who.session.clone())
                .delete(&format!("/api/memories/{}", encode(id))),
        }
    }

    pub fn list(&self, filter: ListFilter, who: &Who) -> Result<serde_json::Value> {
        match self {
            Self::Direct(store, _) => {
                let store = store.lock().unwrap();
                let filter = seen(&store, filter, who)?;
                Ok(json!({ "memories": store.list(&filter)? }))
            }
            Self::Remote(api) => {
                let api = api.as_ref().clone().for_session(who.session.clone());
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

/// `filter`, narrowed to what `who`'s session sees unless it names scopes, in
/// the project where its folder is now.
fn seen(store: &Store, mut filter: ListFilter, who: &Who) -> Result<ListFilter> {
    if filter.view.scopes == Scopes::All {
        filter.view.scopes = store.view_of(who)?;
    }
    filter.view.project = store.follow(filter.view.project)?;
    Ok(filter)
}

// ---- MCP tools -----------------------------------------------------------

#[derive(Debug, Deserialize, JsonSchema)]
pub struct RecallParams {
    /// What to look for — keywords or a natural-language question.
    pub query: String,
    /// Maximum memories to return. Defaults to 30.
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
    /// Project path this belongs to. Omitted, it is the current project;
    /// pass "" for something true in every project (a personal preference).
    #[serde(default)]
    pub project: Option<String>,
    /// Only when a previous remember asked you: how this relates to the stored
    /// memory it named — "same" (already known), "update" (this replaces it),
    /// or "other" (a different fact; keep both).
    #[serde(default)]
    pub relation: Option<String>,
    /// The id of that stored memory. Give it together with `relation`.
    #[serde(default)]
    pub relates_to: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SessionModeParams {
    /// "work", "personal" or "off".
    pub mode: String,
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
pub struct DeliasMcp {
    backend: Backend,
    /// The project a stdio shim serves (its working directory). The HTTP
    /// endpoint has no single project, so callers there pass one explicitly.
    default_project: Option<String>,
    /// The agent session a stdio shim was started for, so what it saves can
    /// be traced back to that session — and forgotten with it. None over
    /// HTTP, which serves no single session.
    session: Option<String>,
    /// Serving the Claude desktop app's chat (`--no-project`). Nothing asks
    /// that chat to save, so it does not greet: its greeting would tell the
    /// hooks that an agent which *is* asked has the tool.
    chat: bool,
    /// Shared by clones, so a shim says hello once however it is reached.
    greeted: Arc<Once>,
    /// Inside the daemon, its parked briefs: a mode switch drops one.
    late: Option<crate::daemon::LateBriefs>,
    tool_router: ToolRouter<Self>,
}

impl DeliasMcp {
    pub fn new(backend: Backend, default_project: Option<String>) -> Self {
        Self {
            backend,
            default_project,
            session: None,
            chat: false,
            greeted: Arc::new(Once::new()),
            late: None,
            tool_router: Self::tool_router(),
        }
    }

    /// The session a call is signed with. Only where Claude Code started
    /// this shim: over HTTP, or under a harness that names no session, a
    /// file for the parent's pid would be someone else's.
    ///
    /// Off the runtime's thread: the shim's runtime has one, finding the
    /// parent can wait seconds once, and Codex's footer, read on the same
    /// thread, stops for good after a read that takes over a second.
    async fn signed(&self) -> Option<String> {
        let named = self.session.clone()?;
        tokio::task::spawn_blocking(move || {
            claude_parent().map(|_| current_session().unwrap_or(named))
        })
        .await
        .ok()
        .flatten()
    }

    /// Named again at every call, not once: a repository moved while the
    /// shim runs leaves a link where it started, and an agent may name one.
    fn project(&self, given: Option<String>) -> Option<String> {
        given
            .or_else(|| self.default_project.clone())
            .map(|p| crate::project::named(&p))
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

/// The question put back to the agent when the rules cannot tell how a new
/// memory relates to one already stored. It says plainly that nothing was
/// saved, so the answer is not skipped.
fn ask_text(neighbours: &serde_json::Value) -> String {
    let mut out = String::from(
        "Not saved yet: this is close to what is already stored, and only you can tell how.\n",
    );
    for n in neighbours.as_array().into_iter().flatten() {
        out.push_str(&format!(
            "\n- {}: {}",
            n["id"].as_str().unwrap_or("?"),
            n["content"].as_str().unwrap_or("")
        ));
    }
    out.push_str(
        "\n\nCall remember again with the same content, plus relates_to (one id above) and \
         relation: \"same\" if it states the same fact, \"update\" if it replaces that memory \
         because something changed, or \"other\" if it is a different fact and both should stay.",
    );
    out
}

/// The agent label a save carries, from the name the client gave: per request
/// in a 2026-07-28 client's `_meta`, at `initialize` for an older one. Only
/// names seen from the real clients map to a harness. Any other is left
/// unnamed rather than copied, because a few labels hold a memory back or pin
/// it (`store::NEVER_PUSHED`, `store::RETOLD`), and a client must not pick one
/// by choosing its name.
fn harness(client: Option<&str>) -> &'static str {
    match client {
        // Claude Code 2.1.332, in `_meta` on every request.
        Some("claude-code") => "claude-code",
        // Codex 0.172.0, at `initialize`. The label the watcher gives what
        // it reads from Codex transcripts.
        Some("codex-mcp-client") => "codex",
        _ => "",
    }
}

/// Who is asking, over HTTP from the request's headers (the shim's own
/// requests carry theirs to the daemon instead); `session` when the caller
/// signed with one.
fn who_of(
    context: &rmcp::service::RequestContext<rmcp::RoleServer>,
    session: Option<String>,
    backend: &Backend,
) -> Result<Who, ErrorData> {
    match (
        context.extensions.get::<axum::http::request::Parts>(),
        backend,
    ) {
        (Some(parts), Backend::Direct(store, _)) => {
            Who::from_headers(&parts.headers, session, &store.lock().unwrap())
                .map_err(|e| ErrorData::internal_error(e.to_string(), None))
        }
        _ => Ok(Who {
            session,
            ..Default::default()
        }),
    }
}

fn joined(e: tokio::task::JoinError) -> ErrorData {
    ErrorData::internal_error(e.to_string(), None)
}

/// What `recall` answers: the memories, then what was said.
fn render_recall(value: &serde_json::Value) -> String {
    let passages: Vec<crate::archive::Found> =
        serde_json::from_value(value["passages"].clone()).unwrap_or_default();
    let mut out = render(value, "No memories matched.");
    if !passages.is_empty() {
        out = format!(
            "{}\n\n{}",
            out.trim_end(),
            crate::archive::recall_block(&passages)
        );
    }
    out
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
impl DeliasMcp {
    #[tool(
        description = "Search the user's persistent memory for facts, decisions, preferences \
                       and earlier context. Call this before assuming you lack context about \
                       the user or this project — this memory survives session restarts and \
                       context compaction, so it usually knows things this conversation does not. \
                       After the memories come passages of past conversations, word for word.",
        // Marked so an agent can let it run unprompted: an approval dialog on
        // every read of your own local memory is how memory stops being used.
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn recall(
        &self,
        Parameters(p): Parameters<RecallParams>,
        context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let backend = self.backend.clone();
        let who = who_of(&context, self.signed().await, &backend)?;
        let filter = ListFilter {
            view: View {
                project: self.project(p.project),
                shelf: Shelf::WithGlobal,
                ..Default::default()
            },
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
        let done = tokio::task::spawn_blocking(move || backend.recall(&query, filter, &who))
            .await
            .map_err(joined)?;
        Ok(match done {
            Ok(v) => text(render_recall(&v)),
            Err(e) => failed(e),
        })
    }

    #[tool(
        description = "Store what a different task weeks from now would need and could not \
                       cheaply find in the code, git log or docs: a decision with its reason, a \
                       rejected option, a preference or rule the user stated, an outside \
                       constraint, a trap, or anything the user asks you to remember. Not what \
                       was done or is pending, nor how the code works now. When a fact replaces \
                       an older one, reuse its subject.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            open_world_hint = false
        )
    )]
    async fn remember(
        &self,
        Parameters(p): Parameters<RememberParams>,
        context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let backend = self.backend.clone();
        let mut new = NewMemory::new(p.content);
        new.kind = p.kind.unwrap_or_else(|| "semantic".into());
        new.subject = p.subject;
        // The description promised what this does: omitted, the current
        // project; "" for everywhere.
        new.project = match p.project {
            Some(p) if p.trim().is_empty() => None,
            given => self.project(given),
        };
        new.source = "mcp".into();
        new.agent = if self.chat {
            crate::store::DESKTOP_CHAT
        } else {
            harness(context.client_info().as_ref().map(|c| c.name.as_str()))
        }
        .into();
        new.session_id = self.signed().await;
        // Curated by the agent, so it outranks passively extracted memories.
        new.confidence = 0.95;
        let answer = match (p.relation, p.relates_to) {
            (Some(r), Some(id)) => Some((r, id)),
            (None, None) => None,
            _ => return Ok(failed("relation and relates_to go together")),
        };
        let who = who_of(&context, new.session_id.clone(), &backend)?;
        let done = tokio::task::spawn_blocking(move || backend.remember(new, answer, &who))
            .await
            .map_err(joined)?;
        Ok(match done {
            Ok(v) if v["status"] == "ask" => text(ask_text(&v["neighbours"])),
            Ok(v) => {
                let id = v["id"].as_str().unwrap_or("?");
                // Said so the agent does not try again, or think it failed.
                text(
                    match (v["status"].as_str(), v["replaced"].as_str()) {
                        (Some("duplicate"), _) => {
                            format!("Already known; recorded as said again. id={id}")
                        }
                        (Some("superseded"), Some(old)) => {
                            format!("Remembered, replacing the older memory {old}. id={id}")
                        }
                        _ => format!("Remembered. id={id}"),
                    } + &v["note"]
                        .as_str()
                        .map(|n| format!("\n{n}"))
                        .unwrap_or_default(),
                )
            }
            Err(e) => failed(e),
        })
    }

    #[tool(
        description = "Put this session in the mode the user asks for: \"work\" (it is shown \
                       only work memories, what was shared with them and the user's rules, \
                       and what is saved is work), \
                       \"personal\" (it sees every memory; the default), or \"off\" (nothing \
                       said from then on is kept; memory is still read). Call it only when the \
                       user says which, as in \"this is a work session\", and tell them the line \
                       it returns.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            open_world_hint = false
        )
    )]
    async fn session_mode(
        &self,
        Parameters(p): Parameters<SessionModeParams>,
        context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let Some(choice) = Choice::parse(&p.mode) else {
            return Ok(failed("mode is personal, work or off"));
        };
        if self.chat {
            return Ok(text(
                "This chat has no session Delias follows; what it saves is personal.",
            ));
        }
        let backend = self.backend.clone();
        let who = who_of(&context, self.signed().await, &backend)?;
        let session = who.session.clone();
        let done = tokio::task::spawn_blocking(move || backend.set_mode(who.session, choice))
            .await
            .map_err(joined)?;
        // As the HTTP route does: a parked brief was picked for the old mode.
        if let (Ok(_), Some(late), Some(session)) = (&done, &self.late, &session) {
            late.lock().unwrap().remove(session);
        }
        Ok(match done {
            // Its own switch is news to it the hook will not repeat.
            Ok(line) => text(line),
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
        context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let backend = self.backend.clone();
        let who = who_of(&context, self.signed().await, &backend)?;
        let id = p.id;
        let done = tokio::task::spawn_blocking(move || backend.forget(&id, &who))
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
        context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let backend = self.backend.clone();
        let who = who_of(&context, self.signed().await, &backend)?;
        let filter = ListFilter {
            view: View {
                project: self.project(p.project),
                shelf: Shelf::Own,
                ..Default::default()
            },
            kind: p.kind,
            limit: Some(p.limit.unwrap_or(LIST_DEFAULT)),
            ..Default::default()
        };
        let done = tokio::task::spawn_blocking(move || backend.list(filter, &who))
            .await
            .map_err(joined)?;
        Ok(match done {
            Ok(v) => text(render(&v, "Nothing stored yet.")),
            Err(e) => failed(e),
        })
    }
}

impl DeliasMcp {
    /// Tell the daemon an agent with these tools exists — which is what the
    /// hooks wait to hear before they ask anyone to save. Once per handler,
    /// at the client's first request of any kind: a handshake when there is
    /// one, otherwise the first tool request, since a client of the
    /// 2026-07-28 revision may skip both `initialize` and `server/discover`.
    /// Not when the binary starts: running `delias mcp` by hand would
    /// otherwise set a store-wide flag with no session behind it. (The
    /// daemon's stateless HTTP transport makes a handler per request, so
    /// there it runs per request — a read of one indexed row after the
    /// first, and says nothing untrue.)
    fn greet(&self) {
        self.greeted.call_once(|| match &self.backend {
            _ if self.chat => {}
            Backend::Direct(store, _) => {
                crate::watcher::note_mcp_connected(&store.lock().unwrap(), None).ok();
            }
            // Off this thread: the shim's runtime is single-threaded and
            // this is a request over a socket, however local.
            Backend::Remote(api) => {
                let api = api.clone();
                std::thread::spawn(move || {
                    // Which agent this shim serves, and the session in the
                    // environment as the fallback.
                    let process = claude_parent().map(str::to_string).or_else(|| {
                        own_session().and_then(|s| crate::watcher::claude_process_of(&s))
                    });
                    api.post("/api/mcp-ready", &serde_json::json!({ "process": process }))
                        .ok();
                });
            }
        });
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for DeliasMcp {
    fn get_info(&self) -> ServerConfig {
        self.greet();
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("delias", env!("CARGO_PKG_VERSION")))
            .with_instructions(
            "Delias is the user's persistent memory, independent of any single agent or session. \
             Call recall when you need context you do not have; call remember when the user \
             tells you something that will still matter next week. It runs outside any \
             sandbox you work in, so a shell there may not reach it: to tell whether it is \
             running, call one of these tools rather than a command.",
        )
    }
}

/// A stdio client's every request, greeted before it is served: only the
/// handshake reaches `get_info`, and a client may skip the handshake. Also
/// where Codex's footer is served from, when the user chose Delias for it.
struct Greeting(DeliasMcp);

/// The tool Codex's `[tui] status_line_provider` names, and the resource it
/// reads about once a second for the footer's text.
pub const STATUSLINE_TOOL: &str = "statusline";
const STATUSLINE_URI: &str = "ui://delias/statusline";

/// Whether Codex's footer is Delias's in this user's Codex config.
fn statusline_chosen() -> bool {
    std::fs::read_to_string(Config::codex_home().join("config.toml"))
        .is_ok_and(|t| crate::cli::codex_statusline_named(&t))
}

/// The tool Codex's footer picker lists: its entrypoint is what Codex reads.
fn statusline_tool() -> rmcp::model::Tool {
    let mut tool = rmcp::model::Tool::new(
        STATUSLINE_TOOL,
        "Codex's footer line for Delias. Not for the agent: it only repeats what the footer shows.",
        Arc::new(serde_json::Map::from_iter([(
            "type".into(),
            json!("object"),
        )])),
    );
    tool.title = Some("Delias".into());
    // `ui.visibility` of `app` alone keeps it out of the tools the model is
    // sent: checked in Codex 0.145, 0.153 and 0.172, whose footer still
    // finds it.
    tool.meta = serde_json::from_value(json!({
        "openai/ui": { "entrypoints": [{ "type": "statusline", "resourceUri": STATUSLINE_URI }] },
        "ui": { "visibility": ["app"] }
    }))
    .ok();
    tool
}

/// The indicator for `session` as one line, `❖ delias work · 2 found now ·
/// 4 saved this session`, or `◌ delias down` when the daemon does not answer.
/// Within the second Codex gives a read: one that fails or times out stops
/// its polling.
fn indicator(api: &ApiClient, session: &str) -> String {
    api.get_within(
        &format!("/api/indicator?session={}", encode(session)),
        std::time::Duration::from_millis(700),
    )
    .ok()
    .and_then(|s| {
        let mode = s["mode"].as_str()?;
        let mark = match mode {
            "work" => '❖',
            "off" => '◇',
            _ => '◆',
        };
        Some(format!(
            "{mark} delias {mode} · {} found now · {} saved this session",
            s["found"].as_u64()?,
            s["saved"].as_u64()?
        ))
    })
    .unwrap_or_else(|| "◌ delias down".into())
}

/// Codex's footer: the items the user chose for it that Codex's snapshot
/// carries, as Codex itself would show them, then Delias's line. A provider
/// replaces the whole row, so leaving them out would take them away.
/// Known limit: items the snapshot does not carry (git branch, limits) are
/// left out.
fn footer(state: &serde_json::Value, delias: &str) -> String {
    let t = &state["thread"];
    let s = |v: &serde_json::Value| v.as_str().filter(|s| !s.is_empty()).map(str::to_string);
    let used = t["usage"]["context"]["used_percentage"].as_f64();
    let cwd = s(&t["workspace"]["cwd"]);
    let items = state["config"]["statusline_items"].as_array();
    let mut parts: Vec<String> = items
        .into_iter()
        .flatten()
        .filter_map(|item| match item.as_str()? {
            "model" => s(&t["model"]["display_name"]),
            "model-with-reasoning" => {
                s(&t["model"]["display_name"]).map(|m| match s(&t["model"]["reasoning_level"]) {
                    Some(r) => format!("{m} {r}"),
                    None => m,
                })
            }
            "reasoning" => s(&t["model"]["reasoning_level"]),
            "current-dir" => cwd.clone().map(|d| {
                match dirs::home_dir().and_then(|h| std::path::Path::new(&d).strip_prefix(h).ok()) {
                    Some(rest) if rest.as_os_str().is_empty() => "~".into(),
                    Some(rest) => format!("~/{}", rest.display()),
                    None => d,
                }
            }),
            "project-name" => cwd
                .as_deref()
                .and_then(|d| d.rsplit('/').find(|p| !p.is_empty()))
                .map(str::to_string),
            "thread-name" | "thread-title" => s(&t["name"]),
            "thread-id" => s(&t["id"]),
            "run-state" => s(&t["agent"]["state"]),
            "context-remaining" => used.map(|p| format!("{:.0}% context left", 100.0 - p)),
            "context-used" => used.map(|p| format!("{p:.0}% context used")),
            "codex-version" => s(&state["app"]["cli_version"]),
            _ => None,
        })
        .collect();
    parts.push(delias.to_string());
    parts.join(" · ")
}

impl Greeting {
    /// Codex's footer for the thread its snapshot names.
    async fn statusline(&self, state: serde_json::Value) -> rmcp::model::ServerResult {
        let session = state["thread"]["id"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        let line = match &self.0.backend {
            Backend::Remote(api) => {
                let api = api.clone();
                tokio::task::spawn_blocking(move || indicator(&api, &session))
                    .await
                    .unwrap_or_else(|_| "◌ delias down".into())
            }
            Backend::Direct(..) => "◌ delias down".into(),
        };
        let tree = serde_json::Value::String(footer(&state, &line)).to_string();
        rmcp::model::ServerResult::ReadResourceResult(rmcp::model::ReadResourceResult::new(vec![
            rmcp::model::ResourceContents::TextResourceContents {
                uri: STATUSLINE_URI.into(),
                mime_type: Some("application/json".into()),
                text: tree,
                meta: None,
            },
        ]))
    }
}

impl rmcp::Service<rmcp::RoleServer> for Greeting {
    fn handle_request(
        &self,
        request: rmcp::model::ClientRequest,
        context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> impl Future<Output = Result<rmcp::model::ServerResult, ErrorData>>
    + rmcp::service::MaybeSendFuture
    + '_ {
        use rmcp::model::{ClientRequest as Asked, ServerResult as Answer};
        self.0.greet();
        async move {
            match &request {
                Asked::ReadResourceRequest(r) if r.params.uri == STATUSLINE_URI => {
                    // Where Codex puts it, or where rmcp moves a request's `_meta`.
                    let from = |m: Option<serde_json::Value>| {
                        m.map(|m| m["com.openai/codex-statusline-state"].clone())
                            .filter(|s| !s.is_null())
                    };
                    let state = from(serde_json::to_value(&r.params.meta).ok())
                        .or_else(|| from(serde_json::to_value(&context.meta).ok()))
                        .unwrap_or_default();
                    return Ok(self.statusline(state).await);
                }
                Asked::CallToolRequest(r) if r.params.name == STATUSLINE_TOOL => {
                    return Ok(Answer::CallToolResult(text(
                        "This only feeds Codex's footer; it does nothing for you.",
                    )));
                }
                _ => {}
            }
            // Offered only to Codex, and only once its footer is Delias's:
            // to anyone else it would be one more tool to read past.
            let client = match &request {
                Asked::InitializeRequest(r) => Some(r.params.client_info.name.clone()),
                _ => context.client_info().map(|c| c.name),
            };
            let codex = harness(client.as_deref()) == "codex";
            let listing = codex && matches!(request, Asked::ListToolsRequest(_));
            let hello = codex && matches!(request, Asked::InitializeRequest(_));
            let mut answer = self.0.handle_request(request, context).await;
            match &mut answer {
                Ok(Answer::ListToolsResult(list)) if listing && statusline_chosen() => {
                    list.tools.push(statusline_tool());
                }
                // Codex's footer reads a resource; none is listed under it.
                Ok(Answer::InitializeResult(info)) if hello && statusline_chosen() => {
                    info.capabilities.resources = Some(Default::default());
                }
                _ => {}
            }
            answer
        }
    }

    fn handle_notification(
        &self,
        notification: rmcp::model::ClientNotification,
        context: rmcp::service::NotificationContext<rmcp::RoleServer>,
    ) -> impl Future<Output = Result<(), ErrorData>> + rmcp::service::MaybeSendFuture + '_ {
        self.0.handle_notification(notification, context)
    }

    fn get_info(&self) -> ServerConfig {
        ServerHandler::get_info(&self.0)
    }

    fn supported_protocol_versions(
        &self,
    ) -> std::borrow::Cow<'static, [rmcp::model::ProtocolVersion]> {
        ServerHandler::supported_protocol_versions(&self.0)
    }
}

/// The session this shim was started for. Claude Code puts it in the
/// environment of every MCP server it launches — not documented, but seen on
/// every shim running on the machine it was found on, a fork's included, each
/// with its own. Read once: a shim lives and dies with its session. It is
/// inherited too, by anything started from an agent's shell, so it counts
/// only where Claude Code started the shim (`claude_parent`).
fn own_session() -> Option<String> {
    std::env::var("CLAUDE_CODE_SESSION_ID")
        .ok()
        .filter(|s| !s.trim().is_empty())
}

/// The Claude Code process that started this shim, as `<pid>:<started at>`,
/// from the file Claude Code keeps for it (`sessions/<pid>.json`): Claude
/// Code launches its MCP servers directly, so the shim's parent is the agent.
/// The file can be written after the shim starts (seen by 70 ms), so it is
/// waited for a little, once. `None` under any other harness — Codex
/// started from a Claude Code shell among them, which inherits that shell's
/// CLAUDE_CODE_SESSION_ID without being that session.
fn claude_parent() -> Option<&'static str> {
    static PARENT: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    PARENT
        .get_or_init(|| {
            let parent = std::os::unix::process::parent_id();
            (0..15).find_map(|attempt| {
                if attempt > 0 {
                    std::thread::sleep(std::time::Duration::from_millis(200));
                }
                crate::watcher::claude_process_by_pid(parent)
            })
        })
        .as_deref()
}

/// The session the process that started this shim is in now, from the file
/// Claude Code keeps per process (`sessions/<pid>.json`). Read at each save,
/// not once: `/clear` moves a process to a new session without restarting
/// its MCP servers, so the environment keeps the old one while this file
/// names the new one (checked live, Claude Code 2.1.283). Not documented;
/// where it is missing, the environment is used.
fn current_session() -> Option<String> {
    crate::watcher::claude_session_by_pid(std::os::unix::process::parent_id())
}

/// stdio transport, spawned per agent by Claude Code (`delias mcp`).
pub fn serve_stdio(config: &Config, no_project: bool) -> Result<()> {
    let api = ApiClient::new(config);
    // Served even when the daemon cannot be started: Codex's footer then says
    // `◌ delias down` beside the user's own items instead of losing the row,
    // and each tool call says what failed.
    if let Err(e) = api.ensure_daemon() {
        eprintln!("delias: {e:#}");
    }
    // Claude Code launches the shim inside the project directory, so the cwd
    // identifies the project — once a worktree has been resolved back to the
    // repository it belongs to. A chat has no project, and wherever its app
    // happens to start the shim is not one.
    let project = (!no_project)
        .then(|| std::env::current_dir().ok())
        .flatten()
        .map(|p| crate::project::resolve(&p).to_string_lossy().into_owned());
    let session = own_session();
    // Codex names no session to its MCP servers, but its hooks name theirs
    // and run under the same process, so naming that process lets the daemon
    // tell which session this shim's calls come from. Named always: the
    // session in the environment counts only under Claude Code
    // (`claude_parent`), and the daemon prefers a session it is sent.
    let api = match no_project {
        false => api.with_process(),
        true => api,
    };
    let mut handler = DeliasMcp::new(Backend::Remote(Arc::new(api)), project);
    handler.session = session;
    handler.chat = no_project;

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    rt.block_on(async move {
        Greeting(handler).serve(stdio()).await?.waiting().await?;
        Ok(())
    })
}

/// Streamable HTTP transport, mounted by the daemon at /mcp — the adapter for
/// any MCP client that speaks HTTP.
pub fn http_service(
    store: Arc<Mutex<Store>>,
    vouch: Arc<Option<Box<dyn crate::llm::Voucher>>>,
    late: crate::daemon::LateBriefs,
) -> StreamableHttpService<DeliasMcp, LocalSessionManager> {
    StreamableHttpService::new(
        move || {
            let mut handler = DeliasMcp::new(Backend::Direct(store.clone(), vouch.clone()), None);
            handler.late = Some(late.clone());
            Ok(handler)
        },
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
/// The shelf is said whenever it decides anything, since list and search
/// default to different ones.
fn filter_query(f: &ListFilter) -> String {
    let mut q = String::new();
    if let Some(p) = &f.view.project {
        q.push_str(&format!("&project={}", encode(p)));
    }
    if f.view.project.is_some() || f.view.shelf == Shelf::Global {
        q.push_str(&format!("&shelf={}", f.view.shelf.as_str()));
    }
    // Known limit: `Scopes::Is` and `Scopes::Work` have no spelling here.
    // Reconcile builds the one and `Store::view_of` the other, both where the
    // store is, so no remote read ever needs one.
    if let Scopes::AnyOf(labels) = &f.view.scopes {
        q.push_str(&format!("&view={}", encode(&labels.join(","))));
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
        let dir = crate::store::scratch("delias-mcp");
        let db = dir.join(format!("{}.db", uuid::Uuid::now_v7()));
        Arc::new(Mutex::new(Store::open(&db).unwrap()))
    }

    /// The two backends once disagreed on shape — Direct wrapped the list in
    /// {"memories": …} while /api/memories answers with a bare array — and
    /// `list` silently rendered "nothing stored" against a full database.
    /// Both shapes must now render identically.
    #[test]
    fn render_takes_either_shape_the_backends_produce() {
        let backend = Backend::Direct(store(), Arc::new(None));
        backend
            .remember(NewMemory::new("user prefers pnpm"), None, &Who::default())
            .unwrap();

        let wrapped = backend
            .list(ListFilter::default(), &Who::default())
            .unwrap();
        let bare = wrapped["memories"].clone();
        assert!(render(&wrapped, "EMPTY").contains("pnpm"));
        assert_eq!(render(&bare, "EMPTY"), render(&wrapped, "EMPTY"));
    }

    #[test]
    fn render_shows_what_the_model_needs_to_act() {
        let backend = Backend::Direct(store(), Arc::new(None));
        let mut new = NewMemory::new("deploys run on GitHub Actions");
        new.subject = Some("CI provider".into());
        new.project = Some("/tmp/p".into());
        backend.remember(new, None, &Who::default()).unwrap();

        let out = render(
            &backend
                .list(ListFilter::default(), &Who::default())
                .unwrap(),
            "EMPTY",
        );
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
        let backend = Backend::Direct(store(), Arc::new(None));
        backend
            .remember(
                NewMemory::new("the budget is fifty thousand"),
                None,
                &Who::default(),
            )
            .unwrap();
        let hits = backend
            .recall("budget", ListFilter::default(), &Who::default())
            .unwrap();
        assert!(
            hits["memories"][0]["score"].is_number(),
            "recall carries a score"
        );
        assert!(render(&hits, "EMPTY").contains("budget"));
    }

    fn about(text: &str, subject: &str) -> NewMemory {
        let mut m = NewMemory::new(text);
        m.subject = Some(subject.into());
        m
    }

    /// A plain repeat is settled by rule, without bothering the agent.
    #[test]
    fn remember_does_not_store_a_repeat() {
        let backend = Backend::Direct(store(), Arc::new(None));
        let said = || about("the user prefers pnpm over npm", "package manager");
        assert_eq!(
            backend.remember(said(), None, &Who::default()).unwrap()["status"],
            "created"
        );
        assert_eq!(
            backend.remember(said(), None, &Who::default()).unwrap()["status"],
            "duplicate"
        );
        let all = backend
            .list(ListFilter::default(), &Who::default())
            .unwrap();
        assert_eq!(all["memories"].as_array().unwrap().len(), 1, "{all}");
    }

    /// What words cannot settle, the agent that is saving does: it is asked,
    /// nothing is stored until it answers, and its answer is what happens.
    #[test]
    fn the_agent_settles_what_the_rules_cannot() {
        let ask = |backend: &Backend, m: NewMemory| {
            let v = backend.remember(m, None, &Who::default()).unwrap();
            assert_eq!(v["status"], "ask", "{v}");
            v["neighbours"][0]["id"].as_str().unwrap().to_string()
        };
        let count = |backend: &Backend| {
            backend
                .list(ListFilter::default(), &Who::default())
                .unwrap()["memories"]
                .as_array()
                .unwrap()
                .len()
        };

        // A changed value: the agent says update, the old fact is replaced.
        let backend = Backend::Direct(store(), Arc::new(None));
        backend
            .remember(about("CI runs on CircleCI", "ci"), None, &Who::default())
            .unwrap();
        let moved = || about("CI now runs on GitHub Actions", "ci");
        let id = ask(&backend, moved());
        assert_eq!(count(&backend), 1, "nothing is stored before the answer");
        let v = backend
            .remember(
                moved(),
                Some(("update".into(), id.clone())),
                &Who::default(),
            )
            .unwrap();
        assert_eq!(
            (v["status"].as_str(), v["replaced"].as_str()),
            (Some("superseded"), Some(id.as_str()))
        );

        // A different person under the same subject: both stay.
        let backend = Backend::Direct(store(), Arc::new(None));
        backend
            .remember(
                about("Caroline lives in Boston", "Caroline"),
                None,
                &Who::default(),
            )
            .unwrap();
        let sister = || about("Caroline's sister lives in Boston", "Caroline");
        let id = ask(&backend, sister());
        let v = backend
            .remember(sister(), Some(("other".into(), id)), &Who::default())
            .unwrap();
        assert_eq!(v["status"], "created");
        assert_eq!(count(&backend), 2);

        // A paraphrase: one memory, said again.
        let backend = Backend::Direct(store(), Arc::new(None));
        backend
            .remember(
                about("Logs are kept for 30 days", "log retention"),
                None,
                &Who::default(),
            )
            .unwrap();
        let again = || about("Log retention is 30 days", "log retention");
        let id = ask(&backend, again());
        let v = backend
            .remember(again(), Some(("same".into(), id.clone())), &Who::default())
            .unwrap();
        assert_eq!(
            (v["status"].as_str(), v["id"].as_str()),
            (Some("duplicate"), Some(id.as_str()))
        );
        assert_eq!(count(&backend), 1);

        // Nothing close: saved at once, no question.
        let backend = Backend::Direct(store(), Arc::new(None));
        backend
            .remember(about("CI runs on CircleCI", "ci"), None, &Who::default())
            .unwrap();
        let v = backend
            .remember(
                NewMemory::new("the office dog is called Biscuit"),
                None,
                &Who::default(),
            )
            .unwrap();
        assert_eq!(v["status"], "created");

        // An id it was not shown is not an answer: asked again, nothing
        // replaced.
        let backend = Backend::Direct(store(), Arc::new(None));
        let unrelated = backend
            .remember(
                about("the office dog is called Biscuit", "dog"),
                None,
                &Who::default(),
            )
            .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string();
        backend
            .remember(about("CI runs on CircleCI", "ci"), None, &Who::default())
            .unwrap();
        let v = backend
            .remember(moved(), Some(("update".into(), unrelated)), &Who::default())
            .unwrap();
        assert_eq!(v["status"], "ask", "{v}");
        assert_eq!(count(&backend), 2);

        // A made-up relation is refused, not guessed at.
        assert!(
            backend
                .remember(moved(), Some(("maybe".into(), "x".into())), &Who::default())
                .is_err()
        );
    }

    /// Over HTTP, where no session start says where a project is, a client
    /// that names its old path reads and saves where it is now.
    #[test]
    fn a_project_named_by_its_old_path_is_read_and_saved_where_it_is() {
        let store = store();
        let dir = std::fs::canonicalize(crate::store::scratch("delias-mcp-moved")).unwrap();
        let new = dir.display().to_string();
        let backend = Backend::Direct(store.clone(), Arc::new(None));
        let in_old = |content: &str| {
            let mut m = NewMemory::new(content);
            (m.source, m.project) = ("mcp".into(), Some("/gone/app".into()));
            m
        };
        let who = Who::default();
        backend
            .remember(in_old("the cache is warmed at boot"), None, &who)
            .unwrap();
        store.lock().unwrap().relocate("/gone/app", &new).unwrap();

        let again = || in_old("the cache is warmed at boot");
        let known = backend.remember(again(), None, &who).unwrap();
        assert_eq!(known["status"], "duplicate");
        // As for one whose folder moved while its words were being checked.
        let known = crate::extract::remember(&mut store.lock().unwrap(), again(), None);
        assert_eq!(known.unwrap().summary().unwrap()["status"], "duplicate");
        let filter = || ListFilter {
            view: View::in_project("/gone/app"),
            ..Default::default()
        };
        for found in [
            backend.recall("cache", filter(), &who).unwrap(),
            backend.list(filter(), &who).unwrap(),
        ] {
            assert_eq!(found["memories"][0]["project"], new, "{found}");
        }
    }

    /// A shim started in a repository that was then moved, a link left at
    /// the old path, and an agent naming that link: both save to the
    /// repository, not to a project nothing else will ever read.
    #[test]
    fn a_project_named_through_a_link_is_the_repository() {
        let base = std::fs::canonicalize(crate::store::scratch("delias-mcp-link")).unwrap();
        let repo = base.join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        let link = base.join("old-name");
        std::os::unix::fs::symlink(&repo, &link).unwrap();
        let (repo, link) = (repo.display().to_string(), link.display().to_string());

        let mcp = DeliasMcp::new(Backend::Direct(store(), Arc::new(None)), Some(link.clone()));
        assert_eq!(mcp.project(None), Some(repo.clone()), "the shim's own");
        assert_eq!(mcp.project(Some(link)), Some(repo), "the agent's");
    }

    /// The daemon's own transport writes in the mode of the session the
    /// request names.
    #[test]
    fn the_direct_door_writes_in_the_session_s_mode() {
        let store = store();
        store
            .lock()
            .unwrap()
            .set_session_mode("w", crate::mode::Choice::Work)
            .unwrap();
        let backend = Backend::Direct(store.clone(), Arc::new(None));
        let who = |s: &str| Who {
            session: Some(s.into()),
            hint: None,
            among: Vec::new(),
        };
        let id = |v: serde_json::Value| v["id"].as_str().unwrap().to_string();
        let w = id(backend
            .remember(NewMemory::new("the cluster is heron"), None, &who("w"))
            .unwrap());
        let p = id(backend
            .remember(NewMemory::new("the bike is green"), None, &who("p"))
            .unwrap());
        let s = store.lock().unwrap();
        assert_eq!(
            s.get(&w).unwrap().unwrap().scope.as_deref(),
            Some("work:me")
        );
        assert_eq!(s.get(&p).unwrap().unwrap().scope, None);
    }

    /// The daemon's own transport reads in the mode of the session the
    /// request names.
    #[test]
    fn the_direct_door_reads_in_the_session_s_mode() {
        let store = store();
        store
            .lock()
            .unwrap()
            .set_session_mode("w", crate::mode::Choice::Work)
            .unwrap();
        let backend = Backend::Direct(store, Arc::new(None));
        let who = |s: &str| Who {
            session: Some(s.into()),
            hint: None,
            among: Vec::new(),
        };
        backend
            .remember(
                NewMemory::new("the deploy cluster is heron"),
                None,
                &who("w"),
            )
            .unwrap();
        backend
            .remember(NewMemory::new("the deploy bike is green"), None, &who("p"))
            .unwrap();
        let count = |v: serde_json::Value| v["memories"].as_array().unwrap().len();
        let all = ListFilter::default();
        assert_eq!(
            count(backend.recall("deploy", all.clone(), &who("w")).unwrap()),
            1
        );
        assert_eq!(count(backend.list(all.clone(), &who("w")).unwrap()), 1);
        assert_eq!(
            count(backend.recall("deploy", all.clone(), &who("p")).unwrap()),
            2
        );
        assert_eq!(count(backend.list(all, &who("p")).unwrap()), 2);
    }

    /// Nor does it keep anything from a no-record session.
    #[test]
    fn the_direct_door_refuses_a_no_record_session() {
        let store = store();
        store
            .lock()
            .unwrap()
            .set_session_mode("off", crate::mode::Choice::Off)
            .unwrap();
        let backend = Backend::Direct(store, Arc::new(None));
        let who = Who {
            session: Some("off".into()),
            hint: None,
            among: Vec::new(),
        };
        let err = backend
            .remember(NewMemory::new("the cluster is heron"), None, &who)
            .unwrap_err()
            .to_string();
        assert!(err.contains("no-record session"), "{err}");
        assert_eq!(
            backend.list(ListFilter::default(), &who).unwrap()["memories"],
            json!([])
        );
    }

    #[test]
    fn remember_rejects_junk_before_it_reaches_the_store() {
        let backend = Backend::Direct(store(), Arc::new(None));
        let mut bad = NewMemory::new("x");
        bad.kind = "vibes".into();
        assert!(backend.remember(bad, None, &Who::default()).is_err());
        assert!(
            backend
                .remember(NewMemory::new("   "), None, &Who::default())
                .is_err()
        );
    }

    #[test]
    fn forget_reports_a_missing_id() {
        let backend = Backend::Direct(store(), Arc::new(None));
        let err = backend
            .forget("nope", &Who::default())
            .unwrap_err()
            .to_string();
        assert!(err.contains("no such memory"), "got: {err}");
    }

    /// Over the daemon's own transport too, a session cannot forget what
    /// another scope only shared with it.
    #[test]
    fn a_session_does_not_forget_what_it_is_only_shown() {
        let store = store();
        let mut theirs = NewMemory::new("the cluster is heron");
        theirs.scope = Some("team:core".into());
        let id = store.lock().unwrap().insert(theirs).unwrap().id;
        {
            let mut s = store.lock().unwrap();
            s.share(&id, "work:me").unwrap().unwrap();
            s.set_session_mode("w", Choice::Work).unwrap();
        }
        let backend = Backend::Direct(store, Arc::new(None));
        let who = |session: &str| Who {
            session: Some(session.into()),
            ..Default::default()
        };
        let err = backend.forget(&id, &who("w")).unwrap_err().to_string();
        assert!(err.contains("belongs to another scope"), "{err}");
        assert!(backend.forget(&id, &who("personal")).is_ok());
    }

    #[test]
    fn filter_query_encodes_and_stays_empty_when_unset() {
        assert_eq!(filter_query(&ListFilter::default()), "");
        let f = ListFilter {
            view: View {
                project: Some("/tmp/my project".into()),
                shelf: Shelf::Own,
                scopes: Scopes::AnyOf(vec!["team:a".into(), "person:b c".into()]),
            },
            kind: Some("semantic".into()),
            limit: Some(8),
            ..Default::default()
        };
        assert_eq!(
            filter_query(&f),
            "&project=%2Ftmp%2Fmy%20project&shelf=only&view=team%3Aa%2Cperson%3Ab%20c&type=semantic&limit=8"
        );
    }

    /// What a tool's schema promises an agent about its defaults is what the
    /// handler does: `recall` once said 8 while it returned 30.
    #[test]
    fn the_stated_defaults_are_the_ones_used() {
        let tools = DeliasMcp::tool_router().list_all();
        let stated = |tool: &str| {
            let t = tools.iter().find(|t| t.name == tool).unwrap();
            let said = t.input_schema["properties"]["limit"]["description"]
                .as_str()
                .unwrap()
                .to_string();
            said.split("Defaults to ")
                .nth(1)
                .and_then(|n| n.trim_end_matches('.').parse::<i64>().ok())
                .unwrap_or_else(|| panic!("{tool}: no default stated in {said:?}"))
        };
        assert_eq!(stated("recall"), RECALL_DEFAULT);
        assert_eq!(stated("list"), LIST_DEFAULT);
    }
}
