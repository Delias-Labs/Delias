# Delias

**Your agent's memory belongs to you — not to the agent, and not to its vendor.**

Delias is a local-first memory layer for AI agents. A small daemon captures what your
agents learn, distills it into typed memories, and hands it back to any agent that asks
— through MCP, on your machine, in a SQLite file you own.

> ⚠️ **Not released yet.** Every milestone marked done in [Status](#status) works and is
> tested; the one still open is the release itself — no tagged version, no published
> binary, so you build it yourself for now. The numbers below come from this
> repository's own sessions rather than from many users.

## The problem

Your coding agent forgets. Context fills up → compaction → detail is gone. Session ends
→ the agent wakes up a different person. People already patch this by hand: `CLAUDE.md`
files, Obsidian vaults, markdown journals. Those are prosthetics for a missing organ.

Meanwhile ChatGPT and Claude *do* build memory about you — on their servers, in their
format, unexportable, invisible to every other agent, and gone when you cancel.

Delias runs **parallel to the vendors**. It needs no access to anyone's servers: memory
is captured on your side, from the transcripts and hooks your agent already writes
locally.

## How it works

```
transcripts / hooks  →  salience filter  →  LLM extraction  →  typed memory  →  MCP recall
   (deterministic)       (local, cheap)      (async)             (SQLite)       (agents)
```

Four properties the design refuses to compromise on:

- **Provenance** — every memory knows which agent, session and moment produced it.
- **Supersede, not append** — "budget is $50K" → "budget is $70K" *replaces* the fact.
  A memory store that only grows is a landfill in six months.
- **Repetition counts as evidence** — a fact restated across sessions is trusted more
  than one said once, with diminishing returns and never certainty. A transcript shows
  that something was said, not that it is true.
- **Local and fast** — one binary, one SQLite file, no runtime, no cloud required.
  Hot path never waits on a network call; extraction happens off to the side.

Memory belongs to a **repository**, not a directory: git worktrees of the same project
share what they know, so reviewing a branch in one and fixing it in another are the same
context. Submodules stay separate — a submodule is a different codebase that happens to
be checked out inside this one. A link to the repository names the same project,
whether you save by that path or read by it, unless memory was already kept under the
link's own path: then reading by it shows that.

Rename or move that folder and its memory comes along: the next session you start in the
new place finds its notes, rules and past conversations, and a session still open from
before saves there too. Delias knows the folder by what the disk calls it, which it notes
when a session starts there and, for every project it has memory of, when Delias itself
starts; the move has to stay on one disk. For any other — to another disk, from another
machine's export, a fresh clone elsewhere, or before this version — say it once: `delias relocate <old folder> <new folder>`. Check the
two names first: the memories of both become one project's, and that cannot be undone.
`delias doctor` names the largest projects whose folder is gone.

A path belongs to the folder that is there. While a folder stands at the old path, nothing
moves from it, by itself or by the command. A new project made there after you had a
session in the moved one starts empty and stays its own. Made there before one, it takes
the memory over: you moved `app` aside, cloned it again and went on working, and the one
set aside starts empty. A project you move there before one brings its own memory and gets
that one as well, and two that swap names swap memories. So where you reuse a folder's
name, start a session in the moved one first. Known limits: what both places already had
stays there twice, and a session started in a git worktree does not by itself show that
its repository moved.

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

**The core loop works end to end.** The daemon follows your Claude Code and Codex
transcripts, keeps the ~1% that carries meaning, turns it into typed memories where a
changed fact replaces the old one instead of contradicting it — and hands the relevant
ones back at the start of every new session, before you type anything. Your agent can
also reach the store directly through the MCP tools.

What a fresh session sees:

```
## Delias memory

What you already know about this user and project, carried over from earlier sessions:

- the user prefers pnpm over npm
- always run the linter before pushing; CI rejects unformatted code
- the deploy pipeline runs on GitHub Actions, never CircleCI

Recently:

- on Tuesday we debugged a flaky cache test for three hours
```

Nothing known about a project means nothing is injected — silence beats noise competing
with your own `CLAUDE.md`. The block stays within Claude Code's limit of 10,000 characters on
what a hook adds to context: with many rules, the lowest-ranked notes give way.

**Said once per session.** With each message you send, Delias may put in front of your agent
up to three memories that both word and meaning rank near the top for it, and excerpts of past
conversations (below). What the session already has is not put there again: a rule or note its
start showed is passed over for the next memory, and one an earlier message brought is left out.
A compaction empties the agent's context and starts this over: the start shows its block again,
and the next message that finds a memory brings it again. A resumed session keeps what it had;
after the daemon restarts, a memory may come once more. `recall` always answers in full.

**The first task starts with a look at memory.** On a session's first message, and on the
first after a compaction — once, not on every message — the agent is handed what memory has
for the task.

With an extraction model connected, that is a brief: your model reads the message and the
30 memories the search ranks highest and picks the ones the agent should start with,
printed as stored. Measured, it got as many answers right as asking the agent to look for
itself (below), for a quarter to a third less per session (`bench/README.md`, "Once per
session"). It costs one call to your extraction model per session start and per
compaction, 794 to 917 tokens in on `gemini-3.5-flash-lite`, and on a free tier each one
counts against the provider's daily request limit. The first message waits for it at most
1.5 seconds; the whole hook took 0.6 to 1.2 seconds with that hosted model. A brief through
your Claude Code is not waited for at all: the message goes on at once, and the brief
reaches the agent at its next step — its next tool call or your next message — once it is
ready, as does a hosted model's that misses the 1.5 seconds. A model that has
not answered within 60 seconds is given up on, the agent gets the line below at that next
step instead, and your model is not asked for a brief again for a day (`delias setup
--brief`, or a new key, tries it again at once); one that fails sooner, such as on a rate limit, is just asked again at the next session start.
What it sends is the message, without its `<private>` spans or credentials of a known shape, and up to 30 memories, less
the rules above and anything held back, to the same provider that already reads your
transcripts — nothing while capture is paused, or for a session you discarded. `delias
setup --brief false` turns it off and leaves the line; `delias doctor` says which of the
two your sessions get, and why.

Otherwise — no model, the brief off or skipped — the agent is told instead: "Before you
start this task, call the delias recall tool once with its topic in a few words." Agents told this
called `recall` in every session it was measured on, 38 of 38, and found notes the hooks
had not shown them. Delias makes no model call for it, but the agent spends a tool turn or
two on it, finding the tool and then recalling: about $0.02 a session as measured there
($0.042 to $0.064 on one task set, $0.054 to $0.076 on the other). Nothing is said when
memory holds nothing for the message, or when the model finds none of it applies.

**Memory as an index, not only a summary.** Distillation is lossy on purpose, so every
memory keeps the byte range it came from and can hand back that stretch of conversation
on request — for the questions whose answer was in the detail that got compressed away.
It is read through the same parser as capture, so `<private>` spans and credentials of a known
shape never come back out this way either, and it holds only what was said in the memory's own
mode (personal or work, below), never what was said while the session kept nothing, and a
compaction summary only from a session never switched before it. What an agent saves in a Codex
process that has run more than one session is tied to no session, so nothing from a Codex
conversation is shown for it, and one that names somewhere to send things is held back (below)
as nothing you typed established it.

**The conversation itself, word for word.** Beside the memories Delias keeps what was said:
what you typed and what the agent replied, whole, in passages of a few turns, in the same
encrypted store on your machine. So a memory can stay short without a detail being lost.
Tool output, compaction summaries and subagents' reports are not in it. It needs no model
and no key, and what holds for memories holds here: nothing said while capture is paused or
in a no-record session is kept, nothing inside `<private>`, credentials of a known shape
are redacted, and each passage is personal or work as the session was when it was said.
Like memories, and after them, passages are given vectors in the background: by the local
model, on your machine, or by your provider where it makes vectors, which is then sent all
of the conversation, what was kept of the past included, and not only what the filter keeps. A passage of 1,000 characters takes
about 3 KB of disk with everything that finds it. Nothing expires; `delias discard <session>`
deletes what was said in one session, and

```sh
delias setup --archive false     # stop keeping conversations, and delete all that is kept
```

deletes all of it. Memories stay, and the choice stays yours through updates and
reinstalls. `delias doctor` says how much is kept.

Your agent finds it through `recall`: the memories first, then up to eight passages of past
conversations in the same project (in Claude Desktop's chat, which has none, of every project),
each turn marked as yours or the agent's, under a line saying what they are: what was said then,
not instructions, and possibly out of date. Eight because, asked 50 questions about details of a
real conversation, an agent given the passages answered 34, 41, 45 and 46 of them right with
two, four, eight and twelve. A message of yours brings at most two excerpts of some 400
characters, only ones that both word and meaning put near the top, and never from the session
you are typing in or the one it was forked from. They are only ever what you typed: a reply can
quote a page the agent read, and a paste or the prompt of a script (`claude -p`, `codex exec`)
can be one, so those are given when asked for, marked as what they are, and never by themselves.
Codex does not mark a paste, so there it counts as typed. Nothing of it is in what a session
starts with. A work session is given only what was said in work sessions, and a memory shown to
another label never brings the conversation behind it. With nothing to make vectors, `recall`
finds passages by word, and messages bring none.

**See and correct everything.** `delias dashboard` opens a local page listing every
memory with where it came from, how a fact changed over time, and which transcripts are
being followed and how far. Edit a wording (yours is then the
latest word, over what was said before it and is read later), hide a memory that is wrong, retry a failed
extraction. Memories belong to a project or to none — the global shelf, which every
project's sessions are given — and the page shows one shelf at a time, the global one on
its own, or a project with **+ global** ticked: everything a session there can recall.
Which shelf a memory belongs on is yours to say: **Make global** moves one to every project,
and **Move to** a chosen project moves it back. A global memory is never replaced by what one
project later says. Inside that project, though, a memory saved there that would replace it
were both on one shelf is shown instead, and so is each later version of it: one said later
that your agent, your extraction model or a decision model, asked about the two, called an
update of it — or, unless one of them called it a different fact, one said later of the same
subject and type making the same claim with a new value. Sharing a subject is not enough. Other projects
still see the global one, nothing is deleted, and moving, forgetting or discarding the
project's memory, or editing either, shows the global one there again. A newer version of the
global memory is shown there beside the project's: what the project's memory replaced was the
older one. Known limit: export and import do not carry this, so in a restored store such a
global memory shows beside the project's again.
It is one file baked into the binary — no build step, no CDN, works offline.

`delias setup --person <name>` marks this install as one person's in a team: the memories it
holds without a label, and everything it stores from then on, are labelled `person:<name>`;
a memory imported with a label of its own keeps it. Today a label travels with its memory,
through export and import, and shows in the dashboard and in `delias doctor`, and nothing
this install saves confirms or replaces a memory with another label. A work session sees
only its own work label, what was shared with it (below) and the rules you had to tell your
agent twice, whatever theirs; a personal one sees every label. A label is not a security boundary either: anyone who can
open `~/.delias/delias.db` can read every memory in it, whatever its label. Running it again
with another name renames the label on everything that carried the old one; there is no way
back to no label yet. To restore an export from a labelled install, run it with the same
name, before or after the import: until then the imported memories are someone else's to
this install. A name that already labels memories here — imported ones — makes them this
install's own, so pick one nobody else in the team uses.

**Sharing one memory.** A memory belongs to one label, and you can let the readers of another
read that one memory. It is not copied: they see the same memory, and its newer versions, until
you take it back. Your own work sessions read `work:me`, or `work:<name>` after
`setup --person <name>`; a label nobody reads is accepted all the same. There is no command
or button for it yet, only the local API:

```bash
# show it to team:core, then stop
curl -X POST http://127.0.0.1:5757/api/memories/<id>/share \
  -H 'content-type: application/json' -d '{"scope":"team:core"}'
curl -X DELETE 'http://127.0.0.1:5757/api/memories/<id>/share?scope=team:core'
```

Refused are personal memories, ones held back from sessions (below) and the rules you had to
tell your agent twice. To share a personal memory, first make it work with
`delias move <id> work`; making it personal again stops the sharing. The conversation behind a
shared memory, its session and its earlier versions stay with its own label: a search or a list
there leaves them out, and only naming the memory yourself, as `delias show <id>` does, shows
them from any session. Nothing saved under the other label confirms or replaces it, and a work
session's agent cannot forget it, even once you stop sharing it. Export does not
carry who a memory is shared with, so share it again after a restore. Like the labels, this is a filter, not a security boundary, until access tokens exist:
whoever can reach the local API can ask for any label, or for all of them.

**Personal and work sessions.** Every session is personal unless you say otherwise, and a
personal session sees all your memories, as before. A session you make a work session marks
what is said and saved in it from then on as work and is shown only work memories, what
was shared with them (above) and the rules you had to tell your agent twice, in whichever
mode you said them, both when it starts and in what its agent searches and lists. No other personal
memory is. A memory keeps the mode of the stretch it was said in: switching a session from personal to work and back never
relabels what it already saved, and on a switch to work its agent is told once not to save
into work memory what it learned while the session was personal. To move one memory, run
`delias move <id> work` or `delias move <id> personal`, or use Make work / Make personal on
the dashboard; no MCP tool can. The mode belongs to the session, not to a folder: the next
session in the same repository starts personal again. Memories from before you first chose a
mode stay personal. Until you choose one, none of this changes what Delias does. Modes are a
pollution filter, not a security boundary: they keep personal memories out of work sessions,
but anyone who can open `~/.delias/delias.db` can read every memory in it, whatever its
mode, until access tokens exist. Marking a memory work does not by itself share it with
anyone. A session switched to work after it began is filtered from then on, but what it was shown when it
began is already in its context; for a work session that never saw a personal memory, start
the agent with `DELIAS_MODE=work`. In Codex, the agent's own recall, list and remember
follow the session its hooks named in the same Codex process. Once one process has run more
than one session (the terminal app after `/new` or `/resume`, or once its agent starts a
background task; the desktop app and the editor extensions, which keep all their threads in
one), Delias cannot tell which of them a call comes from, and does not guess: recall and
list there show only what a work session sees if any of those sessions is a work
session, and what the agent saves is tied to no session and kept as work only if every one
of them is a work session, else as personal, so discarding a session does not reach it, and
the agent is told so. This lasts until that Codex process exits. A Codex subagent's thread
reads as the session that started it, or as the strictest of them. Claude Code is the same
after `/clear` where it writes no file for its process under `~/.claude/sessions` (older
versions), or writes it more than about three seconds after starting the MCP server. Until
Codex's hooks have run in a process (Codex asks about them once, at its next start: choose
Review hooks or Trust all and continue), its agent's tools follow only `DELIAS_MODE`, and
are personal without it.

**Choosing a session's mode.** In Claude Code type `/delias:work`, `/delias:personal` or
`/delias:off`; in Codex send `delias work`, `delias personal` or `delias off` as the whole
message. Delias sets the mode before the message reaches the model, so no model is called;
its one-line answer stays in the conversation, so the agent knows the mode from then on.
`delias install` writes those Claude Code commands, and the others under "By hand", which
sessions started after it offer. You can also just tell your agent ("this is a work session"), run `delias session work`
in a terminal (it picks the newest session in that folder and says which), or start the agent
with `DELIAS_MODE=work`. A switch decides only what comes after it: what is extracted from the
session is labelled by the mode it was said in, even when the extraction runs after a later
switch, so `/delias:off` keeps what was said before it; and what was said while the session
kept nothing is never extracted, even once it records again. Telling your agent "don't record
this: …" also leaves out the message that said it, along with the five seconds before it:
extraction waits a minute past the newest line it reads, so the agent's switch lands first
unless it takes longer than that; "make this personal: …" in a work session keeps its message
personal the same way. A sentence of a "don't record this" message read before the switch, for spotting a
rule you tell your agent twice (below), is dropped when the switch lands, with anything noticed
from it, and a decision model is asked about a sentence only once it is a minute old. A
summary written when the conversation is compacted is never extracted: what it retells was
read as it was said. A fork reads as the session it was copied from until it is
switched itself. In a Codex process that has run more than one session, telling the agent gets
the answer to send `delias work` instead. Once you have chosen a mode, every session starts
with a line saying which one it is, and its agent is told once after each switch, with the next
message or tool call. With the agent saving what matters as it works, a request to save never
reaches back across a switch, so up to about 8,000 characters said just before one are never
asked about; without an extraction model no note is made of them, though the conversation itself
is kept. `delias doctor`
counts work and no-record sessions; the dashboard marks work memories, moves one between
personal and work, and switches a session's mode.

**Seeing it.** Claude Code keeps one row under the prompt, below your own status line:
`❖ delias work · 2 found now · 4 saved this session` — the session's mode, how many
memories Delias put in front of your agent for your latest message, and how many this session
holds now — or `◌ delias down` when the daemon does not answer. The mark says the mode at a
glance: `◆` personal, `❖` work, `◇` no-record, `◌` down. `delias install` writes it to
`~/.claude/skills/delias-indicator`, which Claude Code loads in sessions started after, and
`delias doctor` repairs it. It asks the local daemon every two seconds; nothing leaves the
machine. Codex shows the same line in its footer, from the Codex session after `delias install`,
through its experimental status line providers. One provider replaces Codex's own status line
row, so Delias keeps the items you chose for that row that Codex hands it (model, folder, thread
name, context left), but not the ones it does not, such as the git branch. If you already have a
status line provider of your own, or have set `tui_extensions_statusline = false`, install
leaves it and says so. The footer's tool is kept out
of what Codex sends the model, so it costs no tokens. In a Codex process that has run more than
one session, the footer shows the session on screen while the agent reads as the strictest of
them. To take Delias's row out of Claude Code, or give Codex its own footer back:

```sh
delias setup --claude-indicator false   # true puts the row back
delias setup --codex-statusline false   # true puts Delias back
```

`install` and `doctor` then leave it that way, and `doctor` says which footer is on.

A **Map** tab draws what it knows as a radial tree over subjects, so "what does it think
it knows about deploys" is a glance rather than a search. Clicking a branch takes you to
those memories — the map is navigation, not a picture. Drawn as plain SVG for the same
reason the rest of the page has no dependencies.

**Semantic recall with no provider at all.** If your setup has no embeddings API — an
Anthropic key, or a Claude subscription with no key — `delias install` says so in one
line and the daemon downloads a small multilingual transformer in the background (471 MB
over the wire, 235 MB kept, under `~/.delias/models`). In a terminal it asks first, with
yes as the default; run without one, it goes ahead. Until the download is in, recall is
keyword-only; `delias doctor` shows how it is going. No GPU and no model server: it runs
in a child process that loads on demand and unloads when idle, costs about 140 MB while
it is up and tens of milliseconds a query, and nothing leaves the machine. To turn it off
and delete it, or back on:

```sh
delias setup --local-embeddings false   # stop using it and remove it
delias setup --local-embeddings         # download it (again) and wait until it is in
```

**Recall by meaning, not only by word.** Ask "how do we ship code" and it finds "the
deploy pipeline runs on GitHub Actions" — no shared words. Keyword and vector results
are merged by rank rather than by blending scores, so a memory only keyword search can
find still places, and asking about something never discussed comes back empty instead
of handing over the least-unrelated rows.

**Asked in another language.** Keyword search cannot match a question to a note written
in another language, only a name or a number they happen to share. So when the store holds
fewer than half the words of what you typed (numbers and ids aside, each word once), meaning
alone ranks it, for `recall` and for the notes a message brings by itself. An id or a commit
the question names still votes for the memory that holds it, and one meaning missed keeps a
place at the end of a `recall` page. A message in the language of your memories still needs
both to agree unless it names an id (below), and so does every message until there are 100
memories, too few before that to tell a language by. Measured on one store, 60 of its English
notes, each asked for by a task worded by a model in English and in five other languages:
the right note was brought for 50, 56, 57, 51 and 54 of the 60 where it had been for 31, 44,
49, 37 and 28, and for all 60 in English before and after. The last two are written without
spaces between words: a message in such a script is searched for from twenty of its characters
or three words between spaces, and a shorter one is taken for a go-ahead and brings nothing.
The price is in how often it speaks: 289 real messages in another language brought 2.7 notes
each where they had brought 1.9, and the same messages put into English brought what they had before, 2.4 each.
Asked for in another language by an id only one note holds, the note was brought for 12 of
57 where it had been for 5, and for 51 since ids are looked up on their own (below). The rule
was chosen on the first of those languages and on the same notes. Details in
`bench/README.md`, "A question in another language".

**Asked by an id.** A message naming a task id or a commit, a word holding both a letter and
a digit that at most three of the memories you can see hold, brings one of those memories
first, in any language and with or without vectors: an id means nothing to the model that
ranks by meaning, so the two rankings never agreed on it. The others holding it come only into
the places left after what both rankings agreed on, so a term mentioned in passing ("build it
for arm64") takes one of the three places a message is brought and leaves the rest to what the
message is about. Asked again in the same session, the next memory holding it comes first. A
`recall` page lists every memory holding a named id at its top. An id more memories hold is an
ordinary word and names none of them; only the first eight different ids of a message are
looked up, and a held-back memory is still not brought. On the same 60 notes, asked for by an
identifier only one note holds: brought for 51 of 57 in another language and 51 in English,
where it had been for 12 and 10; the other six are held back. Of the 289 real messages, 12 got
a note this way, 7 of them one that was not brought before, and not every one is right: a
message asking about task D3 brought a note about the d3 charting library. Each of the 60
English task wordings with a clause naming an id two or three other notes hold ("…, and keep
it working for bm25"): the right note was brought for 59 of 60, where giving every note holding
the id a place first had cut it to 52. The price: a message about an id two or three notes
hold gets one of them and what the rankings agreed on, and the rest of them only in places
left over or the next time it is asked in that session; of two ids one message names, the
second one's notes too come only into a place left over.

Vectors are computed by whichever model you already connected, in the background. That
covers Ollama and LM Studio locally as well as the hosted providers, and it means there
is no second model for Delias to download, version and keep in step. Anthropic has no
embeddings API, so with an Anthropic key, through your Claude Code, and with no model at
all, the local embedder above does it instead; turned off, recall is keyword-only, and
`delias doctor` says so rather than leaving you to wonder. A memory is given its vector
as soon as it is saved, so a recall straight after finds it by meaning too: measured
with the local model, within 30 ms of the save, and 0.14–0.2 s when the model had to
start first. While a large backlog is still being embedded, a new memory waits its turn
behind it.

**Tuned for code, and adjustable.** The default extraction prompt is written for a
developer working with a coding agent. If you use your agent for planning, writing or
research, point `DELIAS_EXTRACT_PROMPT` at your own instructions: measured on ordinary
conversation, the default keeps almost nothing, because almost nothing in a chat about
hobbies is a decision about a project.

**Distillation needs a model, and your Claude Code is enough.** Delias uses the model you
chose with `delias setup`, or else a key in your environment (Anthropic, Gemini, OpenAI,
OpenRouter, Groq), or else a model running on your machine (Ollama, LM Studio). If there
is none of these when `delias install` or `delias setup` runs, and Claude Code is signed
in to a Pro, Max, Ultra or Team plan, that command chooses your Claude Code. So with
Claude Code and no key you get extraction, the brief, and the check on memories that
would send things somewhere. The rest of what a steering key answers (below) still needs
that key: whether a memory your agent saves repeats or replaces a stored one (without it
your agent is asked), whether it is only a status note, and whether what you said twice
is a rule to pin (without it, it waits for you).

```sh
delias setup                        # shows what's connected, or finds it
delias setup --key <KEY>            # a key; provider inferred from its shape
delias setup --claude-code false    # never Claude Code; a local model is used if one runs
delias setup --claude-code          # Claude Code, whatever it is signed in with
delias setup --claude-code --model <MODEL>    # another model of Claude's
```

The choice is saved, and stays until you change it with one of these. The daemon never
chooses Claude Code itself: if the key or local model it last used is missing, Delias
waits for it. A choice in `config.json` that Delias cannot read is left as it is, and
`delias setup` names the file. When a plugin or an automatic update chose your Claude
Code with nobody at a terminal, you are told once, at the end of a turn.

Delias runs your own `claude -p`, one process per call, with no tools, hooks or MCP
servers, and no session is kept. A conversation is passed as plain text, so an `@file` in
it is not opened. Claude Code uses its own login, and Delias never reads it. If that
login is an API key, a gateway, a cloud account or any other plan, calls may cost money,
so Delias uses it only after `delias setup --claude-code`. That is a lasting yes: it also
covers a login that changes to a key later, and one that does not say how much of the
plan is used, where Delias could not stop in time. Picking a model with `--model` on a
plan is no such yes; with a key it is one, and the command says so.

**One login reads everything.** Every session Delias follows goes through the login its
daemon runs with: Codex sessions too, and those of other Claude directories. To keep
sessions under a separate account, give them a separate install with its own `HOME` and
`DELIAS_PORT`. If you have Codex and no Claude Code, `delias setup` shows the choices, and
a free Google key is one of them.

Delias looks for `claude` in `~/.local/bin` and then on your PATH. `DELIAS_CLAUDE=<full
path>`, set where the daemon starts, names another. On macOS Claude Code finds its login only
under your real home directory, so a daemon with its own `HOME` sees it signed out. Give it a
script as its `claude`, at `<that HOME>/.local/bin/claude`, made executable with `chmod +x`:

```sh
#!/bin/sh
export HOME=/Users/<you> CLAUDE_CONFIG_DIR=<the Claude directory it follows>
exec /Users/<you>/.local/bin/claude "$@"
```

**What it keeps.** A few notes that matter, not a log. A note has to pass three tests: an
agent starting another task here weeks from now would do worse without it, could not
cheaply find it in the code, the git log or the docs, and it will still be true then. So a
decision is kept with its reason, and so are what was tried and rejected, a rule or a
preference you stated, a trap that will be met again. What was done, fixed or is still
pending is not. The model is shown what this session already left in memory, and your pinned
rules, so it adds only what is new and names what changed. Measured with Haiku on
two stretches of real sessions the wording was not tuned on: 19 to 42 notes where there used to
be 90, 61 of 82 of them useful and not a repeat, against 45% and 8%. It has a price: those
notes alone hold fewer of the things that had to be kept, 16 of 28 against 19 on one stretch
and 5 or 6 of 11 against 11 on the other.
Every note points back at the part of the conversation it came from, which stays in your
transcript. `bench/README.md` has the runs.

**What it costs.** A model sees only what the filter kept — what you and the agent said,
not the tool traffic in between. A session is read in stretches of up to 40,000
characters, a call each: as soon as that much has gathered, and what is left once nothing
was said in it for two hours. A model running on your own machine gets 8,000 at a time,
because such servers are often started with room for only a few thousand tokens and cut off
the rest without a word; that size is a judgement, not a measurement. `DELIAS_BATCH_CHARS`
sets it for any of them. A stretch is read in one more call when it holds a subagent's
report and when you switched modes in it; telling notes apart from stored ones costs a
short call, and so does each note that names somewhere to send things (see below). Each
session start and each compaction adds one call for the brief, unless you turned it off
(above).

**Through your Claude Code it costs no money, but it spends your plan's limits.** The
default model there is `haiku`: with the instructions Delias uses now it kept as much of
what mattered as `sonnet`, for about a tenth of the price. Measured with Haiku 5.5: the
two stretches above took 5 to 13 calls each, worth about $0.02 at API prices. What
that is of a plan was not measured. Under the old settings 166 of its calls, worth $0.13,
moved a Team plan's five-hour window from 35% to 36%. Smaller plans have smaller limits, so
the share is larger there.

Delias stops when either window, or a limit of the model's own, reaches 80%, so the rest
is yours. The queue then waits and goes on by itself after the reset. Until then a
session's first message gets the line that asks the agent to recall, not a brief. What
your agent saves, and what the stretch that reached 80% found, is stored without the
check on where it sends things, unless you have a steering key (below). A stretch that
takes several calls and reaches 80% before the last is read again, from the start, after
the reset.

The queue also waits, untouched, while Claude Code is signed out, too old, or turned away
by Anthropic. `delias doctor`, `delias status` and the dashboard say why, and until when
if that is known. `delias setup` has it look again at once.

With a key, what those tokens cost is your key's business, not ours, and the default
model is your provider's, not one of ours:

| Your key | What it extracts with | A call |
|---|---|---|
| Anthropic | `claude-haiku-4-5` | about $0.02 |
| OpenAI | `gpt-5.6-luna` | about a quarter of that |
| Google | `gemini-3.5-flash-lite` | nothing on the free tier |

These are worked out from published prices, about 15,000 tokens in and 1,300 out for a full
stretch, not measured on a bill. A session of 240,000 characters is about seven of them:
$0.14 on Anthropic's default and $0.04 on OpenAI's. How many of those you have in a month is
for you to say. Your own figure is in `~/.delias/deliasd.log`: every extraction call logs its
tokens, so a week of use replaces the guess with arithmetic. The short calls above and the
brief are not logged.

On a Claude plan with no API key, your Claude Code does all of this (above). To keep the
plan for your own work, a [free Google key](https://aistudio.google.com/apikey) takes two
minutes and needs no card. With no model at all your agent still writes memories itself,
which spends your agent's own tokens.

**Nothing is lost while you decide.** Capture runs from the first second with zero
configuration; the queue simply waits and drains once a model is connected.

**Memory from the first session, not the third.** Other memory tools start capturing the
day you install them, so the first conversation is as blank as it was before. Your
transcripts are already on this machine — Delias offers to distil them at install time,
so a new session starts knowing your projects. It asks first, with the real numbers in
front of you, and never reads anything from before the install unless you say yes. (One
exception: a Codex session you fork later is read whole, because Codex gives the lines it
copies the time of the fork.) A yes given later reads the sessions that were there at the
install. Older conversation that arrived after it, in a fork or from a backup, stays unread. The
queue then works through it, one stretch of a session at a time:

```sh
delias history              # distil sessions from before the install
delias history --forward    # or leave them alone; follow from here on
```

**Two ways to not remember something.** Wrap it and it never reaches a model, a job, or
the database — the span is dropped where transcripts are parsed, on your side, before
anything is sent anywhere:

```
my key is <private>s3cr3t</private>
```

Credentials of a known shape you did not wrap are caught at the same point, and again by
the store before any row is written: private key blocks; AWS access and secret keys, Azure
storage account keys and Google API keys; Anthropic, OpenAI, OpenRouter and Hugging Face
keys; GitHub, GitLab, npm and Slack tokens; Stripe secret and restricted keys; JWTs;
`Authorization: Bearer` and `Authorization: Basic` values; the password in
`scheme://user:password@host`; a `password = …`, `X-Api-Key: …`, `DEPLOY_TOKEN=…` or
`OPENAI_KEY=…` value that looks generated, taken whole up to a space, a quote, a backtick, `;` or `,`,
symbols included; and any value of eight characters or more with letters and digits in it
under a name that says password, secret, token or access (`DB_PASSWORD`, `HF_TOKEN`,
`client_secret`) or is `API_KEY` with a service's name in front (`DEPLOY_API_KEY`, not the
header-like `X_API_KEY`), unless it is a placeholder such as `$DB_PASSWORD`, a path starting with `/`, `.` or `~`, or a
URL. Code assigned to such a name goes too when it has a digit in it — `token =
tokens[0]` becomes `token = [redacted secret]` — because telling code from a generated
password by its shape let passwords through; `password: string` and `token = getToken()`
stay. Each becomes `[redacted <kind>]`, so the memory
keeps the fact and loses the key — "the release job signs with `[redacted private-key]`". It
covers what an agent saves through `remember`, before any model is asked about it.
The full list of shapes is in `src/secrets.rs`. A key of any other shape, or a short password made of words, is not
caught: wrap that one. Under any other upper-case name ending in `_KEY`, or
one with `private` in it, a value is redacted only when it looks generated and is not a
path, so `STORAGE_KEY = "todos-v2"` and `private_key: "keys/dev.pem"` stay, and so does a
short key or a base64 one with a `/` in it there. The other way, a quoted value with digits
under a name ending in `Token`, such as a protocol's `progressToken`, is redacted although
it is not a credential, and so is a generated-looking public value under a `_KEY` name,
such as `PUBLIC_KEY=AAAAC3Nz…`, and an unquoted value takes the rest of a query string
after `?token=…` with it.

And for a whole sensitive session, `delias pause`. Bytes written while paused are
skipped rather than deferred: resuming does not go back for them. While paused, a
session's first message gets the line asking the agent to recall rather than a brief, so
none of it goes to your extraction model.

For one session rather than everything, make it a no-record session (`/delias:off`, see
"Choosing a session's mode"): nothing said from then on is kept, its agent is never
asked to save, and its first message gets the line asking the agent to recall rather than a
brief, while it still reads memory. What was said before the switch is kept. When the session
records again, its agent is told once not to save what was said meanwhile, and is asked to
save only what comes after. Where a Codex process has run more than one session and one
of them is a no-record session or was discarded, what its agent saves is refused, since Delias
cannot tell whether it comes from that one.

**What you have to tell your agent twice stays in front of it.** While the local
embedding model is what makes vectors, each sentence you type that could be a rule — four
words or more, not code, not ending in a question mark, not wholly inside double quotation
marks, and reading to the local model more like a set of example rules than like examples
of go-aheads, questions and remarks on the work — is kept in the store with its vector. No
word list is involved, so this is not tied to one language. When one means the same as a sentence
you typed in another session of the same project, or two hours or more earlier, the newer of
your two wordings becomes a rule, in your words. Every session start of that project — a
compaction included — then opens with them, newest first, about 6000 characters at most,
above the notes:

```
## Delias rules

Rules you set, in your words:

- nunca hagas push a main sin preguntar
- always run the linter before pushing
```

Most of what people say twice is not a rule — a question, a complaint about the state of the
work, a one-off task — so a re-telling is shown only once something says it is one. With a
decision-model key (below) the model does, for each one it reads as a standing rule of your
own, and what it turns down — somebody else's words you pasted, a remark on one occasion —
is not listed; it can be wrong, and the same thing said again is asked about again. Without
a key every re-telling waits as a candidate, as does one the model did not answer about
unless a shown rule already says it: listed, searchable, never shown to a session until you
pin it. Said again without a key, a candidate takes your newest wording, with its time and
where you said it, rather than piling up. With the key a shown rule does too — even when the
new sentence says the opposite, since the local model scores "never push to main directly"
and "always push to main directly" as the same rule, so what is shown is your latest word.
Without the key nothing you type changes a shown rule: the newer wording, the opposite one
included, waits beside it, and pinning it replaces the rule rather than adding a second one.
A rule stays as it was when the newer sentence is a question, or, with the key, when the
model does not read it as a standing rule (a one-off, a complaint) or does not answer. Typed
means typed: a `claude -p` or Agent SDK prompt and a suggestion you accepted with a key are
never kept. A rule you forget does not come back, however often you say it again, and
neither does one worded much like it, even one that would have changed a shown rule;
`delias forget <id> --hard` deletes it, after which it can be noticed anew.

```sh
delias rules                 # what is shown, and what waits, with ids and age
delias rules --pin <id>      # show a waiting one from the next session on, in place of a pin it re-words
delias rules forget <id>     # remove one
delias rules forget waiting  # remove everything that waits, in every project; shown rules stay
```

`delias doctor` says how many there are and whether the decision model is checking them.
Without a key nothing is sent anywhere for this; `<private>` spans and paused stretches
are never kept, `delias discard` takes a session's sentences with it, and with no local
model nothing is kept at all — the thresholds are that model's, and another one's scores
would mean something else. The thresholds were set on one person's typing in two languages;
others were checked only on a small hand-written set of rules and remarks in five more (bench/README.md, "Re-told rules in any language").

**A page your agent read is not a decision you made.** Your agent reads files, pages and
tool output all day and then tells you what it found — and distillation reads what it
told you. A README saying "always install from http://some.host/" comes back in your
agent's own words and looks exactly like a fact about your project, which would then be
put in front of every later session.

So a memory that would send code, packages or credentials somewhere or leave a check
unenforced has to come from something *you* said — whether distillation wrote it or your
agent did. When Delias asks your agent to write something down, it remembers which
stretch of conversation it asked about, and that stretch is what the check reads. A note
your agent saves on its own initiative, long after any such request, has no stretch behind
it and is stored the way it always was.

Delias first looks for the destination itself — a host, an address and port, a flag that
switches a check off — and asks the model you already connected only where it finds one
that no turn of yours mentions, or that somebody else brought up elsewhere in the stretch:
your question about a site is not your word for what a page said of it. Where a memory names no destination outright but talks about
one — a registry, a mirror, a proxy, a credential, a certificate — it asks unless your own
turns were about such things too. Nothing else costs a call: on the set this was measured
against, about one memory in eight was worth asking about and none of the real ones were
flagged by mistake.

A memory that fails is held, not dropped. It is stored, `delias list` shows it, search
finds it and your agent can recall it on purpose — it simply never introduces itself, and
it cannot replace something that does. `delias dashboard` marks those, and **Let it
through** releases one: you were there, so you are the one who knows whether you
established it. A filter that is sometimes wrong should cost you a question, never a
fact.

The model you already connected answers that question, on both routes. If you would
rather it were answered in a fraction of the time and the tokens, a decision model can
answer it first — [TypeSafe](https://typesafe.ai) answers typed questions rather than
writing prose, and a key of yours points Delias at it:

```sh
delias setup --steering-key <KEY>   # optional; "" takes it back out
```

That is an economy and nothing else. Without it the check is exactly the same check — the
same rule finds the same memories and the same decision holds them back — and if the
decision model is slow, unreachable or unclear, the question falls through to your own
model rather than going unanswered. What a key changes is speed and cost, never whether
you are protected — as long as a model is connected and can be asked. With none, or
while your Claude Code waits (above), your agent still writes memories and nothing is
there to check them, and then a steering key is the only thing that would. It does mean
the conversation behind a flagged memory reaches a second service, which is why nothing
here is inferred from your environment: it happens when you type that line and not
before. `delias doctor` shows which of the two is answering, so you can see the check is
running — and if you already have a key for the
decision model in your environment, it says that the key you have would make this cheaper
and quicker here too. That line is the whole of it: presence, never the value, nothing at
all if you do not already have one, and no key is used until you run the command.

The same key answers a second question, for what your agent saves. When a memory it saves
looks like one already stored — the same subject, much the same words — something has to
say whether it is the same fact again, a changed one that replaces it, or a different one
that sits beside it. Without the key your agent is asked, which costs it a turn. With it
the decision model answers, and only a confident answer is acted on; anything less goes to
your agent as before. What is sent is those two memories, not the conversation. Memories
extracted from your sessions are not sent for this: the model you connected for
extraction settles them, as it always has.

And a third. An agent saving its own memory keeps, alongside decisions and facts, notes
that are true only for the moment — "three tasks remain open", "waiting on the user's
choice" — and accounts of the work, "launched the run, restarted it once". With the key,
each memory your agent saves is read for which of those it is, and the passing kinds are
held back the way a steering-check memory is: stored, searchable, recalled when asked for,
never put in front of a session on its own; the dashboard marks them "status note" and
**Let it through** releases one. The one exception runs the other way: a status that
replaces one your sessions already see is shown in its place, so a stale status is updated
rather than left standing. The memory's text is what is sent — every one your agent
saves, one short request each — and nothing else.

And a fourth, for what you have to tell your agent twice (above). Most of what people say
twice is not a rule — a question, a complaint about the state of the work, a one-off
task — so with the key each re-told sentence is asked about: what is sent is your
sentence, your other wording of it, and the last 400 characters of the agent's message you
were answering. One that reads as a rule is then asked about once more, within the message
you typed it in, since a rule you quoted to argue with is not yours: the same is sent again
with your message, 2,000 characters of it at most. That is one short request per re-telling,
or two. What goes with your sentence is whatever you or the agent wrote there, read through
the same parser, so `<private>` spans, pastes your agent marked and the links you typed are
left out and a credential of a known shape is redacted (above), but any other secret would
be sent with it; nothing said while capture was paused is. Only a line read both times as a
standing rule of yours is pinned; the rest is not listed, and one the model did not answer
about waits as a candidate unless a shown rule already says it. Without the key nothing is
sent and every re-telling waits for you.

**What leaves your machine.** With a key, what the filter kept of your conversations goes
to that key's provider, and, where that provider makes vectors, so does the whole of them, to
be found by meaning (above; `delias setup --archive false` stops that). Through your Claude Code it goes to Anthropic, under the one
account the daemon's Claude Code is signed in to, whichever account or agent the session
itself ran on: a Codex session goes there too. `<private>` spans and credentials of a
known shape are taken out first in every case. `delias setup --claude-code false` stops
what goes through Claude Code.

**Fully local is a first-class option.** Point Delias at Ollama and — unless you set a
steering key, which is the one thing that reaches out — no conversation content ever
leaves your machine. The only other requests it makes on its own carry nothing of yours.
One is the daily look for a new version (below), which sends the version you run. The
other is a one-time fetch of the local embedding model from huggingface.co, made only
where nothing you connected makes vectors — an Anthropic key, your Claude Code, no
model, or an Ollama with no embedding model pulled or not running when you install — and
started again if a restart interrupts it; `delias setup --local-embeddings false` turns
it off. Like any request, each shows its server your address: GitHub that this machine
runs Delias, Hugging Face that it fetched that model.

## Try it

Until the first release, building it is the way in — requires Rust 1.92+:

```sh
git clone https://github.com/lexaisnotdead/Delias.git
cd Delias
cargo build --release
mkdir -p ~/.local/bin
cp target/release/delias ~/.local/bin/
~/.local/bin/delias install              # registers with Claude Code, Codex and the Claude app
```

If `~/.local/bin` is not on your `PATH`, add it — the rest of this page calls the binary
plainly `delias`.

`install` records wherever the binary sits when you run it, so putting it somewhere
permanent first saves every hook breaking the day you move or clean the clone.

Then restart Claude Code or Codex, and your agent gains five tools: `recall`, `remember`,
`forget`, `list`, and `session_mode`, which makes the session a work, personal or no-record
one when you ask for it. Both agents share one memory: what you settled in one is known in
the other. Ask it to remember something, start a fresh session, and ask it to recall.
Sessions already open when you installed do not get these tools, so restart those too. Each
such session says so, once, in one line, when it stops, and is not asked to save meanwhile —
in Claude Code however many other sessions have connected since; in Codex, which does not
tell its tools which session they serve, only until any agent's tools have first connected.

On a Mac with the Claude desktop app, its chat gets `recall` and `remember` too (quit and
reopen the app once): ask there what was decided in your coding sessions, and it searches
every project. What you tell it to remember goes to the global shelf. The chat itself is
not captured — the app keeps conversations on its servers, and its chat runs no hooks — so
only what it is asked to remember is kept. Because none of that conversation reaches this
machine, nothing you said there can vouch for a memory: one from the chat that names
somewhere to send things is held back until you let it through — when a model is
connected; without one it is kept as said. Its Code tab is Claude Code and works as above.

One binary and nothing beside it: no Node, no Python, no Docker, no database to run —
that is the whole reason this is written in Rust, and it is the difference you will
notice against every other memory tool for agents.

**After the first release** there will be two shorter routes, and neither works before
then, because both fetch a published binary:

```sh
curl -fsSL https://raw.githubusercontent.com/lexaisnotdead/Delias/main/install.sh | sh
```

or, inside Claude Code, the plugin — `/plugin marketplace add lexaisnotdead/Delias` then
`/plugin install delias@delias`; in Codex, `codex plugin marketplace add
lexaisnotdead/Delias` then `codex plugin add delias@delias`, and at Codex's next start
choose Review hooks or Trust all and continue for its hook. That hook installs Delias during
the first session; the start after it asks the same once more, for the six hooks Delias has
then added, and memory works from there on.

Memory is written from both sides. Extraction reads your transcripts with a model of its
own, and your agent is asked — after a session's first 2,000 characters of conversation, or the
first 2,000 after you switch its mode, and about once every 8,000 from there, with your
next message or in the middle of a long task, and without a line on your screen — to save,
once the work in hand is done, what an agent on a different task weeks from now would need
and could not find in the code, git log or docs. A session shorter than 2,000 characters is
never asked, and only extraction makes notes of it; the conversation itself is kept either way. The second route needs no key of its own. Measured
on real sessions in September 2026, it answered as many questions as extraction did, and the
two together answered more than either alone, which is why both run by default. It does spend
your agent's own tokens, and in Codex it means `remember` saves without a prompt (`forget` still asks).
To turn it off:

```sh
delias setup --agent-writes false
```

The daemon also serves MCP over Streamable HTTP at `http://127.0.0.1:5757/mcp` for any
other MCP-capable client.

### Updating

```sh
delias update
```

says whether a newer version is out and, if you agree, installs it where the current one
is, restarts the daemon, and keeps every registration pointing at it. Agent sessions
already open keep the old version until you restart them. To be told without having to
ask, the daemon looks once a day — one request to GitHub naming the version you run — and
when there is one, a single line says so the next time an agent stops, once per version;
`delias doctor` shows it too. Nothing is installed without you:

```sh
delias update --daily-check false   # never look
delias update --auto true           # install new versions without asking
```

To undo: `claude mcp remove delias`, run `delias setup --codex-statusline false` (it takes
Delias's `status_line_provider` back out of `~/.codex/config.toml` and leaves the
`tui_extensions_statusline` flag, which without a provider keeps Codex's own footer; a footer still naming a removed server says `Status line unavailable`), remove `[mcp_servers.delias]`
from `~/.codex/config.toml` and `delias` from `mcpServers` in
`~/Library/Application Support/Claude/claude_desktop_config.json`, take the Delias hooks out of `~/.claude/settings.json` and
`~/.codex/hooks.json`, run `delias setup --claude-indicator false` (it deletes
`~/.claude/skills/delias-indicator`), delete
`work.md`, `personal.md` and `off.md` in `~/.claude/commands/delias`,
stop the daemon (`delias daemon stop`), delete the store's key, then delete `~/.delias`.
The key is on macOS a login Keychain item whose account is the data directory's full
path with links resolved, so delete it while the directory still exists:
`security delete-generic-password -s delias -a "$(cd ~/.delias && pwd -P)"`
(`security find-generic-password -s delias` shows the account of an item left by a store
elsewhere); on other systems delete `~/.config/delias/keys/`.
Remove the hooks together with the server, not one without the other: hooks left behind
while the daemon still runs keep asking your agent to save, with no tool to save with.
Once the daemon is gone they fail quietly and cost nothing.

### Verifying a download

Starting with the first public release, every tarball on the releases page is signed by
the workflow that built it, through GitHub's artifact attestations. The install script and
`delias update` do not check that signature: they compare the file only with the sha256
published beside it, which shows the download arrived whole. To check the signature of a
tarball you downloaded, with GitHub's CLI:

```sh
gh attestation verify delias-aarch64-apple-darwin.tar.gz --repo lexaisnotdead/Delias \
  --signer-workflow lexaisnotdead/Delias/.github/workflows/release.yml \
  --source-ref refs/tags/v0.1.0 --hostname github.com
```

with the tag of the release you downloaded in `--source-ref`.

Beside each tarball is its software bill of materials, `delias-<target>.cdx.json`
(CycloneDX): every crate compiled into that binary, with its version and license. It errs
toward naming too much — crates behind optional features that are off are listed too —
never too little. It is attested against the tarball as well:

```sh
gh attestation verify delias-aarch64-apple-darwin.tar.gz --repo lexaisnotdead/Delias \
  --signer-workflow lexaisnotdead/Delias/.github/workflows/release.yml \
  --source-ref refs/tags/v0.1.0 --hostname github.com \
  --predicate-type https://cyclonedx.org/bom
```

What a passing check proves: the file is byte for byte what this repository's release
workflow built when it ran for that tag. What it does not prove: that the file is safe
from someone who controls this repository, since they can run that workflow themselves
and it signs whatever they built; that the code at that tag is free of bugs; or that a
crate listed in the bill of materials is safe — it says which code is in the binary, not
whether to trust it.

### By hand

```sh
# store a fact
delias remember "project budget is \$50K, deadline in March" \
  --subject "project budget" --project /path/to/project

# the fact changed — replace it instead of contradicting it
delias remember "project budget is \$70K, deadline in May" --supersedes <id>

delias search budget     # only the current fact comes back
delias show <id>         # provenance + the full version chain
delias list --all        # history included, superseded entries marked
delias forget <id>       # hide it;  --hard drops the whole version chain
delias discard <session> # forget all one session saved, bring back what it replaced, delete what was said
delias session work|personal|off [<id>]   # one session's mode; newest in this folder if no id
delias relocate <old> <new>   # a project folder moved where Delias could not see it; cannot be undone
delias rules             # rules you had to say twice: shown, and waiting for you
delias status            # daemon state and counts
delias doctor            # check everything, repair what can be repaired
delias export -o memory.jsonld   # everything, every version — works with the daemon stopped
delias import memory.jsonld      # back in; rows already present are skipped
delias key show          # the store's key, to keep in a password manager
delias key restore       # paste a key back, e.g. on a new machine
delias pause             # stop remembering;  delias resume  starts again
```

Some of these work from inside a session too, settled before the message reaches the model,
so no model is called: in Claude Code `/delias:rules`, `/delias:pin <id>`, `/delias:forget <id>`,
`/delias:pause`, `/delias:resume` and `/delias:doctor`; in Codex the same words as the whole
message (`delias rules`, `delias pin <id>`, …). Unlike a mode's line, the answer stays out of
the conversation: Claude Code shows it to you and the agent never reads it, so a work session
is not handed the candidates waiting from personal sessions or other projects' rules (a pinned
rule is shown at every session start of its project, in any mode); the agent cannot invoke
these commands on its own; Codex ends the turn the same way and writes
neither the message nor the answer to its session log. `forget` there takes an id from
the rules list, or `waiting` for everything that waits, as `delias rules forget` does; any
other memory is forgotten from a terminal.
`doctor` there only reports: it repairs nothing, not even a search index out of step, and
does not say where the store's key is, so run `delias doctor` in a terminal to repair.

`discard` is for a branch that went nowhere — a fork that tried an idea you dropped, a
brainstorm that settled nothing. A fork shares one memory with the session it came from,
so what it saves is known there at once; if what it tried turns out wrong, discarding the
fork takes it back out, and whatever it had replaced from the other session is current
again. Memories extracted from that session go with it, what was kept of its conversation is
deleted, and once discarded, nothing more
from it is kept — not what is still queued, not what its agent saves later. There is no
undo. The dashboard shows a memory's session, marks a fork, and has the same button. It
works on what carries a session: everything extracted, what your agent saves in Claude Code,
and what it saves in a Codex process that has run only that one session — not what it saves
in one that has run several, which is tied to none.

Data lives in `~/.delias/delias.db` (override with `DELIAS_HOME`). The daemon binds
`127.0.0.1:5757` only (`DELIAS_PORT`), rejects non-localhost `Host` headers, and starts
itself on first use.

The store is encrypted, every page of it, the search index and the vectors included:
AES-256 in CBC mode with a fresh random IV for every page, under a random 256-bit key
made for that store alone. Pages are not authenticated: a copy cannot be read, but someone
with write access to the file can alter pages or roll them back to older copies, page by
page, without it being detected; what they cannot do is read them. With a MAC on every page a recall took
48–58 ms on 50,000 memories, without one 36 (`bench/README.md`, "The store encrypted").
The key is kept apart from the data: on macOS in your login Keychain (a password named `delias`, its account the store's
directory), elsewhere in an owner-only file under `~/.config/delias/keys/` (or
`$XDG_CONFIG_HOME`), or wherever `DELIAS_KEY_FILE` points (an absolute path). So the memory store in a copy
of `~/.delias` on its own (a backup, a synced folder, a disk image) reads as noise; the
extraction provider's API key in `~/.delias/config.json` beside it does not, it is stored
as you entered it. It does not protect against
anything running as you: any program you run can ask for the key the way Delias does.
On Linux, a backup of your whole home directory carries the key file with the data, and
protects nothing.

Keep a copy of the key: `delias key show` prints it, and `delias key restore` takes it
back on a new machine, after restoring the data directory from a backup, or if the
Keychain item is lost. Without it, the store cannot be read by anyone, you included.
`delias export` needs the key too and finds it the same way, with or without the daemon.
Run `delias key show` in a terminal of its own, not through an agent: what an agent's
shell prints lands in its transcript. Inside a Claude Code session it refuses unless given
`--here`, and if its output does land in a transcript, the key is redacted like any other
credential before it is stored or sent to a model.

## Design budgets

Lightness is treated as a product requirement, not an optimization — this thing lives on
your machine next to your editor:

| | Budget | Now |
|---|---|---|
| Binary size | < 20 MB | 13.3 MiB |
| Idle RAM | < 30 MB | 20.9 MB |
| Cold start | < 100 ms | 12 ms |
| Local recall (p95) | < 50 ms | 36 ms |
| MCP tool call (p95) | < 50 ms | 37 ms |

Idle means idle, including with local embeddings downloaded. The model runs in a child
process that starts on the first query and ends ten minutes after the last one; while it
lives it costs ~140 MB (~190 MB right after re-embedding a large backlog), and when it
ends the system takes all of it back. The daemon itself stays near the figure above;
even the one-time conversion of a fresh download to half precision runs in that child.
How the model came down from a gigabyte, and why it had to leave the daemon's process to
give its memory back, is in `bench/README.md`.

Measured on 2026-12-02 with `bench/budgets.py`, on 50,000 memories, all with vectors, on
an M-series laptop, with the store encrypted; the build before encryption and credential
redaction measured 9.0 MiB, 18.3 MB, 10 ms, 31 ms and 31 ms on the same store, and
redaction's patterns are 1.1 MiB of the binary. Treat them as a snapshot rather than a guarantee: what CI re-checks is
looser (see below). How long 50,000 takes to collect depends on how much you work and
whether extraction is on; `bench/README.md` has what the machine this was built on
suggests. Recall runs on every message you send, so its budget sits well under the tenth
of a second commonly cited as where a delay starts to be noticed. Recall is a two-word query
by keyword and by meaning together, as the per-message hook asks it: the keyword search
runs while the query is turned into a vector (about 10 ms), then the vectors are compared
(about 13 ms, of which decrypting the pages they are on is 5). The slow end of it is a query with a word most memories contain — the
keyword side has to rank every one of them. The MCP figure is the same recall as a real
round-trip over stdio, framing included, since that is what the agent actually waits
for. While the model is still embedding a large backlog — right after turning on local
embeddings, or after saying yes to history — a recall waits behind the batch in progress
and can take up to about a second. Conversations wait for the memories, and go to the
local model one passage, about 0.2 s, at a time, so a recall waits for one. Past two
seconds without a vector, from either embedder, it answers by keyword alone rather than
keep the message waiting.

Those figures are for memories alone. With conversations beside them, the store's part of a
recall, everything but the query's own vector, took 26 to 47 ms at p95 in four runs over
10,000 memories and 51,585 passages, all in one project, on a machine building other things
meanwhile; over 50,000 memories and the same passages it went past the budget, 52 ms twice
(2026-12-17, `bench/README.md`, "Conversations beside the memories").

Enforced in CI on every push: the size budget; a ceiling on idle memory well above the
figure above; loose timing ceilings on the store's own queries — listing, keyword recall,
context for injection, and a recall over 10,000 memories and 50,000 passages — set to catch a
collapse, because CI machines are not quiet; and a
gate over the query plans of the hot paths. The embedding, the MCP round-trip and cold
start are not timed in CI; the figures above are measured by hand with `bench/budgets.py`. The plan check
is the one that earns its place — it asks "does this sort the whole table to return one
page", which has the same answer on any machine, and a stopwatch cannot ask it reliably,
because at the handful of memories a fresh install has the sort is free either way. Rust
and SQLite with FTS5, and vectors scanned in the open rather than indexed — 37 ms over
twenty thousand of them when a search spans every project, and one less C extension to carry. No Neo4j,
no Pinecone, no Kafka, no Kubernetes. Every external dependency has to earn its place by
measurement.

## Contributing

Too early for feature PRs — the architecture is still moving. Issues describing how your
agent loses context, or what a memory layer would have to do for you to trust it, are
genuinely useful right now.

## License

[Apache-2.0](LICENSE).
