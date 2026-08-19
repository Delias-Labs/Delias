//! Tiny blocking HTTP client to the local daemon (used by CLI, hooks, MCP shim).
use crate::config::Config;
use anyhow::{Context, Result};

pub struct ApiClient {
    base: String,
    agent: ureq::Agent,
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
            agent,
        }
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
            .agent
            .get(self.url(path))
            .call()
            .with_context(|| format!("GET {path}"))?;
        Self::finish(resp, path)
    }

    pub fn post(&self, path: &str, body: &serde_json::Value) -> Result<serde_json::Value> {
        let resp = self
            .agent
            .post(self.url(path))
            .send_json(body)
            .with_context(|| format!("POST {path}"))?;
        Self::finish(resp, path)
    }

    pub fn put(&self, path: &str, body: &serde_json::Value) -> Result<serde_json::Value> {
        let resp = self
            .agent
            .put(self.url(path))
            .send_json(body)
            .with_context(|| format!("PUT {path}"))?;
        Self::finish(resp, path)
    }

    pub fn delete(&self, path: &str) -> Result<serde_json::Value> {
        let resp = self
            .agent
            .delete(self.url(path))
            .call()
            .with_context(|| format!("DELETE {path}"))?;
        Self::finish(resp, path)
    }

    pub fn healthy(&self) -> bool {
        self.get("/api/health").is_ok()
    }

    /// Ensure the daemon is running: if the health check fails, spawn
    /// `noesis daemon run` detached and wait briefly for it to come up.
    pub fn ensure_daemon(&self) -> Result<()> {
        if self.healthy() {
            return Ok(());
        }
        let exe = std::env::current_exe()?;
        std::process::Command::new(exe)
            .args(["daemon", "run"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .context("spawning daemon")?;
        for _ in 0..50 {
            std::thread::sleep(std::time::Duration::from_millis(100));
            if self.healthy() {
                return Ok(());
            }
        }
        anyhow::bail!("daemon did not come up on {}", self.base)
    }
}
