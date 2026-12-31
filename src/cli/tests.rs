use super::claude::repoint;
use super::codex::{footer_off, footer_on};
use super::files::read_json;
use super::*;

/// Every command file Claude Code offers is one the prompt hook settles,
/// typed as Claude Code sends it, with an id where the file asks for one.
#[test]
fn every_command_file_is_a_command_the_hook_settles() {
    for (name, _, argument, _) in COMMANDS {
        let id = if argument.is_empty() { "" } else { " 0190b2c4" };
        assert!(
            crate::hook::Typed::parse(&format!("/delias:{name}{id}")).is_some(),
            "/delias:{name} is offered but not settled"
        );
    }
    // When the hook cannot settle it, the agent reads what the body has it
    // run: the rules list, every mode's, must not be among that.
    let (.., rules) = COMMANDS.iter().find(|c| c.0 == "rules").unwrap();
    assert!(rules.contains("do not run it yourself"), "{rules}");
    // The agent may choose a mode when told to; the rest are the user's.
    let dir = crate::store::scratch("delias-cmds");
    install_commands(&dir).unwrap();
    for (name, ..) in COMMANDS {
        let file = std::fs::read_to_string(dir.join(format!("commands/delias/{name}.md")));
        let user_only = file.unwrap().contains("\ndisable-model-invocation: true\n");
        let mode = crate::mode::Choice::parse(name).is_some();
        assert_eq!(user_only, !mode, "/delias:{name}");
    }
}

/// Codex's footer is turned on in the tables already there, keeps every
/// other line, never replaces a provider of the user's own, and off takes
/// back only what is Delias's.
#[test]
fn the_codex_footer_is_set_in_place_and_only_ours_is_taken_back() {
    let on = |t: &str| footer_on(t).unwrap();
    let mine = "model = \"x\"\n\n[tui]\n# mine\ntheme = \"dark\"\n\n[features]\nfoo = true\n";
    let text = on(mine);
    assert_eq!(
        text,
        "model = \"x\"\n\n[tui]\nstatus_line_provider = { server = \"delias\", tool = \
         \"statusline\" }\n# mine\ntheme = \"dark\"\n\n[features]\n\
         tui_extensions_statusline = true\nfoo = true\n"
    );
    assert!(codex_statusline_named(&text));
    assert_eq!(on(&text), text, "again changes nothing");
    assert_eq!(
        on(""),
        "[features]\ntui_extensions_statusline = true\n\n[tui]\nstatus_line_provider = \
         { server = \"delias\", tool = \"statusline\" }\n"
    );
    assert_eq!(
        footer_off(&text),
        mine.replace(
            "[features]\n",
            "[features]\ntui_extensions_statusline = true\n"
        ),
        "off takes only the provider; the flag may be the user's"
    );
    assert_eq!(footer_off(mine), mine);
    let quoted = "[tui]\nstatus_line_provider = { server = 'delias', tool = 'statusline' }\n";
    assert!(codex_statusline_named(quoted));
    assert_eq!(footer_off(quoted), "[tui]\n");

    // The flag set false by the user is theirs: never flipped.
    for off in [
        "[features]\ntui_extensions_statusline = false\n",
        "[features]\ntui_extensions_statusline = false # mine\n",
        "[features]\ntui_extensions_statusline = false\n\n[tui]\n\
         status_line_provider = { server = \"delias\", tool = \"statusline\" }\n",
    ] {
        let why = footer_on(off).unwrap_err();
        assert!(why.contains("= false"), "{why}");
    }

    // Theirs: named, never replaced, and off leaves it with its flag.
    let theirs = "[features]\ntui_extensions_statusline = true\n\n[tui]\n\
                  status_line_provider = { server = \"mine\", tool = \"bar\" }\n";
    let refused = footer_on(theirs).unwrap_err();
    assert!(refused.contains("server = \"mine\""), "{refused}");
    assert_eq!(footer_off(theirs), theirs);
    assert!(!codex_statusline_named(theirs));
    let dotted = "[tui]\nstatus_line_provider.server = \"mine\"\n";
    assert!(footer_on(dotted).is_err() && footer_off(dotted) == dotted);
    // A provider written as its own table would be defined twice.
    for table in [
        "[tui.status_line_provider]\nserver = \"mine\"\ntool = \"bar\"\n",
        "[tui]\ntheme = \"dark\"\n\n[ tui . 'status_line_provider' ]\nserver = \"delias\"\n",
    ] {
        let why = footer_on(table).unwrap_err();
        assert!(why.contains("of your own"), "{why}");
        assert_eq!(footer_off(table), table);
    }
    assert!(!codex_statusline_named(
        "[mcp_servers.x]\nstatus_line_provider = { server = \"delias\" }\n"
    ));

    // A table set above the tables cannot be added again below them.
    for top in [
        "features.foo = true\n",
        "features = { foo = true }\n",
        "tui.theme = \"dark\"\n",
        "\"tui\" = { theme = \"dark\" }\n",
    ] {
        let text = format!("{top}\n[mcp_servers.delias]\ncommand = \"d\"\n");
        assert!(footer_on(&text).is_err(), "{text}");
    }
    assert!(
        footer_on("[x]\nfeatures.foo = true\n").is_ok(),
        "x.features, not features"
    );
}

fn tmp_config(body: &str) -> std::path::PathBuf {
    let dir = crate::store::scratch("delias-cli");
    let path = dir.join(".claude.json");
    if !body.is_empty() {
        std::fs::write(&path, body).unwrap();
    }
    path
}

#[test]
fn register_preserves_everything_else() {
    // The real file holds the user's credentials and other MCP servers.
    let path = tmp_config(
        r#"{"userID":"keep-me","mcpServers":{"figma":{"type":"http","url":"https://x"}}}"#,
    );
    register_via_json(&path, "/usr/local/bin/delias").unwrap();

    let root = read_json(&path).unwrap();
    assert_eq!(root["userID"], "keep-me");
    assert_eq!(root["mcpServers"]["figma"]["url"], "https://x");
    assert_eq!(
        root["mcpServers"]["delias"]["command"],
        "/usr/local/bin/delias"
    );
    assert_eq!(root["mcpServers"]["delias"]["args"][0], "mcp");
}

/// Only our entry changes: a user's own hook in the same group, and
/// every other event, stay exactly as they were.
#[test]
fn installing_hooks_never_removes_someone_elses() {
    let path = tmp_config("").with_file_name("settings.json");
    std::fs::write(
        &path,
        r#"{"hooks":{"UserPromptSubmit":[{"hooks":[{"type":"command","command":"my-logger"},{"type":"command","command":"/old/delias hook prompt"}]}]}}"#,
    )
    .unwrap();
    install_hooks(&path, "/new/delias", Start::Line).unwrap();
    let root = read_json(&path).unwrap();
    let groups = root["hooks"]["UserPromptSubmit"].as_array().unwrap();
    let commands: Vec<&str> = groups
        .iter()
        .flat_map(|g| g["hooks"].as_array().unwrap())
        .filter_map(|h| h["command"].as_str())
        .collect();
    assert!(commands.contains(&"my-logger"), "{commands:?}");
    assert!(commands.contains(&"/new/delias hook prompt"));
    assert!(!commands.contains(&"/old/delias hook prompt"));
    assert_eq!(
        install_hooks(&path, "/new/delias", Start::Line).unwrap(),
        0,
        "second run changes nothing"
    );
}

/// Hooks in a shape Delias does not know are refused and left as they were.
#[test]
fn hooks_in_a_shape_not_known_are_left_alone() {
    for (case, raw) in [
        (
            "an event that is not a list",
            r#"{"hooks":{"SessionStart":{"hooks":[{"command":"my-script"}]}}}"#,
        ),
        ("hooks that are not an object", r#"{"hooks":[1,2]}"#),
    ] {
        let path = tmp_config("").with_file_name("settings.json");
        std::fs::write(&path, raw).unwrap();
        assert!(install_hooks(&path, "/n", Start::Line).is_err(), "{case}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), raw, "{case}");
    }
}

/// A header spelled differently is still ours, and nothing after our
/// section — an array of tables included — goes with it.
#[test]
fn codex_registration_reads_headers_as_toml_does() {
    let path = tmp_config("").with_file_name("config.toml");
    std::fs::write(
        &path,
        "[ mcp_servers.\"delias\" ] # added by delias\ncommand = \"/old\"\nargs = [\"mcp\"]\n\n[[profiles]]\nname = \"work\"\n",
    )
    .unwrap();
    assert!(register_codex_mcp(&path, "/usr/local/bin/delias", Some(false)).unwrap());
    let after = std::fs::read_to_string(&path).unwrap();
    assert!(after.contains("[[profiles]]\nname = \"work\""), "{after}");
    assert!(!after.contains("/old"), "{after}");
    assert_eq!(after.matches("[mcp_servers.delias]").count(), 1, "{after}");
}

/// remember runs unasked in Codex only while the agent-writes mode is on,
/// and the question comes back when it is turned off.
#[test]
fn codex_asks_before_remember_unless_the_agent_writes() {
    let path = tmp_config("").with_file_name("config.toml");
    let table = "[mcp_servers.delias.tools.remember]";
    assert!(register_codex_mcp(&path, "/n", Some(false)).unwrap());
    assert!(!std::fs::read_to_string(&path).unwrap().contains(table));
    assert!(register_codex_mcp(&path, "/n", Some(true)).unwrap());
    assert!(std::fs::read_to_string(&path).unwrap().contains(table));
    assert!(
        !register_codex_mcp(&path, "/n", Some(true)).unwrap(),
        "unchanged"
    );
    assert!(register_codex_mcp(&path, "/n", Some(false)).unwrap());
    let after = std::fs::read_to_string(&path).unwrap();
    assert!(!after.contains(table), "{after}");
    assert!(
        !register_codex_mcp(&path, "/n", Some(false)).unwrap(),
        "unchanged"
    );
}

/// The names the user listed in `env_vars` stay, ours join them once, and a
/// second pass (what `doctor` runs) changes nothing.
#[test]
fn the_user_s_env_vars_are_kept_beside_ours() {
    let path = tmp_config("").with_file_name("config.toml");
    for (theirs, want) in [
        (
            "env_vars = [\"DELIAS_HOME\", 'HTTPS_PROXY']\n",
            r#"["DELIAS_HOME","HTTPS_PROXY","DELIAS_MODE","DELIAS_PORT","DELIAS_KEY_FILE","CODEX_HOME","CLAUDE_CONFIG_DIR","XDG_CONFIG_HOME"]"#,
        ),
        (
            "env_vars = [\n  \"DELIAS_HOME\", # a \"second\" profile\n  \"DELIAS_MODE\",\n]\n",
            r#"["DELIAS_HOME","DELIAS_MODE","DELIAS_PORT","DELIAS_KEY_FILE","CODEX_HOME","CLAUDE_CONFIG_DIR","XDG_CONFIG_HOME"]"#,
        ),
        (
            "",
            r#"["DELIAS_MODE","DELIAS_HOME","DELIAS_PORT","DELIAS_KEY_FILE","CODEX_HOME","CLAUDE_CONFIG_DIR","XDG_CONFIG_HOME"]"#,
        ),
    ] {
        std::fs::write(
            &path,
            format!("[mcp_servers.delias]\ncommand = \"/old\"\n{theirs}\n[mcp_servers.figma]\nenv_vars = [\"X\"]\n"),
        )
        .unwrap();
        assert!(register_codex_mcp(&path, "/n", None).unwrap());
        let after = std::fs::read_to_string(&path).unwrap();
        assert!(after.contains(&format!("env_vars = {want}\n")), "{after}");
        assert_eq!(after.matches("env_vars").count(), 2, "{after}");
        assert!(
            after.ends_with("[mcp_servers.figma]\nenv_vars = [\"X\"]\n"),
            "{after}"
        );
        assert!(!register_codex_mcp(&path, "/n", None).unwrap(), "{after}");
    }
}

/// A remember table the user wrote, with more in it than ours, stays
/// when the mode is off.
#[test]
fn a_remember_table_the_user_wrote_is_kept() {
    let path = tmp_config("").with_file_name("config.toml");
    let mine =
        "[mcp_servers.delias.tools.remember]\napproval_mode = \"approve\"\nnote = \"mine\"\n";
    register_codex_mcp(&path, "/n", Some(false)).unwrap();
    let with_mine = format!("{}\n{mine}", std::fs::read_to_string(&path).unwrap());
    std::fs::write(&path, &with_mine).unwrap();
    assert!(!register_codex_mcp(&path, "/n", Some(false)).unwrap());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), with_mine);
}

/// Turning the question on or off touches that one table: what else the
/// user keeps under ours, and what follows it, stays.
#[test]
fn switching_remember_approval_keeps_the_rest_of_ours() {
    let path = tmp_config("").with_file_name("config.toml");
    std::fs::write(
        &path,
        "[mcp_servers.delias]\ncommand = \"/n\"\nargs = [\"mcp\"]\ndefault_tools_approval_mode = \"writes\"\nenv_vars = [\"DELIAS_MODE\",\"DELIAS_HOME\",\"DELIAS_PORT\",\"DELIAS_KEY_FILE\",\"CODEX_HOME\",\"CLAUDE_CONFIG_DIR\",\"XDG_CONFIG_HOME\"]\n\n\
         [mcp_servers.delias.env]\nDELIAS_PORT = \"5800\"\n\n# my servers\n[mcp_servers.figma]\nurl = \"x\"\n",
    )
    .unwrap();
    assert!(register_codex_mcp(&path, "/n", Some(true)).unwrap());
    assert!(
        !register_codex_mcp(&path, "/n", None).unwrap(),
        "unknown keeps it"
    );
    assert!(register_codex_mcp(&path, "/n", Some(false)).unwrap());
    let after = std::fs::read_to_string(&path).unwrap();
    assert!(after.contains("DELIAS_PORT = \"5800\""), "{after}");
    assert!(
        after.contains("# my servers\n[mcp_servers.figma]"),
        "{after}"
    );
    assert!(!after.contains("tools.remember"), "{after}");
}

#[test]
fn toml_headers_are_read_with_their_quotes() {
    let keys = |l: &str| codex::toml_header(l).map(|(a, k)| (a, k.join("|")));
    assert_eq!(
        keys("[mcp_servers.'delias']"),
        Some((false, "mcp_servers|delias".into()))
    );
    assert_eq!(
        keys("[mcp_servers.\"delias.dev\"]"),
        Some((false, "mcp_servers|delias.dev".into()))
    );
    assert_eq!(
        keys("[mcp_servers.\"a#b\"] # c"),
        Some((false, "mcp_servers|a#b".into()))
    );
    assert_eq!(keys("[[profiles]]"), Some((true, "profiles".into())));
    assert_eq!(
        keys(r#"[projects."/a\"b"]"#),
        Some((false, "projects|/a\"b".into()))
    );
    assert_eq!(keys("args = [\"mcp\"]"), None);
    assert_eq!(keys("[a] b"), None);
}

#[test]
fn a_hook_group_of_any_shape_is_kept_as_it_was() {
    let path = tmp_config("").with_file_name("settings.json");
    std::fs::write(&path, r#"{"hooks":{"SessionEnd":["echo done",null,3]}}"#).unwrap();
    install_hooks(&path, "/n", Start::Line).unwrap();
    let root = read_json(&path).unwrap();
    let groups = root["hooks"]["SessionEnd"].as_array().unwrap();
    assert_eq!(&groups[..3], &[json!("echo done"), json!(null), json!(3)]);
}

#[test]
fn codex_registration_keeps_the_rest_of_its_config() {
    let path = tmp_config("").with_file_name("config.toml");
    let before = "model = \"gpt-5\"\n\n# my servers\n[mcp_servers.figma]\nurl = \"https://x\"\n\n\
                  [mcp_servers.delias]\ncommand = \"/old/delias\"\nargs = [\"mcp\"]\n\n\
                  [mcp_servers.delias.env]\nX = \"1\"\n\n[features]\nhooks = true\n";
    std::fs::write(&path, before).unwrap();

    assert!(register_codex_mcp(&path, "/usr/local/bin/delias", Some(false)).unwrap());
    let after = std::fs::read_to_string(&path).unwrap();
    assert!(after.starts_with(
        "model = \"gpt-5\"\n\n# my servers\n[mcp_servers.figma]\nurl = \"https://x\"\n"
    ));
    assert!(after.contains("[features]\nhooks = true\n"));
    assert!(!after.contains("/old/delias"), "{after}");
    assert_eq!(after.matches("[mcp_servers.delias]").count(), 1);
    // Rewritten where it stood, with the env the user gave it.
    assert!(after.contains(
        "[mcp_servers.delias]\ncommand = \"/usr/local/bin/delias\"\nargs = [\"mcp\"]\ndefault_tools_approval_mode = \"writes\"\nenv_vars = [\"DELIAS_MODE\",\"DELIAS_HOME\",\"DELIAS_PORT\",\"DELIAS_KEY_FILE\",\"CODEX_HOME\",\"CLAUDE_CONFIG_DIR\",\"XDG_CONFIG_HOME\"]\n\n\
         [mcp_servers.delias.env]\nX = \"1\"\n\n[features]"
    ), "{after}");

    assert!(
        !register_codex_mcp(&path, "/usr/local/bin/delias", Some(false)).unwrap(),
        "second run changes nothing"
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), after);
}

#[test]
fn register_is_idempotent_and_repoints_a_moved_binary() {
    let path = tmp_config("{}");
    register_via_json(&path, "/old/delias").unwrap();
    assert!(registered_with(&path, "/old/delias").unwrap());
    assert!(!registered_with(&path, "/new/delias").unwrap());

    register_via_json(&path, "/new/delias").unwrap();
    assert!(registered_with(&path, "/new/delias").unwrap());
    // Still exactly one entry, not a duplicate.
    assert_eq!(
        read_json(&path).unwrap()["mcpServers"]
            .as_object()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn register_creates_a_missing_config() {
    let path = tmp_config("");
    assert!(!registered_with(&path, "/bin/delias").unwrap());
    register_via_json(&path, "/bin/delias").unwrap();
    assert!(registered_with(&path, "/bin/delias").unwrap());
}

#[test]
fn register_leaves_no_temp_file_behind() {
    let path = tmp_config("{}");
    register_via_json(&path, "/bin/delias").unwrap();
    assert!(!path.with_extension("delias-tmp").exists());
}

/// A settings file kept in a dotfiles repository is written there, and the
/// link to it stays a link.
#[cfg(unix)]
#[test]
fn a_config_that_is_a_link_is_written_where_it_lives() {
    let real = tmp_config("{}");
    let link = real.with_extension("link");
    crate::os::link(&real, &link).unwrap();
    register_via_json(&link, "/bin/delias").unwrap();
    assert!(link.is_symlink());
    assert!(registered_with(&real, "/bin/delias").unwrap());
}

#[cfg(unix)]
#[test]
fn written_config_is_owner_only() {
    use std::os::unix::fs::PermissionsExt;
    let path = tmp_config("{}");
    register_via_json(&path, "/bin/delias").unwrap();
    let mode = std::fs::metadata(&path).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600, "config holds credentials");
}

/// On Windows some programs begin a text with a mark, and its own PowerShell
/// saves UTF-16.
#[test]
fn a_text_is_read_whatever_program_saved_it() {
    let config = Config {
        home: crate::store::scratch("delias-saved"),
        port: 0,
    };
    let path = config.home.join("text");
    for wide in [false, true] {
        let save = |path: &std::path::Path, text: &str| {
            let text = format!("\u{feff}{text}");
            let units = text.encode_utf16().flat_map(u16::to_le_bytes);
            let bytes = if wide { units.collect() } else { text.into() };
            std::fs::write::<_, Vec<u8>>(path, bytes).unwrap();
        };
        save(&path, r#"{"model": "größe"}"#);
        assert_eq!(read_json(&path).unwrap()["model"], "größe");

        save(&path, "[mcp_servers.delias]\r\ncommand = \"old\"\r\n");
        super::codex::register_codex_mcp(&path, "/bin/delias", None).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text.matches("[mcp_servers.delias]").count(), 1, "{text}");

        save(&path, &"5e".repeat(32));
        let key = crate::encrypt::Place::File(path.clone()).load();
        assert_eq!(key.unwrap().unwrap().hex(), "5e".repeat(32));

        let settings = r#"{"extraction": {"provider": "anthropic", "key": "k", "model": "größe"}}"#;
        save(&config.config_path(), settings);
        let chosen = || config.saved_compute().unwrap().unwrap().unwrap().label();
        assert_eq!(chosen(), "anthropic (größe)");
        config.save_flag("codex_statusline", false).unwrap();
        assert_eq!(chosen(), "anthropic (größe)");
    }
    std::fs::write(&path, b"gr\xf6\xdfe").unwrap();
    assert!(read_json(&path).is_err(), "letters of an unknown kind");
}

/// PowerShell reads what a program prints in its console's own code page.
#[test]
fn json_in_ascii_says_the_same() {
    let doc = json!({ "größe": ["\"日本\"\n", "🦔", "a\\u00f6"] });
    let text = ascii(&doc.to_string());
    assert!(text.is_ascii(), "{text}");
    let back: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(back, doc);
}

#[test]
fn a_claude_code_that_gives_a_hook_no_arguments_is_told_by_its_version() {
    for (version, old) in [
        ("2.1.138 (Claude Code)", true),
        ("1.0.128 (Claude Code)", true),
        ("2.1.139 (Claude Code)", false),
        ("2.2.0", false),
        ("3.0.0 (Claude Code)", false),
        // One that did not say.
        ("", false),
        ("error: unknown option", false),
    ] {
        assert_eq!(super::claude::takes_no_arguments(version), old, "{version}");
    }
}

#[test]
fn read_json_tolerates_empty_and_missing_but_not_garbage() {
    assert_eq!(read_json(&tmp_config("")).unwrap(), json!({}));
    assert_eq!(read_json(&tmp_config("   ")).unwrap(), json!({}));
    assert!(read_json(&tmp_config("{not json")).is_err());
}

#[test]
fn the_desktop_chat_entry_leaves_the_rest_of_its_file_alone() {
    let path = tmp_config(r#"{"preferences":{"x":1},"mcpServers":{"other":{"command":"o"}}}"#);
    let none = || json!({ "DELIAS_PORT": null });
    assert!(register_desktop(&path, "/bin/delias", none(), true).unwrap());
    let root = read_json(&path).unwrap();
    assert_eq!(root["preferences"]["x"], 1);
    assert_eq!(root["mcpServers"]["other"]["command"], "o");
    assert_eq!(root["mcpServers"]["delias"]["args"][1], "--no-project");
    assert!(
        !register_desktop(&path, "/bin/delias", none(), true).unwrap(),
        "rewrote an entry in step"
    );
    assert!(
        register_desktop(&path, "/elsewhere/delias", none(), false).unwrap(),
        "kept a stale path"
    );
    for broken in [r#"{"mcpServers":[1]}"#, "[]"] {
        assert!(register_desktop(&tmp_config(broken), "/n", none(), true).is_err());
    }
}

/// It is for the Delias of whoever typed `install` last. A doctor, or a Delias
/// that updates itself, leaves it where it is, and says it only in a new entry.
#[test]
fn the_desktop_chat_is_where_the_last_install_was_typed() {
    let plain = r#"{"mcpServers":{"delias":{"command":"/n","args":["mcp","--no-project"]}}}"#;
    let there = r#"{"mcpServers":{"delias":{"command":"/n","args":["mcp","--no-project"],
        "env":{"DELIAS_PORT":"5759","HTTPS_PROXY":"p"}}}}"#;
    for (before, here, typed, after) in [
        ("{}", json!("5758"), false, json!({"DELIAS_PORT": "5758"})),
        (plain, json!("5758"), true, json!({"DELIAS_PORT": "5758"})),
        (plain, json!(null), true, json!(null)),
        (
            there,
            json!("5758"),
            true,
            json!({"DELIAS_PORT": "5758", "HTTPS_PROXY": "p"}),
        ),
        (there, json!(null), true, json!({"HTTPS_PROXY": "p"})),
        (
            there,
            json!("5758"),
            false,
            json!({"DELIAS_PORT": "5759", "HTTPS_PROXY": "p"}),
        ),
    ] {
        let path = tmp_config(before);
        let changed = register_desktop(&path, "/n", json!({ "DELIAS_PORT": here }), typed);
        let entry = &read_json(&path).unwrap()["mcpServers"]["delias"];
        let was = &serde_json::from_str::<serde_json::Value>(before).unwrap()["mcpServers"];
        assert_eq!(changed.unwrap(), was["delias"] != *entry, "{here} {typed}");
        assert_eq!(entry["env"], after, "{here} {typed}");
    }
}

#[test]
fn refuse_to_write_over_a_non_object_config() {
    let path = tmp_config("[1,2,3]");
    assert!(register_via_json(&path, "/bin/delias").is_err());
}

#[test]
fn hooks_install_without_disturbing_foreign_ones() {
    // A real settings.json is full of other people's hooks.
    let path = tmp_config(
        r#"{"model":"opus","hooks":{"Stop":[{"hooks":[{"type":"command","command":"workmux done"}]}],
                "PreCompact":[{"hooks":[{"type":"command","command":"someone-elses-tool"}]}]}}"#,
    );
    assert_eq!(
        install_hooks(&path, "/bin/delias", Start::Line).unwrap(),
        crate::hook::EVENTS.len()
    );

    let root = read_json(&path).unwrap();
    assert_eq!(root["model"], "opus", "unrelated settings survive");
    assert_eq!(
        root["hooks"]["Stop"][0]["hooks"][0]["command"],
        "workmux done"
    );
    // Ours is appended beside the foreign PreCompact hook, not over it.
    let pre = root["hooks"]["PreCompact"].as_array().unwrap();
    assert_eq!(pre.len(), 2);
    assert_eq!(pre[0]["hooks"][0]["command"], "someone-elses-tool");
    assert_eq!(
        pre[1]["hooks"][0]["command"],
        "/bin/delias hook pre-compact"
    );
    assert_eq!(
        root["hooks"]["SessionEnd"][0]["hooks"][0]["command"],
        "/bin/delias hook session-end"
    );
    // SessionStart is what injects context; without it the killer scenario
    // silently does nothing.
    assert_eq!(
        root["hooks"]["SessionStart"][0]["hooks"][0]["command"],
        "/bin/delias hook session-start"
    );
    // And the per-turn one, which is the half of the product a hosted
    // memory cannot afford.
    assert_eq!(
        root["hooks"]["UserPromptSubmit"][0]["hooks"][0]["command"],
        "/bin/delias hook prompt"
    );
}

#[test]
fn installing_hooks_twice_changes_nothing() {
    let path = tmp_config("{}");
    assert_eq!(
        install_hooks(&path, "/bin/delias", Start::Line).unwrap(),
        crate::hook::EVENTS.len()
    );
    assert_eq!(install_hooks(&path, "/bin/delias", Start::Line).unwrap(), 0);
    assert_eq!(
        read_json(&path).unwrap()["hooks"]["PreCompact"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn a_moved_binary_is_repointed_not_duplicated() {
    let path = tmp_config("{}");
    install_hooks(&path, "/old/delias", Start::Line).unwrap();
    assert_eq!(
        install_hooks(&path, "/new/delias", Start::Line).unwrap(),
        crate::hook::EVENTS.len()
    );

    let pre = read_json(&path).unwrap()["hooks"]["PreCompact"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(pre.len(), 1, "the stale entry is replaced");
    assert_eq!(
        pre[0]["hooks"][0]["command"],
        "/new/delias hook pre-compact"
    );
}

/// The two ways to start a program on Windows, with a path that a shell would
/// take apart: written once, found again, repointed where they stand, and
/// folded when two are the same.
#[test]
fn hooks_on_windows_name_a_path_with_spaces() {
    for start in [Start::Directly, Start::PowerShell] {
        for name in ["O'Neil", "O\u{2019}Neil", "O''\u{2018}Neil"] {
            a_path_with_spaces(start, &format!(r"C:\Users\Jane {name}\bin\delias.exe"));
        }
    }
}

fn a_path_with_spaces(start: Start, new: &str) {
    let old = r"C:\Old\delias.exe";
    {
        let path = tmp_config(
            r#"{"hooks":{"Stop":[{"hooks":[
                {"type":"command","command":"C:\\tools\\notify.exe","args":["hook","stop"]},
                {"type":"command","command":"C:\\tools\\wrap.exe","args":["delias","hook","stop"]}]}]}}"#,
        );
        let stop = || {
            let root = read_json(&path).unwrap();
            let groups = root["hooks"]["Stop"].as_array().unwrap().clone();
            groups
                .iter()
                .flat_map(|g| g["hooks"].as_array().unwrap().clone())
                .collect::<Vec<_>>()
        };
        let theirs = stop();
        // A wrapper counts as ours and is left as it is, so nothing is added.
        install_hooks(&path, old, start).unwrap();
        assert_eq!(stop(), theirs);

        std::fs::write(&path, "{}").unwrap();
        install_hooks(&path, old, start).unwrap();
        assert_eq!(
            install_hooks(&path, new, start).unwrap(),
            crate::hook::EVENTS.len()
        );
        assert_eq!(install_hooks(&path, new, start).unwrap(), 0);
        let ours = match start {
            Start::Directly => json!({"type": "command", "command": new, "args": ["hook", "stop"]}),
            _ => {
                let twice = |path: String, quote: char| {
                    path.replace(quote, &String::from_iter([quote, quote]))
                };
                let path = ['\'', '\u{2018}', '\u{2019}']
                    .into_iter()
                    .fold(new.to_string(), twice);
                json!({"type": "command", "command": format!("& '{path}' hook stop")})
            }
        };
        assert_eq!(stop(), std::slice::from_ref(&ours));

        let mut root = read_json(&path).unwrap();
        root["hooks"]["Stop"] = json!([{ "hooks": [ours.clone()] }, { "hooks": [ours.clone()] }]);
        std::fs::write(&path, root.to_string()).unwrap();
        install_hooks(&path, new, start).unwrap();
        let twice = "the same command twice runs twice";
        assert_eq!(stop(), std::slice::from_ref(&ours), "{twice}");

        // From a Mac's settings, with what the user set beside it.
        if start == Start::Directly {
            root["hooks"]["Stop"] = json!([{ "hooks": [
                {"type": "command", "command": "/Users/me/.local/bin/delias hook stop", "timeout": 7}
            ]}]);
            std::fs::write(&path, root.to_string()).unwrap();
            install_hooks(&path, new, start).unwrap();
            let mut kept = ours;
            kept["timeout"] = json!(7);
            assert_eq!(stop(), [kept]);
        }
    }
}

/// A second profile's hooks carry `HOME=... DELIAS_PORT=...` in front
/// of the binary; that prefix is what sends them to its own daemon.
/// Install and doctor leave it alone when nothing moved, and when the
/// binary moved they repoint the binary and nothing else.
#[test]
fn a_hook_prefix_survives_install_and_a_moved_binary() {
    let path = tmp_config("").with_file_name("settings.json");
    let prefix = "HOME=/Users/me/.work-home DELIAS_PORT=5758 ";
    std::fs::write(
        &path,
        format!(
            r#"{{"hooks":{{"Stop":[{{"hooks":[{{"type":"command","command":"{prefix}/old/delias hook stop"}}]}}]}}}}"#
        ),
    )
    .unwrap();
    let stop = |path: &std::path::Path| {
        let root = read_json(path).unwrap();
        let groups = root["hooks"]["Stop"].as_array().unwrap().clone();
        assert_eq!(groups.len(), 1, "duplicated: {groups:?}");
        groups[0]["hooks"][0]["command"]
            .as_str()
            .unwrap()
            .to_string()
    };
    assert_eq!(
        install_hooks(&path, "/old/delias", Start::Line).unwrap(),
        crate::hook::EVENTS.len() - 1,
        "only the missing events are added"
    );
    assert_eq!(stop(&path), format!("{prefix}/old/delias hook stop"));
    install_hooks(&path, "/new/delias", Start::Line).unwrap();
    assert_eq!(stop(&path), format!("{prefix}/new/delias hook stop"));
    assert_eq!(install_hooks(&path, "/new/delias", Start::Line).unwrap(), 0);
}

#[test]
fn repointing_a_hook_changes_only_the_binary() {
    let r = |c: &str| repoint(c, "/new/delias", "stop", Start::Line);
    assert_eq!(r("/new/delias hook stop"), None, "already there");
    assert_eq!(
        r("/old/delias hook stop").as_deref(),
        Some("/new/delias hook stop")
    );
    assert_eq!(
        r("HOME='/Users/John Smith/w' A_1=\"x y\" /old/delias hook stop 2>/dev/null").as_deref(),
        Some("HOME='/Users/John Smith/w' A_1=\"x y\" /new/delias hook stop 2>/dev/null")
    );
    // A wrapper the user wrote around us is theirs.
    assert_eq!(r("bash -lc 'delias hook stop'"), None);
    assert_eq!(r("env DELIAS_PORT=1 delias hook stop"), None);
}

/// Settings brought from another system name a path that this one's shell has
/// to be able to read, and a home may have a space in it.
#[test]
fn a_hook_line_is_written_for_the_shell_that_reads_it() {
    let mac = "/Users/me/.local/bin/delias hook stop";
    let spaced = "'/Users/John O'\\''Neil/bin/delias' hook stop";
    let windows = r"& 'C:\Users\Jane Doe\bin\delias.exe' hook stop";
    let to = r"C:\Users\Jane Doe\bin\delias.exe";
    for (start, exe, line, want) in [
        (Start::Line, "/new/delias", windows, "/new/delias hook stop"),
        (Start::Line, "/new/delias", spaced, "/new/delias hook stop"),
        (Start::Line, "/Users/John O'Neil/bin/delias", mac, spaced),
        (Start::PowerShell, to, mac, windows),
        (
            Start::Directly,
            to,
            "DELIAS_PORT=5758 /Users/me/.local/bin/delias hook stop",
            "DELIAS_PORT=5758 'C:/Users/Jane Doe/bin/delias.exe' hook stop",
        ),
    ] {
        let written = repoint(line, exe, "stop", start);
        assert_eq!(written.as_deref(), Some(want), "{line}");
        assert_eq!(repoint(want, exe, "stop", start), None, "{want}: again");
        let path = tmp_config("{}");
        let hook = |line: &str| json!({"hooks": {"Stop": [{"hooks": [{"command": line}]}]}});
        std::fs::write(&path, hook(line).to_string()).unwrap();
        install_hooks(&path, exe, start).unwrap();
        assert_eq!(
            read_json(&path).unwrap()["hooks"]["Stop"],
            hook(want)["hooks"]["Stop"]
        );
        assert_eq!(install_hooks(&path, exe, start).unwrap(), 0, "{want}");
    }
    // The same line with nothing around it needs no shell on Windows.
    for line in [mac, spaced, windows] {
        let path = tmp_config("{}");
        let theirs = json!({"hooks": {"Stop": [{"hooks": [{"command": line}]}]}});
        std::fs::write(&path, theirs.to_string()).unwrap();
        install_hooks(&path, to, Start::Directly).unwrap();
        let hook = &read_json(&path).unwrap()["hooks"]["Stop"][0]["hooks"][0];
        assert_eq!(
            *hook,
            json!({"command": to, "args": ["hook", "stop"]}),
            "{line}"
        );
    }
}

/// The MCP entry's `env` (a second profile's HOME and port) and any key
/// the user added survive a moved binary.
#[test]
fn repointing_the_mcp_entry_keeps_its_env() {
    let path = tmp_config(
        r#"{"mcpServers":{"delias":{"type":"stdio","command":"/old/delias","args":["mcp"],"env":{"HOME":"/w","DELIAS_PORT":"5758"},"timeout":9}}}"#,
    );
    register_via_json(&path, "/new/delias").unwrap();
    assert_eq!(
        read_json(&path).unwrap()["mcpServers"]["delias"],
        json!({"type":"stdio","command":"/new/delias","args":["mcp"],
               "env":{"HOME":"/w","DELIAS_PORT":"5758"},"timeout":9})
    );
}

#[test]
fn the_desktop_chat_entry_keeps_its_env() {
    let path = tmp_config(
        r#"{"mcpServers":{"delias":{"command":"/old/delias","args":["mcp"],"env":{"DELIAS_PORT":"5758"}}}}"#,
    );
    assert!(register_desktop(&path, "/bin/delias", json!({}), true).unwrap());
    assert_eq!(
        read_json(&path).unwrap()["mcpServers"]["delias"],
        json!({"command":"/bin/delias","args":["mcp","--no-project"],"env":{"DELIAS_PORT":"5758"}})
    );
    assert!(!register_desktop(&path, "/bin/delias", json!({}), true).unwrap());
}

/// Registering over a table of ours written by hand: what is ours is
/// replaced whole, the user's keys and tables after it stay, and doing it
/// again changes nothing.
#[test]
fn codex_rewrites_its_own_table_and_keeps_the_users_lines() {
    const OURS: &str = "[mcp_servers.delias]\ncommand = \"/n\"\nargs = [\"mcp\"]\ndefault_tools_approval_mode = \"writes\"\nenv_vars = [\"DELIAS_MODE\",\"DELIAS_HOME\",\"DELIAS_PORT\",\"DELIAS_KEY_FILE\",\"CODEX_HOME\",\"CLAUDE_CONFIG_DIR\",\"XDG_CONFIG_HOME\"]\n";
    for (case, before, kept) in [
        // An `env` written inline in Codex's table survives a moved binary too.
        (
            "inline env",
            "[mcp_servers.delias]\ncommand = \"/old\"\nargs = [\"mcp\"]\nenv = { DELIAS_PORT = \"5758\" }\n",
            "env = { DELIAS_PORT = \"5758\" }\n",
        ),
        // An `args` array spread over lines is replaced whole, not cut after
        // its first line.
        (
            "multi-line args",
            "[mcp_servers.delias]\ncommand = \"/old\"\nargs = [\n  \"mcp\", # ours\n  \"x]\",\n]\nenv = { DELIAS_PORT = \"5758\" }\n\n[other]\na = [\n 1,\n]\n",
            "env = { DELIAS_PORT = \"5758\" }\n\n[other]\na = [\n 1,\n]\n",
        ),
        // `"command" = ...` is the same key as `command = ...`: left in, the
        // table would hold it twice and Codex would refuse the whole file.
        (
            "quoted keys",
            "[mcp_servers.delias]\n\"command\" = \"/old\"\n'args' = [\"mcp\"]\n\"env\" = { A = \"1\" }\n",
            "\"env\" = { A = \"1\" }\n",
        ),
        // A value of ours that is a multi-line string goes with every line of
        // it, brackets and quotes inside included, and the user's key after
        // it stays; a user's multi-line string is kept whole, even a line of
        // it that reads like a key of ours or a header.
        (
            "multi-line strings",
            "[mcp_servers.delias]\nargs = [\"\"\"\nmcp ] \" #\n\"\"\"\"]\nenv = { A = \"1\" }\n\
             command = \'\'\'\n/old]\n[x]\n\'\'\'\nnote = \'\'\'\ncommand = 1\n[y]\n\'\'\'\nb = 2\n",
            "env = { A = \"1\" }\nnote = \'\'\'\ncommand = 1\n[y]\n\'\'\'\nb = 2\n",
        ),
    ] {
        let path = tmp_config("").with_file_name("config.toml");
        std::fs::write(&path, before).unwrap();
        assert!(
            register_codex_mcp(&path, "/n", Some(false)).unwrap(),
            "{case}"
        );
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            format!("{OURS}{kept}"),
            "{case}"
        );
        assert!(
            !register_codex_mcp(&path, "/n", Some(false)).unwrap(),
            "{case}"
        );
    }
}

/// A later hook of ours that, repointed, is the same command under the
/// same matcher as one already kept would run twice: it goes, and its
/// group when it held nothing else. The user's hooks beside it stay.
#[test]
fn a_duplicate_hook_of_ours_is_dropped_and_no_one_elses() {
    let path = tmp_config("").with_file_name("settings.json");
    let first = "DELIAS_PORT=5758 /old/delias hook stop 2>/dev/null";
    std::fs::write(
        &path,
        json!({"hooks": {"Stop": [
            {"hooks": [{"type": "command", "command": "my-linter"},
                       {"type": "command", "command": first}]},
            {"hooks": [{"type": "command", "command": "/old/delias hook stop"}]},
            {"hooks": [{"type": "command", "command": "/new/delias hook stop"}]},
            {"hooks": [{"type": "command", "command": "/old/delias hook stop"},
                       {"type": "command", "command": "say hi"}]},
            {"matcher": "x", "hooks": [{"type": "command", "command": "/new/delias hook stop"},
                                       {"type": "command", "command": "say done"}]},
            {"hooks": []}
        ]}})
        .to_string(),
    )
    .unwrap();
    install_hooks(&path, "/new/delias", Start::Line).unwrap();
    assert_eq!(
        read_json(&path).unwrap()["hooks"]["Stop"],
        json!([
            {"hooks": [{"type": "command", "command": "my-linter"},
                       {"type": "command", "command": "DELIAS_PORT=5758 /new/delias hook stop 2>/dev/null"}]},
            {"hooks": [{"type": "command", "command": "/new/delias hook stop"}]},
            {"hooks": [{"type": "command", "command": "say hi"}]},
            {"matcher": "x", "hooks": [{"type": "command", "command": "/new/delias hook stop"},
                                       {"type": "command", "command": "say done"}]},
            {"hooks": []}
        ])
    );
    assert_eq!(install_hooks(&path, "/new/delias", Start::Line).unwrap(), 0);
}

/// Hooks that only look like a duplicate all stay: a second profile's
/// prefix, a user's script whose name holds "delias", a matcher group
/// beside an unconditional one, and a wrapper is not doubled.
#[test]
fn hooks_that_only_look_alike_all_stay() {
    let cmd = |c: &str| json!({"type": "command", "command": c});
    let cases = [
        (
            "Stop",
            json!([{"hooks": [cmd("/old/delias hook stop"),
                              cmd("HOME=/p2 DELIAS_PORT=5758 /old/delias hook stop")]}]),
            json!([{"hooks": [cmd("/new/delias hook stop"),
                              cmd("HOME=/p2 DELIAS_PORT=5758 /new/delias hook stop")]}]),
        ),
        (
            "Stop",
            json!([{"hooks": [cmd("/old/delias hook stop"),
                              cmd("~/bin/delias-notify.sh hook stop --say done")]}]),
            json!([{"hooks": [cmd("/new/delias hook stop"),
                              cmd("~/bin/delias-notify.sh hook stop --say done")]}]),
        ),
        (
            "SessionStart",
            json!([{"matcher": "compact", "hooks": [cmd("/old/delias hook session-start")]},
                   {"hooks": [cmd("/old/delias hook session-start")]}]),
            json!([{"matcher": "compact", "hooks": [cmd("/new/delias hook session-start")]},
                   {"hooks": [cmd("/new/delias hook session-start")]}]),
        ),
        (
            "Stop",
            json!([{"hooks": [cmd("bash -lc 'delias hook stop'")]}]),
            json!([{"hooks": [cmd("bash -lc 'delias hook stop'")]}]),
        ),
    ];
    for (event, before, after) in cases {
        let path = tmp_config("").with_file_name("settings.json");
        std::fs::write(&path, json!({"hooks": {event: before}}).to_string()).unwrap();
        install_hooks(&path, "/new/delias", Start::Line).unwrap();
        assert_eq!(read_json(&path).unwrap()["hooks"][event], after, "{before}");
    }
}

/// What a first install writes for a single profile, byte for byte.
#[test]
fn a_first_install_writes_exactly_this() {
    let path = tmp_config("");
    register_via_json(&path, "/bin/delias").unwrap();
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "{\n  \"mcpServers\": {\n    \"delias\": {\n      \"type\": \"stdio\",\n      \
         \"command\": \"/bin/delias\",\n      \"args\": [\n        \"mcp\"\n      ]\n    }\n  }\n}"
    );
    let settings = path.with_file_name("settings.json");
    install_hooks(&settings, "/bin/delias", Start::Line).unwrap();
    let mut want = serde_json::Map::new();
    for (event, sub) in crate::hook::EVENTS {
        want.insert(
            event.to_string(),
            json!([{ "hooks": [{ "type": "command", "command": format!("/bin/delias hook {sub}") }] }]),
        );
    }
    assert_eq!(
        std::fs::read_to_string(&settings).unwrap(),
        serde_json::to_string_pretty(&json!({ "hooks": want })).unwrap()
    );
}

#[test]
fn query_encoding_survives_paths_and_spaces() {
    assert_eq!(encode("/tmp/my project"), "%2Ftmp%2Fmy%20project");
    assert_eq!(encode("a&b=c"), "a%26b%3Dc");
    assert_eq!(encode("safe-._~"), "safe-._~");
    assert_eq!(query(&[("a", None)]), "");
    assert_eq!(
        query(&[("q", Some("two words".into())), ("limit", Some("5".into()))]),
        "?q=two%20words&limit=5"
    );
}

/// Each question takes the answers it took before the two were one: a bare
/// Enter is the default, and only the other answer spelled out changes it.
#[test]
fn a_question_s_default_holds_unless_the_other_answer_is_given() {
    for line in ["y\n", "Y\n", " yes \n"] {
        assert!(answered(line, false), "{line:?}");
    }
    for line in ["\n", "n\n", "yes please\n", "YES\n"] {
        assert!(!answered(line, false), "{line:?}");
    }
    for line in ["n\n", "N\n", "no\n"] {
        assert!(!answered(line, true), "{line:?}");
    }
    for line in ["\n", "y\n", "nope\n", "NO\n"] {
        assert!(answered(line, true), "{line:?}");
    }
}
