use super::{Env, Seen, runs_others};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsHandle, AsRawHandle, FromRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::Arc;
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
use windows_sys::Win32::Foundation::{HANDLE, HANDLE_FLAG_INHERIT, SetHandleInformation};
use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS;
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_BREAKAWAY_OK,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    QueryInformationJobObject, SetInformationJobObject, TerminateJobObject,
};
use windows_sys::Win32::System::Threading::{
    CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW, TerminateProcess,
};

/// The outer `None` where the system cannot say: it does not show this very
/// process either.
fn look<T>(
    pid: u32,
    what: ProcessRefreshKind,
    take: impl Fn(&sysinfo::Process) -> T,
) -> Option<Option<T>> {
    let (pid, own) = (Pid::from_u32(pid), Pid::from_u32(std::process::id()));
    // One that is asked for twice is dropped.
    let asked = &[pid, own][usize::from(pid == own)..];
    let mut system = System::new();
    system.refresh_processes_specifics(ProcessesToUpdate::Some(asked), true, what);
    system.process(own)?;
    Some(system.process(pid).map(take))
}

/// The process with this number; the outer `None` where the system cannot say.
pub fn seen(pid: u32) -> Option<Option<Seen>> {
    // The number of no process: Windows counts its idle time under it.
    if pid == 0 {
        return Some(None);
    }
    let what = ProcessRefreshKind::nothing;
    let found = look(pid, what().with_cmd(UpdateKind::Always), |p| {
        let name = p.name().to_string_lossy().to_lowercase();
        // npx, and `npm exec`, are a `node` with a script of this name.
        let npm = |a: &std::ffi::OsString| {
            let script = Path::new(a);
            script.ends_with("npm/bin/npx-cli.js") || script.ends_with("npm/bin/npm-cli.js")
        };
        let shell = runs_others(name.trim_end_matches(".exe")) || p.cmd().iter().any(npm);
        (p.parent().map(Pid::as_u32), p.start_time(), shell)
    })?;
    // The system tells no start time of a process that may not be opened.
    if matches!(found, Some((_, 0, _))) {
        return None;
    }
    Some(found.map(|(parent, started, shell)| {
        Seen {
            // Windows keeps the number of a parent that is gone, and may have
            // given it to a later process since.
            parent: parent
                .filter(|p| {
                    let parent = look(*p, what(), |p| p.start_time()).flatten();
                    parent.is_some_and(|s| s <= started)
                })
                .unwrap_or(0),
            started: started.to_string(),
            shell,
        }
    }))
}

pub fn parent_id() -> u32 {
    seen(std::process::id()).flatten().map_or(0, |me| me.parent)
}

/// The command line and the environment of a process of this user's; `None`
/// where the system does not show both.
pub fn process(pid: u32) -> Option<(String, Env)> {
    let what = ProcessRefreshKind::nothing()
        .with_cmd(UpdateKind::Always)
        .with_environ(UpdateKind::Always);
    let (args, env) = look(pid, what, |p| {
        let mut args = p.cmd().iter().map(|a| a.to_string_lossy().into_owned());
        let program = args.next().unwrap_or_default();
        let args: Vec<_> = std::iter::once(program.trim_end_matches(".exe").to_string())
            .chain(args)
            .collect();
        let env: Env = p
            .environ()
            .iter()
            .filter_map(|entry| {
                let (name, value) = entry.to_str()?.split_once('=')?;
                // `=C:=C:\...`, the shell's own note of a folder per drive.
                (!name.is_empty()).then(|| (name.into(), value.into()))
            })
            .collect();
        (args.join(" "), env)
    })
    .flatten()?;
    (!env.is_empty()).then_some((args, env))
}

/// End a process that did not leave when asked.
pub fn end(pid: u32) {
    look(pid, ProcessRefreshKind::nothing(), |p| p.kill());
}

/// No Ctrl-C of the terminal's, and no window of its own.
const APART: u32 = CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP;

/// Start a program that a signal to this one's group does not reach, with all
/// that it starts in a group of its own.
pub fn start_group(cmd: &mut Command) -> io::Result<(Child, Group)> {
    let mut child = cmd.creation_flags(APART).spawn()?;
    let group = Group::of(&child).inspect_err(|_| drop(child.kill()))?;
    Ok((child, group))
}

/// Start a program that outlives this one, whoever ends this one and how.
///
/// Windows hands a child every handle that may be inherited, whatever its own
/// input and output are: the pipes of an agent's hook would stay open, and the
/// agent would wait for them. And an agent ends what its hook or its server
/// started with it, unless that may leave (Codex lets no server's child).
pub fn start_apart(cmd: &mut Command) -> io::Result<Child> {
    let (stdin, stdout, stderr) = (io::stdin(), io::stdout(), io::stderr());
    for own in [
        stdin.as_raw_handle(),
        stdout.as_raw_handle(),
        stderr.as_raw_handle(),
    ] {
        // SAFETY: a plain system call; it refuses a handle that is none.
        unsafe { SetHandleInformation(own as HANDLE, HANDLE_FLAG_INHERIT, 0) };
    }
    cmd.creation_flags(APART | CREATE_BREAKAWAY_FROM_JOB)
        .spawn()
        .or_else(|_| cmd.creation_flags(APART).spawn())
}

/// The limits of what holds this process, a job, if one does.
fn held() -> Option<u32> {
    // SAFETY: the limits are a plain structure of the size given with it.
    unsafe {
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        let said = QueryInformationJobObject(
            std::ptr::null_mut(),
            JobObjectExtendedLimitInformation,
            (&raw mut limits).cast(),
            size_of_val(&limits) as u32,
            std::ptr::null_mut(),
        );
        (said != 0).then_some(limits.BasicLimitInformation.LimitFlags)
    }
}

/// Will this process be ended with the agent it was started by?
pub fn ends_with_agent() -> bool {
    held().is_some_and(|limits| limits & JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE != 0)
}

/// Can what this process starts go on after that agent?
pub fn may_start_apart() -> bool {
    let leaves = JOB_OBJECT_LIMIT_BREAKAWAY_OK | JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK;
    !ends_with_agent() || held().is_some_and(|limits| limits & leaves != 0)
}

/// A job with a program and everything it started, and that program: Windows
/// may refuse to put it into the job, where a job that holds this process is of
/// a kind that takes none within it. They end with the last of its clones, so
/// also where this process is killed.
#[derive(Clone)]
pub struct Group(Arc<(OwnedHandle, OwnedHandle)>);

impl Group {
    /// Known limit: what the program starts before it is in the job, in its
    /// first instant, does not end with the group.
    fn of(child: &Child) -> io::Result<Self> {
        let group = Self::around(child)?;
        // SAFETY: both are open for as long as the group lives. A program that
        // has already ended is in no job, and needs none.
        unsafe { AssignProcessToJobObject(group.job(), child.as_raw_handle() as HANDLE) };
        Ok(group)
    }

    fn around(child: &Child) -> io::Result<Self> {
        let program = child.as_handle().try_clone_to_owned()?;
        // SAFETY: the job is made here and owned at once; the limits are a
        // plain structure of the size given with it.
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job.is_null() {
                return Err(io::Error::last_os_error());
            }
            let job = OwnedHandle::from_raw_handle(job);
            let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            SetInformationJobObject(
                job.as_raw_handle() as HANDLE,
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of_val(&limits) as u32,
            );
            Ok(Self(Arc::new((job, program))))
        }
    }

    fn job(&self) -> HANDLE {
        self.0.0.as_raw_handle() as HANDLE
    }

    pub fn kill(&self) {
        // SAFETY: both are open for as long as this value lives.
        unsafe {
            TerminateJobObject(self.job(), 1);
            TerminateProcess(self.0.1.as_raw_handle() as HANDLE, 1);
        }
    }
}

impl PartialEq for Group {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

/// Keep a file or a folder, with all that is in it, to its owner. In the user's
/// own folder too: a second profile's may be anywhere.
pub fn owner_only(path: &Path) -> io::Result<()> {
    let path = std::fs::canonicalize(path)?;
    // Such as a FAT disk, which keeps no rights. What was asked for is done.
    if let Err(e) = give_to_owner(&path) {
        let path = path.display();
        eprintln!("· other users of this computer may be able to read {path}: {e}");
    }
    Ok(())
}

fn give_to_owner(path: &Path) -> io::Result<()> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Authorization::{
        ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
        SE_FILE_OBJECT, SetNamedSecurityInfoW,
    };
    use windows_sys::Win32::Security::{
        DACL_SECURITY_INFORMATION, GetSecurityDescriptorDacl, GetTokenInformation,
        PROTECTED_DACL_SECURITY_INFORMATION, TOKEN_QUERY, TOKEN_USER, TokenUser,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    let done = |ok: i32| match ok {
        0 => Err(io::Error::last_os_error()),
        _ => Ok(()),
    };
    let wide = |text: &std::ffi::OsStr| -> Vec<u16> {
        std::os::windows::ffi::OsStrExt::encode_wide(text)
            .chain([0])
            .collect()
    };
    // SAFETY: each buffer is as long as is said with it, and what the system
    // hands out is freed once and not used after.
    unsafe {
        let mut token = std::ptr::null_mut();
        done(OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_QUERY,
            &mut token,
        ))?;
        let token = OwnedHandle::from_raw_handle(token);
        // The user's name in the system is at most 68 bytes, after 16 of these.
        let (mut user, mut long) = ([0u64; 16], 0);
        done(GetTokenInformation(
            token.as_raw_handle() as HANDLE,
            TokenUser,
            user.as_mut_ptr().cast(),
            size_of_val(&user) as u32,
            &mut long,
        ))?;
        // Not "the owner": what an administrator makes belongs to them all.
        let mut name = std::ptr::null_mut();
        let sid = (*user.as_ptr().cast::<TOKEN_USER>()).User.Sid;
        done(ConvertSidToStringSidW(sid, &mut name))?;
        let long = (0..).take_while(|at| *name.add(*at) != 0).count();
        let me = String::from_utf16_lossy(std::slice::from_raw_parts(name, long));
        LocalFree(name.cast());
        // This user, the system and the administrators, as in a user's folder.
        let within = if path.is_dir() { "OICI" } else { "" };
        let rights = ["SY", "BA", &me].map(|who| format!("(A;{within};FA;;;{who})"));
        let rights = wide(format!("D:P{}", rights.concat()).as_ref());
        let mut made = std::ptr::null_mut();
        done(ConvertStringSecurityDescriptorToSecurityDescriptorW(
            rights.as_ptr(),
            1,
            &mut made,
            std::ptr::null_mut(),
        ))?;
        let (mut list, mut has, mut by_default) = (std::ptr::null_mut(), 0, 0);
        let read = done(GetSecurityDescriptorDacl(
            made,
            &mut has,
            &mut list,
            &mut by_default,
        ));
        // It passes the rights on to what is in the folder already, such as a
        // log begun before them.
        let path = wide(path.as_os_str());
        let set = read.and_then(|()| {
            match SetNamedSecurityInfoW(
                path.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                list,
                std::ptr::null(),
            ) {
                0 => Ok(()),
                code => Err(io::Error::from_raw_os_error(code as i32)),
            }
        });
        LocalFree(made);
        set
    }
}

/// A new folder that only its owner can open.
pub fn private_dir(dir: &Path) -> io::Result<()> {
    std::fs::create_dir(dir)?;
    owner_only(dir)
}

/// An empty file that only its owner can read, in place of what was there.
pub fn private_file(path: &Path) -> io::Result<std::fs::File> {
    // Nobody else has it open, nor opens it, before the rights are set.
    let mut it = std::fs::OpenOptions::new();
    let it = it.write(true).create(true).truncate(true).share_mode(0);
    let file = it.open(path)?;
    owner_only(path)?;
    Ok(file)
}

/// The number a file or a folder keeps when it is renamed.
pub fn number(path: &Path) -> io::Result<u64> {
    // Asking for no access: whoever holds it for itself does not hide it.
    let mut it = std::fs::OpenOptions::new();
    let it = it.access_mode(0).custom_flags(FILE_FLAG_BACKUP_SEMANTICS);
    number_of(&it.open(path)?)
}

/// `number`, of an open file.
pub fn number_of(file: &std::fs::File) -> io::Result<u64> {
    Ok(winapi_util::file::information(file)?.file_index())
}

/// A full path spelled as `real` spells it, for a folder that may be gone: git
/// writes `C:/app`, its shell `/c/app`, and some editors `c:\app`.
///
/// Known limit: a folder of another system with one letter for its first name,
/// such as `/d/app`, is taken for one on that drive.
pub fn spelled(path: &str) -> String {
    let mut own = path.replace('/', r"\");
    if let [b'\\', drive, b'\\', ..] = *own.as_bytes()
        && drive.is_ascii_alphabetic()
    {
        own = format!("{}:{}", drive as char, &own[2..]);
    }
    if !Path::new(&own).is_absolute() {
        return path.to_string();
    }
    own[..1].make_ascii_uppercase();
    own
}

/// Do these name one folder, each made from a spelling of its path, or one
/// variable? An editor names a drive `c:` where a terminal says `C:`.
pub fn same_name(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

/// Does another program hold this file, or a part of it, for the moment?
pub fn is_held(e: &io::Error) -> bool {
    let (sharing, lock) = (32, 33);
    matches!(e.raw_os_error(), Some(code) if code == sharing || code == lock)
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

/// Where agents keep their files too. Not what the system says of the user
/// signed in: a second profile has a home of its own.
pub fn home() -> Option<PathBuf> {
    std::env::home_dir()
}

/// Not AppData: what an app from the Store starts sees a private copy of it,
/// and a store's key put there would be missing for everyone else.
pub fn config_dir() -> Option<PathBuf> {
    Some(home()?.join(".config"))
}

/// A symbolic link, which here is of one kind for folders and another for files.
#[cfg(test)]
pub fn link(to: impl AsRef<Path>, at: impl AsRef<Path>) -> io::Result<()> {
    match to.as_ref().is_dir() {
        true => std::os::windows::fs::symlink_dir(to, at),
        false => std::os::windows::fs::symlink_file(to, at),
    }
}

/// Held for as long as the file returned is open. A folder cannot be opened
/// here, so a file in it stands for it.
pub fn lock_dir(dir: &Path) -> io::Result<std::fs::File> {
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("delias.lock"))?;
    file.lock()?;
    Ok(file)
}

/// Nothing to do: NTFS writes its own journal of names.
pub fn flush_dir(_dir: &Path) -> io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Stdio;

    #[test]
    fn npx_is_stepped_over_and_a_process_that_ended_is_gone() {
        // Reads its input until that is closed.
        let start = |arg: &str| {
            let mut cmd = Command::new("findstr");
            cmd.arg(arg).stdin(Stdio::piped()).stdout(Stdio::null());
            cmd.spawn().unwrap()
        };
        let mut npx = start(r"C:\nodejs\node_modules\npm\bin\npx-cli.js");
        let mut exec = start(r"C:\nodejs\node_modules\npm\bin\npm-cli.js");
        let mut other = start("npx-cli.js");
        let found = [&npx, &exec, &other].map(|p| seen(p.id()).flatten().unwrap());
        assert_eq!(found.each_ref().map(|f| f.shell), [true, true, false]);
        assert_eq!(found[0].parent, std::process::id());
        // Not closed by `wait`, which would end them too.
        let _open = [npx.stdin.take(), exec.stdin.take(), other.stdin.take()];
        for p in [&mut npx, &mut exec, &mut other] {
            end(p.id());
            p.wait().unwrap();
            assert_eq!(seen(p.id()), Some(None));
        }
    }

    /// Such as one of another user's, or one started as administrator.
    #[test]
    fn a_process_that_may_not_be_opened_is_not_taken_for_gone() {
        use windows_sys::Win32::Security::*;
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
        let mut child = Command::new("findstr")
            .arg("x")
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let _open = child.stdin.take();
        let id = child.id();
        let key = |started: &str| format!("{id}:{started}");
        let known = seen(id).flatten().unwrap().started;
        assert!(crate::watcher::is_running(&key(&known)));
        assert!(!crate::watcher::is_running(&key("1")));
        // SAFETY: plain structures of the sizes given with them.
        unsafe {
            // PowerShell has whoever it starts open any process.
            let mut token = std::ptr::null_mut();
            let mut any: TOKEN_PRIVILEGES = std::mem::zeroed();
            any.PrivilegeCount = 1;
            OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES, &mut token);
            LookupPrivilegeValueW(std::ptr::null(), SE_DEBUG_NAME, &mut any.Privileges[0].Luid);
            let none = std::ptr::null_mut();
            AdjustTokenPrivileges(token, 0, &any, 0, none, std::ptr::null_mut());
            let mut nobody: ACL = std::mem::zeroed();
            let mut rights: SECURITY_DESCRIPTOR = std::mem::zeroed();
            let at = (&raw mut rights).cast();
            assert_ne!(
                InitializeAcl(&mut nobody, size_of::<ACL>() as u32, ACL_REVISION),
                0
            );
            assert_ne!(InitializeSecurityDescriptor(at, 1), 0);
            assert_ne!(SetSecurityDescriptorDacl(at, 1, &nobody, 0), 0);
            let process = child.as_raw_handle() as HANDLE;
            assert_ne!(
                SetKernelObjectSecurity(process, DACL_SECURITY_INFORMATION, at),
                0
            );
        }
        assert_eq!(seen(id), None);
        assert!(crate::watcher::is_running(&key(&known)));
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(!crate::watcher::is_running(&key(&known)));
        // The parent of a process whose own is gone.
        assert_eq!(seen(0), Some(None));
    }

    #[test]
    fn a_path_is_spelled_as_people_spell_it() {
        let dir = crate::store::scratch("delias-spelling");
        std::fs::create_dir(dir.join("Work")).unwrap();
        let found = real(&dir.join("WORK")).unwrap();
        assert!(found.ends_with("Work"), "{}", found.display());
        assert!(
            !found.to_string_lossy().starts_with(r"\\"),
            "{}",
            found.display()
        );
        for (path, own) in [
            ("C:/Users/me/app", r"C:\Users\me\app"),
            ("/c/Users/me/app", r"C:\Users\me\app"),
            (r"c:\Users\me/app", r"C:\Users\me\app"),
            (r"C:\Users\me\app", r"C:\Users\me\app"),
            ("//server/share/app", r"\\server\share\app"),
            // Not a full path: a name, or what only the shell knows.
            ("src/app", "src/app"),
            ("/home/me", "/home/me"),
            ("c:app", "c:app"),
            ("/é/app", "/é/app"),
            ("", ""),
        ] {
            assert_eq!(spelled(path), own, "{path}");
        }
    }

    /// A group ends with what it started, and not before.
    #[test]
    fn a_group_ends_with_all_it_started() {
        let mut cmd = Command::new("cmd");
        cmd.args(["/c", "ping -n 60 127.0.0.1"])
            .stdout(Stdio::piped());
        let (mut child, group) = start_group(&mut cmd).unwrap();
        let mut out = child.stdout.take().unwrap();
        // The first words of `ping`: it runs.
        io::Read::read_exact(&mut out, &mut [0; 8]).unwrap();
        assert!(child.try_wait().unwrap().is_none());
        group.kill();
        child.wait().unwrap();
        // The pipe is closed by the last process that holds it.
        io::Read::read_to_end(&mut out, &mut Vec::new()).unwrap();
    }

    #[test]
    fn a_program_that_no_job_takes_is_ended_all_the_same() {
        let mut child = Command::new("findstr")
            .arg("x")
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        // Not closed by `wait`, which would end it too.
        let _open = child.stdin.take();
        Group::around(&child).unwrap().kill();
        child.wait().unwrap();
    }

    /// Every user may read what is made at the top of a disk.
    #[test]
    fn a_private_file_outside_the_users_folder_is_the_owners() {
        let top = Path::new(r"C:\").join(format!("delias-private-{}", std::process::id()));
        let who = |path: &Path| {
            let said = Command::new("icacls").arg(path).output().unwrap();
            let said = String::from_utf8_lossy(&said.stdout).into_owned();
            (said.matches(":(").count(), said.contains(r"BUILTIN\Users"))
        };
        std::fs::create_dir(&top).unwrap();
        assert!(who(&top).1, "the test shows nothing");
        let (dir, file) = (top.join("keys"), top.join("export.json"));
        private_dir(&dir).unwrap();
        std::fs::write(dir.join("one"), "x").unwrap();
        // A second profile, with what was made in it first, and by a link.
        let (home, at) = (top.join("home"), top.join("link"));
        std::fs::create_dir(&home).unwrap();
        std::fs::write(home.join("log"), "x").unwrap();
        link(&home, &at).unwrap();
        owner_only(&at).unwrap();
        std::fs::write(&file, "an older one").unwrap();
        let mut new = private_file(&file).unwrap();
        assert!(is_held(&std::fs::File::open(&file).unwrap_err()));
        io::Write::write_all(&mut new, b"x").unwrap();
        drop(new);
        let kept = [dir.clone(), dir.join("one"), file.clone()];
        let kept = kept.into_iter().chain([home.clone(), home.join("log")]);
        let found: Vec<_> = kept.map(|p| who(&p)).collect();
        let read = std::fs::read_to_string(&file);
        std::fs::remove_dir_all(&top).unwrap();
        assert_eq!(found, [(3, false); 5]);
        assert_eq!(read.unwrap(), "x");
    }

    /// Another program has this file for so many milliseconds.
    fn hold(path: &Path, share: u32, long: u64) -> std::thread::JoinHandle<()> {
        let mut it = std::fs::OpenOptions::new();
        let held = it.read(true).share_mode(share).open(path).unwrap();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(long));
            drop(held);
        })
    }

    #[test]
    fn a_worktree_whose_git_file_is_held_is_of_its_repository() {
        let base = real(&crate::store::scratch("delias-held-git")).unwrap();
        let (repo, tree) = (base.join("repo"), base.join("tree"));
        std::fs::create_dir_all(repo.join(".git/worktrees/tree")).unwrap();
        std::fs::create_dir(&tree).unwrap();
        std::fs::write(tree.join(".git"), "gitdir: ../repo/.git/worktrees/tree").unwrap();
        let holder = hold(&tree.join(".git"), 0, 100);
        assert_eq!(crate::project::resolve(&tree), repo);
        holder.join().unwrap();
    }

    /// Nor does one that holds a file of settings stop a change of it, and what
    /// was to be put there is not left behind.
    #[test]
    fn a_file_that_another_program_holds_is_replaced_when_it_is_free() {
        let dir = crate::store::scratch("delias-replaced");
        let (new, path) = (dir.join("new"), dir.join("settings"));
        for (long, done) in [(100, true), (2_000, false)] {
            std::fs::write(&new, "new").unwrap();
            std::fs::write(&path, "old").unwrap();
            // As one that reads it lets others read it too, and no more.
            let holder = hold(&path, 1, long);
            assert_eq!(crate::os::replace(&new, &path).is_ok(), done);
            holder.join().unwrap();
            let kept = if done { "new" } else { "old" };
            assert_eq!(std::fs::read_to_string(&path).unwrap(), kept);
            assert!(!new.exists());
        }
    }

    /// A scanner or a backup may hold a transcript for itself for a moment.
    #[test]
    fn a_file_that_another_program_holds_keeps_its_number() {
        let path = crate::store::scratch("delias-held").join("a.jsonl");
        std::fs::write(&path, "x").unwrap();
        let of = || number(&path).unwrap();
        let free = of();
        let _held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&path)
            .unwrap();
        assert!(std::fs::File::open(&path).is_err());
        assert_eq!(of(), free);
        drop(_held);
        assert_eq!(
            number_of(&std::fs::File::open(&path).unwrap()).unwrap(),
            free
        );
    }
}
