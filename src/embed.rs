//! Giving memories vectors, in the background.
//!
//! Separate from extraction because it fails differently and recovers
//! differently: a memory without a vector is still a memory, findable by
//! keyword and injectable at session start, so this can lag or stop entirely
//! without anything being lost.

use crate::llm::AnyEmbedder;
use crate::store::Store;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// One request per batch, sized so a backlog drains in tens of calls rather
/// than thousands, and small enough that a failure loses little work.
const BATCH: i64 = 64;

/// Which model wrote the vectors currently in the store.
const MODEL_KEY: &str = "embed_model";

/// Nothing to do most of the time; this is the interval between looks.
const IDLE: Duration = Duration::from_secs(20);

pub fn spawn(store: Arc<Mutex<Store>>, embedder: Option<AnyEmbedder>) {
    let Some(embedder) = embedder else {
        tracing::info!(
            "semantic recall is off: this provider has no embeddings API and no local \
             model is downloaded. Recall stays keyword-only, which works — it just \
             cannot find a memory that shares no words with the question. \
             `noesis setup --local-embeddings` fixes that without any provider."
        );
        return;
    };

    std::thread::spawn(move || {
        tracing::info!("embedding via {}", embedder.describe());

        // Vectors from one model cannot be compared with vectors from another,
        // so a change of model invalidates everything rather than mixing.
        if let Err(e) = reset_if_model_changed(&store, &embedder) {
            tracing::warn!("could not check the embedding model: {e}");
        }

        loop {
            match drain_once(&store, &embedder) {
                Ok(0) => {
                    // Nothing to embed: a good moment to let a cold model go.
                    embedder.unload_if_cold();
                    std::thread::sleep(IDLE)
                }
                Ok(n) => tracing::debug!("embedded {n} memories"),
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
    let current = embedder.describe();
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
    if !batch.is_empty() {
        let texts: Vec<String> = batch.iter().map(|(_, text)| text.clone()).collect();
        let vectors = embedder.embed(&texts)?;
        let store = store.lock().unwrap();
        for ((id, _), vector) in batch.iter().zip(vectors) {
            store.set_embedding(id, &vector)?;
        }
        return Ok(batch.len());
    }

    // Memories first, always: they are what recall injects. Passages are the
    // second tier and get vectors when nothing more important is waiting.
    let batch = store.lock().unwrap().unembedded_passages(BATCH)?;
    if batch.is_empty() {
        return Ok(0);
    }
    let texts: Vec<String> = batch.iter().map(|(_, text)| text.clone()).collect();
    let vectors = embedder.embed(&texts)?;
    let store = store.lock().unwrap();
    for ((id, _), vector) in batch.iter().zip(vectors) {
        store.set_passage_embedding(*id, &vector)?;
    }
    Ok(batch.len())
}
