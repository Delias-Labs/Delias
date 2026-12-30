"""Undo each fix by itself and see its test fail. Run in a checkout, on Windows."""
import glob, pathlib, re, subprocess, sys

UNIT, DAEMON = ("--lib",), ("--test", "daemon")
CASES = [
    ("the number of a held file", "src/os/windows.rs", ".access_mode(0)", ".read(true)", UNIT, "a_file_that_another_program_holds_keeps_its_number"),
    ("a program no job takes", "src/os/windows.rs", "TerminateProcess(self.0.1.as_raw_handle() as HANDLE, 1);", "", UNIT, "a_program_that_no_job_takes_is_ended_all_the_same"),
    ("ending a program", "src/os/windows.rs", "|p| p.kill());", "|_| true);", UNIT, "npx_is_stepped_over_and_a_process_that_ended_is_gone"),
    ("a number asked for twice", "src/os/windows.rs", "[usize::from(pid == own)..]", "[..]", UNIT, "npx_is_stepped_over_and_a_process_that_ended_is_gone"),
    ("the port of one that has ended", "src/daemon.rs", "let listener = listen(addr)?;", "let listener = std::net::TcpListener::bind(addr)?;", DAEMON, "an_older_daemon_is_replaced_by_whoever_finds_it"),
    ("the mark of the one before", "src/api_client.rs", "false => replaces.env_remove(REPLACES_TIED),", "false => replaces,", DAEMON, "a_daemon_that_would_end_with_its_agent_is_replaced"),
    ("whoever takes over, does", "src/api_client.rs", "|| std::env::var_os(REPLACES_TIED).is_some()", "", DAEMON, "a_daemon_that_would_end_with_whoever_holds_the_agent_is_replaced_once"),
    ("the hook says why", "src/hook.rs", "client.say_why(&mut start);", "", DAEMON, "a_daemon_that_would_end_with_whoever_holds_the_agent_is_replaced_once"),
    ("npm's script", "src/claude_code.rs", "[Some(set.with_extension(\"exe\")), npm]", "[Some(set.with_extension(\"exe\")), npm.filter(|_| false)]", UNIT, "npm_s_script_stands_for_the_program_beside_it"),
]
wrong = 0
for name, file, there, instead, what, test in CASES:
    path = pathlib.Path(file)
    whole = path.read_text(encoding="utf-8")
    assert whole.count(there) == 1, (name, whole.count(there))
    path.write_text(whole.replace(there, instead), encoding="utf-8", newline="")
    built = subprocess.run(["cargo", "test", "--no-run", *what], capture_output=True, text=True, encoding="utf-8")
    exe = re.findall(r"\((.*?\.exe)\)", built.stderr)
    said = built.stderr[-1500:]
    ended = "did not build"
    if built.returncode == 0:
        runs = 12 if "older" in test else 1
        try:
            ended = 0
            for _ in range(runs):
                ran = subprocess.run([exe[-1], "--include-ignored", test], capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=90)
                said = ran.stdout[-900:]
                ended = ran.returncode
                if ended:
                    break
        except subprocess.TimeoutExpired:
            ended = "hung"
    path.write_text(whole, encoding="utf-8", newline="")
    good = ended not in (0, "did not build")
    wrong += not good
    print(f"{'ok   ' if good else 'WRONG'} without «{name}» {test}: {ended}", flush=True)
    if not good:
        print(said, flush=True)
sys.exit(wrong)
