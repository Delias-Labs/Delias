//! An install from before the rename, when the product was called Noesis,
//! carries on under the new name without anyone touching it.
//!
//! Known limit: remove one release after the rename, with `src/rename.rs`.

use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_noesis");

fn free_port() -> u16 {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    l.local_addr().unwrap().port()
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("delias-rename-{name}-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// The binary with nothing from the developer's shell but what is given:
/// a stray `NOESIS_*` or key there would decide what these tests see.
fn command(exe: &Path, home: &Path, env: &[(&str, &str)]) -> Command {
    let mut c = Command::new(exe);
    c.env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", home)
        .env("DELIAS_MODEL_URL", "")
        .env("DELIAS_LOCAL_URL", "")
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

fn ids(db: &Path) -> Vec<String> {
    let conn = rusqlite::Connection::open(db).unwrap();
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
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/v14/noesis.db");
    std::fs::copy(fixture, dir.join("noesis.db")).unwrap();
    let mut store = noesis::store::Store::open(&dir.join("noesis.db")).unwrap();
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
    std::fs::remove_dir_all(&home).ok();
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
    std::fs::remove_dir_all(&home).ok();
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
    std::fs::remove_dir_all(&home).ok();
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
    std::fs::remove_dir_all(&home).ok();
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
    std::fs::remove_dir_all(&home).ok();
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
    std::fs::remove_dir_all(&home).ok();
}
