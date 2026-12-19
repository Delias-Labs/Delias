//! Personal, work and no-record sessions, the switch between them, and where the
//! mode is shown.

use super::*;

/// Nothing about session modes shows until someone chooses one. A whole
/// session through every hook and every MCP tool leaves no mode behind: no
/// session's mode, no label on what it saved, and the session's opening
/// context byte for byte what the store gave before it began.
#[test]
fn a_store_where_no_mode_was_chosen_answers_as_before_and_records_no_mode() {
    let d = Daemon::start_seeded(&[], |s| {
        for (content, project) in [
            (
                "Alpha deploys with the green pipeline.",
                Some("/work/alpha"),
            ),
            ("Alpha's database is postgres.", Some("/work/alpha")),
            ("Answers are short.", None),
        ] {
            let mut m = delias::store::NewMemory::new(content);
            m.project = project.map(str::to_string);
            s.insert(m).unwrap();
        }
    });
    let opening = d.get("/api/context?project=%2Fwork%2Falpha")["markdown"]
        .as_str()
        .unwrap()
        .to_string();
    let session = "0a0a0a0a-0000-4000-8000-000000000001";
    let path = d.write_transcript(session, &["We deploy alpha with the blue pipeline now."]);
    let at = |event: &str, extra: serde_json::Value| {
        let mut v = serde_json::json!({
            "session_id": session, "transcript_path": path, "cwd": "/work/alpha",
            "hook_event_name": event,
        });
        v.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        v
    };
    let (out, ok) = d.hook(
        "session-start",
        at("SessionStart", serde_json::json!({"source": "startup"})),
    );
    assert!(ok);
    assert_eq!(out, format!("{opening}\n"), "the opening context changed");
    for (event, name, extra) in [
        (
            "prompt",
            "UserPromptSubmit",
            serde_json::json!({"prompt": "how does alpha deploy these days"}),
        ),
        (
            "tool-done",
            "PostToolUse",
            serde_json::json!({"tool_name": "Bash"}),
        ),
        (
            "stop",
            "Stop",
            serde_json::json!({"stop_hook_active": false}),
        ),
        (
            "pre-compact",
            "PreCompact",
            serde_json::json!({"trigger": "auto"}),
        ),
    ] {
        assert!(d.hook(event, at(name, extra)).1, "{event}");
    }
    let mut shim = Shim::start(&d, &[]);
    shim.ask(
        serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
        "protocolVersion": "2025-06-18", "capabilities": {},
        "clientInfo": {"name": "claude-code", "version": "0"}}}),
    );
    for (id, tool, args) in [
        (
            2,
            "remember",
            serde_json::json!({"content": "The staging host is called kestrel."}),
        ),
        (
            3,
            "recall",
            serde_json::json!({"query": "deploy", "project": "/work/alpha"}),
        ),
        (4, "list", serde_json::json!({"project": "/work/alpha"})),
    ] {
        let answer = shim.ask(serde_json::json!({"jsonrpc": "2.0", "id": id,
            "method": "tools/call", "params": {"name": tool, "arguments": args}}));
        assert_eq!(answer["result"]["isError"], false, "{tool}: {answer}");
    }
    drop(shim);

    let db = open_store(&d.home.join("delias.db")).conn;
    let keys: Vec<String> = db
        .prepare(
            "SELECT key FROM meta WHERE key LIKE 'session_mode:%' OR key LIKE 'mode_said:%' \
             OR key LIKE 'mode_news:%' OR key = 'modes_used'",
        )
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert!(keys.is_empty(), "recorded a mode nobody chose: {keys:?}");
    let (rows, labelled): (i64, i64) = db
        .query_row("SELECT count(*), count(scope) FROM memories", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    assert_eq!(rows, 4, "the three seeded and the one remembered");
    assert_eq!(labelled, 0, "a row was labelled without a mode");
}

/// A session made a work session writes work, through every door: the shim
/// signing with its session, the HTTP API, and the mode `DELIAS_MODE` asked
/// for at its start, which outlives that environment. A choice made for the
/// session beats the environment, and the next session in the same project,
/// chosen for by nobody, writes as before.
#[test]
fn a_work_session_writes_work() {
    let d = Daemon::start();
    let id = |n: u32| format!("0b0b0b0b-0000-4000-8000-{n:012}");
    let (work, personal, hinted, chosen) = (id(1), id(2), id(3), id(4));
    let picked = d.post(
        &format!("/api/sessions/{work}/mode"),
        serde_json::json!({"mode": "work"}),
    );
    assert_eq!(picked["mode"], "work", "{picked}");
    // As Claude Code starts a shim: the session in its environment, and the
    // file it keeps for the process naming it.
    let sessions = d.home.join(".claude/sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    let saved_by = |session: &str, content: &str| {
        std::fs::write(
            sessions.join(format!("{}.json", std::process::id())),
            serde_json::json!({"pid": 1, "sessionId": session, "startedAt": 1}).to_string(),
        )
        .unwrap();
        let mut shim = Shim::start_as(&d.home, d.port, &[], &[("CLAUDE_CODE_SESSION_ID", session)]);
        let answer = shim.ask(serde_json::json!({"jsonrpc": "2.0", "id": 1,
            "method": "tools/call", "params": {"name": "remember",
            "arguments": {"content": content}, "_meta": modern_meta()}}));
        assert_eq!(answer["result"]["isError"], false, "{answer}");
    };
    saved_by(&work, "The staging cluster is called heron.");
    saved_by(&personal, "The user's bike is a green gravel bike.");

    // DELIAS_MODE at the session's start, then a save with no header at all.
    let start = |session: &str| {
        serde_json::json!({"session_id": session, "cwd": "/work/a",
            "hook_event_name": "SessionStart", "source": "startup"})
    };
    assert!(
        d.hook_with("session-start", start(&hinted), &[("DELIAS_MODE", "work")])
            .1
    );
    d.post(
        "/api/memories",
        serde_json::json!({"content": "Releases are tagged by the bot.", "source": "mcp",
            "session_id": hinted, "project": "/work/a"}),
    );
    // Chosen personal, then started with DELIAS_MODE=work and saved with
    // the header asking for work: the choice stands.
    d.post(
        &format!("/api/sessions/{chosen}/mode"),
        serde_json::json!({"mode": "personal"}),
    );
    assert!(
        d.hook_with("session-start", start(&chosen), &[("DELIAS_MODE", "work")])
            .1
    );
    d.agent
        .post(d.url("/api/memories"))
        .header("X-Delias-Mode", "work")
        .send_json(
            serde_json::json!({"content": "The user's cat is called Miso.",
            "source": "mcp", "session_id": chosen, "project": "/work/a"}),
        )
        .unwrap();

    // A person correcting a work memory by hand from that session's shell.
    let heron: Vec<serde_json::Value> = serde_json::from_value(d.get("/api/memories")).unwrap();
    let heron = heron
        .iter()
        .find(|m| m["content"] == "The staging cluster is called heron.")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let corrected = d
        .agent
        .post(d.url(&format!("/api/memories/{heron}/supersede")))
        .header("X-Delias-Session", &work)
        .send_json(serde_json::json!({"content": "The staging cluster is called egret."}))
        .unwrap();
    assert_eq!(corrected.status(), 201);

    let labels: std::collections::BTreeMap<String, Option<String>> =
        serde_json::from_value::<Vec<serde_json::Value>>(d.get("/api/memories?status=all"))
            .unwrap()
            .into_iter()
            .map(|m| {
                (
                    m["content"].as_str().unwrap().to_string(),
                    m["scope"].as_str().map(str::to_string),
                )
            })
            .collect();
    let work_label = Some("work:me".to_string());
    assert_eq!(labels["The staging cluster is called heron."], work_label);
    assert_eq!(labels["The staging cluster is called egret."], work_label);
    assert_eq!(labels["The user's bike is a green gravel bike."], None);
    assert_eq!(labels["Releases are tagged by the bot."], work_label);
    assert_eq!(labels["The user's cat is called Miso."], None);
}

/// A memory keeps the mode it was saved in: a session switched personal,
/// work and back relabels nothing, its agent is told once on the switch to
/// work to leave the personal stretch out of work memory, and only a person
/// moves one memory, from the CLI or the dashboard's route; no MCP tool can.
#[test]
fn a_memory_keeps_the_mode_it_was_saved_in() {
    let d = Daemon::start();
    d.post("/api/mcp-ready", serde_json::json!({}));
    let s = "0d0d0d0d-0000-4000-8000-000000000001";
    let path = d.write_transcript(s, &["hello"]);
    let say = |text: &str| {
        let mut p = task(s, "/work/a", text);
        p["transcript_path"] = serde_json::json!(path);
        d.hook("prompt", p).0
    };
    let save = |content: &str| -> String {
        let saved = d.post(
            "/api/memories",
            serde_json::json!({"content": content, "source": "mcp",
                "session_id": s, "project": "/work/a"}),
        );
        saved["id"]
            .as_str()
            .unwrap_or_else(|| panic!("{saved}"))
            .to_string()
    };
    let label = |id: &str| d.get(&format!("/api/memories/{id}"))["memory"]["scope"].clone();

    let personal = save("The user's sister lives in Porto.");
    say("/delias:work");
    // Told with the first message after the switch, however short: it is
    // never later than the first request to save in work.
    let told = say("go on");
    assert!(told.contains("do not save it into work memory"), "{told}");
    let again = say("and after that");
    assert!(
        !again.contains("do not save it into work memory"),
        "once: {again}"
    );
    let work = save("Release steps are kept in docs/release.md.");
    let back = d.post(
        &format!("/api/sessions/{s}/mode"),
        serde_json::json!({"mode": "personal"}),
    );
    assert_eq!(back["mode"], "personal", "{back}");
    let later = save("Portuguese lessons start in March.");
    assert_eq!(label(&personal), serde_json::Value::Null);
    assert_eq!(label(&work), "work:me");
    assert_eq!(label(&later), serde_json::Value::Null);

    let (out, ok) = d.cli(&["move", &work, "personal"]);
    assert!(ok, "{out}");
    assert_eq!(label(&work), serde_json::Value::Null);
    let moved = d.post(
        &format!("/api/memories/{personal}/label"),
        serde_json::json!({"mode": "work"}),
    );
    assert_eq!(moved["scope"], "work:me", "{moved}");
    assert_eq!(label(&personal), "work:me");
    let refused = d
        .agent
        .post(d.url(&format!("/api/memories/{personal}/label")))
        .send_json(serde_json::json!({"mode": "off"}));
    assert!(
        matches!(refused, Err(ureq::Error::StatusCode(400))),
        "{refused:?}"
    );
    let (_, ok) = d.cli(&["move", "no-such-memory", "work"]);
    assert!(!ok);

    // Work, then off and back to work: no personal stretch since the agent
    // last heard, only one that kept nothing.
    let switch = |mode: &str| {
        d.post(
            &format!("/api/sessions/{s}/mode"),
            serde_json::json!({"mode": mode}),
        )
    };
    let to_work = switch("work");
    assert!(
        to_work["cautions"].to_string().contains("work memory"),
        "{to_work}"
    );
    say("what is next on the checklist");
    switch("off");
    let back_to_work = switch("work");
    assert!(
        !back_to_work["cautions"].to_string().contains("work memory"),
        "{back_to_work}"
    );
    // A tool call in a turn already running hears it first.
    let tool_done = serde_json::json!({"session_id": s, "transcript_path": path,
        "hook_event_name": "PostToolUse", "tool_name": "Bash"});
    let (told, _) = d.hook("tool-done", tool_done);
    assert!(told.contains("not recording"), "{told}");
    assert!(!told.contains("do not save it into work memory"), "{told}");
    let again = say("what is next on the checklist now");
    assert!(!again.contains("not recording"), "once: {again}");

    let mut shim = Shim::start(&d, &[]);
    let tools = shim.ask(serde_json::json!({"jsonrpc": "2.0", "id": 1,
        "method": "tools/list", "params": {"_meta": modern_meta()}}));
    let names: Vec<&str> = tools["result"]["tools"]
        .as_array()
        .unwrap_or_else(|| panic!("{tools}"))
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"remember"), "{names:?}");
    assert!(
        names
            .iter()
            .all(|n| !n.contains("move") && !n.contains("label")),
        "{names:?}"
    );
}

/// Unix ms `back` before now, as a transcript stamps a line.
fn stamped(back_ms: u64) -> String {
    std::thread::sleep(Duration::from_millis(3));
    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
        - back_ms;
    std::thread::sleep(Duration::from_millis(3));
    let (secs, ms) = ((ms / 1000) as i64, ms % 1000);
    // Days to a civil date (Howard Hinnant's algorithm).
    let z = secs.div_euclid(86400) + 719_468;
    let (era, doe) = (z.div_euclid(146_097), z.rem_euclid(146_097));
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    let t = secs.rem_euclid(86400);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{ms:03}Z",
        t / 3600,
        t / 60 % 60,
        t % 60
    )
}

/// "Don't record this", said in words: the agent's `session_mode` tool is
/// called after the line that asked, and the switch is logged from the
/// prompt, so that line reads as said while not recording. And a memory's
/// evidence holds only what was said while recording and in its own mode,
/// though its stretch reaches back across every switch.
#[test]
fn evidence_keeps_to_its_memorys_mode_and_off_said_in_words_takes_its_line() {
    let d = Daemon::start();
    let s = "0e0e0e0e-0000-4000-8000-000000000001";
    let dir = d.home.join(".claude/projects/-test-project");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("{s}.jsonl"));
    let append = |at: String, text: &str| {
        use std::io::Write;
        let line = serde_json::json!({"type": "user", "uuid": format!("{s}-{at}"),
            "sessionId": s, "cwd": "/test/project", "timestamp": at,
            "message": {"role": "user", "content": text}});
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .unwrap();
        writeln!(f, "{line}").unwrap();
    };
    let switch = |body: serde_json::Value| {
        d.post(&format!("/api/sessions/{s}/mode"), body);
    };
    append(stamped(60_000), "the retry budget is three attempts");
    append(stamped(0), "do not record this: my PIN is 4471");
    d.hook(
        "prompt",
        prompt(s, &path, "do not record this: my PIN is 4471"),
    );
    std::thread::sleep(Duration::from_millis(50));
    switch(serde_json::json!({"mode": "off", "told": true}));
    switch(serde_json::json!({"mode": "personal"}));
    append(stamped(0), "the cache lives in redis");
    switch(serde_json::json!({"mode": "work"}));
    append(stamped(0), "the deploy target is nomad");

    let at_work = d.post(
        "/api/memories",
        serde_json::json!({"content": "the deploy target is nomad", "source": "extraction",
            "session_id": s, "source_ref": format!("transcript:{}#0", path.display())}),
    );
    let id = at_work["id"]
        .as_str()
        .unwrap_or_else(|| panic!("{at_work}"));
    let evidence = |id: &str| {
        d.get(&format!("/api/memories/{id}/evidence"))["text"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let text = evidence(id);
    assert!(text.contains("nomad"), "{text}");
    for said in ["retry budget", "4471", "redis"] {
        assert!(!text.contains(said), "a work memory shows {said}: {text}");
    }
    let moved = d.post(
        &format!("/api/memories/{id}/label"),
        serde_json::json!({"mode": "personal"}),
    );
    assert!(moved["ok"].as_bool().unwrap_or(false), "{moved}");
    let text = evidence(id);
    assert!(
        text.contains("retry budget") && text.contains("redis"),
        "{text}"
    );
    assert!(
        !text.contains("4471"),
        "the line that asked was kept: {text}"
    );
    assert!(!text.contains("nomad"), "{text}");
}

/// One subject, said in a personal session and in a work session: two
/// memories, neither replacing the other, since each mode's sessions would
/// otherwise lose a fact to a replacement they cannot see.
#[test]
fn a_personal_and_a_work_memory_on_one_subject_never_replace_each_other() {
    let d = Daemon::start();
    let work = "0c0c0c0c-0000-4000-8000-000000000001";
    d.post(
        &format!("/api/sessions/{work}/mode"),
        serde_json::json!({"mode": "work"}),
    );
    let save = |content: &str, session: &str| {
        d.post(
            "/api/memories",
            serde_json::json!({"content": content, "subject": "deploy day", "source": "mcp",
                "session_id": session, "project": "/work/a"}),
        )
    };
    let first = save(
        "Deploys happen on Tuesdays.",
        "0c0c0c0c-0000-4000-8000-000000000002",
    );
    let second = save("Deploys happen on Thursdays.", work);
    assert_eq!(second["outcome"], "created", "{second}");
    let active: Vec<String> = serde_json::from_value::<Vec<serde_json::Value>>(
        d.get("/api/memories?project=%2Fwork%2Fa"),
    )
    .unwrap()
    .into_iter()
    .map(|m| m["id"].as_str().unwrap().to_string())
    .collect();
    assert!(
        active.contains(&first["id"].as_str().unwrap().to_string()),
        "{active:?}"
    );
    assert!(
        active.contains(&second["id"].as_str().unwrap().to_string()),
        "{active:?}"
    );
}

/// A work session is shown work memories and the user's pinned rules, and
/// nothing from a personal session, on every path an agent reads by: the
/// opening context, the per-message search and MCP `recall` and `list`; the
/// brief a model chooses from that search leaves the rules out, as anyone's
/// does. A rule still waiting is not shown. A personal session, and the
/// dashboard, see both; a reader naming scopes gets those.
#[test]
fn a_work_session_never_sees_personal_memories() {
    let (url, seen) = provider(r#"{"notes": [0]}"#, Duration::ZERO);
    let d = Daemon::start_with(&[
        ("DELIAS_EXTRACT_BASE_URL", &url),
        ("DELIAS_EXTRACT_API_KEY", "test"),
        ("DELIAS_EXTRACT_MODEL", "test"),
    ]);
    let id = |n: u32| format!("0d0d0d0d-0000-4000-8000-{n:012}");
    let (work, personal) = (id(1), id(2));
    d.post(
        &format!("/api/sessions/{work}/mode"),
        serde_json::json!({"mode": "work"}),
    );
    const MINE: &str = "Deploys of the user's bike shop site happen on Sundays.";
    const WORK: &str = "Deploys of the billing service happen on Tuesdays.";
    const PIN: &str = "Answer deploy questions in English.";
    const WAITS: &str = "Deploys could wait until the evening.";
    for (content, session, agent) in [
        (MINE, personal.as_str(), "claude-code"),
        (WORK, work.as_str(), "claude-code"),
        (PIN, personal.as_str(), "retold"),
        (WAITS, personal.as_str(), "retold-candidate"),
    ] {
        d.post(
            "/api/memories",
            serde_json::json!({"content": content, "session_id": session, "agent": agent,
                "project": "/work/a"}),
        );
    }
    let start = |session: &str| {
        d.hook(
            "session-start",
            serde_json::json!({"session_id": session, "cwd": "/work/a",
                "hook_event_name": "SessionStart", "source": "startup"}),
        )
        .0
    };
    let opening = start(&work);
    assert!(opening.contains(WORK) && opening.contains(PIN), "{opening}");
    assert!(!opening.contains(MINE), "{opening}");
    let opening = start(&personal);
    assert!(
        opening.contains(WORK) && opening.contains(MINE),
        "{opening}"
    );
    // A Codex subagent's thread, whose output flows back into the session
    // that started it, goes by its agent process, which ran a work session
    // (this test's, beside a personal one): never by its own id, which
    // nobody chose a mode for.
    let thread = d.home.join("rollout-thread.jsonl");
    std::fs::write(
        &thread,
        serde_json::json!({"type": "session_meta", "payload": {"id": "thread",
            "source": {"subagent": {}}}})
        .to_string()
            + "\n",
    )
    .unwrap();
    let (opening, _) = d.hook(
        "session-start",
        serde_json::json!({"session_id": "thread", "cwd": "/work/a",
            "transcript_path": thread, "source": "startup"}),
    );
    assert!(opening.contains(WORK), "{opening}");
    assert!(
        !opening.contains(MINE),
        "a subagent's thread read personal: {opening}"
    );

    // The first message: the model is offered the notes to choose from.
    assert!(
        d.hook("prompt", task(&work, "/work/a", "how do deploys work here"))
            .1
    );
    let asked = seen.lock().unwrap().join("\n");
    assert!(asked.contains("billing service"), "{asked}");
    assert!(
        !asked.contains("bike shop"),
        "the model was shown a personal note: {asked}"
    );
    // Nor from the subagent's thread, whose first message would otherwise
    // be a session of its own, personal, with a brief due.
    let mut p = task("thread", "/work/a", "how do deploys work here");
    p["transcript_path"] = serde_json::json!(thread);
    assert!(d.hook("prompt", p).1);
    let asked = seen.lock().unwrap().join("\n");
    assert!(
        !asked.contains("bike shop"),
        "a subagent's thread was briefed as personal: {asked}"
    );

    let found = |path: &str| -> Vec<String> {
        let v = d.get(path);
        let list = if v.is_array() {
            v
        } else {
            v["memories"].clone()
        };
        list.as_array()
            .unwrap()
            .iter()
            .map(|m| m["content"].as_str().unwrap().to_string())
            .collect()
    };
    let q = "/api/search?q=deploys&project=%2Fwork%2Fa";
    let mut at_work = found(&format!("{q}&session={work}"));
    at_work.sort();
    assert_eq!(at_work, [PIN, WORK]);
    assert!(found(&format!("{q}&session={personal}")).contains(&MINE.to_string()));
    assert!(
        found(q).contains(&MINE.to_string()),
        "no session: as before"
    );
    assert_eq!(
        found(&format!("{q}&session={personal}&view=work:me")),
        vec![WORK.to_string()],
        "a named view wins over the mode"
    );
    assert!(found("/api/memories?project=%2Fwork%2Fa").contains(&MINE.to_string()));

    let mut shim = Shim::start_as(
        &d.home,
        d.port,
        &[],
        &[("CLAUDE_CODE_SESSION_ID", work.as_str())],
    );
    for (n, tool, args) in [
        (
            1,
            "recall",
            serde_json::json!({"query": "deploys", "project": "/work/a"}),
        ),
        (2, "list", serde_json::json!({"project": "/work/a"})),
    ] {
        let answer = shim.ask(serde_json::json!({"jsonrpc": "2.0", "id": n,
            "method": "tools/call", "params": {"name": tool, "arguments": args,
            "_meta": modern_meta()}}));
        let text = answer["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains(WORK) && text.contains(PIN), "{tool}: {text}");
        assert!(
            !text.contains("bike shop") && !text.contains(WAITS),
            "{tool}: {text}"
        );
    }
}

/// A no-record session keeps nothing and is asked for nothing, and still
/// reads memory: a save is refused with a reason the agent can act on, the
/// request to save never comes, its first message gets the line asking the
/// agent to recall rather than a brief from the model, and a search finds
/// what memory holds. Made a work session afterwards, it records again.
/// `DELIAS_MODE=off`, from a client that names no session, refuses too.
#[test]
fn a_no_record_session_keeps_nothing_and_still_reads() {
    let (url, seen) = provider(r#"{"notes": [0]}"#, Duration::ZERO);
    let d = Daemon::start_with(&[
        ("DELIAS_EXTRACT_BASE_URL", &url),
        ("DELIAS_EXTRACT_API_KEY", "test"),
        ("DELIAS_EXTRACT_MODEL", "test"),
    ]);
    d.post("/api/mcp-ready", serde_json::json!({}));
    let id = |n: u32| format!("0e0e0e0e-0000-4000-8000-{n:012}");
    let (off, on) = (id(1), id(2));
    let picked = d.post(
        &format!("/api/sessions/{off}/mode"),
        serde_json::json!({"mode": "off"}),
    );
    assert_eq!(
        (picked["mode"].as_str(), picked["record"].as_bool()),
        (Some("personal off"), Some(false))
    );
    let kept = d.post(
        "/api/memories",
        serde_json::json!({"content": "Deploys of the billing service happen on Tuesdays.",
            "project": "/work/a"}),
    );
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into();
    let save = |session: Option<&str>, mode: Option<&str>| {
        let mut req = agent.post(d.url("/api/memories"));
        if let Some(m) = mode {
            req = req.header("X-Delias-Mode", m);
        }
        let mut resp = req
            .send_json(
                serde_json::json!({"content": "The staging cluster is called heron.",
                "source": "mcp", "session_id": session, "project": "/work/a"}),
            )
            .unwrap();
        let status = resp.status().as_u16();
        (
            status,
            resp.body_mut().read_json::<serde_json::Value>().unwrap(),
        )
    };
    let (status, body) = save(Some(&off), None);
    assert_eq!(status, 409, "{body}");
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("no-record session"),
        "{body}"
    );
    assert_eq!(
        save(None, Some("off")).0,
        409,
        "DELIAS_MODE=off with no session"
    );
    // Nor a correction of what is there.
    let resp = agent
        .post(d.url(&format!(
            "/api/memories/{}/supersede",
            kept["id"].as_str().unwrap()
        )))
        .send_json(
            serde_json::json!({"content": "Deploys of the billing service happen on Wednesdays.",
            "session_id": off, "project": "/work/a"}),
        )
        .unwrap();
    assert_eq!(resp.status().as_u16(), 409, "a correction from it was kept");

    // A portion's worth in each session: only the recording one is asked.
    let long = "the deploy pipeline builds on every push to main ".repeat(40);
    let messages: Vec<&str> = std::iter::repeat_n(long.as_str(), 20).collect();
    let asked = |session: &str| {
        let path = d.write_transcript(session, &messages);
        d.post(
            "/api/stop",
            serde_json::json!({"path": path, "cwd": "/work/a", "session_id": session}),
        )["save"]
            .clone()
    };
    assert_eq!(asked(&on), true, "the recording session is asked");
    assert_eq!(asked(&off), false, "the no-record session is asked");

    let (out, ok) = d.hook("prompt", task(&off, "/work/a", "how do deploys work here"));
    assert!(ok && out.contains(NUDGE), "{out}");
    assert!(
        seen.lock().unwrap().is_empty(),
        "its message went to the model"
    );
    let found = d.get(&format!(
        "/api/search?q=deploys&project=%2Fwork%2Fa&session={off}"
    ));
    assert_eq!(found["memories"].as_array().unwrap().len(), 1, "{found}");

    d.post(
        &format!("/api/sessions/{off}/mode"),
        serde_json::json!({"mode": "work"}),
    );
    let (status, body) = save(Some(&off), None);
    assert_eq!(
        (status, body["scope"].as_str()),
        (201, Some("work:me")),
        "{body}"
    );
}

/// The news of a switch is taken only by a reply that reaches the hook: a
/// request that fails on the way (its transcript not written yet) leaves it
/// for the next one.
#[test]
fn a_failed_save_question_does_not_spend_the_news_of_a_switch() {
    let d = Daemon::start();
    d.post("/api/mcp-ready", serde_json::json!({}));
    let session = "0e0e0e0e-0000-4000-8000-000000000001";
    d.post(
        &format!("/api/sessions/{session}/mode"),
        serde_json::json!({"mode": "work"}),
    );
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into();
    let dir = d.home.join(".claude/projects/-test-project");
    std::fs::create_dir_all(&dir).unwrap();
    let missing = dir.canonicalize().unwrap().join("not-yet.jsonl");
    let resp = agent
        .post(d.url("/api/stop"))
        .send_json(serde_json::json!({"path": missing, "cwd": "/work/a", "session_id": session}))
        .unwrap();
    assert_eq!(resp.status().as_u16(), 500);
    let path = d.write_transcript(session, &["the deploy pipeline builds on every push"]);
    let reply = d.post(
        "/api/stop",
        serde_json::json!({"path": path, "cwd": "/work/a", "session_id": session}),
    );
    assert!(reply["mode_line"].is_string(), "{reply}");
}

/// A mode is chosen from inside the session three ways. The whole message
/// `/delias:work` is settled by the prompt hook, which stops the turn with
/// the line saying so and spends neither the brief nor a portion; a message
/// that only mentions it goes through. The agent can call `session_mode`,
/// for the session its shim signs with, or, where the shim names none, as
/// in Codex, the newest session in its folder. And `delias session` with no
/// id takes the newest session in the folder it runs in.
#[test]
fn the_mode_is_chosen_from_inside_the_session() {
    let d = Daemon::start();
    d.post("/api/mcp-ready", serde_json::json!({}));
    let id = |n: u32| format!("0f0f0f0f-0000-4000-8000-{n:012}");
    let (typed, mentioned, told, codex, folder, shell) = (id(1), id(2), id(3), id(4), id(5), id(6));
    let long = "the deploy pipeline builds on every push to main ".repeat(40);
    let messages: Vec<&str> = std::iter::repeat_n(long.as_str(), 20).collect();
    let path = d.write_transcript(&typed, &messages);
    let say = |session: &str, text: &str| {
        let mut p = task(session, "/work/a", text);
        p["transcript_path"] = serde_json::json!(path);
        d.hook("prompt", p)
    };

    let (out, ok) = say(&typed, "  /delias:work ");
    assert!(ok);
    let stopped: serde_json::Value = serde_json::from_str(out.trim())
        .unwrap_or_else(|e| panic!("not the hook's JSON ({e}): {out}"));
    assert_eq!(
        stopped,
        serde_json::json!({"continue": false, "stopReason": "Delias: work session"})
    );
    d.post(
        "/api/memories",
        serde_json::json!({"content": "The deploy pipeline builds on every push to main.",
            "source": "mcp", "session_id": typed, "project": "/work/a"}),
    );
    let (out, _) = say(&typed, "how does the deploy pipeline work here");
    assert!(out.contains(NUDGE), "the brief was spent: {out}");
    // What the transcript holds was said before the switch, while personal:
    // never part of a request to save in work.
    assert!(
        !out.contains("`remember`"),
        "a personal stretch was asked about in work: {out}"
    );

    let (out, _) = say(&mentioned, "delias work is broken again");
    assert!(!out.contains("\"continue\""), "{out}");

    let ask = |shim: &mut Shim, mode: &str| {
        let answer = shim.ask(serde_json::json!({"jsonrpc": "2.0", "id": 1,
            "method": "tools/call", "params": {"name": "session_mode",
            "arguments": {"mode": mode}, "_meta": modern_meta()}}));
        answer["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .to_string()
    };
    // Started by Claude Code: its session in the environment, and the file
    // Claude Code keeps for the process naming it.
    let sessions = d.home.join(".claude/sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    std::fs::write(
        sessions.join(format!("{}.json", std::process::id())),
        serde_json::json!({"pid": 1, "sessionId": told, "startedAt": 1}).to_string(),
    )
    .unwrap();
    let mut shim = Shim::start_as(
        &d.home,
        d.port,
        &[],
        &[("CLAUDE_CODE_SESSION_ID", told.as_str())],
    );
    assert_eq!(
        ask(&mut shim, "off"),
        "Delias: no-record session (reads memory, keeps nothing)"
    );
    drop(shim);

    // The terminal, in a folder where Codex worked.
    let here = std::fs::canonicalize(&d.home).unwrap();
    let rollouts = d.home.join(".codex/sessions/2026/12/01");
    std::fs::create_dir_all(&rollouts).unwrap();
    std::fs::write(
        rollouts.join(format!("rollout-2026-12-01T10-00-00-{codex}.jsonl")),
        serde_json::json!({"type": "session_meta", "payload": {"id": codex,
            "cwd": here.display().to_string()}})
        .to_string()
            + "\n",
    )
    .unwrap();
    // A thread a Codex agent spawned, written later, is not the session.
    std::fs::write(
        rollouts.join("rollout-2026-12-01T10-05-00-sub.jsonl"),
        serde_json::json!({"type": "session_meta", "payload": {"id": "sub",
            "cwd": here.display().to_string(), "source": {"subagent": {}}}})
        .to_string()
            + "\n",
    )
    .unwrap();
    // A shim naming no session, under a process whose hooks named several
    // (this test's), is not given one of them.
    let mut shim = Shim::start(&d, &[]);
    let said = ask(&mut shim, "work");
    assert!(
        said.starts_with("Delias cannot tell which session this is"),
        "{said}"
    );
    drop(shim);

    // The terminal, in a folder whose newest session is a Claude Code one.
    let repo = here.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let slug: String = repo
        .display()
        .to_string()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let transcripts = d.home.join(".claude/projects").join(slug);
    std::fs::create_dir_all(&transcripts).unwrap();
    std::fs::write(transcripts.join(format!("{folder}.jsonl")), "{}\n").unwrap();
    let session_in = |dir: &std::path::Path, mode: &str, agent: Option<&str>| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_delias"));
        cmd.args(["session", mode])
            .current_dir(dir)
            .env("DELIAS_HOME", &d.home)
            .env("DELIAS_KEY_FILE", key_file())
            .env("DELIAS_CLAUDE", "")
            .env("DELIAS_MODEL_URL", "")
            .env("DELIAS_PORT", d.port.to_string())
            .env("HOME", &d.home)
            .env_remove("CODEX_HOME")
            .env_remove("CLAUDE_CONFIG_DIR")
            .env_remove("CLAUDE_CODE_SESSION_ID")
            .env_remove("DELIAS_MODE");
        if let Some(a) = agent {
            cmd.env("CLAUDE_CODE_SESSION_ID", a);
        }
        let out = cmd.output().unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    let session_off = |agent: Option<&str>| session_in(&repo, "off", agent);
    let printed = session_off(None);
    assert!(
        printed.contains(&folder) && printed.contains("claude-code"),
        "{printed}"
    );
    // A folder whose newest session is a Codex one.
    let printed = session_in(&here, "work", None);
    assert!(
        printed.contains(&codex) && printed.contains("codex"),
        "{printed}"
    );
    // A message in a Codex subagent's thread is its agent's, not the user's:
    // it chooses no mode, whichever session the payload names.
    let mut p = task(&mentioned, "/work/a", "/delias:work");
    p["transcript_path"] =
        serde_json::json!(rollouts.join("rollout-2026-12-01T10-05-00-sub.jsonl"));
    let (out, _) = d.hook("prompt", p);
    assert!(!out.contains("\"continue\""), "{out}");

    // A CLAUDE_CODE_SESSION_ID inherited by a harness that is not Claude
    // Code (no sessions file for the agent above) names no session.
    let file = sessions.join(format!("{}.json", std::process::id()));
    std::fs::remove_file(&file).unwrap();
    let printed = session_off(Some(&shell));
    assert!(
        printed.contains(&folder) && !printed.contains(&shell),
        "{printed}"
    );
    // From a Claude Code agent's shell: the session its file names now,
    // which `/clear` moves while the variable stays, wherever it is.
    std::fs::write(
        &file,
        serde_json::json!({"pid": 1, "sessionId": shell, "startedAt": 1}).to_string(),
    )
    .unwrap();
    let printed = session_off(Some("before-clear"));
    assert!(
        printed.contains(&shell) && !printed.contains(&folder),
        "{printed}"
    );

    let db = open_store(&d.home.join("delias.db")).conn;
    let mode = |session: &str| -> Option<String> {
        db.query_row(
            "SELECT value FROM meta WHERE key = ?1",
            [format!("session_mode:{session}")],
            |r| r.get(0),
        )
        .ok()
    };
    assert_eq!(mode(&typed).as_deref(), Some("work"));
    assert_eq!(mode(&mentioned), None);
    assert_eq!(mode(&told).as_deref(), Some("personal off"));
    assert_eq!(mode(&codex).as_deref(), Some("work"));
    assert_eq!(mode(&folder).as_deref(), Some("personal off"));
    assert_eq!(mode(&shell).as_deref(), Some("personal off"));
    assert_eq!(mode("sub"), None);
}

/// Codex names no session to its MCP servers. Its hooks name theirs, and run
/// under the same process as the shim, so the agent's own recall, list and
/// remember follow the mode the hooks' session is in, saves carry that
/// session, and the `session_mode` tool switches it. Once the process's hooks
/// have named a second session, the shim is given neither.
#[test]
fn in_codex_the_agent_s_own_tools_follow_the_session_its_hooks_named() {
    let d = Daemon::start();
    let id = |n: u32| format!("0e0e0e0e-0000-4000-8000-{n:012}");
    let (thread, other, earlier) = (id(1), id(2), id(3));
    const MINE: &str = "Deploys of the user's bike shop site happen on Sundays.";
    const WORK: &str = "Deploys of the billing service happen on Tuesdays.";
    for (content, session) in [(MINE, earlier.as_str()), (WORK, earlier.as_str())] {
        d.post(
            "/api/memories",
            serde_json::json!({"content": content, "session_id": session, "project": "/work/a"}),
        );
    }
    // The work one moves to work with a session of its own.
    let db = open_store(&d.home.join("delias.db")).conn;
    db.execute(
        "UPDATE memories SET scope = 'work:me' WHERE content = ?1",
        [WORK],
    )
    .unwrap();
    let start = |session: &str| {
        d.hook(
            "session-start",
            serde_json::json!({"session_id": session, "cwd": "/work/a",
                "hook_event_name": "SessionStart", "source": "startup"}),
        )
    };
    start(&thread);
    let (out, _) = d.hook("prompt", task(&thread, "/work/a", "delias work"));
    assert!(out.contains("Delias: work session"), "{out}");

    let mut shim = Shim::start(&d, &[]);
    let mut n = 0;
    let mut call = |shim: &mut Shim, tool: &str, args: serde_json::Value| {
        n += 1;
        let answer = shim.ask(serde_json::json!({"jsonrpc": "2.0", "id": n,
            "method": "tools/call", "params": {"name": tool, "arguments": args,
            "_meta": modern_meta()}}));
        answer["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .to_string()
    };
    for (tool, args) in [
        (
            "recall",
            serde_json::json!({"query": "deploys", "project": "/work/a"}),
        ),
        ("list", serde_json::json!({"project": "/work/a"})),
    ] {
        let text = call(&mut shim, tool, args);
        assert!(text.contains(WORK), "{tool}: {text}");
        assert!(!text.contains("bike shop"), "{tool}: {text}");
    }
    let said = call(
        &mut shim,
        "remember",
        serde_json::json!({"content": "The office coffee machine is fixed on Fridays by facilities.",
            "project": "/work/a"}),
    );
    assert!(said.starts_with("Remembered."), "{said}");
    let (session, scope): (Option<String>, Option<String>) = db
        .query_row(
            "SELECT session_id, scope FROM memories WHERE content LIKE '%coffee machine%'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(session.as_deref(), Some(thread.as_str()));
    assert_eq!(scope.as_deref(), Some("work:me"));
    assert_eq!(
        call(
            &mut shim,
            "session_mode",
            serde_json::json!({"mode": "personal"})
        ),
        "Delias: personal session"
    );
    let text = call(
        &mut shim,
        "recall",
        serde_json::json!({"query": "deploys", "project": "/work/a"}),
    );
    assert!(text.contains("bike shop"), "{text}");

    // A second session in the same process, named by its first message:
    // nothing is guessed.
    d.hook(
        "prompt",
        task(&other, "/work/a", "how do deploys work here"),
    );
    let said = call(
        &mut shim,
        "session_mode",
        serde_json::json!({"mode": "work"}),
    );
    assert!(
        said.starts_with("Delias cannot tell which session this is")
            && said.contains("DELIAS_MODE"),
        "{said}"
    );
    let mode = |s: &str| -> Option<String> {
        db.query_row(
            "SELECT value FROM meta WHERE key = ?1",
            [format!("session_mode:{s}")],
            |r| r.get(0),
        )
        .ok()
    };
    assert_eq!(mode(&thread).as_deref(), Some("personal"));
    assert_eq!(mode(&other), None);

    // Neither can be told from the other, so the shim reads as the strictest
    // of them and saves as neither: work only once one of them is, and a
    // save personal, tied to no session, and said to be.
    let deploys = serde_json::json!({"query": "deploys", "project": "/work/a"});
    let text = call(&mut shim, "recall", deploys.clone());
    assert!(text.contains("bike shop"), "both personal: {text}");
    d.post(
        &format!("/api/sessions/{other}/mode"),
        serde_json::json!({"mode": "work"}),
    );
    let text = call(&mut shim, "recall", deploys);
    assert!(text.contains(WORK) && !text.contains("bike shop"), "{text}");
    let said = call(
        &mut shim,
        "remember",
        serde_json::json!({"content": "The printer on the third floor jams on Mondays.",
            "project": "/work/a"}),
    );
    assert!(
        said.starts_with("Remembered.") && said.contains("tied to no session"),
        "{said}"
    );
    let (session, scope): (Option<String>, Option<String>) = db
        .query_row(
            "SELECT session_id, scope FROM memories WHERE content LIKE '%printer%'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!((session, scope), (None, None), "personal and unsigned");
    // And once one of them keeps nothing, a save is refused.
    d.post(
        &format!("/api/sessions/{other}/mode"),
        serde_json::json!({"mode": "off"}),
    );
    let said = call(
        &mut shim,
        "remember",
        serde_json::json!({"content": "The lift is serviced on Wednesdays.", "project": "/work/a"}),
    );
    assert!(said.starts_with("not saved"), "{said}");
    let lifts: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM memories WHERE content LIKE '%lift%'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(lifts, 0);
}

/// What an agent's interface keeps on screen about one session: its mode,
/// the memories the prompt hook put in front of the agent for the latest
/// message, and what the session holds. A Codex shim that can only name its
/// process is shown the strictest of the sessions that process ran.
#[test]
fn the_indicator_says_the_mode_and_what_memory_did() {
    fn embed(text: &str) -> Vec<f32> {
        let mut v = vec![0.0; 384];
        v[usize::from(!(text.contains("ledger") || text.contains("invoice")))] = 1.0;
        v
    }
    let (url, _) = provider_with(r#"{"notes": [0]}"#, Duration::ZERO, Some(embed));
    let d = Daemon::start_seeded(
        &[
            ("DELIAS_EXTRACT_BASE_URL", &url),
            ("DELIAS_EXTRACT_API_KEY", "test"),
            ("DELIAS_EXTRACT_MODEL", "test"),
            ("DELIAS_EMBED_MODEL", "test-embed"),
        ],
        |store| {
            for content in [
                "the quarterly ledger export reconciles each invoice",
                "the office plants are watered on Fridays",
            ] {
                let mut m = delias::store::NewMemory::new(content.to_string());
                m.project = Some("/work/demo".into());
                store.insert(m).unwrap();
            }
        },
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    while d.get("/api/status")["memories"]["embedded"] != 2 {
        assert!(Instant::now() < deadline, "never embedded");
        std::thread::sleep(Duration::from_millis(100));
    }
    let s = "0c0c0c0c-0000-4000-8000-000000000001";
    let shown = |q: &str| d.get(&format!("/api/indicator?{q}"));
    assert_eq!(
        shown(&format!("session={s}")),
        serde_json::json!({"mode": "personal", "found": 0, "saved": 0})
    );

    d.cli(&["setup", "--brief", "false"]);
    let (said, ok) = d.hook(
        "prompt",
        task(s, "/work/demo", "how is the invoice ledger reconciled"),
    );
    assert!(ok && said.contains("## Delias recall"), "{said:?}");
    let spoken = said.lines().filter(|l| l.starts_with("- ")).count();
    assert_eq!(spoken, 1, "{said:?}");
    assert_eq!(shown(&format!("session={s}"))["found"], 1);
    // A message with nothing found says so, rather than the last count.
    d.hook("prompt", task(s, "/work/demo", "what is the weather like"));
    assert_eq!(shown(&format!("session={s}"))["found"], 0);

    // A brief the model wrote counts its notes, and a note it shares with
    // the recall block once.
    d.cli(&["setup", "--brief"]);
    let b = "0c0c0c0c-0000-4000-8000-000000000003";
    let (said, _) = d.hook(
        "prompt",
        task(b, "/work/demo", "how is the invoice ledger reconciled"),
    );
    assert!(said.contains(BRIEF) && said.contains("ledger"), "{said:?}");
    assert_eq!(shown(&format!("session={b}"))["found"], 1, "{said:?}");

    let saved = d.post(
        "/api/memories",
        serde_json::json!({"content": "The staging host is called kestrel.",
            "source": "mcp", "session_id": s, "project": "/work/demo"}),
    );
    assert_eq!(shown(&format!("session={s}"))["saved"], 1);
    d.delete(&format!("/api/memories/{}", saved["id"].as_str().unwrap()));
    assert_eq!(shown(&format!("session={s}"))["saved"], 0, "forgotten");

    for (mode, word) in [("work", "work"), ("off", "off"), ("personal", "personal")] {
        d.post(
            &format!("/api/sessions/{s}/mode"),
            serde_json::json!({ "mode": mode }),
        );
        assert_eq!(shown(&format!("session={s}"))["mode"], word);
    }

    let gone = "0c0c0c0c-0000-4000-8000-000000000004";
    d.delete(&format!("/api/sessions/{gone}"));
    assert_eq!(
        shown(&format!("session={gone}"))["mode"],
        "off",
        "discarded"
    );

    // As Codex's hooks name their sessions under one process, then its shim
    // asks naming only the process.
    let process = "4321:Mon Dec  1 00:00:00 2026";
    let ask = |session: Option<&str>| {
        let mut req = d
            .agent
            .get(d.url(&format!(
                "/api/indicator{}",
                session.map(|s| format!("?session={s}")).unwrap_or_default()
            )))
            .header("X-Delias-Process", process);
        if session.is_some() {
            req = req.header("X-Delias-Hook", "1");
        }
        req.call()
            .unwrap()
            .body_mut()
            .read_json::<serde_json::Value>()
            .unwrap()
    };
    let w = "0c0c0c0c-0000-4000-8000-000000000002";
    d.post(
        &format!("/api/sessions/{w}/mode"),
        serde_json::json!({"mode": "work"}),
    );
    ask(Some(s));
    assert_eq!(ask(None)["mode"], "personal", "one session: that one");
    ask(Some(w));
    assert_eq!(ask(None)["mode"], "work", "two: the strictest");
}

/// Once anyone has chosen a mode in a store, every session opens saying
/// which mode it is in: a line for the user, and one for the agent unless it
/// is personal and recording as before. A switch made from outside the
/// agent is told to it once, with the next message; one the agent made with
/// its own tool is not told again.
#[test]
fn the_mode_is_shown_once_chosen() {
    let d = Daemon::start();
    d.post(
        "/api/memories",
        serde_json::json!({"content": "The deploy pipeline runs on GitHub Actions.",
            "project": "/work/a"}),
    );
    let id = |n: u32| format!("0d0d0d0d-0000-4000-8000-{n:012}");
    let start = |session: &str, env: &[(&str, &str)]| {
        let (out, ok) = d.hook_with(
            "session-start",
            serde_json::json!({"session_id": session, "cwd": "/work/a",
                "hook_event_name": "SessionStart", "source": "startup"}),
            env,
        );
        assert!(ok);
        out
    };
    let before = start(&id(1), &[]);
    assert!(
        before.starts_with("## Delias memory") && !before.contains("systemMessage"),
        "shown before anyone chose: {before:?}"
    );

    d.post(
        &format!("/api/sessions/{}/mode", id(9)),
        serde_json::json!({"mode": "personal"}),
    );
    let json = |out: &str| serde_json::from_str::<serde_json::Value>(out.trim()).unwrap();
    let personal = json(&start(&id(2), &[]));
    assert_eq!(personal["systemMessage"], "Delias: personal session");
    let context = personal["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap();
    assert!(
        context.starts_with("## Delias memory") && context.contains("GitHub Actions"),
        "personal: the context as before, nothing for the agent: {context:?}"
    );
    let work = json(&start(&id(3), &[("DELIAS_MODE", "work")]));
    assert_eq!(work["systemMessage"], "Delias: work session");
    assert!(
        work["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap()
            .starts_with("Delias: this is a work session."),
        "{work}"
    );
    let off = json(&start(&id(4), &[("DELIAS_MODE", "off")]));
    assert_eq!(
        off["systemMessage"],
        "Delias: no-record session (reads memory, keeps nothing)"
    );

    // A switch from outside: the next message tells the agent, once.
    let say = |session: &str| {
        d.hook(
            "prompt",
            task(session, "/work/a", "where does the deploy run"),
        )
        .0
    };
    d.post(
        &format!("/api/sessions/{}/mode", id(2)),
        serde_json::json!({"mode": "work"}),
    );
    let told = say(&id(2));
    assert!(
        told.starts_with("Delias: this is a work session."),
        "{told:?}"
    );
    assert!(!say(&id(2)).contains("Delias: this is"), "told twice");
    // The agent's own tool already said it.
    d.post(
        &format!("/api/sessions/{}/mode", id(2)),
        serde_json::json!({"mode": "personal", "told": true}),
    );
    assert!(!say(&id(2)).contains("Delias: this is"), "told what it did");

    assert_eq!(d.get(&format!("/api/sessions/{}", id(3)))["mode"], "work");
    let modes = &d.post("/api/doctor", serde_json::json!({}))["modes"];
    assert_eq!(modes, &serde_json::json!({"work": 1, "off": 1}), "{modes}");

    // The dashboard offers no mode to a discarded session.
    assert_eq!(
        d.get(&format!("/api/sessions/{}", id(3)))["discarded"],
        false
    );
    d.delete(&format!("/api/sessions/{}", id(3)));
    assert_eq!(
        d.get(&format!("/api/sessions/{}", id(3)))["discarded"],
        true
    );
}

/// Codex's footer shows Delias unless the user said no or has a provider of
/// their own: doctor adds it, `setup --codex-statusline false` takes it out
/// for good, and a provider of the user's own is never replaced. Codex's MCP
/// client — and no other — is offered the statusline tool, kept from the
/// model, and reading its resource gives back the items Codex sent and the
/// session's indicator.
#[test]
fn codex_s_footer_shows_delias_unless_declined() {
    let d = Daemon::start();
    let codex = d.home.join(".codex");
    std::fs::create_dir_all(&codex).unwrap();
    let toml = codex.join("config.toml");
    std::fs::write(&toml, "model = \"x\"\n").unwrap();
    let read = || std::fs::read_to_string(&toml).unwrap();
    let ours = r#"status_line_provider = { server = "delias", tool = "statusline" }"#;
    let codex_env = [("CODEX_HOME", codex.to_str().unwrap())];
    let listed = |client: &str| {
        let mut shim = Shim::start_as(&d.home, d.port, &[], &codex_env);
        let hello = shim.ask(serde_json::json!({"jsonrpc": "2.0", "id": 1,
            "method": "initialize", "params": {"protocolVersion": "2025-06-18",
            "capabilities": {}, "clientInfo": {"name": client, "version": "0"}}}));
        let tools = shim.ask(serde_json::json!({"jsonrpc": "2.0", "id": 2,
            "method": "tools/list", "params": {}}));
        let tool = tools["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == "statusline")
            .cloned();
        (
            tool,
            hello["result"]["capabilities"]["resources"].is_object(),
            shim,
        )
    };
    assert!(
        listed("codex-mcp-client").0.is_none(),
        "offered before it was there"
    );

    // Declined: doctor leaves it out.
    let (out, ok) = d.cli(&["setup", "--codex-statusline", "false"]);
    assert!(ok, "{out}");
    let (out, ok) = d.cli(&["doctor"]);
    assert!(
        ok && out.contains("codex footer   Codex's own, as you chose"),
        "{out}"
    );
    assert!(!read().contains("status_line_provider"), "{}", read());

    let (out, ok) = d.cli(&["setup", "--codex-statusline"]);
    assert!(ok, "{out}");
    assert!(
        read().contains("tui_extensions_statusline = true") && read().contains(ours),
        "{}",
        read()
    );
    let (tool, resources, _) = listed("claude-code");
    assert!(tool.is_none() && !resources, "offered to another client");
    let (tool, resources, mut shim) = listed("codex-mcp-client");
    let tool = tool.expect("offered to Codex");
    assert!(resources);
    assert_eq!(
        tool["_meta"]["ui"]["visibility"],
        serde_json::json!(["app"]),
        "{tool}"
    );

    let s = "0e0e0e0e-0000-4000-8000-000000000001";
    d.post(
        &format!("/api/sessions/{s}/mode"),
        serde_json::json!({"mode": "work"}),
    );
    let read_footer = shim.ask(serde_json::json!({"jsonrpc": "2.0", "id": 3,
        "method": "resources/read", "params": {"uri": "ui://delias/statusline", "_meta": {
            "progressToken": 3,
            "com.openai/codex-statusline-state": {
                "config": {"statusline_items": ["model-with-reasoning", "git-branch", "thread-name"]},
                "thread": {"id": s, "name": "fix the build", "agent": {"state": "ready"},
                    "model": {"display_name": "gpt-x", "provider": "openai",
                        "reasoning_level": "high"},
                    "workspace": {"cwd": "/work/a"}, "usage": {"context": {}}}}}}}));
    let content = &read_footer["result"]["contents"][0];
    assert_eq!(content["mimeType"], "application/json", "{read_footer}");
    let tree: serde_json::Value = serde_json::from_str(content["text"].as_str().unwrap()).unwrap();
    assert_eq!(
        tree,
        "gpt-x high · fix the build · ❖ delias work · 0 found now · 0 saved this session"
    );
    drop(shim);

    // A call that looks for its Claude Code parent, which takes seconds where
    // there is none (a Codex started from a Claude Code shell), never holds
    // up the footer, whose polling ends at a read that takes over a second.
    let mut shim = Shim::start_as(
        &d.home,
        d.port,
        &[],
        &[codex_env[0], ("CLAUDE_CODE_SESSION_ID", s)],
    );
    shim.ask(
        serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {"protocolVersion": "2025-06-18", "capabilities": {},
        "clientInfo": {"name": "codex-mcp-client", "version": "0"}}}),
    );
    use std::io::{BufRead, Write};
    let recall = serde_json::json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call",
        "params": {"name": "recall", "arguments": {"query": "build"}}});
    let footer = serde_json::json!({"jsonrpc": "2.0", "id": 5, "method": "resources/read",
        "params": {"uri": "ui://delias/statusline",
        "_meta": {"com.openai/codex-statusline-state": {"thread": {"id": s}}}}});
    writeln!(shim.to, "{recall}").unwrap();
    let asked = std::time::Instant::now();
    writeln!(shim.to, "{footer}").unwrap();
    let mut line = String::new();
    shim.from.read_line(&mut line).unwrap();
    let first: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(first["id"], 5, "{first}");
    assert!(
        asked.elapsed() < std::time::Duration::from_secs(1),
        "{:?}",
        asked.elapsed()
    );
    drop(shim);

    let (out, _) = d.cli(&["doctor"]);
    assert!(out.contains("codex footer   Delias's line"), "{out}");

    // Not declined: doctor puts it back.
    std::fs::write(&toml, "model = \"x\"\n").unwrap();
    let (out, _) = d.cli(&["doctor"]);
    assert!(out.contains("codex footer   was missing"), "{out}");
    assert!(read().contains(ours), "{}", read());

    // A provider of the user's own is never replaced, and is named.
    let theirs = "[tui]\nstatus_line_provider = \"default\"\n";
    std::fs::write(&toml, theirs).unwrap();
    let (out, ok) = d.cli(&["setup", "--codex-statusline", "true"]);
    assert!(!ok, "{out}");
    assert_eq!(read(), theirs);
    let (out, _) = d.cli(&["doctor"]);
    assert!(out.contains("provider of your own (\"default\")"), "{out}");
    assert!(
        read().contains(theirs) && !read().contains(ours),
        "{}",
        read()
    );
    d.cli(&["setup", "--codex-statusline", "false"]);
    assert!(
        read().contains(theirs) && !read().contains(ours),
        "{}",
        read()
    );
    // A refused true is not recorded: the false before it still holds.
    let (out, ok) = d.cli(&["setup", "--codex-statusline", "true"]);
    assert!(!ok, "{out}");
    let (out, _) = d.cli(&["doctor"]);
    assert!(
        out.contains("codex footer   Codex's own, as you chose"),
        "{out}"
    );

    // false is kept even before Codex is installed.
    std::fs::write(&toml, "model = \"x\"\n").unwrap();
    let (out, ok) = d.cli(&["setup", "--codex-statusline", "true"]);
    assert!(ok, "{out}");
    std::fs::remove_dir_all(&codex).unwrap();
    let (out, ok) = d.cli(&["setup", "--codex-statusline", "false"]);
    assert!(ok, "{out}");
    std::fs::create_dir_all(&codex).unwrap();
    std::fs::write(&toml, "model = \"x\"\n").unwrap();
    let (out, _) = d.cli(&["doctor"]);
    assert!(
        out.contains("codex footer   Codex's own, as you chose"),
        "{out}"
    );
    assert!(!read().contains("status_line_provider"), "{}", read());
}
