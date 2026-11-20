# Session start context

When a session starts in a project, the SessionStart hook prints what Noesis knows about it, and that text becomes the agent's opening context.

## Sub-features

- `start-inject` prints the project's memories under `## Noesis memory`.
- `start-empty` prints nothing for a project with no memories.

## How to get to it (user POV)

- Open a new Claude Code or Codex session in the project directory.

## Driving it with nv

Preconditions:

- A fresh instance; at least one memory saved through `$NV mcp remember …`.

- **Empty project first.** Run `$NV transcript s1 "hello"` and `$NV evidence start-empty hook session-start s1`. Stdout is empty, exit 0.
- **Save.** Run `$NV mcp remember '{"content":"The verify project deploys from the release branch."}'`.
- **Start a session.** Run `$NV evidence start hook session-start s1`. Stdout begins `## Noesis memory` and lists the memory.

## Gotchas

- The hook takes the project from `cwd`; `nv hook` sends `home/project`, the same directory `nv mcp` runs in. A memory saved under another project does not appear; a global one (saved with `"project":""`) does, in every project.
- With the daemon down the hook prints nothing on stdout (one line on stderr) and exits 0 (it never breaks the agent); run `$NV doctor` before reading silence as a result.
