//! Embeddings with no provider at all.
//!
//! There are two setups where extraction works but nothing can make vectors:
//! an Anthropic key, because they publish no embeddings API, and a Claude
//! subscription with no key at all. In both, recall falls back to keywords —
//! which works, but cannot find a memory that shares no words with the
//! question, and that is most of what semantic recall is for.
//!
//! Model2Vec closes it without a model server. It is a static table: every
//! token has a vector, and a sentence is the average of its tokens' vectors,
//! distilled from a real sentence transformer. No attention, no inference, no
//! GPU — a lookup and a mean, which is why 256-dimensional vectors come out in
//! about a tenth of a millisecond each.
//!
//! The cost is that it is genuinely weaker than an API embedding. Word order
//! is invisible to it, so "staging reads from the primary" and "the primary
//! reads from staging" are the same vector. It ranks well and calibrates
//! differently — see `FLOOR`.

use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

/// Distilled from bge-base-en-v1.5, 256 dimensions, ~30 MB on disk.
///
/// The dimension matching EMBED_DIMS is not a coincidence to rely on — vectors
/// are truncated to that width anyway, and a model change invalidates every
/// stored vector regardless.
const MODEL: &str = "minishlab/potion-base-8M";

/// The table actually in use: the default, or one named in the environment
/// to measure an alternative against it. Not a setting — a changed model
/// invalidates every stored vector, and that is a decision, not a knob.
fn model() -> String {
    std::env::var("NOESIS_LOCAL_EMBED_MODEL").unwrap_or_else(|_| MODEL.to_string())
}
const FILES: [&str; 3] = ["model.safetensors", "tokenizer.json", "config.json"];

/// Cosine floor for this backend, and deliberately not the one used for API
/// embeddings.
///
/// Averaged token vectors sit in a much narrower band: measured on our own
/// examples, a correct match scores 0.26–0.44 where an API embedding would
/// score 0.6–0.8, and unrelated text scores 0.07–0.15. The 0.35 default would
/// therefore reject almost every true match. This is why the floor belongs to
/// the backend rather than to the search.
pub const FLOOR: f32 = 0.20;

/// How long the table stays in memory after the last use.
///
/// It costs about 120 MB resident, against a 30 MB idle budget this project
/// treats as a product requirement — so holding it forever is not an option,
/// and neither is loading it per call at 32 ms a time when a burst of recalls
/// would pay that repeatedly. Keeping it for a few minutes after use makes a
/// working session cheap and an idle daemon light, which is the shape of the
/// actual usage.
const UNLOAD_AFTER: std::time::Duration = std::time::Duration::from_secs(180);

pub struct LocalEmbedder {
    dir: PathBuf,
    /// Loaded on demand and dropped when it goes cold. A Mutex rather than a
    /// OnceCell precisely because it has to be able to become empty again.
    model: std::sync::Mutex<Option<(model2vec_rs::model::StaticModel, std::time::Instant)>>,
}

impl LocalEmbedder {
    /// Prepare the embedder, downloading the model once if it is not here yet.
    ///
    /// Does not load it: that happens on first use, so a daemon that never
    /// searches never pays for it.
    pub fn load(home: &Path) -> Result<Self> {
        let dir = model_dir(home);
        if !dir.join("model.safetensors").exists() {
            download(&dir)?;
        }
        Ok(Self {
            dir,
            model: std::sync::Mutex::new(None),
        })
    }

    /// Drop the table if nothing has used it for a while. Called from the
    /// embedding worker's idle tick, which is already running.
    pub fn unload_if_cold(&self) -> bool {
        let mut slot = self.model.lock().unwrap();
        match slot.as_ref() {
            Some((_, last)) if last.elapsed() > UNLOAD_AFTER => {
                *slot = None;
                tracing::debug!("unloaded the local embedding table after {UNLOAD_AFTER:?} idle");
                true
            }
            _ => false,
        }
    }

    /// Is the model already on disk? Used to decide whether to offer the
    /// download rather than perform it behind the user's back.
    pub fn is_present(home: &Path) -> bool {
        model_dir(home).join("model.safetensors").exists()
    }

    pub fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        let mut slot = self.model.lock().unwrap();
        if slot.is_none() {
            let model =
                model2vec_rs::model::StaticModel::from_pretrained(&self.dir, None, None, None)
                    .with_context(|| format!("loading the model from {}", self.dir.display()))?;
            *slot = Some((model, std::time::Instant::now()));
        }
        let (model, last) = slot.as_mut().expect("just loaded");
        *last = std::time::Instant::now();

        Ok(model
            .encode(texts)
            .into_iter()
            .map(|v| normalise(v.into_iter().take(dims()).collect()))
            .collect())
    }

    pub fn describe(&self) -> String {
        format!("{} (local)", model())
    }
}

/// Vector width: the store's, or the width named in the environment when an
/// alternative table is being measured at its own. Rows and queries always
/// come from the same table, so they agree with each other either way.
fn dims() -> usize {
    std::env::var("NOESIS_EMBED_DIMS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(crate::llm::EMBED_DIMS)
}

fn model_dir(home: &Path) -> PathBuf {
    let name = model().rsplit('/').next().unwrap_or("model").to_lowercase();
    home.join("models").join(name)
}

/// Fetch the three files the model needs.
///
/// Written here rather than taken from the crate's `hf-hub` feature, which
/// would add a second HTTP client, a cache layout and a set of failure modes
/// to the binary in exchange for saving ten lines.
fn download(dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(std::time::Duration::from_secs(300)))
        .build()
        .into();

    for name in FILES {
        let url = format!("https://huggingface.co/{}/resolve/main/{name}", model());
        tracing::info!("downloading {name} for local embeddings");
        let mut resp = agent
            .get(&url)
            .call()
            .with_context(|| format!("downloading {url}"))?;
        let mut body = Vec::new();
        std::io::copy(&mut resp.body_mut().as_reader(), &mut body)
            .with_context(|| format!("reading {name}"))?;

        // Written aside and renamed, so an interrupted download cannot leave a
        // half-file that looks complete on the next start.
        let tmp = dir.join(format!("{name}.part"));
        std::fs::write(&tmp, &body)?;
        std::fs::rename(&tmp, dir.join(name))?;
    }
    Ok(())
}

fn normalise(mut v: Vec<f32>) -> Vec<f32> {
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm > 0.0 {
        for x in &mut v {
            *x /= norm;
        }
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Needs the model on disk, so it is not part of the normal run: this
    /// suite must not depend on a 30 MB download or on being online.
    /// `cargo test -- --ignored` after `noesis setup --local-embeddings`.
    #[test]
    #[ignore]
    fn ranks_a_question_above_unrelated_memories() {
        let home = crate::config::Config::load().home;
        let e = LocalEmbedder::load(&home).expect("model not downloaded yet");

        let texts: Vec<String> = [
            "the deploy pipeline runs on GitHub Actions, never CircleCI",
            "the team stands up at 10:15 in Berlin time",
            "how do we ship code to production",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();

        let v = e.embed(&texts).unwrap();
        let dot = |a: &[f32], b: &[f32]| a.iter().zip(b).map(|(x, y)| x * y).sum::<f32>();
        let to_deploy = dot(&v[2], &v[0]);
        let to_standup = dot(&v[2], &v[1]);

        assert!(
            to_deploy > to_standup,
            "shipping code should be nearer the pipeline ({to_deploy:.3}) than the \
             standup ({to_standup:.3})"
        );
        assert!(to_deploy > FLOOR, "and above the floor: {to_deploy:.3}");
    }
}
