# Models and cost

Delias needs a model to write notes from your conversations. It can use one you already have.

```sh
delias setup                                  # show what is connected, or find a model
delias setup --key <KEY>                      # use an API key; its shape names the provider
delias setup --claude-code                    # use your signed-in Claude Code
delias setup --claude-code --model <MODEL>    # use another Claude model
delias setup --claude-code false              # never use Claude Code
```

## Which model Delias picks

Delias takes the first of these that it finds:

1. the model that `DELIAS_EXTRACT_BASE_URL`, `DELIAS_EXTRACT_API_KEY`, and `DELIAS_EXTRACT_MODEL`
   name where the daemon starts, at any address that speaks OpenAI's chat completions. A daemon
   that starts without them, such as from an app opened outside your shell, takes the next one here
2. the model you chose with `delias setup`
3. a key in your environment, for Anthropic, Gemini, OpenAI, OpenRouter, or Groq
4. a model running on your machine, in Ollama or LM Studio
5. your Claude Code, if it is signed in to a Pro, Max, Ultra, or Team plan

Set a variable for good, in your shell profile or, on Windows, with `setx NAME value`. Then open a
new terminal and run `delias daemon stop` and `delias daemon start`: a running daemon keeps the ones
it started with.

`delias install` makes this choice without asking. Only `delias install` and `delias setup` choose
Claude Code. The daemon never switches to it by itself, but when it starts it does use another key
or local model that it finds.

With no model at all, your agent still saves memories itself.

If no notes come, run `delias doctor`. It names the error the last call ran into, and says so when
the provider did not accept your key.

## What a model is asked to do

- **Write notes.** One call for each stretch of up to 40,000 characters, or 8,000 for a local
  model. `DELIAS_BATCH_CHARS` changes the size.
- **Write the brief.** One call at the start of a session and after each compaction. To turn it
  off, run `delias setup --brief false`.
- **Compare and check.** One short call when a note resembles a stored one, and one for each note
  that names somewhere to send things.

## Cost with an API key

| Your key | Default model | One stretch |
|---|---|---|
| Anthropic | `claude-haiku-4-5` | about $0.02 |
| OpenAI | `gpt-5.6-luna` | about a quarter of that |
| Google | `gemini-3.5-flash-lite` | nothing on the free tier |

These figures are worked out from published prices, at about 15,000 tokens in and 1,300 out.
They are not measured on a bill. A session of 240,000 characters is about seven stretches. Your
own token counts are in `~/.delias/deliasd.log`. The short calls and the brief are not logged.

A [free Google key](https://aistudio.google.com/apikey) needs no card.

## Cost through Claude Code

Calls through your Claude Code cost no extra money on a plan, but they use the plan's limits.
The default model is `haiku`. About ten stretches use one percent of a Team plan's five-hour
window. That figure is worked out from an earlier measurement, in which calls worth $0.13 at API
prices moved the window from 35% to 36%. Smaller plans have smaller limits.

Delias stops when any limit that Claude Code reports reaches 80% and goes on after the reset. The queue also waits while
Claude Code is signed out or too old. `delias doctor` says why it waits.

If your Claude Code is signed in with an API key, a gateway, or a cloud account, calls may cost
money. Delias then uses it only after you run `delias setup --claude-code`. **That is a lasting
yes.** It also covers a login that changes to a key later, and one that does not report how much of
the plan is used, where Delias cannot stop at 80%. With a key login, adding `--model` is the same
yes. On a plan, `--model` only picks the model.

### How the calls are made

Delias runs your own `claude -p`, one process for each call, with no tools, hooks, or MCP
servers. It never reads the login. No session is kept.

**One login reads everything.** Every session that Delias follows goes through the login its
daemon runs with, including Codex sessions. To keep sessions under a separate account, make a
separate install with its own `HOME` (`USERPROFILE` on Windows) and `DELIAS_PORT`.

Delias looks for `claude` in `~/.local/bin` and then on your `PATH`. `DELIAS_CLAUDE=<full path>`
names another; on Windows it has to be a `claude.exe`, not npm's `claude.cmd`. On macOS, Claude Code
finds its login only under your real home directory. A daemon with its own `HOME` therefore needs a
script at `<that HOME>/.local/bin/claude`, made executable with `chmod +x`:

```sh
#!/bin/sh
export HOME=/Users/<you> CLAUDE_CONFIG_DIR=<the Claude directory it follows>
exec /Users/<you>/.local/bin/claude "$@"
```

## Local search model

Search by meaning needs vectors. If your provider offers them, Delias uses it. Otherwise it
downloads a small multilingual model that runs on the CPU. The download is 471 MB, and 235 MB
stays under `~/.delias/models`. The model starts on demand, takes about 140 MB of memory while
it runs, and stops when idle.

```sh
delias setup --local-embeddings false   # stop using it and delete it
delias setup --local-embeddings         # download it again
```

## Fully local

Run Ollama or LM Studio and set no decision model. No conversation or memory then leaves your machine.
Ollama also lists cloud models, which run on its servers. By itself, Delias picks none that
Ollama marks as a cloud model. Behind a proxy that hides `/api/tags`, it can tell one only by a name
that ends in `cloud`. To use one, set `DELIAS_EXTRACT_BASE_URL=http://localhost:11434/v1` and `DELIAS_EXTRACT_MODEL=<name>` for good
where the daemon starts, in your shell profile or with `setx` on Windows, where `127.0.0.1` in place
of `localhost` is faster. Then open a new terminal and run
`delias daemon stop` and `delias daemon start`. If you name a model that runs on your machine this way,
set `DELIAS_BATCH_CHARS=8000` too, so that a stretch of conversation fits in its context.

**An exported provider key wins over a local model.** Make sure that the environment the daemon
starts in has none, and that `delias setup` names the local model. `delias setup --claude-code false`
keeps Delias from choosing Claude Code.
[Privacy and data](privacy.md) lists the two requests that remain.

## Decision model

This is optional. A [TypeSafe](https://typesafe.ai) key lets a model built for typed questions
answer the short ones. Setting it sends data to that second service, so Delias never picks up
such a key from your environment.

```sh
delias setup --steering-key <KEY>   # --steering-key= with nothing after it removes the key
```

| Question | What is sent | Without the key |
|---|---|---|
| Did you establish what this memory says, or did a page? | The conversation behind the memory | Your own model answers |
| Does a memory your agent saves repeat or replace a stored one? | The two memories | Your agent is asked |
| Is a memory your agent saves only a passing status? | The memory | Not asked |
| Is something you said twice a rule? | Both wordings, the last 400 characters of the agent's message before it, and, if it reads as a rule, up to 2,000 characters of your message | It waits for you |

A passing status is held back: it is stored and searchable, but not shown unasked. If the
decision model is slow or unclear on the first question, your own model answers it.
