//! New versions: looked for once a day, installed only when the user says so
//! — or, if they turned it on, by themselves.
//!
//! The install itself is the published `install.sh` of the new version, on
//! Windows `install.ps1`, the same script a first install pipes to a shell: one place downloads the
//! binary and checks its sum, not two that can drift apart.

use crate::store::Store;
use anyhow::{Context, Result};
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const REPO: &str = "Delias-Labs/Delias";
/// Meta: "off" stops the daily look for a new version.
pub const CHECK_KEY: &str = "update_check";
/// Meta: "on" installs a new version without asking.
pub const AUTO_KEY: &str = "auto_update";
/// Meta: the newest version found, and when it was looked for.
pub const LATEST_KEY: &str = "latest_version";
pub const CHECKED_AT_KEY: &str = "latest_checked_at";
/// Meta, per version: the user has been told it is out.
pub const TOLD: &str = "update_told:";
/// Meta, per version: an automatic update was started for it, so a failing
/// one is not retried every day.
pub const TRIED: &str = "update_tried:";

/// Where the newest release is described. `DELIAS_UPDATE_URL` points it
/// elsewhere; set empty, nothing is looked up at all (the test suite, and
/// anyone who wants this binary never to reach the network on its own).
fn latest_url() -> Option<String> {
    match std::env::var("DELIAS_UPDATE_URL") {
        Ok(url) if url.is_empty() => None,
        Ok(url) => Some(url),
        Err(_) => Some(format!(
            "https://api.github.com/repos/{REPO}/releases/latest"
        )),
    }
}

/// The newest release's tag, or `None` where looking is turned off or no
/// release is published yet. Sends nothing but the request itself, which
/// names this version.
pub fn latest() -> Result<Option<String>> {
    let Some(url) = latest_url() else {
        return Ok(None);
    };
    let agent: ureq::Agent = crate::net::asking(&url)
        .timeout_global(Some(Duration::from_secs(10)))
        .build()
        .into();
    let response = agent
        .get(&url)
        .header("User-Agent", concat!("delias/", env!("CARGO_PKG_VERSION")))
        .header("Accept", "application/vnd.github+json")
        .call();
    let mut response = match response {
        Err(ureq::Error::StatusCode(404)) => return Ok(None),
        other => other.with_context(|| format!("asking {url}"))?,
    };
    let body: serde_json::Value = response.body_mut().read_json()?;
    Ok(body["tag_name"].as_str().map(str::to_string))
}

/// Is this tag a later version than the one running?
pub fn newer(tag: &str) -> bool {
    is_newer(tag, env!("CARGO_PKG_VERSION"))
}

/// Is this version older than the one this binary is?
pub fn older(version: &str) -> bool {
    is_newer(env!("CARGO_PKG_VERSION"), version)
}

/// This binary by a path that is still good after an upgrade: its real one,
/// links resolved, but the link that Homebrew keeps, whose real path goes with
/// each version. Found once: on Linux a replaced file has no path any more.
pub fn lasting_exe() -> std::io::Result<PathBuf> {
    static EXE: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    if let Some(exe) = EXE.get() {
        return Ok(exe.clone());
    }
    let exe = std::env::current_exe()?;
    let exe = crate::os::real(&exe).unwrap_or(exe);
    let link = homebrew(&exe).map(|prefix| prefix.join(HOMEBREW_LINK));
    let exe = link.filter(|link| link.exists()).unwrap_or(exe);
    Ok(EXE.get_or_init(|| exe).clone())
}

/// What the binary at `exe` says its version is, or nothing within `patience`.
pub fn version_at(exe: &Path, patience: std::time::Duration) -> String {
    let mut asked = std::process::Command::new(exe);
    asked.arg("--version");
    let said = crate::claude_code::run(asked, "", patience, |_| false);
    let (out, _) = said.ok().flatten().unwrap_or_default();
    out.trim().to_string()
}

fn is_newer(tag: &str, current: &str) -> bool {
    match (version(tag), version(current)) {
        (Some(a), Some(b)) => a > b,
        _ => false,
    }
}

/// `v1.2.3`, `1.2.3` or `1.2.3-rc1` as three numbers; anything else is no
/// version, and never newer.
pub fn version(s: &str) -> Option<[u64; 3]> {
    let core = s.trim().trim_start_matches('v').split(['-', '+']).next()?;
    let mut parts = core.split('.').map(|p| p.parse::<u64>().ok());
    let v = [parts.next()??, parts.next()??, parts.next()??];
    parts.next().is_none().then_some(v)
}

fn meta_is(store: &Store, key: &str, value: &str) -> bool {
    store.meta_get(key).ok().flatten().as_deref() == Some(value)
}

pub fn check_on(store: &Store) -> bool {
    !meta_is(store, CHECK_KEY, "off")
}

pub fn auto_on(store: &Store) -> bool {
    meta_is(store, AUTO_KEY, "on")
}

/// The newest version found, if it is newer than this one.
pub fn available(store: &Store) -> Option<String> {
    store
        .meta_get(LATEST_KEY)
        .ok()
        .flatten()
        .filter(|tag| newer(tag))
}

/// Should the user be told now that this version is out? Once per version,
/// and not when it is about to install itself.
pub fn worth_telling(store: &Store) -> Option<String> {
    if !check_on(store) {
        return None;
    }
    let tag = available(store)?;
    // One that installs itself is told about only if installing it was
    // tried and this is still the old version: a failed automatic update
    // would otherwise go unheard.
    if auto_on(store)
        && store
            .meta_get(&format!("{TRIED}{tag}"))
            .ok()
            .flatten()
            .is_none()
    {
        return None;
    }
    let key = format!("{TOLD}{tag}");
    if store.meta_get(&key).ok().flatten().is_some() {
        return None;
    }
    store
        .meta_set(&key, &crate::store::now().to_string())
        .ok()?;
    Some(tag)
}

/// Whether to install this version by itself: once, but each day where
/// Homebrew does it, which may get a version later than it is published.
fn worth_trying(store: &Store, tag: &str, exe: &Path) -> bool {
    let tried = store.meta_get(&format!("{TRIED}{tag}")).ok().flatten();
    tried.is_none() || homebrew(exe).is_some()
}

/// The daemon's side: look once a day, and with automatic updates on, start
/// the install for a version not tried before. The look happens outside the
/// store's lock — it is a request over the network.
pub fn tick(store: &Arc<Mutex<Store>>, log: &std::path::Path) {
    {
        let s = store.lock().unwrap();
        // One that ends with its agent would take the installer along, half
        // done: the look is left to the daemon that replaces it.
        if !check_on(&s) || crate::api_client::is_tied() {
            return;
        }
        let checked = s
            .meta_get(CHECKED_AT_KEY)
            .ok()
            .flatten()
            .and_then(|v| v.parse::<i64>().ok())
            .unwrap_or(0);
        if crate::store::now() - checked < 23 * 3600 {
            return;
        }
    }
    let tag = match latest() {
        Ok(Some(tag)) => tag,
        Ok(None) => {
            // Nothing published counts as a look; a network error does not,
            // and is tried again within the hour.
            store
                .lock()
                .unwrap()
                .meta_set(CHECKED_AT_KEY, &crate::store::now().to_string())
                .ok();
            return;
        }
        Err(e) => {
            tracing::debug!("could not look for a new version: {e:#}");
            return;
        }
    };
    let s = store.lock().unwrap();
    s.meta_set(LATEST_KEY, &tag).ok();
    s.meta_set(CHECKED_AT_KEY, &crate::store::now().to_string())
        .ok();
    if !newer(&tag) || !auto_on(&s) {
        return;
    }
    let exe = lasting_exe().and_then(|exe| crate::os::real(&exe));
    if !worth_trying(&s, &tag, &exe.unwrap_or_default()) {
        return;
    }
    s.meta_set(&format!("{TRIED}{tag}"), &crate::store::now().to_string())
        .ok();
    drop(s);
    tracing::info!("installing Delias {tag} by itself, as set");
    // A process of its own: installing restarts this daemon, and the update
    // has to outlive it.
    let started = lasting_exe().and_then(|exe| {
        let out = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(log)?;
        std::process::Command::new(exe)
            .args(["update", "--yes"])
            .stdin(std::process::Stdio::null())
            .stdout(out.try_clone()?)
            .stderr(out)
            .spawn()
    });
    if let Err(e) = started {
        tracing::warn!("could not start the update to {tag}: {e}");
    }
}

/// The installer's file, and what runs it from its input.
#[cfg(unix)]
const INSTALLER: (&str, &[&str]) = ("install.sh", &["sh", "-s"]);
#[cfg(windows)]
const INSTALLER: (&str, &[&str]) = (
    "install.ps1",
    &[
        "powershell",
        "-NoProfile",
        "-ExecutionPolicy",
        "Bypass",
        "-Command",
        // Whole: read line by line (`-Command -`), a block that spans several
        // lines is not run.
        "iex ([Console]::In.ReadToEnd())",
    ],
);

/// Have the published installer of `tag` replace the binary at `exe`.
fn run_installer(tag: &str, exe: &Path) -> Result<()> {
    let dir = exe
        .parent()
        .context("the running binary has no directory")?
        .to_path_buf();
    let url = std::env::var("DELIAS_INSTALLER_URL").unwrap_or_else(|_| {
        format!(
            "https://raw.githubusercontent.com/{REPO}/{tag}/{}",
            INSTALLER.0
        )
    });
    let agent: ureq::Agent = crate::net::asking(&url)
        .timeout_global(Some(Duration::from_secs(60)))
        .build()
        .into();
    let script = agent
        .get(&url)
        .call()
        .with_context(|| format!("downloading {url}"))?
        .body_mut()
        .read_to_string()?;
    // Over stdin rather than through a file: a predictable name in a shared
    // /tmp is one another user can put a file at first and edit before it
    // runs. The installer reads nothing from stdin itself.
    let mut child = std::process::Command::new(INSTALLER.1[0])
        .args(&INSTALLER.1[1..])
        .env("DELIAS_VERSION", tag)
        .env("DELIAS_BIN_DIR", &dir)
        .env("DELIAS_SKIP_INSTALL", "1")
        // Settings of the user's own that would point it at another release.
        .env_remove("DELIAS_BASE_URL")
        .env_remove("DELIAS_REPO")
        .stdin(std::process::Stdio::piped())
        .spawn()
        .context("running the installer")?;
    child
        .stdin
        .take()
        .context("the installer's stdin")?
        .write_all(script.as_bytes())?;
    if !child.wait()?.success() {
        anyhow::bail!("the installer for {tag} failed; see above for what it did");
    }
    Ok(())
}

/// Homebrew's folder, when the binary at `exe` is one that it placed.
pub fn homebrew(exe: &Path) -> Option<PathBuf> {
    // <prefix>/Cellar/delias/<version>/bin/delias
    let cellar = exe.ancestors().nth(4)?;
    if !cellar.ends_with("Cellar") {
        return None;
    }
    let beside = cellar.parent()?;
    // An older Homebrew keeps it in a folder of its own under the prefix, and
    // some users have moved it to another disk.
    let others = match std::env::var_os("HOMEBREW_PREFIX") {
        Some(own) => vec![PathBuf::from(own)],
        None => ["/opt/homebrew", "/usr/local", "/home/linuxbrew/.linuxbrew"]
            .map(PathBuf::from)
            .to_vec(),
    };
    [Some(beside), beside.parent()]
        .into_iter()
        .flatten()
        .map(Path::to_path_buf)
        .chain(others)
        .find(|prefix| prefix.join(HOMEBREW_LINK).exists())
        .or_else(|| Some(beside.to_path_buf()))
}

/// The link to the version in use, which stays after an upgrade.
const HOMEBREW_LINK: &str = "opt/delias/bin/delias";

/// Homebrew replaces its own file: written over behind its back, it would come
/// back at the next upgrade.
fn run_homebrew(prefix: &Path) -> Result<PathBuf> {
    let brew = prefix.join("bin/brew");
    let run = |args: &[&str]| {
        let ran = std::process::Command::new(&brew).args(args).status();
        ran.with_context(|| format!("running {}", brew.display()))
    };
    // It fails for any tap of the user's that cannot be fetched, with ours
    // up to date all the same; the version placed is looked at afterwards.
    run(&["update"])?;
    if !run(&["upgrade", "delias-labs/tap/delias"])?.success() {
        anyhow::bail!("`brew upgrade delias-labs/tap/delias` failed; see above");
    }
    Ok(prefix.join(HOMEBREW_LINK))
}

/// `delias update`: say whether a newer version is out, and install it when
/// the user agrees (or passed `--yes`).
pub fn run(check: bool, yes: bool) -> Result<()> {
    let current = env!("CARGO_PKG_VERSION");
    let tag = match latest() {
        Ok(Some(tag)) => tag,
        Ok(None) if latest_url().is_none() => {
            println!("· looking for updates is turned off here (DELIAS_UPDATE_URL is empty)");
            return Ok(());
        }
        Ok(None) => {
            println!("· no release is published yet");
            return Ok(());
        }
        Err(e) => anyhow::bail!("could not find out the latest version: {e:#}"),
    };
    if !newer(&tag) {
        println!("· Delias {current} is the latest");
        return Ok(());
    }
    println!("· Delias {tag} is out (this is {current})");
    if check {
        println!("  To install it: delias update");
        return Ok(());
    }
    if !yes {
        if !std::io::stdin().is_terminal() {
            println!(
                "  Not a terminal, so nothing is installed. To install it: delias update --yes"
            );
            return Ok(());
        }
        print!("  Install it now? [Y/n] ");
        std::io::Write::flush(&mut std::io::stdout())?;
        let mut answer = String::new();
        std::io::stdin().read_line(&mut answer)?;
        if answer.trim().to_lowercase().starts_with('n') {
            return Ok(());
        }
    }

    // Replaced where it is: hooks and MCP entries name this path.
    let exe = std::env::current_exe()?;
    let exe = crate::os::real(&exe).unwrap_or(exe);
    let exe = match homebrew(&exe) {
        Some(prefix) => run_homebrew(&prefix)?,
        None => {
            run_installer(&tag, &exe)?;
            exe
        }
    };
    // What is at this path now has to be the version asked for: an installer
    // that placed nothing, or placed it under another name, would otherwise
    // be reported as an update.
    // Its first start may wait for a scanner.
    let placed = version_at(&exe, std::time::Duration::from_secs(120));
    if version(placed.split_whitespace().last().unwrap_or("")) != version(&tag) {
        anyhow::bail!(
            "{tag} was not placed at {}: it reports {}",
            exe.display(),
            placed
        );
    }
    // The new binary registers what it needs and restarts the daemon: this
    // process is the old version and does not know what that is.
    let registered = std::process::Command::new(&exe)
        .args(["install", "--after-update"])
        .status()
        .context("running the new version's install")?;
    if !registered.success() {
        anyhow::bail!("{tag} is in place but its install failed: run `delias install`");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare_as_numbers() {
        assert!(is_newer("v0.2.0", "0.1.0"));
        assert!(is_newer("0.10.0", "0.9.9"), "not compared as text");
        assert!(is_newer("v1.0.0", "0.99.99"));
        assert!(!is_newer("v0.1.0", "0.1.0"));
        assert!(!is_newer("v0.0.9", "0.1.0"));
        assert!(is_newer("v0.2.0-rc1", "0.1.0"));
        assert!(!is_newer("nightly", "0.1.0"), "no version is never newer");
        assert!(!is_newer("v0.2", "0.1.0"));
        assert!(!is_newer("v0.2.0.1", "0.1.0"));
    }

    #[test]
    fn a_version_is_tried_once_but_daily_where_homebrew_may_not_have_it_yet() {
        let store = Store::open(&crate::store::scratch("delias-tried").join("t.db")).unwrap();
        let brew = Path::new("/opt/homebrew/Cellar/delias/0.1.0/bin/delias");
        let own = Path::new("/home/me/.local/bin/delias");
        assert!(worth_trying(&store, "v9.0.0", own));
        store.meta_set(&format!("{TRIED}v9.0.0"), "1").unwrap();
        assert!(!worth_trying(&store, "v9.0.0", own));
        assert!(worth_trying(&store, "v9.0.0", brew));
    }

    #[test]
    fn a_new_version_is_told_once_and_not_when_it_installs_itself() {
        let s = Store::open(&crate::store::scratch("delias-update").join("t.db")).unwrap();
        assert_eq!(worth_telling(&s), None, "nothing found yet");
        s.meta_set(LATEST_KEY, "v999.0.0").unwrap();
        assert_eq!(worth_telling(&s).as_deref(), Some("v999.0.0"));
        assert_eq!(worth_telling(&s), None, "told twice");
        s.meta_set(LATEST_KEY, "v999.1.0").unwrap();
        s.meta_set(AUTO_KEY, "on").unwrap();
        assert_eq!(worth_telling(&s), None, "told about one it installs itself");
        // ...unless installing it was tried and this is still the old one.
        s.meta_set(&format!("{TRIED}v999.1.0"), "1").unwrap();
        assert_eq!(worth_telling(&s).as_deref(), Some("v999.1.0"));
        s.meta_set(LATEST_KEY, "v999.2.0").unwrap();
        s.meta_set(AUTO_KEY, "off").unwrap();
        s.meta_set(CHECK_KEY, "off").unwrap();
        assert_eq!(worth_telling(&s), None, "told with looking turned off");
        s.meta_set(CHECK_KEY, "on").unwrap();
        assert_eq!(worth_telling(&s).as_deref(), Some("v999.2.0"));
        s.meta_set(LATEST_KEY, "v0.0.1").unwrap();
        assert_eq!(available(&s), None, "an older one is not available");
    }
}
