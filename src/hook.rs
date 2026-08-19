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

/// Hook events Noesis registers for. SessionStart joins them in M5, when there
/// is context worth injecting.
pub const EVENTS: &[(&str, &str)] = &[("PreCompact", "pre-compact"), ("SessionEnd", "session-end")];

pub fn run(event: &str, config: &Config) {
    if let Err(e) = nudge(event, config) {
        // stderr only: stdout belongs to the harness.
        eprintln!("noesis: {event} hook skipped: {e}");
    }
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
