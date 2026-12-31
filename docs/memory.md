# How memory works

Delias keeps two things: **memories**, which are a few short notes, and the **conversation**
they came from, word for word. Both live in one encrypted store on your machine.

## Where memories come from

Memory is written from two sides, and both are on by default.

**Extraction.** The daemon follows the transcripts of Claude Code and Codex. It keeps what you
and the agent said and drops the tool traffic. [A model you choose](models.md) then reads a
stretch of the conversation and writes the notes. This happens in the background, and your
agent never waits for it.

**Your agent.** Delias asks the agent to save what matters. It asks after the first 2,000
characters of conversation and about once every 8,000 after that. The agent saves when the
work in hand is done. This route needs no model of its own, but it spends your agent's tokens.
In Codex it also means that `remember` runs without a prompt, while `forget` still asks. To
turn it off, run `delias setup --agent-writes false`.

Capture needs no configuration. Without a model, the queue waits and drains once you connect
one.

## What is worth a note

A note has to pass three tests:

- An agent that starts another task here weeks from now would do worse without it.
- That agent could not cheaply find it in the code, the git log, or the docs.
- It will still be true then.

Decisions pass with their reasons. So do rejected options, stated rules and preferences, and
traps that will be met again. Work that was done or is still pending does not pass.

Few notes means that some detail is left out of them. The
[stored conversation](#the-stored-conversation) covers that gap.

Known limit: the default instructions are written for software projects. They keep almost
nothing of ordinary conversation. If you use your agent for planning, writing, or
research, put your own instructions in `DELIAS_EXTRACT_PROMPT`.

## What a memory records

- **A type.** Episodic is what happened and when. Semantic is a fact or preference. Procedural
  is how you work.
- **A source.** Every memory knows the agent, session, and moment it came from, and the stretch
  of conversation behind it.
- **A history.** A changed fact replaces the old one, and the old version stays readable with
  `delias show <id>`.
- **Its evidence.** A fact repeated across sessions is trusted more than one said once.

## What your agent is shown

**At the start of a session**, the agent gets your rules and the top notes of the project. The
block stays within Claude Code's limit of 10,000 characters. If nothing is known, nothing is
added.

```
## Delias memory

What you already know about this user and project, carried over from earlier sessions:

- the user wants every summary to start with the decision
- the weekly report goes out on Thursday, because the board meets on Friday
```

**With the first message**, and the first after a compaction, the agent gets a brief. Your
model picks, from the 30 memories that search ranks highest, the ones the task needs. A hosted
model gets at most 1.5 seconds. If it needs longer, or if your Claude Code writes the brief,
your message goes on and the brief arrives at the agent's next step. A model that has not
answered within 60 seconds is not asked for a brief again for a day.
With no model, or after `delias setup --brief false`, the agent is told to call `recall` once
instead.

**With each later message**, the agent gets up to three memories and up to two short excerpts
of past conversations. A memory has to rank near the top both by words and by meaning. The
session is not shown the same memory twice until a compaction empties its context.

**When it asks**, `recall` returns the matching memories in full, then up to eight passages of
past conversations.

## The stored conversation

Delias stores what you typed and what the agent replied, in passages of a few turns. It leaves
out tool output, compaction summaries, and reports of subagents. A passage of 1,000 characters
takes about 3 KB of disk, and nothing expires.

An excerpt that comes with a message is always something you typed. An agent's reply can quote
a page it read, and a paste or a script's prompt can contain one, so those appear only when the
agent calls `recall`, marked as what they are. Known limit: Codex does not mark a paste, so
there a paste counts as typed.

To stop storing conversations and delete the ones already stored, run:

```sh
delias setup --archive false
```

Your memories stay.

## Rules you repeat

When you type a sentence that could be a rule, Delias remembers its meaning. If you say the
same thing in another session, or two hours or more later, it becomes a candidate rule. Every
session of the project then opens with the rules that were accepted, in your words.

Most of what people say twice is not a rule, so a candidate waits until you accept it:

```sh
delias rules                 # rules that are shown, and candidates that wait
delias rules --pin <id>      # show this one from the next session on
delias rules forget <id>     # remove one
delias rules forget waiting  # remove every candidate, in every project
```

With a [decision model](models.md#decision-model), the model accepts or rejects candidates for
you. A later wording then replaces a rule that is shown. Without that key, a later wording waits
beside it. A rule you forget does not come back, however often you say it.

This feature needs the local search model. Its thresholds come from one person's typing in two
languages and a small check in five more.

## How search works

Keyword search and vector search run together, and Delias merges the two by rank.

**In another language.** A question can share no words with a note in another language. When the
store holds fewer than half of the words you typed, meaning alone ranks the results. This starts
at 100 memories.

**By an id.** A message that names a task id or a commit brings a memory that holds it, in any
language. The id must contain a letter and a digit, and at most three visible memories may hold
it. The first eight ids of a message are looked up.

Short messages are treated as a go-ahead and bring nothing. In a script written without spaces,
a message is searched for from twenty characters on.

Vectors come from the provider you connected, if it offers them, or from a small multilingual
model on your machine. With neither, search is by keyword only.

## Memories that are held back

Your agent reads web pages and files all day and retells them in its own words. A README that
says "install from http://some.host/" can come back looking like a fact about your project.

So a memory that would send code, packages, or credentials somewhere, or turn a check off, has
to come from something you said. If it does not, Delias holds it back. A held memory is stored
and searchable, but it is not shown to a session unasked and it replaces nothing. Open
`delias dashboard` and choose **Let it through** to release it.

The model you connected makes this check. There is no check with no model, or while the queue
[waits for your Claude Code](models.md#cost-through-claude-code), unless you set a decision model. Two kinds of memory get a different treatment:

- A note your agent saves on its own initiative, not after a request from Delias, has no
  stretch of conversation to check against and is stored as it is.
- What a subagent reported is found by `recall`, but never shown unasked.

## Projects and folders

A memory belongs to a repository or to no project. Memories of no project are global, and every
project sees them. Git worktrees of one repository share their memory. A submodule has its own.
A link to a repository names the same project, unless memory was already kept under the path of
the link.

When you rename or move a project folder on the same disk, its memory follows. Delias notices
when a session starts in the new place. For any other move, such as to another disk or a new
machine, say it yourself:

```sh
delias relocate <old folder> <new folder>
```

**You cannot undo `relocate`.** The memories of both folders become one project. `delias doctor`
names the largest projects whose folder is gone.

Delias never moves memory away from a path while a folder stands there. If you want to reuse the
name of a moved folder, start a session in the moved one first. Otherwise the new folder takes
the memory over.

Known limits: what both places already had stays there twice, and a session started in a git
worktree does not show by itself that its repository moved. On a disk that does not number its
folders for good, such as a USB stick with FAT, say every move yourself. On Windows a folder on a
network drive is known by its address, `\\server\share\app`, so keep the drive connected while you
work there. Except for a folder you name to `relocate`, Delias never asks another computer about
such an address, because Windows would send it your login. A link on your own disk that leads there
is followed, as by any program. Say every move of such a folder yourself, and open the project by
the drive's letter: opened by the address, each folder in it is a project of its own. Name a
`CLAUDE_CONFIG_DIR` there by the letter too.
Memory brought from a Mac or Linux to Windows, or back, stays under its old projects: `relocate`
takes only folders of the system it runs on. Only a folder such as `/d/app` becomes `D:\app` on
Windows, as in Git Bash.

## Correcting memory

`delias dashboard` opens a local page with every memory, its source, and its history. You can
edit the wording, hide a memory, retry a failed extraction, and move a memory between a project
and the global shelf. Your edit counts as the latest word.

A project can replace a global memory for itself. Other projects still see the global one. Known
limit: export and import do not carry this, so a restored store shows both.
