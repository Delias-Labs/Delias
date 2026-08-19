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

    pub fn pid_path(&self) -> PathBuf {
        self.home.join("noesisd.pid")
    }

    pub fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    pub fn claude_projects_dir() -> PathBuf {
        dirs::home_dir().expect("no home directory").join(".claude/projects")
    }

    pub fn claude_settings_path() -> PathBuf {
        dirs::home_dir().expect("no home directory").join(".claude/settings.json")
    }

    /// Claude Code's user-scope config, where MCP servers are registered.
    pub fn claude_json_path() -> PathBuf {
        dirs::home_dir().expect("no home directory").join(".claude.json")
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
