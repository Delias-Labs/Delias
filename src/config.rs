use std::path::PathBuf;

pub const DEFAULT_PORT: u16 = 5757;

/// A setting from the environment: `std::env::var`, except that a
/// `DELIAS_X` that is not set at all is read under its old name, `NOESIS_X`.
pub fn var(name: &str) -> Result<String, std::env::VarError> {
    match var_os(name) {
        Some(v) => v.into_string().map_err(std::env::VarError::NotUnicode),
        None => Err(std::env::VarError::NotPresent),
    }
}

/// `var`, as `std::env::var_os`.
pub fn var_os(name: &str) -> Option<std::ffi::OsString> {
    std::env::var_os(name).or_else(|| crate::rename::old_var_os(name))
}

#[derive(Clone, Debug)]
pub struct Config {
    pub home: PathBuf,
    pub port: u16,
}

impl Config {
    pub fn load() -> Self {
        let home = var_os("DELIAS_HOME").map(PathBuf::from).unwrap_or_else(|| {
            let base = dirs::home_dir().expect("no home directory");
            crate::rename::unmoved_home(&base).unwrap_or_else(|| base.join(".delias"))
        });
        let port = var("DELIAS_PORT")
            .ok()
            .and_then(|p| p.parse().ok())
            .unwrap_or(DEFAULT_PORT);
        Self { home, port }
    }

    /// The daemon's start: a store from before the rename is carried over
    /// (`rename::migrate`). Only the daemon, and only once it holds the port.
    pub fn migrated(self) -> anyhow::Result<Self> {
        let explicit = var_os("DELIAS_HOME").is_some();
        Ok(Self {
            home: crate::rename::migrate(self.home, explicit)?,
            ..self
        })
    }

    pub fn db_path(&self) -> PathBuf {
        crate::rename::old_db(&self.home).unwrap_or_else(|| self.home.join("delias.db"))
    }

    /// Where a background daemon writes what it would have said on stderr.
    pub fn log_path(&self) -> PathBuf {
        self.home.join("deliasd.log")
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
        self.write_config(|root| {
            root["extraction"] = serde_json::to_value(compute).unwrap_or_default();
        })
    }

    /// The key for the optional decision model that answers the steering
    /// question. Deliberately not found in the environment the way an
    /// extraction key is: that key belongs to the provider the user already
    /// chose, and this one would be a second service receiving their
    /// conversations. It is set by hand or it does not exist.
    pub fn steering_key(&self) -> Option<String> {
        let raw = std::fs::read_to_string(self.config_path()).ok()?;
        let v: serde_json::Value = serde_json::from_str(&raw).ok()?;
        let key = v.pointer("/steering/key")?.as_str()?;
        (!key.is_empty()).then(|| key.to_string())
    }

    /// Which decision model to ask; the provider's own default unless the
    /// user named one.
    pub fn steering_model(&self) -> String {
        std::fs::read_to_string(self.config_path())
            .ok()
            .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
            .and_then(|v| Some(v.pointer("/steering/model")?.as_str()?.to_string()))
            .filter(|m| !m.is_empty())
            .unwrap_or_else(|| "jev-latest".into())
    }

    /// Whether the user took Delias out of Codex's footer
    /// (`setup --codex-statusline false`), which install and doctor respect.
    pub fn codex_statusline_off(&self) -> bool {
        std::fs::read_to_string(self.config_path())
            .ok()
            .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
            .is_some_and(|v| v["codex_statusline"] == false)
    }

    pub fn save_codex_statusline(&self, on: bool) -> std::io::Result<()> {
        self.write_config(|root| {
            if root.is_object() {
                root["codex_statusline"] = serde_json::json!(on);
            }
        })
    }

    pub fn save_steering(&self, key: &str, model: Option<&str>) -> std::io::Result<()> {
        self.write_config(|root| {
            // Replaced whole rather than indexed into: a hand-edited file
            // whose `steering` is a string, or whose root is an array, would
            // otherwise panic the command that is trying to fix it.
            let mut section = root
                .get("steering")
                .filter(|s| s.is_object())
                .cloned()
                .unwrap_or_else(|| serde_json::json!({}));
            section["key"] = serde_json::json!(key);
            if let Some(model) = model {
                section["model"] = serde_json::json!(model);
            }
            if root.is_object() {
                root["steering"] = section;
            }
        })?;
        // `write_config` cannot refuse, so the refusal is here: a root that
        // is not an object was left untouched above, and saying nothing
        // would leave the user believing a key is stored that is not.
        if self.steering_key().is_some() != key.trim().is_empty() {
            return Ok(());
        }
        Err(std::io::Error::other(format!(
            "could not store the key: {} is not a JSON object",
            self.config_path().display()
        )))
    }

    /// Read, change, write back owner-only and atomically. The file holds
    /// API keys, and a reader in the middle of a rename sees one or the
    /// other whole.
    fn write_config(&self, change: impl FnOnce(&mut serde_json::Value)) -> std::io::Result<()> {
        self.ensure_home()?;
        let path = self.config_path();
        let mut root: serde_json::Value = std::fs::read_to_string(&path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_else(|| serde_json::json!({}));
        change(&mut root);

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

    /// Whether the user took Delias's row out of Claude Code
    /// (`setup --claude-indicator false`), which install and doctor respect.
    pub fn claude_indicator_off(&self) -> bool {
        std::fs::read_to_string(self.config_path())
            .ok()
            .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
            .is_some_and(|v| v["claude_indicator"] == false)
    }

    pub fn save_claude_indicator(&self, on: bool) -> std::io::Result<()> {
        self.write_config(|root| {
            if root.is_object() {
                root["claude_indicator"] = serde_json::json!(on);
            }
        })
    }

    pub fn pid_path(&self) -> PathBuf {
        self.home.join("deliasd.pid")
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

    /// Ensure ~/.delias exists with owner-only permissions.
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
