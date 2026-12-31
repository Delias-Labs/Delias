# Installation

Delias is one binary for macOS, Linux, and Windows. It needs no runtime, container, or database.

## Let your agent install it

Send your agent this:

```
Set up Delias for me. Follow what this prints: curl -fsSL https://raw.githubusercontent.com/Delias-Labs/Delias/main/plugins/delias/skills/setup/SKILL.md
```

In PowerShell, write `irm` in place of `curl -fsSL`.

It installs Delias, connects a model, checks the result, and tells you which model reads your
conversations. To use a particular one, name it in the same message, but do not paste a key there:
your agent gives you a command that takes it.

If you installed the plugin, the same instructions are its `/delias:setup` skill.

## Install the released binary

```sh
curl -fsSL https://raw.githubusercontent.com/Delias-Labs/Delias/main/install.sh | sh
```

The script downloads the binary for your machine, checks it against its published sha256, puts
it in `~/.local/bin`, and runs `delias install`. If it cannot fetch the sha256 or has no tool to
compute it, it says so and goes on. It reads `DELIAS_VERSION` for a specific
release tag and `DELIAS_BIN_DIR` for another folder.

If `~/.local/bin` is not on your `PATH`, the script prints the line that adds it. Until you run
that line, call the program as `~/.local/bin/delias`.

On Windows, run this in PowerShell:

```powershell
irm https://raw.githubusercontent.com/Delias-Labs/Delias/main/install.ps1 | iex
```

It does the same and reads the same two variables, except that it stops if it cannot compare the
sha256, and the first time it puts `%USERPROFILE%\.local\bin` on your `PATH` itself. A terminal that was
open before does not know the new `PATH`. The first command works in Git Bash too, and ends up in the
same place, but asks you nothing: run `delias install` in PowerShell afterwards for its questions.
Three things to know:

- Delias needs Claude Code 2.1.139 or later there, because it is started without a shell. An older one
  runs none of its hooks.
- The program is not signed yet. Smart App Control, where it is turned on, blocks an unsigned program
  that Microsoft does not know, and Windows has no way to allow a single one.
- There is one build, for 64-bit x86. Windows 11 on ARM runs it through its own emulation.

On a Mac, install with one of the commands on this page rather than by downloading the archive in a
browser. macOS blocks a program that a browser downloaded unless Apple has checked it, and Apple has
not checked Delias. If you did use a browser, unpack the archive and run
`xattr -d com.apple.quarantine delias` in that folder.

## Install with a package manager

With Homebrew:

```sh
brew install delias-labs/tap/delias
delias install
```

Homebrew keeps the binary in its own folder and compares it with the sha256 in the formula.

With npm, on a machine that has Node.js 18 or later:

```sh
npx @delias-labs/delias install
```

In PowerShell write `npx.cmd` and `npm.cmd`: by default it refuses to run them by their bare names.

The package runs the script above for its own version, so the binary is in `~/.local/bin` too, and
an older one there is replaced. After `npm install -g @delias-labs/delias` the command is `delias` in any
terminal. In PowerShell the first one is `delias.cmd install`; after it, `delias` works in every new
terminal.

Known limits on Windows: run the command in a terminal, not inside an app from the Microsoft Store,
which can keep the change to your `PATH` to itself. The Claude desktop app is not found if your
company keeps the `AppData` folder on a server. Delias takes a proxy from `HTTPS_PROXY`, as it does
on a Mac, and not from the settings of Windows. The `irm` of Windows' own PowerShell does the
opposite: behind a proxy that only the variable names, run the `curl` line above in Git Bash. Do not
share Claude Code's `settings.json` between Windows and a Mac: each needs its hooks written in its
own way.

If two people use one computer, or you run Delias both on Windows and in WSL, give each its own
[port](cli.md#environment-variables). Otherwise both use the memory of whoever started first.

## Install through the plugin

The plugin downloads the same binary to `~/.local/bin` during the first session, and runs
`delias install`. If that folder cannot be written, the binary stays in the plugin's own folder.
On Windows, run the PowerShell line above instead: the plugin starts a shell script, which Windows
cannot run by itself.

In Claude Code:

```
/plugin marketplace add Delias-Labs/Delias
/plugin install delias@delias
```

In Codex:

```sh
codex plugin marketplace add Delias-Labs/Delias
codex plugin add delias@delias
```

Codex asks about the plugin's hook at its next start, and about the hooks that Delias adds at
the start after that. Memory works from then on.

## Build from source

You need Rust 1.92 or later.

```sh
git clone https://github.com/Delias-Labs/Delias.git
cd Delias
cargo build --release
mkdir -p ~/.local/bin
cp target/release/delias ~/.local/bin/
~/.local/bin/delias install
```

On Windows you also need the C++ build tools that Rust's installer offers and
[Strawberry Perl](https://strawberryperl.com). In PowerShell the last three lines are:

```powershell
mkdir -Force ~\.local\bin
copy target\release\delias.exe ~\.local\bin
~\.local\bin\delias.exe install
```

Put the binary in its permanent place before you run `delias install`. The hooks record the
path it runs from, so they break if you move the file later. If `~/.local/bin` is not on your
`PATH`, add it.

## What `delias install` does

1. It registers the MCP server and hooks with Claude Code and Codex. On a Mac and on Windows it
   also registers the server with the Claude desktop app.
2. It starts the daemon.
3. It connects a model to write notes with, and does not ask first: a key it finds in your
   environment, a local model, or your Claude Code if you have a plan. **From then on your
   conversations are sent to that model.** [Models and cost](models.md) says how to choose
   another.
4. If you have no embeddings provider, it offers the local search model, a 471 MB download
   that takes 235 MB on disk. Without a terminal to ask in, it starts the download.
5. It offers to read the sessions already on your machine. It shows the amount first and
   reads nothing from before the install unless you say yes. You can decide later:

```sh
delias history              # read sessions from before the install
delias history --forward    # never read them
```

A later yes covers the sessions that were there at the install. Older conversation that
arrives afterwards, in a fork or from a backup, stays unread. Known limit: a Codex session
that you fork later is read whole, because Codex gives the copied lines the time of the fork.

## After installing

Restart your agent. Sessions that were already open do not get the new tools, and each one
tells you so once.

**Claude Code** gains five MCP tools (`recall`, `remember`, `forget`, `list`, and
`session_mode`), the `/delias:` commands, and a status row under the prompt.

**Codex** gains the same tools and a status line. At its next start it asks about the hooks.
Choose **Review hooks** or **Trust all and continue**.

**The Claude desktop app** gains `recall` and `remember` in its chat after you quit and reopen
it. The chat searches every project, and what it saves belongs to no project. Delias does not
capture the chat itself, because the app keeps those conversations on its servers. The Code
tab of the app is Claude Code and works as above.

**Any other MCP client** can connect to `http://127.0.0.1:5757/mcp` over Streamable HTTP. Build on
these MCP tools: the daemon's other addresses, under `/api`, can change in any version.

## Update

```sh
delias update
```

The command says whether a newer version is out. If you agree, it replaces the binary and
restarts the daemon. Agent sessions that are already open keep the old version until you
restart them. If Homebrew placed the binary, the command has Homebrew replace it, which works
once the new version has reached the tap.

Update with the package manager that you installed with: `brew upgrade delias`, or
`npx @delias-labs/delias@latest install` (`npx.cmd` in PowerShell). After `brew upgrade`, the new version takes over when an agent next
finishes an answer, or at your next command such as `delias search`: whichever comes first restarts
the older daemon. A conversation that the daemon was reading at that moment is read again. If `delias history` was
running, run it once more.

A daemon that takes over in this way keeps the environment of the older one, and with it any provider
key found there. `delias install`, `delias update` and `delias setup` restart the daemon with the
environment of the terminal they run in, and after a stop or a reboot it takes that of the command or
agent that starts it. To have the same key every time, save it with `delias setup --key`.

The daemon looks for a new version once a day and tells you once per version. It installs
nothing by itself unless you ask for that:

```sh
delias update --daily-check false   # never look
delias update --auto true           # install new versions without asking
```

## Verify a download

The workflow that builds a tarball also signs it through GitHub's artifact attestations. The
install script and `delias update` do not check that signature. They compare the file only with
the sha256 published beside it, which shows that the download arrived whole.

To check the signature, use GitHub's CLI and put the tag of your release in `--source-ref`:

```sh
gh attestation verify delias-aarch64-apple-darwin.tar.gz --repo Delias-Labs/Delias --signer-workflow Delias-Labs/Delias/.github/workflows/release.yml --source-ref refs/tags/v0.1.4 --hostname github.com
```

Each tarball holds the binary, its license, and the license texts of the libraries inside it.
Beside it is a software bill of materials, `delias-<target>.cdx.json` in CycloneDX format. It
lists every crate compiled into the binary, with its version and license. It also lists crates
used only during the build and crates behind optional features that are off. To check that it
belongs to the tarball, add the predicate type:

```sh
gh attestation verify delias-aarch64-apple-darwin.tar.gz --repo Delias-Labs/Delias --signer-workflow Delias-Labs/Delias/.github/workflows/release.yml --source-ref refs/tags/v0.1.4 --hostname github.com --predicate-type https://cyclonedx.org/bom
```

A passing check proves that this repository's release workflow built the file for that tag. It
does not prove any of the following:

- that the file is safe from someone who controls this repository, since they can run the
  workflow themselves
- that the code at that tag has no bugs
- that a crate in the bill of materials is safe

## Remove

Remove the hooks and the MCP server together. Hooks left behind while the daemon runs keep
asking your agent to save with a tool that is gone.

Quit your agents first, because a session that starts Delias's MCP server also starts the daemon
again. If you installed the plugin, uninstall it too, or it downloads Delias again.

1. In Claude Code's configuration, run `claude mcp remove delias` and take the Delias hooks
   out of `~/.claude/settings.json`.
2. Run `delias setup --claude-indicator false` and `delias setup --codex-statusline false`.
3. In Codex's configuration, remove `[mcp_servers.delias]` and every table whose name begins with
   `mcp_servers.delias.` from `~/.codex/config.toml`. Codex does not start with only one of them
   left. Then take the Delias hooks out of `~/.codex/hooks.json`.
4. Remove `delias` from `mcpServers` in the settings of the Claude desktop app. On a Mac they are in
   `~/Library/Application Support/Claude/claude_desktop_config.json`. On Windows look for that file in
   `%APPDATA%\Claude` and in
   `%LOCALAPPDATA%\Packages\Claude_pzs8sxrjxfjjc\LocalCache\Roaming\Claude`.
5. Delete the folder `~/.claude/commands/delias`.
6. Stop the daemon with `delias daemon stop`.
7. Delete the store's key while `~/.delias` still exists. **Nobody can read the store without
   this key.** `delias export` saves your memories first, but not the stored conversations.
   - On macOS:
     `security delete-generic-password -s delias -a "$(cd ~/.delias && pwd -P)"`
   - On Linux and Windows, delete the store's file in `~/.config/delias/keys/`. The folder has one file for
     each store, so delete all of it only if you have no other Delias store.
   - If you set `DELIAS_KEY_FILE`, delete that file.
8. Delete `~/.delias` and the binary. On Windows delete every `delias.exe*` in `~/.local/bin`, and take
   that folder out of your `PATH` if nothing else uses it. If a package manager placed it, run
   `brew uninstall delias` or `npm uninstall -g @delias-labs/delias` too.

Step 2 leaves the `tui_extensions_statusline` flag in Codex's configuration. Without a provider
the flag has no effect, and Codex shows its own footer.
