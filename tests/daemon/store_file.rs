//! The store on disk: where it is, encrypted, its key kept.

use super::*;

/// A store an earlier version wrote answers every request as that version
/// did, the product's name in the headings aside.
#[test]
fn a_store_from_before_scopes_answers_as_it_did_then() {
    let golden = std::fs::read_to_string(before_scopes().join("golden.json")).unwrap();
    let golden: Vec<serde_json::Value> = serde_json::from_str(&golden).unwrap();
    let d = Daemon::start_before_scopes();
    let mut differ = Vec::new();
    for entry in &golden {
        // The dashboard's shelf parameter was called `scope` then.
        let path = entry["path"].as_str().unwrap().replace("scope=", "shelf=");
        if let Some(at) = first_difference(&entry["response"], &d.get(&path), String::new()) {
            differ.push(format!("{path}\n  {at}"));
        }
    }
    assert!(golden.len() >= 17, "the golden lost requests");
    assert!(differ.is_empty(), "{}", differ.join("\n"));
}

/// A key file named by a relative path would be a different file in every
/// directory Delias starts in, so no key and no store is made with one.
#[test]
fn a_key_file_that_is_not_a_full_path_is_refused_before_anything_is_made() {
    let (home, cwd) = (scratch("delias-relkey"), scratch("delias-relkey-cwd"));
    for value in ["store.key", ""] {
        // `export` opens the store itself and never starts a daemon.
        let out = delias(&home, free_port())
            .arg("export")
            .current_dir(&cwd)
            .env("DELIAS_KEY_FILE", value)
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
    let out = delias(&home, free_port())
        .arg("export")
        .env_remove("DELIAS_HOME")
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{err}");
    assert!(home.join(".delias/delias.db").is_file(), "{err}");
}

/// Export reads the encrypted store with the daemon stopped; the key comes
/// out with `key show` and goes back with `key restore`, which refuses a key
/// that does not open the store; doctor says where the key is, in full once.
#[test]
fn the_key_can_be_kept_and_restored_and_export_reads_the_store_alone() {
    let total = 3;
    let d = Daemon::start_seeded(&[], |s| {
        for i in 0..total {
            s.insert(delias::store::NewMemory::new(format!("a note to keep {i}")))
                .unwrap();
        }
    });
    assert!(!delias::encrypt::is_plaintext(&d.home.join("delias.db")));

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
    assert_eq!(doc["memories"].as_array().unwrap().len(), total);

    let (shown, ok) = d.cli(&["key", "show"]);
    assert!(ok);
    let shown = shown.trim().to_string();
    assert!(shown.starts_with("delias-key-"), "{shown}");
    assert_eq!(shown.len(), "delias-key-".len() + 64, "{shown}");
    // Inside a Claude Code session it refuses, and prints no key, unless told.
    let in_agent = |extra: &[&str]| {
        delias(&d.home, d.port)
            .args(["key", "show"])
            .args(extra)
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
        let mut child = delias(&d.home, d.port)
            .args(["key", "restore"])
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
    // As PowerShell may pipe it: a mark before it, and two characters an end.
    for shown in [shown.clone(), format!("\u{feff}{shown}\r")] {
        let (said, ok) = restore(&shown);
        assert!(ok, "{said}");
    }
}
