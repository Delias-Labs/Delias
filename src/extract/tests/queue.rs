//! The queue when things go wrong: a failing provider, a vanished transcript, a
//! restart.

use super::*;
use crate::extract::queue::{LAST_ERROR, STALE_RUN, drop_gone, key_refused, note_compute};

#[test]
fn a_failing_provider_backs_off_and_keeps_the_error_visible() {
    let s = Arc::new(Mutex::new(store()));
    let path = transcript("session.jsonl");
    std::fs::write(
        &path,
        "{\"type\":\"user\",\"uuid\":\"u\",\"sessionId\":\"s\",\"message\":{\"role\":\"user\",\"content\":\"remember this\"}}\n",
    )
    .unwrap();
    let end = std::fs::metadata(&path).unwrap().len();
    s.lock()
        .unwrap()
        .enqueue(
            "extract",
            &serde_json::json!({"path": path, "start": 0, "end": end}),
        )
        .unwrap();

    let llm = MockExtractor::failing("anthropic api 401: invalid key");
    drain_once(&s, &llm, None).unwrap();

    let jobs = s.lock().unwrap().jobs(None, 10).unwrap();
    assert_eq!(jobs[0].attempts, 1);
    assert_eq!(jobs[0].status, "queued", "retried later, not lost");
    assert!(jobs[0].last_error.as_ref().unwrap().contains("401"));
}

/// A session the user discarded while its jobs were still queued: they
/// are not read, and nothing from them is written.
#[test]
fn a_discarded_session_is_not_extracted() {
    let s = Arc::new(Mutex::new(store()));
    let path = transcript("gone.jsonl");
    std::fs::write(
        &path,
        r#"{"type":"user","uuid":"u","sessionId":"gone","message":{"role":"user","content":"we deploy on fridays"}}"#.to_string() + "\n",
    )
    .unwrap();
    let end = std::fs::metadata(&path).unwrap().len();
    s.lock()
        .unwrap()
        .enqueue(
            "extract",
            &serde_json::json!({"path": path, "start": 0, "end": end, "project": "/w", "session_id": "gone"}),
        )
        .unwrap();
    s.lock().unwrap().forget_session("gone").unwrap();
    // Not read at all: a call to the model would be paid for nothing.
    struct Unasked;
    impl Extractor for Unasked {
        fn extract(&self, _c: &str) -> Result<Vec<Extracted>> {
            panic!("a discarded session was sent to the model")
        }
        fn describe(&self) -> String {
            "unasked".into()
        }
    }
    assert_eq!(drain_once(&s, &Unasked, None).unwrap(), 0);
    assert!(
        s.lock()
            .unwrap()
            .list(&ListFilter::default())
            .unwrap()
            .is_empty()
    );
}

fn queued_job(s: &Arc<Mutex<Store>>) {
    let path = transcript("fail.jsonl");
    std::fs::write(
        &path,
        "{\"type\":\"user\",\"uuid\":\"u\",\"sessionId\":\"s\",\"message\":{\"role\":\"user\",\"content\":\"we use Postgres\"}}\n",
    )
    .unwrap();
    let end = std::fs::metadata(&path).unwrap().len();
    s.lock()
        .unwrap()
        .enqueue(
            "extract",
            &serde_json::json!({"path": path, "start": 0, "end": end}),
        )
        .unwrap();
}

/// A job whose transcript was deleted is finished on its first run, and
/// the job behind it runs in the same pass rather than one pass later.
#[test]
fn a_deleted_transcript_does_not_hold_up_the_queue() {
    let s = Arc::new(Mutex::new(store()));
    let gone = transcript("gone.jsonl");
    s.lock()
        .unwrap()
        .enqueue(
            "extract",
            &serde_json::json!({"path": gone, "start": 0, "end": 10}),
        )
        .unwrap();
    queued_job(&s);
    let llm = MockExtractor::returning(vec![candidate("We use Postgres", Some("db"))]);
    drain_once(&s, &llm, None).unwrap();
    let jobs = s.lock().unwrap().jobs(None, 10).unwrap();
    assert_eq!(
        jobs.iter().map(|j| j.status.as_str()).collect::<Vec<_>>(),
        ["done", "done"]
    );
    assert!(jobs[0].last_error.as_deref().unwrap().contains("no longer"));
    assert_eq!(llm.seen.lock().unwrap().len(), 1);
}

/// The sweep at start closes every queued job whose transcript is gone
/// and leaves the rest queued.
#[test]
fn the_startup_sweep_drops_only_vanished_transcripts() {
    let s = Arc::new(Mutex::new(store()));
    for name in ["a.jsonl", "b.jsonl"] {
        s.lock()
            .unwrap()
            .enqueue(
                "extract",
                &serde_json::json!({"path": transcript(name), "start": 0, "end": 10}),
            )
            .unwrap();
    }
    queued_job(&s);
    assert_eq!(drop_gone(&s), 2);
    let jobs = s.lock().unwrap().jobs(None, 10).unwrap();
    assert_eq!(
        jobs.iter().map(|j| j.status.as_str()).collect::<Vec<_>>(),
        ["done", "done", "queued"]
    );
    assert_eq!(drop_gone(&s), 0);
}

/// A transcript that cannot be read is not a transcript that is gone.
#[cfg(unix)]
#[test]
fn an_unreadable_transcript_is_not_gone() {
    use std::os::unix::fs::PermissionsExt;
    let dir = crate::store::scratch("delias-job").join("locked");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("t.jsonl");
    std::fs::write(&path, "x").unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o000)).unwrap();
    let blocked = std::fs::metadata(&path).is_err(); // root reads through it
    let payload = serde_json::json!({ "path": path });
    let gone = transcript_gone(&payload);
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(!gone, "blocked={blocked}");
    assert!(transcript_gone(
        &serde_json::json!({ "path": dir.join("missing.jsonl") })
    ));
}

/// An hour offline, or the provider down, must not cost the job: it is
/// put back without spending an attempt, however often it happens.
#[test]
fn an_outage_never_parks_a_job() {
    for error in [
        "anthropic api 503 Service Unavailable: overloaded",
        "anthropic api 502 Bad Gateway: <html><body>cloudflare</body></html>",
        "reading the response: connection reset by peer",
        "openai api 429 Too Many Requests: slow down",
        "calling the Anthropic API: connection refused",
    ] {
        let s = Arc::new(Mutex::new(store()));
        queued_job(&s);
        let llm = MockExtractor::failing(error);
        for _ in 0..MAX_ATTEMPTS + 2 {
            s.lock().unwrap().make_jobs_due();
            drain_once(&s, &llm, None).unwrap();
        }
        let job = &s.lock().unwrap().jobs(None, 10).unwrap()[0];
        assert_eq!(
            (job.status.as_str(), job.attempts),
            ("queued", 0),
            "{error}"
        );
    }
}

/// An outage that never ends still ends: after MAX_DEFERRALS the job is
/// parked where the user can see it, instead of costing forever.
#[test]
fn a_failure_that_repeats_forever_is_parked_in_the_end() {
    let s = Arc::new(Mutex::new(store()));
    queued_job(&s);
    let llm = MockExtractor::failing("ollama api 500 Internal Server Error: out of memory");
    for _ in 0..MAX_DEFERRALS {
        s.lock().unwrap().make_jobs_due();
        drain_once(&s, &llm, None).unwrap();
    }
    let job = &s.lock().unwrap().jobs(None, 10).unwrap()[0];
    assert_eq!(job.status, "error");
    assert!(job.last_error.as_ref().unwrap().contains("out of memory"));
}

/// A timeout waiting for the answer spends an attempt: the work may have
/// been done and billed, and it will time out the same way next time.
#[test]
fn a_timeout_waiting_for_the_answer_counts() {
    let s = Arc::new(Mutex::new(store()));
    queued_job(&s);
    let llm = MockExtractor::failing("calling the Anthropic API: timed out reading response");
    drain_once(&s, &llm, None).unwrap();
    assert_eq!(s.lock().unwrap().jobs(None, 10).unwrap()[0].attempts, 1);
}

/// A wrong setting is not an outage: a bad certificate counts at once.
#[test]
fn a_tls_failure_counts() {
    let s = Arc::new(Mutex::new(store()));
    queued_job(&s);
    let llm = MockExtractor::failing("calling custom: invalid peer certificate: UnknownIssuer");
    drain_once(&s, &llm, None).unwrap();
    assert_eq!(s.lock().unwrap().jobs(None, 10).unwrap()[0].attempts, 1);
}

/// A job running for less than any job takes is someone's live work — a
/// daemon still finishing as it shuts down — and is left alone.
#[test]
fn a_job_still_being_worked_is_not_put_back() {
    let s = Arc::new(Mutex::new(store()));
    queued_job(&s);
    s.lock().unwrap().claim_job("extract").unwrap().unwrap();
    assert_eq!(
        s.lock()
            .unwrap()
            .requeue_interrupted(MAX_DEFERRALS, STALE_RUN)
            .unwrap(),
        0
    );
    assert_eq!(
        s.lock().unwrap().jobs(None, 10).unwrap()[0].status,
        "running"
    );
}

/// A restart does not spend the job's attempt: the one that fixes a key
/// must not park the job it was meant to rescue.
#[test]
fn a_restart_gives_the_attempt_back() {
    let s = Arc::new(Mutex::new(store()));
    queued_job(&s);
    s.lock().unwrap().claim_job("extract").unwrap().unwrap();
    s.lock()
        .unwrap()
        .requeue_interrupted(MAX_DEFERRALS, 0)
        .unwrap();
    assert_eq!(s.lock().unwrap().jobs(None, 10).unwrap()[0].attempts, 0);
}

/// A model that is not to be asked right now is not asked, and no job is
/// claimed for it: a claim spends one of the job's attempts.
#[test]
fn nothing_is_claimed_for_a_model_that_waits() {
    struct Waits;
    impl Extractor for Waits {
        fn extract(&self, _c: &str) -> Result<Vec<Extracted>> {
            panic!("asked while it waits");
        }
        fn waiting(&self) -> Option<crate::claude_code::Held> {
            Some(crate::claude_code::Held {
                why: crate::claude_code::Why::PlanLimit,
                until: i64::MAX,
                said: String::new(),
            })
        }
        fn describe(&self) -> String {
            "waits".into()
        }
    }
    let s = Arc::new(Mutex::new(store()));
    for _ in 0..3 {
        queued_job(&s);
    }
    assert_eq!(drain_once(&s, &Waits, None).unwrap(), 0);
    assert_eq!(statuses(&s), ["queued"; 3]);
}

/// What retrying cannot fix is parked after exactly MAX_ATTEMPTS tries.
#[test]
fn a_bad_key_is_parked_after_max_attempts() {
    let s = Arc::new(Mutex::new(store()));
    queued_job(&s);
    let llm = MockExtractor::failing("anthropic api 401 Unauthorized: invalid key");
    for _ in 0..MAX_ATTEMPTS {
        s.lock().unwrap().make_jobs_due();
        drain_once(&s, &llm, None).unwrap();
    }
    let job = &s.lock().unwrap().jobs(None, 10).unwrap()[0];
    assert_eq!((job.status.as_str(), job.attempts), ("error", MAX_ATTEMPTS));
}

/// What the last call ran into is kept until one is answered: through a job
/// given up on, and one done without asking the model anything.
#[test]
fn the_last_error_stays_until_a_call_is_answered() {
    let s = Arc::new(Mutex::new(store()));
    let last = || s.lock().unwrap().meta_get(LAST_ERROR).unwrap();
    let run = |llm: &dyn Extractor| {
        s.lock().unwrap().make_jobs_due();
        drain_once(&s, llm, None).unwrap();
    };
    let refused = "anthropic api 401 Unauthorized: authentication_error";
    queued_job(&s);
    for _ in 0..MAX_ATTEMPTS {
        run(&MockExtractor::failing(refused));
        assert_eq!(last().as_deref(), Some(refused));
    }
    assert_eq!(statuses(&s), ["error"]);

    let answers = MockExtractor::returning(Vec::new());
    s.lock()
        .unwrap()
        .enqueue(
            "extract",
            &serde_json::json!({"path": "/nowhere/gone.jsonl", "start": 0, "end": 9}),
        )
        .unwrap();
    run(&answers);
    assert!(answers.seen.lock().unwrap().is_empty());
    assert_eq!(last().as_deref(), Some(refused));

    queued_job(&s);
    run(&MockExtractor::failing("openai api 429 Too Many Requests"));
    assert_eq!(last().as_deref(), Some("openai api 429 Too Many Requests"));
    run(&answers);
    assert_eq!(answers.seen.lock().unwrap().len(), 1);
    assert_eq!(last(), None);

    struct TurnedAway;
    impl Extractor for TurnedAway {
        fn extract(&self, _c: &str) -> Result<Vec<Extracted>> {
            Err(crate::claude_code::Held {
                why: crate::claude_code::Why::PlanLimit,
                until: i64::MAX,
                said: String::new(),
            }
            .into())
        }
        fn describe(&self) -> String {
            "turned away".into()
        }
    }
    queued_job(&s);
    run(&TurnedAway);
    assert_eq!(last(), None);
}

/// Why there was no answer is kept with the error, and nothing else of what
/// lies under it: a reply that would not parse is quoted there.
#[test]
fn why_there_was_no_answer_is_kept_and_a_quoted_reply_is_not() {
    struct Fails(fn() -> anyhow::Error);
    impl Extractor for Fails {
        fn extract(&self, _c: &str) -> Result<Vec<Extracted>> {
            Err(self.0())
        }
        fn describe(&self) -> String {
            "fails".into()
        }
    }
    let unanswered = Fails(|| anyhow::Error::new(ureq::Error::HostNotFound).context("calling x"));
    let unread = Fails(|| anyhow::anyhow!("invalid type: \"we use Postgres\"").context("not JSON"));
    for (llm, kept) in [
        (unanswered, "calling x: host not found"),
        (unread, "not JSON"),
    ] {
        let s = Arc::new(Mutex::new(store()));
        queued_job(&s);
        s.lock().unwrap().make_jobs_due();
        drain_once(&s, &llm, None).unwrap();
        let last = s.lock().unwrap().meta_get(LAST_ERROR).unwrap();
        assert_eq!(last.as_deref(), Some(kept));
    }
}

/// A restart does not cure a refused key; another key, model or provider
/// starts clean.
#[test]
fn the_last_error_goes_with_the_key_it_was_met_with() {
    let with = |key: &str, model: &str| crate::llm::Compute::Anthropic {
        key: key.into(),
        model: model.into(),
    };
    let s = store();
    note_compute(&s, &with("old", "haiku")).unwrap();
    for (next, kept) in [
        (with("old", "haiku"), true),
        (with("new", "haiku"), false),
        (with("new", "sonnet"), false),
        (crate::llm::Compute::None, false),
        (with("new", "sonnet"), false),
    ] {
        s.meta_set(LAST_ERROR, "anthropic api 401 Unauthorized")
            .unwrap();
        note_compute(&s, &next).unwrap();
        assert_eq!(s.meta_get(LAST_ERROR).unwrap().is_some(), kept, "{next:?}");
    }
}

#[test]
fn a_refused_key_is_told_from_other_failures() {
    for key in [
        "openai api 401 Unauthorized: invalid_api_key",
        "gemini api 400 Bad Request: API_KEY_INVALID",
    ] {
        assert!(key_refused(key), "{key}");
    }
    for other in [
        "gemini api 400 Bad Request: INVALID_ARGUMENT",
        "anthropic api 400 Bad Request: credit_balance_too_low",
        "openai api 403 Forbidden: unsupported_country_region_territory",
        "openrouter api 403 Forbidden",
        "openai api 404 Not Found: model_not_found",
        "openai api 429 Too Many Requests: insufficient_quota",
        "calling openrouter",
    ] {
        assert!(!key_refused(other), "{other}");
    }
}

/// A restart gives the attempt back, but a job interrupted MAX_DEFERRALS
/// times is parked: one that takes the daemon down with it must not do so on
/// every start.
#[test]
fn a_job_that_keeps_killing_the_daemon_is_parked() {
    let s = Arc::new(Mutex::new(store()));
    queued_job(&s);
    for _ in 0..MAX_DEFERRALS {
        s.lock().unwrap().make_jobs_due();
        s.lock().unwrap().claim_job("extract").unwrap().unwrap();
        s.lock()
            .unwrap()
            .requeue_interrupted(MAX_DEFERRALS, 0)
            .unwrap();
    }
    let job = &s.lock().unwrap().jobs(None, 10).unwrap()[0];
    assert_eq!(job.status, "error");
}

/// A job a stopped daemon was in the middle of goes back in the queue.
#[test]
fn a_job_interrupted_by_a_restart_is_put_back() {
    let s = Arc::new(Mutex::new(store()));
    queued_job(&s);
    let claimed = s.lock().unwrap().claim_job("extract").unwrap().unwrap();
    assert_eq!(
        s.lock()
            .unwrap()
            .requeue_interrupted(MAX_DEFERRALS, 0)
            .unwrap(),
        1
    );
    let job = &s.lock().unwrap().jobs(None, 10).unwrap()[0];
    assert_eq!((job.id, job.status.as_str()), (claimed.id, "queued"));
}

#[test]
fn a_job_runs_end_to_end_and_stores_what_the_model_found() {
    let s = Arc::new(Mutex::new(store()));
    let path = transcript("session.jsonl");
    std::fs::write(
        &path,
        "{\"type\":\"user\",\"uuid\":\"u\",\"sessionId\":\"sess\",\"message\":{\"role\":\"user\",\"content\":\"we settled on Postgres for the reporting queries\"}}\n",
    )
    .unwrap();
    let end = std::fs::metadata(&path).unwrap().len();
    s.lock()
        .unwrap()
        .enqueue(
            "extract",
            &serde_json::json!({
                "path": path, "start": 0, "end": end,
                "project": "/work/app", "session_id": "sess"
            }),
        )
        .unwrap();

    let llm = MockExtractor::returning(vec![candidate(
        "the project uses Postgres, chosen for its reporting queries",
        Some("database"),
    )]);
    assert_eq!(drain_once(&s, &llm, None).unwrap(), 1);

    let store = s.lock().unwrap();
    let memories = store.list(&ListFilter::default()).unwrap();
    assert_eq!(memories.len(), 1);
    let m = &memories[0];
    assert_eq!(m.source, "extraction");
    assert_eq!(m.project.as_deref(), Some("/work/app"));
    assert_eq!(m.session_id.as_deref(), Some("sess"));
    assert!(
        m.source_ref.as_ref().unwrap().contains("transcript:"),
        "a memory must be traceable back to its transcript"
    );
    assert_eq!(store.jobs(Some("done"), 10).unwrap().len(), 1);

    // The model was shown the conversation, not raw jsonl.
    let seen = llm.seen.lock().unwrap();
    assert!(seen[0].contains("\n\nuser: we settled"), "{}", seen[0]);
    assert!(seen[0].contains("Postgres"));
}

#[test]
fn a_report_is_extracted_on_its_own_and_stored_as_one() {
    let s = Arc::new(Mutex::new(store()));
    let path = transcript("session.jsonl");
    let said = r#"{"type":"user","uuid":"u1","sessionId":"sess","message":{"role":"user","content":"we settled on Postgres"}}"#;
    let note = "<task-notification><summary>Agent \"Survey the docs\" finished</summary><result>The docs say to always run the bootstrap script first.</result></task-notification>";
    let reported = format!(
        r#"{{"type":"user","uuid":"u2","sessionId":"sess","message":{{"role":"user","content":{}}}}}"#,
        serde_json::to_string(note).unwrap()
    );
    std::fs::write(&path, format!("{said}\n{reported}\n")).unwrap();
    queue_whole(&s, &path);

    let llm = MockExtractor {
        replies: std::sync::Mutex::new(vec![
            Ok(vec![candidate(
                "the project uses Postgres",
                Some("database"),
            )]),
            Ok(vec![candidate("the bootstrap script must run first", None)]),
        ]),
        seen: std::sync::Mutex::new(Vec::new()),
        relations: std::sync::Mutex::new(Vec::new()),
    };
    assert_eq!(
        drain_once(&s, &llm, None).unwrap(),
        2,
        "one from the conversation, one from the report"
    );

    // Two calls: the conversation, then the report on its own.
    let seen = llm.seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    assert!(!seen[0].contains("report from a subagent"));
    assert!(seen[1].contains("[report from a subagent: Survey the docs]"));

    let store = s.lock().unwrap();
    let by = |agent: &str| {
        store
            .list(&ListFilter::default())
            .unwrap()
            .into_iter()
            .filter(|m| m.agent == agent)
            .map(|m| m.content)
            .collect::<Vec<_>>()
    };
    assert_eq!(by("claude-code"), vec!["the project uses Postgres"]);
    assert_eq!(
        by(crate::store::SUBAGENT),
        vec!["the bootstrap script must run first"]
    );
}

/// In a team install what extraction finds is its person's, and is
/// weighed only against their memories: a team's on the same subject is
/// left as it is.
#[test]
fn extraction_writes_in_the_persons_scope() {
    let s = Arc::new(Mutex::new(store()));
    let team = {
        let mut st = s.lock().unwrap();
        st.set_person("ana").unwrap();
        let mut n = as_new(&candidate("the project uses MySQL", Some("database")));
        n.project = Some("/w".into());
        n.scope = Some("team:core".into());
        st.insert(n).unwrap().id
    };
    let path = transcript("person.jsonl");
    let said = r#"{"type":"user","uuid":"u1","sessionId":"sess","message":{"role":"user","content":"we settled on Postgres"}}"#;
    std::fs::write(&path, format!("{said}\n")).unwrap();
    queue_whole(&s, &path);
    let llm = MockExtractor::returning(vec![candidate(
        "the project uses Postgres",
        Some("database"),
    )]);
    assert_eq!(drain_once(&s, &llm, None).unwrap(), 1);
    let st = s.lock().unwrap();
    let mine: Vec<_> = st
        .list(&ListFilter::default())
        .unwrap()
        .into_iter()
        .filter(|m| m.content == "the project uses Postgres")
        .collect();
    assert_eq!(mine.len(), 1);
    assert_eq!(mine[0].scope.as_deref(), Some("person:ana"));
    untouched(&st, &team);
}

#[test]
fn a_report_never_replaces_what_the_user_said() {
    let mut s = store();
    let said = candidate("the project budget is $50K", Some("project budget"));
    reconcile(&mut s, &said, as_new(&said), &[]).unwrap();

    let reported = candidate("the project budget is now $90K", Some("project budget"));
    let mut new = as_new(&reported);
    new.agent = crate::store::SUBAGENT.into();
    let out = reconcile(&mut s, &reported, new, &[]).unwrap();
    assert!(matches!(out, Outcome::Created(_)), "got {out:?}");

    let active = s.list(&ListFilter::default()).unwrap();
    assert_eq!(active.len(), 2, "both stand");
    assert!(
        active
            .iter()
            .any(|m| m.content.contains("$50K") && m.status == "active")
    );
}

#[test]
fn a_vanished_transcript_fails_the_job_without_stopping_the_queue() {
    let s = Arc::new(Mutex::new(store()));
    s.lock()
        .unwrap()
        .enqueue(
            "extract",
            &serde_json::json!({"path": "/nonexistent/gone.jsonl", "start": 0, "end": 10}),
        )
        .unwrap();
    let llm = MockExtractor::returning(vec![]);
    assert_eq!(drain_once(&s, &llm, None).unwrap(), 0);
    assert_eq!(s.lock().unwrap().jobs(None, 10).unwrap()[0].attempts, 1);
}
