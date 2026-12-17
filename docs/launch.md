# Launch post — draft

Not published. For HN / r/ClaudeAI / X, pain first, product second. The
benchmark line is filled in from the ten-conversation run.

Release order: make the repository public before pushing the `v*` tag —
attestations fail on a private user-owned repository, and the release then
publishes nothing.

---

**Show HN: Delias — your coding agent forgets everything at compaction. This
is the fix, and it runs on your machine.**

Every long Claude Code session ends the same way. The context fills, the
agent compacts, and the thing you spent an hour establishing — that staging
reads from the replica, that the deploy goes through Actions and never
CircleCI, that the budget moved to $70K in May — is gone. Next morning you
explain it again. Most of us have a CLAUDE.md that is really a list of things
we got tired of repeating.

Delias is a daemon that watches the transcripts Claude Code already writes to
disk, keeps the ~1% that carries meaning, and turns it into typed memories —
facts, decisions, events, preferences — where a changed fact *replaces* the
old one instead of sitting beside it. At the start of the next session, the
relevant ones are in front of the agent before you type. On every turn after
that, if a memory both keyword and semantic search rank near the top of what
you just asked, it gets one line; otherwise it says nothing. That last part
is most of the design.

What it is not: a service. One binary, SQLite file under
`~/.delias`, daemon bound to localhost. Extraction needs a model — the Claude
Code you are already signed in to, any OpenAI-shaped key, a free Gemini key, or
Ollama on the same machine — and that request is the only one that carries your
conversations. Embeddings can be fully local (a multilingual model on the CPU,
fetched once from Hugging Face: 471 MB over the wire, 235 MB kept), and are by
default when the provider has no embeddings API.
`<private>…</private>` in a prompt is
stripped before anything is stored or sent. `delias export` works with the
daemon stopped and no key at all, because getting your memory out must never
depend on anything that can be switched off.

On LoCoMo, the long-conversation memory benchmark: {{LOCOMO_F1}} token-F1 /
{{LOCOMO_JUDGE}} LLM-judged accuracy across all ten conversations, with a
small model extracting and a small model answering. Both metrics, the raw
results, every run including the bad ones, and what we think the number does
and does not mean are in `bench/README.md`. Short version: it is measured on
two friends chatting, and Delias was built for a developer and a coding agent.

Install is one line (`curl | sh`, or the Claude Code plugin marketplace).
Apache-2.0. Rust, 13.3 MiB, about 21 MB idle.

I would most like to hear where it forgets something it should have kept, or
keeps something it should not have.

---

## Upgrading from an earlier build

Some things change by themselves, and all are worth knowing before they
surprise you.

**The product is called Delias now; it was Noesis.** The binary is
`delias`, the settings are `DELIAS_*`, and the MCP server is `delias`, so
agents see its tools as `mcp__delias__*`. Nothing needs doing by hand: the
first time the new daemon starts it moves `~/.noesis` to `~/.delias`,
keeping a copy of the old store as `~/.delias/backup-before-rename.db` and
leaving `~/.noesis` as a link to the new place, and `delias install` moves
every hook and MCP entry to the new name, keeping any prefix and env you added.
The backup is a full copy of the store as it was before the rename, including
anything you later forget or discard; `delias doctor` names it while it is
there, and you can delete it once everything works.
A home you named with `NOESIS_HOME` stays where it is; only the store inside
it is renamed, with the same backup. The old names keep working for one
release: a `noesis` binary beside `delias` becomes a link to it and, when you
run it yourself, says that the name changed (hooks and the MCP server run it
silently), `NOESIS_*` settings are read when the
`DELIAS_*` one is not set, and `delias doctor` names any still in use. Agent
sessions open during the upgrade keep the old tool names, `mcp__noesis__*`,
while they are already asked to save in the new server's name, so they may
not find the tool they are asked to use; restarting them fixes it.
A "don't ask again" you gave the old tools is carried over in your user
settings (`~/.claude/settings.json` and `settings.local.json`, or under
`CLAUDE_CONFIG_DIR`) and in each project's personal
`.claude/settings.local.json`, but not in a project's shared, checked-in
`.claude/settings.json`: there, rename `mcp__noesis` to `mcp__delias`,
`mcp__noesis__*` to `mcp__delias__*`, and each `mcp__noesis__<tool>` (such
as `mcp__noesis__remember`) to `mcp__delias__<tool>` under `permissions`, or
your agent asks again — and `claude -p` refuses the tool, losing its saves.
The plugin is now `delias@delias`: add it from the renamed repository and
remove the old one.

**The store is encrypted.** The first time the new version opens a store an
earlier one left in plaintext, it makes the store a key, copies it into an
encrypted file, checks the copy, puts it in place and deletes the plaintext
file. The key is in your login Keychain on macOS and under
`~/.config/delias/keys/` elsewhere, never in `~/.delias`. Run
`delias key show` once and keep what it prints: without it a copy of the
store cannot be read, by you either. There is no going back to an earlier
version with the same file: an earlier binary cannot open the encrypted
store, and the only way back is `delias export` with this version and
`delias import` with the earlier one. Older plaintext copies, such as
`backup-before-rename.db`, are left alone, and `delias doctor` names them
until you delete them.

**Your conversations are kept, word for word.** From the first start of this
version, what you type and what your agent replies is kept beside the
memories, in the same encrypted store, for `recall` to search. The transcripts
Delias had already read are gone through once, in the background, and nothing
says so on screen; `delias doctor` shows how much is kept. If your provider
makes vectors, all of it is sent there to be found by meaning, what was said
before the upgrade too. `delias setup --archive false` stops it and deletes
what is kept.

**Your agent starts writing memories of its own.** A store made before this
release turns the mode on the first time the new binary opens it, and nothing
says so on screen unless you run `delias install` again. What it means is
that your agent is asked, once per stretch of a session — with your next
message, or in the middle of a long task — to save what it settled — alongside extraction rather than
instead of it. The request is added to what the agent reads and draws nothing
on screen; earlier builds asked by holding the agent at its stop, which Claude
Code draws as a hook error. `delias
doctor` shows which mode you are in, and `delias setup --agent-writes false`
turns it off.

**A session open during the upgrade starts its count toward a request to save
again, once.** What it had counted was counted before a session had a mode, so
up to about 2,000 characters said just before the upgrade are never asked
about; extraction, where you have a model, still reads them.

**What extraction finds in a session comes later than it did.** A session is
read once 40,000 characters have gathered or two hours after its last line,
in far fewer calls, so a session opened right after a short one does not have
its memories from extraction yet. What your agent saved itself is there at
once.

**A memory that names somewhere to send things now gets looked at.** If
nothing you typed established it, it is kept and searchable but not offered
to a new session on its own; the dashboard marks those and has a button to
let one through. `delias doctor` says what is answering that question.

**A steering key now answers one more question.** If you set one, it also
settles whether a memory your agent saves repeats or replaces one already
stored — so your agent is no longer asked. Those two memories are sent to the
decision model; the conversation is not, and extracted memories are not.
It also reads each memory your agent saves and holds back the ones true only
for the moment — "tasks remain open", "launched the run" — as "status note"
in the dashboard, with **Let it through** to release one. The memory's text is
sent for that, one short request each.

**Rules you had to tell your agent twice are pinned.** With the local
embedding model making vectors, a sentence you type again in another session,
or hours later, is kept in your words and listed by `delias rules`. If you set
a steering key, each re-telling is also sent to the decision model — your
sentence, your earlier wording of it, and the last 400 characters of the
agent's message you were answering, whatever it printed, then, for one that
reads as a rule, the message you typed it in, 2,000 characters of it at most —
and one it reads as a standing rule of your own is shown at every session
start of that project from then on; one it turns down is not listed. Without a
key nothing is sent and each one waits for `delias rules --pin`, or `delias
rules forget waiting` drops them all.

**Recall by meaning arrives without a provider that makes vectors.** With an
Anthropic key or no key at all, the update says in one line that a local model
will download in the background (471 MB fetched, 235 MB kept) and, in a
terminal, asks with yes as the default — once, and not at all if you had
already downloaded it. An update installed with no terminal, such as an
automatic one, asks nothing: the download goes ahead and `delias doctor`
shows it. `delias setup --local-embeddings false` stops using it and
deletes it.

**With no key, your own Claude Code now extracts.** If the update finds no key
and no local model, and Claude Code is signed in to a Pro, Max, Ultra or Team
plan, the new version reads your sessions through it, starting with what is
already waiting. A key or local model the old version was running on counts as
found even if it is missing at that moment: Delias then waits for it.
Extracting this way spends your plan's limits. It stops at 80% of one and goes
on after the reset. The filtered conversation of every session Delias follows,
Codex's too, goes to Anthropic under that one login; a separate account needs
a separate install. An update with no terminal, such as an automatic one, says
so once at the end of a turn. `delias setup --claude-code false` turns it off.

**With an extraction model, a session starts with a brief.** A session's
first message, and its first after a compaction, now carry the memories
your model picks as applying to the task. That message waits for the model
at most 1.5 seconds; a slower model's brief reaches the agent at its next
step instead. The message with up to 30 memories goes to your provider in
one call each time; a model that has not answered within 60 seconds is
skipped for a day and the agent is asked to recall instead. No brief is
sent while capture is paused. `delias setup --brief false` turns it off, and `delias doctor`
says which your sessions get.

**Inside a project, a global memory can drop out of what sessions see.**
When a memory saved in a project replaces a global one, where before both
were kept — said later, and called an update of it by your agent, your
extraction model or a decision model, or, unless one of them called it a
different fact, of the same subject and type making the same claim with a
new value — that project's sessions are shown the project's memory and not
the global one. Other projects still see the global one, and nothing is
deleted. Only memories saved after the upgrade do this, so a store from an
earlier build shows exactly what it did until then.

---

*Fill in before posting:* `{{LOCOMO_F1}}`, `{{LOCOMO_JUDGE}}` from
`python3 bench/score.py bench/results-locomo-all10.json`; confirm the idle
RSS figure against `delias status` on a fresh install.
