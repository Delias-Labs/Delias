use std::path::PathBuf;

pub const DEFAULT_PORT: u16 = 5757;

#[derive(Clone, Debug)]
pub struct Config {
    pub home: PathBuf,
    pub port: u16,
}

impl Config {
    pub fn load() -> Self {
        let home = std::env::var_os("DELIAS_HOME").map_or_else(
            || {
                crate::os::home()
                    .expect("no home directory")
                    .join(".delias")
            },
            PathBuf::from,
        );
        // The daemon does not stay in the folder it was started from.
        let home = std::path::absolute(&home).unwrap_or(home);
        let port = std::env::var("DELIAS_PORT")
            .ok()
            .and_then(|p| p.parse().ok())
            .unwrap_or(DEFAULT_PORT);
        Self { home, port }
    }

    /// The home as a request names it: the same before it is made and after,
    /// whatever links lead to it.
    pub fn home_id(&self) -> String {
        let home = crate::os::real(&self.home).map_or_else(
            |_| crate::project::once_at(&self.home),
            |home| home.to_string_lossy().into_owned(),
        );
        crate::api_client::encode(&home)
    }

    pub fn db_path(&self) -> PathBuf {
        self.home.join("delias.db")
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
    ///
    /// An error when the file cannot be read. Its `extraction` alone may be one
    /// nobody can read (`Err` inside): edited by hand, perhaps, and with a key
    /// in it. `delias setup --key` replaces that.
    pub fn saved_compute(&self) -> std::io::Result<Option<Result<crate::llm::Compute, String>>> {
        let said = self.whole()?["extraction"].take();
        let read = |said| {
            serde_json::from_value(said).map_err(|_| {
                format!(
                    "{} says what extracts in a way Delias cannot read (\"extraction\"), so \
                     nothing was chosen in its place. Correct it there, or replace it: \
                     delias setup --key <KEY>",
                    self.config_path().display()
                )
            })
        };
        Ok((!said.is_null()).then(|| read(said)))
    }

    pub fn save_compute(&self, compute: &crate::llm::Compute) -> std::io::Result<()> {
        self.write_config(|root| {
            root["extraction"] = serde_json::to_value(compute).unwrap_or_default();
        })
    }

    /// What the user said about extracting through their Claude Code
    /// (`setup --claude-code`): yes, whatever it is signed in with; no; or
    /// nothing. A Claude Code that `install` chose, or whose model was picked
    /// on a plan, is saved as the extraction model and nothing more.
    pub fn claude_code(&self) -> Option<bool> {
        self.flag("claude_code")
    }

    /// Keep a no. A Claude Code saved as the extraction model goes with it; a
    /// key saved there is left alone.
    pub fn refuse_claude_code(&self) -> std::io::Result<()> {
        self.write_config(|root| {
            root["claude_code"] = serde_json::json!(false);
            if root["extraction"]["provider"] == "claude_code"
                && let Some(root) = root.as_object_mut()
            {
                root.remove("extraction");
            }
        })
    }

    /// Save Claude Code as what extracts, which ends an earlier no. `yes`: the
    /// user said to use it whatever it is signed in with. `seen`: they were
    /// there to read that it was chosen.
    pub fn save_claude_code(
        &self,
        compute: &crate::llm::Compute,
        yes: bool,
        seen: bool,
    ) -> std::io::Result<()> {
        self.write_config(|root| {
            root["extraction"] = serde_json::to_value(compute).unwrap_or_default();
            root["claude_code_unseen"] = serde_json::json!(!seen);
            if yes {
                root["claude_code"] = serde_json::json!(true);
            } else if root["claude_code"] == false {
                root["claude_code"].take();
            }
        })
    }

    /// Whether Claude Code was chosen with nobody there to read it: the user
    /// is then told in a session.
    pub fn claude_code_unseen(&self) -> bool {
        self.flag("claude_code_unseen") == Some(true)
    }

    fn flag(&self, name: &str) -> Option<bool> {
        self.read()[name].as_bool()
    }

    /// The whole file; `Null` when it is not there or cannot be read.
    fn read(&self) -> serde_json::Value {
        self.whole().unwrap_or_default()
    }

    /// The whole file, `Null` only when it is not there or is empty: what the
    /// user chose in one that cannot be read is not known, and not nothing.
    fn whole(&self) -> std::io::Result<serde_json::Value> {
        let path = self.config_path();
        let read = match crate::os::read_text(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(serde_json::Value::Null);
            }
            Ok(raw) if raw.trim().is_empty() => return Ok(serde_json::Value::Null),
            raw => raw.and_then(|raw| match serde_json::from_str(&raw)? {
                root @ serde_json::Value::Object(_) => Ok(root),
                _ => Err(std::io::Error::other("it is not a JSON object")),
            }),
        };
        read.map_err(|e| {
            let why = format!("Delias cannot read {}: {e}", path.display());
            std::io::Error::new(e.kind(), why)
        })
    }

    /// The key for the optional decision model that answers the steering
    /// question. Deliberately not found in the environment the way an
    /// extraction key is: that key belongs to the provider the user already
    /// chose, and this one would be a second service receiving their
    /// conversations. It is set by hand or it does not exist.
    pub fn steering_key(&self) -> Option<String> {
        let key = self.read().pointer("/steering/key")?.as_str()?.to_string();
        (!key.is_empty()).then_some(key)
    }

    /// Which decision model to ask; the provider's own default unless the
    /// user named one.
    pub fn steering_model(&self) -> String {
        self.read()
            .pointer("/steering/model")
            .and_then(|m| m.as_str())
            .filter(|m| !m.is_empty())
            .unwrap_or("jev-latest")
            .to_string()
    }

    /// Whether the user took Delias out of Codex's footer
    /// (`setup --codex-statusline false`), which install and doctor respect.
    pub fn codex_statusline_off(&self) -> bool {
        self.flag("codex_statusline") == Some(false)
    }

    /// Keep the user's yes or no to one of Delias's rows on screen
    /// (`claude_indicator`, `codex_statusline`).
    pub fn save_flag(&self, name: &str, on: bool) -> std::io::Result<()> {
        self.write_config(|root| root[name] = serde_json::json!(on))
    }

    pub fn save_steering(&self, key: &str, model: Option<&str>) -> std::io::Result<()> {
        self.write_config(|root| {
            // Replaced whole rather than indexed into: a hand-edited file
            // whose `steering` is a string would otherwise panic the command
            // that is trying to fix it.
            let mut section = root
                .get("steering")
                .filter(|s| s.is_object())
                .cloned()
                .unwrap_or_else(|| serde_json::json!({}));
            section["key"] = serde_json::json!(key);
            if let Some(model) = model {
                section["model"] = serde_json::json!(model);
            }
            root["steering"] = section;
        })
    }

    /// Read, change, write back owner-only and atomically. The file holds
    /// API keys, and a reader in the middle of a rename sees one or the
    /// other whole.
    ///
    /// A file that is there and is no JSON object is refused, not replaced:
    /// it is one edited by hand, and a key in it would go with it.
    fn write_config(&self, change: impl FnOnce(&mut serde_json::Value)) -> std::io::Result<()> {
        self.ensure_home()?;
        let path = self.config_path();
        let mut root = match self.whole()? {
            serde_json::Value::Null => serde_json::json!({}),
            root => root,
        };
        change(&mut root);

        // Holds an API key, so it is written owner-only and atomically.
        let tmp = path.with_extension("tmp");
        let text = serde_json::to_string_pretty(&root)?;
        std::io::Write::write_all(&mut crate::os::private_file(&tmp)?, text.as_bytes())?;
        crate::os::replace(&tmp, &path)
    }

    /// Whether the user took Delias's row out of Claude Code
    /// (`setup --claude-indicator false`), which install and doctor respect.
    pub fn claude_indicator_off(&self) -> bool {
        self.flag("claude_indicator") == Some(false)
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
            .unwrap_or_else(|| {
                crate::os::home()
                    .expect("no home directory")
                    .join(".claude")
            })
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
            None => crate::os::home()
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
            .unwrap_or_else(|| crate::os::home().expect("no home directory").join(".codex"))
    }

    /// Ensure ~/.delias exists with owner-only permissions.
    pub fn ensure_home(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.home)?;
        crate::os::owner_only(&self.home)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The client of the first `delias install` names the home before anybody
    /// has made it, and the daemon it starts names it after.
    #[test]
    fn a_home_has_one_name_before_it_is_made_and_after() {
        let base = crate::store::scratch("delias-home-id");
        std::fs::create_dir(base.join("there")).unwrap();
        let mut homes = vec![base.join("a"), base.join("not/yet/b"), base.join("there")];
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(base.join("there"), base.join("link")).unwrap();
            homes.extend([base.join("link/c"), base.join("link")]);
            homes.push(base.join("there/../link/d"));
        }
        #[cfg(windows)]
        {
            let spelled = base.to_str().unwrap().to_lowercase().replace('\\', "/");
            homes.push(PathBuf::from(spelled).join("e"));
        }
        for home in homes {
            let config = Config { home, port: 1 };
            let before = config.home_id();
            std::fs::create_dir_all(&config.home).unwrap();
            assert_eq!(before, config.home_id(), "{}", config.home.display());
        }
    }
}
