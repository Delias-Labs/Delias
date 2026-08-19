use crate::config::Config;
use crate::store::Store;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use std::sync::{Arc, Mutex};

#[derive(Clone)]
pub struct AppState {
    pub store: Arc<Mutex<Store>>,
    pub config: Config,
    pub shutdown: tokio::sync::mpsc::Sender<()>,
}

pub fn run(config: Config) -> anyhow::Result<()> {
    config.ensure_home()?;
    let store = Store::open(&config.db_path())?;
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    rt.block_on(serve(config, store))
}

async fn serve(config: Config, store: Store) -> anyhow::Result<()> {
    let (shutdown_tx, mut shutdown_rx) = tokio::sync::mpsc::channel::<()>(1);
    let state = AppState {
        store: Arc::new(Mutex::new(store)),
        config: config.clone(),
        shutdown: shutdown_tx,
    };

    let app = Router::new()
        .route("/api/health", get(health))
        .route("/api/status", get(status))
        .route("/api/shutdown", post(shutdown))
        .layer(axum::middleware::from_fn(check_host))
        .with_state(state);

    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], config.port));
    let listener = tokio::net::TcpListener::bind(addr).await?;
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

/// Reject non-localhost Host headers (DNS-rebinding guard).
async fn check_host(
    headers: HeaderMap,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Result<axum::response::Response, StatusCode> {
    let host = headers.get("host").and_then(|h| h.to_str().ok()).unwrap_or("");
    let host = host.split(':').next().unwrap_or("");
    if host == "127.0.0.1" || host == "localhost" || host == "[::1]" {
        Ok(next.run(req).await)
    } else {
        Err(StatusCode::FORBIDDEN)
    }
}

async fn health() -> Json<serde_json::Value> {
    Json(serde_json::json!({"ok": true, "version": env!("CARGO_PKG_VERSION")}))
}

async fn status(State(state): State<AppState>) -> Result<Json<serde_json::Value>, StatusCode> {
    let store = state.store.lock().unwrap();
    let counts = store.counts().map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(Json(counts))
}

async fn shutdown(State(state): State<AppState>) -> Json<serde_json::Value> {
    state.shutdown.send(()).await.ok();
    Json(serde_json::json!({"ok": true}))
}
