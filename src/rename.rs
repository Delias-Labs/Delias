//! Everything that still answers to the product's old name, Noesis, so an
//! install from before the rename carries on without anyone touching it.
//!
//! Known limit: remove one release after the rename — this file,
//! `tests/rename.rs`, and every call into this module.

use std::path::{Path, PathBuf};

/// The old name, as a binary, an MCP server, a plugin and a data directory.
pub const OLD: &str = "noesis";
/// What the old store is copied to before it is moved, inside the data
/// directory so it keeps the store's owner-only permissions.
pub const BACKUP: &str = "backup-before-rename.db";
/// What `noesis …` says before doing what was asked, on stderr.
pub const DEPRECATED: &str =
    "· `noesis` is now `delias`; the old name keeps working until the next release";

/// `NOESIS_X` for `DELIAS_X`, read only when `DELIAS_X` is not set at all.
pub fn old_var_os(name: &str) -> Option<std::ffi::OsString> {
    std::env::var_os(format!("NOESIS_{}", name.strip_prefix("DELIAS_")?))
}

/// The old-named settings in this process's environment, for doctor.
pub fn old_vars_in_use() -> Vec<String> {
    let mut names: Vec<String> = std::env::vars_os()
        .filter_map(|(k, _)| k.into_string().ok())
        .filter(|k| k.starts_with("NOESIS_"))
        .collect();
    names.sort();
    names
}

/// `~/.noesis`, while it is still a directory of its own and `~/.delias`
/// does not exist: an install from before the rename that no daemon of the
/// new name has started on yet. Every process reads its store there until
/// the daemon moves it.
///
/// A `~/.noesis` that is the user's own link to a directory elsewhere counts:
/// the link moves, the directory it names stays where it is.
pub fn unmoved_home(base: &Path) -> Option<PathBuf> {
    let old = base.join(format!(".{OLD}"));
    let is_dir = std::fs::metadata(&old).is_ok_and(|m| m.is_dir());
    let new_missing = std::fs::symlink_metadata(base.join(".delias")).is_err();
    (is_dir && new_missing).then_some(old)
}

/// What of the old name the daemon will never read, for doctor: an old store
/// left beside the new one in `home`, or, for a home found by default
/// (`base` given), a `~/.noesis` directory of its own beside `~/.delias`,
/// made before the move could happen.
pub fn stranded(home: &Path, base: Option<&Path>) -> Option<PathBuf> {
    let store = home.join("delias.db");
    let in_use = |left: &Path| crate::encrypt::holds_store(left, &store);
    let left = home.join(format!("{OLD}.db"));
    if left.exists() && store.exists() && !in_use(&left) {
        return Some(left);
    }
    let old = base?.join(format!(".{OLD}"));
    let elsewhere = std::fs::canonicalize(&old)
        .is_ok_and(|o| o.is_dir() && std::fs::canonicalize(home).map_or(true, |h| h != o));
    let holds_something = std::fs::read_dir(&old).is_ok_and(|mut d| d.next().is_some());
    (elsewhere && holds_something && !in_use(&old)).then_some(old)
}

/// The old store in `home`, while there is no new one beside it.
pub fn old_db(home: &Path) -> Option<PathBuf> {
    let old = home.join(format!("{OLD}.db"));
    (old.exists() && !home.join("delias.db").exists()).then_some(old)
}

/// Whether a daemon of the old name still runs on `home`: its pid file is
/// there and names a live process of that name.
pub fn old_daemon_alive(home: &Path) -> bool {
    std::fs::read_to_string(home.join(format!("{OLD}d.pid"))).is_ok_and(|pid| {
        std::process::Command::new("ps")
            .args(["-p", pid.trim(), "-o", "comm="])
            .output()
            .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains(OLD))
    })
}

/// The daemon's half of the rename, run once it holds the port and before it
/// opens the store, so no other daemon of either name has the store open.
///
/// Inside the home, the old store is copied to `BACKUP` and then renamed with
/// its log. The home itself moves from `~/.noesis` to `~/.delias` only when
/// it was found by default; one named by `DELIAS_HOME` or `NOESIS_HOME` is
/// the user's choice and stays where it is. The old path is left as a link to
/// the new one, for anything that still names it. A second daemon racing this
/// one on another port waits on a lock on the home and then finds the work
/// done; a second start finds nothing to do.
pub fn migrate(home: PathBuf, explicit: bool) -> anyhow::Result<PathBuf> {
    let default_base = home.parent().filter(|_| !explicit);
    let unmoved = default_base.and_then(unmoved_home).as_ref() == Some(&home);
    let old_logs = ["d.log", "d.log.1"]
        .iter()
        .any(|s| home.join(format!("{OLD}{s}")).exists());
    if old_db(&home).is_none() && !old_logs && !unmoved {
        // Nothing to carry over, so no lock to wait on at every start.
        return Ok(default_base.map_or(home.clone(), |b| b.join(".delias")));
    }
    let Ok(dir) = std::fs::File::open(&home) else {
        return Ok(home); // a first install: nothing to carry over
    };
    dir.lock()?;
    rename_files(&home)?;
    if explicit {
        return Ok(home);
    }
    let Some(base) = home.parent() else {
        return Ok(home);
    };
    if unmoved_home(base).as_deref() != Some(home.as_path()) {
        // Moved by a daemon that held the lock before this one.
        return Ok(base.join(".delias"));
    }
    let new = base.join(".delias");
    std::fs::rename(&home, &new)?;
    tracing::info!("moved {} to {}", home.display(), new.display());
    // Only a convenience for what still names the old path: something that
    // recreated it since the move must not stop the daemon starting.
    #[cfg(unix)]
    if let Err(e) = std::os::unix::fs::symlink(&new, &home) {
        tracing::warn!(
            "could not link {} to {}: {e}",
            home.display(),
            new.display()
        );
    }
    Ok(new)
}

fn rename_files(home: &Path) -> anyhow::Result<()> {
    if let Some(old) = old_db(home) {
        let backup = home.join(BACKUP);
        if !backup.exists() {
            // Written aside and renamed: a backup cut short by a crash must
            // not stand in for a whole one at the next start.
            let tmp = home.join(format!("{BACKUP}.tmp"));
            std::fs::remove_file(&tmp).ok();
            let conn = rusqlite::Connection::open(&old)?;
            conn.execute("VACUUM INTO ?1", [tmp.to_string_lossy()])?;
            std::fs::rename(&tmp, &backup)?;
        }
        // Everything in the write-ahead log goes into the file itself, so
        // the file moves alone.
        let conn = rusqlite::Connection::open(&old)?;
        conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
        drop(conn);
        let new = home.join("delias.db");
        std::fs::rename(&old, &new)?;
        for suffix in ["-wal", "-shm"] {
            let (from, to) = (path_with(&old, suffix), path_with(&new, suffix));
            if from.exists() {
                std::fs::rename(from, to)?;
            } else {
                std::fs::remove_file(to).ok();
            }
        }
        tracing::info!(
            "renamed {} to {}, a copy kept as {}",
            old.display(),
            new.display(),
            backup.display()
        );
    }
    // The old log becomes the previous one when the new log already exists,
    // as it does when the daemon was started by a command of the new name.
    for (from, to) in [
        (format!("{OLD}d.log"), &["deliasd.log", "deliasd.log.1"][..]),
        (format!("{OLD}d.log.1"), &["deliasd.log.1"][..]),
    ] {
        let from = home.join(from);
        let free = to.iter().map(|t| home.join(t)).find(|t| !t.exists());
        if let Some(to) = free.filter(|_| from.exists()) {
            std::fs::rename(from, to)?;
        }
    }
    // Left by an old daemon that is gone: this one holds the port.
    std::fs::remove_file(home.join(format!("{OLD}d.pid"))).ok();
    Ok(())
}

fn path_with(path: &Path, suffix: &str) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(suffix);
    PathBuf::from(s)
}

/// Whether this process was started under the old name.
pub fn invoked_as_old() -> bool {
    std::env::args_os().next().is_some_and(|a| {
        is_old_bin(
            &Path::new(&a)
                .file_name()
                .unwrap_or_default()
                .to_string_lossy(),
        )
    })
}

/// A program's file name that is the old binary's.
pub fn is_old_bin(name: &str) -> bool {
    name == OLD || name == format!("{OLD}.exe")
}

/// The binary `install` registers: the running one, under the new name.
/// A binary still called `noesis` is renamed `delias` where it stands, and a
/// `noesis` beside `delias` (one just renamed, or an older version an
/// earlier install placed there) becomes a link to it, so a hook or another
/// profile that names the old path runs this version. A failure here is
/// said and passed over: registering is what install is for.
pub fn settle_binary(exe: PathBuf) -> PathBuf {
    let Some(dir) = exe.parent().map(Path::to_path_buf) else {
        return exe;
    };
    let new = dir.join(format!("delias{}", std::env::consts::EXE_SUFFIX));
    let old = dir.join(format!("{OLD}{}", std::env::consts::EXE_SUFFIX));
    let had_old = std::fs::symlink_metadata(&old).is_ok();
    let mut exe = exe;
    if exe == old {
        match std::fs::rename(&old, &new) {
            Ok(()) => exe = new.clone(),
            Err(e) => {
                println!("· could not rename {} to delias: {e}", old.display());
                return exe;
            }
        }
    }
    let linked = std::fs::read_link(&old).is_ok_and(|t| dir.join(t) == new);
    if exe == new && had_old && !linked {
        #[cfg(unix)]
        {
            // Beside it and renamed over: two installs at once must not
            // trip over each other's half-made link.
            let tmp = dir.join(format!(".{OLD}-link-{}", std::process::id()));
            std::fs::remove_file(&tmp).ok();
            if let Err(e) = std::os::unix::fs::symlink("delias", &tmp)
                .and_then(|()| std::fs::rename(&tmp, &old))
            {
                std::fs::remove_file(&tmp).ok();
                println!("· could not point {} at delias: {e}", old.display());
            }
        }
    }
    exe
}

/// A hook's leading `NAME=value` words with the old prefix renamed:
/// `HOME=/w NOESIS_PORT=5758 ` becomes `HOME=/w DELIAS_PORT=5758 `. Only a
/// name at the start of a word outside quotes is one.
pub fn new_assignments(prefix: &str) -> String {
    let mut out = String::with_capacity(prefix.len());
    let mut quote = None;
    let mut word_start = true;
    let mut rest = prefix;
    while let Some(c) = rest.chars().next() {
        if quote.is_none() && word_start && rest.starts_with("NOESIS_") {
            out.push_str("DELIAS_");
            rest = &rest["NOESIS_".len()..];
            word_start = false;
            continue;
        }
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None if c == '\'' || c == '"' => quote = Some(c),
            None => {}
        }
        word_start = quote.is_none() && c.is_whitespace();
        out.push(c);
        rest = &rest[c.len_utf8()..];
    }
    out
}

/// An MCP server entry's `env` with the old prefix renamed. A key already
/// given under the new name wins, as it does when read.
fn new_env(entry: &mut serde_json::Value) {
    let Some(env) = entry.get_mut("env").and_then(|e| e.as_object_mut()) else {
        return;
    };
    let old: Vec<String> = env
        .keys()
        .filter(|k| k.starts_with("NOESIS_"))
        .cloned()
        .collect();
    for key in old {
        let value = env.remove(&key).unwrap_or_default();
        let new = format!("DELIAS_{}", &key["NOESIS_".len()..]);
        env.entry(new).or_insert(value);
    }
}

/// A JSON config's old `mcpServers.noesis` entry, made the `delias` one with
/// its env and keys, or dropped when a `delias` entry is already there:
/// never both. Returns whether anything changed.
pub fn adopt_mcp_entry(root: &mut serde_json::Value) -> bool {
    let Some(servers) = root.get_mut("mcpServers").and_then(|s| s.as_object_mut()) else {
        return false;
    };
    let Some(mut entry) = servers.remove(OLD) else {
        return false;
    };
    if !servers.contains_key("delias") {
        new_env(&mut entry);
        servers.insert("delias".into(), entry);
    }
    true
}

/// Claude Code settings with every permission rule for the old server's
/// tools (`mcp__noesis`, `mcp__noesis__*`, `mcp__noesis__remember`) in
/// `allow`, `ask` and `deny` renamed for the new server's, so a "don't ask
/// again" carries over; dropped instead where the new rule is already in
/// the same list. Everything else is left as it was. Returns how many
/// rules changed.
pub fn adopt_permission_rules(root: &mut serde_json::Value) -> usize {
    let mut changed = 0;
    for list in ["allow", "ask", "deny"] {
        let Some(rules) = root
            .pointer_mut(&format!("/permissions/{list}"))
            .and_then(|l| l.as_array_mut())
        else {
            continue;
        };
        let before = rules.clone();
        rules.retain_mut(|rule| {
            let Some(new) = rule.as_str().and_then(new_rule) else {
                return true;
            };
            changed += 1;
            let keep = !before.iter().any(|b| b.as_str() == Some(new.as_str()));
            *rule = new.into();
            keep
        });
    }
    changed
}

fn new_rule(rule: &str) -> Option<String> {
    let rest = rule.strip_prefix(&format!("mcp__{OLD}"))?;
    (rest.is_empty() || rest.starts_with("__")).then(|| format!("mcp__delias{rest}"))
}

/// Whether a JSON config still has the old entry.
pub fn has_old_mcp_entry(root: &serde_json::Value) -> bool {
    root.pointer(&format!("/mcpServers/{OLD}")).is_some()
}

/// Codex's `config.toml` with every `[mcp_servers.noesis…]` table renamed
/// `[mcp_servers.delias…]`, env names inside them included, so the approval
/// settings and env move with the server; or dropped when a `delias` table
/// is already there. Everything else is left byte for byte.
pub fn codex_tables(text: &str) -> String {
    let ours = |keys: &[String], name: &str| {
        keys.len() >= 2 && keys[0] == "mcp_servers" && keys[1] == name
    };
    let has = |name: &str| {
        text.lines()
            .any(|l| crate::cli::toml_header(l).is_some_and(|(_, k)| ours(&k, name)))
    };
    if !has(OLD) {
        return text.to_string();
    }
    if has("delias") {
        return crate::cli::without_tables(text, |k| ours(k, OLD));
    }
    let mut out = String::with_capacity(text.len());
    let mut inside = false;
    for line in text.split_inclusive('\n') {
        if let Some((array, keys)) = crate::cli::toml_header(line) {
            inside = ours(&keys, OLD);
            if inside {
                let mut keys = keys;
                keys[1] = "delias".into();
                let keys: Vec<String> = keys.iter().map(|k| toml_key(k)).collect();
                let (open, close) = if array { ("[[", "]]") } else { ("[", "]") };
                out.push_str(&format!("{open}{}{close}\n", keys.join(".")));
                continue;
            }
        }
        out.push_str(&if inside {
            toml_env_names(line)
        } else {
            line.to_string()
        });
    }
    out
}

fn toml_key(key: &str) -> String {
    if !key.is_empty()
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        key.to_string()
    } else {
        serde_json::to_string(key).unwrap_or_default()
    }
}

/// A line of one of our tables with each old-named key renamed: one that
/// starts the line, or follows `{` or `,` in an inline table, and is followed
/// by `=`. A value that merely mentions the old prefix is left alone.
fn toml_env_names(line: &str) -> String {
    let b = line.as_bytes();
    let mut out = String::with_capacity(line.len());
    let mut last = 0;
    let mut at = 0;
    while let Some(i) = line[at..].find("NOESIS_").map(|i| i + at) {
        at = i + "NOESIS_".len();
        let before = line[..i].trim_end_matches(['"', '\'']).trim_end();
        let starts_key = before.is_empty() || before.ends_with('{') || before.ends_with(',');
        let mut j = at;
        while j < b.len() && (b[j].is_ascii_alphanumeric() || b[j] == b'_') {
            j += 1;
        }
        let after = line[j..].trim_start_matches(['"', '\'']).trim_start();
        if starts_key && after.starts_with('=') {
            out.push_str(&line[last..i]);
            out.push_str("DELIAS_");
            last = at;
        }
    }
    out.push_str(&line[last..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hook_prefix_keeps_everything_but_the_old_names() {
        assert_eq!(
            new_assignments("HOME=/w NOESIS_PORT=5758 "),
            "HOME=/w DELIAS_PORT=5758 "
        );
        assert_eq!(
            new_assignments("A='x NOESIS_PORT=1' NOESIS_HOME=\"/a b\"  "),
            "A='x NOESIS_PORT=1' DELIAS_HOME=\"/a b\"  "
        );
        assert_eq!(new_assignments("MY_NOESIS_X=1 "), "MY_NOESIS_X=1 ");
    }

    #[test]
    fn an_old_mcp_entry_becomes_the_new_one_with_its_env() {
        let mut root = serde_json::json!({"mcpServers": {
            "noesis": {"command": "/x/noesis", "env": {"HOME": "/w", "NOESIS_PORT": "5758"}, "timeout": 9},
            "other": {}}});
        assert!(adopt_mcp_entry(&mut root));
        assert_eq!(
            root["mcpServers"],
            serde_json::json!({"other": {}, "delias": {"command": "/x/noesis",
                "env": {"HOME": "/w", "DELIAS_PORT": "5758"}, "timeout": 9}})
        );
        assert!(!adopt_mcp_entry(&mut root), "nothing left to adopt");

        let mut both = serde_json::json!({"mcpServers": {"noesis": {"command": "a"}, "delias": {"command": "b"}}});
        assert!(adopt_mcp_entry(&mut both));
        assert_eq!(
            both["mcpServers"],
            serde_json::json!({"delias": {"command": "b"}})
        );
    }

    #[test]
    fn codex_tables_move_with_their_env_and_approvals() {
        let text = "model = \"x\"\n\n[mcp_servers.noesis] # mine\ncommand = \"/old\"\nenv = { NOESIS_PORT = \"5758\", A = \"NOESIS_X=1\" }\n\n\
                    [mcp_servers.noesis.env]\nNOESIS_HOME = \"/w\"\n\n[mcp_servers.'noesis'.tools.remember]\napproval_mode = \"approve\"\nnote = \"mine\"\n\n\
                    [mcp_servers.figma]\nNOESIS_PORT = \"1\"\n";
        assert_eq!(
            codex_tables(text),
            "model = \"x\"\n\n[mcp_servers.delias]\ncommand = \"/old\"\nenv = { DELIAS_PORT = \"5758\", A = \"NOESIS_X=1\" }\n\n\
             [mcp_servers.delias.env]\nDELIAS_HOME = \"/w\"\n\n[mcp_servers.delias.tools.remember]\napproval_mode = \"approve\"\nnote = \"mine\"\n\n\
             [mcp_servers.figma]\nNOESIS_PORT = \"1\"\n"
        );
        let both = "[mcp_servers.delias]\ncommand = \"/n\"\n\n[mcp_servers.noesis]\ncommand = \"/o\"\n\n[mcp_servers.noesis.env]\nA = \"1\"\n\n[x]\n";
        assert_eq!(
            codex_tables(both),
            "[mcp_servers.delias]\ncommand = \"/n\"\n\n[x]\n"
        );
        assert_eq!(codex_tables("[a]\n"), "[a]\n");
    }
}
