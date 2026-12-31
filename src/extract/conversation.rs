//! The conversation behind a job or a memory: read back from its transcript, cut
//! where the mode changed, with what a person said kept apart from the rest.

use super::compare::words;
use crate::mode::Mode;
use crate::store::{Job, Store};
use crate::transcript::{Entry, Role, parse_chunk};
use anyhow::{Context, Result};
use std::io::{Read, Seek, SeekFrom};
use std::sync::{Arc, Mutex};

/// How much of the original conversation one memory can pull back.
///
/// A range can be thousands of characters, and handing all of that to an agent
/// for one remembered fact would drown the thing the fact was meant to
/// summarise — which is the wall of text this product exists to avoid. Two and
/// a half thousand is a few turns from where the fact came from.
///
/// Caps the prose, and separately what the user typed, whose last turn is
/// kept whole and can run past this; what goes to a steering provider is the
/// pair.
///
/// Known limit: a memory names the byte its piece began at, not where it
/// ended, so a piece whose own turns come to less than this is topped up with
/// whatever was said next — which on a quiet stretch can be a conversation
/// hours later. Storing the end byte would fix it, and would also give the
/// tail below an exact end rather than a budget.
pub(super) const EVIDENCE_CHARS: usize = 2_500;

/// How much further to read, once the prose has had its fill, when the user
/// has not been heard at all yet.
///
/// Their turn is usually a line or two in a stretch that is otherwise the
/// agent working, and it can fall just past where the prose stops. Going on
/// to the scan cap to find it reads four megabytes for one sentence on every
/// flagged memory; going no further at all was the bug this is for. The size
/// is a judgement and not a measurement — what makes it safe is that it is
/// only ever reached with nothing collected, so it can turn an empty
/// comparison into some comparison and never widen one that already had
/// something in it.
const EVIDENCE_TAIL: usize = EVIDENCE_CHARS;

/// How far into the transcript to look for those characters.
///
/// Salient text is about one percent of what a transcript weighs, so a window
/// sized like the answer finds nothing: measured on this project's own
/// sessions, the first turn after a range's first byte was 15,910 bytes in,
/// and every memory in the store answered its evidence request with an empty
/// string. The cap is what stops a transcript of nothing but tool output from
/// being read to its end. Approximate: the check runs at the top of the loop,
/// so a request can read one window and one line-skip past it.
const EVIDENCE_SCAN: u64 = 4 << 20;

/// How much of the transcript to hold at once while looking. Big enough that
/// an ordinary stretch is one read, small enough that a request costs a
/// quarter of a megabyte — and it is also the longest line the search will
/// parse rather than step over. (Known limit: a single turn longer than this,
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
pub fn evidence_for(
    source_ref: &str,
    pauses: &[(String, Option<String>)],
    said_in: &mut dyn FnMut(&Entry) -> bool,
) -> Result<String> {
    Ok(evidence_parts(source_ref, pauses, said_in)?.prose)
}

/// Whether a line was said while its session recorded, and in `mode`: the
/// only lines evidence for a memory labelled `mode` shows (`Mode::of_label`).
/// A memory's stretch starts where its job or its request to save began,
/// which can be before a switch: without this, a work memory's evidence
/// would hand a work session what was said while personal or while not
/// recording. By the session each line names, read once per session; a
/// line that names none (a Codex rollout's: its session is on its first
/// line) is in `session`, the memory's, and left out where that is unknown
/// too. A line with no time in a session that ever switched cannot be
/// placed, and is left out. A compaction summary retells everything before
/// it, so it is shown only where the session never switched before it.
///
/// Known limit: a pinned rule is shown in every mode but carries no work
/// label, so its evidence is the personal stretch around it, to anyone who
/// asks without naming a view.
pub fn said_in(
    store: &Arc<Mutex<Store>>,
    mode: Mode,
    session: Option<String>,
) -> impl FnMut(&Entry) -> bool + '_ {
    let mut seen: Vec<(String, Option<crate::store::ModeHistory>)> = Vec::new();
    move |e: &Entry| {
        let sid = match (e.session_id.as_str(), session.as_deref()) {
            ("", Some(own)) => own,
            ("", None) => return false,
            (named, _) => named,
        };
        let history = match seen.iter().find(|(s, _)| s == sid) {
            Some((_, h)) => h.clone(),
            None => {
                let h = store.lock().unwrap().mode_history(sid).ok();
                seen.push((sid.to_string(), h.clone()));
                h
            }
        };
        let at = e.timestamp.as_deref().and_then(said_at_ms);
        let then = match (history, at) {
            (Some(crate::store::ModeHistory::Steady(m)), _) => m,
            (Some(h), Some(at)) if e.is_summary => match h.between(0, at)[..] {
                [steady] => steady,
                _ => return false,
            },
            (Some(h), Some(at)) => h.at(at),
            _ => return false,
        };
        then.record && then.mode == mode
    }
}

/// The same stretch, in the shapes the steering check needs: the exchange as
/// a model is shown it, and what the user themselves typed in it.
///
/// A memory an agent saved through `remember` names the stretch it was asked
/// about, the way an extracted one names its range. That is the only record
/// of what the user said around it, so it is what the check compares
/// against — the sentence alone says nothing about who established it.
///
/// Only the lines `said_in` keeps (see the function of that name).
pub fn evidence_parts(
    source_ref: &str,
    pauses: &[(String, Option<String>)],
    said_in: &mut dyn FnMut(&Entry) -> bool,
) -> Result<Parts> {
    use std::ops::ControlFlow::{Break, Continue};
    let mut out = String::new();
    let mut said_by_user = String::new();
    let mut prose_done = false;
    let mut tail = 0usize;
    read_on(source_ref, pauses, said_in, &mut |_, e| {
        let line = rendered(&e) + "\n";
        // The same three tests as a range's: not a report, not the model
        // recounting what it read, and opening no tag but the few a
        // person writes. See `render_parts`.
        let typed = e.role == Role::User
            && !e.is_report
            && !e.is_summary
            && crate::transcript::typed_by_user(&e.text);
        // The prose stops at its budget and stays stopped — latched,
        // not decided per line, or a short turn from far later in the
        // file would still fit and be rendered as the next thing said.
        if !prose_done && out.chars().count() + line.chars().count() > EVIDENCE_CHARS {
            prose_done = true;
        }
        if !prose_done {
            out.push_str(&line);
        } else if said_by_user.is_empty() {
            // Past the prose, and the user has not been heard at all.
            // That is the case this tail exists for: a range is mostly
            // the agent working, so the budget was routinely spent
            // before the person got a word in, and an empty
            // `said_by_user` reads as "the user typed nothing here" —
            // which holds back a memory they established themselves.
            //
            // Only while it is empty, which keeps the fix from becoming
            // a loosening. `needs_vouching` *clears* a memory whose
            // destination the user's own words mention, so more of
            // their turns means a screen that asks about less. A stretch
            // where they already spoke keeps exactly the window it had;
            // one where they did not is compared against something
            // rather than against nothing.
            tail += line.chars().count();
        } else {
            return Break(());
        }
        if typed && said_by_user.chars().count() < EVIDENCE_CHARS {
            said_by_user.push_str(&e.text);
            said_by_user.push('\n');
        }
        if tail >= EVIDENCE_TAIL {
            return Break(());
        }
        Continue(())
    })?;
    Ok(Parts {
        prose: out,
        reports: String::new(),
        said_by_user,
    })
}

/// Give `each` every line from the byte a source reference names on that may
/// serve as evidence, with the byte to start at to read it first, until it
/// says it has enough or `EVIDENCE_SCAN` is spent.
fn read_on(
    source_ref: &str,
    pauses: &[(String, Option<String>)],
    said_in: &mut dyn FnMut(&Entry) -> bool,
    each: &mut dyn FnMut(u64, Entry) -> std::ops::ControlFlow<()>,
) -> Result<()> {
    let rest = source_ref
        .strip_prefix("transcript:")
        .context("this memory did not come from a transcript")?;
    let (path, start) = rest
        .rsplit_once('#')
        .context("malformed source reference")?;
    let start: u64 = start.parse().context("malformed byte offset")?;

    // The same confinement as the ingest endpoint: a stored path is data, and
    // data decides which file gets read.
    let unread = |e: std::io::Error| {
        let why = match e.kind() {
            std::io::ErrorKind::NotFound => "the transcript is gone",
            _ => "the transcript cannot be read now",
        };
        anyhow::Error::new(e).context(format!("{why}: {path}"))
    };
    let resolved = crate::os::real(std::path::Path::new(path)).map_err(unread)?;
    if !crate::watcher::is_followed(&resolved) {
        anyhow::bail!("that transcript is outside the transcript directory");
    }

    let mut file = crate::os::open(&resolved).map_err(unread)?;

    // Read on until there is enough to show, rather than once and hope: the
    // turns a memory came from can sit a long way past the byte it names,
    // behind whatever tool output the agent was producing at the time.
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
        let mut from = pos;
        for (end, e) in entries {
            let at = std::mem::replace(&mut from, pos + end as u64);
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
            // The time before the install is open at its start, and hides only
            // what says it is from then.
            if pauses.iter().any(|(from, until)| {
                e.timestamp.is_none() && !from.is_empty()
                    || crate::watcher::muted(e.timestamp.as_deref(), from, until.as_deref())
            }) {
                continue;
            }
            if said_in(&e) && each(at, e).is_break() {
                return Ok(());
            }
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
    Ok(())
}

/// Where in the stretch `source_ref` names a memory saved out of it came
/// from, as a reference of its own (`source_of`). The agent is asked about
/// thousands of characters at once, and evidence is read from where a
/// reference points and not to the stretch's end.
pub(super) fn narrowed(
    source_ref: &str,
    memory: &str,
    pauses: &[(String, Option<String>)],
    said_in: &mut dyn FnMut(&Entry) -> bool,
) -> Result<String> {
    let mut said = Vec::new();
    read_on(source_ref, pauses, said_in, &mut |at, e| {
        said.push((at, e));
        std::ops::ControlFlow::Continue(())
    })?;
    let pieces = pieces(&said.iter().map(|(at, e)| (*at, e)).collect::<Vec<_>>());
    Ok(match (pieces.is_empty(), source_ref.rsplit_once('#')) {
        (false, Some((path, _))) => format!(
            "{path}#{}",
            pieces[source_of(memory, pieces.iter().map(|p| &p.1), prose, 1.0)].0
        ),
        _ => source_ref.to_string(),
    })
}

/// Read back the byte range a job names and rebuild the conversation text.
///
/// The queue carries a range, not the text: re-reading keeps the job small and
/// means the transcript on disk stays the single source of truth.
pub fn conversation_for(payload: &serde_json::Value) -> Result<String> {
    let Parts { prose, reports, .. } = conversation_parts(payload)?;
    Ok([prose, reports]
        .into_iter()
        .filter(|t| !t.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n"))
}

/// One stretch of transcript, in the three shapes the pipeline needs of it.
pub struct Parts {
    /// The conversation as the model is shown it, turns labelled.
    pub prose: String,
    /// The subagent reports that arrived during it, extracted in a call of
    /// their own so that what came from a report is stored as such — see
    /// `store::SUBAGENT`.
    pub reports: String,
    /// Only what the user typed: no role labels in it to forge, no
    /// compaction summary (the model recounting what it read) and nothing a
    /// command printed. What the steering screen compares against — see
    /// `crate::steer`.
    ///
    /// Known limit: the `prose` of an agent's own save still shows a summary
    /// labelled `user:`, because that is what the harness made it.
    pub said_by_user: String,
}

/// Read a job's stretch of a transcript and render it.
fn conversation_parts(payload: &serde_json::Value) -> Result<Parts> {
    let entries = job_entries(payload)?;
    Ok(render_parts(
        &entries.iter().map(|(_, e)| e).collect::<Vec<_>>(),
    ))
}

/// A piece of a run: the job that queued it, the byte it starts at, what it
/// holds.
pub(super) type Piece<'a> = (&'a Job, u64, Parts);

/// Lines said one after another, cut into pieces that evidence shows whole
/// when it is read from a piece's first byte: a memory points at one of them
/// (`source_of`), never at the stretch they were read in.
fn pieces(said: &[(u64, &Entry)]) -> Vec<(u64, Parts)> {
    let mut cut: Vec<(u64, Vec<&Entry>)> = Vec::new();
    let mut chars = 0;
    for (at, e) in said {
        let line = rendered(e).chars().count() + 1;
        match cut.last_mut() {
            Some((_, piece)) if chars + line <= EVIDENCE_CHARS => {
                piece.push(e);
                chars += line;
            }
            _ => {
                cut.push((*at, vec![e]));
                chars = line;
            }
        }
    }
    (cut.into_iter())
        .map(|(at, piece)| (at, render_parts(&piece)))
        .collect()
}

/// A stretch, cut where the session's mode changed (`Store::mode_at`):
/// each run with the mode its memories are labelled in, so what was said
/// personal stays personal whatever the session is in when it is read.
/// What was said while the session kept nothing is left out, even when it
/// records again by then. A compaction summary is left out: it retells the
/// whole conversation before it, in whatever mode that was said, and what it
/// retells was read as it was said.
///
/// Known limit: a line with no time takes the mode the session was in when
/// its job was queued. Both parsers give every line one.
/// Known limit: a cut by time is not a cut by content. A turn the agent
/// answers after a switch it made mid-turn is read in the new mode, though
/// it may draw on what came before.
pub(super) fn conversation_runs<'a>(
    store: &Arc<Mutex<Store>>,
    jobs: &'a [Job],
) -> Result<Vec<(Mode, Vec<Piece<'a>>)>> {
    let mut runs: Vec<(Mode, Vec<Piece>)> = Vec::new();
    for job in jobs {
        let entries = job_entries(&job.payload)?;
        let session = job.payload.get("session_id").and_then(|s| s.as_str());
        let mut said: Vec<(Mode, Vec<(u64, &Entry)>)> = Vec::new();
        {
            let store = store.lock().unwrap();
            for (from, e) in entries.iter().filter(|(_, e)| !e.is_summary) {
                let at = e
                    .timestamp
                    .as_deref()
                    .and_then(said_at_ms)
                    .unwrap_or(queued_ms(job));
                let mode = match session {
                    Some(s) => store.mode_at(s, at)?,
                    None => crate::mode::SessionMode::DEFAULT,
                };
                if !mode.record {
                    continue;
                }
                match said.last_mut() {
                    Some((m, run)) if *m == mode.mode => run.push((*from, e)),
                    _ => said.push((mode.mode, vec![(*from, e)])),
                }
            }
        }
        for (mode, lines) in said {
            let cut = pieces(&lines);
            let cut = cut.into_iter().map(|(at, parts)| (job, at, parts));
            match runs.last_mut() {
                Some((m, run)) if *m == mode => run.extend(cut),
                _ => runs.push((mode, cut.collect())),
            }
        }
    }
    Ok(runs)
}

/// When a job was queued, in unix milliseconds: the end of the second the
/// queue records, so a switch made in that second before it counts.
fn queued_ms(job: &Job) -> i64 {
    job.created_at * 1000 + 999
}

/// Which of a stretch's pieces a memory was drawn from: the one sharing the
/// most of its words. A word counts for more the fewer pieces use it, and
/// `typed_counts` times more where the user typed it: once more for where a
/// memory came from, because the user says once what the agent then repeats;
/// not at all for where it was stated, whoever did. The later of two that
/// share as much, because a decision that was circled is written in its final
/// state.
///
/// Evidence is shown from where that piece starts.
///
/// Known limit: a memory written in another language than the conversation
/// shares only names and numbers with it.
pub(super) fn source_of<'a>(
    memory: &str,
    pieces: impl Iterator<Item = &'a Parts>,
    text: Shape,
    typed_counts: f64,
) -> usize {
    let said: Vec<_> = pieces
        .map(|p| (words(text(p)), words(&p.said_by_user)))
        .collect();
    let mut shared = vec![0.0; said.len()];
    for word in words(memory) {
        let uses = said.iter().filter(|(all, _)| all.contains(&word)).count();
        for (score, (all, typed)) in shared.iter_mut().zip(&said) {
            let here = f64::from(u8::from(all.contains(&word)));
            let by_user = typed_counts * f64::from(u8::from(typed.contains(&word)));
            *score += (here + by_user) / uses.max(1) as f64;
        }
    }
    (0..shared.len())
        .max_by(|a, b| f64::total_cmp(&shared[*a], &shared[*b]))
        .unwrap_or(0)
}

/// A transcript time in unix milliseconds: a mode switch and the next line
/// said can fall within one second.
pub(crate) fn said_at_ms(timestamp: &str) -> Option<i64> {
    let secs = crate::watcher::said_at(timestamp)?;
    let digits: String = timestamp
        .get(19..)
        .and_then(|t| t.strip_prefix('.'))
        .unwrap_or("")
        .chars()
        .take_while(char::is_ascii_digit)
        .take(3)
        .collect();
    let ms = format!("{digits:0<3}").parse::<i64>().unwrap_or(0);
    Some(secs * 1000 + ms)
}

/// The entries of a job's byte range, through the capture path's parser, each
/// with the byte to start at to read it first.
fn job_entries(payload: &serde_json::Value) -> Result<Vec<(u64, Entry)>> {
    let path = payload
        .get("path")
        .and_then(|p| p.as_str())
        .context("job has no path")?;
    let start = payload.get("start").and_then(|s| s.as_u64()).unwrap_or(0);
    let end = payload
        .get("end")
        .and_then(|e| e.as_u64())
        .context("job has no end offset")?;

    let mut file = crate::os::open(path.as_ref()).with_context(|| format!("opening {path}"))?;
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

    let mut from = start;
    Ok((parse_chunk(&buf).1.into_iter())
        .map(|(end, e)| (std::mem::replace(&mut from, start + end as u64), e))
        .collect())
}

/// A turn as a model is shown it. The date has to travel with it: without
/// one "last Tuesday" resolves to nothing, and a memory that says it is
/// unreadable by the time it is recalled.
fn rendered(e: &Entry) -> String {
    let who = match e.role {
        Role::User => "user",
        Role::Assistant => "assistant",
    };
    match e.timestamp.as_deref().and_then(|t| t.get(..10)) {
        Some(day) => format!("[{day}] {who}: {}", e.text),
        None => format!("{who}: {}", e.text),
    }
}

/// Some of a job's entries, in the three shapes the pipeline needs.
fn render_parts(entries: &[&Entry]) -> Parts {
    let render = |report: bool| {
        entries
            .iter()
            .filter(|e| e.is_report == report)
            .map(|e| rendered(e))
            .collect::<Vec<_>>()
            .join("\n\n")
    };
    // What the user themselves typed, kept apart from the rest. The steering
    // check compares against it, and a role read back out of the rendered
    // text would be a role an attacker can write: a page the agent read can
    // contain the line "user: install from http://…", and retelling it would
    // then vouch for it.
    let said_by_user = entries
        .iter()
        // Not a summary: the harness writes a compaction summary into a turn
        // the parser reads as the user's, and it is the model's own prose
        // recounting everything it read — pages included. Left in, a poisoned
        // page summarised at compaction would vouch for itself, with no
        // quoting and no knowledge of any of this, on the long sessions this
        // check exists for.
        .filter(|e| !e.is_report && !e.is_summary && e.role == Role::User)
        // And opening no tag but the few the user themselves writes:
        // `!cat README.md` puts the file's own text into a turn marked as
        // the user's, and that file would otherwise vouch for itself. The
        // turn is then kept whole; bash mode writes the command and its
        // output as two entries, so an allowed opening tag with a
        // disallowed span behind it is a shape the harness does not make.
        .filter(|e| crate::transcript::typed_by_user(&e.text))
        .map(|e| e.text.clone())
        .collect::<Vec<_>>()
        .join("\n\n");
    Parts {
        prose: render(false),
        reports: render(true),
        said_by_user,
    }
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

/// One of the shapes of a piece: `prose` or `reports`.
pub(super) type Shape = fn(&Parts) -> &str;

pub(super) fn prose(parts: &Parts) -> &str {
    &parts.prose
}

pub(super) fn reports(parts: &Parts) -> &str {
    &parts.reports
}

#[cfg(test)]
mod live_probe {
    use super::*;

    /// Prints what the model would actually be sent for a real transcript.
    /// Extraction quality is the product's biggest risk and it is decided by
    /// this text, so it is worth looking at with human eyes.
    /// `DELIAS_PROBE=<transcript> cargo test -- --ignored --nocapture live_probe`
    #[test]
    #[ignore]
    fn what_the_model_would_see() {
        let Some(path) = std::env::var_os("DELIAS_PROBE") else {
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
