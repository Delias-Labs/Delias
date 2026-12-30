"""Undo each fix by itself and see its test fail. Run in a checkout, on Windows:
broken.py <part> <of how many> [first case]. From "settings" on they show on a Mac too."""
import glob, pathlib, re, subprocess, sys

UNIT, DAEMON = ("--lib",), ("--test", "daemon")
CASES = [
    ("the number of a held file", "src/os/windows.rs", ".access_mode(0)", ".read(true)", UNIT, "a_file_that_another_program_holds_keeps_its_number"),
    ("a program no job takes", "src/os/windows.rs", "TerminateProcess(self.0.1.as_raw_handle() as HANDLE, 1);", "", UNIT, "a_program_that_no_job_takes_is_ended_all_the_same"),
    ("ending a program", "src/os/windows.rs", "|p| p.kill());", "|_| true);", UNIT, "npx_is_stepped_over_and_a_process_that_ended_is_gone"),
    ("a number asked for twice", "src/os/windows.rs", "[usize::from(pid == own)..]", "[..]", UNIT, "npx_is_stepped_over_and_a_process_that_ended_is_gone"),
    ("the port of one that has ended", "src/daemon.rs", "client.healthy_within(std::time::Duration::from_millis(500))", "std::net::TcpStream::connect_timeout(&addr, crate::api_client::CONNECT).is_ok()", UNIT, "a_port_that_is_about_to_be_free_is_waited_for"),
    ("git's spelling", "src/project.rs", "let raw = crate::os::spelled(raw);", "let raw = raw.to_string();", UNIT, "only_a_project_that_is_there_is_seen"),
    ("a project saved to", "src/project.rs", "let project = bare(&crate::os::spelled(project)).to_string();", "let project = project.to_string();", UNIT, "a_named_project_is_the_directory_a_link_points_to"),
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
    ("the folder it was started from", "src/daemon.rs", "    leave_the_folder(&config.home);", "", DAEMON, "a_daemon_does_not_hold_the_folder_it_was_started_from"),
    ("rights outside the user's folder", "src/os/windows.rs", "if let Err(e) = give_to_owner(&path) {", "if let Err(e) = Ok::<(), io::Error>(()) {", UNIT, "a_private_file_outside_the_users_folder_is_the_owners"),
    ("npm's script", "src/claude_code.rs", "[Some(set.with_extension(\"exe\")), npm]", "[Some(set.with_extension(\"exe\")), npm.filter(|_| false)]", UNIT, "npm_s_script_stands_for_the_program_beside_it"),
    ("settings", "src/config.rs", "let read = match crate::os::read_text(&path) {", "let read = match std::fs::read_to_string(&path) {", UNIT, "a_text_is_read_whatever_program_saved_it"),
    ("an agent's settings", "src/cli/files.rs", "match crate::os::read_text(path) {", "match std::fs::read_to_string(path) {", UNIT, "a_text_is_read_whatever_program_saved_it"),
    ("the store's key", "src/encrypt.rs", "match crate::os::read_text(path) {", "match std::fs::read_to_string(path) {", UNIT, "a_text_is_read_whatever_program_saved_it"),
    ("a gateway", "src/claude_code.rs", "crate::os::read_text(&Config::claude_settings_path())", "std::fs::read_to_string(Config::claude_settings_path())", DAEMON, "a_claude_code_behind_a_gateway_is_not_taken_unasked"),
    ("an export", "src/cli.rs", "        crate::os::read_text(&file).with_context(", "        std::fs::read_to_string(&file).with_context(", DAEMON, "export_and_import_keep_the_scope"),
    ("Codex's footer", "src/mcp.rs", "    crate::os::read_text(&Config::codex_home()", "    std::fs::read_to_string(Config::codex_home()", DAEMON, "codex_s_footer_shows_delias_unless_declined"),
    ("an edited note", "src/cli.rs", "Ok(crate::os::read_text(&path)?.replace(", "Ok(std::fs::read_to_string(&path)?.replace(", DAEMON, "an_edited_memory_is_not_left_in_the_temp_folder"),
    ("its ends of line", "src/cli.rs", ".replace(\"\\r\\n\", \"\\n\"))\n", ")\n", DAEMON, "an_edited_memory_is_not_left_in_the_temp_folder"),
    ("a mark that is no text", "src/os.rs", "Ok(text.trim_start_matches('\\u{feff}').into())", "Ok(text)", UNIT, "a_text_is_read_whatever_program_saved_it"),
    ("a proxy for this machine", "src/net.rs", "true => client.proxy(None),", "true => client,", DAEMON, "a_proxy_is_not_asked_for_the_daemon"),
    ("another's daemon", "src/daemon.rs", ".layer(axum::middleware::from_fn_with_state(home, check_home))", "", DAEMON, "a_daemon_of_another_home_is_not_taken_for_ours"),
    ("a file no one can read", "src/llm.rs", "Err(e) => Some(e.to_string()),", "Err(_) => None,", DAEMON, "a_config_that_cannot_be_read_sends_nothing_to_another_model"),
    ("a choice no one can read", "src/llm.rs", "Ok(false) => None,", "Ok(_) => None,", DAEMON, "a_config_that_cannot_be_read_sends_nothing_to_another_model"),
    ("a file that is no object", "src/config.rs", "root @ serde_json::Value::Object(_) => Ok(root),", "root if true => Ok(root),", DAEMON, "a_choice_that_cannot_be_saved_is_an_error"),
    ("a held parent", "src/watcher.rs", "=> unread = Some(e),", "=> drop(e),", UNIT, "a_transcript_that_is_held_is_read_later"),
    ("a held file of a process", "src/watcher.rs", "Err(e) => e.kind() == std::io::ErrorKind::NotFound,\n        Ok(raw)", "Err(_) => true,\n        Ok(raw)", UNIT, "a_transcript_that_is_held_is_read_later"),
    ("held history", "src/watcher.rs", "// Held by another program: it stays marked for the next time.\n            Err(e) if e.kind()", "Err(e) if false && e.kind()", UNIT, "a_transcript_that_is_held_is_read_later"),
    ("a name as typed", "src/daemon.rs", "            from = given;", "            drop(given);", DAEMON, "a_project_from_another_system_is_moved_by_its_name"),
    ("a path of another system", "src/daemon.rs", "crate::project::is_full(project)", "std::path::Path::new(project).is_absolute()", DAEMON, "a_project_from_another_system_is_moved_by_its_name"),
    ("a separator at the end, saved", "src/project.rs", "let project = bare(&crate::os::spelled(project)).to_string();", "let project = crate::os::spelled(project);", UNIT, "a_named_project_is_the_directory_a_link_points_to"),
    ("a separator at the end, asked for", "src/project.rs", "let given = bare(&crate::os::spelled(&given)).to_string();", "let given = crate::os::spelled(&given);", DAEMON, "a_project_from_another_system_is_moved_by_its_name"),
    ("out of a root", "src/project.rs", "dir.strip_prefix(folder.trim_end_matches(std::path::is_separator))", "dir.strip_prefix(folder)", UNIT, "what_moves_from_a_root_or_to_one_is_named_in_full"),
    ("a log that cannot be put aside", "src/api_client.rs", "std::fs::rename(path, path.with_extension(\"log.1\")).ok();", "std::fs::rename(path, path.with_extension(\"log.1\"))?;", UNIT, "a_large_log_is_rotated_once_and_a_small_one_is_kept"),
    ("an editor by name", "src/cli.rs", "starting the editor {editor:?}, which EDITOR names", "starting the editor", DAEMON, "an_editor_that_does_not_start_is_named"),
    ("a password after its name", "src/secrets.rs", "SetEnvironmentVariable\\(", "SetEnvironmentVariables\\(", UNIT, "a_password_with_symbols_goes_whole"),
    ("a share", "src/steer.rs", "    host.len() > 1\n", "    host.is_empty()\n", UNIT, "a_destination_without_a_scheme_still_names_somewhere"),
    ("a check off, spaced", "src/steer.rs", "(\"-epbypass\"", "(\"-xpbypass\"", UNIT, "a_check_turned_off_is_noticed"),
    ("a quote PowerShell knows", "src/cli/claude.rs", "'\\u{2018}', '\\u{2019}', '\\u{201a}', '\\u{201b}'", "'\\'', '\\'', '\\'', '\\''", UNIT, "hooks_on_windows_name_a_path_with_spaces"),
]
wrong = 0
part, of, *first = sys.argv[1:]
part, of = int(part), int(of)
if first:
    names = [c[0] for c in CASES]
    CASES = CASES[names.index(first[0]) :]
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
