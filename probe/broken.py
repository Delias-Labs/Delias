"""Undo each fix by itself and see its test fail. Run in a checkout, on Windows:
broken.py <part> <of how many> [first case]. From "settings" to "a reader that has gone" they show on a Mac too."""
import glob, pathlib, re, subprocess, sys

UNIT, DAEMON = ("--lib",), ("--test", "daemon")
CASES = [
    ("the number of a held file", "src/os/windows.rs", ".access_mode(0)", ".read(true)", UNIT, "a_file_that_another_program_holds_keeps_its_number"),
    ("a program no job takes", "src/os/windows.rs", "TerminateProcess(self.0.1.as_raw_handle() as HANDLE, 1);", "", UNIT, "a_program_that_no_job_takes_is_ended_all_the_same"),
    ("ending a program", "src/os/windows.rs", "|p| p.kill());", "|_| true);", UNIT, "npx_is_stepped_over_and_a_process_that_ended_is_gone"),
    ("a number asked for twice", "src/os/windows.rs", "[usize::from(pid == own)..]", "[..]", UNIT, "npx_is_stepped_over_and_a_process_that_ended_is_gone"),
    ("the port of one that has ended", "src/daemon.rs", "client.healthy_within(std::time::Duration::from_millis(500))", "std::net::TcpStream::connect_timeout(&addr, crate::api_client::CONNECT).is_ok()", UNIT, "a_port_that_is_about_to_be_free_is_waited_for"),
    ("git's spelling", "src/project.rs", "let raw = crate::os::spelled(raw);", "let raw = raw.to_string();", UNIT, "only_a_project_that_is_there_is_seen"),
    ("a project saved to", "src/project.rs", "let project = crate::os::spelled(project);", "let project = project.to_string();", UNIT, "a_named_project_is_the_directory_a_link_points_to"),
    ("where words were said", "src/project.rs", "        let dir = crate::os::spelled(dir);\n        self.project_at(", "        let dir = dir.to_string();\n        self.project_at(", UNIT, "a_moved_folder_is_followed_to_where_it_is"),
    ("a project named again", "src/project.rs", "        let dir = crate::os::spelled(dir);\n        match self.renamed(", "        let dir = dir.to_string();\n        match self.renamed(", UNIT, "a_moved_folder_is_followed_to_where_it_is"),
    ("where a session works", "src/project.rs", "    let dir = crate::os::spelled(dir);\n    resolve(", "    let dir = dir.to_string();\n    resolve(", UNIT, "a_plain_checkout_is_its_own_project"),
    ("the mark of the one before", "src/api_client.rs", "false => starts.env_remove(STARTED_APART),", "false => starts,", UNIT, "nobody_replaces_the_daemon_they_started"),
    ("a daemon knows how it was started", "src/api_client.rs", "crate::os::ends_with_agent() && std::env::var_os(STARTED_APART).is_none()", "crate::os::ends_with_agent()", DAEMON, "a_daemon_that_would_end_with_whoever_holds_the_agent_is_taken_as_it_is"),
    ("whoever takes over, does", "src/api_client.rs", "|| std::env::var_os(STARTED_APART).is_some()", "", DAEMON, "a_daemon_that_would_end_with_whoever_holds_the_agent_is_taken_as_it_is"),
    ("one that is not apart gives way", "src/hook.rs", "if client.outdated().is_some() {", "if false {", DAEMON, "a_daemon_that_would_end_with_its_agent_is_replaced"),
    ("the drive in a folder's name", "src/os/windows.rs", "a.eq_ignore_ascii_case(b)", "a == b", DAEMON, "the_mode_is_chosen_from_inside_the_session"),
    ("no process has the number 0", "src/os/windows.rs", "if pid == 0 {", "if false {", UNIT, "a_process_that_may_not_be_opened_is_not_taken_for_gone"),
    ("a time that is not known", "src/os/windows.rs", "if matches!(found, Some((_, 0, _))) {", "if false {", UNIT, "a_process_that_may_not_be_opened_is_not_taken_for_gone"),
    ("not known is not gone", "src/watcher.rs", "crate::os::seen(pid).is_none_or(|seen|", "crate::os::seen(pid).is_some_and(|seen|", UNIT, "a_process_that_may_not_be_opened_is_not_taken_for_gone"),
    ("an old Claude Code", "src/cli/claude.rs", "let direct = Start::CLAUDE_CODE == Start::Directly;", "let direct = false;", DAEMON, "a_claude_code_too_old_for_the_hooks_is_named"),
    ("a disk with no room", "src/cli.rs", "if closed.iter().any(|e| said.ends_with(e)) {", "if closed.len() == 2 && said.starts_with(\"failed printing\") {", DAEMON, "a_printing_command_whose_reader_has_gone_ends_quietly"),
    ("a pipe that is closed", "src/cli.rs", "if closed.iter().any(|e| said.ends_with(e)) {", "if closed.iter().any(|e| said == *e) {", DAEMON, "a_printing_command_whose_reader_has_gone_ends_quietly"),
    ("settings", "src/config.rs", "        crate::os::read_text(&self.config_path())\n", "        std::fs::read_to_string(self.config_path())\n", UNIT, "a_text_is_read_whatever_program_saved_it"),
    ("settings that are changed", "src/config.rs", "let text = match crate::os::read_text(&path) {", "let text = match std::fs::read_to_string(&path) {", UNIT, "a_text_is_read_whatever_program_saved_it"),
    ("an agent's settings", "src/cli/files.rs", "match crate::os::read_text(path) {", "match std::fs::read_to_string(path) {", UNIT, "a_text_is_read_whatever_program_saved_it"),
    ("the store's key", "src/encrypt.rs", "match crate::os::read_text(path) {", "match std::fs::read_to_string(path) {", UNIT, "a_text_is_read_whatever_program_saved_it"),
    ("a gateway", "src/claude_code.rs", "crate::os::read_text(&Config::claude_settings_path())", "std::fs::read_to_string(Config::claude_settings_path())", DAEMON, "a_claude_code_behind_a_gateway_is_not_taken_unasked"),
    ("an export", "src/cli.rs", "        crate::os::read_text(&file).with_context(", "        std::fs::read_to_string(&file).with_context(", DAEMON, "export_and_import_keep_the_scope"),
    ("Codex's footer", "src/mcp.rs", "    crate::os::read_text(&Config::codex_home()", "    std::fs::read_to_string(Config::codex_home()", DAEMON, "codex_s_footer_shows_delias_unless_declined"),
    ("an edited note", "src/cli.rs", "Ok(crate::os::read_text(&path)?.replace(", "Ok(std::fs::read_to_string(&path)?.replace(", DAEMON, "an_edited_memory_is_not_left_in_the_temp_folder"),
    ("its ends of line", "src/cli.rs", ".replace(\"\\r\\n\", \"\\n\"))\n", ")\n", DAEMON, "an_edited_memory_is_not_left_in_the_temp_folder"),
    ("a mark that is no text", "src/os.rs", "Ok(text.trim_start_matches('\\u{feff}').into())", "Ok(text)", UNIT, "a_text_is_read_whatever_program_saved_it"),
    ("npm's script", "src/claude_code.rs", "[Some(set.with_extension(\"exe\")), npm]", "[Some(set.with_extension(\"exe\")), npm.filter(|_| false)]", UNIT, "npm_s_script_stands_for_the_program_beside_it"),
]
wrong = 0
part, of, *first = sys.argv[1:]
part, of = int(part), int(of)
if first:
    names = [c[0] for c in CASES]
    CASES = CASES[names.index(first[0]) : -1]
for name, file, there, instead, what, test in CASES[part - 1 :: of]:
    path = pathlib.Path(file)
    whole = path.read_text(encoding="utf-8")
    assert whole.count(there) == 1, (name, whole.count(there))
    path.write_text(whole.replace(there, instead), encoding="utf-8", newline="")
    built = subprocess.run(["cargo", "test", "--no-run", *what], capture_output=True, text=True, encoding="utf-8")
    exe = re.findall(r"Executable .*\((.*)\)", built.stderr)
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
