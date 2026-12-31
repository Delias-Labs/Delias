//! Passive capture: follow the agents' transcript files — Claude Code's and
//! Codex's — and queue what is worth extracting.
//!
//! This is the deterministic floor of the product — it needs no cooperation
//! from the model and cannot be turned off by a vendor. Its one hard rule is
//! that a byte, once written by the agent, is eventually read exactly once:
//! the cursor never lands mid-line, never goes backwards silently, and a daemon
//! that was down catches up on the next start.

use crate::project::Moves;
use crate::store::{Cursor, Store};
use crate::transcript::{Entry, parse_chunk};
use std::collections::HashSet;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

/// Quiet period after a write before the file is read, so a burst of appends
/// becomes one pass.
const DEBOUNCE: Duration = Duration::from_secs(2);
/// Queue a job once a session has this much salient text waiting. Not what
/// one model call reads, which is a run of these (`Store::claim_stretch`):
/// this is how finely a pause, a switch of mode and the evidence behind a
/// memory can be placed.
const RANGE_CHARS: usize = 2_000;
/// The most read from a transcript in one pass, and so the largest byte
/// range a job can name. A transcript is read in windows of this size: a
/// first pass over a gigabyte of history never holds more than one of them.
/// A single line longer than this is skipped unread. (Known limit: a message
/// that long, pasted images and all, is not remembered.)
#[cfg(not(test))]
pub(crate) const READ_CAP: u64 = 16 << 20;
#[cfg(test)]
pub(crate) const READ_CAP: u64 = 64 << 10;
/// A part-batch is queued anyway once this many bytes are waiting behind it.
/// Otherwise a session busy with tools and short on words re-reads a growing
/// tail of tool output on every write until it finally says enough.
#[cfg(not(test))]
const MAX_PENDING_BYTES: u64 = 2 << 20;
#[cfg(test)]
const MAX_PENDING_BYTES: u64 = 32 << 10;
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

/// Whether transcripts that existed before Delias did should be read.
///
/// Not a default we get to pick silently. A fresh install finds months of past
/// conversations sitting on disk, and distilling them means sending a slice of
/// them to whichever model is connected — so it is asked, once, and remembered
/// here.
pub const HISTORY_KEY: &str = "history";
pub const CAPTURE_KEY: &str = "capture";
pub const HISTORY_DISTIL: &str = "distil";
/// When capture was paused, as `YYYY-MM-DDTHH:MM:SSZ`.
pub const PAUSED_AT_KEY: &str = "paused_at";

/// When capture was last resumed, as `YYYY-MM-DDTHH:MM:SSZ`.
pub const RESUMED_AT_KEY: &str = "resumed_at";

/// Every pause that has ended, oldest first, as `from,until` pairs. Capture
/// only ever needs the last one — it reads forward and has already passed the
/// others — but evidence is read on demand and reaches backwards, so a
/// stretch muted in March must still be muted when asked for in May.
pub const PAUSE_LOG_KEY: &str = "pause_log";

/// How many closed windows to keep. Falling off the end un-mutes the oldest
/// stretch, which is the one thing this log exists to prevent, so the cap is
/// set where nobody reaches it: a row is about forty bytes, and someone who
/// pauses ten times a day would need three years.
const PAUSE_LOG_MAX: usize = 10_000;

/// Note a pause that has just ended, so it stays muted for good.
pub(crate) fn record_pause(store: &Store, from: &str, until: &str) -> rusqlite::Result<()> {
    let mut log = store.meta_get(PAUSE_LOG_KEY)?.unwrap_or_default();
    if !log.is_empty() {
        log.push('\n');
    }
    log.push_str(&format!("{from},{until}"));
    let kept: Vec<&str> = log
        .lines()
        .rev()
        .take(PAUSE_LOG_MAX)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    store.meta_set(PAUSE_LOG_KEY, &kept.join("\n"))
}

/// Every window a read must stay out of: the ones that have ended, and the
/// one in progress or just ended that `pause_window` knows about.
pub(crate) fn pause_windows(store: &Store) -> Vec<(String, Option<String>)> {
    let mut out: Vec<(String, Option<String>)> = store
        .meta_get(PAUSE_LOG_KEY)
        .ok()
        .flatten()
        .unwrap_or_default()
        .lines()
        // A row we cannot read mutes everything rather than nothing: the
        // rest of this path errs that way, and a corrupt window is not a
        // reason to hand back what it covered.
        .map(|l| match l.split_once(',') {
            Some((f, u)) => (f.to_string(), Some(u.to_string())),
            None => {
                // Said out loud: this mutes every read, which looks exactly
                // like the endpoint being broken.
                tracing::warn!("a pause window could not be read; muting everything: {l:?}");
                (String::new(), None)
            }
        })
        .collect();
    if let Some(last) = pause_window(store)
        && !out.contains(&last)
    {
        out.push(last);
    }
    out
}

/// The last pause: from when, and until when — `None` while it lasts. A pause
/// with no recorded start covers everything: the safe reading of "from
/// when?" is "from always". This is what capture needs, which reads forward
/// and has already passed every earlier pause; a reader that goes back wants
/// `pause_windows`. Known limit: only the last pause is kept here, so a
/// line from an earlier one that is still unread when a new one begins is
/// judged against the new one.
fn pause_window(store: &Store) -> Option<(String, Option<String>)> {
    let from = store.meta_get(PAUSED_AT_KEY).ok().flatten();
    if capture_paused(store) {
        return Some((from.unwrap_or_default(), None));
    }
    let until = store.meta_get(RESUMED_AT_KEY).ok().flatten()?;
    Some((from?, Some(until)))
}

/// Was this line written during the pause? To the second, with both edges
/// inside: when in doubt, not remembered. A line with no time is inside
/// while the pause lasts; once it is over there is nothing to place it by.
pub(crate) fn muted(timestamp: Option<&str>, from: &str, until: Option<&str>) -> bool {
    let from = from.get(..19).unwrap_or("");
    match (
        timestamp.and_then(|t| t.get(..19)),
        until.and_then(|u| u.get(..19)),
    ) {
        (None, None) => true,
        (None, Some(_)) => false,
        (Some(t), None) => t >= from,
        (Some(t), Some(u)) => t >= from && t <= u,
    }
}

pub fn history_allowed(store: &Store) -> bool {
    store
        .meta_get(HISTORY_KEY)
        .ok()
        .flatten()
        .is_some_and(|v| v == HISTORY_DISTIL)
}

/// Meta flag: whether the agent is asked to save its own memories as it
/// works. On unless it holds "off"; extraction, when a model is connected,
/// runs alongside rather than instead.
pub const AGENT_WRITES_KEY: &str = "agent_writes";
/// Meta flag: an MCP client has reached this daemon at least once, so some
/// agent somewhere has the `remember` tool.
///
/// Hooks and MCP servers come into force at different moments: Claude Code
/// reads a hook on every event, so registering one reaches sessions already
/// open, while an MCP server is launched when a session starts and so reaches
/// only sessions begun afterwards. Between installing and restarting, the
/// half that asks is live and the half that saves is not, and a request the
/// agent cannot carry out only spends its turn. Asking then is worse than
/// saying nothing.
pub const MCP_SEEN_KEY: &str = "mcp_seen_at";

/// Per Claude Code process (`<pid>:<started at>`): its MCP server has
/// greeted this daemon. The store-wide flag above cannot tell a session
/// still running without the tool from one begun since: once any session
/// had greeted, every session already open went from being told to restart
/// to being asked to save with nothing to save with.
pub const MCP_PROCESS: &str = "mcp_process:";

/// Per transcript: that this session has been told once that its agent
/// cannot save until it is restarted.
///
/// Once, because the alternative is a line at the end of every turn about a
/// thing the user may have decided not to do yet.
pub const RESTART_TOLD: &str = "restart_told:";

/// Per transcript: how far its agent has already been asked to save.
pub const AGENT_MARK: &str = "agent_mark:";
/// Per project, and per session where the hook says which: the stretch of
/// transcript its agent was last asked about, so what it saves in answer can
/// point back to it. (Known limit: where no session is known — a Codex
/// process that has run more than one — two agents in one checkout share the
/// project key, and a memory saved by the first can be pointed at the
/// second's transcript. The evidence is then wrong; the memory is not.)
pub const AGENT_ASK: &str = "agent_ask:";
/// Should this session be told, once, that its agent has no way to save?
///
/// Only where it is both true and worth acting on: the mode is on and not
/// paused, this is not a subagent's thread (which is never asked anyway),
/// this session's agent has no MCP server that greeted (`mcp_reaches`), and
/// this transcript has not been told before. Records the telling, and says
/// yes only if the record held — a store that cannot write would otherwise
/// say it at every turn.
pub fn restart_worth_saying(store: &Store, path: &Path, process: Option<&str>) -> bool {
    if !agent_writes(store) || capture_paused(store) || mcp_reaches(store, process) {
        return false;
    }
    let path = canonical(path);
    if is_codex_subagent(&path) {
        return false;
    }
    let key = format!("{RESTART_TOLD}{}", path.display());
    match store.meta_get(&key).ok().flatten() {
        Some(_) => false,
        None => store
            .meta_set(&key, &crate::store::now().to_string())
            .is_ok(),
    }
}

/// Has an agent with the `remember` tool ever reached this daemon?
///
/// One flag for the whole store: what is known where no process can be
/// named (Codex, whose MCP servers are not told their session, and Claude
/// Code versions that keep no `sessions/` files). `doctor` reports it.
pub fn mcp_has_connected(store: &Store) -> bool {
    store.meta_get(MCP_SEEN_KEY).ok().flatten().is_some()
}

/// Can this agent save? Where the process is known (`claude_process_of`): yes
/// if it started after the first greeting this daemon ever had — the server
/// was registered by then, so the process was launched with it — or if it
/// greeted itself. So a session open since before install is still told to
/// restart after a newer one has connected, while a session that has the
/// tool is not refused for a greeting that lost a race with the file naming
/// its process, came through a wrapper, or came from an older binary.
/// Where the process is not known, the store-wide flag.
pub fn mcp_reaches(store: &Store, process: Option<&str>) -> bool {
    let Some(p) = process else {
        return mcp_has_connected(store);
    };
    let first_greeting = store
        .meta_get(MCP_SEEN_KEY)
        .ok()
        .flatten()
        .and_then(|v| v.parse::<i64>().ok());
    let started = p
        .rsplit_once(':')
        .and_then(|(_, ms)| ms.parse::<i64>().ok())
        .map(|ms| ms / 1000);
    if let (Some(first), Some(started)) = (first_greeting, started)
        && started > first
    {
        return true;
    }
    store
        .meta_get(&format!("{MCP_PROCESS}{p}"))
        .ok()
        .flatten()
        .is_some()
}

/// Start the count again, for an install that had to register the server:
/// a session begun while it was not registered must not pass for one that
/// has the tool because a greeting from an earlier install is remembered.
/// Processes' own marks are kept — a shim still running from before has the
/// tool.
pub fn forget_first_greeting(store: &Store) -> rusqlite::Result<()> {
    store.meta_clear_prefix(MCP_SEEN_KEY).map(|_| ())
}

/// Remembered rather than counted: the first greeting is the one that
/// changes anything, and noting every one would be a write per tool call.
/// A process's mark is written once, and that is when marks of processes
/// that have since exited are dropped, so the rows follow what is running.
pub fn note_mcp_connected(store: &Store, process: Option<&str>) -> rusqlite::Result<()> {
    note_mcp_in(store, process, &crate::config::Config::claude_dir())
}

fn note_mcp_in(store: &Store, process: Option<&str>, claude_dir: &Path) -> rusqlite::Result<()> {
    if !mcp_has_connected(store) {
        store.meta_set(MCP_SEEN_KEY, &crate::store::now().to_string())?;
    }
    let Some(p) = process else {
        return Ok(());
    };
    let key = format!("{MCP_PROCESS}{p}");
    if store.meta_get(&key)?.is_some() {
        return Ok(());
    }
    store.meta_set(&key, &crate::store::now().to_string())?;
    let mut stmt = store
        .conn
        .prepare("SELECT key FROM meta WHERE substr(key, 1, length(?1)) = ?1")?;
    let gone: Vec<String> = stmt
        .query_map([MCP_PROCESS], |r| r.get::<_, String>(0))?
        .filter_map(Result::ok)
        .filter(|k| k != &key && has_exited(claude_dir, &k[MCP_PROCESS.len()..]))
        .collect();
    for k in gone {
        store.conn.execute("DELETE FROM meta WHERE key = ?1", [k])?;
    }
    Ok(())
}

/// The Claude Code process a session is running in, as `<pid>:<started
/// at>`, from the file Claude Code keeps per running process
/// (`sessions/<pid>.json`, which names the session it is in now — `/clear`
/// rewrites it without restarting the process or its MCP servers). The start
/// time is there so a pid reused by a later process is not taken for it.
/// `None` where no file names the session: Codex, a Claude Code that keeps
/// no such files, a process that has exited. Not documented by Claude Code.
pub fn claude_process_of(session: &str) -> Option<String> {
    claude_process_in(&crate::config::Config::claude_dir(), session)
}

fn claude_process_in(claude_dir: &Path, session: &str) -> Option<String> {
    std::fs::read_dir(claude_dir.join("sessions"))
        .ok()?
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .find_map(|e| {
            let v: serde_json::Value =
                serde_json::from_str(&crate::os::read_text(&e.path()).ok()?).ok()?;
            (v["sessionId"].as_str()? == session)
                .then(|| process_key(&v))
                .flatten()
        })
}

/// The same key for the process with this pid, read by an MCP server about
/// the agent that launched it.
pub fn claude_process_by_pid(pid: u32) -> Option<String> {
    process_key(&claude_file(pid)?)
}

/// The session the Claude Code process with this pid is in now, by the file
/// it keeps: `/clear` rewrites it, where the environment keeps the old one.
pub fn claude_session_by_pid(pid: u32) -> Option<String> {
    claude_file(pid)?["sessionId"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string)
}

fn claude_file(pid: u32) -> Option<serde_json::Value> {
    let path = crate::config::Config::claude_dir()
        .join("sessions")
        .join(format!("{pid}.json"));
    serde_json::from_str(&crate::os::read_text(&path).ok()?).ok()
}

/// Has the process behind this key exited? Only when its file is gone, or
/// names a later process with the same pid: a file caught half-rewritten
/// says nothing, and dropping a live process's mark on it would leave that
/// session unable to be asked until it saved of its own accord.
fn has_exited(claude_dir: &Path, key: &str) -> bool {
    let Some((pid, _)) = key.split_once(':') else {
        return true;
    };
    match std::fs::read(claude_dir.join("sessions").join(format!("{pid}.json"))) {
        Err(e) => e.kind() == std::io::ErrorKind::NotFound,
        Ok(raw) => serde_json::from_slice::<serde_json::Value>(&raw)
            .ok()
            .and_then(|v| process_key(&v))
            .is_some_and(|now| now != key),
    }
}

/// The agent this process runs under, as `<pid>:<started at>`: the nearest
/// ancestor that is not a shell or a wrapper. Codex starts its hooks
/// (through a shell or not) and its MCP servers from its own process, so a
/// hook and the shim beside it name the same one (checked live, Codex 0.172).
/// `None` where the system cannot say.
pub fn agent_process() -> Option<String> {
    // The npm package's command, which runs this one, is a `node` like any
    // other: it says which.
    let npm = std::env::var("DELIAS_NPM_PID").ok();
    let mut pid = crate::os::parent_id();
    for _ in 0..8 {
        let seen = crate::os::seen(pid)??;
        if !seen.shell && npm.as_deref() != Some(&pid.to_string()) {
            return Some(format!("{pid}:{}", seen.started));
        }
        pid = seen.parent;
    }
    None
}

/// Is the process behind an `agent_process` key still running, and still
/// the same process rather than a later one given its pid? Where the system
/// cannot say (on Unix, out of processes or descriptors), it is read as
/// running: dropping a live process's row would cost its shim the
/// session it acts for.
pub fn is_running(key: &str) -> bool {
    let Some((Ok(pid), started)) = key.split_once(':').map(|(p, s)| (p.parse(), s)) else {
        return false;
    };
    crate::os::seen(pid).is_none_or(|seen| seen.is_some_and(|now| now.started == started))
}

fn process_key(v: &serde_json::Value) -> Option<String> {
    Some(format!(
        "{}:{}",
        v["pid"].as_u64()?,
        v["startedAt"].as_u64()?
    ))
}

/// How long after a request what the agent saves is taken as its answer.
/// Long enough for the work the request waits on: it is carried out once the
/// task in hand is done, which in a coding session is often many minutes of
/// tool calls. Known limit: a task longer than this leaves what it saves with
/// no stretch behind it — no evidence, and no steering check, as for a note
/// the agent saved unasked; and the stretch shown is the portion asked about,
/// not the work that followed it.
const AGENT_ASK_TTL: i64 = 30 * 60;
/// How much salient text gathers before the agent is asked. Against 2,000,
/// on two stretches of a real session, the same request covered as much of
/// what had to be kept, with fewer repeats and half the requests.
///
/// Known limit: what follows the last request of a session is never asked
/// about; there only extraction makes notes.
const AGENT_BATCH_CHARS: usize = 8_000;

/// The first request of a session comes this early, and the first after its
/// mode was switched, so a short stretch is asked about too.
const AGENT_FIRST_CHARS: usize = 2_000;

/// `AGENT_BATCH_CHARS`, or `DELIAS_AGENT_BATCH_CHARS` when a measurement sets
/// it — the same knob extraction has in `extract::stretch_chars`.
fn agent_batch_chars() -> usize {
    static VALUE: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *VALUE.get_or_init(|| match std::env::var("DELIAS_AGENT_BATCH_CHARS") {
        Err(_) => AGENT_BATCH_CHARS,
        Ok(v) => match v.trim().parse::<usize>() {
            Ok(n) if n > 0 => n,
            _ => {
                tracing::warn!(
                    "DELIAS_AGENT_BATCH_CHARS={v} is not a size; using {AGENT_BATCH_CHARS}"
                );
                AGENT_BATCH_CHARS
            }
        },
    })
}

/// Note that the agent working in `project` was just asked about the
/// stretch `source_ref` — under its session too, when the hook said which,
/// so two sessions in one checkout each find their own stretch.
pub fn record_agent_ask(
    store: &Store,
    project: &str,
    session: Option<&str>,
    source_ref: &str,
) -> rusqlite::Result<()> {
    let v = serde_json::json!({ "ref": source_ref, "at": crate::store::now() }).to_string();
    if let Some(session) = session {
        store.meta_set(&format!("{AGENT_ASK}session:{session}"), &v)?;
    }
    store.meta_set(&format!("{AGENT_ASK}{project}"), &v)
}

/// The stretch the agent saving now was asked about: its session's own
/// request where it has one, the project's otherwise. Never another
/// session's, however much newer — that is the other agent's stretch.
pub fn ask_ref_for(store: &Store, session: Option<&str>, project: &str) -> Option<String> {
    let read = |key: String| -> Option<(String, i64)> {
        let v: serde_json::Value = serde_json::from_str(&store.meta_get(&key).ok()??).ok()?;
        let at = v["at"].as_i64()?;
        (crate::store::now() - at <= AGENT_ASK_TTL)
            .then(|| Some((v["ref"].as_str()?.to_string(), at)))?
    };
    session
        .and_then(|s| read(format!("{AGENT_ASK}session:{s}")))
        .or_else(|| read(format!("{AGENT_ASK}{project}")))
        .map(|(r, _)| r)
}

/// The most recent stretch any project was asked about, for a memory saved
/// with no project of its own.
///
/// `remember` takes `""` for something true everywhere, and a memory with no
/// project is pushed into *every* project's session start — the widest reach
/// there is, and so the last one that should go unchecked. It cannot name a
/// project's request, so it is weighed against whichever request is newest.
pub fn any_recent_ask_ref(store: &Store) -> Option<String> {
    store
        .meta_with_prefix(AGENT_ASK)
        .ok()?
        .iter()
        .filter_map(|v| serde_json::from_str::<serde_json::Value>(v).ok())
        .filter(|v| {
            v["at"]
                .as_i64()
                .is_some_and(|at| crate::store::now() - at <= AGENT_ASK_TTL)
        })
        .max_by_key(|v| v["at"].as_i64().unwrap_or(0))
        .and_then(|v| v["ref"].as_str().map(str::to_string))
}

/// On unless the user turned it off. What the agent saves as it works
/// answered more questions than extraction did on the same sessions, and it
/// needs no model of its own — so it is not something to opt into.
pub fn agent_writes(store: &Store) -> bool {
    store.meta_get(AGENT_WRITES_KEY).ok().flatten().as_deref() != Some("off")
}

/// When the mode was last turned on: a session begun before it is history,
/// and the mode does not read history.
pub const AGENT_WRITES_AT_KEY: &str = "agent_writes_at";

/// Whether the agent writing `path` should be asked, now, to save what was
/// said since it was last asked: once `AGENT_BATCH_CHARS` of salient text
/// have gathered. Asking every turn would be noise and a cost on the user's
/// subscription. The mark keeps a running count,
/// so each turn reads only what is new, and it restarts when this says yes:
/// a portion is asked about once, whatever the agent then does.
///
/// A portion never reaches back across a switch of `session`'s mode: it
/// starts again past the last line said in any mode but the one the session
/// is in now — while it kept nothing, or personal before a switch to work —
/// and the count kept in the mark restarts when the mode it was counted in
/// is not the mode now. So neither the request nor the stretch a save is
/// weighed against (`record_agent_ask`), whose label is the mode now,
/// reaches text said in another.
///
/// Known limit: up to a portion said just before a switch is never asked
/// about: without an extraction model no note is made of it.
///
/// Returns where the portion began, when it is due.
pub fn agent_save_due(
    store: &Arc<Mutex<Store>>,
    path: &Path,
    session: Option<&str>,
) -> anyhow::Result<Option<u64>> {
    let path = canonical(path);
    let key = format!("{AGENT_MARK}{}", path.display());
    let (mark, window) = {
        let s = store.lock().unwrap();
        if !agent_writes(&s) || capture_paused(&s) {
            return Ok(None);
        }
        (s.meta_get(&key)?, pause_window(&s))
    };
    let mut file = crate::os::open(&path)?;
    let codex = header(&file)?;
    if codex.as_ref().is_some_and(|c| c.subagent) {
        return Ok(None);
    }
    let meta = file.metadata()?;
    let size = meta.len();
    let now = store.lock().unwrap().mode_of(&crate::mode::Who {
        session: session.map(str::to_string),
        ..Default::default()
    })?;
    let head_start = agent_batch_chars().saturating_sub(AGENT_FIRST_CHARS);
    // "offset chars hidden start mode": where counting reached, what it has
    // counted, whether a paused line is among it, where this portion began,
    // and the mode it was counted in. A mark from before the mode was
    // written down was counted in a mode nobody knows, and starts again.
    let mark = mark.and_then(|m| {
        // Five at most: a mode without recording is stored as two words.
        let mut p = m.splitn(5, ' ');
        let offset = p.next()?.parse::<u64>().ok()?;
        let chars = p.next()?.parse::<usize>().ok()?;
        let hidden = p.next()? == "1";
        let start = p
            .next()
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(offset);
        let counted_in = p.next().and_then(crate::mode::SessionMode::from_stored);
        Some(match counted_in == Some(now) {
            true => (offset, chars, hidden, start),
            false => (offset, head_start, hidden, offset),
        })
    });
    let (from, mut chars, mut hidden, start) = match mark {
        Some((offset, chars, hidden, start)) if offset <= size && start <= offset => {
            (offset, chars, hidden, start)
        }
        // New to us, or replaced or cut short since. A session begun before
        // the mode was turned on is followed from here: its earlier part is
        // history, which this mode never reads.
        // A session begun before the mode could ask is history, and history
        // is not read without being asked: before this store existed, or —
        // for someone who turned the mode off and on again — before it came
        // back.
        _ if {
            let s = store.lock().unwrap();
            created_before(&s, &meta, AGENT_WRITES_AT_KEY) || predates_install(&s, &meta)
        } =>
        {
            (size, 0, false, size)
        }
        // What another agent said, imported into this session, is not this
        // agent's to save again.
        _ if codex.is_some() => {
            let end = import_end(&mut file)?;
            (end, head_start, false, end)
        }
        // Nor is what was said in the session this one was copied from.
        _ => {
            let end = copied_end(&path, &file)?;
            (end, head_start, false, end)
        }
    };
    let until = history_until(&store.lock().unwrap());
    // Read once, not per line: the lock is everyone's.
    let history = session.map(|s| store.lock().unwrap().mode_history(s).ok());
    let elsewhere = |timestamp: Option<&str>| {
        if until.as_deref().is_some_and(|u| is_history(timestamp, u)) {
            return true;
        }
        let at = timestamp.and_then(crate::extract::said_at_ms);
        match (&history, at) {
            (Some(h), Some(at)) => h
                .as_ref()
                .map(|h| h.at(at))
                .is_none_or(|m| m != now || !m.record),
            _ => false,
        }
    };
    let (more, reached, paused, restart) =
        salient_since(&mut file, from, window.as_ref(), &elsewhere)?;
    let start = match restart {
        Some(past) => {
            chars = head_start + more;
            past
        }
        None => {
            chars += more;
            start
        }
    };
    hidden |= paused;
    let due = chars >= agent_batch_chars();
    let mark = if due {
        format!("{reached} 0 {} {reached} {}", hidden as u8, now.stored())
    } else {
        format!(
            "{reached} {chars} {} {start} {}",
            hidden as u8,
            now.stored()
        )
    };
    store.lock().unwrap().meta_set(&key, &mark)?;
    // Once a paused line is in a session, its agent is not asked again. It
    // still has the line in view, for the rest of the session, and cannot be
    // told which of its lines the pause covered — any request to save would
    // reach them. (Known limit: a compaction that drops the line does not lift
    // this; the session's remaining portions go unsaved.)
    Ok((due && !hidden).then_some(start))
}

/// Salient characters in whole lines from `from` on, read a window at a
/// time; the offset they reach; whether any line fell in the pause; and the
/// offset past the last line `elsewhere` says was said in another mode than
/// the session's now, or before the install, the characters counted being
/// only those after it.
fn salient_since(
    file: &mut std::fs::File,
    from: u64,
    window: Option<&(String, Option<String>)>,
    elsewhere: &dyn Fn(Option<&str>) -> bool,
) -> std::io::Result<(usize, u64, bool, Option<u64>)> {
    let (mut pos, mut chars, mut paused, mut restart) = (from, 0, false, None);
    loop {
        file.seek(SeekFrom::Start(pos))?;
        let mut buf = Vec::new();
        (&mut *file).take(READ_CAP).read_to_end(&mut buf)?;
        let full = buf.len() as u64 == READ_CAP;
        let (consumed, entries) = parse_chunk(&buf);
        for (past, e) in &entries {
            chars += e.text.chars().count();
            if let Some((from, until)) = window {
                paused |= muted(e.timestamp.as_deref(), from, until.as_deref());
            }
            if elsewhere(e.timestamp.as_deref()) {
                chars = 0;
                restart = Some(pos + *past as u64);
            }
        }
        if consumed > 0 {
            pos += consumed as u64;
        } else if full {
            match past_line(file, pos + READ_CAP, u64::MAX)? {
                Some(past) => pos = past,
                None => return Ok((chars, pos, paused, restart)),
            }
        }
        if !full {
            return Ok((chars, pos, paused, restart));
        }
    }
}

pub fn capture_paused(store: &Store) -> bool {
    store
        .meta_get(CAPTURE_KEY)
        .ok()
        .flatten()
        .is_some_and(|v| v == "paused")
}

/// Was this transcript already on disk before Delias was installed?
///
/// The distinction matters: skipping a file because it is history is right,
/// skipping the opening messages of a session happening right now is data loss.
/// When the filesystem cannot say when a file was created, the answer is yes —
/// erring toward not reading is the only safe direction here.
fn predates_install(store: &Store, meta: &std::fs::Metadata) -> bool {
    created_before(store, meta, "history_at")
}

/// The last second before the install, until the user says yes to what is
/// older.
fn history_until(store: &Store) -> Option<String> {
    let installed: i64 = store.meta_get("history_at").ok()??.parse().ok()?;
    (!history_allowed(store)).then(|| crate::store::iso(installed - 1))
}

/// `pause_windows`, and the time before the install while it waits for a yes.
/// For a read that is not held to a range capture queued.
pub(crate) fn unread_windows(store: &Store) -> Vec<(String, Option<String>)> {
    let history = history_until(store).map(|until| (String::new(), Some(until)));
    pause_windows(store).into_iter().chain(history).collect()
}

/// `unread_windows` for showing what a memory came from. One said before the
/// install was read on a yes, or came with an import: a no given since does
/// not take its source away.
/// Known limit: rewriting a memory dates it now, so after a yes taken back
/// its source is hidden with the rest.
pub(crate) fn evidence_windows(
    store: &Store,
    said_at: Option<i64>,
) -> Vec<(String, Option<String>)> {
    let said = said_at.map(crate::store::iso);
    match history_until(store) {
        Some(until) if said.is_some_and(|at| at <= until) => pause_windows(store),
        _ => unread_windows(store),
    }
}

/// Was this line said before the install? A transcript made after it can hold
/// such lines: a fork opens with its parent's, times included.
/// Known limit: a Codex fork gives what it copies the time of the copy, so
/// nothing in it tells history apart, and it is read.
/// Known limit: with a clock set back past the install, or one that was fast
/// at the install and is right since, what is typed until it gets there again
/// counts as history.
fn is_history(timestamp: Option<&str>, until: &str) -> bool {
    muted(timestamp, "", Some(until))
}

/// The first run of history in `buf`, whole lines. A line with no time goes
/// with the one before it.
fn history_in(buf: &[u8], until: &str) -> Option<std::ops::Range<usize>> {
    #[derive(serde::Deserialize)]
    struct Line {
        timestamp: Option<String>,
    }
    let (mut pos, mut from) = (0, None);
    for line in buf.split_inclusive(|b| *b == b'\n') {
        if !line.ends_with(b"\n") {
            break;
        }
        let time = serde_json::from_slice::<Line>(line).ok();
        let time = time.and_then(|l| l.timestamp);
        match (from, is_history(time.as_deref(), until)) {
            (None, true) => from = Some(pos),
            (Some(from), false) if time.is_some() => return Some(from..pos),
            _ => {}
        }
        pos += line.len();
    }
    from.map(|from| from..pos)
}

/// Was this file made strictly before the moment kept under `key`?
///
/// Strictly: a file born in the cutoff's own second is at most a second old
/// when the line is drawn, so following it from its first byte reads a second
/// of conversation — while calling it history would throw away a session that
/// had only just begun.
fn created_before(store: &Store, meta: &std::fs::Metadata, key: &str) -> bool {
    // Known limit: a filesystem that keeps no birth time (some NFS,
    // overlayfs) makes every new file look like history, and a session's
    // opening turns before its first cursor are not read. The last write is
    // no substitute: an old session resumed after the install would then be
    // read in full, without the consent history needs.
    let Ok(Ok(created)) = meta
        .created()
        .map(|t| t.duration_since(std::time::UNIX_EPOCH))
    else {
        return true;
    };
    let cutoff = store
        .meta_get(key)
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

/// How many extraction calls distilling every transcript would take, at
/// `most` characters a call, counted by the same parser, the same ranges and
/// the same packing the queue uses — not estimated from bytes, which on one
/// machine was four times too low, the share of a transcript that is
/// conversation rather than tool output varying that much between people.
/// Reads everything and queues nothing.
/// Known limit: counts from the start of each file, so after part of the
/// history was already read it says more than would be queued. A second call
/// for subagents' reports is not counted.
pub fn history_calls(most: usize) -> u64 {
    calls_for(&transcripts(&sources()), most)
}

fn calls_for(paths: &[PathBuf], most: usize) -> u64 {
    let mut calls = 0u64;
    for path in paths {
        let Ok(mut file) = crate::os::open(path) else {
            continue;
        };
        let start = match header(&file) {
            Ok(Some(_)) => import_end(&mut file),
            Ok(None) => copied_end(path, &file),
            Err(e) => Err(e),
        };
        let mut pos = start.unwrap_or(0);
        // What the call being filled holds, and the range being cut.
        let (mut call, mut chars) = (0usize, 0usize);
        let mut range = |chars: &mut usize| {
            if call > 0 && call + *chars > most {
                calls += 1;
                call = 0;
            }
            call += std::mem::take(chars);
        };
        loop {
            let mut buf = Vec::new();
            if file.seek(SeekFrom::Start(pos)).is_err()
                || (&mut file).take(READ_CAP).read_to_end(&mut buf).is_err()
            {
                break;
            }
            let (consumed, entries) = parse_chunk(&buf);
            for (_, e) in &entries {
                chars += e.text.chars().count();
                if chars >= RANGE_CHARS {
                    range(&mut chars);
                }
            }
            // Each window's remainder is a range of its own, as in
            // `distil_window`.
            range(&mut chars);
            if consumed == 0 {
                // A line longer than a window: stepped over, as distilling does.
                match (buf.len() as u64 == READ_CAP)
                    .then(|| past_line(&mut file, pos + buf.len() as u64, u64::MAX))
                {
                    Some(Ok(Some(past))) => {
                        pos = past;
                        continue;
                    }
                    _ => break,
                }
            }
            pos += consumed as u64;
        }
        calls += u64::from(call > 0);
    }
    calls
}

pub fn projects_dir() -> PathBuf {
    crate::config::Config::claude_dir().join("projects")
}

/// Where Codex keeps its rollouts, one file per session under `YYYY/MM/DD/`.
pub fn codex_sessions_dir() -> PathBuf {
    crate::config::Config::codex_home().join("sessions")
}

/// Claude Code directories reported by hooks and kept across restarts: a
/// `CLAUDE_CONFIG_DIR` set per shell (an alias that switches accounts) is in
/// the hook's environment, not necessarily the daemon's, which inherited
/// whatever started it.
static CLAUDE_DIRS: std::sync::RwLock<Vec<PathBuf>> = std::sync::RwLock::new(Vec::new());
pub const CLAUDE_DIRS_KEY: &str = "claude_dirs";

/// Every Claude Code directory followed: the default, the daemon's own
/// `CLAUDE_CONFIG_DIR`, and every one a hook has reported.
fn claude_dirs() -> Vec<PathBuf> {
    let mut dirs = vec![
        crate::os::home()
            .expect("no home directory")
            .join(".claude"),
    ];
    dirs.push(crate::config::Config::claude_dir());
    dirs.extend(
        CLAUDE_DIRS
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .cloned(),
    );
    let mut seen = HashSet::new();
    dirs.retain(|d| seen.insert(canonical(d)));
    dirs
}

/// Follow a Claude Code directory a hook reported. Returns whether it is
/// newly reported — which is what gets saved. Compared with the reported
/// list only: a directory the daemon already follows through its own
/// environment is still kept, because the next start may not have it.
pub fn follow_claude_dir(dir: PathBuf) -> bool {
    let reported = CLAUDE_DIRS
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    if reported.iter().any(|d| canonical(d) == canonical(&dir)) {
        return false;
    }
    CLAUDE_DIRS
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .push(dir);
    true
}

/// The directories a previous run was told about.
pub fn load_claude_dirs(store: &Store) {
    let saved: Vec<PathBuf> = store
        .meta_get(CLAUDE_DIRS_KEY)
        .ok()
        .flatten()
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or_default();
    for dir in saved {
        follow_claude_dir(dir);
    }
}

/// The reported directories, as they are saved.
pub fn reported_claude_dirs() -> Vec<PathBuf> {
    CLAUDE_DIRS
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

/// Every directory transcripts are followed in, with how deep below it a
/// transcript sits. The depth is exact on purpose: Claude Code keeps its
/// subagents' own transcripts two levels further down, and those are process
/// the user never saw.
pub fn sources() -> Vec<(PathBuf, usize)> {
    // Known limit: a directory reported after the watcher started gets no
    // filesystem events until the daemon restarts; its sessions arrive
    // through hooks and the minute-by-minute check for quiet files.
    let mut out: Vec<(PathBuf, usize)> = claude_dirs()
        .into_iter()
        .map(|d| (d.join("projects"), 2))
        .collect();
    out.push((codex_sessions_dir(), 4));
    out
}

/// Whether a path handed in from outside — a hook's stdin, a stored job — is
/// inside a directory Delias follows. Both sides are resolved first: on macOS
/// /var is a symlink to /private/var, and comparing a resolved path with a raw
/// root rejects perfectly legitimate transcripts.
pub fn is_followed(path: &Path) -> bool {
    let path = canonical(path);
    sources()
        .iter()
        .any(|(root, _)| path.starts_with(canonical(root)))
}

/// What a Codex rollout says about itself in its first line.
pub(crate) struct CodexSession {
    pub(crate) id: String,
    pub(crate) cwd: Option<String>,
    /// A thread a Codex agent spawned: like Claude Code's sidechains, process
    /// rather than conversation.
    pub(crate) subagent: bool,
    /// Does a person type into it? Not into a `codex exec`, where a script may.
    pub(crate) typed: bool,
}

/// Is this transcript a Codex subagent's own thread? The session of a hook
/// running there is not noted as its process's (`mode::HOOK_HEADER`): it is
/// not a session the user is in. One that is there and cannot be read may be.
pub fn is_codex_subagent(transcript: &Path) -> bool {
    match crate::os::open(transcript).and_then(|file| header(&file)) {
        Ok(codex) => codex.is_some_and(|c| c.subagent),
        Err(e) => e.kind() != std::io::ErrorKind::NotFound,
    }
}

/// The header of a Codex rollout, or `None` for any other transcript.
///
/// A rollout's lines carry neither the session nor the working directory, so
/// a stretch read from the middle of the file cannot say which project it
/// belongs to. The first line says, for the whole file.
pub(crate) fn header(file: &std::fs::File) -> std::io::Result<Option<CodexSession>> {
    use std::io::BufRead;
    let mut file = file;
    file.seek(SeekFrom::Start(0))?;
    // A line cut in the middle of a letter, or no text at all, is no header.
    let mut first = Vec::new();
    std::io::BufReader::new(file).read_until(b'\n', &mut first)?;
    file.seek(SeekFrom::Start(0))?;
    Ok(codex_header(&first))
}

fn codex_header(first: &[u8]) -> Option<CodexSession> {
    let v: serde_json::Value = serde_json::from_slice(first).ok()?;
    if v.get("type")?.as_str()? != "session_meta" {
        return None;
    }
    let p = v.get("payload")?;
    Some(CodexSession {
        id: p.get("id")?.as_str()?.to_string(),
        cwd: p.get("cwd").and_then(|c| c.as_str()).map(str::to_string),
        subagent: p.get("source").is_some_and(|s| s.get("subagent").is_some()),
        typed: p
            .get("source")
            .is_none_or(|s| matches!(s.as_str(), Some("cli" | "vscode"))),
    })
}

/// How many leading bytes of a Claude Code transcript were copied from
/// another session.
///
/// A fork — or a session continued into a new file — opens with the other
/// session's history: every line kept, message ids and times included, only
/// the session id rewritten. That history was captured where it happened.
/// Read again here it is extracted twice, and paid for twice; counted towards
/// the agent's next request, a line from a pause in it silences the new
/// session for good.
///
/// Two things together make a line copied, and neither alone is enough:
/// - it is older than the file it sits in, by more than a minute — a new
///   session's lines are written as they happen. But a transcript can also
///   be written late (one session was measured with nine and a half hours
///   between its first line and its file), so age alone would throw real
///   conversation away;
/// - the last such line's message id is in another transcript in the same
///   directory. Claude Code writes no field naming the parent, but it keeps
///   the ids, and a late-written session shares them with nobody.
///
/// Only the opening run counts: the copy is written when the file is made,
/// before anything the new session says. Known limit: a copy written in more
/// than one pass, with the watcher looking in between, is read in part.
/// And a filesystem that keeps no birth time copies nothing here — but such a
/// file already looks like history, and is followed from its end.
fn copied_end(path: &Path, file: &std::fs::File) -> std::io::Result<u64> {
    Ok(copied_from(path, file)?.0)
}

/// `copied_end`, and the transcript the copy came from.
fn copied_from(path: &Path, file: &std::fs::File) -> std::io::Result<(u64, Option<PathBuf>)> {
    // Remembered for the file as it is: until a new session's cursor moves,
    // every event would look again, and a file that opens with old lines but
    // is no copy makes each look read the whole directory.
    type Seen = (PathBuf, i64, u64, Option<PathBuf>);
    static SEEN: Mutex<Vec<Seen>> = Mutex::new(Vec::new());
    let id = file_id(file)?;
    if let Some(found) = SEEN
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|(p, i, _, _)| p == path && *i == id)
        .map(|(_, _, e, from)| (*e, from.clone()))
    {
        return Ok(found);
    }
    let (end, settled, from) = copied_end_uncached(path, &file.metadata()?)?;
    // Not while the file holds only its opening bookkeeping: the copy may
    // not be written yet, and a remembered "none" would never look again.
    if !settled {
        return Ok((end, from));
    }
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    // Bounded: the files met in one daemon's life, forgetting the oldest.
    if seen.len() >= 4096 {
        seen.remove(0);
    }
    seen.push((path.to_path_buf(), id, end, from.clone()));
    Ok((end, from))
}

/// The copied length, and whether that is the final word on this file: it is
/// once a line of its own has been reached, or a copy confirmed.
fn copied_end_uncached(
    path: &Path,
    meta: &std::fs::Metadata,
) -> std::io::Result<(u64, bool, Option<PathBuf>)> {
    use std::io::BufRead;
    let Ok(Ok(born)) = meta
        .created()
        .map(|t| t.duration_since(std::time::UNIX_EPOCH))
    else {
        return Ok((0, true, None));
    };
    let cutoff = crate::store::iso(born.as_secs() as i64 - 60);
    let file = crate::os::open(path)?;
    let (mut pos, mut end, mut last, mut own) = (0u64, 0u64, None::<String>, false);
    for line in std::io::BufReader::new(file).split(b'\n') {
        let line = line?;
        pos += line.len() as u64 + 1;
        let Ok(v) = serde_json::from_slice::<serde_json::Value>(&line) else {
            continue;
        };
        // Lines without a message id — titles, modes, queue bookkeeping —
        // are the new file's own, and say nothing either way.
        let (Some(id), Some(at)) = (
            v.get("uuid").and_then(|u| u.as_str()),
            v.get("timestamp").and_then(|t| t.as_str()),
        ) else {
            continue;
        };
        if at.get(..19).unwrap_or(at) >= cutoff.get(..19).unwrap_or(&cutoff) {
            own = true;
            break;
        }
        end = pos.min(meta.len());
        last = Some(id.to_string());
    }
    let from = match last {
        Some(id) => shared_with_a_sibling(path, &id)?,
        None => None,
    };
    Ok(match from {
        Some(from) => (end, true, Some(from)),
        None => (0, own, None),
    })
}

/// Does another transcript in `path`'s directory hold a line with this
/// message id? Read in full for a file that opens with old lines — a fork or
/// a late-written session. Known limit: for a late-written one nothing
/// matches, so the whole directory is read (hundreds of megabytes in a busy
/// project) — once per file in a daemon's life, and again by every `install`
/// that counts the history. A fork into another project's directory is not
/// recognised, and its copy is read again, as before. And the test is
/// symmetric: a late-written file forked after its old run, and first met
/// once the fork exists, skips that run too.
///
/// One that another program holds for a moment may be the parent, and that
/// session one that is not recorded: an error then, and the file is looked at
/// again. One that cannot be read for good is not waited for: nothing said in
/// this session would ever be remembered. Known limit: one held for hours
/// counts as held, and nothing of this session is recorded until it is free.
fn shared_with_a_sibling(path: &Path, id: &str) -> std::io::Result<Option<PathBuf>> {
    let needle = format!(r#""uuid":"{id}""#).into_bytes();
    let Some(dir) = path.parent() else {
        return Ok(None);
    };
    let mut unread = None;
    for item in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = item.path();
        if p == path || p.extension().is_none_or(|e| e != "jsonl") {
            continue;
        }
        match holds(&p, &needle) {
            Ok(true) => return Ok(Some(p)),
            Err(e) if crate::os::is_held(&e) => unread = Some(e),
            _ => {}
        }
    }
    unread.map_or(Ok(None), Err)
}

/// Meta, per fork: the session it was copied from. Written when the copy is
/// first stepped over. The dashboard shows it, and the fork's mode follows
/// its parent's until it has its own (`Store::mode_of`).
pub const FORKED_FROM: &str = "forked_from:";

/// A Claude Code transcript is named for its session.
fn session_of(path: &Path) -> Option<String> {
    Some(path.file_stem()?.to_str()?.to_string())
}

/// The session that last wrote a transcript while working in `cwd`, which
/// harness ran it, and when it last wrote: what `delias session` acts on when
/// it is given no id. A Claude Code session's transcript sits in the
/// directory named after its working directory, every character but a
/// letter or digit a dash; a Codex rollout names its own in its first line.
/// Codex's own subagent threads are left out.
pub fn newest_session(cwd: &str) -> Option<(String, &'static str, std::time::SystemTime)> {
    let dirs = [
        cwd.to_string(),
        canonical(Path::new(cwd)).display().to_string(),
    ];
    let slugs: Vec<String> = dirs
        .iter()
        .map(|d| {
            d.chars()
                .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
                .collect()
        })
        .collect();
    let codex = canonical(&codex_sessions_dir());
    transcripts(&sources())
        .into_iter()
        .filter_map(|path| {
            let written = std::fs::metadata(&path).ok()?.modified().ok()?;
            if canonical(&path).starts_with(&codex) {
                let s = header(&crate::os::open(&path).ok()?).ok()??;
                let here = s.cwd.is_some_and(|c| {
                    dirs.contains(&c)
                        || dirs.contains(&canonical(Path::new(&c)).display().to_string())
                });
                (here && !s.subagent).then_some((s.id, "codex", written))
            } else {
                let dir = path.parent()?.file_name()?.to_str()?;
                slugs
                    .iter()
                    .any(|s| crate::os::same_name(s, dir))
                    .then(|| Some((session_of(&path)?, "claude-code", written)))?
            }
        })
        .max_by_key(|(_, _, written)| *written)
}

/// Streamed, so a transcript of any size is searched in bounded memory; each
/// chunk keeps the previous one's tail, so a match across the seam is found.
fn holds(path: &Path, needle: &[u8]) -> std::io::Result<bool> {
    let mut file = crate::os::open(path)?;
    let mut buf = vec![0u8; 1 << 20];
    let mut kept = 0;
    loop {
        let n = file.read(&mut buf[kept..])?;
        if n == 0 {
            return Ok(false);
        }
        let filled = kept + n;
        if buf[..filled].windows(needle.len()).any(|w| w == needle) {
            return Ok(true);
        }
        kept = (needle.len() - 1).min(filled);
        buf.copy_within(filled - kept..filled, 0);
    }
}

/// How many leading bytes of a rollout are sessions Codex imported from
/// another agent.
///
/// Those turns were captured where they happened; reading them again here
/// would remember one conversation twice. They open the file, and each of
/// their lines is marked by its turn id, so everything up to the last marked
/// line is skipped. What the user says after continuing such a session in
/// Codex is new, and is read.
///
/// Only a turn's opening and closing lines carry the mark, so the lines
/// between are imported too. Found in one streaming pass from the top of the
/// file, keeping only the head of each line: an import can be longer than any
/// window, and one of its turns can be too.
fn import_end(file: &mut std::fs::File) -> std::io::Result<u64> {
    use std::io::BufRead;
    const MARK: &str = r#""turn_id":"external-import-turn-"#;
    const HEAD: usize = 512;
    file.seek(SeekFrom::Start(0))?;
    let mut r = std::io::BufReader::new(file);
    let (mut pos, mut end, mut open, mut first) = (0u64, 0u64, false, true);
    loop {
        let (mut head, mut whole) = (Vec::new(), false);
        loop {
            let buf = r.fill_buf()?;
            if buf.is_empty() {
                break;
            }
            let (take, done) = match buf.iter().position(|b| *b == b'\n') {
                Some(i) => (i + 1, true),
                None => (buf.len(), false),
            };
            let room = HEAD.saturating_sub(head.len()).min(take);
            head.extend_from_slice(&buf[..room]);
            pos += take as u64;
            r.consume(take);
            if done {
                whole = true;
                break;
            }
        }
        if !whole {
            return Ok(end);
        }
        let text = String::from_utf8_lossy(&head);
        if text.contains(MARK) {
            end = pos;
            open = text.contains(r#""type":"task_started""#);
        } else if open && !text.contains(r#""type":"task_started""#) {
            end = pos;
        } else if !first {
            // The first line past the import that is not part of it.
            return Ok(end);
        }
        first = false; // the session's own first line opens every rollout
    }
}

static INGEST: Mutex<()> = Mutex::new(());

/// The path a cursor is kept under.
pub fn canonical(path: &Path) -> PathBuf {
    crate::os::real(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Read everything new in one transcript and queue it for extraction.
///
/// `force` flushes whatever is pending regardless of size — that is what the
/// PreCompact and SessionEnd hooks are for.
pub fn ingest_file(store: &Arc<Mutex<Store>>, path: &Path, force: bool) -> anyhow::Result<usize> {
    // One pass at a time. The watcher, a hook's ingest and a history
    // distillation could read the same cursor, queue the same range twice,
    // and leave the cursor wherever the slower one wrote it — backwards.
    let _one_at_a_time = INGEST.lock().unwrap_or_else(|e| e.into_inner());
    let mut queued = 0;
    loop {
        let (n, more) = ingest_window(store, path, force)?;
        queued += n;
        if !more {
            return Ok(queued);
        }
    }
}

/// One window of `ingest_file`: at most `READ_CAP` bytes from the cursor.
/// Returns what was queued, and whether the cursor moved with more unread
/// behind it.
fn ingest_window(
    store: &Arc<Mutex<Store>>,
    path: &Path,
    force: bool,
) -> anyhow::Result<(usize, bool)> {
    // One file, one cursor: the watcher sees a path through ~/.claude as it
    // is spelled, a hook through whatever it was given; a symlink between
    // them made two cursors, and every byte was extracted twice.
    let spelled = path;
    let path = &canonical(path);
    // Everything is decided by the file as it was opened. One held for longer
    // is read at the next event or flush.
    let mut file = match crate::os::open(path) {
        // Vanished between event and read.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((0, false)),
        file => file?,
    };
    let meta = file.metadata()?;
    let inode = Some(file_id(&file)?);
    let size = meta.len();
    let at = |offset, session_id| Cursor {
        inode,
        offset,
        session_id,
    };
    let codex = header(&file)?;
    let by_a_person = codex.as_ref().is_none_or(|c| c.typed);

    let mut prior = store.lock().unwrap().cursor(&path.to_string_lossy())?;
    if prior.is_none() && spelled != path.as_path() {
        // Kept under the path as it was spelled, before keys were canonical:
        // moved, not lost — a lost cursor re-reads or skips a whole file.
        let s = store.lock().unwrap();
        prior = s.cursor(&spelled.to_string_lossy())?;
        if prior.is_some() {
            s.rename_cursor(&spelled.to_string_lossy(), &path.to_string_lossy())?;
        }
    }
    if codex.as_ref().is_some_and(|c| c.subagent) {
        store
            .lock()
            .unwrap()
            .set_cursor(&path.to_string_lossy(), &at(size, None))?;
        return Ok((0, false));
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
        // Its old history mark points into bytes that are not there any more.
        store
            .lock()
            .unwrap()
            .clear_history_end(&path.to_string_lossy())?;
    }
    // A transcript we have never seen that also pre-dates the install. Its
    // contents are the user's history, not their current work, and reading
    // them is their call — so unless they said yes, follow it from the end,
    // remembering where the history stops so a later yes can queue exactly
    // that. Met while capture is paused, it is only followed from the end,
    // never marked: a filesystem that keeps no birth time makes new files
    // look old, and a mark would take whatever was typed during the pause
    // into the history a later yes sends to the model. (Known limit: such a
    // file's history is not offered later.)
    if prior.is_none() && size > 0 {
        let s = store.lock().unwrap();
        if predates_install(&s, &meta) && (capture_paused(&s) || !history_allowed(&s)) {
            let c = at(size, None);
            if capture_paused(&s) {
                s.set_cursor(&path.to_string_lossy(), &c)?;
            } else {
                s.park_cursor(&path.to_string_lossy(), &c)?;
            }
            return Ok((0, false));
        }
    }

    if size == start && !force {
        return Ok((0, false));
    }

    file.seek(SeekFrom::Start(start))?;
    let mut buf = Vec::new();
    (&mut file).take(READ_CAP).read_to_end(&mut buf)?;
    let mut capped = start + (buf.len() as u64) < size;
    let path_str = path.to_string_lossy().to_string();

    // Imported turns only ever open a file: stepped over once, from the top.
    if start == 0 && codex.is_some() {
        let skip = import_end(&mut file)?;
        if skip > 0 {
            // Recorded now, so a rollout that is nothing but an import is
            // not read in full again every time it is looked at.
            store
                .lock()
                .unwrap()
                .set_cursor(&path_str, &at(skip, codex.as_ref().map(|c| c.id.clone())))?;
            return Ok((0, skip < size));
        }
    }
    // Copied from another session: stepped over the same way.
    if start == 0 && codex.is_none() {
        let (skip, from) = copied_from(path, &file)?;
        if skip > 0 {
            let s = store.lock().unwrap();
            if let (Some(fork), Some(parent)) =
                (session_of(path), from.as_deref().and_then(session_of))
            {
                s.meta_set(&format!("{FORKED_FROM}{fork}"), &parent)?;
            }
            s.set_cursor(&path_str, &at(skip, None))?;
            return Ok((0, skip < size));
        }
    }

    // What was said before the install is stepped over, and what comes before
    // it is read as a window of its own.
    // Known limit: a yes given later does not come back for it. It reads what
    // was parked at the install, a fork's parent among it.
    let until = history_until(&store.lock().unwrap());
    if let Some(history) = until.and_then(|u| history_in(&buf, &u)) {
        if history.start == 0 {
            let session = prior.as_ref().and_then(|c| c.session_id.clone());
            let past = start + history.end as u64;
            let s = store.lock().unwrap();
            s.set_cursor(&path_str, &at(past, session))?;
            return Ok((0, past < size));
        }
        buf.truncate(history.start);
        capped = true;
    }

    let (consumed, mut entries) = parse_chunk(&buf);
    if consumed == 0 {
        if !capped {
            return Ok((0, false)); // a line still being written
        }
        // One line fills the whole window: step over it.
        let Some(past) = past_line(&mut file, start + buf.len() as u64, u64::MAX)? else {
            return Ok((0, false));
        };
        tracing::warn!(
            "skipped a line over {} MB in {}",
            READ_CAP >> 20,
            path.display()
        );
        store.lock().unwrap().set_cursor(
            &path_str,
            &at(past, prior.as_ref().and_then(|c| c.session_id.clone())),
        )?;
        return Ok((0, true));
    }
    if let Some(c) = &codex {
        for (_, e) in &mut entries {
            e.session_id = c.id.clone();
            e.cwd = c.cwd.clone();
        }
    }
    let agent = codex.as_ref().map(|_| "codex");

    // A pause: lines written during it are skipped, not deferred — someone
    // who pauses for a sensitive stretch means "do not remember this", not
    // "remember it later" — while what was said before it, or after it
    // ended, is kept. Each line carries its time, so the pause needs no flush
    // and it does not matter when the file is next read: a pause of a minute,
    // over before the watcher looked, still hides that minute. The kept runs
    // on either side are queued as separate byte ranges, so no job's range
    // ever spans a skipped line.
    // Its own statement: in an `if let` the guard would live through the
    // block, and the block takes the lock again.
    let window = pause_window(&store.lock().unwrap());
    if let Some((from, until)) = window {
        let flags: Vec<bool> = entries
            .iter()
            .map(|(_, e)| muted(e.timestamp.as_deref(), &from, until.as_deref()))
            .collect();
        let paused_now = until.is_none();
        if paused_now || flags.iter().any(|m| *m) {
            let session = first_session(&entries)
                .or_else(|| prior.as_ref().and_then(|c| c.session_id.clone()));
            let s = store.lock().unwrap();
            let due = settled_at(&entries.iter().map(|(_, e)| e).collect::<Vec<_>>());
            offer_typed(
                &path_str,
                start,
                &buf,
                entries
                    .iter()
                    .zip(&flags)
                    .filter(|(_, m)| by_a_person && !**m)
                    .map(|(e, _)| e),
                &s.moves()?,
            );
            let queued =
                enqueue_outside_pause(&s, &path_str, &session, agent, start, entries, &flags)?;
            // Past the muted lines too: the archive looks at every line's
            // time itself, also of those extraction has no use for.
            let read = (start, start + consumed as u64);
            crate::archive::enqueue(&s, &path_str, &session, agent, read, due)?;
            // While paused, the file's tail is being written during the
            // pause: skip to its end. Otherwise, to what was parsed.
            // Only from the last window: the ones before it may still hold
            // lines from before the pause.
            let offset = if paused_now && !capped {
                size
            } else {
                start + consumed as u64
            };
            s.set_cursor(&path_str, &at(offset, session))?;
            return Ok((queued, capped));
        }
    }

    let moves = store.lock().unwrap().moves()?;
    let typed = entries.iter().filter(|_| by_a_person);
    offer_typed(&path_str, start, &buf, typed, &moves);
    let end = start + consumed as u64;
    let session =
        first_session(&entries).or_else(|| prior.as_ref().and_then(|c| c.session_id.clone()));

    let store = store.lock().unwrap();

    // Nothing salient in this stretch: still advance the cursor, or we would
    // re-read the same tool traffic forever. Code and short answers are no
    // use to extraction either, and the archive keeps them.
    if entries.is_empty() {
        let whole = crate::transcript::parse_chunk_whole(&buf).1;
        let kept: Vec<&Entry> = whole.iter().map(|(_, e)| e).collect();
        if kept.iter().any(|e| crate::archive::said(e)) {
            let due = settled_at(&kept);
            crate::archive::enqueue(&store, &path_str, &session, agent, (start, end), due)?;
        }
        store.set_cursor(&path_str, &at(end, session))?;
        return Ok((0, capped));
    }

    // A full window is queued whole, part-batch and all, so the next one
    // starts past it: waiting for more words would read the same window again.
    let (queued, cursor_at) = enqueue_batches(
        &store,
        &path_str,
        &session,
        agent,
        start,
        &entries,
        end,
        force || capped,
    )?;
    if cursor_at > start {
        let read = entries.iter().map(|(_, e)| e);
        let due = settled_at(&read.collect::<Vec<_>>());
        crate::archive::enqueue(&store, &path_str, &session, agent, (start, cursor_at), due)?;
        store.set_cursor(&path_str, &at(cursor_at, session))?;
    }
    Ok((queued, capped && cursor_at > start))
}

/// The first session these entries name.
fn first_session(entries: &[(usize, Entry)]) -> Option<String> {
    let mut named = entries.iter().map(|(_, e)| &e.session_id);
    named.find(|s| !s.is_empty()).cloned()
}

/// Hand what the user typed in these entries to the thread that notices a
/// re-telling (`crate::retell`). A stretch read again, because its batch is
/// still waiting for more words, is offered again; the thread knows it.
fn offer_typed<'a>(
    path: &str,
    start: u64,
    buf: &[u8],
    entries: impl Iterator<Item = &'a (usize, Entry)>,
    moves: &Moves,
) {
    crate::retell::offer(typed_in(path, start, buf, entries, moves));
}

/// The typed sentences of these entries, each pointing at the start of its
/// own line: `buf` was read from `start`, and an entry's offset is the end of
/// its line within it.
fn typed_in<'a>(
    path: &str,
    start: u64,
    buf: &[u8],
    entries: impl Iterator<Item = &'a (usize, Entry)>,
    moves: &Moves,
) -> Vec<crate::retell::Said> {
    entries
        .flat_map(|(end, e)| {
            let line_at = buf[..end.saturating_sub(1)]
                .iter()
                .rposition(|b| *b == b'\n')
                .map_or(0, |i| i + 1);
            crate::retell::said_in(e, path, start + line_at as u64, moves)
        })
        .collect()
}

/// The offset just past the first newline at or after `from`, or `None` if
/// the line has not been finished yet.
/// `within` bounds the search: a caller answering a request cannot afford to
/// read a gigabyte-long line to its end before saying anything.
pub(crate) fn past_line(
    file: &mut std::fs::File,
    from: u64,
    within: u64,
) -> std::io::Result<Option<u64>> {
    file.seek(SeekFrom::Start(from))?;
    let mut chunk = vec![0u8; 64 << 10];
    let mut at = from;
    loop {
        let n = file.read(&mut chunk)?;
        if n == 0 {
            return Ok(None);
        }
        if let Some(i) = chunk[..n].iter().position(|b| *b == b'\n') {
            return Ok(Some(at + i as u64 + 1));
        }
        at += n as u64;
        if at - from >= within {
            return Ok(None);
        }
    }
}

/// Queue the entries not muted by a pause, each unbroken run of them as its
/// own byte range starting at `start`, so no job's range ever spans a muted
/// line — a job re-reads its range, and would read the line back.
#[allow(clippy::too_many_arguments)]
fn enqueue_outside_pause(
    s: &Store,
    path_str: &str,
    session: &Option<String>,
    agent: Option<&str>,
    start: u64,
    entries: Vec<(usize, Entry)>,
    muted: &[bool],
) -> anyhow::Result<usize> {
    let mut queued = 0;
    let mut run_from = 0usize;
    let mut run: Vec<(usize, Entry)> = Vec::new();
    let mut flush = |run: &mut Vec<(usize, Entry)>, run_from: usize| -> anyhow::Result<()> {
        if let Some((last, _)) = run.last() {
            let run_start = start + run_from as u64;
            let run_end = run_start + *last as u64;
            let (n, _) =
                enqueue_batches(s, path_str, session, agent, run_start, run, run_end, true)?;
            queued += n;
        }
        run.clear();
        Ok(())
    };
    for ((line_end, e), muted) in entries.into_iter().zip(muted) {
        if *muted {
            flush(&mut run, run_from)?;
            run_from = line_end;
        } else {
            run.push((line_end - run_from, e));
        }
    }
    flush(&mut run, run_from)?;
    Ok(queued)
}

/// Queue parsed entries as extraction jobs cut on line boundaries. Returns
/// how many entries were queued and the offset the queue now reaches.
///
/// Cut into batches because a first run over a months-old transcript would
/// otherwise produce one job holding a megabyte of text — far past what one
/// extraction call can take. Without `force`, a last part-batch is left: the
/// cursor stays before it, and it is re-read, larger, next time — the
/// transcript file is the buffer.
#[allow(clippy::too_many_arguments)]
fn enqueue_batches(
    store: &Store,
    path_str: &str,
    session: &Option<String>,
    agent: Option<&str>,
    start: u64,
    entries: &[(usize, Entry)],
    end: u64,
    force: bool,
) -> anyhow::Result<(usize, u64)> {
    let mut cursor_at = start;
    let mut batch_from = 0usize;
    let mut chars = 0usize;
    let mut queued = 0usize;
    let moves = store.moves()?;

    for (i, (line_end, entry)) in entries.iter().enumerate() {
        chars += entry.text.chars().count();
        if chars < RANGE_CHARS {
            continue;
        }
        let batch_end = start + *line_end as u64;
        let batch: Vec<&Entry> = entries[batch_from..=i].iter().map(|(_, e)| e).collect();
        store.enqueue_after(
            "extract",
            &job_payload(
                path_str, session, agent, cursor_at, batch_end, &batch, force, &moves,
            ),
            settled_at(&batch),
        )?;
        queued += batch.len();
        cursor_at = batch_end;
        batch_from = i + 1;
        chars = 0;
    }

    let leftover: Vec<&Entry> = entries[batch_from..].iter().map(|(_, e)| e).collect();
    if !leftover.is_empty() {
        if force || end - cursor_at > MAX_PENDING_BYTES {
            store.enqueue_after(
                "extract",
                &job_payload(
                    path_str, session, agent, cursor_at, end, &leftover, true, &moves,
                ),
                settled_at(&leftover),
            )?;
            queued += leftover.len();
            cursor_at = end;
        }
    } else {
        // Everything salient was queued; skip past the trailing tool noise.
        cursor_at = end;
    }
    Ok((queued, cursor_at))
}

/// How long after its newest line an extraction job waits to be read. The
/// user's "don't record this: …" is a line said before the agent's tool
/// switches the session off and logs the switch from that prompt; a job reads
/// the mode log when it runs, so a job that waits this long leaves the line
/// out. Nothing waits on an extraction to the second: a flush on compaction
/// or after five quiet minutes still queues the stretch, read a minute on.
pub const SETTLE_SECS: i64 = 60;

/// When a job over `entries` may be read: `SETTLE_SECS` past its newest
/// line, a line dated ahead of the clock counted as said now, so no job
/// waits longer than that from when it is queued. A job whose lines carry no
/// time waits for nothing.
fn settled_at(entries: &[&Entry]) -> Option<i64> {
    let newest = entries
        .iter()
        .filter_map(|e| e.timestamp.as_deref().and_then(said_at))
        .max()?;
    Some(newest.min(crate::store::now()) + SETTLE_SECS)
}

/// A line's time, to the second: a correction made seconds after something
/// was saved must count as later than it, and minutes would say otherwise.
pub(crate) fn said_at(timestamp: &str) -> Option<i64> {
    let base = crate::llm::parse_iso_date(timestamp)?;
    let secs = timestamp
        .get(17..19)
        .and_then(|s| s.parse::<i64>().ok())
        .filter(|s| (0..60).contains(s))
        .unwrap_or(0);
    Some(base + secs)
}

#[allow(clippy::too_many_arguments)]
fn job_payload(
    path: &str,
    session: &Option<String>,
    agent: Option<&str>,
    start: u64,
    end: u64,
    entries: &[&Entry],
    forced: bool,
    moves: &Moves,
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
            .map(|c| moves.resolve(&c)),
        "has_summary": entries.iter().any(|e| e.is_summary),
        "forced": forced,
        // When the batch was said — its latest line. Only a later statement
        // may replace an earlier one, whatever order jobs run in.
        "said_at": entries
            .iter()
            .filter_map(|e| e.timestamp.as_deref().and_then(said_at))
            .max(),
        // ...and its first: a batch spans a stretch of time, and a fact from
        // it may have been said anywhere in between.
        "said_from": entries
            .iter()
            .filter_map(|e| e.timestamp.as_deref().and_then(said_at))
            .min(),
    })
}

fn file_id(file: &std::fs::File) -> std::io::Result<i64> {
    Ok(crate::os::number_of(file)? as i64)
}

/// `ingest_file` for one of many: one that cannot be read must never keep the
/// others from being read, nor stop the watcher. It is read the next time.
fn ingest_or_say(store: &Arc<Mutex<Store>>, path: &Path, force: bool) -> usize {
    ingest_file(store, path, force).unwrap_or_else(|e| {
        say_once(path, &e);
        0
    })
}

/// Into the log once: a file nobody can ever read is tried every minute.
fn say_once(path: &Path, why: &anyhow::Error) {
    static SAID: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Default::default);
    let said = format!("{} was not read: {why:#}", path.display());
    let mut before = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if before.insert(said.clone()) {
        tracing::warn!("{said}");
    }
}

/// Read every transcript that grew while the daemon was not running.
///
/// This is what makes the watcher a floor rather than a best effort: kill the
/// daemon for a week and nothing written in the meantime is lost.
pub fn reconcile(store: &Arc<Mutex<Store>>) -> anyhow::Result<usize> {
    let mut caught = 0;
    for path in transcripts(&sources()) {
        caught += ingest_or_say(store, &path, false);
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
///
/// Minutes on a long history, so `stops` is asked before each transcript: what
/// is left is there for the next time. Returns what was queued, and how many
/// transcripts could not be read, which only another `delias history` tries.
pub fn distil_history(
    store: &Arc<Mutex<Store>>,
    stops: &dyn Fn() -> bool,
) -> anyhow::Result<(usize, usize)> {
    let go_on = || {
        anyhow::ensure!(
            !stops(),
            "the daemon was stopped; `delias history` reads the rest"
        );
        Ok(())
    };
    let (mut queued, mut unread) = distil_parked(store, &go_on)?;
    for path in transcripts(&sources()) {
        go_on()?;
        let read = ingest_file(store, &path, true);
        queued += or_unread(read, &canonical(&path), &mut unread)?;
    }
    Ok((queued, unread.len()))
}

/// What was queued out of the transcript at `path`. One that cannot be read
/// keeps no other from being read; a store that fails, fails them all.
fn or_unread(
    read: anyhow::Result<usize>,
    path: &Path,
    unread: &mut HashSet<PathBuf>,
) -> anyhow::Result<usize> {
    read.or_else(|e| match e.is::<rusqlite::Error>() {
        true => Err(e),
        false => {
            say_once(path, &e);
            unread.insert(path.into());
            Ok(0)
        }
    })
}

/// Queue the history parked in each transcript: exactly `[0, history_end)`.
///
/// The live cursor is not touched. Whatever was read after the park stays
/// read, and whatever was skipped while capture was paused stays skipped —
/// rewinding the cursor instead re-read both.
fn distil_parked(
    store: &Arc<Mutex<Store>>,
    go_on: &dyn Fn() -> anyhow::Result<()>,
) -> anyhow::Result<(usize, HashSet<PathBuf>)> {
    let _one_at_a_time = INGEST.lock().unwrap_or_else(|e| e.into_inner());
    let parked = store.lock().unwrap().parked_history()?;
    let (mut queued, mut unread) = (0, HashSet::new());
    for (path, history_end) in parked {
        go_on()?;
        // One that cannot be read stays marked for the next time.
        let read = distil_one(store, &path, history_end);
        queued += or_unread(read, Path::new(&path), &mut unread)?;
    }
    Ok((queued, unread))
}

fn distil_one(
    store: &Arc<Mutex<Store>>,
    path_str: &str,
    history_end: u64,
) -> anyhow::Result<usize> {
    let path = Path::new(path_str);
    let cursor = store.lock().unwrap().cursor(path_str)?;
    let parked = match crate::os::open(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        file => {
            let file = file?;
            let (long, id) = (file.metadata()?.len(), Some(file_id(&file)?));
            (long >= history_end && cursor.is_some_and(|c| c.inode == id)).then_some(file)
        }
    };
    // Gone, replaced or cut short since it was parked: the bytes below
    // the mark are no longer that history, whatever they are now.
    let Some(mut file) = parked else {
        store.lock().unwrap().clear_history_end(path_str)?;
        return Ok(0);
    };
    let codex = header(&file)?;
    let mut pos = match codex {
        Some(_) => import_end(&mut file)?.min(history_end),
        // A fork made before the install is parked like its parent, and
        // the parent's history is distilled from the parent.
        None => copied_end(path, &file)?.min(history_end),
    };
    let mut queued = 0;
    while pos < history_end {
        queued += distil_window(store, path_str, &mut file, &codex, &mut pos, history_end)?;
    }
    store.lock().unwrap().clear_history_end(path_str)?;
    Ok(queued)
}

/// Queue one window of parked history, from `pos` towards `history_end`, and
/// move `pos` past what it read.
fn distil_window(
    store: &Arc<Mutex<Store>>,
    path_str: &str,
    file: &mut std::fs::File,
    codex: &Option<CodexSession>,
    pos: &mut u64,
    history_end: u64,
) -> anyhow::Result<usize> {
    file.seek(SeekFrom::Start(*pos))?;
    let want = (history_end - *pos).min(READ_CAP);
    let mut buf = Vec::new();
    (&mut *file).take(want).read_to_end(&mut buf)?;
    let start = *pos;
    let (consumed, mut entries) = parse_chunk(&buf);
    if consumed == 0 {
        // A line longer than a window, or cut off at the mark: step over it.
        *pos = match (buf.len() as u64 == READ_CAP)
            .then(|| past_line(file, start + buf.len() as u64, u64::MAX))
            .transpose()?
            .flatten()
        {
            Some(past) => past.min(history_end),
            None => history_end,
        };
        return Ok(0);
    }
    *pos = start + consumed as u64;
    if let Some(c) = codex {
        for (_, e) in &mut entries {
            e.session_id = c.id.clone();
            e.cwd = c.cwd.clone();
        }
    }
    let session = first_session(&entries);
    let s = store.lock().unwrap();
    let agent = codex.as_ref().map(|_| "codex");
    crate::archive::enqueue(&s, path_str, &session, agent, (start, *pos), None)?;
    // A pause during the history's last moments — the file resumed after
    // the install — is honoured here as on every other read.
    Ok(match pause_window(&s) {
        Some((from, until)) => {
            let flags: Vec<bool> = entries
                .iter()
                .map(|(_, e)| muted(e.timestamp.as_deref(), &from, until.as_deref()))
                .collect();
            enqueue_outside_pause(&s, path_str, &session, agent, start, entries, &flags)?
        }
        None => {
            enqueue_batches(
                &s,
                path_str,
                &session,
                agent,
                start,
                &entries,
                start + consumed as u64,
                true,
            )?
            .0
        }
    })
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
            .cursor(&canonical(&path).to_string_lossy())?
            .map_or(0, |c| c.offset);
        if meta.len() > read_to {
            flushed += ingest_or_say(store, &path, true);
        }
    }
    Ok(flushed)
}

/// Watch the transcript directories (`sources`) for the rest of the process's life.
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

fn watch_loop(store: &Arc<Mutex<Store>>) -> anyhow::Result<()> {
    use notify::{RecursiveMode, Watcher};

    std::fs::create_dir_all(projects_dir()).ok();
    let (tx, rx) = std::sync::mpsc::channel();
    // Known limit: on Windows a burst of changes too long for the system's
    // buffer is not told of, and nothing is after the folder was deleted or its
    // network share dropped; the idle flush reads what they touched.
    let mut watcher = notify::recommended_watcher(move |res| {
        let _ = tx.send(res);
    })?;
    // Only directories that exist: Claude Code's is created above, but Delias
    // does not create Codex's home where Codex is not installed.
    // Known limit: a Codex installed while the daemon runs is not watched until
    // restart; the idle flush still walks it, so its sessions arrive once quiet.
    for (root, _) in sources() {
        if root.is_dir() {
            watcher.watch(&root, RecursiveMode::Recursive)?;
            tracing::info!("watching {}", root.display());
        }
    }

    let mut flushed_at = std::time::Instant::now();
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
            ingest_or_say(store, &path, false);
        }

        // Sources read afresh each time, so a directory a hook reports after
        // startup is walked too.
        if flushed_at.elapsed() >= IDLE_TICK {
            flushed_at = std::time::Instant::now();
            match flush_idle(store, &sources()) {
                Ok(0) => {}
                Ok(n) => tracing::info!("flushed {n} entries from sessions that went quiet"),
                Err(e) => tracing::warn!("idle flush failed: {e}"),
            }
        }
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

    /// A job waits a minute past its newest line, and a line dated ahead of
    /// the clock holds it no longer than a minute from now.
    #[test]
    fn a_job_waits_a_minute_past_its_newest_line_and_never_longer() {
        let at = |secs: i64| -> Entry {
            serde_json::from_value(serde_json::json!({"uuid": "", "session_id": "",
                "role": "user", "text": "x", "timestamp": crate::store::iso(secs),
                "cwd": null, "is_summary": false}))
            .unwrap()
        };
        let now = crate::store::now();
        assert_eq!(
            settled_at(&[&at(now - 3600), &at(now - 10)]),
            Some(now - 10 + SETTLE_SECS)
        );
        assert!(settled_at(&[&at(now + 86_400)]).unwrap() <= crate::store::now() + SETTLE_SECS);
    }
    use std::sync::atomic::{AtomicU32, Ordering};

    /// Unique ids for entries within a test, not for paths — those come from
    /// `store::scratch`.
    static N: AtomicU32 = AtomicU32::new(0);
    use std::io::Write;

    #[test]
    fn a_process_runs_until_another_has_its_number() {
        assert!(agent_process().is_some_and(|key| is_running(&key)));
        let me = std::process::id();
        let started = crate::os::seen(me).flatten().unwrap().started;
        assert!(is_running(&format!("{me}:{started}")));
        assert!(!is_running(&format!("{me}:Thu Jan 1 00:00:00 1970")));
        assert!(!is_running("not a key"));
    }

    #[test]
    fn only_a_codex_subagent_s_thread_is_one() {
        let dir = crate::store::scratch("delias-thread-of");
        let rollout = |name: &str, payload: serde_json::Value| {
            let path = dir.join(name);
            std::fs::write(
                &path,
                serde_json::json!({"type": "session_meta", "payload": payload}).to_string() + "\n",
            )
            .unwrap();
            is_codex_subagent(&path)
        };
        let id = "01a2326d-9f86-7ca3-89c5-45eb6caaa5ea";
        assert!(!rollout(
            "tui",
            serde_json::json!({"id": id, "originator": "codex-tui", "source": "cli"})
        ));
        assert!(rollout(
            "sub",
            serde_json::json!({"id": id, "source": {"subagent": {"thread_spawn": {}}}})
        ));
        assert!(!is_codex_subagent(&dir.join("missing")));
    }

    struct Fixture {
        store: Arc<Mutex<Store>>,
        path: PathBuf,
    }

    /// What `run` finds while no other program can open `path`, as while a
    /// scanner or a backup has it.
    fn while_held<T>(path: &Path, run: impl FnOnce() -> T) -> T {
        #[cfg(windows)]
        let _held = {
            use std::os::windows::fs::OpenOptionsExt;
            let mut alone = std::fs::OpenOptions::new();
            alone.read(true).share_mode(0).open(path).unwrap()
        };
        #[cfg(unix)]
        let allow = |mode: u32| {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        #[cfg(unix)]
        allow(0o000);
        let found = run();
        #[cfg(unix)]
        allow(0o600);
        found
    }

    impl Fixture {
        fn new() -> Self {
            let dir = crate::store::scratch("delias-watch");
            let store = Store::open(&dir.join("t.db")).unwrap();
            // Its lines carry fixed dates, which are after the install here.
            store.meta_set("history_at", "0").unwrap();
            let store = Arc::new(Mutex::new(store));
            Self {
                store,
                path: dir.join("session.jsonl"),
            }
        }

        /// A machine where months of transcripts already existed before
        /// Delias was ever installed.
        fn with_prior_history() -> Self {
            let dir = crate::store::scratch("delias-watch");
            let path = dir.join("session.jsonl");
            std::fs::write(&path, "").unwrap();
            // The file has to be strictly older than the store, and the cutoff
            // is stored in whole seconds.
            std::thread::sleep(std::time::Duration::from_millis(1100));
            let store = Arc::new(Mutex::new(Store::open(&dir.join("t.db")).unwrap()));
            Self { store, path }
        }

        /// Install a second ago, and say what time it is. Linux dates a new
        /// file by a clock some milliseconds behind: made right as a second
        /// begins, it would pass for older than an install in that second.
        fn installed_now(&self) -> i64 {
            let now = crate::store::now();
            self.meta("history_at", &(now - 1).to_string());
            now
        }

        /// Say yes to history, as the daemon does: returns what was queued.
        fn allow_history(&self) -> usize {
            self.meta(HISTORY_KEY, HISTORY_DISTIL);
            distil_parked(&self.store, &|| Ok(())).unwrap().0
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

        /// A line the user said at `when`, as Claude Code writes one.
        fn say(&self, when: &str, text: &str) {
            let id = format!("u{}", N.fetch_add(1, Ordering::SeqCst));
            self.append_raw(&said(&id, "s1", when, text));
        }

        fn meta(&self, key: &str, value: &str) {
            self.store.lock().unwrap().meta_set(key, value).unwrap();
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
                .cursor(&canonical(&self.path).to_string_lossy())
                .unwrap()
        }

        /// How many calls of up to `most` characters read what is queued.
        fn calls(&self, most: usize) -> u64 {
            let s = self.store.lock().unwrap();
            s.make_jobs_due();
            let claim = || s.claim_stretch("extract", most, 0).unwrap();
            std::iter::repeat_with(claim)
                .take_while(|jobs| !jobs.is_empty())
                .count() as u64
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
                j["chars"].as_u64().unwrap() < RANGE_CHARS as u64 * 2,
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

    /// However long the backlog, one pass holds one window of it, and no
    /// job names more than a window.
    #[test]
    fn a_huge_transcript_is_read_a_window_at_a_time() {
        let f = Fixture::new();
        let line = "y".repeat(1000);
        f.append_raw("");
        while f.size() < READ_CAP * 3 {
            f.append(&line);
            f.append_raw(&format!(
                "{{\"type\":\"user\",\"uuid\":\"t\",\"sessionId\":\"s1\",\"message\":{{\"role\":\"user\",\"content\":[{{\"type\":\"tool_result\",\"content\":\"{}\"}}]}}}}\n",
                "n".repeat(4000)
            ));
        }
        f.ingest(false);
        let jobs = f.queued();
        assert!(jobs.len() >= 3, "{}", jobs.len());
        for j in &jobs {
            let (a, b) = (j["start"].as_u64().unwrap(), j["end"].as_u64().unwrap());
            assert!(b - a <= READ_CAP, "a job names {} bytes", b - a);
        }
        for pair in jobs.windows(2) {
            assert_eq!(pair[0]["end"], pair[1]["start"]);
        }
        f.ingest(true);
        assert_eq!(f.cursor().unwrap().offset, f.size(), "nothing left unread");
    }

    /// A line bigger than a window cannot be parsed in one: it is stepped
    /// over, and what follows it is still read.
    #[test]
    fn a_line_longer_than_a_window_is_stepped_over() {
        let f = Fixture::new();
        f.append(&"z".repeat(READ_CAP as usize + 10));
        f.append("the staging database is restored every night at two");
        f.ingest(true);
        let jobs = f.queued();
        assert_eq!(jobs.len(), 1, "{jobs:?}");
        assert!(jobs[0]["start"].as_u64().unwrap() > READ_CAP);
        assert_eq!(f.cursor().unwrap().offset, f.size());
    }

    #[test]
    fn history_longer_than_a_window_is_distilled_in_windows() {
        let f = Fixture::with_prior_history();
        while f.size() < READ_CAP * 2 {
            f.append(&"h".repeat(1500));
        }
        f.ingest(true);
        assert!(f.allow_history() > 0);
        let jobs = f.queued();
        for j in &jobs {
            let (a, b) = (j["start"].as_u64().unwrap(), j["end"].as_u64().unwrap());
            assert!(b - a <= READ_CAP);
        }
        assert_eq!(jobs.last().unwrap()["end"].as_u64().unwrap(), f.size());
    }

    /// The number shown before the question is the number of calls the yes
    /// leads to, across windows, each of which ends a range early.
    #[test]
    fn history_is_counted_as_it_will_be_queued() {
        let f = Fixture::with_prior_history();
        let mut n = 0;
        while f.size() < READ_CAP * 2 {
            // Uneven, so portions end mid-window and windows end mid-portion.
            f.append(&"h".repeat(700 + (n * 389) % 1700));
            n += 1;
        }
        f.ingest(true);
        let counted = calls_for(std::slice::from_ref(&f.path), 10_000);
        f.allow_history();
        assert!(counted > 1);
        assert_eq!(counted, f.calls(10_000));
    }

    /// Two agents in one checkout: each session's save points at its own
    /// stretch, whichever was asked last; one with no request of its own
    /// falls back to the project's.
    #[test]
    fn each_session_is_pointed_at_its_own_stretch() {
        let s = Store::open(&crate::store::scratch("delias-ask").join("t.db")).unwrap();
        record_agent_ask(&s, "/p", Some("first"), "transcript:/a#0").unwrap();
        let later = serde_json::json!({ "ref": "transcript:/b#0", "at": crate::store::now() + 1 });
        s.meta_set(&format!("{AGENT_ASK}/p"), &later.to_string())
            .unwrap();
        s.meta_set(&format!("{AGENT_ASK}session:second"), &later.to_string())
            .unwrap();
        assert_eq!(
            ask_ref_for(&s, Some("first"), "/p").as_deref(),
            Some("transcript:/a#0")
        );
        assert_eq!(
            ask_ref_for(&s, Some("second"), "/p").as_deref(),
            Some("transcript:/b#0")
        );
        assert_eq!(
            ask_ref_for(&s, Some("unasked"), "/p").as_deref(),
            Some("transcript:/b#0")
        );
        assert_eq!(
            ask_ref_for(&s, None, "/p").as_deref(),
            Some("transcript:/b#0")
        );
    }

    /// The time now as a transcript writes it, a few milliseconds clear of
    /// the lines around it.
    fn just_now() -> String {
        std::thread::sleep(std::time::Duration::from_millis(3));
        let ms = crate::store::now_ms();
        std::thread::sleep(std::time::Duration::from_millis(3));
        crate::store::iso(ms / 1000).replace('Z', &format!(".{:03}Z", ms % 1000))
    }

    /// A message line as Claude Code writes one, at a given time.
    fn said(id: &str, session: &str, at: &str, text: &str) -> String {
        format!(
            r#"{{"type":"user","uuid":"{id}","sessionId":"{session}","timestamp":"{at}","cwd":"/tmp/p","message":{{"role":"user","content":{}}}}}"#,
            serde_json::to_string(text).unwrap()
        ) + "\n"
    }

    /// Without a yes, nothing said before the install is read out of a file
    /// made after it, and all else is read once: whenever the file is looked
    /// at, at the end of a line or inside it, flushed or not, and whenever a
    /// yes comes.
    #[test]
    fn history_in_a_new_file_waits_for_a_yes_whenever_it_is_looked_at() {
        #[derive(Clone, Copy, PartialEq, Debug)]
        enum Line {
            Title,
            Queue,
            Old,
            New,
        }
        use Line::*;
        const FILE: [Line; 6] = [Queue, Old, Title, Old, New, New];
        const N: usize = FILE.len();
        let run =
            |f: &mut Fixture, n: usize, (yes, flush, half, looks): (usize, bool, bool, u32)| {
                let fast = "PRAGMA synchronous=OFF";
                f.store.lock().unwrap().conn.execute_batch(fast).unwrap();
                let now = crate::store::iso(f.installed_now());
                f.meta(HISTORY_KEY, "forward");
                f.path = f.path.with_file_name(format!("{n}.jsonl"));
                let (mut ends, mut asked, mut read_by) = (vec![0], Vec::new(), [N; N]);
                let mut seen = 0;
                for (i, line) in FILE.iter().enumerate() {
                    if yes == i {
                        f.allow_history();
                    }
                    let id = format!("{n}-{i}");
                    let raw = match line {
                        Title => "{\"type\":\"ai-title\",\"aiTitle\":\"t\"}\n".to_string(),
                        Queue => format!(
                            "{{\"type\":\"queue-operation\",\"timestamp\":\"{}\"}}\n",
                            now
                        ),
                        Old => said(
                            &id,
                            "s1",
                            "2020-01-01T00:00:00.000Z",
                            &"postgres ".repeat(300),
                        ),
                        New => said(&id, "s1", &now, &"sqlite ".repeat(400)),
                    };
                    let look = looks & 1 << i != 0;
                    let cut = if look && half {
                        raw.len() / 2
                    } else {
                        raw.len()
                    };
                    f.append_raw(&raw[..cut]);
                    if look {
                        if let Some(from) = agent_save_due(&f.store, &f.path, None).unwrap() {
                            asked.push((from, f.size()));
                        }
                        f.ingest(flush);
                        let whole = if half { i } else { i + 1 };
                        read_by[seen..whole].fill(i);
                        seen = whole;
                    }
                    f.append_raw(&raw[cut..]);
                    ends.push(f.size());
                }
                f.ingest(true);
                let path = canonical(&f.path).to_string_lossy().to_string();
                let s = f.store.lock().unwrap();
                let of = |kind: &str| -> Vec<(u64, u64)> {
                    let sql = "SELECT payload->>'start', payload->>'end' FROM jobs \
                           WHERE kind = ?1 AND payload->>'path' = ?2";
                    let mut jobs = s.conn.prepare(sql).unwrap();
                    let range = |r: &rusqlite::Row| {
                        Ok((r.get::<_, i64>(0)? as u64, r.get::<_, i64>(1)? as u64))
                    };
                    let rows = jobs.query_map([kind, path.as_str()], range).unwrap();
                    rows.map(Result::unwrap).collect()
                };
                let (extract, archive) = (of("extract"), of(crate::archive::JOB));
                s.conn.execute("DELETE FROM jobs", []).unwrap();
                let over = |i: usize, ranges: &[(u64, u64)]| {
                    ranges
                        .iter()
                        .filter(|r| r.0 < ends[i + 1] && r.1 > ends[i])
                        .count()
                };
                let mut wrong = Vec::new();
                for (i, line) in FILE.iter().enumerate() {
                    let agreed = yes <= read_by[i];
                    let want = match line {
                        Title | Queue => continue,
                        Old if yes > N => 0,
                        // Looked at before the yes, and not again after it.
                        Old => usize::from(agreed),
                        New => 1,
                    };
                    let got = (over(i, &extract), over(i, &archive));
                    if got != (want, want) || (*line == Old && !agreed && over(i, &asked) > 0) {
                        wrong.push(format!(
                        "yes {yes} flush {flush} half {half} looks {looks:06b} line {i} {line:?} \
                         want {want} got {got:?} asked {asked:?}"
                    ));
                    }
                }
                wrong
            };
        let mut f = Fixture::new();
        let (mut wrong, mut n) = (Vec::new(), 0);
        for looks in 0..1u32 << N {
            for (flush, half) in [(false, false), (true, false), (false, true), (true, true)] {
                for yes in [0, 1, 2, 3, 4, 5, N + 1] {
                    // Every fifth case: all 1,792 take most of a minute.
                    n += 1;
                    if n % 5 != 0 {
                        continue;
                    }
                    // A store of its own now and then: a full one is slower.
                    if n % 100 == 0 {
                        f = Fixture::new();
                    }
                    wrong.extend(run(&mut f, n, (yes, flush, half, looks)));
                }
            }
        }
        let shown = wrong[..wrong.len().min(20)].join("\n");
        assert!(
            wrong.is_empty(),
            "{} wrong in {n} cases:\n{shown}",
            wrong.len()
        );
    }

    /// What is before and behind it is read, and it is no rule's context.
    #[test]
    fn history_between_new_lines_is_stepped_over() {
        let f = Fixture::new();
        f.installed_now();
        let say = |at: &str, text: &str| {
            let from = std::fs::metadata(&f.path).map_or(0, |m| m.len());
            f.say(at, text);
            (from, f.size())
        };
        let first = say(&just_now(), "we use postgres");
        say("2020-01-01T00:00:00.000Z", "we use mysql");
        f.append("a line with no time goes with it");
        let last = say(&just_now(), "we use sqlite");
        f.ingest(true);
        let range =
            |j: &serde_json::Value| (j["start"].as_u64().unwrap(), j["end"].as_u64().unwrap());
        let mut read: Vec<_> = f.queued().iter().map(range).collect();
        read.sort();
        assert_eq!(read, [first, last]);

        let unread = || unread_windows(&f.store.lock().unwrap());
        let hidden = |at: &str| {
            unread()
                .iter()
                .any(|(a, b)| muted(Some(at), a, b.as_deref()))
        };
        assert!(hidden("2020-01-01T00:00:00.000Z") && !hidden(&just_now()));
        f.allow_history();
        assert_eq!(unread(), []);
    }

    /// Put back from a backup or cut short, a transcript is read again from
    /// the top, and what is history in it is history still.
    #[test]
    fn an_old_transcript_put_back_or_cut_short_still_waits_for_a_yes() {
        for put_back in [true, false] {
            let f = Fixture::with_prior_history();
            let old = "2020-01-01T00:00:00.000Z";
            f.say(old, &"we use postgres ".repeat(300));
            f.say(old, &"we use mysql ".repeat(300));
            f.ingest(true);
            let copy = f.path.with_file_name("copy");
            let new = said("n", "s1", &just_now(), "we use sqlite");
            let history = said("o", "s1", old, &"we use postgres ".repeat(300));
            std::fs::write(&copy, history.clone() + &new).unwrap();
            if put_back {
                std::fs::rename(&copy, &f.path).unwrap();
            } else {
                std::fs::write(&f.path, std::fs::read(&copy).unwrap()).unwrap();
            }
            f.ingest(true);
            let read = f.queued();
            assert_eq!(read.len(), 1, "put back {put_back}: {read:?}");
            assert_eq!(read[0]["start"].as_u64(), Some(history.len() as u64));
        }
    }

    /// A fork opens with its parent's history — the same message ids, the
    /// same times, a new session id — and neither extraction nor the agent's
    /// next request should read that part again.
    #[test]
    fn a_fork_is_read_from_where_it_parts_from_its_parent() {
        let f = Fixture::new();
        let old = "2020-01-01T00:00:00.000Z";
        let copied: String = (0..3)
            .map(|i| {
                said(
                    &format!("p{i}"),
                    "parent",
                    old,
                    &"we settled on postgres ".repeat(60),
                )
            })
            .collect();
        let parent = f.path.with_file_name("parent.jsonl");
        std::fs::write(&parent, &copied).unwrap();

        f.append_raw(r#"{"type":"ai-title","aiTitle":"t","sessionId":"fork"}"#);
        f.append_raw("\n");
        f.append_raw(&copied.replace(r#""sessionId":"parent""#, r#""sessionId":"fork""#));
        let parted = f.size();
        let now = crate::store::iso(crate::store::now());
        f.append_raw(&said("f1", "fork", &now, "and then tried sqlite instead"));

        // The agent is not asked about the copy: four thousand characters of
        // it would be a portion due, and the fork's own line is not.
        assert!(
            agent_save_due(&f.store, &f.path, None).unwrap().is_none(),
            "the copied history counted towards a request"
        );
        f.ingest(true);
        assert_eq!(
            f.store
                .lock()
                .unwrap()
                .meta_get(&format!("{FORKED_FROM}session"))
                .unwrap()
                .as_deref(),
            Some("parent"),
            "the fork does not know where it came from"
        );
        let jobs = f.queued();
        assert!(!jobs.is_empty(), "the fork's own line was not read");
        for j in &jobs {
            assert!(
                j["start"].as_u64().unwrap() >= parted,
                "the copied history was queued again: {j}"
            );
        }
    }

    /// A fork made before the install is history like its parent, and a yes
    /// to history distils the copy once — from the parent.
    #[test]
    fn a_fork_from_before_the_install_is_distilled_past_its_copy() {
        let f = Fixture::with_prior_history();
        let old = "2020-01-01T00:00:00.000Z";
        let copied: String = (0..3)
            .map(|i| {
                said(
                    &format!("q{i}"),
                    "parent",
                    old,
                    &"we settled on postgres ".repeat(60),
                )
            })
            .collect();
        std::fs::write(f.path.with_file_name("parent.jsonl"), &copied).unwrap();
        f.append_raw(&copied.replace(r#""sessionId":"parent""#, r#""sessionId":"fork""#));
        let parted = f.size();
        // Its own lines are written after the file is made, however long ago.
        let now = crate::store::iso(crate::store::now());
        f.append_raw(&said("g1", "fork", &now, "and then tried sqlite"));
        f.ingest(true);
        // The count shown before the question is what the yes will queue.
        let counted = calls_for(std::slice::from_ref(&f.path), 10_000);
        assert!(
            f.allow_history() > 0,
            "the fork's own history was not distilled"
        );
        for j in &f.queued() {
            assert!(
                j["start"].as_u64().unwrap() >= parted,
                "the copy was distilled again: {j}"
            );
        }
        assert_eq!(counted, f.calls(10_000), "the count took in the copy");
    }

    /// For the one who may read any file, `while_held` holds nothing.
    fn may_read_all() -> bool {
        #[cfg(unix)]
        // SAFETY: a plain system call.
        return unsafe { libc::geteuid() } == 0;
        #[cfg(windows)]
        false
    }

    /// A transcript another program holds for a moment is neither gone nor read:
    /// whoever looks at it then comes to it again, and nothing in it is lost.
    #[test]
    fn a_transcript_that_is_held_is_read_later() {
        if may_read_all() {
            return;
        }
        // A session under way.
        let f = Fixture::new();
        f.append("we settled on postgres");
        let read = || ingest_file(&f.store, &f.path, true);
        assert!(while_held(&f.path, read).is_err());
        assert!(f.cursor().is_none() && f.queued().is_empty());
        assert_eq!(f.ingest(true), 1);
        // Nobody knows whose session it is.
        assert!(while_held(&f.path, || is_codex_subagent(&f.path)));
        assert!(!is_codex_subagent(&f.path));

        // History with a yes.
        let f = Fixture::with_prior_history();
        f.say("2020-01-01T00:00:00.000Z", "we settled on postgres");
        f.ingest(true);
        assert_eq!(while_held(&f.path, || f.allow_history()), 0);
        // Which says how many it could not read.
        let read = || distil_parked(&f.store, &|| Ok(())).unwrap();
        assert_eq!(while_held(&f.path, read).1.len(), 1);
        assert!(f.allow_history() > 0, "the history was given up");

        // A fork whose parent cannot be looked into: its copy is not its own.
        let f = Fixture::new();
        let old = "2020-01-01T00:00:00.000Z";
        let parent = f.path.with_file_name("parent.jsonl");
        std::fs::write(&parent, said("p1", "parent", old, "we settled on postgres")).unwrap();
        f.append_raw(&said("p1", "fork", old, "we settled on postgres"));
        let parted = f.size();
        let now = crate::store::iso(crate::store::now());
        f.append_raw(&said("f1", "fork", &now, "and then tried sqlite"));
        let read = || ingest_file(&f.store, &f.path, true);
        #[cfg(windows)]
        assert!(while_held(&parent, read).is_err());
        read().unwrap();
        let jobs = f.queued();
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0]["start"].as_u64(), Some(parted));

        // The file by which a running Claude Code is known.
        let dir = crate::store::scratch("delias-running");
        let file = dir.join("sessions/7.json");
        std::fs::create_dir(dir.join("sessions")).unwrap();
        std::fs::write(&file, "{}").unwrap();
        assert!(!while_held(&file, || has_exited(&dir, "7:then")));
        std::fs::remove_file(&file).unwrap();
        assert!(has_exited(&dir, "7:then"));
    }

    /// A neighbour nobody can ever read keeps no session from being recorded, no
    /// question from being asked, and no history from being read.
    #[test]
    fn a_neighbour_that_cannot_be_read_stops_nobody() {
        if may_read_all() {
            return;
        }
        let old = "2020-01-01T00:00:00.000Z";
        let late = |f: &Fixture| {
            let neighbour = f.path.with_file_name("neighbour.jsonl");
            std::fs::create_dir(&neighbour).unwrap();
            f.append_raw(&said("only-here", "late", old, &"we deploy ".repeat(300)));
            let locked = f.path.with_file_name("locked.jsonl");
            std::fs::write(&locked, "{}").unwrap();
            locked
        };
        let f = Fixture::new();
        // On Windows a held one is waited for instead.
        let read = |f: &Fixture, locked: &Path| match cfg!(unix) {
            true => while_held(locked, || ingest_file(&f.store, &f.path, true)).unwrap(),
            false => ingest_file(&f.store, &f.path, true).unwrap(),
        };
        let locked = late(&f);
        assert!(agent_save_due(&f.store, &f.path, None).unwrap().is_some());
        read(&f, &locked);
        assert_eq!(f.queued().len(), 1);

        // History with a yes, where one of two files has lost its reader. It is
        // another project's: a held neighbour may be this one's parent.
        let f = Fixture::with_prior_history();
        f.meta("history_at", &(crate::store::now() + 60).to_string());
        let locked = late(&f);
        read(&f, &locked);
        let first = f.path.with_file_name("other").join("a.jsonl");
        std::fs::create_dir(first.parent().unwrap()).unwrap();
        std::fs::write(&first, said("a1", "a", old, "we settled on postgres")).unwrap();
        ingest_file(&f.store, &first, true).unwrap();
        let allowed = || f.allow_history();
        assert_eq!(while_held(&first, allowed), 1, "one file held the other up");
        assert_eq!(f.allow_history(), 1, "and it is read later");
    }

    /// Old lines alone are not a copy: a transcript can be written late, and
    /// its lines then predate its file. With nobody sharing their ids, it is
    /// read from the start.
    #[test]
    fn a_session_written_late_is_not_taken_for_a_copy() {
        let f = Fixture::new();
        f.append_raw(&said(
            "only-here",
            "late",
            "2020-01-01T00:00:00.000Z",
            "we deploy on fridays",
        ));
        f.ingest(true);
        let jobs = f.queued();
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0]["start"].as_u64(), Some(0));
    }

    /// A session is first asked about after a short opening, then once a full
    /// portion has gathered.
    #[test]
    fn a_short_session_is_asked_about_too() {
        let f = Fixture::new();
        let due = || agent_save_due(&f.store, &f.path, None).unwrap();
        f.append(&"w".repeat(AGENT_FIRST_CHARS / 2));
        assert_eq!(due(), None);
        f.append(&"w".repeat(AGENT_FIRST_CHARS / 2));
        assert_eq!(due(), Some(0), "asked about from its first line");
        for _ in 0..(AGENT_BATCH_CHARS / 1900) {
            f.append(&"w".repeat(1900));
        }
        assert_eq!(due(), None, "only the first one comes early");
        f.append(&"w".repeat(1900));
        assert!(due().is_some());
    }

    /// Asked once per portion, never below it, and not at all once the user
    /// has turned the mode off.
    #[test]
    fn the_agent_is_asked_to_save_once_per_portion() {
        let f = Fixture::new();
        let due = |f: &Fixture| agent_save_due(&f.store, &f.path, None).unwrap().is_some();
        f.meta(AGENT_WRITES_KEY, "off");
        for _ in 0..(AGENT_BATCH_CHARS / 1900 + 1) {
            f.append(&"w".repeat(1900));
        }
        assert!(!due(&f), "silent once turned off");
        f.meta(AGENT_WRITES_KEY, "on");
        assert!(due(&f));
        assert!(!due(&f), "the same portion is not asked about twice");
        f.append("a short reply");
        assert!(!due(&f), "less than a portion since");
        f.meta(CAPTURE_KEY, "paused");
        for _ in 0..(AGENT_BATCH_CHARS / 1900 + 1) {
            f.append(&"w".repeat(1900));
        }
        assert!(!due(&f), "never while paused");
    }

    /// What was said while the session kept nothing never joins a portion:
    /// once it records again, the count and the stretch a save is weighed
    /// against start past the last such line.
    #[test]
    fn a_portion_never_reaches_back_into_a_no_record_stretch() {
        let f = Fixture::new();
        let line = |text: &str| f.say(&just_now(), text);
        let due = || agent_save_due(&f.store, &f.path, Some("s1")).unwrap();
        let switch = |c| {
            f.store.lock().unwrap().set_session_mode("s1", c).unwrap();
        };
        line("hello");
        assert_eq!(due(), None);
        switch(crate::mode::Choice::Off);
        for _ in 0..(AGENT_BATCH_CHARS / 1900 + 1) {
            line(&"o".repeat(1900));
        }
        let past_off = f.size();
        switch(crate::mode::Choice::Personal);
        line("a short reply");
        assert_eq!(due(), None, "the no-record stretch is not a portion");
        for _ in 0..(AGENT_BATCH_CHARS / 1900 + 1) {
            line(&"w".repeat(1900));
        }
        assert_eq!(due(), Some(past_off), "the portion starts past it");
    }

    /// A portion never reaches back across a switch between personal and
    /// work: neither what was counted before the switch nor what was said
    /// before it and read after joins the next request, whose saves are
    /// labelled by the mode now.
    #[test]
    fn a_portion_never_reaches_back_across_a_switch() {
        let f = Fixture::new();
        let line = |text: &str| f.say(&just_now(), text);
        let due = || agent_save_due(&f.store, &f.path, Some("s1")).unwrap();
        let switch = |c| {
            f.store.lock().unwrap().set_session_mode("s1", c).unwrap();
        };
        // In turns the parser does not shorten.
        let say = |chars: usize| (0..chars / 1500).for_each(|_| line(&"w".repeat(1500)));
        let most = AGENT_BATCH_CHARS * 3 / 4;
        say(most);
        assert_eq!(due(), Some(0), "a session's first request comes early");
        // Counted while personal, then the switch.
        say(most);
        assert_eq!(due(), None);
        switch(crate::mode::Choice::Work);
        let at_work = f.size();
        say(AGENT_FIRST_CHARS - 500);
        assert_eq!(due(), None, "the personal count does not carry over");
        say(AGENT_FIRST_CHARS - 500);
        assert_eq!(due(), Some(at_work), "early again, and from the switch");
        // Said while work and read only after the switch back.
        say(most);
        assert_eq!(due(), None);
        say(most / 2);
        switch(crate::mode::Choice::Personal);
        let at_personal = f.size();
        say(AGENT_FIRST_CHARS - 500);
        assert_eq!(due(), None, "nor does a stretch read late");
        say(AGENT_FIRST_CHARS - 500);
        assert_eq!(due(), Some(at_personal));
    }

    /// A session older than the install, resumed afterwards: its agent is
    /// asked about what it says now, never about the months already in the
    /// file — the same consent history has.
    #[test]
    fn the_agent_is_not_asked_to_save_what_predates_the_install() {
        let f = Fixture::with_prior_history();
        for _ in 0..(AGENT_BATCH_CHARS / 1900 + 1) {
            f.append(&"h".repeat(1900));
        }
        let before = f.size();
        assert!(
            agent_save_due(&f.store, &f.path, None).unwrap().is_none(),
            "what was there before is not a portion"
        );
        for _ in 0..(AGENT_BATCH_CHARS / 1900 + 1) {
            f.append(&"w".repeat(1900));
        }
        assert_eq!(
            agent_save_due(&f.store, &f.path, None).unwrap(),
            Some(before),
            "the portion starts where the install found the file"
        );
    }

    /// Capture only ever needs the last pause: it reads forward and never
    /// comes back. Evidence does come back, so a window that closed in March
    /// has to still be a window in May, after later pauses have overwritten
    /// the one place the last one is kept.
    #[test]
    fn every_pause_that_ended_stays_on_the_record() {
        let f = Fixture::new();
        let s = f.store.lock().unwrap();
        record_pause(&s, "2026-03-01T10:00:00Z", "2026-03-01T10:30:00Z").unwrap();
        record_pause(&s, "2026-05-02T09:00:00Z", "2026-05-02T09:05:00Z").unwrap();
        // What a later pause leaves behind, as the handler writes it.
        s.meta_set(PAUSED_AT_KEY, "2026-05-02T09:00:00Z").unwrap();
        s.meta_set(RESUMED_AT_KEY, "2026-05-02T09:05:00Z").unwrap();

        let windows = pause_windows(&s);
        assert_eq!(windows.len(), 2, "{windows:?}");
        let inside = |t: &str| {
            windows
                .iter()
                .any(|(from, until)| muted(Some(t), from, until.as_deref()))
        };
        assert!(inside("2026-03-01T10:15:00Z"), "March is still muted");
        assert!(inside("2026-05-02T09:01:00Z"), "and so is May");
        assert!(!inside("2026-04-01T12:00:00Z"), "between them is not");
    }

    /// A session that holds a line from a pause is never asked about again,
    /// even once the pause is over: the agent would still have the line in view.
    #[test]
    fn a_portion_with_a_paused_stretch_is_not_asked_about() {
        let f = Fixture::new();
        f.meta(AGENT_WRITES_KEY, "on");
        f.meta(PAUSED_AT_KEY, "2026-09-19T10:01:00Z");
        f.meta(RESUMED_AT_KEY, "2026-09-19T10:02:00Z");
        f.say("2026-09-19T10:01:30.000Z", "the prod password is hunter2");
        for _ in 0..(AGENT_BATCH_CHARS / 1900 + 1) {
            f.say("2026-09-19T10:05:00.000Z", &"w".repeat(1900));
        }
        assert!(agent_save_due(&f.store, &f.path, None).unwrap().is_none());
        for _ in 0..(AGENT_BATCH_CHARS / 1900 + 1) {
            f.say("2026-09-19T10:06:00.000Z", &"w".repeat(1900));
        }
        assert!(
            agent_save_due(&f.store, &f.path, None).unwrap().is_none(),
            "nor any later one: the agent still has the paused line in view"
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

        assert_eq!(
            f.allow_history(),
            1,
            "the history is queued after opting in"
        );
        assert_eq!(f.queued().len(), 1);
        assert_eq!(f.ingest(true), 0, "and not read a second time");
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
        f.meta(CAPTURE_KEY, "paused");
        f.append("the production database password is hunter2");
        assert_eq!(f.ingest(true), 0);
        assert_eq!(f.queued().len(), 0);
        assert_eq!(f.cursor().unwrap().offset, f.size());

        // Resuming does not go back for it.
        f.meta(CAPTURE_KEY, "active");
        assert_eq!(f.ingest(true), 0);
        assert_eq!(f.queued().len(), 0);
    }

    /// Opting into history reads the files parked as history — and nothing
    /// capture skipped while paused, which was skipped on purpose.
    #[test]
    fn saying_yes_to_history_does_not_bring_back_a_paused_stretch() {
        let f = Fixture::new();
        f.meta(CAPTURE_KEY, "paused");
        f.append("the production database password is hunter2");
        f.ingest(true);
        f.meta(CAPTURE_KEY, "active");
        assert_eq!(f.allow_history(), 0, "the paused stretch came back");
        assert_eq!(f.ingest(true), 0);
        assert_eq!(f.queued().len(), 0);
    }

    /// The case a rewind got wrong: history parked, then the session goes on,
    /// then a stretch is paused. A yes queues the history and only that —
    /// not the paused stretch, and not what was already read.
    #[test]
    fn a_yes_queues_the_history_and_nothing_after_it() {
        let f = Fixture::with_prior_history();
        f.append("the old plan was to deploy with CircleCI");
        assert_eq!(f.ingest(true), 0, "parked as history");
        f.append("after the install: we deploy with GitHub Actions");
        assert_eq!(f.ingest(true), 1, "current work is read");
        f.meta(CAPTURE_KEY, "paused");
        f.append("the production password is hunter2");
        f.ingest(true);
        f.meta(CAPTURE_KEY, "active");

        assert_eq!(f.allow_history(), 1);
        let jobs = f.queued();
        assert_eq!(jobs.len(), 2);
        let history = crate::extract::conversation_for(&jobs[1]).unwrap();
        assert!(history.contains("CircleCI"), "{history}");
        assert!(
            !history.contains("hunter2") && !history.contains("GitHub Actions"),
            "{history}"
        );
    }

    /// A history file first met while capture is paused is followed from the
    /// end and never marked: what was typed during the pause must not be
    /// swept into history a later yes would send.
    #[test]
    fn history_met_while_paused_is_not_marked() {
        let f = Fixture::with_prior_history();
        f.meta(HISTORY_KEY, HISTORY_DISTIL);
        f.meta(CAPTURE_KEY, "paused");
        f.append("the old plan was to deploy with CircleCI");
        assert_eq!(f.ingest(true), 0);
        assert!(f.store.lock().unwrap().parked_history().unwrap().is_empty());
    }

    /// What the user typed while capture was paused is not kept to be
    /// compared either: it never reaches the thread that notices re-tellings.
    #[test]
    fn what_was_typed_during_a_pause_is_not_offered_as_a_rule() {
        let f = Fixture::new();
        f.say(
            "2026-09-19T10:00:00.000Z",
            "always deploy through GitHub Actions",
        );
        f.say("2026-09-19T10:05:00.000Z", "never use the password hunter2");
        f.say("2026-09-19T10:20:00.000Z", "always run the tests first");
        f.meta(PAUSED_AT_KEY, "2026-09-19T10:01:00Z");
        f.meta(RESUMED_AT_KEY, "2026-09-19T10:10:00Z");
        f.ingest(true);
        let path = canonical(&f.path).to_string_lossy().to_string();
        let offered: Vec<String> = crate::retell::OFFERED
            .lock()
            .unwrap()
            .iter()
            .filter(|s| s.source_ref.contains(&path))
            .map(|s| s.text.clone())
            .collect();
        assert_eq!(
            offered,
            vec![
                "always deploy through GitHub Actions",
                "always run the tests first"
            ]
        );
    }

    /// A pause keeps what was said before it and skips the rest, by the time
    /// each line carries — no flush, nothing to fail.
    #[test]
    fn a_pause_keeps_what_came_before_it() {
        let f = Fixture::new();
        f.say(
            "2026-09-19T10:00:00.000Z",
            "we deploy through GitHub Actions",
        );
        f.say("2026-09-19T10:05:00.000Z", "the prod password is hunter2");
        f.meta(PAUSED_AT_KEY, "2026-09-19T10:01:00Z");
        f.meta(CAPTURE_KEY, "paused");
        assert_eq!(f.ingest(false), 1);
        let text = crate::extract::conversation_for(&f.queued()[0]).unwrap();
        assert!(
            text.contains("GitHub Actions") && !text.contains("hunter2"),
            "{text}"
        );
        assert_eq!(f.cursor().unwrap().offset, f.size(), "the rest is skipped");
    }

    /// A backlog longer than a window, met while paused: every window is
    /// checked line by line, not only the first.
    #[test]
    fn a_pause_keeps_what_came_before_it_across_windows() {
        let f = Fixture::new();
        f.append_raw("");
        while f.size() < READ_CAP * 2 {
            f.say("2026-09-19T10:00:00.000Z", &"b".repeat(1500));
        }
        f.say(
            "2026-09-19T10:00:30.000Z",
            "the last thing said before the pause",
        );
        f.say("2026-09-19T10:05:00.000Z", "the prod password is hunter2");
        f.meta(PAUSED_AT_KEY, "2026-09-19T10:01:00Z");
        f.meta(CAPTURE_KEY, "paused");
        f.ingest(false);
        let text: String = f
            .queued()
            .iter()
            .map(|j| crate::extract::conversation_for(j).unwrap())
            .collect();
        assert!(text.contains("the last thing said before the pause"));
        assert!(!text.contains("hunter2"));
        assert_eq!(f.cursor().unwrap().offset, f.size());
    }

    /// A pause that ended before the watcher looked still hides its minute:
    /// the line from inside it is skipped, the ones around it are kept, and
    /// no job's byte range spans the skipped line.
    #[test]
    fn a_short_pause_is_kept_even_when_nobody_looked_during_it() {
        let f = Fixture::new();
        f.say(
            "2026-09-19T10:00:00.000Z",
            "we deploy through GitHub Actions",
        );
        f.say("2026-09-19T10:01:30.000Z", "the prod password is hunter2");
        f.say(
            "2026-09-19T10:03:00.000Z",
            "and staging deploys from develop",
        );
        f.meta(PAUSED_AT_KEY, "2026-09-19T10:01:00Z");
        f.meta(RESUMED_AT_KEY, "2026-09-19T10:02:00Z");
        assert_eq!(f.ingest(false), 2);
        let all: String = f
            .queued()
            .iter()
            .map(|j| crate::extract::conversation_for(j).unwrap())
            .collect();
        assert!(
            all.contains("GitHub Actions") && all.contains("develop"),
            "{all}"
        );
        assert!(!all.contains("hunter2"), "{all}");
    }

    /// Distilling history honours a pause as every read does: a pause that
    /// fell inside a file's history range keeps its lines out.
    #[test]
    fn distilled_history_keeps_a_pause_out() {
        let f = Fixture::with_prior_history();
        f.say(
            "2026-09-19T10:00:00.000Z",
            "the old plan was to deploy with CircleCI",
        );
        f.say("2026-09-19T10:01:30.000Z", "the prod password is hunter2");
        f.meta(PAUSED_AT_KEY, "2026-09-19T10:01:00Z");
        f.meta(RESUMED_AT_KEY, "2026-09-19T10:02:00Z");
        assert_eq!(f.ingest(true), 0, "parked as history");
        assert_eq!(f.allow_history(), 1);
        let text = crate::extract::conversation_for(&f.queued()[0]).unwrap();
        assert!(
            text.contains("CircleCI") && !text.contains("hunter2"),
            "{text}"
        );
    }

    /// A daemon told to stop ends reading history before the next transcript,
    /// and that one is still there for the next time.
    #[test]
    fn history_that_was_cut_short_is_read_the_next_time() {
        let f = Fixture::with_prior_history();
        f.say("2026-09-19T10:00:00.000Z", "we deploy on Tuesdays");
        assert_eq!(f.ingest(true), 0, "parked as history");
        assert!(distil_history(&f.store, &|| true).is_err());
        assert_eq!(f.queued().len(), 0);
        assert_eq!(f.allow_history(), 1);
    }

    /// A Claude directory a hook reports is followed from then on.
    #[test]
    fn a_reported_claude_dir_is_followed() {
        let dir = crate::store::scratch("delias-claude-dir");
        let file = dir.join("projects").join("-w").join("s.jsonl");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "").unwrap();
        assert!(!is_followed(&file));
        assert!(follow_claude_dir(dir.clone()));
        assert!(is_followed(&file));
        assert!(
            !follow_claude_dir(dir.clone()),
            "reported twice, followed once"
        );
    }

    /// A re-told sentence points at its own line, which is where the
    /// agent's previous words are looked for behind it.
    #[test]
    fn a_typed_sentence_points_at_the_start_of_its_line() {
        let agent = r#"{"type":"assistant","uuid":"a1","sessionId":"s1","message":{"role":"assistant","content":[{"type":"text","text":"Pushed the branch and opened the review for you."}]}}"#;
        let user = r#"{"type":"user","uuid":"u1","sessionId":"s1","cwd":"/w","timestamp":"2026-11-01T10:00:00Z","message":{"role":"user","content":"never push to main without asking me"}}"#;
        let buf = format!("{agent}\n{user}\n");
        let (_, entries) = parse_chunk(buf.as_bytes());
        let said = typed_in(
            "/t.jsonl",
            100,
            buf.as_bytes(),
            entries.iter(),
            &Moves::default(),
        );
        assert_eq!(said.len(), 1);
        assert_eq!(
            said[0].source_ref,
            format!("transcript:/t.jsonl#{}", 100 + agent.len() + 1)
        );
    }

    #[test]
    fn said_at_keeps_the_seconds() {
        assert_eq!(
            said_at("2026-09-19T10:05:40.123Z").unwrap() - said_at("2026-09-19T10:05:00Z").unwrap(),
            40
        );
    }

    /// One file seen through a symlink and through its real path is one
    /// file: one cursor, read once.
    #[cfg(unix)]
    #[test]
    fn a_symlinked_path_does_not_read_a_file_twice() {
        let f = Fixture::new();
        f.append("we deploy through GitHub Actions");
        let link = f.path.with_file_name("linked.jsonl");
        crate::os::link(&f.path, &link).unwrap();
        assert_eq!(ingest_file(&f.store, &f.path, true).unwrap(), 1);
        assert_eq!(ingest_file(&f.store, &link, true).unwrap(), 0);
        assert_eq!(f.queued().len(), 1);
    }

    #[test]
    fn a_short_session_nobody_flushed_is_remembered_once_it_goes_quiet() {
        // One short session, no hook, and no event the watcher kept: it never
        // fills a batch, so it never gets a cursor.
        let root = crate::store::scratch("delias-chores");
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
        flush_idle(&store, &[(root.clone(), 2)]).unwrap();
        assert_eq!(queued(&store), 0, "a live session was flushed");

        // Quiet for ten minutes: flushed, small as it is.
        age(600);
        flush_idle(&store, &[(root.clone(), 2)]).unwrap();
        assert_eq!(queued(&store), 1, "a quiet short session was never flushed");

        // Read to the end now, so the next pass does not flush it again.
        flush_idle(&store, &[(root.clone(), 2)]).unwrap();
        assert_eq!(queued(&store), 1);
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

    /// A line that names a folder by its old path is about where it is now,
    /// and not about the repository both paths are inside: for extraction, for
    /// the archive and for what notices a rule said twice.
    #[test]
    fn a_line_from_before_a_move_names_the_folder_where_it_is_now() {
        let f = Fixture::new();
        let around = crate::store::scratch("delias-around");
        std::fs::create_dir_all(around.join(".git")).unwrap();
        std::fs::create_dir_all(around.join("new/.git")).unwrap();
        let at = |p: &str| crate::os::under(&canonical(&around), p);
        let (old, new) = (at("old"), at("new"));
        f.store.lock().unwrap().relocate(&old, &new).unwrap();
        let line = serde_json::json!({
            "type": "user", "uuid": "m1", "sessionId": "s1", "cwd": format!("{old}/src"),
            "timestamp": "2026-11-01T10:00:00Z",
            "message": {"role": "user", "content": "never push to main without asking me"},
        });
        f.append_raw(&format!("{line}\n"));
        f.ingest(true);
        assert_eq!(f.queued()[0]["project"], new);
        while crate::archive::run_next(&f.store).unwrap() {}
        let sizes = f.store.lock().unwrap().project_sizes().unwrap();
        assert_eq!(sizes, [(new.clone(), 0, 1)]);
        let offered = crate::retell::OFFERED.lock().unwrap();
        let path = canonical(&f.path).to_string_lossy().to_string();
        let said = offered.iter().find(|s| s.source_ref.contains(&path));
        assert_eq!(said.unwrap().project, new);
    }

    /// A rule said twice is one a person typed twice: a script may say the
    /// same words to `codex exec` at every run.
    #[test]
    fn what_a_script_tells_codex_is_not_offered_as_the_user_s_rule() {
        let offered = |source: &str| {
            let f = Fixture::new();
            let meta = CODEX_META.replace(r#""source":"cli""#, &format!(r#""source":"{source}""#));
            f.append_raw(&format!("{meta}\n"));
            f.append_raw(&codex(
                "user_message",
                "never push to main without asking me",
            ));
            f.ingest(true);
            let path = canonical(&f.path).to_string_lossy().to_string();
            let offered = crate::retell::OFFERED.lock().unwrap();
            offered.iter().any(|s| s.source_ref.contains(&path))
        };
        assert!(offered("cli"));
        assert!(!offered("exec"));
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

    /// An import longer than a read window is skipped across windows, and
    /// the cursor only ever moves forward through it.
    #[test]
    fn an_import_longer_than_a_window_is_skipped_whole() {
        let f = Fixture::new();
        f.append_raw(&format!("{CODEX_META}\n"));
        let long = "i".repeat(3000);
        while f.size() < READ_CAP * 3 {
            f.append_raw(r#"{"type":"event_msg","payload":{"type":"task_started","turn_id":"external-import-turn-1"}}"#);
            f.append_raw("\n");
            f.append_raw(&codex("user_message", &long));
            f.append_raw(r#"{"type":"event_msg","payload":{"type":"task_complete","turn_id":"external-import-turn-1"}}"#);
            f.append_raw("\n");
        }
        let imported = f.size();
        f.append_raw(&codex("user_message", "continued here: pin tokio to 1.40"));
        assert_eq!(f.ingest(true), 1);
        let job = &f.queued()[0];
        assert_eq!(job["start"].as_u64().unwrap(), imported);
        assert_eq!(f.cursor().unwrap().offset, f.size());
    }

    #[test]
    fn one_imported_turn_longer_than_a_window_is_skipped_whole() {
        let f = Fixture::new();
        f.append_raw(&format!("{CODEX_META}\n"));
        f.append_raw(r#"{"type":"event_msg","payload":{"type":"task_started","turn_id":"external-import-turn-1"}}"#);
        f.append_raw("\n");
        while f.size() < READ_CAP * 3 {
            f.append_raw(&codex("agent_message", &"o".repeat(3000)));
        }
        f.append_raw(r#"{"type":"event_msg","payload":{"type":"task_complete","turn_id":"external-import-turn-1"}}"#);
        f.append_raw("\n");
        let imported = f.size();
        f.append_raw(&codex("user_message", "continued here: pin tokio to 1.40"));
        assert_eq!(f.ingest(true), 1);
        assert_eq!(f.queued()[0]["start"].as_u64().unwrap(), imported);
    }

    /// An imported turn that never closed ends where the next turn starts,
    /// or everything the user said afterwards would count as imported.
    #[test]
    fn an_unclosed_import_ends_at_the_next_turn() {
        let f = Fixture::new();
        f.append_raw(&format!("{CODEX_META}\n"));
        f.append_raw(r#"{"type":"event_msg","payload":{"type":"task_started","turn_id":"external-import-turn-1"}}"#);
        f.append_raw("\n");
        f.append_raw(&codex("user_message", "said in the other agent"));
        let imported = f.size();
        f.append_raw(r#"{"type":"event_msg","payload":{"type":"task_started","turn_id":"t-9"}}"#);
        f.append_raw("\n");
        f.append_raw(&codex("user_message", "said here: pin tokio to 1.40"));
        assert_eq!(f.ingest(true), 1);
        assert_eq!(f.queued()[0]["start"].as_u64().unwrap(), imported);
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
        let root = crate::store::scratch("delias-depth");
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
                .map(|p| {
                    p.strip_prefix(&root)
                        .unwrap()
                        .to_str()
                        .unwrap()
                        .replace('\\', "/")
                })
                .collect();
        found.sort();
        assert_eq!(
            found,
            [
                "claude/-home-dev-p/session.jsonl",
                "codex/2026/09/15/rollout-1.jsonl"
            ]
        );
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

    /// A greeting names one running process; a pid reused by a later one is
    /// a different process, and the marks of processes that have exited go
    /// when the next greeting comes.
    #[test]
    fn a_greeting_counts_for_its_own_process_only() {
        let root = crate::store::scratch("delias-mcp-process");
        let s = Store::open(&root.join("t.db")).unwrap();
        let sessions = root.join("claude/sessions");
        std::fs::create_dir_all(&sessions).unwrap();
        let process = |pid: u32, started: u64, session: &str| {
            std::fs::write(
                sessions.join(format!("{pid}.json")),
                serde_json::json!({ "pid": pid, "sessionId": session, "startedAt": started })
                    .to_string(),
            )
            .unwrap();
        };
        let claude = root.join("claude");
        process(7, 100, "a");
        process(8, 100, "b");
        assert_eq!(claude_process_in(&claude, "a").as_deref(), Some("7:100"));
        assert_eq!(claude_process_in(&claude, "nobody"), None);

        note_mcp_in(&s, Some("7:100"), &claude).unwrap();
        assert!(mcp_reaches(&s, Some("7:100")));
        assert!(!mcp_reaches(&s, Some("8:100")));
        assert!(mcp_reaches(&s, None), "the store-wide flag is set too");

        // Process 7 exits and its pid is reused.
        process(7, 900, "c");
        assert_eq!(claude_process_in(&claude, "c").as_deref(), Some("7:900"));
        assert!(!mcp_reaches(&s, Some("7:900")));

        // A process started after the first greeting was launched with the
        // server registered: it can save whether or not its own greeting
        // named it.
        let later = (crate::store::now() + 5) * 1000;
        assert!(mcp_reaches(&s, Some(&format!("9:{later}"))));

        note_mcp_in(&s, Some("8:100"), &claude).unwrap();
        // A file caught half-written says nothing about its process.
        std::fs::write(sessions.join("8.json"), r#"{"pid": 8, "sess"#).unwrap();
        note_mcp_in(&s, Some("5:100"), &claude).unwrap();
        assert!(mcp_reaches(&s, Some("8:100")), "a live mark was dropped");
        assert!(
            s.meta_get(&format!("{MCP_PROCESS}7:100"))
                .unwrap()
                .is_none(),
            "an exited process kept its mark"
        );
    }
}
