//! Tiny blocking HTTP client to the local daemon (used by CLI, hooks, MCP shim).
use crate::config::Config;
use anyhow::{Context, Result};

#[derive(Clone)]
pub struct ApiClient {
    base: String,
    log: std::path::PathBuf,
    agent: ureq::Agent,
    /// The session this caller acts for, when it knows one: sent as
    /// `X-Delias-Session`, so the daemon answers in that session's mode.
    session: Option<String>,
    /// `DELIAS_MODE`, sent as `X-Delias-Mode` on every request.
    mode: Option<crate::mode::Choice>,
    /// The agent process this caller runs under, sent as `X-Delias-Process`
    /// by the hooks and by the shim.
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
            .timeout_global(Some(std::time::Duration::from_secs(5)))
            // Read error bodies ourselves so the daemon's message reaches the user.
            .http_status_as_error(false)
            .build()
            .into();
        Self {
            base: config.base_url(),
            log: config.log_path(),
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
        let resp = self
            .who(self.agent.get(self.url(path)))
            .call()
            .with_context(|| format!("GET {path}"))?;
        Self::finish(resp, path)
    }

    /// A GET the caller is willing to wait longer for: the prompt hook's
    /// search, which on a session's first message also waits for the brief.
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
        self.post_within(path, body, std::time::Duration::from_secs(5))
    }

    /// A POST the caller is willing to wait longer for.
    ///
    /// Saving a memory is the one request that can take more than an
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

    /// Ensure the daemon is running: if the health check fails, spawn
    /// `delias daemon run` detached and wait briefly for it to come up.
    pub fn ensure_daemon(&self) -> Result<()> {
        if self.healthy() {
            return Ok(());
        }
        let exe = std::env::current_exe()?;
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
        // Its own process group: a terminal that closes, or a Ctrl-C at the
        // command that started it, signals that command's group, and the
        // daemon has to outlive both.
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut daemon, 0);
        daemon.spawn().context("spawning daemon")?;
        for _ in 0..50 {
            std::thread::sleep(std::time::Duration::from_millis(100));
            if self.healthy() {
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

#[cfg(test)]
mod tests {
    use super::*;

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
