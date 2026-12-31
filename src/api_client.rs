//! Tiny blocking HTTP client to the local daemon (used by CLI, hooks, MCP shim).
use crate::config::Config;
use anyhow::{Context, Result};

#[derive(Clone)]
pub struct ApiClient {
    base: String,
    log: std::path::PathBuf,
    pid: std::path::PathBuf,
    /// Sent as `X-Delias-Home`, so that no other home's daemon answers.
    home: String,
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
    // anything else has created it. The daemon keeps it all to its owner.
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    if std::fs::metadata(path)
        .map(|m| m.len() > LOG_ROTATE_AT)
        .unwrap_or(false)
    {
        // Windows renames no file that an older daemon still writes to: the log
        // then grows until the next start.
        std::fs::rename(path, path.with_extension("log.1")).ok();
    }
    std::fs::File::options()
        .create(true)
        .append(true)
        .open(path)
}

/// How long a request waits for the daemon unless its caller says otherwise:
/// what a hook can afford between turns.
pub const WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// How long the daemon may take to be connected to, which a listening port on
/// this machine does at once. A closed one is refused at once too, except on
/// Windows, which goes on trying it for two seconds.
pub const CONNECT: std::time::Duration = std::time::Duration::from_millis(300);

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
        let base = config.base_url();
        let agent: ureq::Agent = crate::net::asking(&base)
            .timeout_global(Some(WAIT))
            .timeout_connect(cfg!(windows).then_some(CONNECT))
            // Read error bodies ourselves so the daemon's message reaches the user.
            .http_status_as_error(false)
            .build()
            .into();
        Self {
            base,
            log: config.log_path(),
            pid: config.pid_path(),
            home: whose(),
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
    fn who<B>(&self, req: ureq::RequestBuilder<B>) -> ureq::RequestBuilder<B> {
        let mut req = req.header(crate::mode::HOME_HEADER, &self.home);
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

    /// Did this home's daemon answer? One up to 0.1.3 answers whoever asks, and
    /// does not say whose it is: ours is the one that the pid file here names.
    fn is_ours<B>(&self, answer: &ureq::http::Response<B>) -> bool {
        answer.headers().contains_key(crate::mode::HOME_HEADER) || self.running().is_some()
    }

    /// Asked before anything is sent to be kept: one up to 0.1.3 would keep it,
    /// or stop, whoever asks.
    fn not_anothers(&self) -> Result<()> {
        match self.down() {
            Some(why) if why == ANOTHER_HOME => anyhow::bail!(why),
            _ => Ok(()),
        }
    }

    fn finish(
        &self,
        mut resp: ureq::http::Response<ureq::Body>,
        what: &str,
    ) -> Result<serde_json::Value> {
        let status = resp.status();
        if status.is_success() && !self.is_ours(&resp) {
            anyhow::bail!(ANOTHER_HOME);
        }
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
        self.finish(resp, path)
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
        self.not_anothers()?;
        let resp = self
            .who(self.agent.post(self.url(path)))
            .config()
            .timeout_global(Some(timeout))
            .build()
            .send_json(body)
            .with_context(|| format!("POST {path}"))?;
        self.finish(resp, path)
    }

    pub fn put(&self, path: &str, body: &serde_json::Value) -> Result<serde_json::Value> {
        self.not_anothers()?;
        let resp = self
            .who(self.agent.put(self.url(path)))
            .send_json(body)
            .with_context(|| format!("PUT {path}"))?;
        self.finish(resp, path)
    }

    pub fn delete(&self, path: &str) -> Result<serde_json::Value> {
        self.not_anothers()?;
        let resp = self
            .who(self.agent.delete(self.url(path)))
            .call()
            .with_context(|| format!("DELETE {path}"))?;
        self.finish(resp, path)
    }

    pub fn healthy(&self) -> bool {
        self.down().is_none()
    }

    /// Why this home's daemon does not answer, for the user to read: none runs,
    /// or another home's has the port. `None` when it does.
    pub fn down(&self) -> Option<String> {
        self.health().err()
    }

    /// What this home's daemon says of itself, or why it does not. Whoever
    /// decides by it asks once: between two answers one may come or leave.
    fn health(&self) -> std::result::Result<serde_json::Value, String> {
        let asked = self.who(self.agent.get(self.url("/api/health"))).call();
        let not_running = |_| NOT_RUNNING.to_string();
        let mut answer = asked.map_err(not_running)?;
        let said = answer.body_mut().read_json().unwrap_or_default();
        match answer.status() {
            s if s.is_success() && self.is_ours(&answer) => Ok(said),
            s if s.is_success() || s == OF_ANOTHER_HOME => Err(ANOTHER_HOME.into()),
            _ => Err(NOT_RUNNING.into()),
        }
    }

    /// The same question on a caller's own clock.
    ///
    /// `healthy` inherits the agent's five seconds, which is right for
    /// "is anything there" and wrong for anyone polling against a deadline:
    /// a probe begun a moment before it can run five seconds past it, and
    /// no amount of checking the clock around the call changes that.
    pub fn healthy_within(&self, timeout: std::time::Duration) -> bool {
        self.who(self.agent.get(self.url("/api/health")))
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
        let (args, env) = crate::os::process(pid).filter(|_| pid != std::process::id())?;
        let named = |name: &std::ffi::OsStr| {
            (name.to_str()).is_some_and(|name| crate::os::same_name(name, "DELIAS_PORT"))
        };
        let port = env.iter().find(|(name, _)| named(name));
        let port: Option<u16> = port.and_then(|(_, p)| p.to_str()?.parse().ok());
        let port = port.unwrap_or(crate::config::DEFAULT_PORT);
        let here = self.base.ends_with(&format!(":{port}"));
        (here && args.contains("delias daemon run")).then_some(Running { pid, env })
    }

    /// Why this home's daemon should be replaced, if it should: an upgrade
    /// leaves an older one than this binary running, and an agent on Windows may
    /// take along the one it started.
    pub fn outdated(&self) -> Option<&'static str> {
        gives_way(&self.health().ok()?, starts_apart())
    }

    /// `ensure_daemon`, and no older one than this binary: this is how an
    /// upgrade takes effect, whoever replaced the file. An older one is used
    /// only where the new cannot open the store.
    pub fn ensure_current(&self) -> Result<()> {
        if let Some(why) = self.outdated() {
            eprintln!("· replacing the daemon, which is {why}");
        }
        self.start_daemon(LEAVES_WITHIN + 2 * WAIT, &|| self.current())
    }

    /// Does a daemon answer that an upgrade has nothing to do with?
    pub fn current(&self) -> bool {
        self.amiss().is_none()
    }

    /// `down`, or else `outdated`, by one answer.
    pub fn amiss(&self) -> Option<String> {
        match self.health() {
            Ok(health) => gives_way(&health, starts_apart()).map(str::to_string),
            Err(why) => Some(why),
        }
    }

    /// What a new daemon does first: an older one is told to stop, and one
    /// that is leaving is waited for, because it closes its port before it has
    /// finished. Two over one store would each run the watcher and the queue.
    pub fn take_over(&self) {
        if self.outdated().is_some() {
            return self.stop_daemon();
        }
        // One that has only begun listens already, and is left alone.
        let port = self.base.trim_start_matches("http://").parse();
        if port.is_ok_and(|port| std::net::TcpStream::connect_timeout(&port, CONNECT).is_err())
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
        // Another home's is neither told nor waited for.
        if was.is_none() && self.not_anothers().is_err() {
            return;
        }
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
                crate::os::end(pid);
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
        // Another home's: none of ours can have the port while it does.
        if let Some(why) = self.down().filter(|why| why != NOT_RUNNING) {
            anyhow::bail!(why);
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
        mark(&mut daemon, starts_apart());
        // A terminal that closes, or a Ctrl-C at the command that started it,
        // ends that command, and the daemon has to outlive both.
        let mut daemon = crate::os::start_apart(&mut daemon).context("spawning daemon")?;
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

const NOT_RUNNING: &str = "not running";

/// The status of an answer to a client of someone else (`whose`):
/// "Misdirected Request".
pub const OF_ANOTHER_HOME: u16 = 421;

/// And what it is told.
pub const ANOTHER_HOME: &str = "another user's Delias, or another program, has this port. Give \
    yours one of its own: set DELIAS_PORT, such as to 5759, where your agents start, and run \
    `delias install`";

/// Whose Delias this is, or is asked for: the user's, by their home directory,
/// which someone else on this machine has elsewhere, and so has the same person
/// in WSL and on Windows. Not by the folder of Delias: it may be moved, and an
/// agent that was not started from a shell does not know of `DELIAS_HOME`.
///
/// Known limit: two distributions of WSL with one user name are taken for one.
pub fn whose() -> String {
    let home = crate::os::home().unwrap_or_default();
    encode(&crate::os::real(&home).unwrap_or(home).to_string_lossy())
}

/// How long a daemon told to stop may take: longer than the 30 seconds that a
/// save, the slowest thing an agent asks for, is waited for.
pub const LEAVES_WITHIN: std::time::Duration = std::time::Duration::from_secs(40);

/// Set for a daemon by whoever may start one that the agent does not end with
/// itself. Where this one ends with it all the same, something around them all
/// ends it, which nobody can change.
const STARTED_APART: &str = "DELIAS_STARTED_APART";

/// May this process start such a daemon, or did one that may start this?
pub fn starts_apart() -> bool {
    crate::os::may_start_apart() || std::env::var_os(STARTED_APART).is_some()
}

/// Tell what is started here, whatever the environment it is given says.
pub fn mark(starts: &mut std::process::Command, apart: bool) {
    match apart {
        true => starts.env(STARTED_APART, "1"),
        false => starts.env_remove(STARTED_APART),
    };
}

/// Will this daemon end with its agent, where another would not?
pub fn is_tied() -> bool {
    crate::os::ends_with_agent() && std::env::var_os(STARTED_APART).is_none()
}

/// Why a daemon that says this of itself should give way to one that is
/// started `apart` or not, if it should.
fn gives_way(health: &serde_json::Value, apart: bool) -> Option<&'static str> {
    let version = health["version"].as_str().unwrap_or_default();
    if crate::update::older(version) {
        return Some("of an older version");
    }
    (health["ends_with_agent"] == true && apart && !crate::update::newer(version))
        .then_some("about to end with the agent that started it")
}

/// A daemon that runs, and the environment it was started with.
pub struct Running {
    pub pid: u32,
    env: crate::os::Env,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Whoever starts a daemon takes what it started, or it would wait for a
    /// better one that nobody starts. Only one that an agent ends gives way,
    /// and only to who may start one apart.
    #[test]
    fn nobody_replaces_the_daemon_they_started() {
        for (by, its_agent_ends_it) in [(true, true), (true, false), (false, true), (false, false)]
        {
            let mut daemon = std::process::Command::new("delias");
            // Taken over from the one before, with its environment.
            daemon.env(STARTED_APART, "1");
            mark(&mut daemon, by);
            let marked = daemon
                .get_envs()
                .any(|(name, value)| name == STARTED_APART && value.is_some());
            assert_eq!(marked, by);
            let health = serde_json::json!({
                "version": env!("CARGO_PKG_VERSION"),
                "ends_with_agent": its_agent_ends_it && !marked,
            });
            assert_eq!(gives_way(&health, by), None, "{by} {its_agent_ends_it}");
            assert_eq!(gives_way(&health, false), None);
            let replaced = gives_way(&health, true).is_some();
            assert_eq!(replaced, its_agent_ends_it && !by);
        }
        let newer = serde_json::json!({ "version": "999.0.0", "ends_with_agent": true });
        assert_eq!(gives_way(&newer, true), None);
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

    /// Every hook asks, also while no daemon runs.
    #[test]
    fn a_daemon_that_is_not_there_is_not_waited_for() {
        let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = taken.local_addr().unwrap().port();
        drop(taken);
        let client = ApiClient::new(&crate::config::Config {
            home: crate::store::scratch("delias-nobody"),
            port,
        });
        let begun = std::time::Instant::now();
        assert!(!client.healthy());
        assert!(begun.elapsed() < std::time::Duration::from_secs(1));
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

        // Where it cannot be put aside, as a file in use on Windows, the
        // daemon starts all the same and writes on in it.
        std::fs::write(&path, vec![b'x'; LOG_ROTATE_AT as usize + 1]).unwrap();
        std::fs::remove_file(path.with_extension("log.1")).unwrap();
        std::fs::create_dir_all(path.with_extension("log.1").join("in the way")).unwrap();
        assert!(open_log(&path).is_ok());
    }
}
