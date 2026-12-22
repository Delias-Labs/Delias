# Save request

Once a portion of a session has gathered (the first 2,000 characters of what was said, or of what was said since a mode switch, then about every 8,000), the next message the user sends carries an invisible request asking the agent to save what matters. Once per portion.

## Sub-features

- `ask-prompt` the request rides the UserPromptSubmit hook's stdout.
- `ask-once` a second message in the same portion carries nothing.
- `ask-needs-tool` nothing is asked until an agent with the `remember` tool has reached the daemon.

## How to get to it (user POV)

- Work in a Claude Code or Codex session with Delias installed; the agent saves without the user seeing a thing.

## Driving it with nv

Preconditions:

- An instance where no `remember` has run: `$NV api GET /api/status` shows `"mcp_seen":false` (use its own `RUN_ID`). A transcript with more than 2,000 characters of turns.

- **Gather a portion.** Run `L=$(python3 -c 'print("we deploy the pipeline on every push to main "*50)')` and `$NV transcript s2 "$L" "$L"`.
- **Before any agent connected.** Run `$NV evidence ask-without-tool hook prompt s2 "go on"`. Stdout is empty.
- **An agent connects.** Run `$NV api POST /api/mcp-ready '{}'` (what a long-lived MCP server sends when it starts).
- **Ask.** Run `$NV evidence ask hook prompt s2 "go on"`. Stdout starts `Delias: when you have finished what was asked`.
- **Once.** Run `$NV evidence ask-again hook prompt s2 "go on"`. Stdout is empty.

## Gotchas

- A one-shot `nv mcp recall` or `list` does not count as an agent connecting: the server greets the daemon a few seconds after it starts (it waits for Claude Code's process file, which the instance has none of), and the call exits first. Use the `mcp-ready` call above. `nv mcp remember` does count: a save is proof an agent has the tool.
- The request comes only from `prompt` and, as `hookSpecificOutput.additionalContext`, from `tool-done`. The Stop hook does not print it.
