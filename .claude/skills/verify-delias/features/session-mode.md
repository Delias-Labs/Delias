# Session mode

A session is personal (the default), work, or no-record. Until a mode is chosen in a store, nothing changes: no line, no meta key, the opening context byte for byte as before. Once one is chosen, every session opens with a line to the user saying which mode it is in, the agent gets a line for work and no-record, and a switch made from outside the agent (command, CLI, dashboard) is told to the agent once with its next message.

## Sub-features

- `mode-none` no choice: `hook session-start` prints the plain markdown; `meta` has no `session_mode:`, `mode_news:` or `modes_used`.
- `mode-choose` `/delias:work` as the whole prompt stops the turn (`continue:false`) and an MCP `remember` from that session is labelled `work:me`; a neighbouring session in the same project still writes no label.
- `mode-view` a work session's start shows the pinned rules and no personal memory; a personal one shows both.
- `mode-off` `DELIAS_MODE=off` at start: `remember` is refused, `/api/stop` answers `save:false`.
- `mode-switch` `delias session personal <s>` relabels the session's rows and gives back the work memory it had replaced.
- `mode-shown` after the first choice every new session's start prints `{"systemMessage":"Delias: … session", …}`; the next prompt after an outside switch starts with `Delias: this is a … session.`, once.
- `mode-doctor` `delias doctor` prints `session modes  N work, M no-record, the rest personal`.

## How to get to it (user POV)

- Claude Code: `/delias:work`, `/delias:personal`, `/delias:off`. Codex: `delias work` as the whole message.
- Telling the agent ("this is a work session"): it calls the `session_mode` tool.
- `delias session work|personal|off [<id>]` in a terminal; the dashboard's session selector under a memory's details.
- `DELIAS_MODE=work|personal|off` in the agent's environment at start.

## Driving it with nv

Preconditions: `NV=.claude/skills/verify-delias/nv`, a `RUN_ID` of its own, `$NV up`, and full session ids, `for n in 1 2 3 4 5; do eval S$n=5e55105e-0000-4000-8000-00000000000$n; done`: the API takes an id of at least 8 characters, and one with nothing saved yet only whole.

1. **No choice.** `$NV evidence none-start hook session-start $S1` is plain markdown (or empty), not JSON. `$NV cli doctor` says `every session personal`. (The store is encrypted, so `sqlite3` cannot read its meta keys; `a_store_where_no_mode_was_chosen_answers_as_before_and_records_no_mode` in `tests/daemon.rs` checks that no `session_mode:`, `mode_news:` or `modes_used` key is written.)
2. **Choose from inside.** `$NV evidence choose hook prompt $S2 '/delias:work'` prints `{"continue":false,"stopReason":"Delias: work session"}`. `$NV evidence choose-save api POST /api/memories '{"content":"The staging cluster is called heron.","source":"mcp","session_id":"'$S2'"}'`, then `$NV api GET /api/memories/<id>` shows `"scope":"work:me"`. The same save for `$S3` shows `"scope":null`. (`nv mcp` runs the shim with no agent session, so it cannot sign as `$S2`.)
3. **What each sees.** Save a personal memory from `$S3` and pin a rule. `$NV evidence view-work hook session-start $S2` contains the rule and not the personal memory; `$NV evidence view-personal hook session-start $S3` contains both.
4. **No record.** `$NV api POST /api/sessions/$S4/mode '{"mode":"off"}'` (`nv hook` clears the environment, so `DELIAS_MODE` does not reach it); the save above for `$S4` is refused with "no-record session"; `$NV api POST /api/stop '{"path":"<$S4 transcript>","session_id":"$S4"}'` answers `save:false`.
5. **Switch.** `$NV evidence switch cli session personal $S2`: the rows from `$S2` lose `work:me`; a work memory `$S2` had replaced is active again.
6. **Shown.** `$NV evidence shown-start hook session-start $S5` prints JSON with `"systemMessage":"Delias: personal session"` and the markdown under `hookSpecificOutput.additionalContext`. `$NV api POST /api/sessions/$S5/mode '{"mode":"work"}'`, then `$NV evidence shown-told hook prompt $S5 'where does the deploy run'` starts with `Delias: this is a work session.`; the same prompt again does not.
7. **Doctor.** `$NV evidence doctor cli doctor` shows the `session modes` line with the counts.

## Gotchas

- A switch by the agent's own `session_mode` tool is not told again with the next message: the tool's answer already said it.
- The told line waits for a prompt of three words or more (shorter ones do not search).
- `hook prompt` with a mode choice needs the daemon up; without it the message reaches the agent, whose command file asks it to call the tool.
