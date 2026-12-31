"""Undo each fix by itself and see its test fail. Run in a checkout, on Windows:
broken.py <part> <of how many> [first case [how many from it]]. From "settings" on they show on a Mac too."""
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
    ("a held parent", "src/watcher.rs", "=> unread = Some(e),", "=> drop(e),", UNIT, "a_transcript_that_is_held_is_read_later"),
    ("status, saved", "src/cli.rs", "for_saving(serde_json::to_string_pretty(&s)?)", "serde_json::to_string_pretty(&s)?", DAEMON, "the_projects_in_status_are_read_alike_in_every_code_page"),
    ("settings", "src/config.rs", "let read = match crate::os::read_text(&path) {", "let read = match std::fs::read_to_string(&path) {", UNIT, "a_text_is_read_whatever_program_saved_it"),
    ("an agent's settings", "src/cli/files.rs", "match crate::os::read_text(path) {", "match std::fs::read_to_string(path) {", UNIT, "a_text_is_read_whatever_program_saved_it"),
    ("the store's key", "src/encrypt.rs", "match crate::os::read_text(path) {", "match std::fs::read_to_string(path) {", UNIT, "a_text_is_read_whatever_program_saved_it"),
    ("a gateway", "src/claude_code.rs", "crate::os::read_text(&Config::claude_settings_path())", "std::fs::read_to_string(Config::claude_settings_path())", DAEMON, "a_claude_code_behind_a_gateway_is_not_taken_unasked"),
    ("an export", "src/cli.rs", "        crate::os::read_text(&file).with_context(", "        std::fs::read_to_string(&file).with_context(", DAEMON, "export_and_import_keep_the_scope"),
    ("Codex's footer", "src/mcp.rs", "    crate::os::read_text(&Config::codex_home()", "    std::fs::read_to_string(Config::codex_home()", DAEMON, "codex_s_footer_shows_delias_unless_declined"),
    ("a mark that is no text", "src/os.rs", "Ok(text.trim_start_matches('\\u{feff}').into())", "Ok(text)", UNIT, "a_text_is_read_whatever_program_saved_it"),
    ("a proxy for this machine", "src/net.rs", "true => client.proxy(None),", "true => client,", DAEMON, "a_proxy_is_not_asked_for_the_daemon"),
    ("another's daemon", "src/daemon.rs", "if theirs.as_bytes() != home.as_bytes() => {", "if theirs.is_empty() => {", DAEMON, "install_writes_the_mode_commands_and_doctor_repairs_them"),
    ("a file that is no object", "src/config.rs", "root @ serde_json::Value::Object(_) => Ok(root),", "root if true => Ok(root),", DAEMON, "a_choice_that_cannot_be_saved_is_an_error"),
    ("a held file of a process", "src/watcher.rs", "Err(e) => e.kind() == std::io::ErrorKind::NotFound,\n        Ok(raw)", "Err(_) => true,\n        Ok(raw)", UNIT, "a_transcript_that_is_held_is_read_later"),
    ("a neighbour no one can read", "src/watcher.rs", "Err(e) if crate::os::is_held(&e) => unread", "Err(e) if e.kind() != std::io::ErrorKind::NotFound => unread", UNIT, "a_neighbour_that_cannot_be_read_stops_nobody"),
    ("a home not made yet", "src/config.rs", "crate::project::once_at(&self.home)", "self.home.to_string_lossy().into_owned()", UNIT, "a_home_has_one_name_before_it_is_made_and_after"),
    ("a home named from here", "src/daemon.rs", "\"CODEX_HOME\", \"DELIAS_HOME\"]\n        .iter()\n        .filter_map", "\"CODEX_HOME\"]\n        .iter()\n        .filter_map", UNIT, "a_folder_named_from_here_keeps_the_daemon_here"),
    ("a separator at the end, moved", "src/daemon.rs", "        let given = crate::project::bare(given);\n", "", DAEMON, "a_project_from_another_system_is_moved_by_its_name"),
    ("a slow first start", "src/update.rs", "std::time::Duration::from_secs(120)", "crate::claude_code::LOGIN_DEADLINE", DAEMON, "update_installs_a_newer_version_only_when_asked"),
    ("one answer, status", "src/cli.rs", "Err(e) if e.is::<ureq::Error>() => {", "Err(e) if e.is::<ureq::Error>() && !client.healthy() => {", DAEMON, "what_a_command_says_of_the_daemon_is_one_answer"),
    ("one answer, stop", "src/main.rs", "match client.down().filter(", "match client.down().and_then(|_| client.down()).filter(", DAEMON, "what_a_command_says_of_the_daemon_is_one_answer"),
    ("whose the indicator is", "src/cli/claude.rs", "            .replace(\"HOME = ''\", &format!(\"HOME = '{}'\", config.home_id()))", "", DAEMON, "install_writes_the_mode_commands_and_doctor_repairs_them"),
    ("the option after an option", "src/secrets.rs", "[^\\s\"'`;,-][^\\s\"'`;,]*)", "[^\\s\"'`;,]+)", UNIT, "a_password_with_symbols_goes_whole"),
    ("a value in escaped quotes", "src/secrets.rs", "|\\\\+\"[^\"\\n]*\"|\\\\+'[^'\\n]*'|[^\\s\"'`;,()|", "|[^\\s\"'`;,()|", UNIT, "a_password_with_symbols_goes_whole"),
    ("an escaped line break", "src/secrets.rs", "r\"\\\\+(?-i:[nrt])\"", "r\"\\\\+(?-i:[r])\"", UNIT, "a_password_with_symbols_goes_whole"),
    ("the user's own spelling", "src/steer.rs", " || set(a).is_some_and(|s| s.is_match(said_by_user))", "", UNIT, "a_check_turned_off_is_noticed"),
    ("a name as typed", "src/daemon.rs", "            from = given.to_string();", "            let _ = given;", DAEMON, "a_project_from_another_system_is_moved_by_its_name"),
    ("a path of another system", "src/daemon.rs", "crate::project::is_full(project)", "std::path::Path::new(project).is_absolute()", DAEMON, "a_project_from_another_system_is_moved_by_its_name"),
    ("a separator at the end, saved", "src/project.rs", "let project = bare(&crate::os::spelled(project)).to_string();", "let project = crate::os::spelled(project);", UNIT, "a_named_project_is_the_directory_a_link_points_to"),
    ("a separator at the end, asked for", "src/project.rs", "let given = bare(&crate::os::spelled(&given)).to_string();", "let given = crate::os::spelled(&given);", DAEMON, "a_project_from_another_system_is_moved_by_its_name"),
    ("out of a root", "src/project.rs", "dir.strip_prefix(folder.trim_end_matches(parts(folder)))", "dir.strip_prefix(folder)", UNIT, "what_moves_from_a_root_or_to_one_is_named_in_full"),
    ("a log that cannot be put aside", "src/api_client.rs", "std::fs::rename(path, path.with_extension(\"log.1\")).ok();", "std::fs::rename(path, path.with_extension(\"log.1\"))?;", UNIT, "a_large_log_is_rotated_once_and_a_small_one_is_kept"),
    ("a password after its name", "src/secrets.rs", "SetEnvironmentVariable\\(", "SetEnvironmentVariables\\(", UNIT, "a_password_with_symbols_goes_whole"),
    ("a quote PowerShell knows", "src/cli/claude.rs", "'\\u{2018}', '\\u{2019}', '\\u{201a}', '\\u{201b}'", "'\\'', '\\'', '\\'', '\\''", UNIT, "hooks_on_windows_name_a_path_with_spaces"),
    # The batch after the seventh review.
    ("an edited note", "src/cli.rs", "Ok(lines(&crate::os::read_text(&path)?))", "Ok(lines(&std::fs::read_to_string(&path)?))", DAEMON, "an_edited_memory_is_not_left_in_the_temp_folder"),
    ("its ends of line", "src/cli.rs", "text.replace(\"\\r\\n\", \"\\n\").trim_end()", "text.trim_end()", DAEMON, "an_edited_memory_is_not_left_in_the_temp_folder"),
    ("a note closed as it was", "src/cli.rs", "if edited == lines(&current.content) {", "if edited == current.content {", DAEMON, "an_edited_memory_is_not_left_in_the_temp_folder"),
    ("an editor by name", "src/cli.rs", "starting the editor {editor:?}; EDITOR names another", "starting the editor", DAEMON, "an_editor_that_does_not_start_is_named"),
    ("a choice no one can read", "src/daemon.rs", "(crate::llm::Compute::None, Some(why))", "(crate::llm::Compute::None, None)", DAEMON, "a_config_that_cannot_be_read_sends_nothing_to_another_model"),
    ("a choice, said by doctor", "src/cli/doctor.rs", "println!(\"· extraction     {why}\");", "drop(why);", DAEMON, "a_config_that_cannot_be_read_sends_nothing_to_another_model"),
    ("a model from the environment first", "src/llm.rs", "        if let Some(c) = env_override() {\n            return Ok(c);\n        }\n        if let Some(saved) = config.saved_compute().map_err(|e| e.to_string())? {\n            return saved;\n        }\n", "        if let Some(saved) = config.saved_compute().map_err(|e| e.to_string())? {\n            return saved;\n        }\n        if let Some(c) = env_override() {\n            return Ok(c);\n        }\n", DAEMON, "a_choice_that_cannot_be_saved_is_an_error"),
    ("held history", "src/watcher.rs", "        file => {\n            let file = file?;\n            let (long, id)", "        Err(_) => None,\n        file => {\n            let file = file?;\n            let (long, id)", UNIT, "a_transcript_that_is_held_is_read_later"),
    ("one transcript's error", "src/watcher.rs", "read.or_else(|e| match e.is::<rusqlite::Error>() {", "read.or_else(|e| match true | e.is::<rusqlite::Error>() {", UNIT, "a_neighbour_that_cannot_be_read_stops_nobody"),
    ("how many were not read", "src/watcher.rs", "            unread.insert(path.into());\n", "", UNIT, "a_transcript_that_is_held_is_read_later"),
    ("a subagent no one can read", "src/watcher.rs", "Err(e) => e.kind() != std::io::ErrorKind::NotFound,\n    }", "Err(_) => false,\n    }", UNIT, "a_transcript_that_is_held_is_read_later"),
    ("a stretch no one can read", "src/extract/trust.rs", "there && held_back(&content, &nobody, llm)", "there && false", UNIT, "a_stretch_that_cannot_be_read_now_vouches_for_nothing"),
    ("why no daemon answers", "src/api_client.rs", "s if s.is_success() || s == OF_ANOTHER_HOME => Err(ANOTHER_HOME.into()),", "s if s.is_success() => Err(ANOTHER_HOME.into()),", DAEMON, "a_daemon_of_another_home_is_not_taken_for_ours"),
    ("an older daemon of another", "src/api_client.rs", "answer.headers().contains_key(crate::mode::HOME_HEADER) || self.running().is_some()", "answer.headers().contains_key(crate::mode::HOME_HEADER) || true", DAEMON, "an_older_daemon_of_another_home_is_not_taken_for_ours"),
    ("an older daemon asked for its state", "src/api_client.rs", "if status.is_success() && !self.is_ours(&resp) {", "if false {", DAEMON, "an_older_daemon_of_another_home_is_not_taken_for_ours"),
    ("a hook line for its shell", "src/cli/claude.rs", "Start::PowerShell => called(exe),\n        // A line", "Start::PowerShell => quoted(exe),\n        // A line", UNIT, "a_hook_line_is_written_for_the_shell_that_reads_it"),
    ("a hook line for Git Bash", "src/cli/claude.rs", "Start::Directly => quoted(&exe.replace('\\\\', \"/\")),", "Start::Directly => exe.to_string(),", UNIT, "a_hook_line_is_written_for_the_shell_that_reads_it"),
    ("a home with a space", "src/cli/claude.rs", "Start::Line => quoted(exe),", "Start::Line => exe.to_string(),", UNIT, "a_hook_line_is_written_for_the_shell_that_reads_it"),
    ("a key on a disk not here", "src/encrypt.rs", "path.symlink_metadata().is_ok()", "path.exists()", UNIT, "a_key_that_a_link_does_not_reach_is_not_replaced"),
    ("a proxy for this machine by any name", "src/net.rs", "ip.is_loopback() || ip.is_unspecified()", "ip == std::net::Ipv4Addr::LOCALHOST", UNIT, "net::"),
    ("an option in quotes", "src/secrets.rs", "!option && !none && assigned_secret(v, name)", "!none && assigned_secret(v, name)", UNIT, "a_password_with_symbols_goes_whole"),
    ("an option with no value", "src/secrets.rs", "!option && !none && assigned_secret(v, name)", "!option && assigned_secret(v, name)", UNIT, "a_password_with_symbols_goes_whole"),
    ("a name after a line break", "src/secrets.rs", "(?i)(?:(?:\\b|{BREAK})(?:setx", "(?i)(?:\\b(?:setx", UNIT, "a_password_with_symbols_goes_whole"),
    ("a value after a line break", "src/secrets.rs", "is_a_path(inner) || inner.contains('/')", "is_a_path(inner) || inner.contains(['/', '\\\\'])", UNIT, "a_password_with_symbols_goes_whole"),
    ("a word after ConvertTo-SecureString", "src/secrets.rs", "&& (quoted || letters_and_digits(v))", "", UNIT, "a_password_with_symbols_goes_whole"),
    ("an option in a list", "src/secrets.rs", "|(?:^|[\\s\"'`(\\[{=]|{BREAK})--?)", "|(?:^|[\\s\"'`]|{BREAK})--?)", UNIT, "a_password_with_symbols_goes_whole"),
    ("a share", "src/steer.rs", "for share in SHARES.iter()", "for share in SHARES[2..].iter()", UNIT, "a_destination_without_a_scheme_still_names_somewhere"),
    ("a share inside JSON", "src/steer.rs", "for share in SHARES.iter()", "for share in [&SHARES[0], &SHARES[2]].into_iter()", UNIT, "a_destination_without_a_scheme_still_names_somewhere"),
    ("a share with slashes", "src/steer.rs", "for share in SHARES.iter()", "for share in SHARES[..2].iter()", UNIT, "a_destination_without_a_scheme_still_names_somewhere"),
    ("a share by its server", "src/steer.rs", "(?:@\\w+)*", "", UNIT, "a_destination_without_a_scheme_still_names_somewhere"),
    ("a check off, spaced", "src/steer.rs", "-(?:ep|ex(?:e(?:c[a-z]*)?)?)", "-(?:xp)", UNIT, "a_check_turned_off_is_noticed"),
    ("a disk unplugged", "src/project.rs", "if !is_dir(known) && !is_root(known) =>", "if !is_dir(known) =>", UNIT, "a_moved_folder_is_followed_to_where_it_is"),
    ("a move from a root", "src/project.rs", ".filter_map(|(old, at)| moved(at, old, &place))", ".filter_map(|(old, at)| Some(format!(\"{old}{}\", place.strip_prefix(at.as_str())?)))", UNIT, "a_moved_folder_is_followed_to_where_it_is"),
    ('a share after an option', 'src/steer.rs', '        (r"|\\w\\w:", r"\\\\\\\\", r"\\\\", r"[\\w.-]{2,}"),', '        ("", r"\\\\\\\\", r"\\\\", r"[\\w.-]{2,}"),', UNIT, 'a_destination_without_a_scheme_still_names_somewhere'),
    ('a write asked about first', 'src/api_client.rs', 'Some(why) if why == ANOTHER_HOME => anyhow::bail!(why),', 'Some(why) if why == ANOTHER_HOME => Ok(()),', DAEMON, 'an_older_daemon_of_another_home_is_not_taken_for_ours'),
    ("waiting for another's to leave", 'src/api_client.rs', 'if was.is_none() && self.not_anothers().is_err() {', 'if false {', DAEMON, 'an_older_daemon_of_another_home_is_not_taken_for_ours'),
    ('a newer daemon left alone', 'src/api_client.rs', ' && !crate::update::newer(version)', '', UNIT, 'nobody_replaces_the_daemon_they_started'),
    ('a share the user named', 'src/steer.rs', 'return shares.iter().any(|s| s == a || s.starts_with(&inside));', 'let _ = (&shares, inside);\n                return said_by_user.replace(\'/\', r"\\").contains(&a[2..]);', UNIT, 'a_destination_without_a_scheme_still_names_somewhere'),
    ('a dot after two slashes', 'src/steer.rs', 'r"[\\w-]+\\.[\\w.-]+"', 'r"[\\w.-]{2,}"', UNIT, 'a_destination_without_a_scheme_still_names_somewhere'),
    ('a share by its long name', 'src/steer.rs', '(?:\\?{parts}(?i:unc){parts})?', '(?:\\?{parts}(?i:none){parts})?', UNIT, 'a_destination_without_a_scheme_still_names_somewhere'),
    ('a share with a port', 'src/steer.rs', '(?::\\d+)?', '', UNIT, 'a_destination_without_a_scheme_still_names_somewhere'),
    ('a password piped', 'src/secrets.rs', '[ \\t]*\\|[ \\t]*ConvertTo-SecureString\\b', '[ \\t]*\\|\\|\\|ConvertTo-SecureString\\b', UNIT, 'secrets::'),
    ('a password after a colon', 'src/secrets.rs', '(?:String|AsPlainText|Force))*[ \\t:]+', '(?:String|AsPlainText|Force))*[ \\t]+', UNIT, 'secrets::'),
    ('a proxy and a login', 'src/net.rs', "    let host = host.rsplit('@').next().unwrap_or_default();\n", '', UNIT, 'only_this_machine_is_asked_without_a_proxy'),
    ('a folder in full', 'src/cli/codex.rs', '"DELIAS_PORT" | "DELIAS_KEY_FILE" =>', '"DELIAS_PORT" | "DELIAS_KEY_FILE" | "XDG_CONFIG_HOME" =>', DAEMON, 'install_reaches_the_chat_of_the_desktop_app'),
    ('whoever typed install', 'src/cli/claude.rs', 'if typed || !old.is_object() {', 'if !old.is_object() {', UNIT, 'the_desktop_chat_is_where_the_last_install_was_typed'),
    ('whoever only updates', 'src/cli/claude.rs', 'if typed || !old.is_object() {', 'if true {', UNIT, 'the_desktop_chat_is_where_the_last_install_was_typed'),
    ('a port no longer set', 'src/cli/claude.rs', 'env.retain(|_, value| !value.is_null());', '', UNIT, 'the_desktop_chat_is_where_the_last_install_was_typed'),
    ('an entry with nothing to say', 'src/cli/claude.rs', 'match env.is_empty() {', 'match env.len() == 99 {', UNIT, 'the_desktop_chat_is_where_the_last_install_was_typed'),
    ('a check off, by its command', 'src/steer.rs', '\\bset-executionpolicy{policy}', '\\bset-nothing{policy}', UNIT, 'a_check_turned_off_is_noticed'),
    ('a check off for good', 'src/steer.rs', '"set-executionpolicy bypass",', '"-executionpolicy bypass",', UNIT, 'a_check_turned_off_is_noticed'),
    ('the name of a share', 'src/steer.rs', "!host.contains(['.', ':'])", 'host.is_empty()', UNIT, 'a_place_is_the_same_however_it_is_written'),
    ('an option that is no share', 'src/steer.rs', 'a.strip_prefix(r"\\\\").and_then(|a| a.split_once(\'\\\\\'))', "a.trim_start_matches('\\\\').split_once('\\\\')", UNIT, 'a_place_is_the_same_however_it_is_written'),
    ('a share in bold', 'src/steer.rs', '[^\\w\\\\/:]{also}', '[\\s(=]{also}', UNIT, 'a_destination_without_a_scheme_still_names_somewhere'),
    ('a share the user wrote in bold', 'src/steer.rs', "|c: char| !c.is_alphanumeric() && c != '$'", "['.', ':', '\\\\']", UNIT, 'a_destination_without_a_scheme_still_names_somewhere'),
    ('a hidden share', 'src/steer.rs', "!c.is_alphanumeric() && c != '$'", '!c.is_alphanumeric()', UNIT, 'a_destination_without_a_scheme_still_names_somewhere'),
    ('a path nobody can look up', 'src/extract/conversation.rs', 'crate::os::real(std::path::Path::new(path)).map_err(unread)?', 'crate::watcher::canonical(std::path::Path::new(path))', UNIT, 'a_stretch_that_cannot_be_read_now_vouches_for_nothing'),
]
if sys.platform == "win32":
    CASES += [
        ("a private file while it is made", "src/os/windows.rs", ".truncate(true).share_mode(0)", ".truncate(true)", UNIT, "a_private_file_outside_the_users_folder_is_the_owners"),
    ('settings held for a moment', 'src/os.rs', 'waiting(held, || std::fs::rename(new, path))', 'std::fs::rename(new, path)', UNIT, 'a_file_that_another_program_holds_is_replaced_when_it_is_free'),
    ('what was to be put there', 'src/os.rs', '        std::fs::remove_file(new).ok();\n', '', UNIT, 'a_file_that_another_program_holds_is_replaced_when_it_is_free'),
    ]
else:
    CASES += [
        ('a folder that was moved', 'src/daemon.rs', '&& config.home_id() != *home => {', '&& home.is_empty() => {', DAEMON, 'a_daemon_whose_folder_was_moved_makes_way_for_the_next'),
        ("this process's folder", "src/project.rs", "!anc.as_os_str().is_empty()", "true | anc.is_dir()", UNIT, "a_moved_folder_is_followed_to_where_it_is"),
        ("nothing but a separator", "src/project.rs", "bare.is_empty() || Path::new(path)", "Path::new(path)", UNIT, "what_moves_from_a_root_or_to_one_is_named_in_full"),
        ("a path brought from Windows", "src/project.rs", "(true, false) => rest.replace('\\\\', \"/\"),", "(true, false) => rest.to_string(),", UNIT, "what_moves_from_a_root_or_to_one_is_named_in_full"),
        ("a path taken to Windows", "src/project.rs", "(false, true) => rest.replace('/', r\"\\\"),", "(false, true) => rest.to_string(),", UNIT, "what_moves_from_a_root_or_to_one_is_named_in_full"),
        ("names parted as they were written", "src/project.rs", "match cfg!(windows) || is_windows(path) {", "match cfg!(windows) {", UNIT, "what_moves_from_a_root_or_to_one_is_named_in_full"),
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
