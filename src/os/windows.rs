use super::{Env, STEPPED_OVER, Seen};
use std::ffi::OsString;
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use sysinfo::{Pid, Process, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
use windows_sys::Win32::Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation};
use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS;
use windows_sys::Win32::System::Threading::{
    CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW,
};

pub use std::env::home_dir;

/// What to take from the process with this number; the outer `None` where the
/// system cannot say, and so does not show this very process either.
fn look<T>(pid: u32, take: impl Fn(&Process) -> T) -> Option<Option<T>> {
    let what = ProcessRefreshKind::nothing()
        .with_cmd(UpdateKind::Always)
        .with_environ(UpdateKind::Always);
    let [pid, own] = [pid, std::process::id()].map(Pid::from_u32);
    let mut system = System::new();
    // `false`: told to drop the dead, it drops one that is asked for twice.
    system.refresh_processes_specifics(ProcessesToUpdate::Some(&[pid, own]), false, what);
    system.process(own)?;
    Some(system.process(pid).map(take))
}

/// The process with this number; the outer `None` where the system cannot say.
pub fn seen(pid: u32) -> Option<Option<Seen>> {
    let found = look(pid, |p| {
        let name = p.name().to_string_lossy().to_lowercase();
        // npx is a `node` like any other: its script says which.
        let npx = |arg: &OsString| arg.to_string_lossy().ends_with("npx-cli.js");
        let shell =
            STEPPED_OVER.contains(&name.trim_end_matches(".exe")) || p.cmd().iter().any(npx);
        let parent = p.parent().map_or(0, Pid::as_u32);
        (parent, p.start_time().to_string(), shell)
    })?;
    // 0 is the parent of one that has none, and Windows counts its idle time
    // under it.
    Some(found.filter(|_| pid != 0))
}

pub fn parent_id() -> u32 {
    seen(std::process::id()).flatten().map_or(0, |me| me.0)
}

/// The command line and the environment of a process of this user's; `None`
/// where the system does not show both.
pub fn process(pid: u32) -> Option<(String, Env)> {
    let (args, env) = look(pid, |p| {
        let args: Vec<_> = p.cmd().iter().map(|a| a.to_string_lossy()).collect();
        let entries = p
            .environ()
            .iter()
            .filter_map(|e| e.to_str()?.split_once('='));
        // `=C:=C:\...` is the shell's own note of a folder per drive.
        let env: Env = entries
            .filter(|(name, _)| !name.is_empty())
            .map(|(name, value)| (name.into(), value.into()))
            .collect();
        (args.join(" ").replacen(".exe ", " ", 1), env)
    })??;
    (!env.is_empty()).then_some((args, env))
}

/// End a process that did not leave when asked.
pub fn end(pid: u32) {
    look(pid, Process::kill);
}

/// Kill a program that `start_apart` started, with all it has started.
///
/// Known limit: what was started by one of them that has ended is not found.
pub fn kill_tree(pid: u32) {
    let mut kill = Command::new("taskkill");
    kill.args(["/T", "/F", "/PID", &pid.to_string()]);
    kill.creation_flags(CREATE_NO_WINDOW).output().ok();
}

/// Start a program that no Ctrl-C of the terminal's reaches, with no window of
/// its own, and out of the job that an agent ends its children by, where it
/// lets them leave.
///
/// Windows hands a child every handle that may be inherited, whatever its own
/// input and output are: the pipes of an agent's hook would stay open, and the
/// agent would wait for them.
pub fn start_apart(cmd: &mut Command) -> io::Result<Child> {
    for own in [
        io::stdin().as_raw_handle(),
        io::stdout().as_raw_handle(),
        io::stderr().as_raw_handle(),
    ] {
        // SAFETY: a plain system call; it refuses a handle that is none.
        unsafe { SetHandleInformation(own, HANDLE_FLAG_INHERIT, 0) };
    }
    let apart = CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP;
    cmd.creation_flags(apart | CREATE_BREAKAWAY_FROM_JOB)
        .spawn()
        .or_else(|_| cmd.creation_flags(apart).spawn())
}

/// The number a file or a folder keeps when it is renamed.
pub fn number(path: &Path) -> Option<u64> {
    let file = std::fs::OpenOptions::new()
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
        .ok()?;
    Some(winapi_util::file::information(&file).ok()?.file_index())
}

/// `canonicalize`, spelled as programs and people spell it: it answers
/// `\\?\C:\app`, and an agent says `C:\app` of the same folder.
pub fn real(path: &Path) -> io::Result<PathBuf> {
    let real = std::fs::canonicalize(path)?;
    let Some(plain) = real.to_str().and_then(|p| p.strip_prefix(r"\\?\")) else {
        return Ok(real);
    };
    Ok(match plain.strip_prefix(r"UNC\") {
        Some(share) => format!(r"\\{share}").into(),
        None => plain.into(),
    })
}

/// Not AppData: what an app from the Store starts sees a private copy of it,
/// and a store's key put there would be missing for everyone else.
pub fn config_dir() -> Option<PathBuf> {
    Some(home_dir()?.join(".config"))
}

/// Held for as long as the file returned is open. A folder cannot be opened
/// here, so a file in it stands for it.
pub fn lock_dir(dir: &Path) -> io::Result<std::fs::File> {
    let mut it = std::fs::OpenOptions::new();
    let file = it.create(true).truncate(false).write(true);
    let file = file.open(dir.join("delias.lock"))?;
    file.lock()?;
    Ok(file)
}

/// A symbolic link, which here is of one kind for folders and another for files.
#[cfg(test)]
pub fn link(to: impl AsRef<Path>, at: impl AsRef<Path>) -> io::Result<()> {
    match to.as_ref().is_dir() {
        true => std::os::windows::fs::symlink_dir(to, at),
        false => std::os::windows::fs::symlink_file(to, at),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Stdio;

    #[test]
    fn a_shell_is_stepped_over_and_a_process_that_ended_is_gone() {
        let mut shell = Command::new("cmd")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        // Not closed by `wait`, which would end it too.
        let _open = shell.stdin.take();
        let (parent, _, stepped_over) = seen(shell.id()).flatten().unwrap();
        assert_eq!((parent, stepped_over), (std::process::id(), true));
        assert_eq!(parent_id(), seen(parent).flatten().unwrap().0);
        end(shell.id());
        shell.wait().unwrap();
        assert_eq!(seen(shell.id()), Some(None));
        assert_eq!(seen(0), Some(None));
    }

    #[test]
    fn npx_is_stepped_over_and_another_script_is_not() {
        for (script, wrapper) in [("npx-cli.js", true), ("server.js", false)] {
            let mut node = Command::new("findstr")
                .arg(script)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .spawn()
                .unwrap();
            let (_, _, stepped_over) = seen(node.id()).flatten().unwrap();
            node.kill().unwrap();
            node.wait().unwrap();
            assert_eq!(stepped_over, wrapper, "{script}");
        }
    }

    #[test]
    fn a_path_is_spelled_as_people_spell_it() {
        let dir = crate::store::scratch("delias-spelling");
        std::fs::create_dir(dir.join("Work")).unwrap();
        let found = real(&dir.join("WORK")).unwrap();
        let found = found.to_string_lossy();
        assert!(
            found.ends_with(r"\Work") && !found.starts_with(r"\\"),
            "{found}"
        );
    }

    #[test]
    fn a_program_is_killed_with_all_it_started() {
        let mut cmd = Command::new("cmd");
        cmd.args(["/c", "ping -n 60 127.0.0.1"])
            .stdout(Stdio::piped());
        let begun = std::time::Instant::now();
        let mut child = start_apart(&mut cmd).unwrap();
        let mut out = child.stdout.take().unwrap();
        // The first words of `ping`: it runs.
        io::Read::read_exact(&mut out, &mut [0; 8]).unwrap();
        kill_tree(child.id());
        child.wait().unwrap();
        // The pipe is closed by the last process that holds it.
        io::Read::read_to_end(&mut out, &mut Vec::new()).unwrap();
        assert!(begun.elapsed().as_secs() < 30, "`ping` went on to its end");
    }
}
