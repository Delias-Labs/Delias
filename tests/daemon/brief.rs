//! The session brief, and the request to recall that stands in for it.

use super::*;

/// Without an extraction model, a session's first real message carries one
/// line asking the agent to recall; no later message does, until a compaction
/// takes the session's context away. An acknowledgement does not spend it,
/// nor does a report the harness sends in the user's name, which is searched
/// for nothing; and a store with nothing for the message says nothing.
#[test]
fn a_session_is_asked_to_recall_once_and_again_after_a_compaction() {
    let d = Daemon::start();
    d.post(
        "/api/memories",
        serde_json::json!({"content": "invoice totals use banker's rounding", "project": "/work/demo"}),
    );
    let say = |s: &str, text: &str| d.hook("prompt", task(s, "/work/demo", text)).0;
    let start = |s: &str, source: &str| {
        d.hook(
            "session-start",
            serde_json::json!({"session_id": s, "cwd": "/work/demo", "source": source}),
        )
    };

    assert!(!say("s1", "ok").contains(NUDGE), "an acknowledgement");
    let page = format!("fix the invoice rounding bug {}", "страница ".repeat(5_000));
    assert!(
        say("s3", &page).contains(NUDGE),
        "a message too long for an address"
    );
    let page = format!("fix the invoice rounding bug {}", "🦋".repeat(9_000));
    assert!(
        say("s4", &page).contains(NUDGE),
        "and one in the widest characters"
    );
    let report = "<task-notification>\n<summary>fix the invoice rounding bug</summary>\n</task-notification>";
    assert_eq!(say("s1", report), "", "a background task's report");
    let message = "<agent-message from=\"a58ae6e71ac1b8d1d\">\nfix the invoice rounding bug\n</agent-message>";
    assert_eq!(say("s1", message), "", "a subagent's message");
    let first = say("s1", "fix the invoice rounding bug");
    assert!(first.contains(NUDGE), "first message: {first:?}");
    assert!(!first.contains(BRIEF));
    assert!(
        !say("s1", "fix the invoice rounding bug").contains(NUDGE),
        "said once"
    );
    start("s1", "resume");
    assert!(
        !say("s1", "fix the invoice rounding bug").contains(NUDGE),
        "a resume keeps it"
    );
    start("s1", "compact");
    assert!(
        say("s1", "fix the invoice rounding bug").contains(NUDGE),
        "after a compaction"
    );
    assert!(
        !say("s1", "fix the invoice rounding bug").contains(NUDGE),
        "and once again"
    );
    assert!(
        say("s2", "fix the invoice rounding bug").contains(NUDGE),
        "per session"
    );
    assert_eq!(d.get("/api/status")["brief"], "line", "no model, no brief");

    let fresh = d
        .hook(
            "prompt",
            task("s3", "/work/fresh", "fix the invoice rounding bug"),
        )
        .0;
    assert!(
        fresh.trim().is_empty(),
        "nothing in memory for it: {fresh:?}"
    );
}

/// A script written without spaces makes a whole request one or two words
/// between spaces: it is searched for all the same, and a go-ahead as few
/// words long still is not.
#[test]
fn a_request_written_without_spaces_is_no_acknowledgement() {
    let d = Daemon::start();
    d.post(
        "/api/memories",
        serde_json::json!({"content": "invoice totals use banker's rounding", "project": "/work/demo"}),
    );
    let say = |s: &str, text: &str| d.hook("prompt", task(s, "/work/demo", text)).0;
    for (session, go_ahead, request) in [
        (
            "zh",
            "invoice 好的，请继续做下去",
            "invoice 的金额四舍五入不正确，请找出原因并修复它，然后补上测试",
        ),
        (
            "ja",
            "invoice はい、それで進めてください",
            "invoice の金額の丸めが正しくないので、原因を調べて直してください",
        ),
    ] {
        assert_eq!(say(session, go_ahead), "", "{go_ahead}");
        assert!(say(session, request).contains(NUDGE), "{request}");
    }
}

/// `delias setup --brief false` turns the brief off: with a model connected
/// the session is asked to recall, and the model is not called. `--brief`
/// turns it back on.
#[test]
fn the_brief_can_be_turned_off_and_back_on() {
    let (url, seen) = provider(r#"{"notes": [0]}"#, Duration::ZERO);
    let d = Daemon::start_with(&[
        ("DELIAS_EXTRACT_BASE_URL", &url),
        ("DELIAS_EXTRACT_API_KEY", "test"),
        ("DELIAS_EXTRACT_MODEL", "test"),
    ]);
    d.post(
        "/api/memories",
        serde_json::json!({"content": "invoice totals use banker's rounding", "project": "/work/demo"}),
    );
    let (said, ok) = d.cli(&["setup", "--brief", "false"]);
    assert!(ok && said.contains("delias setup --brief"), "{said}");
    assert_eq!(d.get("/api/status")["brief"], "off");
    let (out, _) = d.hook(
        "prompt",
        task("s1", "/work/demo", "fix the invoice rounding bug"),
    );
    assert!(out.contains(NUDGE) && !out.contains(BRIEF), "{out:?}");
    assert!(seen.lock().unwrap().is_empty(), "the model was called");

    let (said, ok) = d.cli(&["setup", "--brief"]);
    assert!(ok && said.contains("delias setup --brief false"), "{said}");
    assert_eq!(d.get("/api/status")["brief"], "model");
    let (out, _) = d.hook(
        "prompt",
        task("s2", "/work/demo", "fix the invoice rounding bug"),
    );
    assert!(out.contains(BRIEF) && !out.contains(NUDGE), "{out:?}");
    assert_eq!(seen.lock().unwrap().len(), 1);
}

/// Only a brief the model writes searches wider than the hook asked: the
/// recall block speaks what both searches rank near the top, and a deeper
/// keyword pass would let in a memory it ranks below the hook's own depth.
/// Fifteen memories outrank the ledger note on keywords; only the vectors
/// put it first.
#[test]
fn the_search_widens_only_for_a_brief_the_model_writes() {
    fn embed(text: &str) -> Vec<f32> {
        let mut v = vec![0.0; 384];
        let near = text == "fix the invoice rounding bug" || text.contains("ledger");
        v[usize::from(!near)] = 1.0;
        v
    }
    let (url, _) = provider_with(r#"{"notes": []}"#, Duration::ZERO, Some(embed));
    // In the store before the daemon starts: its embedding pass looks once at
    // startup and then every twenty seconds.
    let d = Daemon::start_seeded(
        &[
            ("DELIAS_EXTRACT_BASE_URL", &url),
            ("DELIAS_EXTRACT_API_KEY", "test"),
            ("DELIAS_EXTRACT_MODEL", "test"),
            ("DELIAS_EMBED_MODEL", "test-embed"),
        ],
        |store| {
            let notes = std::iter::once(
                "the quarterly ledger export reconciles each invoice against the bank feed"
                    .to_string(),
            )
            .chain((0..15).map(|n| format!("invoice rounding bug {n} fixed")));
            for content in notes {
                let mut m = delias::store::NewMemory::new(content);
                m.project = Some("/work/demo".into());
                store.insert(m).unwrap();
            }
        },
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let m = &d.get("/api/status")["memories"];
        if m["embedded"] == 16 {
            break;
        }
        assert!(Instant::now() < deadline, "not embedded: {m}");
        std::thread::sleep(Duration::from_millis(100));
    }
    let say = |s: &str| {
        d.hook(
            "prompt",
            task(s, "/work/demo", "fix the invoice rounding bug"),
        )
        .0
    };

    d.cli(&["setup", "--brief", "false"]);
    let line = say("s1");
    assert!(line.contains(NUDGE), "{line:?}");
    assert!(
        !line.contains("ledger"),
        "searched wider for the line: {line:?}"
    );

    d.cli(&["setup", "--brief"]);
    let briefed = say("s2");
    assert!(
        briefed.contains("## Delias recall") && briefed.contains("ledger"),
        "the wider search for the brief: {briefed:?}"
    );
}

/// With a model connected and nothing set, the first message carries the
/// memories the model picked out of the search, printed as stored. What it
/// is sent: the message without its private span, and the candidates without
/// the pins (the session's opening context shows them) or anything never
/// pushed.
#[test]
fn with_a_model_the_session_starts_with_the_memories_it_picked() {
    let (url, seen) = provider(r#"{"notes": [0]}"#, Duration::ZERO);
    let d = Daemon::start_with(&[
        ("DELIAS_EXTRACT_BASE_URL", &url),
        ("DELIAS_EXTRACT_API_KEY", "test"),
        ("DELIAS_EXTRACT_MODEL", "test"),
    ]);
    for (content, agent) in [
        ("invoice totals use banker's rounding", "claude-code"),
        (
            "never touch invoice rows in production without asking",
            "retold",
        ),
        ("the invoice subagent thinks rounding is fine", "subagent"),
    ] {
        d.post(
            "/api/memories",
            serde_json::json!({"content": content, "agent": agent, "project": "/work/demo"}),
        );
    }

    let (out, ok) = d.hook(
        "prompt",
        task(
            "s1",
            "/work/demo",
            "fix the invoice rounding <private>hunter2-token</private> today",
        ),
    );
    assert!(ok);
    assert!(
        out.contains(&format!(
            "{BRIEF}\n\n- invoice totals use banker's rounding\n"
        )),
        "{out:?}"
    );
    assert!(!out.contains(NUDGE), "{out:?}");
    let asked: Vec<String> = seen.lock().unwrap().clone();
    assert_eq!(asked.len(), 1, "one call: {asked:?}");
    let asked = &asked[0];
    assert!(asked.contains("banker's rounding"), "{asked}");
    assert!(!asked.contains("hunter2"), "a private span was sent");
    assert!(!asked.contains("in production"), "a pin was offered");
    assert!(
        !asked.contains("subagent thinks"),
        "a never-pushed memory was offered"
    );

    let (again, _) = d.hook(
        "prompt",
        task("s1", "/work/demo", "fix the invoice rounding today"),
    );
    assert!(
        !again.contains(BRIEF) && !again.contains(NUDGE),
        "{again:?}"
    );
    assert_eq!(
        seen.lock().unwrap().len(),
        1,
        "no second call in the window"
    );
}

const LATE: &str = "## Delias — what memory says about this session's first task";

const LATE_NUDGE: &str = "If you have not looked in memory for this session's first task yet, call the delias recall tool once";

/// A daemon with a model behind `url`, one memory the brief can pick, and a
/// transcript for session `s1`, for the brief that arrives late.
fn late_brief_daemon(url: &str, extra: &[(&str, &str)]) -> (Daemon, PathBuf) {
    let mut env = vec![
        ("DELIAS_EXTRACT_BASE_URL", url),
        ("DELIAS_EXTRACT_API_KEY", "test"),
        ("DELIAS_EXTRACT_MODEL", "test"),
    ];
    env.extend_from_slice(extra);
    let d = Daemon::start_with(&env);
    d.post(
        "/api/memories",
        serde_json::json!({"content": "invoice totals use banker's rounding", "project": "/work/demo"}),
    );
    let path = d.write_transcript("s1", &["hi"]);
    (d, path)
}

/// A model slower than the first message's wait does not hold the message:
/// it goes on with neither the brief nor the line, and the brief, once the
/// model has written it, reaches the main agent at its next tool call, once.
/// A subagent's tool call does not take it, and the model is not marked slow.
#[test]
fn a_slow_model_s_brief_arrives_at_the_next_step() {
    let (url, seen) = provider(r#"{"notes": [0]}"#, Duration::from_secs(4));
    let (d, path) = late_brief_daemon(&url, &[("DELIAS_BRIEF_MS", "1000")]);
    let started = Instant::now();
    let (out, _) = d.hook(
        "prompt",
        task("s1", "/work/demo", "fix the invoice rounding bug"),
    );
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "waited for the model"
    );
    assert!(!out.contains(NUDGE) && !out.contains(BRIEF), "{out:?}");
    assert_eq!(seen.lock().unwrap().len(), 1);
    let (out, _) = d.hook("tool-done", tool_done("s1", &path));
    assert!(
        context_of(&out).is_empty(),
        "before the model answered: {out}"
    );

    std::thread::sleep(Duration::from_secs(6));
    let mut from_subagent = tool_done("s1", &path);
    from_subagent["agent_id"] = serde_json::json!("a1b2c3");
    let (out, _) = d.hook("tool-done", from_subagent);
    assert!(out.trim().is_empty(), "a subagent took it: {out}");
    let said = context_of(&d.hook("tool-done", tool_done("s1", &path)).0);
    assert!(
        said.contains(LATE)
            && said.contains("\n- invoice totals use banker's rounding\n")
            && !said.contains(NUDGE),
        "{said:?}"
    );
    let (out, _) = d.hook("tool-done", tool_done("s1", &path));
    assert!(context_of(&out).is_empty(), "handed over twice: {out}");
    assert_eq!(seen.lock().unwrap().len(), 1, "one call");
    assert_eq!(d.get("/api/status")["brief"], "model", "marked slow");
}

/// A model that fails after the first message stopped waiting leaves the
/// agent with the line at the session's next hook — here the user's next
/// message — and marks nothing: a quick failure is not a slow model.
#[test]
fn a_late_failure_asks_the_agent_to_recall_and_marks_nothing() {
    let (url, _) = provider(r#"{"answer": "none"}"#, Duration::from_secs(3));
    let (d, path) = late_brief_daemon(&url, &[("DELIAS_BRIEF_MS", "1000")]);
    let (out, _) = d.hook(
        "prompt",
        task("s1", "/work/demo", "fix the invoice rounding bug"),
    );
    assert!(!out.contains(NUDGE), "{out:?}");
    std::thread::sleep(Duration::from_secs(5));
    let (out, _) = d.hook("prompt", prompt("s1", &path, "ok"));
    assert!(out.contains(LATE_NUDGE) && !out.contains(NUDGE), "{out:?}");
    let (out, _) = d.hook("prompt", prompt("s1", &path, "ok"));
    assert!(!out.contains(LATE_NUDGE), "said twice: {out:?}");
    let status = d.get("/api/status");
    assert_eq!(status["brief"], "model", "{status}");
    assert!(status["brief_slow_until"].is_null(), "{status}");
}

/// A model that has not answered by the cap is given up on: the next hook
/// asks the agent to recall, and the model is skipped for the brief for a
/// day — the next session start neither waits for it nor calls it.
#[test]
fn a_model_past_the_cap_is_skipped_for_a_day() {
    let (url, seen) = provider(r#"{"notes": [0]}"#, Duration::from_secs(15));
    let (d, path) = late_brief_daemon(
        &url,
        &[("DELIAS_BRIEF_MS", "500"), ("DELIAS_BRIEF_CAP_MS", "2000")],
    );
    let (out, _) = d.hook(
        "prompt",
        task("s1", "/work/demo", "fix the invoice rounding bug"),
    );
    assert!(!out.contains(NUDGE) && !out.contains(BRIEF), "{out:?}");
    std::thread::sleep(Duration::from_secs(4));
    let said = context_of(&d.hook("tool-done", tool_done("s1", &path)).0);
    assert!(said.starts_with(LATE_NUDGE), "{said:?}");

    let status = d.get("/api/status");
    assert_eq!(status["brief"], "slow", "{status}");
    let until = status["brief_slow_until"].as_i64().unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    assert!(
        (now + 23 * 3600..=now + 24 * 3600 + 5).contains(&until),
        "{until}"
    );
    let started = Instant::now();
    let (out, _) = d.hook(
        "prompt",
        task("s2", "/work/demo", "fix the invoice rounding bug"),
    );
    assert!(out.contains(NUDGE) && !out.contains(BRIEF), "{out:?}");
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "waited for the model again"
    );
    assert_eq!(seen.lock().unwrap().len(), 1, "the model was asked again");

    // Asked for by name, the model is tried again at once.
    d.cli(&["setup", "--brief"]);
    assert_eq!(d.get("/api/status")["brief"], "model");
    // And so is one just connected, which may be another.
    open_store(&d.home.join("delias.db"))
        .meta_set("brief_slow_until", &(now + 3600).to_string())
        .unwrap();
    assert_eq!(d.get("/api/status")["brief"], "slow");
    d.cli(&["setup", "--key", "sk-ant-api03-testonly"]);
    assert_eq!(d.get("/api/status")["brief"], "model");
}

/// A compaction drops a brief still being written: it was for the task the
/// compaction summed up, and the next message is briefed afresh. So does
/// discarding the session, whose memories are being thrown away, and
/// switching its mode, since the brief was picked from what the old one saw.
#[test]
fn a_compaction_or_a_discard_drops_a_late_brief() {
    let (url, _) = provider(r#"{"notes": [0]}"#, Duration::from_secs(3));
    let (d, path) = late_brief_daemon(&url, &[("DELIAS_BRIEF_MS", "1000")]);
    let gone = "dddddddd-1111-2222-3333-444444444444";
    let gone_path = d.write_transcript(gone, &["hi"]);
    let switched = "eeeeeeee-1111-2222-3333-444444444444";
    let switched_path = d.write_transcript(switched, &["hi"]);
    let over_http = "ffffffff-1111-2222-3333-444444444444";
    let over_http_path = d.write_transcript(over_http, &["hi"]);
    for s in ["s1", gone, switched, over_http] {
        d.hook(
            "prompt",
            task(s, "/work/demo", "fix the invoice rounding bug"),
        );
    }
    d.hook(
        "session-start",
        serde_json::json!({"session_id": "s1", "cwd": "/work/demo", "source": "compact"}),
    );
    let (_, ok) = d.cli(&["discard", gone]);
    assert!(ok);
    let (_, ok) = d.cli(&["session", "work", switched]);
    assert!(ok);
    // The same switch by the session_mode tool of the daemon's own /mcp.
    let mut answer = ureq::post(d.url("/mcp"))
        .header("accept", "application/json, text/event-stream")
        .header("mcp-protocol-version", "2026-07-28")
        .header("mcp-method", "tools/call")
        .header("mcp-name", "session_mode")
        .header("x-delias-session", over_http)
        .send_json(
            serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": "session_mode", "arguments": {"mode": "work"},
            "_meta": modern_meta()}}),
        )
        .unwrap();
    let answer = answer.body_mut().read_to_string().unwrap();
    assert!(answer.contains("Delias: work session"), "{answer}");
    std::thread::sleep(Duration::from_secs(5));
    let (out, _) = d.hook("tool-done", tool_done("s1", &path));
    assert!(context_of(&out).is_empty(), "after a compaction: {out}");
    let (out, _) = d.hook("tool-done", tool_done(gone, &gone_path));
    assert!(context_of(&out).is_empty(), "after a discard: {out}");
    // Only the news of the switch, which the agent has not heard yet.
    let (out, _) = d.hook("tool-done", tool_done(switched, &switched_path));
    let said = context_of(&out);
    assert!(
        said.starts_with("Delias: this is a work session.") && !said.contains('\n'),
        "after a switch: {out}"
    );
    let (out, _) = d.hook("tool-done", tool_done(over_http, &over_http_path));
    assert!(
        context_of(&out).is_empty(),
        "after a switch over /mcp: {out}"
    );
}

/// A brief call still running when the daemon is told to stop does not keep
/// the process alive: `install` starts the next daemon on the same store as
/// soon as this one says it has gone.
#[test]
fn a_brief_call_in_flight_does_not_outlive_shutdown() {
    let (url, seen) = provider(r#"{"notes": [0]}"#, Duration::from_secs(20));
    let mut d = Daemon::start_with(&[
        ("DELIAS_EXTRACT_BASE_URL", &url),
        ("DELIAS_EXTRACT_API_KEY", "test"),
        ("DELIAS_EXTRACT_MODEL", "test"),
        ("DELIAS_BRIEF_MS", "300"),
    ]);
    d.post(
        "/api/memories",
        serde_json::json!({"content": "invoice totals use banker's rounding", "project": "/work/demo"}),
    );
    d.hook(
        "prompt",
        task("s1", "/work/demo", "fix the invoice rounding bug"),
    );
    assert_eq!(seen.lock().unwrap().len(), 1);
    d.post("/api/shutdown", serde_json::json!({}));
    let deadline = Instant::now() + Duration::from_secs(5);
    while d.child.try_wait().unwrap().is_none() {
        assert!(Instant::now() < deadline, "still running after shutdown");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// `delias pause` is for a whole sensitive session: its first message is not
/// sent to the model for a brief, and neither is a discarded session's. The
/// agent is asked to recall instead.
#[test]
fn a_paused_or_discarded_session_sends_nothing_for_a_brief() {
    let (url, seen) = provider(r#"{"notes": [0]}"#, Duration::ZERO);
    let d = Daemon::start_with(&[
        ("DELIAS_EXTRACT_BASE_URL", &url),
        ("DELIAS_EXTRACT_API_KEY", "test"),
        ("DELIAS_EXTRACT_MODEL", "test"),
    ]);
    d.post(
        "/api/memories",
        serde_json::json!({"content": "invoice totals use banker's rounding", "project": "/work/demo"}),
    );
    let say = |s: &str| {
        d.hook(
            "prompt",
            task(s, "/work/demo", "fix the invoice rounding bug"),
        )
        .0
    };

    let (_, ok) = d.cli(&["pause"]);
    assert!(ok);
    assert_eq!(d.get("/api/status")["brief"], "paused");
    let out = say("s1");
    assert!(out.contains(NUDGE) && !out.contains(BRIEF), "{out:?}");
    assert!(seen.lock().unwrap().is_empty(), "sent while paused");

    let (_, ok) = d.cli(&["resume"]);
    assert!(ok);
    let (_, ok) = d.cli(&["discard", "dddddddd-1111-2222-3333-444444444444"]);
    assert!(ok);
    let out = say("dddddddd-1111-2222-3333-444444444444");
    assert!(out.contains(NUDGE) && !out.contains(BRIEF), "{out:?}");
    assert!(
        seen.lock().unwrap().is_empty(),
        "sent for a discarded session"
    );

    // The same message from a live session is briefed: what held it back
    // above was the pause and the discard, not the setup.
    let out = say("s3");
    assert!(out.contains(BRIEF), "{out:?}");
    assert_eq!(seen.lock().unwrap().len(), 1);
}

/// A pause wins over `DELIAS_BRIEF=model` too: the environment forces the
/// brief over the store's switch, never over a pause.
#[test]
fn a_pause_wins_over_a_forced_brief() {
    let (url, seen) = provider(r#"{"notes": [0]}"#, Duration::ZERO);
    let d = Daemon::start_with(&[
        ("DELIAS_EXTRACT_BASE_URL", &url),
        ("DELIAS_EXTRACT_API_KEY", "test"),
        ("DELIAS_EXTRACT_MODEL", "test"),
        ("DELIAS_BRIEF", "model"),
    ]);
    d.post(
        "/api/memories",
        serde_json::json!({"content": "invoice totals use banker's rounding", "project": "/work/demo"}),
    );
    let (_, ok) = d.cli(&["pause"]);
    assert!(ok);
    assert_eq!(d.get("/api/status")["brief"], "paused");
    let (out, _) = d.hook(
        "prompt",
        task("s1", "/work/demo", "fix the invoice rounding bug"),
    );
    assert!(out.contains(NUDGE) && !out.contains(BRIEF), "{out:?}");
    std::thread::sleep(Duration::from_millis(200));
    assert!(seen.lock().unwrap().is_empty(), "sent while paused");
}

/// An embedder slow to turn the message into a vector does not keep the
/// message waiting: past the daemon's deadline the search answers on
/// keywords, as it does when the embedder fails.
#[test]
fn a_slow_embedder_does_not_keep_a_message_waiting() {
    let (url, _) = provider(r#"{"notes": []}"#, Duration::from_secs(8));
    let d = Daemon::start_with(&[
        ("DELIAS_EXTRACT_BASE_URL", &url),
        ("DELIAS_EXTRACT_API_KEY", "test"),
        ("DELIAS_EXTRACT_MODEL", "test"),
        ("DELIAS_EMBED_MODEL", "test-embed"),
        // The search's own deadline, not the brief's.
        ("DELIAS_BRIEF", "line"),
    ]);
    d.post(
        "/api/memories",
        serde_json::json!({"content": "invoice totals use banker's rounding", "project": "/work/demo"}),
    );
    let started = Instant::now();
    let (out, ok) = d.hook(
        "prompt",
        task("s1", "/work/demo", "fix the invoice rounding bug"),
    );
    let waited = started.elapsed();
    assert!(ok && out.contains(NUDGE), "keywords still find it: {out:?}");
    assert!(waited < Duration::from_secs(5), "waited {waited:?}");
}
