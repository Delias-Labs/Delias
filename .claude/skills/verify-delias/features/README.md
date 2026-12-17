# Delias verification map

The maintained source for verifying what agents and users meet in Delias. Read this
index, then use the matching feature file as the recipe.

## Baseline preconditions

- `NV=.claude/skills/verify-delias/nv`, run from the repository root.
- `$NV up` then `$NV doctor` report the instance's own pid, port and version.
- The instance has no keys and no embedding model: keyword recall, no extraction.
- Never drive port 5757 or `~/.delias`.
- An MCP `remember` counts as an agent having connected (the daemon treats a save as proof); `recall` and `list` do not. Journeys that need no agent connected (restart line, save request) run on their own `RUN_ID` or before any `remember`.

## Driving conventions

- One `RUN_ID` per verification; `$NV down` at the end, also after failures.
- Use a fresh session id per journey (`s1`, `s2` …) so marks from one do not leak into another.
- Keep commands literal; quoted JSON goes in single quotes.

## Proof and skip reporting

- Every claim cites a file under `target/verify-evidence/$RUN_ID/`.
- Report an entry point you could not reach with the command tried and the unmet precondition.

## Features

- [Remember and recall](./remember-recall.md) — the agent saves and finds memories over MCP.
- [Session start context](./session-start.md) — a new session opens with what the project already knows.
- [Moved project](./moved-project.md) — a renamed or moved project folder keeps its memory, by itself or with `delias relocate`.
- [Save request](./save-request.md) — the agent is asked, invisibly, to save after a portion of work.
- [Restart line](./restart-line.md) — a session that cannot save is told once to restart.
- [Memory scopes](./scopes.md) — one visibility rule, shadowing inside a project, a team member's personal label, and reconcile staying inside its scope.
- [Session mode](./session-mode.md) — personal, work and no-record sessions: choosing one from inside, what each sees and keeps, switching, and the lines that say which mode a session is in.
