//! Install, setup, doctor and update: what they write, what they say, and the local
//! model they download.

use super::*;

/// The onboarding moment for the largest segment: a Claude Code subscriber
/// with no API key anywhere. It must offer a route that costs nothing.
#[test]
fn setup_offers_a_free_route_when_no_compute_is_found() {
    let d = Daemon::start();
    let (out, ok) = d.cli(&["setup"]);
    assert!(ok);

    assert!(
        out.contains("already writing memories"),
        "must lead with the memory the user already has, key or no key"
    );
    assert!(
        out.contains("no card required"),
        "the free route must be named"
    );
    assert!(out.contains("aistudio.google.com"), "and reachable");
    assert!(
        out.contains("Ollama"),
        "a local model is a first-class answer"
    );
    assert!(
        out.contains("nothing is lost"),
        "deciding later must be safe"
    );
}

/// A pasted key is matched to its provider and remembered, so the daemon picks
/// it up on the next start rather than needing the right environment.
#[test]
fn setup_saves_a_key_and_infers_its_provider() {
    let d = Daemon::start();
    let (out, ok) = d.cli(&["setup", "--key", "sk-ant-api03-testonly"]);
    assert!(ok, "got: {out}");
    assert!(
        out.contains("anthropic"),
        "provider inferred from key shape: {out}"
    );

    let saved: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(d.home.join("config.json")).unwrap())
            .unwrap();
    assert_eq!(saved["extraction"]["provider"], "anthropic");
    assert_eq!(saved["extraction"]["key"], "sk-ant-api03-testonly");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(d.home.join("config.json"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600, "the file holds an API key");
    }
}

/// A Google key is routed through the OpenAI-compatible client, not the
/// Anthropic one — the whole point of having two.
#[test]
fn a_google_key_is_routed_to_the_openai_compatible_client() {
    let d = Daemon::start();
    let (out, ok) = d.cli(&["setup", "--key", "AIzaSyTestOnlyNotReal"]);
    assert!(ok, "got: {out}");
    assert!(out.contains("gemini"), "got: {out}");

    let saved: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(d.home.join("config.json")).unwrap())
            .unwrap();
    assert_eq!(saved["extraction"]["provider"], "open_ai_compatible");
    assert!(
        saved["extraction"]["base_url"]
            .as_str()
            .unwrap()
            .contains("generativelanguage.googleapis.com"),
        "got: {saved}"
    );
}

/// A key of an unknown shape is not somebody's by default: saved as one
/// provider's, it would be sent there, and conversations with it.
#[test]
fn a_key_of_an_unknown_shape_is_not_saved() {
    let d = Daemon::start();
    d.cli(&["setup", "--key", "sk-ant-api03-testonly"]);
    let before = d.config_file();
    let out = delias(&d.home, d.port)
        .args(["setup", "--key", "xy-Test0nly-not-real"])
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success() && said.contains("not saved"),
        "{said}"
    );
    assert!(!said.contains("xy-Test0nly"), "repeats the key: {said}");
    assert_eq!(d.config_file(), before);

    // The page it points to says that these win over the model that is saved.
    let named = [
        ("DELIAS_EXTRACT_BASE_URL", "http://127.0.0.1:1/v1"),
        ("DELIAS_EXTRACT_API_KEY", "xy-Test0nly-not-real"),
        ("DELIAS_EXTRACT_MODEL", "theirs"),
    ];
    let (out, _) = d.cli_with(&named, &["setup"]);
    assert!(out.contains("custom (theirs)"), "{out}");
}

/// Most of this product's audience runs Claude Code on a subscription with no
/// API key exported. That must degrade, not break: capture keeps running, the
/// queue keeps filling, and the reason is stated plainly.
#[test]
fn without_a_key_capture_continues_and_says_why() {
    let d = Daemon::start();
    let path = d.write_transcript("sess-nokey", &["the staging database resets every night"]);
    d.post("/api/ingest", serde_json::json!({"path": path}));

    let status = d.get("/api/status");
    assert_eq!(status["extraction"]["ready"], false);
    let reason = status["extraction"]["reason"].as_str().unwrap();
    assert!(
        reason.contains("delias setup"),
        "the reason must name the command that fixes it, got: {reason}"
    );
    assert!(
        !reason.contains("ANTHROPIC"),
        "no single provider is required any more, got: {reason}"
    );

    // The work is not lost — it waits.
    assert_eq!(status["jobs"]["queued"], 1);
    assert_eq!(status["jobs"]["error"], 0, "a missing key is not a failure");

    // And the daemon is still fully usable for everything else.
    d.post(
        "/api/memories",
        serde_json::json!({"content": "manual memories still work"}),
    );
    assert_eq!(d.get("/api/status")["memories"]["total"], 1);
}

/// Installing where the server was not registered starts the count again: a
/// greeting remembered from an earlier install does not vouch for sessions
/// opened while there was no server to give them the tool.
#[test]
fn installing_the_server_again_forgets_the_old_greeting() {
    let d = Daemon::start();
    d.post("/api/mcp-ready", serde_json::json!({}));
    assert_eq!(d.get("/api/status")["mcp_seen"], true);

    let install = || {
        let out = delias(&d.home, d.port)
            .arg("install")
            // No `claude` to call: the entry is written to the file instead.
            .env("PATH", "/usr/bin:/bin")
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        out.status.success()
    };
    let first = install();
    let status = d.get("/api/status");
    // With the server registered, installing again forgets nothing.
    d.post("/api/mcp-ready", serde_json::json!({}));
    let second = install();
    let again = d.get("/api/status");
    d.post("/api/shutdown", serde_json::json!({}));
    assert!(first && second, "install failed");
    assert_eq!(status["mcp_seen"], false, "the old greeting survived");
    assert_eq!(
        again["mcp_seen"], true,
        "a second install forgot the greeting"
    );
}

/// Turning the mode on says what it does to sessions already open, and
/// turning it on again says that nothing changed.
#[test]
fn setup_says_what_turning_the_mode_on_changes() {
    let d = Daemon::start();
    let setup = |on: &str| {
        let out = delias(&d.home, d.port)
            .args(["setup", "--agent-writes", on])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    setup("false");
    let on = setup("true");
    assert!(on.contains("from here on"), "{on}");
    let again = setup("true");
    assert!(again.contains("already on"), "{again}");
    assert!(!again.contains("from here on"), "{again}");
}

/// A new version is said to be out, installed only when asked, and the
/// installer of that version is what places it; an older or equal release
/// is not offered.
#[test]
fn update_installs_a_newer_version_only_when_asked() {
    let d = Daemon::start();
    let newer = serve(r#"{"tag_name": "v999.0.0"}"#);
    let same = serve(concat!(
        r#"{"tag_name": "v"#,
        env!("CARGO_PKG_VERSION"),
        r#""}"#
    ));
    let empty = serve("exit 0");
    let broken = serve("exit 3");
    // Places a stand-in for the new version where it was told to, beside the
    // one there and renamed over, as the real installer does: the file in
    // place is the binary running this update.
    #[cfg(unix)]
    let fine = serve(concat!(
        "cat > \"$DELIAS_BIN_DIR/delias.new\" <<'X'\n",
        "#!/bin/sh\n",
        "case \"$1\" in --version) echo 'delias 999.0.0';; install) echo 'updated to 999.0.0';; esac\n",
        "X\n",
        "chmod +x \"$DELIAS_BIN_DIR/delias.new\"\n",
        "mv \"$DELIAS_BIN_DIR/delias.new\" \"$DELIAS_BIN_DIR/delias\"\n",
    ));
    #[cfg(windows)]
    let fine = {
        let new = d.home.join("new");
        write_script(
            &new,
            "case \"$1\" in --version) echo 'delias 999.0.0';; install) echo 'updated to 999.0.0';; esac\n",
        );
        let new = new.display();
        serve(Box::leak(
            format!(
                "$to = \"$env:DELIAS_BIN_DIR\\delias\"\n\
                 if (Test-Path \"$to.exe\") {{\n  Move-Item \"$to.exe\" \"$to.exe.old\"\n}}\n\
                 Copy-Item '{new}' $to\nCopy-Item '{new}.exe' \"$to.exe\"\n"
            )
            .into_boxed_str(),
        ))
    };

    let (out, ok) = update(&d, &same, &fine, &[]);
    assert!(ok && out.contains("is the latest"), "{out}");

    let (out, ok) = update(&d, &newer, &fine, &["--check"]);
    assert!(
        ok && out.contains("999.0.0 is out") && !out.contains("updated"),
        "{out}"
    );

    // Nobody to ask: nothing is installed without --yes.
    let (out, ok) = update(&d, &newer, &fine, &[]);
    assert!(
        ok && out.contains("--yes") && !out.contains("updated"),
        "{out}"
    );

    let (out, ok) = update(&d, &newer, &broken, &["--yes"]);
    assert!(
        !ok && out.contains("installer for v999.0.0 failed"),
        "{out}"
    );
    // An installer that succeeds without placing the version is no update.
    let (out, ok) = update(&d, &newer, &empty, &["--yes"]);
    assert!(!ok && out.contains("was not placed"), "{out}");

    // The version placed is the one that registers afterwards.
    let (out, ok) = update(&d, &newer, &fine, &["--yes"]);
    assert!(ok && out.contains("updated to 999.0.0"), "{out}");
}

const NO_DOWNLOADS: &str = "failed: downloads disabled (DELIAS_MODEL_URL is empty)";

/// Nothing is downloaded until someone decides; on, the daemon tries (and
/// here, offline, says why it could not); off is off.
#[test]
fn local_embeddings_wait_for_a_decision_and_follow_it() {
    let d = Daemon::start();
    assert_eq!(d.get("/api/status")["local_embeddings"], "unset");
    d.post("/api/local-embeddings", serde_json::json!({"on": true}));
    assert_eq!(d.local_embeddings_settled(), NO_DOWNLOADS);
    let off = d.post("/api/local-embeddings", serde_json::json!({"on": false}));
    assert_eq!(off["status"], "off");
    assert_eq!(d.get("/api/status")["local_embeddings"], "off");
}

/// The `curl | sh` route: no terminal, no provider that makes vectors. The
/// local model is turned on, announced with its opt-out, and announced once.
#[test]
fn install_without_a_terminal_turns_local_embeddings_on_once() {
    let d = Daemon::start();
    let first = d.install(&[]);
    let status = d.local_embeddings_settled();
    let second = d.install(&[]);
    d.post("/api/shutdown", serde_json::json!({}));
    assert_eq!(status, NO_DOWNLOADS, "install did not turn it on");
    assert!(
        first.contains("delias setup --local-embeddings false"),
        "no opt-out named: {first}"
    );
    assert!(
        !second.contains("delias setup --local-embeddings false"),
        "announced a second time: {second}"
    );
}

/// A provider with an embeddings API needs no local model: install neither
/// announces nor decides anything.
#[test]
fn install_with_an_embedding_provider_leaves_local_embeddings_alone() {
    let d = Daemon::start();
    let out = d.install(&[
        // Nothing listens there, and nothing here calls it.
        ("DELIAS_EXTRACT_BASE_URL", "http://127.0.0.1:9"),
        ("DELIAS_EMBED_MODEL", "test-embed"),
    ]);
    let status = d.get("/api/status")["local_embeddings"].clone();
    d.post("/api/shutdown", serde_json::json!({}));
    assert_eq!(status, "not_needed");
    assert!(!out.contains("--local-embeddings"), "{out}");
    let store = open_store(&d.home.join("delias.db"));
    assert_eq!(
        store.meta_get(delias::local_embed::META_KEY).unwrap(),
        None,
        "decided for the user"
    );
}

/// `setup --local-embeddings` waits for the daemon's download and fails
/// with its reason; `false` turns it off.
#[test]
fn setup_local_embeddings_reports_the_download_and_turns_it_off() {
    let d = Daemon::start();
    let out = delias(&d.home, d.port)
        .args(["setup", "--local-embeddings"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("downloads disabled"), "{err}");
    let (out, ok) = d.cli(&["setup", "--local-embeddings", "false"]);
    assert!(ok && out.contains("local embeddings off"), "{out}");
    assert_eq!(d.get("/api/status")["local_embeddings"], "off");
}

/// Switching to a provider with no embeddings asks the same question
/// install does; a provider with them needs nothing.
#[test]
fn switching_to_a_provider_without_embeddings_turns_local_embeddings_on() {
    let d = Daemon::start();
    let (with, ok) = d.cli(&["setup", "--key", "sk-test-not-a-real-key"]);
    assert!(ok, "{with}");
    let before = d.get("/api/status")["local_embeddings"].clone();
    let (without, ok) = d.cli(&["setup", "--key", "sk-ant-test-not-a-real-key"]);
    assert!(ok, "{without}");
    let after = d.local_embeddings_settled();
    d.post("/api/shutdown", serde_json::json!({}));
    assert_eq!(before, "not_needed");
    assert!(!with.contains("--local-embeddings"), "{with}");
    assert!(
        without.contains("delias setup --local-embeddings false"),
        "{without}"
    );
    assert_eq!(after, NO_DOWNLOADS);
}

/// A stand-in for the model host: the three files a download asks for, the
/// weights a two-number f32 tensor.
fn model_host() -> String {
    let mut header = br#"{"w":{"dtype":"F32","shape":[2],"data_offsets":[0,8]}}"#.to_vec();
    while !header.len().is_multiple_of(8) {
        header.push(b' ');
    }
    let mut weights = (header.len() as u64).to_le_bytes().to_vec();
    weights.extend_from_slice(&header);
    weights.extend_from_slice(&1.0f32.to_le_bytes());
    weights.extend_from_slice(&2.0f32.to_le_bytes());
    let tokenizer = br#"{"model":{"vocab":[["a",-1.0]]},"normalizer":{"normalizers":[{"type":"Precompiled","precompiled_charsmap":"AAAA"}]}}"#;
    stub(move |request| {
        let path = request.split_whitespace().nth(1).unwrap_or_default();
        let body: &[u8] = if path.ends_with("/model.safetensors") {
            &weights
        } else if path.ends_with("/tokenizer.json") {
            tokenizer
        } else {
            b"{}"
        };
        ("200 OK", body.to_vec())
    })
}

/// The f32 to f16 conversion holds the whole model in memory, so it runs in
/// the worker's process: with no worker to start it fails, which it could not
/// if the daemon did it itself; with one, the f16 file is what stays.
#[test]
fn a_fresh_download_is_halved_by_the_worker_not_the_daemon() {
    let host = model_host();
    let d = Daemon::start_with(&[
        ("DELIAS_MODEL_URL", &host),
        ("DELIAS_WORKER_EXE", "/nonexistent/delias"),
    ]);
    d.post("/api/local-embeddings", serde_json::json!({"on": true}));
    let without = d.local_embeddings_settled();
    drop(d);
    assert!(without.contains("embed-worker --halve"), "{without}");

    let d = Daemon::start_with(&[("DELIAS_MODEL_URL", &host)]);
    d.post("/api/local-embeddings", serde_json::json!({"on": true}));
    assert_eq!(d.local_embeddings_settled(), "ready");
    let dir = d.home.join("models/multilingual-e5-small");
    assert!(!dir.join("model.f32.safetensors").exists());
    let weights = std::fs::read(dir.join("model.safetensors")).unwrap();
    let len = u64::from_le_bytes(weights[..8].try_into().unwrap()) as usize;
    let header: serde_json::Value = serde_json::from_slice(&weights[8..8 + len]).unwrap();
    assert_eq!(header["w"]["dtype"], "F16");
}

/// A second daemon that finds the port taken leaves without touching the
/// network: resuming a download comes after the port, like everything else.
#[test]
fn a_daemon_that_loses_the_port_starts_no_download() {
    let d = Daemon::start();
    let home = d.home.join("second");
    std::fs::create_dir_all(&home).unwrap();
    open_store(&home.join("delias.db"))
        .meta_set(delias::local_embed::META_KEY, "on")
        .unwrap();
    let models = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let out = delias(&home, d.port)
        .args(["daemon", "run"])
        .env(
            "DELIAS_MODEL_URL",
            format!("http://{}", models.local_addr().unwrap()),
        )
        .output()
        .unwrap();
    assert!(!out.status.success(), "the second daemon took the port");
    models.set_nonblocking(true).unwrap();
    assert!(
        models.accept().is_err(),
        "the losing daemon started a download"
    );
}

/// A daemon started by a command in a terminal outlives that terminal: closing
/// the window, or Ctrl-C at the prompt that started it, signals the command's
/// process group, and the daemon must not be in it.
#[cfg(unix)]
#[test]
fn the_daemon_outlives_the_terminal_that_started_it() {
    use std::os::unix::process::CommandExt;
    let port = free_port();
    let home = scratch("delias-hup");
    let cli = delias(&home, port)
        .arg("list")
        .process_group(0)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let group = cli.id();
    let out = cli.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "list should start a daemon and succeed"
    );

    // What a terminal does to the group of the command it was running.
    Command::new("kill")
        .args(["-HUP", &format!("-{group}")])
        .status()
        .unwrap();
    std::thread::sleep(Duration::from_millis(500));

    let d = Daemon {
        child: Command::new("true").spawn().unwrap(),
        port,
        home,
        agent: ureq::Agent::new_with_defaults(),
    };
    assert!(
        d.try_get("/api/health").is_some(),
        "the daemon died with the terminal's process group"
    );
}

/// A Claude Code directory chosen with `CLAUDE_CONFIG_DIR`, holding a
/// second profile's setup: hooks prefixed with that profile's HOME and port,
/// and an MCP entry carrying them as `env`. Install and doctor read and write
/// that directory, leave the profile's prefix and env exactly as they were,
/// never ask `claude` to rewrite an entry that is already there, and write
/// nothing beside HOME.
#[test]
fn install_and_doctor_keep_a_second_profile_as_it_was() {
    let d = Daemon::start();
    let exe = delias::os::real(env!("CARGO_BIN_EXE_delias").as_ref()).unwrap();
    let exe = exe.to_string_lossy();
    let config_dir = d.home.join("work-claude");
    let bin = d.home.join("bin");
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::create_dir_all(&bin).unwrap();
    let prefix = format!("HOME=/Users/me/.work-home DELIAS_PORT={} ", d.port);
    let mut hooks = serde_json::Map::new();
    for (event, sub) in [
        ("SessionStart", "session-start"),
        ("UserPromptSubmit", "prompt"),
        ("PostToolUse", "tool-done"),
        ("PreCompact", "pre-compact"),
        ("Stop", "stop"),
        ("SessionEnd", "session-end"),
    ] {
        // Git Bash is who reads such a line on Windows.
        let command = format!("{prefix}{} hook {sub}", exe.replace('\\', "/"));
        hooks.insert(
            event.into(),
            serde_json::json!([{"hooks": [{"type": "command", "command": command}]}]),
        );
    }
    let settings = config_dir.join("settings.json");
    let settings_text = serde_json::to_string_pretty(&serde_json::json!({"hooks": hooks})).unwrap();
    std::fs::write(&settings, &settings_text).unwrap();
    // An old path, so the entry has to be repointed.
    let mcp = config_dir.join(".claude.json");
    let entry = |command: &str| {
        serde_json::json!({"type": "stdio", "command": command, "args": ["mcp"],
            "env": {"HOME": "/Users/me/.work-home", "DELIAS_PORT": d.port.to_string()}})
    };
    std::fs::write(
        &mcp,
        serde_json::json!({"mcpServers": {"delias": entry("/moved/delias")}}).to_string(),
    )
    .unwrap();
    // A `claude` that only notes it was called: `mcp remove` + `add` would
    // write the entry anew, without its env.
    let calls = d.home.join("claude-calls");
    let claude = bin.join("claude");
    write_script(
        &claude,
        &format!("#!/bin/sh\necho \"$@\" >> '{}'\n", calls.display()),
    );
    let path = std::env::split_paths(SYSTEM_PATH).chain([bin]);
    let path = std::env::join_paths(path).unwrap().into_string().unwrap();
    let dir = config_dir.to_string_lossy().into_owned();
    let extra = [("CLAUDE_CONFIG_DIR", dir.as_str()), ("PATH", path.as_str())];

    d.install(&extra);
    let after_install = (
        std::fs::read_to_string(&settings).unwrap(),
        serde_json::from_str::<serde_json::Value>(&std::fs::read_to_string(&mcp).unwrap()).unwrap(),
    );
    // Moved again before doctor runs, so doctor takes its own repair path:
    // an entry that is listed must be repointed in place, never handed to
    // `claude mcp remove` + `add`, which would drop its env.
    std::fs::write(
        &mcp,
        serde_json::json!({"mcpServers": {"delias": entry("/moved/delias")}}).to_string(),
    )
    .unwrap();
    let doctor = delias(&d.home, d.port)
        .arg("doctor")
        .envs(extra)
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    let doctor_out = String::from_utf8_lossy(&doctor.stdout).into_owned();
    let after_doctor = std::fs::read_to_string(&settings).unwrap();
    let mcp_after = std::fs::read_to_string(&mcp).unwrap();
    d.post("/api/shutdown", serde_json::json!({}));

    assert_eq!(after_install.0, settings_text, "install changed the hooks");
    assert_eq!(after_install.1["mcpServers"]["delias"], entry(&exe));
    assert_eq!(after_doctor, settings_text, "doctor changed the hooks");
    assert!(
        doctor_out.contains("hooks          registered"),
        "{doctor_out}"
    );
    assert!(
        doctor_out.contains("mcp server     was missing or stale — re-registered"),
        "{doctor_out}"
    );
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&mcp_after).unwrap()["mcpServers"]["delias"],
        entry(&exe)
    );
    assert!(
        !d.home.join(".claude.json").exists(),
        "wrote Claude Code's config beside HOME although CLAUDE_CONFIG_DIR is set"
    );
    assert!(
        !d.home.join(".claude/settings.json").exists(),
        "wrote hooks into HOME/.claude although CLAUDE_CONFIG_DIR is set"
    );
    assert!(
        !calls.exists(),
        "asked claude to rewrite an existing entry: {:?}",
        std::fs::read_to_string(&calls)
    );
}

/// `install` writes the commands Claude Code shows as `/delias:work`,
/// `/delias:personal`, `/delias:off`, `/delias:rules` and the rest, and nothing
/// else among the user's commands; `doctor` writes back one that was deleted. Both keep the names
/// the user hands Codex's server in `env_vars`, beside Delias's own.
#[test]
fn install_writes_the_mode_commands_and_doctor_repairs_them() {
    let d = Daemon::start();
    let commands = d.home.join(".claude/commands");
    std::fs::create_dir_all(commands.join("delias")).unwrap();
    std::fs::write(commands.join("mine.md"), "my own").unwrap();
    std::fs::write(commands.join("delias/notes.md"), "also mine").unwrap();
    // Codex's table, with names of the user's own handed to the server.
    let codex = d.home.join(".codex/config.toml");
    std::fs::create_dir_all(codex.parent().unwrap()).unwrap();
    std::fs::write(
        &codex,
        "[mcp_servers.delias]\ncommand = \"/old/delias\"\nenv_vars = [\"DELIAS_HOME\", \"HTTPS_PROXY\"]\n",
    )
    .unwrap();
    let theirs = r#"env_vars = ["DELIAS_HOME","HTTPS_PROXY","DELIAS_MODE","DELIAS_PORT","DELIAS_KEY_FILE","CODEX_HOME","CLAUDE_CONFIG_DIR","XDG_CONFIG_HOME"]"#;
    let out = d.install(&[]);
    assert!(
        out.contains(
            "· wrote /delias:work, :personal, :off, :rules, :pin, :forget, :pause, :resume, \
             :doctor (new sessions)"
        ),
        "{out}"
    );
    let toml = std::fs::read_to_string(&codex).unwrap();
    assert!(toml.contains(theirs), "{toml}");
    for mode in ["work", "personal", "off"] {
        let body = std::fs::read_to_string(commands.join(format!("delias/{mode}.md"))).unwrap();
        assert!(body.starts_with("---\ndescription: "), "{body}");
        assert!(
            body.contains(&format!("`session_mode` tool with mode {mode}")),
            "{body}"
        );
    }
    // The rest, for when the hook cannot settle them, run the CLI.
    for (name, run) in [
        ("rules", "`delias rules`"),
        ("pin", "`delias rules --pin $ARGUMENTS`"),
        ("forget", "`delias rules forget $ARGUMENTS`"),
        ("pause", "`delias pause`"),
        ("resume", "`delias resume`"),
        ("doctor", "`delias doctor --report`"),
    ] {
        let body = std::fs::read_to_string(commands.join(format!("delias/{name}.md"))).unwrap();
        assert!(body.starts_with("---\ndescription: "), "{body}");
        assert!(body.contains(run), "{body}");
    }
    assert_eq!(
        std::fs::read_to_string(commands.join("mine.md")).unwrap(),
        "my own"
    );
    assert_eq!(
        std::fs::read_to_string(commands.join("delias/notes.md")).unwrap(),
        "also mine"
    );
    // The status line indicator, asking this daemon and no other.
    let module = d
        .home
        .join(".claude/skills/delias-indicator/hooks/register.tsx");
    let source = std::fs::read_to_string(&module).unwrap();
    assert!(
        source.contains(&format!("const BASE = 'http://127.0.0.1:{}'", d.port)),
        "{source}"
    );
    assert!(
        d.home
            .join(".claude/skills/delias-indicator/.claude-plugin/plugin.json")
            .exists()
    );
    std::fs::remove_file(commands.join("delias/off.md")).unwrap();
    std::fs::write(&module, "stale").unwrap();
    let (out, _) = d.cli(&["doctor"]);
    assert!(
        out.contains("commands       /delias:off needed repair"),
        "names the one rewritten: {out}"
    );
    assert!(out.contains("indicator      was missing or stale"), "{out}");
    assert!(commands.join("delias/off.md").exists());
    assert_eq!(std::fs::read_to_string(&module).unwrap(), source);
    assert_eq!(std::fs::read_to_string(&codex).unwrap(), toml);
    let (out, _) = d.cli(&["doctor"]);
    assert!(out.contains("indicator      in Claude Code"), "{out}");

    // Taken out by the user: gone, and install and doctor leave it out.
    let (out, ok) = d.cli(&["setup", "--claude-indicator", "false"]);
    assert!(ok, "{out}");
    let indicator = d.home.join(".claude/skills/delias-indicator");
    assert!(!indicator.exists());
    let (out, _) = d.cli(&["doctor"]);
    assert!(out.contains("indicator      off, as you chose"), "{out}");
    d.install(&[]);
    assert!(!indicator.exists());
    let (out, ok) = d.cli(&["setup", "--claude-indicator"]);
    assert!(ok, "{out}");
    assert_eq!(std::fs::read_to_string(&module).unwrap(), source);
}

/// What the installer and the plugin's bootstrap run against here: a `curl`
/// that serves this repository's install.sh and a release with one program in
/// it, a script standing for `delias` that writes down what it was asked. No
/// network, and nothing that could reach an install of the developer's own.
#[cfg(unix)]
fn offline_release(home: &std::path::Path) -> std::path::PathBuf {
    let (stubs, pack) = (home.join("stubs"), home.join("pack"));
    let program = |path: &std::path::Path, text: String| {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        write_script(path, &text);
    };
    program(
        &pack.join("delias"),
        format!(
            "#!/bin/sh\necho \"$*\" >> '{}'\n[ \"$1\" != --version ] || echo delias 0.9.0\n",
            home.join("asked").display()
        ),
    );
    let installer = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("install.sh");
    program(
        &stubs.join("curl"),
        format!(
            "#!/bin/sh\nfor a; do case $a in\n\
             */install.sh) from='{}' ;;\n\
             */releases/*download/*delias-*.tar.gz) from='{}' ;;\n\
             http*) exit 22 ;;\nesac; to=$a; done\ncp \"$from\" \"$to\"\n",
            installer.display(),
            stubs.join("delias.tar.gz").display()
        ),
    );
    // Where the download is unpacked, for a test to see it gone.
    let unpacked = home.join("unpacked");
    program(
        &stubs.join("mktemp"),
        format!(
            "#!/bin/sh\nexec /usr/bin/mktemp \"$@\" '{}/XXXXXX'\n",
            unpacked.display()
        ),
    );
    std::fs::create_dir(&unpacked).unwrap();
    let packed = Command::new("tar")
        .arg("-czf")
        .arg(stubs.join("delias.tar.gz"))
        .arg("-C")
        .arg(&pack)
        .arg("delias")
        .status()
        .unwrap();
    assert!(packed.success());
    stubs
}

#[cfg(unix)]
fn shell(script: &str, home: &std::path::Path, stubs: &std::path::Path) -> Command {
    let mut c = Command::new("/bin/sh");
    c.arg(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(script))
        .env_clear()
        .env("PATH", format!("{}:/usr/bin:/bin", stubs.display()))
        // For a real `delias` in /usr/bin, should a script ever run that one.
        .env("DELIAS_PORT", free_port().to_string())
        .env("DELIAS_KEY_FILE", key_file())
        // Nor the one that Homebrew may have placed here.
        .env("HOMEBREW_PREFIX", home.join("brew-of-none"))
        .env("HOME", home);
    c
}

/// `curl … | sh` with no settings at all fetches the latest release, places
/// its binary in `~/.local/bin` and runs its `install`; told to, it places
/// the binary where it is asked to and runs nothing. Neither leaves the
/// download behind. A folder that is not on `PATH` comes with the line that puts
/// it there, for the shell the user has.
#[cfg(unix)]
#[test]
fn the_installer_places_the_binary_and_runs_its_install() {
    let home = scratch("delias-installer");
    let stubs = offline_release(&home);
    let asked = || std::fs::read_to_string(home.join("asked")).unwrap_or_default();
    let run = |c: &mut Command| {
        let out = c.stdin(std::process::Stdio::null()).output().unwrap();
        let said = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(out.status.success(), "{said}");
    };
    run(&mut shell("install.sh", &home, &stubs));
    assert!(home.join(".local/bin/delias").is_file());
    assert_eq!(asked(), "--version\ninstall\n");
    let left = || std::fs::read_dir(home.join("unpacked")).unwrap().count();
    assert_eq!(left(), 0, "the download is left behind");

    std::fs::remove_file(home.join("asked")).unwrap();
    let elsewhere = home.join("not/there/yet");
    run(shell("install.sh", &home, &stubs)
        .env("DELIAS_BIN_DIR", &elsewhere)
        .env("DELIAS_SKIP_INSTALL", "1"));
    assert!(elsewhere.join("delias").is_file());
    assert_eq!(asked(), "--version\n");
    assert_eq!(left(), 0);

    let bash = if cfg!(target_os = "macos") {
        ">> ~/.bash_profile\n"
    } else {
        ">> ~/.bashrc\n"
    };
    for (user_shell, line) in [
        ("/bin/zsh", ">> ~/.zshrc\n"),
        ("/bin/bash", bash),
        ("/usr/bin/fish", "    fish_add_path "),
        ("/bin/sh", ">> ~/.profile\n"),
    ] {
        let out = shell("install.sh", &home, &stubs)
            .env("SHELL", user_shell)
            .env("DELIAS_SKIP_INSTALL", "1")
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stdout).into_owned();
        assert!(said.contains(line), "{user_shell}: {said}");
    }

    // A Mac's bash reads one of three files: the user's own is never hidden.
    #[cfg(target_os = "macos")]
    for own in [".profile", ".bash_login", ".bash_profile"] {
        std::fs::write(home.join(own), "").unwrap();
        let out = shell("install.sh", &home, &stubs)
            .env("SHELL", "/bin/bash")
            .env("DELIAS_SKIP_INSTALL", "1")
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stdout).into_owned();
        assert!(said.contains(&format!(">> ~/{own}\n")), "{own}: {said}");
    }
}

/// The installer for Windows places the program, also over one that runs, and
/// leaves it there when what it has fetched is not what was published. PATH,
/// which is this machine's own, stays: the folder is one the user chose.
#[cfg(windows)]
#[test]
fn the_installer_for_windows_replaces_a_program_that_runs() {
    let home = scratch("delias-installer");
    let run = |command: &mut Command| {
        let out = command.stdin(std::process::Stdio::null()).output().unwrap();
        let said = [out.stdout, out.stderr].concat();
        (
            String::from_utf8_lossy(&said).into_owned(),
            out.status.success(),
        )
    };
    let built = std::path::Path::new(env!("CARGO_BIN_EXE_delias"));
    let pack = home.join("pack.tar.gz");
    let mut tar = Command::new(r"C:\Windows\System32\tar.exe");
    tar.arg("-czf").arg(&pack).arg("-C");
    let (said, ok) = run(tar.arg(built.parent().unwrap()).arg("delias.exe"));
    assert!(ok, "{said}");
    let mut hash = Command::new("certutil");
    let (said, _) = run(hash.arg("-hashfile").arg(&pack).arg("SHA256"));
    let sum = said.lines().nth(1).unwrap().to_owned();
    let pack = std::fs::read(pack).unwrap();
    let install = |sum: String| {
        let pack = pack.clone();
        let release = stub(move |request| match request.contains(".sha256 ") {
            true => ("200 OK", format!("{sum}  delias.tar.gz\n").into()),
            false => ("200 OK", pack.clone()),
        });
        let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("install.ps1");
        run(Command::new("powershell")
            .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
            .arg(script)
            .env_remove("HTTPS_PROXY")
            .env("DELIAS_BASE_URL", release)
            .env("DELIAS_BIN_DIR", home.join("bin"))
            .env("DELIAS_SKIP_INSTALL", "1"))
    };
    let (said, ok) = install(sum.clone());
    let version = concat!("installed delias ", env!("CARGO_PKG_VERSION"));
    assert!(ok && said.contains(version), "{said}");
    let exe = home.join("bin").join("delias.exe");
    let mut runs = delias_at(&exe, &home, free_port())
        .args(["daemon", "run"])
        .spawn()
        .unwrap();
    let placed = || std::fs::metadata(&exe).unwrap().created().unwrap();
    let first = placed();
    let (said, ok) = install("0".repeat(64));
    assert!(!ok && said.contains("checksum mismatch"), "{said}");
    assert_eq!(placed(), first);
    let (said, ok) = install(sum);
    assert!(ok, "{said}");
    assert_ne!(placed(), first);
    runs.kill().unwrap();
    runs.wait().unwrap();
}

/// Wherever the plugin can put the binary, the first session installs it and
/// the second fetches nothing; with no place at all the session still starts.
#[cfg(unix)]
#[test]
fn the_plugin_installs_where_the_users_folder_cannot_take_the_binary() {
    use std::os::unix::fs::PermissionsExt;
    for case in ["read-only", "a file", "no HOME", "asked for", "nowhere"] {
        let home = scratch("delias-bootstrap-place");
        let stubs = offline_release(&home);
        let (data, asked_for) = (home.join("plugin/data"), home.join("chosen"));
        let bin = home.join(".local/bin");
        match case {
            "read-only" => {
                std::fs::create_dir_all(&bin).unwrap();
                std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o555)).unwrap();
            }
            "a file" => std::fs::write(home.join(".local"), "").unwrap(),
            _ => {}
        }
        let place = if case == "asked for" {
            asked_for.clone()
        } else {
            data.join("bin")
        };
        for _ in 0..2 {
            let mut c = shell("plugins/delias/bootstrap.sh", &home, &stubs);
            if case != "nowhere" {
                c.env("CLAUDE_PLUGIN_DATA", &data);
            }
            if case == "no HOME" || case == "nowhere" {
                c.env_remove("HOME");
            }
            if case == "asked for" {
                c.env("DELIAS_BIN_DIR", &asked_for);
            }
            let out = c.stdin(std::process::Stdio::null()).output().unwrap();
            let said = String::from_utf8_lossy(&out.stderr).into_owned();
            assert!(out.status.success(), "{case}: {said}");
            let asked = std::fs::read_to_string(home.join("asked")).unwrap_or_default();
            let installs = asked.lines().filter(|l| *l == "install").count();
            assert_eq!(installs, usize::from(case != "nowhere"), "{case}: {said}");
            assert_eq!(place.join("delias").is_file(), case != "nowhere", "{case}");
        }
        if case == "read-only" {
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
}

/// The plugin's first session fetches the binary into `~/.local/bin`, where a
/// terminal finds it and uninstalling the plugin leaves it, and registers it;
/// the next session runs nothing.
#[cfg(unix)]
#[test]
fn the_plugins_first_session_installs_and_the_next_does_nothing() {
    let home = scratch("delias-bootstrap");
    let stubs = offline_release(&home);
    let data = home.join("plugin/data");
    let session = || {
        let out = shell("plugins/delias/bootstrap.sh", &home, &stubs)
            .env("CLAUDE_PLUGIN_DATA", &data)
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        assert!(out.status.success());
        // A hook's stdout is read by the model.
        assert_eq!(String::from_utf8_lossy(&out.stdout), "");
        String::from_utf8_lossy(&out.stderr).into_owned()
    };
    let said = session();
    let asked = || std::fs::read_to_string(home.join("asked")).unwrap_or_default();
    assert_eq!(asked(), "--version\n--version\ninstall\n", "{said}");
    assert!(home.join(".local/bin/delias").is_file());
    assert!(!data.join("bin").exists());
    let left = std::fs::read_dir(home.join("unpacked")).unwrap().count();
    assert_eq!(left, 0, "the download is left behind");
    assert_eq!(session(), "");
    assert_eq!(asked(), "--version\n--version\ninstall\n");

    // Of that one and Homebrew's own, which is not on PATH here, the newer is
    // installed, and Homebrew's when they are the same.
    let brew = home.join("brew");
    let kept = brew.join("opt/delias/bin/delias");
    std::fs::create_dir_all(kept.parent().unwrap()).unwrap();
    for (version, installed) in [
        ("0.8.1", "install"),
        ("0.9.0", "brew install"),
        ("0.10.0", "brew install"),
    ] {
        let script = format!(
            "#!/bin/sh\n[ \"$1\" = --version ] && echo delias {version} && exit\n\
             echo brew \"$*\" >> \"$HOME/asked\"\n"
        );
        write_script(&kept, &script);
        let out = shell("plugins/delias/bootstrap.sh", &home, &stubs)
            .env("CLAUDE_PLUGIN_DATA", home.join("plugin").join(version))
            .env("HOMEBREW_PREFIX", &brew)
            .output()
            .unwrap();
        assert!(out.status.success());
        assert_eq!(asked().lines().last(), Some(installed), "{version}");
    }

    // With `delias` already there and nowhere to note it, the session still
    // starts.
    copy_program(&home.join(".local/bin/delias"), &stubs.join("delias"));
    let out = shell("plugins/delias/bootstrap.sh", &home, &stubs)
        .env("CLAUDE_PLUGIN_DATA", home.join("asked/not-a-folder"))
        .output()
        .unwrap();
    assert!(out.status.success());
}

/// A copy of the binary where Homebrew keeps it, behind the link it keeps.
#[cfg(unix)]
pub(super) fn in_homebrew(d: &Daemon) -> std::path::PathBuf {
    let cellar = d.home.join("brew/Cellar/delias/0.0.1/bin");
    std::fs::create_dir_all(&cellar).unwrap();
    copy_program(
        env!("CARGO_BIN_EXE_delias").as_ref(),
        &cellar.join("delias"),
    );
    run_once(&cellar.join("delias"));
    let opt = d.home.join("brew/opt");
    std::fs::create_dir_all(&opt).unwrap();
    link("../Cellar/delias/0.0.1", opt.join("delias")).unwrap();
    d.home.canonicalize().unwrap().join("brew")
}

/// Homebrew deletes the folder of a version it replaced, so nothing may name it.
#[cfg(unix)]
#[test]
fn a_homebrew_install_is_named_by_the_link_that_stays() {
    let d = Daemon::start();
    let brew = in_homebrew(&d);
    std::fs::create_dir_all(d.home.join(".claude")).unwrap();
    for exe in ["opt/delias/bin/delias", "Cellar/delias/0.0.1/bin/delias"] {
        let out = delias_at(&brew.join(exe), &d.home, d.port)
            .arg("install")
            .env("PATH", "/usr/bin:/bin")
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let hooks = std::fs::read_to_string(d.home.join(".claude/settings.json")).unwrap();
        let link = brew.join("opt/delias/bin/delias");
        assert!(hooks.contains(link.to_str().unwrap()), "{exe}: {hooks}");
        assert!(!hooks.contains("Cellar"), "{exe}: {hooks}");
    }
}

/// The Cellar need not be beside the link: an older Homebrew has it in its own
/// folder, and a user may have moved it. Where no link is found the file is
/// named as it is.
#[cfg(unix)]
#[test]
fn a_homebrew_with_its_cellar_elsewhere_is_named_by_a_path_that_exists() {
    for (cellar, prefix) in [
        ("brew/Homebrew", Some("brew")),
        ("disk", Some("brew")),
        ("disk", None),
    ] {
        let d = Daemon::start();
        let home = d.home.canonicalize().unwrap();
        std::fs::create_dir_all(home.join(".claude")).unwrap();
        let keg = home.join(cellar).join("Cellar/delias/0.0.1");
        std::fs::create_dir_all(keg.join("bin")).unwrap();
        copy_program(
            env!("CARGO_BIN_EXE_delias").as_ref(),
            &keg.join("bin/delias"),
        );
        run_once(&keg.join("bin/delias"));
        if let Some(prefix) = prefix {
            std::fs::create_dir_all(home.join(prefix).join("opt")).unwrap();
            link(&keg, home.join(prefix).join("opt/delias")).unwrap();
        }
        let out = delias_at(&keg.join("bin/delias"), &d.home, d.port)
            .arg("install")
            .env("PATH", "/usr/bin:/bin")
            .env("HOMEBREW_PREFIX", home.join("brew"))
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        assert!(out.status.success(), "{cellar}: {out:?}");
        let hooks = std::fs::read_to_string(home.join(".claude/settings.json")).unwrap();
        let named = match prefix {
            Some(prefix) => home.join(prefix).join("opt/delias/bin/delias"),
            None => keg.join("bin/delias"),
        };
        assert!(hooks.contains(named.to_str().unwrap()), "{cellar}: {hooks}");
    }
}

/// Homebrew's file is replaced by Homebrew, never by the installer.
#[cfg(unix)]
#[test]
fn update_asks_homebrew_for_what_homebrew_placed() {
    let d = Daemon::start();
    let brew = in_homebrew(&d);
    let newer = serve(r#"{"tag_name": "v999.0.0"}"#);
    let never = serve("echo installer >&2; exit 3");
    let command = brew.join("bin/brew");
    std::fs::create_dir_all(command.parent().unwrap()).unwrap();
    let run = |script: &str| {
        write_script(&command, script);
        let exe = brew.join("opt/delias/bin/delias");
        let out = delias_at(&exe, &d.home, d.port)
            .args(["update", "--yes"])
            .env("DELIAS_UPDATE_URL", &newer)
            .env("DELIAS_INSTALLER_URL", &never)
            .output()
            .unwrap();
        let said = [out.stdout, out.stderr].concat();
        (
            String::from_utf8_lossy(&said).into_owned(),
            out.status.success(),
        )
    };
    let (out, ok) = run("#!/bin/sh\nexit 1\n");
    assert!(!ok && out.contains("`brew upgrade"), "{out}");
    // Homebrew does not have the version yet.
    let (out, ok) = run("#!/bin/sh\nexit 0\n");
    assert!(!ok && out.contains("was not placed"), "{out}");
    let (out, ok) = run(concat!(
        // The update fails, as it does for a tap that is gone.
        "#!/bin/sh\n[ \"$*\" = 'upgrade delias-labs/tap/delias' ] || exit 1\n",
        "cd \"$(dirname \"$0\")/..\" && mkdir -p Cellar/delias/999.0.0/bin\n",
        "cat > Cellar/delias/999.0.0/bin/delias <<'X'\n#!/bin/sh\n",
        "case \"$1\" in --version) echo 'delias 999.0.0';; install) echo \"updated $2\";; esac\nX\n",
        "chmod +x Cellar/delias/999.0.0/bin/delias\n",
        "rm -r opt/delias Cellar/delias/0.0.1 && ln -s ../Cellar/delias/999.0.0 opt/delias\n",
    ));
    assert!(ok && out.contains("updated --after-update"), "{out}");
}

/// The process of a daemon on `port`, as far as another can see: how it was
/// run and with what environment. It is this test binary, in `a_stand_in`,
/// which answers as `version` does, or not at all when that is "silent".
fn stand_in_process(
    port: u16,
    home: &std::path::Path,
    key: &std::path::Path,
    version: &str,
) -> Child {
    delias_at(&std::env::current_exe().unwrap(), home, port)
        .args([
            "--exact",
            "setup::a_stand_in",
            "--skip",
            "delias daemon run",
        ])
        .env("DELIAS_STAND_IN", version)
        .env("DELIAS_KEY_FILE", key)
        .env("DELIAS_EXTRACT_BASE_URL", "http://127.0.0.1:9/v1")
        .env("DELIAS_EXTRACT_MODEL", "of-the-last-daemon")
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap()
}

#[test]
fn a_stand_in() {
    let Ok(version) = std::env::var("DELIAS_STAND_IN") else {
        return;
    };
    if version != "silent" {
        std::thread::spawn(move || answer_as(&version));
    }
    std::thread::sleep(Duration::from_secs(60));
}

/// Says which version it is, and leaves when it is asked to.
fn answer_as(version: &str) {
    use std::io::{Read, Write};
    let port: u16 = std::env::var("DELIAS_PORT").unwrap().parse().unwrap();
    let listener = std::net::TcpListener::bind(("127.0.0.1", port)).unwrap();
    let body = serde_json::json!({ "ok": true, "version": version }).to_string();
    let head = "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\nconnection: close";
    let answer = format!("{head}\r\ncontent-length: {}\r\n\r\n{body}", body.len());
    for peer in listener.incoming() {
        let mut peer = peer.unwrap();
        let mut asked = [0; 4096];
        // Whoever only looks whether the port is taken asks nothing, and is
        // gone before the answer. Its end may stay open for a while, in a
        // program started at that moment.
        peer.set_read_timeout(Some(Duration::from_secs(1))).ok();
        let n = peer.read(&mut asked).unwrap_or(0);
        peer.write_all(answer.as_bytes()).ok();
        if asked[..n].starts_with(b"POST /api/shutdown") {
            let home = PathBuf::from(std::env::var_os("DELIAS_HOME").unwrap());
            std::fs::remove_file(home.join("deliasd.pid")).unwrap();
            std::process::exit(0);
        }
    }
}

/// A daemon of another version, as far as a command can tell. In a process of
/// its own: one that this test binary starts meanwhile would get a copy of the
/// socket and keep the port from the next daemon.
fn stand_in(home: &std::path::Path, version: &str) -> (u16, Child) {
    stand_in_with(home, version, &key_file())
}

fn stand_in_with(home: &std::path::Path, version: &str, key: &std::path::Path) -> (u16, Child) {
    let port = free_port();
    // Its environment names this home, as a daemon's own does.
    let process = stand_in_process(port, home, key, version);
    std::fs::write(home.join("deliasd.pid"), process.id().to_string()).unwrap();
    let until = Instant::now() + Duration::from_secs(20);
    while std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
        assert!(Instant::now() < until, "no stand-in");
        std::thread::sleep(Duration::from_millis(5));
    }
    (port, process)
}

/// Whether a stand-in was asked to leave, within the time a command takes.
fn was_stopped(mut stand_in: Child) -> bool {
    let until = Instant::now() + Duration::from_secs(5);
    while Instant::now() < until {
        if let Some(left) = stand_in.try_wait().unwrap() {
            assert!(left.success(), "the stand-in failed: {left}");
            return true;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    stand_in.kill().unwrap();
    stand_in.wait().unwrap();
    false
}

fn stop(home: &std::path::Path, port: u16) {
    let out = delias(home, port).args(["daemon", "stop"]).output();
    assert!(out.unwrap().status.success());
    let until = Instant::now() + Duration::from_secs(10);
    while home.join("deliasd.pid").exists() {
        assert!(Instant::now() < until, "it did not stop");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// After an upgrade by a package manager the old version still runs. The next
/// command replaces it, and so does an agent that has finished its answer; one
/// that starts a session does not wait for that. The new daemon keeps the
/// model the old one had from its environment, whatever key the terminal of
/// whoever replaces it holds. Nobody touches a newer one.
#[test]
fn an_older_daemon_is_replaced_by_whoever_finds_it() {
    let commands = [
        "rules",
        "daemon start",
        "daemon run",
        "doctor",
        "hook stop",
        "mcp",
    ];
    std::thread::scope(|all| {
        for command in commands {
            all.spawn(move || {
                let home = scratch("delias-older");
                for (version, older) in [("0.0.1", true), ("999.0.0", false)] {
                    let replaced = older && command != "mcp";
                    let (port, last) = stand_in(&home, version);
                    let was = std::fs::read_to_string(home.join("deliasd.pid")).unwrap();
                    let mut ran = delias(&home, port)
                        .args(command.split(' '))
                        .env("OPENAI_API_KEY", "sk-of-the-agent-s-terminal")
                        .stdin(std::process::Stdio::piped())
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null())
                        .spawn()
                        .unwrap();
                    let input = serde_json::json!({"transcript_path": "/none", "session_id": "s"});
                    let mut to = ran.stdin.take().unwrap();
                    std::io::Write::write_all(&mut to, input.to_string().as_bytes()).ok();
                    drop(to);
                    assert_eq!(was_stopped(last), replaced, "{command} {version}");
                    if !replaced {
                        ran.wait().unwrap();
                        let pid = std::fs::read_to_string(home.join("deliasd.pid"));
                        assert_eq!(pid.unwrap(), was, "{command} {version}");
                        continue;
                    }
                    let until = Instant::now() + Duration::from_secs(20);
                    let status = loop {
                        let out = delias(&home, port).arg("status").output().unwrap();
                        let out = String::from_utf8(out.stdout).unwrap();
                        if !out.contains("not running") {
                            break out;
                        }
                        assert!(Instant::now() < until, "{command}: no next daemon: {out}");
                        std::thread::sleep(Duration::from_millis(50));
                    };
                    // One started by hand has the environment it was given.
                    if command != "daemon run" {
                        assert!(status.contains("of-the-last-daemon"), "{command}: {status}");
                    }
                    stop(&home, port);
                    ran.wait().unwrap();
                }
            });
        }
    });
}

/// An agent on Windows may end all that its MCP server started, the daemon
/// too. The hook at the end of its answer puts one there that goes on, once.
#[test]
fn a_daemon_that_may_end_with_its_agent_is_replaced() {
    let home = scratch("delias-tied");
    let port = free_port();
    let mut first = delias(&home, port);
    match cfg!(windows) {
        true => first.arg("mcp").stdin(std::process::Stdio::piped()),
        false => first
            .args(["daemon", "run"])
            .env("DELIAS_ENDS_WITH_AGENT", "1"),
    };
    let mut first = first.spawn().unwrap();
    let wait = |ends_with_agent: bool| {
        let until = Instant::now() + Duration::from_secs(30);
        let says = || {
            let url = format!("http://127.0.0.1:{port}/api/health");
            let mut health = ureq::get(url).call().ok()?;
            let health: serde_json::Value = health.body_mut().read_json().ok()?;
            health["ends_with_agent"].as_bool()
        };
        while says() != Some(ends_with_agent) {
            assert!(Instant::now() < until, "not {ends_with_agent}");
            std::thread::sleep(Duration::from_millis(100));
        }
        std::fs::read_to_string(home.join("deliasd.pid")).unwrap()
    };
    let hook = || {
        let mut stop = delias(&home, port)
            .args(["hook", "stop"])
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let input = serde_json::json!({"transcript_path": "/none", "session_id": "s"});
        serde_json::to_writer(stop.stdin.take().unwrap(), &input).unwrap();
        stop.wait().unwrap();
    };
    let tied = wait(true);
    // Nothing is wrong with it, and another such one is no better.
    let mut doctor = delias(&home, port);
    let doctor = doctor.env("PATH", SYSTEM_PATH).arg("doctor").output();
    let doctor = String::from_utf8(doctor.unwrap().stdout).unwrap();
    assert!(doctor.contains("daemon         running on"), "{doctor}");
    let mut second = delias(&home, port)
        .args(["daemon", "run"])
        .env("DELIAS_ENDS_WITH_AGENT", "1")
        .spawn()
        .unwrap();
    let until = Instant::now() + Duration::from_secs(30);
    while second.try_wait().unwrap().is_none() {
        assert!(Instant::now() < until, "it took the place");
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(wait(true), tied);
    hook();
    let next = wait(false);
    assert_ne!(next, tied);
    hook();
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(wait(false), next, "it was replaced again");
    first.kill().ok();
    first.wait().unwrap();
    assert_eq!(wait(false), next, "it ended with the first");
    // What such a daemon starts, as an update does, is another such one.
    for command in ["stop", "start"] {
        let mut daemon = delias(&home, port);
        daemon.env("DELIAS_ENDS_WITH_AGENT", "1");
        assert!(daemon.args(["daemon", command]).status().unwrap().success());
    }
    wait(true);
}

/// Where the store cannot be opened, the daemon that has it open goes on, and
/// commands use it at once: a new one could not take its place.
#[test]
fn an_older_daemon_goes_on_where_the_new_one_cannot_open_the_store() {
    std::thread::scope(|all| {
        for key in ["unreadable", "missing", "another"] {
            all.spawn(move || {
                let home = scratch("delias-locked");
                std::fs::write(home.join("delias.db"), [7; 8192]).unwrap();
                let file = home.join("the-key");
                match key {
                    // It fails to read, as a locked Keychain does.
                    "unreadable" => std::fs::create_dir_all(&file).unwrap(),
                    "another" => std::fs::write(&file, "ab".repeat(32)).unwrap(),
                    _ => {}
                }
                let (port, last) = stand_in_with(&home, "0.0.1", &file);
                let run = |args: &[&str]| {
                    let mut command = delias(&home, port);
                    command.env("DELIAS_KEY_FILE", &file).args(args);
                    command.output().unwrap()
                };
                run(&["--version"]);
                let began = Instant::now();
                assert!(!run(&["daemon", "run"]).status.success(), "{key}");
                let start = run(&["daemon", "start"]);
                let said = String::from_utf8_lossy(&start.stderr).into_owned();
                assert!(start.status.success(), "{key}: {said}");
                assert!(said.contains("the one that runs goes on"), "{key}: {said}");
                assert!(start.stdout.is_empty(), "{key}: it says that it started");
                assert!(began.elapsed() < Duration::from_secs(4), "{key}: it hung");
                assert!(!was_stopped(last), "{key}: it was stopped");
            });
        }
    });
}

/// A crash or a reboot leaves the pid file. It does not make another home's
/// daemon on the port one's own, and a start that fails says so at once.
#[test]
fn a_pid_file_left_behind_is_not_a_daemon() {
    let home = scratch("delias-left");
    let (port, last) = stand_in(&home, "0.0.1");
    let pid = home.join("deliasd.pid");
    let theirs = std::fs::read_to_string(&pid).unwrap();
    std::fs::write(&pid, "1").unwrap();
    delias(&home, port).arg("rules").output().unwrap();
    std::fs::write(&pid, theirs).unwrap();
    assert!(!was_stopped(last), "it stopped another home's daemon");

    std::fs::write(&pid, "1").unwrap();
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = taken.local_addr().unwrap().port();
    std::thread::spawn(move || while taken.accept().is_ok() {});
    let began = Instant::now();
    let out = delias(&home, port).arg("rules").output().unwrap();
    assert!(!out.status.success());
    assert!(began.elapsed() < Duration::from_secs(20), "it hung");
}

/// A daemon closes its port before it has finished: one that is started in
/// between, by whoever finds the port silent, waits for it.
#[test]
fn the_next_daemon_starts_once_the_last_one_is_gone() {
    let home = scratch("delias-leaving");
    let pid = home.join("deliasd.pid");
    let port = free_port();
    let mut last = stand_in_process(port, &home, &key_file(), "silent");
    let was = last.id().to_string();
    std::fs::write(&pid, &was).unwrap();
    let mut next = delias(&home, port)
        .args(["daemon", "run"])
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_secs(1));
    assert!(!home.join("delias.db").exists(), "it opened the store");
    assert_eq!(std::fs::read_to_string(&pid).unwrap(), was);

    last.kill().unwrap();
    last.wait().unwrap();
    let until = Instant::now() + Duration::from_secs(20);
    while std::fs::read_to_string(&pid).unwrap_or_default() != next.id().to_string() {
        assert!(Instant::now() < until, "no next daemon");
        std::thread::sleep(Duration::from_millis(20));
    }
    stop(&home, port);
    next.wait().unwrap();

    // One on another port is not leaving, and is not waited for.
    let mut last = stand_in_process(free_port(), &home, &key_file(), "silent");
    std::fs::write(&pid, last.id().to_string()).unwrap();
    let began = Instant::now();
    let out = delias(&home, port).args(["daemon", "start"]).output();
    assert!(out.unwrap().status.success());
    assert!(began.elapsed() < Duration::from_secs(20), "it waited");
    assert!(last.try_wait().unwrap().is_none(), "it was stopped");
    last.kill().unwrap();
    last.wait().unwrap();
    stop(&home, port);
}

/// `daemon stop` ends when the daemon has: one started next takes its model
/// from the user's environment, which they have just changed, and not from
/// the last daemon's.
#[test]
fn a_daemon_that_was_stopped_leaves_no_settings_behind() {
    let home = scratch("delias-stopped");
    let port = free_port();
    let mut last = stand_in_process(port, &home, &key_file(), "silent");
    std::fs::write(home.join("deliasd.pid"), last.id().to_string()).unwrap();
    // The system may check a new binary at its first run, which takes seconds.
    delias(&home, port).arg("--version").output().unwrap();
    let mut stopping = delias(&home, port)
        .args(["daemon", "stop"])
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_secs(1));
    assert!(stopping.try_wait().unwrap().is_none(), "it did not wait");
    last.kill().unwrap();
    last.wait().unwrap();
    assert!(stopping.wait().unwrap().success());

    let mut start = delias(&home, port);
    start.args(["daemon", "start"]);
    start.env("DELIAS_EXTRACT_BASE_URL", "http://127.0.0.1:9/v1");
    start.env("DELIAS_EXTRACT_MODEL", "just-chosen");
    assert!(start.output().unwrap().status.success());
    let out = delias(&home, port).arg("status").output().unwrap();
    let out = String::from_utf8(out.stdout).unwrap();
    assert!(out.contains("just-chosen"), "{out}");
    stop(&home, port);
}

/// One that hangs on its way out is ended, however many wait for it: the next
/// daemon is one, and has the store to itself.
#[test]
fn a_daemon_that_hangs_is_ended_before_the_next_starts() {
    let home = scratch("delias-hangs");
    let pid = home.join("deliasd.pid");
    let port = free_port();
    let mut last = stand_in_process(port, &home, &key_file(), "silent");
    std::fs::write(&pid, last.id().to_string()).unwrap();
    let mut waiting: Vec<_> = (0..3)
        .map(|n| {
            std::thread::sleep(Duration::from_millis(100 * n));
            let mut next = delias(&home, port);
            next.args(["daemon", "run"]);
            next.stderr(std::process::Stdio::null()).spawn().unwrap()
        })
        .collect();
    let until = Instant::now() + Duration::from_secs(55);
    while !home.join("delias.db").exists() {
        assert!(Instant::now() < until, "no next daemon");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(last.try_wait().unwrap().is_some(), "both have the store");
    let until = Instant::now() + Duration::from_secs(10);
    while waiting.len() > 1 {
        assert!(Instant::now() < until, "{} daemons", waiting.len());
        waiting.retain_mut(|next| next.try_wait().unwrap().is_none());
        std::thread::sleep(Duration::from_millis(20));
    }
    stop(&home, port);
    waiting[0].wait().unwrap();
}

/// The npm package places the binary once, replaces an older one and keeps a
/// newer one, and what it says about that is not the command's answer.
#[cfg(unix)]
#[test]
fn the_npm_package_places_the_binary_and_runs_it() {
    use std::os::unix::fs::PermissionsExt;
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let manifest = std::fs::read_to_string(root.join("npm/package.json")).unwrap();
    let manifest: serde_json::Value = serde_json::from_str(&manifest).unwrap();
    assert_eq!(manifest["version"], env!("CARGO_PKG_VERSION"));

    let which = Command::new("sh").args(["-c", "command -v node"]).output();
    let node = String::from_utf8(which.unwrap().stdout).unwrap();
    if node.is_empty() {
        eprintln!("skipped: there is no node here");
        return;
    }
    let home = scratch("delias-npm");
    let stubs = offline_release(&home);
    let package = home.join("package");
    std::fs::create_dir(&package).unwrap();
    for file in ["npm/package.json", "npm/delias.js", "install.sh"] {
        let from = root.join(file);
        std::fs::copy(&from, package.join(from.file_name().unwrap())).unwrap();
    }
    let bin = home.join(".local/bin/delias");
    // After the stubs, whose curl must win. Not the folder of node itself: a
    // real Delias may be in it.
    let also = home.join("also");
    std::fs::create_dir(&also).unwrap();
    link(node.trim(), also.join("node")).unwrap();
    let path = format!("{}:/usr/bin:/bin:{}", stubs.display(), also.display());
    let run = || {
        std::fs::remove_file(home.join("asked")).ok();
        let out = Command::new(node.trim())
            .arg(package.join("delias.js"))
            .arg("install")
            .env_clear()
            .env("PATH", &path)
            .env("HOME", &home)
            // Left set, it would name another release.
            .env("DELIAS_BASE_URL", "http://127.0.0.1:1/mirror")
            .env("DELIAS_PORT", free_port().to_string())
            .env("DELIAS_KEY_FILE", key_file())
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        assert_eq!(String::from_utf8_lossy(&out.stdout), "");
        std::fs::read_to_string(home.join("asked")).unwrap_or_default()
    };
    let placed = "--version\ninstall\n";
    assert_eq!(run(), placed);
    let as_version = |version: &str| {
        let said = format!("#!/bin/sh\n[ $1 != --version ] || echo delias {version}\n");
        write_script(&bin, &said);
        run()
    };
    assert_eq!(as_version("0.0.9"), placed, "an older one is replaced");
    assert_eq!(as_version("999.0.0"), "", "a newer one is kept");
    let release = stubs.join("delias.tar.gz");
    std::fs::rename(&release, home.join("offline")).unwrap();
    assert_eq!(
        as_version("0.0.9"),
        "",
        "an older one runs without a network"
    );
    std::fs::rename(home.join("offline"), &release).unwrap();
    // Where a package manager's own folder is ~/.local/bin, its command is
    // there: a link to the script, or a small script that starts it.
    let script = package.join("delias.js");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let elsewhere = home.join(".delias/bin");
    std::fs::remove_file(&bin).unwrap();
    link(&script, &bin).unwrap();
    assert_eq!(run(), placed);
    assert!(elsewhere.join("delias").is_file());
    std::fs::remove_dir_all(&elsewhere).unwrap();
    std::fs::remove_file(&bin).unwrap();
    let shim = format!("#!/bin/sh\nexec node {} \"$@\"\n", script.display());
    write_script(&bin, &shim);
    assert_eq!(run(), placed);
    assert!(elsewhere.join("delias").is_file());
    assert_eq!(std::fs::read_to_string(&bin).unwrap(), shim);
}

/// The same package on Windows, with an installer that only puts the program
/// where it is told to.
#[cfg(windows)]
#[test]
fn the_npm_package_runs_the_installer_for_windows() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let package = scratch("delias-npm");
    for file in ["package.json", "delias.js"] {
        std::fs::copy(root.join("npm").join(file), package.join(file)).unwrap();
    }
    let place = format!(
        "[void](mkdir $env:DELIAS_BIN_DIR); copy '{}' $env:DELIAS_BIN_DIR; 'placed'",
        env!("CARGO_BIN_EXE_delias")
    );
    std::fs::write(package.join("install.ps1"), place).unwrap();
    for said in ["placed", ""] {
        let run = Command::new("node")
            .arg(package.join("delias.js"))
            .arg("--version")
            .env("DELIAS_BIN_DIR", package.join("bin"))
            .output();
        let Ok(run) = run else {
            eprintln!("skipped: there is no node here");
            return;
        };
        let version = concat!("delias ", env!("CARGO_PKG_VERSION"));
        assert_eq!(String::from_utf8_lossy(&run.stdout).trim(), version);
        assert_eq!(String::from_utf8_lossy(&run.stderr).trim(), said);
    }
}

/// The chat of the Claude desktop app reads settings of its own. The app from
/// the Store on Windows has a second file for them, which hides the first.
#[cfg(not(target_os = "linux"))]
#[test]
fn install_reaches_the_chat_of_the_desktop_app() {
    let d = Daemon::start();
    let folders = match cfg!(windows) {
        true => vec![
            "AppData/Roaming/Claude",
            "AppData/Local/Packages/Claude_pzs8sxrjxfjjc/LocalCache/Roaming/Claude",
        ],
        false => vec!["Library/Application Support/Claude"],
    };
    let files = folders.iter().map(|folder| {
        let folder = d.home.join(folder);
        std::fs::create_dir_all(&folder).unwrap();
        folder.join("claude_desktop_config.json")
    });
    let files: Vec<_> = files.collect();
    // The app is new, or has the first file, or has all.
    for there in [0, 1, files.len()] {
        for file in &files {
            std::fs::remove_file(file).ok();
        }
        for file in &files[..there] {
            std::fs::write(file, r#"{"theme": "dark"}"#).unwrap();
        }
        d.install(&[]);
        for (at, file) in files.iter().enumerate() {
            if at >= there && there > 0 {
                assert!(!file.exists(), "{}", file.display());
                continue;
            }
            let said = std::fs::read_to_string(file).unwrap();
            let said: serde_json::Value = serde_json::from_str(&said).unwrap();
            let args = &said["mcpServers"]["delias"]["args"];
            assert_eq!(*args, serde_json::json!(["mcp", "--no-project"]), "{said}");
            assert_eq!(said["theme"] == "dark", at < there, "{said}");
        }
    }
}
