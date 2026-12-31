//! `delias doctor`: every check, and the repair of what can be repaired.

use super::claude::{
    COMMANDS, Start, command_names, desktop_configs, desktop_elsewhere, has_mcp_entry,
    hooks_do_not_run, install_commands, install_hooks, install_indicator, register_desktop,
    register_via_cli, register_via_json, registered_with,
};
use super::codex::{Footer, codex_footer_default, register_codex_mcp};
use super::{own_exe, print_steering};
use crate::api_client::ApiClient;
use crate::config::Config;
use crate::store::iso;
use anyhow::Result;
use serde_json::json;
use std::path::Path;

/// Meta key: doctor has said once how the store is encrypted and how to keep
/// a copy of its key.
const ENCRYPTION_TOLD: &str = "encryption_told";

/// Doctor's lines on encryption: whether the store is, and where its key is
/// (with how to keep a copy, the first time). Returns the problems found.
/// `check_only`: whether, not where the key is: finding out means reaching
/// for the key, and the line lands in an agent's transcript.
fn encryption(config: &Config, check_only: bool) -> usize {
    let db = config.db_path();
    let mut problems = 0;
    if let Err(e) = crate::encrypt::refuse_plaintext(&db) {
        problems += 1;
        println!("· encryption     {e:#}");
    } else if db.exists() && check_only {
        println!("· encryption     on");
    } else if db.exists() {
        let opened = crate::encrypt::Place::for_store(&db)
            .and_then(|place| Ok((crate::store::Store::open_keyed(&db, &place)?, place)));
        match opened {
            Ok((store, place)) if store.meta_get(ENCRYPTION_TOLD).ok().flatten().is_none() => {
                println!(
                    "· encryption     the store is encrypted, its key in {place}. Keep a copy of \
                     the key: `delias key show` prints it for a password manager, and \
                     `delias key restore` takes it back on a new machine. Without it a copy of \
                     the store cannot be read"
                );
                store.meta_set(ENCRYPTION_TOLD, "1").ok();
            }
            Ok((_, place)) => println!("· encryption     on, the key in {place}"),
            Err(e) => {
                problems += 1;
                println!("· encryption     {e:#}");
            }
        }
    }
    problems
}

/// What the checks found wrong, and how much of it they repaired.
#[derive(Default)]
struct Tally {
    problems: usize,
    fixed: usize,
}

/// Check everything and repair what can be repaired.
///
/// A product that lives inside someone else's tool breaks in ways they cannot
/// see: a hook that got dropped when they edited settings.json, an MCP entry
/// pointing at a binary that moved, a search index that drifted. Each of those
/// looks the same from the outside — memory that stopped working — and each is
/// a support thread that this command replaces.
///
/// `check_only`: check without repairing or starting anything, and without
/// opening the store, so nothing reaches for its key; what `/delias:doctor`
/// shows from inside a session (`hook::doctor_report`).
pub fn doctor(config: &Config, check_only: bool) -> Result<()> {
    let exe = own_exe()?;
    let tally = &mut Tally::default();
    let client = ApiClient::new(config);

    daemon(config, &client, check_only, tally);
    tally.problems += encryption(config, check_only);

    if check_only {
        println!(
            "· setup          not checked from inside a session: `delias doctor` in a \
             terminal checks and repairs the MCP entry, hooks and commands"
        );
    } else {
        mcp_server(&exe, tally);
        desktop_chat(&exe, tally);
        hooks(&exe, tally)?;
        commands(tally)?;
        indicator(config, tally)?;
    }
    // Asked once: what each check below reads of the running daemon.
    let status = client.get("/api/status").unwrap_or_default();
    let writes = status["agent_writes"].as_bool();
    let codex_home = Config::codex_home();
    agent_writes(&status, writes, &codex_home, tally);
    if codex_home.is_dir() && !check_only {
        codex(config, &codex_home, &exe, writes, tally)?;
    }

    let has_model = extraction(config, &status, tally);
    print_steering(config, has_model);
    if status.is_object() {
        first_message(&status);
        updates(&status["updates"]);
    }

    // Everything below needs the store, which belongs to the daemon.
    let Ok(report) = client.post("/api/doctor", &json!({ "repair": !check_only })) else {
        println!("\nCould not reach the daemon for the rest of the checks.");
        return Ok(());
    };

    search_index(&report["index"], tally);
    semantic(&status, &report["semantic"], tally);
    conversations(&report["archive"], &report["semantic"]);
    rules(config, &report["rules"]);
    scope_and_modes(&report);
    moved(&report["gone"]);
    transcripts(&report["cursors"]);
    capture(&status);
    log(config);

    println!();
    match (tally.problems, tally.fixed) {
        (0, _) => println!("Everything checks out."),
        (p, _) if check_only => println!(
            "{p} problem(s), listed above; `delias doctor` in a terminal repairs what it can."
        ),
        (p, f) if p == f => println!("Fixed {f} problem(s). Nothing left to do."),
        (p, f) => println!("Fixed {f} of {p} problem(s); the rest are listed above."),
    }
    Ok(())
}

fn daemon(config: &Config, client: &ApiClient, check_only: bool, tally: &mut Tally) {
    match client.amiss() {
        None => println!("· daemon         running on {}", config.base_url()),
        Some(was) if check_only => {
            tally.problems += 1;
            println!("· daemon         {was}");
        }
        Some(was) => {
            tally.problems += 1;
            match client.ensure_current() {
                Ok(()) if client.outdated().is_some() => println!("· daemon         still {was}"),
                Ok(()) => {
                    tally.fixed += 1;
                    println!("· daemon         was {was} — started");
                }
                Err(e) => println!("· daemon         cannot start: {e}"),
            }
        }
    }
}

fn mcp_server(exe: &str, tally: &mut Tally) {
    let mcp = Config::claude_json_path();
    if registered_with(&mcp, exe).unwrap_or(false) {
        println!("· mcp server     registered");
    } else {
        tally.problems += 1;
        let listed = has_mcp_entry(&mcp).unwrap_or(false);
        if (!listed && register_via_cli(exe)) || register_via_json(&mcp, exe).is_ok() {
            tally.fixed += 1;
            println!("· mcp server     was missing or stale — re-registered");
        } else {
            println!(
                "· mcp server     could not be registered in {}",
                mcp.display()
            );
        }
    }
}

fn desktop_chat(exe: &str, tally: &mut Tally) {
    for desktop in desktop_configs() {
        match register_desktop(&desktop, exe, super::codex::set_here()) {
            Ok(false) => println!("· desktop chat   registered"),
            Ok(true) => {
                tally.problems += 1;
                tally.fixed += 1;
                println!("· desktop chat   was missing or stale — re-registered; reopen the app");
            }
            Err(e) => {
                tally.problems += 1;
                println!("· desktop chat   could not be registered: {e:#}");
            }
        }
        if let Some(said) = desktop_elsewhere(&desktop, &super::codex::set_here()) {
            println!("· desktop chat   {said}");
        }
    }
}

fn hooks(exe: &str, tally: &mut Tally) -> Result<()> {
    let hooks_path = Config::claude_settings_path();
    match install_hooks(&hooks_path, exe, Start::CLAUDE_CODE)? {
        0 => println!("· hooks          registered"),
        n => {
            tally.problems += 1;
            tally.fixed += 1;
            println!("· hooks          {n} needed repair — fixed");
        }
    }
    if let Some(why) = hooks_do_not_run() {
        tally.problems += 1;
        println!("                 but {why}");
    }
    Ok(())
}

fn commands(tally: &mut Tally) -> Result<()> {
    match install_commands(&Config::claude_dir())?.as_slice() {
        [] => println!(
            "· commands       {}",
            command_names(&COMMANDS.map(|(name, ..)| name))
        ),
        written => {
            tally.problems += 1;
            tally.fixed += 1;
            println!(
                "· commands       {} needed repair — fixed",
                command_names(written)
            );
        }
    }
    Ok(())
}

fn indicator(config: &Config, tally: &mut Tally) -> Result<()> {
    let indicator = (!config.claude_indicator_off())
        .then(|| install_indicator(&Config::claude_dir(), config))
        .transpose()?;
    match indicator {
        None => println!(
            "· indicator      off, as you chose — delias setup --claude-indicator true puts it back"
        ),
        Some(0) => println!("· indicator      in Claude Code's status line"),
        _ => {
            tally.problems += 1;
            tally.fixed += 1;
            println!("· indicator      was missing or stale — rewritten (new sessions)");
        }
    }
    Ok(())
}

/// Reported, not only acted on: the mode spends the agent's own tokens,
/// and it is what decides whether Codex's remember asks before saving.
/// `status` is the running daemon's, `Null` when there is none.
fn agent_writes(status: &serde_json::Value, writes: Option<bool>, codex: &Path, tally: &mut Tally) {
    match writes {
        // See `watcher::MCP_SEEN_KEY`.
        Some(true) if status["mcp_seen"] != true => {
            tally.problems += 1;
            // The half that asks reaches a session already open; the half
            // that saves arrives only with a new one. Saying so is the
            // difference between an agent that silently never saves and one
            // line telling you what to do about it.
            println!("· agent writes   on, but no agent has had the remember tool yet —");
            println!("                 restart your agent and it can save; until then");
            println!("                 nothing asks it to");
        }
        Some(true) => println!(
            "· agent writes   asked to save once per portion of a session{}",
            match codex.is_dir() {
                true => "; in Codex remember saves unprompted",
                false => "",
            }
        ),
        Some(false) => println!("· agent writes   off — only extraction makes memories"),
        None => {}
    }
}

fn codex(
    config: &Config,
    codex: &Path,
    exe: &str,
    writes: Option<bool>,
    tally: &mut Tally,
) -> Result<()> {
    let server = register_codex_mcp(&codex.join("config.toml"), exe, writes)?;
    let hooks = install_hooks(&codex.join("hooks.json"), exe, Start::CODEX)? > 0;
    if server || hooks {
        tally.problems += 1;
        tally.fixed += 1;
        println!(
            "· codex          was missing or stale — re-registered ({})",
            match hooks {
                true => "Codex asks about its hooks at its next start",
                false => "new Codex sessions",
            }
        );
    } else {
        println!("· codex          registered");
    }
    match codex_footer_default(config, codex)? {
        Footer::Shown => {
            tally.problems += 1;
            tally.fixed += 1;
            println!("· codex footer   was missing — Delias's line added (new Codex sessions)");
        }
        Footer::There => println!(
            "· codex footer   Delias's line — delias setup --codex-statusline false gives \
             Codex its own back"
        ),
        Footer::Declined => println!(
            "· codex footer   Codex's own, as you chose — delias setup --codex-statusline \
             true shows Delias there"
        ),
        Footer::Left(why) => println!("· codex footer   {why}"),
    }
    Ok(())
}

/// Returns whether the running daemon has a model.
fn extraction(config: &Config, status: &serde_json::Value, tally: &mut Tally) -> bool {
    // What the running daemon extracts with, which is what matters, and what
    // its calls ran into. Detecting finds only what it would start with now,
    // and once: with no key here it probes every local runtime's port.
    let running = &status["extraction"];
    let has_model = running["provider"].is_string();
    let compute = match crate::llm::Compute::detect(config) {
        Ok(compute) => compute,
        // Until its next start the daemon goes on with what it has.
        Err(why) => {
            tally.problems += 1;
            println!("· extraction     {why}");
            return has_model;
        }
    };
    match (&compute, running["provider"].as_str()) {
        (_, Some(provider)) if running["ready"] == false => {
            let until = running["paused_until"].as_i64();
            // A limit resets by itself; everything else needs the user.
            tally.problems += usize::from(until.is_none());
            println!(
                "· extraction     {provider} — waiting{}: {}",
                until.map_or(String::new(), |t| format!(" until {}", iso(t))),
                running["reason"].as_str().unwrap_or_default()
            );
        }
        (crate::llm::Compute::None, None) => {
            tally.problems += 1;
            println!("· extraction     no model connected — run `delias setup`");
        }
        // No daemon to ask: what it would start with.
        (found, None) if running.is_null() => println!("· extraction     {}", found.label()),
        (found, None) => {
            tally.problems += 1;
            println!(
                "· extraction     no model connected; {} is here since the daemon started — run \
                 `delias setup` to use it",
                found.label()
            );
        }
        (_, Some(provider)) if running["last_error"].is_string() => {
            tally.problems += 1;
            let error = running["last_error"].as_str().unwrap_or_default();
            match crate::extract::key_refused(error) {
                true => println!(
                    "· extraction     {provider} — its key was not accepted ({error}). Give Delias \
                     a new one the way you gave this one: `delias setup --key <KEY>`, with \
                     `--model` if you chose one, or the variable in your shell, then `delias \
                     daemon stop` and `delias daemon start` in a new terminal"
                ),
                false => println!("· extraction     {provider} — the last call failed: {error}"),
            }
        }
        (crate::llm::Compute::ClaudeCode { .. }, Some(provider)) if provider == compute.label() => {
            println!(
                "· extraction     {provider} — your own Claude Code, on its login and its \
                 limits; to turn it off: delias setup --claude-code false"
            )
        }
        (_, Some(provider)) => println!("· extraction     {provider}"),
    }
    has_model
}

fn first_message(status: &serde_json::Value) {
    let secs = |key: &str, default: u64| {
        let ms = status[key].as_u64().unwrap_or(default);
        format!("{}", ms as f64 / 1000.0)
    };
    match status["brief"].as_str() {
        Some("model") => println!(
            "· first message  a brief your extraction model writes, one call per session \
             start and compaction; one not ready in time follows at the agent's next \
             step — to turn it off: delias setup --brief false"
        ),
        Some("off") => println!(
            "· first message  brief turned off; the agent is asked to recall — \
             delias setup --brief turns it back on"
        ),
        Some("slow") => println!(
            "· first message  brief skipped until {}: your extraction model did not answer \
             within {} s; the agent is asked to recall instead — delias setup --brief tries \
             again now",
            iso(status["brief_slow_until"].as_i64().unwrap_or(0)),
            secs("brief_cap_ms", 60_000)
        ),
        Some("paused") => println!(
            "· first message  the agent is asked to recall while capture is paused; \
             nothing goes to your model for a brief"
        ),
        Some(forced @ ("forced-model" | "forced-line")) => println!(
            "· first message  {} — DELIAS_BRIEF in the daemon's environment decides, and \
             delias setup --brief has no effect while it is set",
            match forced {
                "forced-model" => "a brief your extraction model writes",
                _ => "the agent is asked to recall",
            }
        ),
        Some(_) => println!(
            "· first message  the agent is asked to recall (a brief needs an extraction model)"
        ),
        None => {}
    }
}

fn updates(u: &serde_json::Value) {
    match (u["check"].as_bool(), u["available"].as_str()) {
        (Some(false), _) => println!(
            "· updates        not looked for — delias update --daily-check true, or delias update"
        ),
        (_, Some(version)) => {
            println!("· updates        Delias {version} is out — delias update")
        }
        (Some(true), None) => println!(
            "· updates        looked for daily; {} installed by itself",
            if u["auto"].as_bool() == Some(true) {
                "a new version is"
            } else {
                "nothing is"
            }
        ),
        _ => {}
    }
}

fn search_index(idx: &serde_json::Value, tally: &mut Tally) {
    let (active, indexed) = (idx["active"].as_i64(), idx["indexed"].as_i64());
    match idx["repaired"].as_i64() {
        Some(n) => {
            tally.problems += 1;
            tally.fixed += 1;
            println!(
                "· search index   {} of {} memories were missing — rebuilt ({n} indexed)",
                active.unwrap_or(0) - indexed.unwrap_or(0),
                active.unwrap_or(0)
            );
        }
        None if active != indexed => {
            tally.problems += 1;
            println!(
                "· search index   out of step ({} indexed for {} memories) — `delias doctor` \
                 in a terminal rebuilds it",
                indexed.unwrap_or(0),
                active.unwrap_or(0)
            );
        }
        None => println!(
            "· search index   {} memories, all searchable",
            active.unwrap_or(0)
        ),
    }
}

fn semantic(status: &serde_json::Value, sem: &serde_json::Value, tally: &mut Tally) {
    let local = status["local_embeddings"].as_str().unwrap_or_default();
    if let (Some(e), Some(t)) = (sem["embedded"].as_i64(), sem["total"].as_i64()) {
        let line = match (e, t, local) {
            (_, _, "downloading") => {
                "local model downloading in the background; keyword-only until it is in".to_string()
            }
            (_, _, l) if l.starts_with("failed") => {
                tally.problems += 1;
                format!("local model {l} — to try again: delias setup --local-embeddings")
            }
            (_, _, "off") => "off — the local model is turned off, so recall is keyword-only. \
                 `delias setup --local-embeddings` turns it on"
                .to_string(),
            (_, 0, _) => "nothing stored yet".to_string(),
            (0, t, _) => format!(
                "off — {t} memories have no vector. \
                 `delias setup --local-embeddings` turns it on without a provider"
            ),
            (e, t, _) if e < t => {
                format!("{e} of {t} memories have vectors, the rest catching up")
            }
            (_, t, _) => format!("all {t} memories searchable by meaning"),
        };
        println!("· semantic       {line}");
    }
}

fn conversations(archive: &serde_json::Value, sem: &serde_json::Value) {
    if archive["on"] == false {
        println!(
            "· conversations  not kept, as you chose; `delias setup --archive` keeps them from then on"
        );
    } else if let Some(kept) = archive["passages"].as_i64() {
        let mut line = format!("{kept} passages kept word for word");
        // Without an embedder the line above has said so.
        let some = |v: &serde_json::Value| v["embedded"].as_i64() > Some(0);
        if let Some(e) = archive["embedded"].as_i64()
            && e < kept
            && (some(archive) || some(sem))
        {
            line += &format!(", {e} of them with vectors so far");
        }
        if let Some(n) = archive["queued"].as_i64().filter(|n| *n > 0) {
            line += &format!(", {n} stretches waiting to be read");
        }
        if let Some(n) = archive["error"].as_i64().filter(|n| *n > 0) {
            line += &format!(", {n} that could not be read (see the log)");
        }
        println!("· conversations  {line}");
    }
}

fn rules(config: &Config, rules: &serde_json::Value) {
    let (pinned, waiting) = (
        rules["pinned"].as_i64().unwrap_or(0),
        rules["candidates"].as_i64().unwrap_or(0),
    );
    if rules["noticing"].as_bool() == Some(true) {
        println!("· rules          {pinned} pinned, {waiting} waiting for you — delias rules");
        match config.steering_key() {
            Some(_) => {
                println!(
                    "                 a rule you re-tell is checked by {}: your sentence",
                    config.steering_model()
                );
                println!(
                    "                 with your earlier wording of it and the last 400 characters"
                );
                println!("                 of the agent's message before it go to it, and, if it");
                println!("                 reads as a rule, the message you typed it in");
            }
            None => println!(
                "                 no decision-model key, so every re-telling waits for you, \
                 one that re-words a pin too"
            ),
        }
    } else {
        println!(
            "· rules          {pinned} pinned, {waiting} waiting; re-tellings are noticed only \
             with the local embedding model"
        );
    }
}

fn scope_and_modes(report: &serde_json::Value) {
    if let Some(scope) = report["scope"].as_str() {
        println!("· memory scope   {scope}");
    }
    let modes = &report["modes"];
    match (modes["work"].as_u64(), modes["off"].as_u64()) {
        (Some(0), Some(0)) => println!(
            "· session modes  every session personal; /delias:work or /delias:off chooses for one"
        ),
        (Some(work), Some(off)) => {
            println!("· session modes  {work} work, {off} no-record, the rest personal")
        }
        _ => {}
    }
}

/// Not a fault: projects get deleted. Only their owner knows which moved.
fn moved(gone: &serde_json::Value) {
    let gone = gone.as_array().map_or(&[][..], Vec::as_slice);
    if !gone.is_empty() {
        let largest: Vec<&str> = gone.iter().take(3).filter_map(|g| g.as_str()).collect();
        println!(
            "· moved?         {} project(s) whose folder is gone: {}; if you moved or renamed one, \
             delias relocate <old folder> <new folder>",
            gone.len(),
            largest.join(", ")
        );
    }
}

fn transcripts(cur: &serde_json::Value) {
    let (followed, missing, ahead) = (
        cur["followed"].as_i64().unwrap_or(0),
        cur["missing"].as_i64().unwrap_or(0),
        cur["ahead"].as_i64().unwrap_or(0),
    );
    print!("· transcripts    {followed} followed");
    if missing > 0 {
        // Not a fault: deleting old sessions is normal, and the cursor is
        // harmless once its file is gone.
        print!(", {missing} whose file has since been deleted");
    }
    if ahead > 0 {
        print!(", {ahead} replaced since last read");
    }
    println!();
}

fn capture(status: &serde_json::Value) {
    if status["capture_paused"] == true && crate::watcher::history_size().0 > 0 {
        println!("· capture        PAUSED — nothing is being remembered (`delias resume`)");
    }
}

/// What the daemon has been complaining about, if anything. The file is
/// where its stderr goes; the last warnings are the part worth a glance.
fn log(config: &Config) {
    let log = config.log_path();
    // Whatever the programs it ran wrote there, too.
    if let Ok(text) = std::fs::read(&log).map(|b| String::from_utf8_lossy(&b).into_owned()) {
        let complaints: Vec<&str> = text
            .lines()
            .filter(|l| l.contains("WARN") || l.contains("ERROR"))
            .collect();
        match complaints.len() {
            0 => println!("· log            {} — no warnings", log.display()),
            n => {
                println!(
                    "· log            {} — {n} warning(s), the last:",
                    log.display()
                );
                for line in complaints.iter().rev().take(3).rev() {
                    println!(
                        "                 {}",
                        line.trim().chars().take(110).collect::<String>()
                    );
                }
            }
        }
    }
}
