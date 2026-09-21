# Launch post — draft

Not published. For HN / r/ClaudeAI / X, pain first, product second. The
benchmark line is filled in from the ten-conversation run.

---

**Show HN: Noesis — your coding agent forgets everything at compaction. This
is the fix, and it runs on your machine.**

Every long Claude Code session ends the same way. The context fills, the
agent compacts, and the thing you spent an hour establishing — that staging
reads from the replica, that the deploy goes through Actions and never
CircleCI, that the budget moved to $70K in May — is gone. Next morning you
explain it again. Most of us have a CLAUDE.md that is really a list of things
we got tired of repeating.

Noesis is a daemon that watches the transcripts Claude Code already writes to
disk, keeps the ~1% that carries meaning, and turns it into typed memories —
facts, decisions, events, preferences — where a changed fact *replaces* the
old one instead of sitting beside it. At the start of the next session, the
relevant ones are in front of the agent before you type. On every turn after
that, if a memory both keyword and semantic search rank near the top of what
you just asked, it gets one line; otherwise it says nothing. That last part
is most of the design.

What it is not: a service. One binary, SQLite file under
`~/.noesis`, daemon bound to localhost. Extraction needs a model — any
OpenAI-shaped key, a free Gemini key, or Ollama on the same machine — and
that request is the only thing that leaves. Embeddings can be fully local
(a multilingual model on the CPU — 471 MB fetched, 235 MB kept).
`<private>…</private>` in a prompt is
stripped before anything is stored or sent. `noesis export` works with the
daemon stopped and no key at all, because getting your memory out must never
depend on anything that can be switched off.

On LoCoMo, the long-conversation memory benchmark: {{LOCOMO_F1}} token-F1 /
{{LOCOMO_JUDGE}} LLM-judged accuracy across all ten conversations, with a
small model extracting and a small model answering. Both metrics, the raw
results, every run including the bad ones, and what we think the number does
and does not mean are in `bench/README.md`. Short version: it is measured on
two friends chatting, and Noesis was built for a developer and a coding agent.

Install is one line (`curl | sh`, or the Claude Code plugin marketplace).
Apache-2.0. Rust, 8 MiB, 12 MB idle.

I would most like to hear where it forgets something it should have kept, or
keeps something it should not have.

---

*Fill in before posting:* `{{LOCOMO_F1}}`, `{{LOCOMO_JUDGE}}` from
`python3 bench/score.py bench/results-locomo-all10.json`; confirm the idle
RSS figure against `noesis status` on a fresh install.
