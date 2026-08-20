//! Claude Code hook entrypoints.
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
    ("PreCompact", "pre-compact"),
    ("SessionEnd", "session-end"),
];

pub fn run(event: &str, config: &Config) {
    let result = match event {
        // The only hook that writes to stdout: whatever it prints becomes part
        // of the agent's opening context.
        "session-start" => inject(config),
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
