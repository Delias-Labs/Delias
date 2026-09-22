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

/// Hook events Noesis registers for.
pub const EVENTS: &[(&str, &str)] = &[
    ("SessionStart", "session-start"),
    ("UserPromptSubmit", "prompt"),
    ("PreCompact", "pre-compact"),
    ("SessionEnd", "session-end"),
    ("Stop", "stop"),
];

/// What the agent is asked when a portion of the session is due, in the
/// agent-writes mode: the extraction prompt's rules, told to the agent that
/// was there. Without the extraction prompt's "few beat many" and "nothing is
/// a correct answer": an agent takes those literally, and kept two or three
/// notes a session while the specifics later asked about were gone.
pub const SAVE_REQUEST: &str = "\
Noesis: before you finish, save what in this part of the session will still matter weeks \
from now. Save it only with the `remember` tool of the noesis MCP server — not in a file, and \
not in any other memory — calling it once for each: a decision and the reason for it, a \
preference or constraint the user stated, a fact about the user, their stack or their \
project, a rule learned from a mistake. Keep the specifics — versions, names, paths, \
commands, numbers — rather than a summary of them. Leave out anything the user wrapped in \
<private> tags, and the process of the work itself: files read, commands run, errors \
retried. Write each as one self-contained sentence in the third person, with actual dates \
rather than 'yesterday', and give a subject to anything that can change later. Skip what is \
already saved. Then end with one short line saying how many memories you saved.";

pub fn run(event: &str, config: &Config) {
    // Not on the per-turn events: this is a startup chore.
    if event != "prompt" && event != "stop" {
        report_claude_dir(config);
    }
    let result = match event {
        // The two hooks that write to stdout: whatever they print becomes part
        // of the agent's context — at the start of the session, and on the
        // turn it was relevant to.
        "session-start" => inject(config),
        "prompt" => recall(config),
        "stop" => ask_to_save(config),
        _ => nudge(event, config),
    };
    if let Err(e) = result {
        // stderr only: stdout belongs to the harness.
        eprintln!("noesis: {event} hook skipped: {e}");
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

    let client = ApiClient::new(config);
    if !client.healthy() {
        anyhow::bail!("daemon not running");
    }
    let body = client.get(&format!("/api/context?project={}", encode(&project)))?;

    if let Some(md) = body.get("markdown").and_then(|m| m.as_str())
        && !md.trim().is_empty()
    {
        // Silence for a project we know nothing about: an empty header would
        // just be noise competing with the user's own CLAUDE.md.
        println!("{md}");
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
fn recall(config: &Config) -> anyhow::Result<()> {
    let mut raw = String::new();
    std::io::stdin().read_to_string(&mut raw)?;
    let payload: serde_json::Value = serde_json::from_str(&raw).unwrap_or_default();
    // What the user wrapped in <private> never reaches a search, and with it
    // an embedding provider, any more than it reaches extraction.
    let prompt = crate::transcript::strip_private(
        payload.get("prompt").and_then(|p| p.as_str()).unwrap_or(""),
    );
    let prompt = prompt.as_str();
    // "yes", "continue", "ok do it": nothing to recall against, and a search
    // for it would only find noise.
    if prompt.split_whitespace().count() < MIN_PROMPT_WORDS {
        return Ok(());
    }
    let project = payload
        .get("cwd")
        .and_then(|c| c.as_str())
        .map(crate::project::resolve_str)
        .ok_or_else(|| anyhow::anyhow!("no cwd in hook input"))?;

    let client = ApiClient::new(config);
    if !client.healthy() {
        anyhow::bail!("daemon not running");
    }
    let body = client.get(&format!(
        "/api/search?q={}&project={}&limit={RECALL_LIMIT}",
        encode(prompt),
        encode(&project)
    ))?;
    let hits: Vec<crate::store::Hit> =
        serde_json::from_value(body["memories"].clone()).unwrap_or_default();
    let md = render_recall(&agreed(&hits));
    if !md.is_empty() {
        println!("{md}");
    }
    Ok(())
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
/// `noesis setup --local-embeddings` turns it on.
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
    let mut out = String::from("## Noesis recall\n\nFrom earlier sessions, relevant to this:\n");
    for h in hits {
        out.push_str(&format!("\n- {}", h.memory.content));
    }
    out.push('\n');
    out
}

/// Render memories as the block the agent sees.
pub fn render_context(memories: &[crate::store::Memory]) -> String {
    if memories.is_empty() {
        return String::new();
    }
    let mut out = String::from(
        "## Noesis memory\n\nWhat you already know about this user and project, \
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

/// In the agent-writes mode, keep the agent from stopping once per portion
/// of the session and ask it to save what matters. Both agents read a
/// `block` decision on stdout as "continue, with this as the instruction".
fn ask_to_save(config: &Config) -> anyhow::Result<()> {
    let mut raw = String::new();
    std::io::stdin().read_to_string(&mut raw)?;
    let payload: serde_json::Value = serde_json::from_str(&raw).unwrap_or_default();
    // Already continuing because of a Stop hook: never ask twice in a row.
    if payload["stop_hook_active"].as_bool() == Some(true) {
        return Ok(());
    }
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
        &serde_json::json!({ "path": transcript, "cwd": payload.get("cwd") }),
    )?;
    if body["save"].as_bool() == Some(true) {
        println!(
            "{}",
            serde_json::json!({ "decision": "block", "reason": SAVE_REQUEST })
        );
        return Ok(());
    }
    // A hook is the only thing that reaches a session already open, so it is
    // the only thing that can say this where it is needed. `systemMessage`
    // rather than a block: the user is told, the agent's context is not
    // spent on it, and nothing is drawn in red. Checked against a real
    // Claude Code, which prints it as "Stop says: …". Known limit: Codex
    // (0.145.0) accepts the field on Stop and completes the hook without
    // error, but `codex exec` does not print it, and whether its interactive
    // view does is unchecked.
    //
    // The wording names the fix, not a cause: a session begun before install,
    // a shim from an older binary and an MCP server that failed to start all
    // look the same from here.
    if body["restart_needed"].as_bool() == Some(true) {
        println!(
            "{}",
            serde_json::json!({
                "systemMessage": "Noesis: your agent cannot save memories from this \
                                  session. Restart your agent to fix that."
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

    #[test]
    fn never_more_than_three_and_nothing_renders_as_nothing() {
        let hits: Vec<Hit> = (0..6).map(|_| hit(2.0 / 61.0)).collect();
        assert_eq!(agreed(&hits).len(), RECALL_SPEAK);
        assert_eq!(render_recall(&[]), "");
    }
}
