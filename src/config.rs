use std::path::PathBuf;

pub const DEFAULT_PORT: u16 = 5757;

#[derive(Clone, Debug)]
pub struct Config {
    pub home: PathBuf,
    pub port: u16,
}

impl Config {
    pub fn load() -> Self {
        let home = std::env::var_os("NOESIS_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| dirs::home_dir().expect("no home directory").join(".noesis"));
        let port = std::env::var("NOESIS_PORT")
            .ok()
            .and_then(|p| p.parse().ok())
            .unwrap_or(DEFAULT_PORT);
        Self { home, port }
    }

    pub fn db_path(&self) -> PathBuf {
        self.home.join("noesis.db")
    }

    /// Where a background daemon writes what it would have said on stderr.
    pub fn log_path(&self) -> PathBuf {
        self.home.join("noesisd.log")
    }

    pub fn config_path(&self) -> PathBuf {
        self.home.join("config.json")
    }

    /// Extraction compute chosen by the user, if any.
    ///
    /// A file rather than an environment variable: the daemon runs detached, so
    /// a key exported in a shell after it started would never reach it — and
    /// "paste your key, then restart the daemon with the right environment" is
    /// not an onboarding step anyone should have to follow.
    pub fn saved_compute(&self) -> Option<crate::llm::Compute> {
        let raw = std::fs::read_to_string(self.config_path()).ok()?;
        let v: serde_json::Value = serde_json::from_str(&raw).ok()?;
        serde_json::from_value(v.get("extraction")?.clone()).ok()
    }

    pub fn save_compute(&self, compute: &crate::llm::Compute) -> std::io::Result<()> {
        self.ensure_home()?;
        let path = self.config_path();
        let mut root: serde_json::Value = std::fs::read_to_string(&path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_else(|| serde_json::json!({}));
        root["extraction"] = serde_json::to_value(compute).unwrap_or_default();

        // Holds an API key, so it is written owner-only and atomically.
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(&root)?)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
        }
        std::fs::rename(&tmp, &path)
    }

    pub fn pid_path(&self) -> PathBuf {
        self.home.join("noesisd.pid")
    }

    pub fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    /// Claude Code's directory: `$CLAUDE_CONFIG_DIR`, or `~/.claude`.
    /// Ignoring the variable meant watching a directory Claude Code never
    /// wrote to, and registering hooks it never read: nothing captured, and
    /// nothing saying so.
    pub fn claude_dir() -> PathBuf {
        std::env::var_os("CLAUDE_CONFIG_DIR")
            .filter(|d| !d.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| dirs::home_dir().expect("no home directory").join(".claude"))
    }

    /// Claude Code's settings, where hooks are registered.
    pub fn claude_settings_path() -> PathBuf {
        Self::claude_dir().join("settings.json")
    }

    /// Claude Code's user-scope config, where MCP servers are registered:
    /// `~/.claude.json`, or inside `$CLAUDE_CONFIG_DIR` when that is set.
    pub fn claude_json_path() -> PathBuf {
        match std::env::var_os("CLAUDE_CONFIG_DIR").filter(|d| !d.is_empty()) {
            Some(dir) => PathBuf::from(dir).join(".claude.json"),
            None => dirs::home_dir()
                .expect("no home directory")
                .join(".claude.json"),
        }
    }

    /// Codex's home: `$CODEX_HOME`, or `~/.codex`. It holds the MCP servers
    /// (`config.toml`), the hooks (`hooks.json`) and the sessions.
    pub fn codex_home() -> PathBuf {
        std::env::var_os("CODEX_HOME")
            .filter(|h| !h.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| dirs::home_dir().expect("no home directory").join(".codex"))
    }

    /// Ensure ~/.noesis exists with owner-only permissions.
    pub fn ensure_home(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.home)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&self.home, std::fs::Permissions::from_mode(0o700))?;
        }
        Ok(())
    }
}
