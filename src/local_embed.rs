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
//! The cost is real: a 471 MB download kept as 235 MB, ~140 MB resident
//! while loaded, ten to thirty milliseconds a query. It is paid by default
//! where nothing else can make vectors — `install` says so in one line and
//! names the opt-out — because recall by meaning is most of what this
//! product is for, and a feature behind a command nobody runs is not one.
//! The daemon owns the download (see `LocalModel`): one writer for the
//! model directory, in the background, resumed after a restart.
//!
//! The model runs in a child process — the same binary, `delias embed-worker`
//! — started on the first query and ended after ten idle minutes. Not for
//! isolation's sake, though it gives that too: because dropping the model
//! inside the daemon gave back 4 MB of 150. The system allocator keeps freed
//! weights in its own cache and would not return them on request; the
//! operating system takes back everything a process had when it exits, on
//! every platform. So the daemon stays at 12 MB whether local embeddings are
//! on or not, and the price is a pipe: about a millisecond a call.

use crate::bert::{BertModel, VocabTable};
use crate::llm::AnyEmbedder;
use crate::store::Store;
use anyhow::{Context, Result};
use candle_core::{DType, Device, Tensor};
use candle_nn::VarBuilder;
use candle_transformers::models::bert::Config;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

const MODEL: &str = "intfloat/multilingual-e5-small";

/// The table actually in use: the default, or one named in the environment
/// to measure an alternative against it. Not a setting — a changed model
/// invalidates every stored vector, and that is a decision, not a knob.
fn model() -> String {
    std::env::var("DELIAS_LOCAL_EMBED_MODEL").unwrap_or_else(|_| MODEL.to_string())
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
/// (a test binary is not `delias`).
fn worker_exe() -> Result<PathBuf> {
    match std::env::var_os("DELIAS_WORKER_EXE") {
        Some(p) => Ok(PathBuf::from(p)),
        None => Ok(std::env::current_exe()?),
    }
}

impl LocalEmbedder {
    /// Prepare the embedder from the model on disk. Downloading is
    /// `LocalModel`'s job, so a model that is not here is an error.
    ///
    /// Does not start the worker: that happens on first use, so a daemon that
    /// never searches never pays for it.
    pub fn load(home: &Path) -> Result<Self> {
        let dir = model_dir(home);
        if !dir.join("model.safetensors").exists() {
            anyhow::bail!("the local embedding model is not downloaded");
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

    /// Is the model already on disk?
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
/// the daemon closes the pipe. `delias embed-worker <model dir>`.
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
        let hidden = l.model.forward(&ids, &types, &mask)?;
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
/// 250,000-word vocabulary table. They are converted to f16 once, and the
/// f32 file is removed: 235 MB on disk for the same vectors. The conversion
/// holds the whole model in memory, so it runs in the worker's process, not
/// the daemon's, for the reason the worker exists at all.
fn download(dir: &Path, base: &str, stop: &AtomicBool) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(std::time::Duration::from_secs(1800)))
        .build()
        .into();

    for name in ["config.json", "tokenizer.json", "model.safetensors"] {
        let url = format!("{base}/{}/resolve/main/{name}", model());
        tracing::info!("downloading {name} for local embeddings");
        let mut resp = agent
            .get(&url)
            .call()
            .with_context(|| format!("downloading {url}"))?;
        // Written aside and renamed, so an interrupted download cannot leave a
        // half-file that looks complete on the next start.
        let tmp = dir.join(format!("{name}.part"));
        let mut file = std::fs::File::create(&tmp)?;
        let mut body = Stoppable {
            inner: resp.body_mut().as_reader(),
            stop,
        };
        std::io::copy(&mut body, &mut file).with_context(|| format!("writing {name}"))?;
        let target = if name == "model.safetensors" {
            dir.join("model.f32.safetensors")
        } else {
            dir.join(name)
        };
        std::fs::rename(&tmp, &target)?;
    }

    let exe = worker_exe()?;
    let status = std::process::Command::new(&exe)
        .args(["embed-worker", "--halve"])
        .arg(dir)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        // The daemon's own stderr, which is its log file.
        .stderr(std::process::Stdio::inherit())
        .status()
        .with_context(|| format!("starting {} embed-worker --halve", exe.display()))?;
    anyhow::ensure!(status.success(), "converting the model failed ({status})");
    Ok(())
}

/// `delias embed-worker --halve <model dir>`: the f32 weights to f16, and
/// the tokenizer to its compact form, in a process that ends afterwards.
pub fn halve(dir: &Path) -> Result<()> {
    let f32_path = dir.join("model.f32.safetensors");
    let tensors = candle_core::safetensors::load(&f32_path, &Device::Cpu)?;
    let halved: std::collections::HashMap<String, Tensor> = tensors
        .into_iter()
        .filter(|(_, t)| t.dtype() == DType::F32)
        .map(|(k, t)| t.to_dtype(DType::F16).map(|t| (k, t)))
        .collect::<candle_core::Result<_>>()?;
    // Not the download's own `.part` name: a conversion orphaned by a daemon
    // restart must not share a file with the download that restart begins.
    let tmp = dir.join("model.f16.part");
    candle_core::safetensors::save(&halved, &tmp)?;
    std::fs::rename(&tmp, dir.join("model.safetensors"))?;
    std::fs::remove_file(&f32_path)?;
    // And the tokenizer's compact form, for the same reason as the f16 weights:
    // what is loaded every day should be the small thing.
    crate::spm::convert(dir)?;
    Ok(())
}

/// A download body that gives up as soon as the user turns the model off,
/// rather than finishing 471 MB that is about to be deleted.
struct Stoppable<'a, R> {
    inner: R,
    stop: &'a AtomicBool,
}

impl<R: std::io::Read> std::io::Read for Stoppable<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.stop.load(Ordering::SeqCst) {
            return Err(std::io::Error::other("turned off"));
        }
        self.inner.read(buf)
    }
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

/// Where the user stands on the local model, in the store's meta table:
/// absent until `install` (or `setup`) has decided, then "on" or "off".
///
/// Absent is not "on": a daemon never downloads anything nobody decided
/// on — which is also what keeps a test suite or an old store offline.
pub const META_KEY: &str = "local_embeddings";

/// What `/api/status` reports as `local_embeddings`.
#[derive(Debug, Clone, PartialEq)]
pub enum Status {
    /// The provider makes vectors itself.
    NotNeeded,
    /// Nobody has decided yet.
    Unset,
    Off,
    Downloading,
    Ready,
    Failed(String),
}

impl std::fmt::Display for Status {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotNeeded => f.write_str("not_needed"),
            Self::Unset => f.write_str("unset"),
            Self::Off => f.write_str("off"),
            Self::Downloading => f.write_str("downloading"),
            Self::Ready => f.write_str("ready"),
            Self::Failed(reason) => write!(f, "failed: {reason}"),
        }
    }
}

/// What turning the model off did.
pub enum Off {
    /// The model was not in use; its files are gone (this many bytes).
    Removed(u64),
    /// A download was running; it stops and removes what it wrote.
    Stopping,
    /// This daemon has the model loaded: restart it, then ask again.
    RestartFirst,
}

enum Job {
    Idle,
    /// `again`: turned back on after `stop` was set, before the thread saw
    /// it. The thread removes what it wrote and starts over, so the files
    /// never mix a stopped download with a new one.
    Running {
        stop: Arc<AtomicBool>,
        again: bool,
    },
    Failed(String),
}

/// The daemon's half of local embeddings: the embedder search and the
/// vectorising loop share, and the one download allowed to fill it.
pub struct LocalModel {
    home: PathBuf,
    /// Where models are fetched from; `None` when `DELIAS_MODEL_URL` is set
    /// empty, which is how tests and offline machines say "never".
    base: Option<String>,
    pub embedder: Arc<OnceLock<AnyEmbedder>>,
    job: Mutex<Job>,
}

const DEFAULT_MODEL_URL: &str = "https://huggingface.co";

impl LocalModel {
    /// `resolved` is whatever could make vectors at startup.
    pub fn new(home: &Path, resolved: Option<AnyEmbedder>) -> Arc<Self> {
        let base = std::env::var("DELIAS_MODEL_URL")
            .unwrap_or_else(|_| DEFAULT_MODEL_URL.to_string())
            .trim()
            .trim_end_matches('/')
            .to_string();
        Self::with_base(home, resolved, Some(base).filter(|b| !b.is_empty()))
    }

    fn with_base(home: &Path, resolved: Option<AnyEmbedder>, base: Option<String>) -> Arc<Self> {
        let embedder = OnceLock::new();
        if let Some(e) = resolved {
            let _ = embedder.set(e);
        }
        Arc::new(Self {
            home: home.to_path_buf(),
            base,
            embedder: Arc::new(embedder),
            job: Mutex::new(Job::Idle),
        })
    }

    /// At startup: pick up a download a restart interrupted. A model already
    /// on disk from before there was a switch counts as a yes, so nobody is
    /// offered a download of what they have.
    pub fn resume(self: &Arc<Self>, store: &Store) {
        match store.meta_get(META_KEY).ok().flatten().as_deref() {
            Some("on") => self.fetch(),
            None if matches!(self.embedder.get(), Some(AnyEmbedder::Local(_))) => {
                if let Err(e) = store.meta_set(META_KEY, "on") {
                    tracing::warn!("could not record local embeddings as on: {e}");
                }
            }
            _ => {}
        }
    }

    pub fn status(&self, store: &Store) -> Status {
        if matches!(self.embedder.get(), Some(AnyEmbedder::Api(_))) {
            return Status::NotNeeded;
        }
        let meta = store.meta_get(META_KEY).ok().flatten();
        if meta.as_deref() == Some("off") {
            return Status::Off;
        }
        if self.embedder.get().is_some() {
            return Status::Ready;
        }
        match &*self.job.lock().unwrap() {
            Job::Running { .. } => Status::Downloading,
            Job::Failed(reason) => Status::Failed(reason.clone()),
            Job::Idle if meta.is_none() => Status::Unset,
            // On, in the moment before the download starts.
            Job::Idle => Status::Downloading,
        }
    }

    pub fn turn_on(self: &Arc<Self>, store: &Store) -> rusqlite::Result<Status> {
        store.meta_set(META_KEY, "on")?;
        self.fetch();
        Ok(self.status(store))
    }

    pub fn turn_off(&self, store: &Store) -> rusqlite::Result<Off> {
        store.meta_set(META_KEY, "off")?;
        // Under the job's lock, which is where the download thread sets the
        // embedder: checked before it, a model loaded in between would have
        // its files deleted from under it.
        let mut job = self.job.lock().unwrap();
        if matches!(self.embedder.get(), Some(AnyEmbedder::Local(_))) {
            return Ok(Off::RestartFirst);
        }
        if let Job::Running { stop, again } = &mut *job {
            stop.store(true, Ordering::SeqCst);
            *again = false;
            return Ok(Off::Stopping);
        }
        *job = Job::Idle;
        Ok(Off::Removed(remove_model(&self.home).unwrap_or_else(|e| {
            tracing::warn!("could not remove the local embedding model: {e}");
            0
        })))
    }

    /// Download (unless already here) and load, in the background; at most
    /// one at a time, and never once something can make vectors.
    fn fetch(self: &Arc<Self>) {
        if self.embedder.get().is_some() {
            return;
        }
        let stop = Arc::new(AtomicBool::new(false));
        {
            let mut job = self.job.lock().unwrap();
            if let Job::Running { stop, again } = &mut *job {
                // Turned off and on again before the thread noticed: left
                // alone it would delete the files and go idle with the
                // switch on, and nothing would ever fetch them.
                if stop.load(Ordering::SeqCst) {
                    *again = true;
                }
                return;
            }
            *job = Job::Running {
                stop: stop.clone(),
                again: false,
            };
        }
        let me = self.clone();
        std::thread::spawn(move || {
            loop {
                let result = me.download_and_load(&stop);
                // Under the job's lock, so a `turn_off` either lands before this
                // looks (and the files go) or after (and finds the model loaded).
                let mut job = me.job.lock().unwrap();
                *job = if stop.load(Ordering::SeqCst) {
                    remove_model(&me.home).ok();
                    if let Job::Running {
                        again: again @ true,
                        ..
                    } = &mut *job
                    {
                        *again = false;
                        stop.store(false, Ordering::SeqCst);
                        continue;
                    }
                    Job::Idle
                } else {
                    match result {
                        Ok(local) => {
                            tracing::info!("local embeddings ready");
                            let _ = me.embedder.set(AnyEmbedder::Local(Box::new(local)));
                            Job::Idle
                        }
                        Err(e) => {
                            tracing::warn!("local embeddings failed: {e:#}");
                            Job::Failed(format!("{e:#}"))
                        }
                    }
                };
                return;
            }
        });
    }

    fn download_and_load(&self, stop: &AtomicBool) -> Result<LocalEmbedder> {
        if !LocalEmbedder::is_present(&self.home) {
            let base = self
                .base
                .as_deref()
                .context("downloads disabled (DELIAS_MODEL_URL is empty)")?;
            download(&model_dir(&self.home), base, stop)?;
        }
        LocalEmbedder::load(&self.home)
    }
}

/// Delete the model directory; how many bytes it held.
fn remove_model(home: &Path) -> std::io::Result<u64> {
    let dir = model_dir(home);
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Ok(0);
    };
    let bytes = entries
        .flatten()
        .filter_map(|e| e.metadata().ok())
        .map(|m| m.len())
        .sum();
    std::fs::remove_dir_all(&dir)?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DISABLED: &str = "downloads disabled (DELIAS_MODEL_URL is empty)";

    fn fixture() -> (PathBuf, Store) {
        let home = crate::store::scratch("delias-local");
        let store = Store::open(&home.join("t.db")).unwrap();
        (home, store)
    }

    /// Files that pass for a downloaded model: enough for `load`, which
    /// starts no worker.
    fn fake_model(home: &Path) {
        let dir = model_dir(home);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("model.safetensors"), "weights").unwrap();
        std::fs::write(dir.join("pieces.tsv"), "pieces").unwrap();
    }

    /// The status once a background download has had time to end.
    fn settled(m: &LocalModel, store: &Store) -> Status {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let s = m.status(store);
            if s != Status::Downloading || std::time::Instant::now() > deadline {
                return s;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    #[test]
    fn an_undecided_store_never_downloads() {
        let (home, store) = fixture();
        let m = LocalModel::with_base(&home, None, None);
        m.resume(&store);
        assert_eq!(m.status(&store), Status::Unset);
    }

    #[test]
    fn a_model_already_on_disk_counts_as_a_yes() {
        let (home, store) = fixture();
        fake_model(&home);
        let local = crate::llm::Compute::None.any_embedder(&home, true);
        let m = LocalModel::with_base(&home, local, None);
        m.resume(&store);
        assert_eq!(store.meta_get(META_KEY).unwrap().as_deref(), Some("on"));
        assert_eq!(m.status(&store), Status::Ready);
    }

    #[test]
    fn turned_on_with_downloads_disabled_it_fails_and_says_why() {
        let (home, store) = fixture();
        let m = LocalModel::with_base(&home, None, None);
        m.turn_on(&store).unwrap();
        let s = settled(&m, &store);
        assert_eq!(s, Status::Failed(DISABLED.into()));
        assert_eq!(s.to_string(), format!("failed: {DISABLED}"));
    }

    #[test]
    fn a_store_left_on_resumes_the_download_at_startup() {
        let (home, store) = fixture();
        store.meta_set(META_KEY, "on").unwrap();
        let m = LocalModel::with_base(&home, None, None);
        m.resume(&store);
        assert_eq!(settled(&m, &store), Status::Failed(DISABLED.into()));
    }

    /// Off then on again while the download is still out: the thread must
    /// not settle into "on, idle, nothing fetching", which reads as
    /// downloading for ever.
    #[test]
    fn turned_off_and_on_again_mid_download_it_starts_over() {
        let (home, store) = fixture();
        // Holds the first connection until told, so the download is
        // demonstrably in flight when the switch flips; refuses the rest.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (release, held) = std::sync::mpsc::channel::<()>();
        std::thread::spawn(move || {
            let first = listener.accept();
            let _ = held.recv();
            drop(first);
            for stream in listener.incoming() {
                drop(stream);
            }
        });
        let m = LocalModel::with_base(&home, None, Some(base));
        m.turn_on(&store).unwrap();
        assert!(matches!(m.turn_off(&store).unwrap(), Off::Stopping));
        m.turn_on(&store).unwrap();
        release.send(()).unwrap();
        let s = settled(&m, &store);
        assert!(
            matches!(&s, Status::Failed(reason) if reason.contains("downloading")),
            "expected a fresh attempt that fails, got {s}"
        );
    }

    /// Off at the moment the download finishes: the model the thread is
    /// loading must not have its files deleted from under it.
    #[test]
    fn turned_off_as_the_download_finishes_the_model_keeps_its_files() {
        let (home, store) = fixture();
        fake_model(&home);
        let m = LocalModel::with_base(&home, None, None);
        // The download thread at its last step: holding the job's lock,
        // about to hand over the embedder.
        let job = m.job.lock().unwrap();
        let off = {
            let m = m.clone();
            std::thread::spawn(move || matches!(m.turn_off(&store).unwrap(), Off::RestartFirst))
        };
        std::thread::sleep(std::time::Duration::from_millis(200));
        let loaded = LocalEmbedder::load(&home).unwrap();
        let _ = m.embedder.set(AnyEmbedder::Local(Box::new(loaded)));
        drop(job);
        assert!(
            off.join().unwrap(),
            "turned off a loaded model without a restart"
        );
        assert!(LocalEmbedder::is_present(&home), "deleted a loaded model");
    }

    #[test]
    fn a_provider_with_embeddings_needs_nothing_downloaded() {
        let (home, store) = fixture();
        let api = crate::llm::Compute::OpenAiCompatible {
            label: "openai".into(),
            base_url: "http://127.0.0.1:9".into(),
            key: String::new(),
            model: "m".into(),
        }
        .any_embedder(&home, true);
        assert!(matches!(api, Some(AnyEmbedder::Api(_))));
        let m = LocalModel::with_base(&home, api, None);
        assert_eq!(m.turn_on(&store).unwrap(), Status::NotNeeded);
        assert!(
            matches!(*m.job.lock().unwrap(), Job::Idle),
            "started a download"
        );
    }

    #[test]
    fn turned_off_the_model_is_removed_and_never_loaded() {
        let (home, store) = fixture();
        let none = crate::llm::Compute::None;
        fake_model(&home);
        assert!(matches!(
            none.any_embedder(&home, true),
            Some(AnyEmbedder::Local(_))
        ));

        // Loaded in this daemon: it has to restart before the files go.
        let loaded = LocalModel::with_base(&home, none.any_embedder(&home, true), None);
        assert_eq!(loaded.status(&store), Status::Ready);
        assert!(matches!(
            loaded.turn_off(&store).unwrap(),
            Off::RestartFirst
        ));
        assert!(LocalEmbedder::is_present(&home));

        // After the restart, off keeps it out even while it is on disk...
        assert!(none.any_embedder(&home, false).is_none());
        // ...and asking again deletes it.
        let fresh = LocalModel::with_base(&home, None, None);
        match fresh.turn_off(&store).unwrap() {
            Off::Removed(bytes) => assert!(bytes > 0),
            _ => panic!("expected the files removed"),
        }
        assert!(!model_dir(&home).exists());
        assert_eq!(fresh.status(&store), Status::Off);
    }

    /// Needs the model on disk, so it is not part of the normal run: this
    /// suite must not depend on a 235 MB download or on being online.
    /// `cargo test -- --ignored` once the model is downloaded.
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

    /// Proof that a change to the model code computes the same vectors: a
    /// fixed corpus (scripts, lengths past the token limit, near-empty texts,
    /// both prefixes) embedded and written to `DELIAS_PARITY_OUT`, then
    /// compared with an earlier run's file in `DELIAS_PARITY_BASE`.
    /// `DELIAS_PARITY_MODEL=<model dir> DELIAS_PARITY_OUT=new.bin
    /// [DELIAS_PARITY_BASE=old.bin] cargo test --release --lib parity -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn parity_of_vectors_across_a_fixed_corpus() {
        let var = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("{name} not set"));
        let mut e = Engine::new(Path::new(&var("DELIAS_PARITY_MODEL"))).unwrap();
        let sentences = [
            "Caroline is originally from Sweden",
            "where did Caroline move from four years ago?",
            "the team stands up at 10:15 in Berlin time",
            "deploys go through GitHub Actions — budget $70K by 2024-05-01",
            "MSRV is 1.92; candle stays on 0.9.2 because 0.10 needs nightly on arm64",
            "Мелани ходила в поход с детьми за несколько недель до 13 сентября 2023 года.",
            "Пользователь пишет по-русски, а код и коммиты — на английском.",
            "日本語のテキストと中文混合，还有emoji 🎨🏕️ and café naïve résumé",
            "数据库存储在本地，不会发送到任何服务器。",
            "한국어 문장도 섞여 있습니다",
            "  leading and   multiple    spaces ",
            "tabs\tand\nnewlines are whitespace too",
            "Ünïcödé wïth cömbining marks: e\u{301} vs \u{e9}",
            "fn main() { println!(\"hello\"); }",
            "SELECT id FROM memories WHERE scope IS NULL;",
            "<s> literal </s> in text",
            "supercalifragilisticexpialidocious antidisestablishmentarianism",
            "a",
            "",
            " ",
            ".",
            "\n",
            "🎉",
            "1234567890",
        ];
        let words = [
            "memory",
            "daemon",
            "search",
            "vector",
            "память",
            "поиск",
            "记忆",
            "검색",
            "rust",
            "token",
            "the",
            "and",
            "decided",
            "решили",
            "because",
        ];
        let mut corpus: Vec<String> = sentences.iter().map(|s| s.to_string()).collect();
        for i in 0..170 {
            let n = 1 + (i * 7) % 40;
            let text: Vec<&str> = (0..n)
                .map(|k| words[(i * 13 + k * 5) % words.len()])
                .collect();
            corpus.push(text.join(" "));
        }
        for i in 0..12 {
            // Past MAX_TOKENS, so truncation is exercised too.
            corpus.push(sentences[i % 12].repeat(10 + i * 15));
        }
        assert!(corpus.len() >= 200);

        let mut out = Vec::new();
        for prefix in [QUERY_PREFIX, PASSAGE_PREFIX] {
            for v in e.embed(prefix, &corpus).unwrap() {
                assert_eq!(v.len(), crate::llm::EMBED_DIMS);
                out.extend(v);
            }
        }
        let bytes: Vec<u8> = out.iter().flat_map(|x| x.to_le_bytes()).collect();
        std::fs::write(var("DELIAS_PARITY_OUT"), &bytes).unwrap();
        eprintln!("{} vectors written", out.len() / crate::llm::EMBED_DIMS);

        if let Ok(base) = std::env::var("DELIAS_PARITY_BASE") {
            let base: Vec<f32> = std::fs::read(base)
                .unwrap()
                .chunks_exact(4)
                .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
                .collect();
            assert_eq!(base.len(), out.len(), "a different number of vectors");
            let worst = base
                .iter()
                .zip(&out)
                .map(|(a, b)| (a - b).abs())
                .fold(0f32, f32::max);
            eprintln!("max abs difference {worst:e}");
            assert!(worst <= 1e-6, "vectors moved by {worst:e}");
        }
    }
}
