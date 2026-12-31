//! What Delias writes into Codex's own files: the MCP entry, the hooks and the
//! footer. `config.toml` is edited as text, so the rest of it stays as written.

use super::claude::{Start, install_hooks};
use super::files::{read_or_empty, write_text_atomic};
use crate::config::Config;
use anyhow::Result;
use serde_json::json;

/// Register with Codex, when Codex is on this machine: the same MCP server,
/// and the same hooks — its `hooks.json` takes Claude Code's shape and events.
/// Returns whether Codex was found.
pub(super) fn install_codex(
    config: &Config,
    exe: &str,
    agent_writes: Option<bool>,
) -> Result<bool> {
    let home = Config::codex_home();
    if !home.is_dir() {
        return Ok(false);
    }
    let toml = home.join("config.toml");
    match register_codex_mcp(&toml, exe, agent_writes)? {
        true => println!("· registered MCP server in {}", toml.display()),
        false => println!("· Codex MCP server already registered"),
    }
    let hooks = home.join("hooks.json");
    match install_hooks(&hooks, exe, Start::CODEX)? {
        0 => println!("· Codex hooks already registered"),
        n => println!("· registered {n} hooks in {}", hooks.display()),
    }
    match codex_footer_default(config, &home)? {
        Footer::Shown => println!(
            "· Codex's footer shows `◆ delias personal · 2 found now · 4 saved this session` \
             (❖ work, ◇ off, ◌ down) after the items you chose \
             for it (new Codex sessions); to give Codex its own back: \
             delias setup --codex-statusline false"
        ),
        Footer::There => println!("· Codex's footer already shows Delias"),
        Footer::Declined => println!(
            "· Codex's footer left as Codex's own, as you chose (delias setup --codex-statusline \
             true shows Delias there)"
        ),
        Footer::Left(why) => println!("· {why}"),
    }
    Ok(true)
}

/// Point Codex's `[mcp_servers.delias]` at this binary, leaving every other
/// table in `config.toml` as it was. Returns whether anything changed.
///
/// Edited as text, not parsed and written back: a TOML round trip reorders
/// and reformats a file people maintain by hand, comments included.
pub(super) fn register_codex_mcp(
    path: &std::path::Path,
    exe: &str,
    agent_writes: Option<bool>,
) -> Result<bool> {
    let mut text = read_or_empty(path)?;
    // A JSON string is a valid TOML basic string. `writes`: recall and list
    // are marked read-only and run without a prompt — reading your own local
    // memory is the point — while remember and forget ask. `env_vars`:
    // see `CODEX_FORWARDS`; names the user listed there themselves are kept.
    let block = format!(
        "[mcp_servers.delias]\ncommand = {}\nargs = [\"mcp\"]\ndefault_tools_approval_mode = \"writes\"\n\
         env_vars = {}\n",
        serde_json::to_string(exe)?,
        serde_json::to_string(&codex_env_vars(&text))?
    );
    // In the agent-writes mode remember does not ask: the agent is told to
    // save unprompted, and a question before each note is a string of
    // interruptions. Only there: elsewhere the question is what stands
    // between an instruction planted in something the agent read and a note
    // fed into every later session. With the mode unknown (the daemon is
    // down), the table stays as it is.
    let remember = ["mcp_servers", "delias", "tools", "remember"];
    let has = |text: &str| {
        text.lines()
            .any(|l| toml_header(l).is_some_and(|(a, k)| !a && k == remember))
    };
    let want = agent_writes.unwrap_or_else(|| has(&text));
    let mut changed = false;
    if !text.replace("\r\n", "\n").contains(&block) {
        // Missing or stale: our table is written anew where it stands, and
        // only the keys we write are replaced. An `env` the user put in it,
        // or under it as `[mcp_servers.delias.env]`, stays: that is what
        // points a second profile at its own daemon. A key is found bare or
        // quoted, and a value spread over several lines (an array, a `"""`
        // or `'''` string) is followed to its end, ours to be dropped whole,
        // anyone else's to be kept whole without its lines being read as
        // keys or headers. (Known limit: a dotted `mcp_servers.delias.command
        // = ...` written outside the table is not found.)
        let mut out = String::new();
        let (mut inside, mut placed) = (false, false);
        // A value still open from an earlier line, and whether it is ours.
        let (mut open, mut dropping) = ((0, None), false);
        for line in text.split_inclusive('\n') {
            let header = toml_header(line);
            // A header ends brackets that never closed — a broken file, and
            // the tables after it are still the user's — but inside a
            // multi-line string every line is the string's.
            if open.1.is_some() || (open.0 > 0 && header.is_none()) {
                open = still_open(line, open);
                if !dropping {
                    out.push_str(line);
                }
                continue;
            }
            open = (0, None);
            if let Some((array, keys)) = header {
                inside = !array && keys == remember[..2];
                out.push_str(if inside { &block } else { line });
                placed |= inside;
                continue;
            }
            if let Some((key, value)) = line.split_once('=')
                && !line.trim_start().starts_with('#')
            {
                open = still_open(value, (0, None));
                dropping = inside
                    && matches!(
                        unquoted(key.trim()),
                        "command" | "args" | "default_tools_approval_mode" | "env_vars"
                    );
                if dropping {
                    continue;
                }
            }
            out.push_str(line);
        }
        if !placed {
            out = out.trim_end().to_string();
            if !out.is_empty() {
                out.push_str("\n\n");
            }
            out.push_str(&block);
        }
        text = out;
        changed = true;
    }
    if want && !has(&text) {
        text = text.trim_end().to_string();
        text.push_str("\n\n[mcp_servers.delias.tools.remember]\napproval_mode = \"approve\"\n");
        changed = true;
    } else if !want && has(&text) && ours_only(&text, &remember) {
        // That table alone, and only as we wrote it: one the user wrote
        // themselves — say, to let `codex exec` save — is theirs to keep.
        text = without_tables(&text, |k| k == remember);
        changed = true;
    }
    if changed {
        write_text_atomic(path, &text)?;
    }
    Ok(changed)
}

/// What the MCP server has to be handed by name: Codex starts it with almost
/// none of its own environment (checked with 0.172.0), while the hooks get all
/// of it. Without these the two would disagree on the session's mode where the
/// server cannot tell its session, on which daemon and store are in use, and
/// on whose config says that Codex's footer is Delias's; and a daemon the
/// server is first to start would look for the store's key and for Claude
/// Code's sessions in the wrong folders. A name that is not set is passed
/// over, and a value the user gives in `env` wins.
const CODEX_FORWARDS: [&str; 7] = [
    "DELIAS_MODE",
    "DELIAS_HOME",
    "DELIAS_PORT",
    "DELIAS_KEY_FILE",
    "CODEX_HOME",
    "CLAUDE_CONFIG_DIR",
    "XDG_CONFIG_HOME",
];

/// What they are here, for an app that forwards none, and null for one that is
/// not set: not the mode, which is one session's. A folder in full, because the
/// app starts the server in another.
pub(super) fn set_here() -> serde_json::Value {
    let set = |name: &str| {
        let value = std::env::var(name).ok().filter(|v| !v.is_empty())?;
        match name {
            "DELIAS_PORT" | "DELIAS_KEY_FILE" => Some(value),
            _ => Some(std::path::absolute(value).ok()?.to_string_lossy().into()),
        }
    };
    CODEX_FORWARDS
        .iter()
        .filter(|name| **name != "DELIAS_MODE")
        .map(|name| (name.to_string(), json!(set(name))))
        .collect()
}

/// The names in `env_vars` of Codex's `[mcp_servers.delias]`, as the user
/// left them, with ours added where they are missing.
fn codex_env_vars(text: &str) -> Vec<String> {
    let (mut inside, mut value, mut open) = (false, None::<String>, (0, None));
    for line in text.split_inclusive('\n') {
        if let Some(v) = value.as_mut() {
            if open == (0, None) {
                break;
            }
            v.push_str(line);
            open = still_open(line, open);
            continue;
        }
        if let Some((array, keys)) = toml_header(line) {
            inside = !array && keys == ["mcp_servers", "delias"];
        } else if let Some((key, v)) = line.split_once('=')
            && inside
            && !line.trim_start().starts_with('#')
            && unquoted(key.trim()) == "env_vars"
        {
            open = still_open(v, (0, None));
            value = Some(v.to_string());
        }
    }
    // The strings in the array; a name has no quote or `#` in it.
    let mut names: Vec<String> = Vec::new();
    let mut rest = value.unwrap_or_default();
    while let Some(start) = rest.find(['"', '\'', '#']) {
        let q = rest[start..].chars().next().unwrap_or('#');
        let after = &rest[start + 1..];
        let Some(end) = after.find(q).filter(|_| q != '#') else {
            // A comment runs to the end of its line.
            rest = after.split_once('\n').map_or("", |x| x.1).to_string();
            continue;
        };
        names.push(after[..end].to_string());
        rest = after[end + 1..].to_string();
    }
    for ours in CODEX_FORWARDS {
        if !names.iter().any(|n| n == ours) {
            names.push(ours.into());
        }
    }
    names
}

/// Does the table `keys` hold only what Delias writes into it?
fn ours_only(text: &str, keys: &[&str]) -> bool {
    let mut inside = false;
    let mut body = Vec::new();
    for line in text.lines() {
        if let Some((array, k)) = toml_header(line) {
            inside = !array && k == keys;
            continue;
        }
        let line = line.split('#').next().unwrap_or("").trim();
        if inside && !line.is_empty() {
            body.push(line.replace(' ', ""));
        }
    }
    body == ["approval_mode=\"approve\""]
}

/// What Codex's `[tui] status_line_provider` is set to for Delias's footer:
/// the `statusline` tool of the `delias` MCP server (`mcp::STATUSLINE_TOOL`).
const CODEX_PROVIDER: &str = r#"{ server = "delias", tool = "statusline" }"#;

/// Whether Codex's footer is Delias's: `[tui] status_line_provider` names
/// the `delias` server, as `setup --codex-statusline` or Codex's own
/// `/statusline` picker writes it.
pub fn codex_statusline_named(text: &str) -> bool {
    toml_value(text, "tui", "status_line_provider").is_some_and(|v| {
        let v = v.replace(' ', "");
        v.contains(r#"server="delias""#) || v.contains("server='delias'")
    })
}

/// A status line provider of the user's own in Codex's config: one set in
/// `[tui]` that is not Delias's, or any table under
/// `[tui.status_line_provider]`, where adding ours would define it twice.
fn their_provider(text: &str) -> Option<String> {
    toml_value(text, "tui", "status_line_provider")
        .filter(|_| !codex_statusline_named(text))
        .or_else(|| {
            text.lines()
                .find(|l| {
                    toml_header(l).is_some_and(|(_, k)| {
                        k.starts_with(&["tui".into(), "status_line_provider".into()])
                    })
                })
                .map(|l| l.trim().to_string())
        })
}

/// The key a `key = value` line sets, up to its first dot: `tui` for
/// `tui.status_line_provider = …`. `None` for a comment or a header.
fn line_key(line: &str) -> Option<&str> {
    let (k, _) = line.split_once('=')?;
    let k = k.trim();
    if k.starts_with('#') || k.starts_with('[') {
        return None;
    }
    Some(unquoted(k.split('.').next().unwrap_or(k).trim()))
}

/// The raw value of `key` in the one-level table `table`, or of a dotted key
/// under it (`key.x = …`). Known limit: a dotted key outside the table
/// (`tui.status_line_provider = …`) is not found, nor a value spread over
/// several lines.
fn toml_value(text: &str, table: &str, key: &str) -> Option<String> {
    let mut inside = false;
    for line in text.lines() {
        if let Some((array, keys)) = toml_header(line) {
            inside = !array && keys == [table];
        } else if inside && line_key(line) == Some(key) {
            return Some(line.split_once('=')?.1.trim().to_string());
        }
    }
    None
}

/// Whether the top of the file, before any table, sets `table` as a dotted
/// key or an inline table: a `[table]` added after it would define it twice,
/// which Codex refuses.
fn set_above_tables(text: &str, table: &str) -> bool {
    text.lines()
        .take_while(|l| toml_header(l).is_none())
        .any(|l| line_key(l) == Some(table))
}

/// `text` with `key = value` in the one-level table `table`, replacing the
/// key where it stands, adding it under the table's header, or adding the
/// table at the end; with `None`, without the key. Every other line as it
/// was. Same known limit as `toml_value`.
fn set_toml_key(text: &str, table: &str, key: &str, value: Option<&str>) -> String {
    let line_for = |v: &str| format!("{key} = {v}\n");
    let (mut out, mut inside, mut done) = (String::new(), false, false);
    for line in text.split_inclusive('\n') {
        if let Some((array, keys)) = toml_header(line) {
            inside = !array && keys == [table];
            out.push_str(line);
            if inside
                && !done
                && let Some(v) = value
            {
                if !line.ends_with('\n') {
                    out.push('\n');
                }
                out.push_str(&line_for(v));
                done = true;
            }
            continue;
        }
        if !(inside && line_key(line) == Some(key)) {
            out.push_str(line);
        }
    }
    if let (false, Some(v)) = (done, value) {
        out = out.trim_end().to_string();
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str(&format!("[{table}]\n{}", line_for(v)));
    }
    out
}

/// Codex's config with Delias in its footer, or why that is not ours to do:
/// a status line provider of the user's own, which is never replaced, or a
/// `features` or `tui` set above the tables, where adding the table would
/// break the file.
pub(super) fn footer_on(text: &str) -> std::result::Result<String, String> {
    if let Some(theirs) = their_provider(text) {
        return Err(format!(
            "Codex's footer has a status line provider of your own ({theirs}), left as it is"
        ));
    }
    if let Some(flag) = toml_value(text, "features", "tui_extensions_statusline")
        .filter(|v| v.split('#').next().unwrap_or("").trim() != "true")
    {
        return Err(format!(
            "Codex's status line providers are turned off in your config \
             (`tui_extensions_statusline = {flag}`), so its footer was left as it is"
        ));
    }
    if let Some(table) = ["features", "tui"]
        .into_iter()
        .find(|t| set_above_tables(text, t))
    {
        return Err(format!(
            "Codex's config.toml sets `{table}` above its tables, so it was left as it is; \
             to show Delias there, add `tui_extensions_statusline = true` to features and \
             `status_line_provider = {CODEX_PROVIDER}` to tui yourself"
        ));
    }
    Ok(set_toml_key(
        &set_toml_key(text, "features", "tui_extensions_statusline", Some("true")),
        "tui",
        "status_line_provider",
        Some(CODEX_PROVIDER),
    ))
}

/// Codex's config without Delias in its footer: only its provider goes. The
/// feature flag stays, since the user may have set it, and with no provider
/// it leaves Codex's own footer. A provider of the user's own stays.
pub(super) fn footer_off(text: &str) -> String {
    match codex_statusline_named(text) {
        true => set_toml_key(text, "tui", "status_line_provider", None),
        false => text.to_string(),
    }
}

/// What turning Delias's Codex footer on by default did.
pub(super) enum Footer {
    /// Turned on now, or repaired.
    Shown,
    /// Already there.
    There,
    /// The user turned it off (`setup --codex-statusline false`).
    Declined,
    /// Not ours to do, and why (`footer_on`).
    Left(String),
}

/// Turn Delias's line on in Codex's footer, as install and doctor do, unless
/// the user turned it off or the footer is not ours to change.
pub(super) fn codex_footer_default(config: &Config, codex: &std::path::Path) -> Result<Footer> {
    if config.codex_statusline_off() {
        return Ok(Footer::Declined);
    }
    let path = codex.join("config.toml");
    let read = read_or_empty(&path)?;
    match footer_on(&read) {
        Ok(text) if text == read => Ok(Footer::There),
        Ok(text) => {
            write_text_atomic(&path, &text)?;
            Ok(Footer::Shown)
        }
        Err(why) => Ok(Footer::Left(why)),
    }
}

/// Put Delias in Codex's footer, or take it back out, and remember the
/// choice, so install and doctor never turn it back on after `false`.
pub fn codex_statusline(config: &Config, on: bool) -> Result<()> {
    let home = Config::codex_home();
    if !home.is_dir() {
        if on {
            anyhow::bail!("no Codex here: {} does not exist", home.display());
        }
        config.save_flag("codex_statusline", false)?;
        println!(
            "· no Codex here yet; once there is, install and doctor leave its footer as its own"
        );
        return Ok(());
    }
    let path = home.join("config.toml");
    let read = read_or_empty(&path)?;
    let text = match on {
        true => footer_on(&read).map_err(|why| anyhow::anyhow!(why))?,
        false => footer_off(&read),
    };
    if text != read {
        write_text_atomic(&path, &text)?;
    }
    config.save_flag("codex_statusline", on)?;
    match on {
        true => println!(
            "· Codex's footer shows `◆ delias personal · 2 found now · 4 saved this session` \
             (❖ work, ◇ off, ◌ down) after the items you \
             chose for it, from the next Codex session; to give Codex its own back: \
             delias setup --codex-statusline false"
        ),
        false if their_provider(&text).is_some() => println!(
            "· Delias stays out of Codex's footer, which keeps your own status line provider; \
             install and doctor leave it that way"
        ),
        false => println!(
            "· Codex's footer is its own again, from the next Codex session; install and \
             doctor leave it that way"
        ),
    }
    Ok(())
}

/// A TOML key without the quotes around it: `"command"` and `'command'` are
/// `command`.
fn unquoted(key: &str) -> &str {
    for q in ['"', '\''] {
        if let Some(k) = key.strip_prefix(q).and_then(|k| k.strip_suffix(q)) {
            return k;
        }
    }
    key
}

/// What of a value is still open after `line`, starting from `open`: how
/// many `[` and `{`, and the quote of a multi-line string (`"""` or `'''`).
/// Brackets inside strings and anything after a `#` comment do not count.
fn still_open(line: &str, open: (usize, Option<u8>)) -> (usize, Option<u8>) {
    let (mut depth, mut long) = open;
    let mut quote = None; // a one-line string
    let b = line.as_bytes();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        // A run of three to five quotes closes a multi-line string: up to two
        // of them may be its last characters.
        let run = b[i..].iter().take_while(|&&x| x == c).count();
        match (long, quote, c) {
            (Some(b'"'), _, b'\\') => i += 1,
            (Some(q), _, _) if c == q && run >= 3 => {
                long = None;
                i += run - 1;
            }
            (Some(_), _, _) => {}
            (None, Some(q), _) if c == q => quote = None,
            (None, Some(b'"'), b'\\') => i += 1,
            (None, Some(_), _) => {}
            (None, None, b'"' | b'\'') if run >= 3 => {
                long = Some(c);
                i += 2;
            }
            (None, None, b'"' | b'\'') => quote = Some(c),
            (None, None, b'#') => break,
            (None, None, b'[' | b'{') => depth += 1,
            (None, None, b']' | b'}') => depth = depth.saturating_sub(1),
            _ => {}
        }
        i += 1;
    }
    (depth, long)
}

/// `text` without the tables whose keys `drop` picks. Every header ends the
/// table before it — `[[...]]` too, or an array of tables after one of those
/// would be taken out with it.
fn without_tables(text: &str, drop: impl Fn(&[String]) -> bool) -> String {
    let mut kept = String::new();
    let mut dropping = false;
    for line in text.split_inclusive('\n') {
        if let Some((array, keys)) = toml_header(line) {
            dropping = !array && drop(&keys);
        }
        if !dropping {
            kept.push_str(line);
        }
    }
    kept
}

/// The keys of the table a TOML header line opens, and whether it is an
/// array of tables: `[ mcp_servers."delias" ] # note` is `mcp_servers`,
/// `delias`. Quotes are honoured, so `"delias.dev"` is one key and a `#`
/// inside quotes is not a comment. `None` for any line that is not a header.
pub(super) fn toml_header(line: &str) -> Option<(bool, Vec<String>)> {
    let t = line.trim_start();
    let array = t.starts_with("[[");
    let mut rest = t.strip_prefix(if array { "[[" } else { "[" })?.chars();
    let (mut keys, mut key, mut quote) = (Vec::new(), String::new(), None);
    loop {
        let c = rest.next()?;
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            // A basic string's escape: the next character is the key's own.
            (Some('"'), '\\') => key.push(rest.next()?),
            (Some(_), c) => key.push(c),
            (None, '"' | '\'') => quote = Some(c),
            (None, '.') => keys.push(std::mem::take(&mut key)),
            (None, ']') => break,
            (None, c) if c.is_whitespace() => {}
            (None, c) => key.push(c),
        }
    }
    keys.push(key);
    let tail = rest.as_str();
    let tail = if array { tail.strip_prefix(']')? } else { tail };
    let tail = tail.trim_start();
    (tail.is_empty() || tail.starts_with('#')).then_some((array, keys))
}
