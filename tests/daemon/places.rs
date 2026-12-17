//! A project folder that moved, and the memory that follows it.

use super::*;

/// A project folder is renamed: the next session started in it finds its
/// notes, rules and past conversations, and so does one still open that names
/// the old path, whose notes and words are filed in the new place too.
#[test]
fn a_renamed_project_keeps_its_memory() {
    let d = Daemon::start();
    let base = std::fs::canonicalize(&d.home).unwrap();
    let at = |p: &str| base.join(p).to_string_lossy().into_owned();
    let (old, new) = (at("app"), at("renamed app"));
    std::fs::create_dir_all(at("app/.git")).unwrap();
    let start = |cwd: &str| d.hook("session-start", serde_json::json!({"cwd": cwd})).0;

    assert_eq!(start(&old).trim(), "");
    let first = d.save("the parser is written by hand", "claude-code", &old);
    d.post(
        &format!("/api/memories/{}/supersede", first["id"].as_str().unwrap()),
        serde_json::json!({"content": "the parser is generated", "project": old}),
    );
    d.save("never push to main without asking", "retold", &old);
    d.said_in("s-before", &old, "the walrus eats at noon, not at one");
    d.status_when("kept", |s| s["archive"]["passages"] == 1);

    std::fs::rename(&old, &new).unwrap();
    let opened = start(&new);
    assert!(opened.contains("the parser is generated"), "{opened}");
    assert!(opened.contains("never push to main"), "{opened}");

    d.said_in(
        "s-after",
        &format!("{old}/src"),
        "a walrus sleeps until four",
    );
    d.status_when("kept", |s| s["archive"]["passages"] == 2);
    d.save(
        "saved from a session open since before",
        "claude-code",
        &old,
    );

    // Asked to save by a hook that names the old path, and answering.
    d.post("/api/mcp-ready", serde_json::json!({}));
    let long = "the deploy pipeline builds on every push to main ".repeat(60);
    let path = d.write_transcript("s-open", &[long.as_str()]);
    let asked = serde_json::json!({"path": path, "cwd": old});
    assert_eq!(d.post("/api/stop", asked)["save"], true);
    let saved = d.post(
        "/api/memories",
        serde_json::json!({"content": "Deploys run on every push.", "source": "mcp",
                           "project": old}),
    );
    let from = saved["source_ref"].as_str().unwrap_or_default();
    assert!(from.contains("s-open.jsonl#"), "{saved}");
    // And a person filing a global note in the project from a page left open.
    let global = d.post(
        "/api/memories",
        serde_json::json!({"content": "of no project"}),
    );
    let shelved = d.post(
        &format!("/api/memories/{}/shelf", global["id"].as_str().unwrap()),
        serde_json::json!({"project": old}),
    );
    assert_eq!(shelved["project"], new);

    let get = |what: &str, project: &str| {
        d.get(&format!("{what}project={}", project.replace(' ', "%20")))
    };
    for named in [&new, &old] {
        let found = get("/api/search?q=walrus%20parser&", named);
        assert_eq!(found["passages"].as_array().unwrap().len(), 2, "{found}");
        assert_eq!(found["memories"].as_array().unwrap().len(), 1, "{found}");
        let listed = get("/api/memories?status=all&", named);
        assert_eq!(listed.as_array().unwrap().len(), 6, "{listed}");
        assert_eq!(
            get("/api/rules?", named)["rules"].as_array().unwrap().len(),
            1
        );
        assert!(start(named).contains("open since before"));
    }
    assert_eq!(d.get("/api/status")["projects"], serde_json::json!([new]));
}

/// A folder moved aside and another made at its path before any session in the
/// first: the memory stays with the path, and goes with the folder there when
/// that one is renamed, never with a session in the one moved aside.
#[test]
fn a_project_that_took_anothers_path_keeps_its_own_memory() {
    let d = Daemon::start();
    let base = std::fs::canonicalize(&d.home).unwrap();
    let at = |p: &str| base.join(p).to_string_lossy().into_owned();
    let repo = |p: &str| std::fs::create_dir_all(at(p) + "/.git").unwrap();
    let start = |p: &str| d.hook("session-start", serde_json::json!({"cwd": at(p)})).0;
    repo("app");
    start("app");
    d.save("of the path", "claude-code", &at("app"));
    std::fs::rename(at("app"), at("app-old")).unwrap();
    repo("app");
    start("app");
    start("app-old");
    d.save("of the new app", "claude-code", &at("app"));
    d.save("of the one set aside", "claude-code", &at("app-old"));
    std::fs::rename(at("app"), at("app2")).unwrap();

    let aside = start("app-old");
    assert!(aside.contains("of the one set aside"), "{aside}");
    assert!(!aside.contains("of the new app"), "{aside}");
    let renamed = start("app2");
    assert!(renamed.contains("of the new app") && renamed.contains("of the path"));
    assert!(!renamed.contains("set aside"), "{renamed}");
}

/// Memory from before Delias told folders apart, with no session since: the
/// daemon notes where each project is when it starts, so one that then moves
/// out of another is known for its own, not given to the repository it was in.
/// What lies inside a repository is not a project, and is still given to it.
#[test]
fn a_project_no_session_showed_yet_keeps_its_memory_when_it_moves() {
    let base = std::fs::canonicalize(scratch("delias-unseen")).unwrap();
    let at = |p: &str| base.join(p).to_string_lossy().into_owned();
    for dir in ["ws/.git", "ws/app/.git", "ws/docs"] {
        std::fs::create_dir_all(at(dir)).unwrap();
    }
    let d = Daemon::start_seeded(&[], |s| {
        for project in ["ws", "ws/app", "ws/docs"] {
            let mut note = delias::store::NewMemory::new(format!("of {project}."));
            note.project = Some(at(project));
            s.insert(note).unwrap();
        }
    });
    let known = || {
        let store = open_store(&d.home.join("delias.db"));
        store.moves().unwrap().known.into_values().collect()
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut places: std::collections::BTreeSet<String> = known();
    while places.len() < 2 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
        places = known();
    }
    assert_eq!(places, [at("ws"), at("ws/app")].into());

    std::fs::rename(at("ws/app"), at("app")).unwrap();
    std::fs::rename(at("ws"), at("ws2")).unwrap();
    let start = |p: &str| d.hook("session-start", serde_json::json!({"cwd": at(p)})).0;
    let around = start("ws2");
    assert!(around.contains("of ws.") && around.contains("of ws/docs."));
    assert!(!around.contains("of ws/app."), "{around}");
    let app = start("app");
    assert!(app.contains("of ws/app."), "{app}");
    assert!(!app.contains("of ws."), "{app}");
}

/// A move Delias could not see is told to it with a command, from inside the
/// new folder or with both named, and `doctor` says what waits for it. Not
/// for a folder that is still there, nor to what is not one, nor where
/// nothing is stored, and then it says what is.
#[test]
fn a_move_made_unseen_is_told_with_a_command() {
    let d = Daemon::start();
    let base = std::fs::canonicalize(&d.home).unwrap();
    let at = |p: &str| base.join(p).to_string_lossy().into_owned();
    std::fs::create_dir_all(at("ws/app/.git")).unwrap();
    std::fs::create_dir_all(at("stayed")).unwrap();
    d.save(
        "the parser is written by hand",
        "claude-code",
        &at("ws/app"),
    );
    d.save("of a folder that stayed", "claude-code", &at("stayed"));
    let (said, _) = d.cli(&["doctor"]);
    assert!(!said.contains("moved?"), "{said}");

    std::fs::rename(at("ws/app"), at("new")).unwrap();
    let gone = format!("{} (1 notes, 0 passages)", at("ws/app"));
    let (said, _) = d.cli(&["doctor"]);
    assert!(
        said.contains(&format!("1 project(s) whose folder is gone: {gone};")),
        "{said}"
    );

    let ask = |from: String, to: String| {
        d.answer(
            "POST",
            "/api/projects/relocate",
            Some(serde_json::json!({"from": from, "to": to})),
        )
    };
    for (from, to, code, why) in [
        (at("stayed"), at("new"), 409, "is still there"),
        (at("new"), at("new"), 409, "is still there"),
        (at("ws/app"), at("nowhere"), 409, "is not a folder"),
        ("ws/app".into(), at("new"), 400, "in full"),
        (at("ws/ap"), at("new"), 409, gone.as_str()),
    ] {
        let (status, answer) = ask(from.clone(), to);
        let text = answer["error"].as_str().unwrap_or_default();
        assert!(
            status == code && text.contains(why),
            "{from}: {status} {text}"
        );
    }
    let held = |project: &str| {
        let of = d.get(&format!("/api/memories?project={project}"));
        of.as_array().unwrap().len()
    };
    assert_eq!((held(&at("ws/app")), held(&at("new"))), (1, 0));

    // By way of a link, as /tmp is one on macOS.
    std::os::unix::fs::symlink(at("ws"), at("link")).unwrap();
    let (said, ok) = d.cli(&["relocate", &at("link/app/"), &at("new")]);
    assert!(ok, "{said}");
    assert_eq!(
        said.trim(),
        format!(
            "moved 1 notes and 0 passages of conversation from {} to {}",
            at("ws/app"),
            at("new")
        )
    );
    assert_eq!((held(&at("new")), held(&at("stayed"))), (1, 1));
    let (said, _) = d.cli(&["doctor"]);
    assert!(!said.contains("moved?"), "{said}");
}
