# Command reference

`delias <command> --help` prints the options of any command.

## Memories

| Command | What it does |
|---|---|
| `delias remember "<text>"` | Store a memory. Options: `--subject`, `--project`, `--supersedes <id>` |
| `delias search <words>` | Search current memories |
| `delias list` | List current memories. `--all` adds replaced and hidden ones |
| `delias show <id>` | Show a memory, its source, and its versions |
| `delias edit <id>` | Change a memory |
| `delias forget <id>` | Hide a memory. `--hard` deletes it and all its versions |
| `delias move <id> work` | Make a memory work or `personal` |
| `delias rules` | Show [rules you repeat](memory.md#rules-you-repeat) |

When a fact changes, replace it:

```sh
delias remember "project budget is \$70K, deadline in May" --supersedes <id>
```

## Sessions and projects

| Command | What it does |
|---|---|
| `delias session work [<id>]` | Set a [session's mode](sessions.md): `work`, `personal`, or `off` |
| `delias discard <session>` | Hide every memory one session saved and delete its conversation. There is no undo |
| `delias relocate <old> <new>` | Say that a [project folder moved](memory.md#projects-and-folders). There is no undo |
| `delias history` | Read the sessions from before the install |
| `delias pause`, `delias resume` | Stop reading conversations, and start again |

## Installation and data

| Command | What it does |
|---|---|
| `delias install` | Register with your agents and start the daemon |
| `delias setup` | Connect a [model](models.md) and change settings |
| `delias update` | Install a newer version, after asking |
| `delias doctor` | Check everything and repair what can be repaired |
| `delias status` | Show the state of the daemon and counts |
| `delias dashboard` | Open the local page |
| `delias export`, `delias import` | Write memories to a file, and read them back |
| `delias key show`, `delias key restore` | Print the store's key, and put it back |
| `delias daemon start`, `delias daemon stop` | Control the daemon. It also starts on first use |

## Inside a session

These work without calling the model:

| Claude Code | Codex, as the whole message |
|---|---|
| `/delias:work`, `/delias:personal`, `/delias:off` | `delias work`, `delias personal`, `delias off` |
| `/delias:rules`, `/delias:pin <id>` | `delias rules`, `delias pin <id>` |
| `/delias:forget <id>`, `/delias:forget waiting` | `delias forget <id>`, `delias forget waiting` |
| `/delias:pause`, `/delias:resume` | `delias pause`, `delias resume` |
| `/delias:doctor` | `delias doctor` |

Here `forget` takes only ids from the rules list, and `doctor` reports without repairing. You see
the answers and the agent does not, except for the line that confirms a mode.

## Tools your agent gets

| MCP tool | What it does |
|---|---|
| `recall` | Search memories and past conversations |
| `remember` | Save a memory |
| `forget` | Hide a memory |
| `list` | List memories |
| `session_mode` | Set the session's mode when you ask for it |

## Settings

Each is an option of `delias setup`, and each stays until you change it.

| Option | Default | What it controls |
|---|---|---|
| `--agent-writes` | on | Your agent is asked to save memories |
| `--brief` | on | The first message gets a brief from your model |
| `--archive` | on | Conversations are stored. `false` deletes them |
| `--local-embeddings` | on if needed | The local search model. `false` deletes it |
| `--claude-indicator` | on | The status row in Claude Code |
| `--codex-statusline` | on | The status line in Codex |
| `--person <name>` | none | [Labels this install](sessions.md#one-person-in-a-team) as one person's |
| `--steering-key <key>` | none | The optional [decision model](models.md#decision-model) |

## Status row

`❖ delias work · 2 found now · 4 saved this session` shows the mode, the memories found for your
latest message, and the memories this session holds. The mark also shows the mode: `◆` personal,
`❖` work, `◇` off, `◌` daemon not answering.

Codex has room for one status line provider, and that provider replaces its own status row. Delias
keeps the items of that row that Codex passes on, such as the model and folder, but not the git
branch. If you already have a provider, Delias leaves it alone.

## Environment variables

| Variable | What it sets |
|---|---|
| `DELIAS_HOME` | The data directory. Default: `~/.delias` |
| `DELIAS_PORT` | The daemon's port. Default: 5757 |
| `DELIAS_KEY_FILE` | An absolute path for the store's key |
| `DELIAS_MODE` | The mode a session starts in |
| `DELIAS_CLAUDE` | The full path of the `claude` to run |
| `DELIAS_BATCH_CHARS` | How many characters one extraction call reads |
| `DELIAS_EXTRACT_PROMPT` | The text of your own extraction instructions |

Set the ones the daemon reads where the daemon starts.
