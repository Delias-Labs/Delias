# Privacy and data

Delias holds a record of what you told your AI agent. This page says what is stored, what
leaves your machine, and what the protection does not cover.

## What is stored

Everything is in `~/.delias`, or in `DELIAS_HOME` if you set it.

| What | Where | Encrypted |
|---|---|---|
| Memories, conversations, search index, vectors | `delias.db` | Yes |
| Settings, including the API key you gave Delias | `config.json` | No |
| Counts, timings, and the status and code of a provider error, never memory content or what the provider said | `deliasd.log` | No |
| The local search model | `models/` | No |

The key of the store is somewhere else. See [Encryption](#encryption).

## What leaves the machine

| Request | What it carries | How to stop it |
|---|---|---|
| Writing, comparing, and checking notes, and writing briefs | What you and the agent said, after redaction, and stored memories and rules: what the session already has in memory, up to 30 memories for each brief, and pairs to compare. This goes to [the model in use](models.md#which-model-delias-picks). `delias install` picks one without asking: a key from your environment, a local model, or your Claude Code | [Use only local models](models.md#fully-local). `delias setup --claude-code false` stops what goes through Claude Code |
| Vectors, if your provider makes them | All stored conversation and memories, to that provider, and each message you type, as a search query | Use a local model. `delias setup --archive false` stops only the stored conversation. Search queries are sent in a paused or off session too |
| Decision model, if you set a key | See [the table](models.md#decision-model) | `delias setup --steering-key=`, with nothing after the sign |
| Daily version check, to GitHub | The version you run | `delias update --daily-check false` |
| Downloading an update, from GitHub | Nothing of yours | It happens only when you run `delias update`, or after `--auto true` |
| One download of the local search model, from Hugging Face | Nothing of yours | `delias setup --local-embeddings false` |

Through your Claude Code, conversations go to Anthropic under the account the daemon's Claude
Code is signed in to. That includes your Codex sessions. As with any request, each server sees
your network address.

The daemon listens on `127.0.0.1:5757` and rejects requests that name another host.

## Keep something out

**One passage.** Wrap it, and it is dropped where the transcript is read, before anything is
stored or sent:

```
my key is <private>s3cr3t</private>
```

Known limit: your agent still reads the passage. Delias asks it not to save such text, but does not
enforce it. What the agent passes to `remember`, with the tags or without, is stored. So is a reply
that repeats the passage without the tags.

**One session.** Use [`/delias:off`](sessions.md).

**Everything, for a while.** Run `delias pause`. What is said while Delias is paused is skipped
for good, and `delias resume` does not go back for it. Known limit: if your agent calls `remember`
by itself meanwhile, that memory is stored.

## Credentials

Delias replaces credentials of a known shape with `[redacted <kind>]` before anything is stored
or sent, and again before a row is written. It recognizes:

- private key blocks
- AWS access and secret keys, Azure storage account keys, and Google API keys
- Anthropic, OpenAI, OpenRouter, and Hugging Face keys
- GitHub, GitLab, npm, and Slack tokens
- Stripe secret and restricted keys
- JWTs, and `Authorization: Bearer` and `Basic` values
- the password in `scheme://user:password@host`
- a `password = …`, `X-Api-Key: …`, `DEPLOY_TOKEN=…`, or `OPENAI_KEY=…` value that looks
  generated
- any value of eight characters or more with letters and digits, under a name that says password,
  secret, token, or access, or that puts a service in front of `API_KEY`

[`src/secrets.rs`](../src/secrets.rs) has the full list.

**It misses** a key of any other shape, a short password made of words, and, under another `…_KEY`
name, a short value or one that contains `/`. It misses a password that a command takes with no `=`
or `:` before it, as in `--password …` or `setx DB_PASSWORD …`. A password with a quote in it can
stay in part or whole. So can one whose closing quote is missing, and one deep in a long `.env` file
pasted as a single line. Wrap those in `<private>`. When a new version learns another shape, what is
already stored stays as it is.

**It also removes some things that are not secrets.** Code assigned to such a name goes when it
contains a digit, so `token = tokens[0]` becomes `token = [redacted secret]`. So does a public
value that looks generated under a `_KEY` name. Placeholders such as `$DB_PASSWORD`, URLs, and
paths that start with `/`, `.`, or `~` stay. A Windows path goes when it contains a digit, as in
`TOKEN=C:\keys\db2.txt`.

## Encryption

Every page of the store is encrypted with AES-256 in CBC mode, with a fresh random IV for each
page and a random 256-bit key made for that store.

The key is kept apart from the data:

- On macOS it is in your login Keychain, under the name `delias`. The account is the path of the
  store's directory.
- On Linux it is in a file only you can read, under `~/.config/delias/keys/` or
  `$XDG_CONFIG_HOME`.
- On Windows it is in a file under `.config\delias\keys` in your user folder.
- `DELIAS_KEY_FILE` puts it in a file of your choice. Give an absolute path.

On Windows Delias sets no file rights of its own. Your user folder is closed to other users without
administrator rights already, and what you put elsewhere, with `DELIAS_HOME`, `DELIAS_KEY_FILE`, or
`delias export -o`, has the rights of that place.

**It protects** the memories and conversations in a copy of `~/.delias` alone, such as a backup, a
synced folder, or a disk image. It does not protect `config.json` in that copy, which holds your
provider's API key as you entered it.

**It does not protect against:**

- a program running as you, which can ask for the key the way Delias does
- a backup of a whole home directory on Linux or Windows, which holds the key file too
- someone with write access to the file. Pages are not authenticated, so that person can alter
  pages or put older ones back undetected, although they cannot read them

### Keep a copy of the key

**Without the key nobody can read the store, you included.** Print it in a terminal of its own
and put it in a password manager:

```sh
delias key show
delias key restore    # on a new machine, after you restore the data directory
```

Do not run `delias key show` through an agent, because its output lands in the transcript. In a
Claude Code session the command refuses unless you add `--here`.

## Take your data out

`delias export -o memory.jsonld` writes every memory and every version as plain JSON-LD. That
includes hidden memories. It does not include stored conversations. It works
with the daemon stopped and needs only the store's key. The file is not encrypted, and only your
user can read it, on Windows as far as its folder is closed to others. `delias import` reads it back.
Import only a file you trust. Agents are shown what it says, and Delias looks for the folders it
names, on Windows also on another computer.
