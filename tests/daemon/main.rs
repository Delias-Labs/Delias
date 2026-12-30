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

/// A store from the last commit before memory scopes (d75ce98), as the last
/// build that upgraded stores (dfddde3) left it: encrypted under the key beside
/// it. `golden.json` is what d75ce98 answered on it. Two projects, the global
/// shelf, a chain of versions, a held memory, a pin and a candidate, a
/// discarded session that gave back what it replaced, and near misses for
/// shadowing. Never make the files again: a newer binary would then be
/// compared with itself.
fn before_scopes() -> PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/before-scopes")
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

    /// On a copy of the store in `before_scopes`, opened with its key.
    fn start_before_scopes() -> Self {
        let dir = before_scopes();
        let key = dir.join("key");
        Self::start_in(&[("DELIAS_KEY_FILE", key.to_str().unwrap())], |home| {
            std::fs::copy(dir.join("delias.db"), home.join("delias.db")).unwrap();
        })
    }

    /// `prepare` gets the empty home before the daemon starts in it.
    fn start_in(extra: &[(&str, &str)], prepare: impl FnOnce(&std::path::Path)) -> Self {
        static CHECKED: std::sync::Once = std::sync::Once::new();
        CHECKED.call_once(|| run_once(env!("CARGO_BIN_EXE_delias").as_ref()));
        let port = free_port();
        let home = scratch("delias-it");
        prepare(&home);

        let child = delias(&home, port)
            .args(["daemon", "run"])
            .envs(extra.iter().copied())
            .stdout(std::process::Stdio::null())
            .stderr(std::fs::File::create(home.join("stderr")).unwrap())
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

    /// What the daemon has written to its log, once `line` is in it.
    fn log_with(&self, line: &str) -> String {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let log = std::fs::read_to_string(self.home.join("stderr")).unwrap();
            if log.contains(line) {
                return log;
            }
            assert!(Instant::now() < deadline, "no {line:?} in {log}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn await_health(&self) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            if self.try_get("/api/health").is_some() {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let log = std::fs::read_to_string(self.home.join("stderr"));
        panic!("no healthy daemon on port {}: {log:?}", self.port);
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

    /// Transcripts here carry fixed dates, which would be from before the
    /// install and wait for a yes: the install is made the older of the two.
    fn installed_long_ago(&self) {
        let open = |key| {
            let place = delias::encrypt::Place::File(key);
            delias::store::Store::open_keyed(&self.home.join("delias.db"), &place)
        };
        let store = open(key_file()).or_else(|_| open(before_scopes().join("key")));
        store.unwrap().meta_set("history_at", "0").unwrap();
    }

    /// Write a transcript where the daemon's watcher will find it.
    fn write_transcript(&self, session: &str, messages: &[&str]) -> PathBuf {
        self.installed_long_ago();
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

/// The binary as every test here runs it, against `home` and `port`: the
/// test key, no `claude`, no ambient keys, sessions or modes, and nothing
/// downloaded or probed. A site adds only the variables it is about.
fn delias(home: &std::path::Path, port: u16) -> Command {
    delias_at(
        std::path::Path::new(env!("CARGO_BIN_EXE_delias")),
        home,
        port,
    )
}

/// `delias`, run from a copy of the binary at `exe`.
fn delias_at(exe: &std::path::Path, home: &std::path::Path, port: u16) -> Command {
    let mut command = Command::new(exe);
    command
        .env("DELIAS_HOME", home)
        .env("DELIAS_KEY_FILE", key_file())
        .env("DELIAS_CLAUDE", "")
        // Never download the local embedding model: 471 MB, and online.
        .env("DELIAS_MODEL_URL", "")
        .env("DELIAS_PORT", port.to_string())
        // Point capture at an empty tree so the test never reads the
        // developer's own transcripts.
        .env("HOME", home)
        .env("USERPROFILE", home)
        // Probe no local runtimes: otherwise the suite passes or fails
        // depending on whether the developer happens to have Ollama up.
        .env("DELIAS_LOCAL_URL", "")
        // Nor GitHub, for a new version.
        .env("DELIAS_UPDATE_URL", "");
    // Deterministic regardless of whose machine runs the suite: tests must
    // never spend a real key, and the keyless path is the one most users
    // are on anyway. The brief follows the store's switch, not a
    // developer's shell.
    for name in [
        "CODEX_HOME",
        "CLAUDE_CONFIG_DIR",
        "CLAUDE_CODE_SESSION_ID",
        "CLAUDECODE",
        "DELIAS_MODE",
        "DELIAS_BRIEF",
        "DELIAS_EMBED_MODEL",
        "DELIAS_EXTRACT_BASE_URL",
        "ANTHROPIC_BASE_URL",
        "ANTHROPIC_API_KEY",
        "OPENAI_API_KEY",
        "GEMINI_API_KEY",
        "GOOGLE_API_KEY",
    ] {
        command.env_remove(name);
    }
    command
}

/// A port nobody listens on and no other test is given. The system is not asked
/// for one by binding it: a program that another test starts at that moment
/// gets a copy of the socket and can hold the port when the daemon needs it.
/// These are below the ports the system hands out by itself.
fn free_port() -> u16 {
    use std::sync::atomic::{AtomicU16, Ordering};
    static NEXT: AtomicU16 = AtomicU16::new(0);
    // Two runs at once start in different places. Known limit: not where their
    // process numbers differ by a multiple of 40.
    let first = 10_000 + (std::process::id() % 40) as u16 * 500;
    loop {
        let port = first + NEXT.fetch_add(1, Ordering::Relaxed);
        if std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
            return port;
        }
    }
}

/// Writes a script that is then run. Another process writes it, and copies a
/// program below: a program that another test starts at that moment gets a copy
/// of every file open here, and Linux runs no file that is open for writing.
#[cfg(unix)]
fn write_script(path: &std::path::Path, text: &str) {
    use std::io::Write;
    let mut child = Command::new("sh")
        .args(["-c", "cat > \"$0\" && chmod 755 \"$0\""])
        .arg(path)
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(text.as_bytes()).unwrap();
    drop(stdin);
    assert!(child.wait().unwrap().success(), "{}", path.display());
}

/// What the system itself brings, without what a developer has installed.
const SYSTEM_PATH: &str = match cfg!(windows) {
    true => r"C:\Windows\System32;C:\Windows\System32\WindowsPowerShell\v1.0",
    false => "/usr/bin:/bin",
};

/// `path` in `base`, written with `/` and spelled as this system spells it.
fn under(base: &std::path::Path, path: &str) -> String {
    let whole: PathBuf = base.join(path).components().collect();
    whole.to_string_lossy().into_owned()
}

/// Windows runs no script by its name: a program beside it, of the same name
/// with `.exe`, has the shell of Git run it.
#[cfg(windows)]
fn write_script(path: &std::path::Path, text: &str) {
    static RUNNER: std::sync::LazyLock<PathBuf> = std::sync::LazyLock::new(|| {
        let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"));
        let (code, exe) = (dir.join("run-script.rs"), dir.join("run-script.exe"));
        let runner = r#"fn main() {
            let script = std::env::current_exe().unwrap().with_extension("");
            let ran = std::process::Command::new(r"C:\Program Files\Git\bin\sh.exe")
                .env("MSYS", "noglob").env("MSYS_NO_PATHCONV", "1")
                .arg(script).args(std::env::args_os().skip(1)).status().unwrap();
            std::process::exit(ran.code().unwrap_or(1));
        }"#;
        std::fs::write(&code, runner).unwrap();
        let built = Command::new("rustc")
            .arg(&code)
            .arg("-o")
            .arg(&exe)
            .status();
        assert!(built.unwrap().success());
        exe
    });
    std::fs::write(path, text).unwrap();
    let exe = format!("{}.exe", path.display());
    // The last of several with one name may still be ending.
    std::fs::rename(&exe, format!("{exe}.{}", uuid::Uuid::now_v7())).ok();
    std::fs::copy(&*RUNNER, exe).unwrap();
}

#[cfg(windows)]
fn copy_program(from: &std::path::Path, to: &std::path::Path) {
    std::fs::copy(from, to).unwrap();
}

#[cfg(unix)]
fn copy_program(from: &std::path::Path, to: &std::path::Path) {
    let copied = Command::new("cp").args([from, to]).status().unwrap();
    assert!(copied.success(), "{}", to.display());
}

#[cfg(unix)]
use std::os::unix::fs::symlink as link;

/// A symbolic link, which on Windows is of one kind for folders and another
/// for files.
#[cfg(windows)]
fn link(to: impl AsRef<std::path::Path>, at: impl AsRef<std::path::Path>) -> std::io::Result<()> {
    match to.as_ref().is_dir() {
        true => std::os::windows::fs::symlink_dir(to, at),
        false => std::os::windows::fs::symlink_file(to, at),
    }
}

/// macOS checks a program when it first runs, which takes seconds and on a
/// busy machine longer than a daemon is waited for.
fn run_once(exe: &std::path::Path) {
    let ran = Command::new(exe).arg("--version").output().unwrap();
    assert!(ran.status.success(), "{ran:?}");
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
        let mut child = delias(&self.home, self.port)
            .args(["hook", event])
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
        let out = delias(&self.home, self.port)
            .args(args)
            // Nor is the developer's own Claude Code told of this binary.
            .env("PATH", "/usr/bin:/bin")
            .envs(extra.iter().copied())
            .output()
            .unwrap();
        (
            String::from_utf8_lossy(&out.stdout).to_string(),
            out.status.success(),
        )
    }
}

/// `text` as the PowerShell of Windows writes it to a file with `>`.
fn as_powershell_saves(text: &str) -> Vec<u8> {
    let units = format!("\u{feff}{text}");
    units.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

/// A stand-in server on a port of its own, for as long as the test runs:
/// each request, read whole, is answered with the status and body `reply`
/// gives for its text. One thread per connection, so a slow answer holds up
/// no other.
fn stub(reply: impl Fn(&str) -> (&'static str, Vec<u8>) + Send + Sync + 'static) -> String {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let reply = std::sync::Arc::new(reply);
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let reply = reply.clone();
            std::thread::spawn(move || {
                let mut raw = Vec::new();
                let mut buf = [0u8; 8192];
                // Headers, then as much body as they announce.
                loop {
                    let n = stream.read(&mut buf).unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    raw.extend_from_slice(&buf[..n]);
                    let text = String::from_utf8_lossy(&raw);
                    let Some(end) = text.find("\r\n\r\n") else {
                        continue;
                    };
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
                let (status, body) = reply(&String::from_utf8_lossy(&raw));
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(&body);
            });
        }
    });
    url
}

/// What a request `stub` was given carries after its headers.
fn body_of(request: &str) -> &str {
    request.split_once("\r\n\r\n").map_or("", |(_, body)| body)
}

/// A stand-in for GitHub: answers every request with `body`.
fn serve(body: &'static str) -> String {
    stub(move |_| ("200 OK", body.into()))
}

/// `delias update` with the release and the installer it would fetch
/// pointed at stand-ins.
fn update(d: &Daemon, release: &str, installer: &str, args: &[&str]) -> (String, bool) {
    // A copy, so what an installer places replaces it and not the build.
    let exe = d.home.join("bin/delias");
    let exe = exe.with_extension(std::env::consts::EXE_EXTENSION);
    if !exe.exists() {
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        copy_program(env!("CARGO_BIN_EXE_delias").as_ref(), &exe);
    }
    let out = delias_at(&exe, &d.home, d.port)
        .arg("update")
        .args(args)
        .env("PATH", SYSTEM_PATH)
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
        let out = delias(&self.home, self.port)
            .arg("install")
            .env("PATH", "/usr/bin:/bin")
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
    /// The id of the last request `hello` or `tool` sent.
    sent: u64,
    /// What each `tool` call carries as `_meta`: the newer revision's, until
    /// `hello` greets the shim the older way, whose calls carry none.
    meta: Option<serde_json::Value>,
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
        let mut child = delias(home, port)
            .arg("mcp")
            .args(args)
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
            sent: 0,
            meta: Some(modern_meta()),
        }
    }

    /// The older revision's handshake, by a client named `client`: the answer
    /// to `initialize`, then the notification that follows it.
    fn hello(&mut self, client: &str) -> serde_json::Value {
        self.sent += 1;
        self.meta = None;
        let answer = self.ask(serde_json::json!({"jsonrpc": "2.0", "id": self.sent,
            "method": "initialize", "params": {"protocolVersion": "2025-06-18",
            "capabilities": {}, "clientInfo": {"name": client, "version": "0"}}}));
        self.tell(serde_json::json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
        answer
    }

    /// Send a notification, which nothing answers.
    fn tell(&mut self, notification: serde_json::Value) {
        use std::io::Write;
        writeln!(self.to, "{notification}").unwrap();
    }

    /// Call one of the server's tools, under the next id.
    fn tool(&mut self, name: &str, arguments: serde_json::Value) -> serde_json::Value {
        self.sent += 1;
        let mut params = serde_json::json!({"name": name, "arguments": arguments});
        if let Some(meta) = &self.meta {
            params["_meta"] = meta.clone();
        }
        self.ask(serde_json::json!({"jsonrpc": "2.0", "id": self.sent,
            "method": "tools/call", "params": params}))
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
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let log = seen.clone();
    let url = stub(move |request| {
        if request.starts_with("POST /v1/embeddings") {
            let Some(embed) = embed else {
                std::thread::sleep(delay);
                return ("500 Internal Server Error", Vec::new());
            };
            let req: serde_json::Value = serde_json::from_str(body_of(request)).unwrap();
            let data: Vec<serde_json::Value> = req["input"]
                .as_array()
                .unwrap()
                .iter()
                .map(|t| serde_json::json!({"embedding": embed(t.as_str().unwrap())}))
                .collect();
            // No vector for one text is a refusal of all it came with.
            let empty = serde_json::json!([]);
            return match data.iter().any(|d| d["embedding"] == empty) {
                true => (
                    "400 Bad Request",
                    serde_json::json!({"error": {"message": "too long"}})
                        .to_string()
                        .into(),
                ),
                false => (
                    "200 OK",
                    serde_json::json!({ "data": data }).to_string().into(),
                ),
            };
        }
        if !request.starts_with("POST /v1/chat/completions") {
            return ("404 Not Found", Vec::new());
        }
        log.lock().unwrap().push(request.to_string());
        std::thread::sleep(delay);
        let body = serde_json::json!({
            "choices": [{"message": {"role": "assistant", "content": content}}],
        });
        ("200 OK", body.to_string().into())
    });
    (url + "/v1", seen)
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
    stub(
        move |request| match serde_json::from_str::<serde_json::Value>(body_of(request)) {
            Ok(b) if b["input"].is_array() => {
                let data: Vec<_> = b["input"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|t| serde_json::json!({ "embedding": vector(t.as_str().unwrap_or_default()) }))
                    .collect();
                (
                    "200 OK",
                    serde_json::json!({ "data": data }).to_string().into(),
                )
            }
            _ => (
                "404 Not Found",
                br#"{"error":{"message":"not here"}}"#.to_vec(),
            ),
        },
    )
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
    /// A session that said `text` in `cwd`, read to its end.
    fn said_in(&self, session: &str, cwd: &str, text: &str) {
        let path = self.write_transcript(session, &[text]);
        let lines = std::fs::read_to_string(&path).unwrap();
        let cwd = serde_json::json!(cwd).to_string();
        std::fs::write(&path, lines.replace("\"/test/project\"", &cwd)).unwrap();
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
