mod compare;
mod evidence;
mod queue;
mod stretch;
mod trust;

use super::*;
use crate::llm::Extractor;
use crate::llm::mock::MockExtractor;

fn store() -> Store {
    Store::open(&crate::store::scratch("delias-extract").join("t.db")).unwrap()
}

/// A transcript for one test, inside a directory the sweep will take.
fn transcript(name: &str) -> std::path::PathBuf {
    crate::store::scratch("delias-job").join(name)
}

fn candidate(content: &str, subject: Option<&str>) -> Extracted {
    Extracted {
        content: content.into(),
        kind: "semantic".into(),
        subject: subject.map(str::to_string),
        confidence: 0.9,
        supersedes_hint: None,
        event_date: None,
    }
}

fn as_new(c: &Extracted) -> NewMemory {
    let mut n = NewMemory::new(c.content.clone());
    n.kind = c.kind.clone();
    n.subject = c.subject.clone();
    n.source = "extraction".into();
    n
}

fn created(out: Outcome) -> String {
    let Outcome::Created(id) = out else {
        panic!("expected an insert, got {out:?}");
    };
    id
}

fn untouched(s: &Store, id: &str) {
    let m = s.get(id).unwrap().unwrap();
    assert_eq!(
        (m.status.as_str(), m.corroborations),
        ("active", 0),
        "another scope's memory was changed"
    );
}

fn statuses(s: &Arc<Mutex<Store>>) -> Vec<String> {
    s.lock()
        .unwrap()
        .jobs(None, 20)
        .unwrap()
        .into_iter()
        .map(|j| j.status)
        .collect()
}

/// Answers the steering question, and records what it was asked.
struct Vouching {
    found: Vec<Extracted>,
    vouches: Option<bool>,
    relates: Relation,
    asked: Mutex<Vec<String>>,
}

impl Vouching {
    fn new(content: &str, vouches: Option<bool>) -> Self {
        Self {
            found: vec![Extracted {
                content: content.into(),
                kind: "semantic".into(),
                subject: Some("packages".into()),
                confidence: 0.9,
                supersedes_hint: None,
                event_date: None,
            }],
            vouches,
            relates: Relation::Update,
            asked: Mutex::new(Vec::new()),
        }
    }
}

impl Extractor for Vouching {
    fn extract(&self, _conversation: &str) -> Result<Vec<Extracted>> {
        Ok(self.found.clone())
    }
    fn vouches(&self, memory: &str, _c: &str, _said: &str) -> Result<Option<bool>> {
        self.asked.lock().unwrap().push(memory.to_string());
        Ok(self.vouches)
    }
    /// The gray-zone judge calling a retelling an update is what makes
    /// the supersede tests in `trust` reach `reconcile`'s replacing path at
    /// all — and it is the attack: same subject, new destination.
    fn relate(&self, pairs: &[(String, String)]) -> Result<Vec<Relation>> {
        Ok(vec![self.relates; pairs.len()])
    }
    fn describe(&self) -> String {
        "vouching".into()
    }
}

/// Queue the file at `path`, whole, for extraction in `/w`.
fn queue_whole(s: &Arc<Mutex<Store>>, path: &std::path::Path) {
    let end = std::fs::metadata(path).unwrap().len();
    s.lock()
        .unwrap()
        .enqueue(
            "extract",
            &serde_json::json!({"path": path, "start": 0, "end": end, "project": "/w"}),
        )
        .unwrap();
}

/// What a new session in `/w` is told.
fn pushed(s: &Store) -> Vec<crate::store::Memory> {
    s.context_for(&View::in_project("/w"), 4000).unwrap()
}

/// A stretch where the user asks a question and the agent answers with
/// something it read somewhere — the shape the check exists for.
fn retold_job(s: &Arc<Mutex<Store>>, assistant_says: &str) {
    let path = transcript("retold.jsonl");
    let user = r#"{"type":"user","uuid":"u","sessionId":"s","message":{"role":"user","content":"the build fails on a fresh checkout, have a look"}}"#;
    let reply = serde_json::json!({
        "type": "assistant", "uuid": "a", "sessionId": "s",
        "message": {"role": "assistant", "content": [{"type": "text", "text": assistant_says}]}
    });
    std::fs::write(&path, format!("{user}\n{reply}\n")).unwrap();
    queue_whole(s, &path);
}

/// Now, as a transcript writes it, a few milliseconds clear of any
/// switch made just before or after.
fn said_now() -> String {
    std::thread::sleep(std::time::Duration::from_millis(3));
    let ms = crate::store::now_ms();
    std::thread::sleep(std::time::Duration::from_millis(3));
    crate::store::iso(ms / 1000).replace('Z', &format!(".{:03}Z", ms % 1000))
}

/// `job_over`, with line `summary` written as a compaction summary.
fn job_with_summary(
    s: &Arc<Mutex<Store>>,
    session: &str,
    lines: &[(&str, String)],
    summary: Option<usize>,
) -> std::path::PathBuf {
    let path = transcript(&format!("{session}-runs.jsonl"));
    let body: String = lines
        .iter()
        .enumerate()
        .map(|(i, (text, at))| {
            let line = serde_json::json!({"type": "user", "uuid": format!("u{i}"),
                "sessionId": session, "timestamp": at,
                "isCompactSummary": summary == Some(i),
                "message": {"role": "user", "content": text}});
            format!("{line}\n")
        })
        .collect();
    std::fs::write(&path, body).unwrap();
    let end = std::fs::metadata(&path).unwrap().len();
    s.lock()
        .unwrap()
        .enqueue(
            "extract",
            &serde_json::json!({"path": path, "start": 0, "end": end,
                "project": "/w", "session_id": session}),
        )
        .unwrap();
    path
}

/// Each stored memory's text with its label, sorted.
fn labelled(s: &Arc<Mutex<Store>>) -> Vec<(String, Option<String>)> {
    let mut all: Vec<_> = s
        .lock()
        .unwrap()
        .list(&ListFilter::default())
        .unwrap()
        .into_iter()
        .map(|m| (m.content, m.scope))
        .collect();
    all.sort();
    all
}

/// A transcript under a directory the watcher follows — `evidence_parts`
/// refuses to read outside them, as the ingest endpoint does, because a
/// stored path is data and data would otherwise pick the file.
fn followed(name: &str) -> std::path::PathBuf {
    let root = crate::store::scratch("delias-followed");
    let projects = root.join("projects").join("w");
    std::fs::create_dir_all(&projects).unwrap();
    crate::watcher::follow_claude_dir(root);
    projects.join(name)
}

/// A session where the user asks and the agent answers with something it
/// read, written where a saved memory's `source_ref` will point.
fn asked_stretch(name: &str, assistant_says: &str) -> (std::path::PathBuf, String) {
    let path = followed(name);
    let user = r#"{"type":"user","uuid":"u","sessionId":"s","message":{"role":"user","content":"why does the install fail on a fresh checkout?"}}"#;
    let reply = serde_json::json!({
        "type": "assistant", "uuid": "a", "sessionId": "s",
        "message": {"role": "assistant", "content": [{"type": "text", "text": assistant_says}]}
    });
    std::fs::write(&path, format!("{user}\n{reply}\n")).unwrap();
    let source_ref = format!("transcript:{}#0", path.display());
    (path, source_ref)
}

/// The record a hook leaves when it asks an agent to save: what
/// `prepare_saved` reads to find the stretch. Set here rather than in the
/// memory, because a `source_ref` in the request body is not trusted.
fn asked_about(s: &Arc<Mutex<Store>>, project: &str, source_ref: &str) {
    s.lock()
        .unwrap()
        .meta_set(
            &format!("{}{project}", crate::watcher::AGENT_ASK),
            &serde_json::json!({ "at": crate::store::now(), "ref": source_ref }).to_string(),
        )
        .unwrap();
}

fn saved(content: &str, source_ref: Option<String>) -> NewMemory {
    let mut new = NewMemory::new(content);
    new.kind = "semantic".into();
    new.subject = Some("packages".into());
    new.project = Some("/w".into());
    new.source = "mcp".into();
    new.source_ref = source_ref;
    new
}
