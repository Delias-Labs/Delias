# Restart line

A session that was open before Delias could reach it has no `remember` tool. When it stops, the user is told once — and only once — to restart the agent, and the agent is not asked to save meanwhile.

## Sub-features

- `restart-once` the Stop hook prints the line on the first stop and nothing after.
- `restart-gone` after an agent has connected, no line.

## How to get to it (user POV)

- Install Delias while a Claude Code session is open; the next time it finishes a turn, `Stop says: Delias: your agent cannot save memories from this session. Restart your agent to fix that.`

## Driving it with nv

Preconditions:

- An instance that no agent has reached, on its own `RUN_ID`: `$NV api GET /api/status` shows `"mcp_seen":false`. Any earlier `nv mcp remember` spoils it.

- **First stop.** Run `$NV transcript s3 "hello"` and `$NV evidence restart hook stop s3`. Stdout is `{"systemMessage":"Delias: your agent cannot save memories from this session. Restart your agent to fix that."}`.
- **Second stop.** Run `$NV evidence restart-again hook stop s3`. Stdout is empty.
- **After a connect.** Run `$NV api POST /api/mcp-ready '{}'`, `$NV transcript s4 "hi"` and `$NV evidence restart-after hook stop s4`. Stdout is empty.

## Gotchas

- With real Claude Code process files (`~/.claude/sessions/<pid>.json`) the decision is per process; the instance has none, so it falls back to the store-wide flag. Per-process behaviour is covered by `tests/daemon/hooks.rs`, not here.
- The line is also never said while the agent-writes mode is off (`$NV cli setup --agent-writes false`) or capture is paused (`$NV cli pause`); a silent stop proves nothing unless `/api/status` shows `"agent_writes":true` and `"capture_paused":false`.
- In the Claude desktop app's Code tab a `systemMessage` may not be shown at all; this recipe proves what the hook prints, not that a given interface draws it.
