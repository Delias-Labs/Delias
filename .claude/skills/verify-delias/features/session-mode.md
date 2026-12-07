# Session mode

A session is personal (the default), work, or no-record. Until a mode is chosen in a store, nothing changes: no line, no meta key, the opening context byte for byte as before. Once one is chosen, every session opens with a line to the user saying which mode it is in, the agent gets a line for work and no-record, and a switch made from outside the agent (command, CLI, dashboard) is told to the agent once with its next message.

## Sub-features

- `mode-none` no choice: `hook session-start` prints the plain markdown; `meta` has no `session_mode:`, `mode_news:` or `modes_used`.
- `mode-choose` `/delias:work` as the whole prompt stops the turn (`continue:false`) and an MCP `remember` from that session is labelled `work:me`; a neighbouring session in the same project still writes no label.
- `mode-view` a work session's start shows the pinned rules and no personal memory; a personal one shows both.
- `mode-off` `DELIAS_MODE=off` at start: `remember` is refused, `/api/stop` answers `save:false`.
- `mode-switch` `delias session personal <s>` relabels nothing: what the session saved while work stays `work:me`, what it saves after is personal, and a work memory it had replaced stays replaced. Extraction labels each stretch by the mode it was said in, drops what was said while off (a switch to off keeps what came before it), and reads a compaction summary only from a session that never switched before it.
- `mode-resume` after any switch (off and back, personal to work), `/api/stop` asks to save only what was said after it, and the next prompt or tool call says not to save what was said while not recording (or, into work, while personal).
- `mode-agent-off` the agent's `session_mode` tool switching to off, or from work to personal, is logged from the session's last prompt (less 5 s), so "don't record this: …" itself is not kept; a switch to work, `/delias:off`, the CLI and the dashboard keep their own time. An extraction job is not claimed until 60 s past its newest line (`SETTLE_SECS`), so the switch lands before the job reads the mode log. A sentence the re-telling watch kept from that message before the switch (`user_sentences`), and any pin or candidate written from it, is deleted when the switch lands, by any route; what such a candidate replaced is current again.
- `mode-evidence` `GET /api/memories/<id>/evidence` holds only lines said while recording and in the memory's own mode (by its label), however far back its stretch starts, and a compaction summary only from a session never switched before it. A Codex rollout's lines carry no session, so they are placed by the memory's own session, and shown for none where the memory has none.
- `mode-move` `delias move <id> work|personal` (and the dashboard's Make work / Make personal, `POST /api/memories/<id>/label`) moves one current memory; no MCP tool does. Make personal on a work memory that replaced another work memory gives that one back to work sessions (personal sessions then see both).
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
5. **Switch.** `$NV evidence switch cli session personal $S2`: the rows from `$S2` keep `work:me`; the same save for `$S2` now shows `"scope":null`. `$NV evidence move cli move <id> personal` moves one of the work rows; `$NV api GET /api/memories/<id>` shows `"scope":null`. Per-stretch extraction needs a model; `a_job_across_switches_is_labelled_stretch_by_stretch` in `src/extract.rs` covers it. Evidence per mode and the agent's off timing: `evidence_keeps_to_its_memorys_mode_and_off_said_in_words_takes_its_line` in `tests/daemon.rs`.
6. **Shown.** `$NV evidence shown-start hook session-start $S5` prints JSON with `"systemMessage":"Delias: personal session"` and the markdown under `hookSpecificOutput.additionalContext`. `$NV api POST /api/sessions/$S5/mode '{"mode":"work"}'`, then `$NV evidence shown-told hook prompt $S5 'where does the deploy run'` starts with `Delias: this is a work session.` and says not to save into work memory what was learned while the session was personal (only when the session was personal before the switch: work → off → work says not to save what was said while not recording instead); the same prompt again does not.
7. **Doctor.** `$NV evidence doctor cli doctor` shows the `session modes` line with the counts.

## Gotchas

- A switch by the agent's own `session_mode` tool is not told again with the next message: the tool's answer already said it, and its answer carries the cautions too: on a switch to work from personal, the line about the personal stretch; on recording again after off, the line about the no-record stretch.
- The told line goes with the next prompt of any length or the next main-agent tool call, through `/api/stop`; a prompt whose hook input has no `transcript_path` gets it only from the search, for three words or more.
- `hook prompt` with a mode choice needs the daemon up; without it the message reaches the agent, whose command file asks it to call the tool.
