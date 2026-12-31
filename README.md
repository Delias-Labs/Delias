<h1 align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/logo-dark.svg">
    <img src="docs/assets/logo-light.svg" alt="Delias" width="360">
  </picture>
</h1>

<div align="center">

**Memory for AI agents that lives on your machine and belongs to you.**

</div>

AI agents forget. The context fills up, the session is compacted or ends, and the next
one starts without the decisions, rules, and dead ends of the last. Delias keeps them. A
small daemon reads the transcripts your agent already writes, saves the few things worth
keeping in an encrypted store on your machine, and gives them back when they matter. Claude
Code, Codex, and any other MCP client share the same memory.

## What it does

- **Remembers without being asked.** Hooks and transcripts are the source. Your agent can
  also save and search through MCP.
- **Starts each session informed.** The rules and notes of the project are in context before
  you type. Later messages bring up to three memories that match.
- **Replaces facts instead of piling them up.** "The budget is $70K" takes the place of "the
  budget is $50K", and the old version stays in the history.
- **Keeps the conversation too.** Notes stay short because the words behind them are stored
  and searchable.
- **Finds by meaning.** Search combines keywords with embeddings, from your provider or from a
  small model on your machine. A question in one language finds a note written in another.
- **Separates work from personal.** Mark a session as work, personal, or off the record.
- **Leaves no lock-in.** `delias export` writes every memory to JSON-LD, even with the
  daemon stopped.

## Quick start

You need macOS, Linux, or Windows. The easiest way is to send your agent this:

```
Set up Delias for me. Follow what this prints: curl -fsSL https://raw.githubusercontent.com/Delias-Labs/Delias/main/plugins/delias/skills/setup/SKILL.md
```

In PowerShell, write `irm` in place of `curl -fsSL`.

Or run one of these yourself.

**curl**

```sh
curl -fsSL https://raw.githubusercontent.com/Delias-Labs/Delias/main/install.sh | sh
```

**brew**

```sh
brew install delias-labs/tap/delias && delias install
```

**npx**

```sh
npx @delias-labs/delias install
```

In PowerShell write `npx.cmd` in place of `npx`.

**PowerShell**, on Windows

```powershell
irm https://raw.githubusercontent.com/Delias-Labs/Delias/main/install.ps1 | iex
```

On Windows you need Claude Code 2.1.139 or later. The program is not signed yet, so Smart App
Control, where it is turned on, can block it.

Each puts one binary on your machine and runs `delias install`, which registers Delias with
Claude Code, Codex, and the Claude desktop app, starts the daemon, and connects a model to
write notes with: an API key it finds in your environment, a local model, or your Claude Code
plan. Your conversations are sent to that model. [Models and cost](docs/models.md) says how to
choose another. Restart your agent, then try it:

1. Tell your agent: "Remember that our weekly report goes out on Thursday."
2. Start a new session in the same project.
3. Ask: "When does the weekly report go out?"

If anything looks wrong, run `delias doctor`. The [installation guide](docs/install.md) covers
the plugin, building from source, updates, verification, and removal.

## How it works

```
transcripts and hooks → local filter → your model writes notes → encrypted store → your agent
```

1. **Capture.** The daemon follows the transcripts of Claude Code and Codex. It drops tool
   output, `<private>` spans, and credentials it recognizes.
2. **Extract.** A model you choose turns what is left into a few typed notes. It can be your
   signed-in Claude Code, your own API key, or a model running locally.
3. **Recall.** Hooks put the matching notes in front of the agent. The agent can ask for more
   with the `recall` tool.

Without a model, Delias still keeps conversations, and your agent still saves notes itself.
[How memory works](docs/memory.md) explains each step.

## Everyday commands

```sh
delias search "report"    # find a memory
delias dashboard          # browse, edit, and hide memories in a local page
delias rules              # rules you had to tell your agent twice
delias pause              # stop reading conversations, until delias resume
delias doctor             # check everything and repair what can be repaired
delias export -o memory.jsonld
```

In Claude Code, `/delias:work`, `/delias:personal`, and `/delias:off` set what a session
keeps. The [command reference](docs/cli.md) lists the rest.

## Privacy

- The daemon listens on `127.0.0.1` only. There is no account and no telemetry.
- Memories and conversations are encrypted, with a key kept apart from them.
- Conversations and memories are sent only to the models Delias uses for you. Connect only local
  models and they [never leave the machine](docs/models.md#fully-local).
- Delias asks GitHub once a day whether a newer version exists. You can turn that off.

[Privacy and data](docs/privacy.md) lists every request Delias makes, what it redacts, and
what the encryption does not protect against. To report a vulnerability, see
[SECURITY.md](SECURITY.md).

## Documentation

| | |
|---|---|
| [Installation](docs/install.md) | Install, update, verify a download, remove |
| [How memory works](docs/memory.md) | What is kept, what is replaced, what your agent is shown |
| [Sessions and labels](docs/sessions.md) | Work, personal, and off-the-record sessions, sharing, discarding |
| [Models and cost](docs/models.md) | Which model writes notes, and what it costs |
| [Privacy and data](docs/privacy.md) | What is stored, what leaves the machine, encryption |
| [Command reference](docs/cli.md) | Commands, settings, environment variables |
| [Performance](docs/performance.md) | Size, memory, and speed, with the measurements |
| [Benchmarks](bench/README.md) | What is measured, the results, and how to repeat them |

## Open core

Everything in this repository is open source under Apache-2.0: the daemon, capture, search,
encryption, session modes, the dashboard, and the export format. It is the complete product
for one person, and it needs no account and no server of ours.

## Contributing

Bug reports and focused fixes are welcome. Open an issue before you write a feature, because
the architecture is still moving. [CONTRIBUTING.md](CONTRIBUTING.md) has the build steps, the code map,
and the rules for a change. It is written for people and for AI agents.

## License

[Apache-2.0](LICENSE)
