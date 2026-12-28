# Security

Delias holds a record of what you told your coding agent. This page says how to report a
problem, which versions get fixes, and what the design protects. [Privacy and
data](docs/privacy.md) lists what is stored, sent, redacted, and encrypted.

## Reporting a vulnerability

Please do not open a public issue for anything that could expose a user's
memory. Use GitHub's private vulnerability reporting on this repository
(*Security → Report a vulnerability*). That is the one channel: it keeps the
report, the discussion and the fix in a private advisory until it is
published.

In scope: anything that lets memory leave the machine unintentionally, lets
another local user or process read it, gets a `<private>` span or a
credential of a
[known shape](docs/privacy.md#credentials) stored or sent, or lets the daemon be
reached from off the host. A vulnerable crate compiled into Delias counts
too, when the binary is affected by it.

What happens after you report:

1. **Acknowledgement within a week**, from a person, saying the report was
   read.
2. **An assessment within two weeks**: whether it is confirmed, how severe,
   and which versions it affects. If we cannot reproduce it, we say what we
   tried.
3. **A fix within thirty days** of confirmation, sooner for anything that
   lets memory leave the machine. If it needs longer, we say why and agree a
   date with you.
4. **Coordinated disclosure.** We ask you to keep the details private until a
   fixed release is out, or ninety days after your report, whichever comes
   first; if a fix is close at ninety days, we ask for the extra time rather
   than assume it. You are credited in the advisory unless you would rather
   not be.
5. **Publication.** Each fixed vulnerability is published as a GitHub
   Security Advisory on this repository, with a CVE ID requested through
   GitHub, the affected and fixed versions, its severity, and what to do. The
   release notes of the fixing release link to it.

A fix ships as a new release, free, through the same routes as every other:
`delias update`, the install script, and the releases page. The daemon's daily
look for a new version ([Update](docs/install.md#update)) is what tells a running install
that one is out.

If we learn that a vulnerability in Delias is being actively exploited, we
also report it through the EU's single reporting platform under the Cyber
Resilience Act: an early warning within 24 hours of learning of it, a fuller
notification within 72 hours, and a final report within 14 days of a fix
being available; and we say in the advisory what users should do.

## Supported versions

Only the latest release is supported. A security fix is a new release, not a patch to an older
one, and `delias update` moves to it.

## What the design protects

- **The daemon is local.** It listens on `127.0.0.1` only and rejects requests that name another
  host.
- **The store is encrypted,** and its key is kept apart from it. A copy of `delias.db`
  cannot be read without the key.
- **Conversations and memories go only to the models in use.** `delias install` picks one without asking: a
  provider key in your environment, a local model, or your signed-in Claude Code. `delias setup`
  shows and changes it, and `delias setup --claude-code false` keeps Claude Code out. `<private>`
  spans and credentials of a known shape are removed from conversations first.
- **Your Claude login stays with Claude Code.** Delias runs the installed `claude` and asks it who
  is signed in. It never reads the login, a token, or the Keychain item that holds them. The
  conversation goes in on standard input, because other users of the machine can read a command
  line.
- **A conversation cannot make Claude Code open a file.** `claude -p` replaces `@path` with the
  file's content, even with every tool off. Delias sends each `@` as a different character and
  restores it in the answer.
- **Text your agent read is kept from giving orders later.** A memory that would send something
  somewhere or turn a check off is [held back](docs/memory.md#memories-that-are-held-back) unless you
  established it. What a subagent reported is never shown to a session unasked and never replaces
  something said in the conversation.
- **The log holds no memory content.** It has counts, timings, and the status and
  code of a provider error. What the provider said may quote the request, so Delias drops it.

## What it does not protect

- **A program running as you** can ask for the store's key the way Delias does, and can call the
  local API. The API has no authentication.
- **Someone with write access to the store** can alter its pages or put older ones back undetected.
  They cannot read them.
- **On Linux, a copy of your whole home directory** holds the key file with the data.
- **Session modes and labels are filters,** not a security boundary between people.
- **Your agent reads `<private>` text** and can still save it with a call of its own.
- **Redaction misses** a credential of an unknown shape and a short password made of words.
- **The check on held-back memories has gaps.** Without a model, what your agent saves is stored
  unchecked. So is a note the agent saves on its own initiative, not after a request from Delias.
- **`config.json` is not encrypted.** It is in the data directory and holds the API keys you gave
  Delias.

## What each release carries

Starting with the first public release, the workflow that builds a tarball signs it and attaches a
software bill of materials. The install script and `delias update` do not check the signature. They
compare the file only with its published sha256. [Verify a
download](docs/install.md#verify-a-download) has the commands and says what a passing check proves.

When an advisory names a crate, the bill of materials of a release says whether that release
contains it.
