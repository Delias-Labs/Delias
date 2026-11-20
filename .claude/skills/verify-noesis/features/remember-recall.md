# Remember and recall

An agent saves a fact with the `remember` tool and finds it again with `recall`, from any later session of the same project.

## Sub-features

- `remember-save` stores a memory in the current project.
- `remember-update` replaces a memory that has the same subject.
- `recall-find` returns matching memories, global ones included.

## How to get to it (user POV)

- The agent calls `remember` / `recall` from Claude Code, Codex or the Claude app chat.
- A person runs `noesis remember "…"` / `noesis search "…"`. The CLI `remember` stores directly, without the same-subject check the agent's `remember` gets, so `remember-update` is proven only over MCP.

## Driving it with nv

Preconditions:

- A fresh instance (`$NV up`).

- **Save.** Run `$NV evidence save mcp remember '{"content":"The verify project deploys from the release branch.","subject":"deploy branch"}'`. Output `Remembered. id=…`.
- **Find.** Run `$NV evidence find mcp recall '{"query":"which branch do we deploy from"}'`. Output lists the memory with `project=…/home/project`.
- **Update.** Run `$NV evidence update mcp remember '{"content":"The verify project deploys from main.","subject":"deploy branch"}'`, then `$NV evidence after-update mcp recall '{"query":"deploy branch"}'`. Only the `main` memory is listed, or `remember` answers with a question naming the old one.
- **Proof.** `$NV evidence list api GET /api/memories` shows the active memory.

## Gotchas

- No embedding model in the instance: a query that shares no word with the memory finds nothing. That is not a recall bug here.
- A same-subject save may come back as a question (same / update / other) instead of being stored; answer by calling `remember` again with `relation` and `relates_to`.
