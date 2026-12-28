# Moved project

A project folder that is renamed or moved keeps its memory. The next session started in the new place finds its notes, rules and past conversations; a move Delias could not see is told to it with `delias relocate`.

## Sub-features

- `moved-seen` a session starts in the new place: what was stored under the old path is listed under the new one, and nothing under the old.
- `moved-late` a session still open from before names the old path: what it saves and says lands in the new place, and what it asks by that name is answered from there.
- `moved-told` `delias relocate <old> <new>` does the same for a move no session start could show.
- `moved-path` a path belongs to the folder that is there: one moved aside and replaced by another, with no session in between, leaves its memory to the one that took its path, and that one takes it along when it is renamed.
- `moved-refused` nothing moves from a folder that is still there, to something that is not a folder, or where nothing is stored; the last names the projects whose folder is gone.
- `moved-doctor` `delias doctor` prints `· moved?` with the projects whose folder is gone, never as a problem.

## How to get to it (user POV)

- `mv app renamed`, then open a Claude Code or Codex session in `renamed`.
- `delias relocate ~/old/app ~/new/app`. Both are required: it cannot be undone.

## Driving it with nv

Preconditions: `NV=.claude/skills/verify-delias/nv`, a `RUN_ID` of its own, `$NV up`, and `. "${TMPDIR:-/tmp}/delias-verify-$RUN_ID/instance.env"; W=$(cd "$HOME_DIR" && pwd -P)` for the instance's home. Every step is a real directory on disk.

1. **A project with a note and a conversation.** `mkdir -p $W/project && git init -q $W/project`; `$NV hook session-start s1` (Delias sees the folder); `$NV mcp remember '{"content":"The parser is written by hand."}'`; `$NV transcript s1 "the walrus eats at noon, not at one"` and `$NV hook session-end s1`. A minute later, the wait every fresh line has, `$NV api GET /api/status` shows one passage.
2. **Move it.** `mv $W/project $W/renamed`, then `NV_CWD=$W/renamed $NV evidence moved-start hook session-start s2` lists the note. `$NV evidence moved-search api GET "/api/search?q=walrus%20parser&project=$W/renamed"` returns the note and the passage.
3. **Still named by the old path.** `$NV evidence moved-old api GET "/api/search?q=walrus%20parser&project=$W/project"` returns the same two.
4. **A move it could not see.** Copy to a new folder and delete the old one, which the disk knows as another folder: `cp -R $W/renamed $W/copied && rm -rf $W/renamed`. `NV_CWD=$W/copied $NV hook session-start s3` prints no note. `$NV evidence moved-doctor cli doctor` has the `· moved?` line with `$W/renamed`.
5. **Tell it.** `$NV evidence moved-told cli relocate $W/renamed $W/copied` prints what moved; the search of step 2 with `$W/copied` returns both.
6. **Refused.** `$NV cli relocate $W/copied $W` says the folder is still there; `$NV cli relocate /no/such $W` says nothing is stored under it.

7. **A path taken over.** `git init -q $W/app`, `NV_CWD=$W/app $NV hook session-start p1`, save with `$NV api POST /api/memories '{"content":"Of the path.","project":"'$W/app'"}'`. `mv $W/app $W/app-old; git init -q $W/app`, a session start in each, then save `Of the new app.` in `$W/app` and `Of the one set aside.` in `$W/app-old`. `mv $W/app $W/app2`. `NV_CWD=$W/app-old $NV evidence path-aside hook session-start p4` lists only its own; `NV_CWD=$W/app2 $NV evidence path-renamed hook session-start p5` lists the other two.

## Gotchas

- `nv mcp` runs in `home/project`, so it needs that directory: save before the move.
- Step 2 works only because step 1 started a session in the folder first: that is when Delias learns which folder it is.
