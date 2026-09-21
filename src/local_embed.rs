//! Embeddings with no provider at all.
//!
//! Two setups have extraction but nothing that can make vectors: an Anthropic
//! key, because they publish no embeddings API, and a Claude subscription with
//! no key at all. In both, recall falls back to keywords — which works, but
//! cannot find a memory that shares no words with the question, and that is
//! most of what semantic recall is for.
//!
//! This closes it with a small transformer run on the CPU: multilingual-e5-small,
//! twelve layers, 384 dimensions, a hundred languages. It replaced a static
//! word-vector table that was measured to add two questions in seventy-seven
//! over keyword search alone — a bag of words cannot see that "where did she
//! move from" and "she is originally from Sweden" are the same question, and
//! that is exactly what was left in the misses. Measured before a line of
//! this was written, by simulating the store's search with e5's vectors: the
//! right note reaches the top thirty for 90% of one benchmark conversation's
//! questions instead of 83%, and 79% of another's instead of 72%.
//!
//! The cost is real and is paid only by whoever turns it on: a 471 MB
//! download kept as 235 MB, ~140 MB resident while loaded, ten to thirty
//! milliseconds a query.
//!
//! The model runs in a child process — the same binary, `noesis embed-worker`
//! — started on the first query and ended after ten idle minutes. Not for
//! isolation's sake, though it gives that too: because dropping the model
//! inside the daemon gave back 4 MB of 150. The system allocator keeps freed
//! weights in its own cache and would not return them on request; the
//! operating system takes back everything a process had when it exits, on
//! every platform. So the daemon stays at 12 MB whether local embeddings are
//! on or not, and the price is a pipe: about a millisecond a call.

use crate::bert::{BertModel, Config, VocabTable};
use anyhow::{Context, Result};
use candle_core::{DType, Device, Tensor};
use candle_nn::VarBuilder;
use std::path::{Path, PathBuf};

const MODEL: &str = "intfloat/multilingual-e5-small";

/// The table actually in use: the default, or one named in the environment
/// to measure an alternative against it. Not a setting — a changed model
/// invalidates every stored vector, and that is a decision, not a knob.
fn model() -> String {
    std::env::var("NOESIS_LOCAL_EMBED_MODEL").unwrap_or_else(|_| MODEL.to_string())
}

/// e5 is trained with these; without them its vectors are measurably worse.
const QUERY_PREFIX: &str = "query: ";
const PASSAGE_PREFIX: &str = "passage: ";

/// Cosine floor for this backend, and deliberately not the one used for API
/// embeddings.
///
/// e5's scale is compressed: measured on a benchmark store, notes that carry
/// the answer sit at a median of 0.795 (tenth percentile 0.734) and notes
/// with none of the answer's words at 0.762; a question about nothing the
/// store knows tops out at 0.762. There is no clean gap, so 0.74 keeps nine
/// in ten true matches and lets the fusion with keyword search sort out the
/// rest. This is why the floor belongs to the backend rather than to the
/// search.
pub const FLOOR: f32 = 0.74;

/// How long the model stays in memory after the last use.
///
/// ~140 MB resident against a 30 MB idle budget this project treats as a
/// product requirement, so it cannot stay forever; and starting it takes a
/// fifth of a second, which a recall on every turn would feel after every
/// pause. The per-turn hook queries on every prompt, so during a session the
/// clock is reset each time the user speaks: ten minutes of silence is a
/// session that has stopped, not a pause inside one.
const UNLOAD_AFTER: std::time::Duration = std::time::Duration::from_secs(600);

/// Longer than this is cut. Notes are a sentence or two; a question is one.
const MAX_TOKENS: usize = 512;
/// How many texts go through the model at once. See `embed_with`.
const LOCAL_BATCH: usize = 8;

struct Loaded {
    model: BertModel,
    tokenizer: crate::spm::Spm,
}

pub struct LocalEmbedder {
    dir: PathBuf,
    /// The child process, when one is running. A Mutex rather than a
    /// OnceCell precisely because it has to be able to become empty again.
    worker: std::sync::Mutex<Option<Worker>>,
}

struct Worker {
    child: std::process::Child,
    stdin: std::process::ChildStdin,
    stdout: std::io::BufReader<std::process::ChildStdout>,
    last: std::time::Instant,
}

impl Worker {
    fn start(dir: &Path) -> Result<Self> {
        let exe = worker_exe()?;
        let mut child = std::process::Command::new(&exe)
            .arg("embed-worker")
            .arg(dir)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            // The daemon's own stderr, which is its log file.
            .stderr(std::process::Stdio::inherit())
            .spawn()
            .with_context(|| format!("starting {} embed-worker", exe.display()))?;
        let stdin = child.stdin.take().context("worker has no stdin")?;
        let stdout = std::io::BufReader::new(child.stdout.take().context("worker has no stdout")?);
        Ok(Self {
            child,
            stdin,
            stdout,
            last: std::time::Instant::now(),
        })
    }

    fn exchange(&mut self, query: bool, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        use std::io::{BufRead, Write};
        let mut line =
            serde_json::to_string(&serde_json::json!({ "query": query, "texts": texts }))?;
        line.push('\n');
        self.stdin.write_all(line.as_bytes())?;
        self.stdin.flush()?;
        let mut reply = String::new();
        if self.stdout.read_line(&mut reply)? == 0 {
            anyhow::bail!("the embedding worker exited");
        }
        let reply: WorkerReply =
            serde_json::from_str(&reply).context("reading the worker's reply")?;
        match reply {
            WorkerReply {
                vectors: Some(v), ..
            } => Ok(v),
            WorkerReply { error: Some(e), .. } => anyhow::bail!("embedding worker: {e}"),
            _ => anyhow::bail!("embedding worker sent neither vectors nor an error"),
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        // Closing stdin is the signal: the worker's loop sees end of input
        // and exits, and everything it held goes back to the system. The
        // kill is for a worker stuck mid-call, which a reader then reaps.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[derive(serde::Deserialize)]
struct WorkerReply {
    vectors: Option<Vec<Vec<f32>>>,
    error: Option<String>,
}

/// The binary to run as the worker: this one, unless a test says otherwise
/// (a test binary is not `noesis`).
fn worker_exe() -> Result<PathBuf> {
    match std::env::var_os("NOESIS_WORKER_EXE") {
        Some(p) => Ok(PathBuf::from(p)),
        None => Ok(std::env::current_exe()?),
    }
}

impl LocalEmbedder {
    /// Prepare the embedder, downloading the model once if it is not here yet.
    ///
    /// Does not start the worker: that happens on first use, so a daemon that
    /// never searches never pays for it.
    pub fn load(home: &Path) -> Result<Self> {
        let dir = model_dir(home);
        if !dir.join("model.safetensors").exists() {
            download(&dir)?;
        } else if !dir.join("pieces.tsv").exists() {
            // Downloaded before the compact tokenizer existed.
            crate::spm::convert(&dir)?;
        }
        Ok(Self {
            dir,
            worker: std::sync::Mutex::new(None),
        })
    }

    /// End the worker if nothing has used it for a while. Called from the
    /// embedding worker's idle tick, which is already running.
    pub fn unload_if_cold(&self) -> bool {
        let mut slot = self.worker.lock().unwrap();
        match slot.as_ref() {
            Some(w) if w.last.elapsed() > UNLOAD_AFTER => {
                *slot = None;
                tracing::debug!("ended the local embedding worker after {UNLOAD_AFTER:?} idle");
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

    /// Vectors for memories — what gets stored.
    pub fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        self.call(false, texts)
    }

    /// The vector for a question — what gets compared against them.
    pub fn embed_query(&self, text: &str) -> Result<Vec<f32>> {
        Ok(self.call(true, &[text.to_string()])?.remove(0))
    }

    fn call(&self, query: bool, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        let mut slot = self.worker.lock().unwrap();
        // One retry with a fresh worker: the usual failure is a worker that
        // died between calls, and the question should not pay for that.
        for attempt in 0..2 {
            if slot.is_none() {
                *slot = Some(Worker::start(&self.dir)?);
            }
            let w = slot.as_mut().expect("just started");
            w.last = std::time::Instant::now();
            match w.exchange(query, texts) {
                Ok(v) => return Ok(v),
                Err(e) => {
                    *slot = None;
                    if attempt == 1 {
                        return Err(e);
                    }
                    tracing::warn!("embedding worker failed, starting another: {e}");
                }
            }
        }
        unreachable!("the loop returns on its second attempt")
    }

    pub fn describe(&self) -> String {
        format!("{} (local)", model())
    }
}

/// The worker's side: load the model, then answer one request per line until
/// the daemon closes the pipe. `noesis embed-worker <model dir>`.
pub fn serve_worker(dir: &Path) -> Result<()> {
    use std::io::{BufRead, Write};
    let mut engine = Engine::new(dir)?;
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout().lock();
    for line in stdin.lock().lines() {
        let line = line?;
        #[derive(serde::Deserialize)]
        struct Request {
            query: bool,
            texts: Vec<String>,
        }
        let reply = match serde_json::from_str::<Request>(&line) {
            Ok(r) => {
                let prefix = if r.query {
                    QUERY_PREFIX
                } else {
                    PASSAGE_PREFIX
                };
                match engine.embed(prefix, &r.texts) {
                    Ok(v) => serde_json::json!({ "vectors": v }),
                    Err(e) => serde_json::json!({ "error": format!("{e:#}") }),
                }
            }
            Err(e) => serde_json::json!({ "error": format!("bad request: {e}") }),
        };
        serde_json::to_writer(&mut stdout, &reply)?;
        stdout.write_all(b"\n")?;
        stdout.flush()?;
    }
    Ok(())
}

/// The model itself, in whichever process runs it.
pub(crate) struct Engine {
    loaded: Loaded,
}

impl Engine {
    pub(crate) fn new(dir: &Path) -> Result<Self> {
        Ok(Self {
            loaded: load_model(dir)?,
        })
    }

    pub(crate) fn embed(&mut self, prefix: &str, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        // Small batches on purpose. Every tensor in a batch is padded to its
        // longest text, and twelve layers of 64 × 512 × 1536 floats is
        // hundreds of megabytes held for the length of one call. Eight keeps
        // the peak where the idle budget can forgive it, and this model is
        // fast enough that the extra calls cost nothing anyone notices.
        let mut out = Vec::with_capacity(texts.len());
        for chunk in texts.chunks(LOCAL_BATCH) {
            out.extend(self.embed_chunk(prefix, chunk)?);
        }
        Ok(out)
    }

    fn embed_chunk(&mut self, prefix: &str, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        let l = &mut self.loaded;

        let device = Device::Cpu;
        let prefixed: Vec<String> = texts.iter().map(|t| format!("{prefix}{t}")).collect();
        let t0 = std::time::Instant::now();
        let encoded: Vec<Vec<u32>> = prefixed
            .iter()
            .map(|t| l.tokenizer.encode(t, MAX_TOKENS))
            .collect();
        let t_tok = t0.elapsed();
        let rows = encoded.len();
        let width = encoded.iter().map(Vec::len).max().unwrap_or(0);
        let mut ids = Vec::with_capacity(rows * width);
        let mut mask = Vec::with_capacity(rows * width);
        for e in &encoded {
            ids.extend_from_slice(e);
            ids.extend(std::iter::repeat_n(0u32, width - e.len()));
            mask.extend(std::iter::repeat_n(1u32, e.len()));
            mask.extend(std::iter::repeat_n(0u32, width - e.len()));
        }
        let ids = Tensor::from_vec(ids, (rows, width), &device)?;
        let mask = Tensor::from_vec(mask, (rows, width), &device)?;
        let types = ids.zeros_like()?;

        // (rows, width, hidden) → mean over the real tokens, as e5 specifies.
        let t1 = std::time::Instant::now();
        let hidden = l.model.forward(&ids, &types, Some(&mask))?;
        let t_fwd = t1.elapsed();
        let m = mask.to_dtype(hidden.dtype())?.unsqueeze(2)?;
        let summed = hidden.broadcast_mul(&m)?.sum(1)?;
        let count = m.sum(1)?;
        let pooled = summed.broadcast_div(&count)?.to_dtype(DType::F32)?;
        let out: Vec<Vec<f32>> = pooled.to_vec2()?;
        tracing::debug!(
            "embedded {rows} text(s), {width} tokens wide: tokenise {t_tok:?}, forward {t_fwd:?}, total {:?}",
            t0.elapsed()
        );
        Ok(out.into_iter().map(normalise).collect())
    }
}

/// Weights are f16 on disk and computed in f32 everywhere: candle 0.9's f16
/// path on the CPU returns NaN for every vector, which the store would save
/// and the search would silently score as below the floor.
fn compute_dtype() -> DType {
    DType::F32
}

fn load_model(dir: &Path) -> Result<Loaded> {
    let started = std::time::Instant::now();
    let config: Config = serde_json::from_str(
        &std::fs::read_to_string(dir.join("config.json")).context("reading config.json")?,
    )
    .context("parsing config.json")?;
    let tokenizer = crate::spm::Spm::load(dir).context("loading the tokenizer")?;
    // Safe: the file is ours, written whole and renamed into place, and
    // nothing rewrites it while the daemon runs.
    let vb = unsafe {
        VarBuilder::from_mmaped_safetensors(
            &[dir.join("model.safetensors")],
            compute_dtype(),
            &Device::Cpu,
        )?
    };
    let vocab = VocabTable::open(&dir.join("model.safetensors"))?;
    let model = BertModel::load(vb, &config, vocab).context("loading the model")?;
    tracing::debug!(
        "loaded the local embedding model in {:?}",
        started.elapsed()
    );
    Ok(Loaded { model, tokenizer })
}

pub(crate) fn model_dir(home: &Path) -> PathBuf {
    let name = model().rsplit('/').next().unwrap_or("model").to_lowercase();
    home.join("models").join(name)
}

/// Fetch the model, and halve it.
///
/// The published weights are f32, 471 MB, and nearly all of that is a
/// 250,000-word vocabulary table. They are converted to f16 here, once, and
/// the f32 file is removed: 235 MB on disk for the same vectors.
fn download(dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(std::time::Duration::from_secs(1800)))
        .build()
        .into();

    for name in ["config.json", "tokenizer.json", "model.safetensors"] {
        let url = format!("https://huggingface.co/{}/resolve/main/{name}", model());
        tracing::info!("downloading {name} for local embeddings");
        let mut resp = agent
            .get(&url)
            .call()
            .with_context(|| format!("downloading {url}"))?;
        // Written aside and renamed, so an interrupted download cannot leave a
        // half-file that looks complete on the next start.
        let tmp = dir.join(format!("{name}.part"));
        let mut file = std::fs::File::create(&tmp)?;
        std::io::copy(&mut resp.body_mut().as_reader(), &mut file)
            .with_context(|| format!("writing {name}"))?;
        let target = if name == "model.safetensors" {
            dir.join("model.f32.safetensors")
        } else {
            dir.join(name)
        };
        std::fs::rename(&tmp, &target)?;
    }

    let f32_path = dir.join("model.f32.safetensors");
    let tensors = candle_core::safetensors::load(&f32_path, &Device::Cpu)?;
    let halved: std::collections::HashMap<String, Tensor> = tensors
        .into_iter()
        .filter(|(_, t)| t.dtype() == DType::F32)
        .map(|(k, t)| t.to_dtype(DType::F16).map(|t| (k, t)))
        .collect::<candle_core::Result<_>>()?;
    let tmp = dir.join("model.safetensors.part");
    candle_core::safetensors::save(&halved, &tmp)?;
    std::fs::rename(&tmp, dir.join("model.safetensors"))?;
    std::fs::remove_file(&f32_path)?;
    // And the tokenizer's compact form, for the same reason as the f16 weights:
    // what is loaded every day should be the small thing.
    crate::spm::convert(dir)?;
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
    /// suite must not depend on a 235 MB download or on being online.
    /// `cargo test -- --ignored` after `noesis setup --local-embeddings`.
    #[test]
    #[ignore]
    fn ranks_a_paraphrase_above_an_unrelated_memory() {
        let home = crate::config::Config::load().home;
        let mut e = Engine::new(&model_dir(&home)).expect("model not downloaded yet");

        let notes: Vec<String> = [
            "Caroline is originally from Sweden",
            "the team stands up at 10:15 in Berlin time",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let v = e.embed(PASSAGE_PREFIX, &notes).unwrap();
        let q = e
            .embed(QUERY_PREFIX, &["where did Caroline move from?".to_string()])
            .unwrap()
            .remove(0);
        let dot = |a: &[f32], b: &[f32]| a.iter().zip(b).map(|(x, y)| x * y).sum::<f32>();
        let (sweden, standup) = (dot(&q, &v[0]), dot(&q, &v[1]));

        // The pair a bag-of-words table could not see.
        assert!(
            sweden > standup,
            "Sweden {sweden:.3} should beat the standup {standup:.3}"
        );
        assert!(sweden > FLOOR, "and clear the floor: {sweden:.3}");
        assert_eq!(v[0].len(), crate::llm::EMBED_DIMS);
    }
}
