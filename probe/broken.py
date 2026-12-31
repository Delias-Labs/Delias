"""Undo each fix by itself and see its test fail. Run in a checkout, on Windows:
broken.py <part> <of how many> [first case [how many from it]]. The first list shows on a Mac too."""
import glob, pathlib, re, subprocess, sys

UNIT, DAEMON = ("--lib",), ("--test", "daemon")
CASES = [
    ("an agent's settings", "src/cli/files.rs", "match crate::os::read_text(path) {", "match std::fs::read_to_string(path) {", UNIT, "a_text_is_read_whatever_program_saved_it"),
    ("our settings", "src/config.rs", "crate::os::read_text(&self.config_path())", "std::fs::read_to_string(self.config_path())", UNIT, "a_text_is_read_whatever_program_saved_it"),
    ("our settings, changed", "src/config.rs", "let text = match crate::os::read_text(&path) {", "let text = match std::fs::read_to_string(&path) {", UNIT, "a_text_is_read_whatever_program_saved_it"),
    ("the store's key", "src/encrypt.rs", "match crate::os::read_text(path) {", "match std::fs::read_to_string(path) {", UNIT, "a_text_is_read_whatever_program_saved_it"),
    ("a gateway", "src/claude_code.rs", "crate::os::read_text(&Config::claude_settings_path())", "std::fs::read_to_string(Config::claude_settings_path())", DAEMON, "a_claude_code_behind_a_gateway_is_not_taken_unasked"),
    ("an export", "src/cli.rs", "        crate::os::read_text(&file).with_context(", "        std::fs::read_to_string(&file).with_context(", DAEMON, "export_and_import_keep_the_scope"),
    ("Codex's footer", "src/mcp.rs", "    crate::os::read_text(&Config::codex_home()", "    std::fs::read_to_string(Config::codex_home()", DAEMON, "codex_s_footer_shows_delias_unless_declined"),
    ("a mark that is no text", "src/os.rs", "Ok(text.trim_start_matches('\\u{feff}').into())", "Ok(text)", UNIT, "a_text_is_read_whatever_program_saved_it"),
    ("JSON in ASCII", "src/cli.rs", "for unit in c.encode_utf16(&mut [0; 2]) {", "for unit in [c as u32] {", UNIT, "json_in_ascii_says_the_same"),
    ("a daemon that ends with its agent", "src/api_client.rs", "health[\"ends_with_agent\"] == true &&", "false &&", DAEMON, "a_daemon_that_may_end_with_its_agent_is_replaced"),
    ("no better than the one that is there", "src/api_client.rs", " && !ends_with_agent()", "", DAEMON, "a_daemon_that_may_end_with_its_agent_is_replaced"),
    ("what is asked of a session", "src/store/places.rs", ".filter(|p| Path::new(p).is_absolute())", "", UNIT, "places::"),
    ("a system that cannot say", "src/watcher.rs", "seen(pid).is_none_or(", "seen(pid).is_some_and(", UNIT, "a_process_runs_until_another_has_its_number"),
    ("its mark on the next one", "src/api_client.rs", "false => daemon.env_remove(ENDS_WITH_AGENT),", "false => &mut daemon,", DAEMON, "a_daemon_that_may_end_with_its_agent_is_replaced"),
    ("a folder's name in another spelling", "src/project.rs", "canonical(Path::new(path)).as_os_str() == path", "canonical(Path::new(path)) == Path::new(path)", DAEMON, "a_project_named_through_a_link_is_read_where_it_is_saved" if sys.platform != "win32" else "a_folder_is_one_project_however_it_is_spelled"),
    ("a newer daemon", "src/api_client.rs", "older(health) || tied && health[\"version\"] == env!(\"CARGO_PKG_VERSION\")", "older(health) || tied", UNIT, "only_a_worse_daemon_gives_way"),
    ("a link to an empty store", "src/encrypt.rs", "crate::os::real(path).unwrap_or_else(", "crate::os::real(path).map(|_| path.into()).unwrap_or_else(", UNIT, "a_new_store_behind_two_links_is_made_by_one_of_them_at_a_time"),
    ("a link to a store not made yet", "src/encrypt.rs", ".take(40)", ".take(2)", UNIT, "a_new_store_behind_two_links_is_made_by_one_of_them_at_a_time"),
    ("a billed key in small letters", "src/claude_code.rs", "let name = name.to_ascii_uppercase();", "let name = name.to_string();", UNIT, "the_child_is_not_told_about_the_session_around_it"),
    ("letters of an unknown kind", "src/os.rs", "String::from_utf8(bytes).ok()", "Some(String::from_utf8_lossy(&bytes).into_owned())", UNIT, "a_text_is_read_whatever_program_saved_it"),
    ("a mark in an edited memory", "src/cli.rs", "Ok(crate::os::read_text(&path)?.replace", "Ok(std::fs::read_to_string(&path)?.replace", DAEMON, "an_edited_memory_is_not_left_in_the_temp_folder"),
    ("a daemon that an update started", "src/api_client.rs", "match ends_with_agent || self::ends_with_agent() {", "match ends_with_agent {", DAEMON, "a_daemon_that_may_end_with_its_agent_is_replaced"),
    ("the editor's line ends", "src/cli.rs", "read_text(&path)?.replace(\"\\r\\n\", \"\\n\")", "read_text(&path)?", DAEMON, "an_edited_memory_is_not_left_in_the_temp_folder"),
    ("a server named localhost", "src/llm.rs", "found.sort_by_key(|at| !(cfg!(windows) && at.is_ipv4() && at.ip().is_loopback()));", "found.reverse(); found.reverse();", UNIT, "a_server_named_localhost_is_asked_at_its_nearest_address_first"),
    ("an edit that changed nothing", "src/cli.rs", "let before = current.content.replace(\"\\r\\n\", \"\\n\");", "let before = current.content.clone();", DAEMON, "an_edited_memory_is_not_left_in_the_temp_folder"),
]
if sys.platform != "win32":
    CASES += [
        ("a hook that Windows wrote", "src/cli/claude.rs", "rsplit(std::path::is_separator)", "rsplit(['/', '\\\\'])", UNIT, "a_hook_another_system_wrote_is_not_ours"),
        ("a private file", "src/os/unix.rs", "file.set_permissions(std::fs::Permissions::from_mode(0o600))?;", "", UNIT, "a_private_file_is_closed_before_anything_is_in_it"),
    ]
else:
    CASES += [
        ("the MCP server's daemon is marked", "src/api_client.rs", "self.start_daemon(WAIT, cfg!(windows),", "self.start_daemon(WAIT, false,", DAEMON, "a_daemon_that_may_end_with_its_agent_is_replaced"),
        ("a closed port", "src/api_client.rs", ".timeout_connect(cfg!(windows).then_some(CONNECT))", ".timeout_connect(None)", UNIT, "a_daemon_that_is_not_there_is_not_waited_for"),
        ("a port that is answered", "src/daemon.rs", "\n                    && !client.healthy_within(std::time::Duration::from_secs(1))", "", UNIT, "a_port_where_a_daemon_answers_is_not_waited_for"),
        ("a port about to be free", "src/daemon.rs", "if cfg!(windows) { 3 } else { 0 }", "0", UNIT, "a_port_that_is_about_to_be_free_is_waited_for"),
        ("the folder it was started from", "src/api_client.rs", "daemon.current_dir(&home).env(\"DELIAS_HOME\", home);", "daemon.env(\"DELIAS_HOME\", home);", DAEMON, "a_daemon_does_not_hold_the_folder_it_was_started_from"),
        ("a home named from there", "src/api_client.rs", "daemon.current_dir(&home).env(\"DELIAS_HOME\", home);", "daemon.current_dir(&home);", DAEMON, "a_daemon_does_not_hold_the_folder_it_was_started_from"),
        ("another folder named from there", "src/api_client.rs", "daemon.env(name, std::path::absolute(dir)?);", "daemon.env(name, dir);", DAEMON, "a_daemon_does_not_hold_the_folder_it_was_started_from"),
        ("a name someone gives", "src/project.rs", "let project = crate::os::spelled(project);", "let project = project.to_string();", UNIT, "a_folder_that_is_gone_has_one_name_too"),
        ("a name a transcript gives", "src/project.rs", "let dir = crate::os::spelled(dir);\n        self.project_at(", "let dir = dir.to_string();\n        self.project_at(", UNIT, "a_folder_that_is_gone_has_one_name_too"),
        ("a name that is only looked up", "src/project.rs", "let dir = crate::os::spelled(dir);\n        match", "let dir = dir.to_string();\n        match", UNIT, "a_folder_that_is_gone_has_one_name_too"),
        ("the other apostrophe", "src/cli/claude.rs", "\\u{2018}\\u{2019}", "\\u{2018}", UNIT, "hooks_on_windows_take_any_path"),
        ("npx", "src/os/windows.rs", " || p.cmd().iter().any(npm)", "", UNIT, "npx_is_stepped_over_and_another_script_is_not"),
        ("two hooks that differ in their arguments", "src/cli/claude.rs", "(matcher.clone(), line(h))", "(matcher.clone(), h[\"command\"].to_string())", UNIT, "hooks_on_windows_take_any_path"),
        ("status, saved", "src/cli.rs", "for_saving(serde_json::to_string_pretty(&s)?)", "serde_json::to_string_pretty(&s)?", DAEMON, "json_is_read_alike_in_every_code_page"),
        ("the native program", "src/claude_code.rs", "[&str; 2] = [\n    \"claude.exe\",\n", "[&str; 1] = [\n", DAEMON, "a_claude_code_on_the_path_is_found"),
        ("npm's program", "src/claude_code.rs", "    \"node_modules/@anthropic-ai/claude-code/bin/claude.exe\",\n", "    \"claude.exe\",\n", DAEMON, "a_claude_code_on_the_path_is_found"),
        ("the desktop app from the Store", "src/cli/claude.rs", "            r\"AppData\\Local\\Packages\\Claude_pzs8sxrjxfjjc\\LocalCache\\Roaming\\Claude\",\n", "", DAEMON, "install_reaches_the_chat_of_the_desktop_app"),
        ("a hook with no shell", "src/cli/claude.rs", "(true, false) => {", "(true, false) if exe.is_empty() => {", UNIT, "hooks_on_windows_take_any_path"),
        ("a quote in a path", "src/cli/claude.rs", "1 + usize::from(QUOTES.contains(c))", "1", UNIT, "hooks_on_windows_take_any_path"),
        ("a wrapper of the user's", "src/cli/claude.rs", "(!QUOTES.chars().any(single))", "(true || QUOTES.chars().any(single))", UNIT, "hooks_on_windows_take_any_path"),
        ("the drive in a folder's name", "src/watcher.rs", " || cfg!(windows) && s.eq_ignore_ascii_case(dir)", "", DAEMON, "the_mode_is_chosen_from_inside_the_session"),
        ("a folder that is gone", "src/project.rs", "let raw = crate::os::spelled(gitdir_line.trim().strip_prefix(\"gitdir:\")?.trim());", "let raw = gitdir_line.trim().strip_prefix(\"gitdir:\")?.trim().to_string();", UNIT, "a_moved_folder_is_followed_to_where_it_is"),
        ("the store's log", "src/encrypt.rs", "Connection::open(own_file(path))?", "Connection::open(path)?", UNIT, "encrypt::"),
        ("a path as people spell it", "src/os/windows.rs", "let real = std::fs::canonicalize(path)?;", "return std::fs::canonicalize(path);\n    #[allow(unreachable_code)]\n    let real = path.to_path_buf();", UNIT, "a_path_is_spelled_as_people_spell_it"),
        ("a network address, on the way up", "src/project.rs", ".filter(|anc| crate::os::may_look(anc))", "", UNIT, "a_network_address_is_a_name_and_no_question_to_its_server"),
        ("a network address, behind a link", "src/os.rs", "match may_look(path) {", "match true {", UNIT, "a_network_address_is_a_name_and_no_question_to_its_server"),
        ("a network address, in full", "src/os.rs", "false if path.is_absolute() => std::path::absolute(path).ok(),", "", UNIT, "a_network_address_is_a_name_and_no_question_to_its_server"),
        ("a folder of another system", "src/os.rs", "false if path.is_absolute() =>", "false =>", UNIT, "a_network_address_is_a_name_and_no_question_to_its_server"),
        ("a folder renamed in its capitals alone", "src/project.rs", "(from.len(), dir.starts_with(from.as_str()))", "from.len()", UNIT, "an_old_name_that_still_leads_there_is_the_new_one"),
        ("a folder typed in other capitals", "src/project.rs", "cfg!(windows) && start.eq_ignore_ascii_case(folder)", "false", UNIT, "a_folder_that_is_gone_has_one_name_too"),
        ("a network address, asked if it is there", "src/project.rs", "crate::os::may_look(Path::new(path)) && ", "", UNIT, "a_network_address_is_a_name_and_no_question_to_its_server"),
        ("a network address, with slashes", "src/os.rs", "[b'/', b'/', ..] => name.replace('/', \"\\\\\"),", "", UNIT, "a_network_address_is_a_name_and_no_question_to_its_server"),
        ("a network address, said to be gone", "src/daemon.rs", " && crate::os::may_look(p)", "", UNIT, "a_network_folder_is_not_said_to_be_gone"),
        ("a folder on another computer that was left", "src/project.rs", "        self.moved.retain(|from, _| ask(from));\n", "", UNIT, "a_network_address_is_a_name_and_no_question_to_its_server"),
        ("a folder on another computer that is known", "src/project.rs", "        self.known.retain(|_, at| ask(at));\n", "", UNIT, "a_network_address_is_a_name_and_no_question_to_its_server"),
        ("a move told on another system", "src/project.rs", "crate::os::may_look(place) || !place.is_absolute()", "crate::os::may_look(place)", UNIT, "what_was_said_before_a_move_is_kept_where_the_folder_is_now"),
        ("a folder on another computer has no number", "src/project.rs", "is_dir(dir).then(|| crate::os::stat(Path::new(dir)))", "Some(crate::os::stat(Path::new(dir)))", UNIT, "a_network_address_is_a_name_and_no_question_to_its_server"),
        ("a Claude Code folder on another computer", "src/daemon.rs", ".filter(|dir| crate::os::may_look(dir))", "", DAEMON, "a_claude_code_folder_is_followed_where_this_computer_has_it"),
    ("UTF-16 the other way round", "src/os.rs", "        [0xfe, 0xff, ..] => wide(u16::from_be_bytes),\n", "", UNIT, "a_text_is_read_whatever_program_saved_it"),
    ("a program with a name of its own", "src/cli/claude.rs", "before.ends_with(exe)", "program == exe", UNIT, "installing_hooks_twice_changes_nothing"),
    ("a copy left beside a file", "src/cli/files.rs", "if put.is_err() {", "if false {", UNIT, "a_file_that_cannot_be_replaced_is_named_and_leaves_no_copy"),
    ("a move asked of the daemon itself", "src/daemon.rs", "if crate::project::stands(&from) {", "if false {", DAEMON, "a_move_made_unseen_is_told_with_a_command"),
    ("a second file of the desktop app", "src/cli/claude.rs", "if found.iter().any(|file| file.exists()) {", "if false {", DAEMON, "install_reaches_the_chat_of_the_desktop_app"),
    ("relocate to its own name in other capitals", "src/cli.rs", "now.is_dir() && now.as_os_str() != to.as_str()", "now.is_dir()", DAEMON, "a_move_made_unseen_is_told_with_a_command"),
    ("relocate from a folder typed in other capitals", "src/cli.rs", "crate::project::below(&from, &now.to_string_lossy()) == Some(\"\")", "now.as_os_str() == from.as_str()", DAEMON, "a_move_made_unseen_is_told_with_a_command"),
    ("relocate from a network folder that stands", "src/cli.rs", "let stands = now.is_dir()", "let stands = crate::project::is_dir(&from)", DAEMON, "a_move_made_unseen_is_told_with_a_command"),
        ("a hook that a Mac wrote", "src/cli/claude.rs", "let foreign = cfg!(windows) && ", "let foreign = false && ", UNIT, "a_hook_another_system_wrote_is_not_ours"),
        ("all that it started", "src/os/windows.rs", "unsafe { TerminateJobObject(job.as_raw_handle(), 1) };", "", UNIT, "what_an_answer_leaves_running_is_not_waited_for"),
        ("ending a process", "src/os/windows.rs", "look(pid, Process::kill);", "look(pid, |_| ());", UNIT, "a_shell_is_stepped_over_and_a_process_that_ended_is_gone"),
        ("npm exec", "src/os/windows.rs", " || arg.ends_with(\"npm-cli.js\")", "", UNIT, "npx_is_stepped_over_and_another_script_is_not"),
        ("a program's name in capitals", "src/os/windows.rs", "args.join(\" \").to_lowercase()", "args.join(\" \")", UNIT, "npx_is_stepped_over_and_another_script_is_not"),
        ("a folder as Windows itself names it", "src/os.rs", "        [b'\\\\', b'\\\\', b'?', b'\\\\', _, b':', ..] => spelled(&name[4..]),\n", "", UNIT, "a_folder_that_is_gone_has_one_name_too"),
        ("a link in a linked folder", "src/encrypt.rs", "Some(store_dir(at).join(", "Some(dir_of(at).join(", UNIT, "a_link_in_a_linked_folder_leads_on_from_where_the_folder_is"),
        ("a worktree of WSL", "src/project.rs", "if raw.has_root() && !raw.is_absolute() {", "if false {", UNIT, "a_linked_worktree_resolves_to_its_repository"),
        ("the project in Codex's footer", "src/mcp.rs", "d.rsplit(std::path::is_separator).find", "d.rsplit('/').find", UNIT, "the_footer_names_the_folder_and_the_project"),
        ("relocate as Git Bash names a folder", "src/cli.rs", "Some(name) => crate::os::spelled(name).into(),", "Some(name) => name.into(),", DAEMON, "a_folder_is_one_project_however_it_is_spelled"),
        ("a program that runs, replaced", "install.ps1", "if (Test-Path -LiteralPath $exe) { [IO.File]::Move($exe, $old) }", "", DAEMON, "the_installer_for_windows_replaces_a_program_that_runs"),
        ("no process has the number 0", "src/os/windows.rs", "found.filter(|_| pid != 0)", "found", UNIT, "a_shell_is_stepped_over_and_a_process_that_ended_is_gone"),
    ]
wrong = 0
part, of, *first = sys.argv[1:]
part, of = int(part), int(of)
if first:
    names = [c[0] for c in CASES]
    CASES = CASES[names.index(first[0]) :][: int(first[1]) if first[1:] else None]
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
        try:
            ran = subprocess.run([exe[-1], "--include-ignored", test], capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=90)
            said, ended = ran.stdout[-900:], ran.returncode
        except subprocess.TimeoutExpired:
            ended = "hung"
    path.write_text(whole, encoding="utf-8", newline="")
    good = ended not in (0, "did not build")
    wrong += not good
    print(f"{'ok   ' if good else 'WRONG'} without «{name}» {test}: {ended}", flush=True)
    if not good:
        print(said, flush=True)
sys.exit(wrong)
