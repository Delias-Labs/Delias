# Security

Delias holds a distilled record of what you have told your coding agent. That
is sensitive by construction, so this is what it does about it, and how to
tell us when it gets something wrong.

## What the design assumes

- **Everything stays on the machine.** The daemon binds `127.0.0.1` only, the
  store is an encrypted SQLite file under `~/.delias`, and what you said is sent
  nowhere except to the model that extracts: the provider whose key you have,
  a model on your machine, or, when `delias install` or `delias setup` finds
  neither, Anthropic through your own signed-in Claude Code. Every session
  Delias follows then goes through that one login, Codex's and those of other
  Claude directories included; a separate account needs a separate install.
  `delias setup --claude-code false` stops it.
- **Your Claude login stays with Claude Code.** Delias starts the installed
  `claude` and asks it who is signed in (`claude auth status`). It never reads
  the login, a token or the Keychain item that holds them. The conversation is
  passed on standard input, not on the command line, where other users of the
  machine could read it.
- **A conversation cannot have Claude Code open a file.** `claude -p` puts a
  file named as `@path` in its prompt in place of the name, with every tool
  turned off too. So every `@` is sent as a different character and put back in
  the answer, and Claude Code is also told not to attach anything.
- **A copy of the data directory does not reveal memory.** Every page of the
  store, the search index and the vectors included, is encrypted with AES-256
  in CBC mode, a fresh random IV for every page, under a random 256-bit key
  made for that store. Pages are not authenticated: this keeps a copy from
  being read, but someone with write access to the file can alter pages or
  roll them back to older copies, page by page, undetected. The key is not in
  the data directory: it is in the login Keychain on macOS (service `delias`, account the store's directory),
  in an owner-only file under `~/.config/delias/keys/` elsewhere, or where
  `DELIAS_KEY_FILE` points (an absolute path). This protects a backup, a synced folder or a disk
  image holding the data directory without the key. It does not protect
  against a process running as you, which can ask for the key the way Delias
  does, nor, on Linux, against a copy of your whole home directory, which
  holds the key file too. A store from an earlier version is encrypted the
  first time the new version opens it, and its plaintext file is deleted;
  plaintext copies made before (the rename's `backup-before-rename.db`, any
  copy made by hand) are left for you to delete, and `delias doctor` names
  them. Deleting a file does not overwrite the disk beneath it, so snapshots
  and backups from before the upgrade still hold plaintext. `delias key show`
  prints the key for safekeeping; without it nobody can read the store,
  you included.
- **The provider sees what the daemon sends it.** That is the transcript
  chunk being distilled and, where the provider makes vectors, the whole of
  what you typed and the agent replied, passage by passage, minus anything inside `<private>…</private>`, which
  is stripped before the request is built and never stored. At the same
  point, credentials of a known shape are replaced with
  `[redacted <kind>]`: private key blocks; AWS, Azure storage and Google API
  keys; Anthropic, OpenAI, OpenRouter and Hugging Face keys; GitHub, GitLab,
  npm and Slack tokens; Stripe secret keys; JWTs; `Authorization: Bearer`
  and `Basic` values; passwords in URLs; `password = …` style assignments
  whose value looks generated, symbols included; and any value of eight
  characters or more with letters and digits under a name that says password, secret, token or access, or names a service's
  API key (`DEPLOY_API_KEY`), unless it is a placeholder, a path
  starting with `/`, `.` or `~`, or a URL.
  The full list is in `src/secrets.rs`. What an agent saves
  through `remember` is redacted before any model is asked about it, every row is
  redacted again as the store writes it, and the memories of a store from an
  earlier version are redacted when the new version first opens it, old
  versions included. That does not reach `backup-before-rename.db`, lines an
  earlier version wrote to `deliasd.log`, or the disk under that version's
  plaintext store, which is deleted once the store is encrypted but not
  overwritten. A key of any other shape, or a
  short password made of words, is not caught; wrap it in `<private>`.
  Under a name that says password, secret, token or access, any value of
  eight or more with letters and digits is redacted, code assigned there
  included. Under an upper-case `…_KEY` name or
  a private-key name, only a generated-looking value that is not a path is
  redacted, so a short key there is kept.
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
  does not need the daemon or an account, or a key for any service. It does
  need the store's own key, which it finds where the daemon does, and which
  `delias key restore` puts back if it is lost. The file it writes is plain
  JSON, readable by your user only.
- **The log holds status, not memory.** A background daemon writes to
  `~/.delias/deliasd.log`: counts, timings, provider errors, what the doctor
  would want to see. No memory content is ever logged, and `delias doctor`
  shows the last warnings so the file rarely needs opening.

## Reporting a vulnerability

Please do not open a public issue for anything that could expose a user's
memory. Use GitHub's private vulnerability reporting on this repository
(*Security → Report a vulnerability*). That is the one channel: it keeps the
report, the discussion and the fix in a private advisory until it is
published.

In scope: anything that lets memory leave the machine unintentionally, lets
another local user or process read it, gets a `<private>` span or a
credential of a shape listed above stored or sent, or lets the daemon be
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
look for a new version (README, "Updating") is what tells a running install
that one is out.

If we learn that a vulnerability in Delias is being actively exploited, we
also report it through the EU's single reporting platform under the Cyber
Resilience Act: an early warning within 24 hours of learning of it, a fuller
notification within 72 hours, and a final report within 14 days of a fix
being available; and we say in the advisory what users should do.

## What each release carries

Starting with the first public release, every tarball is signed by the
workflow that built it (a GitHub artifact attestation of build provenance),
and ships with a software bill of materials, `delias-<target>.cdx.json` in
CycloneDX, listing each crate compiled into that binary with its version and
license; the bill of materials is attested against the tarball too. Both live
on the release page and in the repository's attestations. README, "Verifying
a download", has the commands to check them and what a check does and does
not prove: it shows a file was built by this repository's release workflow
for that tag, not that it is safe from someone who controls the repository.
The install script and `delias update` do not check the signature; they
compare the file only with its published sha256. When an advisory names a crate,
the bill of materials of a release says whether that release contains it.

## Supported versions

The latest release only. There is no long-term branch yet: a security fix is
a new release, not a patch to an older one, and `delias update` moves to it.
