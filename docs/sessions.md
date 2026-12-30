# Sessions and labels

Every session has a mode. The mode decides what the session keeps and what it is shown.

| Mode | What it keeps | What it is shown |
|---|---|---|
| personal (default) | Memories labelled personal | Every memory |
| work | Memories labelled work | Work memories, memories shared with work, and your accepted rules |
| off | Nothing | The same as before the switch, but no brief from your model |

Modes keep personal memories out of work sessions. **They are a filter, not a security
boundary.** Anyone who can open the store with its key, or reach the local API, can read every
memory in it.

## Choose a mode

| Where | How |
|---|---|
| Claude Code | `/delias:work`, `/delias:personal`, `/delias:off` |
| Codex | Send `delias work`, `delias personal`, or `delias off` as the whole message |
| Either agent | Tell it: "this is a work session" |
| Terminal | `delias session work`, which picks the newest session in the folder |
| At launch | Start the agent with `DELIAS_MODE=work` |

The slash commands and the Codex messages are handled before they reach the model.

The mode belongs to the session, not to the folder. The next session in the same repository
starts as personal again.

## What a switch changes

A switch affects only what comes after it. A memory keeps the mode of the stretch it was said
in, even if the notes are written later. What was said while a session was off is never read
afterwards.

A session that you switch to work has already been shown personal memories at its start. If a
work session must never see them, start the agent with `DELIAS_MODE=work`.

You can also tell your agent "don't record this" or "make this personal". That switches the session
from the message that says it, so switch back afterwards. It works if the agent switches within
about a minute. After that, the message may already be on its way to your model. `<private>` is the
safe way to keep something out.

To move a single memory, use the dashboard or run:

```sh
delias move <id> work
delias move <id> personal
```

No MCP tool can move a memory between modes.

## Discard a session

```sh
delias discard <session>
```

This is for a branch that went nowhere. It hides every memory the session saved, brings back
what those memories replaced, and deletes the stored conversation. To erase a hidden memory, run
`delias forget <id> --hard`. Nothing more is kept from
that session. **You cannot undo it.**

A fork shares memory with the session it came from, so discarding a fork takes back only what
the fork added.

## One person in a team

`delias setup --person <name>` labels this install as one person's. Its memories become
`person:<name>`, and its work memories `work:<name>`. The label travels with exports. Nothing
this install saves confirms or replaces a memory with another label.

- Pick a name that nobody else in the team uses.
- To rename the label, run the command again. You cannot go back to having no label.
- To restore an export from a labelled install, run the command with the same name first.

## Share one memory

You can let the readers of another label see one memory. It is not copied: they see the same
memory and its newer versions until you stop sharing it. Only the local API does this today:

```sh
curl -X POST http://127.0.0.1:5757/api/memories/<id>/share -H 'content-type: application/json' -d '{"scope":"team:core"}'
curl -X DELETE 'http://127.0.0.1:5757/api/memories/<id>/share?scope=team:core'
```

In PowerShell:

```powershell
irm -Method Post http://127.0.0.1:5757/api/memories/<id>/share -ContentType application/json -Body '{"scope":"team:core"}'
irm -Method Delete 'http://127.0.0.1:5757/api/memories/<id>/share?scope=team:core'
```

You cannot share personal memories, memories that are held back, or rules you repeated. The
conversation behind a shared memory stays with its own label. An export does not record whom a
memory is shared with, so share it again after a restore.

## Known limits in Codex

One Codex process can run several sessions, for example after `/new` or `/resume`, or in the
desktop app. Delias then cannot tell which session a tool call comes from. Until that process
exits:

- `recall` and `list` show only what a work session sees if any of those sessions is a work
  session.
- What the agent saves belongs to no session. It is work only if all of them are, so `discard`
  does not reach it.
- Saving is refused if any of them is off or was discarded.

The same can happen in Claude Code after `/clear`, mostly in older versions.
