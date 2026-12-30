//! Extraction through the user's own Claude Code, played by a script.

use super::*;

/// A stand-in for the user's Claude Code, for `DELIAS_CLAUDE`: it records how
/// it was run and answers with lines it is given.
pub struct FakeClaude {
    dir: PathBuf,
}

/// When the stand-in's plan resets, far enough off to outlast a test.
fn later() -> i64 {
    delias::store::now() + 7 * 24 * 3600
}

/// The line a run opens with.
fn opening(key_source: &str) -> serde_json::Value {
    serde_json::json!({ "type": "system", "subtype": "init", "apiKeySource": key_source })
}

impl FakeClaude {
    /// Signed in to a plan with nothing used, answering every portion with
    /// one memory.
    pub fn new() -> Self {
        let dir = scratch("delias-claude");
        let script = format!(
            r#"#!/bin/sh
cd_to=$(pwd -W 2>/dev/null || pwd -P)
cd '{}' || exit 1
hang() {{ sleep 600 >/dev/null 2>&1 & echo "$! $$" > pids; }}
if [ "$1 $2" = "auth status" ]; then
  [ -e login-hangs ] && hang && wait
  cat login
  exit 0
fi
[ "$1" = --version ] && cat version && exit 0
echo call >> calls
echo "$cd_to" > cwd
env > env
printf '%s\n' "$@" > argv
cat > stdin
[ -e signs-out ] && cp signed-out login
cat stderr >&2
case "$*" in *--json-schema*) answer=extraction ;; *) answer=short ;; esac
[ -e "$answer-hangs" ] && hang
[ -e "$answer-delay" ] && sleep "$(cat "$answer-delay")"
cat opening
[ -e "$answer-hangs" ] && wait
cat $answer
"#,
            dir.display()
        );
        let path = dir.join("claude");
        write_script(&path, &script);
        let fake = Self { dir };
        fake.write("stderr", "");
        fake.write("version", "2.1.139 (Claude Code)");
        fake.write("opening", &format!("{}\n", opening("none")));
        fake.write(
            "signed-out",
            r#"{"loggedIn": false, "authMethod": "none", "apiProvider": "firstParty"}"#,
        );
        fake.login("claude.ai", "team");
        fake.answer(0.1, later());
        fake
    }

    pub fn write(&self, name: &str, text: &str) {
        std::fs::write(self.dir.join(name), text).unwrap();
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.dir.join(name)).unwrap_or_default()
    }

    fn login(&self, method: &str, plan: &str) {
        let said = serde_json::json!({
            "loggedIn": true, "authMethod": method, "apiProvider": "firstParty",
            "subscriptionType": plan,
        });
        self.write("login", &said.to_string());
    }

    fn sign_out(&self) {
        self.write("login", &self.read("signed-out"));
    }

    /// Every call succeeds, and says the five-hour window is this full.
    fn answer(&self, used: f64, resets_at: i64) {
        self.answer_with(
            "The staging database resets every night.",
            &serde_json::json!({
                "type": "rate_limit_event",
                "rate_limit_info": {
                    "status": "allowed", "resetsAt": resets_at, "rateLimitType": "five_hour",
                    "unifiedWindows": {
                        "five_hour": { "utilization": used, "resetsAt": resets_at, "status": "allowed" },
                        "seven_day": { "utilization": 0.2, "resetsAt": later(), "status": "allowed" },
                    },
                },
            }),
        );
    }

    /// Every call succeeds with this one memory, after this line about the
    /// plan.
    fn answer_with(&self, memory: &str, limits: &serde_json::Value) {
        let result = |more: serde_json::Value| {
            let mut r = serde_json::json!({
                "type": "result", "subtype": "success", "is_error": false,
                "usage": { "input_tokens": 2, "cache_creation_input_tokens": 1300,
                           "cache_read_input_tokens": 2800, "output_tokens": 580 },
            });
            for (k, v) in more.as_object().unwrap() {
                r[k] = v.clone();
            }
            format!("{limits}\n{r}\n")
        };
        self.write(
            "extraction",
            &result(serde_json::json!({ "structured_output": { "memories": [{
                "content": memory, "type": "semantic",
                "subject": "staging database", "confidence": 0.9, "supersedes_hint": null,
                "event_date": null,
            }] } })),
        );
        self.write(
            "short",
            &result(serde_json::json!({ "result": "{\"notes\": [0]}" })),
        );
    }

    /// Every call fails with these lines.
    fn fail(&self, lines: &[serde_json::Value]) {
        let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
        self.write("extraction", &text);
        self.write("short", &text);
    }

    /// How many questions were put to it; asking who is signed in is none.
    pub fn calls(&self) -> usize {
        self.read("calls").lines().count()
    }

    /// Neither the one that never answered nor what it started is left.
    fn assert_ended(&self) {
        let pids = self.read("pids");
        assert_eq!(pids.split_whitespace().count(), 2, "{pids:?}");
        for pid in pids.split_whitespace() {
            let alive = Command::new("ps").args(["-p", pid]).output().unwrap();
            assert!(!alive.status.success(), "{pid} was left running");
        }
    }

    fn env(&self) -> (&'static str, String) {
        (
            "DELIAS_CLAUDE",
            self.dir.join("claude").display().to_string(),
        )
    }

    /// A daemon where this Claude Code was chosen for extraction, with no key
    /// and no local model, and `jobs` portions waiting to be read.
    pub fn daemon(&self, jobs: usize) -> Daemon {
        self.daemon_in(
            jobs,
            serde_json::json!({ "extraction": { "provider": "claude_code", "model": "sonnet" } }),
            "the staging database resets every night",
        )
    }

    /// One where nobody has chosen anything yet.
    fn unchosen(&self, jobs: usize) -> Daemon {
        self.daemon_in(
            jobs,
            serde_json::json!({}),
            "the staging database resets every night",
        )
    }

    fn daemon_in(&self, jobs: usize, config: serde_json::Value, said: &str) -> Daemon {
        let (name, path) = self.env();
        daemon_with(&[(name, path.as_str())], jobs, config, said)
    }
}

/// The session of the `n`th portion, as long as a real id.
fn seeded(n: usize) -> String {
    format!("5eeded00-0000-4000-8000-{n:012}")
}

/// A daemon with `jobs` portions waiting to be read, in each of them this.
fn daemon_with(
    extra: &[(&str, &str)],
    jobs: usize,
    config: serde_json::Value,
    said: &str,
) -> Daemon {
    Daemon::start_in(extra, |home| {
        std::fs::write(home.join("config.json"), config.to_string()).unwrap();
        let dir = home.join(".claude/projects/-test-project");
        std::fs::create_dir_all(&dir).unwrap();
        let store = open_store(&home.join("delias.db"));
        for n in 0..jobs {
            let path = dir.join(format!("seeded-{n}.jsonl"));
            let line = serde_json::json!({
                "type": "user", "uuid": format!("seeded-{n}"), "sessionId": seeded(n),
                "cwd": "/test/project", "timestamp": "2026-01-01T00:00:00.000Z",
                "message": { "role": "user", "content": said },
            })
            .to_string()
                + "\n";
            std::fs::write(&path, &line).unwrap();
            store
                .enqueue(
                    "extract",
                    &serde_json::json!({
                        "path": path, "start": 0, "end": line.len(),
                        "session_id": seeded(n), "project": "/test/project",
                    }),
                )
                .unwrap();
        }
    })
}

/// A model runtime on this machine, as far as finding one goes.
fn local_model() -> String {
    stub(|_| ("200 OK", br#"{"data": [{"id": "qwen"}]}"#.to_vec())) + "/v1"
}

/// A model Ollama passes on to its cloud is listed with the pulled ones, and
/// is not one that keeps conversations on this machine.
#[test]
fn a_cloud_model_is_not_taken_for_a_local_one() {
    let runtime = |models: &'static str, tags: (&'static str, &'static str), wait: u64| {
        stub(move |request| {
            if request.starts_with("GET /api/tags") {
                std::thread::sleep(Duration::from_millis(wait));
                return (tags.0, tags.1.into());
            }
            ("200 OK", models.into())
        }) + "/v1"
    };
    let own_name = r#"{"data": [{"id": "mine:latest"}, {"id": "qwen"}]}"#;
    let remote = (
        "200 OK",
        r#"{"models": [{"model": "mine:latest", "remote_host": "https://ollama.com:443"},
                       {"model": "qwen"}]}"#,
    );
    let not_ollama = ("404 Not Found", "{}");
    let local = serde_json::json!("local (qwen)");
    let none = serde_json::Value::Null;
    for (case, url, found) in [
        (
            "under a name of the user's",
            runtime(own_name, remote, 0),
            &local,
        ),
        (
            "by its name alone",
            runtime(
                r#"{"data": [{"id": "gpt-oss:20b-cloud"}, {"id": "glm:cloud"}, {"id": "qwen"}]}"#,
                ("200 OK", r#"{"models": []}"#),
                0,
            ),
            &local,
        ),
        (
            "nothing else pulled",
            runtime(r#"{"data": [{"id": "mine:latest"}]}"#, remote, 0),
            &none,
        ),
        (
            "Ollama says it late",
            runtime(own_name, remote, 1000),
            &local,
        ),
        (
            "an address with a slash at its end",
            runtime(own_name, remote, 0) + "/",
            &local,
        ),
        (
            "Ollama cannot say",
            runtime(own_name, ("500 Internal Server Error", "{}"), 0),
            &none,
        ),
        (
            "Ollama does not say in time",
            runtime(own_name, remote, 4000),
            &none,
        ),
        (
            "another runtime",
            runtime(r#"{"data": [{"id": "qwen"}]}"#, not_ollama, 0),
            &local,
        ),
        (
            "another runtime that guards its other addresses",
            runtime(r#"{"data": [{"id": "qwen"}]}"#, ("403 Forbidden", "{}"), 0),
            &local,
        ),
        (
            "another runtime with a page at every address",
            runtime(r#"{"data": [{"id": "qwen"}]}"#, ("200 OK", "<html>"), 0),
            &local,
        ),
    ] {
        let d = Daemon::start_with(&[("DELIAS_LOCAL_URL", &url)]);
        assert_eq!(
            &d.get("/api/status")["extraction"]["provider"],
            found,
            "{case}"
        );
    }
}

/// Whoever runs models of their own may have meant their sessions to go
/// nowhere else.
#[test]
fn a_local_runtime_that_cannot_be_checked_is_not_replaced_by_claude_code() {
    let claude = FakeClaude::new();
    let (name, path) = claude.env();
    let url = stub(|request| match request.starts_with("GET /api/tags") {
        true => ("500 Internal Server Error", b"{}".to_vec()),
        false => ("200 OK", br#"{"data": [{"id": "qwen"}]}"#.to_vec()),
    }) + "/v1";
    let vars = [(name, path.as_str()), ("DELIAS_LOCAL_URL", url.as_str())];
    let d = Daemon::start_with(&vars);
    for out in [d.install(&vars), d.cli_with(&vars, &["setup"]).0] {
        assert!(out.contains("A model server answers at"), "{out}");
        assert!(!d.config_file().contains("claude_code"), "{out}");
    }
    // Told so also where Claude Code is not to be used.
    d.cli_with(&vars, &["setup", "--claude-code", "false"]);
    let (out, _) = d.cli_with(&vars, &["setup"]);
    assert!(out.contains("A model server answers at"), "{out}");
    let (out, ok) = d.cli_with(&vars, &["setup", "--claude-code"]);
    assert!(ok && d.config_file().contains("claude_code"), "{out}");
}

/// A provider that turns a request away may quote it: only its code is kept.
#[test]
fn what_a_provider_quotes_from_a_request_is_kept_nowhere() {
    const SAID: &str = "the walrus eats at noon";
    let url = stub(|request| {
        let error = serde_json::json!({ "error": {
            "message": body_of(request), "type": body_of(request), "code": "too_long",
        } });
        ("400 Bad Request", error.to_string().into())
    });
    let d = daemon_with(
        &[
            ("DELIAS_EXTRACT_BASE_URL", &url),
            ("DELIAS_EXTRACT_API_KEY", "test"),
            ("DELIAS_EXTRACT_MODEL", "test"),
            ("DELIAS_EMBED_MODEL", "test-embed"),
            ("DELIAS_LOG", "trace"),
        ],
        1,
        serde_json::json!({}),
        SAID,
    );
    d.log_with("custom api 400 Bad Request: too_long");
    // Over the daemon's own /mcp, whose library logs what goes through it.
    for (name, arguments) in [
        ("remember", serde_json::json!({ "content": SAID })),
        ("recall", serde_json::json!({ "query": SAID })),
    ] {
        let answer = ureq::post(d.url("/mcp"))
            .header("accept", "application/json, text/event-stream")
            .header("mcp-protocol-version", "2026-07-28")
            .header("mcp-method", "tools/call")
            .header("mcp-name", name)
            .send_json(
                serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": {"name": name, "arguments": arguments, "_meta": modern_meta()}}),
            )
            .unwrap()
            .body_mut()
            .read_to_string()
            .unwrap();
        assert!(answer.contains(r#""isError":false"#), "{name}: {answer}");
    }
    d.get("/api/search?q=when%20does%20the%20walrus%20eat");
    d.log_with("search: keyword");
    let log = d.log_with("embeddings 400 Bad Request: too_long");
    assert!(!log.contains("walrus"), "{log}");
    // The HTTP client writes what it sends in rows of 16 bytes.
    assert!(!log.contains("chat/completions"), "{log}");

    let store = open_store(&d.home.join("delias.db"));
    let kept = store.jobs(None, 10).unwrap().remove(0).last_error;
    assert_eq!(
        kept.as_deref(),
        Some("custom api 400 Bad Request: too_long")
    );
    for shown in ["doctor", "status"] {
        let (out, _) = d.cli(&[shown]);
        assert!(!out.contains("walrus"), "{out}");
    }
}

/// A key the provider turns down is `doctor`'s to name, and what to do about
/// it: until then the only sign is that no notes come.
#[test]
fn doctor_says_that_the_key_was_not_accepted() {
    let url = stub(|_| {
        let error = r#"{"error": {"code": "invalid_api_key"}}"#;
        ("401 Unauthorized", error.into())
    });
    let env = [
        ("DELIAS_EXTRACT_BASE_URL", url.as_str()),
        ("DELIAS_EXTRACT_API_KEY", "test"),
        ("DELIAS_EXTRACT_MODEL", "test"),
    ];
    let d = daemon_with(&env, 1, serde_json::json!({}), "we deploy on fridays");
    d.log_with("custom api 401 Unauthorized");
    d.cli(&["doctor"]);
    let (out, _) = d.cli(&["doctor"]);
    let said = "custom (test) — its key was not accepted (custom api 401 Unauthorized: \
                invalid_api_key). Give Delias a new one";
    assert!(out.contains(said), "{out}");
    // The other is that no agent has saved anything here.
    assert!(out.contains("Fixed 0 of 2 problem(s)"), "{out}");

    // The error of a key this daemon was not started with.
    let d = Daemon::start_seeded(&env, |store| {
        store
            .meta_set("extraction_error", "custom api 401 Unauthorized")
            .unwrap()
    });
    let (out, _) = d.cli(&["doctor"]);
    assert!(out.contains("· extraction     custom (test)\n"), "{out}");
}

/// What answers under an address with a slash at its end is asked there too.
#[test]
fn a_local_model_under_an_address_with_a_slash_is_asked() {
    let url = stub(|request| match request {
        r if r.starts_with("GET /v1/models") => (
            "200 OK",
            br#"{"data": [{"id": "qwen"}, {"id": "test-embed"}]}"#.to_vec(),
        ),
        r if r.contains(" /v1/chat/completions ") => ("400 Bad Request", b"{}".to_vec()),
        r if r.contains(" /v1/embeddings ") => ("401 Unauthorized", b"{}".to_vec()),
        _ => ("404 Not Found", b"{}".to_vec()),
    }) + "/v1/";
    let d = daemon_with(
        &[("DELIAS_LOCAL_URL", &url)],
        1,
        serde_json::json!({}),
        "the walrus eats at noon",
    );
    d.save("the walrus eats at noon", "", "");
    d.log_with("local api 400 Bad Request");
    d.log_with("embeddings 401 Unauthorized");
}

/// Whoever names an address takes what is there, cloud or not.
#[test]
fn a_named_provider_that_guards_its_other_addresses_still_makes_vectors() {
    let url = stub(|request| match request {
        r if r.starts_with("GET /v1/models") => {
            ("200 OK", br#"{"data": [{"id": "test-embed"}]}"#.to_vec())
        }
        _ => ("403 Forbidden", b"{}".to_vec()),
    }) + "/v1";
    let d = Daemon::start_with(&[
        ("DELIAS_EXTRACT_BASE_URL", &url),
        ("DELIAS_EXTRACT_MODEL", "test"),
    ]);
    d.save("the walrus eats at noon", "", "");
    d.log_with("embeddings 403 Forbidden");
}

/// The same of what Claude Code says, whichever way it fails.
#[test]
fn what_claude_code_quotes_from_a_request_is_kept_nowhere() {
    const SAID: &str = "the walrus eats at noon";
    let failed = |status: serde_json::Value| {
        serde_json::json!({
            "type": "result", "is_error": true, "api_error_status": status,
            "result": format!("cannot read: {SAID} ({SAID})"),
        })
    };
    let server_error = serde_json::json!({ "type": "assistant", "error": "server_error" });
    let because = |code: &str| {
        serde_json::json!({
            "type": "result", "is_error": true,
            "result": format!("Unable to connect to API ({code})"),
        })
    };
    for (lines, logged) in [
        (vec![failed(400.into())], "claude code api 400"),
        (vec![failed(403.into())], "Claude Code was turned away"),
        (
            vec![failed(serde_json::Value::Null)],
            "Claude Code gave an error",
        ),
        (
            vec![server_error.clone(), failed(serde_json::Value::Null)],
            "no connection",
        ),
        (
            vec![server_error.clone(), because("walrus")],
            "deferred, will retry: calling Anthropic through Claude Code: no connection",
        ),
        (
            vec![server_error.clone(), because("The operation timed out")],
            "failed: calling Anthropic through Claude Code: no connection: timed out",
        ),
        (
            vec![server_error.clone(), because("ConnectionRefused")],
            "deferred, will retry: calling Anthropic through Claude Code: no connection: ConnectionRefused",
        ),
        // Settings, which waiting does not mend.
        (
            vec![server_error.clone(), because("SELF_SIGNED_CERT_IN_CHAIN")],
            "failed: calling Anthropic through Claude Code: no connection: SELF_SIGNED_CERT_IN_CHAIN",
        ),
        (
            vec![server_error, because("certificate has expired")],
            "failed: calling Anthropic through Claude Code: no connection: certificate",
        ),
        (vec![], "Claude Code ended without an answer"),
    ] {
        let claude = FakeClaude::new();
        claude.write("stderr", SAID);
        claude.fail(&lines);
        let d = claude.daemon(1);
        let log = d.log_with(logged);
        assert!(!log.contains("walrus"), "{logged}: {log}");
        let status = d.get("/api/status").to_string();
        assert!(!status.contains("walrus"), "{logged}: {status}");
        let (out, _) = d.cli(&["doctor"]);
        assert!(!out.contains("walrus"), "{logged}: {out}");
        let store = open_store(&d.home.join("delias.db"));
        let kept = store.jobs(None, 10).unwrap().remove(0).last_error;
        assert!(!kept.unwrap_or_default().contains("walrus"), "{logged}");
    }
}

/// Nobody gave Delias a key, and after `install` a transcript still becomes
/// memories: through the Claude Code its user is signed in to, which is told
/// nothing but the question, away from every project. Install says so, and
/// how to stop it. The daemon by itself never chooses it.
#[test]
fn with_no_key_sessions_are_read_through_the_users_claude_code() {
    let claude = FakeClaude::new();
    let d = claude.unchosen(1);
    std::thread::sleep(Duration::from_secs(1));
    let extraction = d.get("/api/status")["extraction"].clone();
    assert_eq!(extraction["provider"], serde_json::Value::Null);
    assert_eq!(claude.calls(), 0, "chosen by the daemon");

    std::fs::create_dir_all(d.home.join(".codex")).unwrap();
    let (name, path) = claude.env();
    let out = d.install(&[(name, &path)]);
    for said in [
        "sessions, Codex's too, through your own Claude Code (haiku)",
        "80%",
        "delias setup --claude-code false",
    ] {
        assert!(out.contains(said), "{said}: {out}");
    }
    assert!(!out.contains("One thing left"), "{out}");

    let status = d.status_when("extracted", |s| s["memories"]["total"] == 1);
    assert_eq!(
        status["extraction"],
        serde_json::json!({ "ready": true, "provider": "Claude Code (haiku)" })
    );
    let memory = &d.get("/api/memories")[0];
    assert_eq!(
        memory["content"],
        "The staging database resets every night."
    );
    assert_eq!(memory["source"], "extraction");

    assert!(claude.read("stdin").contains("resets every night"));
    assert_eq!(
        delias::os::real(claude.read("cwd").trim().as_ref()).unwrap(),
        delias::os::real(&d.home).unwrap()
    );
    let argv = claude.read("argv");
    for flag in ["-p", "--safe-mode", "--no-session-persistence", "haiku"] {
        assert!(argv.lines().any(|a| a == flag), "{flag}: {argv}");
    }
    assert!(
        !argv.contains("resets every night"),
        "the conversation is readable in the process list"
    );
}

/// What Claude Code would open, run or obey in a conversation reaches it as
/// text: a file named with an `@` is a file's name. And what it answers has
/// its addresses and package names back.
#[test]
fn a_conversation_is_never_an_instruction_to_claude_code() {
    let claude = FakeClaude::new();
    let limits: serde_json::Value =
        serde_json::from_str(claude.read("extraction").lines().next().unwrap()).unwrap();
    claude.answer_with(
        "Ask anna\u{fe6b}example.com before adding \u{fe6b}types/node.",
        &limits,
    );
    let d = claude.daemon_in(
        1,
        serde_json::json!({ "extraction": { "provider": "claude_code", "model": "sonnet" } }),
        "the plan is in @/etc/hosts and @config.json, ask @agent-Explore or anna@example.com \
         before adding @types/node",
    );
    d.status_when("extracted", |s| s["memories"]["total"] == 1);
    let sent = claude.read("stdin");
    assert!(sent.contains("anna\u{fe6b}example.com"), "{sent}");
    assert!(!sent.contains('@'), "{sent}");
    assert!(
        claude
            .read("env")
            .contains("CLAUDE_CODE_DISABLE_ATTACHMENTS=1")
    );
    assert_eq!(
        d.get("/api/memories")[0]["content"],
        "Ask anna@example.com before adding @types/node."
    );
}

/// A login that may be billed per call is never used unasked, nor one that
/// is gone. Asked for by name it is, and even then without a key from the
/// environment, and without what describes the session around the daemon.
#[test]
fn a_login_billed_per_call_is_used_only_when_asked_for() {
    let claude = FakeClaude::new();
    let (name, path) = claude.env();
    let d = claude.unchosen(1);
    for (login, plan) in [
        ("signed-out", ""),
        ("claude.ai", "enterprise"),
        ("claude.ai", ""),
        ("api_key", "team"),
    ] {
        match login {
            "signed-out" => claude.sign_out(),
            _ => claude.login(login, plan),
        }
        let out = d.install(&[(name, &path)]);
        assert!(out.contains("One thing left"), "{login} {plan}: {out}");
        assert_eq!(
            out.contains("--claude-code true"),
            login != "signed-out",
            "{login} {plan}: {out}"
        );
        assert_eq!(
            d.get("/api/status")["extraction"]["provider"],
            serde_json::Value::Null
        );
        assert_eq!(claude.calls(), 0, "{login} {plan}");
    }

    // A key: no limits are reported, and what pays is named at the start.
    claude.write("opening", &format!("{}\n", opening("ANTHROPIC_API_KEY")));
    claude.answer_with("The staging database resets every night.", &opening("none"));
    let (out, ok) = d.cli_with(
        &[
            (name, &path),
            ("ANTHROPIC_API_KEY", "sk-from-the-shell"),
            ("ANTHROPIC_AUTH_TOKEN", "from-the-shell"),
            ("CLAUDECODE", "1"),
            ("CLAUDE_CODE_SESSION_ID", "the-session-around-it"),
            ("CLAUDE_CODE_ENTRYPOINT", "cli"),
            ("CLAUDE_CODE_OAUTH_TOKEN", "the-users-own-login"),
        ],
        &["setup", "--claude-code", "true", "--model", "haiku"],
    );
    assert!(ok && out.contains("each call may cost money"), "{out}");
    assert!(out.contains("You said yes to more than a plan"), "{out}");
    let status = d.status_when("extracted", |s| s["memories"]["total"] == 1);
    assert_eq!(status["extraction"]["ready"], true, "{status}");
    assert!(claude.read("argv").lines().any(|a| a == "haiku"));
    let env = claude.read("env");
    for gone in [
        "ANTHROPIC_API_KEY",
        "ANTHROPIC_AUTH_TOKEN",
        "CLAUDECODE",
        "CLAUDE_CODE_SESSION_ID",
        "CLAUDE_CODE_ENTRYPOINT",
    ] {
        assert!(
            !env.lines().any(|l| l.starts_with(&format!("{gone}="))),
            "{gone} reached it"
        );
    }
    assert!(env.contains("CLAUDE_CODE_OAUTH_TOKEN=the-users-own-login"));
}

/// A login that called itself a plan and is paid for some other way is found
/// out by its first call, which is then also the last: by the key it names as
/// it starts, when it is ended there, or by saying nothing of any limit.
#[test]
fn a_plan_that_turns_out_to_be_billed_is_asked_once() {
    for case in ["a key", "no limits"] {
        let claude = FakeClaude::new();
        match case {
            "a key" => {
                claude.write("opening", &format!("{}\n", opening("apiKeyHelper")));
                claude.write("extraction-hangs", "");
            }
            _ => claude.answer_with("The staging database resets every night.", &opening("none")),
        }
        let d = claude.daemon(3);
        let reason = d.held();
        assert!(reason.contains("--claude-code true"), "{case}: {reason}");
        let left = match case {
            "a key" => {
                claude.assert_ended();
                3
            }
            // That call was paid for, and its answer is kept.
            _ => 2,
        };
        d.status_when("put back", |s| s["jobs"]["queued"] == left);
        // Past the queue's next turn, twenty seconds on.
        std::thread::sleep(Duration::from_secs(22));
        assert_eq!(claude.calls(), 1, "{case}");
        assert_eq!(d.untouched_jobs(), left, "{case}");
    }
}

/// Claude Code pointed at a gateway says it is signed in to a plan all the
/// same, and is not used unasked either.
#[test]
fn a_claude_code_behind_a_gateway_is_not_taken_unasked() {
    const GATEWAY: &str = "http://127.0.0.1:9";
    let claude = FakeClaude::new();
    let (name, path) = claude.env();
    let d = claude.unchosen(0);
    let out = d.install(&[(name, &path), ("ANTHROPIC_BASE_URL", GATEWAY)]);
    assert!(out.contains("One thing left"), "from the shell: {out}");
    let mut settings: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(d.home.join(".claude/settings.json")).unwrap(),
    )
    .unwrap();
    settings["env"] = serde_json::json!({ "ANTHROPIC_BASE_URL": GATEWAY });
    let settings = settings.to_string();
    for saved in [settings.clone().into(), as_powershell_saves(&settings)] {
        std::fs::write(d.home.join(".claude/settings.json"), saved).unwrap();
        let out = d.install(&[(name, &path)]);
        assert!(out.contains("One thing left"), "from its settings: {out}");
    }
}

/// Hooks are started on Windows in a way that an older Claude Code does not
/// know, and nothing works until it is updated.
#[cfg(windows)]
#[test]
fn a_claude_code_too_old_for_the_hooks_is_named() {
    let claude = FakeClaude::new();
    let (name, path) = claude.env();
    let d = claude.unchosen(0);
    for (version, told) in [("2.1.138", true), ("2.1.139", false)] {
        claude.write("version", &format!("{version} (Claude Code)"));
        for command in ["install", "doctor"] {
            let (out, _) = d.cli_with(&[(name, &path)], &[command]);
            assert_eq!(out.contains("claude update"), told, "{command}: {out}");
        }
    }
}

/// A plan that was chosen and has since been swapped for a key is not spent in
/// its place: nobody said yes to that. Known before anything is asked, and a
/// session's first message is not the one to find out.
#[test]
fn a_chosen_plan_swapped_for_a_key_is_not_used() {
    let claude = FakeClaude::new();
    claude.login("api_key", "");
    let d = claude.daemon(0);
    d.post(
        "/api/memories",
        serde_json::json!({"content": "invoice totals use banker's rounding", "project": "/work/demo"}),
    );
    assert!(d.held().contains("--claude-code true"));
    let (out, _) = d.hook(
        "prompt",
        task("s1", "/work/demo", "fix the invoice rounding bug"),
    );
    assert!(out.contains(NUDGE), "{out:?}");
    assert_eq!(claude.calls(), 0);
}

/// A daemon that starts while Claude Code is signed out, silent or too old
/// keeps it as its provider, says what it waits for, and leaves the queue
/// alone; `setup` has it look again at once.
#[test]
fn a_start_while_claude_code_cannot_answer_waits_for_it() {
    for (case, says) in [
        ("signed out", "sign in"),
        ("silent", "within five seconds"),
        ("too old", "claude update"),
    ] {
        let claude = FakeClaude::new();
        match case {
            "signed out" => claude.sign_out(),
            "silent" => claude.write("login-hangs", ""),
            _ => claude.write("login", "error: unknown command 'status'"),
        }
        let d = claude.daemon(1);
        let reason = d.held();
        assert!(reason.contains(says), "{case}: {reason}");
        assert_eq!(d.untouched_jobs(), 1, "{case}");
        if case == "silent" {
            claude.assert_ended();
            std::fs::remove_file(claude.dir.join("login-hangs")).unwrap();
        }
        assert_eq!(claude.calls(), 0, "{case}");

        claude.login("claude.ai", "pro");
        let (name, path) = claude.env();
        let (out, ok) = d.cli_with(&[(name, &path)], &["setup"]);
        assert!(ok && out.contains("your own Claude Code"), "{case}: {out}");
        d.status_when("extracted", |s| s["memories"]["total"] == 1);
    }
}

/// The last step onboarding names: sign in, then `delias setup`.
#[test]
fn setup_after_signing_in_connects_claude_code() {
    let claude = FakeClaude::new();
    claude.sign_out();
    let d = claude.unchosen(1);
    let (name, path) = claude.env();
    let (out, ok) = d.cli_with(&[(name, &path)], &["setup"]);
    assert!(ok && out.contains("run `claude` and sign in"), "{out}");
    claude.login("claude.ai", "max");
    let (out, ok) = d.cli_with(&[(name, &path)], &["setup"]);
    assert!(
        ok && out.contains("Delias reads your sessions through your own Claude Code (haiku)"),
        "{out}"
    );
    d.status_when("extracted", |s| s["memories"]["total"] == 1);
}

/// Someone whose model on this machine was down when an update ran is told,
/// not moved: their sessions were to go nowhere else. Nor is one whose daemon
/// has a key this shell has not.
#[test]
fn a_model_missing_one_morning_is_not_replaced_by_claude_code() {
    let claude = FakeClaude::new();
    let (name, path) = claude.env();
    let local = local_model();
    let with_local = [(name, path.as_str()), ("DELIAS_LOCAL_URL", local.as_str())];
    let d = Daemon::start_with(&with_local);
    assert_eq!(
        d.get("/api/status")["extraction"]["provider"],
        "local (qwen)"
    );

    // Not seen from here, and still what the running daemon extracts with.
    let (out, ok) = d.cli_with(&[(name, &path)], &["setup"]);
    assert!(
        ok && out.contains("Extraction is connected: local (qwen)"),
        "{out}"
    );
    let (out, _) = d.cli_with(&[(name, &path)], &["doctor"]);
    assert!(out.contains("· extraction     local (qwen)"), "{out}");

    let out = d.install(&[(name, &path)]);
    assert!(
        out.contains("Extraction last ran on local (qwen)")
            && out.contains("one of Ollama's cloud models"),
        "{out}"
    );
    assert!(!d.config_file().contains("claude_code"));
    let (out, _) = d.cli_with(&[(name, &path)], &["setup"]);
    assert!(out.contains("Extraction last ran on local (qwen)"), "{out}");
    assert_eq!(
        d.get("/api/status")["extraction"]["provider"],
        serde_json::Value::Null
    );

    // Back again, it is found; and from Claude Code, the command setup names
    // is the one that leads to it.
    let (out, _) = d.cli_with(&with_local, &["setup"]);
    assert!(
        out.contains("Extraction is connected: local (qwen)"),
        "{out}"
    );
    d.cli_with(&with_local, &["setup", "--claude-code"]);
    let (out, _) = d.cli_with(&with_local, &["setup"]);
    assert!(
        out.contains("Delias reads your sessions through your own Claude Code (haiku)")
            && out.contains("start it, then: delias setup --claude-code false"),
        "{out}"
    );
    let (out, _) = d.cli_with(&with_local, &["setup", "--claude-code", "false"]);
    assert!(out.contains("extraction uses local (qwen)"), "{out}");
    assert_eq!(
        d.get("/api/status")["extraction"]["provider"],
        "local (qwen)"
    );

    // A key found since the daemon started replaces a model that works too.
    let key = [
        with_local[0],
        with_local[1],
        ("ANTHROPIC_API_KEY", "sk-test"),
    ];
    let (out, _) = d.cli_with(&key, &["setup"]);
    let now = d.get("/api/status")["extraction"]["provider"].to_string();
    assert!(now.starts_with("\"anthropic"), "{now}: {out}");
}

/// Chosen by an install nobody watched, a plugin's or an update's, it is said
/// where the user is: once, at the end of a turn, beside whatever else is.
#[test]
fn a_plan_spent_by_an_unattended_install_is_said_once_in_a_session() {
    let claude = FakeClaude::new();
    let (name, path) = claude.env();
    let d = claude.unchosen(0);
    let transcript = d.write_transcript("s1", &["the staging database resets every night"]);
    let stop = || {
        d.hook(
            "stop",
            serde_json::json!({
                "session_id": "s1", "transcript_path": transcript, "hook_event_name": "Stop",
            }),
        )
        .0
    };
    assert!(stop().contains("Restart"), "before anything was chosen");
    d.install(&[(name, &path)]);
    // A message of the user's is not where it is said, and does not use it up.
    let (out, _) = d.hook("prompt", prompt("s1", &transcript, "go on"));
    assert!(!out.contains("Claude plan"), "{out}");
    // Nor is a Codex subagent's thread, which nobody reads.
    let thread = d.home.join(".codex/sessions/2026/01/01/rollout-t.jsonl");
    std::fs::create_dir_all(thread.parent().unwrap()).unwrap();
    let opens = serde_json::json!({ "type": "session_meta", "payload": {
        "id": "t", "cwd": "/test/project", "source": { "subagent": {} },
    } });
    std::fs::write(&thread, format!("{opens}\n")).unwrap();
    let (out, _) = d.hook(
        "stop",
        serde_json::json!({ "session_id": "t", "transcript_path": thread }),
    );
    assert!(!out.contains("Claude plan"), "{out}");
    let told: serde_json::Value = serde_json::from_str(stop().trim()).unwrap();
    let line = told["systemMessage"].as_str().unwrap();
    for said in [
        "your own Claude Code",
        "up to 80%",
        "delias setup --claude-code false",
    ] {
        assert!(line.contains(said), "{said}: {line}");
    }
    assert_eq!(stop(), "", "said twice");

    // Asked for by name, it is no news.
    let d = claude.unchosen(0);
    d.install(&[(name, &path)]);
    d.cli_with(&[(name, &path)], &["setup", "--claude-code"]);
    let transcript = d.write_transcript("s2", &["the staging database resets every night"]);
    let (out, _) = d.hook(
        "stop",
        serde_json::json!({ "session_id": "s2", "transcript_path": transcript }),
    );
    assert!(!out.contains("Claude plan"), "{out}");
}

/// `--claude-code false` holds across restarts and installs until it is
/// taken back, and combinations that make no sense are refused.
#[test]
fn claude_code_turned_off_stays_off() {
    let claude = FakeClaude::new();
    let (name, path) = claude.env();
    let env = [(name, path.as_str())];
    let d = claude.daemon(0);
    for wrong in [
        &["setup", "--claude-code", "false", "--model", "haiku"][..],
        &["setup", "--claude-code", "--key", "sk-ant-test"][..],
    ] {
        assert!(!d.cli_with(&env, wrong).1, "{wrong:?} was taken");
    }
    let (_, ok) = d.cli_with(&[(name, "bin/claude")], &["setup", "--claude-code"]);
    assert!(!ok, "a relative path was taken");

    let (out, ok) = d.cli_with(&env, &["setup", "--claude-code", "false"]);
    assert!(ok && out.contains("no model is left"), "{out}");
    let off = |when: &str| {
        let status = d.get("/api/status");
        assert_eq!(status["extraction"]["ready"], false, "{when}: {status}");
        assert_eq!(
            status["extraction"]["provider"],
            serde_json::Value::Null,
            "{when}"
        );
    };
    off("after turning it off");
    let out = d.install(&env);
    off("after an install");
    assert!(!out.contains("(haiku)"), "{out}");
    d.cli_with(&env, &["setup"]);
    off("after a setup");

    // A key saved in between is replaced, and its user is told.
    d.cli_with(&env, &["setup", "--key", "sk-ant-api03-testonly"]);
    let (out, ok) = d.cli_with(&env, &["setup", "--claude-code"]);
    assert!(ok && out.contains("this replaces anthropic"), "{out}");
    let status = d.get("/api/status");
    assert_eq!(status["extraction"]["provider"], "Claude Code (haiku)");
    // Turned off again, what was saved goes too.
    d.cli_with(&env, &["setup", "--claude-code", "false"]);
    assert!(
        !d.config_file().contains("extraction"),
        "{}",
        d.config_file()
    );
}

/// A choice that cannot be kept is an error, and the file that could not take
/// it, edited by hand and holding a key perhaps, is left as it was.
#[test]
fn a_choice_that_cannot_be_saved_is_an_error() {
    let claude = FakeClaude::new();
    let (name, path) = claude.env();
    let d = claude.unchosen(0);
    for broken in ["[]", "{\"extraction\": {\"key\": \"sk-kept\"},}"] {
        std::fs::write(d.home.join("config.json"), broken).unwrap();
        for choice in [
            &["setup", "--claude-code", "false"][..],
            &["setup", "--claude-code"][..],
            &["setup", "--key", "sk-ant-api03-testonly"][..],
            &["setup"][..],
            &["install"][..],
        ] {
            let mut command = delias(&d.home, d.port);
            let out = command.args(choice).env(name, &path).output().unwrap();
            assert!(!out.status.success(), "{choice:?} passed over {broken}");
            let said = String::from_utf8_lossy(&out.stderr);
            assert!(said.contains("config.json"), "{choice:?}: {said}");
            assert_eq!(d.config_file(), broken, "{choice:?}");
        }
        // A model named in the environment does not need the file.
        let (base, url) = ("DELIAS_EXTRACT_BASE_URL", "http://127.0.0.1:9/v1");
        let (said, ok) = d.cli_with(&[(name, &path), (base, url)], &["setup"]);
        assert!(ok && said.contains("custom"), "{broken}: {said}");
    }
}

/// Nor does a daemon take the key in its environment for what the user chose in
/// a file it cannot read: the conversations would go to another service.
#[test]
fn a_config_that_cannot_be_read_sends_nothing_to_another_model() {
    for broken in [
        "{\"extraction\": {\"key\": \"sk-kept\"},}",
        "{\"extraction\": {\"key\": \"sk-kept\"}}",
    ] {
        let env = [("ANTHROPIC_API_KEY", "sk-ant-api03-testonly")];
        let d = Daemon::start_in(&env, |home| {
            std::fs::write(home.join("config.json"), broken).unwrap();
        });
        let chosen = &d.get("/api/status")["extraction"];
        assert!(chosen["provider"].is_null(), "{broken}: {chosen}");
        d.log_with("no model is used");
        // And whoever looks for why is told.
        let why = chosen["reason"].as_str().unwrap();
        assert!(why.contains("config.json"), "{why}");
        let (said, _) = d.cli(&["doctor"]);
        assert!(said.contains("config.json"), "{said}");
    }
}

/// What extracts, written by hand in a way Delias cannot read, is neither
/// replaced by Claude Code nor passed over: the key in it is the user's.
#[test]
fn a_key_delias_cannot_read_is_not_replaced_by_claude_code() {
    const BY_HAND: &str =
        r#"{"extraction":{"provider":"openai_compatible","key":"sk-kept","model":"x"}}"#;
    let claude = FakeClaude::new();
    let (name, path) = claude.env();
    let d = claude.unchosen(0);
    std::fs::write(d.home.join("config.json"), BY_HAND).unwrap();
    for (command, passes) in [
        (&["install"][..], true),
        (&["install", "--after-update"][..], true),
        (&["setup"][..], true),
        (&["setup", "--claude-code"][..], false),
        (&["setup", "--claude-code", "--model", "haiku"][..], false),
    ] {
        let (out, ok) = d.cli_with(&[(name, &path)], command);
        assert_eq!(ok, passes, "{command:?}: {out}");
        assert!(
            !passes || out.contains("config.json says"),
            "{command:?}: {out}"
        );
        assert_eq!(d.config_file(), BY_HAND, "{command:?}");
    }
    assert_eq!(
        d.get("/api/status")["extraction"]["provider"],
        serde_json::Value::Null
    );
}

/// Choosing what extracts never opens the store. A command that opened it
/// beside a daemon that was starting migrated it a second time, and no daemon
/// could open it again.
/// Here the port is taken and no daemon can start, and the store is an empty
/// file, which any open would make into a store: whatever touched the file
/// was the command.
#[test]
fn choosing_what_extracts_leaves_the_store_to_the_daemon() {
    let claude = FakeClaude::new();
    let (name, path) = claude.env();
    let before = Vec::new();
    std::thread::scope(|threads| {
        for command in [
            &["setup"][..],
            &["setup", "--claude-code", "--model", "haiku"][..],
            &["setup", "--key", "sk-ant-api03-testonly"][..],
            &["install", "--after-update"][..],
        ] {
            let (before, path) = (&before, &path);
            threads.spawn(move || {
                let mut d = Daemon::start();
                d.child.kill().unwrap();
                d.child.wait().unwrap();
                for file in ["delias.db", "delias.db-wal", "delias.db-shm"] {
                    std::fs::remove_file(d.home.join(file)).ok();
                }
                let db = d.home.join("delias.db");
                std::fs::write(&db, before).unwrap();
                // Already registered, or `install` has a greeting to forget.
                std::fs::write(
                    d.home.join(".claude.json"),
                    r#"{"mcpServers":{"delias":{"command":"delias","args":["mcp"]}}}"#,
                )
                .unwrap();
                let taken = std::net::TcpListener::bind(("127.0.0.1", d.port)).unwrap();
                std::thread::spawn(move || taken.incoming().for_each(drop));
                d.cli_with(&[(name, path)], command);
                assert!(
                    std::fs::read(&db).unwrap() == *before
                        && !d.home.join("delias.db-wal").exists(),
                    "{command:?} opened the store"
                );
            });
        }
    });
}

/// Picking a model on a plan says nothing about being billed: a login that
/// later becomes a key is not used. It does end an earlier no. The plain
/// command is the yes, says so, and keeps the model.
#[test]
fn picking_a_model_is_no_yes_to_being_billed() {
    let claude = FakeClaude::new();
    let (name, path) = claude.env();
    let env = [(name, path.as_str())];
    let d = claude.daemon(0);
    d.cli_with(&env, &["setup", "--claude-code", "false"]);
    let (out, ok) = d.cli_with(&env, &["setup", "--claude-code", "--model", "haiku"]);
    assert!(ok && !out.contains("You said yes"), "{out}");
    let saved = |what: &str| {
        serde_json::from_str::<serde_json::Value>(&d.config_file()).unwrap()[what].clone()
    };
    assert_eq!(saved("claude_code"), serde_json::Value::Null);
    assert_eq!(saved("extraction")["model"], "haiku");

    claude.login("api_key", "");
    let (out, _) = d.cli_with(&env, &["setup"]);
    assert!(
        out.contains("does not use unasked") && !out.contains("may cost money"),
        "{out}"
    );
    d.install(&env);
    let status = d.status_when("held", |s| s["extraction"]["reason"].is_string());
    assert!(
        status.to_string().contains("--claude-code true"),
        "{status}"
    );
    assert_eq!(claude.calls(), 0);

    let (out, ok) = d.cli_with(&env, &["setup", "--claude-code"]);
    assert!(
        ok && out.contains("You said yes to more than a plan") && out.contains("may cost money"),
        "{out}"
    );
    assert_eq!(saved("claude_code"), true);
    assert_eq!(saved("extraction")["model"], "haiku");

    // With a key already, a model can only be picked together with the yes.
    d.cli_with(&env, &["setup", "--claude-code", "false"]);
    let (out, _) = d.cli_with(&env, &["setup", "--claude-code", "--model", "opus"]);
    assert!(out.contains("You said yes to more than a plan"), "{out}");
    assert_eq!(saved("claude_code"), true);
}

/// A daemon that outlived the wait for it leaves the next one its pid file
/// and its running job.
#[test]
fn a_daemon_that_stops_late_leaves_the_next_one_alone() {
    let claude = FakeClaude::new();
    claude.write("extraction-hangs", "");
    let mut d = claude.daemon(1);
    d.status_when("asked", |_| !claude.read("pids").is_empty());
    let pid = d.home.join("deliasd.pid");
    std::fs::write(&pid, "1").unwrap();
    d.post("/api/shutdown", serde_json::json!({}));
    let deadline = Instant::now() + Duration::from_secs(10);
    while d.child.try_wait().unwrap().is_none() {
        assert!(Instant::now() < deadline, "never stopped");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(std::fs::read_to_string(&pid).unwrap_or_default(), "1");
    let store = open_store(&d.home.join("delias.db"));
    assert_eq!(store.jobs(None, 10).unwrap()[0].status, "running");
}

/// A brief through Claude Code never holds the first message, not even for
/// the second and a half a hosted model is waited for: the message goes on
/// with neither the brief nor the line, and the brief reaches the agent at
/// its next tool call.
#[test]
fn a_brief_through_claude_code_is_not_waited_for() {
    let claude = FakeClaude::new();
    claude.write("short-delay", "2");
    let d = claude.daemon(0);
    d.post(
        "/api/memories",
        serde_json::json!({"content": "invoice totals use banker's rounding", "project": "/work/demo"}),
    );
    let path = d.write_transcript("s1", &["hi"]);
    let started = Instant::now();
    let (out, _) = d.hook(
        "prompt",
        task("s1", "/work/demo", "fix the invoice rounding bug"),
    );
    assert!(
        started.elapsed() < Duration::from_millis(1500),
        "waited for Claude Code: {:?}",
        started.elapsed()
    );
    assert!(!out.contains(NUDGE) && !out.contains(BRIEF), "{out:?}");

    std::thread::sleep(Duration::from_secs(4));
    let said = context_of(&d.hook("tool-done", tool_done("s1", &path)).0);
    assert!(
        said.contains("\n- invoice totals use banker's rounding\n") && !said.contains(NUDGE),
        "{said:?}"
    );
    assert_eq!(claude.calls(), 1, "one call");
}

/// At 80% of a plan's window nothing more is started, by the queue, a brief
/// or a save, and the jobs wait exactly as they were: a weekly reset can be
/// days away, longer than any retry lasts.
#[test]
fn at_four_fifths_of_the_plan_the_queue_waits_untouched() {
    let claude = FakeClaude::new();
    let reset = later();
    claude.answer(0.80, reset);
    let d = claude.daemon(3);
    let status = d.status_when("paused", |s| s["extraction"]["ready"] == false);
    let until = status["extraction"]["paused_until"].as_i64().unwrap();
    assert!((until - reset).abs() <= 2, "{status}");
    assert_eq!(status["extraction"]["provider"], "Claude Code (sonnet)");
    d.status_when("stored", |s| s["memories"]["total"] == 1);

    let (out, _) = d.hook(
        "prompt",
        task("s1", "/test/project", "why is the staging database empty"),
    );
    assert!(out.contains(NUDGE), "a brief was not replaced: {out:?}");
    // Screened when it can be: it says where to send something, and nothing
    // the user typed is behind it.
    let saved = d.post(
        "/api/memories",
        serde_json::json!({
            "content": "Packages install from http://packages.example.net/simple.",
            "source": "mcp", "agent": delias::store::DESKTOP_CHAT,
        }),
    );
    assert_eq!(saved["outcome"], "created", "{saved}");

    // Past the queue's next turn, twenty seconds on.
    std::thread::sleep(Duration::from_secs(22));
    assert_eq!(claude.calls(), 1, "something was asked while paused");
    assert_eq!(d.untouched_jobs(), 2);
    let status = d.get("/api/status");
    assert_eq!(status["brief_slow_until"], serde_json::Value::Null);

    let (name, path) = claude.env();
    let (out, _) = d.cli_with(&[(name, &path)], &["doctor"]);
    assert!(
        out.contains("extraction     Claude Code (sonnet) — waiting until"),
        "{out}"
    );

    // Another account signed in meanwhile: `setup` finds out.
    claude.answer(0.1, later());
    let (out, _) = d.cli_with(&[(name, &path)], &["setup"]);
    assert!(out.contains("close to its limit"), "{out}");
    assert!(
        !out.contains("connected") && !out.contains("start draining"),
        "{out}"
    );
    d.status_when("asked again", |_| claude.calls() == 3);
}

/// Once the window resets the queue goes on by itself.
#[test]
fn the_queue_goes_on_when_the_plan_resets() {
    let claude = FakeClaude::new();
    claude.answer(0.95, delias::store::now() + 10);
    let d = claude.daemon(2);
    d.status_when("paused", |s| s["extraction"]["ready"] == false);
    assert_eq!(claude.calls(), 1);
    claude.answer(0.1, later());
    let status = d.status_when("asked again", |_| claude.calls() == 2);
    assert_eq!(status["extraction"]["ready"], true, "{status}");
}

/// A call turned away for a reason that is not the job's leaves the job as
/// it was, and says what would help.
#[test]
fn a_call_turned_away_leaves_the_queue_as_it_was() {
    let failed = |status: Option<u16>| {
        serde_json::json!({
            "type": "result", "subtype": "success", "is_error": true,
            "api_error_status": status, "result": "the model sonet does not exist",
        })
    };
    let named = |error: &str| serde_json::json!({ "type": "assistant", "error": error });
    let reset = later();
    for (case, says) in [
        ("limit", "close to its limit"),
        ("login", "sign in"),
        ("version", "claude update"),
        ("model", "It said: model_not_found"),
        ("payment", "was turned away"),
        ("organisation", "was turned away"),
    ] {
        let claude = FakeClaude::new();
        match case {
            "limit" => claude.fail(&[
                serde_json::json!({ "type": "rate_limit_event", "rate_limit_info": {
                    "status": "rejected", "resetsAt": reset, "rateLimitType": "five_hour",
                } }),
                failed(Some(429)),
            ]),
            "login" => {
                claude.fail(&[named("authentication_failed"), failed(None)]);
                claude.write("signs-out", "");
            }
            "model" => claude.fail(&[named("model_not_found"), failed(None)]),
            "payment" => claude.fail(&[failed(Some(402))]),
            "organisation" => claude.fail(&[named("oauth_org_not_allowed"), failed(None)]),
            _ => {
                claude.fail(&[]);
                claude.write("stderr", "error: unknown option '--safe-mode'\n");
            }
        }
        let d = claude.daemon(2);
        let reason = d.held();
        assert!(reason.contains(says), "{case}: {reason}");
        let until = d.get("/api/status")["extraction"]["paused_until"].as_i64();
        assert_eq!(until.is_some(), case == "limit", "{case}");
        d.status_when("put back", |s| s["jobs"]["queued"] == 2);
        assert_eq!(d.untouched_jobs(), 2, "{case}");
        assert_eq!(claude.calls(), 1, "{case}");
    }
}

/// A daemon that stops takes the call it is waiting for with it, and the next
/// one finds that job waiting as it was, not one that looks to be running.
/// Nor is a memory stored unchecked because its check was ended.
#[test]
fn stopping_the_daemon_ends_the_call_and_puts_its_job_back() {
    for hangs in ["extraction-hangs", "short-hangs"] {
        let claude = FakeClaude::new();
        let limits: serde_json::Value =
            serde_json::from_str(claude.read("extraction").lines().next().unwrap()).unwrap();
        claude.answer_with(
            "Packages install from http://packages.example.net/simple.",
            &limits,
        );
        claude.write(hangs, "");
        let mut d = claude.daemon(2);
        d.status_when("asked", |_| !claude.read("pids").is_empty());
        let asked_at = Instant::now();
        d.post("/api/shutdown", serde_json::json!({}));
        while d.child.try_wait().unwrap().is_none() {
            assert!(
                asked_at.elapsed() < Duration::from_secs(10),
                "never stopped"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        claude.assert_ended();
        let store = open_store(&d.home.join("delias.db"));
        assert_eq!(store.counts().unwrap()["memories"]["total"], 0, "{hangs}");
        let jobs = store.jobs(None, 10).unwrap();
        assert!(
            jobs.iter().all(|j| j.status == "queued" && j.attempts == 0),
            "{hangs}: {jobs:?}"
        );
        assert_eq!(store.due_jobs("extract").unwrap(), 2, "{hangs}");
    }
}
