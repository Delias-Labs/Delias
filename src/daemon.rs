use crate::archive::Ask;
use crate::config::Config;
use crate::mode::{Choice, Who};
use crate::project::Asked;
use crate::store::{ListFilter, Memory, NewMemory, Scopes, Shelf, Store, View};
use anyhow::Context;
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
    /// Turns true once the daemon is told to stop.
    pub stops: tokio::sync::watch::Receiver<bool>,
    /// Where extraction compute comes from, resolved once at startup.
    pub compute: crate::llm::Compute,
    /// Why there is none, where the user's choice could not be read.
    pub no_compute: Option<String>,
    /// The client the extraction thread uses, patient by design.
    pub extractor: Arc<Option<Box<dyn crate::llm::Extractor>>>,
    /// Whoever answers the steering question: the optional decision model
    /// the user configured a key for, and behind it the same provider on a
    /// short leash. Two clients rather than one because the wants differ:
    /// the extraction queue can wait five minutes, an agent holding a tool
    /// call open cannot.
    pub saver: Arc<Option<Box<dyn crate::llm::Voucher>>>,
    /// Turns a search query into a vector: set at startup when something can,
    /// or later, once, when the local model finishes downloading.
    pub embedder: Arc<std::sync::OnceLock<crate::llm::AnyEmbedder>>,
    /// The local model's switch and its download; owns `embedder`.
    pub local: Arc<crate::local_embed::LocalModel>,
    /// Briefs the model was still writing when their session's first message
    /// stopped waiting, by session (see `park_brief`).
    pub late_briefs: LateBriefs,
    /// Per session, how many memories and passages of past conversations the
    /// prompt hook put in front of the agent for its latest message: what the
    /// indicator says was found.
    /// Known limit: in memory, so a restarted daemon says 0 until the next
    /// message, and a message too short to search leaves the last count.
    pub found: Arc<Mutex<std::collections::HashMap<String, usize>>>,
    /// Per session, what the hooks have put in its agent's context since it
    /// started or was last compacted, so a message does not bring it again.
    /// Known limit: in memory, so after a restart a line may come once more.
    pub shown: Arc<Mutex<std::collections::HashMap<String, Shown>>>,
    /// Claude Code extracts, chosen with nobody there to read that it was.
    pub unseen_choice: bool,
}

/// What one session's agent was shown: memories by their text, so one
/// edited or replaced since is new, and archive passages by id, whatever
/// excerpt of them was given. What its start showed is apart, because a
/// message's search passes over it to the next memory; what an earlier
/// message brought is only left out.
#[derive(Default)]
pub struct Shown {
    started: std::collections::HashSet<String>,
    lines: std::collections::HashSet<String>,
    /// Known limit: by id, so another excerpt of a passage already shown
    /// is not offered again unasked.
    passages: std::collections::HashSet<i64>,
}

/// The session's record of what it was shown, made when there is none.
/// Known limit: past `FOUND_KEPT` sessions every record is dropped at once,
/// so each session may be shown once more what it has.
fn shown_to<'a>(
    shown: &'a mut std::collections::HashMap<String, Shown>,
    session: &str,
) -> &'a mut Shown {
    if shown.len() >= FOUND_KEPT && !shown.contains_key(session) {
        shown.clear();
    }
    shown.entry(session.to_string()).or_default()
}

/// Was a hook's client, which gives up after `wait`, still there for an
/// answer that took `took`? Half of its patience, so that what is recorded
/// as shown was printed: an answer nobody read was shown to no one.
fn heard(took: std::time::Duration, wait: std::time::Duration) -> bool {
    took < wait / 2
}

/// Length as a hook's text is measured: UTF-16 units, never fewer than
/// characters.
fn units(text: &str) -> usize {
    text.encode_utf16().count()
}

/// Per session: when its brief call started, which also tells one call from
/// a later one for the same session, and what the session's next hook is to
/// say — `None` while the model is still writing, then the brief or the line
/// asking the agent to recall.
pub type LateBriefs =
    Arc<Mutex<std::collections::HashMap<String, (std::time::Instant, Option<String>)>>>;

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

/// Meta: the last key or local model a start of the daemon found by itself.
/// Nothing is saved for one, so this is all that tells "missing today" from
/// "never had one" (`cli::settle_compute`).
const COMPUTE_FOUND: &str = "compute_found";

/// Meta: the user was told that their Claude Code had been chosen.
const PLAN_TOLD: &str = "claude_code_told";

/// Sessions the indicator's found count is kept for before it starts over.
const FOUND_KEPT: usize = 1024;

/// What a handler answers when it fails: a status and `{"error": …}`.
struct ApiError(StatusCode, Json<serde_json::Value>);
type ApiResult<T> = Result<T, ApiError>;

impl axum::response::IntoResponse for ApiError {
    fn into_response(self) -> axum::response::Response {
        (self.0, self.1).into_response()
    }
}

/// A store error is the daemon's own: logged, and answered as a 500.
impl From<rusqlite::Error> for ApiError {
    fn from(e: rusqlite::Error) -> Self {
        tracing::error!("db error: {e}");
        err(StatusCode::INTERNAL_SERVER_ERROR, e)
    }
}

/// Blocking work of a handler's that panicked.
impl From<tokio::task::JoinError> for ApiError {
    fn from(e: tokio::task::JoinError) -> Self {
        err(StatusCode::INTERNAL_SERVER_ERROR, e)
    }
}

fn err(code: StatusCode, msg: impl std::fmt::Display) -> ApiError {
    ApiError(code, Json(serde_json::json!({ "error": msg.to_string() })))
}

/// How long a disk may take to say where a link leads.
const LINK_WAIT: std::time::Duration = std::time::Duration::from_millis(250);

/// `project::asked`, off the executor and not waited for past `LINK_WAIT`: a
/// mount that does not answer costs the link, not the answer from the store.
async fn asked(project: Option<String>) -> Option<Asked> {
    let given = project?;
    let name = given.clone();
    let look = tokio::task::spawn_blocking(|| crate::project::asked(name));
    match tokio::time::timeout(LINK_WAIT, look).await {
        Ok(Ok(asked)) => Some(asked),
        _ => Some(Asked {
            given,
            leads_to: None,
        }),
    }
}

/// `view=a:b,c:d`: the scopes a reader sees. Unset, every one of them.
fn scopes(view: Option<&str>) -> ApiResult<Scopes> {
    view.map_or(Ok(Scopes::All), |v| {
        Scopes::parse_view(v).map_err(|e| err(StatusCode::BAD_REQUEST, e))
    })
}

/// What a reader sees: the scopes it names, or else its session's mode's.
fn seen_by(store: &Store, who: &Who, view: Option<&str>) -> ApiResult<Scopes> {
    match view {
        Some(_) => scopes(view),
        None => store.view_of(who).map_err(ApiError::from),
    }
}

pub fn run(config: Config) -> anyhow::Result<()> {
    // The key before all: where it cannot be read, as in the Keychain of a Mac
    // reached over SSH, an older daemon that has the store open goes on working.
    let db = config.db_path();
    if db.exists() {
        crate::encrypt::connect(&db, &crate::encrypt::Place::for_store(&db)?)?;
    }
    let client = crate::api_client::ApiClient::new(&config);
    client.take_over();
    // The port first. A second daemon started in a race used to spawn its
    // workers, claim a job, and only then find the port taken and exit —
    // leaving that job stranded. (Jobs a stopped daemon left running are put
    // back by the extraction loop, once they are older than any job runs.)
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], config.port));
    let listener = listen(addr, &client)
        .with_context(|| format!("taking port {}; DELIAS_PORT names another", config.port))?;
    listener.set_nonblocking(true)?;
    config.ensure_home()?;
    leave_the_folder(&config.home);
    // Before the store, whose upgrade may take a while: others see who is coming.
    std::fs::write(config.pid_path(), std::process::id().to_string())?;
    let store = Store::open(&config.db_path())?;
    crate::watcher::load_claude_dirs(&store);
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let result = rt.block_on(serve(config, store, listener));
    // Not the default drop, which waits for every blocking call still running:
    // one whose caller gave up on it (a brief, a query's vector) can hold a
    // stopped daemon alive for its client's whole timeout, while `install`
    // has already started the next one on the same store. Every request has
    // been answered by now; what is cut off is a call nobody waits for.
    rt.shutdown_timeout(std::time::Duration::from_secs(1));
    result
}

/// Not in the project of the agent that started this: Windows lets nobody
/// rename, move or delete a folder that a process works in. Agents' folders
/// that are named from there would no longer be found, nor the home by what
/// this starts.
fn leave_the_folder(home: &std::path::Path) {
    if !names_a_folder_from_here(|name| std::env::var_os(name))
        && let Err(e) = std::env::set_current_dir(home)
    {
        tracing::warn!("could not leave the folder this was started from: {e}");
    }
}

fn names_a_folder_from_here(set: impl Fn(&str) -> Option<std::ffi::OsString>) -> bool {
    ["CLAUDE_CONFIG_DIR", "CODEX_HOME", "DELIAS_HOME"]
        .iter()
        .filter_map(|name| set(name))
        .any(|dir| !dir.is_empty() && !std::path::Path::new(&dir).is_absolute())
}

/// Take the port. Windows may keep that of a daemon that has just ended for a
/// moment, and take connections there too, but nobody answers them any more:
/// that is waited for.
fn listen(
    addr: std::net::SocketAddr,
    client: &crate::api_client::ApiClient,
) -> std::io::Result<std::net::TcpListener> {
    let patience = std::time::Duration::from_secs(if cfg!(windows) { 3 } else { 0 });
    let until = std::time::Instant::now() + patience;
    loop {
        let port = std::net::TcpListener::bind(addr);
        let taken = |e: &std::io::Error| e.kind() == std::io::ErrorKind::AddrInUse;
        if !port.as_ref().is_err_and(taken)
            || std::time::Instant::now() >= until
            || client.healthy_within(std::time::Duration::from_millis(500))
        {
            return port;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

async fn serve(
    config: Config,
    store: Store,
    listener: std::net::TcpListener,
) -> anyhow::Result<()> {
    let (shutdown_tx, mut shutdown_rx) = tokio::sync::mpsc::channel::<()>(1);
    // Resolved once at startup: saved settings first, then whatever key or
    // local model the environment already offers.
    let (compute, no_compute) = match crate::llm::Compute::detect(&config) {
        Ok(compute) => (compute, None),
        Err(why) => {
            tracing::error!("no model is used: {why}");
            (crate::llm::Compute::None, Some(why))
        }
    };
    if compute != crate::llm::Compute::None && matches!(config.saved_compute(), Ok(None)) {
        store.meta_set(COMPUTE_FOUND, &compute.label())?;
    }
    crate::extract::note_compute(&store, &compute)?;
    let local_off = store
        .meta_get(crate::local_embed::META_KEY)?
        .is_some_and(|v| v == "off");
    let local = crate::local_embed::LocalModel::new(
        &config.home,
        compute.any_embedder(&config.home, !local_off),
    );
    let (stopping, stops) = tokio::sync::watch::channel(false);
    let state = AppState {
        stops: stops.clone(),
        store: Arc::new(Mutex::new(store)),
        shutdown: shutdown_tx,
        compute: compute.clone(),
        no_compute,
        embedder: local.embedder.clone(),
        local,
        extractor: Arc::new(compute.clone().extractor()),
        saver: Arc::new(crate::llm::who_vouches(
            compute.clone(),
            config.steering_key(),
            config.steering_model(),
            SAVE_DEADLINE,
        )),
        late_briefs: Default::default(),
        found: Default::default(),
        shown: Default::default(),
        unseen_choice: matches!(compute, crate::llm::Compute::ClaudeCode { .. })
            && config.claude_code_unseen(),
    };

    // Its own thread: a folder on a disk that does not answer holds up nothing.
    std::thread::spawn({
        let store = state.store.clone();
        move || {
            if let Err(e) = learn_places(&store) {
                tracing::warn!("could not note where the projects are: {e}");
            }
        }
    });

    let home: Arc<str> = config.home_id().into();
    let mcp = Router::new()
        .nest_service(
            "/mcp",
            crate::mcp::http_service(
                state.store.clone(),
                state.saver.clone(),
                state.late_briefs.clone(),
            ),
        )
        .layer(axum::middleware::from_fn(move |req, next| {
            until_stopping(stops.clone(), req, next)
        }));
    let app: Router = Router::new()
        .merge(mcp)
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
        .route("/api/brief", post(brief))
        .route("/api/archive", post(archive))
        .route("/api/person", post(person))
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
        .route("/api/memories/{id}/label", post(label))
        .route("/api/memories/{id}/share", post(share).delete(unshare))
        .route("/api/sessions/{id}", get(session).delete(discard_session))
        .route("/api/sessions/{id}/mode", post(session_mode))
        .route("/api/projects/relocate", post(relocate))
        .route("/api/sessions/latest", get(latest_session))
        .route("/api/sessions/own", get(own_session))
        .route("/api/indicator", get(indicator))
        .layer(axum::middleware::from_fn_with_state(
            (home, config.clone(), state.shutdown.clone()),
            check_home,
        ))
        .layer(axum::middleware::from_fn(check_host))
        .with_state(state.clone());

    let listener = tokio::net::TcpListener::from_std(listener)?;
    let addr = listener.local_addr()?;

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
    crate::archive::spawn(state.store.clone());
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

    tracing::info!("deliasd listening on {addr}");

    let result = axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {},
                _ = shutdown_rx.recv() => {},
            }
            stopping.send(true).ok();
        })
        .await;
    crate::claude_code::stop_all();
    // Whoever stops a daemon waits ten seconds and then starts the next: from
    // there on the pid file and the running job are the next one's.
    let me = std::process::id().to_string();
    if std::fs::read_to_string(config.pid_path()).is_ok_and(|pid| pid == me) {
        // Before the pid file goes, which whoever starts the next one waits for:
        // what this one was asking is put back for it, rather than left to
        // look as if still running.
        if matches!(compute, crate::llm::Compute::ClaudeCode { .. }) {
            let store = state.store.lock().unwrap();
            if let Err(e) = store.unclaim_jobs(None) {
                tracing::warn!("could not put back the job being extracted: {e}");
            }
        }
        std::fs::remove_file(config.pid_path()).ok();
    }
    result?;
    Ok(())
}

/// Ends the stream an MCP client listens on once the daemon stops: it is open
/// for as long as the client runs. The answer to a call is let finish.
async fn until_stopping(
    mut stops: tokio::sync::watch::Receiver<bool>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    use futures_util::StreamExt;
    let listens = req.method() == axum::http::Method::GET;
    let answer = next.run(req).await;
    if !listens {
        return answer;
    }
    let stopping = Box::pin(async move { stops.wait_for(|now| *now).await.is_ok() });
    answer.map(|body| axum::body::Body::from_stream(body.into_data_stream().take_until(stopping)))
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

/// Refuse a client of ours whose memory is in another home: a second user of
/// this machine, or Delias in WSL and on Windows, which share the port. Each
/// would otherwise read and fill the other's store.
async fn check_home(
    State((home, config, stop)): State<(Arc<str>, Config, tokio::sync::mpsc::Sender<()>)>,
    headers: HeaderMap,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    match headers.get(crate::mode::HOME_HEADER) {
        // Its own folder was moved, and what it has open may be there no more:
        // it leaves, and the next one opens what is there.
        Some(theirs) if theirs.as_bytes() != home.as_bytes() && config.home_id() != *home => {
            stop.try_send(()).ok();
            let why = "the folder of this Delias was moved, so it is starting anew";
            err(StatusCode::SERVICE_UNAVAILABLE, why).into_response()
        }
        Some(theirs) if theirs.as_bytes() != home.as_bytes() => {
            let status = StatusCode::from_u16(crate::api_client::OF_ANOTHER_HOME);
            let why = crate::api_client::ANOTHER_HOME;
            err(status.expect("a status"), why).into_response()
        }
        // Which says that this one looks at whose it is.
        ours => {
            let ours = ours.cloned();
            let mut answer = next.run(req).await;
            if let Some(ours) = ours {
                answer.headers_mut().insert(crate::mode::HOME_HEADER, ours);
            }
            answer
        }
    }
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
    Json(serde_json::json!({
        "ok": true, "version": env!("CARGO_PKG_VERSION"),
        "ends_with_agent": crate::api_client::is_tied(),
    }))
}

async fn status(State(state): State<AppState>) -> ApiResult<Json<serde_json::Value>> {
    let store = state.store.lock().unwrap();
    let mut counts = store.counts()?;
    counts["projects"] = serde_json::json!(store.projects()?);
    // How much of the store can be found by meaning yet. A count, not a
    // page of memories: whoever waits for the vectors to be in needs the
    // whole store, and reading it through `doctor` would repair the
    // search index on the way past.
    let (embedded, total) = store.embedding_coverage()?;
    counts["memories"]["embedded"] = serde_json::json!(embedded);
    counts["memories"]["searchable"] = serde_json::json!(total);
    // A cursor parked at the end of a file looks identical to one that read
    // the whole file. On a page whose job is to show what was taken, that
    // difference has to be stated rather than inferred.
    counts["history"] = serde_json::json!(crate::watcher::history_allowed(&store));
    counts["archive"] = crate::archive::counts(&store)?;
    counts["agent_writes"] = serde_json::json!(crate::watcher::agent_writes(&store));
    counts["brief"] = serde_json::json!(brief_mode(&state, &store));
    counts["brief_slow_until"] = serde_json::json!(brief_slow_until(&store));
    counts["brief_cap_ms"] = serde_json::json!(brief_cap().as_millis() as u64);
    counts["local_embeddings"] = serde_json::json!(state.local.status(&store).to_string());
    counts["mcp_seen"] = serde_json::json!(crate::watcher::mcp_has_connected(&store));
    counts["updates"] = serde_json::json!({
        "check": crate::update::check_on(&store),
        "auto": crate::update::auto_on(&store),
        "available": crate::update::available(&store),
    });
    counts["capture_paused"] = serde_json::json!(crate::watcher::capture_paused(&store));
    let last_error = store.meta_get(crate::extract::LAST_ERROR)?;
    drop(store);
    counts["extraction"] = match &state.compute {
        crate::llm::Compute::None => serde_json::json!({
            "ready": false,
            "reason": state.no_compute.as_deref().unwrap_or(
                "no compute connected — run `delias setup` to use your Claude Code, \
                 add a key or point at a local model. Capture keeps running meanwhile.",
            ),
            "last_found": state.store.lock().unwrap().meta_get(COMPUTE_FOUND)?,
        }),
        c => match crate::claude_code::held() {
            None => serde_json::json!({ "ready": true, "provider": c.label() }),
            Some(held) => serde_json::json!({
                "ready": false,
                "provider": c.label(),
                "reason": held.to_string(),
                "paused_until": (held.why == crate::claude_code::Why::PlanLimit)
                    .then_some(held.until),
            }),
        },
    };
    if let Some(error) = last_error {
        counts["extraction"]["last_error"] = error.into();
    }
    Ok(Json(counts))
}

/// The scopes a request for one memory reads as; unset, all of them.
#[derive(Deserialize)]
struct ViewQuery {
    view: Option<String>,
}

/// The conversation a memory was drawn from.
///
/// Extraction is lossy by design, so a memory doubles as an index back into
/// the transcript it came from — for the questions whose answer was in the
/// detail that got compressed away.
///
/// It stays with the scope the memory is in: a reader naming others in `view`
/// is not given it, even for a memory shared with them. Only a `view` spelled
/// out counts here and in `show`: both answer about one memory a person names
/// (`delias show`), which the mode of the session around it does not change.
async fn evidence(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<ViewQuery>,
) -> ApiResult<Json<serde_json::Value>> {
    let seen = scopes(q.view.as_deref())?;
    let memory = {
        let store = state.store.lock().unwrap();
        store.get(&id)?
    }
    .filter(|m| seen.holds(m.scope.as_deref()))
    .ok_or_else(|| err(StatusCode::NOT_FOUND, "no such memory"))?;

    let source_ref = memory
        .source_ref
        .clone()
        .ok_or_else(|| err(StatusCode::NOT_FOUND, "this memory has no source"))?;

    // Read before the blocking task starts: the pause is a fact about the
    // store, and the store's lock does not travel.
    let pauses = crate::watcher::evidence_windows(&state.store.lock().unwrap(), memory.said_at);
    let (store, mode, session) = (
        state.store.clone(),
        crate::mode::Mode::of_label(memory.scope.as_deref()),
        memory.session_id.clone(),
    );
    let text = tokio::task::spawn_blocking(move || {
        let mut said_in = crate::extract::said_in(&store, mode, session);
        crate::extract::evidence_for(&source_ref, &pauses, &mut said_in)
    })
    .await?
    .map_err(|e| err(StatusCode::NOT_FOUND, e))?;

    Ok(Json(
        serde_json::json!({ "id": memory.id, "source_ref": memory.source_ref, "text": text }),
    ))
}

/// The dashboard is one self-contained file baked into the binary: no build
/// step, no CDN, nothing to install. It is a window into what Delias
/// stored, which for a memory product is a matter of trust rather than comfort.
async fn dashboard() -> axum::response::Html<&'static str> {
    axum::response::Html(include_str!("../assets/dashboard.html"))
}

/// Which transcripts are being followed, and how far. Answers the question a
/// passive-capture product gets asked most: "is it actually watching?"
async fn cursors(State(state): State<AppState>) -> ApiResult<Json<serde_json::Value>> {
    let store = state.store.lock().unwrap();
    let rows: Vec<serde_json::Value> = store
        .cursors()?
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
    if store.retry_job(id)? {
        Ok(Json(serde_json::json!({ "ok": true })))
    } else {
        Err(err(StatusCode::NOT_FOUND, "no parked job with that id"))
    }
}

/// Stop, unless what was meant is another daemon that has already gone.
async fn shutdown(
    State(state): State<AppState>,
    body: Option<Json<serde_json::Value>>,
) -> Json<serde_json::Value> {
    let meant = body.and_then(|body| body["pid"].as_u64());
    if meant.is_some_and(|pid| pid != u64::from(std::process::id())) {
        return Json(serde_json::json!({"ok": false}));
    }
    state.shutdown.send(()).await.ok();
    Json(serde_json::json!({"ok": true}))
}

#[derive(Deserialize)]
struct IngestBody {
    path: String,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    session: Option<String>,
}

#[derive(Deserialize)]
struct DoctorBody {
    /// False from `delias doctor --report`, which runs inside the prompt hook:
    /// a rebuild there would hold the store for the length of a reindex.
    #[serde(default = "yes")]
    repair: bool,
}

/// Everything the daemon can check about itself, and repair where it can.
/// The environment checks — MCP registration, hooks — belong to the CLI,
/// which is the side that can see the user's Claude Code config.
async fn doctor(
    State(state): State<AppState>,
    Json(body): Json<DoctorBody>,
) -> ApiResult<Json<serde_json::Value>> {
    let store = state.store.clone();
    let report = tokio::task::spawn_blocking(move || -> rusqlite::Result<serde_json::Value> {
        let (active, indexed) = store.lock().unwrap().fts_drift()?;
        let repaired = if active != indexed && body.repair {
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
        let archive = crate::archive::counts(&store.lock().unwrap())?;
        let scope = store.lock().unwrap().default_scope()?;
        let (work, unrecorded) = store.lock().unwrap().chosen_modes()?;
        // Its own statement: each folder is looked for with the lock free.
        let sizes = store.lock().unwrap().project_sizes()?;
        let gone = gone(sizes);
        let rules = store.lock().unwrap().rules(&View::default())?;
        let pinned = rules
            .iter()
            .filter(|m| m.agent == crate::store::RETOLD)
            .count();

        Ok(serde_json::json!({
            "index": { "active": active, "indexed": indexed, "repaired": repaired },
            "semantic": { "embedded": embedded, "total": total },
            "archive": archive,
            "cursors": { "followed": cursors.len(), "missing": missing, "ahead": ahead },
            "rules": { "pinned": pinned, "candidates": rules.len() - pinned },
            "scope": scope,
            "modes": { "work": work, "off": unrecorded },
            "gone": gone,
        }))
    })
    .await??;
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
    /// false: it only wants to know what to tell the user.
    #[serde(default = "yes")]
    ask: bool,
    /// Whether the lines for the user (to restart, a new version, the plan
    /// being spent) may be decided here. The prompt and tool hooks pass
    /// false, since they never show them and deciding records them as said.
    #[serde(default = "yes")]
    nudge: bool,
    /// Whether to hand over the session's late brief, if it is ready (see
    /// `park_brief`). The prompt hook and the main agent's tool hook pass
    /// true; the Stop hook does not, since what it prints reaches the user.
    #[serde(default)]
    brief: bool,
    /// Sent by the prompt hook: the user has just said something, which is
    /// where a switch to off by the agent's tool is logged from
    /// (`Store::set_session_mode_by_agent`).
    #[serde(default)]
    prompt: bool,
}

fn yes() -> bool {
    true
}

/// Should this agent save what was said since it was last asked? Named for
/// the hook that first asked it; the prompt and tool hooks ask now, and the Stop hook
/// only for what to tell the user (see `StopBody`).
///
/// Asked whether or not an extraction model is connected. The two do not do
/// the same work twice: measured on the same sessions, what the agent saved
/// and what extraction read back missed different questions, and a store
/// holding both answered more of them than either alone — 47 right of 50,
/// against 43 and 41, with one question unanswered against three and five.
/// Repeats between them are what reconcile is for.
async fn stop(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<StopBody>,
) -> ApiResult<Json<serde_json::Value>> {
    let late = body.brief.then(|| body.session_id.clone()).flatten();
    if let (true, Some(session)) = (body.prompt, body.session_id.as_deref()) {
        state.store.lock().unwrap().note_prompt(session)?;
    }
    let who = Who::from_headers(
        &headers,
        body.session_id.clone(),
        &state.store.lock().unwrap(),
    )?;
    let Json(mut reply) = save_or_restart(&state, body, &who).await?;
    if let Some(session) = late {
        reply["brief"] = serde_json::json!(take_late_brief(&state, &session));
    }
    Ok(Json(reply))
}

async fn save_or_restart(
    state: &AppState,
    body: StopBody,
    who: &Who,
) -> ApiResult<Json<serde_json::Value>> {
    let path = std::path::PathBuf::from(&body.path);
    let resolved = crate::os::real(&path).unwrap_or(path);
    if !crate::watcher::is_followed(&resolved) {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "path is outside the transcript directory",
        ));
    }
    // This agent has no tool to answer with yet: asking would spend its turn
    // on something impossible. Silence until `watcher::mcp_reaches` says it
    // can save.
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
        return Ok(Json(serde_json::json!({
            "save": false,
            "restart_needed": tell,
            "plan_spent": body.nudge && plan_worth_telling(state, &resolved),
        })));
    }
    if !body.ask {
        // The Stop hook's question, answered with lines the user reads: a new
        // version is mentioned there, once.
        let update = body
            .nudge
            .then(|| crate::update::worth_telling(&state.store.lock().unwrap()))
            .flatten();
        return Ok(Json(serde_json::json!({
            "save": false,
            "update": update,
            "plan_spent": body.nudge && plan_worth_telling(state, &resolved),
        })));
    }
    // A switch the agent has not heard of yet goes with the first prompt or
    // tool call after it, whatever its length, and so never later than the
    // first request to save in the new mode. Taken after every step that
    // can fail, since a failed reply reaches nobody.
    let news = || match who.session.as_deref() {
        Some(s) => take_mode_news(&state.store.lock().unwrap(), s, who).map_err(ApiError::from),
        None => Ok(None),
    };
    // Nothing from a no-record session is kept, so nothing is asked of it.
    if !state.store.lock().unwrap().keeps(who)? {
        return Ok(Json(
            serde_json::json!({ "save": false, "mode_line": news()? }),
        ));
    }
    let store = state.store.clone();
    let path = resolved.clone();
    let session = who.session.clone();
    let start = tokio::task::spawn_blocking(move || {
        crate::watcher::agent_save_due(&store, &path, session.as_deref())
    })
    .await?
    .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    if let (Some(start), Some(cwd)) = (start, body.cwd.as_deref()) {
        let store = state.store.lock().unwrap();
        crate::watcher::record_agent_ask(
            &store,
            &store.moves()?.resolve(cwd),
            body.session_id.as_deref(),
            &format!("transcript:{}#{start}", resolved.display()),
        )?;
    }
    Ok(Json(
        serde_json::json!({ "save": start.is_some(), "mode_line": news()? }),
    ))
}

/// Should the user be told now that their Claude plan is being spent? Once
/// per store, and only where a plugin's install or an automatic update chose
/// it: at a terminal, `install` and `setup` say so themselves. Not into a
/// Codex subagent's thread, which nobody reads. Yes only if the record held,
/// or it would be said at every turn.
fn plan_worth_telling(state: &AppState, transcript: &std::path::Path) -> bool {
    if !state.unseen_choice || crate::watcher::is_codex_subagent(transcript) {
        return false;
    }
    let store = state.store.lock().unwrap();
    matches!(store.meta_get(PLAN_TOLD), Ok(None))
        && store
            .meta_set(PLAN_TOLD, &crate::store::now().to_string())
            .is_ok()
}

/// The news of a switch `session`'s agent has not heard yet, taken: told
/// once, by whichever hook asks first.
fn take_mode_news(store: &Store, session: &str, who: &Who) -> rusqlite::Result<Option<String>> {
    let key = format!("{}{session}", crate::mode::MODE_NEWS);
    let Some(passed) = store.meta_get(&key)? else {
        return Ok(None);
    };
    store.meta_delete(&key)?;
    let passed: Vec<_> = passed
        .split(',')
        .filter_map(crate::mode::SessionMode::from_stored)
        .collect();
    Ok(Some(store.mode_of(who)?.news_line(&passed)))
}

/// An MCP client saying hello, so the hooks know an agent can answer them —
/// the agent process it names, when it can name one (`watcher::MCP_PROCESS`),
/// and some agent somewhere in any case (`watcher::MCP_SEEN_KEY`).
async fn mcp_ready(
    State(state): State<AppState>,
    body: Option<Json<serde_json::Value>>,
) -> ApiResult<Json<serde_json::Value>> {
    let process = body.as_ref().and_then(|b| b["process"].as_str());
    crate::watcher::note_mcp_connected(&state.store.lock().unwrap(), process)?;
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
        store.meta_set(crate::update::CHECK_KEY, word(on))?;
    }
    if let Some(on) = body.auto {
        store.meta_set(crate::update::AUTO_KEY, word(on))?;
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
        store.meta_clear_prefix(crate::watcher::AGENT_MARK)?;
        store.meta_clear_prefix(crate::watcher::AGENT_ASK)?;
        store.meta_set(
            crate::watcher::AGENT_WRITES_AT_KEY,
            &crate::store::now().to_string(),
        )?;
    }
    store.meta_set(
        crate::watcher::AGENT_WRITES_KEY,
        if body.on { "on" } else { "off" },
    )?;
    let extraction = !matches!(state.compute, crate::llm::Compute::None);
    Ok(Json(
        serde_json::json!({ "on": body.on, "was_on": !was_off, "extraction": extraction }),
    ))
}

#[derive(Deserialize)]
struct ArchiveBody {
    on: bool,
}

/// Keep the conversation word for word, or stop and delete what is kept. See
/// `archive::switch`.
async fn archive(
    State(state): State<AppState>,
    Json(body): Json<ArchiveBody>,
) -> ApiResult<Json<serde_json::Value>> {
    let mut store = state.store.lock().unwrap();
    let deleted = crate::archive::switch(&mut store, body.on)?;
    Ok(Json(
        serde_json::json!({ "on": body.on, "deleted": deleted }),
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
        let status = state.local.turn_on(&store)?;
        return Ok(Json(serde_json::json!({ "status": status.to_string() })));
    }
    use crate::local_embed::Off;
    let (removed, stopping, restart) = match state.local.turn_off(&store)? {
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
    // The end of the pause, so a line written during it and not yet read is
    // still skipped after capture resumes. A pause whose start was never
    // recorded (begun before the start was kept) gets no window: guessing its
    // start would either leak or mute everything before it, history included.
    if !body.paused
        && was_paused
        && let Some(from) = store.meta_get(crate::watcher::PAUSED_AT_KEY)?
    {
        let until = crate::store::iso(crate::store::now());
        store.meta_set(crate::watcher::RESUMED_AT_KEY, &until)?;
        // And kept for good: capture reads forward and never returns to
        // this stretch, but evidence is asked for it long afterwards, and
        // the next pause would otherwise overwrite the only record of it.
        crate::watcher::record_pause(&store, &from, &until)?;
    }
    if body.paused && !was_paused {
        store.meta_set(
            crate::watcher::PAUSED_AT_KEY,
            &crate::store::iso(crate::store::now()),
        )?;
    }
    store.meta_set(
        crate::watcher::CAPTURE_KEY,
        if body.paused { "paused" } else { "active" },
    )?;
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
    let dir = crate::os::real(std::path::Path::new(&body.dir))
        .map_err(|_| err(StatusCode::BAD_REQUEST, "not a directory"))?;
    // A path handed in decides which files are read and sent to a model, so
    // only what looks like a Claude Code directory is taken — never the root
    // or a home directory, under which every `projects/` would qualify.
    let home = crate::os::home().map(|h| crate::os::real(&h).unwrap_or(h));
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
            .meta_set(crate::watcher::CLAUDE_DIRS_KEY, &saved)?;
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
    let (queued, unread) = tokio::task::spawn_blocking(move || {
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
            crate::watcher::distil_history(&store, &|| *state.stops.borrow())
        } else {
            Ok((0, 0))
        }
    })
    .await?
    .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    Ok(Json(
        serde_json::json!({ "queued": queued, "unread": unread }),
    ))
}

/// Read a transcript now rather than waiting for the debounce — this is what
/// the PreCompact and SessionEnd hooks call.
async fn ingest(
    State(state): State<AppState>,
    Json(body): Json<IngestBody>,
) -> ApiResult<Json<serde_json::Value>> {
    // A compaction takes what the session was shown out of its context.
    // Cleared here as well as at the start that follows one (`context`),
    // which not every harness is known to send.
    // Known limit: Codex is given both hooks, and whether it sends either
    // around a compaction is not verified; if neither, a compacted Codex
    // session is not offered again what it lost until the daemon restarts.
    if let (Some(session), Some("pre-compact")) = (&body.session, body.reason.as_deref()) {
        state.shown.lock().unwrap().remove(session);
    }
    let path = std::path::PathBuf::from(&body.path);
    // The path arrives from a hook's stdin. Confine it to the transcript tree
    // so this endpoint can never be talked into reading somewhere else.
    //
    // Both sides are resolved before comparing: on macOS /var is a symlink to
    // /private/var, so comparing a canonicalised path against a raw root
    // rejects perfectly legitimate transcripts.
    let resolved = crate::os::real(&path).unwrap_or(path);
    if !crate::watcher::is_followed(&resolved) {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "path is outside the transcript directory",
        ));
    }

    let store = state.store.clone();
    let entries =
        tokio::task::spawn_blocking(move || crate::watcher::ingest_file(&store, &resolved, true))
            .await?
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
    let jobs = store.jobs(q.status.as_deref(), q.limit.unwrap_or(50))?;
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
    view: Option<String>,
}

/// What an agent should know before its first prompt.
///
/// Assembled from the store alone — no model, no network. This runs while the
/// user waits, and a memory layer that makes sessions slower to start would be
/// uninstalled within a week.
async fn context(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<ContextQuery>,
) -> ApiResult<Json<serde_json::Value>> {
    let started = std::time::Instant::now();
    let budget = q.budget.unwrap_or(4800).clamp(200, 40_000);
    let asked = asked(Some(q.project.clone())).await;
    let mut store = state.store.lock().unwrap();
    let who = Who::from_headers(&headers, q.session.clone(), &store)?;
    // The mode the session's environment asks for (`DELIAS_MODE`) becomes
    // its record here, once, so extraction, which never sees that
    // environment, writes in it too. A choice made since wins over it.
    if let (Some(session), Some(hint)) = (who.session.as_deref(), who.hint)
        && store
            .meta_get(&format!("{}{session}", crate::mode::SESSION_MODE))?
            .is_none()
    {
        store.set_session_mode(session, hint)?;
    }
    // Never a reason for a session to start without its memory.
    if let Err(e) = store.arrived(&q.project) {
        tracing::warn!("could not tell whether {} was moved: {e}", q.project);
    }
    let view = View {
        scopes: seen_by(&store, &who, q.view.as_deref())?,
        project: store.to_read(asked)?,
        ..Default::default()
    };
    // What the brief said before the compaction is gone from the agent's
    // context with everything else, so the next message gets one again.
    if let (Some(session), Some("compact")) = (q.session.as_deref(), q.source.as_deref()) {
        store.meta_delete(&format!("{BRIEF_GIVEN}{session}"))?;
        // A late one too: it was for the task the compaction summed up.
        state.late_briefs.lock().unwrap().remove(session);
    }
    let mut memories = store.context_for(&view, budget)?;
    for m in &mut memories {
        view.scopes.hide_source(m);
    }
    // Once a mode was chosen in this store, every session says which it is
    // in: a line to the user; the agent hears of any mode but the default.
    let mode = store.mode_of(&who)?;
    let shown = store.meta_get(crate::mode::MODES_USED)?.is_some();
    let told = match mode != crate::mode::SessionMode::DEFAULT {
        true => format!("{}\n\n", mode.agent_line()),
        false => String::new(),
    };
    // What the user had to say twice, in their words, ahead of the notes:
    // their own rules, in every mode. A reader that names its scopes may be
    // somebody else, and is shown only the rules of those.
    let pins: Vec<Memory> = store
        .rules(&View {
            scopes: scopes(q.view.as_deref())?,
            ..view
        })?
        .into_iter()
        .filter(|m| m.agent == crate::store::RETOLD)
        .collect();
    let rules = crate::hook::render_rules(&pins);
    // The whole block within the hook's cap, less its newline: the notes
    // give way, lowest ranked first, to the rules and the mode line.
    let room = (crate::hook::CONTEXT_CAP - 1).saturating_sub(units(&told) + units(&rules));
    while units(&crate::hook::render_context(&memories)) > room {
        memories.pop();
    }
    let markdown = format!("{told}{rules}{}", crate::hook::render_context(&memories));
    // The session's context starts over here, but for a resume, which
    // brings the conversation back with all it was shown. What is in the
    // block is recorded only if the hook was still there to print it.
    if let Some(session) = q.session.as_deref() {
        let mut shown = state.shown.lock().unwrap();
        let shown = shown_to(&mut shown, session);
        if q.source.as_deref() != Some("resume") {
            *shown = Shown::default();
        }
        if heard(started.elapsed(), crate::api_client::WAIT) {
            let given = pins.iter().chain(&memories);
            let given = given.filter(|m| markdown.contains(&format!("- {}\n", m.content)));
            shown.started.extend(given.map(|m| m.content.clone()));
        }
    }
    let mut out = serde_json::json!({
        "markdown": markdown,
        "memories": memories,
    });
    // Absent rather than null until then: the answer stays as it always was.
    if shown {
        out["system_message"] = mode.line().into();
    }
    Ok(Json(out))
}

#[derive(Deserialize)]
struct RulesQuery {
    project: Option<String>,
    view: Option<String>,
}

/// Pins and candidates, newest re-telling first, for `delias rules`.
async fn rules(
    State(state): State<AppState>,
    Query(q): Query<RulesQuery>,
) -> ApiResult<Json<serde_json::Value>> {
    let asked = asked(q.project).await;
    let store = state.store.lock().unwrap();
    let view = View {
        project: store.to_read(asked)?,
        scopes: scopes(q.view.as_deref())?,
        ..Default::default()
    };
    let rules = store.rules(&view)?;
    Ok(Json(serde_json::json!({ "rules": rules })))
}

#[derive(Deserialize)]
struct ListQuery {
    project: Option<String>,
    /// Unset, a list shows `project`'s own shelf.
    shelf: Option<Shelf>,
    #[serde(rename = "type")]
    kind: Option<String>,
    /// Unset: active only; "all": any status; otherwise an exact status.
    status: Option<String>,
    limit: Option<i64>,
    view: Option<String>,
}

async fn list(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<ListQuery>,
) -> ApiResult<Json<Vec<Memory>>> {
    let asked = asked(q.project).await;
    let store = state.store.lock().unwrap();
    let filter = ListFilter {
        view: View {
            project: store.to_read(asked)?,
            shelf: q.shelf.unwrap_or(Shelf::Own),
            scopes: seen_by(
                &store,
                &Who::from_headers(&headers, None, &store)?,
                q.view.as_deref(),
            )?,
        },
        kind: q.kind,
        status: q.status,
        limit: q.limit,
        offset: None,
    };
    let mut memories = store.list(&filter)?;
    for m in &mut memories {
        filter.view.scopes.hide_source(m);
    }
    Ok(Json(memories))
}

/// Why nothing from `who`'s session is kept, as the agent that tried to
/// save is told.
pub fn not_kept(store: &Mutex<Store>, who: &Who) -> &'static str {
    match who.session.as_deref() {
        Some(s) if store.lock().unwrap().session_discarded(s) => {
            "not saved: the user discarded this session, and nothing from it is kept"
        }
        None if !who.among.is_empty() => crate::mode::AMONG_UNKEPT,
        _ => {
            "not saved: the user made this a no-record session, and nothing from it is kept; \
             do not call remember again in it"
        }
    }
}

/// Who is writing, and the label what it writes takes (`Store::label_of`).
fn writer(
    state: &AppState,
    headers: &HeaderMap,
    session: Option<String>,
) -> ApiResult<(Who, Option<String>)> {
    let store = state.store.lock().unwrap();
    let who = Who::from_headers(headers, session, &store)?;
    let label = store.label_of(&who)?;
    Ok((who, label))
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
    headers: HeaderMap,
    Json(body): Json<CreateBody>,
) -> ApiResult<(StatusCode, Json<serde_json::Value>)> {
    let mut new = body.new;
    new.validate()
        .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    new.project = new.project.map(|p| crate::project::named(&p));
    let (who, label) = writer(&state, &headers, new.session_id.clone())?;
    // Signed with the session the daemon knows the caller is in, where the
    // caller could not sign (Codex's shim), so a discard or a switch reaches it.
    new.session_id = who.session.clone();
    new.scope = label;
    // Said to the agent rather than dropped quietly, so it does not think it
    // saved something, or try again.
    if !state.store.lock().unwrap().keeps(&who)? {
        return Err(err(StatusCode::CONFLICT, not_kept(&state.store, &who)));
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
        .await?;
        new = prepared;
        answer = answer.or(decided);
    }
    let mut store = state.store.lock().unwrap();
    if new.source != "mcp" {
        let m = store.insert(new)?;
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
        .get(id)?
        .ok_or_else(|| err(StatusCode::INTERNAL_SERVER_ERROR, "memory vanished"))?;
    let mut body =
        serde_json::to_value(m).map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    body["outcome"] = summary["status"].clone();
    body["replaced"] = summary["replaced"].clone();
    if !who.among.is_empty() {
        body["note"] = crate::mode::UNSIGNED.into();
    }
    Ok((StatusCode::CREATED, Json(body)))
}

/// One memory and its versions: those the reader's scopes hold, and only the
/// memory itself where it was shared with them, since its history was not.
async fn show(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<ViewQuery>,
) -> ApiResult<Json<serde_json::Value>> {
    let view = View {
        scopes: scopes(q.view.as_deref())?,
        ..Default::default()
    };
    let seen = &view.scopes;
    let store = state.store.lock().unwrap();
    let mut memory = store
        .get_in(&view, &id)?
        .ok_or_else(|| err(StatusCode::NOT_FOUND, "no such memory"))?;
    let mut chain = store.chain(&id)?;
    chain.retain(|m| m.id == id || seen.holds(m.scope.as_deref()));
    for m in chain.iter_mut().chain([&mut memory]) {
        seen.hide_source(m);
    }
    let audience = match seen.holds(memory.scope.as_deref()) {
        true => store.audience(&id)?,
        false => Vec::new(),
    };
    let mut out = serde_json::json!({ "memory": memory, "chain": chain });
    // Absent until it is shared: the answer stays as it always was.
    if !audience.is_empty() {
        out["audience"] = serde_json::json!(audience);
    }
    Ok(Json(out))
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
    // A new memory's rules for its content; the rest of it is not edited.
    if let Some(content) = &body.content {
        NewMemory::new(content.as_str())
            .validate()
            .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    }
    let mut store = state.store.lock().unwrap();
    store
        .edit(&id, body.content, body.subject)?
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
    headers: HeaderMap,
) -> ApiResult<Json<serde_json::Value>> {
    let mut store = state.store.lock().unwrap();
    let who = Who::from_headers(&headers, None, &store)?;
    if store.is_anothers(&who, &id)? {
        return Err(err(StatusCode::CONFLICT, ANOTHERS));
    }
    if store.forget(&id, q.hard)? {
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
    let mut found = store.sessions_like(id)?;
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
    let forked_from = store.meta_get(&format!("{}{session}", crate::watcher::FORKED_FROM))?;
    let mode = store.mode_of(&Who {
        session: Some(session.clone()),
        ..Default::default()
    })?;
    let passages = crate::archive::of_session(&store, &session)?;
    let discarded = store.session_discarded(&session);
    let mode = match discarded {
        true => "off",
        false => mode.word(),
    };
    Ok(Json(serde_json::json!({
        "session": session, "active": active, "forked_from": forked_from, "mode": mode,
        "discarded": discarded, "passages": passages,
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
    let (forgotten, restored) = store.forget_session(&session)?;
    state.late_briefs.lock().unwrap().remove(&session);
    Ok(Json(serde_json::json!({
        "session": session, "forgotten": forgotten, "restored": restored,
    })))
}

#[derive(Deserialize)]
struct LatestQuery {
    cwd: String,
}

/// The session that last wrote a transcript while working in `cwd`: what a
/// mode is chosen for when no id is given. See `watcher::newest_session`.
async fn latest_session(Query(q): Query<LatestQuery>) -> ApiResult<Json<serde_json::Value>> {
    let cwd = q.cwd.clone();
    let found = tokio::task::spawn_blocking(move || crate::watcher::newest_session(&cwd)).await?;
    let (session, agent, written) = found.ok_or_else(|| {
        err(
            StatusCode::NOT_FOUND,
            format!("no Claude Code or Codex session has worked in {}", q.cwd),
        )
    })?;
    let idle = written.elapsed().map_or(0, |d| d.as_secs());
    Ok(Json(serde_json::json!({
        "session": session, "agent": agent, "idle_secs": idle,
    })))
}

/// The session the caller acts for, as its headers name it: for Codex's
/// shim, the one its agent process's hooks named (see `Who::from_headers`).
async fn own_session(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> ApiResult<Json<serde_json::Value>> {
    let who = Who::from_headers(&headers, None, &state.store.lock().unwrap())?;
    Ok(Json(serde_json::json!({ "session": who.session })))
}

#[derive(Deserialize)]
struct IndicatorQuery {
    session: Option<String>,
}

/// One session at a glance, for a line an agent's interface keeps on
/// screen: its mode (`off` when nothing from it is kept), how many memories
/// and passages the prompt hook found for its latest message, and how many
/// memories it holds now. Asked every couple of seconds, so it reads a few meta
/// rows and one index.
async fn indicator(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<IndicatorQuery>,
) -> ApiResult<Json<serde_json::Value>> {
    let store = state.store.lock().unwrap();
    let who = Who::from_headers(&headers, q.session, &store)?;
    let mode = store.mode_of(&who)?;
    let kept = mode.record && !store.who_discarded(&who);
    let (found, saved) = match who.session.as_deref() {
        Some(s) => (
            state.found.lock().unwrap().get(s).copied().unwrap_or(0),
            store.saved_in(s)?,
        ),
        None => (0, 0),
    };
    Ok(Json(serde_json::json!({
        "mode": if kept { mode.word() } else { "off" },
        "found": found,
        "saved": saved,
    })))
}

#[derive(Deserialize)]
struct ModeBody {
    mode: String,
    /// Set by the agent's own `session_mode` tool, whose answer already told
    /// it; anyone else's switch is told to the agent with the next message.
    /// Its switch to off is logged from the session's last prompt
    /// (`Store::set_session_mode_by_agent`).
    #[serde(default)]
    told: bool,
}

/// Put a session in the mode the user chose: what it is shown, how what it
/// saves from now on is labelled, and whether anything is kept. What it
/// saved before keeps its label. See `Store::set_session_mode`.
async fn session_mode(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<ModeBody>,
) -> ApiResult<Json<serde_json::Value>> {
    let choice = Choice::parse(&body.mode)
        .ok_or_else(|| err(StatusCode::BAD_REQUEST, "mode is personal, work or off"))?;
    let mut store = state.store.lock().unwrap();
    let (session, _) = one_session(&store, &id)?;
    let before = store.mode_of(&Who {
        session: Some(session.clone()),
        ..Default::default()
    })?;
    // The agent's own tool says so (`told`): see `set_session_mode_by_agent`.
    let mode = match body.told {
        true => store.set_session_mode_by_agent(&session, choice),
        false => store.set_session_mode(&session, choice),
    }?;
    if !body.told {
        let key = format!("{}{session}", crate::mode::MODE_NEWS);
        let passed = match store.meta_get(&key)? {
            Some(had) => format!("{had},{}", before.stored()),
            None => before.stored().to_string(),
        };
        store.meta_set(&key, &passed)?;
    }
    // A brief still parked was picked from what the old mode saw.
    state.late_briefs.lock().unwrap().remove(&session);
    Ok(Json(serde_json::json!({
        "session": session, "mode": mode.stored(), "record": mode.record,
        "line": mode.line(), "cautions": mode.cautions(&[before]),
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
    // As given unless its folder moved: the dashboard sends a path it was
    // handed by `projects()`, and resolving it again could move the memory to
    // whichever repository encloses it.
    let project = body.project.filter(|p| !p.trim().is_empty());
    let store = state.store.lock().unwrap();
    let project = store.follow(project)?;
    match store.move_to(&id, project.as_deref())? {
        true => Ok(Json(serde_json::json!({ "ok": true, "project": project }))),
        false => Err(err(StatusCode::NOT_FOUND, "no such current memory")),
    }
}

#[derive(Deserialize)]
struct RelocateBody {
    from: String,
    /// As it was typed: what is stored may be a path of another system.
    #[serde(default)]
    given: Option<String>,
    to: String,
}

/// What was stored under `from` belongs to `to`: for a folder moved where the
/// daemon could not see it. A person's call (`delias relocate`); no MCP tool
/// reaches it. See `Store::relocate`.
async fn relocate(
    State(state): State<AppState>,
    Json(body): Json<RelocateBody>,
) -> ApiResult<Json<serde_json::Value>> {
    let refused = |why: String| Err(err(StatusCode::CONFLICT, why));
    let (from, to) = (
        std::path::Path::new(&body.from),
        std::path::Path::new(&body.to),
    );
    if !from.is_absolute() || !to.is_absolute() {
        return Err(err(StatusCode::BAD_REQUEST, "give both folders in full"));
    }
    let to = match crate::os::real(to) {
        Ok(to) if to.is_dir() => to.to_string_lossy().into_owned(),
        _ => return refused(format!("{} is not a folder", body.to)),
    };
    let mut from = crate::project::once_at(from);
    if let Some(given) = body.given.as_deref().filter(|g| crate::project::is_full(g)) {
        let given = crate::project::bare(given);
        let store = state.store.lock().unwrap();
        if !store.holds_project(&from)? && store.holds_project(given)? {
            from = given.to_string();
        }
    }
    if from == to || crate::project::stands(&from) {
        return refused(format!(
            "{from} is still there, so nothing was moved from it"
        ));
    }
    let store = state.store.lock().unwrap();
    if !store.holds_project(&from)? {
        let mut why = format!("nothing is stored under {from}");
        let gone = gone(store.project_sizes()?);
        if !gone.is_empty() {
            why += &format!("; projects whose folder is gone:\n  {}", gone.join("\n  "));
        }
        return refused(why);
    }
    let (notes, passages) = store.relocate(&from, &to)?;
    Ok(Json(serde_json::json!({
        "from": from, "to": to, "notes": notes, "passages": passages,
    })))
}

/// Note which folder each stored project is (`Store::first_seen`). Not for a
/// path inside a repository, which is where something was, not a project.
fn learn_places(store: &Mutex<Store>) -> rusqlite::Result<()> {
    let stored = store.lock().unwrap().project_sizes()?;
    for (project, ..) in stored {
        if crate::project::stands(&project) && crate::project::resolve_str(&project) == project {
            store.lock().unwrap().first_seen(&project)?;
        }
    }
    Ok(())
}

/// Those of `Store::project_sizes` whose folder is gone, with what is stored
/// there, in its order.
fn gone(sizes: Vec<(String, i64, i64)>) -> Vec<String> {
    sizes
        .into_iter()
        .filter(|(project, ..)| {
            // One of another system says nothing about a folder here.
            let folder = std::path::Path::new(project);
            crate::project::is_full(project) && !(folder.is_absolute() && folder.is_dir())
        })
        .map(|(project, notes, passages)| format!("{project} ({notes} notes, {passages} passages)"))
        .collect()
}

#[derive(Deserialize)]
struct LabelBody {
    /// personal or work.
    mode: String,
}

/// Move one memory to personal or work. A person's call, from the dashboard
/// or `delias move`; no MCP tool reaches it. See `Store::set_label`.
async fn label(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<LabelBody>,
) -> ApiResult<Json<serde_json::Value>> {
    let mode = match Choice::parse(&body.mode) {
        Some(Choice::Personal) => crate::mode::Mode::Personal,
        Some(Choice::Work) => crate::mode::Mode::Work,
        _ => return Err(err(StatusCode::BAD_REQUEST, "mode is personal or work")),
    };
    let mut store = state.store.lock().unwrap();
    match store.set_label(&id, mode)? {
        true => Ok(Json(serde_json::json!({
            "ok": true,
            "scope": store.get(&id)?.and_then(|m| m.scope),
        }))),
        false => Err(err(
            StatusCode::NOT_FOUND,
            "no such current memory, or it is one of your rules",
        )),
    }
}

/// Why a session cannot forget a memory of another scope.
pub const ANOTHERS: &str = "that memory belongs to another scope, and this session may not \
     forget it";

#[derive(Deserialize)]
struct ShareBody {
    /// The label whose readers are shown it, as `view=` spells one.
    scope: String,
}

/// Show a memory to another scope without copying it. Its owner's call, like
/// `label`; no MCP tool reaches it. See `Store::share`.
async fn share(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<ShareBody>,
) -> ApiResult<Json<serde_json::Value>> {
    let with =
        crate::store::Scope::parse(&body.scope).map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    let shared = state.store.lock().unwrap().share(&id, &with)?;
    let audience = shared.map_err(|why| {
        let code = match why {
            crate::store::NotShared::Gone => StatusCode::NOT_FOUND,
            _ => StatusCode::CONFLICT,
        };
        err(code, why)
    })?;
    Ok(Json(serde_json::json!({ "audience": audience })))
}

/// Stop showing it there. See `Store::unshare`.
async fn unshare(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<ShareBody>,
) -> ApiResult<Json<serde_json::Value>> {
    let with = crate::store::Scope::parse(&q.scope).map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    let mut store = state.store.lock().unwrap();
    if !store.unshare(&id, &with)? {
        return Err(err(StatusCode::NOT_FOUND, "no such memory"));
    }
    let audience = store.audience(&id)?;
    Ok(Json(serde_json::json!({ "audience": audience })))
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
    match store.release(&id)? {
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
    headers: HeaderMap,
    Json(mut new): Json<NewMemory>,
) -> ApiResult<(StatusCode, Json<Memory>)> {
    new.validate()
        .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    new.project = new.project.map(|p| crate::project::named(&p));
    let (who, label) = writer(&state, &headers, new.session_id.clone())?;
    new.scope = label;
    if !state.store.lock().unwrap().keeps(&who)? {
        return Err(err(StatusCode::CONFLICT, not_kept(&state.store, &who)));
    }
    let mut store = state.store.lock().unwrap();
    let scope = store.scope_of(&new)?;
    if store.get(&id)?.is_some_and(|old| old.scope != scope) {
        return Err(err(
            StatusCode::CONFLICT,
            "that memory is in another scope, and a memory is replaced only from inside its own",
        ));
    }
    store
        .supersede(&id, new)?
        .map(|m| (StatusCode::CREATED, Json(m)))
        .ok_or_else(|| err(StatusCode::NOT_FOUND, "no such memory"))
}

#[derive(Deserialize)]
struct SearchQuery {
    q: String,
    project: Option<String>,
    /// For the dashboard's shelves. Unset, search is what recall is — a
    /// project and the global shelf together.
    shelf: Option<Shelf>,
    #[serde(rename = "type")]
    kind: Option<String>,
    limit: Option<i64>,
    /// The prompt hook's session: on its first message (and the first after
    /// a compaction) the reply also carries `brief`.
    session: Option<String>,
    view: Option<String>,
}

/// How long a search waits for its query's vector before answering on
/// keywords alone, as it does when the embedder fails. Every message's hook
/// and every MCP recall waits on this: a provider's endpoint can take its
/// full 60 s timeout, and the local model can be loading or busy with a
/// batch (up to about a second, docs/performance.md). Two seconds covers the second and
/// does not leave a message waiting on the first.
const QUERY_EMBED_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// Meta key marking a session whose brief was given, `brief_given:<session>`.
/// Absent means due: a session's first message, or its first after a
/// compaction (which deletes it).
const BRIEF_GIVEN: &str = "brief_given:";
/// How many search results the brief's model chooses among.
const BRIEF_CANDIDATES: usize = 30;

/// How long the first message of a session waits for the model to choose,
/// `DELIAS_BRIEF_MS` first. Past it the message goes on without a brief, and
/// the brief follows at the session's next hook (`park_brief`).
///
/// 1.5 s for a hosted model: the whole hook took 0.6 to 1.2 s with one on the
/// bench, so such a model is not cut
/// off. Not at all through Claude Code, which never made the 1.5 s: in one
/// real session from 2026-12-17 to 12-19, none of the briefs arrived with the
/// message and eight arrived late, while eight of the fifteen first messages
/// after a session start or compaction took 1.6 to 3.8 s in the hook (Claude
/// Code's own `durationMs`), against a median of 0.3 s for the rest. The
/// override is capped at 6 s so that after `QUERY_EMBED_WAIT` it stays under
/// the 10 s the prompt hook waits.
fn brief_budget(compute: &crate::llm::Compute) -> std::time::Duration {
    let default = match compute {
        crate::llm::Compute::ClaudeCode { .. } => 0,
        _ => 1_500,
    };
    ms_from_env("DELIAS_BRIEF_MS", default).min(std::time::Duration::from_secs(6))
}

/// How long a brief call that missed `brief_budget` may go on in the
/// background, from its start, `DELIAS_BRIEF_CAP_MS` first. Past it the
/// session's next hook asks the agent to recall, and the model is skipped
/// for the brief for a day (`BRIEF_SLOW_UNTIL`).
///
/// 60 s: below the extraction client's own 300 s timeout, so a call that
/// hangs ends here, as too slow, rather than as an error, which would not
/// mark the model; and a brief later than a minute is late for a task that
/// has been going on that long.
fn brief_cap() -> std::time::Duration {
    ms_from_env("DELIAS_BRIEF_CAP_MS", 60_000)
}

fn ms_from_env(name: &str, default: u64) -> std::time::Duration {
    let ms = std::env::var(name)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(default);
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

/// Meta key holding `off` once the user turned the brief off with
/// `delias setup --brief false`. Absent means on.
const BRIEF_KEY: &str = "brief";

/// Meta key holding the time (unix seconds) until which the brief is not
/// asked of the model, because its last call outlived `brief_cap`. Deleted
/// when `delias setup` connects a model, which may be another one.
const BRIEF_SLOW_UNTIL: &str = "brief_slow_until";
/// How long one call past the cap keeps the model off the brief. A model
/// that did not answer in a minute once is likely not to the next time
/// either, and every try is a call their provider bills or counts; a day
/// later it is tried once more.
const BRIEF_SLOW_FOR: i64 = 24 * 3600;

/// Until when a model that did not answer within `brief_cap` is skipped, while that
/// is still ahead.
fn brief_slow_until(store: &Store) -> Option<i64> {
    let until = store
        .meta_get(BRIEF_SLOW_UNTIL)
        .ok()??
        .parse::<i64>()
        .ok()?;
    (until > crate::store::now()).then_some(until)
}

/// What a session's first message carries, and why, for `search` and
/// `doctor`. `model` and `forced-model` mean the extraction model writes a
/// brief; every other answer means the line asking the agent to recall:
/// `line` (no model connected), `paused` (capture is paused, so nothing of
/// the message goes to a model), `forced-line` (`DELIAS_BRIEF` in the
/// daemon's environment), `off` (`delias setup --brief false`) or `slow`
/// (the model did not answer within the cap, see `BRIEF_SLOW_UNTIL`).
///
/// On whenever a model is connected: measured, the brief got as many answers
/// right as the line, for a quarter to a third less per session, at the price
/// of a wait on the first message and a call to the user's provider. `DELIAS_BRIEF` overrides the store for
/// the bench and the tests: `model` forces the brief, slow or not, anything
/// else (`line`, `off`) the line. A pause overrides both.
fn brief_mode(state: &AppState, store: &Store) -> &'static str {
    if state.extractor.is_none() {
        return "line";
    }
    if crate::watcher::capture_paused(store) {
        return "paused";
    }
    match std::env::var("DELIAS_BRIEF") {
        Ok(v) if v.trim() == "model" => "forced-model",
        Ok(v) if !v.trim().is_empty() => "forced-line",
        _ if store.meta_get(BRIEF_KEY).ok().flatten().as_deref() == Some("off") => "off",
        _ if brief_slow_until(store).is_some() => "slow",
        _ => "model",
    }
}

#[derive(Deserialize)]
struct BriefBody {
    /// Unset: as it is, for a model just connected.
    on: Option<bool>,
}

/// Turn the model-written brief off, or back on (`delias setup --brief`), and
/// unless it is off, try a model skipped as too slow again now.
async fn brief(
    State(state): State<AppState>,
    Json(body): Json<BriefBody>,
) -> ApiResult<Json<serde_json::Value>> {
    let store = state.store.lock().unwrap();
    if let Some(on) = body.on {
        store.meta_set(BRIEF_KEY, if on { "on" } else { "off" })?;
    }
    if body.on != Some(false) {
        store.meta_delete(BRIEF_SLOW_UNTIL)?;
    }
    Ok(Json(
        serde_json::json!({ "brief": brief_mode(&state, &store) }),
    ))
}

#[derive(Deserialize)]
struct PersonBody {
    name: String,
}

/// `delias setup --person`: this store is one person's in a team.
async fn person(
    State(state): State<AppState>,
    Json(body): Json<PersonBody>,
) -> ApiResult<Json<serde_json::Value>> {
    let scope = crate::store::Scope::parse(&format!("person:{}", body.name))
        .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    let relabelled = state.store.lock().unwrap().set_person(&body.name)?;
    Ok(Json(
        serde_json::json!({ "scope": scope, "relabelled": relabelled }),
    ))
}

/// What the agent should start the session's task with.
///
/// One line asking the agent to look for itself, which it was measured to
/// do every time it was asked. With `by_model` (see
/// `brief_mode`): the memories the model picks out of the search's
/// candidates, printed as stored, and that line again when the model fails.
/// A model that has not answered within `brief_budget` leaves this message
/// with neither, and the session's next hook gets what it comes to
/// (`park_brief`). Nothing when the store has nothing for this message, or
/// the model says none of it applies.
///
/// Pins are left out because the session's opening context already shows
/// them, and what is never pushed stays unpushed here too.
async fn brief_for(
    state: &AppState,
    session: &str,
    task: &str,
    hits: &[crate::store::Hit],
    by_model: bool,
) -> Option<String> {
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
    if !by_model {
        return Some(crate::hook::RECALL_NUDGE.to_string());
    }
    let (extractor, task, offered) = (state.extractor.clone(), task.to_string(), notes.clone());
    let mut call = tokio::task::spawn_blocking(move || {
        extractor
            .as_ref()
            .as_ref()
            .map(|e| e.brief(&task, &offered))
    });
    match tokio::time::timeout(brief_budget(&state.compute), &mut call).await {
        Ok(joined) => brief_said(joined, &notes, crate::hook::BRIEF_HEADING),
        Err(_) => {
            park_brief(state, session, call, notes);
            None
        }
    }
}

type BriefCall = tokio::task::JoinHandle<Option<anyhow::Result<Option<Vec<usize>>>>>;

/// What a finished brief call has the agent told: the notes the model
/// picked under `heading`, nothing when it picked none, and the line asking
/// the agent to recall when it failed.
fn brief_said(
    joined: Result<Option<anyhow::Result<Option<Vec<usize>>>>, tokio::task::JoinError>,
    notes: &[String],
    heading: &str,
) -> Option<String> {
    match joined {
        Ok(Some(Ok(Some(picked)))) => {
            let block =
                crate::hook::render_brief(heading, picked.iter().map(|&i| notes[i].as_str()));
            (!block.is_empty()).then_some(block)
        }
        Ok(Some(Err(e))) => {
            tracing::warn!("brief: the model did not answer, asking the agent to recall: {e}");
            Some(crate::hook::RECALL_NUDGE.to_string())
        }
        _ => Some(crate::hook::RECALL_NUDGE.to_string()),
    }
}

/// How many sessions' late briefs are kept at once, and for how long one
/// nobody collected is: an hour, past which its session has moved on from
/// the task it was for, or ended.
const LATE_BRIEFS_MAX: usize = 64;
const LATE_BRIEF_KEEP: std::time::Duration = std::time::Duration::from_secs(3600);

/// Let a brief call that missed the first message's wait run on, up to
/// `brief_cap`, and keep what it comes to for the session's next hook
/// (`take_late_brief`): the call is paid for either way, so its answer is
/// not thrown away. A call that reaches the cap is ended as too slow and the
/// model skipped for a day; one that fails sooner (a rate limit, a bad key)
/// marks nothing. A compaction or a discard of the session drops the entry,
/// and an answer that finds its entry gone, or taken over by a later call,
/// is dropped with it.
fn park_brief(state: &AppState, session: &str, call: BriefCall, notes: Vec<String>) {
    let started = std::time::Instant::now();
    {
        let mut late = state.late_briefs.lock().unwrap();
        late.retain(|_, (at, _)| at.elapsed() < LATE_BRIEF_KEEP);
        if late.len() >= LATE_BRIEFS_MAX
            && let Some(oldest) = late
                .iter()
                .min_by_key(|(_, (at, _))| *at)
                .map(|(k, _)| k.clone())
        {
            late.remove(&oldest);
        }
        late.insert(session.to_string(), (started, None));
    }
    let (state, session) = (state.clone(), session.to_string());
    let left = brief_cap().saturating_sub(brief_budget(&state.compute));
    tokio::spawn(async move {
        // Known limit: a call ended at the cap runs on in its thread until the
        // client's own timeout, and is paid for; only its answer is dropped.
        let said = match tokio::time::timeout(left, call).await {
            Ok(joined) => brief_said(joined, &notes, crate::hook::LATE_BRIEF_HEADING),
            Err(_) => {
                tracing::warn!(
                    "brief: no answer within {:?}, asking the agent to recall; the model is \
                     skipped for the brief for a day",
                    brief_cap()
                );
                let until = crate::store::now() + BRIEF_SLOW_FOR;
                let _ = state
                    .store
                    .lock()
                    .unwrap()
                    .meta_set(BRIEF_SLOW_UNTIL, &until.to_string());
                Some(crate::hook::RECALL_NUDGE.to_string())
            }
        };
        let said = said.map(|s| {
            if s == crate::hook::RECALL_NUDGE {
                crate::hook::LATE_RECALL_NUDGE.to_string()
            } else {
                s
            }
        });
        let mut late = state.late_briefs.lock().unwrap();
        if late.get(&session).is_some_and(|(at, _)| *at == started) {
            match said {
                Some(said) => late.insert(session, (started, Some(said))),
                None => late.remove(&session),
            };
        }
    });
}

/// The session's late brief, once, when its call has finished; nothing while
/// it is still running.
fn take_late_brief(state: &AppState, session: &str) -> Option<String> {
    let mut late = state.late_briefs.lock().unwrap();
    match late.get(session) {
        Some((_, Some(_))) => late.remove(session).and_then(|(_, said)| said),
        _ => None,
    }
}

async fn search(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(sq): Query<SearchQuery>,
) -> ApiResult<Json<serde_json::Value>> {
    let started = std::time::Instant::now();
    // Every caller, not only the hook: a query may be sent to an embedding
    // provider, and a private span must not travel with it.
    let sq = SearchQuery {
        q: crate::transcript::strip_private(&sq.q),
        ..sq
    };
    // Due once per session window; written by the model or said as the line.
    let who = Who::from_headers(&headers, sq.session.clone(), &state.store.lock().unwrap())?;
    let (brief_due, by_model) = match sq.session.as_deref() {
        Some(s) => {
            let store = state.store.lock().unwrap();
            let due = claim_brief(&store, s);
            // A discarded or no-record session's message is not sent
            // anywhere either.
            // Nor is a Claude Code that is known to be waiting asked: with no
            // wait for its answer, the refusal would come too late to put
            // the line in its place.
            let by_model = due
                && matches!(brief_mode(&state, &store), "model" | "forced-model")
                && crate::claude_code::held().is_none()
                && store.keeps(&who)?;
            (due, by_model)
        }
        None => (false, false),
    };
    let limit = sq.limit;
    // The brief is chosen from these hits, so it too is only what the
    // session's mode sees.
    let asked = asked(sq.project).await;
    let (seen, project) = {
        let store = state.store.lock().unwrap();
        (
            seen_by(&store, &who, sq.view.as_deref())?,
            store.to_read(asked)?,
        )
    };
    let filter = ListFilter {
        view: View {
            project,
            shelf: sq.shelf.unwrap_or_default(),
            scopes: seen,
        },
        kind: sq.kind,
        // The model chooses among more than the caller asked to see. Only
        // then: a wider search changes which memories the recall block finds
        // ranked near the top by both searches.
        limit: if by_model {
            Some(limit.unwrap_or(30).max(BRIEF_CANDIDATES as i64))
        } else {
            limit
        },
        ..Default::default()
    };
    // Embedding the question costs a round trip — on this machine for Ollama
    // and the local model, to a provider otherwise — so it is done off the
    // async executor and its failure is not the caller's problem: keyword
    // search alone still answers.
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

    let (keyword, conversation) = {
        let store = state.store.lock().unwrap();
        // A type is asked for of memories: a passage has none.
        let ask = match (&filter.kind, sq.session.as_deref()) {
            (Some(_), _) => None,
            (None, None) => Some(Ask::recall(&sq.q, &filter.view)),
            (None, Some(s)) => Some(Ask::for_message(&store, &sq.q, &filter.view, s)?),
        };
        let conversation = match ask {
            Some(ask) => Some((ask.by_word(&store)?, ask)),
            None => None,
        };
        let keyword = store.keyword_side(&sq.q, &filter)?;
        (keyword, conversation)
    };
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
    let fused = filter.limit.unwrap_or(30).clamp(1, 200);
    // What the session's start showed it, for the prompt hook's search.
    let at_start = sq.session.as_deref().map(|s| {
        let shown = state.shown.lock().unwrap();
        shown.get(s).map(|s| s.started.clone()).unwrap_or_default()
    });

    let (mut hits, mut passages) = {
        let store = state.store.lock().unwrap();
        let vector = vector.as_ref().map(|(v, floor)| (v.as_slice(), *floor));
        let semantic = store.meaning_side(vector, &filter)?;
        // Deeper by what the start showed, which is passed over below, so
        // the next memory takes its slot.
        let deeper = ListFilter {
            limit: Some(fused + at_start.as_ref().map_or(0, |a| a.len()) as i64),
            ..filter.clone()
        };
        let hits = store.fuse(keyword, semantic, &deeper)?;
        let passages = match conversation {
            Some((by_word, ask)) => {
                let found = ask.found(&store, by_word, vector)?;
                match sq.session {
                    Some(_) => ask.pushed(&store, found)?,
                    None => found,
                }
            }
            None => Vec::new(),
        };
        (hits, passages)
    };
    let brief = match brief_due {
        true => {
            brief_for(
                &state,
                sq.session.as_deref().unwrap_or_default(),
                &sq.q,
                &hits[..hits.len().min(fused as usize)],
                by_model,
            )
            .await
        }
        false => None,
    };
    if let Some(at_start) = at_start {
        hits.retain(|h| !at_start.contains(&h.memory.content));
    }
    hits.truncate(limit.unwrap_or(30).clamp(1, 200) as usize);
    for h in &mut hits {
        filter.view.scopes.hide_source(&mut h.memory);
    }
    // A session named in the query is the prompt hook's search for the
    // user's latest message: what it will put in front of the agent
    // (`hook::brought`, given what the session was already shown: `again`,
    // sent to the hook so it chooses the same) is counted.
    // `spoken` is recorded as shown last, once nothing can fail.
    let (mut again, mut spoken) = (Vec::new(), Vec::new());
    if let Some(s) = sq.session.as_deref() {
        let brief = brief.as_deref().unwrap_or_default();
        let shown = state.shown.lock().unwrap();
        let had = shown.get(s);
        let said =
            |h: &crate::store::Hit| had.is_some_and(|had| had.lines.contains(&h.memory.content));
        again.extend(hits.iter().filter(|h| said(h)).map(|h| h.memory.id.clone()));
        let brought = crate::hook::brought(&hits, brief, said);
        spoken.extend(brought.into_iter().map(|h| h.memory.content.clone()));
        passages.retain(|p| !had.is_some_and(|had| had.passages.contains(&p.id)));
        let briefed = brief.lines().filter_map(|l| l.strip_prefix("- "));
        spoken.extend(briefed.map(str::to_string));
        let mut found = state.found.lock().unwrap();
        if found.len() >= FOUND_KEPT && !found.contains_key(s) {
            found.clear();
        }
        found.insert(s.to_string(), spoken.len() + passages.len());
    }
    // The user switched this session's mode since its agent last heard:
    // told once, with the next message.
    let mode_line = match sq.session.as_deref() {
        Some(s) => take_mode_news(&state.store.lock().unwrap(), s, &who)?,
        None => None,
    };
    // Only if the hook was still waiting to print it.
    if let Some(s) = sq.session.as_deref()
        && heard(started.elapsed(), crate::hook::SEARCH_WAIT)
    {
        let mut shown = state.shown.lock().unwrap();
        let shown = shown_to(&mut shown, s);
        shown.lines.extend(spoken);
        shown.passages.extend(passages.iter().map(|p| p.id));
    }
    tracing::debug!(
        "search: keyword {t_keyword:?}, vector ready at {t_vector:?}, total {:?}, {} hits",
        started.elapsed(),
        hits.len()
    );
    let mut out = serde_json::json!({ "memories": hits, "brief": brief });
    if let Some(line) = mode_line {
        out["mode_line"] = line.into();
    }
    if !passages.is_empty() {
        out["passages"] = serde_json::json!(passages);
    }
    if !again.is_empty() {
        out["shown"] = again.into();
    }
    Ok(Json(out))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    #[test]
    fn a_folder_named_from_here_keeps_the_daemon_here() {
        let base = std::env::temp_dir();
        for (dir, here) in [("", false), ("data", true), (base.to_str().unwrap(), false)] {
            for name in ["CLAUDE_CONFIG_DIR", "CODEX_HOME", "DELIAS_HOME"] {
                let found =
                    super::names_a_folder_from_here(|asked| (asked == name).then(|| dir.into()));
                assert_eq!(found, here, "{name}={dir}");
            }
        }
        assert!(!super::names_a_folder_from_here(|_| None));
    }

    /// The port of a daemon that has ended may be taken, and connections too,
    /// by nobody who answers. Elsewhere a port that is taken is refused at once.
    #[test]
    fn a_port_that_is_about_to_be_free_is_waited_for() {
        use std::io::{Read, Write};
        for connects in [false, true] {
            let any = std::net::SocketAddr::from(([127, 0, 0, 1], 0));
            let (left, addr): (Box<dyn Send>, _) = match connects {
                true => {
                    let left = std::net::TcpListener::bind(any).unwrap();
                    let addr = left.local_addr().unwrap();
                    (Box::new(left), addr)
                }
                false => {
                    let left = tokio::net::TcpSocket::new_v4().unwrap();
                    left.bind(any).unwrap();
                    let addr = left.local_addr().unwrap();
                    (Box::new(left), addr)
                }
            };
            let client = crate::api_client::ApiClient::new(&crate::config::Config {
                home: crate::store::scratch("delias-port"),
                port: addr.port(),
            });
            assert!(std::net::TcpListener::bind(addr).is_err());
            let gone = std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(700));
                drop(left);
            });
            let begun = std::time::Instant::now();
            let port = super::listen(addr, &client);
            let waited = begun.elapsed() > Duration::from_millis(500);
            assert_eq!((port.is_ok(), waited), (cfg!(windows), cfg!(windows)));
            gone.join().unwrap();
            let port = port.or_else(|_| super::listen(addr, &client)).unwrap();
            // One that answers is another daemon, and not waited for.
            std::thread::spawn(move || {
                let (mut peer, _) = port.accept().unwrap();
                assert!(peer.read(&mut [0; 1024]).unwrap() > 0);
                peer.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\n\r\n")
                    .unwrap();
                std::thread::sleep(Duration::from_secs(5));
            });
            let begun = std::time::Instant::now();
            assert!(super::listen(addr, &client).is_err());
            assert!(begun.elapsed() < Duration::from_secs(1));
        }
    }

    /// An answer that took half of what the hook's client waits, or more,
    /// may have been printed by nobody, and is not recorded as shown.
    #[test]
    fn a_late_answer_is_not_recorded_as_shown() {
        let start = crate::api_client::WAIT;
        assert!(super::heard(Duration::from_millis(40), start));
        assert!(!super::heard(Duration::from_secs(3), start));
        assert!(super::heard(
            Duration::from_secs(4),
            crate::hook::SEARCH_WAIT
        ));
        assert!(!super::heard(
            Duration::from_secs(6),
            crate::hook::SEARCH_WAIT
        ));
    }
}
