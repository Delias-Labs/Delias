# Noesis

**Your agent's memory belongs to you — not to the agent, and not to its vendor.**

Noesis is a local-first memory layer for AI agents. A small daemon captures what your
agents learn, distills it into typed memories, and hands it back to any agent that asks
— through MCP, on your machine, in a SQLite file you own.

> ⚠️ **Early days.** The storage core works; passive capture and the MCP server do not
> exist yet. See [Status](#status) before you try to use this for real work.

## The problem

Your coding agent forgets. Context fills up → compaction → detail is gone. Session ends →
the agent wakes up a different person. People already patch this by hand: `CLAUDE.md`
files, Obsidian vaults, markdown journals. Those are prosthetics for a missing organ.

Meanwhile ChatGPT and Claude *do* build memory about you — on their servers, in their
format, unexportable, invisible to every other agent, and gone when you cancel.

Noesis runs **parallel to the vendors**. It needs no access to anyone's servers: memory is
captured on your side, from the transcripts and hooks your agent already writes locally.

## How it works

```
transcripts / hooks  →  salience filter  →  LLM extraction  →  typed memory  →  MCP recall
   (deterministic)       (local, cheap)      (async, batched)    (SQLite)       (agents)
```

Three properties the design refuses to compromise on:

- **Provenance** — every memory knows which agent, session and moment produced it.
- **Supersede, not append** — "budget is $50K" → "budget is $70K" *replaces* the fact.
  A memory store that only grows is a landfill in six months.
- **Repetition counts as evidence** — a fact restated across sessions is trusted more
  than one said once, with diminishing returns and never certainty. A transcript shows
  that something was said, not that it is true.
- **Local and fast** — one static binary, one SQLite file, no runtime, no cloud required.
  Hot path never waits on a network call; extraction happens off to the side.

Memory belongs to a **repository**, not a directory: git worktrees of the same
project share what they know, so reviewing a branch in one and fixing it in
another are the same context. Submodules stay separate — a submodule is a
different codebase that happens to be checked out inside this one.

Memories are typed the way human memory is: **episodic** (what happened, when),
**semantic** (facts and preferences), **procedural** (how you work, rules learned from
failures).

## Status

Built in milestones. What is actually true today:

| | Milestone | State |
|---|---|---|
| M0 | Daemon, SQLite schema, CLI skeleton | ✅ done |
| M1 | Memory CRUD, supersede semantics, FTS5 search | ✅ done |
| M2 | MCP server (`remember` / `recall` / `forget` / `list`) | ✅ done |
| M3 | Passive capture: transcript watcher + hooks | ✅ done |
| M4 | LLM extraction pipeline (salience → typing → dedup) | ✅ done |
| M5 | Context injection on session start, and recall on every turn | ✅ done |
| M6 | Embeddings + hybrid search | ✅ done |
| M7 | Local dashboard | ✅ done |
| M8 | JSON-LD export/import, perf gates, cross-builds | ✅ done |
| M9 | Public release: install script, binaries | 🔧 in progress |

**The core loop works end to end.** The daemon follows your Claude Code and Codex transcripts, keeps
the ~1% that carries meaning, turns it into typed memories where a changed fact replaces
the old one instead of contradicting it — and hands the relevant ones back at the start of
every new session, before you type anything. Your agent can also reach the store directly
through the MCP tools.

What a fresh session sees:

```
## Noesis memory

What you already know about this user and project, carried over from earlier sessions:

- the user prefers pnpm over npm
- always run the linter before pushing; CI rejects unformatted code
- the deploy pipeline runs on GitHub Actions, never CircleCI

Recently:

- on Tuesday we debugged a flaky cache test for three hours
```

Nothing known about a project means nothing is injected — silence beats noise competing
with your own `CLAUDE.md`.

**Memory as an index, not only a summary.** Distillation is lossy on purpose, so
every memory keeps the byte range it came from and can hand back that stretch of
conversation on request — for the questions whose answer was in the detail that got
compressed away. It is read through the same parser as capture, so `<private>` spans
never come back out this way either.

**See and correct everything.** `noesis dashboard` opens a local page listing every
memory with where it came from, how a fact changed over time, and which transcripts are
being followed and how far. Edit a wording, hide a memory that is wrong, retry a failed
extraction. It is one file baked into the binary — no build step, no CDN, works offline.

A **Map** tab draws what it knows as a radial tree over subjects, so "what does it
think it knows about deploys" is a glance rather than a search. Clicking a branch takes
you to those memories — the map is navigation, not a picture. Drawn as plain SVG for
the same reason the rest of the page has no dependencies.

**Semantic recall with no provider at all.** If your setup has no embeddings API —
an Anthropic key, or a Claude subscription with no key — `noesis setup
--local-embeddings` downloads a small multilingual transformer (235 MB) that does the job on your machine.
It is a lookup and an average, not a neural network: no GPU, no model server, and
nothing leaves the machine.

**Recall by meaning, not only by word.** Ask "how do we ship code" and it finds "the
deploy pipeline runs on GitHub Actions" — no shared words. Keyword and vector results
are merged by rank rather than by blending scores, so a memory only keyword search can
find still places, and asking about something never discussed comes back empty instead
of handing over the least-unrelated rows.

Vectors are computed by whichever model you already connected, in the background. That
covers Ollama and LM Studio locally as well as the hosted providers, and it means there
is no second model for Noesis to download, version and keep in step. An Anthropic key
is the exception — there is no embeddings API — so recall stays keyword-only there, and
`noesis doctor` says so rather than leaving you to wonder.

Still missing before this is a finished product: export (M8).

**Tuned for code, and adjustable.** The default extraction prompt is written for a
developer working with a coding agent. If you use your agent for planning, writing or
research, point `NOESIS_EXTRACT_PROMPT` at your own instructions — measured on ordinary
conversation, the default keeps two memories where a neutral prompt keeps a hundred,
and every one of those transcripts had passed the filter whole.

**Distillation needs a model — any model.** Noesis finds one by itself: a key already in
your environment (Anthropic, Gemini, OpenAI, OpenRouter, Groq) or a model already running
on your machine (Ollama, LM Studio). If it finds nothing, `noesis setup` shows the
choices, and the cheapest is free:

```sh
noesis setup                        # shows what's available, finds local models
noesis setup --key <KEY>            # provider inferred from the key's shape
```

Costs are small — the filter throws away ~99% of a transcript before anything reaches a
model, so a heavy user runs about **$1–4 a month** depending on which one you pick. On a
Claude Pro/Max subscription with no API key, a [free Google key](https://aistudio.google.com/apikey)
takes two minutes and needs no card.

**Nothing is lost while you decide.** Capture runs from the first second with zero
configuration; the queue simply waits and drains once a model is connected.

**Memory from the first session, not the third.** Other memory tools start capturing
the day you install them, so the first conversation is as blank as it was before. Your
transcripts are already on this machine — Noesis offers to distil them at install time,
so a new session starts knowing your projects. It asks first, with the real numbers in
front of you, and never reads anything from before the install unless you say yes:

```sh
noesis history              # distil sessions from before the install
noesis history --forward    # or leave them alone; follow from here on
```

**Two ways to not remember something.** Wrap it and it never reaches a model, a job, or
the database — the span is dropped where transcripts are parsed, on your side, before
anything is sent anywhere:

```
my key is <private>s3cr3t</private>
```

And for a whole sensitive session, `noesis pause`. Bytes written while paused are
skipped rather than deferred: resuming does not go back for them.

**Fully local is a first-class option.** Point Noesis at Ollama and no conversation
content ever leaves your machine.

## Try it

```sh
curl -fsSL https://raw.githubusercontent.com/lexaisnotdead/Noesis/main/install.sh | sh
```

One static binary into `~/.local/bin`, then it registers itself and starts. No
Node, no Python, no Docker, no database to run — that is the whole reason this is
written in Rust, and it is the difference you will notice against every other
memory tool for agents.

Inside Claude Code you can instead use the plugin, which fetches the same binary
on first use:

```
/plugin marketplace add lexaisnotdead/Noesis
/plugin install noesis@noesis
```

In Codex, the same plugin:

```sh
codex plugin marketplace add lexaisnotdead/Noesis
codex plugin add noesis@noesis
```

then approve its hook once with `/hooks`.

Or build it yourself — requires Rust 1.92+:

```sh
git clone https://github.com/lexaisnotdead/Noesis.git
cd Noesis
cargo build --release
./target/release/noesis install     # registers with Claude Code and Codex, starts the daemon
```

Restart Claude Code or Codex and your agent gains four tools: `recall`, `remember`, `forget`,
`list`. In Codex, approve the hooks once with `/hooks`. Both agents share one memory: what
you settled in one is known in the other. Ask it to remember something, start a fresh session, and ask it to recall.

Memory is written from both sides. Extraction reads your transcripts with a model of
its own, and your agent is asked — once per portion of a session, through the Stop hook —
to save what it thinks mattered. The second route needs no key of its own and answered
more questions, on real sessions, than extraction did; it does spend your agent's own
tokens, and in Codex it means `remember` saves without a prompt (`forget` still asks).
To turn it off:

```sh
noesis setup --agent-writes false
```

The daemon also serves MCP over Streamable HTTP at `http://127.0.0.1:5757/mcp` for any
other MCP-capable client.

To undo: `claude mcp remove noesis`, remove `[mcp_servers.noesis]` from `~/.codex/config.toml`,
and delete `~/.noesis`.

### By hand

```sh
# store a fact
noesis remember "project budget is \$50K, deadline in March" \
  --subject "project budget" --project /path/to/project

# the fact changed — replace it instead of contradicting it
noesis remember "project budget is \$70K, deadline in May" --supersedes <id>

noesis search budget     # only the current fact comes back
noesis show <id>         # provenance + the full version chain
noesis list --all        # history included, superseded entries marked
noesis forget <id>       # hide it;  --hard drops the whole version chain
noesis status            # daemon state and counts
noesis doctor            # check everything, repair what can be repaired
noesis export -o memory.jsonld   # everything, every version — works with the daemon stopped
noesis import memory.jsonld      # back in; rows already present are skipped
noesis pause             # stop remembering;  noesis resume  starts again
```

Data lives in `~/.noesis/noesis.db` (override with `NOESIS_HOME`). The daemon binds
`127.0.0.1:5757` only (`NOESIS_PORT`), rejects non-localhost `Host` headers, and starts
itself on first use.

## Design budgets

Lightness is treated as a product requirement, not an optimization — this thing lives on
your machine next to your editor:

| | Budget | Now |
|---|---|---|
| Binary size | < 20 MB | 8.2 MB |
| Idle RAM | < 30 MB | 12.3 MB |
| Cold start | < 100 ms | 28 ms |
| Local recall (p95) | < 30 ms | 15 ms by keyword, 18 ms by meaning |
| MCP tool call (p95) | < 50 ms | 5.3 ms |

Idle means idle, including with local embeddings installed. The model runs in a
child process that starts on the first query and ends ten minutes after the last
one; while it lives it costs ~140 MB (~190 MB right after re-embedding a large
backlog), and when it ends the system takes all of it back. The daemon itself stays
at 11–14 MB throughout. How the model came down from a gigabyte, and why it had to
leave the daemon's process to give its memory back, is in `bench/README.md`.

Measured on 50,000 memories, which is roughly a heavy year of use, on an M-series
laptop. Recall is the slowest realistic query — two words against the full-text
index; a single word is 10.9 ms and pulling a project's context for injection is
1.9 ms. The MCP figure is a real round-trip over stdio, framing included, since
that is what the agent actually waits for.

Enforced in CI on every push: the size and idle-memory budgets, and a gate over the
query plans of the hot paths. The plan check is the one that earns its place — it
asks "does this sort the whole table to return one page", which has the same answer
on any machine, and a stopwatch cannot ask it reliably because at the fourteen
memories a fresh install has the sort is free. Rust, SQLite with FTS5 (and sqlite-vec from M6), no Neo4j, no
Pinecone, no Kafka, no Kubernetes. Every external dependency has to earn its place by
measurement.

## Contributing

Too early for feature PRs — the architecture is still moving. Issues describing how your
agent loses context, or what a memory layer would have to do for you to trust it, are
genuinely useful right now.

## License

[Apache-2.0](LICENSE).
