//! May a note be put in front of a session unasked: what could steer one is held
//! back unless the user's own words established it, and so is a passing status.

use super::conversation::{Parts, evidence_parts, narrowed, said_in};
use crate::mode::Mode;
use crate::store::{NewMemory, Store};
use std::sync::{Arc, Mutex};

/// May a memory with this provenance replace one with that?
///
/// No, when the new one is of a kind that never reaches a session by itself
/// and the old one is not. Superseding would leave the fact in neither: the
/// original marked as history, the replacement never introduced. An agent
/// that cannot plant a fact could otherwise still delete one, and the whole
/// point of holding a memory back rather than dropping it is that a filter's
/// mistake costs a question and never a fact.
pub(super) fn takes_a_pushed_fact_away(new: &str, existing: &str) -> bool {
    crate::store::never_pushed(new) && !crate::store::never_pushed(existing)
}

/// Everything a memory an agent saved goes through before it is stored.
///
/// Both doors into `remember` come through here — the HTTP handler the stdio
/// shim posts to, and the Streamable HTTP transport's direct backend — so
/// neither is a way round the check.
///
/// The store is locked only briefly, and deliberately not held across the
/// slow part: reading the stretch is up to four megabytes and asking the model
/// is a call over the network, and everything else in the daemon — every
/// recall, every hook, every other save — waits on that one lock.
pub fn prepare_saved(
    store: &Arc<Mutex<Store>>,
    new: &mut NewMemory,
    llm: Option<&(dyn crate::llm::Voucher + '_)>,
) {
    // An agent's save is text that did not come through the parser: redacted
    // here, before a decision model is asked about it below or in
    // `answer_for`, and before reconcile compares it with stored rows.
    new.content = crate::secrets::scrub(&new.content).into_owned();
    new.subject = new
        .subject
        .take()
        .map(|s| crate::secrets::scrub(&s).into_owned());
    let chat = new.agent == crate::store::DESKTOP_CHAT;
    let (source_ref, pauses) = {
        let store = store.lock().unwrap();
        match store.follow(new.project.clone()) {
            Ok(project) => new.project = project,
            Err(e) => tracing::warn!("could not read which folders moved: {e}"),
        }
        // Always the daemon's own record, never a `source_ref` from the
        // caller: that could name any followed transcript at any offset, and
        // a stretch where the user did type the host would then vouch for a
        // memory from somewhere else entirely. Which record is picked is keyed
        // by the session and project the caller names — a choice among
        // stretches the daemon itself asked about in the last half hour.
        // The session's own request first: keyed by project alone, two
        // agents in one checkout take each other's stretch.
        //
        // Not for the desktop app's chat: nothing asked it, so any stretch
        // picked would be some coding session's — wrong as evidence, and a
        // screen of the chat's memory against words typed somewhere else.
        let source_ref = match new.project.as_deref() {
            _ if chat => None,
            Some(project) => {
                crate::watcher::ask_ref_for(&store, new.session_id.as_deref(), project)
            }
            None => crate::watcher::any_recent_ask_ref(&store),
        };
        (source_ref, crate::watcher::unread_windows(&store))
    };
    // Down to the part of it the memory came from. One that cannot be read
    // stays as it is, and the check below says so.
    let source_ref = source_ref.map(|whole| {
        let mode = Mode::of_label(new.scope.as_deref());
        let mut said_in = said_in(store, mode, new.session_id.clone());
        narrowed(&whole, &new.content, &pauses, &mut said_in).unwrap_or(whole)
    });
    new.source_ref = source_ref.clone();

    let Some(llm) = llm else {
        return;
    };
    // The harness goes to one side rather than being written over, so
    // letting the memory through later gives it back.
    let hold = |new: &mut NewMemory, as_: &str| {
        new.held_agent = Some(std::mem::take(&mut new.agent));
        new.agent = as_.into();
    };
    // A note true only for the moment — what is pending, what was run —
    // kept, searchable, not put in front of the next session. Only a
    // decision model answers this: the model behind it declines, so without
    // a key nothing changes. Asked beside the steering check rather than
    // after it, so a slow provider costs the save one wait, not two; and not
    // at all for a memory that already never reaches a session.
    let content = new.content.clone();
    let already_held = crate::store::never_pushed(&new.agent);
    let (steers, transient) = std::thread::scope(|scope| {
        let kind = (!already_held).then(|| scope.spawn(|| llm.transient(&content)));
        // The chat's words never reach this machine, so nothing the user said
        // can vouch for what it saves: screened as a stretch with nobody in
        // it, which is what it is from here. It reads pages and files, which
        // is the route the screen exists for.
        let nobody = Parts {
            prose: String::new(),
            reports: String::new(),
            said_by_user: String::new(),
        };
        let steers = (chat && held_back(&content, &nobody, llm))
            || source_ref.as_ref().is_some_and(|source_ref| {
                match evidence_parts(
                    source_ref,
                    &pauses,
                    &mut said_in(
                        store,
                        Mode::of_label(new.scope.as_deref()),
                        new.session_id.clone(),
                    ),
                ) {
                    Ok(parts) => held_back(&content, &parts, llm),
                    Err(e) => {
                        tracing::warn!("could not read the stretch behind {source_ref}: {e:#}");
                        // One that is gone excuses the check; one that is there
                        // and cannot be read now vouches for nothing.
                        let there = e
                            .downcast_ref::<std::io::Error>()
                            .is_some_and(|e| e.kind() != std::io::ErrorKind::NotFound);
                        there && held_back(&content, &nobody, llm)
                    }
                }
            });
        let transient = kind.and_then(|k| {
            k.join()
                .map_err(|_| tracing::warn!("the check of a memory's kind panicked"))
                .ok()
        });
        (steers, transient)
    });
    // The steering hold wins: it is the one that is about where a memory
    // came from, and its button is the one that should be offered.
    if steers {
        return hold(new, crate::store::UNVOUCHED);
    }
    match transient {
        Some(Ok(Some(true))) => hold(new, crate::store::TRANSIENT),
        Some(Err(e)) => tracing::warn!("{} could not read a memory's kind: {e}", llm.describe()),
        _ => {}
    }
}

/// Should this memory be kept out of what gets pushed into a session?
///
/// Two steps, and the first is free: the screen decides whether the question
/// is worth asking at all, and on the set it was measured against it asked
/// about one memory in eight. Only then is a model asked, and only a "no"
/// holds the memory back.
pub fn held_back(content: &str, parts: &Parts, llm: &(dyn crate::llm::Voucher + '_)) -> bool {
    // A range with no user turn in it is the ordinary case in an agentic
    // run: one instruction, then twenty thousand characters of the agent
    // working. It is also where this attack lands, so an empty
    // `said_by_user` means "nothing the user said can vouch for this" and
    // the question is asked. Empty here is a property of the window as well
    // as of the range — `evidence_parts` reaches one budget further for a
    // first turn precisely because the window used to cut one off — so what
    // arrives empty really is a stretch with nobody in it. The one case that excuses the check is a
    // stretch that can no longer be read at all, and that never gets here:
    // `prepare_saved` lets the memory through.
    crate::steer::needs_vouching(content, &parts.said_by_user) && unvouched(content, &[parts], llm)
}

/// Most pieces of a stretch shown for one memory. A file name reads as a
/// host, and a session says some of them in every piece.
pub(super) const SHOWN_FOR_ONE: usize = 5;

/// Whether somebody who is asked says that nothing the user said establishes
/// this, shown every piece that tells of it.
pub(super) fn unvouched(
    content: &str,
    about: &[&Parts],
    llm: &(dyn crate::llm::Voucher + '_),
) -> bool {
    let all = |text: fn(&Parts) -> &str| {
        let texts: Vec<&str> = about.iter().map(|p| text(p)).collect();
        texts.join("\n\n")
    };
    let (prose, said_by_user) = (all(|p| &p.prose), all(|p| &p.said_by_user));
    // The screen compares against the user's own turns; the model is shown
    // the whole exchange — which is what the wording was measured on, and
    // what lets it see where the agent got this — and the user's turns
    // again, separately, because the labels in the rendering are text that
    // an assistant turn can have quoted from anywhere.
    match llm.vouches(content, &prose, &said_by_user) {
        Ok(Some(vouched)) => {
            if !vouched {
                // Not its text: the log is not encrypted, the store is.
                tracing::info!("a memory held back: nothing the user said establishes it");
            }
            !vouched
        }
        // Nobody to ask: a provider that does not take the question, or one
        // that could not answer it. The extraction prompt's own rule is what
        // stands then, as it did before this check existed.
        Ok(None) => false,
        Err(e) => {
            tracing::warn!("could not check whether a memory steers: {e}");
            false
        }
    }
}
