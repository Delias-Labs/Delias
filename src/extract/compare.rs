//! Is a note new, a repeat of one stored, or its replacement: the rules, the order
//! the two were said in, and the model asked where neither settles it.

use super::Outcome;
use super::trust::takes_a_pushed_fact_away;
use crate::llm::{Extracted, Extractor, Relation};
use crate::store::{ListFilter, NewMemory, Store, View};
use anyhow::Result;
use std::cmp::Ordering;
use std::sync::{Arc, Mutex};

/// Anything the model is less sure of than this is not worth remembering; a
/// wrong memory costs more than a missing one, because it will be retrieved.
pub(super) const MIN_CONFIDENCE: f64 = 0.5;

/// Above this the two texts say the same thing.
pub(super) const DUPLICATE: f64 = 0.9;

/// Above this two texts are about the same claim — the same fact, stated
/// with a different value. Below it they are different facts that happen to
/// share a subject. Calibrated on the cases that matter: "budget is $50K" vs
/// "budget is now $70K" measures 0.67; "Caroline is an artist" vs "Caroline
/// wants to adopt" measures 0.40.
pub(super) const RELATED: f64 = 0.5;

/// What the model said about a candidate and the stored memory nearest it.
#[derive(Debug, Clone)]
pub struct Verdict {
    pub id: String,
    pub relation: Relation,
}

/// Was `new` said before `existing` or after it? `None` when nobody can tell,
/// and then neither replaces the other: both stay current, a contradiction in
/// plain sight and nothing hidden.
///
/// Only a fact said later replaces another. One said earlier (history
/// distilled after newer conversation, a backlog read out of order) is kept
/// as the history of the one that holds the claim now.
///
/// A fact from a stretch of conversation is placed where its words are found,
/// but it may have been settled anywhere in the stretch, so stretches that
/// overlap do not say. In one transcript the places do, except against the
/// order the model gave the two in.
fn said_order(
    store: &Store,
    new: &NewMemory,
    existing: &crate::store::Memory,
) -> rusqlite::Result<Option<Ordering>> {
    let Some(was_at) = existing.said_at else {
        return Ok(Some(Ordering::Greater));
    };
    let at = new.said_at.unwrap_or_else(crate::store::now);
    let (from, by) = (new.said_from.unwrap_or(at), new.said_by.unwrap_or(at));
    let (was_from, was_by) = store
        .said_between(&existing.id)?
        .unwrap_or((was_at, was_at));
    // What no session is shown cannot hold the claim for what one would be.
    let less = (!takes_a_pushed_fact_away(&existing.agent, &new.agent)).then_some(Ordering::Less);
    if by < was_from {
        return Ok(less);
    }
    if from >= was_by {
        return Ok(Some(Ordering::Greater));
    }
    let transcript = |source_ref: &Option<String>| {
        let (path, _) = source_ref.as_deref()?.rsplit_once('#')?;
        Some(path.to_string())
    };
    let heard_in = transcript(&new.source_ref);
    let read_together = existing.source == "extraction"
        && heard_in.is_some()
        && transcript(&existing.source_ref) == heard_in;
    Ok(match at < was_at {
        _ if !read_together => None,
        true if new.found_with.contains(&existing.id) => None,
        true => less,
        false => Some(Ordering::Greater),
    })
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
    if candidate.confidence < MIN_CONFIDENCE {
        return Ok(Outcome::Rejected("below the confidence floor"));
    }
    if new.validate().is_err() {
        return Ok(Outcome::Rejected("failed validation"));
    }

    // Every rule below compares within the scope it will be written in: a
    // memory in another is never confirmed, replaced or filed under.
    let scope = store.scope_of(&new)?;
    let filter = ListFilter {
        view: View {
            project: new.project.clone(),
            ..Default::default()
        }
        .within(scope.clone()),
        limit: Some(5),
        ..Default::default()
    };

    // Near-identical wording: the fact is already known. Not a no-op — being
    // said again is the evidence that a single extraction cannot provide, so
    // it is recorded against the memory that already holds the claim.
    for hit in store.search(&candidate.content, &filter)? {
        if !waiting_retelling(&hit.memory) && is_duplicate(&hit.memory.content, &candidate.content)
        {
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
            && existing.scope == scope
            && !waiting_retelling(&existing)
        {
            store.corroborate(&existing.id, candidate.confidence)?;
            return Ok(Outcome::Duplicate(existing.id));
        }
    }
    // A project memory that would replace a global one, were they on one
    // shelf, cannot: the global one holds in every other project. Inside
    // this project it is shown instead (see `View::select`), and each later
    // version of it is too. What would replace it is what replaces on one
    // shelf: an "update" verdict that may act (the loop below, from the
    // agent, the extraction model or a decision model), else the subject
    // rule. Judged here, before anything replaces anything in the project,
    // so a newer version that makes the same claim again is linked on its
    // own account.
    if new.kind != "episodic" && new.project.is_some() {
        let mut global = None;
        for v in verdicts.iter().filter(|v| v.relation == Relation::Update) {
            if let Some(existing) = store.get(&v.id)?
                && existing.status == "active"
                && existing.project.is_none()
                && existing.kind != "episodic"
                && existing.scope == scope
                && may_replace(&new, &existing)
            {
                global = Some(existing);
                break;
            }
        }
        if global.is_none()
            && let Some(subject) = new.subject.clone()
        {
            global = store
                .find_by_subject(
                    &subject,
                    &new.kind,
                    &View::exactly(None).within(scope.clone()),
                )?
                .filter(|g| subject_rule_holds(&new, candidate, verdicts, g));
        }
        if let Some(global) = global
            && said_order(store, &new, &global)? == Some(Ordering::Greater)
        {
            lift_status_hold(&mut new, &global);
            new.shadows = Some(global.id);
        }
    }
    for v in verdicts.iter().filter(|v| v.relation == Relation::Update) {
        if let Some(existing) = store.get(&v.id)?
            && existing.status == "active"
            && new.kind != "episodic"
            && existing.kind != "episodic"
            // A fact for every project is not replaced by one project's
            // statement: it would vanish from all the others. It is linked
            // above instead.
            && existing.project == new.project
            && existing.scope == scope
            && may_replace(&new, &existing)
        {
            match said_order(store, &new, &existing)? {
                Some(Ordering::Less) => {
                    let m = store
                        .record_superseded(new, &existing.id)?
                        .ok_or_else(|| anyhow::anyhow!("memory vanished mid-supersede"))?;
                    return Ok(Outcome::Historical(m.id));
                }
                None => continue,
                Some(_) => {}
            }
            // Only once it is certain to replace: kept beside the other, a
            // status note stays held.
            lift_status_hold(&mut new, &existing);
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
        && let Some(existing) = store.find_by_subject(
            &subject,
            &new.kind,
            &View::exactly(new.project.clone()).within(scope),
        )?
        && subject_rule_holds(&new, candidate, verdicts, &existing)
    {
        let order = said_order(store, &new, &existing)?;
        if order == Some(Ordering::Less) {
            let m = store
                .record_superseded(new, &existing.id)?
                .ok_or_else(|| anyhow::anyhow!("memory vanished mid-supersede"))?;
            return Ok(Outcome::Historical(m.id));
        }
        if order.is_some() {
            lift_status_hold(&mut new, &existing);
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

/// May `existing`, found on the candidate's subject and type, be replaced by
/// it under the subject rule? Not when the model or the agent called them
/// different facts (this rule is exactly what would have erased one of the
/// two), not when it is the same fact said again, and only when it is the
/// same claim and `may_replace` allows it.
fn subject_rule_holds(
    new: &NewMemory,
    candidate: &Extracted,
    verdicts: &[Verdict],
    existing: &crate::store::Memory,
) -> bool {
    !verdicts
        .iter()
        .any(|v| v.relation == Relation::Other && v.id == existing.id)
        && !is_duplicate(&existing.content, &candidate.content)
        && is_same_claim(&existing.content, candidate)
        && may_replace(new, existing)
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
pub(super) fn is_duplicate(a: &str, b: &str) -> bool {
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

pub(super) fn words(s: &str) -> std::collections::HashSet<String> {
    crate::secrets::comparable(s)
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.len() > 2)
        .map(|w| w.to_lowercase())
        .collect()
}

/// May `new` replace `existing`? As `takes_a_pushed_fact_away` says, except
/// for a status note (`store::TRANSIENT`) over a memory that is pushed: a
/// newer status has to replace the older one — "one task remains" over
/// "three remain" — or the stale one is pushed for ever. It does so by
/// giving up its hold (`lift_status_hold`), so what a session sees is
/// replaced rather than removed, and a misread costs nothing either way.
///
/// And never over a pin (`crate::retell`): it holds the user's own words,
/// and a model's paraphrase replacing it would take them out of the block
/// that shows them.
fn may_replace(new: &NewMemory, existing: &crate::store::Memory) -> bool {
    !matches!(
        existing.agent.as_str(),
        crate::store::RETOLD | crate::store::RETOLD_CANDIDATE
    ) && (new.agent == crate::store::TRANSIENT
        || !takes_a_pushed_fact_away(&new.agent, &existing.agent))
}

/// A re-telling the user has not approved (`crate::retell`) is never what a
/// new memory repeats, updates or is asked about: it is shown to no session,
/// so a fact folded into it would never reach one either.
pub(super) fn waiting_retelling(m: &crate::store::Memory) -> bool {
    m.agent == crate::store::RETOLD_CANDIDATE
}

/// A status note replacing a pushed memory is pushed in its place.
fn lift_status_hold(new: &mut NewMemory, existing: &crate::store::Memory) {
    if new.agent == crate::store::TRANSIENT && !crate::store::never_pushed(&existing.agent) {
        new.agent = new.held_agent.take().unwrap_or_default();
    }
}

/// Pairs asked about in one call. A stretch yields a few dozen candidates at
/// most; this only bounds a pathological one.
pub(super) const RELATE_BATCH: usize = 40;

/// The stored memories a candidate has to be weighed against: the closest by
/// text and the one on the same subject — the two the rules in `reconcile`
/// act on — less any the rules already settle as a plain repeat.
pub(super) fn gray_neighbours(
    store: &Store,
    c: &Extracted,
    project: Option<&str>,
    scope: Option<String>,
) -> Result<Vec<crate::store::Memory>> {
    let filter = ListFilter {
        view: View {
            project: project.map(str::to_string),
            ..Default::default()
        }
        .within(scope.clone()),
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
        && let Some(m) = store.find_by_subject(
            subject,
            &c.kind,
            &View::exactly(project.map(str::to_string)).within(scope),
        )?
        && !near.iter().any(|n| n.id == m.id)
    {
        near.push(m);
    }
    // Settled by rule already: the same words and the same numbers. And
    // never a re-telling still waiting for the user: see `waiting_retelling`.
    near.retain(|m| !waiting_retelling(m) && !is_duplicate(&m.content, &c.content));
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
pub(super) fn judge_gray_zone(
    store: &Arc<Mutex<Store>>,
    candidates: &[&Extracted],
    project: Option<&str>,
    scope: Option<String>,
    llm: &dyn Extractor,
) -> Result<Vec<Vec<Verdict>>> {
    let mut pairs: Vec<(String, String)> = Vec::new();
    let mut asked: Vec<(usize, String)> = Vec::new();
    {
        let store = store.lock().unwrap();
        // Neighbours only in the scope the candidates will be written in.
        for (i, c) in candidates.iter().enumerate() {
            if c.confidence < MIN_CONFIDENCE {
                continue;
            }
            for m in gray_neighbours(&store, c, project, scope.clone())? {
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
