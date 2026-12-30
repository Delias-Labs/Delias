//! A project folder that moved, and the memory that follows it.

use super::*;

/// A project folder is renamed: the next session started in it finds its
/// notes, rules and past conversations, and so does one still open that names
/// the old path, whose notes and words are filed in the new place too.
#[test]
fn a_renamed_project_keeps_its_memory() {
    let d = Daemon::start();
    let base = delias::os::real(&d.home).unwrap();
    let at = |p: &str| under(&base, p);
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

/// Memory from before Delias told folders apart, with no session since: the
/// daemon notes where each project is when it starts, so one that then moves
/// out of another is known for its own, not given to the repository it was in.
/// What lies inside a repository is not a project, and is still given to it.
#[test]
fn a_project_no_session_showed_yet_keeps_its_memory_when_it_moves() {
    let base = delias::os::real(&scratch("delias-unseen")).unwrap();
    let at = |p: &str| under(&base, p);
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
    let base = delias::os::real(&d.home).unwrap();
    let at = |p: &str| under(&base, p);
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
    link(at("ws"), at("link")).unwrap();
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

/// A store brought from another system names its folders by that one's paths:
/// `doctor` says that they are gone, and the command takes them as they stand.
/// A folder named with a separator at its end is the same folder.
#[test]
fn a_project_from_another_system_is_moved_by_its_name() {
    let (theirs, sep) = match cfg!(windows) {
        true => ("/Users/me/app", "/"),
        false => (r"C:\Users\me\app", "\\"),
    };
    let d = Daemon::start_seeded(&[], |s| {
        let mut note = delias::store::NewMemory::new("the parser is written by hand");
        note.project = Some(theirs.into());
        s.insert(note).unwrap();
        let mut note = delias::store::NewMemory::new("the walrus eats at noon");
        note.project = Some(format!("{theirs}{sep}vendor{sep}lib"));
        s.insert(note).unwrap();
    });
    let base = delias::os::real(&d.home).unwrap();
    let ours = under(&base, "app");
    for repository in ["app/.git", "app/vendor/lib/.git"] {
        std::fs::create_dir_all(under(&base, repository)).unwrap();
    }
    let (said, _) = d.cli(&["doctor"]);
    let gone = format!("folder is gone: {theirs} (1 notes, 0 passages)");
    assert!(said.contains(&gone), "{said}");
    // Nothing but a separator is around every project, and moves none.
    let (said, ok) = d.cli(&["relocate", "\\", &ours]);
    assert!(!ok && !said.contains("moved"), "{said}");
    let (said, ok) = d.cli(&["relocate", &format!("{theirs}{sep}"), &ours]);
    assert!(ok && said.contains("moved 2 notes"), "{said}");
    let inside = d.get(&format!(
        "/api/memories?project={}",
        under(&base, "app/vendor/lib")
    ));
    assert_eq!(inside.as_array().unwrap().len(), 1, "{inside}");

    let ended = format!("{ours}{}", std::path::MAIN_SEPARATOR);
    let (said, _) = d.cli(&["list", "--project", &ended]);
    assert!(said.contains("written by hand"), "{said}");
    let (said, ok) = d.cli(&["remember", "deploys go out on Fridays", "--project", &ended]);
    assert!(ok, "{said}");
    let held = d.get(&format!("/api/memories?project={ours}"));
    assert_eq!(held.as_array().unwrap().len(), 2, "{held}");
}

/// PowerShell reads what a program prints in the code page of its console.
#[test]
fn the_projects_in_status_are_read_alike_in_every_code_page() {
    let d = Daemon::start();
    d.save("the parser is written by hand", "", "/José/app");
    let (said, _) = d.cli(&["status"]);
    let (_, json) = said.split_once('{').unwrap();
    let json = format!("{{{}}}", json.rsplit_once('}').unwrap().0);
    assert!(json.is_ascii() || cfg!(unix), "{json}");
    let status: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert!(status.to_string().contains("/José/app"), "{status}");
}

/// On Windows a folder is spelled in several ways: git writes `C:/app`, its
/// shell says `/c/app`, and some editors `c:\app`. What is saved or asked for
/// by any of them is that folder's, and still is once the folder has moved.
#[cfg(windows)]
#[test]
fn a_folder_is_one_project_however_it_is_spelled() {
    let d = Daemon::start();
    let base = delias::os::real(&d.home).unwrap();
    let (app, moved) = (under(&base, "app"), under(&base, "moved"));
    std::fs::create_dir_all(under(&base, "app/.git")).unwrap();
    let (drive, rest) = app.split_once(r":\").unwrap();
    let (drive, slashed) = (drive.to_lowercase(), rest.replace('\\', "/"));
    let spelled = [
        app.clone(),
        app.replace('\\', "/"),
        format!("/{drive}/{slashed}"),
        format!(r"{drive}:\{rest}"),
    ];
    let notes = [
        "the walrus eats at noon",
        "releases are cut every Friday",
        "the parser is written by hand",
        "invoices go out in euros",
    ];
    let start = |cwd: &str| d.hook("session-start", serde_json::json!({ "cwd": cwd }));
    let read = |project: &str| {
        let kept = d.get(&format!("/api/memories?project={project}"));
        let found = d.get(&format!("/api/search?q=heron&project={project}"));
        let shown = d.get(&format!("/api/context?project={project}"));
        (
            kept.as_array().unwrap().len(),
            found["passages"][0].is_object(),
            shown.to_string().contains("walrus"),
        )
    };

    for (note, folder) in notes.iter().zip(&spelled) {
        assert_eq!(d.save(note, "claude-code", folder)["project"], app);
    }
    d.said_in("s", &spelled[3], "a heron waits by the river");
    d.status_when("kept", |s| s["archive"]["passages"] == 1);
    for folder in &spelled {
        assert_eq!(read(folder), (4, true, true), "{folder}");
        assert!(start(folder).0.contains("walrus"), "{folder}");
    }
    std::fs::rename(&app, &moved).unwrap();
    start(&moved);
    for folder in &spelled {
        assert_eq!(read(folder), (4, true, true), "{folder}");
    }
    for folder in &spelled {
        let later = d.save("the last invoice was paid", "claude-code", folder);
        assert_eq!(later["project"], moved, "{folder}");
    }
    d.said_in("s2", &spelled[2], "the heron flew away at dusk");
    d.status_when("kept", |s| s["archive"]["passages"] == 2);
    let found = d.get(&format!("/api/search?q=dusk&project={moved}"));
    assert!(found["passages"][0].is_object(), "{found}");
}

/// A project named by a link to it is read where a save through the link is
/// stored. A folder with memory of its own is still read by its name, even
/// with a repository around it, and so is a path that became a link.
#[cfg(unix)]
#[test]
fn a_project_named_through_a_link_is_read_where_it_is_saved() {
    let d = Daemon::start();
    let base = delias::os::real(&d.home).unwrap();
    let at = |p: &str| under(&base, p);
    std::fs::create_dir_all(at("app/src")).unwrap();
    std::fs::create_dir_all(at("outer/notes")).unwrap();
    link(at("app"), at("link")).unwrap();
    // Before `app` and `outer` are repositories.
    let old = d.save("the walrus eats at noon", "claude-code", &at("outer/notes"));
    std::fs::create_dir(at("app/.git")).unwrap();
    std::fs::create_dir(at("outer/.git")).unwrap();
    let saved = d.save("the parser is written by hand", "claude-code", &at("link"));
    assert_eq!(saved["project"], at("app"));

    for (named, says) in [
        ("app", "parser"),
        ("link", "parser"),
        ("link/src", "parser"),
        ("outer/notes", "walrus"),
    ] {
        let project = at(named);
        for path in [
            format!("/api/memories?project={project}"),
            format!("/api/search?q=parser%20walrus&project={project}"),
            format!("/api/context?project={project}"),
        ] {
            let found = d.get(&path).to_string();
            assert!(found.contains(says), "{path}: {found}");
        }
        let (listed, ok) = d.cli(&["list", "-p", &project]);
        assert!(ok && listed.contains(says), "{named}: {listed}");
    }
    let listed = |p: &str| d.get(&format!("/api/memories?project={}", at(p)));
    assert_eq!(listed("outer"), serde_json::json!([]));

    // Made global and put back, it is where it was, not in the repository.
    let id = old["id"].as_str().unwrap();
    let shelve = |to: serde_json::Value| {
        d.post(
            &format!("/api/memories/{id}/shelf"),
            serde_json::json!({ "project": to }),
        )
    };
    shelve(serde_json::Value::Null);
    let back = shelve(at("outer/notes").into());
    assert_eq!(back["project"], at("outer/notes"));

    // Forgotten, it is still in the folder's list of everything.
    d.save("the otter naps at two", "claude-code", &at("outer"));
    d.cli(&["forget", id]);
    let (all, _) = d.cli(&["list", "--all", "-p", &at("outer/notes")]);
    assert!(all.contains("walrus") && !all.contains("otter"), "{all}");
    // And hides nothing from a link to the folder, saved to the repository.
    link(at("outer/notes"), at("to-notes")).unwrap();
    d.save("the heron waits", "claude-code", &at("to-notes"));
    assert!(listed("to-notes").to_string().contains("heron"));

    // A folder copied elsewhere, with a link left at its path and nothing said
    // about it: what is stored under that path is still read by it.
    for folder in ["left", "copy"] {
        std::fs::create_dir(at(folder)).unwrap();
    }
    d.save("the badger digs", "claude-code", &at("left"));
    std::fs::remove_dir(at("left")).unwrap();
    link(at("copy"), at("left")).unwrap();
    d.save("the lynx hides", "claude-code", &at("copy"));
    assert!(listed("left").to_string().contains("badger"));

    // A link to a worktree of a repository that moved, which names it by the
    // old path.
    std::fs::create_dir_all(at("app/.git/worktrees/wt")).unwrap();
    std::fs::create_dir(at("wt")).unwrap();
    let gitdir = format!("gitdir: {}", at("app/.git/worktrees/wt")).replace('\\', "/");
    std::fs::write(at("wt/.git"), gitdir).unwrap();
    link(at("wt"), at("to-wt")).unwrap();
    d.hook("session-start", serde_json::json!({"cwd": at("app")}));
    std::fs::remove_file(at("link")).unwrap();
    std::fs::rename(at("app"), at("app2")).unwrap();
    d.hook("session-start", serde_json::json!({"cwd": at("app2")}));
    assert!(listed("app2").to_string().contains("parser"));
    assert!(listed("to-wt").to_string().contains("parser"));
}
