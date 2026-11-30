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
    let left = home.join(format!("{OLD}.db"));
    if left.exists() && home.join("delias.db").exists() {
        return Some(left);
    }
    let old = base?.join(format!(".{OLD}"));
    let elsewhere = std::fs::canonicalize(&old)
        .is_ok_and(|o| o.is_dir() && std::fs::canonicalize(home).map_or(true, |h| h != o));
    let holds_something = std::fs::read_dir(&old).is_ok_and(|mut d| d.next().is_some());
    (elsewhere && holds_something).then_some(old)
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
