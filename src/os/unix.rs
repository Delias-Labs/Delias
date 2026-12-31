use super::{Env, Seen, runs_others};
use std::io;
use std::os::unix::fs::MetadataExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};

pub use dirs::{config_dir, home_dir as home};
#[cfg(test)]
pub use std::os::unix::fs::symlink as link;
pub use std::os::unix::process::parent_id;

/// The process with this number; the outer `None` where the system cannot say.
pub fn seen(pid: u32) -> Option<Option<Seen>> {
    Some(ps_line(&ps(pid, &[])?))
}

/// `ps -o ppid=,lstart=,comm=` for one pid, its locale and time zone fixed:
/// `lstart` is written in LC_TIME and TZ, and a hook inherits the agent's
/// whole environment where an MCP server is given little of it, so left to
/// them the two would write one start time differently. `env` is the
/// environment it is run from, for the test.
fn ps(pid: u32, env: &[(&str, &str)]) -> Option<String> {
    let out = std::process::Command::new("ps")
        .envs(env.iter().copied())
        .env("LC_ALL", "C")
        .env("TZ", "UTC0")
        .args(["-o", "ppid=,lstart=,comm=", "-p", &pid.to_string()])
        .output()
        .ok()?;
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// One `ps -o ppid=,lstart=,comm=` line; the start time is five words in the
/// C locale.
fn ps_line(line: &str) -> Option<Seen> {
    let mut words = line.split_whitespace();
    let ppid = words.next()?.parse().ok()?;
    let started: Vec<&str> = words.by_ref().take(5).collect();
    let command = words.collect::<Vec<_>>().join(" ");
    let name = command.rsplit('/').next()?.trim_start_matches('-');
    (started.len() == 5 && !name.is_empty()).then(|| Seen {
        parent: ppid,
        started: started.join(" "),
        // What npx calls itself: "npm exec delias".
        shell: runs_others(name) || command.starts_with("npm exec"),
    })
}

fn variable(entry: &[u8]) -> Option<(std::ffi::OsString, std::ffi::OsString)> {
    use std::os::unix::ffi::OsStringExt;
    let at = entry.iter().position(|b| *b == b'=')?;
    let of = |bytes: &[u8]| std::ffi::OsString::from_vec(bytes.to_vec());
    Some((of(&entry[..at]), of(&entry[at + 1..])))
}

/// The command line and the environment of a process of this user's; `None`
/// where the system does not show both.
#[cfg(target_os = "linux")]
pub fn process(pid: u32) -> Option<(String, Env)> {
    let read = |what| std::fs::read(format!("/proc/{pid}/{what}")).ok();
    let args = String::from_utf8_lossy(&read("cmdline")?).replace('\0', " ");
    let env = read("environ")?;
    let env: Env = env.split(|b| *b == 0).filter_map(variable).collect();
    Some((args, env)).filter(|(_, env)| !env.is_empty())
}

#[cfg(target_os = "macos")]
pub fn process(pid: u32) -> Option<(String, Env)> {
    let mut name = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid as i32];
    // As long as a command line and an environment may be together.
    let mut buf = vec![0u8; 1 << 20];
    let mut len = buf.len();
    // SAFETY: `name` and `buf` are valid for the lengths given with them.
    let failed = unsafe {
        libc::sysctl(
            name.as_mut_ptr(),
            name.len() as libc::c_uint,
            buf.as_mut_ptr().cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    if failed != 0 {
        return None;
    }
    // How many arguments, the program's path, zeros, the arguments, and the
    // environment up to an empty string.
    let (count, rest) = buf[..len].split_first_chunk::<4>()?;
    let path = rest.iter().position(|b| *b == 0)?;
    let zeros = rest[path..].iter().take_while(|b| **b == 0).count();
    let mut parts = rest[path + zeros..].split(|b| *b == 0);
    let args: Vec<_> = parts
        .by_ref()
        .take(i32::from_ne_bytes(*count) as usize)
        .map(String::from_utf8_lossy)
        .collect();
    let env: Env = parts
        .take_while(|v| !v.is_empty())
        .filter_map(variable)
        .collect();
    Some((args.join(" "), env)).filter(|(_, env)| !env.is_empty())
}

/// End a process that did not leave when asked.
pub fn end(pid: u32) {
    Command::new("kill").arg(pid.to_string()).status().ok();
}

/// Start a program that a signal to this one's group does not reach, with all
/// that it starts in a group of its own.
pub fn start_group(cmd: &mut Command) -> io::Result<(Child, Group)> {
    let child = cmd.process_group(0).spawn()?;
    let group = Group(child.id());
    Ok((child, group))
}

/// Start a program that outlives this one, whoever ends this one and how.
pub fn start_apart(cmd: &mut Command) -> io::Result<Child> {
    cmd.process_group(0).spawn()
}

/// Nothing a process started is ended with it here, once it is `apart`.
pub fn ends_with_agent() -> bool {
    false
}

pub fn may_start_apart() -> bool {
    true
}

/// A program and everything it started.
#[derive(Clone, PartialEq)]
pub struct Group(u32);

impl Group {
    pub fn kill(&self) {
        // SAFETY: a plain system call; a group already gone is an error ignored.
        unsafe {
            libc::killpg(self.0 as libc::pid_t, libc::SIGKILL);
        }
    }
}

/// Keep a file or a folder to its owner.
pub fn owner_only(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mode = if path.is_dir() { 0o700 } else { 0o600 };
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
}

/// A new folder that only its owner can open.
pub fn private_dir(dir: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new().mode(0o700).create(dir)
}

/// An empty file that only its owner can read, in place of what was there.
pub fn private_file(path: &Path) -> io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut it = std::fs::OpenOptions::new();
    it.write(true).truncate(true).mode(0o600);
    // `mode` is only of a new file, which needs no more: some disks refuse to
    // change it. An older one keeps its own.
    if let Ok(new) = it.create_new(true).open(path) {
        return Ok(new);
    }
    let file = it.create_new(false).create(true).open(path)?;
    owner_only(path)?;
    Ok(file)
}

/// The number a file or a folder keeps when it is renamed.
pub fn number(path: &Path) -> io::Result<u64> {
    Ok(std::fs::metadata(path)?.ino())
}

/// `number`, of an open file.
pub fn number_of(file: &std::fs::File) -> io::Result<u64> {
    Ok(file.metadata()?.ino())
}

/// A full path has one spelling here.
pub fn spelled(path: &str) -> String {
    path.to_string()
}

/// Do these name one folder, each made from a spelling of its path, or one
/// variable?
pub fn same_name(a: &str, b: &str) -> bool {
    a == b
}

/// Does another program hold this file for the moment? Nobody can here.
pub fn is_held(_: &io::Error) -> bool {
    false
}

/// `canonicalize`, as Windows needs more than that.
pub fn real(path: &Path) -> io::Result<PathBuf> {
    std::fs::canonicalize(path)
}

/// Held for as long as the file returned is open.
pub fn lock_dir(dir: &Path) -> io::Result<std::fs::File> {
    let dir = std::fs::File::open(dir)?;
    dir.lock()?;
    Ok(dir)
}

/// Make a name just put into `dir` survive a power cut.
pub fn flush_dir(dir: &Path) -> io::Result<()> {
    std::fs::File::open(dir)?.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A home such as `/home/jos\xe9` reaches the next daemon as it is.
    #[test]
    fn a_variable_that_is_not_utf_8_is_kept() {
        use std::os::unix::ffi::OsStrExt;
        let (name, value) = variable(b"HOME=/home/jos\xe9=1").unwrap();
        assert_eq!(name, "HOME");
        assert_eq!(value.as_bytes(), b"/home/jos\xe9=1");
    }

    #[test]
    fn a_shell_is_stepped_over_to_the_agent_above_it() {
        let codex = "81136 Tue Dec  1 15:58:26 2026     /usr/local/bin/codex";
        assert_eq!(
            ps_line(codex),
            Some(Seen {
                parent: 81136,
                started: "Tue Dec 1 15:58:26 2026".into(),
                shell: false,
            })
        );
        for shell in [
            "/bin/sh",
            "-zsh",
            "bash",
            "-tcsh",
            "/usr/bin/env",
            "nice",
            "pwsh",
            "npm exec @scope/delias install",
        ] {
            let line = format!("81138 Tue Dec  1 15:58:27 2026 {shell}");
            assert_eq!(ps_line(&line).map(|l| l.shell), Some(true), "{shell}");
        }
        assert_eq!(ps_line(""), None);
        assert_eq!(ps_line("81136 Tue Dec  1"), None);
    }

    /// A hook inherits the agent's whole environment and an MCP server little
    /// of it, so the start time they read must not depend on locale or zone.
    #[test]
    fn a_process_s_start_reads_the_same_in_any_locale_and_time_zone() {
        let me = std::process::id();
        let read = |env: &[(&str, &str)]| ps(me, env).and_then(|l| ps_line(&l)).map(|l| l.started);
        let plain = read(&[]).unwrap();
        for env in [
            &[("LC_TIME", "ja_JP.UTF-8"), ("TZ", "Asia/Tokyo")][..],
            &[("LC_ALL", "ja_JP.UTF-8"), ("TZ", "America/New_York")],
            &[("LANG", "de_DE.UTF-8"), ("TZ", "UTC")],
        ] {
            assert_eq!(read(env).as_deref(), Some(plain.as_str()), "{env:?}");
        }
        assert!(
            ps(1, &[("PATH", "/nonexistent")]).is_none(),
            "a ps that cannot run says nothing"
        );
    }
}
