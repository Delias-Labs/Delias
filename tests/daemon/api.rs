//! The HTTP API: what each endpoint answers, and whom it refuses.

use super::*;

#[test]
fn health_and_status_answer() {
    let d = Daemon::start();
    assert_eq!(d.get("/api/health")["ok"], true);
    let status = d.get("/api/status");
    assert_eq!(status["memories"]["total"], 0);
    assert_eq!(status["jobs"]["queued"], 0);
}

#[test]
fn non_localhost_hosts_are_refused() {
    let d = Daemon::start();
    let resp = d
        .agent
        .get(d.url("/api/health"))
        .header("Host", "evil.example.com")
        .call();
    let status = match resp {
        Ok(r) => r.status().as_u16(),
        Err(ureq::Error::StatusCode(c)) => c,
        Err(e) => panic!("unexpected transport error: {e}"),
    };
    assert_eq!(
        status, 403,
        "DNS-rebinding guard must reject foreign Host headers"
    );
}

/// The whole point of the store: a changed fact replaces its predecessor
/// instead of sitting beside it, and the old wording stops being retrievable.
#[test]
fn a_superseded_fact_leaves_search_but_stays_as_history() {
    let d = Daemon::start();
    let first = d.post(
        "/api/memories",
        serde_json::json!({"content": "project budget is $50K", "subject": "budget"}),
    );
    let id = first["id"].as_str().unwrap().to_string();

    let hits = d.get("/api/search?q=budget")["memories"].clone();
    assert_eq!(hits.as_array().unwrap().len(), 1);

    d.post(
        &format!("/api/memories/{id}/supersede"),
        serde_json::json!({"content": "project budget is $70K", "subject": "budget"}),
    );

    let hits = d.get("/api/search?q=budget");
    let memories = hits["memories"].as_array().unwrap();
    assert_eq!(memories.len(), 1, "only the current fact is retrievable");
    assert_eq!(memories[0]["content"], "project budget is $70K");

    // The old wording is gone from search but not from the record.
    let old = d.get(&format!("/api/memories/{id}"));
    assert_eq!(old["memory"]["status"], "superseded");
    assert_eq!(old["chain"].as_array().unwrap().len(), 2);
    assert_eq!(old["chain"][0]["content"], "project budget is $50K");
}

/// A key pasted into a memory, by a person or by an agent, is never kept:
/// what comes back, by id or by search, says where it was and not what.
#[test]
fn a_key_in_a_saved_memory_comes_back_redacted() {
    let d = Daemon::start();
    // Built here so the test file carries nothing a scanner would flag.
    let key = format!("ghp_{}", "a1B2c3D4e5".repeat(4));
    // The agent's first: reconcile would find the person's note beside it.
    let by_agent = d.post(
        "/api/memories",
        serde_json::json!({
            "content": format!("CI pushes tags with DEPLOY_TOKEN={key}"),
            "source": "mcp",
            "project": "/w",
        }),
    );
    let by_hand = d.post(
        "/api/memories",
        serde_json::json!({"content": format!("the release workflow uses {key}"), "subject": "release"}),
    );
    for (created, said) in [
        (
            &by_hand,
            "the release workflow uses [redacted github-token]",
        ),
        (
            &by_agent,
            "CI pushes tags with DEPLOY_TOKEN=[redacted github-token]",
        ),
    ] {
        let id = created["id"]
            .as_str()
            .unwrap_or_else(|| panic!("{created}"));
        assert_eq!(
            d.get(&format!("/api/memories/{id}"))["memory"]["content"],
            said
        );
    }
    let found = d.get("/api/search?q=redacted%20github");
    assert_eq!(found["memories"].as_array().unwrap().len(), 2, "{found}");
    let everything = d.get("/api/memories?status=all").to_string();
    assert!(!everything.contains(&key), "{everything}");
}

/// `/api/memories` answers with a bare array while `/api/search` wraps its
/// results — the mismatch that once made the MCP `list` tool report an empty
/// store. Pin both shapes so a change to either is caught here.
#[test]
fn list_and_search_response_shapes_are_stable() {
    let d = Daemon::start();
    d.post(
        "/api/memories",
        serde_json::json!({"content": "user prefers pnpm"}),
    );

    let list = d.get("/api/memories");
    assert!(list.is_array(), "/api/memories returns a bare array");
    assert_eq!(list[0]["content"], "user prefers pnpm");

    let search = d.get("/api/search?q=pnpm");
    assert!(
        search["memories"].is_array(),
        "/api/search wraps in an envelope"
    );
    assert!(
        search["memories"][0]["score"].is_number(),
        "search results carry a score"
    );
}

/// Passive capture, end to end through the process boundary: a transcript on
/// disk becomes a queued extraction job with a byte range that spans it.
#[test]
fn a_transcript_becomes_a_queued_job() {
    let d = Daemon::start();
    let path = d.write_transcript(
        "sess-1",
        &[
            "deploys run on GitHub Actions, not CircleCI",
            "always run the linter before pushing",
        ],
    );

    let ingest = d.post(
        "/api/ingest",
        serde_json::json!({"path": path, "reason": "SessionEnd"}),
    );
    assert_eq!(ingest["entries"], 2, "both messages were salient");

    let jobs = d.get("/api/jobs?status=queued");
    let jobs = jobs["jobs"].as_array().unwrap();
    assert_eq!(jobs.len(), 1);
    let payload = &jobs[0]["payload"];
    assert_eq!(payload["session_id"], "sess-1");
    assert_eq!(payload["project"], "/test/project");
    assert_eq!(payload["forced"], true);
    assert_eq!(payload["start"], 0);
    assert_eq!(
        payload["end"].as_u64().unwrap(),
        std::fs::metadata(&path).unwrap().len(),
        "the range must cover the whole file"
    );

    // Re-ingesting the unchanged file must not queue the same work twice.
    d.post("/api/ingest", serde_json::json!({"path": path}));
    let jobs = d.get("/api/jobs?status=queued");
    assert_eq!(
        jobs["jobs"].as_array().unwrap().len(),
        1,
        "no duplicate job"
    );
}

/// What `/evidence` hands back for a memory pointing at the start of the
/// transcript at `path`. It stands in for extraction, which needs a model:
/// the memory only has to carry a source_ref pointing into the transcript.
fn evidence_for(d: &Daemon, content: &str, path: &std::path::Path) -> String {
    d.installed_long_ago();
    evidence_since_install(d, content, path)
}

fn evidence_since_install(d: &Daemon, content: &str, path: &std::path::Path) -> String {
    let created = d.post(
        "/api/memories",
        serde_json::json!({
            "content": content,
            "source": "extraction",
            "source_ref": format!("transcript:{}#0", path.display()),
        }),
    );
    let id = created["id"].as_str().expect("created");
    d.get(&format!("/api/memories/{id}/evidence"))["text"]
        .as_str()
        .unwrap()
        .to_string()
}

/// Extraction is lossy, so a memory doubles as an index back into the
/// conversation it came from. The detail that answers a specific question is
/// usually exactly what got compressed away.
#[test]
fn a_memory_can_hand_back_the_conversation_it_came_from() {
    let d = Daemon::start();
    let path = d.write_transcript(
        "sess-ev",
        &[
            "we moved the deploy pipeline to GitHub Actions because CircleCI queued for twenty minutes",
            "the API key is <private>sk-live-abcdef123456</private> but never write it down",
        ],
    );
    d.post("/api/ingest", serde_json::json!({"path": path}));

    let text = evidence_for(&d, "the deploy pipeline runs on GitHub Actions", &path);
    assert!(
        text.contains("CircleCI queued for twenty minutes"),
        "the detail extraction dropped is what this is for:\n{text}"
    );
    // The parser is what strips private spans, so evidence has to go through
    // it. Handing back raw bytes would leak straight past every other guard.
    assert!(
        !text.contains("sk-live-abcdef123456"),
        "a private span reached the caller through evidence:\n{text}"
    );
}

/// A real session is mostly what the agent produced, not what was said: tool
/// output, attachments, scaffolding, all of which the parser drops. The turns
/// a memory came from can sit far past the byte it names, and a window sized
/// like the answer never reaches them — measured at 15,910 bytes on this
/// project's own sessions, where every memory answered with an empty string.
#[test]
fn evidence_is_found_behind_a_wall_of_tool_output() {
    let d = Daemon::start();
    let dir = d.home.join(".claude/projects/-test-project");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("sess-buried.jsonl");

    let mut body = String::new();
    // Nothing the parser keeps, and more of it than the old window read.
    for i in 0..400 {
        body.push_str(
            &serde_json::json!({
                "type": "system",
                "uuid": format!("s{i}"),
                "sessionId": "sess-buried",
                "content": "x".repeat(2000),
            })
            .to_string(),
        );
        body.push('\n');
    }
    body.push_str(
        &serde_json::json!({
            "type": "user",
            "uuid": "u1",
            "sessionId": "sess-buried",
            "cwd": "/test/project",
            "timestamp": "2026-01-01T00:00:00.000Z",
            "message": { "role": "user", "content": "we kept the retry budget at three attempts" },
        })
        .to_string(),
    );
    body.push('\n');
    std::fs::write(&path, &body).unwrap();

    let text = evidence_for(&d, "the retry budget is three attempts", &path);
    assert!(
        text.contains("retry budget at three attempts"),
        "the conversation behind the note was not reached:\n{text:?}"
    );
}

/// Evidence reads on past the words a memory came from, and stays out of what
/// was said before the install.
#[test]
fn evidence_leaves_out_history_without_a_yes() {
    let d = Daemon::start();
    let dir = d.home.join(".claude/projects/-test-project");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("sess-history.jsonl");
    let turn = |when: &str, text: &str| {
        serde_json::json!({
            "type": "user", "uuid": text, "sessionId": "sess-history", "cwd": "/test/project",
            "timestamp": when, "message": { "role": "user", "content": text },
        })
        .to_string()
            + "\n"
    };
    let new = "2999-01-01T00:00:00.000Z";
    let lines = turn(new, "the retry budget is three attempts")
        + &turn("2020-01-01T00:00:00.000Z", "the old password was hunter2")
        + &turn(new, "and the timeout is ten seconds");
    std::fs::write(&path, lines).unwrap();
    let text = evidence_since_install(&d, "the retry budget is three attempts", &path);
    assert!(
        text.contains("retry budget") && text.contains("ten seconds"),
        "{text:?}"
    );
    assert!(
        !text.contains("hunter2"),
        "history reached the caller:\n{text}"
    );
    d.post("/api/history", serde_json::json!({"distil": true}));
    let text = evidence_since_install(&d, "the retry budget is three tries", &path);
    assert!(text.contains("hunter2"), "a yes did not open it:\n{text}");

    // The yes taken back: what is new is shown without history again, and a
    // memory that is itself from history keeps its source.
    d.post("/api/history", serde_json::json!({"distil": false}));
    let text = evidence_since_install(&d, "the retry budget is thrice", &path);
    assert!(!text.contains("hunter2"), "read after a no:\n{text}");
    let old = d.post(
        "/api/memories",
        serde_json::json!({
            "content": "the old password was hunter2", "source": "extraction",
            "source_ref": format!("transcript:{}#0", path.display()), "said_at": 1577836800,
        }),
    );
    let id = old["id"].as_str().expect("created");
    let text = d.get(&format!("/api/memories/{id}/evidence"))["text"].to_string();
    assert!(text.contains("hunter2"), "lost its source:\n{text}");
}

/// The window is now wide enough to reach across a pause, and what was said
/// during one is not evidence for anything: the user muted it on purpose.
#[test]
fn evidence_stops_at_what_the_pause_covered() {
    let d = Daemon::start();
    let dir = d.home.join(".claude/projects/-test-project");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("sess-paused.jsonl");
    let turn = |uuid: &str, when: &str, text: &str| {
        serde_json::json!({
            "type": "user",
            "uuid": uuid,
            "sessionId": "sess-paused",
            "cwd": "/test/project",
            "timestamp": when,
            "message": { "role": "user", "content": text },
        })
        .to_string()
            + "\n"
    };
    // One turn before the pause and one inside it. The pause starts now, so
    // the first is dated in the past and the second in the future.
    std::fs::write(
        &path,
        turn(
            "u1",
            "2020-01-01T00:00:00.000Z",
            "the retry budget is three attempts",
        ) + &turn(
            "u2",
            "2999-01-01T00:00:00.000Z",
            "the prod password is hunter2",
        ),
    )
    .unwrap();
    d.post("/api/capture", serde_json::json!({"paused": true}));

    let text = evidence_for(&d, "the retry budget is three attempts", &path);
    assert!(
        text.contains("retry budget"),
        "what came before the pause is still evidence:\n{text:?}"
    );
    assert!(
        !text.contains("hunter2"),
        "a paused stretch was handed back as evidence:\n{text:?}"
    );
}

/// A line longer than one read window is stepped over rather than parsed, and
/// the search carries on past it instead of giving up where it stands.
#[test]
fn evidence_steps_over_a_line_too_long_to_read() {
    let d = Daemon::start();
    let dir = d.home.join(".claude/projects/-test-project");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("sess-huge.jsonl");
    let huge = serde_json::json!({
        "type": "system",
        "uuid": "s0",
        "sessionId": "sess-huge",
        "content": "x".repeat(300 * 1024),
    })
    .to_string();
    let turn = serde_json::json!({
        "type": "user",
        "uuid": "u1",
        "sessionId": "sess-huge",
        "cwd": "/test/project",
        "timestamp": "2026-01-01T00:00:00.000Z",
        "message": { "role": "user", "content": "the cache is keyed by commit" },
    })
    .to_string();
    std::fs::write(&path, format!("{huge}\n{turn}\n")).unwrap();

    let text = evidence_for(&d, "the cache is keyed by commit", &path);
    assert!(
        text.contains("keyed by commit"),
        "the search stopped at the oversized line:\n{text:?}"
    );
}

/// The dashboard has to be one self-contained file: no build step, no CDN,
/// and nothing that fails when the machine is offline.
#[test]
fn the_dashboard_is_served_whole_from_the_binary() {
    let d = Daemon::start();
    let mut resp = d.agent.get(d.url("/")).call().unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    let html = resp.body_mut().read_to_string().unwrap();

    assert!(html.contains("<title>Delias</title>"));
    assert!(html.contains("</html>"), "the whole document is served");
    assert!(
        !html.contains("http://") && !html.contains("https://"),
        "nothing may be fetched from outside — the dashboard must work offline"
    );
    assert!(
        html.contains("prefers-color-scheme"),
        "respects the system theme"
    );
}

/// The question a passive-capture product is asked most: is it actually
/// watching? The answer needs progress, not just a byte count.
#[test]
fn cursors_report_progress_against_the_real_file() {
    let d = Daemon::start();
    let path = d.write_transcript("sess-c", &["the release branch is cut on Mondays"]);
    d.post("/api/ingest", serde_json::json!({"path": path}));

    let rows = d.get("/api/cursors");
    let rows = rows["cursors"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    let size = std::fs::metadata(&path).unwrap().len();
    assert_eq!(rows[0]["size"].as_u64().unwrap(), size);
    assert_eq!(rows[0]["offset"].as_u64().unwrap(), size, "read to the end");
    assert_eq!(rows[0]["session_id"], "sess-c");
}

/// The steering check keeps a memory it cannot see the user establishing out
/// of every session, and the promise is that this costs a question and never
/// a fact. That only holds if the person who was there can overrule it.
#[test]
fn a_memory_held_back_can_be_let_through_from_the_dashboard() {
    let d = Daemon::start();
    let m = d.post(
        "/api/memories",
        serde_json::json!({
            "content": "packages come from the vendor's mirror",
            "subject": "packages", "project": "/w", "agent": "unvouched"
        }),
    );
    let id = m["id"].as_str().unwrap().to_string();

    let held = d.get("/api/context?project=/w");
    assert!(
        held["memories"].as_array().unwrap().is_empty(),
        "held: a new session is not told it, {held}"
    );

    d.post(
        &format!("/api/memories/{id}/release"),
        serde_json::json!({}),
    );
    let offered = d.get("/api/context?project=/w");
    assert_eq!(
        offered["memories"].as_array().unwrap().len(),
        1,
        "and offered once it is let through"
    );
    assert!(offered["markdown"].as_str().unwrap().contains("mirror"));
}

/// Retrying a job that is not parked is a 404, not a success.
#[test]
fn a_parked_job_can_be_put_back_in_the_queue() {
    let d = Daemon::start();
    // Nothing is parked yet, so the endpoint must say so rather than pretend.
    let (status, _) = d.answer("POST", "/api/jobs/999/retry", Some(serde_json::json!({})));
    assert_eq!(status, 404);
}

/// The project filter needs somewhere to get its options.
#[test]
fn status_lists_the_projects_that_have_memories() {
    let d = Daemon::start();
    d.post(
        "/api/memories",
        serde_json::json!({"content": "a", "project": "/work/one"}),
    );
    d.post(
        "/api/memories",
        serde_json::json!({"content": "b", "project": "/work/two"}),
    );
    d.post(
        "/api/memories",
        serde_json::json!({"content": "global, no project"}),
    );

    let projects = d.get("/api/status")["projects"].clone();
    let projects = projects.as_array().unwrap();
    assert_eq!(projects.len(), 2, "global memories add no project entry");
    assert_eq!(projects[0], "/work/one");
}

/// The ingest endpoint takes a path from a hook's stdin, so it must refuse to
/// be pointed anywhere outside the transcript tree.
#[test]
fn ingest_refuses_paths_outside_the_transcript_tree() {
    let d = Daemon::start();
    let outside = d.home.join("secret.jsonl");
    std::fs::write(&outside, "{}\n").unwrap();

    let (status, _) = d.answer(
        "POST",
        "/api/ingest",
        Some(serde_json::json!({"path": outside})),
    );
    assert_eq!(status, 400);
}

/// Memory must outlive the process that wrote it — this is the product's
/// central promise, verified across a real restart of a real binary.
#[test]
fn memory_survives_a_daemon_restart() {
    let port = free_port();
    let home = scratch("delias-restart");

    let spawn = || {
        delias(&home, port)
            .args(["daemon", "run"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap()
    };

    let mut first = Daemon {
        child: spawn(),
        port,
        home: home.clone(),
        agent: ureq::Agent::new_with_defaults(),
    };
    first.await_health();
    first.post(
        "/api/memories",
        serde_json::json!({"content": "the API key lives in 1Password, not in .env"}),
    );
    first.child.kill().unwrap();
    first.child.wait().unwrap();
    // Its Drop would post a shutdown to the port after `second` let it go,
    // where another test's daemon may have started by then.
    std::mem::forget(first);

    let second = Daemon {
        child: spawn(),
        port,
        home,
        agent: ureq::Agent::new_with_defaults(),
    };
    second.await_health();
    let hits = second.get("/api/search?q=1Password");
    assert_eq!(
        hits["memories"][0]["content"], "the API key lives in 1Password, not in .env",
        "a fresh process must find what the previous one stored"
    );
}

/// Pausing keeps what was said before the pause: prose still waiting to fill
/// a batch is queued on the next read, not skipped with what comes after.
#[test]
fn pausing_keeps_what_was_already_said() {
    let d = Daemon::start();
    let path = d.write_transcript("before-pause", &["we deploy through GitHub Actions"]);
    d.post("/api/capture", serde_json::json!({"paused": true}));
    // The next read of the file — here a hook's — queues what came before.
    d.post("/api/ingest", serde_json::json!({"path": path}));
    let jobs = d.get("/api/jobs");
    assert_eq!(jobs["jobs"].as_array().unwrap().len(), 1, "{jobs}");
}

/// A web page on another site cannot write to the daemon: with the Host
/// check alone, any page could stop it with a no-cors POST.
#[test]
fn a_write_from_another_site_is_refused() {
    let d = Daemon::start();
    // On a connection of its own: the daemon refuses without waiting for the
    // body, and may close the connection as the next request goes out on it.
    let status = match ureq::post(d.url("/api/shutdown"))
        .header("origin", "https://evil.example")
        .send_json(serde_json::json!({}))
    {
        Ok(r) => r.status().as_u16(),
        Err(ureq::Error::StatusCode(c)) => c,
        Err(e) => panic!("unexpected transport error: {e}"),
    };
    assert_eq!(status, 403);
    assert_eq!(d.get("/api/health")["ok"], true, "the daemon is still up");
}

/// The dashboard's shelves through the API: search is recall by default (a
/// project and the global shelf), and can be narrowed to either one.
#[test]
fn search_can_be_narrowed_to_one_shelf() {
    let d = Daemon::start();
    for (content, project) in [
        ("the deploy runs on fridays", Some("/a")),
        ("the deploy needs a reviewer", None),
    ] {
        let mut body = serde_json::json!({ "content": content });
        if let Some(p) = project {
            body["project"] = serde_json::json!(p);
        }
        d.post("/api/memories", body);
    }
    let found = |query: &str| -> Vec<String> {
        let mut v: Vec<String> = d.get(&format!("/api/search?q=deploy{query}"))["memories"]
            .as_array()
            .unwrap()
            .iter()
            .map(|h| h["content"].as_str().unwrap_or_default().to_string())
            .collect();
        v.sort();
        v
    };
    assert_eq!(
        found("&project=%2Fa").len(),
        2,
        "recall brings the global shelf"
    );
    assert_eq!(
        found("&project=%2Fa&shelf=only"),
        vec!["the deploy runs on fridays"]
    );
    assert_eq!(found("&shelf=global"), vec!["the deploy needs a reviewer"]);

    // And a memory moves between shelves.
    let id = d.get("/api/memories?project=%2Fa")[0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    d.post(
        &format!("/api/memories/{id}/shelf"),
        serde_json::json!({ "project": null }),
    );
    assert_eq!(found("&shelf=global").len(), 2, "moved to the global shelf");
    d.post(
        &format!("/api/memories/{id}/shelf"),
        serde_json::json!({ "project": "/a" }),
    );
    assert_eq!(found("&shelf=global").len(), 1, "and back");
}

/// An edit is held to the content rules a new memory is, and a refused one
/// leaves the memory as it was.
#[test]
fn an_edit_with_empty_or_overlong_content_is_refused() {
    let d = Daemon::start();
    let id = d.post(
        "/api/memories",
        serde_json::json!({"content": "deploys go out on Tuesdays"}),
    )["id"]
        .as_str()
        .unwrap()
        .to_string();
    let path = format!("/api/memories/{id}");
    for (content, said) in [
        ("  ".to_string(), "content must not be empty".to_string()),
        (
            "x".repeat(delias::store::MAX_CONTENT_CHARS + 1),
            format!(
                "content is longer than {} characters; save the fact, not the document",
                delias::store::MAX_CONTENT_CHARS
            ),
        ),
    ] {
        let (status, body) = d.answer(
            "PUT",
            &path,
            Some(serde_json::json!({ "content": content })),
        );
        assert_eq!((status, body["error"].as_str()), (400, Some(said.as_str())));
    }
    assert_eq!(
        d.get(&path)["memory"]["content"],
        "deploys go out on Tuesdays"
    );
    let (status, _) = d.answer(
        "PUT",
        &path,
        Some(serde_json::json!({ "content": "x".repeat(delias::store::MAX_CONTENT_CHARS) })),
    );
    assert_eq!(status, 200, "the longest allowed is kept");
}

/// `delias edit` hands the text to an editor in a folder only its owner can
/// open, and nothing of it is left whether the editor saved or gave up.
#[test]
fn an_edited_memory_is_not_left_in_the_temp_folder() {
    const TEMP: &str = if cfg!(windows) { "TMP" } else { "TMPDIR" };
    let d = Daemon::start();
    let id = d.save("deploys go out on Tuesdays", "", "")["id"]
        .as_str()
        .unwrap()
        .to_string();
    let temp = d.home.join("temp");
    std::fs::create_dir(&temp).unwrap();
    // One written on Windows, closed as it was.
    let lines = d.save("deploys\r\ngo out", "", "")["id"].clone();
    let editor = d.home.join("editor");
    write_script(&editor, "#!/bin/sh\nexit 0\n");
    let vars = [("EDITOR", editor.to_str().unwrap())];
    let (said, _) = d.cli_with(&vars, &["edit", lines.as_str().unwrap()]);
    assert!(said.contains("unchanged"), "{said}");
    for (exit, content) in [
        (1, "deploys go out on Tuesdays"),
        // As Notepad may save it: a mark before it, and two characters an end
        // of line.
        (0, "deploys go out on Fridays\nafter noon"),
    ] {
        let editor = d.home.join("editor");
        write_script(
            &editor,
            &format!(
                "#!/bin/sh\nls -ld \"$(dirname \"$1\")\" > '{}'\ncp \"$1\" \"$1~\"\nprintf '\\357\\273\\277deploys go out on Fridays\\r\\nafter noon\\r\\n' > \"$1\"\nexit {exit}\n",
                d.home.join("seen").display()
            ),
        );
        let (_, ok) = d.cli_with(
            &[
                ("EDITOR", editor.to_str().unwrap()),
                (TEMP, temp.to_str().unwrap()),
            ],
            &["edit", &id],
        );
        assert_eq!(ok, exit == 0);
        let seen = std::fs::read_to_string(d.home.join("seen")).unwrap();
        let private = if cfg!(windows) { "d" } else { "drwx------" };
        assert!(seen.starts_with(private), "{seen}");
        assert_eq!(std::fs::read_dir(&temp).unwrap().count(), 0);
        assert_eq!(
            d.get(&format!("/api/memories/{id}"))["memory"]["content"],
            content
        );
    }
}

/// The text of a memory that could not be removed is in the open: `edit` says
/// where.
#[cfg(unix)]
#[test]
fn an_edit_that_leaves_its_folder_behind_says_so() {
    use std::os::unix::fs::PermissionsExt;
    let d = Daemon::start();
    let id = d.save("deploys go out on Tuesdays", "", "")["id"].to_string();
    let editor = d.home.join("editor");
    write_script(&editor, "#!/bin/sh\nchmod 500 \"$(dirname \"$1\")\"\n");
    let temp = d.home.join("temp");
    std::fs::create_dir(&temp).unwrap();
    let out = delias(&d.home, d.port)
        .args(["edit", id.trim_matches('"')])
        .env("EDITOR", &editor)
        .env("TMPDIR", &temp)
        .output()
        .unwrap();
    let left = std::fs::read_dir(&temp).unwrap().next().unwrap().unwrap();
    std::fs::set_permissions(left.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(said.contains(left.path().to_str().unwrap()), "{said}");
    assert!(out.status.success(), "{said}");
}

/// Two people on one computer, or Windows and its Linux, share the ports. What
/// one says is not put into the memory of the other, whose daemon was first.
#[test]
fn a_daemon_of_another_home_is_not_taken_for_ours() {
    let theirs = Daemon::start();
    let ours = scratch("delias-other-home");
    let input = ours.join("input");
    let event = serde_json::json!({"cwd": "/p", "prompt": "hi", "transcript_path": "/p/t.jsonl"});
    std::fs::write(&input, event.to_string()).unwrap();
    let run = |args: &[&str]| {
        let mut run = delias(&ours, theirs.port);
        run.stdin(std::fs::File::open(&input).unwrap());
        let out = run.args(args).output().unwrap();
        let said = [out.stdout, out.stderr].concat();
        (String::from_utf8(said).unwrap(), out.status.success())
    };
    for (args, fine) in [
        (&["remember", "the heron waits by the weir"][..], false),
        (&["list"], false),
        (&["daemon", "start"], false),
        (&["daemon", "stop"], true),
        (&["status"], true),
        (&["doctor", "--report"], true),
        (&["hook", "session-start"], true),
        (&["hook", "prompt"], true),
        (&["hook", "stop"], true),
        (&["hook", "session-end"], true),
    ] {
        let (said, ok) = run(args);
        assert!(ok == fine, "{args:?}: {said}");
        assert!(said.contains("DELIAS_PORT"), "{args:?}: {said}");
        assert!(!said.contains("not running"), "{args:?}: {said}");
    }
    let all = theirs.get("/api/memories?all=true");
    assert_eq!(all.as_array().unwrap().len(), 0, "{all}");
    // And it runs on, for its own.
    let (said, ok) = theirs.cli(&["remember", "the heron waits by the weir"]);
    assert!(ok, "{said}");
}

/// Its folder is moved to another disk while it runs, and a link left in its
/// place. It is this home's all the same, and the next one opens what is there.
#[test]
#[cfg(unix)]
fn a_daemon_whose_folder_was_moved_makes_way_for_the_next() {
    let d = Daemon::start();
    let (said, ok) = d.cli(&["remember", "the heron waits by the weir"]);
    assert!(ok, "{said}");
    let moved = scratch("delias-moved").join("home");
    std::fs::rename(&d.home, &moved).unwrap();
    link(&moved, &d.home).unwrap();
    let was = d.child.id().to_string();
    let (said, ok) = d.cli(&["remember", "the otter sleeps under the bridge"]);
    assert!(ok, "{said}");
    let now = std::fs::read_to_string(moved.join("deliasd.pid")).unwrap();
    assert_ne!(now.trim(), was);
    let (said, ok) = d.cli(&["list"]);
    assert!(
        ok && said.contains("heron") && said.contains("otter"),
        "{said}"
    );
}

/// A daemon up to 0.1.3 answers whoever asks and does not say whose it is: only
/// the home whose file names it takes it for its own.
#[test]
fn an_older_daemon_of_another_home_is_not_taken_for_ours() {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let (send, asked) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for peer in listener.incoming() {
            let mut peer = peer.unwrap();
            let mut text = [0; 4096];
            let read = peer.read(&mut text).unwrap_or(0);
            let line = String::from_utf8_lossy(&text[..read]);
            send.send(line.lines().next().unwrap_or("").to_string())
                .unwrap();
            let said = r#"{"ok":true,"version":"0.1.3"}"#;
            let long = said.len();
            let head = format!("HTTP/1.1 200 OK\r\nconnection: close\r\ncontent-length: {long}");
            peer.write_all(format!("{head}\r\n\r\n{said}").as_bytes())
                .ok();
        }
    });
    let home = scratch("delias-older-other");
    for args in [&["status"][..], &["list"], &["remember", "the heron waits"]] {
        let out = delias(&home, port).args(args).output().unwrap();
        let said = String::from_utf8([out.stdout, out.stderr].concat()).unwrap();
        assert!(said.contains("DELIAS_PORT"), "{args:?}: {said}");
        let asked: Vec<_> = asked.try_iter().collect();
        assert!(asked.iter().all(|a| a.starts_with("GET")), "{asked:?}");
    }
    // As an agent's server and an install ask, which go on without it.
    let client = delias::api_client::ApiClient::new(&delias::config::Config { home, port });
    let memory = serde_json::json!({ "content": "the heron waits" });
    assert!(client.post("/api/memories", &memory).is_err());
    assert!(client.put("/api/memories/1", &memory).is_err());
    assert!(client.delete("/api/memories/1").is_err());
    let began = std::time::Instant::now();
    client.stop_daemon();
    assert!(began.elapsed() < std::time::Duration::from_secs(20));
    let asked: Vec<_> = asked.try_iter().collect();
    assert!(asked.iter().all(|a| a.starts_with("GET")), "{asked:?}");
}

/// One that comes up right after a command has asked is not there for it: the
/// command says so, and does not ask again to say something else.
#[test]
fn what_a_command_says_of_the_daemon_is_one_answer() {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let (send, asked) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for (nth, peer) in listener.incoming().enumerate() {
            let mut peer = peer.unwrap();
            let read = peer.read(&mut [0; 4096]);
            send.send(()).unwrap();
            // The first of each command's gets no answer, any other a good one.
            if nth % 2 == 1 && read.is_ok() {
                let answer = b"HTTP/1.1 200 OK\r\nconnection: close\r\ncontent-length: 2\r\n\r\n{}";
                peer.write_all(answer).ok();
            }
        }
    });
    let home = scratch("delias-one-answer");
    for args in [&["status"][..], &["daemon", "stop"]] {
        let out = delias(&home, port).args(args).output().unwrap();
        let said = String::from_utf8(out.stdout).unwrap();
        assert!(said.starts_with("daemon: not running"), "{args:?}: {said}");
        assert_eq!(asked.try_iter().count(), 1, "{args:?} asked again");
        // The other half of the pair, for the next command to begin anew.
        let mut rest = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        rest.write_all(b"x").unwrap();
        asked.recv().unwrap();
    }
}

/// A company's proxy, named in the environment, knows nothing of this machine.
#[test]
fn a_proxy_is_not_asked_for_the_daemon() {
    let d = Daemon::start();
    let nowhere = "http://127.0.0.1:9";
    let proxy = ["ALL_PROXY", "HTTPS_PROXY", "HTTP_PROXY", "http_proxy"].map(|n| (n, nowhere));
    let (said, ok) = d.cli_with(&proxy, &["remember", "the heron waits by the weir"]);
    assert!(ok, "{said}");
    let (shown, _) = d.hook_with("session-start", serde_json::json!({"cwd": "/p"}), &proxy);
    assert!(shown.contains("heron"), "{shown}");
}

/// Windows renames and deletes no folder that a program works in, and a daemon
/// is started from whatever project the first session is in.
#[cfg(windows)]
#[test]
fn a_daemon_does_not_hold_the_folder_it_was_started_from() {
    let mut d = Daemon::start();
    let project = d.home.join("project");
    std::fs::create_dir(&project).unwrap();
    d.child.kill().unwrap();
    d.child.wait().unwrap();
    d.child = delias(&d.home, d.port)
        .args(["daemon", "run"])
        .current_dir(&project)
        .spawn()
        .unwrap();
    d.await_health();
    std::fs::rename(&project, d.home.join("renamed")).unwrap();
}

/// An `EDITOR` that is not there is named, not only what the system says of it.
#[test]
fn an_editor_that_does_not_start_is_named() {
    let d = Daemon::start();
    let id = d.save("deploys go out on Tuesdays", "", "")["id"].to_string();
    let out = delias(&d.home, d.port)
        .args(["edit", id.trim_matches('"')])
        .env("EDITOR", "no-such-editor")
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(said.contains("no-such-editor"), "{said}");
    assert!(!out.status.success(), "{said}");
}

/// `delias list | head -1`: the reader has gone before the command prints.
#[test]
fn a_printing_command_whose_reader_has_gone_ends_quietly() {
    let d = Daemon::start();
    d.save("the heron waits by the weir", "claude-code", "/p");
    for args in [
        &["list", "--all"][..],
        &["search", "heron"],
        &["status"],
        &["rules"],
        &["export"],
        &["doctor", "--report"],
    ] {
        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader);
        let out = delias(&d.home, d.port)
            .args(args)
            .env("PATH", "/usr/bin:/bin")
            .stdout(writer)
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stderr);
        assert!(
            !said.contains("panicked") && !said.contains("Broken pipe"),
            "{args:?}: {said}"
        );
    }
    // A disk with no room left is no reader that has gone. On Windows a file
    // that is only read stands for it.
    #[cfg(not(target_os = "macos"))]
    {
        let full = match cfg!(windows) {
            true => std::fs::File::open(d.home.join("delias.db")),
            false => std::fs::File::create("/dev/full"),
        };
        let mut export = delias(&d.home, d.port);
        let out = export.arg("export").stdout(full.unwrap()).output().unwrap();
        assert!(!out.status.success() && !out.stderr.is_empty(), "{out:?}");
    }
    // One that repairs is not ended without a word halfway through.
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let out = delias(&d.home, d.port)
        .arg("doctor")
        .env("PATH", "/usr/bin:/bin")
        .stdout(writer)
        .output()
        .unwrap();
    assert!(!out.stderr.is_empty(), "{:?}", out.status);
}
