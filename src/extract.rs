//! Turning queued transcript ranges into typed memories.
//!
//! Two jobs live here. The runner drains the queue with backoff and never lets
//! one bad batch wedge the rest. The reconciler decides, for each thing the
//! model extracted, whether it is new, a repeat, or a replacement — which is
//! what keeps the store from becoming an append-only landfill.

use crate::llm::{Extracted, Extractor, Relation};
use crate::store::{ListFilter, NewMemory, Store};
use crate::transcript::{Role, parse_chunk};
use anyhow::{Context, Result};
use std::io::{Read, Seek, SeekFrom};
use std::sync::{Arc, Mutex};

/// Anything the model is less sure of than this is not worth remembering; a
/// wrong memory costs more than a missing one, because it will be retrieved.
const MIN_CONFIDENCE: f64 = 0.5;
/// Above this the two texts say the same thing.
const DUPLICATE: f64 = 0.9;
/// Above this two texts are about the same claim — the same fact, stated
/// with a different value. Below it they are different facts that happen to
/// share a subject. Calibrated on the cases that matter: "budget is $50K" vs
/// "budget is now $70K" measures 0.67; "Caroline is an artist" vs "Caroline
/// wants to adopt" measures 0.40.
const RELATED: f64 = 0.5;
/// Give up on a job after this many tries and leave it visible as an error.
pub const MAX_ATTEMPTS: i64 = 5;

#[derive(Debug, PartialEq)]
pub enum Outcome {
    Created(String),
    Duplicate(String),
    Superseded {
        old: String,
        new: String,
    },
    /// Stored as history: said before the memory that holds the claim now.
    Historical(String),
    Rejected(&'static str),
}

impl Outcome {
    /// What happened, as the API and the MCP tool report it.
    pub fn summary(&self) -> Result<serde_json::Value> {
        Ok(match self {
            Outcome::Created(id) => serde_json::json!({ "id": id, "status": "created" }),
            Outcome::Duplicate(id) => serde_json::json!({ "id": id, "status": "duplicate" }),
            Outcome::Superseded { old, new } => {
                serde_json::json!({ "id": new, "status": "superseded", "replaced": old })
            }
            Outcome::Historical(id) => serde_json::json!({ "id": id, "status": "historical" }),
            Outcome::Rejected(why) => anyhow::bail!("not stored: {why}"),
        })
    }
}

/// What became of something an agent asked to remember.
pub enum Remembered {
    Done(Outcome),
    /// Not saved yet: it is close to these, and only a judgment can say how.
    Ask(Vec<crate::store::Memory>),
}

impl Remembered {
    pub fn summary(&self) -> Result<serde_json::Value> {
        match self {
            Remembered::Done(o) => o.summary(),
            Remembered::Ask(near) => Ok(serde_json::json!({
                "status": "ask",
                "neighbours": near
                    .iter()
                    .map(|m| serde_json::json!({ "id": m.id, "content": m.content }))
                    .collect::<Vec<_>>(),
            })),
        }
    }
}

/// Below this word overlap a neighbour found only by text is not close
/// enough to interrupt the agent about; one on the same subject always is.
const ASK_FLOOR: f64 = 0.3;

/// The agent's answer to an `Ask`, as the tool receives it.
pub fn verdict(relation: &str, id: &str) -> Result<Verdict> {
    let relation = match relation {
        "same" => Relation::Same,
        "update" => Relation::Update,
        "other" => Relation::Other,
        r => anyhow::bail!("relation must be same, update or other, not {r:?}"),
    };
    Ok(Verdict {
        id: id.to_string(),
        relation,
    })
}

/// A memory an agent chose to save, held to the same rules as an extracted
/// one.
///
/// It used to go straight in: said twice, it was stored twice, and a changed
/// fact sat beside the one it replaced — the landfill reconcile exists to
/// prevent, entered through the side door. A person saving by hand is not
/// routed here; they say exactly what to keep, and `--supersedes` for what it
/// replaces.
///
/// Where the rules cannot tell a repeat from an update or a different fact,
/// the agent that is saving is asked, and its `answer` decides. That is the
/// model the user is already working with, in their own session — no second
/// model, and no call anyone else pays for.
pub fn remember(store: &mut Store, new: NewMemory, answer: Option<Verdict>) -> Result<Remembered> {
    let candidate = Extracted {
        content: new.content.clone(),
        kind: new.kind.clone(),
        subject: new.subject.clone(),
        confidence: new.confidence,
        supersedes_hint: None,
        event_date: None,
    };
    if candidate.confidence >= MIN_CONFIDENCE {
        let filter = ListFilter {
            project: new.project.clone(),
            limit: Some(5),
            ..Default::default()
        };
        let already_known = store
            .search(&candidate.content, &filter)?
            .iter()
            .any(|h| is_duplicate(&h.memory.content, &candidate.content));
        if !already_known {
            let near: Vec<_> = gray_neighbours(store, &candidate, new.project.as_deref())?
                .into_iter()
                .filter(|m| {
                    (m.subject.is_some() && m.subject == candidate.subject)
                        || similarity(&m.content, &candidate.content) >= ASK_FLOOR
                })
                .collect();
            // One question, about the memory the rules would act on: the one
            // the subject rule picks — same subject, same type, this exact
            // project — else the closest by text. An agent can answer only
            // one question, so it must be about that memory; a same-subject
            // hit from search may be global or of another type, and not it.
            let rule_target = match (&candidate.subject, candidate.kind.as_str()) {
                (Some(subject), kind) if kind != "episodic" => store
                    .find_by_subject(subject, kind, new.project.as_deref())?
                    .filter(|m| !is_duplicate(&m.content, &candidate.content)),
                _ => None,
            };
            let asked = rule_target.or_else(|| near.first().cloned());
            if let Some(asked) = asked {
                // An answer counts only for the memory the agent was shown: an
                // id made up, or carried over from another question, would
                // otherwise let it replace or absorb any memory at all.
                return Ok(match answer {
                    Some(v) if v.id == asked.id => Remembered::Done(reconcile(
                        store,
                        &candidate,
                        new,
                        std::slice::from_ref(&v),
                    )?),
                    _ => Remembered::Ask(vec![asked]),
                });
            }
        }
    }
    Ok(Remembered::Done(reconcile(store, &candidate, new, &[])?))
}

/// What the model said about a candidate and the stored memory nearest it.
#[derive(Debug, Clone)]
pub struct Verdict {
    pub id: String,
    pub relation: Relation,
}

/// Decide what one extracted memory means against what is already stored.
///
/// Rules first, and only clear ones. An unnecessary insert is visible and
/// reversible; a wrong supersede quietly hides a fact the user still needs.
/// When in doubt this inserts.
///
/// Between a clear rule and doubt sits the gray zone, where `verdicts` — one
/// judgment per neighbour, from the extraction model or the saving agent —
/// decide: word overlap cannot tell "Tuesdays" from "Thursdays" as
/// a changed value, nor "Caroline" from "Caroline's sister" as a different
/// person. Without a verdict — no model, a failed call, "unsure" — the rules
/// stand alone, as before.
pub fn reconcile(
    store: &mut Store,
    candidate: &Extracted,
    mut new: NewMemory,
    verdicts: &[Verdict],
) -> Result<Outcome> {
    // Only a fact said later replaces another. One said earlier — history
    // distilled after newer conversation, a backlog read out of order —
    // is kept as the history of the one that holds the claim now.
    let said_earlier = |existing: &crate::store::Memory| matches!((new.said_at, existing.said_at), (Some(n), Some(e)) if n < e);
    // A fact from a stretch of conversation that began before the stored one
    // was said: which came first is unknown, so neither replaces the other.
    // Both stay current — a contradiction in plain sight, nothing hidden.
    // From the same stretch of transcript, though, the order is known: facts
    // are taken in the order they were said, so a correction later in the
    // stretch replaces what it corrects.
    let same_stretch = |existing: &crate::store::Memory| {
        existing.source_ref.is_some() && existing.source_ref == new.source_ref
    };
    let order_unknown = |existing: &crate::store::Memory| {
        !same_stretch(existing)
            && matches!((new.said_from, existing.said_at), (Some(f), Some(e)) if f < e)
    };

    if candidate.confidence < MIN_CONFIDENCE {
        return Ok(Outcome::Rejected("below the confidence floor"));
    }
    if new.validate().is_err() {
        return Ok(Outcome::Rejected("failed validation"));
    }

    let filter = ListFilter {
        project: new.project.clone(),
        limit: Some(5),
        ..Default::default()
    };

    // Near-identical wording: the fact is already known. Not a no-op — being
    // said again is the evidence that a single extraction cannot provide, so
    // it is recorded against the memory that already holds the claim.
    for hit in store.search(&candidate.content, &filter)? {
        if is_duplicate(&hit.memory.content, &candidate.content) {
            store.corroborate(&hit.memory.id, candidate.confidence)?;
            return Ok(Outcome::Duplicate(hit.memory.id));
        }
    }

    // One judgment per neighbour asked about. "Same" settles it first; then
    // an "update" that is allowed to act — never across scopes, never for
    // events, never a report over what the user said.
    for v in verdicts.iter().filter(|v| v.relation == Relation::Same) {
        if let Some(existing) = store.get(&v.id)?
            && existing.status == "active"
        {
            store.corroborate(&existing.id, candidate.confidence)?;
            return Ok(Outcome::Duplicate(existing.id));
        }
    }
    for v in verdicts.iter().filter(|v| v.relation == Relation::Update) {
        if let Some(existing) = store.get(&v.id)?
            && existing.status == "active"
            && new.kind != "episodic"
            && existing.kind != "episodic"
            // A fact for every project is not replaced by one project's
            // statement: it would vanish from all the others.
            && existing.project == new.project
            && !(new.agent == crate::store::SUBAGENT && existing.agent != crate::store::SUBAGENT)
        {
            if said_earlier(&existing) {
                let m = store.record_superseded(new, &existing.id)?;
                return Ok(Outcome::Historical(m.id));
            }
            if order_unknown(&existing) {
                continue;
            }
            let created = store
                .supersede(&existing.id, new)?
                .ok_or_else(|| anyhow::anyhow!("memory vanished mid-supersede"))?;
            return Ok(Outcome::Superseded {
                old: existing.id,
                new: created.id,
            });
        }
    }
    // Same topic, same type, same project, and the same claim — the newer
    // statement replaces the older one. This is the rule that keeps "budget
    // is $50K" from sitting beside "budget is $70K" forever.
    //
    // "Same claim" is the part that was missing. Matching on subject alone
    // meant a model that names subjects coarsely — "Caroline" rather than
    // "Caroline's career" — had every new fact about a person erase the last:
    // measured once at 144 extracted, 136 superseded, 8 left. So either the
    // model says what this replaces, or the two texts have to be about the
    // same thing. And events never replace each other at all: March's flaky
    // test does not un-happen because April had one too.
    //
    // A report never replaces what was said in the conversation. It is held
    // back from sessions, so a superseded original would take the fact out of
    // every session with it — and a web page that disagrees with the user is
    // not a newer statement of their decision. The two stand side by side.
    if new.kind != "episodic"
        && let Some(subject) = new.subject.clone()
        && let Some(existing) =
            store.find_by_subject(&subject, &new.kind, new.project.as_deref())?
        // Called a different fact by the model or the agent: this rule is
        // exactly what would have erased one of the two.
        && !verdicts
            .iter()
            .any(|v| v.relation == Relation::Other && v.id == existing.id)
        && !is_duplicate(&existing.content, &candidate.content)
        && is_same_claim(&existing.content, candidate)
        && !(new.agent == crate::store::SUBAGENT && existing.agent != crate::store::SUBAGENT)
    {
        // Earlier, for certain, first: a batch always begins before it ends,
        // so asking "is the order unknown?" first would shadow this for good.
        if said_earlier(&existing) {
            let m = store.record_superseded(new, &existing.id)?;
            return Ok(Outcome::Historical(m.id));
        }
        if !order_unknown(&existing) {
            let id = existing.id.clone();
            let created = store
                .supersede(&id, new)?
                .ok_or_else(|| anyhow::anyhow!("memory vanished mid-supersede"))?;
            return Ok(Outcome::Superseded {
                old: id,
                new: created.id,
            });
        }
    }

    new.confidence = candidate.confidence;
    Ok(Outcome::Created(store.insert(new)?.id))
}

/// Does the candidate restate the claim an existing memory makes?
///
/// Either the model said so — `supersedes_hint` names the earlier fact, and it
/// matches — or the two texts overlap enough to be the same fact with a
/// different value.
fn is_same_claim(existing: &str, candidate: &Extracted) -> bool {
    if let Some(hint) = candidate.supersedes_hint.as_deref()
        && similarity(existing, hint) >= RELATED
    {
        return true;
    }
    similarity(existing, &candidate.content) >= RELATED
}

/// The same fact said again, as opposed to the same fact with a new value.
///
/// Word overlap alone cannot tell those apart where the value is a number:
/// short tokens are dropped, so "the MSRV is 1.75" and "the MSRV is 1.92"
/// overlapped completely, and the new value was filed as a repeat of the old
/// one — which stayed. Whatever else two texts share, different numbers make
/// them different claims.
///
/// Embeddings were measured for this and rejected (bench/README.md, "Telling a
/// repeat from an update"): they place a changed value closer to the original
/// than most paraphrases are.
fn is_duplicate(a: &str, b: &str) -> bool {
    similarity(a, b) >= DUPLICATE && numbers(a) == numbers(b)
}

fn numbers(s: &str) -> Vec<&str> {
    let mut n: Vec<&str> = s
        .split(|c: char| !c.is_ascii_digit())
        .filter(|d| !d.is_empty())
        .collect();
    n.sort_unstable();
    n
}

/// Word-level Jaccard overlap: cheap, language-agnostic, and good enough to
/// catch a restatement. The gray zone deliberately falls through to "insert".
pub fn similarity(a: &str, b: &str) -> f64 {
    let (a, b) = (words(a), words(b));
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let shared = a.intersection(&b).count() as f64;
    shared / (a.len() + b.len()) as f64 * 2.0
}

fn words(s: &str) -> std::collections::HashSet<String> {
    s.split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.len() > 2)
        .map(|w| w.to_lowercase())
        .collect()
}

/// How much of the original conversation one memory can pull back.
///
/// A batch can be thousands of characters, and handing all of that to an agent
/// for one remembered fact would drown the thing the fact was meant to
/// summarise — which is the wall of text this product exists to avoid. Two and
/// a half thousand is a few turns from where the fact came from.
///
/// Known limit: a memory names the byte its batch began at, not where it
/// ended, so a batch whose own turns come to less than this is topped up with
/// whatever was said next — which on a quiet stretch can be a conversation
/// hours later. Storing the end byte would fix it.
const EVIDENCE_CHARS: usize = 2_500;

/// How far into the transcript to look for those characters.
///
/// Salient text is about one percent of what a transcript weighs, so a window
/// sized like the answer finds nothing: measured on this project's own
/// sessions, the first turn after a batch's first byte was 15,910 bytes in,
/// and every memory in the store answered its evidence request with an empty
/// string. The cap is what stops a transcript of nothing but tool output from
/// being read to its end. Approximate: the check runs at the top of the loop,
/// so a request can read one window and one line-skip past it.
const EVIDENCE_SCAN: u64 = 4 << 20;

/// How much of the transcript to hold at once while looking. Big enough that
/// an ordinary stretch is one read, small enough that a request costs a
/// quarter of a megabyte — and it is also the longest line the search will
/// step over rather than parse. (Known limit: a single turn longer than this,
/// a very large paste, is skipped whole rather than truncated to
/// `MAX_CHARS`.)
const EVIDENCE_WINDOW: usize = 256 << 10;

/// The conversation a memory was drawn from.
///
/// Extraction compresses: 419 turns became 143 memories on the benchmark
/// conversation, and the detail that answers a specific question is usually
/// what got compressed away. The memory knows which bytes it came from, so it
/// can serve as an index back into them.
///
/// Read through the same parser the capture path uses, never as raw bytes.
/// That is what keeps `<private>` spans out: they are stripped where entries
/// are parsed, so anything that skipped the parser would leak them straight
/// back out.
pub fn evidence_for(source_ref: &str, pauses: &[(String, Option<String>)]) -> Result<String> {
    let rest = source_ref
        .strip_prefix("transcript:")
        .context("this memory did not come from a transcript")?;
    let (path, start) = rest
        .rsplit_once('#')
        .context("malformed source reference")?;
    let start: u64 = start.parse().context("malformed byte offset")?;

    // The same confinement as the ingest endpoint: a stored path is data, and
    // data decides which file gets read.
    let resolved = std::path::Path::new(path);
    let resolved = resolved
        .canonicalize()
        .unwrap_or_else(|_| resolved.to_path_buf());
    if !crate::watcher::is_followed(&resolved) {
        anyhow::bail!("that transcript is outside the transcript directory");
    }

    let mut file = std::fs::File::open(&resolved)
        .with_context(|| format!("the transcript is gone: {}", resolved.display()))?;

    // Read on until there is enough to show, rather than once and hope: the
    // turns a memory came from can sit a long way past the byte it names,
    // behind whatever tool output the agent was producing at the time.
    let mut out = String::new();
    let mut pos = start;
    let mut buf = vec![0u8; EVIDENCE_WINDOW];
    while pos - start < EVIDENCE_SCAN {
        file.seek(SeekFrom::Start(pos))?;
        buf.resize(EVIDENCE_WINDOW, 0);
        let read = read_at_most(&mut file, &mut buf)?;
        if read == 0 {
            break;
        }
        buf.truncate(read);
        let (consumed, entries) = parse_chunk(&buf);
        for (_, e) in &entries {
            // What was said while capture was paused is not evidence for
            // anything. The window is now wide enough to reach across a pause
            // routinely, and the rule elsewhere is the same: a stretch the
            // user muted is a stretch they meant not to keep.
            // Every window, not just the last: a pause in March is still a
            // pause when a memory from then is asked about in May. An entry
            // with no time at all cannot be placed outside them, and here
            // that decides for muting — stricter than capture, which keeps
            // such a line once the pause has ended. Handing back what might
            // have been said during one is the worse mistake of the two.
            if !pauses.is_empty()
                && (e.timestamp.is_none()
                    || pauses.iter().any(|(from, until)| {
                        crate::watcher::muted(e.timestamp.as_deref(), from, until.as_deref())
                    }))
            {
                continue;
            }
            let who = match e.role {
                Role::User => "user",
                Role::Assistant => "assistant",
            };
            let line = match e.timestamp.as_deref().and_then(|t| t.get(..10)) {
                Some(day) => format!("[{day}] {who}: {}\n", e.text),
                None => format!("{who}: {}\n", e.text),
            };
            if out.chars().count() + line.chars().count() > EVIDENCE_CHARS {
                return Ok(out);
            }
            out.push_str(&line);
        }
        pos += match consumed {
            // A line longer than the window: step over it rather than read it
            // again forever.
            0 => match crate::watcher::past_line(
                &mut file,
                pos + buf.len() as u64,
                EVIDENCE_SCAN.saturating_sub(pos - start),
            )? {
                Some(past) => past - pos,
                None => break,
            },
            n => n as u64,
        };
    }
    Ok(out)
}

/// Read back the byte range a job names and rebuild the conversation text.
///
/// The queue carries a range, not the text: re-reading keeps the job small and
/// means the transcript on disk stays the single source of truth.
pub fn conversation_for(payload: &serde_json::Value) -> Result<String> {
    let (prose, reports) = conversation_parts(payload)?;
    Ok([prose, reports]
        .into_iter()
        .filter(|t| !t.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n"))
}

/// A job's stretch of transcript as the model sees it, in two parts: the
/// conversation, and the subagent reports that arrived during it. They are
/// extracted apart so that what came from a report can be stored as such —
/// see `store::SUBAGENT`.
fn conversation_parts(payload: &serde_json::Value) -> Result<(String, String)> {
    let path = payload
        .get("path")
        .and_then(|p| p.as_str())
        .context("job has no path")?;
    let start = payload.get("start").and_then(|s| s.as_u64()).unwrap_or(0);
    let end = payload
        .get("end")
        .and_then(|e| e.as_u64())
        .context("job has no end offset")?;

    let mut file = std::fs::File::open(path).with_context(|| format!("opening {path}"))?;
    file.seek(SeekFrom::Start(start))?;
    // A job names at most one read window; an older or damaged one that
    // names more is read as far as that, never allocated whole.
    let len = end.saturating_sub(start).min(crate::watcher::READ_CAP);
    if len < end.saturating_sub(start) {
        tracing::warn!(
            "job over {path} names {} bytes; reading the first {len}",
            end - start
        );
    }
    let mut buf = vec![0u8; len as usize];
    let read = read_at_most(&mut file, &mut buf)?;
    buf.truncate(read);

    let (_, entries) = parse_chunk(&buf);
    let render = |report: bool| {
        entries
            .iter()
            .filter(|(_, e)| e.is_report == report)
            .map(|(_, e)| {
                let who = match e.role {
                    Role::User => "user",
                    Role::Assistant => "assistant",
                };
                // The date has to travel with the turn. Without it the model
                // cannot resolve "last Tuesday" into anything, and a memory
                // that says "last Tuesday" is unreadable by the time it is
                // recalled.
                match e.timestamp.as_deref().and_then(|t| t.get(..10)) {
                    Some(day) => format!("[{day}] {who}: {}", e.text),
                    None => format!("{who}: {}", e.text),
                }
            })
            .collect::<Vec<_>>()
            .join("\n\n")
    };
    Ok((render(false), render(true)))
}

fn read_at_most(file: &mut std::fs::File, buf: &mut [u8]) -> Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match file.read(&mut buf[filled..])? {
            0 => break, // truncated since the job was queued
            n => filled += n,
        }
    }
    Ok(filled)
}

/// Run one queued job to completion.
fn run_job(
    store: &Arc<Mutex<Store>>,
    job: &crate::store::Job,
    llm: &dyn Extractor,
) -> Result<usize> {
    let (prose, reports) = conversation_parts(&job.payload)?;
    // Both calls before either result is stored: if the second failed after
    // the first had been written, the retry would write the first again.
    let extract = |text: &str| -> Result<Vec<Extracted>> {
        if text.trim().is_empty() {
            Ok(Vec::new())
        } else {
            llm.extract(text)
        }
    };
    let from_prose = extract(&prose)?;
    let from_reports = extract(&reports)?;

    let project = job.payload.get("project").and_then(|p| p.as_str());
    let session = job.payload.get("session_id").and_then(|s| s.as_str());
    let harness = job.payload.get("agent").and_then(|a| a.as_str());
    let said_at = job.payload.get("said_at").and_then(|t| t.as_i64());
    let said_from = job.payload.get("said_from").and_then(|t| t.as_i64());
    let path = job
        .payload
        .get("path")
        .and_then(|p| p.as_str())
        .unwrap_or("");
    let start = job
        .payload
        .get("start")
        .and_then(|s| s.as_u64())
        .unwrap_or(0);

    let found: Vec<(&Extracted, Option<&str>)> = from_prose
        .iter()
        .map(|c| (c, None))
        .chain(
            from_reports
                .iter()
                .map(|c| (c, Some(crate::store::SUBAGENT))),
        )
        .collect();
    let candidates: Vec<&Extracted> = found.iter().map(|(c, _)| *c).collect();
    let verdicts = judge_gray_zone(store, &candidates, project, llm)?;

    let mut stored = 0;
    let mut store = store.lock().unwrap();
    for (i, (candidate, agent)) in found.into_iter().enumerate() {
        let mut new = NewMemory::new(candidate.content.clone());
        new.kind = candidate.kind.clone();
        new.subject = candidate.subject.clone();
        new.project = project.map(str::to_string);
        new.session_id = session.map(str::to_string);
        new.source = "extraction".into();
        if let Some(harness) = harness {
            new.agent = harness.into();
        }
        if let Some(agent) = agent {
            new.agent = agent.into();
        }
        // Provenance is what makes a memory auditable later: which transcript,
        // and which stretch of it.
        new.source_ref = Some(format!("transcript:{path}#{start}"));
        new.confidence = candidate.confidence;
        new.event_at = candidate.event_at();
        new.said_at = said_at;
        new.said_from = said_from;

        match reconcile(&mut store, candidate, new, &verdicts[i])? {
            Outcome::Created(_) | Outcome::Superseded { .. } | Outcome::Historical(_) => {
                stored += 1
            }
            Outcome::Duplicate(_) => {}
            Outcome::Rejected(why) => tracing::debug!("dropped a candidate: {why}"),
        }
    }
    Ok(stored)
}

/// Pairs asked about in one call. A job yields a few dozen candidates at
/// most; this only bounds a pathological one.
const RELATE_BATCH: usize = 40;

/// The stored memories a candidate has to be weighed against: the closest by
/// text and the one on the same subject — the two the rules in `reconcile`
/// act on — less any the rules already settle as a plain repeat.
fn gray_neighbours(
    store: &Store,
    c: &Extracted,
    project: Option<&str>,
) -> Result<Vec<crate::store::Memory>> {
    let filter = ListFilter {
        project: project.map(str::to_string),
        limit: Some(1),
        ..Default::default()
    };
    let mut near: Vec<crate::store::Memory> = store
        .search(&c.content, &filter)?
        .into_iter()
        .map(|h| h.memory)
        .collect();
    if c.kind != "episodic"
        && let Some(subject) = &c.subject
        && let Some(m) = store.find_by_subject(subject, &c.kind, project)?
        && !near.iter().any(|n| n.id == m.id)
    {
        near.push(m);
    }
    // Settled by rule already: the same words and the same numbers.
    near.retain(|m| !is_duplicate(&m.content, &c.content));
    Ok(near)
}

/// Ask the model about every candidate that has a stored neighbour the rules
/// cannot settle — one call per job, not one per memory.
///
/// Neighbours are the closest stored memory by text and the one on the same
/// subject, which are the two the rules in `reconcile` act on. The store is
/// not locked while the model is being asked. Any failure leaves the rules
/// alone to decide: the extraction has already been paid for, and a missing
/// verdict costs a duplicate at worst.
///
/// Known limit: candidates in one job are not compared with each other, and a
/// paraphrase sharing no words with its neighbour is never found. Vector
/// neighbours would catch the second when an embedder is running.
fn judge_gray_zone(
    store: &Arc<Mutex<Store>>,
    candidates: &[&Extracted],
    project: Option<&str>,
    llm: &dyn Extractor,
) -> Result<Vec<Vec<Verdict>>> {
    let mut pairs: Vec<(String, String)> = Vec::new();
    let mut asked: Vec<(usize, String)> = Vec::new();
    {
        let store = store.lock().unwrap();
        for (i, c) in candidates.iter().enumerate() {
            if c.confidence < MIN_CONFIDENCE {
                continue;
            }
            for m in gray_neighbours(&store, c, project)? {
                pairs.push((m.content, c.content.clone()));
                asked.push((i, m.id));
            }
        }
    }

    let mut verdicts: Vec<Vec<Verdict>> = vec![Vec::new(); candidates.len()];
    let mut relations = Vec::with_capacity(pairs.len());
    for chunk in pairs.chunks(RELATE_BATCH) {
        match llm.relate(chunk) {
            Ok(r) if r.len() == chunk.len() => relations.extend(r),
            Ok(r) if r.is_empty() => return Ok(verdicts),
            Ok(r) => {
                tracing::warn!(
                    "gray-zone check: {} answers for {} pairs; rules decide",
                    r.len(),
                    chunk.len()
                );
                return Ok(verdicts);
            }
            Err(e) => {
                tracing::warn!("gray-zone check failed, rules decide: {e}");
                return Ok(verdicts);
            }
        }
    }
    // Every answer is kept against the memory it was about: "other" for one
    // neighbour must still protect it when another's "update" cannot act.
    for ((i, id), relation) in asked.into_iter().zip(relations) {
        verdicts[i].push(Verdict { id, relation });
    }
    Ok(verdicts)
}

/// Drain the extraction queue for as long as the daemon lives.
pub fn spawn(store: Arc<Mutex<Store>>, compute: crate::llm::Compute) {
    std::thread::spawn(move || {
        let extractor: Option<Box<dyn Extractor>> = compute.extractor();
        match &extractor {
            Some(e) => tracing::info!("extraction ready via {}", e.describe()),
            None => tracing::warn!(
                "extraction paused: no compute connected. Capture continues and \
                 the queue drains as soon as a key or a local model appears — \
                 run `noesis setup` to connect one."
            ),
        }
        loop {
            // A job left running by a process that stopped mid-call goes
            // back in the queue — once it has been running for longer than
            // any job can. Doing this at startup, for every running job, put
            // back one a shutting-down daemon was still finishing, and it ran
            // twice.
            match store
                .lock()
                .unwrap()
                .requeue_interrupted(MAX_DEFERRALS, STALE_RUN)
            {
                Ok(0) => {}
                Ok(n) => tracing::info!("put back {n} extraction job(s) left by a stopped daemon"),
                Err(e) => tracing::warn!("could not put back interrupted jobs: {e}"),
            }
            store.lock().unwrap().prune_done_jobs(30 * 24 * 3600).ok();
            // Without a key there is nothing to do but keep capturing. The
            // queue is the buffer, and it waits.
            if let Some(llm) = &extractor {
                match drain_once(&store, llm.as_ref()) {
                    Ok(0) => {}
                    Ok(n) => tracing::info!("extracted {n} memories"),
                    Err(e) => tracing::warn!("extraction pass failed: {e}"),
                }
            }
            std::thread::sleep(std::time::Duration::from_secs(20));
        }
    });
}

/// Longer than any job runs: each model call gives up after three minutes,
/// and a job makes a few. A job still "running" after this was left by a
/// process that is gone.
const STALE_RUN: i64 = 20 * 60;

/// How many times a job may be put back through no fault of its own before
/// it is parked: with the wait doubling to 80 minutes, about a day.
pub const MAX_DEFERRALS: i64 = 24;

/// A failure that says nothing about the job: no connection, the provider
/// overloaded or down. An hour offline used to park every job queued in it,
/// and nothing brought them back; these are put back without spending an
/// attempt (see `Store::defer_job`). A timeout while waiting for the answer
/// is not among them: the provider may have done — and billed — the work,
/// and a batch too big to answer in time will be too big every time.
fn transient(e: &anyhow::Error) -> bool {
    let text = format!("{e:#}");
    let status = text
        .split(" api ")
        .nth(1)
        .and_then(|rest| rest.split(|c: char| !c.is_ascii_digit()).next())
        .and_then(|d| d.parse::<u16>().ok());
    match status {
        Some(code) => code == 408 || code == 429 || code >= 500,
        // No HTTP status: the request never got an answer, or the answer
        // was cut off while it was being read.
        None => {
            let lower = text.to_lowercase();
            (lower.contains("calling ") || lower.contains("reading the response"))
                // The work may be done and billed; it will time out again.
                && !lower.contains("timed out")
                && !lower.contains("timeout")
                // Settings, not an outage: retrying for a day only hides them.
                && !["certificate", "tls", "invalid uri", "https only", "proxy"]
                    .iter()
                    .any(|w| lower.contains(w))
        }
    }
}

/// Claim and run every job that is due. Returns how many memories were stored.
pub fn drain_once(store: &Arc<Mutex<Store>>, llm: &dyn Extractor) -> Result<usize> {
    let mut stored = 0;
    loop {
        // The claim is its own statement so the guard is dropped before the
        // body runs — holding it across `run_job` deadlocks against the lock
        // that stores the results.
        let claimed = store.lock().unwrap().claim_job("extract")?;
        let Some(job) = claimed else { break };

        match run_job(store, &job, llm) {
            Ok(n) => {
                stored += n;
                store.lock().unwrap().finish_job(job.id, None)?;
            }
            Err(e) if transient(&e) => {
                store
                    .lock()
                    .unwrap()
                    .defer_job(job.id, &e.to_string(), MAX_DEFERRALS)?;
                tracing::warn!("extraction job {} deferred, will retry: {e}", job.id);
                break;
            }
            Err(e) => {
                // Keep the message: a parked job with "401 unauthorized" tells
                // the user exactly what to fix. `attempts` already counts this
                // one — it was claimed with it.
                let give_up = job.attempts >= MAX_ATTEMPTS;
                store
                    .lock()
                    .unwrap()
                    .fail_job(job.id, &e.to_string(), give_up)?;
                tracing::warn!("extraction job {} failed: {e}", job.id);
                if give_up {
                    continue;
                }
                break; // back off rather than hammer a failing provider
            }
        }
    }
    Ok(stored)
}

#[cfg(test)]
mod live_probe {
    use super::*;

    /// Prints what the model would actually be sent for a real transcript.
    /// Extraction quality is the product's biggest risk and it is decided by
    /// this text, so it is worth looking at with human eyes.
    /// `NOESIS_PROBE=<transcript> cargo test -- --ignored --nocapture live_probe`
    #[test]
    #[ignore]
    fn what_the_model_would_see() {
        let Some(path) = std::env::var_os("NOESIS_PROBE") else {
            return;
        };
        let end = std::fs::metadata(&path).unwrap().len();
        let text = conversation_for(&serde_json::json!({
            "path": path.to_string_lossy(), "start": 0, "end": end
        }))
        .unwrap();
        let shown: String = text.chars().take(1800).collect();
        println!(
            "\n--- {} chars of conversation from {} KB of transcript ---\n{shown}\n---",
            text.chars().count(),
            end / 1024
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::mock::MockExtractor;
    use std::sync::atomic::{AtomicU32, Ordering};

    static N: AtomicU32 = AtomicU32::new(0);

    fn store() -> Store {
        let dir = std::env::temp_dir().join(format!(
            "noesis-extract-{}-{}",
            uuid::Uuid::now_v7().simple(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        Store::open(&dir.join("t.db")).unwrap()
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

    /// The behaviour the whole product rests on.
    #[test]
    fn a_changed_fact_replaces_its_predecessor() {
        let mut s = store();
        let first = candidate("the project budget is $50K", Some("project budget"));
        let out = reconcile(&mut s, &first, as_new(&first), &[]).unwrap();
        assert!(matches!(out, Outcome::Created(_)));

        let second = candidate("the project budget is now $70K", Some("project budget"));
        let out = reconcile(&mut s, &second, as_new(&second), &[]).unwrap();
        let Outcome::Superseded { old, new } = out else {
            panic!("expected a supersede, got {out:?}");
        };

        assert_eq!(s.get(&old).unwrap().unwrap().status, "superseded");
        assert_eq!(s.get(&new).unwrap().unwrap().status, "active");
        // Only the current figure is retrievable.
        let hits = s.search("budget", &ListFilter::default()).unwrap();
        assert_eq!(hits.len(), 1);
        assert!(hits[0].memory.content.contains("$70K"));
    }

    fn created(out: Outcome) -> String {
        let Outcome::Created(id) = out else {
            panic!("expected an insert, got {out:?}");
        };
        id
    }

    /// The three things words cannot see, each settled by the model's answer.
    #[test]
    fn the_models_verdict_settles_what_the_rules_cannot() {
        let verdict = |id: &str, relation| Verdict {
            id: id.into(),
            relation,
        };

        // A changed value in other words: the rules keep both as current.
        let mut s = store();
        let was = candidate("CI runs on CircleCI", Some("ci"));
        let id = created(reconcile(&mut s, &was, as_new(&was), &[]).unwrap());
        let now = candidate("Continuous integration moved to GitHub Actions", Some("ci"));
        let v = verdict(&id, Relation::Update);
        let out = reconcile(&mut s, &now, as_new(&now), std::slice::from_ref(&v)).unwrap();
        assert!(matches!(out, Outcome::Superseded { .. }), "{out:?}");

        // A different person under the same subject: the rules erase the
        // first fact; the verdict keeps it.
        let lives = candidate("Caroline lives in Boston", Some("Caroline"));
        let sister = candidate("Caroline's sister lives in Boston", Some("Caroline"));
        let mut s = store();
        created(reconcile(&mut s, &lives, as_new(&lives), &[]).unwrap());
        let out = reconcile(&mut s, &sister, as_new(&sister), &[]).unwrap();
        assert!(
            matches!(out, Outcome::Superseded { .. }),
            "the rule's mistake: {out:?}"
        );
        let mut s = store();
        let id = created(reconcile(&mut s, &lives, as_new(&lives), &[]).unwrap());
        let v = verdict(&id, Relation::Other);
        created(reconcile(&mut s, &sister, as_new(&sister), std::slice::from_ref(&v)).unwrap());
        assert_eq!(s.get(&id).unwrap().unwrap().status, "active");

        // A paraphrase: one memory, better evidenced, not two.
        let mut s = store();
        let kept = candidate("Logs are kept for 30 days", None);
        let id = created(reconcile(&mut s, &kept, as_new(&kept), &[]).unwrap());
        let again = candidate("Log retention is 30 days", None);
        let v = verdict(&id, Relation::Same);
        let out = reconcile(&mut s, &again, as_new(&again), std::slice::from_ref(&v)).unwrap();
        assert_eq!(out, Outcome::Duplicate(id));

        // And an event is never replaced, whatever the model says.
        let mut s = store();
        let mut flaky = candidate("The deploy failed on March 3", None);
        flaky.kind = "episodic".into();
        let id = created(reconcile(&mut s, &flaky, as_new(&flaky), &[]).unwrap());
        let mut again = candidate("The deploy failed on April 14", None);
        again.kind = "episodic".into();
        let v = verdict(&id, Relation::Update);
        created(reconcile(&mut s, &again, as_new(&again), std::slice::from_ref(&v)).unwrap());
    }

    /// A fact that holds in every project is not replaced by one project's
    /// statement: it would silently disappear from all the others.
    #[test]
    fn an_update_never_retires_a_fact_from_another_scope() {
        let mut s = store();
        let everywhere = candidate("CI runs on CircleCI", Some("ci"));
        let id = created(reconcile(&mut s, &everywhere, as_new(&everywhere), &[]).unwrap());
        let here = candidate("CI now runs on GitHub Actions", Some("ci"));
        let mut new = as_new(&here);
        new.project = Some("/w".into());
        let v = Verdict {
            id: id.clone(),
            relation: Relation::Update,
        };
        created(reconcile(&mut s, &here, new, std::slice::from_ref(&v)).unwrap());
        assert_eq!(s.get(&id).unwrap().unwrap().status, "active");
    }

    /// Review finding: an "update" that may not act (here: across scopes)
    /// must not take away the protection "other" gave another neighbour.
    #[test]
    fn a_blocked_update_leaves_the_other_neighbour_protected() {
        let mut s = store();
        let global = candidate("The backend CI runs on CircleCI", Some("ci"));
        let global_id = created(reconcile(&mut s, &global, as_new(&global), &[]).unwrap());
        let local = candidate("The backend CI runs on Jenkins", Some("ci"));
        let mut n = as_new(&local);
        n.project = Some("/w".into());
        let local_id = created(reconcile(&mut s, &local, n, &[]).unwrap());

        let now = candidate("The backend CI runs on GitHub Actions", Some("ci"));
        let mut n = as_new(&now);
        n.project = Some("/w".into());
        let verdicts = [
            Verdict {
                id: global_id.clone(),
                relation: Relation::Update,
            },
            Verdict {
                id: local_id.clone(),
                relation: Relation::Other,
            },
        ];
        created(reconcile(&mut s, &now, n, &verdicts).unwrap());
        assert_eq!(s.get(&global_id).unwrap().unwrap().status, "active");
        assert_eq!(s.get(&local_id).unwrap().unwrap().status, "active");
    }

    /// Review finding: the agent can answer one question, so it is asked
    /// about the memory the subject rule would act on — not any neighbour.
    #[test]
    fn the_agent_is_asked_about_the_memory_the_rules_would_touch() {
        let mut s = store();
        let about = |text: &str, subject: &str| {
            let mut m = NewMemory::new(text);
            m.subject = Some(subject.into());
            m.source = "mcp".into();
            m
        };
        s.insert(about(
            "CI runs on CircleCI for nightly builds",
            "nightly builds",
        ))
        .unwrap();
        let same_subject = s.insert(about("CI runs on CircleCI", "ci")).unwrap().id;
        let Remembered::Ask(asked) =
            remember(&mut s, about("CI now runs on GitHub Actions", "ci"), None).unwrap()
        else {
            panic!("expected a question")
        };
        assert_eq!(asked.len(), 1);
        assert_eq!(asked[0].id, same_subject);
    }

    /// Review finding: a same-subject memory that is global, or of another
    /// type, is not the one the subject rule acts on — so it is not the one
    /// to ask about.
    #[test]
    fn the_question_names_the_project_memory_not_a_global_namesake() {
        let mut s = store();
        let mem = |text: &str, project: Option<&str>| {
            let mut m = NewMemory::new(text);
            m.subject = Some("ci".into());
            m.project = project.map(str::to_string);
            m.source = "mcp".into();
            m
        };
        s.insert(mem("CI runs on CircleCI", None)).unwrap();
        let local = s.insert(mem("CI runs on Jenkins", Some("/w"))).unwrap().id;
        let Remembered::Ask(asked) = remember(
            &mut s,
            mem("CI now runs on GitHub Actions", Some("/w")),
            None,
        )
        .unwrap() else {
            panic!("expected a question")
        };
        assert_eq!(asked[0].id, local);
    }

    /// March's plan, processed after May's decision — history distilled
    /// late, a backlog read out of order — does not replace it: it joins its
    /// version history instead.
    #[test]
    fn a_fact_said_earlier_never_replaces_one_said_later() {
        let mut s = store();
        let said = |c: &Extracted, at: i64| {
            let mut n = as_new(c);
            n.said_at = Some(at);
            n
        };
        let may = candidate("the project budget is now $70K", Some("project budget"));
        let id = created(reconcile(&mut s, &may, said(&may, 2_000), &[]).unwrap());
        let march = candidate("the project budget is $50K", Some("project budget"));
        let out = reconcile(&mut s, &march, said(&march, 1_000), &[]).unwrap();
        let Outcome::Historical(old) = out else {
            panic!("expected history, got {out:?}");
        };
        assert_eq!(s.get(&id).unwrap().unwrap().status, "active");
        let old = s.get(&old).unwrap().unwrap();
        assert_eq!(
            (old.status.as_str(), old.superseded_by.as_deref()),
            ("superseded", Some(id.as_str()))
        );

        // Said in order, the later one replaces as always.
        let mut s = store();
        let id = created(reconcile(&mut s, &march, said(&march, 1_000), &[]).unwrap());
        let out = reconcile(&mut s, &may, said(&may, 2_000), &[]).unwrap();
        assert!(matches!(out, Outcome::Superseded { .. }), "{out:?}");
        assert_eq!(s.get(&id).unwrap().unwrap().status, "superseded");
    }

    /// Within one stretch of transcript the order is known: "port 3000",
    /// then "no, make it 8080", and the correction replaces it.
    #[test]
    fn a_correction_in_the_same_stretch_replaces_what_it_corrects() {
        let mut s = store();
        let from_stretch = |c: &Extracted| {
            let mut n = as_new(c);
            n.source_ref = Some("transcript:/p#0".into());
            n.said_from = Some(1_000);
            n.said_at = Some(2_000);
            n
        };
        let first = candidate("the dev server runs on port 3000", Some("dev server port"));
        let id = created(reconcile(&mut s, &first, from_stretch(&first), &[]).unwrap());
        let fixed = candidate("the dev server runs on port 8080", Some("dev server port"));
        let out = reconcile(&mut s, &fixed, from_stretch(&fixed), &[]).unwrap();
        assert!(matches!(out, Outcome::Superseded { .. }), "{out:?}");
        assert_eq!(s.get(&id).unwrap().unwrap().status, "superseded");
    }

    /// The subject rule, as a real job sees it — with both ends of its
    /// batch — keeps an earlier fact as history rather than a second answer.
    #[test]
    fn a_batch_said_before_the_fact_becomes_its_history() {
        let mut s = store();
        let mut may = as_new(&candidate(
            "the project budget is now $70K",
            Some("project budget"),
        ));
        may.said_at = Some(2_000);
        let id = s.insert(may).unwrap().id;
        let march = candidate("the project budget is $50K", Some("project budget"));
        let mut n = as_new(&march);
        n.said_from = Some(900);
        n.said_at = Some(1_000);
        let out = reconcile(&mut s, &march, n, &[]).unwrap();
        assert!(matches!(out, Outcome::Historical(_)), "{out:?}");
        assert_eq!(s.get(&id).unwrap().unwrap().status, "active");
    }

    /// A batch that spans the moment another fact was saved cannot say which
    /// came first: neither replaces the other.
    #[test]
    fn a_batch_spanning_the_other_fact_replaces_nothing() {
        let mut s = store();
        let mut saved = as_new(&candidate("standup is on Thursdays", Some("standup")));
        saved.said_at = Some(1_500);
        let id = s.insert(saved).unwrap().id;
        let told = candidate("standup is on Tuesdays", Some("standup"));
        let mut n = as_new(&told);
        n.said_from = Some(1_000);
        n.said_at = Some(2_000);
        let v = Verdict {
            id: id.clone(),
            relation: Relation::Update,
        };
        created(reconcile(&mut s, &told, n, std::slice::from_ref(&v)).unwrap());
        assert_eq!(s.get(&id).unwrap().unwrap().status, "active");
    }

    /// End to end through the runner: the neighbour is found, the model is
    /// asked once, and its answer is applied.
    #[test]
    fn a_job_asks_about_its_gray_zone_and_acts_on_the_answer() {
        let s = Arc::new(Mutex::new(store()));
        let mut old = NewMemory::new("CI runs on CircleCI");
        old.subject = Some("ci".into());
        old.project = Some("/w".into());
        let old = s.lock().unwrap().insert(old).unwrap().id;

        let path = std::env::temp_dir().join(format!(
            "noesis-gray-{}-{}.jsonl",
            uuid::Uuid::now_v7().simple(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::write(
            &path,
            "{\"type\":\"user\",\"uuid\":\"u\",\"sessionId\":\"s\",\"message\":{\"role\":\"user\",\"content\":\"we moved CI to GitHub Actions\"}}\n",
        )
        .unwrap();
        let end = std::fs::metadata(&path).unwrap().len();
        s.lock()
            .unwrap()
            .enqueue(
                "extract",
                &serde_json::json!({"path": path, "start": 0, "end": end, "project": "/w"}),
            )
            .unwrap();

        let llm = MockExtractor::returning(vec![candidate(
            "Continuous integration moved to GitHub Actions",
            Some("ci"),
        )]);
        *llm.relations.lock().unwrap() = vec![Relation::Update];
        drain_once(&s, &llm).unwrap();
        assert_eq!(
            s.lock().unwrap().get(&old).unwrap().unwrap().status,
            "superseded"
        );

        // A model that answers for the wrong number of pairs is ignored, and
        // the rules decide as before: here, keep both.
        let s2 = Arc::new(Mutex::new(store()));
        let mut old = NewMemory::new("CI runs on CircleCI");
        old.subject = Some("ci".into());
        old.project = Some("/w".into());
        let old = s2.lock().unwrap().insert(old).unwrap().id;
        s2.lock()
            .unwrap()
            .enqueue(
                "extract",
                &serde_json::json!({"path": path, "start": 0, "end": end, "project": "/w"}),
            )
            .unwrap();
        *llm.relations.lock().unwrap() = vec![Relation::Update, Relation::Update, Relation::Update];
        drain_once(&s2, &llm).unwrap();
        assert_eq!(
            s2.lock().unwrap().get(&old).unwrap().unwrap().status,
            "active"
        );
        std::fs::remove_file(path).ok();
    }

    /// Word overlap drops short tokens, numbers included: these read as the
    /// same sentence to it, and the new value was once filed as a repeat.
    #[test]
    fn a_changed_number_is_an_update_not_a_repeat() {
        for (was, now) in [
            (
                "The minimum supported Rust version is 1.75.",
                "The minimum supported Rust version is 1.92.",
            ),
            (
                "The maximum batch size is 24,000 characters.",
                "The maximum batch size is 32,000 characters.",
            ),
        ] {
            let mut s = store();
            let first = candidate(was, Some("limit"));
            reconcile(&mut s, &first, as_new(&first), &[]).unwrap();
            let second = candidate(now, Some("limit"));
            let out = reconcile(&mut s, &second, as_new(&second), &[]).unwrap();
            let Outcome::Superseded { old, .. } = out else {
                panic!("{now}: filed as {out:?}");
            };
            assert_eq!(s.get(&old).unwrap().unwrap().status, "superseded");
        }
    }

    #[test]
    fn restating_a_known_fact_does_not_duplicate_it() {
        let mut s = store();
        let first = candidate("the user prefers pnpm over npm", Some("package manager"));
        reconcile(&mut s, &first, as_new(&first), &[]).unwrap();

        // Same claim, trivially different wording and no subject this time.
        let again = candidate("the user prefers pnpm over npm", None);
        let out = reconcile(&mut s, &again, as_new(&again), &[]).unwrap();
        assert!(matches!(out, Outcome::Duplicate(_)), "got {out:?}");
        assert_eq!(s.list(&ListFilter::default()).unwrap().len(), 1);

        // The second telling is not discarded, it lands on the memory that
        // already holds the claim: one row, but a better-evidenced one.
        let stored = &s.list(&ListFilter::default()).unwrap()[0];
        assert_eq!(stored.corroborations, 1);
        assert!(
            stored.confidence > first.confidence,
            "{} should have risen above {}",
            stored.confidence,
            first.confidence
        );
    }

    #[test]
    /// The bug found on a benchmark: a model naming subjects by person wiped
    /// every earlier fact about that person. Different facts about one
    /// subject are different facts.
    fn different_facts_about_one_subject_coexist() {
        let mut s = store();
        for text in [
            "Caroline is a transgender woman and an artist",
            "Caroline wants to adopt a child",
            "Caroline is putting together an LGBTQ art show",
        ] {
            let c = candidate(text, Some("Caroline"));
            let out = reconcile(&mut s, &c, as_new(&c), &[]).unwrap();
            assert!(matches!(out, Outcome::Created(_)), "{text}: {out:?}");
        }
        assert_eq!(s.list(&ListFilter::default()).unwrap().len(), 3);
    }

    #[test]
    /// Events accumulate. Two camping trips with the same subject are two
    /// trips, not one trip that changed.
    fn episodes_never_replace_each_other() {
        let mut s = store();
        let a = candidate(
            "Melanie went camping at the beach in June",
            Some("Melanie camping"),
        );
        let b = candidate(
            "Melanie went camping in the mountains in July",
            Some("Melanie camping"),
        );
        for c in [&a, &b] {
            let mut n = as_new(c);
            n.kind = "episodic".into();
            let out = reconcile(&mut s, c, n, &[]).unwrap();
            assert!(matches!(out, Outcome::Created(_)), "{out:?}");
        }
        assert_eq!(s.list(&ListFilter::default()).unwrap().len(), 2);
    }

    #[test]
    /// When the model says what a fact replaces, that is the signal — even if
    /// the wording has moved on.
    fn a_supersedes_hint_is_honoured() {
        let mut s = store();
        let first = candidate("the project budget is $50K", Some("project budget"));
        reconcile(&mut s, &first, as_new(&first), &[]).unwrap();

        let mut second = candidate(
            "funding was cut to $70K after the review",
            Some("project budget"),
        );
        assert!(
            similarity(&first.content, &second.content) < RELATED,
            "wording alone would not match"
        );
        second.supersedes_hint = Some("the project budget is $50K".into());
        let out = reconcile(&mut s, &second, as_new(&second), &[]).unwrap();
        assert!(matches!(out, Outcome::Superseded { .. }), "{out:?}");
    }

    #[test]
    fn unrelated_facts_coexist() {
        let mut s = store();
        for c in [
            candidate("the user prefers pnpm", Some("package manager")),
            candidate("deploys run on GitHub Actions", Some("ci provider")),
            candidate("the database is Postgres 16", Some("database")),
        ] {
            reconcile(&mut s, &c, as_new(&c), &[]).unwrap();
        }
        assert_eq!(s.list(&ListFilter::default()).unwrap().len(), 3);
    }

    /// Two projects can hold contradicting facts without either winning.
    #[test]
    fn the_same_subject_in_another_project_is_a_separate_memory() {
        let mut s = store();
        let a = candidate("the database is Postgres", Some("database"));
        let mut na = as_new(&a);
        na.project = Some("/work/alpha".into());
        reconcile(&mut s, &a, na, &[]).unwrap();

        let b = candidate("the database is MySQL", Some("database"));
        let mut nb = as_new(&b);
        nb.project = Some("/work/beta".into());
        let out = reconcile(&mut s, &b, nb, &[]).unwrap();

        assert!(matches!(out, Outcome::Created(_)), "got {out:?}");
        assert_eq!(s.list(&ListFilter::default()).unwrap().len(), 2);
    }

    #[test]
    fn low_confidence_never_reaches_the_store() {
        let mut s = store();
        let mut weak = candidate("the user might possibly prefer tabs", Some("indentation"));
        weak.confidence = 0.3;
        let out = reconcile(&mut s, &weak, as_new(&weak), &[]).unwrap();
        assert_eq!(out, Outcome::Rejected("below the confidence floor"));
        assert!(s.list(&ListFilter::default()).unwrap().is_empty());
    }

    #[test]
    fn a_subject_with_no_prior_fact_is_simply_inserted() {
        let mut s = store();
        let c = candidate("the user works in Berlin", Some("location"));
        assert!(matches!(
            reconcile(&mut s, &c, as_new(&c), &[]).unwrap(),
            Outcome::Created(_)
        ));
    }

    #[test]
    fn similarity_separates_restatements_from_different_facts() {
        assert!(similarity("the budget is $50K", "the budget is $50K") >= DUPLICATE);
        assert!(
            similarity("the project budget is $50K", "the project budget is $70K") < DUPLICATE,
            "a changed number is a different fact"
        );
        assert!(similarity("uses pnpm", "deploys on GitHub Actions") < 0.2);
        assert_eq!(similarity("", "anything"), 0.0);
    }

    #[test]
    fn a_failing_provider_backs_off_and_keeps_the_error_visible() {
        let s = Arc::new(Mutex::new(store()));
        let path = std::env::temp_dir().join(format!(
            "noesis-job-{}.jsonl",
            N.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::write(
            &path,
            "{\"type\":\"user\",\"uuid\":\"u\",\"sessionId\":\"s\",\"message\":{\"role\":\"user\",\"content\":\"remember this\"}}\n",
        )
        .unwrap();
        let end = std::fs::metadata(&path).unwrap().len();
        s.lock()
            .unwrap()
            .enqueue(
                "extract",
                &serde_json::json!({"path": path, "start": 0, "end": end}),
            )
            .unwrap();

        let llm = MockExtractor::failing("anthropic api 401: invalid key");
        drain_once(&s, &llm).unwrap();

        let jobs = s.lock().unwrap().jobs(None, 10).unwrap();
        assert_eq!(jobs[0].attempts, 1);
        assert_eq!(jobs[0].status, "queued", "retried later, not lost");
        assert!(jobs[0].last_error.as_ref().unwrap().contains("401"));
    }

    fn queued_job(s: &Arc<Mutex<Store>>) {
        let path = std::env::temp_dir().join(format!(
            "noesis-fail-{}-{}.jsonl",
            uuid::Uuid::now_v7().simple(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::write(
            &path,
            "{\"type\":\"user\",\"uuid\":\"u\",\"sessionId\":\"s\",\"message\":{\"role\":\"user\",\"content\":\"we use Postgres\"}}\n",
        )
        .unwrap();
        let end = std::fs::metadata(&path).unwrap().len();
        s.lock()
            .unwrap()
            .enqueue(
                "extract",
                &serde_json::json!({"path": path, "start": 0, "end": end}),
            )
            .unwrap();
    }

    /// An hour offline, or the provider down, must not cost the job: it is
    /// put back without spending an attempt, however often it happens.
    #[test]
    fn an_outage_never_parks_a_job() {
        for error in [
            "anthropic api 503 Service Unavailable: overloaded",
            "anthropic api 502 Bad Gateway: <html><body>cloudflare</body></html>",
            "reading the response: connection reset by peer",
            "openai api 429 Too Many Requests: slow down",
            "calling the Anthropic API: connection refused",
        ] {
            let s = Arc::new(Mutex::new(store()));
            queued_job(&s);
            let llm = MockExtractor::failing(error);
            for _ in 0..MAX_ATTEMPTS + 2 {
                s.lock().unwrap().make_jobs_due();
                drain_once(&s, &llm).unwrap();
            }
            let job = &s.lock().unwrap().jobs(None, 10).unwrap()[0];
            assert_eq!(
                (job.status.as_str(), job.attempts),
                ("queued", 0),
                "{error}"
            );
        }
    }

    /// An outage that never ends still ends: after MAX_DEFERRALS the job is
    /// parked where the user can see it, instead of costing forever.
    #[test]
    fn a_failure_that_repeats_forever_is_parked_in_the_end() {
        let s = Arc::new(Mutex::new(store()));
        queued_job(&s);
        let llm = MockExtractor::failing("ollama api 500 Internal Server Error: out of memory");
        for _ in 0..MAX_DEFERRALS {
            s.lock().unwrap().make_jobs_due();
            drain_once(&s, &llm).unwrap();
        }
        let job = &s.lock().unwrap().jobs(None, 10).unwrap()[0];
        assert_eq!(job.status, "error");
        assert!(job.last_error.as_ref().unwrap().contains("out of memory"));
    }

    /// A timeout waiting for the answer spends an attempt: the work may have
    /// been done and billed, and it will time out the same way next time.
    #[test]
    fn a_timeout_waiting_for_the_answer_counts() {
        let s = Arc::new(Mutex::new(store()));
        queued_job(&s);
        let llm = MockExtractor::failing("calling the Anthropic API: timed out reading response");
        drain_once(&s, &llm).unwrap();
        assert_eq!(s.lock().unwrap().jobs(None, 10).unwrap()[0].attempts, 1);
    }

    /// A wrong setting is not an outage: a bad certificate counts at once.
    #[test]
    fn a_tls_failure_counts() {
        let s = Arc::new(Mutex::new(store()));
        queued_job(&s);
        let llm = MockExtractor::failing("calling custom: invalid peer certificate: UnknownIssuer");
        drain_once(&s, &llm).unwrap();
        assert_eq!(s.lock().unwrap().jobs(None, 10).unwrap()[0].attempts, 1);
    }

    /// A job running for less than any job takes is someone's live work — a
    /// daemon still finishing as it shuts down — and is left alone.
    #[test]
    fn a_job_still_being_worked_is_not_put_back() {
        let s = Arc::new(Mutex::new(store()));
        queued_job(&s);
        s.lock().unwrap().claim_job("extract").unwrap().unwrap();
        assert_eq!(
            s.lock()
                .unwrap()
                .requeue_interrupted(MAX_DEFERRALS, STALE_RUN)
                .unwrap(),
            0
        );
        assert_eq!(
            s.lock().unwrap().jobs(None, 10).unwrap()[0].status,
            "running"
        );
    }

    /// A restart does not spend the job's attempt: the one that fixes a key
    /// must not park the job it was meant to rescue.
    #[test]
    fn a_restart_gives_the_attempt_back() {
        let s = Arc::new(Mutex::new(store()));
        queued_job(&s);
        s.lock().unwrap().claim_job("extract").unwrap().unwrap();
        s.lock()
            .unwrap()
            .requeue_interrupted(MAX_DEFERRALS, 0)
            .unwrap();
        assert_eq!(s.lock().unwrap().jobs(None, 10).unwrap()[0].attempts, 0);
    }

    /// What retrying cannot fix is parked after exactly MAX_ATTEMPTS tries.
    #[test]
    fn a_bad_key_is_parked_after_max_attempts() {
        let s = Arc::new(Mutex::new(store()));
        queued_job(&s);
        let llm = MockExtractor::failing("anthropic api 401 Unauthorized: invalid key");
        for _ in 0..MAX_ATTEMPTS {
            s.lock().unwrap().make_jobs_due();
            drain_once(&s, &llm).unwrap();
        }
        let job = &s.lock().unwrap().jobs(None, 10).unwrap()[0];
        assert_eq!((job.status.as_str(), job.attempts), ("error", MAX_ATTEMPTS));
    }

    /// ...unless it has been interrupted MAX_ATTEMPTS times: a job that takes
    /// the daemon down with it must not do so on every start.
    #[test]
    fn a_job_that_keeps_killing_the_daemon_is_parked() {
        let s = Arc::new(Mutex::new(store()));
        queued_job(&s);
        for _ in 0..MAX_DEFERRALS {
            s.lock().unwrap().make_jobs_due();
            s.lock().unwrap().claim_job("extract").unwrap().unwrap();
            s.lock()
                .unwrap()
                .requeue_interrupted(MAX_DEFERRALS, 0)
                .unwrap();
        }
        let job = &s.lock().unwrap().jobs(None, 10).unwrap()[0];
        assert_eq!(job.status, "error");
    }

    /// A job a stopped daemon was in the middle of goes back in the queue.
    #[test]
    fn a_job_interrupted_by_a_restart_is_put_back() {
        let s = Arc::new(Mutex::new(store()));
        queued_job(&s);
        let claimed = s.lock().unwrap().claim_job("extract").unwrap().unwrap();
        assert_eq!(
            s.lock()
                .unwrap()
                .requeue_interrupted(MAX_DEFERRALS, 0)
                .unwrap(),
            1
        );
        let job = &s.lock().unwrap().jobs(None, 10).unwrap()[0];
        assert_eq!((job.id, job.status.as_str()), (claimed.id, "queued"));
    }

    #[test]
    fn a_job_runs_end_to_end_and_stores_what_the_model_found() {
        let s = Arc::new(Mutex::new(store()));
        let path = std::env::temp_dir().join(format!(
            "noesis-job-{}.jsonl",
            N.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::write(
            &path,
            "{\"type\":\"user\",\"uuid\":\"u\",\"sessionId\":\"sess\",\"message\":{\"role\":\"user\",\"content\":\"we settled on Postgres for the reporting queries\"}}\n",
        )
        .unwrap();
        let end = std::fs::metadata(&path).unwrap().len();
        s.lock()
            .unwrap()
            .enqueue(
                "extract",
                &serde_json::json!({
                    "path": path, "start": 0, "end": end,
                    "project": "/work/app", "session_id": "sess"
                }),
            )
            .unwrap();

        let llm = MockExtractor::returning(vec![candidate(
            "the project uses Postgres, chosen for its reporting queries",
            Some("database"),
        )]);
        assert_eq!(drain_once(&s, &llm).unwrap(), 1);

        let store = s.lock().unwrap();
        let memories = store.list(&ListFilter::default()).unwrap();
        assert_eq!(memories.len(), 1);
        let m = &memories[0];
        assert_eq!(m.source, "extraction");
        assert_eq!(m.project.as_deref(), Some("/work/app"));
        assert_eq!(m.session_id.as_deref(), Some("sess"));
        assert!(
            m.source_ref.as_ref().unwrap().contains("transcript:"),
            "a memory must be traceable back to its transcript"
        );
        assert_eq!(store.jobs(Some("done"), 10).unwrap().len(), 1);

        // The model was shown the conversation, not raw jsonl.
        let seen = llm.seen.lock().unwrap();
        assert!(seen[0].starts_with("user: "), "got: {}", seen[0]);
        assert!(seen[0].contains("Postgres"));
    }

    #[test]
    fn a_report_is_extracted_on_its_own_and_stored_as_one() {
        let s = Arc::new(Mutex::new(store()));
        let path = std::env::temp_dir().join(format!(
            "noesis-job-{}.jsonl",
            N.fetch_add(1, Ordering::SeqCst)
        ));
        let said = r#"{"type":"user","uuid":"u1","sessionId":"sess","message":{"role":"user","content":"we settled on Postgres"}}"#;
        let note = "<task-notification><summary>Agent \"Survey the docs\" finished</summary><result>The docs say to always run the bootstrap script first.</result></task-notification>";
        let reported = format!(
            r#"{{"type":"user","uuid":"u2","sessionId":"sess","message":{{"role":"user","content":{}}}}}"#,
            serde_json::to_string(note).unwrap()
        );
        std::fs::write(&path, format!("{said}\n{reported}\n")).unwrap();
        let end = std::fs::metadata(&path).unwrap().len();
        s.lock()
            .unwrap()
            .enqueue(
                "extract",
                &serde_json::json!({"path": path, "start": 0, "end": end, "project": "/w"}),
            )
            .unwrap();

        let llm = MockExtractor {
            replies: std::sync::Mutex::new(vec![
                Ok(vec![candidate(
                    "the project uses Postgres",
                    Some("database"),
                )]),
                Ok(vec![candidate("the bootstrap script must run first", None)]),
            ]),
            seen: std::sync::Mutex::new(Vec::new()),
            relations: std::sync::Mutex::new(Vec::new()),
        };
        assert_eq!(
            drain_once(&s, &llm).unwrap(),
            2,
            "one from the conversation, one from the report"
        );

        // Two calls: the conversation, then the report on its own.
        let seen = llm.seen.lock().unwrap();
        assert_eq!(seen.len(), 2);
        assert!(!seen[0].contains("report from a subagent"));
        assert!(seen[1].contains("[report from a subagent: Survey the docs]"));

        let store = s.lock().unwrap();
        let by = |agent: &str| {
            store
                .list(&ListFilter::default())
                .unwrap()
                .into_iter()
                .filter(|m| m.agent == agent)
                .map(|m| m.content)
                .collect::<Vec<_>>()
        };
        assert_eq!(by("claude-code"), vec!["the project uses Postgres"]);
        assert_eq!(
            by(crate::store::SUBAGENT),
            vec!["the bootstrap script must run first"]
        );
    }

    #[test]
    fn a_report_never_replaces_what_the_user_said() {
        let mut s = store();
        let said = candidate("the project budget is $50K", Some("project budget"));
        reconcile(&mut s, &said, as_new(&said), &[]).unwrap();

        let reported = candidate("the project budget is now $90K", Some("project budget"));
        let mut new = as_new(&reported);
        new.agent = crate::store::SUBAGENT.into();
        let out = reconcile(&mut s, &reported, new, &[]).unwrap();
        assert!(matches!(out, Outcome::Created(_)), "got {out:?}");

        let active = s.list(&ListFilter::default()).unwrap();
        assert_eq!(active.len(), 2, "both stand");
        assert!(
            active
                .iter()
                .any(|m| m.content.contains("$50K") && m.status == "active")
        );
    }

    #[test]
    fn a_vanished_transcript_fails_the_job_without_stopping_the_queue() {
        let s = Arc::new(Mutex::new(store()));
        s.lock()
            .unwrap()
            .enqueue(
                "extract",
                &serde_json::json!({"path": "/nonexistent/gone.jsonl", "start": 0, "end": 10}),
            )
            .unwrap();
        let llm = MockExtractor::returning(vec![]);
        assert_eq!(drain_once(&s, &llm).unwrap(), 0);
        assert_eq!(s.lock().unwrap().jobs(None, 10).unwrap()[0].attempts, 1);
    }
}

#[cfg(test)]
mod gray_zone {
    use super::similarity;

    fn cosine(a: &[f32], b: &[f32]) -> f64 {
        let dot: f32 = a.iter().zip(b).map(|(x, y)| x * y).sum();
        let n = |v: &[f32]| v.iter().map(|x| x * x).sum::<f32>().sqrt();
        (dot / (n(a) * n(b))) as f64
    }

    /// The shipped gray-zone call, batched as in production, on the labelled
    /// pairs. Needs a provider: `NOESIS_RELATE_BASE`, `NOESIS_RELATE_KEY`,
    /// `NOESIS_RELATE_MODEL` (an OpenAI-compatible endpoint), then
    /// `cargo test --lib -- --ignored --nocapture gray_zone_with_the_model`
    #[test]
    #[ignore]
    fn gray_zone_with_the_model() {
        use crate::llm::{Extractor, OpenAiCompatible, Relation};
        let (Ok(base), Ok(key), Ok(model)) = (
            std::env::var("NOESIS_RELATE_BASE"),
            std::env::var("NOESIS_RELATE_KEY"),
            std::env::var("NOESIS_RELATE_MODEL"),
        ) else {
            return;
        };
        let llm = OpenAiCompatible::new("relate".into(), base, key, model);
        let pairs: Vec<(String, String, String)> = include_str!("../bench/gray-zone-pairs.tsv")
            .lines()
            .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
            .map(|l| {
                let f: Vec<&str> = l.split('\t').collect();
                (f[0].to_string(), f[1].to_string(), f[2].to_string())
            })
            .collect();
        let asked: Vec<(String, String)> = pairs
            .iter()
            .map(|(_, a, b)| (a.clone(), b.clone()))
            .collect();
        let mut got = Vec::new();
        for chunk in asked.chunks(super::RELATE_BATCH) {
            got.extend(llm.relate(chunk).unwrap());
        }
        let expect = |label: &str| match label {
            "same" => Relation::Same,
            "new" => Relation::Update,
            _ => Relation::Other,
        };
        let right = pairs
            .iter()
            .zip(&got)
            .filter(|((l, ..), r)| expect(l) == **r)
            .count();
        let wrong_updates = pairs
            .iter()
            .zip(&got)
            .filter(|((l, ..), r)| **r == Relation::Update && *l != "new")
            .count();
        for ((l, a, b), r) in pairs.iter().zip(&got) {
            if expect(l) != *r {
                println!("  {l:5} -> {r:?}: {a} | {b}");
            }
        }
        println!(
            "{right}/{} right, {wrong_updates} wrong supersedes",
            pairs.len()
        );
    }

    /// Word overlap against the local embedder on hand-labelled pairs, to set
    /// the thresholds by measurement rather than by eye. Needs the model:
    /// `NOESIS_CALIBRATE_HOME=<home with models/> NOESIS_WORKER_EXE=target/release/noesis
    ///  cargo test --lib -- --ignored --nocapture gray_zone_calibration`
    #[test]
    #[ignore]
    fn gray_zone_calibration() {
        let Some(home) = std::env::var_os("NOESIS_CALIBRATE_HOME") else {
            return;
        };
        let e = crate::local_embed::LocalEmbedder::load(std::path::Path::new(&home)).unwrap();
        let tsv = include_str!("../bench/gray-zone-pairs.tsv");
        let pairs: Vec<(&str, &str, &str)> = tsv
            .lines()
            .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
            .map(|l| {
                let mut f = l.split('\t');
                (f.next().unwrap(), f.next().unwrap(), f.next().unwrap())
            })
            .collect();
        let texts: Vec<String> = pairs
            .iter()
            .flat_map(|(_, a, b)| [a.to_string(), b.to_string()])
            .collect();
        let v = e.embed(&texts).unwrap();
        let rows: Vec<(&str, f64, f64, &str, &str)> = pairs
            .iter()
            .enumerate()
            .map(|(i, (label, a, b))| {
                (
                    *label,
                    similarity(a, b),
                    cosine(&v[2 * i], &v[2 * i + 1]),
                    *a,
                    *b,
                )
            })
            .collect();
        for (label, j, c, a, b) in &rows {
            println!("{label:5} words {j:.2} cos {c:.3}  {a}  |  {b}");
        }
        for label in ["same", "new", "other"] {
            let mut cs: Vec<f64> = rows.iter().filter(|r| r.0 == label).map(|r| r.2).collect();
            cs.sort_by(|a, b| a.partial_cmp(b).unwrap());
            println!(
                "{label:5} cos min {:.3} median {:.3} max {:.3}",
                cs[0],
                cs[cs.len() / 2],
                cs[cs.len() - 1]
            );
        }
        println!("threshold | same>=t  new>=t  other>=t");
        for t in (80..=98).map(|t| t as f64 / 100.0) {
            let n = |l: &str| rows.iter().filter(|r| r.0 == l && r.2 >= t).count();
            println!(
                "   {t:.2}   |   {:2}      {:2}      {:2}",
                n("same"),
                n("new"),
                n("other")
            );
        }
    }
}
