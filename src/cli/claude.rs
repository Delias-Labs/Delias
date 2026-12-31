//! What Delias writes into Claude Code's and Claude Desktop's own files: the MCP
//! entry, the hooks, the commands and the indicator. What the user wrote stays.

use super::files::{read_json, read_object, write_atomic};
use crate::config::Config;
use anyhow::{Context, Result};
use serde_json::json;

/// The commands Claude Code offers as `/delias:<name>`, from
/// `commands/delias/<name>.md`: name, description, the argument it takes, and
/// the body. The prompt hook settles the message before a model sees it
/// (`hook::Typed`); the body is for when the hook could not (no daemon), and
/// asks the agent to do the same another way.
pub(super) const COMMANDS: [(&str, &str, &str, &str); 9] = [
    (
        "work",
        "Make this a work session in Delias",
        "",
        "Call the delias `session_mode` tool with mode work and say the line it returns.",
    ),
    (
        "personal",
        "Make this a personal session in Delias",
        "",
        "Call the delias `session_mode` tool with mode personal and say the line it returns.",
    ),
    (
        "off",
        "Make this a no-record session in Delias (reads memory, keeps nothing)",
        "",
        "Call the delias `session_mode` tool with mode off and say the line it returns.",
    ),
    (
        "rules",
        "Show Delias's rules, those pinned and those waiting for you, with ids",
        "",
        // Never the list itself: what the agent runs, it reads, and the list
        // holds candidates waiting from every mode and every project.
        "Delias could not answer this here. Tell the user to send `/delias:rules` on its own, \
         or to run `delias rules` in a terminal; do not run it yourself.",
    ),
    (
        "pin",
        "Pin a waiting Delias rule, by the id /delias:rules shows",
        "<id>",
        "Run `delias rules --pin $ARGUMENTS` in a shell and show its output as it is.",
    ),
    (
        "forget",
        "Drop a pinned or waiting Delias rule, by the id /delias:rules shows, or all waiting",
        "<id>|waiting",
        "Run `delias rules forget $ARGUMENTS` in a shell and show its output as it is.",
    ),
    (
        "pause",
        "Pause Delias, so nothing said from here on is remembered until you resume",
        "",
        "Run `delias pause` in a shell and show its output as it is.",
    ),
    (
        "resume",
        "Resume Delias remembering after a pause",
        "",
        "Run `delias resume` in a shell and show its output as it is.",
    ),
    (
        "doctor",
        "Check Delias and say what is wrong (repairs only from a terminal)",
        "",
        "Run `delias doctor --report` in a shell and show its output as it is.",
    ),
];

/// Commands as the lines install and doctor print name them.
pub(super) fn command_names(names: &[&str]) -> String {
    format!("/delias:{}", names.join(", :"))
}

/// Write the commands under `claude_dir`, each only where it is missing or
/// not ours as written; nothing else in `commands/` is touched. Claude Code
/// reads them when a session starts. Returns the names of those written.
pub(super) fn install_commands(claude_dir: &std::path::Path) -> Result<Vec<&'static str>> {
    let dir = claude_dir.join("commands").join("delias");
    let mut written = Vec::new();
    for (name, description, argument, body) in COMMANDS {
        let path = dir.join(format!("{name}.md"));
        let hint = match argument {
            "" => String::new(),
            a => format!("argument-hint: {a}\n"),
        };
        // Only the user runs these: the agent pausing every session, or
        // pinning a rule nobody approved, would go round the hook. A mode it
        // may choose when told to.
        let user_only = match crate::mode::Choice::parse(name) {
            Some(_) => "",
            None => "disable-model-invocation: true\n",
        };
        let body = format!("---\ndescription: {description}\n{hint}{user_only}---\n{body}\n");
        if std::fs::read_to_string(&path).is_ok_and(|b| b == body) {
            continue;
        }
        std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        std::fs::write(&path, body).with_context(|| format!("writing {}", path.display()))?;
        written.push(name);
    }
    Ok(written)
}

/// The line Claude Code keeps under the prompt (`❖ delias work · 2 found
/// now · 4 saved this session`, or `◌ delias down`): a mod that asks the
/// daemon every two seconds and adds a row under the user's own status
/// line. Claude Code loads a folder under `skills/` that holds a plugin
/// manifest as a mod, with no settings to edit, when a session starts.
const INDICATOR: [(&str, &str); 3] = [
    (
        ".claude-plugin/plugin.json",
        include_str!("../../assets/indicator/.claude-plugin/plugin.json"),
    ),
    (
        "hooks/hooks.json",
        include_str!("../../assets/indicator/hooks/hooks.json"),
    ),
    (
        "hooks/register.tsx",
        include_str!("../../assets/indicator/hooks/register.tsx"),
    ),
];

/// Where the indicator lives under Claude Code's directory.
pub const INDICATOR_DIR: &str = "skills/delias-indicator";

/// Write the indicator under `claude_dir`, pointed at this home's daemon, each
/// file only where it is missing or differs. Returns how many were written.
pub(super) fn install_indicator(claude_dir: &std::path::Path, config: &Config) -> Result<usize> {
    let dir = claude_dir.join(INDICATOR_DIR);
    let mut written = 0;
    for (name, body) in INDICATOR {
        let body = body
            .replace("http://127.0.0.1:5757", &config.base_url())
            .replace("HOME = ''", &format!("HOME = '{}'", config.home_id()));
        let path = dir.join(name);
        if std::fs::read_to_string(&path).is_ok_and(|b| b == body) {
            continue;
        }
        let parent = path.parent().unwrap_or(&dir);
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
        std::fs::write(&path, body).with_context(|| format!("writing {}", path.display()))?;
        written += 1;
    }
    Ok(written)
}

/// Put Delias's row in Claude Code, or take it out, and remember the choice,
/// so install and doctor never put it back after `false`.
pub fn claude_indicator(config: &Config, on: bool) -> Result<()> {
    let dir = Config::claude_dir();
    match on {
        true => {
            install_indicator(&dir, config)?;
        }
        false => match std::fs::remove_dir_all(dir.join(INDICATOR_DIR)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        },
    }
    config.save_flag("claude_indicator", on)?;
    match on {
        true => println!(
            "· Claude Code shows Delias's row under the prompt from its next session; \
             delias setup --claude-indicator false takes it out"
        ),
        false => println!(
            "· Delias's row is out of Claude Code from its next session; install and doctor \
             leave it that way"
        ),
    }
    Ok(())
}

/// How an agent is told to start our program.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Start {
    /// A line for the shell, which takes leading `NAME=value` words.
    Line,
    /// The same for PowerShell, which only prints a quoted path it is not told
    /// to call.
    PowerShell,
    /// The program and its arguments, with no shell between. Claude Code on
    /// Windows takes Git Bash or PowerShell, whichever is there, and no line
    /// with a quoted path runs in both.
    Directly,
}

impl Start {
    pub(super) const CLAUDE_CODE: Self = match cfg!(windows) {
        true => Self::Directly,
        false => Self::Line,
    };
    pub(super) const CODEX: Self = match cfg!(windows) {
        true => Self::PowerShell,
        false => Self::Line,
    };

    fn hook(self, exe: &str, subcommand: &str) -> serde_json::Value {
        match self {
            Self::Line => {
                let exe = quoted(exe);
                json!({ "type": "command", "command": format!("{exe} hook {subcommand}") })
            }
            Self::PowerShell => {
                let exe = called(exe);
                json!({ "type": "command", "command": format!("{exe} hook {subcommand}") })
            }
            Self::Directly => {
                json!({ "type": "command", "command": exe, "args": ["hook", subcommand] })
            }
        }
    }
}

/// The first Claude Code that gives a hook its arguments (`Start::Directly`).
const TAKES_ARGUMENTS: [u64; 3] = [2, 1, 139];

/// Why the hooks registered with the user's Claude Code do nothing, where it is
/// older than how they are started.
pub(super) fn hooks_do_not_run() -> Option<String> {
    let direct = Start::CLAUDE_CODE == Start::Directly;
    let exe = direct.then(crate::claude_code::binary)?.ok()?;
    let version = crate::update::version_at(&exe, crate::claude_code::LOGIN_DEADLINE);
    takes_no_arguments(&version).then(|| {
        format!(
            "{version} cannot run them: Delias needs 2.1.139 or later. Run `claude update`, \
             then restart Claude Code"
        )
    })
}

/// `version`: `2.1.100 (Claude Code)`.
pub(super) fn takes_no_arguments(version: &str) -> bool {
    let number = version.split_whitespace().next().unwrap_or_default();
    crate::update::version(number).is_some_and(|version| version < TAKES_ARGUMENTS)
}

/// What PowerShell takes for a single quote: the typographic ones too.
const QUOTES: [char; 5] = ['\'', '\u{2018}', '\u{2019}', '\u{201a}', '\u{201b}'];

/// `exe` as PowerShell calls it, whatever the path holds.
fn called(exe: &str) -> String {
    let mut path = String::new();
    for c in exe.chars() {
        path.extend(std::iter::repeat_n(c, 1 + usize::from(QUOTES.contains(&c))));
    }
    format!("& '{path}'")
}

/// `exe` as a Unix shell reads it, whatever the path holds.
fn quoted(exe: &str) -> String {
    let plain = |c: char| c.is_alphanumeric() || "/._-:".contains(c);
    match exe.chars().all(plain) {
        true => exe.into(),
        false => format!("'{}'", exe.replace('\'', r"'\''")),
    }
}

/// Is this one program as a shell is told of it: `called`, or a single word,
/// `quoted` or not?
fn is_program(text: &str) -> bool {
    is_called(text) || !text.is_empty() && word(text) == Some(text.len())
}

/// Is this what `called` writes: with each quote in it doubled?
fn is_called(text: &str) -> bool {
    let Some(path) = (text.strip_prefix("& '")).and_then(|path| path.strip_suffix('\'')) else {
        return false;
    };
    let mut rest = path.chars();
    while let Some(c) = rest.next() {
        if QUOTES.contains(&c) && !rest.next().is_some_and(|c| QUOTES.contains(&c)) {
            return false;
        }
    }
    true
}

/// A hook as one line, whichever way it is written.
fn line(hook: &serde_json::Value) -> Option<String> {
    let mut line = hook["command"].as_str()?.to_string();
    for arg in hook["args"].as_array().into_iter().flatten() {
        line += " ";
        line += arg.as_str().unwrap_or_default();
    }
    Some(line)
}

/// Add our hook commands to Claude Code's `settings.json` or Codex's
/// `hooks.json`, whichever `path` is, leaving every other hook exactly as it
/// was. Returns how many events were added, repointed or rid of a duplicate.
pub(super) fn install_hooks(path: &std::path::Path, exe: &str, start: Start) -> Result<usize> {
    let mut root = read_object(path)?;
    if !root["hooks"].is_null() && !root["hooks"].is_object() {
        anyhow::bail!(
            "\"hooks\" in {} is not an object; left as it is",
            path.display()
        );
    }
    let mut added = 0;

    for (event, _) in crate::hook::EVENTS {
        let v = &root["hooks"][event];
        if !v.is_null() && !v.is_array() {
            anyhow::bail!(
                "\"hooks.{event}\" in {} is not a list; left as it is",
                path.display()
            );
        }
    }
    for (event, subcommand) in crate::hook::EVENTS {
        // Ours is found by its subcommand and repointed where it stands, so a
        // moved binary is updated rather than duplicated, and the group it
        // sits in — a matcher, a user's hook beside it — stays as it was.
        // A later hook of ours that, once repointed, is the same command
        // under the same matcher as one already kept would run it twice, so
        // it goes, and its group with it when it was all the group held.
        // Anything else stays: a second profile's prefix, another matcher.
        let mut kept: Vec<(Option<serde_json::Value>, String)> = Vec::new();
        let mut changed = false;
        if let Some(groups) = root["hooks"].get_mut(event).and_then(|v| v.as_array_mut()) {
            groups.retain_mut(|g| {
                let matcher = g.get("matcher").cloned();
                // `get_mut`, not indexing: indexing a string or number panics,
                // and would turn a `null` group into an object.
                let Some(hooks) = g.get_mut("hooks").and_then(|h| h.as_array_mut()) else {
                    return true;
                };
                let before = hooks.len();
                hooks.retain_mut(|h| {
                    if !is_ours(h, subcommand, exe) {
                        return true;
                    }
                    // Such as one brought from a Mac. No line with this path
                    // runs in both of the shells Claude Code takes here.
                    let bare = h["args"].is_null()
                        && h["command"].as_str().is_some_and(|command| {
                            (command.strip_suffix(&format!(" hook {subcommand}")))
                                .is_some_and(is_program)
                        });
                    if start == Start::Directly && bare {
                        h["args"] = json!(["hook", subcommand]);
                        h["command"] = json!("");
                    }
                    let new = match h["args"].get(0) {
                        Some(first) => (first == "hook").then(|| exe.to_string()),
                        None => h["command"]
                            .as_str()
                            .and_then(|command| repoint(command, exe, subcommand, start)),
                    };
                    if let Some(new) = new.filter(|new| h["command"] != *new) {
                        h["command"] = json!(new);
                        changed = true;
                    }
                    let line = line(h).unwrap_or_default();
                    if kept.iter().any(|(m, l)| *m == matcher && *l == line) {
                        changed = true;
                        return false;
                    }
                    kept.push((matcher.clone(), line));
                    true
                });
                before == 0 || !hooks.is_empty()
            });
        }
        if kept.is_empty() {
            let mut groups = root["hooks"][event].as_array().cloned().unwrap_or_default();
            groups.push(json!({ "hooks": [start.hook(exe, subcommand)] }));
            root["hooks"][event] = json!(groups);
        }
        if kept.is_empty() || changed {
            added += 1;
        }
    }

    if added > 0 {
        write_atomic(path, &root)?;
    }
    Ok(added)
}

/// Whether a hook runs our `hook <subcommand>`: the word before it, quotes
/// aside, is `exe` or a program named `delias`. Only the name, not "delias"
/// anywhere: a user's `delias-notify.sh hook stop` is theirs, and treating
/// it as ours would repoint it at us. A wrapper (`bash -lc 'delias hook
/// stop'`) still counts, so it is not run twice by a hook added beside it.
fn is_ours(hook: &serde_json::Value, subcommand: &str, exe: &str) -> bool {
    let Some(command) = line(hook) else {
        return false;
    };
    let Some(at) = command.find(&format!(" hook {subcommand}")) else {
        return false;
    };
    let program = command[..at]
        .rsplit(char::is_whitespace)
        .next()
        .unwrap_or("")
        .trim_matches(['"', '\'']);
    let name = program.rsplit(['/', '\\']).next().unwrap_or("");
    program == exe || name == "delias" || name == "delias.exe"
}

/// A hook command of ours, `[NAME=value ...] <binary> hook <subcommand>[...]`,
/// with only the binary pointed at `exe`, written as the shell that `start`
/// means reads it: the line may come from another system. The leading
/// assignments are the user's — a second profile's `HOME=... DELIAS_PORT=...` is what sends the
/// hook to that profile's daemon — and so is anything after the subcommand.
/// `None` when it already points there, or when the binary is not one word: a
/// wrapper the user wrote around us is theirs to keep.
///
/// Known limit: assignments brought to Codex on Windows stay as they are, and
/// PowerShell does not read them.
pub(super) fn repoint(command: &str, exe: &str, subcommand: &str, start: Start) -> Option<String> {
    let rest = after_assignments(command);
    let prefix = &command[..command.len() - rest.len()];
    let at = rest.find(&format!(" hook {subcommand}"))?;
    let binary = &rest[..at];
    if !is_program(binary) {
        return None;
    }
    let exe = match start {
        Start::Line => quoted(exe),
        Start::PowerShell => called(exe),
        // A line that Claude Code on Windows gives to one of two shells: the
        // assignments in front are Git Bash's, and `&` is PowerShell's.
        Start::Directly if is_called(binary) => called(exe),
        Start::Directly => quoted(&exe.replace('\\', "/")),
    };
    let new = format!("{prefix}{exe}{}", &rest[at..]);
    (new != command).then_some(new)
}

/// Where the first word of `text` ends, as a shell reads it: a quoted part may
/// hold spaces. `None` where a quote is left open.
fn word(text: &str) -> Option<usize> {
    let mut quote = None;
    let mut rest = text.char_indices();
    while let Some((at, c)) = rest.next() {
        match quote {
            Some(open) if c == open => quote = None,
            Some(_) => {}
            None if c == '\'' || c == '"' => quote = Some(c),
            None if c == '\\' => _ = rest.next(),
            None if c.is_whitespace() => return Some(at),
            None => {}
        }
    }
    quote.is_none().then_some(text.len())
}

/// `command` past its leading `NAME=value` words. The last word is the program,
/// never an assignment.
fn after_assignments(command: &str) -> &str {
    let mut rest = command.trim_start();
    loop {
        let end = word(rest).unwrap_or(rest.len());
        let assigns = rest[..end].split_once('=').is_some_and(|(name, _)| {
            name.starts_with(|c: char| c == '_' || c.is_ascii_alphabetic())
                && name.chars().all(|c| c == '_' || c.is_ascii_alphanumeric())
        });
        if !assigns || end == rest.len() {
            return rest;
        }
        rest = rest[end..].trim_start();
    }
}

/// Claude Desktop's own settings, which its chat reads (its Code tab reads
/// Claude Code's). Only where the app is installed; there is none for Linux.
pub(super) fn desktop_configs() -> Vec<std::path::PathBuf> {
    let folders: &[&str] = if cfg!(target_os = "macos") {
        &["Library/Application Support/Claude"]
    } else if cfg!(windows) {
        // The app from the Store reads a copy of its own, once it has made one.
        &[
            "AppData/Roaming/Claude",
            "AppData/Local/Packages/Claude_pzs8sxrjxfjjc/LocalCache/Roaming/Claude",
        ]
    } else {
        &[]
    };
    let home = crate::os::home().unwrap_or_default();
    let folders = folders.iter().map(|folder| home.join(folder));
    folders
        .filter(|folder| folder.is_dir())
        .map(|folder| folder.join("claude_desktop_config.json"))
        .collect()
}

/// Point the chat's `delias` server at this binary, serving no single
/// project. Everything else in the file is left as it was. Returns whether
/// anything changed.
///
/// The app does not see what a terminal sets, so a new entry says where this
/// Delias is (`env`). One that is there may be another profile's.
pub(super) fn register_desktop(
    path: &std::path::Path,
    exe: &str,
    env: serde_json::Value,
) -> Result<bool> {
    let mut root = read_object(path)?;
    let args = json!(["mcp", "--no-project"]);
    match root.get("mcpServers") {
        None | Some(serde_json::Value::Null) => root["mcpServers"] = json!({}),
        Some(v) if v.is_object() => {}
        Some(_) => anyhow::bail!("mcpServers in {} is not an object", path.display()),
    }
    match root["mcpServers"].get_mut("delias") {
        // Only the command and its arguments are ours: an `env` the user
        // added, or any other key, stays.
        Some(entry) if entry.is_object() => {
            if entry["command"] == exe && entry["args"] == args {
                return Ok(false);
            }
            entry["command"] = json!(exe);
            entry["args"] = args;
        }
        _ => {
            root["mcpServers"]["delias"] = json!({ "command": exe, "args": args });
            if env.as_object().is_some_and(|env| !env.is_empty()) {
                root["mcpServers"]["delias"]["env"] = env;
            }
        }
    }
    write_atomic(path, &root)?;
    Ok(true)
}

/// What to say of the chat's entry when it is not for the Delias of this
/// terminal: it is left alone, because it may be another profile's.
pub(super) fn desktop_elsewhere(
    path: &std::path::Path,
    here: &serde_json::Value,
) -> Option<String> {
    let entry = read_json(path).ok()?["mcpServers"]["delias"].take();
    let other = |name: &str| here.get(name).is_some_and(|v| entry["env"][name] != *v);
    ["DELIAS_PORT", "DELIAS_HOME"]
        .into_iter()
        .any(other)
        .then(|| {
            format!(
                "it uses another Delias, not the one on the port and in the folder \
             set here. To make it use this one, take `delias` out of {} and run `delias install`",
                path.display()
            )
        })
}

pub(super) fn registered_with(path: &std::path::Path, exe: &str) -> Result<bool> {
    let root = read_json(path)?;
    Ok(root
        .pointer("/mcpServers/delias/command")
        .and_then(|c| c.as_str())
        .is_some_and(|c| c == exe))
}

pub(super) fn register_via_cli(exe: &str) -> bool {
    let run = |args: &[&str]| {
        std::process::Command::new("claude")
            .args(args)
            .output()
            .is_ok_and(|o| o.status.success())
    };
    // Drop any stale entry first so re-running install after moving the binary
    // replaces the path instead of failing on a duplicate name.
    run(&["mcp", "remove", "--scope", "user", "delias"]);
    run(&["mcp", "add", "--scope", "user", "delias", "--", exe, "mcp"])
}

pub(super) fn register_via_json(path: &std::path::Path, exe: &str) -> Result<()> {
    let mut root = read_object(path)?;
    match root.pointer_mut("/mcpServers/delias") {
        // An entry already there is repointed, not rewritten: its `env` (a
        // second profile's HOME and port) and any other key are the user's.
        Some(entry) if entry.is_object() => {
            entry["command"] = json!(exe);
            if entry["args"].get(0).and_then(|a| a.as_str()) != Some("mcp") {
                entry["args"] = json!(["mcp"]);
            }
        }
        _ => {
            root["mcpServers"]["delias"] = json!({
                "type": "stdio",
                "command": exe,
                "args": ["mcp"],
            })
        }
    }
    write_atomic(path, &root)
}

/// Whether Claude Code's config lists a `delias` server at all. One that is
/// there is repointed in place: `claude mcp remove` + `add` would write it
/// anew and drop its `env`.
pub(super) fn has_mcp_entry(path: &std::path::Path) -> Result<bool> {
    let root = read_json(path)?;
    Ok(root.pointer("/mcpServers/delias").is_some())
}
