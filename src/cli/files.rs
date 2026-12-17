//! Config files another program owns: read whole, written aside and renamed.

use anyhow::{Context, Result};
use serde_json::json;

/// Write beside the target and rename: a crash mid-write must not eat a config
/// file the user depends on.
pub(super) fn write_atomic(path: &std::path::Path, value: &serde_json::Value) -> Result<()> {
    write_text_atomic(path, &serde_json::to_string_pretty(value)?)
}

pub(super) fn write_text_atomic(path: &std::path::Path, text: &str) -> Result<()> {
    // A settings file linked from a dotfiles repo is written where it lives:
    // renaming over the link would leave the repo's copy behind.
    let path = &std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("delias-tmp");
    std::fs::write(&tmp, text)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    }
    std::fs::rename(&tmp, path)?;
    Ok(())
}

pub(super) fn read_json(path: &std::path::Path) -> Result<serde_json::Value> {
    match std::fs::read_to_string(path) {
        Ok(s) if s.trim().is_empty() => Ok(json!({})),
        Ok(s) => serde_json::from_str(&s)
            .with_context(|| format!("{} is not valid JSON", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(json!({})),
        Err(e) => Err(e.into()),
    }
}

/// A file's text, or nothing when it does not exist yet.
pub(super) fn read_or_empty(path: &std::path::Path) -> Result<String> {
    match std::fs::read_to_string(path) {
        Ok(s) => Ok(s),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(e.into()),
    }
}
