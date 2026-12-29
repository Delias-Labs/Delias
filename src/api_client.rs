//! Tiny blocking HTTP client to the local daemon (used by CLI, hooks, MCP shim).
use crate::config::Config;
use anyhow::{Context, Result};

#[derive(Clone)]
pub struct ApiClient {
    base: String,
    log: std::path::PathBuf,
    pid: std::path::PathBuf,
    agent: ureq::Agent,
    /// The session this caller acts for, when it knows one: sent as
    /// `X-Delias-Session`, so the daemon answers in that session's mode.
    session: Option<String>,
    /// `DELIAS_MODE`, sent as `X-Delias-Mode`.
    mode: Option<crate::mode::Choice>,
    /// The agent process this caller runs under, sent as `X-Delias-Process`
    /// by the hooks and by the shim, but for a chat's.
    process: Option<String>,
    /// Sent by the hooks only, as `X-Delias-Hook`: what makes the daemon
    /// note the session they name as the process's (see `mode::Who`).
    hook: bool,
}

/// A background daemon's log is truncated by rotation at this size: the
/// previous file is kept once, so the last few megabytes always survive.
const LOG_ROTATE_AT: u64 = 5 * 1024 * 1024;

/// Open the daemon's log for appending, rotating it first if it has grown
/// past the limit. One previous file is kept as `.1`.
///
/// Rotation happens here, at spawn, rather than in the daemon: a process
/// cannot easily swap its own stderr, and a daemon that runs for weeks
/// restarts often enough for this to keep the file bounded in practice.
pub fn open_log(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    // On a machine that has never run Delias the directory does not exist yet:
    // the first thing that starts the daemon is often `install`, before
    // anything else has created it. The daemon narrows its permissions.
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    if std::fs::metadata(path)
        .map(|m| m.len() > LOG_ROTATE_AT)
        .unwrap_or(false)
    {
        std::fs::rename(path, path.with_extension("log.1"))?;
    }
    std::fs::File::options()
        .create(true)
        .append(true)
        .open(path)
}

/// How long a request waits for the daemon unless its caller says otherwise:
/// what a hook can afford between turns.
pub const WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// Percent-encode a query-string value (avoids a urlencoding dependency).
pub fn encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

impl ApiClient {
    pub fn new(config: &Config) -> Self {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(WAIT))
            // Read error bodies ourselves so the daemon's message reaches the user.
            .http_status_as_error(false)
            .build()
            .into();
        Self {
            base: config.base_url(),
            log: config.log_path(),
            pid: config.pid_path(),
            agent,
            session: None,
            mode: crate::mode::Choice::from_env(),
            process: None,
            hook: false,
        }
    }

    /// The same client, naming the agent process it runs under.
    pub fn with_process(self) -> Self {
        Self {
            process: crate::watcher::agent_process(),
            ..self
        }
    }

    /// The same client, as a hook: naming its agent process, so the session
    /// it acts for is noted as one that process runs, unless it runs in a
    /// Codex subagent's thread, which is not a session the user is in. There
    /// the process is named without being noted, and the daemon reads it as
    /// the session that process ran (see `mode::Who::from_headers`).
    pub fn as_hook(self, subagent: bool) -> Self {
        Self {
            hook: !subagent,
            ..self.with_process()
        }
    }

    /// The same client, acting for `session`.
    pub fn for_session(self, session: Option<String>) -> Self {
        Self { session, ..self }
    }

    /// Who is asking, on a request.
    fn who<B>(&self, mut req: ureq::RequestBuilder<B>) -> ureq::RequestBuilder<B> {
        if let Some(s) = &self.session {
            req = req.header(crate::mode::SESSION_HEADER, s);
        }
        if let Some(m) = self.mode {
            req = req.header(crate::mode::MODE_HEADER, m.as_str());
        }
        if let Some(p) = &self.process {
            req = req.header(crate::mode::PROCESS_HEADER, p);
        }
        if self.hook {
            req = req.header(crate::mode::HOOK_HEADER, "1");
        }
        req
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base, path)
    }

    fn finish(mut resp: ureq::http::Response<ureq::Body>, what: &str) -> Result<serde_json::Value> {
        let status = resp.status();
        let body: serde_json::Value = resp
            .body_mut()
            .read_json()
            .unwrap_or(serde_json::Value::Null);
        if status.is_success() {
            return Ok(body);
        }
        match body.get("error").and_then(|e| e.as_str()) {
            Some(msg) => anyhow::bail!("{msg}"),
            None => anyhow::bail!("{what} failed: HTTP {status}"),
        }
    }

    pub fn get(&self, path: &str) -> Result<serde_json::Value> {
        self.get_within(path, WAIT)
    }

    /// A GET on the caller's own clock, such as the prompt hook's search,
    /// which on a session's first message also waits for the brief.
    pub fn get_within(
        &self,
        path: &str,
        timeout: std::time::Duration,
    ) -> Result<serde_json::Value> {
        let resp = self
            .who(self.agent.get(self.url(path)))
            .config()
            .timeout_global(Some(timeout))
            .build()
            .call()
            .with_context(|| format!("GET {path}"))?;
        Self::finish(resp, path)
    }

    pub fn post(&self, path: &str, body: &serde_json::Value) -> Result<serde_json::Value> {
        self.post_within(path, body, WAIT)
    }

    /// A POST the caller is willing to wait longer for.
    ///
    /// Saving a memory is one request that can take more than an
    /// instant: the daemon may have to read a stretch of transcript and ask
    /// a model whether anything the user said establishes it. The agent's
    /// default patience is set by what a hook can afford between turns, and
    /// it is wrong here — it would abort a save the daemon then completes
    /// anyway, and the agent, told its memory was lost, would write it
    /// again.
    pub fn post_within(
        &self,
        path: &str,
        body: &serde_json::Value,
        timeout: std::time::Duration,
    ) -> Result<serde_json::Value> {
        let resp = self
            .who(self.agent.post(self.url(path)))
            .config()
            .timeout_global(Some(timeout))
            .build()
            .send_json(body)
            .with_context(|| format!("POST {path}"))?;
        Self::finish(resp, path)
    }

    pub fn put(&self, path: &str, body: &serde_json::Value) -> Result<serde_json::Value> {
        let resp = self
            .who(self.agent.put(self.url(path)))
            .send_json(body)
            .with_context(|| format!("PUT {path}"))?;
        Self::finish(resp, path)
    }

    pub fn delete(&self, path: &str) -> Result<serde_json::Value> {
        let resp = self
            .who(self.agent.delete(self.url(path)))
            .call()
            .with_context(|| format!("DELETE {path}"))?;
        Self::finish(resp, path)
    }

    pub fn healthy(&self) -> bool {
        self.get("/api/health").is_ok()
    }

    /// The same question on a caller's own clock.
    ///
    /// `healthy` inherits the agent's five seconds, which is right for
    /// "is anything there" and wrong for anyone polling against a deadline:
    /// a probe begun a moment before it can run five seconds past it, and
    /// no amount of checking the clock around the call changes that.
    pub fn healthy_within(&self, timeout: std::time::Duration) -> bool {
        self.agent
            .get(self.url("/api/health"))
            .config()
            .timeout_global(Some(timeout))
            .build()
            .call()
            .is_ok_and(|r| r.status().is_success())
    }

    /// This home's daemon on this port, if it runs. The pid file alone does
    /// not say: a crash or a reboot leaves it behind.
    pub fn running(&self) -> Option<Running> {
        let pid = std::fs::read_to_string(&self.pid)
            .ok()?
            .trim()
            .parse()
            .ok()?;
        let (args, env) = process(pid).filter(|_| pid != std::process::id())?;
        let port = env.iter().find(|(name, _)| name == "DELIAS_PORT");
        let port: Option<u16> = port.and_then(|(_, p)| p.to_str()?.parse().ok());
        let port = port.unwrap_or(crate::config::DEFAULT_PORT);
        let here = self.base.ends_with(&format!(":{port}"));
        (here && args.contains("delias daemon run")).then_some(Running { pid, env })
    }

    /// Does a daemon answer that is older than this binary, which is what an
    /// upgrade leaves running? One that is not this home's own is used as it is.
    pub fn outdated(&self) -> bool {
        self.running().is_some()
            && self.get("/api/health").is_ok_and(|health| {
                crate::update::older(health["version"].as_str().unwrap_or_default())
            })
    }

    /// `ensure_daemon`, and no older one than this binary: this is how an
    /// upgrade takes effect, whoever replaced the file. An older one is used
    /// only where the new cannot open the store.
    pub fn ensure_current(&self) -> Result<()> {
        if self.outdated() {
            eprintln!("· replacing the daemon, which is of an older version");
        }
        self.start_daemon(LEAVES_WITHIN + 2 * WAIT, &|| self.current())
    }

    /// Does a daemon answer that an upgrade has nothing to do with? By one
    /// answer: between two, an older one may have left.
    pub fn current(&self) -> bool {
        let own = self.running().is_some();
        self.get("/api/health").is_ok_and(|health| {
            !own || !crate::update::older(health["version"].as_str().unwrap_or_default())
        })
    }

    /// What a new daemon does first: an older one is told to stop, and one
    /// that is leaving is waited for, because it closes its port before it has
    /// finished. Two over one store would each run the watcher and the queue.
    pub fn take_over(&self) {
        if self.outdated() {
            return self.stop_daemon();
        }
        // One that has only begun listens already, and is left alone.
        let port = self.base.trim_start_matches("http://");
        if std::net::TcpStream::connect(port).is_err()
            && let Some(last) = self.running()
        {
            self.wait_until_gone(Some(last.pid));
        }
    }

    /// Stop the daemon if one is up, and wait for it to actually be gone.
    ///
    /// A flat pause was a guess at how long that takes, and the next thing every
    /// caller does is depend on the answer: `install` asks the daemon about the
    /// store and would get the old version's reply. So this waits for both
    /// things that say it has finished: the port stops answering, and the
    /// process that its pid file names is gone, or has removed the file. One
    /// that hangs is ended.
    pub fn stop_daemon(&self) {
        let was = self.running().map(|was| was.pid);
        // By its number: the next one may already answer here.
        self.post("/api/shutdown", &serde_json::json!({ "pid": was }))
            .ok();
        self.wait_until_gone(was);
    }

    /// Wait for the daemon that `was` running, and end it if it hangs. Everyone
    /// who waits may do that: the first to start the next must not find it alive.
    fn wait_until_gone(&self, was: Option<u32>) {
        let deadline = std::time::Instant::now() + LEAVES_WITHIN;
        let mut ended = false;
        loop {
            let now = self.running().map(|now| now.pid);
            // Another caller has started the next.
            if now.is_some() && now != was {
                return;
            }
            if now.is_none() && !self.healthy_within(std::time::Duration::from_secs(1)) {
                return;
            }
            if std::time::Instant::now() > deadline {
                let Some(pid) = now.filter(|_| !ended) else {
                    return;
                };
                std::process::Command::new("kill")
                    .arg(pid.to_string())
                    .status()
                    .ok();
                ended = true;
                std::thread::sleep(std::time::Duration::from_secs(1));
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    /// Ensure the daemon is running: if the health check fails, spawn
    /// `delias daemon run` detached and wait briefly for it to come up.
    pub fn ensure_daemon(&self) -> Result<()> {
        self.start_daemon(WAIT, &|| self.healthy())
    }

    fn start_daemon(&self, patience: std::time::Duration, up: &dyn Fn() -> bool) -> Result<()> {
        if up() {
            return Ok(());
        }
        let exe = crate::update::lasting_exe()?;
        // Everything the daemon logs goes to a file next to the database.
        // It used to go to /dev/null, which meant a daemon that failed after
        // starting left nothing behind to read.
        let log = open_log(&self.log).with_context(|| format!("opening {}", self.log.display()))?;
        let mut daemon = std::process::Command::new(exe);
        daemon
            .args(["daemon", "run"])
            .stdin(std::process::Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log);
        // One that takes over from another keeps its environment: a key or a
        // model found there is the user's choice, and not that of whoever
        // happens to run this.
        if let Some(last) = self.running() {
            daemon.env_clear().envs(last.env);
        }
        // Its own process group: a terminal that closes, or a Ctrl-C at the
        // command that started it, signals that command's group, and the
        // daemon has to outlive both.
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut daemon, 0);
        let mut daemon = daemon.spawn().context("spawning daemon")?;
        let until = std::time::Instant::now() + patience;
        while std::time::Instant::now() < until {
            // It ends at once where another has the port, or it cannot start.
            let ended = daemon.try_wait()?.is_some();
            std::thread::sleep(std::time::Duration::from_millis(100));
            if up() {
                return Ok(());
            }
            if ended && self.running().is_none() {
                break;
            }
            // It could not open the store, and has left the older one alone.
            if ended && self.healthy() {
                eprintln!(
                    "· the new version could not start, so the older daemon goes on; see {}",
                    self.log.display()
                );
                return Ok(());
            }
        }
        anyhow::bail!(
            "daemon did not come up on {}; see {}",
            self.base,
            self.log.display()
        )
    }
}

/// How long a daemon told to stop may take: longer than the 30 seconds that a
/// save, the slowest thing an agent asks for, is waited for.
pub const LEAVES_WITHIN: std::time::Duration = std::time::Duration::from_secs(40);

/// Names and values, byte for byte: a path need not be UTF-8.
type Env = Vec<(std::ffi::OsString, std::ffi::OsString)>;

/// A daemon that runs, and the environment it was started with.
pub struct Running {
    pub pid: u32,
    env: Env,
}

fn variable(entry: &[u8]) -> Option<(std::ffi::OsString, std::ffi::OsString)> {
    use std::os::unix::ffi::OsStringExt;
    let at = entry.iter().position(|b| *b == b'=')?;
    let of = |bytes: &[u8]| std::ffi::OsString::from_vec(bytes.to_vec());
    Some((of(&entry[..at]), of(&entry[at + 1..])))
}

/// The command line and the environment of a process of this user's; `None`
/// where the system does not show both.
#[cfg(target_os = "linux")]
fn process(pid: u32) -> Option<(String, Env)> {
    let read = |what| std::fs::read(format!("/proc/{pid}/{what}")).ok();
    let args = String::from_utf8_lossy(&read("cmdline")?).replace('\0', " ");
    let env = read("environ")?;
    let env: Env = env.split(|b| *b == 0).filter_map(variable).collect();
    Some((args, env)).filter(|(_, env)| !env.is_empty())
}

#[cfg(target_os = "macos")]
fn process(pid: u32) -> Option<(String, Env)> {
    let mut name = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid as i32];
    // As long as a command line and an environment may be together.
    let mut buf = vec![0u8; 1 << 20];
    let mut len = buf.len();
    // SAFETY: `name` and `buf` are valid for the lengths given with them.
    let failed = unsafe {
        libc::sysctl(
            name.as_mut_ptr(),
            name.len() as libc::c_uint,
            buf.as_mut_ptr().cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    if failed != 0 {
        return None;
    }
    // How many arguments, the program's path, zeros, the arguments, and the
    // environment up to an empty string.
    let (count, rest) = buf[..len].split_first_chunk::<4>()?;
    let path = rest.iter().position(|b| *b == 0)?;
    let zeros = rest[path..].iter().take_while(|b| **b == 0).count();
    let mut parts = rest[path + zeros..].split(|b| *b == 0);
    let args: Vec<_> = parts
        .by_ref()
        .take(i32::from_ne_bytes(*count) as usize)
        .map(String::from_utf8_lossy)
        .collect();
    let env: Env = parts
        .take_while(|v| !v.is_empty())
        .filter_map(variable)
        .collect();
    Some((args.join(" "), env)).filter(|(_, env)| !env.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A home such as `/home/jos\xe9` reaches the next daemon as it is.
    #[test]
    fn a_variable_that_is_not_utf_8_is_kept() {
        use std::os::unix::ffi::OsStrExt;
        let (name, value) = variable(b"HOME=/home/jos\xe9=1").unwrap();
        assert_eq!(name, "HOME");
        assert_eq!(value.as_bytes(), b"/home/jos\xe9=1");
    }

    /// A hook names its process always, and its session as the process's
    /// only from a thread the user is in.
    #[test]
    fn a_codex_subagent_s_hook_names_its_process_without_noting_a_session() {
        let config = crate::config::Config {
            home: crate::store::scratch("delias-thread"),
            port: 1,
        };
        let named = |subagent: bool| {
            let c = ApiClient::new(&config).as_hook(subagent);
            (c.process.is_some(), c.hook)
        };
        assert_eq!(named(true), (true, false));
        assert_eq!(named(false), (true, true));
    }

    #[test]
    fn the_first_start_on_a_fresh_machine_has_somewhere_to_log() {
        let path = crate::store::scratch("delias-fresh").join("never-created/deliasd.log");
        assert!(open_log(&path).is_ok());
    }

    #[test]
    fn a_large_log_is_rotated_once_and_a_small_one_is_kept() {
        let dir = crate::store::scratch("delias-log");
        let path = dir.join("deliasd.log");

        std::fs::write(&path, "small\n").unwrap();
        drop(open_log(&path).unwrap());
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "small\n",
            "a small log is appended to, not replaced"
        );
        assert!(!path.with_extension("log.1").exists());

        std::fs::write(&path, vec![b'x'; LOG_ROTATE_AT as usize + 1]).unwrap();
        drop(open_log(&path).unwrap());
        assert_eq!(
            std::fs::metadata(&path).unwrap().len(),
            0,
            "rotated: a fresh file"
        );
        assert_eq!(
            std::fs::metadata(path.with_extension("log.1"))
                .unwrap()
                .len(),
            LOG_ROTATE_AT + 1,
            "and the old one kept once"
        );
    }
}
