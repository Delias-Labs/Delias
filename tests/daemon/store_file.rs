//! The store on disk: opened from an older version, encrypted, its key kept.

use super::*;

/// The store of the last commit before memory scopes (d75ce98), and what
/// that binary answered on it, the product's name in the headings aside. Never
/// make the files again: a newer binary would then be compared with itself.
/// (What made them is `tests/fixtures/v14/make.sh` at 43861d8.) Two projects,
/// the global shelf, a chain of versions, a held memory, a pin and a
/// candidate, a discarded session that gave back what it replaced, and near
/// misses for shadowing. A newer binary answers every one of these requests
/// the same.
#[test]
fn a_v14_store_answers_as_it_did_before_scopes() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/v14");
    let golden = std::fs::read_to_string(dir.join("golden.json")).unwrap();
    let golden: Vec<serde_json::Value> = serde_json::from_str(&golden).unwrap();
    let d = Daemon::start_on_copy(&dir.join("delias.db"));
    let mut differ = Vec::new();
    for entry in &golden {
        let asked = entry["path"].as_str().unwrap();
        // The dashboard's shelf parameter was called `scope` then, and a
        // tab left open across the upgrade still sends that.
        for path in [asked.to_string(), asked.replace("scope=", "shelf=")] {
            if let Some(at) = first_difference(&entry["response"], &d.get(&path), String::new()) {
                differ.push(format!("{path}\n  {at}"));
            }
        }
    }
    assert!(golden.len() >= 17, "the golden lost requests");
    assert!(differ.is_empty(), "{}", differ.join("\n"));
    // Answered from the store as the new binary leaves it: encrypted.
    assert!(!delias::encrypt::is_plaintext(&d.home.join("delias.db")));
}

/// A key file named by a relative path would be a different file in every
/// directory Delias starts in, so no key and no store is made with one.
#[test]
fn a_key_file_that_is_not_a_full_path_is_refused_before_anything_is_made() {
    let (home, cwd) = (scratch("delias-relkey"), scratch("delias-relkey-cwd"));
    for value in ["store.key", ""] {
        // `export` opens the store itself and never starts a daemon.
        let out = Command::new(env!("CARGO_BIN_EXE_delias"))
            .arg("export")
            .current_dir(&cwd)
            .env("DELIAS_HOME", &home)
            .env("DELIAS_KEY_FILE", value)
            .env("DELIAS_CLAUDE", "")
            .env("DELIAS_PORT", free_port().to_string())
            .env("HOME", &home)
            .output()
            .unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "{value:?} was taken");
        assert!(
            err.contains(&format!("DELIAS_KEY_FILE is {value:?}")),
            "{err}"
        );
        assert!(err.contains("full path"), "{err}");
        for dir in [&home, &cwd] {
            assert_eq!(std::fs::read_dir(dir).unwrap().count(), 0, "{value:?}");
        }
    }
}

/// With nothing set, everything is kept in `~/.delias`.
#[test]
fn the_store_is_in_the_home_directory_unless_told_otherwise() {
    let home = scratch("delias-default-home");
    std::fs::create_dir(home.join(".delias")).unwrap();
    // `export` opens the store itself and never starts a daemon.
    let out = Command::new(env!("CARGO_BIN_EXE_delias"))
        .arg("export")
        .env_remove("DELIAS_HOME")
        .env("DELIAS_KEY_FILE", key_file())
        .env("DELIAS_CLAUDE", "")
        .env("DELIAS_PORT", free_port().to_string())
        .env("HOME", &home)
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{err}");
    assert!(home.join(".delias/delias.db").is_file(), "{err}");
}

/// Doctor says which plaintext files may be deleted, and never the one the
/// store is a link to.
#[test]
fn doctor_does_not_advise_deleting_the_file_the_store_is_a_link_to() {
    let fixture =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/v14/delias.db");
    let mut open = None;
    let d = Daemon::start_in(&[], |home| {
        for name in ["real.db", "copy.db"] {
            std::fs::copy(&fixture, home.join(name)).unwrap();
        }
        std::os::unix::fs::symlink("real.db", home.join("delias.db")).unwrap();
        // Read through, so the daemon has to leave it in plaintext.
        let conn = rusqlite::Connection::open(home.join("real.db")).unwrap();
        conn.query_row("SELECT count(*) FROM memories", [], |_| Ok(()))
            .unwrap();
        open = Some(conn);
    });
    let (said, _) = d.cli(&["doctor"]);
    assert!(said.contains("is not encrypted yet"), "{said}");
    assert!(said.contains("copy.db holds memory unencrypted"), "{said}");
    assert!(!said.contains("real.db"), "{said}");
}

/// A store an older version left in plaintext is encrypted by the daemon's
/// first start; export still reads it with the daemon stopped; the key comes
/// out with `key show` and goes back with `key restore`, which refuses a key
/// that does not open the store; doctor says where the key is, in full once.
#[test]
fn an_older_store_is_encrypted_and_its_key_can_be_kept_and_restored() {
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/v14");
    let d = Daemon::start_on_copy(&fixture.join("delias.db"));
    let db = d.home.join("delias.db");
    let mut head = [0u8; 16];
    std::io::Read::read_exact(&mut std::fs::File::open(&db).unwrap(), &mut head).unwrap();
    assert_ne!(&head, b"SQLite format 3\0", "still plaintext");
    assert!(!d.get("/api/memories").as_array().unwrap().is_empty());
    let total: i64 = rusqlite::Connection::open(fixture.join("delias.db"))
        .unwrap()
        .query_row("SELECT count(*) FROM memories", [], |r| r.get(0))
        .unwrap();
    assert!(total > 0);

    let (said, ok) = d.cli(&["doctor"]);
    assert!(ok || said.contains("encryption"), "{said}");
    assert!(said.contains("delias key show"), "{said}");
    let (said, _) = d.cli(&["doctor"]);
    assert!(said.contains("· encryption     on"), "{said}");
    assert!(
        !said.contains("delias key show"),
        "said in full twice: {said}"
    );

    // The daemon stopped, export reads the encrypted store by itself.
    d.agent
        .post(d.url("/api/shutdown"))
        .send_json(serde_json::json!({}))
        .ok();
    let deadline = Instant::now() + Duration::from_secs(10);
    while d.agent.get(d.url("/api/health")).call().is_ok() {
        assert!(Instant::now() < deadline, "the daemon did not stop");
        std::thread::sleep(Duration::from_millis(50));
    }
    let file = d.home.join("out.jsonld");
    let (_, ok) = d.cli(&["export", "--out", file.to_str().unwrap()]);
    assert!(ok);
    let doc: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(doc["memories"].as_array().unwrap().len() as i64, total);

    let (shown, ok) = d.cli(&["key", "show"]);
    assert!(ok);
    let shown = shown.trim().to_string();
    assert!(shown.starts_with("delias-key-"), "{shown}");
    assert_eq!(shown.len(), "delias-key-".len() + 64, "{shown}");
    // Inside a Claude Code session it refuses, and prints no key, unless told.
    let in_agent = |extra: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_delias"))
            .args(["key", "show"])
            .args(extra)
            .env("DELIAS_HOME", &d.home)
            .env("DELIAS_KEY_FILE", key_file())
            .env("DELIAS_CLAUDE", "")
            .env("DELIAS_PORT", d.port.to_string())
            .env("HOME", &d.home)
            .env("CLAUDECODE", "1")
            .output()
            .unwrap()
    };
    let refused = in_agent(&[]);
    assert!(!refused.status.success());
    let said = String::from_utf8_lossy(&refused.stderr);
    assert!(said.contains("--here"), "{said}");
    assert!(!String::from_utf8_lossy(&refused.stdout).contains(&shown));
    let here = in_agent(&["--here"]);
    assert!(here.status.success());
    assert_eq!(String::from_utf8_lossy(&here.stdout).trim(), shown);
    let restore = |key: &str| {
        let mut child = Command::new(env!("CARGO_BIN_EXE_delias"))
            .args(["key", "restore"])
            .env("DELIAS_HOME", &d.home)
            .env("DELIAS_KEY_FILE", key_file())
            .env("DELIAS_CLAUDE", "")
            .env("DELIAS_PORT", d.port.to_string())
            .env("HOME", &d.home)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        use std::io::Write;
        writeln!(child.stdin.take().unwrap(), "{key}").unwrap();
        let out = child.wait_with_output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout).to_string()
            + &String::from_utf8_lossy(&out.stderr);
        (text, out.status.success())
    };
    let (said, ok) = restore(&"0".repeat(64));
    assert!(!ok && said.contains("does not open"), "{said}");
    assert_eq!(
        std::fs::read_to_string(key_file()).unwrap().trim(),
        shown.trim_start_matches("delias-key-"),
        "a key that does not open the store replaced the one that does"
    );
    let (said, ok) = restore(&shown);
    assert!(ok, "{said}");
}
