//! Giving memories vectors, in the background.
//!
//! Separate from extraction because it fails differently and recovers
//! differently: a memory without a vector is still a memory, findable by
//! keyword and injectable at session start, so this can lag or stop entirely
//! without anything being lost.

use crate::llm::AnyEmbedder;
use crate::store::Store;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Duration;

/// One request per batch, sized so a backlog drains in tens of calls rather
/// than thousands, and small enough that a failure loses little work.
const BATCH: i64 = 64;

/// Which model wrote the vectors currently in the store.
const MODEL_KEY: &str = "embed_model";

/// Nothing to do most of the time; this is the interval between looks when
/// no write has said otherwise (see `wake`).
const IDLE: Duration = Duration::from_secs(20);

/// Set by `wake`, cleared by the loop when it looks.
static WOKEN: (Mutex<bool>, Condvar) = (Mutex::new(false), Condvar::new());

/// A row became searchable: look now rather than at the next idle tick.
/// Until its vector exists a memory is found by keyword alone and ranks
/// below every row both halves of a search find, so a memory just saved
/// lost to older ones for up to the whole idle interval.
pub fn wake() {
    *WOKEN.0.lock().unwrap() = true;
    WOKEN.1.notify_one();
}

fn idle() {
    let woken = WOKEN.0.lock().unwrap();
    let (mut woken, _) = WOKEN.1.wait_timeout_while(woken, IDLE, |w| !*w).unwrap();
    *woken = false;
}

/// How often a loop with no embedder yet looks for one: the local model
/// may finish downloading at any moment after startup.
const WAIT: Duration = Duration::from_secs(2);

pub fn spawn(store: Arc<Mutex<Store>>, shared: Arc<OnceLock<AnyEmbedder>>) {
    if shared.get().is_none() {
        tracing::info!(
            "no embedder yet: recall is keyword-only until the provider or the local \
             model can make vectors. `delias doctor` says which it is waiting for."
        );
    }

    std::thread::spawn(move || {
        let embedder = loop {
            if let Some(e) = shared.get() {
                break e;
            }
            std::thread::sleep(WAIT);
        };
        tracing::info!("embedding via {}", embedder.describe());

        // Vectors from one model cannot be compared with vectors from another,
        // so a change of model invalidates everything rather than mixing.
        if let Err(e) = reset_if_model_changed(&store, embedder) {
            tracing::warn!("could not check the embedding model: {e}");
        }

        loop {
            match drain_once(&store, embedder) {
                Ok(0) => {
                    // Nothing to embed: a good moment to let a cold model go.
                    embedder.unload_if_cold();
                    idle()
                }
                Ok(n) => tracing::debug!("embedded {n} memories or passages"),
                Err(e) => {
                    // Backing off rather than retrying hard: the usual causes
                    // are a rate limit or a local model that is not loaded,
                    // and neither is helped by asking again immediately.
                    tracing::warn!("embedding pass failed: {e}");
                    std::thread::sleep(IDLE * 3);
                }
            }
        }
    });
}

fn reset_if_model_changed(store: &Arc<Mutex<Store>>, embedder: &AnyEmbedder) -> anyhow::Result<()> {
    let store = store.lock().unwrap();
    // The text a vector was made from is part of what it is: change how
    // notes are rendered for the model and every stored vector is stale.
    let current = format!("{} / content-only", embedder.describe());
    match store.meta_get(MODEL_KEY)? {
        Some(prev) if prev == current => {}
        Some(prev) => {
            let cleared = store.clear_embeddings()?;
            tracing::info!(
                "embedding model changed from {prev} to {current}: re-embedding {cleared}"
            );
            store.meta_set(MODEL_KEY, &current)?;
        }
        None => store.meta_set(MODEL_KEY, &current)?,
    }
    Ok(())
}

fn drain_once(store: &Arc<Mutex<Store>>, embedder: &AnyEmbedder) -> anyhow::Result<usize> {
    let batch = store.lock().unwrap().unembedded(BATCH)?;
    if batch.is_empty() {
        // Memories first, always: a backlog of conversation may take hours.
        return drain_archive(store, embedder);
    }

    let texts: Vec<String> = batch.iter().map(|(_, text)| text.clone()).collect();
    let vectors = embedder.embed(&texts)?;

    let store = store.lock().unwrap();
    for ((id, _), vector) in batch.iter().zip(vectors) {
        store.set_embedding(id, &vector)?;
    }
    Ok(batch.len())
}

fn drain_archive(store: &Arc<Mutex<Store>>, embedder: &AnyEmbedder) -> anyhow::Result<usize> {
    // The local model answers one request at a time, and a passage takes it
    // about 0.1 s: a question asked meanwhile waits for one, not for many.
    let at_once = match embedder {
        AnyEmbedder::Api(_) => BATCH as usize,
        AnyEmbedder::Local(_) => 1,
    };
    let batch = crate::archive::unembedded(&store.lock().unwrap(), at_once)?;
    if batch.is_empty() {
        return Ok(0);
    }
    let texts: Vec<String> = batch.iter().map(|(_, text)| text.clone()).collect();
    let vectors = embedder.embed(&texts)?;
    let store = store.lock().unwrap();
    for ((id, text), vector) in batch.iter().zip(vectors) {
        crate::archive::set_embedding(&store, *id, text, &vector)?;
    }
    Ok(batch.len())
}
