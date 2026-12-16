# Memory scopes

Every memory can carry a scope label (`person:ana`, `team:core`). Every read goes through one visibility rule: the reader's shelves (a project and the global shelf), the scopes it names with `view=`, and shadowing — inside a project, a memory saved there that would have replaced a global one but for the shelf (same subject, type and claim, said later) is shown instead of it. `delias setup --person <name>` labels a team member's store as theirs, and reconcile never reaches across scopes. No hook, shim or agent sends `view=` yet, so sessions see every label.

## Sub-features

- `scopes-v14` a store from before scopes answers exactly as it did (`tests/fixtures/v14`): nothing in it was saved by reconcile with a link, so nothing is shadowed.
- `scopes-shadow` inside a project the project memory that replaces a global one hides it; elsewhere the global one shows.
- `scopes-person` `setup --person ana` labels unlabelled and new memories `person:ana`.
- `scopes-view` `view=team:core` returns only that scope and what was shared with it; an agent's save on the same subject leaves the team's memory untouched.
- `scopes-share` one memory shown to another scope without a copy (`POST`/`DELETE /api/memories/<id>/share`): found there by search, list and session context, without its source, session or earlier versions; personal, held-back and pinned ones are refused; a save there leaves it as it was, and a work session's `forget` of it is refused.

## How to get to it (user POV)

- `delias setup --person <name>` in a terminal; the dashboard then shows the label beside each memory.
- Shadowing needs nothing: it shows in session start, per-message recall and MCP `recall` inside the project, once an agent's save or extraction there replaces a global memory.
- `view=` is an API parameter only (no hook or agent sends it before session scopes exist).
- Sharing is API only. A work session's agent meets it through MCP `recall` and `list`, when something was shared with `work:<person>`.

## Driving it with nv

Preconditions: `NV=.claude/skills/verify-delias/nv`, a `RUN_ID` of its own, `G=tests/fixtures/v14/golden.json`.

- **v14 store.** `NV_DB=tests/fixtures/v14/delias.db $NV up`, then `NV_CWD=/work/beta $NV evidence v14-beta hook session-start s1` and `NV_CWD=/work/alpha $NV evidence v14-alpha hook session-start s1`. Each output contains the golden markdown for its `/api/context?project=…` exactly.
- **Shadowing.** `. $TMPDIR/delias-verify-$RUN_ID/instance.env; P=$(cd $HOME_DIR/project && pwd -P)`. Save the global `$NV api POST /api/memories '{"content":"Releases happen on Mondays.","subject":"release day","said_at":100}'`, then `$NV mcp remember '{"content":"Releases happen on Fridays.","subject":"release day"}'`, which answers `ask` naming the Mondays memory; answer it with `$NV mcp remember '{"content":"Releases happen on Fridays.","subject":"release day","relation":"update","relates_to":"<Mondays id>"}'`. Then `$NV evidence shadow-start hook session-start s2` and `$NV evidence shadow-recall mcp recall '{"query":"releases"}'` show Fridays and not Mondays; `NV_CWD=/elsewhere $NV evidence shadow-elsewhere hook session-start s3` and `$NV evidence shadow-recall-elsewhere mcp recall '{"query":"releases","project":"/elsewhere"}'` show Mondays.
- **Team install.** `$NV evidence person cli setup --person ana` prints `memory scope   person:ana`. `$NV evidence person-list api GET '/api/memories?status=all&limit=200'`: every memory has `"scope":"person:ana"`. `$NV evidence person-remember mcp remember '{"content":"The verify project reviews every migration by hand."}'`, then `$NV api GET /api/memories/<id>` shows `person:ana`.
- **A team's scope.** Write `$HOME_DIR/team.json` holding `{"memories":[…]}` with one row in export shape (`id`, `type`, `content`, `subject`, `project`, `agent`, `source`, `confidence`, `status`, `version`, `created_at`, `updated_at`, `embedded`, `corroborations`, `said_at`) labelled `"scope":"team:core"`, subject `deploy window`, project `$P`. `$NV evidence team-import cli import $HOME_DIR/team.json`. `$NV evidence team-view api GET '/api/search?q=deploy&view=team:core'` returns only that row. `$NV evidence team-remember mcp remember '{"content":"The deploy window is Wednesday night.","subject":"deploy window"}'` creates a `person:ana` memory, and `$NV evidence team-after api GET /api/memories/<team id>` shows it still active with `corroborations` 0.
- **Sharing one memory.** With the team row above imported and an id `T`: `$NV evidence share-before api GET "/api/memories/$T?view=team:web"` answers `no such memory`. `$NV evidence share api POST /api/memories/$T/share '{"scope":"team:web"}'` lists `team:web` under `audience`, `granted_by` the person's label. `$NV evidence share-view api GET '/api/search?q=deploy&view=team:web'` returns that row with `source_ref` and `session_id` null, and `$NV api GET /api/status` counts no more memories than before. `$NV evidence share-source api GET "/api/memories/$T/evidence?view=team:web"` answers `no such memory`. `$NV evidence share-personal api POST /api/memories/<a person:ana id>/share '{"scope":"team:web"}'` is refused, naming `delias move`. A work session's `forget`, as its shim sends it (`nv mcp` clears the environment, so its own shim names no session): share `T` with `work:ana`, `$NV api POST /api/sessions/$W/mode '{"mode":"work"}'` with a `W` of 32 characters or more, then `curl -sS -X DELETE -H "x-delias-session: $W" http://127.0.0.1:$PORT/api/memories/$T` is refused with "that memory belongs to another scope", and `$NV api GET /api/memories/$T` shows it active. `$NV evidence unshare api DELETE "/api/memories/$T/share?scope=team:web"`, and the search with `view=team:web` is empty again.

## Gotchas

- `nv up` copies the release build from `$CARGO_TARGET_DIR` when it is set.
- The golden markdown is ordered by confidence, which the fixture makes unique; compare the whole block, not line sets.
- `view=` with a bad label (`project:x`, an empty list, a trailing comma) answers 400.
- No `--person` means no labels at all: an unlabelled store behaves exactly as before scopes.
- A save over `/api/memories` without `"source":"mcp"` skips reconcile, so it never shadows anything.
