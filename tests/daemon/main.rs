//! End-to-end tests against the real binary.
//!
//! These spawn `delias daemon run` as a subprocess and talk to it over HTTP,
//! exactly as the CLI, the hooks and the MCP shim do. That is the layer unit
//! tests cannot reach: the bug where `list` reported an empty store against a
//! full database lived precisely in the seam between two processes.

mod api;
mod archive;
mod brief;
mod claude_code;
mod hooks;
mod mcp;
mod modes;
mod places;
mod scopes;
mod setup;
mod store_file;

use common::scratch;
use std::path::PathBuf;
use std::process::{Child, Command};
use std::time::{Duration, Instant};

#[path = "../common/mod.rs"]
mod common;

/// One key for every store these tests make, in a file under the target
/// directory rather than `$TMPDIR`, which a run leaves empty: the e2e tests
/// never reach the login Keychain. Every spawned process is given it.
fn key_file() -> PathBuf {
    std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("e2e.key")
}

/// A store the daemon under test also opens, with the same key.
fn open_store(db: &std::path::Path) -> delias::store::Store {
    // One at a time: the first makes the key file, and its name while being
    // written is the process's, which every test here shares.
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    delias::store::Store::open_keyed(db, &delias::encrypt::Place::File(key_file())).unwrap()
}

struct Daemon {
    child: Child,
    port: u16,
    home: PathBuf,
    agent: ureq::Agent,
}

impl Daemon {
    fn start() -> Self {
        Self::start_with(&[])
    }

    /// The daemon creates its own store, as on a first install.
    fn start_with(extra: &[(&str, &str)]) -> Self {
        Self::start_in(extra, |_| {})
    }

    /// `start_with`, on a store `seed` fills before the daemon opens it.
    fn start_seeded(extra: &[(&str, &str)], seed: impl FnOnce(&mut delias::store::Store)) -> Self {
        Self::start_in(extra, |home| seed(&mut open_store(&home.join("delias.db"))))
    }

    /// On a copy of a store file that nothing but the daemon opens.
    fn start_on_copy(db: &std::path::Path) -> Self {
        Self::start_in(&[], |home| {
            std::fs::copy(db, home.join("delias.db")).unwrap();
        })
    }

    /// `prepare` gets the empty home before the daemon starts in it.
    fn start_in(extra: &[(&str, &str)], prepare: impl FnOnce(&std::path::Path)) -> Self {
        let port = free_port();
        let home = scratch("delias-it");
        prepare(&home);

        let child = Command::new(env!("CARGO_BIN_EXE_delias"))
            .args(["daemon", "run"])
            .env("DELIAS_HOME", &home)
            .env("DELIAS_KEY_FILE", key_file())
            .env("DELIAS_CLAUDE", "")
            // Never download the local embedding model: 471 MB, and online.
            .env("DELIAS_MODEL_URL", "")
            .env("DELIAS_PORT", port.to_string())
            // Point capture at an empty tree so the test never reads the
            // developer's own transcripts.
            .env("HOME", &home)
            .env_remove("CODEX_HOME")
            .env_remove("CLAUDE_CONFIG_DIR")
            .env_remove("CLAUDE_CODE_SESSION_ID")
            .env_remove("DELIAS_MODE")
            .env_remove("ANTHROPIC_BASE_URL")
            // Deterministic regardless of whose machine runs the suite: tests
            // must never spend a real key, and the keyless path is the one
            // most users are on anyway.
            .env_remove("ANTHROPIC_API_KEY")
            .env_remove("OPENAI_API_KEY")
            .env_remove("GEMINI_API_KEY")
            .env_remove("GOOGLE_API_KEY")
            .env_remove("DELIAS_EXTRACT_BASE_URL")
            .env_remove("NOESIS_EXTRACT_BASE_URL")
            // The brief follows the store's switch, not a developer's shell.
            .env_remove("DELIAS_BRIEF")
            .env_remove("NOESIS_BRIEF")
            // Probe no local runtimes: otherwise the suite passes or fails
            // depending on whether the developer happens to have Ollama up.
            .env("DELIAS_LOCAL_URL", "")
            // Nor GitHub, for a new version.
            .env("DELIAS_UPDATE_URL", "")
            .envs(extra.iter().copied())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("failed to spawn the daemon binary");

        let d = Self {
            child,
            port,
            home,
            agent: ureq::Agent::new_with_defaults(),
        };
        d.await_health();
        d
    }

    fn await_health(&self) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            if self.try_get("/api/health").is_some() {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        panic!("daemon never became healthy on port {}", self.port);
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    fn try_get(&self, path: &str) -> Option<serde_json::Value> {
        self.agent
            .get(self.url(path))
            .call()
            .ok()?
            .body_mut()
            .read_json()
            .ok()
    }

    fn get(&self, path: &str) -> serde_json::Value {
        self.agent
            .get(self.url(path))
            .call()
            .unwrap_or_else(|e| panic!("GET {path}: {e}"))
            .body_mut()
            .read_json()
            .expect("response was not JSON")
    }

    fn delete(&self, path: &str) -> serde_json::Value {
        self.agent
            .delete(self.url(path))
            .call()
            .unwrap_or_else(|e| panic!("DELETE {path}: {e}"))
            .body_mut()
            .read_json()
            .expect("response was not JSON")
    }

    fn post(&self, path: &str, body: serde_json::Value) -> serde_json::Value {
        self.agent
            .post(self.url(path))
            .send_json(body)
            .unwrap_or_else(|e| panic!("POST {path}: {e}"))
            .body_mut()
            .read_json()
            .expect("response was not JSON")
    }

    /// Write a transcript where the daemon's watcher will find it.
    fn write_transcript(&self, session: &str, messages: &[&str]) -> PathBuf {
        let dir = self.home.join(".claude/projects/-test-project");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("{session}.jsonl"));
        let body: String = messages
            .iter()
            .enumerate()
            .map(|(i, m)| {
                serde_json::json!({
                    "type": "user",
                    // Unique across sessions, as Claude Code's are: a
                    // transcript opening with another's ids and older times
                    // is a fork, and read from where it parts.
                    "uuid": format!("{session}-u{i}"),
                    "sessionId": session,
                    "cwd": "/test/project",
                    "timestamp": "2026-01-01T00:00:00.000Z",
                    "message": { "role": "user", "content": m },
                })
                .to_string()
                    + "\n"
            })
            .collect();
        std::fs::write(&path, body).unwrap();
        path
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        // Ask whoever holds this port to stop before killing our own child:
        // commands like `setup` restart the daemon, so the process listening
        // at the end of a test is often not the one we spawned. Without this
        // the suite leaks a daemon per test.
        self.agent
            .post(self.url("/api/shutdown"))
            .send_json(serde_json::json!({}))
            .ok();
        self.child.kill().ok();
        self.child.wait().ok();
    }
}

fn free_port() -> u16 {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    l.local_addr().unwrap().port()
}

impl Daemon {
    /// Run a hook exactly as Claude Code would: a separate process, JSON on
    /// stdin, and whatever it prints becomes the agent's context.
    fn hook(&self, event: &str, input: serde_json::Value) -> (String, bool) {
        self.hook_with(event, input, &[])
    }

    /// `hook`, with these variables in the agent's environment.
    fn hook_with(
        &self,
        event: &str,
        input: serde_json::Value,
        envs: &[(&str, &str)],
    ) -> (String, bool) {
        use std::io::Write;
        let mut child = Command::new(env!("CARGO_BIN_EXE_delias"))
            .args(["hook", event])
            .env("DELIAS_HOME", &self.home)
            .env("DELIAS_KEY_FILE", key_file())
            .env("DELIAS_CLAUDE", "")
            .env("DELIAS_MODEL_URL", "")
            .env("DELIAS_PORT", self.port.to_string())
            .env("HOME", &self.home)
            .env_remove("CODEX_HOME")
            .env_remove("CLAUDE_CONFIG_DIR")
            .env_remove("CLAUDE_CODE_SESSION_ID")
            .env_remove("DELIAS_MODE")
            .envs(envs.iter().copied())
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.to_string().as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        (
            String::from_utf8_lossy(&out.stdout).to_string(),
            out.status.success(),
        )
    }
}

impl Daemon {
    /// Run a CLI subcommand against this daemon's home, with no ambient keys.
    fn cli(&self, args: &[&str]) -> (String, bool) {
        self.cli_with(&[], args)
    }

    /// `cli`, with `extra` in its environment and in that of a daemon it
    /// starts.
    fn cli_with(&self, extra: &[(&str, &str)], args: &[&str]) -> (String, bool) {
        let out = Command::new(env!("CARGO_BIN_EXE_delias"))
            .args(args)
            .env("DELIAS_HOME", &self.home)
            .env("DELIAS_KEY_FILE", key_file())
            .env("DELIAS_CLAUDE", "")
            // Nor is the developer's own Claude Code told of this binary.
            .env("PATH", "/usr/bin:/bin")
            .env("DELIAS_MODEL_URL", "")
            .env("DELIAS_PORT", self.port.to_string())
            .env("HOME", &self.home)
            .env_remove("CODEX_HOME")
            .env_remove("CLAUDE_CONFIG_DIR")
            .env_remove("CLAUDE_CODE_SESSION_ID")
            .env_remove("CLAUDECODE")
            .env_remove("DELIAS_MODE")
            .env_remove("ANTHROPIC_API_KEY")
            .env_remove("OPENAI_API_KEY")
            .env_remove("GEMINI_API_KEY")
            .env_remove("GOOGLE_API_KEY")
            .env("DELIAS_LOCAL_URL", "")
            // Nor GitHub, for a new version.
            .env("DELIAS_UPDATE_URL", "")
            .envs(extra.iter().copied())
            .output()
            .unwrap();
        (
            String::from_utf8_lossy(&out.stdout).to_string(),
            out.status.success(),
        )
    }
}

/// A stand-in for GitHub: answers every request with `body`, for as long as
/// the test runs.
fn serve(body: &'static str) -> String {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut stream = stream;
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf);
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    url
}

/// `delias update` with the release and the installer it would fetch
/// pointed at stand-ins.
fn update(d: &Daemon, release: &str, installer: &str, args: &[&str]) -> (String, bool) {
    // A copy, so what an installer places replaces it and not the build.
    let exe = d.home.join("bin/delias");
    if !exe.exists() {
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::copy(env!("CARGO_BIN_EXE_delias"), &exe).unwrap();
    }
    let out = Command::new(&exe)
        .arg("update")
        .args(args)
        .env("DELIAS_HOME", &d.home)
        .env("DELIAS_KEY_FILE", key_file())
        .env("DELIAS_CLAUDE", "")
        .env("DELIAS_MODEL_URL", "")
        .env("DELIAS_PORT", d.port.to_string())
        .env("HOME", &d.home)
        .env("PATH", "/usr/bin:/bin")
        .env_remove("CODEX_HOME")
        .env_remove("CLAUDE_CONFIG_DIR")
        .env_remove("ANTHROPIC_API_KEY")
        .env_remove("OPENAI_API_KEY")
        .env("DELIAS_LOCAL_URL", "")
        .env("DELIAS_UPDATE_URL", release)
        .env("DELIAS_INSTALLER_URL", installer)
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    (
        String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr),
        out.status.success(),
    )
}

/// What the prompt hook receives: a message typed in a session.
fn prompt(id: &str, path: &std::path::Path, text: &str) -> serde_json::Value {
    serde_json::json!({
        "session_id": id,
        "transcript_path": path,
        "hook_event_name": "UserPromptSubmit",
        "prompt": text,
    })
}

impl Daemon {
    /// `delias install` against this daemon's home as `curl | sh` without a
    /// terminal runs it: stdin closed, no `claude`, no ambient keys, nothing
    /// downloaded. `extra` adds to the environment.
    fn install(&self, extra: &[(&str, &str)]) -> String {
        let out = Command::new(env!("CARGO_BIN_EXE_delias"))
            .arg("install")
            .env("DELIAS_HOME", &self.home)
            .env("DELIAS_KEY_FILE", key_file())
            .env("DELIAS_CLAUDE", "")
            .env("DELIAS_MODEL_URL", "")
            .env("DELIAS_PORT", self.port.to_string())
            .env("HOME", &self.home)
            .env("PATH", "/usr/bin:/bin")
            .env_remove("CODEX_HOME")
            .env_remove("CLAUDE_CONFIG_DIR")
            .env_remove("CLAUDE_CODE_SESSION_ID")
            .env_remove("DELIAS_MODE")
            .env_remove("ANTHROPIC_API_KEY")
            .env_remove("OPENAI_API_KEY")
            .env_remove("GEMINI_API_KEY")
            .env_remove("GOOGLE_API_KEY")
            .env_remove("DELIAS_EXTRACT_BASE_URL")
            .env_remove("NOESIS_EXTRACT_BASE_URL")
            .env_remove("DELIAS_EMBED_MODEL")
            .env_remove("NOESIS_EMBED_MODEL")
            .env("DELIAS_LOCAL_URL", "")
            .env("DELIAS_UPDATE_URL", "")
            .envs(extra.iter().copied())
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "install failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    /// `local_embeddings` from /api/status once any download has ended.
    fn local_embeddings_settled(&self) -> String {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let s = self.get("/api/status")["local_embeddings"]
                .as_str()
                .unwrap_or_default()
                .to_string();
            if s != "downloading" || Instant::now() > deadline {
                return s;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

/// A `delias mcp` shim against this daemon, spoken to line by line over its
/// stdin and stdout, as an agent speaks to it.
struct Shim {
    child: Child,
    to: std::process::ChildStdin,
    from: std::io::BufReader<std::process::ChildStdout>,
}

impl Shim {
    fn start(d: &Daemon, args: &[&str]) -> Self {
        Self::start_at(&d.home, d.port, args)
    }

    /// Against whatever answers on `port`, with `home` as its home.
    fn start_at(home: &std::path::Path, port: u16, args: &[&str]) -> Self {
        Self::start_as(home, port, args, &[])
    }

    /// `start_at`, with these variables in its environment.
    fn start_as(home: &std::path::Path, port: u16, args: &[&str], envs: &[(&str, &str)]) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_delias"))
            .arg("mcp")
            .args(args)
            .env("DELIAS_HOME", home)
            .env("DELIAS_KEY_FILE", key_file())
            .env("DELIAS_CLAUDE", "")
            .env("DELIAS_MODEL_URL", "")
            .env("DELIAS_PORT", port.to_string())
            .env("HOME", home)
            .env("DELIAS_UPDATE_URL", "")
            .env_remove("CLAUDE_CODE_SESSION_ID")
            .env_remove("DELIAS_MODE")
            .env_remove("CLAUDE_CONFIG_DIR")
            .envs(envs.iter().copied())
            .current_dir(home)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        Self {
            to: child.stdin.take().unwrap(),
            from: std::io::BufReader::new(child.stdout.take().unwrap()),
            child,
        }
    }

    /// Send one request and read the line that answers it.
    fn ask(&mut self, request: serde_json::Value) -> serde_json::Value {
        use std::io::{BufRead, Write};
        writeln!(self.to, "{request}").unwrap();
        let mut line = String::new();
        self.from.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap_or_else(|_| panic!("not JSON: {line:?}"))
    }
}

impl Drop for Shim {
    fn drop(&mut self) {
        self.child.kill().ok();
        self.child.wait().ok();
    }
}

/// The `_meta` every request of the 2026-07-28 revision carries in place of a
/// handshake.
fn modern_meta() -> serde_json::Value {
    serde_json::json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientCapabilities": {},
        "io.modelcontextprotocol/clientInfo": {"name": "test", "version": "0"},
    })
}

/// A chat-completions provider that answers every request with `content`
/// after `delay`, one thread per connection, and keeps what was asked. Its
/// embeddings endpoint takes as long and then fails.
fn provider(
    content: &'static str,
    delay: Duration,
) -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
    provider_with(content, delay, None)
}

/// `provider`, with an embeddings endpoint that answers each input with
/// `embed`'s vector when one is given.
fn provider_with(
    content: &'static str,
    delay: Duration,
    embed: Option<fn(&str) -> Vec<f32>>,
) -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let log = seen.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let log = log.clone();
            std::thread::spawn(move || {
                let mut stream = stream;
                let mut raw = Vec::new();
                let mut buf = [0u8; 8192];
                // Headers, then as much body as they announce.
                loop {
                    let Ok(n) = stream.read(&mut buf) else { return };
                    if n == 0 {
                        return;
                    }
                    raw.extend_from_slice(&buf[..n]);
                    let text = String::from_utf8_lossy(&raw).to_string();
                    if let Some(end) = text.find("\r\n\r\n") {
                        let len = text[..end]
                            .lines()
                            .find_map(|l| {
                                let (k, v) = l.split_once(':')?;
                                k.eq_ignore_ascii_case("content-length")
                                    .then(|| v.trim().parse::<usize>().ok())?
                            })
                            .unwrap_or(0);
                        if raw.len() >= end + 4 + len {
                            break;
                        }
                    }
                }
                let text = String::from_utf8_lossy(&raw).to_string();
                if let (true, Some(embed)) = (text.starts_with("POST /v1/embeddings"), embed) {
                    let body = &text[text.find("\r\n\r\n").unwrap() + 4..];
                    let req: serde_json::Value = serde_json::from_str(body).unwrap();
                    let data: Vec<serde_json::Value> = req["input"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|t| serde_json::json!({"embedding": embed(t.as_str().unwrap())}))
                        .collect();
                    // No vector for one text is a refusal of all it came with.
                    let empty = serde_json::json!([]);
                    let (status, body) = match data.iter().any(|d| d["embedding"] == empty) {
                        true => (
                            "400 Bad Request",
                            serde_json::json!({"error": {"message": "too long"}}),
                        ),
                        false => ("200 OK", serde_json::json!({ "data": data })),
                    };
                    let body = body.to_string();
                    let _ = write!(
                        stream,
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    return;
                }
                if text.starts_with("POST /v1/embeddings") {
                    std::thread::sleep(delay);
                    let _ = write!(
                        stream,
                        "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    );
                    return;
                }
                if !text.starts_with("POST /v1/chat/completions") {
                    let _ = write!(
                        stream,
                        "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    );
                    return;
                }
                log.lock().unwrap().push(text);
                std::thread::sleep(delay);
                let body = serde_json::json!({
                    "choices": [{"message": {"role": "assistant", "content": content}}],
                })
                .to_string();
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            });
        }
    });
    (url, seen)
}

const NUDGE: &str =
    "Before you start this task, call the delias recall tool once with its topic in a few words.";

const BRIEF: &str = "## Delias — what memory says about this task";

fn task(session: &str, cwd: &str, text: &str) -> serde_json::Value {
    serde_json::json!({
        "session_id": session, "cwd": cwd,
        "hook_event_name": "UserPromptSubmit", "prompt": text,
    })
}

fn tool_done(session: &str, path: &std::path::Path) -> serde_json::Value {
    serde_json::json!({
        "session_id": session, "transcript_path": path,
        "hook_event_name": "PostToolUse", "tool_name": "Bash",
    })
}

/// What a PostToolUse hook printed as the agent's context; empty for nothing.
fn context_of(out: &str) -> String {
    if out.trim().is_empty() {
        return String::new();
    }
    let v: serde_json::Value = serde_json::from_str(out.trim())
        .unwrap_or_else(|e| panic!("not the hook's JSON ({e}): {out}"));
    v["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

/// Where two answers first differ, as a path of keys and indexes with the
/// value on each side; `None` when they are equal. Key order is not a
/// difference, as it is not to `==`.
fn first_difference(
    then: &serde_json::Value,
    now: &serde_json::Value,
    at: String,
) -> Option<String> {
    use serde_json::Value::{Array, Object};
    match (then, now) {
        (Object(a), Object(b)) => a
            .keys()
            .chain(b.keys().filter(|k| !a.contains_key(*k)))
            .find_map(|k| {
                let none = serde_json::Value::Null;
                let (x, y) = (a.get(k).unwrap_or(&none), b.get(k).unwrap_or(&none));
                match (a.contains_key(k), b.contains_key(k)) {
                    (true, true) => first_difference(x, y, format!("{at}.{k}")),
                    _ => Some(format!("{at}.{k}: then {x}, now {y} (missing on one side)")),
                }
            }),
        (Array(a), Array(b)) => a
            .iter()
            .zip(b)
            .enumerate()
            .find_map(|(i, (x, y))| first_difference(x, y, format!("{at}[{i}]")))
            .or_else(|| {
                (a.len() != b.len())
                    .then(|| format!("{at}: then {} items, now {}", a.len(), b.len()))
            }),
        _ if then == now => None,
        // A score computed on another CPU can differ in its last digit;
        // that is rounding, not a changed answer.
        (serde_json::Value::Number(a), serde_json::Value::Number(b))
            if matches!((a.as_f64(), b.as_f64()), (Some(x), Some(y))
                if (x - y).abs() <= 1e-9 * x.abs().max(y.abs()).max(1.0)) =>
        {
            None
        }
        _ => Some(format!("{at}: then {then}, now {now}")),
    }
}

impl Daemon {
    /// Import these rows through the CLI, as a person restoring an export does.
    fn import(&self, rows: &[serde_json::Value]) -> (String, bool) {
        let file = self.home.join(format!("import-{}.json", rows.len()));
        std::fs::write(&file, serde_json::json!({ "memories": rows }).to_string()).unwrap();
        self.cli(&["import", file.to_str().unwrap()])
    }

    /// The status and the body, whichever way the request went.
    fn answer(
        &self,
        method: &str,
        path: &str,
        body: Option<serde_json::Value>,
    ) -> (u16, serde_json::Value) {
        let request = ureq::http::Request::builder()
            .method(method)
            .uri(self.url(path))
            .header("content-type", "application/json")
            .body(body.map(|b| b.to_string()).unwrap_or_default())
            .unwrap();
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .build()
            .into();
        let mut r = agent.run(request).unwrap();
        let body = r.body_mut().read_json().unwrap_or_default();
        (r.status().as_u16(), body)
    }

    fn status_of(&self, path: &str) -> u16 {
        match self.agent.get(self.url(path)).call() {
            Ok(r) => r.status().as_u16(),
            Err(ureq::Error::StatusCode(c)) => c,
            Err(e) => panic!("GET {path}: {e}"),
        }
    }
}

/// A stand-in for a provider's embeddings endpoint: a text's vector counts
/// its words, so two texts are as close as the words they share.
fn serve_word_vectors() -> String {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let vector = |text: &str| {
        let mut v = vec![0.0f32; 384];
        for word in text.to_lowercase().split(|c: char| !c.is_alphanumeric()) {
            if !word.is_empty() {
                let h = word
                    .bytes()
                    .fold(5381u32, |h, b| h.wrapping_mul(33) ^ b as u32);
                v[h as usize % 384] += 1.0;
            }
        }
        v
    };
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut req = Vec::new();
            let mut buf = [0u8; 4096];
            let body = loop {
                let n = stream.read(&mut buf).unwrap_or(0);
                req.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&req).into_owned();
                let Some(end) = text.find("\r\n\r\n") else {
                    if n == 0 {
                        break String::new();
                    }
                    continue;
                };
                let len = text[..end]
                    .lines()
                    .find_map(|l| {
                        let l = l.to_lowercase();
                        l.strip_prefix("content-length:")?
                            .trim()
                            .parse::<usize>()
                            .ok()
                    })
                    .unwrap_or(0);
                if req.len() >= end + 4 + len || n == 0 {
                    break text[end + 4..].to_string();
                }
            };
            let (status, reply) = match serde_json::from_str::<serde_json::Value>(&body) {
                Ok(b) if b["input"].is_array() => {
                    let data: Vec<_> = b["input"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|t| serde_json::json!({ "embedding": vector(t.as_str().unwrap_or_default()) }))
                        .collect();
                    ("200 OK", serde_json::json!({ "data": data }).to_string())
                }
                _ => (
                    "404 Not Found",
                    r#"{"error":{"message":"not here"}}"#.to_string(),
                ),
            };
            let _ = write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                reply.len()
            );
        }
    });
    url
}

impl Daemon {
    /// `/api/status` once `ready` likes it.
    fn status_when(
        &self,
        what: &str,
        ready: impl Fn(&serde_json::Value) -> bool,
    ) -> serde_json::Value {
        let deadline = Instant::now() + Duration::from_secs(40);
        loop {
            let status = self.get("/api/status");
            if ready(&status) {
                return status;
            }
            assert!(Instant::now() < deadline, "never {what}: {status}");
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// Why extraction waits, once it does.
    fn held(&self) -> String {
        let status = self.status_when("held", |s| s["extraction"]["reason"].is_string());
        let extraction = &status["extraction"];
        assert_eq!(
            extraction["provider"], "Claude Code (sonnet)",
            "{extraction}"
        );
        extraction["reason"].as_str().unwrap().to_string()
    }

    /// How many jobs wait as if nobody had ever touched them: due now, so
    /// not deferred or backed off, and with no attempt spent.
    fn untouched_jobs(&self) -> usize {
        let queued = self.get("/api/jobs?status=queued")["jobs"].clone();
        let queued = queued.as_array().unwrap();
        assert!(queued.iter().all(|j| j["attempts"] == 0), "{queued:?}");
        let due = open_store(&self.home.join("delias.db"))
            .due_jobs("extract")
            .unwrap();
        assert_eq!(due as usize, queued.len(), "some were put off: {queued:?}");
        queued.len()
    }

    fn config_file(&self) -> String {
        std::fs::read_to_string(self.home.join("config.json")).unwrap_or_default()
    }
}

impl Daemon {
    /// A session that said `text` in `cwd`, read to its end.
    fn said_in(&self, session: &str, cwd: &str, text: &str) {
        let path = self.write_transcript(session, &[text]);
        let lines = std::fs::read_to_string(&path).unwrap();
        std::fs::write(&path, lines.replace("/test/project", cwd)).unwrap();
        self.hook(
            "session-end",
            serde_json::json!({"transcript_path": path, "session_id": session}),
        );
    }

    fn save(&self, content: &str, agent: &str, project: &str) -> serde_json::Value {
        self.post(
            "/api/memories",
            serde_json::json!({"content": content, "agent": agent, "project": project}),
        )
    }
}
