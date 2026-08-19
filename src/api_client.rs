//! Tiny blocking HTTP client to the local daemon (used by CLI, hooks, MCP shim).
use crate::config::Config;
use anyhow::{Context, Result};

pub struct ApiClient {
    base: String,
    agent: ureq::Agent,
}

impl ApiClient {
    pub fn new(config: &Config) -> Self {
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(std::time::Duration::from_secs(5)))
            .build()
            .into();
        Self { base: config.base_url(), agent }
    }

    pub fn get(&self, path: &str) -> Result<serde_json::Value> {
        let body = self
            .agent
            .get(format!("{}{}", self.base, path))
            .call()
            .with_context(|| format!("GET {path}"))?
            .body_mut()
            .read_json()?;
        Ok(body)
    }

    pub fn post(&self, path: &str, body: &serde_json::Value) -> Result<serde_json::Value> {
        let body = self
            .agent
            .post(format!("{}{}", self.base, path))
            .send_json(body)
            .with_context(|| format!("POST {path}"))?
            .body_mut()
            .read_json()?;
        Ok(body)
    }

    pub fn healthy(&self) -> bool {
        self.get("/api/health").is_ok()
    }

    /// Ensure the daemon is running: if health check fails, spawn `noesis daemon run`
    /// detached and wait briefly for it to come up.
    pub fn ensure_daemon(&self, _config: &Config) -> Result<()> {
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
