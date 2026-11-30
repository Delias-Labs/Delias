# Security

Delias holds a distilled record of what you have told your coding agent. That
is sensitive by construction, so this is what it does about it, and how to
tell us when it gets something wrong.

## What the design assumes

- **Everything stays on the machine.** The daemon binds `127.0.0.1` only, the
  store is a SQLite file under `~/.delias`, and nothing is sent anywhere
  except the extraction request to the model provider you configured.
- **The provider sees what the daemon sends it.** That is the transcript
  chunk being distilled, minus anything inside `<private>…</private>`, which
  is stripped before the request is built and never stored.
- **What a subagent reported is never pushed into a session.** A subagent's
  report often summarises web pages nobody vetted, and memory is put in front
  of every future session unasked. So memories taken from a report are marked
  `agent: subagent`, left out of session-start injection and the per-turn
  hook, and never allowed to replace something said in the conversation.
  They are still there when an agent asks with `recall`, and on the
  dashboard. The extraction prompt also asks for facts, not instructions,
  from reports — this is what holds when a model does not listen.
- **Hooks never fail loudly.** A hook exits 0 whatever happens, so a broken
  memory layer cannot break your agent — but it also means a hook problem is
  reported on stderr and in `delias doctor`, not by stopping you.
- **Export always works.** `delias export` reads the database directly; it
  does not need the daemon, a key, or an account.
- **The log holds status, not memory.** A background daemon writes to
  `~/.delias/deliasd.log`: counts, timings, provider errors, what the doctor
  would want to see. No memory content is ever logged, and `delias doctor`
  shows the last warnings so the file rarely needs opening.

## Reporting a vulnerability

Please do not open a public issue for anything that could expose a user's
memory. Use GitHub's private vulnerability reporting on this repository
(*Security → Report a vulnerability*). You will get an acknowledgement within
a week, and a fix or a plan within thirty days for anything confirmed.

In scope: anything that lets memory leave the machine unintentionally, lets
another local user or process read it, gets a `<private>` span stored or
sent, or lets the daemon be reached from off the host.

## Supported versions

The latest release only. There is no long-term branch yet.
