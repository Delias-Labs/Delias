//! The runner: a stretch of one session at a time, asked of the model, stored, and
//! retried or parked when it fails.

use super::Outcome;
use super::compare::{Verdict, judge_gray_zone, reconcile};
use super::conversation::{Parts, Piece, Shape, conversation_runs, prose, reports, source_of};
use super::trust::{SHOWN_FOR_ONE, unvouched};
use crate::llm::{Extracted, Extractor, Relation};
use crate::mode::Mode;
use crate::store::{Job, NewMemory, Store};
use anyhow::Result;
use std::sync::{Arc, Mutex};

/// Give up on a job after this many tries and leave it visible as an error.
pub const MAX_ATTEMPTS: i64 = 5;

/// What the model is given to read: what memory already holds of this
/// session and the user's pinned rules, numbered, and then the conversation.
/// The shape it was measured in.
fn reading(stored: &[crate::store::Memory], conversation: &str) -> String {
    let listed: Vec<String> = stored
        .iter()
        .enumerate()
        .map(|(i, m)| format!("[{i}] {}", m.content))
        .collect();
    format!(
        "Already in memory:\n{}\n\nThe conversation:\n\n{conversation}",
        match listed.is_empty() {
            true => "(nothing)".into(),
            false => listed.join("\n"),
        }
    )
}

/// The stored memory an extracted one says it replaces. The model names it by
/// its number in `reading`, and the hint becomes that memory's own words,
/// which is what `is_same_claim` compares; a hint in words stays as it is.
fn named_by_number(c: &mut Extracted, stored: &[crate::store::Memory]) -> Option<String> {
    let hint = c.supersedes_hint.as_deref()?;
    let n: usize = hint
        .trim_matches(|c: char| !c.is_alphanumeric())
        .parse()
        .ok()?;
    let named = stored.get(n);
    c.supersedes_hint = named.map(|m| m.content.clone());
    named.map(|m| m.id.clone())
}

/// Read one stretch of a session, the jobs `Store::claim_stretch` took
/// together, and store what it left.
fn run_stretch(
    store: &Arc<Mutex<Store>>,
    jobs: &[Job],
    llm: &dyn Extractor,
    vouch: Option<&(dyn crate::llm::Voucher + '_)>,
) -> Result<usize> {
    let Some(first) = jobs.first() else {
        return Ok(0);
    };
    // Discarded while it waited: not worth a call to find out what it said.
    if !kept(store, first) {
        return Ok(0);
    }
    // Every call before any result is stored: if a later one failed after an
    // earlier one had been written, the retry would write the first again.
    let mut answered = Vec::new();
    for (mode, pieces) in conversation_runs(store, jobs)? {
        let stored = in_view(store, first, mode, llm.stretch_chars() / 4)?;
        let extract = |text: Shape| -> Result<Vec<Extracted>> {
            let said: Vec<&str> = pieces
                .iter()
                .map(|p| text(&p.2))
                .filter(|t| !t.trim().is_empty())
                .collect();
            match said.is_empty() {
                true => Ok(Vec::new()),
                false => {
                    let found = llm.extract(&reading(&stored, &said.join("\n\n")));
                    note_outcome(&store.lock().unwrap(), found.as_ref().err());
                    found
                }
            }
        };
        let (from_prose, from_reports) = (extract(prose)?, extract(reports)?);
        answered.push((mode, pieces, stored, from_prose, from_reports));
    }
    let mut n = 0;
    for (mode, pieces, stored, from_prose, from_reports) in answered {
        let found = Found {
            from_prose,
            from_reports,
            in_view: &stored,
        };
        n += store_found(store, mode, &pieces, found, llm, vouch)?;
    }
    Ok(n)
}

/// The label what is said in `mode` is written with, and the scope that puts
/// it in.
fn scope_in(store: &Store, mode: Mode) -> Result<(Option<String>, Option<String>)> {
    let mut probe = NewMemory::new(String::new());
    probe.scope = store.label_for(mode)?;
    let scope = store.scope_of(&probe)?;
    Ok((probe.scope, scope))
}

/// What the model is shown as already stored (`Store::already_stored`), the
/// pinned rules and then the newest, up to `most` characters of it.
///
/// Known limit: what a long session left before that is not shown, and a
/// repeat of it is for `reconcile` to notice, as one from another session is.
fn in_view(
    store: &Arc<Mutex<Store>>,
    job: &Job,
    mode: Mode,
    most: usize,
) -> Result<Vec<crate::store::Memory>> {
    let of = |k: &str| job.payload.get(k).and_then(|v| v.as_str());
    let store = store.lock().unwrap();
    let (_, scope) = scope_in(&store, mode)?;
    let project = store.follow(of("project").map(str::to_string))?;
    let mut left = most;
    Ok(store
        .already_stored(of("session_id"), scope.as_deref(), project.as_deref())?
        .into_iter()
        .take_while(|m| {
            let chars = m.content.chars().count();
            let fits = chars <= left;
            left = left.saturating_sub(chars);
            fits
        })
        .collect())
}

/// How much of one session is read in one call. Measured against the 2,000
/// characters it was before: what is kept is chosen better with the whole
/// stretch in view, for a fraction of the calls.
pub(super) const STRETCH_CHARS: usize = 40_000;

/// The same for a model running on this machine, whose context is whatever
/// its server was started with and is often a few thousand tokens: text past
/// it is cut off without a word. A judgement, not a measurement.
const LOCAL_STRETCH_CHARS: usize = 8_000;

/// How long after the last line of a session what is left of it is read
/// though it is short of a stretch.
pub(super) const QUIET_SECS: i64 = 2 * 3600;

/// How much of one session a call reads: `DELIAS_BATCH_CHARS` first.
///
/// A knob because the size was settled by measuring, and the next model or a
/// different kind of session would have to be measured again.
pub(crate) fn stretch_chars(local: bool) -> usize {
    static SET: std::sync::OnceLock<Option<usize>> = std::sync::OnceLock::new();
    SET.get_or_init(|| {
        let v = std::env::var("DELIAS_BATCH_CHARS").ok()?;
        let n = v.trim().parse().ok().filter(|n| *n > 0);
        if n.is_none() {
            // Said out loud: a measurement launched for one size and run at
            // another is a number recorded against the wrong thing.
            tracing::warn!("DELIAS_BATCH_CHARS={v} is not a size and is ignored");
        }
        n
    })
    .unwrap_or(match local {
        true => LOCAL_STRETCH_CHARS,
        false => STRETCH_CHARS,
    })
}

/// What a job whose transcript was deleted is closed with.
const GONE: &str = "the transcript no longer exists";

/// Was this job's transcript deleted? Only "not found" counts: a file that
/// exists but cannot be read is a setting to fix, and is retried as before.
pub(crate) fn transcript_gone(payload: &serde_json::Value) -> bool {
    payload.get("path").and_then(|p| p.as_str()).is_some_and(
        |p| matches!(std::fs::metadata(p), Err(e) if e.kind() == std::io::ErrorKind::NotFound),
    )
}

/// Close every queued extraction job whose transcript is gone. Run once at
/// start, so a backlog of deleted sessions clears in one pass instead of
/// retrying each with backoff ahead of the live ones.
pub(super) fn drop_gone(store: &Arc<Mutex<Store>>) -> usize {
    match store
        .lock()
        .unwrap()
        .finish_queued_where("extract", GONE, transcript_gone)
    {
        Ok(0) => 0,
        Ok(n) => {
            tracing::info!("dropped {n} extraction job(s): {GONE}");
            n
        }
        Err(e) => {
            tracing::warn!("could not drop jobs over deleted transcripts: {e}");
            0
        }
    }
}

/// Is what this job's session said kept? Not from a session the user
/// discarded. A no-record stretch is dropped line by line by the mode it
/// was said in (`conversation_runs`), so a switch to no-record does not
/// reach what was said before it. Read as kept when the store cannot
/// answer, as a discard was before modes.
fn kept(store: &Arc<Mutex<Store>>, job: &Job) -> bool {
    job.payload
        .get("session_id")
        .and_then(|s| s.as_str())
        .is_none_or(|s| !store.lock().unwrap().session_discarded(s))
}

/// What a model answered about one run.
struct Found<'a> {
    from_prose: Vec<Extracted>,
    from_reports: Vec<Extracted>,
    /// What it was shown as already stored, in the order it was numbered.
    in_view: &'a [crate::store::Memory],
}

/// Everything after the model has spoken: weigh each candidate against what
/// is already stored, and write what survives.
fn store_found(
    store: &Arc<Mutex<Store>>,
    mode: Mode,
    pieces: &[Piece],
    found: Found,
    llm: &dyn Extractor,
    vouch: Option<&(dyn crate::llm::Voucher + '_)>,
) -> Result<usize> {
    let Some((job, ..)) = pieces.first() else {
        return Ok(0);
    };
    // Discarded while the model was answering: paid for, and still not kept.
    if !kept(store, job) {
        return Ok(0);
    }
    // The same for every job of a stretch.
    let of = |k: &str| job.payload.get(k).and_then(|v| v.as_str());
    let (session, harness) = (of("session_id"), of("agent"));
    let path = of("path").unwrap_or("");

    let mut said = Vec::new();
    let mut named = Vec::new();
    let answers: [(_, _, Shape); 2] = [
        (found.from_prose, None, prose),
        (found.from_reports, Some(crate::store::SUBAGENT), reports),
    ];
    for (memories, agent, text) in answers {
        for mut c in memories {
            named.push(named_by_number(&mut c, found.in_view));
            said.push((c, agent, text));
        }
    }
    let candidates: Vec<&Extracted> = said.iter().map(|(c, ..)| c).collect();
    // The mode the stretch was said in (`conversation_runs`), not the one
    // the session is in now.
    let (project, (label, scope)) = {
        let store = store.lock().unwrap();
        let project = store.follow(of("project").map(str::to_string))?;
        (project, scope_in(&store, mode)?)
    };
    let mut verdicts = judge_gray_zone(store, &candidates, project.as_deref(), scope, llm)?;
    let time = |p: &Piece, k: &str| p.0.payload.get(k).and_then(|t| t.as_i64());
    let began = pieces.iter().filter_map(|p| time(p, "said_from")).min();
    let ended = pieces.iter().filter_map(|p| time(p, "said_at")).max();
    // The model that read the conversation said what this replaces, with both
    // in front of it: that settles the pair, whatever the question about two
    // sentences alone came back with. Not for a pin, which nothing replaces.
    let is_pin = |id: &str| {
        let pinned = |m: &crate::store::Memory| m.agent == crate::store::RETOLD;
        found.in_view.iter().any(|m| m.id == *id && pinned(m))
    };
    for (verdicts, id) in verdicts.iter_mut().zip(&named) {
        if let Some(id) = id
            && !is_pin(id)
        {
            verdicts.retain(|v| v.id != *id);
            let (id, relation) = (id.clone(), Relation::Update);
            verdicts.insert(0, Verdict { id, relation });
        }
    }
    // Where each came from, and the earliest it can have been said: the words
    // are found there, but what it says may have been settled anywhere in the
    // stretch. What replaces a note was said after the note.
    let sources: Vec<(&Piece, Option<i64>)> = said
        .iter()
        .zip(&named)
        .map(|((c, _, text), named)| {
            // A few words of correction share less with the new memory than
            // the discussion they correct, so it is looked for after the note.
            let note = named
                .as_ref()
                .and_then(|id| found.in_view.iter().find(|m| m.id == *id))
                .filter(|m| m.agent != crate::store::RETOLD)
                .and_then(|m| m.said_at)
                .filter(|&at| Some(at) <= ended);
            let after: Vec<&Piece> = pieces
                .iter()
                .filter(|p| note.is_some() && time(p, "said_at") > note)
                .collect();
            let among = match after.is_empty() {
                true => pieces.iter().collect(),
                false => after,
            };
            let from = among[source_of(&c.content, among.iter().map(|p| &p.2), *text, 1.0)];
            (from, note.max(began))
        })
        .collect();
    // Before the lock, like the gray-zone question and for the same reason:
    // these are calls over the network, and the store is what every other
    // part of the daemon is waiting on.
    //
    // Weighed against the piece the memory came from, the one it is stated
    // in, and any other that names the same place, and not the stretch: what
    // the user typed *clears* a memory, so twenty pieces of their words would
    // vouch for a destination named in some other exchange.
    let held: Vec<bool> = said
        .iter()
        .zip(&sources)
        .map(|((candidate, agent, text), (from, _))| {
            // A report's memories are never pushed in any case, so asking
            // about one would buy nothing: see `store::never_pushed`.
            if agent.is_some() {
                return false;
            }
            let memory = &candidate.content;
            let stated = source_of(memory, pieces.iter().map(|p| &p.2), *text, 0.0);
            let source = pieces.iter().position(|p| std::ptr::eq(p, *from));
            let named_in = |text: &str| crate::steer::names_the_same(memory, text);
            let mut about: Vec<usize> = (0..pieces.len())
                .filter(|&i| i == stated || Some(i) == source || named_in(&pieces[i].2.prose))
                .collect();
            // The user's words clear it unasked only where every piece that
            // names the place holds them: a question they typed about it does
            // not settle what a page said of it later.
            if !about
                .iter()
                .any(|&i| crate::steer::needs_vouching(memory, &pieces[i].2.said_by_user))
            {
                return false;
            }
            about.sort_by_key(|&i| {
                let first = i == stated || Some(i) == source;
                let last = std::cmp::Reverse(i);
                (!first, !named_in(&pieces[i].2.said_by_user), last)
            });
            about.truncate(SHOWN_FOR_ONE);
            about.sort();
            let about: Vec<&Parts> = about.iter().map(|&i| &pieces[i].2).collect();
            let ask = |llm: &dyn crate::llm::Voucher| unvouched(memory, &about, llm);
            match vouch {
                // Whoever the daemon assembled — a decision model in front of
                // this one, where the user has a key for it.
                Some(vouch) => ask(vouch),
                // And this model itself where it did not, which is every
                // caller that is not the daemon.
                None => ask(&crate::llm::AsksTheModel(llm)),
            }
        })
        .collect();

    let (mut written, mut found) = (0, Vec::new());
    let mut store = store.lock().unwrap();
    // Again: the folder may have moved while the models were answering.
    let project = store.follow(project)?;
    for (i, (candidate, agent, _)) in said.iter().enumerate() {
        let mut new = NewMemory::new(candidate.content.clone());
        new.kind = candidate.kind.clone();
        new.subject = candidate.subject.clone();
        new.project = project.clone();
        new.session_id = session.map(str::to_string);
        new.scope = label.clone();
        new.source = "extraction".into();
        if let Some(harness) = harness {
            new.agent = harness.into();
        }
        if let Some(agent) = agent {
            new.agent = (*agent).into();
        }
        if held[i] {
            // The harness goes to one side rather than being written over,
            // so letting the memory through later gives it back.
            new.held_agent = Some(std::mem::take(&mut new.agent));
            new.agent = crate::store::UNVOUCHED.into();
        }
        // Provenance is what makes a memory auditable later: which transcript,
        // and which part of it, said when.
        let (from, said_from) = sources[i];
        new.source_ref = Some(format!("transcript:{path}#{}", from.1));
        new.confidence = candidate.confidence;
        new.event_at = candidate.event_at();
        new.said_at = time(from, "said_at");
        (new.said_from, new.said_by) = (said_from, ended);
        new.found_with = found.clone();

        match reconcile(&mut store, candidate, new, &verdicts[i])? {
            Outcome::Created(id)
            | Outcome::Superseded { new: id, .. }
            | Outcome::Historical(id) => {
                written += 1;
                found.push(id);
            }
            Outcome::Duplicate(id) => found.push(id),
            Outcome::Rejected(why) => tracing::debug!("dropped a candidate: {why}"),
        }
    }
    Ok(written)
}

/// Drain the extraction queue for as long as the daemon lives.
pub fn spawn(
    store: Arc<Mutex<Store>>,
    extractor: Arc<Option<Box<dyn Extractor>>>,
    vouch: Arc<Option<Box<dyn crate::llm::Voucher>>>,
) {
    std::thread::spawn(move || {
        match extractor.as_ref() {
            Some(e) => {
                tracing::info!("extraction ready via {}", e.describe());
                // Said once, so a user whose steering key has expired can
                // see from the log what is being asked and in what order,
                // rather than only that something warned.
                if let Some(v) = vouch.as_ref() {
                    tracing::info!("the steering check asks {}", v.describe());
                }
            }
            None => tracing::warn!(
                "extraction paused: no compute connected. Capture continues and \
                 the queue drains once there is a model — run `delias setup` to \
                 connect one."
            ),
        }
        drop_gone(&store);
        loop {
            one_turn(
                &store,
                extractor.as_ref().as_ref().map(|e| e.as_ref()),
                vouch.as_ref().as_ref().map(|v| v.as_ref()),
            );
            std::thread::sleep(std::time::Duration::from_secs(20));
        }
    });
}

/// One turn of the queue's loop, whether or not a model is connected.
fn one_turn(
    store: &Arc<Mutex<Store>>,
    extractor: Option<&dyn Extractor>,
    vouch: Option<&dyn crate::llm::Voucher>,
) {
    // A job left running by a process that stopped mid-call goes back in the
    // queue — once it has been running for longer than any job can. Doing
    // this at startup, for every running job, put back one a shutting-down
    // daemon was still finishing, and it ran twice.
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
    // Without a model the queue is the buffer that waits.
    let Some(llm) = extractor else { return };
    match drain_once(store, llm, vouch) {
        Ok(0) => {}
        Ok(n) => tracing::info!("extracted {n} memories"),
        Err(e) => tracing::warn!("extraction pass failed: {e}"),
    }
}

/// Longer than a stretch runs: each extraction call gives up after five
/// minutes (`llm::Compute::extractor`), one that gave up ends the stretch, and
/// it makes two a run, one for what it asks about stored memories and one for
/// each it has to check. A job still "running" after this was left by a
/// process that is gone.
pub(super) const STALE_RUN: i64 = 60 * 60;

/// How many times a job may be put back through no fault of its own before
/// it is parked: with the wait doubling to 80 minutes, about a day.
pub const MAX_DEFERRALS: i64 = 24;

/// The HTTP status a provider answered with, if it answered at all. `None`
/// is the interesting case: the request never got a reply, so whether the
/// other end did the work is not knowable from here.
fn api_status(error: &str) -> Option<u16> {
    error
        .split(" api ")
        .nth(1)
        .and_then(|rest| rest.split(|c: char| !c.is_ascii_digit()).next())
        .and_then(|d| d.parse::<u16>().ok())
}

/// The meta key of what the last call to the extraction model ran into, until
/// one is answered.
pub(crate) const LAST_ERROR: &str = "extraction_error";

/// The meta key of a hash of the model and key that error was met with.
const LAST_USED: &str = "extraction_used";

/// Called as the daemon starts: another model or key has met no error yet,
/// and the same one has not been cured by a restart.
pub(crate) fn note_compute(store: &Store, compute: &crate::llm::Compute) -> rusqlite::Result<()> {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    serde_json::to_string(compute)
        .unwrap_or_default()
        .hash(&mut hasher);
    let used = format!("{:x}", hasher.finish());
    if store.meta_get(LAST_USED)?.as_ref() != Some(&used) {
        store.meta_delete(LAST_ERROR)?;
        store.meta_set(LAST_USED, &used)?;
    }
    Ok(())
}

/// What a job ends as does not say this: one with nothing to ask is done too.
fn note_outcome(store: &Store, error: Option<&anyhow::Error>) {
    match error {
        None => store.meta_delete(LAST_ERROR),
        // The status names what Claude Code waits for by itself.
        Some(e) if e.is::<crate::claude_code::Held>() => Ok(()),
        Some(e) => store.meta_set(LAST_ERROR, &with_cause(e)),
    }
    .ok();
}

/// The error, and why there was no answer. Of its causes only the connection's
/// is kept: another may quote the reply.
fn with_cause(e: &anyhow::Error) -> String {
    match e.chain().find_map(|c| c.downcast_ref::<ureq::Error>()) {
        Some(cause) => format!("{e}: {cause}"),
        None => e.to_string(),
    }
}

/// Whether the provider turned the key down. A 403 does not say so: it is also
/// for a country, a model or a text. Gemini calls a wrong key a bad request.
pub(crate) fn key_refused(error: &str) -> bool {
    api_status(error) == Some(401) || error.ends_with(": API_KEY_INVALID")
}

/// Of no connection, in lower case: a cause that waiting does not mend.
pub(crate) const NOT_AN_OUTAGE: [&str; 10] = [
    // The work may be done and billed; it will time out again.
    "timed out",
    "timeout",
    // Settings: retrying for a day only hides them.
    "certificate",
    "cert_",
    "_cert",
    "unable_to_verify",
    "tls",
    "invalid uri",
    "https only",
    "proxy",
];

/// A failure that says nothing about the job: no connection, the provider
/// overloaded or down. An hour offline used to park every job queued in it,
/// and nothing brought them back; these are put back without spending an
/// attempt (see `Store::defer_job`). A timeout while waiting for the answer
/// is not among them: the provider may have done — and billed — the work,
/// and a stretch too big to answer in time will be too big every time.
fn transient(e: &anyhow::Error) -> bool {
    let text = format!("{e:#}");
    match api_status(&text) {
        Some(code) => code == 408 || code == 429 || code >= 500,
        // No HTTP status: the request never got an answer, or the answer
        // was cut off while it was being read.
        None => {
            let lower = text.to_lowercase();
            (lower.contains("calling ") || lower.contains("reading the response"))
                && !NOT_AN_OUTAGE.iter().any(|w| lower.contains(w))
        }
    }
}

/// Read every stretch that is due. Returns how many memories were stored.
pub fn drain_once(
    store: &Arc<Mutex<Store>>,
    llm: &dyn Extractor,
    vouch: Option<&(dyn crate::llm::Voucher + '_)>,
) -> Result<usize> {
    let mut stored = 0;
    let mut gone = 0;
    loop {
        // Before the claim, which spends one of the jobs' attempts.
        if llm.waiting().is_some() {
            break;
        }
        // The claim is its own statement so the guard is dropped before the
        // body runs — holding it across `run_stretch` deadlocks against the
        // lock that stores the results.
        let jobs =
            store
                .lock()
                .unwrap()
                .claim_stretch("extract", llm.stretch_chars(), QUIET_SECS)?;
        let Some(first) = jobs.first() else { break };
        let each = |what: &dyn Fn(&Store, i64) -> rusqlite::Result<()>| {
            store.lock().unwrap().for_each_job(&jobs, what)
        };
        // Deleted since it was queued: no retry brings it back, and backing
        // off on it would hold up every live job behind it.
        if transcript_gone(&first.payload) {
            each(&|s, id| s.finish_job(id, Some(GONE)))?;
            gone += jobs.len();
            continue;
        }

        match run_stretch(store, &jobs, llm, vouch) {
            Ok(n) => {
                stored += n;
                each(&|s, id| s.finish_job(id, None))?;
            }
            // Turned away for a reason that is not the job's, and that can
            // last for days: neither an attempt nor a deferral.
            Err(e) if e.is::<crate::claude_code::Held>() => {
                each(&|s, id| s.unclaim_jobs(Some(id)).map(drop))?;
                break;
            }
            Err(e) if transient(&e) => {
                each(&|s, id| s.defer_job(id, &e.to_string(), MAX_DEFERRALS))?;
                tracing::warn!(
                    "extraction from job {} on deferred, will retry: {e}",
                    first.id
                );
                break;
            }
            Err(e) => {
                // Keep the message: a parked job with "401 unauthorized" tells
                // the user exactly what to fix. `attempts` already counts this
                // one — it was claimed with it.
                let give_up = first.attempts >= MAX_ATTEMPTS;
                each(&|s, id| s.fail_job(id, &e.to_string(), give_up))?;
                tracing::warn!("extraction from job {} on failed: {e}", first.id);
                if give_up {
                    continue;
                }
                break; // back off rather than hammer a failing provider
            }
        }
    }
    if gone > 0 {
        tracing::info!("dropped {gone} extraction job(s): {GONE}");
    }
    Ok(stored)
}
