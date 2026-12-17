---
name: verify-delias
description: Drive a disposable Delias instance (daemon, hooks, MCP stdio server, CLI, dashboard API) the way Claude Code or Codex would, and capture proof that a change works. Use after changing anything a user or agent touches in Delias — hooks, MCP tools, recall, the save request, the restart line, install/doctor — before calling it done.
---

# Verify Delias

Delias has no screen of its own that matters: its users are agent harnesses. A harness
starts `delias hook <event>` with JSON on stdin and reads stdout, and talks MCP over
stdio to `delias mcp`. Proving a change means doing exactly that against a real daemon
on a throwaway store, never the user's.

Everything goes through `nv`, next to this file:

```sh
NV=.claude/skills/verify-delias/nv      # from the repo root
```

## Launch

```sh
$NV up          # builds release, copies the binary, starts a daemon on a free port
```

Ready means `up` printed `up: http://127.0.0.1:<port> …`: the daemon answered
`/api/status`, so the store is open and migrated. Each instance lives under
`$TMPDIR/delias-verify-$RUN_ID` (default `RUN_ID=verify`) with its own `HOME`,
`DELIAS_HOME`, port and a `home/project` directory that plays the user's checkout.
Set a different `RUN_ID` to run two side by side.

The instance is deliberately bare: no extraction key, no Claude Code to extract
through (`DELIAS_CLAUDE=""`), no local embedding model,
no update check, no decision-model key: Delias runs with an empty environment apart
from `PATH`, `TMPDIR`, `TERM`, `LANG`, `USER` and the pinned home and port. So recall is keyword
only and nothing is extracted from transcripts; memories come from MCP `remember`
or the HTTP API. Say so in a proof that depends on extraction or embeddings.

## Doctor

```sh
$NV doctor
```

Checks the daemon pid is ours and alive, owns the port, and reports the same
version as the copied binary; prints `/api/status`. Run it first whenever
anything looks off. Never point `nv` at port 5757 or `~/.delias`: that is the
user's live memory.

## Drive

| What a harness does | Command | What comes back |
|---|---|---|
| agent calls an MCP tool | `$NV mcp remember '{"content":"…","subject":"…"}'` (also `recall`, `list`, `forget`) | the tool's text result |
| user types in a session | `$NV transcript <session> "<message>" …` | path of the transcript the watcher follows |
| a hook fires | `$NV hook <session-start\|prompt\|tool-done\|stop\|pre-compact\|session-end> <session> ["prompt text"]` | the hook's stdout, i.e. what reaches the agent or the user |
| dashboard / API | `$NV api GET /api/memories`, `$NV api POST /api/memories/<id>/shelf '{"project":null}'` | JSON |
| CLI | `$NV cli status`, `$NV cli doctor`, `$NV cli remember "…"` | stdout |

`$NV cli install` and `$NV cli setup …` restart the daemon under a new pid, so
`doctor` then reports the recorded pid gone; `down` still stops the new one.

MCP calls run from `home/project`, so a memory saved without a project lands in
that project, the same one the hooks' `cwd` names. The feature map in
`features/` has the recipes.

## Evidence

```sh
$NV evidence <name> <nv subcommand> …     # e.g. $NV evidence recall mcp recall '{"query":"deploy"}'
```

writes the command, stdout, stderr and exit code to
`target/verify-evidence/$RUN_ID/<name>.txt` (gitignored) and prints it. `down`
adds `daemon.log`. Proof standards:

- Drive the real path: a hook through `nv hook`, a tool through `nv mcp`. Not
  `/api/stop` or a direct DB write in place of the hook.
- Capture the action and a second, read-only view of the result: after
  `remember`, a `recall` or `api GET /api/memories`; after a hook, `/api/status`.
- Silence is a result: a hook that must print nothing is proven by an evidence
  file with empty stdout and exit 0.

## Cleanup

```sh
$NV down
```

Stops every process running this instance's copy of the binary (the daemon it
started, and any that replaced it), copies the log into the evidence folder and
deletes the instance directory. Evidence stays.
Run it after every failed attempt too.

## Helpers

`nv` is the only helper. `nv` with no arguments prints its usage.
