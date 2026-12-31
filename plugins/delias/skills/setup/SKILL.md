---
name: setup
description: Install Delias, the local memory for AI agents, or check and repair an install. Use when the user asks to install, set up, or repair Delias.
---

# Set up Delias

The user asks you so that they do not have to do it themselves. Take every step for them, and keep
your messages short and plain. Run these commands outside your sandbox, if you have one. Write
`~/.local/bin/delias` in full, also to the user, unless `delias` is somewhere else on this machine.
In PowerShell, write `Select-String` in place of `grep`.

1. **Install,** unless `~/.local/bin/delias status | grep daemon:` says that the daemon is running.
   Leave out the first command if the program is there:

   ```sh
   curl -fsSL https://raw.githubusercontent.com/Delias-Labs/Delias/main/install.sh | DELIAS_SKIP_INSTALL=1 sh
   ~/.local/bin/delias install </dev/null
   ```

   In PowerShell on Windows, these two are:

   ```powershell
   $env:DELIAS_SKIP_INSTALL = 1; irm https://raw.githubusercontent.com/Delias-Labs/Delias/main/install.ps1 | iex
   $null | ~/.local/bin/delias.exe install
   ```

   If the user named a model, connect it between the two commands, as
   [Models and cost](https://github.com/Delias-Labs/Delias/blob/main/docs/models.md) says. For a
   local one, do all that "Fully local" there says, and set its variables for every `delias` command
   you run, from the first on. Tell the user about its limit: whenever Delias starts without
   those variables, it takes an API key that is exported or was saved before. Wait if a model takes
   something from the user. If they named none, Delias looks for one itself.

2. **Check** with `~/.local/bin/delias doctor`, which also repairs what it can. The problem in its
   `agent writes` line goes away when the user restarts their agent. Solve any other that is left,
   with the user if you have to, before you say that Delias is ready.
   - If the user named a model and the `extraction` line has another or none, connect theirs as in
     step 1.
   - If they named none and no model is connected, run `~/.local/bin/delias setup`. It finds one or
     lists the choices: offer the user the easiest.
   - Delias reads conversations only in Claude Code and Codex. If you are another agent, tell the
     user that it keeps what you save with its tools. Unless you are the Claude desktop app, also
     add the command `~/.local/bin/delias mcp`, with the full path, to your own MCP servers. A chat
     app adds `--no-project` after it.

3. **Tell the user** in one message:
   - Delias is ready, and which model reads their conversations to write the notes. They can ask you
     for another. If the install said that it downloads a search model, say so, with the size.
   - They have to restart their agent. Codex then asks about Delias's hooks: they choose **Trust all
     and continue**, or **Review hooks** to look first.
   - If `doctor` advises a copy of the store's key, they get it with `~/.local/bin/delias key show`
     in their own terminal.
   - If `~/.local/bin/delias status | grep '"history"'` says `false`, ask whether that model should
     also read the sessions from before the install. Say how many there are and how large, if the
     install said so, and what one stretch costs by Models and cost: a session takes one or more.
     After a yes, run `~/.local/bin/delias history >/dev/null`, in PowerShell `> $null`: it prints
     memories.

Ask before you change a model that is connected, and before `delias setup --claude-code`,
`delias resume`, or `delias relocate`: they change who reads the conversations, may cost money, or
cannot be undone. A key must not go through this chat: give the user the one command that takes it,
to run in their own terminal.
