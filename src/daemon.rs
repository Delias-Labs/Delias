use crate::config::Config;
use crate::store::{ListFilter, Memory, NewMemory, Store};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use serde::Deserialize;
use std::sync::{Arc, Mutex};

#[derive(Clone)]
pub struct AppState {
    pub store: Arc<Mutex<Store>>,
    pub shutdown: tokio::sync::mpsc::Sender<()>,
    /// Where extraction compute comes from, resolved once at startup.
    pub compute: crate::llm::Compute,
    /// The client the extraction thread uses, patient by design.
    pub extractor: Arc<Option<Box<dyn crate::llm::Extractor>>>,
    /// Whoever answers the steering question: the optional decision model
    /// the user configured a key for, and behind it the same provider on a
    /// short leash. Two clients rather than one because the wants differ:
    /// the extraction queue can wait two minutes, an agent holding a tool
    /// call open cannot.
    pub saver: Arc<Option<Box<dyn crate::llm::Voucher>>>,
    /// Turns a search query into a vector: set at startup when something can,
    /// or later, once, when the local model finishes downloading.
    pub embedder: Arc<std::sync::OnceLock<crate::llm::AnyEmbedder>>,
    /// The local model's switch and its download; owns `embedder`.
    pub local: Arc<crate::local_embed::LocalModel>,
}

/// How long a save may wait on the steering check before it is stored the
/// way an unanswered check leaves it.
///
/// The ceiling is what sets it: the client the stdio shim saves with waits
/// 30 s, and the transcript read and the store work come out of that. With
/// a decision model, the kind check runs beside this (its own 5 s), and the
/// same-or-update question after it (5 s more): twenty plus five leaves five
/// to spare. What keeps it from being smaller is the
/// setup this is slowest on, which is a model on the same machine rather
/// than a hosted one — extraction is already asking it, and a model that
/// has not been used lately has to load before it answers. Eight seconds
/// was the first figure here, chosen against hosted latencies alone; the
/// cost of being wrong that way is a check that times out, fails open and
/// says so only in the log.
const SAVE_DEADLINE: std::time::Duration = std::time::Duration::from_secs(20);

type ApiError = (StatusCode, Json<serde_json::Value>);
type ApiResult<T> = Result<T, ApiError>;

fn err(code: StatusCode, msg: impl std::fmt::Display) -> ApiError {
    (code, Json(serde_json::json!({ "error": msg.to_string() })))
}

fn db(e: rusqlite::Error) -> ApiError {
    tracing::error!("db error: {e}");
    err(StatusCode::INTERNAL_SERVER_ERROR, e)
}

pub fn run(config: Config) -> anyhow::Result<()> {
    config.ensure_home()?;
    let store = Store::open(&config.db_path())?;
    crate::watcher::load_claude_dirs(&store);
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    rt.block_on(serve(config, store))
}

async fn serve(config: Config, store: Store) -> anyhow::Result<()> {
    let (shutdown_tx, mut shutdown_rx) = tokio::sync::mpsc::channel::<()>(1);
    // Resolved once at startup: saved settings first, then whatever key or
    // local model the environment already offers.
    let compute = crate::llm::Compute::detect(config.saved_compute());
    let local_off = store
        .meta_get(crate::local_embed::META_KEY)?
        .is_some_and(|v| v == "off");
    let local = crate::local_embed::LocalModel::new(
        &config.home,
        compute.any_embedder(&config.home, !local_off),
    );
    let state = AppState {
        store: Arc::new(Mutex::new(store)),
        shutdown: shutdown_tx,
        compute: compute.clone(),
        embedder: local.embedder.clone(),
        local,
        extractor: Arc::new(compute.clone().extractor()),
        saver: Arc::new(crate::llm::who_vouches(
            compute.clone(),
            config.steering_key(),
            config.steering_model(),
            SAVE_DEADLINE,
        )),
    };

    let app: Router = Router::new()
        .nest_service(
            "/mcp",
            crate::mcp::http_service(state.store.clone(), state.saver.clone()),
        )
        .route("/api/health", get(health))
        .route("/api/status", get(status))
        .route("/api/shutdown", post(shutdown))
        .route("/api/ingest", post(ingest))
        .route("/api/jobs", get(jobs))
        .route("/api/context", get(context))
        .route("/api/rules", get(rules))
        .route("/api/cursors", get(cursors))
        .route("/api/history", post(history))
        .route("/api/capture", post(capture))
        .route("/api/stop", post(stop))
        .route("/api/mcp-ready", post(mcp_ready))
        .route("/api/agent-writes", post(agent_writes))
        .route("/api/local-embeddings", post(local_embeddings))
        .route("/api/updates", post(updates))
        .route("/api/claude-dir", post(claude_dir))
        .route("/api/doctor", post(doctor))
        .route("/api/jobs/{id}/retry", post(retry_job))
        .route("/", get(dashboard))
        .route("/api/search", get(search))
        .route("/api/memories", get(list).post(create))
        .route("/api/memories/{id}", get(show))
        .route("/api/memories/{id}/evidence", get(evidence))
        .route("/api/memories/{id}", put(edit))
        .route("/api/memories/{id}", delete(forget))
        .route("/api/memories/{id}/supersede", post(supersede))
        .route("/api/memories/{id}/release", post(release))
        .route("/api/memories/{id}/shelf", post(shelf))
        .route("/api/sessions/{id}", get(session).delete(discard_session))
        .layer(axum::middleware::from_fn(check_host))
        .with_state(state.clone());

    // The port first. A second daemon started in a race used to spawn its
    // workers, claim a job, and only then find the port taken and exit —
    // leaving that job stranded. (Jobs a stopped daemon left running are put
    // back by the extraction loop, once they are older than any job runs.)
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], config.port));
    let listener = tokio::net::TcpListener::bind(addr).await?;

    // A download a restart interrupted carries on — after the port, so a
    // daemon that lost the race never starts one.
    state.local.resume(&state.store.lock().unwrap());

    // Passive capture starts with the daemon and catches up on anything written
    // while it was down; extraction drains the queue behind it.
    crate::watcher::spawn(state.store.clone());
    // A new version, looked for once a day (a minute in, so a start is never
    // held up by the network), and installed only if the user said so.
    {
        let (store, log) = (state.store.clone(), config.log_path());
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(60));
            loop {
                crate::update::tick(&store, &log);
                std::thread::sleep(std::time::Duration::from_secs(3600));
            }
        });
    }
    // The queue gets its own ladder: the same optional decision model in
    // front, and behind it the patient client rather than the save path's
    // impatient one — nobody is waiting on a batch.
    crate::extract::spawn(
        state.store.clone(),
        state.extractor.clone(),
        Arc::new(crate::llm::who_vouches(
            compute.clone(),
            config.steering_key(),
            config.steering_model(),
            std::time::Duration::from_secs(120),
        )),
    );
    // The same embedder the search uses, not a second one: with the local
    // model that was two workers and twice the memory.
    crate::embed::spawn(state.store.clone(), state.embedder.clone());
    // What the user has to say twice. The decision model is asked only with
    // the user's own key for it; without one every re-telling waits for them.
    crate::retell::spawn(
        state.store.clone(),
        state.embedder.clone(),
        config.steering_key().map(|key| {
            Box::new(crate::llm::TypedVoucher::new(
                key,
                config.steering_model(),
                std::time::Duration::from_secs(15),
            )) as Box<dyn crate::llm::Voucher>
        }),
    );

    std::fs::write(config.pid_path(), std::process::id().to_string())?;
    tracing::info!("noesisd listening on {addr}");

    let result = axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {},
                _ = shutdown_rx.recv() => {},
            }
        })
        .await;
    std::fs::remove_file(config.pid_path()).ok();
    result?;
    Ok(())
}

fn is_local(host: &str) -> bool {
    let host = host.rsplit_once(':').map_or(host, |(h, port)| {
        if port.chars().all(|c| c.is_ascii_digit()) {
            h
        } else {
            host
        }
    });
    host == "127.0.0.1" || host == "localhost" || host == "[::1]"
}

/// Reject non-localhost Host headers (DNS-rebinding guard), and writes from
/// a web page on another site. The Host check alone let any page POST to
/// `/api/shutdown` with `mode: "no-cors"` and stop the daemon; a browser
/// always sends `Origin` with such a request, the CLI and hooks never do.
async fn check_host(
    headers: HeaderMap,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Result<axum::response::Response, StatusCode> {
    let host = headers
        .get("host")
        .and_then(|h| h.to_str().ok())
        .unwrap_or("");
    if !is_local(host) {
        return Err(StatusCode::FORBIDDEN);
    }
    let writes = !matches!(
        *req.method(),
        axum::http::Method::GET | axum::http::Method::HEAD
    );
    if writes && let Some(origin) = headers.get("origin") {
        let origin = origin.to_str().unwrap_or("");
        let origin_host = origin.split_once("://").map_or("", |(_, h)| h);
        if !is_local(origin_host) {
            return Err(StatusCode::FORBIDDEN);
        }
    }
    Ok(next.run(req).await)
}

async fn health() -> Json<serde_json::Value> {
    Json(serde_json::json!({"ok": true, "version": env!("CARGO_PKG_VERSION")}))
}

async fn status(State(state): State<AppState>) -> ApiResult<Json<serde_json::Value>> {
    let mut counts = {
        let store = state.store.lock().unwrap();
        store.counts().map_err(db)?
    };
    {
        let store = state.store.lock().unwrap();
        counts["projects"] = serde_json::json!(store.projects().map_err(db)?);
        // How much of the store can be found by meaning yet. A count, not a
        // page of memories: whoever waits for the vectors to be in needs the
        // whole store, and reading it through `doctor` would repair the
        // search index on the way past.
        let (embedded, total) = store.embedding_coverage().map_err(db)?;
        counts["memories"]["embedded"] = serde_json::json!(embedded);
        counts["memories"]["searchable"] = serde_json::json!(total);
    }
    // A cursor parked at the end of a file looks identical to one that read
    // the whole file. On a page whose job is to show what was taken, that
    // difference has to be stated rather than inferred.
    counts["history"] = {
        let store = state.store.lock().unwrap();
        serde_json::json!(crate::watcher::history_allowed(&store))
    };
    counts["agent_writes"] = {
        let store = state.store.lock().unwrap();
        serde_json::json!(crate::watcher::agent_writes(&store))
    };
    counts["local_embeddings"] = {
        let store = state.store.lock().unwrap();
        serde_json::json!(state.local.status(&store).to_string())
    };
    counts["mcp_seen"] = {
        let store = state.store.lock().unwrap();
        serde_json::json!(crate::watcher::mcp_has_connected(&store))
    };
    counts["updates"] = {
        let store = state.store.lock().unwrap();
        serde_json::json!({
            "check": crate::update::check_on(&store),
            "auto": crate::update::auto_on(&store),
            "available": crate::update::available(&store),
        })
    };
    counts["capture_paused"] = {
        let store = state.store.lock().unwrap();
        serde_json::json!(crate::watcher::capture_paused(&store))
    };
    counts["extraction"] = match &state.compute {
        crate::llm::Compute::None => serde_json::json!({
            "ready": false,
            "reason": "no compute connected — run `noesis setup` to add a key or \
                       point at a local model. Capture keeps running meanwhile.",
        }),
        c => serde_json::json!({ "ready": true, "provider": c.label() }),
    };
    Ok(Json(counts))
}

/// The conversation a memory was drawn from.
///
/// Extraction is lossy by design, so a memory doubles as an index back into
/// the transcript it came from — for the questions whose answer was in the
/// detail that got compressed away.
async fn evidence(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    let memory = {
        let store = state.store.lock().unwrap();
        store.get(&id).map_err(db)?
    }
    .ok_or_else(|| err(StatusCode::NOT_FOUND, "no such memory"))?;

    let source_ref = memory
        .source_ref
        .clone()
        .ok_or_else(|| err(StatusCode::NOT_FOUND, "this memory has no source"))?;

    // Read before the blocking task starts: the pause is a fact about the
    // store, and the store's lock does not travel.
    let pauses = crate::watcher::pause_windows(&state.store.lock().unwrap());
    let text =
        tokio::task::spawn_blocking(move || crate::extract::evidence_for(&source_ref, &pauses))
            .await
            .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?
            .map_err(|e| err(StatusCode::NOT_FOUND, e))?;

    Ok(Json(
        serde_json::json!({ "id": memory.id, "source_ref": memory.source_ref, "text": text }),
    ))
}

/// The dashboard is one self-contained file baked into the binary: no build
/// step, no CDN, nothing to install. It is the only window into what Noesis
/// stored, which for a memory product is a matter of trust rather than comfort.
async fn dashboard() -> axum::response::Html<&'static str> {
    axum::response::Html(include_str!("../assets/dashboard.html"))
}

/// Which transcripts are being followed, and how far. Answers the question a
/// passive-capture product gets asked most: "is it actually watching?"
async fn cursors(State(state): State<AppState>) -> ApiResult<Json<serde_json::Value>> {
    let store = state.store.lock().unwrap();
    let rows: Vec<serde_json::Value> = store
        .cursors()
        .map_err(db)?
        .into_iter()
        .map(|(path, cursor, updated_at)| {
            // Size alongside offset, so the dashboard can show progress rather
            // than a bare "0.0 MB read", which reads as "broken" when it only
            // means "waiting for enough to be worth a batch".
            let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            serde_json::json!({
                "path": path,
                "offset": cursor.offset,
                "size": size,
                "session_id": cursor.session_id,
                "updated_at": updated_at,
            })
        })
        .collect();
    Ok(Json(serde_json::json!({ "cursors": rows })))
}

async fn retry_job(
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> ApiResult<Json<serde_json::Value>> {
    let store = state.store.lock().unwrap();
    if store.retry_job(id).map_err(db)? {
        Ok(Json(serde_json::json!({ "ok": true })))
    } else {
        Err(err(StatusCode::NOT_FOUND, "no parked job with that id"))
    }
}

async fn shutdown(State(state): State<AppState>) -> Json<serde_json::Value> {
    state.shutdown.send(()).await.ok();
    Json(serde_json::json!({"ok": true}))
}

#[derive(Deserialize)]
struct IngestBody {
    path: String,
    #[serde(default)]
    reason: Option<String>,
}

/// Everything the daemon can check about itself, and repair where it can.
/// The environment checks — MCP registration, hooks — belong to the CLI,
/// which is the side that can see the user's Claude Code config.
async fn doctor(State(state): State<AppState>) -> ApiResult<Json<serde_json::Value>> {
    let store = state.store.clone();
    let report = tokio::task::spawn_blocking(move || -> rusqlite::Result<serde_json::Value> {
        let (active, indexed) = store.lock().unwrap().fts_drift()?;
        let repaired = if active != indexed {
            Some(store.lock().unwrap().fts_repair()?)
        } else {
            None
        };

        let cursors = store.lock().unwrap().cursors()?;
        let mut missing = 0;
        let mut ahead = 0;
        for (path, c, _) in &cursors {
            match std::fs::metadata(path) {
                Err(_) => missing += 1,
                // A cursor past the end of its file means the transcript was
                // replaced; ingest already handles that, so this is reported
                // rather than touched.
                Ok(m) if m.len() < c.offset => ahead += 1,
                Ok(_) => {}
            }
        }

        let (embedded, total) = store.lock().unwrap().embedding_coverage()?;
        let rules = store.lock().unwrap().rules(None)?;
        let pinned = rules
            .iter()
            .filter(|m| m.agent == crate::store::RETOLD)
            .count();

        Ok(serde_json::json!({
            "index": { "active": active, "indexed": indexed, "repaired": repaired },
            "semantic": { "embedded": embedded, "total": total },
            "cursors": { "followed": cursors.len(), "missing": missing, "ahead": ahead },
            "rules": { "pinned": pinned, "candidates": rules.len() - pinned },
        }))
    })
    .await
    .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?
    .map_err(db)?;
    let mut report = report;
    report["rules"]["noticing"] = crate::retell::noticing(&state.embedder).into();

    Ok(Json(report))
}

#[derive(Deserialize)]
struct StopBody {
    path: String,
    /// The session's working directory: what the agent saves in answer is
    /// stored under that project, and pointed back at the stretch it was
    /// asked about.
    #[serde(default)]
    cwd: Option<String>,
    /// The session the hook fired in, so what its agent saves is linked to
    /// its own stretch rather than to whichever session in the checkout was
    /// asked last.
    #[serde(default)]
    session_id: Option<String>,
    /// Whether to count a portion and mark it asked. The Stop hook passes
    /// false: it only wants to know whether to tell the user to restart.
    #[serde(default = "yes")]
    ask: bool,
    /// Whether the restart line may be decided here. The prompt hook passes
    /// false, since it never shows it and deciding records it as said.
    #[serde(default = "yes")]
    nudge: bool,
}

fn yes() -> bool {
    true
}

/// Should this agent save what was said since it was last asked? Named for
/// the hook that first asked it; the prompt and tool hooks ask now, and the Stop hook
/// only for whether to tell the user to restart (see `StopBody`).
///
/// Asked whether or not an extraction model is connected. The two do not do
/// the same work twice: measured on the same sessions, what the agent saved
/// and what extraction read back missed different questions, and a store
/// holding both answered more of them than either alone — 47 right of 50,
/// against 43 and 41, with one question unanswered against three and five.
/// Repeats between them are what reconcile is for.
async fn stop(
    State(state): State<AppState>,
    Json(body): Json<StopBody>,
) -> ApiResult<Json<serde_json::Value>> {
    let path = std::path::PathBuf::from(&body.path);
    let resolved = path.canonicalize().unwrap_or(path);
    if !crate::watcher::is_followed(&resolved) {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "path is outside the transcript directory",
        ));
    }
    // Nobody has the tool to answer with yet: asking would spend the agent's
    // turn on something impossible. Silence until an MCP client has reached
    // this daemon at least once.
    let process = body
        .session_id
        .as_deref()
        .and_then(crate::watcher::claude_process_of);
    if !crate::watcher::mcp_reaches(&state.store.lock().unwrap(), process.as_deref()) {
        // Silent, but not always silent: the first time a session reaches
        // here the user is told why nothing is being asked of their agent,
        // since a hook is the only thing that reaches a session already
        // open. Once per transcript — the hook decides nothing, it only
        // passes on what the daemon knows.
        let tell = body.nudge
            && tokio::task::spawn_blocking({
                let store = state.store.clone();
                let path = resolved.clone();
                let process = process.clone();
                move || {
                    crate::watcher::restart_worth_saying(
                        &store.lock().unwrap(),
                        &path,
                        process.as_deref(),
                    )
                }
            })
            .await
            .unwrap_or(false);
        return Ok(Json(
            serde_json::json!({ "save": false, "restart_needed": tell }),
        ));
    }
    if !body.ask {
        // The Stop hook's question, and the one place the user reads a line
        // from: a new version is mentioned there, once.
        let update = body
            .nudge
            .then(|| crate::update::worth_telling(&state.store.lock().unwrap()))
            .flatten();
        return Ok(Json(serde_json::json!({ "save": false, "update": update })));
    }
    let store = state.store.clone();
    let path = resolved.clone();
    let start = tokio::task::spawn_blocking(move || crate::watcher::agent_save_due(&store, &path))
        .await
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    if let (Some(start), Some(cwd)) = (start, body.cwd.as_deref()) {
        crate::watcher::record_agent_ask(
            &state.store.lock().unwrap(),
            &crate::project::resolve_str(cwd),
            body.session_id.as_deref(),
            &format!("transcript:{}#{start}", resolved.display()),
        )
        .map_err(db)?;
    }
    Ok(Json(serde_json::json!({ "save": start.is_some() })))
}

/// An MCP client saying hello, so the hooks know an agent can answer them —
/// the agent process it names, when it can name one (`watcher::MCP_PROCESS`),
/// and some agent somewhere in any case (`watcher::MCP_SEEN_KEY`).
async fn mcp_ready(
    State(state): State<AppState>,
    body: Option<Json<serde_json::Value>>,
) -> ApiResult<Json<serde_json::Value>> {
    let process = body.as_ref().and_then(|b| b["process"].as_str());
    crate::watcher::note_mcp_connected(&state.store.lock().unwrap(), process).map_err(db)?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

#[derive(Deserialize)]
struct UpdatesBody {
    check: Option<bool>,
    auto: Option<bool>,
}

/// Whether to look for a new version, and whether to install one unasked.
async fn updates(
    State(state): State<AppState>,
    Json(body): Json<UpdatesBody>,
) -> ApiResult<Json<serde_json::Value>> {
    let store = state.store.lock().unwrap();
    let word = |on: bool| if on { "on" } else { "off" };
    if let Some(on) = body.check {
        store
            .meta_set(crate::update::CHECK_KEY, word(on))
            .map_err(db)?;
    }
    if let Some(on) = body.auto {
        store
            .meta_set(crate::update::AUTO_KEY, word(on))
            .map_err(db)?;
    }
    Ok(Json(serde_json::json!({
        "check": crate::update::check_on(&store),
        "auto": crate::update::auto_on(&store),
    })))
}

#[derive(Deserialize)]
struct AgentWritesBody {
    on: bool,
}

async fn agent_writes(
    State(state): State<AppState>,
    Json(body): Json<AgentWritesBody>,
) -> ApiResult<Json<serde_json::Value>> {
    let store = state.store.lock().unwrap();
    // Only when it really was off: the marks and the cutoff are how a
    // session that ran unasked is left alone, and clearing them for someone
    // who merely said "yes" to a mode already running would make history of
    // every session open at that moment.
    let was_off = !crate::watcher::agent_writes(&store);
    if body.on && was_off {
        // Marks left from an earlier spell would count what was said while
        // the mode was off, and ask the agent to save it.
        store
            .meta_clear_prefix(crate::watcher::AGENT_MARK)
            .map_err(db)?;
        store
            .meta_clear_prefix(crate::watcher::AGENT_ASK)
            .map_err(db)?;
        store
            .meta_set(
                crate::watcher::AGENT_WRITES_AT_KEY,
                &crate::store::now().to_string(),
            )
            .map_err(db)?;
    }
    store
        .meta_set(
            crate::watcher::AGENT_WRITES_KEY,
            if body.on { "on" } else { "off" },
        )
        .map_err(db)?;
    let extraction = !matches!(state.compute, crate::llm::Compute::None);
    Ok(Json(
        serde_json::json!({ "on": body.on, "was_on": !was_off, "extraction": extraction }),
    ))
}

#[derive(Deserialize)]
struct LocalEmbeddingsBody {
    on: bool,
}

/// Turn the local embedding model on (download in the background) or off
/// (stop using it and delete it). The daemon is the only writer of the
/// model's directory; the CLI only asks.
async fn local_embeddings(
    State(state): State<AppState>,
    Json(body): Json<LocalEmbeddingsBody>,
) -> ApiResult<Json<serde_json::Value>> {
    let store = state.store.lock().unwrap();
    if body.on {
        let status = state.local.turn_on(&store).map_err(db)?;
        return Ok(Json(serde_json::json!({ "status": status.to_string() })));
    }
    use crate::local_embed::Off;
    let (removed, stopping, restart) = match state.local.turn_off(&store).map_err(db)? {
        Off::Removed(bytes) => (bytes, false, false),
        Off::Stopping => (0, true, false),
        Off::RestartFirst => (0, false, true),
    };
    Ok(Json(serde_json::json!({
        "status": state.local.status(&store).to_string(),
        "removed": removed,
        "stopping": stopping,
        "restart": restart,
    })))
}

#[derive(Deserialize)]
struct CaptureBody {
    paused: bool,
}

/// Stop or resume following transcripts. Paused bytes are skipped, not queued.
async fn capture(
    State(state): State<AppState>,
    Json(body): Json<CaptureBody>,
) -> ApiResult<Json<serde_json::Value>> {
    let store = state.store.lock().unwrap();
    // The moment, so what was said before it is still kept: see the pause in
    // `watcher::ingest_file`. Only when a pause begins: pausing again must
    // not move it forward, or what was typed between the two would count as
    // said before.
    let was_paused = crate::watcher::capture_paused(&store);
    if !body.paused && was_paused {
        // The end of the pause, so a line written during it and not yet read
        // is still skipped after capture resumes. A pause whose start was
        // never recorded (begun before the start was kept; no install is
        // that old) gets no window: guessing its start would either leak or
        // mute everything before it, history included.
        if store
            .meta_get(crate::watcher::PAUSED_AT_KEY)
            .map_err(db)?
            .is_some()
        {
            let until = crate::store::iso(crate::store::now());
            store
                .meta_set(crate::watcher::RESUMED_AT_KEY, &until)
                .map_err(db)?;
            // And kept for good: capture reads forward and never returns to
            // this stretch, but evidence is asked for it long afterwards, and
            // the next pause would otherwise overwrite the only record of it.
            if let Some(from) = store.meta_get(crate::watcher::PAUSED_AT_KEY).map_err(db)? {
                crate::watcher::record_pause(&store, &from, &until).map_err(db)?;
            }
        }
    }
    if body.paused && !was_paused {
        store
            .meta_set(
                crate::watcher::PAUSED_AT_KEY,
                &crate::store::iso(crate::store::now()),
            )
            .map_err(db)?;
    }
    store
        .meta_set(
            crate::watcher::CAPTURE_KEY,
            if body.paused { "paused" } else { "active" },
        )
        .map_err(db)?;
    Ok(Json(serde_json::json!({ "paused": body.paused })))
}

#[derive(Deserialize)]
struct ClaudeDirBody {
    dir: String,
}

/// A hook reporting the Claude Code directory it runs under. See
/// `watcher::CLAUDE_DIRS`.
async fn claude_dir(
    State(state): State<AppState>,
    Json(body): Json<ClaudeDirBody>,
) -> ApiResult<Json<serde_json::Value>> {
    // Resolved first: `/Users/x/../x`, or a symlink to home, must not slip
    // past the checks below, and what is kept is the real path.
    let dir = std::path::PathBuf::from(&body.dir)
        .canonicalize()
        .map_err(|_| err(StatusCode::BAD_REQUEST, "not a directory"))?;
    // A path handed in decides which files are read and sent to a model, so
    // only what looks like a Claude Code directory is taken — never the root
    // or a home directory, under which every `projects/` would qualify.
    let home = dirs::home_dir().map(|h| h.canonicalize().unwrap_or(h));
    let looks_like_claude = dir.join("projects").is_dir() || dir.join("settings.json").is_file();
    if !dir.is_absolute()
        || !dir.is_dir()
        || dir.parent().is_none()
        || home.as_deref() == Some(dir.as_path())
        || !looks_like_claude
    {
        return Err(err(StatusCode::BAD_REQUEST, "not a Claude Code directory"));
    }
    let added = crate::watcher::follow_claude_dir(dir);
    if added {
        let saved = serde_json::to_string(&crate::watcher::reported_claude_dirs())
            .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        state
            .store
            .lock()
            .unwrap()
            .meta_set(crate::watcher::CLAUDE_DIRS_KEY, &saved)
            .map_err(db)?;
        tracing::info!("following Claude Code sessions in {}", body.dir);
    }
    Ok(Json(serde_json::json!({ "added": added })))
}

#[derive(Deserialize)]
struct HistoryBody {
    /// true distils transcripts that pre-date the install; false keeps
    /// following them from wherever they are now.
    distil: bool,
}

/// Answer the one question install asks. Opting in queues the history parked
/// in each transcript (see `watcher::distil_parked`) and reads files not yet
/// seen from the top.
async fn history(
    State(state): State<AppState>,
    Json(body): Json<HistoryBody>,
) -> ApiResult<Json<serde_json::Value>> {
    let store = state.store.clone();
    let queued = tokio::task::spawn_blocking(move || -> anyhow::Result<usize> {
        {
            let s = store.lock().unwrap();
            s.meta_set(
                crate::watcher::HISTORY_KEY,
                if body.distil {
                    crate::watcher::HISTORY_DISTIL
                } else {
                    "forward"
                },
            )?;
        }
        if body.distil {
            crate::watcher::distil_history(&store)
        } else {
            Ok(0)
        }
    })
    .await
    .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?
    .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    Ok(Json(serde_json::json!({ "queued": queued })))
}

/// Read a transcript now rather than waiting for the debounce — this is what
/// the PreCompact and SessionEnd hooks call.
async fn ingest(
    State(state): State<AppState>,
    Json(body): Json<IngestBody>,
) -> ApiResult<Json<serde_json::Value>> {
    let path = std::path::PathBuf::from(&body.path);
    // The path arrives from a hook's stdin. Confine it to the transcript tree
    // so this endpoint can never be talked into reading somewhere else.
    //
    // Both sides are resolved before comparing: on macOS /var is a symlink to
    // /private/var, so comparing a canonicalised path against a raw root
    // rejects perfectly legitimate transcripts.
    let resolved = path.canonicalize().unwrap_or(path);
    if !crate::watcher::is_followed(&resolved) {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "path is outside the transcript directory",
        ));
    }

    let store = state.store.clone();
    let entries =
        tokio::task::spawn_blocking(move || crate::watcher::ingest_file(&store, &resolved, true))
            .await
            .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?
            .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    tracing::info!(
        "ingest ({}) queued {entries} entries",
        body.reason.unwrap_or_default()
    );
    Ok(Json(serde_json::json!({ "ok": true, "entries": entries })))
}

#[derive(Deserialize)]
struct JobQuery {
    status: Option<String>,
    limit: Option<i64>,
}

async fn jobs(
    State(state): State<AppState>,
    Query(q): Query<JobQuery>,
) -> ApiResult<Json<serde_json::Value>> {
    let store = state.store.lock().unwrap();
    let jobs = store
        .jobs(q.status.as_deref(), q.limit.unwrap_or(50))
        .map_err(db)?;
    Ok(Json(serde_json::json!({ "jobs": jobs })))
}

#[derive(Deserialize)]
struct ContextQuery {
    project: String,
    /// Character budget, roughly four times the token budget.
    budget: Option<usize>,
    /// The session starting, and why (`startup`, `resume`, `clear`,
    /// `compact`): a compaction makes its brief due again.
    session: Option<String>,
    source: Option<String>,
}

/// What an agent should know before its first prompt.
///
/// Assembled from the store alone — no model, no network. This runs while the
/// user waits, and a memory layer that makes sessions slower to start would be
/// uninstalled within a week.
async fn context(
    State(state): State<AppState>,
    Query(q): Query<ContextQuery>,
) -> ApiResult<Json<serde_json::Value>> {
    let budget = q.budget.unwrap_or(4800).clamp(200, 40_000);
    let store = state.store.lock().unwrap();
    // What the brief said before the compaction is gone from the agent's
    // context with everything else, so the next message gets one again.
    if let (Some(session), Some("compact")) = (q.session.as_deref(), q.source.as_deref()) {
        store
            .meta_delete(&format!("{BRIEF_GIVEN}{session}"))
            .map_err(db)?;
    }
    let memories = store.context_for(&q.project, budget).map_err(db)?;
    // What the user had to say twice, in their words, ahead of the notes.
    let pins: Vec<Memory> = store
        .rules(Some(&q.project))
        .map_err(db)?
        .into_iter()
        .filter(|m| m.agent == crate::store::RETOLD)
        .collect();
    Ok(Json(serde_json::json!({
        "markdown": format!(
            "{}{}",
            crate::hook::render_rules(&pins),
            crate::hook::render_context(&memories)
        ),
        "memories": memories,
    })))
}

#[derive(Deserialize)]
struct RulesQuery {
    project: Option<String>,
}

/// Pins and candidates, newest re-telling first, for `noesis rules`.
async fn rules(
    State(state): State<AppState>,
    Query(q): Query<RulesQuery>,
) -> ApiResult<Json<serde_json::Value>> {
    let store = state.store.lock().unwrap();
    let rules = store.rules(q.project.as_deref()).map_err(db)?;
    Ok(Json(serde_json::json!({ "rules": rules })))
}

async fn list(
    State(state): State<AppState>,
    Query(filter): Query<ListFilter>,
) -> ApiResult<Json<Vec<Memory>>> {
    let store = state.store.lock().unwrap();
    Ok(Json(store.list(&filter).map_err(db)?))
}

/// A memory to store, and — when a previous call was answered with a
/// question — the agent's answer to it.
#[derive(Deserialize)]
struct CreateBody {
    #[serde(flatten)]
    new: NewMemory,
    #[serde(default)]
    relation: Option<String>,
    #[serde(default)]
    relates_to: Option<String>,
}

async fn create(
    State(state): State<AppState>,
    Json(body): Json<CreateBody>,
) -> ApiResult<(StatusCode, Json<serde_json::Value>)> {
    let mut new = body.new;
    new.validate()
        .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    // Said to the agent rather than dropped quietly, so it does not think it
    // saved something, or try again.
    if new
        .session_id
        .as_deref()
        .is_some_and(|s| state.store.lock().unwrap().session_discarded(s))
    {
        return Err(err(
            StatusCode::CONFLICT,
            "not saved: the user discarded this session, and nothing from it is kept",
        ));
    }
    let mut answer = match (body.relation.as_deref(), body.relates_to.as_deref()) {
        (Some(r), Some(id)) => {
            Some(crate::extract::verdict(r, id).map_err(|e| err(StatusCode::BAD_REQUEST, e))?)
        }
        (None, None) => None,
        _ => {
            return Err(err(
                StatusCode::BAD_REQUEST,
                "relation and relates_to go together",
            ));
        }
    };
    // Off the executor and before the lock: reading a stretch is up to four
    // megabytes and asking a model is a call over the network, and every
    // recall and every hook in the daemon waits on both the runtime and that
    // one lock.
    if new.source == "mcp" {
        let (store, saver) = (state.store.clone(), state.saver.clone());
        let asked = answer.is_some();
        let (prepared, decided) = tokio::task::spawn_blocking(move || {
            let mut new = new;
            let saver = saver.as_ref().as_ref().map(|e| e.as_ref());
            crate::extract::prepare_saved(&store, &mut new, saver);
            // Where the agent has not answered already, a decision model the
            // user connected may, and spare it the question.
            let decided = (!asked)
                .then(|| crate::extract::answer_for(&store, &new, saver))
                .flatten();
            (new, decided)
        })
        .await
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        new = prepared;
        answer = answer.or(decided);
    }
    let mut store = state.store.lock().unwrap();
    if new.source != "mcp" {
        let m = store.insert(new).map_err(db)?;
        return Ok((
            StatusCode::CREATED,
            Json(serde_json::to_value(m).map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?),
        ));
    }
    // What an agent saves meets the same reconcile rules as what is
    // extracted: the reply is the memory that now holds the claim, and what
    // became of it.
    let summary = crate::extract::remember(&mut store, new, answer)
        .and_then(|o| o.summary())
        .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    if summary["status"] == "ask" {
        return Ok((
            StatusCode::OK,
            Json(serde_json::json!({ "outcome": "ask", "neighbours": summary["neighbours"] })),
        ));
    }
    let id = summary["id"].as_str().unwrap_or_default();
    let m = store
        .get(id)
        .map_err(db)?
        .ok_or_else(|| err(StatusCode::INTERNAL_SERVER_ERROR, "memory vanished"))?;
    let mut body =
        serde_json::to_value(m).map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    body["outcome"] = summary["status"].clone();
    body["replaced"] = summary["replaced"].clone();
    Ok((StatusCode::CREATED, Json(body)))
}

async fn show(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    let store = state.store.lock().unwrap();
    let memory = store
        .get(&id)
        .map_err(db)?
        .ok_or_else(|| err(StatusCode::NOT_FOUND, "no such memory"))?;
    let chain = store.chain(&id).map_err(db)?;
    Ok(Json(
        serde_json::json!({ "memory": memory, "chain": chain }),
    ))
}

#[derive(Deserialize)]
struct EditBody {
    content: Option<String>,
    subject: Option<String>,
}

async fn edit(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<EditBody>,
) -> ApiResult<Json<Memory>> {
    if body.content.as_ref().is_some_and(|c| c.trim().is_empty()) {
        return Err(err(StatusCode::BAD_REQUEST, "content must not be empty"));
    }
    if body
        .content
        .as_ref()
        .is_some_and(|c| c.chars().count() > crate::store::MAX_CONTENT_CHARS)
    {
        return Err(err(
            StatusCode::BAD_REQUEST,
            format!(
                "content is longer than {} characters; save the fact, not the document",
                crate::store::MAX_CONTENT_CHARS
            ),
        ));
    }
    let mut store = state.store.lock().unwrap();
    store
        .edit(&id, body.content, body.subject)
        .map_err(db)?
        .map(Json)
        .ok_or_else(|| err(StatusCode::NOT_FOUND, "no such memory"))
}

#[derive(Deserialize)]
struct ForgetQuery {
    #[serde(default)]
    hard: bool,
}

async fn forget(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<ForgetQuery>,
) -> ApiResult<Json<serde_json::Value>> {
    let mut store = state.store.lock().unwrap();
    if store.forget(&id, q.hard).map_err(db)? {
        Ok(Json(serde_json::json!({"ok": true, "hard": q.hard})))
    } else {
        Err(err(StatusCode::NOT_FOUND, "no such memory"))
    }
}

/// One session, named by its id or at least eight characters of it.
fn one_session(store: &crate::store::Store, id: &str) -> ApiResult<(String, i64)> {
    // A list pasted as one argument would otherwise pass as a whole id and
    // be recorded as a session that never existed.
    if id.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "a session id has no spaces or line breaks: give one id at a time",
        ));
    }
    if id.chars().count() < 8 {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "give at least 8 characters of the session id",
        ));
    }
    let mut found = store.sessions_like(id).map_err(db)?;
    // A whole id is that session, even if another happens to start with it.
    if let Some(i) = found.iter().position(|(s, _)| s == id) {
        return Ok(found.swap_remove(i));
    }
    match found.len() {
        // A whole id with nothing saved yet can still be discarded: what is
        // queued from it is then never read.
        0 if id.len() >= 32 => Ok((id.to_string(), 0)),
        0 => Err(err(StatusCode::NOT_FOUND, "no memories from that session")),
        1 => Ok(found.remove(0)),
        _ => Err(err(
            StatusCode::CONFLICT,
            "more than one session starts like that",
        )),
    }
}

/// What a session left in memory, and the session it was forked from.
async fn session(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    let store = state.store.lock().unwrap();
    let (session, active) = one_session(&store, &id)?;
    let forked_from = store
        .meta_get(&format!("{}{session}", crate::watcher::FORKED_FROM))
        .map_err(db)?;
    Ok(Json(serde_json::json!({
        "session": session, "active": active, "forked_from": forked_from,
    })))
}

/// Discard a branch: forget what one session saved, and give back what it
/// replaced. See `Store::forget_session`.
async fn discard_session(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    let mut store = state.store.lock().unwrap();
    let (session, _) = one_session(&store, &id)?;
    let (forgotten, restored) = store.forget_session(&session).map_err(db)?;
    Ok(Json(serde_json::json!({
        "session": session, "forgotten": forgotten, "restored": restored,
    })))
}

#[derive(Deserialize)]
struct ShelfBody {
    /// The project to move it to; null for the global shelf.
    project: Option<String>,
}

/// Move a memory to another shelf. See `Store::move_to`.
async fn shelf(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<ShelfBody>,
) -> ApiResult<Json<serde_json::Value>> {
    // As given, like the list and search routes: the dashboard sends a path
    // it was handed by `projects()`, and resolving it again could move the
    // memory to whichever repository encloses a directory that is gone.
    let project = body.project.filter(|p| !p.trim().is_empty());
    let store = state.store.lock().unwrap();
    match store.move_to(&id, project.as_deref()).map_err(db)? {
        true => Ok(Json(serde_json::json!({ "ok": true, "project": project }))),
        false => Err(err(StatusCode::NOT_FOUND, "no such current memory")),
    }
}

/// Let a held-back memory — by the steering check, or as a status note — be
/// pushed after all.
///
/// Only the user can settle this — they are the one who knows whether they
/// established it — so it is a button and not a heuristic.
async fn release(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    let mut store = state.store.lock().unwrap();
    match store.release(&id).map_err(db)? {
        true => Ok(Json(serde_json::json!({ "ok": true }))),
        false => Err(err(
            StatusCode::NOT_FOUND,
            "no such memory, or it was not being held back",
        )),
    }
}

async fn supersede(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(new): Json<NewMemory>,
) -> ApiResult<(StatusCode, Json<Memory>)> {
    new.validate()
        .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    let mut store = state.store.lock().unwrap();
    store
        .supersede(&id, new)
        .map_err(db)?
        .map(|m| (StatusCode::CREATED, Json(m)))
        .ok_or_else(|| err(StatusCode::NOT_FOUND, "no such memory"))
}

#[derive(Deserialize)]
struct SearchQuery {
    q: String,
    project: Option<String>,
    /// For the dashboard's shelves: `"global"` keeps only memories with no
    /// project, `"only"` only `project`'s own. Unset, search is what recall
    /// is — a project and the global shelf together.
    scope: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    limit: Option<i64>,
    /// The prompt hook's session: on its first message (and the first after
    /// a compaction) the reply also carries `brief`.
    session: Option<String>,
}

/// How long a search waits for its query's vector before answering on
/// keywords alone, as it does when the embedder fails. Every message's hook
/// and every MCP recall waits on this: a provider's endpoint can take its
/// full 60 s timeout, and the local model can be loading or busy with a
/// batch (up to about a second, README). Two seconds covers the second and
/// does not leave a message waiting on the first.
const QUERY_EMBED_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// Meta key marking a session whose brief was given, `brief_given:<session>`.
/// Absent means due: a session's first message, or its first after a
/// compaction (which deletes it).
const BRIEF_GIVEN: &str = "brief_given:";
/// How many search results the brief's model chooses among.
const BRIEF_CANDIDATES: usize = 30;

/// How long the first message of a session waits for the model to choose,
/// `NOESIS_BRIEF_MS` first. Past it the agent is asked to recall instead.
/// Capped so that, after `QUERY_EMBED_WAIT`, it stays below the 30 s the
/// prompt hook waits for this reply.
fn brief_budget() -> std::time::Duration {
    let ms = std::env::var("NOESIS_BRIEF_MS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(6_000)
        .min(25_000);
    std::time::Duration::from_millis(ms)
}

/// Claim a session's brief: true once per window, under the store's lock, so
/// two messages racing each other cannot both get one.
fn claim_brief(store: &Store, session: &str) -> bool {
    let key = format!("{BRIEF_GIVEN}{session}");
    match store.meta_get(&key) {
        Ok(None) => store
            .meta_set(&key, &crate::store::now().to_string())
            .is_ok(),
        _ => false,
    }
}

/// Whether the extraction model picks the brief, `NOESIS_BRIEF=model`.
///
/// Off by default, on a measurement (bench/README.md, "Once per session"):
/// the brief got as many answers right as the line asking the agent to
/// recall, on both task sets, and missed the bar set for it before the run
/// (three more right than the product before either, of eighteen; it was
/// two). It was cheaper per session and slower to the first answer. Kept
/// as a knob so it can be measured again on a different store or model.
fn brief_by_model() -> bool {
    std::env::var("NOESIS_BRIEF").is_ok_and(|v| v.trim() == "model")
}

/// What the agent should start the session's task with.
///
/// One line asking the agent to look for itself, which it was measured to
/// do every time it was asked (bench/README.md). With `brief_by_model` and
/// an extraction model: the memories the model picks out of the search's
/// candidates, printed as stored, and that line again when the model does
/// not answer within `brief_budget`. Nothing when the store has nothing for
/// this message, or the model says none of it applies.
///
/// Pins are left out because the session's opening context already shows
/// them, and what is never pushed stays unpushed here too.
async fn brief_for(state: &AppState, task: &str, hits: &[crate::store::Hit]) -> Option<String> {
    let notes: Vec<String> = hits
        .iter()
        .filter(|h| {
            !crate::store::never_pushed(&h.memory.agent) && h.memory.agent != crate::store::RETOLD
        })
        .take(BRIEF_CANDIDATES)
        .map(|h| h.memory.content.clone())
        .collect();
    if notes.is_empty() {
        return None;
    }
    if state.extractor.is_none() || !brief_by_model() {
        return Some(crate::hook::RECALL_NUDGE.to_string());
    }
    let (extractor, task, offered) = (state.extractor.clone(), task.to_string(), notes.clone());
    // Known limit: a call that outlives the budget runs on in its thread and
    // is paid for; only its answer is thrown away.
    let call = tokio::task::spawn_blocking(move || {
        extractor
            .as_ref()
            .as_ref()
            .map(|e| e.brief(&task, &offered))
    });
    match tokio::time::timeout(brief_budget(), call).await {
        Ok(Ok(Some(Ok(Some(picked))))) => {
            let block = crate::hook::render_brief(picked.iter().map(|&i| notes[i].as_str()));
            (!block.is_empty()).then_some(block)
        }
        Ok(Ok(Some(Err(e)))) => {
            tracing::warn!("brief: the model did not answer, asking the agent to recall: {e}");
            Some(crate::hook::RECALL_NUDGE.to_string())
        }
        Err(_) => {
            tracing::warn!(
                "brief: no answer within {:?}, asking the agent to recall",
                brief_budget()
            );
            Some(crate::hook::RECALL_NUDGE.to_string())
        }
        _ => Some(crate::hook::RECALL_NUDGE.to_string()),
    }
}

async fn search(
    State(state): State<AppState>,
    Query(sq): Query<SearchQuery>,
) -> ApiResult<Json<serde_json::Value>> {
    let started = std::time::Instant::now();
    // Every caller, not only the hook: a query may be sent to an embedding
    // provider, and a private span must not travel with it.
    let sq = SearchQuery {
        q: crate::transcript::strip_private(&sq.q),
        ..sq
    };
    let brief_due = sq
        .session
        .as_deref()
        .is_some_and(|s| claim_brief(&state.store.lock().unwrap(), s));
    let limit = sq.limit;
    let filter = ListFilter {
        project: sq.project,
        kind: sq.kind,
        // The brief chooses among more than the caller asked to see.
        limit: if brief_due {
            Some(limit.unwrap_or(30).max(BRIEF_CANDIDATES as i64))
        } else {
            limit
        },
        ..Default::default()
    };
    // Embedding the question costs a round trip to the provider — local for
    // Ollama, remote otherwise — so it is done off the async executor and its
    // failure is not the caller's problem: keyword search alone still answers.
    // The keyword half runs meanwhile rather than after: it needs no vector,
    // and each of the two was about half a recall.
    let embedding = state.embedder.get().map(|_| {
        let embedder = state.embedder.clone();
        let q = sq.q.clone();
        tokio::task::spawn_blocking(move || {
            embedder.get().and_then(|e| match e.embed_query(&q) {
                // The floor travels with the vector: the two backends
                // do not share a similarity scale.
                Ok(v) => Some((v, e.floor())),
                Err(e) => {
                    tracing::warn!("could not embed the query, falling back to keywords: {e}");
                    None
                }
            })
        })
    });

    let keyword = state
        .store
        .lock()
        .unwrap()
        .keyword_side(&sq.q, &filter)
        .map_err(db)?;
    let t_keyword = started.elapsed();
    let vector = match embedding {
        // Known limit: a call past the deadline runs on in its thread, and a
        // provider's is paid for; only its answer is thrown away.
        Some(task) => match tokio::time::timeout(QUERY_EMBED_WAIT, task).await {
            Ok(v) => v.unwrap_or(None),
            Err(_) => {
                tracing::warn!(
                    "no query vector within {QUERY_EMBED_WAIT:?}, falling back to keywords"
                );
                None
            }
        },
        None => None,
    };
    let t_vector = started.elapsed();

    let hits = {
        let store = state.store.lock().unwrap();
        let semantic = store
            .meaning_side(
                vector.as_ref().map(|(v, floor)| (v.as_slice(), *floor)),
                &filter,
            )
            .map_err(db)?;
        store.fuse(keyword, semantic, &filter).map_err(db)?
    };
    // Narrowed after the search, not in it: recall's ranking is the one the
    // dashboard should show. Known limit: a narrowed page can hold fewer
    // than `limit`.
    let mut hits = hits;
    match sq.scope.as_deref() {
        Some("global") => hits.retain(|h| h.memory.project.is_none()),
        Some("only") => hits.retain(|h| h.memory.project == filter.project),
        _ => {}
    }
    let brief = match brief_due {
        true => brief_for(&state, &sq.q, &hits).await,
        false => None,
    };
    hits.truncate(limit.unwrap_or(30).clamp(1, 200) as usize);
    tracing::debug!(
        "search: keyword {t_keyword:?}, vector ready at {t_vector:?}, total {:?}, {} hits",
        started.elapsed(),
        hits.len()
    );
    Ok(Json(
        serde_json::json!({ "memories": hits, "brief": brief }),
    ))
}
