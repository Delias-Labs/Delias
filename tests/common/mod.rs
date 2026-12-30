//! Scratch directories for the tests against the real binary: each is gone
//! when its test ends, with every daemon that was started in it.

use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::process::Command;
use std::time::{Duration, Instant};

/// A fresh directory under `$TMPDIR` for one test.
///
/// It belongs to the thread that asked for it, and every test runs on a
/// thread of its own, so when the test returns or panics, after everything it
/// held is dropped, each daemon running with the directory in its environment
/// is stopped and the directory removed. That catches the daemons a test
/// never held a handle to: the one `install` or `list` starts on its own, the
/// one `setup` restarts, and one still starting up when the test gave up on
/// it, which has no pid file yet and would recreate its home after removal.
/// A helper thread the test starts must be handed a path, not ask for one.
pub fn scratch(prefix: &str) -> PathBuf {
    struct Owned(Vec<PathBuf>);
    impl Drop for Owned {
        fn drop(&mut self) {
            for dir in &self.0 {
                stop_daemons_in(dir);
                std::fs::remove_dir_all(dir).ok();
            }
        }
    }
    thread_local!(static OWNED: std::cell::RefCell<Owned> = const {
        std::cell::RefCell::new(Owned(Vec::new()))
    });
    let dir = std::env::temp_dir().join(format!("{prefix}-{}", uuid::Uuid::now_v7().simple()));
    std::fs::create_dir_all(&dir).unwrap();
    OWNED.with(|o| o.borrow_mut().0.push(dir.clone()));
    dir
}

/// Kills every daemon whose environment names `dir`, and waits for each to
/// be gone. The name holds a uuid, so no other process can match.
fn stop_daemons_in(dir: &Path) {
    let dir = dir.to_string_lossy();
    for signal in ["-TERM", "-KILL"] {
        let found = daemons_naming(&dir);
        if found.is_empty() {
            return;
        }
        for pid in &found {
            #[cfg(unix)]
            Command::new("kill").args([signal, pid]).status().ok();
            #[cfg(windows)]
            {
                let _ = signal;
                delias::os::end(pid.parse().unwrap());
            }
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while !daemons_naming(&dir).is_empty() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

/// The pids of `delias daemon run` processes with `dir` anywhere in their
/// environment.
#[cfg(target_os = "macos")]
fn daemons_naming(dir: &str) -> Vec<String> {
    // `-E` appends each process's environment to its command line.
    let Ok(out) = Command::new("ps")
        .args(["-Eww", "-ax", "-o", "pid=,command="])
        .output()
    else {
        return Vec::new();
    };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| l.contains("/delias daemon run ") && l.contains(dir))
        .filter_map(|l| l.split_whitespace().next().map(str::to_string))
        // Never a flag: `kill -TERM -1` would signal every process we own.
        .filter(|pid| pid.bytes().all(|b| b.is_ascii_digit()))
        .collect()
}

#[cfg(target_os = "linux")]
fn daemons_naming(dir: &str) -> Vec<String> {
    let Ok(procs) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    procs
        .flatten()
        .filter(|p| {
            let read = |f: &str| std::fs::read(p.path().join(f)).unwrap_or_default();
            let cmdline = read("cmdline");
            let program = cmdline.split(|&b| b == 0).next().unwrap_or_default();
            (program.ends_with(b"/delias") || program == b"delias")
                && cmdline.ends_with(b"daemon\0run\0")
                && String::from_utf8_lossy(&read("environ")).contains(dir)
        })
        .map(|p| p.file_name().to_string_lossy().into_owned())
        .collect()
}

/// By name first, which is quick: this runs as a thread of a test ends, and
/// Windows starts no other thread of the process until it has.
#[cfg(windows)]
fn daemons_naming(dir: &str) -> Vec<String> {
    use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System};
    let mut system = System::new();
    let names = ProcessRefreshKind::nothing();
    system.refresh_processes_specifics(ProcessesToUpdate::All, true, names);
    system
        .processes()
        .iter()
        .filter(|(_, p)| p.name().eq_ignore_ascii_case("delias.exe"))
        .map(|(pid, _)| pid.as_u32())
        .filter(|pid| {
            delias::os::process(*pid).is_some_and(|(args, env)| {
                args.ends_with("delias daemon run")
                    && env.iter().any(|(_, v)| v.to_string_lossy().contains(dir))
            })
        })
        .map(|pid| pid.to_string())
        .collect()
}
