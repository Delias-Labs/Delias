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
