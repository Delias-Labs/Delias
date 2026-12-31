//! What Unix and Windows each do in their own way. Everything else in Delias
//! asks here and does not know which system it runs on.

#[cfg(unix)]
#[path = "os/unix.rs"]
mod system;
#[cfg(windows)]
#[path = "os/windows.rs"]
mod system;

pub use system::*;

/// Names and values, byte for byte: a path need not be UTF-8.
pub type Env = Vec<(std::ffi::OsString, std::ffi::OsString)>;

/// A process: its parent, when it started, in the system's own words, and
/// whether it is a shell or a wrapper that runs another program, which an
/// agent never is.
pub type Seen = (u32, String, bool);

const STEPPED_OVER: [&str; 18] = [
    "sh",
    "bash",
    "zsh",
    "dash",
    "fish",
    "ksh",
    "mksh",
    "tcsh",
    "csh",
    "nu",
    "pwsh",
    "powershell",
    "cmd",
    "env",
    "nice",
    "nohup",
    "timeout",
    "xargs",
];

/// A text that a person may have saved, whatever they did it with: on Windows
/// some programs begin one with a mark, which is no part of it, and its own
/// PowerShell writes UTF-16.
pub fn read_text(path: &std::path::Path) -> std::io::Result<String> {
    let bytes = std::fs::read(path)?;
    let text = match bytes.strip_prefix(&[0xff, 0xfe]) {
        Some(wide) => {
            let units = wide
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]));
            String::from_utf16(&units.collect::<Vec<_>>()).ok()
        }
        None => String::from_utf8(bytes).ok(),
    }
    .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidData, "not UTF-8 text"))?;
    Ok(text.trim_start_matches('\u{feff}').into())
}

/// `path` in `base`, written with `/` and spelled as this system spells it.
#[cfg(test)]
pub fn under(base: &std::path::Path, path: &str) -> String {
    let whole: std::path::PathBuf = base.join(path).components().collect();
    whole.to_string_lossy().into_owned()
}
