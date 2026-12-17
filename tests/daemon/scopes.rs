//! Labels on memories: which view sees which, sharing, and a global memory hidden in
//! a project.

use super::*;

/// A row as an export file holds it, labelled `scope` when given.
fn exported(
    id: u32,
    content: &str,
    project: Option<&str>,
    agent: &str,
    scope: Option<&str>,
) -> serde_json::Value {
    let mut m = serde_json::json!({
        "id": format!("00000000-0000-7000-8000-{id:012}"),
        "type": "procedural", "content": content, "subject": null, "project": project,
        "agent": agent, "session_id": null, "source": "import", "source_ref": null,
        "confidence": 0.9, "status": "active", "superseded_by": null, "version": 1,
        "event_at": null, "created_at": 1767225600 + id as i64,
        "updated_at": 1767225600 + id as i64, "embedded": 0, "corroborations": 0,
        "said_at": 1767225600 + id as i64,
    });
    if let Some(s) = scope {
        m["scope"] = serde_json::json!(s);
    }
    m
}

/// A reader that names scopes sees those and only those, on every path that
/// reads memories; one that names none sees everything, as before.
#[test]
fn a_view_returns_only_its_scopes() {
    let d = Daemon::start();
    let (out, ok) = d.import(&[
        exported(
            1,
            "the deploy goes out on fridays",
            Some("/p"),
            "claude-code",
            Some("team:a"),
        ),
        exported(
            2,
            "the deploy needs a ticket",
            Some("/p"),
            "claude-code",
            Some("team:b"),
        ),
        exported(
            3,
            "the deploy runs the tests first",
            Some("/p"),
            "claude-code",
            None,
        ),
        exported(
            4,
            "answer the deploy questions in english",
            Some("/p"),
            "retold",
            Some("team:a"),
        ),
        exported(
            5,
            "keep the deploy log short",
            Some("/p"),
            "retold",
            Some("team:b"),
        ),
    ]);
    assert!(ok, "{out}");
    let contents = |v: &serde_json::Value| -> Vec<String> {
        let mut c: Vec<String> = v
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["content"].as_str().unwrap().to_string())
            .collect();
        c.sort();
        c
    };
    let read = |view: &str| {
        (
            contents(&d.get(&format!("/api/search?q=deploy&project=%2Fp{view}"))["memories"]),
            contents(&d.get(&format!("/api/memories?project=%2Fp{view}"))),
            contents(&d.get(&format!("/api/context?project=%2Fp{view}"))["memories"]),
            contents(&d.get(&format!("/api/rules?project=%2Fp{view}"))["rules"]),
        )
    };
    let (search, list, context, rules) = read("&view=team%3Aa");
    assert_eq!(
        search,
        [
            "answer the deploy questions in english",
            "the deploy goes out on fridays"
        ]
    );
    assert_eq!(list, search);
    assert_eq!(context, ["the deploy goes out on fridays"]);
    assert_eq!(rules, ["answer the deploy questions in english"]);
    let (search, list, context, rules) = read("&view=team%3Aa%2Cteam%3Ab");
    assert_eq!(
        (search.len(), list.len(), context.len(), rules.len()),
        (4, 4, 2, 2)
    );
    let (search, list, context, rules) = read("");
    assert_eq!(
        (search.len(), list.len(), context.len(), rules.len()),
        (5, 5, 3, 2)
    );
    // The markdown a session starts with follows the view too.
    let md = d.get("/api/context?project=%2Fp&view=team%3Ab")["markdown"].to_string();
    assert!(
        md.contains("needs a ticket") && md.contains("deploy log short"),
        "{md}"
    );
    assert!(
        !md.contains("fridays") && !md.contains("tests first") && !md.contains("in english"),
        "{md}"
    );
    for bad in ["project%3Ax", "", "team%3Aa%2C", "Team%3Aa"] {
        for path in [
            "/api/search?q=deploy&",
            "/api/memories?",
            "/api/context?project=%2Fp&",
            "/api/rules?",
        ] {
            assert_eq!(
                d.status_of(&format!("{path}view={bad}")),
                400,
                "{path}view={bad}"
            );
        }
    }
}

/// A label goes out in an export and comes back in an import; a file from
/// before labels comes in unlabelled; a file with a bad label is refused
/// whole.
#[test]
fn export_and_import_keep_the_scope() {
    let d = Daemon::start();
    let (out, ok) = d.import(&[
        exported(
            1,
            "the release train leaves on mondays",
            Some("/p"),
            "claude-code",
            Some("team:core"),
        ),
        exported(
            2,
            "the user prefers short answers",
            None,
            "claude-code",
            None,
        ),
    ]);
    assert!(ok, "{out}");
    let file = d.home.join("export.json");
    let (out, ok) = d.cli(&["export", "--out", file.to_str().unwrap()]);
    assert!(ok, "{out}");
    let doc: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    let rows = doc["memories"].as_array().unwrap();
    assert_eq!(rows[0]["scope"], "team:core");
    // Unlabelled rows are written as they were before labels existed.
    assert!(rows[1].get("scope").is_none(), "{}", rows[1]);

    let other = Daemon::start();
    let (out, ok) = other.cli(&["import", file.to_str().unwrap()]);
    assert!(ok, "{out}");
    let back = other.get("/api/memories?view=team%3Acore");
    assert_eq!(back.as_array().unwrap().len(), 1, "{back}");
    assert_eq!(back[0]["scope"], "team:core");
    assert_eq!(other.get("/api/memories").as_array().unwrap().len(), 2);

    let (_, ok) = other.import(&[
        exported(3, "a fine row", None, "claude-code", None),
        exported(
            4,
            "a row with a shelf for a label",
            None,
            "claude-code",
            Some("project:/p"),
        ),
    ]);
    assert!(!ok, "a file with a bad label was imported");
    assert_eq!(
        other.get("/api/memories").as_array().unwrap().len(),
        2,
        "part of it came in"
    );
}

/// What an agent saves meets another scope's memory on the same subject, in
/// the same words, and by direct replacement: each time that memory is left
/// exactly as it was.
#[test]
fn reconcile_never_crosses_scopes() {
    let d = Daemon::start();
    let mut row = exported(
        1,
        "the deploy day is tuesday",
        Some("/p"),
        "claude-code",
        Some("team:core"),
    );
    row["type"] = serde_json::json!("semantic");
    row["subject"] = serde_json::json!("deploy day");
    let id = row["id"].as_str().unwrap().to_string();
    let (out, ok) = d.import(&[row]);
    assert!(ok, "{out}");
    let save = |content: &str| {
        d.post(
            "/api/memories",
            serde_json::json!({
                "content": content, "type": "semantic", "subject": "deploy day",
                "project": "/p", "source": "mcp",
            }),
        )
    };
    // The same words first, then the same subject: the second is asked about
    // the first, which is its own scope's, and never about theirs.
    let saved = save("the deploy day is tuesday");
    assert_eq!(saved["outcome"], "created", "{saved}");
    assert!(saved.get("scope").is_none(), "{saved}");
    let saved = save("the deploy day is thursday");
    assert!(
        saved["outcome"] == "created"
            || (saved["outcome"] == "ask" && !saved["neighbours"].to_string().contains(&id)),
        "{saved}"
    );
    let theirs = d.get(&format!("/api/memories/{id}"));
    assert_eq!(theirs["memory"]["status"], "active", "{theirs}");
    assert_eq!(theirs["memory"]["corroborations"], 0, "{theirs}");
    assert_eq!(theirs["chain"].as_array().unwrap().len(), 1, "{theirs}");

    let status = d
        .agent
        .post(d.url(&format!("/api/memories/{id}/supersede")))
        .send_json(serde_json::json!({ "content": "the deploy day is wednesday" }))
        .map(|r| r.status().as_u16())
        .unwrap_or_else(|e| match e {
            ureq::Error::StatusCode(c) => c,
            e => panic!("{e}"),
        });
    assert_eq!(status, 409);
    assert_eq!(
        d.get(&format!("/api/memories/{id}"))["memory"]["status"],
        "active"
    );
}

/// A memory shared with another scope is found there on every path a session
/// reads by, with no second row stored; the conversation behind it and its
/// earlier versions stay with its owner; what the other scope saves on the
/// subject leaves it as it was; and taken back, it is gone from there.
#[test]
fn a_shared_memory_is_read_by_another_scope_and_stays_its_owners() {
    let d = Daemon::start();
    let transcript = d.write_transcript(
        "sess-core",
        &["we moved the deploy day to tuesday because mondays are for planning"],
    );
    let mut old = exported(
        1,
        "the deploy day is monday",
        Some("/p"),
        "claude-code",
        Some("team:core"),
    );
    let mut now = exported(
        2,
        "the deploy day is tuesday",
        Some("/p"),
        "claude-code",
        Some("team:core"),
    );
    old["status"] = serde_json::json!("superseded");
    old["superseded_by"] = now["id"].clone();
    for m in [&mut old, &mut now] {
        m["type"] = serde_json::json!("semantic");
        m["subject"] = serde_json::json!("deploy day");
        m["session_id"] = serde_json::json!("sess-core");
        m["source_ref"] = serde_json::json!(format!("transcript:{}#0", transcript.display()));
    }
    let (id, old_id) = (
        now["id"].as_str().unwrap().to_string(),
        old["id"].as_str().unwrap().to_string(),
    );
    let held = exported(
        3,
        "deploys are held",
        Some("/p"),
        "unvouched",
        Some("team:core"),
    );
    let pin = exported(
        4,
        "say deploy, not ship",
        Some("/p"),
        "retold",
        Some("team:core"),
    );
    let personal = exported(
        5,
        "the deploy day is my day off",
        Some("/p"),
        "claude-code",
        None,
    );
    let refused: Vec<String> = [&held, &pin, &personal]
        .map(|m| m["id"].as_str().unwrap().to_string())
        .to_vec();
    let (out, ok) = d.import(&[old, now, held, pin, personal]);
    assert!(ok, "{out}");

    // What each path gives a reader of `view`.
    let read = |view: &str| -> Vec<serde_json::Value> {
        [
            d.get(&format!("/api/search?q=deploy&project=%2Fp&view={view}"))["memories"].clone(),
            d.get(&format!("/api/memories?project=%2Fp&view={view}")),
            d.get(&format!("/api/context?project=%2Fp&view={view}"))["memories"].clone(),
        ]
        .into_iter()
        .map(|v| {
            let rows = v.as_array().unwrap();
            let of_ours: Vec<_> = rows.iter().filter(|m| m["id"] == id.as_str()).collect();
            assert!(of_ours.len() <= 1, "twice: {v}");
            of_ours
                .first()
                .map_or(serde_json::Value::Null, |m| (*m).clone())
        })
        .collect()
    };
    let one = format!("/api/memories/{id}");
    let share = format!("{one}/share");
    let stored = d.get("/api/status")["memories"]["total"].clone();
    assert!(read("team:web").iter().all(|m| m.is_null()));
    assert_eq!(d.status_of(&format!("{one}?view=team:web")), 404);
    assert!(d.get(&one).get("audience").is_none(), "nobody yet");

    let (status, body) = d.answer(
        "POST",
        &share,
        Some(serde_json::json!({"scope": "team:web"})),
    );
    assert_eq!(
        (status, body["audience"][0]["scope"].as_str()),
        (200, Some("team:web")),
        "{body}"
    );
    assert_eq!(body["audience"][0]["granted_by"], "person:me", "{body}");
    assert_eq!(
        d.get("/api/status")["memories"]["total"],
        stored,
        "a copy was stored"
    );
    for m in read("team:web") {
        assert_eq!(m["content"], "the deploy day is tuesday", "{m}");
        assert!(
            m["source_ref"].is_null() && m["session_id"].is_null(),
            "{m}"
        );
    }
    for m in read("team:core") {
        assert_eq!(m["session_id"], "sess-core", "{m}");
        assert!(m["source_ref"].is_string(), "{m}");
    }

    let shown = d.get(&format!("{one}?view=team:web"));
    assert_eq!(shown["chain"].as_array().unwrap().len(), 1, "{shown}");
    for m in [&shown["memory"], &shown["chain"][0]] {
        assert_eq!(m["id"], id.as_str(), "{shown}");
        assert!(
            m["source_ref"].is_null() && m["session_id"].is_null(),
            "{shown}"
        );
    }
    assert!(shown.get("audience").is_none(), "{shown}");
    assert_eq!(
        d.status_of(&format!("/api/memories/{old_id}?view=team:web")),
        404
    );
    for owner in [format!("{one}?view=team:core"), one.clone()] {
        let own = d.get(&owner);
        assert_eq!(own["chain"].as_array().unwrap().len(), 2, "{own}");
        assert_eq!(own["memory"]["session_id"], "sess-core", "{own}");
        assert_eq!(own["audience"][0]["scope"], "team:web", "{own}");
    }
    assert_eq!(d.status_of(&format!("{one}/evidence?view=team:web")), 404);
    for owner in ["?view=team:core", ""] {
        let text = d.get(&format!("{one}/evidence{owner}"))["text"].to_string();
        assert!(text.contains("mondays are for planning"), "{text}");
    }

    // An agent's save in a scope it is shown to, in the same words and then
    // with another value: neither confirms it, replaces it nor is asked about
    // it.
    let session = "0c0c0c0c-0000-4000-8000-000000000001";
    d.post(
        &format!("/api/sessions/{session}/mode"),
        serde_json::json!({"mode": "work"}),
    );
    d.post(&share, serde_json::json!({"scope": "work:me"}));
    for content in ["the deploy day is tuesday", "the deploy day is thursday"] {
        let saved = d.post(
            "/api/memories",
            serde_json::json!({"content": content, "type": "semantic", "subject": "deploy day",
                "project": "/p", "source": "mcp",
                "session_id": session}),
        );
        assert!(!saved.to_string().contains(&id), "{saved}");
    }
    let after = d.get(&one);
    assert_eq!(after["memory"]["status"], "active", "{after}");
    assert_eq!(after["memory"]["corroborations"], 0, "{after}");
    assert_eq!(
        after["chain"].as_array().unwrap().len(),
        2,
        "nothing was filed under it: {after}"
    );
    let left = d.delete(&format!("{share}?scope=work%3Ame"));
    assert_eq!(left["audience"].as_array().unwrap().len(), 1, "{left}");

    for (path, scope, want) in [
        (share.clone(), "team:core", 409),
        (share.clone(), "Team:web", 400),
        (share.clone(), "project:/p", 400),
        ("/api/memories/no-such-id/share".into(), "team:web", 404),
        (format!("/api/memories/{old_id}/share"), "team:web", 404),
    ]
    .into_iter()
    .chain(
        refused
            .iter()
            .map(|id| (format!("/api/memories/{id}/share"), "team:web", 409)),
    ) {
        let (status, body) = d.answer("POST", &path, Some(serde_json::json!({"scope": scope})));
        assert_eq!(status, want, "{path} {scope}: {body}");
        assert!(body["error"].is_string(), "{body}");
    }
    assert_eq!(
        d.get("/api/memories?view=team:web")
            .as_array()
            .unwrap()
            .len(),
        1,
        "a refused share was made"
    );

    for (path, want) in [
        (format!("{share}?scope=web"), 400),
        (
            "/api/memories/no-such-id/share?scope=team%3Aweb".into(),
            404,
        ),
        (format!("{share}?scope=team%3Aweb"), 200),
        (format!("{share}?scope=team%3Aweb"), 200),
    ] {
        let (status, body) = d.answer("DELETE", &path, None);
        assert_eq!(status, want, "{path}: {body}");
        if status == 200 {
            assert_eq!(body, serde_json::json!({"audience": []}));
        }
    }
    assert!(read("team:web").iter().all(|m| m.is_null()));
    assert!(read("team:core").iter().all(|m| m.is_object()));
}

/// One memory asked for under a view is shown with those of its versions the
/// view holds: one made work brings no personal version along. Nor does a
/// work session's list say which conversation a personal rule came from.
#[test]
fn a_view_is_not_told_where_what_it_does_not_hold_came_from() {
    let d = Daemon::start();
    let session = "0e0e0e0e-0000-4000-8000-000000000001";
    let save = |body: serde_json::Value| d.post("/api/memories", body)["id"].clone();
    let first = save(serde_json::json!({"content": "the editor is vim"}));
    let newer = d.post(
        &format!("/api/memories/{}/supersede", first.as_str().unwrap()),
        serde_json::json!({"content": "the editor is helix"}),
    )["id"]
        .as_str()
        .unwrap()
        .to_string();
    d.post(
        &format!("/api/memories/{newer}/label"),
        serde_json::json!({"mode": "work"}),
    );
    let at_work = d.get(&format!("/api/memories/{newer}?view=work:me"));
    assert_eq!(at_work["chain"].as_array().unwrap().len(), 1, "{at_work}");
    let all = d.get(&format!("/api/memories/{newer}"));
    assert_eq!(all["chain"].as_array().unwrap().len(), 2, "{all}");

    save(
        serde_json::json!({"content": "answer in english", "agent": "retold",
        "session_id": "personal-one", "source_ref": "transcript:/x#0"}),
    );
    d.post(
        &format!("/api/sessions/{session}/mode"),
        serde_json::json!({"mode": "work"}),
    );
    let listed: serde_json::Value = d
        .agent
        .get(d.url("/api/memories"))
        .header("x-delias-session", session)
        .call()
        .unwrap()
        .body_mut()
        .read_json()
        .unwrap();
    let pin = listed
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["agent"] == "retold")
        .unwrap_or_else(|| panic!("{listed}"));
    assert!(
        pin["session_id"].is_null() && pin["source_ref"].is_null(),
        "{pin}"
    );
}

/// A work session's agent recalls what another scope shared with work, and
/// its `forget` is refused: being shown a memory is no say over it.
#[test]
fn a_work_session_recalls_what_was_shared_with_it_and_cannot_forget_it() {
    let d = Daemon::start();
    let session = "0f0f0f0f-0000-4000-8000-000000000001";
    let sessions = d.home.join(".claude/sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    std::fs::write(
        sessions.join(format!("{}.json", std::process::id())),
        serde_json::json!({"pid": 1, "sessionId": session, "startedAt": 1}).to_string(),
    )
    .unwrap();
    d.post(
        &format!("/api/sessions/{session}/mode"),
        serde_json::json!({"mode": "work"}),
    );
    let theirs = exported(
        1,
        "the staging cluster is heron",
        Some("/p"),
        "claude-code",
        Some("team:core"),
    );
    let id = theirs["id"].as_str().unwrap().to_string();
    let (out, ok) = d.import(&[theirs]);
    assert!(ok, "{out}");
    d.post(
        &format!("/api/memories/{id}/share"),
        serde_json::json!({"scope": "work:me"}),
    );
    let mut shim = Shim::start_as(&d.home, d.port, &[], &[("CLAUDE_CODE_SESSION_ID", session)]);
    let mut call = |tool: &str, args: serde_json::Value| {
        shim.ask(
            serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": tool, "arguments": args, "_meta": modern_meta()}}),
        )["result"]
            .to_string()
    };
    let recalled = call(
        "recall",
        serde_json::json!({"query": "staging cluster", "project": "/p"}),
    );
    assert!(
        recalled.contains("heron") && recalled.contains(&id),
        "{recalled}"
    );
    let forgot = call("forget", serde_json::json!({ "id": id }));
    assert!(forgot.contains("belongs to another scope"), "{forgot}");
    // Nor once it is shared no more: the agent still has the id.
    d.delete(&format!("/api/memories/{id}/share?scope=work%3Ame"));
    let forgot = call("forget", serde_json::json!({ "id": id }));
    assert!(forgot.contains("belongs to another scope"), "{forgot}");
    assert_eq!(
        d.get(&format!("/api/memories/{id}"))["memory"]["status"],
        "active"
    );
    // Its own it forgets, and so does a personal session, which sees every
    // label as its own.
    let own = d.post(
        "/api/memories",
        serde_json::json!({"content": "the build host is wren", "session_id": session}),
    )["id"]
        .clone();
    let forgot = call("forget", serde_json::json!({ "id": own }));
    assert!(forgot.contains("Forgotten"), "{forgot}");
    d.delete(&format!("/api/memories/{id}"));
}

/// Inside a project, a memory the agent says replaces a global one is shown
/// instead of it, on every path a session reads by; other projects and the
/// global shelf still see the global one, and both stay active. One the
/// agent calls a different fact hides nothing, however alike its subject,
/// and the global fact said again there is found as itself.
#[test]
fn inside_a_project_a_memory_that_replaces_a_global_one_hides_it() {
    let d = Daemon::start();
    let global = |content: &str, subject: &str| {
        d.post(
            "/api/memories",
            serde_json::json!({"content": content, "type": "semantic", "subject": subject}),
        )["id"]
            .as_str()
            .unwrap()
            .to_string()
    };
    // The agent's save in /hashlock, asked about `asked` and answering `relation`.
    let save = |content: &str, subject: &str, asked: &str, relation: &str| {
        let body = serde_json::json!({
            "content": content, "type": "semantic", "subject": subject,
            "project": "/hashlock", "source": "mcp",
        });
        let question = d.post("/api/memories", body.clone());
        assert_eq!(question["outcome"], "ask", "{question}");
        assert_eq!(question["neighbours"][0]["id"], asked, "{question}");
        let mut answer = body;
        answer["relation"] = relation.into();
        answer["relates_to"] = asked.into();
        d.post("/api/memories", answer)
    };
    let english = global("The user wants answers in English.", "answer language");
    let pnpm = global(
        "The user prefers pnpm for every JavaScript project.",
        "pnpm",
    );
    let russian = save(
        "The user wants answers in Russian.",
        "answer language",
        &english,
        "update",
    );
    assert_eq!(russian["outcome"], "created", "{russian}");
    let lockfile = save(
        "The pnpm lockfile is committed in this repo.",
        "pnpm",
        &pnpm,
        "other",
    );
    assert_eq!(lockfile["outcome"], "created", "{lockfile}");

    let ids = |v: &serde_json::Value| -> Vec<String> {
        v.as_array()
            .unwrap()
            .iter()
            .map(|m| m["id"].as_str().unwrap().to_string())
            .collect()
    };
    let reads = |project: &str| {
        [
            ids(&d.get(&format!("/api/context?project={project}"))["memories"]),
            ids(&d.get(&format!("/api/search?q=answers+pnpm&project={project}"))["memories"]),
            ids(&d.get(&format!(
                "/api/memories?project={project}&shelf=with_global"
            ))),
        ]
    };
    for seen in reads("%2Fhashlock") {
        assert!(
            seen.contains(&russian["id"].as_str().unwrap().to_string()),
            "{seen:?}"
        );
        assert!(
            !seen.contains(&english),
            "English is shown in /hashlock: {seen:?}"
        );
        assert!(
            seen.contains(&pnpm),
            "pnpm is hidden in /hashlock: {seen:?}"
        );
    }
    let md = d.get("/api/context?project=%2Fhashlock")["markdown"].to_string();
    assert!(md.contains("Russian") && !md.contains("English"), "{md}");
    for seen in reads("%2Felsewhere") {
        assert!(seen.contains(&english), "{seen:?}");
    }
    assert!(ids(&d.get("/api/memories?shelf=global")).contains(&english));
    for id in [&english, &pnpm] {
        assert_eq!(
            d.get(&format!("/api/memories/{id}"))["memory"]["status"],
            "active"
        );
    }

    let again = d.post(
        "/api/memories",
        serde_json::json!({
            "content": "The user prefers pnpm for every JavaScript project.", "type": "semantic",
            "subject": "pnpm", "project": "/hashlock", "source": "mcp",
        }),
    );
    assert_eq!(
        (again["outcome"].as_str(), again["id"].as_str()),
        (Some("duplicate"), Some(pnpm.as_str())),
        "{again}"
    );
}

/// The default route, end to end through the MCP server: the agent saves
/// in a project, is asked about the global memory on its subject, and
/// answers "update" in words that share almost nothing with it. That verdict
/// is what would replace it on one shelf, so inside the project the global
/// memory is no longer shown; everywhere else it still is.
#[test]
fn an_agents_update_of_a_global_memory_in_other_words_hides_it_in_the_project() {
    use std::io::{BufRead, Write};
    let d = Daemon::start();
    let english = d.post(
        "/api/memories",
        serde_json::json!({"content": "The user wants every answer, commit and comment in English.",
            "type": "semantic", "subject": "language"}),
    )["id"]
        .as_str()
        .unwrap()
        .to_string();
    let mut shim = Command::new(env!("CARGO_BIN_EXE_delias"))
        .arg("mcp")
        .env("DELIAS_HOME", &d.home)
        .env("DELIAS_KEY_FILE", key_file())
        .env("DELIAS_CLAUDE", "")
        .env("DELIAS_MODEL_URL", "")
        .env("DELIAS_PORT", d.port.to_string())
        .env("HOME", &d.home)
        .env_remove("CLAUDE_CODE_SESSION_ID")
        .current_dir(&d.home)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let mut to = shim.stdin.take().unwrap();
    let mut from = std::io::BufReader::new(shim.stdout.take().unwrap());
    // A request is answered on one line; a notification is not.
    let mut say = |m: serde_json::Value| {
        writeln!(to, "{m}").unwrap();
        let mut line = String::new();
        if m.get("id").is_some() {
            from.read_line(&mut line).unwrap();
        }
        line
    };
    say(
        serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
        "protocolVersion": "2025-06-18", "capabilities": {},
        "clientInfo": {"name": "test", "version": "0"}}}),
    );
    say(serde_json::json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    let mut remember = |id: u32, arguments: &serde_json::Value| {
        say(
            serde_json::json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {
            "name": "remember", "arguments": arguments}}),
        )
    };
    let mut save = serde_json::json!({
        "content": "In Hashlock replies to the user are in Russian.",
        "type": "semantic", "subject": "language", "project": "/hashlock",
    });
    let asked = remember(2, &save);
    assert!(
        asked.contains("Not saved yet") && asked.contains(&english),
        "{asked}"
    );
    save["relation"] = "update".into();
    save["relates_to"] = english.clone().into();
    let saved = remember(3, &save);
    let _ = shim.kill();
    let _ = shim.wait();
    assert!(saved.contains("Remembered. id="), "{saved}");

    let ids = |v: &serde_json::Value| -> Vec<String> {
        v.as_array()
            .unwrap()
            .iter()
            .map(|m| m["id"].as_str().unwrap().to_string())
            .collect()
    };
    let reads = |project: &str| {
        [
            ids(&d.get(&format!("/api/context?project={project}"))["memories"]),
            ids(&d.get(&format!(
                "/api/search?q=answer+replies+language&project={project}"
            ))["memories"]),
            ids(&d.get(&format!(
                "/api/memories?project={project}&shelf=with_global"
            ))),
        ]
    };
    for seen in reads("%2Fhashlock") {
        assert_eq!(seen.len(), 1, "{seen:?}");
        assert!(
            !seen.contains(&english),
            "English is shown in /hashlock: {seen:?}"
        );
    }
    for seen in reads("%2Felsewhere") {
        assert_eq!(seen, vec![english.clone()]);
    }
    assert_eq!(
        d.get(&format!("/api/memories/{english}"))["memory"]["status"],
        "active"
    );
}

/// `setup --person` makes an install one person's in a team: what was
/// stored before is relabelled, and everything stored after — by an agent
/// through MCP, by the CLI, by a person through the API, by importing an
/// export that has no labels — is that person's. Nothing a writer sends can
/// put a memory in another scope, and the person's saves leave a team's
/// memory alone.
#[test]
fn a_team_install_writes_personal() {
    use std::io::{BufRead, Write};
    let d = Daemon::start();
    let before = d.post(
        "/api/memories",
        serde_json::json!({ "content": "the build uses make" }),
    );
    assert!(
        before.get("scope").is_none(),
        "labelled without --person: {before}"
    );
    let mut row = exported(
        1,
        "the deploy day is tuesday",
        Some("/p"),
        "claude-code",
        Some("team:core"),
    );
    row["type"] = serde_json::json!("semantic");
    row["subject"] = serde_json::json!("deploy day");
    let team_id = row["id"].as_str().unwrap().to_string();
    assert!(d.import(&[row]).1);

    // A name typed with a space around it is the same name.
    let (out, ok) = d.cli(&["setup", "--person", " ana "]);
    assert!(
        ok && out.contains("person:ana —") && out.contains("1 memories"),
        "{out}"
    );
    assert_eq!(
        d.get(&format!("/api/memories/{}", before["id"].as_str().unwrap()))["memory"]["scope"],
        "person:ana"
    );
    assert_eq!(
        d.get(&format!("/api/memories/{team_id}"))["memory"]["scope"],
        "team:core"
    );

    // The API, a body naming a scope of its own, and an agent's save.
    let manual = d.post(
        "/api/memories",
        serde_json::json!({ "content": "the tests run with nextest", "scope": "team:core" }),
    );
    assert_eq!(manual["scope"], "person:ana", "{manual}");
    let saved = d.post(
        "/api/memories",
        serde_json::json!({
            "content": "the deploy day is thursday", "type": "semantic", "subject": "deploy day",
            "project": "/p", "source": "mcp",
        }),
    );
    assert_eq!(saved["outcome"], "created", "{saved}");
    assert_eq!(saved["scope"], "person:ana", "{saved}");
    let theirs = d.get(&format!("/api/memories/{team_id}"));
    assert_eq!(
        (
            theirs["memory"]["status"].as_str(),
            theirs["memory"]["corroborations"].as_i64()
        ),
        (Some("active"), Some(0))
    );
    // The CLI.
    let (out, ok) = d.cli(&["remember", "the linter is clippy"]);
    assert!(ok, "{out}");
    // The MCP server over stdio.
    let mut shim = Command::new(env!("CARGO_BIN_EXE_delias"))
        .arg("mcp")
        .env("DELIAS_HOME", &d.home)
        .env("DELIAS_KEY_FILE", key_file())
        .env("DELIAS_CLAUDE", "")
        .env("DELIAS_PORT", d.port.to_string())
        .env("HOME", &d.home)
        .env_remove("CLAUDE_CODE_SESSION_ID")
        .current_dir(&d.home)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = shim.stdin.take().unwrap();
    let mut lines = std::io::BufReader::new(shim.stdout.take().unwrap()).lines();
    let mut say = |m: serde_json::Value| writeln!(stdin, "{m}").unwrap();
    say(
        serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
        "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "0"}}}),
    );
    lines.next();
    say(serde_json::json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    say(
        serde_json::json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {
        "name": "remember", "arguments": {"content": "The user reviews every migration by hand."}}}),
    );
    let heard = lines.next().unwrap().unwrap();
    let _ = shim.kill();
    let _ = shim.wait();
    assert!(heard.contains("\"id\":2"), "{heard}");
    // An export from before labels.
    assert!(
        d.import(&[exported(
            2,
            "the docs live in the wiki",
            None,
            "claude-code",
            None
        )])
        .1
    );

    let all = d.get("/api/memories?status=all&limit=100");
    let all = all.as_array().unwrap();
    assert_eq!(all.len(), 7, "{all:?}");
    for m in all {
        let want = if m["id"] == team_id.as_str() {
            "team:core"
        } else {
            "person:ana"
        };
        assert_eq!(m["scope"], want, "{m}");
    }

    // The same name again changes nothing; another name takes the rows along.
    let (out, ok) = d.cli(&["setup", "--person", "ana"]);
    assert!(ok && out.contains("0 memories"), "{out}");
    let (out, ok) = d.cli(&["setup", "--person", "ana-k"]);
    assert!(ok && out.contains("6 memories"), "{out}");
    assert_eq!(
        d.get("/api/memories?view=person%3Aana-k&limit=100")
            .as_array()
            .unwrap()
            .len(),
        6
    );
    assert_eq!(
        d.get("/api/memories?view=person%3Aana&limit=100")
            .as_array()
            .unwrap()
            .len(),
        0
    );
    let (out, ok) = d.cli(&["setup", "--person", "ana,bob"]);
    assert!(!ok, "a name that cannot be a label was taken: {out}");
    // What `doctor` prints its line from.
    assert_eq!(
        d.post("/api/doctor", serde_json::json!({}))["scope"],
        "person:ana-k"
    );
}
