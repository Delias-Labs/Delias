//! Passive capture: follow the agents' transcript files — Claude Code's and
//! Codex's — and queue what is worth extracting.
//!
//! This is the deterministic floor of the product — it needs no cooperation
//! from the model and cannot be turned off by a vendor. Its one hard rule is
//! that a byte, once written by the agent, is eventually read exactly once:
//! the cursor never lands mid-line, never goes backwards silently, and a daemon
//! that was down catches up on the next start.

use crate::store::{Cursor, Store};
use crate::transcript::{Entry, parse_chunk};
use std::collections::HashSet;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Quiet period after a write before the file is read, so a burst of appends
/// becomes one pass.
const DEBOUNCE: Duration = Duration::from_secs(2);
/// Enqueue once a session has this much salient text waiting.
const BATCH_CHARS: usize = 24_000;
/// A session that has been silent this long is flushed even if small.
const IDLE_FLUSH: i64 = 300;
/// How often quiet transcripts are checked for bytes nobody has read.
///
/// Event-driven capture is the norm, and this is the net under it. It walks
/// the files, not the cursors — which is the difference that matters: a
/// short session never fills a batch, so it never gets a cursor, and a net
/// made of cursors never saw it. With no SessionEnd hook to flush it (another
/// agent, a hook not installed, a killed process) such a session was simply
/// never remembered. Filesystem events are lossy too — FSEvents coalesces and
/// drops them under load, inotify overflows — and a transcript whose events
/// were lost is caught here the same way, once it goes quiet. One stat per
/// transcript a minute; only files with unread bytes are opened.
const IDLE_TICK: Duration = Duration::from_secs(60);
/// How long to wait before starting a watcher that failed.
const WATCH_RETRY: Duration = Duration::from_secs(30);

/// Whether transcripts that existed before Noesis did should be read.
///
/// Not a default we get to pick silently. A fresh install finds months of past
/// conversations sitting on disk, and distilling them means sending a slice of
/// them to whichever model is connected — so it is asked, once, and remembered
/// here.
pub const HISTORY_KEY: &str = "history";
pub const CAPTURE_KEY: &str = "capture";
pub const HISTORY_DISTIL: &str = "distil";

pub fn history_allowed(store: &Store) -> bool {
    store
        .meta_get(HISTORY_KEY)
        .ok()
        .flatten()
        .is_some_and(|v| v == HISTORY_DISTIL)
}

pub fn capture_paused(store: &Store) -> bool {
    store
        .meta_get(CAPTURE_KEY)
        .ok()
        .flatten()
        .is_some_and(|v| v == "paused")
}

/// Was this transcript already on disk before Noesis was installed?
///
/// The distinction matters: skipping a file because it is history is right,
/// skipping the opening messages of a session happening right now is data loss.
/// When the filesystem cannot say when a file was created, the answer is yes —
/// erring toward not reading is the only safe direction here.
fn predates_install(store: &Store, meta: &std::fs::Metadata) -> bool {
    let Ok(Ok(created)) = meta
        .created()
        .map(|t| t.duration_since(std::time::UNIX_EPOCH))
    else {
        return true;
    };
    let cutoff = store
        .meta_get("history_at")
        .ok()
        .flatten()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0);
    // Strictly older: a file created in the same second as the store was made
    // at install time, which makes it current work rather than history.
    created.as_secs() < cutoff
}

/// What a fresh install would be looking at: how many past sessions, and how
/// many bytes. Metadata only — nothing is read or parsed.
pub fn history_size() -> (usize, u64) {
    let files = transcripts(&sources());
    let bytes = files
        .iter()
        .filter_map(|p| std::fs::metadata(p).ok())
        .map(|m| m.len())
        .sum();
    (files.len(), bytes)
}

pub fn projects_dir() -> PathBuf {
    dirs::home_dir()
        .expect("no home directory")
        .join(".claude/projects")
}

/// Where Codex keeps its rollouts, one file per session under `YYYY/MM/DD/`.
pub fn codex_sessions_dir() -> PathBuf {
    crate::config::Config::codex_home().join("sessions")
}

/// Every directory transcripts are followed in, with how deep below it a
/// transcript sits. The depth is exact on purpose: Claude Code keeps its
/// subagents' own transcripts two levels further down, and those are process
/// the user never saw.
pub fn sources() -> Vec<(PathBuf, usize)> {
    vec![(projects_dir(), 2), (codex_sessions_dir(), 4)]
}

/// Whether a path handed in from outside — a hook's stdin, a stored job — is
/// inside a directory Noesis follows. Both sides are resolved first: on macOS
/// /var is a symlink to /private/var, and comparing a resolved path with a raw
/// root rejects perfectly legitimate transcripts.
pub fn is_followed(path: &Path) -> bool {
    let path = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    sources().iter().any(|(root, _)| {
        let root = root.canonicalize().unwrap_or_else(|_| root.clone());
        path.starts_with(root)
    })
}

/// What a Codex rollout says about itself in its first line.
struct CodexSession {
    id: String,
    cwd: Option<String>,
    /// A thread a Codex agent spawned: like Claude Code's sidechains, process
    /// rather than conversation.
    subagent: bool,
}

/// The header of a Codex rollout, or `None` for any other transcript.
///
/// A rollout's lines carry neither the session nor the working directory, so
/// a stretch read from the middle of the file cannot say which project it
/// belongs to. The first line says, for the whole file.
fn codex_session(path: &Path) -> Option<CodexSession> {
    use std::io::BufRead;
    let mut first = String::new();
    std::io::BufReader::new(std::fs::File::open(path).ok()?)
        .read_line(&mut first)
        .ok()?;
    let v: serde_json::Value = serde_json::from_str(&first).ok()?;
    if v.get("type")?.as_str()? != "session_meta" {
        return None;
    }
    let p = v.get("payload")?;
    Some(CodexSession {
        id: p.get("id")?.as_str()?.to_string(),
        cwd: p.get("cwd").and_then(|c| c.as_str()).map(str::to_string),
        subagent: p.get("source").is_some_and(|s| s.get("subagent").is_some()),
    })
}

/// How many leading bytes of a rollout are sessions Codex imported from
/// another agent.
///
/// Those turns were captured where they happened; reading them again here
/// would remember one conversation twice. They open the file, and each of
/// their lines is marked by its turn id, so everything up to the last marked
/// line is skipped. What the user says after continuing such a session in
/// Codex is new, and is read.
fn imported_prefix(buf: &[u8]) -> usize {
    const MARK: &str = r#""turn_id":"external-import-turn-"#;
    let (mut pos, mut end) = (0, 0);
    for line in buf.split_inclusive(|b| *b == b'\n') {
        pos += line.len();
        if line.ends_with(b"\n") && String::from_utf8_lossy(line).contains(MARK) {
            end = pos;
        }
    }
    end
}

/// Read everything new in one transcript and queue it for extraction.
///
/// `force` flushes whatever is pending regardless of size — that is what the
/// PreCompact and SessionEnd hooks are for.
pub fn ingest_file(store: &Arc<Mutex<Store>>, path: &Path, force: bool) -> anyhow::Result<usize> {
    let meta = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(_) => return Ok(0), // vanished between event and read
    };
    let inode = file_id(&meta);
    let size = meta.len();
    let codex = codex_session(path);

    let prior = store.lock().unwrap().cursor(&path.to_string_lossy())?;
    if codex.as_ref().is_some_and(|c| c.subagent) {
        store.lock().unwrap().set_cursor(
            &path.to_string_lossy(),
            &Cursor {
                inode,
                offset: size,
                session_id: None,
            },
        )?;
        return Ok(0);
    }
    let mut start = prior.as_ref().map(|c| c.offset).unwrap_or(0);
    // Rotated or truncated: the old offset now points at unrelated bytes.
    if let Some(c) = &prior
        && (size < c.offset || (c.inode.is_some() && c.inode != inode))
    {
        tracing::info!(
            "transcript {} was replaced or truncated, re-reading",
            path.display()
        );
        start = 0;
    }
    // Paused: skip these bytes rather than defer them. Someone who pauses
    // capture for a sensitive session means "do not remember this", not
    // "remember it later", so the cursor moves past it and it is gone.
    if capture_paused(&store.lock().unwrap()) {
        store.lock().unwrap().set_cursor(
            &path.to_string_lossy(),
            &Cursor {
                inode,
                offset: size,
                session_id: prior.as_ref().and_then(|c| c.session_id.clone()),
            },
        )?;
        return Ok(0);
    }

    // A transcript we have never seen that also pre-dates the install. Its
    // contents are the user's history, not their current work, and reading
    // them is their call — so unless they said yes, follow it from the end.
    if prior.is_none() && size > 0 {
        let s = store.lock().unwrap();
        if predates_install(&s, &meta) && !history_allowed(&s) {
            s.set_cursor(
                &path.to_string_lossy(),
                &Cursor {
                    inode,
                    offset: size,
                    session_id: None,
                },
            )?;
            return Ok(0);
        }
    }

    if size == start && !force {
        return Ok(0);
    }

    let mut file = std::fs::File::open(path)?;
    file.seek(SeekFrom::Start(start))?;
    let mut buf = Vec::new();
    file.read_to_end(&mut buf)?;
    let path_str = path.to_string_lossy().to_string();

    if start == 0 && codex.is_some() {
        let skip = imported_prefix(&buf);
        if skip > 0 {
            buf.drain(..skip);
            start = skip as u64;
            // Recorded now, so a rollout that is nothing but an import is
            // not read in full again every time it is looked at.
            store.lock().unwrap().set_cursor(
                &path_str,
                &Cursor {
                    inode,
                    offset: start,
                    session_id: codex.as_ref().map(|c| c.id.clone()),
                },
            )?;
        }
    }

    let (consumed, mut entries) = parse_chunk(&buf);
    if consumed == 0 {
        return Ok(0);
    }
    if let Some(c) = &codex {
        for (_, e) in &mut entries {
            e.session_id = c.id.clone();
            e.cwd = c.cwd.clone();
        }
    }
    let agent = codex.as_ref().map(|_| "codex");

    let end = start + consumed as u64;
    let session = entries
        .iter()
        .map(|(_, e)| e.session_id.clone())
        .find(|s| !s.is_empty())
        .or_else(|| prior.as_ref().and_then(|c| c.session_id.clone()));

    let store = store.lock().unwrap();

    // Nothing salient in this stretch: still advance the cursor, or we would
    // re-read the same tool traffic forever.
    if entries.is_empty() {
        store.set_cursor(
            &path_str,
            &Cursor {
                inode,
                offset: end,
                session_id: session,
            },
        )?;
        return Ok(0);
    }

    // Cut into batches on line boundaries. A first run over a months-old
    // transcript would otherwise produce one job holding a megabyte of text —
    // far past what a single extraction call can take.
    let mut cursor_at = start;
    let mut batch_from = 0usize;
    let mut chars = 0usize;
    let mut queued = 0usize;

    for (i, (line_end, entry)) in entries.iter().enumerate() {
        chars += entry.text.chars().count();
        if chars < BATCH_CHARS {
            continue;
        }
        let batch_end = start + *line_end as u64;
        let batch: Vec<&Entry> = entries[batch_from..=i].iter().map(|(_, e)| e).collect();
        store.enqueue(
            "extract",
            &job_payload(
                &path_str, &session, agent, cursor_at, batch_end, &batch, force,
            ),
        )?;
        queued += batch.len();
        cursor_at = batch_end;
        batch_from = i + 1;
        chars = 0;
    }

    let leftover: Vec<&Entry> = entries[batch_from..].iter().map(|(_, e)| e).collect();
    if !leftover.is_empty() {
        if force {
            // A hook fired: flush what is there regardless of size.
            store.enqueue(
                "extract",
                &job_payload(&path_str, &session, agent, cursor_at, end, &leftover, true),
            )?;
            queued += leftover.len();
            cursor_at = end;
        }
        // Otherwise the cursor stays before the leftover, which is re-read —
        // larger — next time. The transcript file is the buffer.
    } else {
        // Everything salient was queued; skip past the trailing tool noise.
        cursor_at = end;
    }

    if cursor_at > start {
        store.set_cursor(
            &path_str,
            &Cursor {
                inode,
                offset: cursor_at,
                session_id: session,
            },
        )?;
    }
    Ok(queued)
}

fn job_payload(
    path: &str,
    session: &Option<String>,
    agent: Option<&str>,
    start: u64,
    end: u64,
    entries: &[&Entry],
    forced: bool,
) -> serde_json::Value {
    serde_json::json!({
        "path": path,
        "session_id": session,
        // Which agent's session this was; absent means Claude Code.
        "agent": agent,
        // The byte range is the contract: the extraction job re-reads it rather
        // than trusting text carried through the queue.
        "start": start,
        "end": end,
        "entries": entries.len(),
        "chars": entries.iter().map(|e| e.text.chars().count()).sum::<usize>(),
        // Resolved rather than taken raw: a worktree and its repository are
        // one project, and storing them apart splits what the agent knows.
        "project": entries
            .iter()
            .find_map(|e| e.cwd.clone())
            .map(|c| crate::project::resolve_str(&c)),
        "has_summary": entries.iter().any(|e| e.is_summary),
        "forced": forced,
    })
}

#[cfg(unix)]
fn file_id(meta: &std::fs::Metadata) -> Option<i64> {
    use std::os::unix::fs::MetadataExt;
    Some(meta.ino() as i64)
}

#[cfg(not(unix))]
fn file_id(_meta: &std::fs::Metadata) -> Option<i64> {
    None
}

/// Read every transcript that grew while the daemon was not running.
///
/// This is what makes the watcher a floor rather than a best effort: kill the
/// daemon for a week and nothing written in the meantime is lost.
pub fn reconcile(store: &Arc<Mutex<Store>>) -> anyhow::Result<usize> {
    let mut caught = 0;
    for path in transcripts(&sources()) {
        caught += ingest_file(store, &path, false)?;
    }
    if caught > 0 {
        tracing::info!("caught up on {caught} transcript entries missed while down");
    }
    Ok(caught)
}

/// Read past transcripts to the last byte.
///
/// Not the same call as `reconcile`: that one leaves a trailing part-batch
/// waiting for the session to say more, which is right for a live transcript
/// and wrong for a finished one — nobody is going to add to a conversation
/// from March, so waiting for a full batch means never distilling its tail.
pub fn distil_history(store: &Arc<Mutex<Store>>) -> anyhow::Result<usize> {
    let mut queued = 0;
    for path in transcripts(&sources()) {
        queued += ingest_file(store, &path, true)?;
    }
    Ok(queued)
}

/// Every transcript file exactly `depth` directories below each root.
fn transcripts(sources: &[(PathBuf, usize)]) -> Vec<PathBuf> {
    fn walk(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
        let Ok(items) = std::fs::read_dir(dir) else {
            return;
        };
        for item in items.flatten() {
            let p = item.path();
            if depth > 1 {
                walk(&p, depth - 1, out);
            } else if p.extension().is_some_and(|e| e == "jsonl") {
                out.push(p);
            }
        }
    }
    let mut out = Vec::new();
    for (root, depth) in sources {
        walk(root, *depth, &mut out);
    }
    out
}

/// Flush every transcript that has gone quiet with bytes still unread, so a
/// session that ended without its hook firing still reaches the queue.
fn flush_idle(store: &Arc<Mutex<Store>>, sources: &[(PathBuf, usize)]) -> anyhow::Result<usize> {
    let mut flushed = 0;
    for path in transcripts(sources) {
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        let quiet = meta
            .modified()
            .ok()
            .and_then(|m| m.elapsed().ok())
            .is_some_and(|age| age.as_secs() as i64 > IDLE_FLUSH);
        if !quiet {
            // Still being written: its events, or the next flush, will do.
            continue;
        }
        let read_to = store
            .lock()
            .unwrap()
            .cursor(&path.to_string_lossy())?
            .map_or(0, |c| c.offset);
        if meta.len() > read_to {
            flushed += ingest_file(store, &path, true)?;
        }
    }
    Ok(flushed)
}

/// Watch `~/.claude/projects` for the rest of the process's life.
///
/// Runs on its own blocking thread: `notify` delivers events through a plain
/// channel, and the work is filesystem plus SQLite, neither of which belongs on
/// an async executor.
pub fn spawn(store: Arc<Mutex<Store>>) {
    std::thread::spawn(move || {
        loop {
            // On start and after every failure: whatever was written while
            // nothing was watching is read before watching resumes.
            if let Err(e) = reconcile(&store) {
                tracing::warn!("reconciliation failed: {e}");
            }
            match watch_loop(&store) {
                Ok(()) => return,
                // A watcher that stops used to stay stopped, and capture with
                // it, until the daemon restarted. It comes back instead.
                Err(e) => {
                    tracing::error!("watcher stopped: {e}; starting it again in {WATCH_RETRY:?}");
                    std::thread::sleep(WATCH_RETRY);
                }
            }
        }
    });
}

/// The periodic work between events.
struct Chores {
    sources: Vec<(PathBuf, usize)>,
    last: std::time::Instant,
    every: Duration,
}

impl Chores {
    fn new(sources: Vec<(PathBuf, usize)>, every: Duration) -> Self {
        Self {
            sources,
            last: std::time::Instant::now(),
            every,
        }
    }

    fn run_due(&mut self, store: &Arc<Mutex<Store>>) {
        if self.last.elapsed() < self.every {
            return;
        }
        self.last = std::time::Instant::now();
        match flush_idle(store, &self.sources) {
            Ok(0) => {}
            Ok(n) => tracing::info!("flushed {n} entries from sessions that went quiet"),
            Err(e) => tracing::warn!("idle flush failed: {e}"),
        }
    }
}

fn watch_loop(store: &Arc<Mutex<Store>>) -> anyhow::Result<()> {
    use notify::{RecursiveMode, Watcher};

    std::fs::create_dir_all(projects_dir()).ok();
    let (tx, rx) = std::sync::mpsc::channel();
    let mut watcher = notify::recommended_watcher(move |res| {
        let _ = tx.send(res);
    })?;
    // Only directories that exist: Noesis does not create an agent's home
    // for an agent that is not installed.
    // Known limit: a Codex installed while the daemon runs is not watched until
    // restart; the idle flush still walks it, so its sessions arrive once quiet.
    for (root, _) in sources() {
        if root.is_dir() {
            watcher.watch(&root, RecursiveMode::Recursive)?;
            tracing::info!("watching {}", root.display());
        }
    }

    let mut chores = Chores::new(sources(), IDLE_TICK);
    loop {
        // Block until something happens, then keep draining until the writes
        // stop for DEBOUNCE — one pass per burst instead of one per append.
        let mut touched: HashSet<PathBuf> = HashSet::new();
        match rx.recv_timeout(IDLE_TICK) {
            Ok(Ok(event)) => collect(&mut touched, event),
            Ok(Err(e)) => tracing::warn!("watch error: {e}"),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
        }
        while let Ok(res) = rx.recv_timeout(DEBOUNCE) {
            match res {
                Ok(event) => collect(&mut touched, event),
                Err(e) => tracing::warn!("watch error: {e}"),
            }
        }

        for path in touched {
            if let Err(e) = ingest_file(store, &path, false) {
                // One unreadable transcript must never stop the watcher.
                tracing::warn!("ingest {} failed: {e}", path.display());
            }
        }

        chores.run_due(store);
    }
}

fn collect(touched: &mut HashSet<PathBuf>, event: notify::Event) {
    for p in event.paths {
        if p.extension().is_some_and(|e| e == "jsonl") {
            touched.insert(p);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::sync::atomic::{AtomicU32, Ordering};

    static N: AtomicU32 = AtomicU32::new(0);

    struct Fixture {
        store: Arc<Mutex<Store>>,
        path: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!(
                "noesis-watch-{}-{}",
                std::process::id(),
                N.fetch_add(1, Ordering::SeqCst)
            ));
            std::fs::create_dir_all(&dir).unwrap();
            let store = Arc::new(Mutex::new(Store::open(&dir.join("t.db")).unwrap()));
            Self {
                store,
                path: dir.join("session.jsonl"),
            }
        }

        /// A machine where months of transcripts already existed before
        /// Noesis was ever installed.
        fn with_prior_history() -> Self {
            let dir = std::env::temp_dir().join(format!(
                "noesis-watch-{}-{}",
                std::process::id(),
                N.fetch_add(1, Ordering::SeqCst)
            ));
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join("session.jsonl");
            std::fs::write(&path, "").unwrap();
            // The file has to be strictly older than the store, and the cutoff
            // is stored in whole seconds.
            std::thread::sleep(std::time::Duration::from_millis(1100));
            let store = Arc::new(Mutex::new(Store::open(&dir.join("t.db")).unwrap()));
            Self { store, path }
        }

        fn allow_history(&self) {
            let s = self.store.lock().unwrap();
            s.meta_set(HISTORY_KEY, HISTORY_DISTIL).unwrap();
            s.rewind_cursors().unwrap();
        }

        fn append(&self, text: &str) {
            let line = format!(
                r#"{{"type":"user","uuid":"u{}","sessionId":"s1","cwd":"/tmp/p","message":{{"role":"user","content":{}}}}}"#,
                N.fetch_add(1, Ordering::SeqCst),
                serde_json::to_string(text).unwrap()
            );
            let mut f = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.path)
                .unwrap();
            writeln!(f, "{line}").unwrap();
        }

        fn append_raw(&self, raw: &str) {
            let mut f = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.path)
                .unwrap();
            write!(f, "{raw}").unwrap();
        }

        fn ingest(&self, force: bool) -> usize {
            ingest_file(&self.store, &self.path, force).unwrap()
        }

        fn size(&self) -> u64 {
            std::fs::metadata(&self.path).unwrap().len()
        }

        fn cursor(&self) -> Option<Cursor> {
            self.store
                .lock()
                .unwrap()
                .cursor(&self.path.to_string_lossy())
                .unwrap()
        }

        fn queued(&self) -> Vec<serde_json::Value> {
            self.store
                .lock()
                .unwrap()
                .jobs(Some("queued"), 100)
                .unwrap()
                .into_iter()
                .map(|j| j.payload)
                .collect()
        }
    }

    #[test]
    fn forced_flush_queues_a_job_with_the_byte_range() {
        let f = Fixture::new();
        f.append("use pnpm, not npm");
        assert_eq!(f.ingest(true), 1);

        let jobs = f.queued();
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0]["start"], 0);
        assert_eq!(jobs[0]["end"], std::fs::metadata(&f.path).unwrap().len());
        assert_eq!(jobs[0]["session_id"], "s1");
        assert_eq!(jobs[0]["project"], "/tmp/p");
        assert_eq!(f.cursor().unwrap().offset, jobs[0]["end"].as_u64().unwrap());
    }

    #[test]
    fn small_batches_wait_instead_of_queueing() {
        let f = Fixture::new();
        f.append("a short thought");
        assert_eq!(f.ingest(false), 0, "below the batch threshold");
        assert!(f.queued().is_empty());
        // Cursor stays put: the file itself is the buffer, so nothing is lost.
        assert!(f.cursor().is_none());

        // Once forced, the whole stretch is queued from offset zero.
        f.ingest(true);
        assert_eq!(f.queued()[0]["start"], 0);
    }

    #[test]
    fn re_ingesting_an_unchanged_file_is_a_no_op() {
        let f = Fixture::new();
        f.append("remember this");
        f.ingest(true);
        let before = f.cursor().unwrap();

        assert_eq!(f.ingest(false), 0);
        assert_eq!(f.ingest(true), 0, "nothing new to read");
        assert_eq!(f.queued().len(), 1, "no duplicate job");
        assert_eq!(f.cursor().unwrap(), before);
    }

    #[test]
    fn appended_lines_resume_from_the_cursor() {
        let f = Fixture::new();
        f.append("first");
        f.ingest(true);
        let first_end = f.cursor().unwrap().offset;

        f.append("second");
        f.ingest(true);
        let jobs = f.queued();
        assert_eq!(jobs.len(), 2);
        assert_eq!(
            jobs[1]["start"].as_u64().unwrap(),
            first_end,
            "the second job starts where the first ended"
        );
    }

    #[test]
    fn a_partial_line_is_left_for_the_next_pass() {
        let f = Fixture::new();
        f.append("complete line");
        let complete = std::fs::metadata(&f.path).unwrap().len();
        f.append_raw(r#"{"type":"user","uuid":"u9","sessi"#);

        f.ingest(true);
        assert_eq!(
            f.cursor().unwrap().offset,
            complete,
            "cursor must never land inside a half-written line"
        );

        // The rest of the line arrives; it is then read whole.
        f.append_raw("onId\":\"s1\",\"message\":{\"role\":\"user\",\"content\":\"tail\"}}\n");
        f.ingest(true);
        let jobs = f.queued();
        assert_eq!(jobs[1]["start"].as_u64().unwrap(), complete);
        assert_eq!(jobs[1]["entries"], 1);
    }

    #[test]
    fn truncation_rewinds_to_the_start() {
        let f = Fixture::new();
        f.append("original content");
        f.ingest(true);
        assert!(f.cursor().unwrap().offset > 0);

        std::fs::write(&f.path, "").unwrap();
        f.append("replacement content");
        f.ingest(true);

        let jobs = f.queued();
        assert_eq!(
            jobs.last().unwrap()["start"],
            0,
            "a shrunken file is re-read whole"
        );
    }

    #[test]
    fn tool_noise_advances_the_cursor_without_a_job() {
        let f = Fixture::new();
        f.append_raw(
            "{\"type\":\"user\",\"uuid\":\"u\",\"sessionId\":\"s1\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"tool_result\",\"content\":\"noise\"}]}}\n",
        );
        assert_eq!(f.ingest(false), 0);
        assert!(f.queued().is_empty());
        assert!(
            f.cursor().unwrap().offset > 0,
            "noise must not be re-read forever"
        );
    }

    /// A months-old transcript read for the first time would otherwise become
    /// one job holding a megabyte of text — far past a single extraction call.
    #[test]
    fn a_long_backlog_is_cut_into_batches_on_line_boundaries() {
        let f = Fixture::new();
        let big = "x".repeat(1900); // just under the per-message truncation cap
        for _ in 0..40 {
            f.append(&big);
        }
        f.ingest(false); // not forced: only whole batches are queued

        let jobs = f.queued();
        assert!(
            jobs.len() >= 2,
            "expected several batches, got {}",
            jobs.len()
        );
        for j in &jobs {
            assert!(
                j["chars"].as_u64().unwrap() < BATCH_CHARS as u64 * 2,
                "batch too large: {}",
                j["chars"]
            );
        }
        // Ranges are contiguous and land on line boundaries.
        assert_eq!(jobs[0]["start"], 0);
        for pair in jobs.windows(2) {
            assert_eq!(
                pair[0]["end"], pair[1]["start"],
                "ranges must not gap or overlap"
            );
        }
        // The cursor sits at the last queued boundary; the remainder is re-read.
        assert_eq!(
            f.cursor().unwrap().offset,
            jobs.last().unwrap()["end"].as_u64().unwrap()
        );

        // Nothing is lost: forcing now queues exactly the leftover.
        f.ingest(true);
        let after = f.queued();
        assert_eq!(
            after.last().unwrap()["end"].as_u64().unwrap(),
            std::fs::metadata(&f.path).unwrap().len()
        );
    }

    #[test]
    fn a_missing_file_is_not_an_error() {
        let f = Fixture::new();
        assert_eq!(f.ingest(true), 0);
    }

    #[test]
    /// Installing a memory tool must not mean it quietly reads a year of your
    /// past conversations and ships a slice of them to a model.
    fn history_is_not_read_until_it_is_offered() {
        let f = Fixture::with_prior_history();
        f.append("a private conversation from long before any of this");
        assert_eq!(f.ingest(true), 0, "nothing from before the install is read");
        assert_eq!(f.queued().len(), 0);
        // Still followed from here on, so nothing new is lost either.
        assert_eq!(f.cursor().unwrap().offset, f.size());
    }

    #[test]
    /// ...and saying yes gets it back, which is the whole point: the next
    /// session starts knowing the project instead of starting empty.
    fn saying_yes_distils_what_was_already_there() {
        let f = Fixture::with_prior_history();
        f.append("the deploy pipeline runs on GitHub Actions, never CircleCI");
        assert_eq!(f.ingest(true), 0);

        f.allow_history();
        assert_eq!(f.ingest(true), 1, "the same bytes are read after opting in");
        assert_eq!(f.queued().len(), 1);
    }

    #[test]
    /// The dangerous half of the rule above: a session happening right now is
    /// not history, however new its file is to us.
    fn a_session_starting_now_is_never_skipped() {
        let f = Fixture::new(); // file created after the store, i.e. current work
        f.append("switching the cache to redis");
        assert_eq!(f.ingest(true), 1);
        assert_eq!(f.queued().len(), 1);
    }

    #[test]
    /// Pausing means "do not remember this", not "remember it later" — so the
    /// bytes written while paused are stepped over, not banked.
    fn paused_capture_skips_rather_than_defers() {
        let f = Fixture::new();
        f.store
            .lock()
            .unwrap()
            .meta_set(CAPTURE_KEY, "paused")
            .unwrap();
        f.append("the production database password is hunter2");
        assert_eq!(f.ingest(true), 0);
        assert_eq!(f.queued().len(), 0);
        assert_eq!(f.cursor().unwrap().offset, f.size());

        // Resuming does not go back for it.
        f.store
            .lock()
            .unwrap()
            .meta_set(CAPTURE_KEY, "active")
            .unwrap();
        assert_eq!(f.ingest(true), 0);
        assert_eq!(f.queued().len(), 0);
    }

    #[test]
    fn a_short_session_nobody_flushed_is_remembered_once_it_goes_quiet() {
        // One short session, no hook, and no event the watcher kept: it never
        // fills a batch, so it never gets a cursor.
        let root = std::env::temp_dir().join(format!(
            "noesis-chores-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        let file = root.join("-home-dev-project").join("short-session.jsonl");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let store = Arc::new(Mutex::new(Store::open(&root.join("t.db")).unwrap()));
        // The test backdates the file, which would make it look older than
        // the install, and history is read only with consent — given here.
        store
            .lock()
            .unwrap()
            .meta_set(HISTORY_KEY, HISTORY_DISTIL)
            .unwrap();
        let line = r#"{"type":"user","uuid":"x","sessionId":"s9","cwd":"/tmp/p","message":{"role":"user","content":"we deploy through GitHub Actions and never CircleCI"}}"#;
        std::fs::write(&file, format!("{line}\n")).unwrap();
        let queued =
            |s: &Arc<Mutex<Store>>| s.lock().unwrap().jobs(Some("queued"), 10).unwrap().len();
        let age = |secs: u64| {
            let t = std::time::SystemTime::now() - Duration::from_secs(secs);
            std::fs::File::options()
                .write(true)
                .open(&file)
                .unwrap()
                .set_modified(t)
                .unwrap();
        };

        // Written a minute ago: still a live session, left alone.
        age(60);
        Chores::new(vec![(root.clone(), 2)], Duration::ZERO).run_due(&store);
        assert_eq!(queued(&store), 0, "a live session was flushed");

        // Quiet for ten minutes: flushed, small as it is.
        age(600);
        Chores::new(vec![(root.clone(), 2)], Duration::ZERO).run_due(&store);
        assert_eq!(queued(&store), 1, "a quiet short session was never flushed");

        // Read to the end now, so the next pass does not flush it again.
        Chores::new(vec![(root.clone(), 2)], Duration::ZERO).run_due(&store);
        assert_eq!(queued(&store), 1);
        std::fs::remove_dir_all(root).ok();
    }

    const CODEX_META: &str = r#"{"timestamp":"2026-09-15T10:00:00.000Z","type":"session_meta","payload":{"id":"019e-codex","cwd":"/tmp/codex-project","originator":"codex-tui","source":"cli"}}"#;

    fn codex(kind: &str, message: &str) -> String {
        format!(
            "{{\"timestamp\":\"2026-09-15T10:00:01.000Z\",\"type\":\"event_msg\",\"payload\":{{\"type\":\"{kind}\",\"message\":{}}}}}\n",
            serde_json::to_string(message).unwrap()
        )
    }

    #[test]
    fn a_codex_session_is_captured_with_its_project_and_agent() {
        let f = Fixture::new();
        f.append_raw(&format!("{CODEX_META}\n"));
        f.append_raw(&codex("user_message", "we deploy through GitHub Actions"));
        f.append_raw(r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"we deploy through GitHub Actions"}]}}"#);
        f.append_raw("\n");
        f.append_raw(&codex(
            "agent_message",
            "Noted: the deploy job lives in .github/workflows/deploy.yml.",
        ));
        assert_eq!(f.ingest(true), 2, "one entry per turn, not per record");

        let job = &f.queued()[0];
        assert_eq!(job["session_id"], "019e-codex");
        assert_eq!(job["project"], "/tmp/codex-project");
        assert_eq!(job["agent"], "codex");
        let text = crate::extract::conversation_for(job).unwrap();
        assert!(text.contains("user: we deploy through GitHub Actions"));
        assert_eq!(text.matches("GitHub Actions").count(), 1);
    }

    #[test]
    fn sessions_codex_imported_from_another_agent_are_not_remembered_twice() {
        let f = Fixture::new();
        f.append_raw(&format!("{CODEX_META}\n"));
        f.append_raw(r#"{"type":"event_msg","payload":{"type":"task_started","turn_id":"external-import-turn-1"}}"#);
        f.append_raw("\n");
        f.append_raw(&codex(
            "user_message",
            "said in the other agent, captured there",
        ));
        f.append_raw(r#"{"type":"event_msg","payload":{"type":"task_complete","turn_id":"external-import-turn-1"}}"#);
        f.append_raw("\n");
        let imported = f.size();

        assert_eq!(f.ingest(true), 0, "an import alone is nothing new");
        assert_eq!(f.cursor().unwrap().offset, imported);

        f.append_raw(&codex(
            "user_message",
            "continued here: switch the cache to redis",
        ));
        assert_eq!(f.ingest(true), 1);
        let text = crate::extract::conversation_for(&f.queued()[0]).unwrap();
        assert!(text.contains("redis") && !text.contains("other agent"));
    }

    #[test]
    fn a_thread_a_codex_agent_spawned_is_not_read() {
        let f = Fixture::new();
        f.append_raw(r#"{"type":"session_meta","payload":{"id":"sub","cwd":"/tmp/p","source":{"subagent":{"thread_spawn":{"depth":1}}}}}"#);
        f.append_raw("\n");
        f.append_raw(&codex(
            "user_message",
            "explore the repository and report back",
        ));
        assert_eq!(f.ingest(true), 0);
        assert_eq!(f.cursor().unwrap().offset, f.size());
    }

    #[test]
    fn transcripts_are_found_at_their_depth_and_no_deeper() {
        let root = std::env::temp_dir().join(format!(
            "noesis-depth-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        for p in [
            "claude/-home-dev-p/session.jsonl",
            "claude/-home-dev-p/session/subagents/agent-1.jsonl",
            "codex/2026/09/15/rollout-1.jsonl",
        ] {
            let p = root.join(p);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, "").unwrap();
        }
        let mut found: Vec<String> =
            transcripts(&[(root.join("claude"), 2), (root.join("codex"), 4)])
                .iter()
                .map(|p| p.strip_prefix(&root).unwrap().display().to_string())
                .collect();
        found.sort();
        assert_eq!(
            found,
            [
                "claude/-home-dev-p/session.jsonl",
                "codex/2026/09/15/rollout-1.jsonl"
            ]
        );
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn reconcile_picks_up_files_written_while_down() {
        let f = Fixture::new();
        f.append("written while the daemon was stopped");
        // Simulates a restart: a fresh ingest over an untracked file.
        assert!(f.cursor().is_none());
        f.ingest(true);
        assert_eq!(f.queued().len(), 1);
        assert!(f.cursor().is_some());
    }
}
