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
    // Places a stand-in for the new version where it was told to.
    let fine = serve(concat!(
        // Beside it and renamed over, as the real installer does: the file
        // in place is the binary running this update.
        "cat > \"$DELIAS_BIN_DIR/delias.new\" <<'X'\n",
        "#!/bin/sh\n",
        "case \"$1\" in --version) echo 'delias 999.0.0';; install) echo 'updated to 999.0.0';; esac\n",
        "X\n",
        "chmod +x \"$DELIAS_BIN_DIR/delias.new\"\n",
        "mv \"$DELIAS_BIN_DIR/delias.new\" \"$DELIAS_BIN_DIR/delias\"\n",
    ));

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
    let exe = std::fs::canonicalize(env!("CARGO_BIN_EXE_delias")).unwrap();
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
        let command = format!("{prefix}{exe} hook {sub}");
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
    std::fs::write(
        &claude,
        format!("#!/bin/sh\necho \"$@\" >> {}\n", calls.display()),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let path = format!("{}:/usr/bin:/bin", bin.display());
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
fn offline_release(home: &std::path::Path) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let (stubs, pack) = (home.join("stubs"), home.join("pack"));
    let program = |path: &std::path::Path, text: String| {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    };
    program(
        &pack.join("delias"),
        format!(
            "#!/bin/sh\necho \"$*\" >> '{}'\n",
            home.join("asked").display()
        ),
    );
    let installer = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("install.sh");
    program(
        &stubs.join("curl"),
        format!(
            "#!/bin/sh\nfor a; do case $a in\n\
             */install.sh) from='{}' ;;\n\
             */releases/latest/download/delias-*.tar.gz) from='{}' ;;\n\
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

fn shell(script: &str, home: &std::path::Path, stubs: &std::path::Path) -> Command {
    let mut c = Command::new("/bin/sh");
    c.arg(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(script))
        .env_clear()
        .env("PATH", format!("{}:/usr/bin:/bin", stubs.display()))
        // For a real `delias` in /usr/bin, should a script ever run that one.
        .env("DELIAS_PORT", free_port().to_string())
        .env("DELIAS_KEY_FILE", key_file())
        .env("HOME", home);
    c
}

/// `curl … | sh` with no settings at all fetches the latest release, places
/// its binary in `~/.local/bin` and runs its `install`; told to, it places
/// the binary where it is asked to and runs nothing. Neither leaves the
/// download behind. A folder that is not on `PATH` comes with the line that puts
/// it there, for the shell the user has.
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

/// Wherever the plugin can put the binary, the first session installs it and
/// the second fetches nothing; with no place at all the session still starts.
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
            let once = if case == "nowhere" {
                ""
            } else {
                "--version\ninstall\n"
            };
            assert_eq!(asked, once, "{case}: {said}");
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
    assert_eq!(asked(), "--version\ninstall\n", "{said}");
    assert!(home.join(".local/bin/delias").is_file());
    assert!(!data.join("bin").exists());
    let left = std::fs::read_dir(home.join("unpacked")).unwrap().count();
    assert_eq!(left, 0, "the download is left behind");
    assert_eq!(session(), "");
    assert_eq!(asked(), "--version\ninstall\n");

    // With `delias` already there and nowhere to note it, the session still
    // starts.
    std::fs::copy(home.join(".local/bin/delias"), stubs.join("delias")).unwrap();
    let out = shell("plugins/delias/bootstrap.sh", &home, &stubs)
        .env("CLAUDE_PLUGIN_DATA", home.join("asked/not-a-folder"))
        .output()
        .unwrap();
    assert!(out.status.success());
}
