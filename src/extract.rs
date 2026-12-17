//! Turning what was said into typed memories.
//!
//! Two things make them: the runner (`queue`), which reads queued transcript
//! ranges a stretch of one session at a time, and an agent saving one itself
//! (`remember`, here). Both end in the reconciler (`compare`), which decides
//! whether a memory is new, a repeat, or a replacement — which is what keeps
//! the store from becoming an append-only landfill.

mod compare;
mod conversation;
#[cfg(test)]
mod measure;
mod queue;
#[cfg(test)]
mod tests;
mod trust;

use crate::llm::{Extracted, Relation};
use crate::store::{ListFilter, NewMemory, Store, View};
use anyhow::Result;
use compare::{MIN_CONFIDENCE, gray_neighbours, is_duplicate, waiting_retelling};
pub use compare::{Verdict, reconcile, similarity};
pub(crate) use conversation::said_at_ms;
pub use conversation::{Parts, conversation_for, evidence_for, evidence_parts, said_in};
pub use queue::{MAX_ATTEMPTS, MAX_DEFERRALS, drain_once, spawn};
pub(crate) use queue::{stretch_chars, transcript_gone};
use std::sync::{Arc, Mutex};
pub use trust::{held_back, prepare_saved};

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
/// model, and no call anyone else pays for — unless the user connected a
/// decision model, which is asked first (`answer_for`).
pub fn remember(store: &mut Store, new: NewMemory, answer: Option<Verdict>) -> Result<Remembered> {
    // Nothing proves an agent has the tool like its having used it. The
    // greeting at start-up is the ordinary signal; this is what covers a
    // greeting that was lost, and a client that arrived by some route
    // nobody thought to greet from.
    let process = new
        .session_id
        .as_deref()
        .and_then(crate::watcher::claude_process_of);
    if new.agent != crate::store::DESKTOP_CHAT {
        crate::watcher::note_mcp_connected(store, process.as_deref()).ok();
    }
    let mut new = new;
    new.project = store.follow(new.project)?;
    let candidate = as_candidate(&new);
    if let Some(asked) = gray_question(store, &new)? {
        // An answer counts only for the memory the agent was shown: an id
        // made up, or carried over from another question, would otherwise
        // let it replace or absorb any memory at all.
        return Ok(match answer {
            Some(v) if v.id == asked.id => {
                Remembered::Done(reconcile(store, &candidate, new, std::slice::from_ref(&v))?)
            }
            _ => Remembered::Ask(vec![asked]),
        });
    }
    Ok(Remembered::Done(reconcile(store, &candidate, new, &[])?))
}

fn as_candidate(new: &NewMemory) -> Extracted {
    Extracted {
        content: new.content.clone(),
        kind: new.kind.clone(),
        subject: new.subject.clone(),
        confidence: new.confidence,
        supersedes_hint: None,
        event_date: None,
    }
}

/// The one stored memory the rules cannot relate to `new` on their own, if
/// there is one: what the saving agent is asked about — or, before that, a
/// decision model the user connected (see `answer_for`).
pub fn gray_question(store: &Store, new: &NewMemory) -> Result<Option<crate::store::Memory>> {
    let candidate = as_candidate(new);
    if candidate.confidence >= MIN_CONFIDENCE {
        // Only its own scope: an answer about another's memory could not act.
        let scope = store.scope_of(new)?;
        let filter = ListFilter {
            view: View {
                project: new.project.clone(),
                ..Default::default()
            }
            .within(scope.clone()),
            limit: Some(5),
            ..Default::default()
        };
        let already_known = store.search(&candidate.content, &filter)?.iter().any(|h| {
            !waiting_retelling(&h.memory) && is_duplicate(&h.memory.content, &candidate.content)
        });
        if !already_known {
            let near: Vec<_> =
                gray_neighbours(store, &candidate, new.project.as_deref(), scope.clone())?
                    .into_iter()
                    .filter(|m| {
                        (m.subject
                            .as_deref()
                            .is_some_and(|s| !crate::secrets::has_marker(s))
                            && m.subject == candidate.subject)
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
                    .find_by_subject(
                        subject,
                        kind,
                        &View::exactly(new.project.clone()).within(scope),
                    )?
                    .filter(|m| {
                        !waiting_retelling(m) && !is_duplicate(&m.content, &candidate.content)
                    }),
                _ => None,
            };
            return Ok(rule_target.or_else(|| near.first().cloned()));
        }
    }
    Ok(None)
}

/// Settle the gray-zone question with a decision model, where the user
/// connected one, so the saving agent is not asked. Off the lock: it is a
/// call over the network. `None` — no model, no question, or no confident
/// answer — leaves it to the agent, as before.
pub fn answer_for(
    store: &Arc<Mutex<Store>>,
    new: &NewMemory,
    decider: Option<&(dyn crate::llm::Voucher + '_)>,
) -> Option<Verdict> {
    let decider = decider?;
    let asked = gray_question(&store.lock().unwrap(), new).ok()??;
    let pair = [(asked.content.clone(), new.content.clone())];
    let relation = match decider.relate(&pair) {
        Ok(Some(r)) => r.into_iter().next()?,
        Ok(None) => return None,
        Err(e) => {
            tracing::warn!("{} could not relate memories: {e}", decider.describe());
            return None;
        }
    };
    (relation != Relation::Unsure).then_some(Verdict {
        id: asked.id,
        relation,
    })
}
