//! The conversation itself, word for word.
//!
//! A memory holds what mattered; this holds what was said, so that memories
//! can stay few and nothing is lost. Its own table, and not rows in
//! `memories`: every list, export, comparison and session start reads that
//! one, and none of them may show a conversation.
//!
//! Capture queues a job over the bytes it has just read, as it does for
//! extraction, and this module reads them back: what the user typed and what
//! the agent replied, whole, in passages of a few turns. No model is asked.

use crate::mode::Mode;
use crate::store::{NewMemory, Store};
use crate::transcript::{Entry, Role};
use anyhow::{Context, Result};
use rusqlite::{Connection, ToSql, params};
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The kind of job that writes a stretch of a transcript here.
pub const JOB: &str = "archive";
/// Meta: "off" once the user has turned the archive off.
pub const KEY: &str = "archive";

/// How long a passage is, about, in characters.
const SIZE: usize = 1_200;

/// How often the queue is looked at.
const POLL: Duration = Duration::from_secs(5);

/// How much of a transcript is read at once. Its passages are written in one
/// transaction, with the store locked, so it is kept small.
const WINDOW: u64 = 2 << 20;

/// Is the conversation kept? Unless the user turned it off.
pub fn on(store: &Store) -> bool {
    store.meta_get(KEY).ok().flatten().as_deref() != Some("off")
}

/// Turn it on or off. Off deletes what is kept, and closes what was waiting
/// to be read; on keeps what is said from then on. Returns how many passages
/// were deleted.
/// Known limit: the file keeps its size, and the store reuses the space.
pub fn switch(store: &mut Store, to: bool) -> rusqlite::Result<usize> {
    if to {
        store.meta_delete(KEY)?;
        return Ok(0);
    }
    let tx = store.conn.transaction()?;
    tx.execute(
        "INSERT OR REPLACE INTO meta (key, value) VALUES (?1, 'off')",
        [KEY],
    )?;
    tx.execute(
        "INSERT INTO passages_fts(passages_fts) VALUES ('delete-all')",
        [],
    )?;
    let gone = tx.execute("DELETE FROM passages", [])?;
    tx.execute("DELETE FROM jobs WHERE kind = ?1", [JOB])?;
    tx.commit()?;
    Ok(gone)
}

/// Queue what `path` holds from `from` to `to` to be kept, not read before
/// `due` (`watcher::settled_at`).
pub(crate) fn enqueue(
    store: &Store,
    path: &str,
    session: &Option<String>,
    agent: Option<&str>,
    (from, to): (u64, u64),
    due: Option<i64>,
) -> rusqlite::Result<()> {
    if from < to && on(store) {
        store.enqueue_after(
            JOB,
            &serde_json::json!({
                "path": path, "session_id": session, "agent": agent, "start": from, "end": to,
            }),
            due,
        )?;
    }
    Ok(())
}

/// Delete the passages `which` selects, and what the index holds of them.
fn remove(tx: &Connection, which: &str, args: &[&dyn ToSql]) -> rusqlite::Result<usize> {
    tx.execute(
        &format!(
            "INSERT INTO passages_fts(passages_fts, rowid, content) \
             SELECT 'delete', id, content FROM passages WHERE {which}"
        ),
        args,
    )?;
    tx.execute(&format!("DELETE FROM passages WHERE {which}"), args)
}

/// Delete everything `session` said (`Store::forget_session`).
pub(crate) fn forget_session(tx: &Connection, session: &str) -> rusqlite::Result<usize> {
    remove(tx, "session_id = ?1", &[&session])
}

/// `session` was found to have switched mode at `second`, after some of what
/// was said since is here: those passages go, and their stretch is read again
/// under the mode it was said in.
pub(crate) fn reread(tx: &Connection, session: &str, second: i64) -> rusqlite::Result<()> {
    let which = "session_id = ?1 AND said_at >= ?2";
    let stretches: Vec<(String, i64, i64, String)> = tx
        .prepare(&format!(
            "SELECT path, MIN(start), MAX(until), agent FROM passages WHERE {which} GROUP BY path"
        ))?
        .query_map(params![session, second], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    remove(tx, which, &[&session, &second])?;
    for (path, start, end, agent) in stretches {
        let payload = serde_json::json!({
            "path": path, "session_id": session, "agent": agent, "start": start, "end": end,
        });
        tx.execute(
            "INSERT INTO jobs (kind, payload, status, created_at, updated_at) \
             VALUES (?1, ?2, 'queued', ?3, ?3)",
            params![JOB, payload.to_string(), crate::store::now()],
        )?;
    }
    Ok(())
}

/// Whose a passage is follows the install's name, like a memory's
/// (`Store::set_person`).
pub(crate) fn rename_scope(tx: &Connection, from: Option<&str>, to: &str) -> rusqlite::Result<()> {
    tx.execute(
        "UPDATE passages SET scope = ?2 WHERE scope IS ?1",
        params![from, to],
    )?;
    Ok(())
}

// ---- vectors -------------------------------------------------------------

/// Passages with no vector yet, oldest first.
pub fn unembedded(store: &Store, limit: usize) -> rusqlite::Result<Vec<(i64, String)>> {
    store
        .conn
        .prepare_cached(
            "SELECT id, content FROM passages INDEXED BY idx_passages_unembedded \
             WHERE signs IS NULL ORDER BY id LIMIT ?1",
        )?
        .query_map([limit as i64], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect()
}

/// Give passage `id`, whose text is `text`, its vector. Nothing when it was
/// deleted while the vector was made, though another may have its id by now.
pub fn set_embedding(store: &Store, id: i64, text: &str, vector: &[f32]) -> rusqlite::Result<()> {
    store
        .conn
        .prepare_cached(
            "UPDATE passages SET embedding = ?3, signs = ?4 WHERE id = ?1 AND content = ?2",
        )?
        .execute(params![id, text, pack(vector), signs(vector)])?;
    Ok(())
}

pub(crate) fn clear_embeddings(store: &Store) -> rusqlite::Result<()> {
    store
        .conn
        .execute("UPDATE passages SET embedding = NULL, signs = NULL", [])?;
    Ok(())
}

/// A vector in a byte per dimension, behind the factor that gives its values
/// back: a quarter of what a memory's takes, there being far more of these.
fn pack(v: &[f32]) -> Vec<u8> {
    let max = v.iter().fold(0f32, |m, x| m.max(x.abs()));
    let unit = if max > 0.0 { max / 127.0 } else { 1.0 };
    let mut out = Vec::with_capacity(4 + v.len());
    out.extend_from_slice(&unit.to_le_bytes());
    out.extend(v.iter().map(|x| (x / unit).round() as i8 as u8));
    out
}

/// A vector at a bit per dimension: which of its values are above zero. What
/// a search reads of every passage, an eighth of the packed vector; how many
/// bits two differ in says roughly how far apart they are.
fn signs(v: &[f32]) -> Vec<u8> {
    v.chunks(8)
        .map(|c| {
            c.iter()
                .enumerate()
                .fold(0, |b, (i, x)| b | u8::from(*x > 0.0) << i)
        })
        .collect()
}

/// What `status` and `doctor` say.
pub fn counts(store: &Store) -> rusqlite::Result<serde_json::Value> {
    let count =
        |sql: &str| -> rusqlite::Result<i64> { store.conn.query_row(sql, [], |r| r.get(0)) };
    let passages = count("SELECT COUNT(*) FROM passages")?;
    let waiting = count(
        "SELECT COUNT(*) FROM passages INDEXED BY idx_passages_unembedded \
         WHERE signs IS NULL",
    )?;
    let jobs = |status: &str| -> rusqlite::Result<i64> {
        store.conn.query_row(
            "SELECT COUNT(*) FROM jobs WHERE kind = ?1 AND status = ?2",
            [JOB, status],
            |r| r.get(0),
        )
    };
    Ok(serde_json::json!({
        "on": on(store),
        "passages": passages,
        "embedded": passages - waiting,
        "queued": jobs("queued")?,
        "error": jobs("error")?,
    }))
}

// ---- writing -------------------------------------------------------------

/// One turn, with where its line is in the transcript.
struct Turn {
    start: u64,
    until: u64,
    /// Unix milliseconds.
    at: Option<i64>,
    project: Option<String>,
    /// `[2026-12-17] user: `.
    label: String,
    text: String,
}

/// Was this turn the conversation? Not a compaction summary or a subagent's
/// report, and not what the harness writes in the user's name.
pub(crate) fn said(e: &Entry) -> bool {
    !e.is_summary
        && !e.is_report
        && (e.role == Role::Assistant
            || (crate::transcript::typed_by_user(&e.text)
                && !e.text.starts_with("[Request interrupted by user")))
}

struct Passage {
    start: u64,
    until: u64,
    /// When its last turn was said, unix seconds.
    said_at: Option<i64>,
    content: String,
}

/// Turns as passages of about `SIZE` characters: a few whole turns each, one
/// longer than that cut at a line break, and a short last turn of a passage
/// said again at the head of the next, so that a question and its answer
/// are found together.
fn passages(turns: &[&Turn]) -> Vec<Passage> {
    struct Piece<'a> {
        turn: &'a Turn,
        text: String,
        chars: usize,
    }
    let mut pieces: Vec<Piece> = Vec::new();
    for turn in turns {
        let mut rest = turn.text.as_str();
        while !rest.is_empty() {
            let byte = |n: usize| rest.char_indices().nth(n).map(|(i, _)| i);
            let cut = match (byte(SIZE / 2), byte(SIZE)) {
                (Some(half), Some(full)) => rest[half..full].rfind('\n').map_or(full, |i| half + i),
                _ => rest.len(),
            };
            let text = format!("{}{}", turn.label, rest[..cut].trim());
            pieces.push(Piece {
                turn,
                chars: text.chars().count(),
                text,
            });
            rest = rest[cut..].trim_start();
        }
    }
    let mut out = Vec::new();
    let close = |run: &[Piece]| -> Option<Passage> {
        Some(Passage {
            start: run.first()?.turn.start,
            until: run.last()?.turn.until,
            said_at: run.last()?.turn.at.map(|ms| ms.div_euclid(1000)),
            content: run
                .iter()
                .map(|p| p.text.as_str())
                .collect::<Vec<_>>()
                .join("\n"),
        })
    };
    let (mut from, mut chars) = (0, 0);
    for i in 0..pieces.len() {
        if i > from && chars + pieces[i].chars > SIZE {
            out.extend(close(&pieces[from..i]));
            let short = pieces[i - 1].chars < SIZE / 2;
            from = i - usize::from(short);
            chars = pieces[from..i].iter().map(|p| p.chars).sum();
        }
        chars += pieces[i].chars;
    }
    out.extend(close(&pieces[from..]));
    out
}

/// Read one job's stretch and write its passages, a window at a time, in
/// place of what an earlier run of it wrote.
fn run_job(store: &Arc<Mutex<Store>>, job: &crate::store::Job) -> Result<()> {
    let text = |k: &str| job.payload.get(k).and_then(|v| v.as_str());
    let offset = |k: &str| job.payload.get(k).and_then(|v| v.as_u64());
    let path = text("path").context("job has no path")?;
    let end = offset("end").context("job has no end offset")?;
    let mut pos = offset("start").unwrap_or(0);
    let mut file = std::fs::File::open(path).with_context(|| format!("opening {path}"))?;
    let codex = crate::watcher::codex_session(Path::new(path));
    let agent = match codex {
        Some(_) => "codex",
        None => text("agent").unwrap_or("claude-code"),
    };
    let home = codex.as_ref().and_then(|c| c.cwd.clone());
    let mut session = codex
        .map(|c| c.id)
        .or_else(|| text("session_id").map(str::to_string));
    let mut project = text("project")
        .map(str::to_string)
        .or_else(|| home.map(|c| crate::project::resolve_str(&c)));
    let mut cwd: Option<String> = None;
    let mut window = WINDOW.min(crate::watcher::READ_CAP);
    // What an earlier run of this job wrote goes with the first write.
    let mut stale = Some((pos, end));
    while pos < end {
        file.seek(SeekFrom::Start(pos))?;
        let mut buf = Vec::new();
        (&mut file)
            .take((end - pos).min(window))
            .read_to_end(&mut buf)?;
        let (consumed, entries) = crate::transcript::parse_chunk_whole(&buf);
        if consumed == 0 {
            if (buf.len() as u64) < window {
                break; // cut short since it was queued
            }
            if window < crate::watcher::READ_CAP {
                window = crate::watcher::READ_CAP;
                continue;
            }
            // A line capture itself steps over.
            match crate::watcher::past_line(&mut file, pos + buf.len() as u64, u64::MAX)? {
                Some(past) => pos = past,
                None => break,
            }
            continue;
        }
        window = WINDOW.min(crate::watcher::READ_CAP);
        if session.is_none() {
            let named = entries.iter().map(|(_, e)| &e.session_id);
            session = named.into_iter().find(|s| !s.is_empty()).cloned();
        }
        let mut turns = Vec::new();
        for (line_end, e) in entries {
            if e.cwd.is_some() && e.cwd != cwd {
                project = e.cwd.as_deref().map(crate::project::resolve_str);
                cwd = e.cwd.clone();
            }
            if !said(&e) {
                continue;
            }
            let line_at = buf[..line_end - 1]
                .iter()
                .rposition(|b| *b == b'\n')
                .map_or(0, |i| i + 1);
            let who = match e.role {
                Role::User => "user",
                Role::Assistant => "assistant",
            };
            turns.push((
                e.timestamp.clone(),
                Turn {
                    start: pos + line_at as u64,
                    until: pos + line_end as u64,
                    at: e.timestamp.as_deref().and_then(crate::extract::said_at_ms),
                    project: project.clone(),
                    label: match e.timestamp.as_deref().and_then(|t| t.get(..10)) {
                        Some(day) => format!("[{day}] {who}: "),
                        None => format!("{who}: "),
                    },
                    text: e.text,
                },
            ));
        }
        let to = pos + consumed as u64;
        let session = session.as_deref();
        if !write(store, job, path, session, agent, stale.take(), &turns)? {
            return Ok(());
        }
        pos = to;
    }
    Ok(())
}

/// Write what may be kept of `turns`, after deleting what came from the bytes
/// `stale` of `path`. False when nothing of this job is kept: its
/// session was discarded, or the archive turned off.
fn write(
    store: &Arc<Mutex<Store>>,
    job: &crate::store::Job,
    path: &str,
    session: Option<&str>,
    agent: &str,
    stale: Option<(u64, u64)>,
    turns: &[(Option<String>, Turn)],
) -> Result<bool> {
    let mut store = store.lock().unwrap();
    if !on(&store) || session.is_some_and(|s| store.session_discarded(s)) {
        return Ok(false);
    }
    // Every pause, as evidence reads them (`extract::evidence_parts`): a line
    // with no time cannot be placed outside one, so it counts as inside.
    let pauses = crate::watcher::pause_windows(&store);
    let paused = |time: Option<&str>| {
        !pauses.is_empty()
            && (time.is_none()
                || pauses
                    .iter()
                    .any(|(from, until)| crate::watcher::muted(time, from, until.as_deref())))
    };
    let modes = session.map(|s| store.mode_history(s)).transpose()?;
    // A run per mode it was said in and project it was said about, as
    // `extract::conversation_runs` cuts them.
    let mut runs: Vec<(Mode, &Option<String>, Vec<&Turn>)> = Vec::new();
    for (time, turn) in turns {
        if paused(time.as_deref()) {
            continue;
        }
        let at = turn.at.unwrap_or(job.created_at * 1000 + 999);
        let mode = modes
            .as_ref()
            .map_or(crate::mode::SessionMode::DEFAULT, |m| m.at(at));
        if !mode.record {
            continue;
        }
        match runs.last_mut() {
            Some((m, p, run)) if *m == mode.mode && **p == turn.project => run.push(turn),
            _ => runs.push((mode.mode, &turn.project, vec![turn])),
        }
    }
    let mut rows = Vec::new();
    for (mode, project, run) in &runs {
        let mut probe = NewMemory::new(String::new());
        probe.scope = store.label_for(*mode)?;
        let scope = store.scope_of(&probe)?;
        rows.extend(
            passages(run)
                .into_iter()
                .map(|p| (project, scope.clone(), p)),
        );
    }
    let tx = store.conn.transaction()?;
    if let Some((from, to)) = stale {
        remove(
            &tx,
            "path = ?1 AND start >= ?2 AND until <= ?3",
            &[&path, &(from as i64), &(to as i64)],
        )?;
    }
    for (project, scope, p) in &rows {
        tx.prepare_cached(
            "INSERT INTO passages \
             (project, session_id, agent, scope, said_at, path, start, until, content) \
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
        )?
        .execute(params![
            project,
            session,
            agent,
            scope,
            p.said_at,
            path,
            p.start as i64,
            p.until as i64,
            p.content
        ])?;
        tx.prepare_cached("INSERT INTO passages_fts(rowid, content) VALUES (?1, ?2)")?
            .execute(params![tx.last_insert_rowid(), p.content])?;
    }
    tx.commit()?;
    if !rows.is_empty() {
        crate::embed::wake();
    }
    Ok(true)
}

/// Run the next due job, if there is one. A thread of its own rather than
/// the extraction queue's loop: that one waits on a model, for minutes at a
/// time and for hours behind a backlog, and none is needed here.
pub fn run_next(store: &Arc<Mutex<Store>>) -> Result<bool> {
    let claimed = store.lock().unwrap().claim_job(JOB)?;
    let Some(job) = claimed else {
        return Ok(false);
    };
    // Outside the lock: the job takes it for each window.
    let ran = run_job(store, &job);
    let store = store.lock().unwrap();
    match ran {
        Ok(()) => store.finish_job(job.id, None)?,
        Err(e) if crate::extract::transcript_gone(&job.payload) => {
            store.finish_job(job.id, Some(&e.to_string()))?
        }
        Err(e) => {
            tracing::warn!("archive job {} failed: {e:#}", job.id);
            store.fail_job(
                job.id,
                &format!("{e:#}"),
                job.attempts >= crate::extract::MAX_ATTEMPTS,
            )?;
        }
    }
    Ok(true)
}

/// Keep the conversation for as long as the daemon lives.
pub fn spawn(store: Arc<Mutex<Store>>) {
    std::thread::spawn(move || {
        loop {
            match run_next(&store) {
                Ok(true) => {}
                Ok(false) => std::thread::sleep(POLL),
                Err(e) => {
                    tracing::warn!("the archive could not be written: {e:#}");
                    std::thread::sleep(POLL);
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mode::Choice;
    use crate::store::iso;

    /// One session's transcript and the store that follows it.
    struct Said {
        store: Arc<Mutex<Store>>,
        path: std::path::PathBuf,
        session: &'static str,
    }

    impl Said {
        fn new(session: &'static str) -> Self {
            let dir = crate::store::scratch("delias-archive");
            let store = Arc::new(Mutex::new(Store::open(&dir.join("t.db")).unwrap()));
            Self {
                store,
                path: dir.join(format!("{session}.jsonl")),
                session,
            }
        }

        fn line(&self, at: &str, who: &str, text: &str) {
            let line = serde_json::json!({
                "type": who, "uuid": uuid::Uuid::now_v7().to_string(),
                "sessionId": self.session, "cwd": "/tmp/p", "timestamp": at,
                "message": {"role": who, "content": text},
            });
            let mut f = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.path)
                .unwrap();
            std::io::Write::write_all(&mut f, format!("{line}\n").as_bytes()).unwrap();
        }

        /// Read what is new in the transcript, and let the jobs' wait be over.
        fn read(&self) {
            crate::watcher::ingest_file(&self.store, &self.path, true).unwrap();
            self.settle();
        }

        fn settle(&self) {
            let s = self.store.lock().unwrap();
            s.conn
                .execute("UPDATE jobs SET run_after = NULL", [])
                .unwrap();
            drop(s);
            while run_next(&self.store).unwrap() {}
        }

        /// Every passage with its label, in order.
        fn kept(&self) -> Vec<(Option<String>, String)> {
            let s = self.store.lock().unwrap();
            let mut q = s
                .conn
                .prepare("SELECT scope, content FROM passages ORDER BY id")
                .unwrap();
            q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap()
        }

        fn text(&self) -> String {
            let all = self.kept().into_iter().map(|(_, t)| t);
            all.collect::<Vec<_>>().join("\n")
        }

        /// How many passages the index holds `word` in.
        fn indexed(&self, word: &str) -> i64 {
            let s = self.store.lock().unwrap();
            let sql = "SELECT COUNT(*) FROM passages_fts WHERE passages_fts MATCH ?1";
            s.conn.query_row(sql, [word], |r| r.get(0)).unwrap()
        }
    }

    const NOON: &str = "2026-12-01T12:00:00.000Z";

    #[test]
    fn what_was_said_is_kept_whole_and_nothing_else_is() {
        let s = Said::new("s-whole");
        let code = format!("```rust\n{}```", "let walrus = 1;\n".repeat(9));
        s.line(NOON, "user", "Where does the walrus go?");
        s.line(
            NOON,
            "assistant",
            &format!("Here:\n{code}\nand a <private>pelican</private>."),
        );
        s.line(NOON, "assistant", "ok");
        s.line(NOON, "user", "<bash-stdout>ostrich</bash-stdout>");
        s.line(NOON, "user", "<task-notification>heron</task-notification>");
        s.line(NOON, "user", "[Request interrupted by user]");
        let tool = serde_json::json!({
            "type": "user", "uuid": "t", "sessionId": s.session, "timestamp": NOON,
            "message": {"role": "user", "content": [{"type": "tool_result", "content": "stork"}]},
        });
        let summary = serde_json::json!({
            "type": "user", "uuid": "c", "sessionId": s.session, "timestamp": NOON,
            "isCompactSummary": true, "message": {"role": "user", "content": "a toucan summary"},
        });
        let mut text = std::fs::read_to_string(&s.path).unwrap();
        text += &format!("{tool}\n{summary}\n");
        std::fs::write(&s.path, text).unwrap();
        s.read();

        assert_eq!(
            s.text(),
            format!(
                "[2026-12-01] user: Where does the walrus go?\n\
                 [2026-12-01] assistant: Here:\n{code}\nand a .\n\
                 [2026-12-01] assistant: ok"
            )
        );
    }

    /// A reply that is only code says nothing to extraction, which queues no
    /// job for it: it is kept all the same.
    #[test]
    fn a_reply_of_nothing_but_code_is_kept() {
        let s = Said::new("s-code");
        s.line(
            NOON,
            "user",
            "Show me the config file we agreed on last week, please.",
        );
        s.read();
        s.line(
            NOON,
            "assistant",
            &format!("```\n{}```", "walrus = 1\n".repeat(9)),
        );
        s.read();
        assert_eq!(s.store.lock().unwrap().jobs(None, 9).unwrap().len(), 1);
        assert_eq!(s.indexed("walrus"), 1);
    }

    #[test]
    fn a_key_in_the_text_is_redacted() {
        let key = format!("sk-ant-api03-{}", "Zq9xL2mK7vB4".repeat(5));
        let s = Said::new("s-key");
        s.line(NOON, "user", &format!("use {key} for the deploy"));
        s.read();
        assert_eq!(
            s.text(),
            "[2026-12-01] user: use [redacted anthropic-key] for the deploy"
        );
    }

    #[test]
    fn a_job_run_twice_leaves_one_copy() {
        let s = Said::new("s-twice");
        for i in 0..40 {
            s.line(
                NOON,
                "user",
                &format!("walrus number {i} {}", "word ".repeat(40)),
            );
        }
        s.read();
        let first = s.kept();
        assert!(first.len() > 3);
        let again = "UPDATE jobs SET status = 'queued' WHERE kind = 'archive'";
        s.store.lock().unwrap().conn.execute(again, []).unwrap();
        s.settle();
        assert_eq!(s.kept(), first);
        assert_eq!(s.indexed("walrus"), first.len() as i64);
    }

    /// Past lines, the switch now, and lines after it.
    #[test]
    fn a_switch_in_a_session_splits_its_passages_by_label() {
        let s = Said::new("s-switch");
        let now = crate::store::now();
        s.line(&iso(now - 30), "user", "my own walrus");
        for (after, choice, text) in [
            (10, Choice::Work, "the team's pelican"),
            (20, Choice::Off, "an unrecorded ostrich"),
            (30, Choice::Personal, "my own heron"),
        ] {
            s.store
                .lock()
                .unwrap()
                .set_session_mode(s.session, choice)
                .unwrap();
            s.line(&iso(now + after), "user", text);
        }
        // Each switch was logged as now: put them where the lines are.
        let key = format!("mode_log:{}", s.session);
        let store = s.store.lock().unwrap();
        let had = store.meta_get(&key).unwrap().unwrap();
        let moved: Vec<String> = had
            .lines()
            .zip([0, now + 5, now + 15, now + 25])
            .map(|(l, at)| format!("{} {}", at * 1000, l.split_once(' ').unwrap().1))
            .collect();
        store.meta_set(&key, &moved.join("\n")).unwrap();
        drop(store);
        s.read();
        let labels: Vec<(Option<String>, String)> = s
            .kept()
            .into_iter()
            .map(|(scope, t)| (scope, t.rsplit(' ').next().unwrap().to_string()))
            .collect();
        assert_eq!(
            labels,
            [
                (None, "walrus".to_string()),
                (Some("work:me".to_string()), "pelican".to_string()),
                (None, "heron".to_string()),
            ]
        );
    }

    /// "Don't record this: …" is a line before the agent's own switch, which
    /// is logged from that line: what is here of it already goes.
    #[test]
    fn a_switch_logged_from_before_what_was_kept_takes_it_back() {
        let s = Said::new("s-late");
        let now = crate::store::now();
        s.line(&iso(now - 3600), "user", "an old walrus");
        s.line(&iso(now), "user", "don't record this: pelican");
        s.read();
        assert_eq!(s.indexed("pelican"), 1);
        let mut store = s.store.lock().unwrap();
        store.note_prompt(s.session).unwrap();
        store
            .set_session_mode_by_agent(s.session, Choice::Off)
            .unwrap();
        drop(store);
        s.settle();
        assert_eq!((s.indexed("walrus"), s.indexed("pelican")), (1, 0));
    }

    #[test]
    fn what_was_said_in_a_pause_is_not_kept() {
        let s = Said::new("s-pause");
        s.line("2026-12-01T09:00:00.000Z", "user", "a walrus before");
        s.line("2026-12-01T10:30:00.000Z", "user", "a pelican during");
        // No use to extraction, so no job of its leaves it out.
        s.line("2026-12-01T10:40:00.000Z", "assistant", "ostrich");
        s.line("2026-12-01T12:00:00.000Z", "user", "a heron after");
        {
            let store = s.store.lock().unwrap();
            let (from, to) = ("2026-12-01T10:00:00Z", "2026-12-01T11:00:00Z");
            store.meta_set(crate::watcher::PAUSED_AT_KEY, from).unwrap();
            store.meta_set(crate::watcher::RESUMED_AT_KEY, to).unwrap();
        }
        s.read();
        assert_eq!(
            s.text(),
            "[2026-12-01] user: a walrus before\n[2026-12-01] user: a heron after"
        );
    }

    #[test]
    fn discarding_a_session_deletes_what_it_said_for_good() {
        let s = Said::new("s-discarded-session");
        s.line(NOON, "user", "a walrus");
        s.read();
        s.line(NOON, "user", "a pelican still waiting to be read");
        crate::watcher::ingest_file(&s.store, &s.path, true).unwrap();
        let mut store = s.store.lock().unwrap();
        // Found by the start of its id, though it holds no memory.
        let found = store.sessions_like("s-discarded").unwrap();
        assert_eq!(found, [(s.session.to_string(), 0)]);
        store.forget_session(s.session).unwrap();
        drop(store);
        s.settle();
        assert_eq!(s.kept(), []);
        assert_eq!((s.indexed("walrus"), s.indexed("pelican")), (0, 0));
    }

    #[test]
    fn turning_it_off_deletes_what_is_kept_and_reads_no_more() {
        let s = Said::new("s-off");
        s.line(NOON, "user", "a walrus");
        s.read();
        s.line(NOON, "user", "a pelican waiting");
        crate::watcher::ingest_file(&s.store, &s.path, true).unwrap();
        assert_eq!(switch(&mut s.store.lock().unwrap(), false).unwrap(), 1);
        s.line(NOON, "user", "a heron after");
        s.read();
        assert_eq!(s.kept(), []);
        assert_eq!((s.indexed("walrus"), s.indexed("pelican")), (0, 0));
        // Extraction goes on as before.
        assert_eq!(s.store.lock().unwrap().jobs(None, 9).unwrap().len(), 3);
        // Back on: from then on, not what was said meanwhile.
        switch(&mut s.store.lock().unwrap(), true).unwrap();
        s.line(NOON, "user", "a stork");
        s.read();
        assert_eq!(s.text(), "[2026-12-01] user: a stork");
    }

    #[test]
    fn a_name_for_the_install_relabels_its_passages() {
        let s = Said::new("s-named");
        s.line(NOON, "user", "a walrus");
        s.read();
        s.store.lock().unwrap().set_person("ana").unwrap();
        s.line(NOON, "user", "a pelican");
        s.read();
        let labels: Vec<_> = s.kept().into_iter().map(|(scope, _)| scope).collect();
        assert_eq!(
            labels,
            [Some("person:ana".into()), Some("person:ana".into())]
        );
    }

    /// The counts people see are of extraction: the archive's job over the
    /// same bytes is not a second one.
    #[test]
    fn its_jobs_are_not_counted_as_extraction() {
        let s = Said::new("s-counted");
        s.line(NOON, "user", "a walrus");
        crate::watcher::ingest_file(&s.store, &s.path, true).unwrap();
        let store = s.store.lock().unwrap();
        assert_eq!(store.counts().unwrap()["jobs"]["queued"], 1);
        assert_eq!(store.jobs(None, 9).unwrap().len(), 1);
        assert_eq!(counts(&store).unwrap()["queued"], 1);
    }

    #[test]
    fn a_change_of_model_leaves_no_vector_behind() {
        let s = Said::new("s-model");
        s.line(NOON, "user", "a walrus");
        s.read();
        let store = s.store.lock().unwrap();
        set_embedding(&store, 1, "other words", &[0.6, 0.8]).unwrap();
        let (id, text) = unembedded(&store, 9).unwrap().remove(0);
        set_embedding(&store, id, &text, &[0.6, 0.8]).unwrap();
        assert_eq!(unembedded(&store, 9).unwrap(), []);
        store.clear_embeddings().unwrap();
        assert_eq!(unembedded(&store, 9).unwrap().len(), 1);
    }

    #[test]
    fn turns_are_cut_into_passages_that_overlap_by_a_short_one() {
        let turn = |text: String| Turn {
            start: 0,
            until: 0,
            at: None,
            project: None,
            label: "user: ".into(),
            text,
        };
        // Over the size: cut at the line break, and at the size where there
        // is none, between characters.
        let long = format!("{}\n{}", "a".repeat(900), "я".repeat(1_300));
        let turns = [
            turn("x".repeat(700)),
            turn("short?".into()),
            turn("y".repeat(600)),
            turn(long),
        ];
        let cut: Vec<String> = passages(&turns.iter().collect::<Vec<_>>())
            .into_iter()
            .map(|p| p.content)
            .collect();
        assert_eq!(
            cut,
            [
                format!("user: {}\nuser: short?", "x".repeat(700)),
                format!("user: short?\nuser: {}", "y".repeat(600)),
                format!("user: {}", "a".repeat(900)),
                format!("user: {}", "я".repeat(1_200)),
                format!("user: {}", "я".repeat(100)),
            ]
        );
    }
}
