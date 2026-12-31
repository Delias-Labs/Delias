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

/// What the disk says of a file or a folder, with the number it keeps when it
/// is renamed: by one look, so that both are of the same file.
pub struct Stat {
    meta: std::fs::Metadata,
    pub number: u64,
}

impl std::ops::Deref for Stat {
    type Target = std::fs::Metadata;

    fn deref(&self) -> &Self::Target {
        &self.meta
    }
}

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
    let wide = |unit: fn([u8; 2]) -> u16| {
        let units = bytes.chunks_exact(2).map(|c| unit([c[0], c[1]]));
        String::from_utf16(&units.collect::<Vec<_>>()).ok()
    };
    let text = match bytes[..] {
        [0xff, 0xfe, ..] => wide(u16::from_le_bytes),
        [0xfe, 0xff, ..] => wide(u16::from_be_bytes),
        _ => String::from_utf8(bytes).ok(),
    }
    .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidData, "not UTF-8 text"))?;
    Ok(text.trim_start_matches('\u{feff}').into())
}

/// The real name of a path that somebody else gave, such as an agent, a web
/// page, a transcript or a `.git` file. The path itself where the disk does not
/// know it, or may not be asked, and then without a `..` that leads out of it.
/// `real` is for what is ours, and for what the user names in a command.
pub fn canonical(path: &std::path::Path) -> std::path::PathBuf {
    let known = match may_look(path) {
        true => real(path).ok(),
        // Not `/home/jo/app`, a project from another system.
        false if path.is_absolute() => std::path::absolute(path).ok(),
        false => None,
    };
    known.unwrap_or_else(|| path.to_path_buf())
}

/// A folder's name as Windows writes it, also of one that is gone: for `C:\app`
/// git says `C:/app`, Git Bash `/c/app`, some editors `c:\app`, and Windows
/// itself at times `\\?\C:\app`. For `\\server\share` git says `//server/share`.
pub fn spelled(name: &str) -> String {
    match name.as_bytes() {
        _ if cfg!(unix) => name.into(),
        [b'/', b'/', ..] => name.replace('/', "\\"),
        [b'\\', b'\\', b'?', b'\\', _, b':', ..] => spelled(&name[4..]),
        [b'/', drive, b'/', ..] | [drive, b':', b'/' | b'\\', ..]
            if drive.is_ascii_alphabetic() =>
        {
            let drive = drive.to_ascii_uppercase() as char;
            format!("{drive}:{}", name[2..].replace('/', "\\"))
        }
        _ => name.into(),
    }
}

/// `path` in `base`, written with `/` and spelled as this system spells it.
#[cfg(test)]
pub fn under(base: &std::path::Path, path: &str) -> String {
    let whole: std::path::PathBuf = base.join(path).components().collect();
    whole.to_string_lossy().into_owned()
}
