//! What Unix and Windows each do in their own way: processes, the number of a
//! file, the lock on a folder, the spelling of a path. Everything else in
//! Delias asks here and does not know which system it runs on.

#[cfg(unix)]
#[path = "os/unix.rs"]
mod system;
#[cfg(windows)]
#[path = "os/windows.rs"]
mod system;

pub use system::*;

/// Names and values, byte for byte: a path need not be UTF-8.
pub type Env = Vec<(std::ffi::OsString, std::ffi::OsString)>;

/// What tells one process from another, and whose child it is.
#[derive(Debug, PartialEq)]
pub struct Seen {
    pub parent: u32,
    /// When it started, in the system's own words: only ever compared.
    pub started: String,
    /// A shell or a wrapper that runs another program, which an agent never is.
    pub shell: bool,
}

/// A text that a person may have written or saved, whatever they did it with:
/// on Windows some programs begin one with a mark, which is no part of it, and
/// its own PowerShell writes UTF-16.
pub fn read_text(path: &std::path::Path) -> std::io::Result<String> {
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(&mut open(path)?, &mut bytes)?;
    text(bytes)
}

/// A file to read. One that another program holds for the moment, as a scanner
/// or a backup does on Windows, is waited for, up to half a second.
pub fn open(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    waiting(is_held, || std::fs::File::open(path))
}

/// Put the file `new` in the place of `path`, waiting as `open` does, or take
/// `new` away. Windows says of one that is held that it may not be replaced.
pub fn replace(new: &std::path::Path, path: &std::path::Path) -> std::io::Result<()> {
    let denied = |e: &std::io::Error| e.kind() == std::io::ErrorKind::PermissionDenied;
    let held = |e: &std::io::Error| is_held(e) || cfg!(windows) && denied(e);
    waiting(held, || std::fs::rename(new, path)).inspect_err(|_| {
        std::fs::remove_file(new).ok();
    })
}

fn waiting<T>(
    held: impl Fn(&std::io::Error) -> bool,
    mut once: impl FnMut() -> std::io::Result<T>,
) -> std::io::Result<T> {
    for _ in 0..10 {
        match once() {
            Err(e) if held(&e) => std::thread::sleep(std::time::Duration::from_millis(50)),
            done => return done,
        }
    }
    once()
}

/// `read_text`, of what was read already.
pub fn text(bytes: Vec<u8>) -> std::io::Result<String> {
    let text = match bytes.strip_prefix(&[0xff, 0xfe]) {
        Some(wide) => {
            let wide = wide
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]));
            String::from_utf16(&wide.collect::<Vec<_>>()).ok()
        }
        None => String::from_utf8(bytes).ok(),
    }
    .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidData, "not UTF-8 text"))?;
    Ok(text.trim_start_matches('\u{feff}').into())
}

/// Is a program of this name one that only runs others?
fn runs_others(name: &str) -> bool {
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
    STEPPED_OVER.contains(&name)
}

/// `path` in `base`, written with `/` and spelled as this system spells it.
#[cfg(test)]
pub fn under(base: &std::path::Path, path: &str) -> String {
    let whole: std::path::PathBuf = base.join(path).components().collect();
    whole.to_string_lossy().into_owned()
}
