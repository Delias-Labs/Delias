//! An install from before the rename, when the product was called Noesis,
//! carries on under the new name without anyone touching it.
//!
//! Known limit: remove one release after the rename, with `src/rename.rs`.

use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_delias");

fn free_port() -> u16 {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    l.local_addr().unwrap().port()
}

mod common;

fn scratch(name: &str) -> PathBuf {
    common::scratch(&format!("delias-rename-{name}"))
}

/// The binary with nothing from the developer's shell but what is given:
/// a stray `NOESIS_*` or key there would decide what these tests see.
fn command(exe: &Path, home: &Path, env: &[(&str, &str)]) -> Command {
    let mut c = Command::new(exe);
    c.env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", home)
        .env("DELIAS_KEY_FILE", key_file())
        .env("DELIAS_MODEL_URL", "")
        .env("DELIAS_LOCAL_URL", "")
        .env("DELIAS_CLAUDE", "")
        .env("DELIAS_UPDATE_URL", "")
        .envs(env.iter().copied())
        .stdin(std::process::Stdio::null());
    c
}

struct Daemon {
    child: Child,
    port: u16,
}

impl Daemon {
    fn start(home: &Path, env: &[(&str, &str)], port: u16) -> Self {
        let child = command(Path::new(BIN), home, env)
            .args(["daemon", "run"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let d = Self { child, port };
        let deadline = Instant::now() + Duration::from_secs(20);
        while get(port, "/api/health").is_none() {
            assert!(Instant::now() < deadline, "no daemon on port {port}");
            std::thread::sleep(Duration::from_millis(100));
        }
        d
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        post(self.port, "/api/shutdown");
        // Killed if it is still there: a daemon that answered on another
        // port than the one asked about never gets the shutdown.
        let deadline = Instant::now() + Duration::from_secs(5);
        while self.child.try_wait().ok().flatten().is_none() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        self.child.kill().ok();
        self.child.wait().ok();
    }
}

fn get(port: u16, path: &str) -> Option<serde_json::Value> {
    ureq::get(format!("http://127.0.0.1:{port}{path}"))
        .call()
        .ok()?
        .body_mut()
        .read_json()
        .ok()
}

fn post(port: u16, path: &str) {
    ureq::post(format!("http://127.0.0.1:{port}{path}"))
        .send_json(serde_json::json!({}))
        .ok();
}

/// One key for every store these tests make, never the login Keychain, and
/// under the target directory rather than `$TMPDIR`, which a run leaves empty.
fn key_file() -> PathBuf {
    Path::new(env!("CARGO_TARGET_TMPDIR")).join("rename.key")
}

/// The ids in a store: the old one and the backup in plaintext as they were
/// left, the store in use encrypted by the daemon that moved it.
fn ids(db: &Path) -> Vec<String> {
    let conn = if delias::encrypt::is_plaintext(db) {
        rusqlite::Connection::open(db).unwrap()
    } else {
        delias::store::Store::open_keyed(db, &delias::encrypt::Place::File(key_file()))
            .unwrap()
            .conn
    };
    let mut q = conn.prepare("SELECT id FROM memories ORDER BY id").unwrap();
    q.query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

/// An old store: the v14 fixture, plus one memory still in the write-ahead
/// log, as a daemon that died without checkpointing leaves it.
fn old_store(dir: &Path) -> Vec<String> {
    std::fs::create_dir_all(dir).unwrap();
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/v14/delias.db");
    std::fs::copy(fixture, dir.join("noesis.db")).unwrap();
    let mut store = delias::store::Store::open_keyed(
        &dir.join("noesis.db"),
        &delias::encrypt::Place::File(key_file()),
    )
    .unwrap();
    let row = serde_json::json!({
        "id": "00000000-0000-7000-8000-000000000999", "type": "semantic",
        "content": "Only in the log.", "subject": null, "project": null, "agent": "claude",
        "session_id": null, "source": "import", "source_ref": null, "confidence": 0.9,
        "status": "active", "superseded_by": null, "version": 1, "event_at": null,
        "created_at": 1767225600, "updated_at": 1767225600, "embedded": 0,
        "corroborations": 0, "said_at": 1767225600,
    });
    store
        .import(&[serde_json::from_value(row).unwrap()])
        .unwrap();
    // Never closed, so never checkpointed: the row stays in noesis.db-wal.
    std::mem::forget(store);
    assert!(dir.join("noesis.db-wal").exists());
    std::fs::write(dir.join("noesisd.log"), "said by the old daemon\n").unwrap();
    let want = ids(&dir.join("noesis.db"));
    assert!(want.contains(&"00000000-0000-7000-8000-000000000999".to_string()));
    want
}

/// `~/.noesis` becomes `~/.delias` at the first daemon start: the same
/// memories, a copy of the old store kept, the old path a link to the new
/// one, and a second start changes nothing.
#[test]
fn an_old_home_moves_at_the_first_start_and_never_again() {
    let home = scratch("home");
    let (old, new) = (home.join(".noesis"), home.join(".delias"));
    let want = old_store(&old);
    let port = free_port();
    let env = [("DELIAS_PORT", &*port.to_string())];

    let listed = {
        let _d = Daemon::start(&home, &env, port);
        get(port, "/api/memories?limit=500").unwrap()
    };
    assert!(
        listed.to_string().contains("Only in the log."),
        "the row in the log was lost: {listed}"
    );
    assert_eq!(ids(&new.join("delias.db")), want, "not the same memories");
    assert_eq!(
        ids(&new.join("backup-before-rename.db")),
        want,
        "no whole backup"
    );
    assert!(!new.join("noesis.db").exists());
    assert_eq!(
        std::fs::read_link(&old).unwrap(),
        new,
        "no link from the old path"
    );
    assert!(
        std::fs::read_to_string(new.join("deliasd.log"))
            .unwrap()
            .contains("said by the old daemon")
    );

    let backup = std::fs::metadata(new.join("backup-before-rename.db"))
        .unwrap()
        .modified()
        .unwrap();
    {
        let _d = Daemon::start(&home, &env, port);
    }
    assert_eq!(ids(&new.join("delias.db")), want);
    assert_eq!(
        std::fs::metadata(new.join("backup-before-rename.db"))
            .unwrap()
            .modified()
            .unwrap(),
        backup,
        "the second start wrote the backup again"
    );
    assert_eq!(std::fs::read_link(&old).unwrap(), new);
}

/// A home the user named is used where it is: its store is renamed inside
/// it, with the same backup, and nothing is moved or linked.
#[test]
fn a_home_named_by_the_user_stays_where_it_is() {
    let home = scratch("named");
    let dir = home.join("profile");
    let want = old_store(&dir);
    // As a command of the new name leaves it when it starts the daemon.
    std::fs::write(dir.join("deliasd.log"), "").unwrap();
    let port = free_port();
    let named = dir.to_string_lossy().into_owned();
    {
        let _d = Daemon::start(
            &home,
            &[("NOESIS_HOME", &named), ("DELIAS_PORT", &port.to_string())],
            port,
        );
    }
    assert_eq!(ids(&dir.join("delias.db")), want);
    assert_eq!(ids(&dir.join("backup-before-rename.db")), want);
    assert!(
        !home.join(".delias").exists(),
        "made a default home as well"
    );
    assert!(
        std::fs::read_to_string(dir.join("deliasd.log.1"))
            .unwrap()
            .contains("said by the old daemon"),
        "the old log was not kept as the previous one"
    );
    assert!(
        std::fs::symlink_metadata(&dir).unwrap().is_dir(),
        "moved it"
    );
}

fn doctor(home: &Path, port: u16) -> String {
    let out = command(Path::new(BIN), home, &[("DELIAS_PORT", &port.to_string())])
        .arg("doctor")
        .output()
        .unwrap();
    post(port, "/api/shutdown");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// A `~/.noesis` that is the user's own link to a directory elsewhere moves
/// as a directory would: the store is carried over where it lives, and
/// doctor then names the backup.
#[cfg(unix)]
#[test]
fn an_old_home_that_is_a_link_moves_too() {
    let home = scratch("linked");
    let elsewhere = home.join("volume/store");
    let want = old_store(&elsewhere);
    std::os::unix::fs::symlink(&elsewhere, home.join(".noesis")).unwrap();
    let port = free_port();
    {
        let _d = Daemon::start(&home, &[("DELIAS_PORT", &port.to_string())], port);
    }
    assert_eq!(ids(&elsewhere.join("delias.db")), want, "not carried over");
    assert_eq!(
        std::fs::canonicalize(home.join(".delias")).unwrap(),
        std::fs::canonicalize(&elsewhere).unwrap()
    );
    let said = doctor(&home, port);
    assert!(
        said.contains("backup-before-rename.db is a full copy"),
        "{said}"
    );
    assert!(!said.contains("never read"), "{said}");
}

/// A `~/.delias` made before any daemon moved `~/.noesis` leaves the old
/// store unread, and doctor says so rather than showing an empty memory.
#[test]
fn doctor_names_an_old_store_that_is_never_read() {
    let home = scratch("stranded");
    old_store(&home.join(".noesis"));
    std::fs::create_dir_all(home.join(".delias")).unwrap();
    let said = doctor(&home, free_port());
    let line = said.lines().find(|l| l.contains("never read"));
    assert!(line.is_some_and(|l| l.contains(".noesis")), "{said}");
    assert!(
        home.join(".noesis/noesis.db").exists(),
        "touched the old store"
    );
}

/// Nor does it name one that is read after all, through a link to it.
#[test]
fn doctor_does_not_advise_removing_an_old_store_that_is_in_use() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/v14/delias.db");
    for (i, used) in [
        ".delias/noesis.db",
        ".delias/backup-before-rename.db",
        ".noesis/noesis.db",
    ]
    .iter()
    .enumerate()
    {
        let home = scratch(&format!("linked-{i}"));
        let used = home.join(used);
        for dir in [used.parent().unwrap(), &home.join(".delias")] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::copy(&fixture, &used).unwrap();
        std::os::unix::fs::symlink(&used, home.join(".delias/delias.db")).unwrap();
        let said = doctor(&home, free_port());
        assert!(said.contains("· encryption     "), "{said}");
        for advice in ["never read", "delete it", "remove it"] {
            assert!(!said.contains(advice), "{}: {said}", used.display());
        }
    }
}

/// `NOESIS_PORT` alone still picks the port; `DELIAS_PORT` beside it wins.
#[test]
fn the_old_port_setting_works_and_the_new_one_wins() {
    let home = scratch("port");
    let (old, new) = (free_port(), free_port());
    {
        let _d = Daemon::start(&home, &[("NOESIS_PORT", &old.to_string())], old);
    }
    {
        let _d = Daemon::start(
            &home,
            &[
                ("NOESIS_PORT", &old.to_string()),
                ("DELIAS_PORT", &new.to_string()),
            ],
            new,
        );
        assert!(get(old, "/api/health").is_none(), "the old name won");
    }
}

/// A daemon that cannot take the port, because one of the old name still
/// holds it, leaves the old home exactly as it was: the store is moved only
/// by the daemon that is the only one with it open.
#[test]
fn a_daemon_that_cannot_take_the_port_moves_nothing() {
    let home = scratch("busy");
    let old = home.join(".noesis");
    old_store(&old);
    let held = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = held.local_addr().unwrap().port().to_string();
    let status = command(Path::new(BIN), &home, &[("DELIAS_PORT", &port)])
        .args(["daemon", "run"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(!status.success());
    assert!(
        std::fs::symlink_metadata(&old).unwrap().is_dir(),
        "moved it"
    );
    assert!(old.join("noesis.db").exists(), "renamed the store");
    assert!(!home.join(".delias").exists());
}

const EVENTS: [(&str, &str); 6] = [
    ("SessionStart", "session-start"),
    ("UserPromptSubmit", "prompt"),
    ("PostToolUse", "tool-done"),
    ("PreCompact", "pre-compact"),
    ("Stop", "stop"),
    ("SessionEnd", "session-end"),
];

fn hooks_naming(binary: &str, prefix: &str) -> serde_json::Value {
    let mut hooks = serde_json::Map::new();
    for (event, sub) in EVENTS {
        hooks.insert(
            event.into(),
            serde_json::json!([{"hooks": [{"type": "command", "command": format!("{prefix}{binary} hook {sub}")}]}]),
        );
    }
    serde_json::json!({ "hooks": hooks })
}

fn read_json(path: &Path) -> serde_json::Value {
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn desktop(home: &Path) -> PathBuf {
    home.join("Library/Application Support/Claude/claude_desktop_config.json")
}

/// Everything an install from before the rename registered, the way a
/// second profile has it: hooks with a `HOME=… NOESIS_PORT=…` prefix, MCP
/// entries carrying the same as env, Codex's approval for remember with a
/// key of the user's own in it.
fn old_registrations(home: &Path, old_binary: &str) {
    let prefix = "HOME=/w NOESIS_PORT=5758 ";
    std::fs::create_dir_all(home.join(".claude")).unwrap();
    std::fs::create_dir_all(home.join(".codex")).unwrap();
    let hooks = hooks_naming(old_binary, prefix).to_string();
    std::fs::write(home.join(".claude/settings.json"), &hooks).unwrap();
    std::fs::write(home.join(".codex/hooks.json"), &hooks).unwrap();
    std::fs::write(
        home.join(".claude.json"),
        serde_json::json!({"mcpServers": {"noesis": {"type": "stdio", "command": old_binary,
            "args": ["mcp"], "env": {"HOME": "/w", "NOESIS_PORT": "5758"}, "timeout": 9}}})
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        home.join(".codex/config.toml"),
        format!(
            "[mcp_servers.noesis]\ncommand = {old_binary:?}\nargs = [\"mcp\"]\ndefault_tools_approval_mode = \"writes\"\n\n\
             [mcp_servers.noesis.env]\nNOESIS_PORT = \"5758\"\n\n\
             [mcp_servers.noesis.tools.remember]\napproval_mode = \"approve\"\nnote = \"mine\"\n\n\
             [mcp_servers.other]\ncommand = \"x\"\n"
        ),
    )
    .unwrap();
    std::fs::create_dir_all(desktop(home).parent().unwrap()).unwrap();
    std::fs::write(
        desktop(home),
        serde_json::json!({"mcpServers": {"noesis": {"command": old_binary,
            "args": ["mcp", "--no-project"], "env": {"NOESIS_PORT": "5758"}}}})
        .to_string(),
    )
    .unwrap();
}

/// What `old_registrations` must have become: only `delias` entries, at
/// `exe`, with the prefix and env kept and their old names renamed.
fn assert_moved(home: &Path, exe: &str) {
    let want = hooks_naming(exe, "HOME=/w DELIAS_PORT=5758 ");
    assert_eq!(read_json(&home.join(".claude/settings.json")), want);
    assert_eq!(read_json(&home.join(".codex/hooks.json")), want);
    assert_eq!(
        read_json(&home.join(".claude.json"))["mcpServers"],
        serde_json::json!({"delias": {"type": "stdio", "command": exe, "args": ["mcp"],
            "env": {"HOME": "/w", "DELIAS_PORT": "5758"}, "timeout": 9}})
    );
    let toml = std::fs::read_to_string(home.join(".codex/config.toml")).unwrap();
    assert!(
        !toml.contains("noesis") && !toml.contains("NOESIS"),
        "{toml}"
    );
    assert_eq!(toml.matches("[mcp_servers.delias]").count(), 1, "{toml}");
    assert!(
        toml.contains(&format!("[mcp_servers.delias]\ncommand = {exe:?}\n")),
        "{toml}"
    );
    assert!(
        toml.contains("[mcp_servers.delias.env]\nDELIAS_PORT = \"5758\"\n"),
        "{toml}"
    );
    assert!(
        toml.contains(
            "[mcp_servers.delias.tools.remember]\napproval_mode = \"approve\"\nnote = \"mine\"\n"
        ),
        "{toml}"
    );
    assert!(
        toml.contains("[mcp_servers.other]\ncommand = \"x\"\n"),
        "{toml}"
    );
    if cfg!(target_os = "macos") {
        assert_eq!(
            read_json(&desktop(home))["mcpServers"],
            serde_json::json!({"delias": {"command": exe, "args": ["mcp", "--no-project"],
                "env": {"DELIAS_PORT": "5758"}}})
        );
    }
}

fn install(exe: &Path, home: &Path) -> std::process::Output {
    let port = free_port();
    let out = command(exe, home, &[("DELIAS_PORT", &port.to_string())])
        .arg("install")
        .output()
        .unwrap();
    post(port, "/api/shutdown");
    assert!(
        out.status.success(),
        "install failed: {}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    out
}

/// `delias install` over an install of the old name leaves only `delias`
/// hooks and MCP entries, in Claude Code, Codex and the Desktop chat, each
/// keeping the user's prefix, env and keys with the old names renamed; and
/// the old binary beside it becomes a link to the new one.
#[test]
fn install_moves_every_old_registration_to_the_new_name() {
    let home = scratch("install");
    let bin = home.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::copy(BIN, bin.join("delias")).unwrap();
    std::fs::write(bin.join("noesis"), "#!/bin/sh\necho old\n").unwrap();
    old_registrations(&home, &bin.join("noesis").to_string_lossy());

    let out = install(&bin.join("delias"), &home);
    let exe = std::fs::canonicalize(bin.join("delias")).unwrap();
    assert_moved(&home, &exe.to_string_lossy());
    assert_eq!(
        std::fs::read_link(bin.join("noesis")).unwrap(),
        Path::new("delias")
    );
    assert!(!String::from_utf8_lossy(&out.stderr).contains("is now `delias`"));
}

/// A new binary still called `noesis` is renamed `delias` by its install,
/// says once that the name changed, and leaves the old name as a link; run
/// as a hook under the old name it says nothing at all.
#[test]
fn a_binary_installed_under_the_old_name_takes_the_new_one() {
    let home = scratch("old-name");
    let bin = home.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::copy(BIN, bin.join("noesis")).unwrap();
    old_registrations(&home, &bin.join("noesis").to_string_lossy());

    let out = install(&bin.join("noesis"), &home);
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("`noesis` is now `delias`"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        std::fs::symlink_metadata(bin.join("delias"))
            .unwrap()
            .is_file()
    );
    assert_eq!(
        std::fs::read_link(bin.join("noesis")).unwrap(),
        Path::new("delias")
    );
    let exe = std::fs::canonicalize(bin.join("delias")).unwrap();
    assert_moved(&home, &exe.to_string_lossy());

    let hook = command(
        &bin.join("noesis"),
        &home,
        &[("DELIAS_PORT", &free_port().to_string())],
    )
    .args(["hook", "session-end"])
    .output()
    .unwrap();
    assert!(hook.status.success());
    let said = String::from_utf8_lossy(&hook.stderr);
    assert!(!said.contains("is now `delias`"), "{said}");
}

/// The installer as a binary from before the rename runs it to update
/// itself, settings under the old names: it places `delias` and turns the
/// old binary beside it into a link, so the old binary's last step, running
/// `install` at its own path, runs the new version.
#[test]
fn the_installer_run_by_an_old_binary_places_delias_and_links_the_old_name() {
    let home = scratch("installer");
    let (bin, assets, pack) = (home.join("bin"), home.join("assets"), home.join("pack"));
    for d in [&bin, &assets, &pack] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::copy(BIN, pack.join("delias")).unwrap();
    for target in [
        "aarch64-apple-darwin",
        "x86_64-apple-darwin",
        "x86_64-unknown-linux-musl",
        "aarch64-unknown-linux-musl",
    ] {
        let tar = assets.join(format!("delias-{target}.tar.gz"));
        let ok = Command::new("tar")
            .arg("-czf")
            .arg(&tar)
            .arg("-C")
            .arg(&pack)
            .arg("delias")
            .status()
            .unwrap();
        assert!(ok.success());
    }
    std::fs::write(bin.join("noesis"), "#!/bin/sh\necho 'noesis 0.0.1'\n").unwrap();
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("install.sh");
    let (bin_s, base) = (
        bin.to_string_lossy().into_owned(),
        format!("file://{}", assets.display()),
    );
    let out = command(
        Path::new("/bin/sh"),
        &home,
        &[
            ("NOESIS_BIN_DIR", &bin_s),
            ("NOESIS_BASE_URL", &base),
            ("NOESIS_VERSION", "v0.1.0"),
            ("NOESIS_SKIP_INSTALL", "1"),
        ],
    )
    .arg(&script)
    .output()
    .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        std::fs::read_link(bin.join("noesis")).unwrap(),
        Path::new("delias")
    );
    let version = Command::new(bin.join("noesis"))
        .arg("--version")
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&version.stdout).trim(),
        concat!("delias ", env!("CARGO_PKG_VERSION"))
    );
}

/// A "don't ask again" given to a tool of the old server, in either of
/// Claude Code's user settings files or in a project's personal
/// `settings.local.json`, carries over to the new server's tool: renamed
/// where it stands, dropped where the new rule is already there, everything
/// else in the file kept, a settings file that is a link written through to
/// its target; and doctor does the same later. A project's checked-in
/// `settings.json` is not touched.
#[test]
fn permission_rules_for_the_old_tools_follow_the_rename() {
    let home = scratch("permissions");
    let claude = home.join(".claude");
    std::fs::create_dir_all(&claude).unwrap();
    let dotfiles = home.join("dotfiles");
    std::fs::create_dir_all(&dotfiles).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(dotfiles.join("settings.json"), claude.join("settings.json"))
        .unwrap();
    let project = home.join("proj");
    std::fs::create_dir_all(project.join(".claude")).unwrap();
    let project_local = project.join(".claude/settings.local.json");
    let old_local = serde_json::json!({"permissions": {"allow": ["mcp__noesis__remember"]}});
    std::fs::write(&project_local, old_local.to_string()).unwrap();
    let shared = old_local.to_string();
    std::fs::write(project.join(".claude/settings.json"), &shared).unwrap();
    std::fs::write(
        home.join(".claude.json"),
        serde_json::json!({"projects": {
            project.to_str().unwrap(): {},
            home.join("gone").to_str().unwrap(): {}}})
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        claude.join("settings.json"),
        serde_json::json!({"model": "x", "permissions": {
            "allow": ["Bash(ls)", "mcp__noesis__remember", "mcp__delias__recall"],
            "deny": ["mcp__noesis"],
            "ask": ["mcp__noesis__*", "mcp__noesis_other__x"],
            "defaultMode": "plan"}})
        .to_string(),
    )
    .unwrap();
    let local = claude.join("settings.local.json");
    let both = serde_json::json!({"permissions": {"allow": ["mcp__noesis__remember", "mcp__delias__remember"]}});
    std::fs::write(&local, both.to_string()).unwrap();

    std::fs::create_dir_all(home.join("bin")).unwrap();
    std::fs::copy(BIN, home.join("bin/delias")).unwrap();
    install(&home.join("bin/delias"), &home);
    let settings = read_json(&claude.join("settings.json"));
    assert_eq!(settings["model"], "x");
    assert_eq!(
        settings["permissions"],
        serde_json::json!({
            "allow": ["Bash(ls)", "mcp__delias__remember", "mcp__delias__recall"],
            "deny": ["mcp__delias"],
            "ask": ["mcp__delias__*", "mcp__noesis_other__x"],
            "defaultMode": "plan"})
    );
    assert_eq!(
        read_json(&local),
        serde_json::json!({"permissions": {"allow": ["mcp__delias__remember"]}})
    );
    #[cfg(unix)]
    {
        assert!(
            std::fs::symlink_metadata(claude.join("settings.json"))
                .unwrap()
                .file_type()
                .is_symlink(),
            "the link was replaced by a file"
        );
        assert_eq!(read_json(&dotfiles.join("settings.json")), settings);
    }
    let renamed = serde_json::json!({"permissions": {"allow": ["mcp__delias__remember"]}});
    assert_eq!(read_json(&project_local), renamed);
    assert_eq!(
        std::fs::read_to_string(project.join(".claude/settings.json")).unwrap(),
        shared
    );
    assert!(!home.join("gone").exists());

    std::fs::write(&local, both.to_string()).unwrap();
    std::fs::write(&project_local, old_local.to_string()).unwrap();
    let said = doctor(&home, free_port());
    assert!(said.contains("· permissions    2 rule(s)"), "{said}");
    assert_eq!(read_json(&local), renamed);
    assert_eq!(read_json(&project_local), renamed);
}
