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

use crate::api_client::ApiClient;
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
/// was there. It travels with the user's next message and is carried out
/// once that message's work is done, so the stretch just finished is saved
/// with it and nothing is drawn on screen.
///
/// An earlier wording left out "nothing is a correct answer", because an
/// agent had taken it literally and kept two or three notes a session. This
/// one says it, and was measured against the one before it on the same
/// stretch, 50 questions graded blind (bench/README.md, AW6): the same 47
/// answers from 60 memories instead of 94, and 11 of them junk instead of 21.
pub const SAVE_REQUEST: &str = "\
Delias: when you have finished what was asked, and before your final reply, look back over \
the session since you were last asked and save, with the `remember` tool of the delias MCP \
server — not in a file, and not in any other memory — only what someone working on this \
project would still need weeks from now: a decision and the reason for it, a preference or \
constraint the user stated, a fact about the user, their stack or their project, a rule \
learned from a mistake. Most stretches of work hold nothing like that; then save nothing. \
Keep the specifics — versions, names, paths, commands, numbers — rather than a summary of \
them. Leave out anything the user wrapped in <private> tags, and the process of the work \
itself: files read, commands run, errors retried. Write each as one self-contained sentence \
in the third person, with actual dates rather than 'yesterday', and give a subject to \
anything that can change later. Skip what is already saved.";

/// Said once per session, on its first message and on the first after a
/// compaction. Measured in these words: the agent called `recall` in 38 of
/// 38 sessions, and answered as many right as when a model chose the notes
/// for it (bench/README.md, "Once per session").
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

/// How long the prompt hook waits for the daemon's search: the query
/// embedding's deadline (2 s) plus the longest the brief can be waited for
/// (6 s, `daemon::brief_budget`), both in the daemon, and 2 s for the keyword
/// pass and a busy store. Every message gets this long rather than only the
/// first, because only the daemon knows whether a brief is due (it claims it
/// under its own lock); cut shorter, a claimed brief would be lost with the
/// reply. Every other path of the search is bounded by the daemon.
const SEARCH_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

pub fn run(event: &str, config: &Config) {
    // Not on the per-turn events: this is a startup chore.
    if !matches!(event, "prompt" | "stop" | "tool-done") {
        report_claude_dir(config);
    }
    let result = match event {
        // The two hooks that write to stdout: whatever they print becomes part
        // of the agent's context — at the start of the session, and on the
        // turn it was relevant to.
        "session-start" => inject(config),
        "prompt" => on_prompt(config),
        "tool-done" => on_tool_done(config),
        "stop" => tell_to_restart(config),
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

/// Put what we know about this project in front of the agent before it is
/// asked anything.
///
/// This is the whole product in one function: the difference between a user
/// re-explaining their project every morning and an agent that already knows.
fn inject(config: &Config) -> anyhow::Result<()> {
    let mut raw = String::new();
    std::io::stdin().read_to_string(&mut raw)?;
    let payload: serde_json::Value = serde_json::from_str(&raw).unwrap_or_default();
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
    if !client.healthy() {
        anyhow::bail!("daemon not running");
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
    // just be noise competing with the user's own CLAUDE.md.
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
/// search rank near the top is spoken, and at most three of them.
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
    if prompt.split_whitespace().count() < MIN_PROMPT_WORDS {
        return Ok(Default::default());
    }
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
    if let Some(session) = own_session(payload) {
        path.push_str(&format!("&session={}", encode(session)));
    }
    let body = client.get_within(&path, SEARCH_WAIT)?;
    let hits: Vec<crate::store::Hit> =
        serde_json::from_value(body["memories"].clone()).unwrap_or_default();
    let brief = body["brief"].as_str().unwrap_or_default().to_string();
    // A mode the user switched to since the agent last heard goes first.
    let found = [
        body["mode_line"].as_str().unwrap_or_default().to_string(),
        render_recall(&unbriefed(&hits, &(brief.clone() + late))),
    ]
    .into_iter()
    .filter(|s| !s.is_empty())
    .collect::<Vec<_>>()
    .join("\n\n");
    Ok((found, brief))
}

/// What the per-turn recall speaks, less what the brief in the same message
/// already says: nothing is said twice in one message.
pub fn unbriefed<'a>(hits: &'a [crate::store::Hit], brief: &str) -> Vec<&'a crate::store::Hit> {
    agreed(hits)
        .into_iter()
        .filter(|h| !brief.contains(&format!("- {}\n", h.memory.content)))
        .collect()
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
    let mut raw = String::new();
    std::io::stdin().read_to_string(&mut raw)?;
    let payload: serde_json::Value = serde_json::from_str(&raw).unwrap_or_default();
    let client = ApiClient::new(config).as_hook(in_subagent(&payload));
    if !client.healthy() {
        anyhow::bail!("daemon not running");
    }
    // A message that is only a mode choice is settled here and goes no
    // further: no model reads it, and it spends neither the brief nor a
    // portion. Should this fail, the message reaches the agent, and Claude
    // Code's command file asks it to call the `session_mode` tool instead.
    if let Some(choice) = payload["prompt"].as_str().and_then(crate::mode::chosen_in) {
        return choose(&client, &payload, choice);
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

/// Put this session in the mode the user chose, and stop the turn with the
/// line that says which: `continue: false` ends it before the model is
/// called, and both Claude Code and Codex show the reason.
fn choose(
    client: &ApiClient,
    payload: &serde_json::Value,
    choice: crate::mode::Choice,
) -> anyhow::Result<()> {
    // Not from a subagent's thread: its messages are the agent's, not the user's.
    let session = own_session(payload)
        .ok_or_else(|| anyhow::anyhow!("no session of its own to choose for"))?;
    let body = client.post(
        &format!("/api/sessions/{}/mode", encode(session)),
        &serde_json::json!({ "mode": choice.as_str() }),
    )?;
    println!(
        "{}",
        serde_json::json!({ "continue": false, "stopReason": body["line"] })
    );
    Ok(())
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
    let mut raw = String::new();
    std::io::stdin().read_to_string(&mut raw)?;
    let payload: serde_json::Value = serde_json::from_str(&raw).unwrap_or_default();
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
/// How many memories are asked for, and the most that are ever spoken.
const RECALL_LIMIT: usize = 5;
const RECALL_SPEAK: usize = 3;

/// The hits both rankers agreed on.
///
/// Hybrid search scores are reciprocal-rank fusion: a memory found by one
/// ranker alone scores at most 1/61, and only one found by both can exceed it.
/// That threshold is the search's own arithmetic rather than a number chosen
/// by eye, and it is what makes the hook quiet — a memory that merely shares
/// a word with the prompt does not clear it.
///
/// Keyword-only search (no embeddings) scores in bm25 units, which are ≥ 1,
/// so nothing passes and the hook says nothing. Deliberate: without a second
/// opinion there is no agreement to require, and speaking on keywords alone
/// would be exactly the noise this filter exists to prevent.
/// Without a provider that makes vectors, the local model is what turns it
/// on — downloaded by default after install (see `local_embed`).
fn agreed(hits: &[crate::store::Hit]) -> Vec<&crate::store::Hit> {
    const ONE_RANKER: f64 = 1.0 / 61.0;
    hits.iter()
        .filter(|h| h.score > ONE_RANKER + 1e-9 && h.score < 1.0)
        // Recalled when asked, never pushed: see store::never_pushed.
        .filter(|h| !crate::store::never_pushed(&h.memory.agent))
        .take(RECALL_SPEAK)
        .collect()
}

fn render_recall(hits: &[&crate::store::Hit]) -> String {
    if hits.is_empty() {
        return String::new();
    }
    let mut out = String::from("## Delias recall\n\nFrom earlier sessions, relevant to this:\n");
    for h in hits {
        out.push_str(&format!("\n- {}", h.memory.content));
    }
    out.push('\n');
    out
}

/// Render memories as the block the agent sees.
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

fn encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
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

/// When the agent stops in a session that has no memory tools, say once that
/// restarting it would give them — the only thing this hook still says. The
/// request to save moved to the prompt hook (see `on_prompt`), so nothing
/// here blocks.
fn tell_to_restart(config: &Config) -> anyhow::Result<()> {
    let mut raw = String::new();
    std::io::stdin().read_to_string(&mut raw)?;
    let payload: serde_json::Value = serde_json::from_str(&raw).unwrap_or_default();
    let transcript = payload
        .get("transcript_path")
        .and_then(|p| p.as_str())
        .ok_or_else(|| anyhow::anyhow!("no transcript_path in hook input"))?;
    let client = ApiClient::new(config);
    if !client.healthy() {
        anyhow::bail!("daemon not running");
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
    )?;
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
    if body["restart_needed"].as_bool() == Some(true) {
        println!(
            "{}",
            serde_json::json!({
                "systemMessage": "Delias: your agent cannot save memories from this \
                                  session. Restart your agent to fix that."
            })
        );
    } else if let Some(version) = body["update"].as_str() {
        // Once per version, decided by the daemon; seen by the user only.
        println!(
            "{}",
            serde_json::json!({
                "systemMessage": format!(
                    "Delias {version} is out. To install it: delias update"
                )
            })
        );
    }
    Ok(())
}

fn nudge(event: &str, config: &Config) -> anyhow::Result<()> {
    let mut raw = String::new();
    std::io::stdin().read_to_string(&mut raw)?;
    let payload: serde_json::Value = serde_json::from_str(&raw).unwrap_or_default();

    let transcript = payload
        .get("transcript_path")
        .and_then(|p| p.as_str())
        .ok_or_else(|| anyhow::anyhow!("no transcript_path in hook input"))?;

    let client = ApiClient::new(config);
    // Do not start a daemon from a hook: that would put daemon startup on the
    // agent's critical path. If it is down, the watcher catches up later.
    if !client.healthy() {
        anyhow::bail!("daemon not running, watcher will catch up");
    }
    client.post(
        "/api/ingest",
        &serde_json::json!({
            "path": transcript,
            "session_id": payload.get("session_id").and_then(|s| s.as_str()),
            "reason": event,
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
        let payload = |source: serde_json::Value| {
            let path = dir.join(format!("{source}.jsonl"));
            std::fs::write(
                &path,
                serde_json::json!({"type": "session_meta",
                    "payload": {"id": "t", "source": source}})
                .to_string(),
            )
            .unwrap();
            serde_json::json!({"session_id": "s", "transcript_path": path})
        };
        assert_eq!(own_session(&payload(serde_json::json!("cli"))), Some("s"));
        assert_eq!(
            own_session(&payload(serde_json::json!({"subagent": {}}))),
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

    /// A memory the brief already carries is not spoken again by the
    /// per-turn recall in the same message; the others still are.
    #[test]
    fn the_recall_block_does_not_repeat_the_brief() {
        let with = |content: &str| {
            let mut h = hit(2.0 / 61.0);
            h.memory.content = content.into();
            h
        };
        let hits = vec![
            with("invoice totals round half even"),
            with("tests run serially"),
        ];
        let brief = render_brief(
            BRIEF_HEADING,
            ["invoice totals round half even"].into_iter(),
        );
        let spoken: Vec<&str> = unbriefed(&hits, &brief)
            .iter()
            .map(|h| h.memory.content.as_str())
            .collect();
        assert_eq!(spoken, vec!["tests run serially"]);
        assert_eq!(unbriefed(&hits, "").len(), 2, "no brief, nothing left out");
    }

    #[test]
    fn never_more_than_three_and_nothing_renders_as_nothing() {
        let hits: Vec<Hit> = (0..6).map(|_| hit(2.0 / 61.0)).collect();
        assert_eq!(agreed(&hits).len(), RECALL_SPEAK);
        assert_eq!(render_recall(&[]), "");
    }
}
