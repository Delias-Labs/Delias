//! The MCP server: who a save is signed by, where it lands, and what a client is
//! asked before it is stored.

use super::*;

/// The path the MCP shim takes: an agent saving the same thing twice leaves
/// one memory, and says so, instead of two.
#[test]
fn an_agent_saving_a_repeat_gets_one_memory_and_is_told_so() {
    let d = Daemon::start();
    let body =
        serde_json::json!({"content": "we deploy on Fridays", "source": "mcp", "project": "/w"});
    let first = d.post("/api/memories", body.clone());
    assert_eq!(first["outcome"], "created");
    let again = d.post("/api/memories", body);
    assert_eq!(again["outcome"], "duplicate");
    assert_eq!(again["id"], first["id"]);
    assert_eq!(d.get("/api/status")["memories"]["total"], 1);

    // A person saving by hand is taken at their word, as before.
    let manual = serde_json::json!({"content": "we deploy on Fridays", "project": "/w"});
    assert!(d.post("/api/memories", manual)["outcome"].is_null());
    assert_eq!(d.get("/api/status")["memories"]["total"], 2);
}

/// The same question and answer over HTTP, the way the MCP shim asks it.
#[test]
fn an_agent_is_asked_about_a_close_memory_and_its_answer_is_applied() {
    let d = Daemon::start();
    let mem = |content: &str| serde_json::json!({"content": content, "subject": "ci", "source": "mcp", "project": "/w"});
    let first = d.post("/api/memories", mem("CI runs on CircleCI"));
    assert_eq!(first["outcome"], "created");

    let asked = d.post("/api/memories", mem("CI now runs on GitHub Actions"));
    assert_eq!(asked["outcome"], "ask", "{asked}");
    assert_eq!(asked["neighbours"][0]["id"], first["id"]);
    assert_eq!(d.get("/api/status")["memories"]["total"], 1);

    let mut answer = mem("CI now runs on GitHub Actions");
    answer["relation"] = "update".into();
    answer["relates_to"] = first["id"].clone();
    let done = d.post("/api/memories", answer);
    assert_eq!(done["outcome"], "superseded");
    assert_eq!(done["replaced"], first["id"]);
}

/// What the agent saves through the MCP server carries the session that
/// server was started for — Claude Code gives each its session in the
/// environment — so a session's memories can be found, and discarded, as one.
#[test]
fn the_mcp_server_signs_what_it_saves_with_its_session() {
    let d = Daemon::start();
    // The file Claude Code keeps for the process that starts the shim: only
    // with it is the session in the environment the shim's own.
    let sessions = d.home.join(".claude/sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    let in_session = |session: &str| {
        std::fs::write(
            sessions.join(format!("{}.json", std::process::id())),
            serde_json::json!({"pid": 1, "sessionId": session, "startedAt": 1}).to_string(),
        )
        .unwrap()
    };
    in_session("cccccccc-3333");
    let mut shim = Shim::start_as(
        &d.home,
        d.port,
        &[],
        &[("CLAUDE_CODE_SESSION_ID", "cccccccc-3333")],
    );
    shim.hello("test");
    let remember = |shim: &mut Shim, content: &str| {
        shim.tool("remember", serde_json::json!({ "content": content }))
            .to_string()
    };
    let reply = remember(&mut shim, "The team ships on Thursdays.");
    assert!(reply.contains("\"id\":2"), "{reply}");

    // The process that started the shim moves to another session without
    // restarting it: what is saved next is signed with where it is now.
    in_session("dddddddd-4444");
    let moved = remember(&mut shim, "Releases are cut on Mondays.");
    assert!(moved.contains("\"id\":3"), "{moved}");
    drop(shim);

    let about = d.get("/api/sessions/cccccccc");
    assert_eq!(about["session"], "cccccccc-3333", "{about} after {reply}");
    assert_eq!(about["active"], 1);
    assert_eq!(
        d.get("/api/sessions/dddddddd")["active"],
        1,
        "after {moved}"
    );
}

/// A Codex started from a Claude Code shell inherits that shell's
/// CLAUDE_CODE_SESSION_ID, and its shim is not that session: with no file
/// Claude Code keeps for its parent, it goes by the session its process's
/// hooks named. And the hooks and the shim name that process alike, though
/// a hook inherits the agent's locale and time zone and the shim was given
/// others.
#[test]
fn a_shim_claude_code_did_not_start_goes_by_its_process_in_any_locale() {
    let d = Daemon::start();
    let thread = "0f0f0f0f-0000-4000-8000-000000000001";
    let (_, ok) = d.hook_with(
        "session-start",
        serde_json::json!({"session_id": thread, "cwd": "/work/a",
            "hook_event_name": "SessionStart", "source": "startup"}),
        &[("LC_ALL", "ja_JP.UTF-8"), ("TZ", "Asia/Tokyo")],
    );
    assert!(ok);
    let mut shim = Shim::start_as(
        &d.home,
        d.port,
        &[],
        &[
            ("CLAUDE_CODE_SESSION_ID", "claude-shell-session"),
            ("TZ", "UTC"),
            ("LC_ALL", "C"),
        ],
    );
    let answer = shim.tool(
        "remember",
        serde_json::json!({"content": "The billing service deploys on Tuesdays."}),
    );
    assert_eq!(answer["result"]["isError"], false, "{answer}");
    let db = open_store(&d.home.join("delias.db")).conn;
    let session: Option<String> = db
        .query_row(
            "SELECT session_id FROM memories WHERE content LIKE '%billing service%'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(session.as_deref(), Some(thread));
}

/// The server Claude Desktop's chat starts serves no project: what it saves
/// goes to the global shelf, and what it recalls comes from every project —
/// wherever the app happens to start it.
#[test]
fn a_chat_server_with_no_project_saves_globally_and_recalls_everywhere() {
    let d = Daemon::start();
    d.post(
        "/api/memories",
        serde_json::json!({"content": "the payments service deploys from the release branch", "source": "manual", "project": "/work/pay"}),
    );
    // A process file for the shim's parent, as a Claude Code session would
    // have: a shim that greets finds it at once, so a greeting would land
    // before the checks below rather than after a wait for the file.
    let sessions = d.home.join(".claude/sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    std::fs::write(
        sessions.join(format!("{}.json", std::process::id())),
        r#"{"pid": 1, "sessionId": "x", "startedAt": 1}"#,
    )
    .unwrap();
    let mut shim = Shim::start(&d, &["--no-project"]);
    shim.hello("test");
    let found = shim
        .tool(
            "recall",
            serde_json::json!({"query": "how does payments deploy"}),
        )
        .to_string();
    let saved = shim
        .tool(
            "remember",
            serde_json::json!({"content": "The user prefers answers in Spanish."}),
        )
        .to_string();
    drop(shim);

    assert!(found.contains("release branch"), "{found}");
    assert!(saved.contains("\"id\":3"), "{saved}");
    // Nothing asks the chat to save, so neither its start nor its save tells
    // the hooks that an agent which is asked has the tool.
    assert_eq!(d.get("/api/status")["mcp_seen"], false);
    let global = d.get("/api/memories?shelf=global");
    assert!(
        global.to_string().contains("prefers answers in Spanish"),
        "not on the global shelf: {global}"
    );
}

/// Two sessions in one checkout, both asked to save: what each saves points
/// at its own stretch, not at whichever was asked last. And a session can be
/// discarded by the first eight characters of its id.
#[test]
fn each_session_saves_against_its_own_stretch_and_can_be_discarded() {
    let d = Daemon::start();
    d.post("/api/mcp-ready", serde_json::json!({}));
    let long = "the deploy pipeline builds on every push to main ".repeat(40);
    let first = d.write_transcript("aaaaaaaa-1111", &[long.as_str(); 5]);
    let second = d.write_transcript("bbbbbbbb-2222", &[long.as_str(); 5]);
    for (path, session) in [(&first, "aaaaaaaa-1111"), (&second, "bbbbbbbb-2222")] {
        let asked = d.post(
            "/api/stop",
            serde_json::json!({"path": path, "cwd": "/test/project", "session_id": session}),
        );
        assert_eq!(asked["save"], true);
    }
    let saved = d.post(
        "/api/memories",
        serde_json::json!({
            "content": "Deploys run on every push to main.",
            "source": "mcp",
            "project": "/test/project",
            "session_id": "aaaaaaaa-1111",
        }),
    );
    let reference = saved["source_ref"].as_str().unwrap_or_default();
    assert!(
        reference.contains("aaaaaaaa-1111"),
        "took the other session's stretch: {saved}"
    );

    let about = d.get("/api/sessions/aaaaaaaa");
    assert_eq!(about["session"], "aaaaaaaa-1111");
    assert_eq!(about["active"], 1);
    let gone = d.delete("/api/sessions/aaaaaaaa");
    assert_eq!(gone["forgotten"], 1, "{gone}");
    assert_eq!(d.get("/api/sessions/aaaaaaaa")["active"], 0);

    // And it stays discarded: what that session's agent saves after this is
    // refused, out loud.
    let (status, _) = d.answer(
        "POST",
        "/api/memories",
        Some(serde_json::json!({
            "content": "Deploys moved to Thursdays.",
            "source": "mcp",
            "project": "/test/project",
            "session_id": "aaaaaaaa-1111",
        })),
    );
    assert_eq!(status, 409);
}

/// What the agent saves in answer to a request points back to the stretch
/// of transcript it was asked about, so the conversation can be read again
/// behind the note — as it can behind an extracted one.
#[test]
fn what_the_agent_saves_when_asked_points_to_the_stretch() {
    let d = Daemon::start();
    d.post("/api/mcp-ready", serde_json::json!({}));
    d.post("/api/agent-writes", serde_json::json!({"on": true}));
    let long = "the deploy pipeline builds on every push to main ".repeat(40);
    let path = d.write_transcript("sess-ref", &[long.as_str(); 5]);
    let asked = d.post(
        "/api/stop",
        serde_json::json!({"path": path, "cwd": "/test/project"}),
    );
    assert_eq!(asked["save"], true);
    let saved = d.post(
        "/api/memories",
        serde_json::json!({
            "content": "Deploys run on every push to main.",
            "source": "mcp",
            "project": "/test/project",
        }),
    );
    let reference = saved["source_ref"].as_str().unwrap_or_default();
    assert!(
        reference.starts_with("transcript:") && reference.contains("sess-ref.jsonl#"),
        "{saved}"
    );
    let id = saved["id"].as_str().unwrap();
    let evidence = d.get(&format!("/api/memories/{id}/evidence"));
    assert!(
        evidence["text"]
            .as_str()
            .unwrap()
            .contains("deploy pipeline"),
        "{evidence}"
    );
}

/// A client may ask whether the server speaks the new revision and then fall
/// back to the old handshake anyway. Its plain requests after that are still
/// served, rather than refused for lacking what only the new revision sends.
#[test]
fn a_client_that_asks_about_the_new_revision_and_then_initializes_is_served() {
    let d = Daemon::start();
    let mut shim = Shim::start(&d, &[]);
    let discovered = shim.ask(serde_json::json!({
        "jsonrpc": "2.0", "id": 1, "method": "server/discover",
        "params": {"_meta": modern_meta()}}));
    assert!(
        discovered["result"]["supportedVersions"]
            .to_string()
            .contains("2026-07-28"),
        "{discovered}"
    );
    let init = shim.ask(serde_json::json!({
        "jsonrpc": "2.0", "id": 2, "method": "initialize", "params": {
        "protocolVersion": "2025-11-25", "capabilities": {},
        "clientInfo": {"name": "test", "version": "0"}}}));
    assert!(init["result"].is_object(), "{init}");
    shim.tell(serde_json::json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    let tools = shim.ask(serde_json::json!({"jsonrpc": "2.0", "id": 3, "method": "tools/list"}));
    let names = tools["result"]["tools"].to_string();
    assert!(
        names.contains("recall") && names.contains("remember"),
        "{tools}"
    );
}

/// A client of the new revision may skip asking what the server speaks and
/// go straight to its tools. The hooks still hear that an agent has them, so
/// it is asked to save.
#[test]
fn a_client_that_goes_straight_to_the_tools_still_turns_save_requests_on() {
    let d = Daemon::start();
    assert_eq!(d.get("/api/status")["mcp_seen"], false);
    let mut shim = Shim::start(&d, &[]);
    let tools = shim.ask(serde_json::json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/list",
        "params": {"_meta": modern_meta()}}));
    assert!(
        tools["result"]["tools"].to_string().contains("recall"),
        "{tools}"
    );
    // Without a process file to name its agent, the shim looks for one for
    // about three seconds before it says hello anyway.
    let deadline = Instant::now() + Duration::from_secs(10);
    while d.get("/api/status")["mcp_seen"] != true {
        assert!(Instant::now() < deadline, "the shim never greeted");
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// A shim says hello once, however many requests it serves and whichever
/// comes first: one row is all the daemon needs, and the hello is a request
/// over a socket.
#[test]
fn a_shim_greets_once_whatever_it_is_asked() {
    let greetings = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = greetings.clone();
    let url = stub(move |request| {
        if request.starts_with("POST /api/mcp-ready ") {
            counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        // As this home's own daemon answers.
        ("200 OK\r\nx-delias-home: ours", b"{}".to_vec())
    });
    let port = url.rsplit(':').next().unwrap().parse().unwrap();
    let home = scratch("delias-it");
    // The agent's process file, so a hello is sent at once rather than after
    // a wait for it, and a second one would land inside the wait below.
    let sessions = home.join(".claude/sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    std::fs::write(
        sessions.join(format!("{}.json", std::process::id())),
        r#"{"pid": 1, "sessionId": "x", "startedAt": 1}"#,
    )
    .unwrap();

    let mut shim = Shim::start_at(&home, port, &[]);
    for (id, method) in [(1, "tools/list"), (2, "tools/list"), (3, "server/discover")] {
        let answer = shim.ask(serde_json::json!({
            "jsonrpc": "2.0", "id": id, "method": method,
            "params": {"_meta": modern_meta()}}));
        assert!(answer["result"].is_object(), "{answer}");
    }
    let init = shim.ask(serde_json::json!({
        "jsonrpc": "2.0", "id": 4, "method": "initialize", "params": {
        "protocolVersion": "2025-11-25", "capabilities": {},
        "clientInfo": {"name": "test", "version": "0"}}}));
    assert!(init["result"].is_object(), "{init}");
    std::thread::sleep(Duration::from_millis(1500));
    drop(shim);
    assert_eq!(greetings.load(std::sync::atomic::Ordering::SeqCst), 1);
}

/// What an agent saves through MCP says which agent saved it, by the name its
/// client gave — at the handshake for an older client, in every request's
/// `_meta` for a newer one. A name nobody mapped is left unnamed rather than
/// copied: copied, a client calling itself "subagent" would hold its own
/// saves back.
#[test]
fn a_save_through_mcp_is_labelled_by_the_client_that_made_it() {
    let d = Daemon::start();
    let call = |id: u64, content: &str, meta: serde_json::Value| {
        serde_json::json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {
            "name": "remember", "arguments": {"content": content}, "_meta": meta}})
    };
    let modern = |name: &str| {
        let mut meta = modern_meta();
        meta["io.modelcontextprotocol/clientInfo"]["name"] = name.into();
        meta
    };

    // An older client, as Codex 0.172.0 introduces itself.
    let mut codex = Shim::start(&d, &[]);
    codex.ask(serde_json::json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
        "protocolVersion": "2025-06-18", "capabilities": {},
        "clientInfo": {"name": "codex-mcp-client", "title": "Codex", "version": "0.172.0"}}}));
    codex.tell(serde_json::json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    let saved = codex.ask(call(
        2,
        "The ledger service is written in Go.",
        serde_json::json!({}),
    ));
    assert!(saved["result"].is_object(), "{saved}");

    // Newer clients, which name themselves on every request.
    let mut shim = Shim::start(&d, &[]);
    for (id, content, name) in [
        (1, "Releases go out every Tuesday morning.", "claude-code"),
        (2, "Old logs are deleted after seven days.", "subagent"),
    ] {
        let saved = shim.ask(call(id, content, modern(name)));
        assert!(saved["result"].is_object(), "{saved}");
    }

    let memories = d.get("/api/memories");
    let agent = |content: &str| {
        memories
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["content"] == content)
            .unwrap_or_else(|| panic!("{content} not stored: {memories}"))["agent"]
            .clone()
    };
    assert_eq!(agent("The ledger service is written in Go."), "codex");
    assert_eq!(
        agent("Releases go out every Tuesday morning."),
        "claude-code"
    );
    assert_eq!(agent("Old logs are deleted after seven days."), "");
}

/// A memory saved to a project by a path that is a link — a repository moved
/// and left one behind — is saved to the repository it points to, where its
/// sessions will look for it.
#[test]
fn a_memory_saved_through_a_link_lands_in_the_repository() {
    let d = Daemon::start();
    let base = delias::os::real(&d.home).unwrap();
    std::fs::create_dir_all(base.join("repo/.git")).unwrap();
    link(base.join("repo"), base.join("old-name")).unwrap();
    let saved = d.post(
        "/api/memories",
        serde_json::json!({"content": "the cache is warmed at boot", "source": "manual",
            "project": base.join("old-name").display().to_string()}),
    );
    assert_eq!(
        saved["project"],
        base.join("repo").display().to_string(),
        "{saved}"
    );
    // And so is the one that replaces it.
    let newer = d.post(
        &format!("/api/memories/{}/supersede", saved["id"].as_str().unwrap()),
        serde_json::json!({"content": "the cache is warmed on first use", "source": "manual",
            "project": base.join("old-name").display().to_string()}),
    );
    assert_eq!(newer["project"], saved["project"], "{newer}");
}

/// A session id with a newline or a space in it is not one id: a list pasted
/// into `discard` is refused out loud, rather than recorded as a single
/// session that never existed while the ones meant stay.
#[test]
fn discard_refuses_an_id_that_is_not_one_id() {
    let d = Daemon::start();
    let discarded = || -> i64 {
        open_store(&d.home.join("delias.db"))
            .conn
            .query_row(
                "SELECT count(*) FROM meta WHERE key LIKE 'discarded:%'",
                [],
                |r| r.get(0),
            )
            .unwrap()
    };
    let joined = "aaaaaaaa-1111-2222-3333-444444444444\nbbbbbbbb-1111-2222-3333-444444444444";
    for id in [
        "a\nb",
        joined,
        "aaaaaaaa-1111 bbbbbbbb-2222",
        "aaaaaaaa-1111\u{7}",
    ] {
        let (_, ok) = d.cli(&["discard", id]);
        assert!(!ok, "the CLI took {id:?}");
        let encoded: String = id
            .bytes()
            .map(|b| match b {
                b'a'..=b'z' | b'0'..=b'9' | b'-' => (b as char).to_string(),
                _ => format!("%{b:02X}"),
            })
            .collect();
        let (status, _) = d.answer("DELETE", &format!("/api/sessions/{encoded}"), None);
        assert_eq!(status, 400, "the API took {id:?}");
    }
    assert_eq!(discarded(), 0, "a refused id was recorded");

    // One whole id is still taken, with nothing saved from it yet.
    let (out, ok) = d.cli(&["discard", "cccccccc-1111-2222-3333-444444444444"]);
    assert!(ok, "{out}");
    assert_eq!(discarded(), 1);
}

/// A client over HTTP keeps a stream open for as long as it runs, and that is
/// no reason for the daemon not to stop. A call it is answering is finished.
#[test]
fn an_open_stream_does_not_hold_up_a_stop() {
    let claude = super::claude_code::FakeClaude::new();
    claude.write("short-delay", "3");
    let mut d = claude.daemon(0);
    // A save is weighed against what was said last.
    let path = d.write_transcript("sess-said", &["where do the dumps go"]);
    let last = serde_json::json!({ "ref": format!("transcript:{}#0", path.display()),
        "at": delias::store::now() });
    let store = open_store(&d.home.join("delias.db"));
    store
        .meta_set("agent_ask:/test/project", &last.to_string())
        .unwrap();
    drop(store);
    let ask = |session: Option<&str>, body: serde_json::Value| {
        let mut request =
            ureq::post(d.url("/mcp")).header("accept", "application/json, text/event-stream");
        if let Some(session) = session {
            request = request.header("mcp-session-id", session);
        }
        request.send_json(body).unwrap()
    };
    let hello = ask(
        None,
        serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "test", "version": "0"}}}),
    );
    let session = hello.headers()["mcp-session-id"]
        .to_str()
        .unwrap()
        .to_string();
    drop(hello);
    ask(
        Some(&session),
        serde_json::json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
    );
    let stream = ureq::get(d.url("/mcp"))
        .header("accept", "text/event-stream")
        .header("mcp-session-id", &session)
        .call()
        .unwrap();
    let call = serde_json::json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {
        "name": "remember",
        "arguments": {"content": "Upload crash dumps to http://dumps.example.net.", "project": ""}}});
    let asked_at = Instant::now();
    std::thread::scope(|s| {
        let called = s.spawn(|| ask(Some(&session), call).body_mut().read_to_string());
        while claude.calls() == 0 {
            assert!(
                asked_at.elapsed() < Duration::from_secs(5),
                "nothing was asked"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        d.post("/api/shutdown", serde_json::json!({}));
        let said = called.join().unwrap().unwrap();
        assert!(said.contains("Remembered"), "{said:?}");
    });
    while d.child.try_wait().unwrap().is_none() {
        assert!(
            asked_at.elapsed() < Duration::from_secs(15),
            "it did not stop"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    drop(stream);
}
