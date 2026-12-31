# Contributing to Delias

This file is for anyone who changes this repository, person or AI agent. Delias is a
local-first memory layer for AI agents: one Rust binary with a daemon, hooks, an MCP server,
a CLI, and a dashboard. [How memory works](docs/memory.md) describes what it does.

## Before you start

- **For a bug,** open an issue with the version, what you did, and what happened. Remove private
  text from logs and transcripts first.
- **For a fix,** send a pull request to `develop` with a test that fails without it.
- **For a feature,** open an issue first. The architecture is still moving, and a pull request
  without an agreed issue may be declined.
- **For a vulnerability,** do not open an issue. Follow [SECURITY.md](SECURITY.md).

Contributions are accepted under the repository's license, [Apache-2.0](LICENSE).

## Keep tests away from your own memory

If you use Delias, its daemon holds port 5757 and your store is in `~/.delias`. A development
build must touch neither.

- `cargo test` is safe. Its tests use scratch directories, free ports, and a key file of their
  own.
- To try a change by hand, use the script that starts a throwaway instance. It is for macOS and
  Linux; on Windows run it in WSL:

```sh
NV=.claude/skills/verify-delias/nv
$NV up                                                    # build and start on a free port
$NV mcp remember '{"content":"We deploy on Fridays."}'    # call a tool as an agent does
$NV hook session-start s1                                 # fire a hook, print what the agent sees
$NV down
```

[The script's guide](.claude/skills/verify-delias/SKILL.md) lists the other commands.

- Do not run any command of a development build under your own `HOME`. Use `$NV cli <command>`.
  Any command can start a daemon on your real store, and `install`, `setup`, `update`, and `doctor`
  also point your agents' configuration at the development build.

## Build and check

`rust-toolchain.toml` pins the toolchain to 1.92.0. Run these before every commit:

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

If you change search or the store, also run the performance checks, which need a release build:

```sh
cargo test --release --test perf -- --nocapture
```

CI runs all of this on Linux, macOS, and Windows, except the performance checks, which run on Linux
only. To build on Windows you need [Strawberry Perl](https://strawberryperl.com), and
`OPENSSL_SRC_PERL` set to its `perl.exe` if Git's `perl` comes first on your `PATH`. The tests also
make symbolic links, which Windows allows in its Developer Mode, and run `sh`, which comes with Git.

## Code map

| Path | What it holds |
|---|---|
| `src/daemon.rs` | HTTP API, background jobs |
| `src/store.rs`, `src/store/` | The store. `schema` has migrations, `search` the ranking, `sessions` the modes, `places` moved folders, `jobs` the queue, `pins` repeated rules, `transfer` export and import |
| `src/watcher.rs`, `src/transcript.rs` | Following and parsing the transcripts of Claude Code and Codex |
| `src/archive.rs` | Conversations stored word for word |
| `src/extract.rs`, `src/extract/` | Writing notes. `compare` finds repeats and updates, `trust` decides what is held back, `queue` runs the jobs |
| `src/llm.rs`, `src/claude_code.rs` | Model providers, the extraction prompt |
| `src/hook.rs` | What each hook adds to a session |
| `src/mcp.rs` | The MCP server |
| `src/local_embed.rs`, `src/bert.rs`, `src/spm.rs` | The local search model, run in a child process |
| `src/secrets.rs`, `src/encrypt.rs` | Redaction, encryption of the store |
| `src/steer.rs` | What in a note could send an agent somewhere, or switch a check off |
| `src/os.rs`, `src/os/` | What Windows does in another way than macOS and Linux |
| `src/net.rs` | The one way to make a request: one to this computer takes no proxy |
| `src/cli.rs`, `src/cli/` | Commands, `install`, `setup`, `doctor` |
| `assets/dashboard.html` | The dashboard, one file with no build step |
| `plugins/delias/` | The plugin for Claude Code and Codex |
| `tests/daemon/` | End-to-end tests against the real binary, one file for each subject |
| `tests/perf.rs` | Performance checks |
| `bench/` | Scripts that repeat the speed and [LoCoMo](bench/README.md) measurements |

## Rules the code depends on

- **Memories are written only through `src/store.rs` and `src/store/`,** which redact and label
  them. `src/archive.rs` stores conversations, which `src/transcript.rs` has already redacted.
- **A hook never fails loudly.** It exits 0 whatever happens and reports problems on stderr. A
  broken memory layer must not break the agent.
- **A hook waits only up to a short deadline.** It runs on every message: 2 seconds for a query's
  vector, 1.5 seconds for a brief.
- **Nothing private is logged.** The log holds counts, timings, and errors, never the text of a
  memory or a conversation.
- **Nothing new leaves the machine** without a setting to stop it and a line in
  [docs/privacy.md](docs/privacy.md).
- **A schema change needs a migration** and a test on a store made before it. Never regenerate
  the files in `tests/fixtures/before-scopes`: the test would then compare a new binary with
  itself.
- **Stay on candle 0.9.2.** Later versions need a nightly compiler on arm64.

## What makes a change easy to accept

- It is the smallest change that solves the problem. It adds no option, layer, or dependency that
  the problem does not need.
- Tests check what a user or agent can observe, and each new test fails without the change.
- A claim about speed or quality comes with a measurement against the current build. Read the
  comment beside a default or a prompt before you change it: many say what was measured.
- Documentation changes in the same commit when a default, a cost, a promise, or a number
  changes.
- Comments explain why, not what. A deliberate gap is marked `Known limit:`.
- The commit message is one sentence that says what is now true for the user, with no prefix.
  `git log` has examples.
- Code, comments, commits, and documentation are in English.
