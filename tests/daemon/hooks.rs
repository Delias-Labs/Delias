//! The hooks: what a session is given at its start and with each message, when the
//! agent is asked to save, and the commands typed in the chat.

use super::*;

/// The scenario the product exists for: a new session begins already knowing
/// what earlier sessions established.
#[test]
fn a_new_session_starts_knowing_what_earlier_ones_established() {
    let d = Daemon::start();
    for (content, kind, project) in [
        (
            "the deploy pipeline runs on GitHub Actions",
            "semantic",
            Some("/work/demo"),
        ),
        (
            "always run the linter before pushing",
            "procedural",
            Some("/work/demo"),
        ),
        ("the user prefers pnpm over npm", "semantic", None),
        (
            "this belongs to an unrelated project",
            "semantic",
            Some("/work/other"),
        ),
    ] {
        d.post(
            "/api/memories",
            serde_json::json!({"content": content, "type": kind, "project": project}),
        );
    }

    let (context, ok) = d.hook("session-start", serde_json::json!({"cwd": "/work/demo"}));
    assert!(ok, "a hook must never fail the session");
    assert!(context.contains("## Delias memory"));
    assert!(context.contains("GitHub Actions"));
    assert!(context.contains("linter"));
    assert!(
        context.contains("pnpm"),
        "global facts apply in every project"
    );
    assert!(
        !context.contains("unrelated"),
        "another project's memories must not leak into this session"
    );
}

/// Silence is the correct output when there is nothing to say — an empty
/// header would just compete with the user's own CLAUDE.md.
#[test]
fn a_session_with_nothing_to_recall_injects_nothing() {
    let d = Daemon::start();
    let (context, ok) = d.hook("session-start", serde_json::json!({"cwd": "/work/fresh"}));
    assert!(ok);
    assert!(context.trim().is_empty(), "got: {context:?}");
}

/// A memory layer that breaks the agent when it is down is worse than none.
#[test]
fn hooks_stay_silent_and_succeed_when_the_daemon_is_gone() {
    let d = Daemon::start();
    d.post(
        "/api/memories",
        serde_json::json!({"content": "something worth knowing"}),
    );
    d.post("/api/shutdown", serde_json::json!({}));
    std::thread::sleep(Duration::from_millis(300));

    let (context, ok) = d.hook("session-start", serde_json::json!({"cwd": "/work/demo"}));
    assert!(ok, "exit code must stay 0 so the session is not broken");
    assert!(
        context.trim().is_empty(),
        "no half-written context on stdout"
    );

    let (_, ok) = d.hook(
        "session-end",
        serde_json::json!({"transcript_path": "/whatever.jsonl"}),
    );
    assert!(ok);
}

/// Until an agent exists that could answer, the hook asks nothing — it tells
/// the user once to restart, and only where that would help.
///
/// Hooks reach sessions that are already open; an MCP server reaches only
/// sessions started after it was registered. So between installing Delias
/// and restarting the agent, the half that asks works and the half that
/// saves does not — and the ask arrives as a blocked stop, which the
/// interface draws in red. A whole session of those, with nothing saved at
/// the end of it, is what this prevents.
#[test]
fn the_stop_hook_asks_nothing_until_an_agent_could_answer() {
    let d = Daemon::start();
    let long = "the deploy pipeline builds on every push to main ".repeat(40);
    let messages: Vec<&str> = std::iter::repeat_n(long.as_str(), 20).collect();
    let stop = |id: &str, path: &std::path::Path| {
        serde_json::json!({
            "session_id": id,
            "transcript_path": path,
            "hook_event_name": "Stop",
            "stop_hook_active": false,
        })
    };

    // With the mode off, or capture paused, a restart would change nothing,
    // so nothing is said. Turning the mode back on makes every session open
    // at that moment history, so these use a transcript of their own.
    let aside = d.write_transcript("sess-aside", &messages);
    d.post("/api/agent-writes", serde_json::json!({"on": false}));
    let (out, ok) = d.hook("stop", stop("sess-aside", &aside));
    assert!(
        ok && out.is_empty(),
        "told to restart with the mode off: {out}"
    );
    d.post("/api/agent-writes", serde_json::json!({"on": true}));
    d.post("/api/capture", serde_json::json!({"paused": true}));
    let (out, ok) = d.hook("stop", stop("sess-aside", &aside));
    assert!(ok && out.is_empty(), "told to restart while paused: {out}");
    d.post("/api/capture", serde_json::json!({"paused": false}));

    let path = d.write_transcript("sess-quiet", &messages);
    let input = stop("sess-quiet", &path);

    // Plenty gathered, the mode on, and nobody asked to save — because no
    // MCP client has ever reached this daemon. What the user gets instead is
    // one line saying why, since a hook is the only thing that reaches a
    // session already open. A message sent first is not asked to save, and
    // does not use the line up either: only the Stop hook shows it.
    let (out, ok) = d.hook("prompt", prompt("sess-quiet", &path, "go on"));
    assert!(ok && out.is_empty(), "asked to save with no tools: {out}");
    let (out, ok) = d.hook("stop", input.clone());
    assert!(ok);
    let told: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    assert!(
        told.get("decision").is_none(),
        "blocked an agent that has no way to save: {out}"
    );
    assert!(
        told["systemMessage"]
            .as_str()
            .is_some_and(|m| m.contains("Restart")),
        "said nothing about why: {out}"
    );

    // And once, not at the end of every turn.
    let (out, ok) = d.hook("stop", input.clone());
    assert!(ok && out.is_empty(), "said it twice: {out}");

    // Nor is the portion the Stop hook saw marked asked: the agent is
    // restarted, its MCP server greets the daemon, and the next message the
    // user sends carries the request for that same portion.
    d.post("/api/mcp-ready", serde_json::json!({}));
    let (out, ok) = d.hook("prompt", prompt("sess-quiet", &path, "go on"));
    assert!(
        ok && out.contains("`remember`"),
        "not asked after the greeting: {out}"
    );
}

/// The restart line is about one agent, not the machine: a session open
/// since before install is still told after a newer session's MCP server has
/// greeted, and is not asked to save meanwhile — while the newer one is, and
/// stays so across `/clear`, which moves its process to another session
/// without restarting its MCP server.
#[test]
fn a_session_without_the_tool_is_told_even_after_another_connects() {
    let d = Daemon::start();
    let long = "the deploy pipeline builds on every push to main ".repeat(40);
    let messages: Vec<&str> = std::iter::repeat_n(long.as_str(), 20).collect();
    // What Claude Code keeps per running process.
    let sessions = d.home.join(".claude/sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    let process = |pid: u32, session: &str| {
        std::fs::write(
            sessions.join(format!("{pid}.json")),
            serde_json::json!({ "pid": pid, "sessionId": session, "startedAt": 1000 + pid })
                .to_string(),
        )
        .unwrap();
    };
    process(111, "sess-before");
    process(222, "sess-after");
    let before = d.write_transcript("sess-before", &messages);
    let after = d.write_transcript("sess-after", &messages);
    let stop = |id: &str, path: &std::path::Path| {
        serde_json::json!({
            "session_id": id,
            "transcript_path": path,
            "hook_event_name": "Stop",
            "stop_hook_active": false,
        })
    };

    // Only the newer agent's MCP server greets.
    d.post(
        "/api/mcp-ready",
        serde_json::json!({ "process": "222:1222" }),
    );

    let (out, ok) = d.hook("prompt", prompt("sess-before", &before, "go on"));
    assert!(ok && out.is_empty(), "asked to save with no tools: {out}");
    let (out, ok) = d.hook("stop", stop("sess-before", &before));
    assert!(
        ok && out.contains("Restart"),
        "not told, because another session connected: {out}"
    );

    let (out, ok) = d.hook("stop", stop("sess-after", &after));
    assert!(ok && out.is_empty(), "told to restart with the tool: {out}");

    // A session started after that has the tool, even when its server could
    // not name its process — a wrapper, the HTTP transport, a greeting that
    // beat Claude Code's own file.
    let started = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
        + 5_000;
    std::fs::write(
        sessions.join("333.json"),
        serde_json::json!({ "pid": 333, "sessionId": "sess-later", "startedAt": started })
            .to_string(),
    )
    .unwrap();
    let later = d.write_transcript("sess-later", &messages);
    let (out, ok) = d.hook("prompt", prompt("sess-later", &later, "go on"));
    assert!(
        ok && out.contains("`remember`"),
        "a session begun after install was refused: {out}"
    );
    process(222, "sess-cleared");
    let cleared = d.write_transcript("sess-cleared", &messages);
    let (out, ok) = d.hook("prompt", prompt("sess-cleared", &cleared, "go on"));
    assert!(
        ok && out.contains("`remember`"),
        "not asked after /clear: {out}"
    );
}

/// The user hears of a new version once, from the Stop hook, and not at all
/// with looking turned off or with it set to install itself.
#[test]
fn a_new_version_is_mentioned_once_at_stop() {
    let d = Daemon::start();
    d.post("/api/mcp-ready", serde_json::json!({}));
    let path = d.write_transcript("sess-update", &["hello"]);
    let stop = || {
        d.hook(
            "stop",
            serde_json::json!({
                "session_id": "sess-update",
                "transcript_path": path,
                "hook_event_name": "Stop",
                "stop_hook_active": false,
            }),
        )
    };
    let (out, ok) = stop();
    assert!(ok && out.is_empty(), "{out}");

    // What the daily look would have found.
    let store = open_store(&d.home.join("delias.db"));
    store
        .meta_set(delias::update::LATEST_KEY, "v999.0.0")
        .unwrap();
    let (out, ok) = stop();
    assert!(ok && out.contains("999.0.0 is out"), "{out}");
    let (out, ok) = stop();
    assert!(ok && out.is_empty(), "said twice: {out}");

    store
        .meta_set(delias::update::LATEST_KEY, "v999.1.0")
        .unwrap();
    d.post("/api/updates", serde_json::json!({ "check": false }));
    let (out, _) = stop();
    assert!(out.is_empty(), "said with looking off: {out}");
    d.post(
        "/api/updates",
        serde_json::json!({ "check": true, "auto": true }),
    );
    let (out, _) = stop();
    assert!(out.is_empty(), "said of one that installs itself: {out}");
    d.post("/api/updates", serde_json::json!({ "auto": false }));
    let (out, _) = stop();
    assert!(out.contains("999.1.0"), "{out}");
}

/// The agent-writes mode end to end, through the real hooks: once a portion
/// of the session has gathered, the next message the user sends carries the
/// request to save; once per portion, never from the Stop hook, and not at
/// all once the user has turned it off.
#[test]
fn the_agent_is_asked_to_save_once_per_portion() {
    let d = Daemon::start();
    // An agent whose session has the `remember` tool: the MCP server greets
    // the daemon when it starts, and until one has, nothing is asked.
    d.post("/api/mcp-ready", serde_json::json!({}));
    let long = "the deploy pipeline builds on every push to main ".repeat(40);
    let messages: Vec<&str> = std::iter::repeat_n(long.as_str(), 20).collect();
    let path = d.write_transcript("sess-agent", &messages);
    let ask = || d.hook("prompt", prompt("sess-agent", &path, "ok"));

    // Stopping never blocks, and does not spend the portion.
    let (out, ok) = d.hook(
        "stop",
        serde_json::json!({
            "session_id": "sess-agent",
            "transcript_path": path,
            "hook_event_name": "Stop",
            "stop_hook_active": false,
        }),
    );
    assert!(ok && out.is_empty(), "the Stop hook said something: {out}");
    // No key is connected in these tests, but the mode does not wait for one
    // either way: it is on unless it is turned off. Asked even on a message
    // too short to recall against.
    let (out, ok) = ask();
    assert!(ok && out.contains("`remember`"), "not asked: {out}");
    assert!(
        serde_json::from_str::<serde_json::Value>(out.trim()).is_err(),
        "plain context, not a decision: {out}"
    );
    let (out, _) = ask();
    assert!(
        out.is_empty(),
        "the same portion is asked about once, got: {out}"
    );

    d.post("/api/agent-writes", serde_json::json!({"on": false}));
    // Another portion's worth, so the silence is the switch and not an
    // unchanged file.
    let grown: Vec<&str> = std::iter::repeat_n(long.as_str(), 40).collect();
    assert_eq!(d.write_transcript("sess-agent", &grown), path);
    let (out, _) = ask();
    assert!(out.is_empty(), "silent once turned off, got: {out}");

    // Turned back on, the session is followed from here: the agent is asked
    // again once a new portion has gathered, not about what it missed.
    // The wait is what makes this a session that was already running when the
    // switch was thrown — the cutoff is kept in whole seconds.
    std::thread::sleep(std::time::Duration::from_millis(1100));
    d.post("/api/agent-writes", serde_json::json!({"on": true}));
    let (out, _) = ask();
    assert!(out.is_empty(), "nothing is owed for the stretch it sat out");
    let again: Vec<&str> = std::iter::repeat_n(long.as_str(), 60).collect();
    assert_eq!(d.write_transcript("sess-agent", &again), path);
    let (out, _) = ask();
    assert!(
        out.contains("`remember`"),
        "and asked again once a portion has gathered"
    );
}

/// A turn that runs long on one message is asked about from inside it: after
/// a tool call, once a portion has gathered, as context beside the tool's
/// result. The portion is the same one the next message would carry, and it
/// is asked about once, whichever hook gets there first.
#[test]
fn a_long_turn_is_asked_to_save_from_inside_it() {
    let d = Daemon::start();
    d.post("/api/mcp-ready", serde_json::json!({}));
    let long = "the deploy pipeline builds on every push to main ".repeat(40);
    let messages: Vec<&str> = std::iter::repeat_n(long.as_str(), 20).collect();
    let path = d.write_transcript("sess-tools", &messages);
    let tool_done = serde_json::json!({
        "session_id": "sess-tools",
        "transcript_path": path,
        "hook_event_name": "PostToolUse",
        "tool_name": "Bash",
    });

    // A subagent's tool call is not where the main agent is asked, and it
    // leaves the portion for the main agent.
    let mut from_subagent = tool_done.clone();
    from_subagent["agent_id"] = serde_json::json!("a1b2c3");
    let (out, ok) = d.hook("tool-done", from_subagent);
    assert!(ok && out.is_empty(), "a subagent was asked: {out}");

    let (out, ok) = d.hook("tool-done", tool_done.clone());
    assert!(ok);
    let v: serde_json::Value = serde_json::from_str(out.trim())
        .unwrap_or_else(|e| panic!("not the hook's JSON ({e}): {out}"));
    assert_eq!(v["hookSpecificOutput"]["hookEventName"], "PostToolUse");
    assert!(
        v["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .is_some_and(|c| c.contains("`remember`")),
        "{out}"
    );
    let (out, _) = d.hook("tool-done", tool_done);
    assert!(out.is_empty(), "asked twice from inside the turn: {out}");
    let (out, _) = d.hook("prompt", prompt("sess-tools", &path, "ok"));
    assert!(
        out.is_empty(),
        "the next message asked about it again: {out}"
    );
}

/// What the user had to say twice is put in front of every session start —
/// after a compaction too — in their words and above the notes, newest
/// first; a candidate is not, until `delias rules --pin` lets it through,
/// and `delias rules forget` takes a pin away.
#[test]
fn rules_you_retold_open_every_session_and_the_cli_manages_them() {
    let d = Daemon::start();
    let id = |v: serde_json::Value| v["id"].as_str().unwrap().to_string();
    let save = |content: &str, agent: &str, said_at: i64| {
        id(d.post(
            "/api/memories",
            serde_json::json!({"content": content, "type": "procedural", "agent": agent,
                               "project": "/work/demo", "said_at": said_at}),
        ))
    };
    let older = save("всегда отвечай по-русски", "retold", 1_700_000_000);
    let newer = save("never push to main without asking", "retold", 1_700_100_000);
    let waiting = save(
        "use the shared fixtures in every test",
        "retold-candidate",
        1_700_200_000,
    );
    let note = id(d.post(
        "/api/memories",
        serde_json::json!({"content": "the deploy pipeline runs on GitHub Actions",
                           "project": "/work/demo"}),
    ));

    let (context, ok) = d.hook(
        "session-start",
        serde_json::json!({"cwd": "/work/demo", "source": "compact"}),
    );
    assert!(ok);
    let rules = context
        .find("Rules you set, in your words:")
        .expect(&context);
    let notes = context.find("## Delias memory").expect(&context);
    assert!(rules < notes, "the rules come first: {context}");
    let (at_newer, at_older) = (
        context.find("never push to main").unwrap(),
        context.find("всегда отвечай").unwrap(),
    );
    assert!(at_newer < at_older, "newest first: {context}");
    assert_eq!(
        context.matches("never push to main").count(),
        1,
        "shown once"
    );
    assert!(
        context.contains("GitHub Actions"),
        "the notes are still there"
    );
    assert!(
        !context.contains("shared fixtures"),
        "a candidate is not shown"
    );

    let (list, ok) = d.cli(&["rules"]);
    assert!(ok, "{list}");
    assert!(list.contains(&newer) && list.contains(&waiting), "{list}");
    let (pinned, waits) = (list.find("Pinned").unwrap(), list.find("Waiting").unwrap());
    assert!(pinned < list.find(&older).unwrap() && list.find(&waiting).unwrap() > waits);

    let (_, ok) = d.cli(&["rules", "--pin", &note]);
    assert!(!ok, "an ordinary memory is not a rule to pin");
    let (out, ok) = d.cli(&["rules", "--pin", &waiting]);
    assert!(ok, "{out}");
    let (out, ok) = d.cli(&["rules", "forget", &older]);
    assert!(ok, "{out}");

    let (context, _) = d.hook("session-start", serde_json::json!({"cwd": "/work/demo"}));
    assert!(context.contains("shared fixtures"), "pinned now: {context}");
    assert!(!context.contains("всегда отвечай"), "forgotten: {context}");
    let (other, _) = d.hook("session-start", serde_json::json!({"cwd": "/work/other"}));
    assert!(
        !other.contains("Rules you set"),
        "a project's rules stay in it"
    );

    // Everything waiting at once, and nothing else.
    let junk = [
        save("is the build green yet", "retold-candidate", 1_700_300_000),
        save("the page looks broken", "retold-candidate", 1_700_400_000),
    ];
    let (out, ok) = d.cli(&["rules", "forget", "waiting"]);
    assert!(ok && out.contains("forgotten: 2 waiting"), "{out}");
    let (list, _) = d.cli(&["rules"]);
    assert!(!list.contains("Waiting"), "{list}");
    assert!(
        list.contains(&newer) && list.contains(&waiting),
        "pins stay: {list}"
    );
    assert!(junk.iter().all(|j| !list.contains(j)), "{list}");
    assert_eq!(
        d.get(&format!("/api/memories/{note}"))["memory"]["status"],
        "active"
    );
    let (out, ok) = d.cli(&["rules", "forget", "waiting"]);
    assert!(ok && out.contains("nothing is waiting"), "{out}");
}

/// The rules, pause and doctor commands typed as a whole message are settled
/// by the prompt hook: the prompt is blocked with what the command says as
/// the reason, which the agent never reads (unlike a mode choice's
/// `continue: false`), naming the next command as the user spells them there.
/// `forget` takes only a rule or all that wait, doctor repairs and writes nothing from inside
/// a session, not even a drifted search index, and does not say where the
/// key is, a sentence that mentions a command goes through, and a Codex
/// subagent's thread settles none.
#[test]
fn delias_commands_typed_in_the_chat_are_settled_by_the_prompt_hook() {
    let d = Daemon::start();
    let id = |v: serde_json::Value| v["id"].as_str().unwrap().to_string();
    let save = |content: &str, agent: &str| {
        id(d.post(
            "/api/memories",
            serde_json::json!({"content": content, "type": "procedural", "agent": agent,
                               "project": "/work/demo"}),
        ))
    };
    let pin = save("never push to main without asking", "retold");
    let waiting = save("use the shared fixtures in every test", "retold-candidate");
    let note = save("the deploy pipeline runs on GitHub Actions", "claude-code");
    let session = "0d0d0d0d-0000-4000-8000-000000000001";
    let say = |text: &str| d.hook("prompt", task(session, "/work/demo", text));
    let stopped = |text: &str| -> String {
        let (out, ok) = say(text);
        assert!(ok);
        let reply: serde_json::Value = serde_json::from_str(out.trim())
            .unwrap_or_else(|e| panic!("{text}: not the hook's JSON ({e}): {out}"));
        assert_eq!(reply["decision"], "block", "{reply}");
        assert!(reply.get("continue").is_none(), "{reply}");
        reply["reason"].as_str().unwrap().to_string()
    };
    let status = |id: &str| d.get(&format!("/api/memories/{id}"))["memory"].clone();

    let listed = stopped("/delias:rules");
    assert!(
        listed.contains(&pin) && listed.contains(&waiting) && !listed.contains(&note),
        "{listed}"
    );
    assert!(listed.contains("`/delias:pin <id>`"), "{listed}");
    assert!(stopped("delias rules").contains("`delias pin <id>`"));

    let refused = stopped(&format!("/delias:pin {note}"));
    assert!(refused.contains("not a current rule"), "{refused}");
    assert_eq!(status(&note)["agent"], "claude-code");
    let pinned = stopped(&format!("/delias:pin {waiting}"));
    assert!(pinned.starts_with("pinned"), "{pinned}");
    assert_eq!(status(&waiting)["agent"], "retold");

    let refused = stopped(&format!("delias forget {note}"));
    assert!(refused.contains("not a current rule"), "{refused}");
    assert_eq!(status(&note)["status"], "active");
    let forgotten = stopped(&format!("delias forget {pin}"));
    assert!(forgotten.starts_with("forgotten"), "{forgotten}");
    assert_ne!(status(&pin)["status"], "active");
    let (out, _) = say("delias forget it");
    assert!(!out.contains("\"decision\""), "{out}");
    assert_eq!(
        stopped("/delias:pin"),
        "Usage: `/delias:pin <id>`, with an id from `/delias:rules`."
    );
    assert!(stopped("delias forget").starts_with("Usage: `delias forget <id>`"));
    let junk = save("is the build green yet", "retold-candidate");
    assert!(stopped("/delias:rules").contains("`/delias:forget waiting` drops them all"));
    let dropped = stopped("/delias:forget waiting");
    assert!(dropped.starts_with("forgotten: 1 waiting"), "{dropped}");
    assert_ne!(status(&junk)["status"], "active");
    assert_eq!(status(&waiting)["status"], "active", "a pin stays");
    assert_eq!(stopped("delias forget waiting"), "nothing is waiting");

    let paused = stopped("/delias:pause");
    assert!(paused.contains("Resume with: /delias:resume"), "{paused}");
    assert_eq!(d.get("/api/status")["capture_paused"], true);
    assert!(stopped("delias resume").contains("capture resumed"));
    assert_eq!(d.get("/api/status")["capture_paused"], false);

    // Drift the search index the way a bug at its choke point would.
    let store = open_store(&d.home.join("delias.db"));
    store
        .conn
        .execute(
            "INSERT INTO memories_fts(memories_fts) VALUES ('delete-all')",
            [],
        )
        .unwrap();
    let drifted = store.fts_drift().unwrap();
    assert_eq!(drifted.1, 0);
    let report = stopped("/delias:doctor");
    assert!(
        report.contains("· search index   out of step (0 indexed for 2 memories)"),
        "{report}"
    );
    assert_eq!(store.fts_drift().unwrap(), drifted, "reported, not rebuilt");
    assert!(report.contains("· daemon         running"), "{report}");
    assert!(report.contains("· encryption     on\n"), "{report}");
    assert!(report.contains("· rules          "), "{report}");
    assert!(
        !report.contains(&key_file().display().to_string()) && !report.contains("Keychain"),
        "the key's place is not said in a session: {report}"
    );
    for written in [".claude/settings.json", ".claude.json", ".claude/commands"] {
        assert!(!d.home.join(written).exists(), "doctor wrote {written}");
    }

    // A Codex subagent's thread: the message is its agent's.
    let thread = d.home.join("rollout-thread.jsonl");
    std::fs::write(
        &thread,
        serde_json::json!({"type": "session_meta", "payload": {"id": "thread",
            "source": {"subagent": {}}}})
        .to_string()
            + "\n",
    )
    .unwrap();
    let mut p = task(session, "/work/demo", "delias pause");
    p["transcript_path"] = serde_json::json!(thread);
    let (out, _) = d.hook("prompt", p);
    assert!(!out.contains("\"decision\""), "{out}");
    assert_eq!(d.get("/api/status")["capture_paused"], false);

    // Doctor in a terminal still rebuilds it.
    let index = &d.post("/api/doctor", serde_json::json!({}))["index"];
    assert_eq!(index["repaired"], 2, "{index}");
    assert_eq!(store.fts_drift().unwrap(), (2, 2));
}

/// What a session was shown is not put in front of it again: neither a
/// memory nor an excerpt a message brought, nor a memory its start carried,
/// until a compaction takes them out of its context. A resume keeps them;
/// another session, and `recall`, are given them as before.
#[test]
fn a_session_is_not_shown_again_what_it_already_has() {
    fn embed(text: &str) -> Vec<f32> {
        let mut v = vec![0.0; 384];
        v[usize::from(!text.contains("ledger"))] = 1.0;
        v
    }
    let (url, _) = provider_with(r#"{"notes": []}"#, Duration::ZERO, Some(embed));
    let d = Daemon::start_seeded(
        &[
            ("DELIAS_EXTRACT_BASE_URL", &url),
            ("DELIAS_EXTRACT_API_KEY", "test"),
            ("DELIAS_EXTRACT_MODEL", "test"),
            ("DELIAS_EMBED_MODEL", "test-embed"),
        ],
        |store| {
            let mut m = delias::store::NewMemory::new(
                "the quarterly ledger export reconciles each invoice".to_string(),
            );
            m.project = Some("/test/project".into());
            store.insert(m).unwrap();
        },
    );
    let said = "a5e55105-e000-4000-8000-000000000002";
    let path = d.write_transcript(said, &["the walrus ledger closes at noon, not at one"]);
    d.hook(
        "session-end",
        serde_json::json!({"transcript_path": path, "session_id": said}),
    );
    d.status_when("embedded", |s| {
        s["archive"]["embedded"] == 1 && s["memories"]["embedded"] == 1
    });
    d.cli(&["setup", "--brief", "false"]);

    let ask = |s: &str| {
        d.hook(
            "prompt",
            task(s, "/test/project", "when does the walrus ledger close?"),
        )
        .0
    };
    let start = |s: &str, source: &str| {
        d.hook(
            "session-start",
            serde_json::json!({"session_id": s, "cwd": "/test/project", "source": source}),
        )
        .0
    };
    let found = |s: &str| d.get(&format!("/api/indicator?session={s}"))["found"].clone();
    let (memory, excerpt) = ("quarterly ledger", "at noon");
    let both = |said: &str| said.contains(memory) && said.contains(excerpt);
    let neither = |said: &str| !said.contains(memory) && !said.contains(excerpt);

    let first = ask("s1");
    assert!(both(&first), "{first:?}");
    assert_eq!(found("s1"), 2);
    let again = ask("s1");
    assert!(neither(&again), "shown again: {again:?}");
    assert_eq!(found("s1"), 0, "nothing new for this message");
    assert!(both(&ask("s2")), "another session");

    start("s1", "resume");
    assert!(neither(&ask("s1")), "a resume keeps its context");
    // The memory is in what a compaction starts with, so only the excerpt
    // comes again with the message.
    let compacted = start("s1", "compact");
    assert!(compacted.contains(memory), "{compacted:?}");
    let after = ask("s1");
    assert!(
        !after.contains(memory) && after.contains(excerpt),
        "after a compaction: {after:?}"
    );

    // A compaction no start follows, as a harness may send it: the
    // pre-compact hook alone empties what the session was shown.
    assert!(neither(&ask("s1")));
    d.hook(
        "pre-compact",
        serde_json::json!({"transcript_path": path, "session_id": "s1"}),
    );
    assert!(both(&ask("s1")), "after the pre-compact hook");

    let mut shim = Shim::start(&d, &[]);
    let answer = shim.tool(
        "recall",
        serde_json::json!({"query": "when does the walrus ledger close?", "project": "/test/project"}),
    );
    let text = answer["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_default();
    assert!(both(text), "recall is asked: {text:?}");
}

/// A rare id mentioned in passing takes one of the three places a message
/// is brought, and the notes the message is about keep the others. Asked
/// again in the same session, the id's other notes come in the places left;
/// a search, as `recall` makes it, still lists every note holding it first.
#[test]
fn an_id_in_passing_takes_one_place_and_its_other_notes_come_next_time() {
    fn embed(text: &str) -> Vec<f32> {
        let mut v = vec![0.0; 384];
        v[usize::from(!text.contains("port"))] = 1.0;
        v
    }
    let (url, _) = provider_with(r#"{"notes": []}"#, Duration::ZERO, Some(embed));
    let d = Daemon::start_with(&[
        ("DELIAS_EXTRACT_BASE_URL", &url),
        ("DELIAS_EXTRACT_API_KEY", "test"),
        ("DELIAS_EXTRACT_MODEL", "test"),
        ("DELIAS_EMBED_MODEL", "test-embed"),
    ]);
    let holders = [
        "the zx9 build links musl statically",
        "zx9 runners are slower than the others",
        "zx9 wheels come from the shared cache",
    ];
    let about = [
        "the daemon listens on port 5757 by default",
        "the daemon port is set by DELIAS_PORT",
    ];
    for note in holders.iter().chain(&about) {
        d.post(
            "/api/memories",
            serde_json::json!({"content": note, "project": "/work/demo"}),
        );
    }
    d.status_when("embedded", |s| s["memories"]["embedded"] == 5);
    d.cli(&["setup", "--brief", "false"]);
    let asked = "which port does the daemon listen on? keep it working for zx9";
    let ask = || d.hook("prompt", task("s1", "/work/demo", asked)).0;
    let count = |said: &str, notes: &[&str]| notes.iter().filter(|n| said.contains(*n)).count();

    let first = ask();
    assert_eq!(count(&first, &holders), 1, "{first:?}");
    assert_eq!(count(&first, &about), 2, "{first:?}");
    let second = ask();
    assert_eq!(count(&second, &holders), 2, "the other two: {second:?}");
    assert_eq!(count(&second, &about), 0, "{second:?}");
    assert!(!second.contains(holders.iter().find(|n| first.contains(*n)).unwrap()));
    assert_eq!(count(&ask(), &holders), 0, "nothing left to bring");

    let page = d.get(&format!(
        "/api/search?q={}&project=/work/demo&limit=30",
        asked.replace(' ', "+").replace('?', "%3F")
    ));
    let page: Vec<&str> = page["memories"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["content"].as_str().unwrap())
        .collect();
    assert_eq!(count(&page[..3].join("\n"), &holders), 3, "{page:?}");
}

/// A rule the session's start showed does not take a slot in a message's
/// search: the memory ranked below it is spoken instead. A session that
/// started without it is given the rules, which outrank that memory.
#[test]
fn a_rule_the_start_showed_leaves_its_slot_to_the_next_memory() {
    fn embed(text: &str) -> Vec<f32> {
        let mut v = vec![0.0; 384];
        match (text.contains("ledger"), text.contains("rule")) {
            (true, false) if text.contains("export") => (v[0], v[1]) = (0.9, 0.43),
            (true, _) => v[0] = 1.0,
            _ => v[2] = 1.0,
        }
        v
    }
    let (url, _) = provider_with(r#"{"notes": []}"#, Duration::ZERO, Some(embed));
    let d = Daemon::start_with(&[
        ("DELIAS_EXTRACT_BASE_URL", &url),
        ("DELIAS_EXTRACT_API_KEY", "test"),
        ("DELIAS_EXTRACT_MODEL", "test"),
        ("DELIAS_EMBED_MODEL", "test-embed"),
    ]);
    let note = "the quarterly ledger export reconciles each invoice against the bank feed and \
                then writes a summary for the finance team to review";
    for n in 0..5 {
        d.post(
            "/api/memories",
            serde_json::json!({"content": format!("ledger rule {n}: reconcile ledger first"),
                "type": "procedural", "agent": "retold", "project": "/work/demo"}),
        );
    }
    d.cli(&["setup", "--brief", "false"]);
    let ask = |s: &str| {
        d.hook(
            "prompt",
            task(s, "/work/demo", "how do we reconcile the ledger"),
        )
        .0
    };

    let opened = d
        .hook(
            "session-start",
            serde_json::json!({"session_id": "s1", "cwd": "/work/demo", "source": "startup"}),
        )
        .0;
    assert!(opened.contains("ledger rule 4"), "{opened:?}");
    // Saved after the session began, so not in what its start showed.
    d.post(
        "/api/memories",
        serde_json::json!({"content": note, "project": "/work/demo"}),
    );
    d.status_when("embedded", |s| s["memories"]["embedded"] == 6);
    let said = ask("s1");
    assert!(
        said.contains("quarterly ledger") && !said.contains("ledger rule"),
        "{said:?}"
    );
    let unstarted = ask("s2");
    assert!(
        unstarted.contains("ledger rule") && !unstarted.contains("quarterly ledger"),
        "the rules outrank it: {unstarted:?}"
    );
}

/// Claude Code replaces a hook's text over 10,000 characters with a file
/// path and a preview, so a start with a full block of rules gives up notes
/// to stay under it, and a note it gave up was not shown: a message about
/// it brings it.
#[test]
fn a_full_start_stays_under_the_cap_and_what_it_left_out_comes_later() {
    /// One direction per note, by its `zqN` token; one for everything else.
    fn embed(text: &str) -> Vec<f32> {
        let mut v = vec![0.0; 384];
        let n = text.split_whitespace().find_map(|w| {
            let w = w.trim_matches(|c: char| !c.is_alphanumeric());
            w.strip_prefix("zq")?.parse::<usize>().ok()
        });
        v[n.map_or(0, |n| n + 1)] = 1.0;
        v
    }
    let (url, _) = provider_with(r#"{"notes": []}"#, Duration::ZERO, Some(embed));
    const NOTES: usize = 36;
    let d = Daemon::start_seeded(
        &[
            ("DELIAS_EXTRACT_BASE_URL", &url),
            ("DELIAS_EXTRACT_API_KEY", "test"),
            ("DELIAS_EXTRACT_MODEL", "test"),
            ("DELIAS_EMBED_MODEL", "test-embed"),
        ],
        |store| {
            // About 5,800 characters of rules and 4,700 of notes: each fits
            // its own budget, the two together do not fit the cap.
            let rule = "keep the reviewers informed before merging anything large. ".repeat(8);
            for n in 0..12 {
                let mut m = delias::store::NewMemory::new(format!("ruleset {n}: {rule}"));
                (m.kind, m.agent) = ("procedural".into(), "retold".into());
                m.project = Some("/test/project".into());
                store.insert(m).unwrap();
            }
            let note = "the build cache lives on the second volume of the runner. ".repeat(2);
            for n in 0..NOTES {
                let mut m = delias::store::NewMemory::new(format!("note zq{n} {note}"));
                m.project = Some("/test/project".into());
                store.insert(m).unwrap();
            }
        },
    );
    d.status_when("embedded", |s| s["memories"]["embedded"] == 12 + NOTES);
    d.cli(&["setup", "--brief", "false"]);

    let (started, _) = d.hook(
        "session-start",
        serde_json::json!({"session_id": "s1", "cwd": "/test/project", "source": "startup"}),
    );
    assert!(started.contains("ruleset 11"), "{started:?}");
    assert!(
        started.chars().count() <= 10_000,
        "{} characters",
        started.chars().count()
    );
    let left: Vec<usize> = (0..NOTES)
        .filter(|n| !started.contains(&format!("zq{n} ")))
        .collect();
    assert!(!left.is_empty() && left.len() < NOTES, "{left:?}");
    let (said, _) = d.hook(
        "prompt",
        task(
            "s1",
            "/test/project",
            &format!("what does note zq{} say?", left[0]),
        ),
    );
    assert!(said.contains(&format!("zq{} ", left[0])), "{said:?}");
}

/// A message naming a task id brings the note holding it, with no vectors
/// to agree on; a held-back note holding one is still not pushed, and an id
/// many notes hold brings none of them.
#[test]
fn a_message_naming_an_id_brings_the_note_that_holds_it() {
    let d = Daemon::start();
    let mut notes = vec![
        ("SC3 added the audience table for shared memories", ""),
        ("XL7 changed what a held-back memory may say", "unvouched"),
    ];
    let common: Vec<String> = (0..4)
        .map(|i| format!("the e5 model embeds batch {i} of the archive"))
        .collect();
    notes.extend(common.iter().map(|c| (c.as_str(), "")));
    for (content, agent) in notes {
        d.post(
            "/api/memories",
            serde_json::json!({"content": content, "agent": agent, "project": "/work/demo"}),
        );
    }
    let (said, ok) = d.hook(
        "prompt",
        task(
            "s1",
            "/work/demo",
            "so what did we settle in SC3, XL7 and e5?",
        ),
    );
    assert!(ok);
    assert!(said.contains("audience table"), "{said:?}");
    assert!(!said.contains("held-back"), "{said:?}");
    assert!(!said.contains("embeds batch"), "{said:?}");
}
