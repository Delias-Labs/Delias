//! Hook entrypoints, for Claude Code and Codex alike: both send the same JSON
//! on stdin and take plain stdout as context.
//!
//! Hooks are nudges, not capture: the watcher already sees every byte the agent
//! writes. What a hook buys is *timing* — PreCompact fires in the moment before
//! the context is squeezed, so the session reaches the queue while it is still
//! whole.
//!
//! Every handler exits 0, always. A broken memory layer must never break the
//! user's agent, and a hook that fails loudly would do exactly that.

use crate::api_client::{ApiClient, encode};
use crate::config::Config;
use std::io::Read;

/// Hook events Delias registers for.
pub const EVENTS: &[(&str, &str)] = &[
    ("SessionStart", "session-start"),
    ("UserPromptSubmit", "prompt"),
    ("PostToolUse", "tool-done"),
    ("PreCompact", "pre-compact"),
    ("SessionEnd", "session-end"),
    ("Stop", "stop"),
];

/// What the agent is asked when a portion of the session is due, in the
/// agent-writes mode: the extraction prompt's rules, told to the agent that
/// was there. It travels with the user's next message, or with a tool's
/// result in a long turn, and is carried out once the work is done, so the
/// stretch just finished is saved with it and nothing is drawn on screen.
///
/// It asks for every point that passes rather than saying most stretches hold
/// nothing: told that, agents keep two or three notes and lose most of what
/// matters.
pub const SAVE_REQUEST: &str = "\
Delias: when you have finished what was asked, and before your final reply, go through the \
session since you were last asked, from its first turn to its last. Save with the `remember` \
tool of the delias MCP server, not in a file or any other memory, every point an agent on a \
different task weeks from now would do worse without, that will still be true then and \
cannot be cheaply found in the code, git log, docs or tracker: a decision with its reason, \
an option rejected and why, a constraint from outside the code, a rule or preference the \
user stated or one behind a correction of theirs, a trap that will be met again, a risk or \
gap left open and why, a lasting fact about the user or a service. A reason counts even \
where its result is in the code. Give each point its own entry, and do not stop at the \
largest few. Leave out what was done, fixed, found in review or is pending, how the code \
works now, and numbers no decision rests on; a stretch of nothing else yields no entry. \
Write each as one self-contained sentence of at most 60 words in the third person, with \
actual dates, and give a subject to anything that can change later. Skip what is already \
saved and anything the user wrapped in <private> tags.";

/// Said once per session, on its first message and on the first after a
/// compaction, unless a model picks the notes instead
/// (`daemon::brief_for`). Measured in these words: the agent called `recall`
/// in 38 of 38 sessions, and answered as many right as when a model chose the
/// notes for it.
pub const RECALL_NUDGE: &str =
    "Before you start this task, call the delias recall tool once with its topic in a few words.";

/// The heading of a brief that came with the session's first message, and
/// of one the model finished only after the agent had started on it.
pub const BRIEF_HEADING: &str = "## Delias — what memory says about this task";
pub const LATE_BRIEF_HEADING: &str =
    "## Delias — what memory says about this session's first task (not ready when it began)";
/// The recall request when it can only arrive after the agent has started.
pub const LATE_RECALL_NUDGE: &str = "If you have not looked in memory for this session's first task yet, call the delias recall tool once with its topic in a few words.";

/// The memories an extraction model picked for this session's task, as
/// stored. Empty when it picked none.
pub fn render_brief<'a>(heading: &str, notes: impl Iterator<Item = &'a str>) -> String {
    let lines: String = notes.map(|n| format!("\n- {n}")).collect();
    if lines.is_empty() {
        return lines;
    }
    format!("{heading}\n{lines}\n")
}

/// Claude Code's cap on what one hook adds to the agent's context, per
/// string (plain stdout measured whole): over it, the agent is given a file
/// path and a preview of the first 2,000 characters instead. The session's
/// start is assembled by the daemon to fit (`daemon::context`).
pub const CONTEXT_CAP: usize = 10_000;

/// How long the prompt hook waits for the daemon's search: the query
/// embedding's deadline (2 s) plus the longest the brief can be waited for
/// (6 s, `daemon::brief_budget`), both in the daemon, and 2 s for the keyword
/// pass and a busy store. Every message gets this long rather than only the
/// first, because only the daemon knows whether a brief is due (it claims it
/// under its own lock); cut shorter, a claimed brief would be lost with the
/// reply. Every other path of the search is bounded by the daemon.
pub(crate) const SEARCH_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

pub fn run(event: &str, config: &Config) {
    // Not on the per-turn events: this is a startup chore.
    if !matches!(event, "prompt" | "stop" | "tool-done") {
        report_claude_dir(config);
    }
    let result = match event {
        // The two hooks whose plain stdout the agent reads: it becomes part
        // of the agent's context — at the start of the session, and on the
        // turn it was relevant to.
        "session-start" => inject(config),
        "prompt" => on_prompt(config),
        "tool-done" => on_tool_done(config),
        "stop" => tell_the_user(config),
        _ => nudge(event, config),
    };
    if let Err(e) = result {
        // stderr only: stdout belongs to the harness.
        eprintln!("delias: {event} hook skipped: {e}");
    }
}

/// Is this hook running in a Codex subagent's own thread, by the transcript
/// its agent names?
fn in_subagent(payload: &serde_json::Value) -> bool {
    payload
        .get("transcript_path")
        .and_then(|p| p.as_str())
        .is_some_and(|p| crate::watcher::is_codex_subagent(std::path::Path::new(p)))
}

/// The session a hook reads and chooses for: the one its payload names,
/// except in a Codex subagent's thread, whose output flows back into the
/// session that started it. There it names none, and the daemon goes by the
/// agent process (`ApiClient::as_hook`): the session that process ran, or the
/// strictest of several, never a thread nobody chose a mode for.
fn own_session(payload: &serde_json::Value) -> Option<&str> {
    match in_subagent(payload) {
        true => None,
        false => payload.get("session_id").and_then(|s| s.as_str()),
    }
}

/// What the agent sent the hook; `Null` when it is not JSON.
fn payload() -> anyhow::Result<serde_json::Value> {
    let mut raw = String::new();
    std::io::stdin().read_to_string(&mut raw)?;
    Ok(serde_json::from_str(&raw).unwrap_or_default())
}

/// Put what we know about this project in front of the agent before it is
/// asked anything.
///
/// This is the whole product in one function: the difference between a user
/// re-explaining their project every morning and an agent that already knows.
fn inject(config: &Config) -> anyhow::Result<()> {
    let payload = payload()?;
    let project = payload
        .get("cwd")
        .and_then(|c| c.as_str())
        .map(str::to_string)
        .or_else(|| {
            std::env::current_dir()
                .ok()
                .map(|p| p.display().to_string())
        })
        .ok_or_else(|| anyhow::anyhow!("no cwd in hook input"))?;
    let project = crate::project::resolve_str(&project);

    // Naming the agent process tells the daemon which session a shim that
    // cannot name one (Codex's) is in; see `mode::Who::from_headers`.
    let client = ApiClient::new(config).as_hook(in_subagent(&payload));
    if let Some(why) = client.down() {
        anyhow::bail!("daemon: {why}");
    }
    // The session and why it started: after a compaction its brief is due
    // again (see `recall`).
    let mut path = format!("/api/context?project={}", encode(&project));
    let source = payload.get("source").and_then(|v| v.as_str());
    for (name, v) in [("session", own_session(&payload)), ("source", source)] {
        if let Some(v) = v {
            path.push_str(&format!("&{name}={}", encode(v)));
        }
    }
    let body = client.get(&path)?;

    // Silence for a project we know nothing about: an empty header would
    // just be noise competing with the user's own CLAUDE.md. Printed as the
    // daemon assembled it, which leaves room for `println`'s newline under
    // `CONTEXT_CAP`.
    let md = body["markdown"].as_str().unwrap_or_default();
    match body["system_message"].as_str() {
        // Once a mode was chosen in this store: the line the user sees, and
        // the context as the agent's, which plain stdout would have been.
        // Both Claude Code and Codex take this shape at session start.
        Some(line) => {
            let mut out = serde_json::json!({ "systemMessage": line });
            if !md.trim().is_empty() {
                out["hookSpecificOutput"] = serde_json::json!({
                    "hookEventName": "SessionStart",
                    "additionalContext": md,
                });
            }
            println!("{out}");
        }
        None if !md.trim().is_empty() => println!("{md}"),
        None => {}
    }
    Ok(())
}

/// Put what we know about *this question* in front of the agent, on the turn
/// it was asked.
///
/// Session start hands over the durable picture; this hands over the one
/// memory that matters right now, which the agent would otherwise have to
/// know to ask for. A hosted memory pays a network round trip for every turn
/// and so cannot afford to; this is a local query in the low milliseconds.
///
/// The whole design is in what it does *not* say. Nothing, most turns. A note
/// every turn is noise, and noise in front of the agent is the cost this
/// product exists to avoid — so only a memory that both keyword and semantic
/// search rank near the top, or that holds a rare id the message names, is
/// spoken, and at most three of them.
///
/// Once per session (its first message, and the first after a compaction)
/// the same search also brings the brief: what memory has for the task the
/// session starts with (see `daemon::brief_for`). It is the second value.
/// `late` is a brief arriving with this message for an earlier one, left
/// out of the recall block like the brief itself.
fn recall(
    client: &ApiClient,
    payload: &serde_json::Value,
    late: &str,
) -> anyhow::Result<(String, String)> {
    // What the user wrapped in <private> never reaches a search, and with it
    // an embedding provider, any more than it reaches extraction.
    let prompt = crate::transcript::strip_private(
        payload.get("prompt").and_then(|p| p.as_str()).unwrap_or(""),
    );
    let prompt = prompt.as_str();
    // "yes", "continue", "ok do it": nothing to recall against, and a search
    // for it would only find noise.
    // Nor does it spend the session's brief: the first real message gets it.
    // The same for what the harness sends in the user's name, a finished
    // background task above all: nobody asked anything, and a search with a
    // report's own text finds whatever shares its words.
    // Known limit: a message the user begins with `<` themselves (a pasted
    // `<div>`, "<- this is wrong") is taken for the harness's and recalls nothing.
    if acknowledgement(prompt) || !crate::transcript::typed_by_user(prompt) {
        return Ok(Default::default());
    }
    // The search is a GET, and a pasted page would not fit in its address:
    // the daemon refused such a message outright, so it recalled nothing.
    // The model that reads the query for meaning stops far short of this.
    let mut cut = prompt.len().min(QUERY_BYTES);
    while !prompt.is_char_boundary(cut) {
        cut -= 1;
    }
    let prompt = &prompt[..cut];
    let project = payload
        .get("cwd")
        .and_then(|c| c.as_str())
        .map(crate::project::resolve_str)
        .ok_or_else(|| anyhow::anyhow!("no cwd in hook input"))?;
    let mut path = format!(
        "/api/search?q={}&project={}&limit={RECALL_LIMIT}",
        encode(prompt),
        encode(&project)
    );
    let session = own_session(payload);
    if let Some(session) = session {
        path.push_str(&format!("&session={}", encode(session)));
    }
    let body = client.get_within(&path, SEARCH_WAIT)?;
    let hits: Vec<crate::store::Hit> =
        serde_json::from_value(body["memories"].clone()).unwrap_or_default();
    let brief = body["brief"].as_str().unwrap_or_default().to_string();
    // What this session was already shown since it started or was compacted.
    let shown: Vec<String> = serde_json::from_value(body["shown"].clone()).unwrap_or_default();
    // Only for a session that named itself: the daemon then leaves out what
    // was said in it, and answers with excerpts rather than `recall`'s.
    let passages: Vec<crate::archive::Found> = session
        .and_then(|_| serde_json::from_value(body["passages"].clone()).ok())
        .unwrap_or_default();
    // A mode the user switched to since the agent last heard goes first.
    let found = [
        body["mode_line"].as_str().unwrap_or_default().to_string(),
        render_recall(&brought(&hits, &(brief.clone() + late), |h| {
            shown.contains(&h.memory.id)
        })),
        crate::archive::pushed_block(&passages),
    ]
    .into_iter()
    .filter(|s| !s.is_empty())
    .collect::<Vec<_>>()
    .join("\n\n");
    Ok((found, brief))
}

/// What a message is brought of the hits its search found: at most
/// `RECALL_SPEAK`, only what both rankers agreed on (`agreed`), nothing the
/// brief in the same message says, nothing said twice.
///
/// One memory a rare id in the message names (`store::named_by_id`) comes
/// first, whether meaning found it or not; the others holding a named id
/// only into places what both rankers agreed on left over. An id is also a
/// term mentioned in passing ("build it for arm64"), and the note a message
/// is about keeps its place. What the session was already shown (`shown`) is
/// passed over before a holder is chosen, so another holder comes next time.
/// Any other memory already shown or briefed keeps its place unspoken rather
/// than a lower-ranked one speaking in it, as before ids were looked up.
/// Known limit: of two ids a message names, the second one's memory comes
/// only into a place left over.
pub fn brought<'a>(
    hits: &'a [crate::store::Hit],
    brief: &str,
    shown: impl Fn(&crate::store::Hit) -> bool,
) -> Vec<&'a crate::store::Hit> {
    let said =
        |h: &crate::store::Hit| shown(h) || brief.contains(&format!("- {}\n", h.memory.content));
    let (named, agreed): (Vec<_>, Vec<_>) = agreed(hits)
        .into_iter()
        .partition(|h| crate::store::named_by_id(h.score));
    let mut named = named.into_iter().filter(|h| !said(h));
    let mut out: Vec<_> = named.next().into_iter().collect();
    let places = RECALL_SPEAK - out.len();
    out.extend(agreed.into_iter().take(places).filter(|h| !said(h)));
    out.extend(named.take(RECALL_SPEAK - out.len()));
    let mut lines = std::collections::HashSet::new();
    out.retain(|h| lines.insert(h.memory.content.as_str()));
    out
}

/// The user has sent a message: what memory has for it, and, once a portion
/// of the session has gathered, the request to save.
///
/// The request rides here rather than on the agent stopping. A Stop hook can
/// make the agent go on only by blocking, and Claude Code draws every block
/// as a hook error — once per portion, in red, in front of someone who did
/// nothing wrong. What a prompt hook prints is added to the agent's context
/// without a line on screen, and the request asks for the saving to be done
/// after the work, so the stretch just finished is not the one left out. A
/// long turn is asked about from inside it (see `on_tool_done`); what is left
/// out is whatever gathers after the last portion that fell due, less than a
/// portion by definition.
fn on_prompt(config: &Config) -> anyhow::Result<()> {
    let payload = payload()?;
    let client = ApiClient::new(config).as_hook(in_subagent(&payload));
    if let Some(why) = client.down() {
        anyhow::bail!("daemon: {why}");
    }
    // A message that is only a Delias command is settled here and goes no
    // further: no model reads it, and it spends neither the brief nor a
    // portion. With no daemon or no session of its own the message reaches
    // the agent, and Claude Code's command file says what to do instead.
    if let Some(typed) = payload["prompt"].as_str().and_then(Typed::parse) {
        return settle(&client, &payload, typed);
    }
    // Independent of each other: a one-word "go on" has nothing to recall
    // against and may still close a portion, or collect a late brief.
    let Saving { due, late, news } = save_due(&client, &payload, true).unwrap_or_default();
    let (found, brief) = recall(&client, &payload, &late).unwrap_or_else(|e| {
        eprintln!("delias: recall skipped: {e}");
        Default::default()
    });
    let said: Vec<&str> = [
        news.as_str(),
        found.as_str(),
        brief.as_str(),
        late.as_str(),
        if due { SAVE_REQUEST } else { "" },
    ]
    .into_iter()
    .filter(|s| !s.is_empty())
    .collect();
    if !said.is_empty() {
        println!("{}", said.join("\n\n"));
    }
    Ok(())
}

/// A Delias command typed as a whole message: `/delias:<name> [id]` in Claude
/// Code (the files `delias install` writes), `delias <name> [id]` in Codex.
#[derive(Debug, PartialEq)]
pub enum Typed {
    Mode(crate::mode::Choice),
    /// `delias rules`: the pins and the candidates waiting, with ids.
    Rules,
    /// `delias rules --pin <id>`.
    Pin(String),
    /// `delias rules forget <id>`: a rule or a candidate, never any other
    /// memory, so it takes an id copied from the rules list, or `WAITING`.
    Forget(String),
    Pause,
    Resume,
    /// Doctor's report, repairing nothing (`delias doctor --report`).
    Doctor,
    /// `pin` or `forget` with no id: answered with how to give one.
    Usage(&'static str),
}

impl Typed {
    /// The command a whole message is, in any case, with spaces around. A
    /// message that only mentions one, "delias work is broken", is none, and
    /// in Codex's spelling `pin`/`forget` take only a memory id (`forget` also
    /// `WAITING`), so "delias forget it" stays a sentence for the agent.
    pub fn parse(message: &str) -> Option<Typed> {
        let words: Vec<&str> = message.split_whitespace().collect();
        let (slash, name, args) = match words.as_slice() {
            [first, args @ ..]
                if first
                    .get(..8)
                    .is_some_and(|p| p.eq_ignore_ascii_case("/delias:")) =>
            {
                (true, &first[8..], args)
            }
            [first, name, args @ ..] if first.eq_ignore_ascii_case("delias") => {
                (false, *name, args)
            }
            _ => return None,
        };
        let id = |id: &str| (slash || uuid::Uuid::parse_str(id).is_ok()).then(|| id.to_string());
        match (name.to_ascii_lowercase().as_str(), args) {
            ("rules", []) => Some(Typed::Rules),
            ("pin", [one]) => id(one).map(Typed::Pin),
            ("forget", [all]) if all.eq_ignore_ascii_case(crate::cli::WAITING) => {
                Some(Typed::Forget(crate::cli::WAITING.into()))
            }
            ("forget", [one]) => id(one).map(Typed::Forget),
            ("pin", []) => Some(Typed::Usage("pin")),
            ("forget", []) => Some(Typed::Usage("forget")),
            ("pause", []) => Some(Typed::Pause),
            ("resume", []) => Some(Typed::Resume),
            ("doctor", []) => Some(Typed::Doctor),
            (mode, []) => crate::mode::Choice::parse(mode).map(Typed::Mode),
            _ => None,
        }
    }
}

/// Carry out what the user typed and end the turn before the model is called,
/// showing the user what the command says.
fn settle(client: &ApiClient, payload: &serde_json::Value, typed: Typed) -> anyhow::Result<()> {
    // Not from a subagent's thread: its messages are the agent's, not the user's.
    let session =
        own_session(payload).ok_or_else(|| anyhow::anyhow!("no session of its own to act for"))?;
    // The lines naming another command name it as the user just typed one.
    let chat = match payload["prompt"].as_str().map(str::trim_start) {
        Some(p) if p.starts_with('/') => "/delias:",
        _ => "delias ",
    };
    let mode = matches!(typed, Typed::Mode(_));
    let said = match typed {
        Typed::Mode(choice) => client
            .post(
                &format!("/api/sessions/{}/mode", encode(session)),
                &serde_json::json!({ "mode": choice.as_str() }),
            )
            .map(|body| body["line"].as_str().unwrap_or_default().to_string()),
        Typed::Rules => crate::cli::rules_report(client, None, None, Some(chat)),
        Typed::Pin(id) => crate::cli::rules_report(client, Some(id), None, Some(chat)),
        Typed::Forget(id) => crate::cli::rules_report(client, None, Some(id), Some(chat)),
        Typed::Pause => crate::cli::capture_report(client, true, Some(chat)),
        Typed::Resume => crate::cli::capture_report(client, false, Some(chat)),
        Typed::Doctor => doctor_report(),
        Typed::Usage(name) => Ok(format!(
            "Usage: `{chat}{name} <id>`, with an id from `{chat}rules`{}.",
            match name {
                "forget" => format!(
                    ", or `{chat}forget {}` for all that wait",
                    crate::cli::WAITING
                ),
                _ => String::new(),
            }
        )),
    };
    // An id that is not a rule is an answer too; passed on, the agent would
    // only ask the same daemon.
    let line = said.unwrap_or_else(|e| format!("Delias: {e:#}"));
    let line = line.trim_end();
    // Claude Code keeps a `continue: false` reason in the conversation, where
    // the agent reads it next turn; a blocked prompt's reason is shown to the
    // user only, and the prompt is dropped. A mode's one line may stay; the
    // rules list spans every mode and project, so a work session must not
    // read it. Codex 0.172 ends the turn before the model on either, and
    // writes neither reason to its rollout.
    let reply = match mode {
        true => serde_json::json!({ "continue": false, "stopReason": line }),
        false => serde_json::json!({ "decision": "block", "reason": line }),
    };
    println!("{reply}");
    Ok(())
}

/// How long `/delias:doctor` waits for the report: its requests time out at
/// 5 s each, and Claude Code gives a prompt hook 30 s in all.
const DOCTOR_WAIT: std::time::Duration = std::time::Duration::from_secs(15);

/// What `delias doctor --report` prints. Its own process, because doctor
/// writes to stdout line by line; report-only, because the repairs rewrite
/// files Claude Code and Codex hold open (`~/.claude.json`, their settings)
/// and may run `claude mcp add` from inside the agent they belong to.
/// Given up on past `DOCTOR_WAIT`, well inside the agent's limit for the hook.
fn doctor_report() -> anyhow::Result<String> {
    use std::process::Stdio;
    let mut child = std::process::Command::new(crate::update::lasting_exe()?)
        .args(["doctor", "--report"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let deadline = std::time::Instant::now() + DOCTOR_WAIT;
    // The report is a few kilobytes, far under a pipe's buffer, so it never
    // waits on us reading.
    while child.try_wait()?.is_none() {
        if std::time::Instant::now() > deadline {
            child.kill().ok();
            child.wait().ok();
            anyhow::bail!(
                "doctor did not finish within {} s; run `delias doctor` in a terminal",
                DOCTOR_WAIT.as_secs()
            );
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let out = child.wait_with_output()?;
    anyhow::ensure!(
        out.status.success(),
        "doctor failed: {}",
        String::from_utf8_lossy(&out.stderr).trim()
    );
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// A tool call has finished: if a portion has gathered since the agent was
/// last asked, ask now, in the middle of the turn.
///
/// Without this, the only asker is the user's next message, and a turn that
/// runs an hour on one instruction — or the last turn of a session — is
/// never asked about. What a PostToolUse hook returns as `additionalContext`
/// reaches the agent beside the tool result and draws nothing on screen, like
/// the prompt hook's context; the request already says to save once the work
/// is done, so it does not interrupt it. Plain stdout would not do: after a
/// tool call it goes to the debug log, not to the agent.
fn on_tool_done(config: &Config) -> anyhow::Result<()> {
    let payload = payload()?;
    // A subagent's tool call carries the main session's transcript and its own
    // `agent_id`. Asked there, the request would land with an agent that never
    // saw the conversation, take the main agent's portion, and save under its
    // name what is meant to stay a subagent's.
    if payload.get("agent_id").is_some_and(|a| !a.is_null()) {
        return Ok(());
    }
    // No separate health check: this runs after every tool call, and the post
    // fails the same way a check would.
    let Saving { due, late, news } = save_due(&ApiClient::new(config), &payload, false)?;
    let said: Vec<&str> = [
        news.as_str(),
        late.as_str(),
        if due { SAVE_REQUEST } else { "" },
    ]
    .into_iter()
    .filter(|s| !s.is_empty())
    .collect();
    if !said.is_empty() {
        println!(
            "{}",
            serde_json::json!({ "hookSpecificOutput": {
                "hookEventName": "PostToolUse",
                "additionalContext": said.join("\n\n"),
            }})
        );
    }
    Ok(())
}

/// What the daemon answers a hook asking whether to save.
#[derive(Default)]
struct Saving {
    /// A portion of this session is due to be saved. The daemon counts and
    /// records; asking it once is what marks the portion asked about.
    due: bool,
    /// The session's brief, when the model finished it only after the first
    /// message stopped waiting (`daemon::park_brief`), handed over once.
    late: String,
    /// A switch of the session's mode its agent has not heard of, told once.
    news: String,
}

/// Ask the daemon (`Saving`). `prompt`: the user has just sent a message.
fn save_due(
    client: &ApiClient,
    payload: &serde_json::Value,
    prompt: bool,
) -> anyhow::Result<Saving> {
    let Some(transcript) = payload.get("transcript_path").and_then(|p| p.as_str()) else {
        return Ok(Default::default());
    };
    let body = client.post(
        "/api/stop",
        // The restart line is the Stop hook's to say: asked here, it would be
        // recorded as said and never shown.
        &serde_json::json!({
            "path": transcript,
            "cwd": payload.get("cwd"),
            "session_id": payload.get("session_id"),
            "nudge": false,
            "brief": true,
            "prompt": prompt,
        }),
    )?;
    let text = |k: &str| body[k].as_str().unwrap_or_default().to_string();
    Ok(Saving {
        due: body["save"].as_bool() == Some(true),
        late: text("brief"),
        news: text("mode_line"),
    })
}

/// Below this many words a prompt is an acknowledgement, not a question.
const MIN_PROMPT_WORDS: usize = 3;

/// This many characters of a script written without spaces are a question
/// too, however few words the spaces make of them.
/// Known limit: a shorter request in such a script recalls nothing, because
/// a polite go-ahead runs as long.
const MIN_PROMPT_UNSPACED: usize = 20;

/// "yes", "continue": too short to have anything to recall against.
fn acknowledgement(prompt: &str) -> bool {
    let unspaced = |c: &char| crate::retell::unspaced(*c);
    prompt.split_whitespace().count() < MIN_PROMPT_WORDS
        && prompt.chars().filter(unspaced).count() < MIN_PROMPT_UNSPACED
}

/// How much of a message is searched for: its first bytes, three times as
/// many once written into an address.
const QUERY_BYTES: usize = 16_000;
/// How many memories are asked for, and the most that are ever spoken.
pub(crate) const RECALL_LIMIT: usize = 5;
const RECALL_SPEAK: usize = 3;

/// The hits both rankers agreed on, and those a rare id brought.
///
/// Hybrid search scores are reciprocal-rank fusion: a memory found by one
/// ranker alone scores at most 1/61, and only one found by both can exceed it.
/// That threshold is the search's own arithmetic rather than a number chosen
/// by eye, and it is what makes the hook quiet — a memory that merely shares
/// a word with the prompt does not clear it. A message in a language the
/// memories are not written in is ranked by meaning alone, counted for both,
/// and a memory holding a rare id the message names is scored as if both had
/// found it (`Store::fuse`).
///
/// Keyword-only search (no embeddings) scores 1 and up (`Store::fuse`), so
/// nothing passes but what a rare id brought. Deliberate: without a second
/// opinion there is no agreement to require, and speaking on keywords alone
/// would be exactly the noise this filter exists to prevent.
/// Without a provider that makes vectors, the local model is what turns it
/// on — downloaded by default after install (see `local_embed`).
fn agreed(hits: &[crate::store::Hit]) -> Vec<&crate::store::Hit> {
    hits.iter()
        .filter(|h| both_agree(h.score))
        // Recalled when asked, never pushed: see store::never_pushed.
        .filter(|h| !crate::store::never_pushed(&h.memory.agent))
        .collect()
}

/// Did both rankings put it near the top? What `agreed` and the archive's
/// excerpts (`archive::Ask::pushed`) ask of a score.
pub(crate) fn both_agree(score: f64) -> bool {
    const ONE_RANKER: f64 = 1.0 / 61.0;
    score > ONE_RANKER + 1e-9 && score < 1.0
}

fn render_recall(hits: &[&crate::store::Hit]) -> String {
    render_brief(
        "## Delias recall\n\nFrom earlier sessions, relevant to this:",
        hits.iter().map(|h| h.memory.content.as_str()),
    )
}

/// The pins (`crate::retell`), newest first, as many as fit in about
/// `BLOCK_CHARS`: what the user had to tell an agent more than once, in
/// their own words. Empty when there are none.
pub fn render_rules(pins: &[crate::store::Memory]) -> String {
    let mut lines = String::new();
    let mut used = 0;
    for m in pins {
        let cost = m.content.chars().count() + 3;
        if used + cost > crate::retell::BLOCK_CHARS {
            continue;
        }
        used += cost;
        lines.push_str(&format!("- {}\n", m.content));
    }
    if lines.is_empty() {
        return lines;
    }
    format!("## Delias rules\n\nRules you set, in your words:\n\n{lines}\n")
}

/// Render memories as the block the agent sees.
pub fn render_context(memories: &[crate::store::Memory]) -> String {
    if memories.is_empty() {
        return String::new();
    }
    let mut out = String::from(
        "## Delias memory\n\nWhat you already know about this user and project, \
         carried over from earlier sessions:\n",
    );
    let (lasting, episodes): (Vec<_>, Vec<_>) = memories.iter().partition(|m| m.kind != "episodic");
    for m in &lasting {
        out.push_str(&format!("\n- {}", m.content));
    }
    if !episodes.is_empty() {
        out.push_str("\n\nRecently:\n");
        for m in &episodes {
            out.push_str(&format!("\n- {}", m.content));
        }
    }
    out.push('\n');
    out
}

/// Tell the daemon which Claude Code directory this session lives in, when it
/// is not the default: the daemon may have been started from a shell that
/// never set `CLAUDE_CONFIG_DIR`, and would follow the wrong one — capturing
/// nothing, and refusing this hook's transcript as outside its tree. Best
/// effort, and not on every prompt.
fn report_claude_dir(config: &Config) {
    let Some(dir) = std::env::var_os("CLAUDE_CONFIG_DIR").filter(|d| !d.is_empty()) else {
        return;
    };
    // Resolved here: a relative path means this process's directory, not the
    // daemon's.
    let dir = std::path::absolute(&dir).unwrap_or_else(|_| dir.into());
    let client = ApiClient::new(config);
    if client.healthy() {
        client
            .post(
                "/api/claude-dir",
                &serde_json::json!({ "dir": dir.to_string_lossy() }),
            )
            .ok();
    }
}

/// When the agent stops, tell the user what they would otherwise not hear:
/// that a session with no memory tools needs a restart, that a new version is
/// out, that their Claude plan is being spent. Each once. The request to save
/// moved to the prompt hook (see `on_prompt`), so nothing here blocks.
fn tell_the_user(config: &Config) -> anyhow::Result<()> {
    let payload = payload()?;
    let transcript = payload
        .get("transcript_path")
        .and_then(|p| p.as_str())
        .ok_or_else(|| anyhow::anyhow!("no transcript_path in hook input"))?;
    let client = ApiClient::new(config);
    if let Some(why) = client.down() {
        anyhow::bail!("daemon: {why}");
    }
    let body = client.post(
        "/api/stop",
        // Only whether to tell: asking about a portion here would mark it
        // asked, and the prompt hook would never pass the request on.
        &serde_json::json!({
            "path": transcript,
            "cwd": payload.get("cwd"),
            "session_id": payload.get("session_id"),
            "ask": false,
        }),
    );
    // An upgrade left an older daemon running, or this agent would end the one
    // it started. Replaced now, when nobody waits for it, and by a process of
    // its own, which this hook does not wait for.
    if client.outdated().is_some() {
        use std::process::Stdio;
        let mut start = std::process::Command::new(crate::update::lasting_exe()?);
        start
            .args(["daemon", "start"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        crate::api_client::mark(&mut start, crate::api_client::starts_apart());
        crate::os::start_apart(&mut start).ok();
    }
    let body = body?;
    // A hook is the only thing that reaches a session already open, so it is
    // the only thing that can say this where it is needed. `systemMessage`
    // rather than a block: the user is told, the agent's context is not
    // spent on it, and nothing is drawn in red. Checked against a real
    // Claude Code, which prints it as "Stop says: …", and a real Codex, whose
    // interactive view prints "Stop (completed) says: …" (`codex exec` does
    // not print it at all).
    //
    // The wording names the fix, not a cause: a session begun before install,
    // a shim from an older binary and an MCP server that failed to start all
    // look the same from here.
    let mut lines = Vec::new();
    if body["restart_needed"] == true {
        lines.push(
            "Delias: your agent cannot save memories from this session. Restart your agent to \
             fix that."
                .to_string(),
        );
    }
    if let Some(version) = body["update"].as_str() {
        // Once per version, decided by the daemon; seen by the user only.
        lines.push(format!(
            "Delias {version} is out. To install it: delias update"
        ));
    }
    if body["plan_spent"] == true {
        lines.push(
            "Delias makes memories from your sessions through your own Claude Code, which spends \
             your Claude plan's limits up to 80%; to turn it off: delias setup --claude-code false"
                .to_string(),
        );
    }
    if !lines.is_empty() {
        println!(
            "{}",
            serde_json::json!({ "systemMessage": lines.join("\n") })
        );
    }
    Ok(())
}

fn nudge(event: &str, config: &Config) -> anyhow::Result<()> {
    let payload = payload()?;

    let transcript = payload
        .get("transcript_path")
        .and_then(|p| p.as_str())
        .ok_or_else(|| anyhow::anyhow!("no transcript_path in hook input"))?;

    let client = ApiClient::new(config);
    // Do not start a daemon from a hook: that would put daemon startup on the
    // agent's critical path. If it is down, the watcher catches up later.
    if let Some(why) = client.down() {
        anyhow::bail!("daemon: {why}; the watcher will catch up");
    }
    client.post(
        "/api/ingest",
        &serde_json::json!({
            "path": transcript,
            "reason": event,
            // Before a compaction: the session the prompt hook's search names.
            "session": own_session(&payload),
        }),
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Hit;

    /// Built the way the hook receives it: as the daemon's JSON.
    fn hit(score: f64) -> Hit {
        serde_json::from_value(serde_json::json!({
            "id": format!("m{score}"), "type": "semantic", "content": "x",
            "agent": "claude-code", "source": "extract", "confidence": 0.7,
            "status": "active", "version": 1, "created_at": 0, "updated_at": 0,
            "embedded": 1, "score": score,
        }))
        .unwrap()
    }

    /// A subagent's thread reads and chooses for no session of its own.
    #[test]
    fn a_codex_subagent_s_thread_names_no_session() {
        let dir = crate::store::scratch("delias-own-session");
        let payload = |name: &str, source: serde_json::Value| {
            let path = dir.join(name);
            std::fs::write(
                &path,
                serde_json::json!({"type": "session_meta",
                    "payload": {"id": "t", "source": source}})
                .to_string(),
            )
            .unwrap();
            serde_json::json!({"session_id": "s", "transcript_path": path})
        };
        assert_eq!(
            own_session(&payload("typed", serde_json::json!("cli"))),
            Some("s")
        );
        assert_eq!(
            own_session(&payload("sub", serde_json::json!({"subagent": {}}))),
            None
        );
    }

    #[test]
    fn only_memories_both_rankers_found_are_spoken() {
        let hits = vec![
            hit(2.0 / 61.0),        // rank 1 in both: spoken
            hit(1.0 / 61.0 + 0.01), // found by both, lower: spoken
            hit(1.0 / 61.0),        // rank 1 in exactly one ranker: silent
            hit(1.0 / 70.0),        // one ranker, further down: silent
            hit(3.2),               // bm25, keyword-only mode: silent
        ];
        let spoken: Vec<f64> = agreed(&hits).iter().map(|h| h.score).collect();
        assert_eq!(spoken, vec![2.0 / 61.0, 1.0 / 61.0 + 0.01]);
    }

    #[test]
    fn a_reported_memory_is_never_spoken_unasked() {
        let mut reported = hit(2.0 / 61.0);
        reported.memory.agent = crate::store::SUBAGENT.into();
        assert!(agreed(&[reported]).is_empty());
    }

    /// The pins fill about BLOCK_CHARS in the order given (newest first),
    /// passing over one that does not fit rather than stopping at it.
    #[test]
    fn rules_fill_their_budget_and_none_render_as_nothing() {
        let pin = |chars: usize| {
            let mut m = hit(1.0).memory;
            m.content = "a".repeat(chars);
            m
        };
        let budget = crate::retell::BLOCK_CHARS;
        let out = render_rules(&[pin(budget - 103), pin(200), pin(97)]);
        assert!(out.starts_with("## Delias rules\n\nRules you set, in your words:\n\n- "));
        assert_eq!(
            out.matches("\n- ").count(),
            2,
            "the 200 does not fit, the 97 does"
        );
        assert!(out.contains(&format!("- {}\n", "a".repeat(97))));
        assert_eq!(render_rules(&[]), "");
    }

    fn note(score: f64, content: &str) -> Hit {
        let mut h = hit(score);
        (h.memory.id, h.memory.content) = (content.into(), content.into());
        h
    }

    fn spoken<'a>(hits: &'a [Hit], brief: &str, shown: &[&str]) -> Vec<&'a str> {
        brought(hits, brief, |h| shown.contains(&h.memory.id.as_str()))
            .iter()
            .map(|h| h.memory.content.as_str())
            .collect()
    }

    /// A memory the brief already carries is not spoken again by the
    /// per-turn recall in the same message; the others still are.
    #[test]
    fn the_recall_block_does_not_repeat_the_brief() {
        let hits = vec![
            note(2.0 / 61.0, "invoice totals round half even"),
            note(2.0 / 61.0, "tests run serially"),
        ];
        let brief = render_brief(
            BRIEF_HEADING,
            ["invoice totals round half even"].into_iter(),
        );
        assert_eq!(spoken(&hits, &brief, &[]), vec!["tests run serially"]);
        assert_eq!(
            spoken(&hits, "", &[]).len(),
            2,
            "no brief, nothing left out"
        );
    }

    #[test]
    fn never_more_than_three_and_nothing_renders_as_nothing() {
        let hits: Vec<Hit> = (0..6).map(|i| note(2.0 / 61.0, &format!("n{i}"))).collect();
        assert_eq!(spoken(&hits, "", &[]), vec!["n0", "n1", "n2"]);
        assert_eq!(render_recall(&[]), "");
    }

    /// The page as the search ranks it for a message naming an id three
    /// memories hold: those three first (`Store::fuse`), then what both
    /// rankers agreed on.
    fn id_page() -> Vec<Hit> {
        let named = crate::store::named_score;
        vec![
            note(named(0), "the arm64 build links musl"),
            note(named(1), "arm64 runners are slower"),
            note(named(2), "arm64 wheels come from the cache"),
            note(2.0 / 61.0, "the daemon listens on port 5757"),
            note(2.0 / 62.0, "the port is set by DELIAS_PORT"),
        ]
    }

    /// An id mentioned in passing takes one of the three places, and the
    /// note the message is about keeps the other two.
    #[test]
    fn a_term_in_passing_takes_one_place() {
        assert_eq!(
            spoken(&id_page(), "", &[]),
            vec![
                "the arm64 build links musl",
                "the daemon listens on port 5757",
                "the port is set by DELIAS_PORT"
            ]
        );
    }

    /// Asked about the id alone, every memory holding it is brought.
    #[test]
    fn a_message_about_an_id_alone_brings_every_holder() {
        let page = &id_page()[..3];
        assert_eq!(spoken(page, "", &[]).len(), 3);
    }

    /// Asked again in the same session, a holder already shown gives the
    /// first place to the next one, and places what was shown left over go
    /// to the rest; any other memory already shown is still not replaced.
    #[test]
    fn a_holder_already_shown_gives_its_place_to_the_next() {
        let page = id_page();
        let first = "the arm64 build links musl";
        assert_eq!(
            spoken(&page, "", &[first]),
            vec![
                "arm64 runners are slower",
                "the daemon listens on port 5757",
                "the port is set by DELIAS_PORT"
            ]
        );
        let shown = [
            first,
            "the daemon listens on port 5757",
            "the port is set by DELIAS_PORT",
        ];
        assert_eq!(
            spoken(&page, "", &shown),
            vec![
                "arm64 runners are slower",
                "arm64 wheels come from the cache"
            ]
        );
        let other: Vec<Hit> = (0..5).map(|i| note(2.0 / 61.0, &format!("n{i}"))).collect();
        assert_eq!(spoken(&other, "", &["n0"]), vec!["n1", "n2"]);
    }

    /// Two memories with the same words are one line.
    #[test]
    fn nothing_is_said_twice_in_one_message() {
        let mut twin = note(2.0 / 61.0, "tests run serially");
        twin.memory.id = "global copy".into();
        let hits = vec![note(2.0 / 61.0, "tests run serially"), twin];
        assert_eq!(spoken(&hits, "", &[]), vec!["tests run serially"]);
    }

    #[test]
    fn recalled_memories_render_as_one_block() {
        let (a, b) = (hit(0.5), hit(0.4));
        assert_eq!(
            render_recall(&[&a, &b]),
            "## Delias recall\n\nFrom earlier sessions, relevant to this:\n\n- x\n- x\n"
        );
    }

    #[test]
    fn only_a_whole_message_is_a_command() {
        use crate::mode::Choice;
        let id = "0190b2c4-1d2e-7f00-8000-000000000001";
        assert_eq!(
            Typed::parse("/delias:work"),
            Some(Typed::Mode(Choice::Work))
        );
        assert_eq!(
            Typed::parse("  /Delias:OFF \n"),
            Some(Typed::Mode(Choice::Off))
        );
        assert_eq!(
            Typed::parse("delias personal"),
            Some(Typed::Mode(Choice::Personal))
        );
        assert_eq!(
            Typed::parse(" DELIAS  work "),
            Some(Typed::Mode(Choice::Work))
        );
        assert_eq!(Typed::parse("/delias:rules"), Some(Typed::Rules));
        assert_eq!(Typed::parse("delias Rules"), Some(Typed::Rules));
        assert_eq!(Typed::parse("/delias:pause"), Some(Typed::Pause));
        assert_eq!(Typed::parse("delias resume"), Some(Typed::Resume));
        assert_eq!(Typed::parse("/delias:doctor"), Some(Typed::Doctor));
        // The id keeps its case; any word after the slash form, which is
        // never a sentence, so a mistyped id is answered rather than passed on.
        assert_eq!(
            Typed::parse(&format!("/delias:pin {id}")),
            Some(Typed::Pin(id.into()))
        );
        assert_eq!(
            Typed::parse("/delias:forget AbC"),
            Some(Typed::Forget("AbC".into()))
        );
        assert_eq!(
            Typed::parse(&format!("delias forget {id}")),
            Some(Typed::Forget(id.into()))
        );
        assert_eq!(
            Typed::parse(&format!("delias pin {id}")),
            Some(Typed::Pin(id.into()))
        );

        for all in ["/delias:forget waiting", "delias forget Waiting"] {
            assert_eq!(Typed::parse(all), Some(Typed::Forget("waiting".into())));
        }
        assert_eq!(Typed::parse("delias pin waiting"), None);
        assert_eq!(Typed::parse("delias forget it"), None);
        assert_eq!(Typed::parse("delias work is broken"), None);
        assert_eq!(Typed::parse("please run /delias:rules"), None);
        assert_eq!(Typed::parse("delias rules are great"), None);
        assert_eq!(Typed::parse("/delias:pin"), Some(Typed::Usage("pin")));
        assert_eq!(Typed::parse("delias forget"), Some(Typed::Usage("forget")));
        assert_eq!(Typed::parse(&format!("/delias:pin {id} {id}")), None);
        assert_eq!(Typed::parse("/delias:rules now"), None);
        assert_eq!(Typed::parse("/delias:weekend"), None);
        assert_eq!(Typed::parse("/delias:"), None);
        assert_eq!(Typed::parse("/deliaś:rules"), None);
        assert_eq!(Typed::parse("delias"), None);
        assert_eq!(Typed::parse("rules"), None);
    }
}
