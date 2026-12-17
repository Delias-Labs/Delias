use crate::api_client::ApiClient;
use crate::config::Config;
use crate::store::{Memory, iso};
use anyhow::{Context, Result};
use serde_json::json;
use std::io::IsTerminal;
use std::time::{Duration, Instant};

fn client(config: &Config) -> Result<ApiClient> {
    // Run from an agent's shell, a command acts for that agent's session.
    let c = ApiClient::new(config).for_session(agent_session());
    c.ensure_daemon()?;
    Ok(c)
}

/// The Claude Code session whose shell runs this command. Not merely
/// CLAUDE_CODE_SESSION_ID: anything started from that shell inherits it, a
/// Codex among them, whose agent's commands are not that session's. Only
/// when the agent process above this one is a Claude Code process with its
/// sessions file, and then the session that file names now, which `/clear`
/// moves where the variable stays.
fn agent_session() -> Option<String> {
    std::env::var("CLAUDE_CODE_SESSION_ID")
        .ok()
        .filter(|s| !s.trim().is_empty())?;
    let agent = crate::watcher::agent_process()?;
    crate::watcher::claude_session_by_pid(agent.split_once(':')?.0.parse().ok()?)
}

/// Percent-encode a query-string value (avoids a urlencoding dependency).
fn encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn query(parts: &[(&str, Option<String>)]) -> String {
    let pairs: Vec<String> = parts
        .iter()
        .filter_map(|(k, v)| v.as_ref().map(|v| format!("{k}={}", encode(v))))
        .collect();
    if pairs.is_empty() {
        String::new()
    } else {
        format!("?{}", pairs.join("&"))
    }
}

fn parse_list(v: &serde_json::Value) -> Result<Vec<Memory>> {
    Ok(serde_json::from_value(v.clone())?)
}

fn print_memory(m: &Memory) {
    println!("{}", m.content);
    let mut facets = vec![
        m.kind.clone(),
        format!("conf {:.2}", m.confidence),
        iso(m.updated_at)[..10].to_string(),
    ];
    if m.status != "active" {
        facets.insert(0, m.status.to_uppercase());
    }
    if let Some(s) = &m.subject {
        facets.push(s.clone());
    }
    if let Some(p) = &m.project {
        facets.push(p.clone());
    }
    facets.push(m.id.clone());
    println!("  {}", facets.join(" · "));
}

pub fn remember(
    config: &Config,
    content: String,
    kind: String,
    subject: Option<String>,
    project: Option<String>,
    supersedes: Option<String>,
) -> Result<()> {
    let body = json!({
        "content": content,
        "type": kind,
        "subject": subject,
        "project": project,
        "source": "manual",
    });
    let path = match &supersedes {
        Some(id) => format!("/api/memories/{id}/supersede"),
        None => "/api/memories".to_string(),
    };
    let created: Memory = serde_json::from_value(client(config)?.post(&path, &body)?)?;
    match supersedes {
        Some(old) => println!("superseded {old}"),
        None => println!("remembered"),
    }
    print_memory(&created);
    Ok(())
}

pub fn list(
    config: &Config,
    project: Option<String>,
    kind: Option<String>,
    all: bool,
    limit: i64,
) -> Result<()> {
    let q = query(&[
        ("project", project),
        ("type", kind),
        ("status", all.then(|| "all".to_string())),
        ("limit", Some(limit.to_string())),
    ]);
    let memories = parse_list(&client(config)?.get(&format!("/api/memories{q}"))?)?;
    if memories.is_empty() {
        println!("no memories yet");
        return Ok(());
    }
    for m in &memories {
        print_memory(m);
    }
    println!("\n{} memories", memories.len());
    Ok(())
}

pub fn search(
    config: &Config,
    terms: Vec<String>,
    project: Option<String>,
    kind: Option<String>,
    limit: i64,
    as_json: bool,
) -> Result<()> {
    let q = query(&[
        ("q", Some(terms.join(" "))),
        ("project", project),
        ("type", kind),
        ("limit", Some(limit.to_string())),
    ]);
    let body = client(config)?.get(&format!("/api/search{q}"))?;
    if as_json {
        println!("{}", serde_json::to_string_pretty(&body)?);
        return Ok(());
    }
    let memories = parse_list(&body["memories"])?;
    if memories.is_empty() {
        println!("nothing found");
        return Ok(());
    }
    for m in &memories {
        print_memory(m);
    }
    Ok(())
}

pub fn show(config: &Config, id: String) -> Result<()> {
    let body = client(config)?.get(&format!("/api/memories/{id}"))?;
    let m: Memory = serde_json::from_value(body["memory"].clone())?;
    println!("{}\n", m.content);
    println!("  id         {}", m.id);
    println!("  type       {}", m.kind);
    println!("  status     {}", m.status);
    println!("  subject    {}", m.subject.as_deref().unwrap_or("—"));
    println!("  project    {}", m.project.as_deref().unwrap_or("—"));
    println!("  confidence {:.2}", m.confidence);
    if m.corroborations > 0 {
        println!("  restated   {} times since", m.corroborations);
    }
    println!("  version    {}", m.version);
    match m.agent.as_str() {
        "" => println!("  source     {}", m.source),
        agent => println!("  source     {} ({agent})", m.source),
    }
    if let Some(r) = &m.source_ref {
        println!("  ref        {r}");
    }
    if let Some(s) = &m.session_id {
        println!("  session    {s}");
    }
    println!("  created    {}", iso(m.created_at));
    println!("  updated    {}", iso(m.updated_at));

    let chain = parse_list(&body["chain"])?;
    if chain.len() > 1 {
        println!("\nsupersede chain (oldest first):");
        for (i, c) in chain.iter().enumerate() {
            let marker = if c.id == m.id { "→" } else { " " };
            println!(
                "  {marker} v{}  {}  {}",
                i + 1,
                &iso(c.updated_at)[..10],
                c.content
            );
        }
    }
    Ok(())
}

pub fn edit(
    config: &Config,
    id: String,
    content: Option<String>,
    subject: Option<String>,
) -> Result<()> {
    let client = client(config)?;
    let content = match content {
        Some(c) => Some(c),
        None if subject.is_some() => None,
        // No flags given: round-trip the text through $EDITOR.
        None => {
            let body = client.get(&format!("/api/memories/{id}"))?;
            let current: Memory = serde_json::from_value(body["memory"].clone())?;
            let edited = via_editor(&current.content)?;
            if edited == current.content {
                println!("unchanged");
                return Ok(());
            }
            Some(edited)
        }
    };
    let updated: Memory = serde_json::from_value(client.put(
        &format!("/api/memories/{id}"),
        &json!({"content": content, "subject": subject}),
    )?)?;
    println!("updated");
    print_memory(&updated);
    Ok(())
}

fn via_editor(initial: &str) -> Result<String> {
    let editor = std::env::var("EDITOR")
        .or_else(|_| std::env::var("VISUAL"))
        .unwrap_or_else(|_| "vi".into());
    let path = std::env::temp_dir().join(format!("delias-edit-{}.txt", std::process::id()));
    std::fs::write(&path, initial)?;
    let status = std::process::Command::new(&editor).arg(&path).status()?;
    if !status.success() {
        anyhow::bail!("{editor} exited with {status}");
    }
    let edited = std::fs::read_to_string(&path)?;
    std::fs::remove_file(&path).ok();
    let edited = edited.trim_end().to_string();
    if edited.trim().is_empty() {
        anyhow::bail!("empty content — aborted");
    }
    Ok(edited)
}

/// Move one memory to personal or work (`delias move`).
pub fn move_label(config: &Config, id: &str, mode: &str) -> Result<()> {
    let out = client(config)?.post(
        &format!("/api/memories/{}/label", encode(id)),
        &json!({ "mode": mode }),
    )?;
    println!(
        "moved {id} to {mode} ({})",
        out["scope"].as_str().unwrap_or("unlabelled")
    );
    Ok(())
}

pub fn forget(config: &Config, id: String, hard: bool) -> Result<()> {
    let q = if hard { "?hard=true" } else { "" };
    client(config)?.delete(&format!("/api/memories/{id}{q}"))?;
    println!("{} {id}", if hard { "deleted" } else { "forgotten" });
    Ok(())
}

/// What the user had to tell an agent twice: the pins every session start
/// shows, and the candidates waiting for a yes. `pin` approves one, `forget`
/// removes one, or with `WAITING` every candidate.
pub fn rules(config: &Config, pin: Option<String>, forget: Option<String>) -> Result<()> {
    print!("{}", rules_report(&client(config)?, pin, forget, None)?);
    Ok(())
}

/// In place of an id, `forget` takes this for every candidate waiting.
pub const WAITING: &str = "waiting";

/// What `delias rules` prints. `chat`: the prefix the user types commands
/// with in an agent's chat (`/delias:` or `delias `), so the lines naming the
/// next command name it that way; `None` in a terminal.
pub fn rules_report(
    client: &ApiClient,
    pin: Option<String>,
    forget: Option<String>,
    chat: Option<&str>,
) -> Result<String> {
    use std::fmt::Write;
    let say = |chat_form: &str, cli_form: &str| match chat {
        Some(prefix) => format!("{prefix}{chat_form}"),
        None => cli_form.to_string(),
    };
    let rule = |id: &str| -> Result<Memory> {
        let m: Memory = serde_json::from_value(
            client.get(&format!("/api/memories/{}", encode(id)))?["memory"].clone(),
        )?;
        anyhow::ensure!(
            m.status == "active"
                && [crate::store::RETOLD, crate::store::RETOLD_CANDIDATE]
                    .contains(&m.agent.as_str()),
            "{id} is not a current rule or candidate — `{}` lists them",
            say("rules", "delias rules")
        );
        Ok(m)
    };
    let mut out = String::new();
    if let Some(id) = pin {
        let m = rule(&id)?;
        if m.agent == crate::store::RETOLD {
            writeln!(out, "already pinned: {}", m.content)?;
            return Ok(out);
        }
        client.post(
            &format!("/api/memories/{}/release", encode(&id)),
            &json!({}),
        )?;
        writeln!(
            out,
            "pinned — shown from the next session on, in place of any pin it re-words: {}",
            m.content
        )?;
        return Ok(out);
    }
    let listed = || parse_list(&client.get("/api/rules")?["rules"]);
    if forget.as_deref() == Some(WAITING) {
        let mut dropped = 0;
        for m in listed()? {
            if m.agent == crate::store::RETOLD_CANDIDATE {
                client.delete(&format!("/api/memories/{}", encode(&m.id)))?;
                dropped += 1;
            }
        }
        match dropped {
            0 => writeln!(out, "nothing is waiting")?,
            n => writeln!(
                out,
                "forgotten: {n} waiting, in every project; what is pinned stays\n\
                 none of them comes back however often you say it"
            )?,
        }
        return Ok(out);
    }
    if let Some(id) = forget {
        let m = rule(&id)?;
        client.delete(&format!("/api/memories/{}", encode(&id)))?;
        writeln!(out, "forgotten: {}", m.content)?;
        writeln!(
            out,
            "it does not come back however often you say it; `delias forget {id} --hard` \
             deletes it, after which it can be noticed anew"
        )?;
        return Ok(out);
    }

    let all = listed()?;
    let (pins, waiting): (Vec<_>, Vec<_>) =
        all.iter().partition(|m| m.agent == crate::store::RETOLD);
    if all.is_empty() {
        writeln!(
            out,
            "no rules yet: one appears when you tell your agent the same thing twice"
        )?;
        return Ok(out);
    }
    let now = crate::store::now();
    let line = |m: &Memory| {
        let age = (now - m.said_at.unwrap_or(m.created_at)).max(0);
        let age = match age {
            a if a < 3600 => format!("{}m", a / 60),
            a if a < 86_400 => format!("{}h", a / 3600),
            a => format!("{}d", a / 86_400),
        };
        let project = m
            .project
            .as_deref()
            .and_then(|p| p.rsplit('/').next())
            .unwrap_or("—");
        format!("  {}  {age:>4}  {project}  {}\n", m.id, m.content)
    };
    if !pins.is_empty() {
        writeln!(
            out,
            "Pinned — shown at every session start of their project:"
        )?;
        pins.iter().for_each(|m| out.push_str(&line(m)));
    }
    if !waiting.is_empty() {
        if !pins.is_empty() {
            writeln!(out)?;
        }
        writeln!(
            out,
            "Waiting for you — `{}` shows one, `{}` drops it, `{}` drops them all:",
            say("pin <id>", "delias rules --pin <id>"),
            say("forget <id>", "delias rules forget <id>"),
            say("forget waiting", "delias rules forget waiting")
        )?;
        waiting.iter().for_each(|m| out.push_str(&line(m)));
    }
    Ok(out)
}

pub fn discard(config: &Config, session: &str) -> Result<()> {
    let out = client(config)?.delete(&format!("/api/sessions/{}", encode(session)))?;
    println!(
        "· forgot {} memories from session {}, and deleted what was kept of its conversation",
        out["forgotten"],
        out["session"].as_str().unwrap_or(session)
    );
    if out["restored"].as_u64().unwrap_or(0) > 0 {
        println!("  {} it had replaced are current again", out["restored"]);
    }
    Ok(())
}

/// Put one session in a mode: `personal`, `work` or `off`. Without an id,
/// the agent's session this runs in, else the newest in this folder, said.
pub fn session(config: &Config, mode: &str, session: Option<String>) -> Result<()> {
    let client = client(config)?;
    let session = match session {
        Some(id) => id,
        None => match agent_session() {
            Some(id) => {
                println!("· this agent's session, {id}");
                id
            }
            None => {
                let cwd = std::env::current_dir()?.display().to_string();
                let found = client.get(&format!("/api/sessions/latest?cwd={}", encode(&cwd)))?;
                let id = found["session"].as_str().unwrap_or_default().to_string();
                println!(
                    "· the newest session in this folder: {id} ({}, last message {} min ago)",
                    found["agent"].as_str().unwrap_or_default(),
                    found["idle_secs"].as_u64().unwrap_or(0) / 60
                );
                id
            }
        },
    };
    let out = client.post(
        &format!("/api/sessions/{}/mode", encode(&session)),
        &json!({ "mode": mode }),
    )?;
    println!(
        "· {} ({})",
        out["line"].as_str().unwrap_or_default(),
        out["session"].as_str().unwrap_or(&session)
    );
    println!("  what it saved before keeps its label; `delias move <id> work|personal` moves one");
    Ok(())
}

/// Register the MCP server with Claude Code. Prefers the `claude` CLI (it owns
/// its config format); falls back to editing ~/.claude.json in place.
pub fn install(config: &Config, after_update: bool) -> Result<()> {
    let exe = std::env::current_exe()?;
    let exe = crate::rename::settle_binary(exe.canonicalize().unwrap_or(exe));
    let exe = exe.to_string_lossy().to_string();
    let path = Config::claude_json_path();
    // No entry at all, as opposed to one pointing at an old path: the server
    // was not there, so sessions opened since an earlier install had no tool,
    // whatever greeting the store remembers from before (see below).
    // Codex is asked too: a greeting may have come from there, and its
    // sessions lean on the store-wide flag alone.
    let was_missing = !has_mcp_entry(&path)?
        && !std::fs::read_to_string(Config::codex_home().join("config.toml")).is_ok_and(|t| {
            t.contains("[mcp_servers.delias]")
                || t.contains(&format!("[mcp_servers.{}]", crate::rename::OLD))
        });

    if registered_with(&path, &exe)? {
        println!("· MCP server already registered");
    } else if !has_mcp_entry(&path)? && register_via_cli(&exe) {
        println!("· registered MCP server via `claude mcp add`");
    } else {
        register_via_json(&path, &exe)?;
        println!("· registered MCP server in {}", path.display());
    }

    let hooks = Config::claude_settings_path();
    match install_hooks(&hooks, &exe)? {
        0 => println!("· hooks already registered"),
        n => println!("· registered {n} hooks in {}", hooks.display()),
    }
    match install_commands(&Config::claude_dir())?.as_slice() {
        [] => println!(
            "· {} already there",
            command_names(&COMMANDS.map(|(name, ..)| name))
        ),
        written => println!("· wrote {} (new sessions)", command_names(written)),
    }
    let indicator = (!config.claude_indicator_off())
        .then(|| install_indicator(&Config::claude_dir(), &config.base_url()))
        .transpose()?;
    match indicator {
        None => println!(
            "· status line indicator left out, as you chose (delias setup --claude-indicator \
             true puts it back)"
        ),
        Some(0) => println!("· status line indicator already there"),
        _ => println!(
            "· added a status line row in Claude Code, `◆ delias personal · found · saved` (❖ work, ◇ off, ◌ down) (new sessions)"
        ),
    }
    match rename_permission_rules() {
        0 => {}
        n => println!("· renamed {n} permission rule(s) for the old tools to mcp__delias"),
    }
    if let Some(desktop) = desktop_config_path() {
        match register_desktop(&desktop, &exe) {
            Ok(false) => println!("· Claude Desktop chat: MCP server already registered"),
            Ok(true) => println!(
                "· registered MCP server for Claude Desktop chat — quit and reopen the app to use it"
            ),
            Err(e) => println!("· Claude Desktop chat: not registered: {e:#}"),
        }
    }
    // The daemon first: it knows whether the agent-writes mode is on, which
    // decides how Codex is registered. Codex is registered even if it failed
    // to start — with the mode unknown, its remember table left as it is.
    //
    // Bounced, not merely started: a daemon left from the version before this
    // install goes on running that version, and answers for its settings. An
    // install that asked it would register Codex for a mode the user is no
    // longer in, and say so on screen.
    let client = ApiClient::new(config);
    // Asked while it can still answer: the next one starts without what is
    // missing just now.
    let ran_on = client.get("/api/status").unwrap_or_default()["extraction"]["provider"].take();
    stop_daemon(config, &client);
    // While the daemon is down, so nothing greets in between. Only a store
    // that exists: a fresh one has no greeting to forget.
    if was_missing
        && config.db_path().exists()
        && let Ok(store) = crate::store::Store::open(&config.db_path())
    {
        crate::watcher::forget_first_greeting(&store).ok();
    }
    let daemon = client.ensure_daemon();
    // Which may have moved the home of an install from before the rename.
    let config = &Config::load();
    // Held like the local model below: a choice that could not be saved is
    // reported, and what is left of the install is still done.
    let settled = settle_compute(config, &client, ran_on.as_str());
    let writes = agent_writes_on(config);
    let codex = install_codex(config, &exe, writes)?;
    daemon?;
    println!("· daemon running on {}", config.base_url());
    // Held like history below: optional, and must not skip what follows.
    let local = offer_local_embeddings(&client);
    let (compute, note) = match &settled {
        Ok(settled) => settled.clone(),
        Err(_) => (crate::llm::Compute::None, None),
    };
    let settled = settled.map(drop);
    if after_update {
        println!(
            "\n· updated to {}. Agent sessions open now keep the old version until restarted.",
            env!("CARGO_PKG_VERSION")
        );
        if let Some(said) = note.or(through_claude_code(config, &compute, None)) {
            println!("{said}");
        }
        return settled.and(local);
    }
    if codex {
        println!(
            "\nCodex asks about Delias's hooks at its next start: choose Review hooks or \
             Trust all and continue."
        );
    }
    // Said out loud, and not only to the user with no model: the mode spends
    // the agent's own tokens and, in Codex, changes what it may do unasked.
    if writes != Some(false) {
        println!("\nYour agent is asked to save what matters, once per portion of a session.");
        if codex {
            println!("So its remember tool saves without a prompt; forget still asks.");
        }
        println!("To stop it being asked:  delias setup --agent-writes false");
    }
    match (&compute, through_claude_code(config, &compute, None)) {
        (crate::llm::Compute::None, _) => {
            println!("\nOne thing left — extraction needs a model:\n");
            if let Some(note) = note {
                println!("{note}\n");
            }
            print_choices(writes != Some(false));
        }
        (_, Some(said)) => println!("\n{said}"),
        (found, None) => {
            println!("\n· extraction ready via {}", found.label());
            if let Some(note) = note {
                println!("{note}");
            }
        }
    }

    // Before the last word, because it is the step that uses everything
    // above: the daemon has to be up and the model chosen before there is
    // any point offering to distil what is already on disk.
    // Held rather than propagated: the banner below is the one step that is
    // not optional, and offering to distil history is. Letting the optional
    // one's error skip the necessary one leaves the user on a machine where
    // the hooks are registered, the tools are not, and nothing has said so.
    let history = offer_history(config, &compute);

    // And this is the last word, under everything else, because it is the
    // one step that is not optional. A hook reaches a session that is
    // already open; the tools do not, and arrive only with a new one. Until
    // the agent is restarted it cannot save a thing — and it used to be told
    // so in the middle, with two screens of choices printed over the top.
    println!("\n─────────────────────────────────────────────────────────────");
    println!("Restart your agent before you carry on.");
    println!("Until you do, it cannot call remember, recall or Delias's other tools,");
    println!("and nothing it works on can be saved. Sessions are captured");
    println!("either way, so nothing said meanwhile is lost.");
    println!("─────────────────────────────────────────────────────────────\n");
    settled.and(history).and(local)
}

/// What extracts now, and what to tell a user for whom nothing does. The one
/// place the user's Claude Code is chosen without being asked for: by
/// `install` and plain `setup`, where nothing else is found, it is signed in
/// to a plan, and nobody turned it off. Saved, so that the daemon need not
/// choose: one that starts while Claude Code is signed out, slow or too old
/// has it all the same, and waits. The daemon is then started over with it.
///
/// The store is not opened here but asked about: a second process opening it
/// beside a daemon that is migrating it can leave it unopenable.
///
/// `ran_on`: what the daemon before this one extracted with.
///
/// Known limit: one from before `compute_found` that was not running, did not
/// answer, or had itself started without its model leaves nothing to ask. Claude Code is
/// then chosen over a local model that is down or a key this shell lacks.
fn settle_compute(
    config: &Config,
    client: &ApiClient,
    ran_on: Option<&str>,
) -> Result<(crate::llm::Compute, Option<String>)> {
    use crate::claude_code::{DEFAULT_MODEL, LOGIN_DEADLINE, Why, usable};
    use crate::llm::Compute;

    let unreadable = config.unreadable_compute().then(|| unreadable(config));
    let found = Compute::detect(config);
    if found != Compute::None {
        return Ok((found, unreadable));
    }
    // Not saved, or it would have been found.
    if let Some(was) = ran_on.filter(|was| !was.starts_with("Claude Code")) {
        client
            .post("/api/compute-found", &json!({ "provider": was }))
            .context("keeping what extraction ran on")?;
    }
    if unreadable.is_some() || config.claude_code() == Some(false) {
        return Ok((Compute::None, unreadable));
    }
    let Ok(mut status) = client.get("/api/status") else {
        return Ok((
            Compute::None,
            Some("The daemon did not answer, so no model was chosen: run `delias setup`.".into()),
        ));
    };
    let extraction = status["extraction"].take();
    if extraction["provider"].is_string() {
        // A key or a local model of the daemon's that this shell does not see.
        return Ok((Compute::None, None));
    }
    // A local model that is down, or a key this shell does not have, is not
    // the same as none: whoever extracts with one may have meant their
    // sessions to go nowhere else.
    if let Some(was) = extraction["last_found"].as_str() {
        return Ok((
            Compute::None,
            Some(format!(
                "Extraction last ran on {was}, which is not here now. Start it, or export its\n\
                 key, and run `delias setup`. To use your Claude Code instead:\n\
                 delias setup --claude-code"
            )),
        ));
    }
    let asked_for = config.claude_code() == Some(true);
    match usable(&config.home, asked_for, LOGIN_DEADLINE) {
        Ok(_) => {}
        // Signing in is the first of the choices already.
        Err(Why::SignedOut | Why::Missing) => return Ok((Compute::None, None)),
        Err(why) => return Ok((Compute::None, Some(why.reason().into()))),
    }
    let compute = Compute::ClaudeCode {
        model: DEFAULT_MODEL.into(),
    };
    config
        .save_claude_code(&compute, false, std::io::stdin().is_terminal())
        .context("choosing your Claude Code for extraction")?;
    stop_daemon(config, client);
    client.ensure_daemon()?;
    Ok((compute, None))
}

/// For a config file whose `extraction` nobody can read.
fn unreadable(config: &Config) -> String {
    format!(
        "{} says what extracts in a way Delias cannot read (\"extraction\"), so nothing was\n\
         chosen in its place. Correct it there, or replace it: delias setup --key <KEY>",
        config.config_path().display()
    )
}

/// What a lot of calls did to one plan, for a question that has to be
/// answered before any of them is made. README, "What it costs".
const PLAN_MEASURED: &str = "166 calls moved a Team plan's five-hour window from 36% to 38%; \
                             a smaller plan moves more";

/// What extracting through Claude Code means for whoever pays for it, or why
/// it waits, and how to stop it; `None` when something else extracts. `held`
/// is what the daemon said about waiting, which the login alone may not tell.
fn through_claude_code(
    config: &Config,
    compute: &crate::llm::Compute,
    held: Option<String>,
) -> Option<String> {
    let crate::llm::Compute::ClaudeCode { model } = compute else {
        return None;
    };
    use crate::claude_code::{LOGIN_DEADLINE, Login, usable};
    // One login for everything Delias follows, whichever account a session
    // itself ran on.
    let codex = std::fs::read_to_string(Config::codex_home().join("hooks.json"))
        .is_ok_and(|t| t.contains("delias"));
    let sessions = match codex {
        true => "sessions, Codex's too,",
        false => "sessions",
    };
    let asked_for = config.claude_code() == Some(true);
    let login = usable(&config.home, asked_for, LOGIN_DEADLINE);
    let held = match &login {
        Err(why) => Some(format!("For now it waits: {}", why.reason())),
        Ok(_) => held,
    };
    let mut said = match held {
        Some(held) => format!(
            "· Delias is set to read your {sessions} through your own Claude Code ({model}).\n  \
             {held}."
        ),
        None => format!(
            "· Delias reads your {sessions} through your own Claude Code ({model}). {}.",
            match login {
                Ok(Login::Billed) =>
                    "It is signed in\n  with a key or an account that may be billed per call, so \
                     each call may cost money",
                _ =>
                    "It spends your\n  Claude plan's limits, and stops at 80% of them until they \
                     reset",
            }
        ),
    };
    if asked_for {
        said += "\n  You said yes to more than a plan: it is used also when it is signed in with a \
                 key\n  billed per call, and also when it does not say how much of the plan is used.";
    }
    Some(said + "\n  To turn it off: delias setup --claude-code false")
}

/// Everything other memory tools do only going forward, Delias can also do
/// backwards: the transcripts are already on this machine. That is the whole
/// difference between a first session that knows the project and one that is
/// empty — so it is worth asking properly rather than doing it silently.
fn offer_history(config: &Config, compute: &crate::llm::Compute) -> Result<()> {
    let (sessions, bytes) = crate::watcher::history_size();
    if sessions == 0 {
        return Ok(());
    }

    println!(
        "· found {sessions} earlier session(s) already on this machine ({})",
        human_size(bytes)
    );
    // Before counting: with nobody to ask — the plugin installs from a hook —
    // reading every transcript for a number nobody answers is only a wait.
    if !std::io::stdin().is_terminal() {
        println!("  Not a terminal, so nothing from before is read. To distil it later:");
        println!("    delias history\n");
        return Ok(());
    }

    println!("\n  Delias can distil them now, so your next session starts knowing your");
    println!("  projects instead of starting empty. Counting what that would take…");
    let calls = crate::watcher::history_calls();
    if matches!(compute, crate::llm::Compute::ClaudeCode { .. }) {
        println!(
            "  About {calls} calls through your Claude Code, against your Claude plan's limits, or"
        );
        println!("  billed one by one if it is signed in with a key.");
        println!("  Measured once: {PLAN_MEASURED}.");
        println!("  Past 80% of a limit Delias stops, and goes on once it resets.\n");
    } else {
        // Half README's per-call figure: a history is a backlog, and a
        // backlog goes out through the batch API where the key has one.
        println!(
            "  About {calls} calls: ${:.2} on Anthropic's default model at batch (half) price,",
            calls as f64 * 0.0038 / 2.0
        );
        println!("  a tenth of that on OpenAI's, nothing on Google's free tier — and nothing at");
        println!("  all until a model is connected, since without one the queue simply waits.\n");
    }

    if !confirm("  Distil these past sessions?")? {
        println!("\n· leaving history alone; new sessions are captured from here on");
        println!("  Changed your mind later:  delias history\n");
        set_history(config, false)?;
        return Ok(());
    }
    set_history(config, true)?;
    Ok(())
}

/// Distil transcripts that pre-date the install. Also the way to decline
/// later, which matters because `--forward` is how someone undoes a yes.
pub fn history(config: &Config, forward: bool) -> Result<()> {
    if forward {
        set_history(config, false)?;
        println!("· history left alone; new sessions are captured from here on");
        return Ok(());
    }
    let (sessions, bytes) = crate::watcher::history_size();
    if sessions == 0 {
        println!("no earlier sessions found");
        return Ok(());
    }
    println!("· {sessions} earlier session(s), {}", human_size(bytes));
    set_history(config, true)
}

fn set_history(config: &Config, distil: bool) -> Result<()> {
    let client = ApiClient::new(config);
    client.ensure_daemon()?;
    // Distilling reads every transcript before it answers: minutes on a
    // long history, where the usual five seconds gave up and reported an
    // error for work that went on to finish.
    let out = client.post_within(
        "/api/history",
        &json!({ "distil": distil }),
        Duration::from_secs(600),
    )?;
    if !distil {
        return Ok(());
    }
    let queued = out["queued"].as_u64().unwrap_or(0);
    println!("\n· queued {queued} entries from your history");

    match crate::llm::Compute::detect(config) {
        crate::llm::Compute::None => {
            println!("  Nothing is distilled until a model is connected — the queue waits.");
            println!("  Connect one with `delias setup`.\n");
            Ok(())
        }
        found => {
            println!("  Distilling via {}.\n", found.label());
            watch_first_memories(&client)
        }
    }
}

/// How long to stand and watch before handing the terminal back. Long enough
/// for the first batches to land, short enough that nobody feels trapped.
const FIRST_LOOK: Duration = Duration::from_secs(45);

/// The point of distilling history is that the value shows up immediately
/// rather than in three days. So show it: wait for the first memories and
/// print them, instead of saying "done" and leaving the person to find out
/// for themselves whether anything happened.
fn watch_first_memories(client: &ApiClient) -> Result<()> {
    let deadline = Instant::now() + FIRST_LOOK;
    let tty = std::io::stdout().is_terminal();
    let mut total = 0;
    let mut batched = 0;

    while Instant::now() < deadline {
        let status = client.get("/api/status")?;
        total = status["memories"]["total"].as_u64().unwrap_or(0);
        // History is exactly the queue deep enough to go out as one batch,
        // so on this path most of the work is usually here and not in
        // `queued`. Counting only the latter would read as "all done".
        batched = status["jobs"]["batched"].as_u64().unwrap_or(0);
        let left = status["jobs"]["queued"].as_u64().unwrap_or(0) + batched;

        if tty {
            use std::io::Write;
            print!("\r  {left} portion(s) left · {total} memories so far   ");
            std::io::stdout().flush().ok();
        }
        // Three is enough to prove it works. Waiting for all of them would
        // hold the terminal for several minutes — and a queue that has gone
        // out as a batch has nothing to show for the next hour, so there is
        // nothing to wait for at all.
        if total >= 3 || left == 0 || batched > 0 {
            break;
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    if tty {
        print!("\r{:60}\r", "");
    }

    if total == 0 {
        if batched > 0 {
            println!(
                "  {batched} portion(s) went out as one batch, at half the price of asking\n\
                 \x20 one at a time. They come back within the day, usually within the\n\
                 \x20 hour; `delias list` will show them as they land.\n"
            );
        } else {
            // True whether the calls are still running or the filter found
            // nothing worth keeping, and we cannot tell those apart here.
            println!(
                "  Nothing has landed yet — `delias list` will show memories as they appear.\n"
            );
        }
        return Ok(());
    }

    println!("Here is some of what it already knows about you:\n");
    if let Some(rows) = client.get("/api/memories?limit=5")?.as_array() {
        for m in rows {
            if let Some(text) = m["content"].as_str() {
                println!("  · {text}");
            }
        }
    }
    if batched > 0 {
        println!(
            "\n{batched} more portion(s) went out as one batch, at half price; they come back"
        );
        println!("within the day, usually within the hour.");
    }
    println!("\nThe rest keeps distilling in the background. `delias list` shows everything,");
    println!("`delias dashboard` lets you correct or delete any of it.\n");
    Ok(())
}

/// "0.0 MB" for a real 27 KB of transcripts reads as "nothing there".
fn human_size(bytes: u64) -> String {
    match bytes {
        0..=1023 => format!("{bytes} bytes"),
        1024..=1_048_575 => format!("{:.0} KB", bytes as f64 / 1024.0),
        _ => format!("{:.1} MB", bytes as f64 / 1_048_576.0),
    }
}

/// Meta key: doctor has said once how the store is encrypted and how to keep
/// a copy of its key.
const ENCRYPTION_TOLD: &str = "encryption_told";

/// Doctor's lines on encryption: whether the store is, where its key is
/// (with how to keep a copy, the first time), and every unencrypted copy of
/// a store left in the data directory. Returns the problems found.
/// `check_only`: whether, not where the key is: finding out means reaching
/// for the key, and the line lands in an agent's transcript.
fn encryption(config: &Config, check_only: bool) -> usize {
    let db = config.db_path();
    let mut problems = 0;
    if crate::encrypt::is_plaintext(&db) {
        problems += 1;
        println!(
            "· encryption     {} is not encrypted yet; the daemon encrypts it when it starts \
             with nothing else holding it open, and its log says why if it could not",
            db.display()
        );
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
    let mut copies: Vec<_> = std::fs::read_dir(&config.home)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            !crate::encrypt::holds_store(p, &db)
                && p.file_name().is_some_and(|n| n != crate::rename::BACKUP)
                && crate::encrypt::is_plaintext(p)
        })
        .collect();
    copies.sort();
    for copy in copies {
        println!(
            "· plaintext copy {} holds memory unencrypted; delete it once you no longer need it",
            copy.display()
        );
    }
    problems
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
    let mut problems = 0;
    let mut fixed = 0;

    let exe = std::env::current_exe()?;
    let exe = exe.canonicalize().unwrap_or(exe);
    let exe = exe.to_string_lossy().to_string();

    let old_names = crate::rename::old_vars_in_use();
    if !old_names.is_empty() {
        println!(
            "· old names      {} still set — they work until the next release; rename them DELIAS_*",
            old_names.join(", ")
        );
    }

    let client = ApiClient::new(config);
    match client.healthy() {
        true => println!("· daemon         running on {}", config.base_url()),
        false if check_only => {
            problems += 1;
            println!("· daemon         not running");
        }
        false => {
            problems += 1;
            match client.ensure_daemon() {
                Ok(()) => {
                    fixed += 1;
                    println!("· daemon         was not running — started");
                }
                Err(e) => println!("· daemon         cannot start: {e}"),
            }
        }
    }
    // After the daemon, which is what carries an old store over.
    let home = Config::load().home;
    let backup = home.join(crate::rename::BACKUP);
    if backup.exists() && !crate::encrypt::holds_store(&backup, &config.db_path()) {
        println!(
            "· old store      {} is a full copy from before the rename, forgotten and discarded \
             memories included, and not encrypted; delete it once everything works",
            backup.display()
        );
    }
    problems += encryption(config, check_only);
    let base = crate::config::var_os("DELIAS_HOME")
        .is_none()
        .then(dirs::home_dir)
        .flatten();
    if let Some(left) = crate::rename::stranded(&home, base.as_deref()) {
        problems += 1;
        println!(
            "· old store      {} is never read — the store in use is in {}; move what you need, \
             then remove it",
            left.display(),
            home.display()
        );
    }

    if check_only {
        println!(
            "· setup          not checked from inside a session: `delias doctor` in a \
             terminal checks and repairs the MCP entry, hooks and commands"
        );
    } else {
        let mcp = Config::claude_json_path();
        if registered_with(&mcp, &exe).unwrap_or(false) {
            println!("· mcp server     registered");
        } else {
            problems += 1;
            let listed = has_mcp_entry(&mcp).unwrap_or(false);
            if (!listed && register_via_cli(&exe)) || register_via_json(&mcp, &exe).is_ok() {
                fixed += 1;
                println!("· mcp server     was missing or stale — re-registered");
            } else {
                println!(
                    "· mcp server     could not be registered in {}",
                    mcp.display()
                );
            }
        }

        if let Some(desktop) = desktop_config_path() {
            match register_desktop(&desktop, &exe) {
                Ok(false) => println!("· desktop chat   registered"),
                Ok(true) => {
                    problems += 1;
                    fixed += 1;
                    println!(
                        "· desktop chat   was missing or stale — re-registered; reopen the app"
                    );
                }
                Err(e) => {
                    problems += 1;
                    println!("· desktop chat   could not be registered: {e:#}");
                }
            }
        }

        let hooks_path = Config::claude_settings_path();
        match install_hooks(&hooks_path, &exe)? {
            0 => println!("· hooks          registered"),
            n => {
                problems += 1;
                fixed += 1;
                println!("· hooks          {n} needed repair — fixed");
            }
        }
        match install_commands(&Config::claude_dir())?.as_slice() {
            [] => println!(
                "· commands       {}",
                command_names(&COMMANDS.map(|(name, ..)| name))
            ),
            written => {
                problems += 1;
                fixed += 1;
                println!(
                    "· commands       {} needed repair — fixed",
                    command_names(written)
                );
            }
        }
        let indicator = (!config.claude_indicator_off())
            .then(|| install_indicator(&Config::claude_dir(), &config.base_url()))
            .transpose()?;
        match indicator {
            None => println!(
                "· indicator      off, as you chose — delias setup --claude-indicator true puts it back"
            ),
            Some(0) => println!("· indicator      in Claude Code's status line"),
            _ => {
                problems += 1;
                fixed += 1;
                println!("· indicator      was missing or stale — rewritten (new sessions)");
            }
        }
        if let n @ 1.. = rename_permission_rules() {
            problems += 1;
            fixed += 1;
            println!("· permissions    {n} rule(s) for the old tools renamed to mcp__delias");
        }
    }
    // Reported, not only acted on: the mode spends the agent's own tokens,
    // and it is what decides whether Codex's remember asks before saving.
    let writes = agent_writes_on(config);
    let codex = Config::codex_home();
    match writes {
        Some(true) if !mcp_reached(config) => {
            problems += 1;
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
    if codex.is_dir() && !check_only {
        let server = register_codex_mcp(&codex.join("config.toml"), &exe, writes)?;
        let hooks = install_hooks(&codex.join("hooks.json"), &exe)? > 0;
        if server || hooks {
            problems += 1;
            fixed += 1;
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
        match codex_footer_default(config, &codex)? {
            Footer::Shown => {
                problems += 1;
                fixed += 1;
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
    }

    // Bound rather than detected twice: with no key in the environment this
    // probes every local runtime's port, and doctor would pay for it once per
    // line that wanted the answer.
    let compute = crate::llm::Compute::detect(config);
    // What the running daemon extracts with, which is what matters, and what
    // its calls ran into. Detecting finds only what it would start with now.
    let running = client.get("/api/status").unwrap_or_default()["extraction"].take();
    let has_model = running["provider"].is_string();
    match (&compute, running["provider"].as_str()) {
        (_, Some(provider)) if running["ready"] == false => {
            let until = running["paused_until"].as_i64();
            // A limit resets by itself; everything else needs the user.
            problems += usize::from(until.is_none());
            println!(
                "· extraction     {provider} — waiting{}: {}",
                until.map_or(String::new(), |t| format!(" until {}", iso(t))),
                running["reason"].as_str().unwrap_or_default()
            );
        }
        (crate::llm::Compute::None, None) => {
            problems += 1;
            println!("· extraction     no model connected — run `delias setup`");
        }
        // No daemon to ask: what it would start with.
        (found, None) if running.is_null() => println!("· extraction     {}", found.label()),
        (found, None) => {
            problems += 1;
            println!(
                "· extraction     no model connected; {} is here since the daemon started — run \
                 `delias setup` to use it",
                found.label()
            );
        }
        (crate::llm::Compute::ClaudeCode { .. }, Some(provider)) if provider == compute.label() => {
            println!(
                "· extraction     {provider} — your own Claude Code, on its login and its \
                 limits; to turn it off: delias setup --claude-code false"
            )
        }
        (_, Some(provider)) => println!("· extraction     {provider}"),
    }
    print_steering(config, has_model);
    if let Ok(status) = client.get("/api/status") {
        let secs = |key: &str, default: u64| {
            let ms = status[key].as_u64().unwrap_or(default);
            format!("{}", ms as f64 / 1000.0)
        };
        match status["brief"].as_str() {
            Some("model") => println!(
                "· first message  a brief your extraction model writes, one call per session \
                 start and compaction; one not ready within {} s follows at the agent's next \
                 step — to turn it off: delias setup --brief false",
                secs("brief_budget_ms", 1500)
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
        let u = &status["updates"];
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

    // Everything below needs the store, which belongs to the daemon.
    let Ok(report) = client.post("/api/doctor", &json!({ "repair": !check_only })) else {
        println!("\nCould not reach the daemon for the rest of the checks.");
        return Ok(());
    };

    let idx = &report["index"];
    let (active, indexed) = (idx["active"].as_i64(), idx["indexed"].as_i64());
    match idx["repaired"].as_i64() {
        Some(n) => {
            problems += 1;
            fixed += 1;
            println!(
                "· search index   {} of {} memories were missing — rebuilt ({n} indexed)",
                active.unwrap_or(0) - indexed.unwrap_or(0),
                active.unwrap_or(0)
            );
        }
        None if active != indexed => {
            problems += 1;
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

    let sem = &report["semantic"];
    let local = client
        .get("/api/status")
        .ok()
        .and_then(|s| s["local_embeddings"].as_str().map(str::to_string))
        .unwrap_or_default();
    if let (Some(e), Some(t)) = (sem["embedded"].as_i64(), sem["total"].as_i64()) {
        let line = match (e, t, local.as_str()) {
            (_, _, "downloading") => {
                "local model downloading in the background; keyword-only until it is in".to_string()
            }
            (_, _, l) if l.starts_with("failed") => {
                problems += 1;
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

    let archive = &report["archive"];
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

    let rules = &report["rules"];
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

    let cur = &report["cursors"];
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

    if crate::watcher::history_size().0 > 0 {
        let paused = client
            .get("/api/status")
            .map(|s| s["capture_paused"].as_bool().unwrap_or(false))
            .unwrap_or(false);
        if paused {
            println!("· capture        PAUSED — nothing is being remembered (`delias resume`)");
        }
    }

    // What the daemon has been complaining about, if anything. The file is
    // where its stderr goes; the last warnings are the part worth a glance.
    let log = config.log_path();
    if let Ok(text) = std::fs::read_to_string(&log) {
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

    println!();
    match (problems, fixed) {
        (0, _) => println!("Everything checks out."),
        (p, _) if check_only => println!(
            "{p} problem(s), listed above; `delias doctor` in a terminal repairs what it can."
        ),
        (p, f) if p == f => println!("Fixed {f} problem(s). Nothing left to do."),
        (p, f) => println!("Fixed {f} of {p} problem(s); the rest are listed above."),
    }
    Ok(())
}

/// Turn the local embedding model on or off. The daemon does the work —
/// it is the only writer of the model's directory — so this asks it, and
/// when turning on, watches until the model is in or has failed.
pub fn local_embeddings(config: &Config, on: bool) -> Result<()> {
    let client = client(config)?;
    let body = json!({ "on": on });
    if !on {
        let mut out = client.post("/api/local-embeddings", &body)?;
        if out["restart"].as_bool() == Some(true) {
            // Loaded in this daemon, so in use: the files go once it is not.
            restart_daemon(config, &crate::llm::Compute::None);
            out = client.post("/api/local-embeddings", &body)?;
        }
        if out["stopping"].as_bool() == Some(true) {
            println!("· local embeddings off; the download in progress stops and is deleted");
        } else {
            match out["removed"].as_u64().unwrap_or(0) {
                0 => println!("· local embeddings off; nothing was on disk"),
                n => println!(
                    "· local embeddings off; removed the model ({})",
                    human_size(n)
                ),
            }
        }
        println!("  Recall is keyword-only unless your provider makes vectors.");
        println!("  To turn it back on:  delias setup --local-embeddings");
        return Ok(());
    }

    let mut status = client.post("/api/local-embeddings", &body)?["status"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let started = Instant::now();
    let mut said = false;
    loop {
        match status.as_str() {
            "not_needed" => {
                println!("· your provider makes vectors itself; there is nothing to download");
                return Ok(());
            }
            "ready" => {
                if said {
                    println!();
                }
                println!(
                    "· local embeddings ready; what is stored is vectorised in the background"
                );
                return Ok(());
            }
            s if s.starts_with("failed") => {
                if said {
                    println!();
                }
                anyhow::bail!(
                    "local embeddings {s}\n  To try again:  delias setup --local-embeddings"
                );
            }
            _ => {
                use std::io::Write;
                if !said {
                    println!("  {LOCAL_MODEL_SIZES}");
                    println!("  Ctrl-C leaves it downloading in the background.");
                    said = true;
                }
                print!("\r· downloading… {}s", started.elapsed().as_secs());
                std::io::stdout().flush()?;
                std::thread::sleep(Duration::from_secs(1));
            }
        }
        status = client.get("/api/status")?["local_embeddings"]
            .as_str()
            .unwrap_or_default()
            .to_string();
    }
}

const LOCAL_MODEL_SIZES: &str = "multilingual-e5-small: 471 MB downloaded once, 235 MB kept, \
     ~140 MB of memory while in use";

/// The local model, where nothing else can make vectors and nobody has said
/// yes or no yet: one line, a question with yes as the default in a
/// terminal, and yes without one. Said once — after that the store knows.
fn offer_local_embeddings(client: &ApiClient) -> Result<()> {
    let Ok(status) = client.get("/api/status") else {
        return Ok(());
    };
    match status["local_embeddings"].as_str().unwrap_or_default() {
        "unset" => {}
        "downloading" => {
            println!("· local embeddings downloading in the background");
            return Ok(());
        }
        s if s.starts_with("failed") => {
            println!("· local embeddings {s}");
            println!("  To try again:  delias setup --local-embeddings");
            return Ok(());
        }
        _ => return Ok(()),
    }
    println!(
        "\n· your provider makes no vectors, so recall by meaning downloads a local model in \
         the background\n  ({LOCAL_MODEL_SIZES}). To turn it off: delias setup --local-embeddings false"
    );
    let yes = !std::io::stdin().is_terminal() || confirm_yes("  Download it?")?;
    client.post("/api/local-embeddings", &json!({ "on": yes }))?;
    if !yes {
        println!("· left off; recall stays keyword-only. Later:  delias setup --local-embeddings");
    }
    Ok(())
}

/// Stop following transcripts, or start again.
pub fn capture(config: &Config, paused: bool) -> Result<()> {
    let client = ApiClient::new(config);
    client.ensure_daemon()?;
    print!("{}", capture_report(&client, paused, None)?);
    Ok(())
}

/// Pause or resume, and what `delias pause` / `resume` print; `chat` as in
/// `rules_report`.
pub fn capture_report(client: &ApiClient, paused: bool, chat: Option<&str>) -> Result<String> {
    client.post("/api/capture", &json!({ "paused": paused }))?;
    Ok(match paused {
        true => format!(
            "· capture paused — nothing said from here on is remembered\n  \
             Anything written while paused is skipped, not deferred.\n  Resume with: {}\n",
            chat.map_or("delias resume".to_string(), |p| format!("{p}resume"))
        ),
        false => "· capture resumed\n".to_string(),
    })
}

/// A yes/no question with "no" as the answer to a bare Enter.
fn confirm(question: &str) -> Result<bool> {
    use std::io::Write;
    print!("{question} [y/N] ");
    std::io::stdout().flush()?;
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    Ok(matches!(line.trim(), "y" | "Y" | "yes"))
}

/// A yes/no question with "yes" as the answer to a bare Enter.
fn confirm_yes(question: &str) -> Result<bool> {
    use std::io::Write;
    print!("{question} [Y/n] ");
    std::io::stdout().flush()?;
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    Ok(!matches!(line.trim(), "n" | "N" | "no"))
}

/// The commands Claude Code offers as `/delias:<name>`, from
/// `commands/delias/<name>.md`: name, description, the argument it takes, and
/// the body. The prompt hook settles the message before a model sees it
/// (`hook::Typed`); the body is for when the hook could not (no daemon), and
/// asks the agent to do the same another way.
const COMMANDS: [(&str, &str, &str, &str); 9] = [
    (
        "work",
        "Make this a work session in Delias",
        "",
        "Call the delias `session_mode` tool with mode work and say the line it returns.",
    ),
    (
        "personal",
        "Make this a personal session in Delias",
        "",
        "Call the delias `session_mode` tool with mode personal and say the line it returns.",
    ),
    (
        "off",
        "Make this a no-record session in Delias (reads memory, keeps nothing)",
        "",
        "Call the delias `session_mode` tool with mode off and say the line it returns.",
    ),
    (
        "rules",
        "Show Delias's rules, those pinned and those waiting for you, with ids",
        "",
        // Never the list itself: what the agent runs, it reads, and the list
        // holds candidates waiting from every mode and every project.
        "Delias could not answer this here. Tell the user to send `/delias:rules` on its own, \
         or to run `delias rules` in a terminal; do not run it yourself.",
    ),
    (
        "pin",
        "Pin a waiting Delias rule, by the id /delias:rules shows",
        "<id>",
        "Run `delias rules --pin $ARGUMENTS` in a shell and show its output as it is.",
    ),
    (
        "forget",
        "Drop a pinned or waiting Delias rule, by the id /delias:rules shows, or all waiting",
        "<id>|waiting",
        "Run `delias rules forget $ARGUMENTS` in a shell and show its output as it is.",
    ),
    (
        "pause",
        "Pause Delias, so nothing said from here on is remembered until you resume",
        "",
        "Run `delias pause` in a shell and show its output as it is.",
    ),
    (
        "resume",
        "Resume Delias remembering after a pause",
        "",
        "Run `delias resume` in a shell and show its output as it is.",
    ),
    (
        "doctor",
        "Check Delias and say what is wrong (repairs only from a terminal)",
        "",
        "Run `delias doctor --report` in a shell and show its output as it is.",
    ),
];

/// Commands as the lines install and doctor print name them.
fn command_names(names: &[&str]) -> String {
    format!("/delias:{}", names.join(", :"))
}

/// Write the commands under `claude_dir`, each only where it is missing or
/// not ours as written; nothing else in `commands/` is touched. Claude Code
/// reads them when a session starts. Returns the names of those written.
fn install_commands(claude_dir: &std::path::Path) -> Result<Vec<&'static str>> {
    let dir = claude_dir.join("commands").join("delias");
    let mut written = Vec::new();
    for (name, description, argument, body) in COMMANDS {
        let path = dir.join(format!("{name}.md"));
        let hint = match argument {
            "" => String::new(),
            a => format!("argument-hint: {a}\n"),
        };
        // Only the user runs these: the agent pausing every session, or
        // pinning a rule nobody approved, would go round the hook. A mode it
        // may choose when told to.
        let user_only = match crate::mode::Choice::parse(name) {
            Some(_) => "",
            None => "disable-model-invocation: true\n",
        };
        let body = format!("---\ndescription: {description}\n{hint}{user_only}---\n{body}\n");
        if std::fs::read_to_string(&path).is_ok_and(|b| b == body) {
            continue;
        }
        std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        std::fs::write(&path, body).with_context(|| format!("writing {}", path.display()))?;
        written.push(name);
    }
    Ok(written)
}

/// The line Claude Code keeps under the prompt (`❖ delias work · 2 found ·
/// 4 saved`, or `◌ delias down`): a mod that asks the daemon every two
/// seconds and adds a row under the user's own status line. Claude Code
/// loads a folder under `skills/` that holds a plugin manifest as a mod, with
/// no settings to edit, when a session starts.
const INDICATOR: [(&str, &str); 3] = [
    (
        ".claude-plugin/plugin.json",
        include_str!("../assets/indicator/.claude-plugin/plugin.json"),
    ),
    (
        "hooks/hooks.json",
        include_str!("../assets/indicator/hooks/hooks.json"),
    ),
    (
        "hooks/register.tsx",
        include_str!("../assets/indicator/hooks/register.tsx"),
    ),
];
/// Where the indicator lives under Claude Code's directory.
pub const INDICATOR_DIR: &str = "skills/delias-indicator";

/// Write the indicator under `claude_dir`, pointed at `base_url`, each file
/// only where it is missing or differs. Returns how many were written.
fn install_indicator(claude_dir: &std::path::Path, base_url: &str) -> Result<usize> {
    let dir = claude_dir.join(INDICATOR_DIR);
    let mut written = 0;
    for (name, body) in INDICATOR {
        let body = body.replace("http://127.0.0.1:5757", base_url);
        let path = dir.join(name);
        if std::fs::read_to_string(&path).is_ok_and(|b| b == body) {
            continue;
        }
        let parent = path.parent().unwrap_or(&dir);
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
        std::fs::write(&path, body).with_context(|| format!("writing {}", path.display()))?;
        written += 1;
    }
    Ok(written)
}

/// Put Delias's row in Claude Code, or take it out, and remember the choice,
/// so install and doctor never put it back after `false`.
pub fn claude_indicator(config: &Config, on: bool) -> Result<()> {
    let dir = Config::claude_dir();
    match on {
        true => {
            install_indicator(&dir, &config.base_url())?;
        }
        false => match std::fs::remove_dir_all(dir.join(INDICATOR_DIR)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        },
    }
    config.save_claude_indicator(on)?;
    match on {
        true => println!(
            "· Claude Code shows Delias's row under the prompt from its next session; \
             delias setup --claude-indicator false takes it out"
        ),
        false => println!(
            "· Delias's row is out of Claude Code from its next session; install and doctor \
             leave it that way"
        ),
    }
    Ok(())
}

/// Add our hook commands to `~/.claude/settings.json`, leaving every other hook
/// exactly as it was. Returns how many events were added, repointed or rid of
/// a duplicate.
fn install_hooks(path: &std::path::Path, exe: &str) -> Result<usize> {
    let mut root = read_json(path)?;
    if !root.is_object() {
        anyhow::bail!("{} is not a JSON object", path.display());
    }
    if !root["hooks"].is_null() && !root["hooks"].is_object() {
        anyhow::bail!(
            "\"hooks\" in {} is not an object; left as it is",
            path.display()
        );
    }
    let mut added = 0;

    for (event, _) in crate::hook::EVENTS {
        let v = &root["hooks"][event];
        if !v.is_null() && !v.is_array() {
            anyhow::bail!(
                "\"hooks.{event}\" in {} is not a list; left as it is",
                path.display()
            );
        }
    }
    for (event, subcommand) in crate::hook::EVENTS {
        // Ours is found by its subcommand and repointed where it stands, so a
        // moved binary is updated rather than duplicated, and the group it
        // sits in — a matcher, a user's hook beside it — stays as it was.
        // A later hook of ours that, once repointed, is the same command
        // under the same matcher as one already kept would run it twice, so
        // it goes, and its group with it when it was all the group held.
        // Anything else stays: a second profile's prefix, another matcher.
        let mut kept: Vec<(Option<serde_json::Value>, String)> = Vec::new();
        let mut changed = false;
        if let Some(groups) = root["hooks"].get_mut(event).and_then(|v| v.as_array_mut()) {
            groups.retain_mut(|g| {
                let matcher = g.get("matcher").cloned();
                // `get_mut`, not indexing: indexing a string or number panics,
                // and would turn a `null` group into an object.
                let Some(hooks) = g.get_mut("hooks").and_then(|h| h.as_array_mut()) else {
                    return true;
                };
                let before = hooks.len();
                hooks.retain_mut(|h| {
                    let Some(command) = h["command"]
                        .as_str()
                        .filter(|_| is_ours(h, subcommand, exe))
                    else {
                        return true;
                    };
                    let new = repoint(command, exe, subcommand);
                    let command = new.clone().unwrap_or_else(|| command.to_string());
                    if kept.iter().any(|(m, c)| *m == matcher && *c == command) {
                        changed = true;
                        return false;
                    }
                    if let Some(new) = new {
                        h["command"] = json!(new);
                        changed = true;
                    }
                    kept.push((matcher.clone(), command));
                    true
                });
                before == 0 || !hooks.is_empty()
            });
        }
        if kept.is_empty() {
            let mut groups = root["hooks"][event].as_array().cloned().unwrap_or_default();
            let command = format!("{exe} hook {subcommand}");
            groups.push(json!({ "hooks": [{ "type": "command", "command": command }] }));
            root["hooks"][event] = json!(groups);
        }
        if kept.is_empty() || changed {
            added += 1;
        }
    }

    if added > 0 {
        write_atomic(path, &root)?;
    }
    Ok(added)
}

/// Claude Code's user settings, both files, and the personal
/// `.claude/settings.local.json` of every project `.claude.json` lists,
/// where a "don't ask again" given in a project lands, with permission rules
/// for the old tools renamed (`rename::adopt_permission_rules`). A file that
/// is not JSON is left alone. Returns how many rules changed.
///
/// Known limit: a project's shared `.claude/settings.json` is checked in, so
/// it is not touched; docs/launch.md names the rules to rename by hand.
fn rename_permission_rules() -> usize {
    let dir = Config::claude_dir();
    let mut files = vec![dir.join("settings.json"), dir.join("settings.local.json")];
    if let Ok(config) = read_json(&Config::claude_json_path())
        && let Some(projects) = config["projects"].as_object()
    {
        files.extend(
            projects
                .keys()
                .map(std::path::Path::new)
                .filter(|p| p.is_dir())
                .map(|p| p.join(".claude").join("settings.local.json")),
        );
    }
    let mut changed = 0;
    for path in files {
        let Ok(mut root) = read_json(&path) else {
            continue;
        };
        let n = crate::rename::adopt_permission_rules(&mut root);
        if n > 0 && write_atomic(&path, &root).is_ok() {
            changed += n;
        }
    }
    changed
}

/// Whether a hook runs our `hook <subcommand>`: the word before it, quotes
/// aside, is `exe` or a program named `delias`. Only the name, not "delias"
/// anywhere: a user's `delias-notify.sh hook stop` is theirs, and treating
/// it as ours would repoint it at us. A wrapper (`bash -lc 'delias hook
/// stop'`) still counts, so it is not run twice by a hook added beside it.
fn is_ours(hook: &serde_json::Value, subcommand: &str, exe: &str) -> bool {
    let Some(command) = hook["command"].as_str() else {
        return false;
    };
    let Some(at) = command.find(&format!(" hook {subcommand}")) else {
        return false;
    };
    let program = command[..at]
        .rsplit(char::is_whitespace)
        .next()
        .unwrap_or("")
        .trim_matches(['"', '\'']);
    let name = program.rsplit(['/', '\\']).next().unwrap_or("");
    program == exe || name == "delias" || name == "delias.exe" || crate::rename::is_old_bin(name)
}

/// A hook command of ours, `[NAME=value ...] <binary> hook <subcommand>[...]`,
/// with only the binary pointed at `exe`. The leading assignments are the
/// user's — a second profile's `HOME=... DELIAS_PORT=...` is what sends the
/// hook to that profile's daemon — and so is anything after the subcommand.
/// `None` when it already points there, or when the binary is not one plain
/// word: a wrapper the user wrote around us is theirs to keep.
fn repoint(command: &str, exe: &str, subcommand: &str) -> Option<String> {
    let rest = after_assignments(command);
    let prefix = crate::rename::new_assignments(&command[..command.len() - rest.len()]);
    let at = rest.find(&format!(" hook {subcommand}"))?;
    let binary = &rest[..at];
    if binary.is_empty() || binary.contains(char::is_whitespace) {
        return None;
    }
    let new = format!("{prefix}{exe}{}", &rest[at..]);
    (new != command).then_some(new)
}

/// `command` past its leading `NAME=value` words, as a shell reads them: a
/// quoted value may hold spaces. The last word is the program, never an
/// assignment.
fn after_assignments(command: &str) -> &str {
    let mut rest = command.trim_start();
    loop {
        let mut quote = None;
        let end = rest
            .char_indices()
            .find(|&(_, c)| match quote {
                Some(q) => {
                    if c == q {
                        quote = None;
                    }
                    false
                }
                None if c == '\'' || c == '"' => {
                    quote = Some(c);
                    false
                }
                None => c.is_whitespace(),
            })
            .map_or(rest.len(), |(i, _)| i);
        let assigns = rest[..end].split_once('=').is_some_and(|(name, _)| {
            name.starts_with(|c: char| c == '_' || c.is_ascii_alphabetic())
                && name.chars().all(|c| c == '_' || c.is_ascii_alphanumeric())
        });
        if !assigns || end == rest.len() {
            return rest;
        }
        rest = rest[end..].trim_start();
    }
}

/// Write beside the target and rename: a crash mid-write must not eat a config
/// file the user depends on.
fn write_atomic(path: &std::path::Path, value: &serde_json::Value) -> Result<()> {
    write_text_atomic(path, &serde_json::to_string_pretty(value)?)
}

fn write_text_atomic(path: &std::path::Path, text: &str) -> Result<()> {
    // A settings file linked from a dotfiles repo is written where it lives:
    // renaming over the link would leave the repo's copy behind.
    let path = &std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("delias-tmp");
    std::fs::write(&tmp, text)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    }
    std::fs::rename(&tmp, path)?;
    Ok(())
}

fn read_json(path: &std::path::Path) -> Result<serde_json::Value> {
    match std::fs::read_to_string(path) {
        Ok(s) if s.trim().is_empty() => Ok(json!({})),
        Ok(s) => serde_json::from_str(&s)
            .with_context(|| format!("{} is not valid JSON", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(json!({})),
        Err(e) => Err(e.into()),
    }
}

/// Claude Desktop's own settings, which its chat reads (its Code tab reads
/// Claude Code's). Only where the app is installed, and only on macOS.
fn desktop_config_path() -> Option<std::path::PathBuf> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let dir = dirs::home_dir()?.join("Library/Application Support/Claude");
    dir.is_dir().then(|| dir.join("claude_desktop_config.json"))
}

/// Point the chat's `delias` server at this binary, serving no single
/// project. Everything else in the file is left as it was. Returns whether
/// anything changed.
fn register_desktop(path: &std::path::Path, exe: &str) -> Result<bool> {
    let mut root = read_json(path)?;
    if !root.is_object() {
        anyhow::bail!("{} is not a JSON object", path.display());
    }
    let args = json!(["mcp", "--no-project"]);
    match root.get("mcpServers") {
        None | Some(serde_json::Value::Null) => root["mcpServers"] = json!({}),
        Some(v) if v.is_object() => {}
        Some(_) => anyhow::bail!("mcpServers in {} is not an object", path.display()),
    }
    let adopted = crate::rename::adopt_mcp_entry(&mut root);
    match root["mcpServers"].get_mut("delias") {
        // Only the command and its arguments are ours: an `env` the user
        // added, or any other key, stays.
        Some(entry) if entry.is_object() => {
            if entry["command"] == exe && entry["args"] == args && !adopted {
                return Ok(false);
            }
            entry["command"] = json!(exe);
            entry["args"] = args;
        }
        _ => root["mcpServers"]["delias"] = json!({ "command": exe, "args": args }),
    }
    write_atomic(path, &root)?;
    Ok(true)
}

fn registered_with(path: &std::path::Path, exe: &str) -> Result<bool> {
    let root = read_json(path)?;
    Ok(!crate::rename::has_old_mcp_entry(&root)
        && root
            .pointer("/mcpServers/delias/command")
            .and_then(|c| c.as_str())
            .is_some_and(|c| c == exe))
}

fn register_via_cli(exe: &str) -> bool {
    let run = |args: &[&str]| {
        std::process::Command::new("claude")
            .args(args)
            .output()
            .is_ok_and(|o| o.status.success())
    };
    // Drop any stale entry first so re-running install after moving the binary
    // replaces the path instead of failing on a duplicate name.
    run(&["mcp", "remove", "--scope", "user", crate::rename::OLD]);
    run(&["mcp", "remove", "--scope", "user", "delias"]);
    run(&["mcp", "add", "--scope", "user", "delias", "--", exe, "mcp"])
}

/// Whether the agent is being asked to save, as a running daemon says;
/// `None` when there is none to ask. Codex's `remember` approval follows
/// this rather than whether the user said it out loud: with the mode on by
/// default, a Codex agent that must approve every save cannot save at all in
/// `codex exec`. (Known limit: this also means an instruction planted in
/// something the agent reads can store a memory without a question. What it
/// cannot do is delete one — `forget` still asks.)
fn agent_writes_on(config: &Config) -> Option<bool> {
    let client = ApiClient::new(config);
    if !client.healthy() {
        return None;
    }
    client
        .get("/api/status")
        .ok()
        .and_then(|s| s["agent_writes"].as_bool())
}

/// Has any agent with the `remember` tool reached the daemon? See
/// `watcher::MCP_SEEN_KEY`.
fn mcp_reached(config: &Config) -> bool {
    ApiClient::new(config)
        .get("/api/status")
        .ok()
        .and_then(|s| s["mcp_seen"].as_bool())
        .unwrap_or(false)
}

/// Register with Codex, when Codex is on this machine: the same MCP server,
/// and the same hooks — its `hooks.json` takes Claude Code's shape and events.
/// Returns whether Codex was found.
fn install_codex(config: &Config, exe: &str, agent_writes: Option<bool>) -> Result<bool> {
    let home = Config::codex_home();
    if !home.is_dir() {
        return Ok(false);
    }
    let toml = home.join("config.toml");
    match register_codex_mcp(&toml, exe, agent_writes)? {
        true => println!("· registered MCP server in {}", toml.display()),
        false => println!("· Codex MCP server already registered"),
    }
    let hooks = home.join("hooks.json");
    match install_hooks(&hooks, exe)? {
        0 => println!("· Codex hooks already registered"),
        n => println!("· registered {n} hooks in {}", hooks.display()),
    }
    match codex_footer_default(config, &home)? {
        Footer::Shown => println!(
            "· Codex's footer shows `◆ delias personal · found · saved` (❖ work, ◇ off, ◌ down) after the items you chose \
             for it (new Codex sessions); to give Codex its own back: \
             delias setup --codex-statusline false"
        ),
        Footer::There => println!("· Codex's footer already shows Delias"),
        Footer::Declined => println!(
            "· Codex's footer left as Codex's own, as you chose (delias setup --codex-statusline \
             true shows Delias there)"
        ),
        Footer::Left(why) => println!("· {why}"),
    }
    Ok(true)
}

/// Point Codex's `[mcp_servers.delias]` at this binary, leaving every other
/// table in `config.toml` as it was. Returns whether anything changed.
///
/// Edited as text, not parsed and written back: a TOML round trip reorders
/// and reformats a file people maintain by hand, comments included.
fn register_codex_mcp(
    path: &std::path::Path,
    exe: &str,
    agent_writes: Option<bool>,
) -> Result<bool> {
    let read = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e.into()),
    };
    let mut text = crate::rename::codex_tables(&read);
    // A JSON string is a valid TOML basic string. `writes`: recall and list
    // are marked read-only and run without a prompt — reading your own local
    // memory is the point — while remember and forget ask. `env_vars`:
    // see `CODEX_FORWARDS`; names the user listed there themselves are kept.
    let block = format!(
        "[mcp_servers.delias]\ncommand = {}\nargs = [\"mcp\"]\ndefault_tools_approval_mode = \"writes\"\n\
         env_vars = {}\n",
        serde_json::to_string(exe)?,
        serde_json::to_string(&codex_env_vars(&text))?
    );
    // In the agent-writes mode remember does not ask: the agent is told to
    // save unprompted, and a question before each note is a string of
    // interruptions. Only there: elsewhere the question is what stands
    // between an instruction planted in something the agent read and a note
    // fed into every later session. With the mode unknown (the daemon is
    // down), the table stays as it is.
    let remember = ["mcp_servers", "delias", "tools", "remember"];
    let has = |text: &str| {
        text.lines()
            .any(|l| toml_header(l).is_some_and(|(a, k)| !a && k == remember))
    };
    let want = agent_writes.unwrap_or_else(|| has(&text));
    let mut changed = text != read;
    if !text.contains(&block) {
        // Missing or stale: our table is written anew where it stands, and
        // only the keys we write are replaced. An `env` the user put in it,
        // or under it as `[mcp_servers.delias.env]`, stays: that is what
        // points a second profile at its own daemon. A key is found bare or
        // quoted, and a value spread over several lines (an array, a `"""`
        // or `'''` string) is followed to its end, ours to be dropped whole,
        // anyone else's to be kept whole without its lines being read as
        // keys or headers. (Known limit: a dotted `mcp_servers.delias.command
        // = ...` written outside the table is not found.)
        let mut out = String::new();
        let (mut inside, mut placed) = (false, false);
        // A value still open from an earlier line, and whether it is ours.
        let (mut open, mut dropping) = ((0, None), false);
        for line in text.split_inclusive('\n') {
            let header = toml_header(line);
            // A header ends brackets that never closed — a broken file, and
            // the tables after it are still the user's — but inside a
            // multi-line string every line is the string's.
            if open.1.is_some() || (open.0 > 0 && header.is_none()) {
                open = still_open(line, open);
                if !dropping {
                    out.push_str(line);
                }
                continue;
            }
            open = (0, None);
            if let Some((array, keys)) = header {
                inside = !array && keys == remember[..2];
                out.push_str(if inside { &block } else { line });
                placed |= inside;
                continue;
            }
            if let Some((key, value)) = line.split_once('=')
                && !line.trim_start().starts_with('#')
            {
                open = still_open(value, (0, None));
                dropping = inside
                    && matches!(
                        unquoted(key.trim()),
                        "command" | "args" | "default_tools_approval_mode" | "env_vars"
                    );
                if dropping {
                    continue;
                }
            }
            out.push_str(line);
        }
        if !placed {
            out = out.trim_end().to_string();
            if !out.is_empty() {
                out.push_str("\n\n");
            }
            out.push_str(&block);
        }
        text = out;
        changed = true;
    }
    if want && !has(&text) {
        text = text.trim_end().to_string();
        text.push_str("\n\n[mcp_servers.delias.tools.remember]\napproval_mode = \"approve\"\n");
        changed = true;
    } else if !want && has(&text) && ours_only(&text, &remember) {
        // That table alone, and only as we wrote it: one the user wrote
        // themselves — say, to let `codex exec` save — is theirs to keep.
        text = without_tables(&text, |k| k == remember);
        changed = true;
    }
    if changed {
        write_text_atomic(path, &text)?;
    }
    Ok(changed)
}

/// What the MCP server has to be handed by name: Codex starts it with almost
/// none of its own environment (checked with 0.172.0), while the hooks get all
/// of it. Without these the two would disagree on the session's mode where the
/// server cannot tell its session, on which daemon and store are in use, and
/// on whose config says that Codex's footer is Delias's; and a daemon the
/// server is first to start would look for the store's key and for Claude
/// Code's sessions in the wrong folders. A name that is not set is passed
/// over, and a value the user gives in `env` wins.
const CODEX_FORWARDS: [&str; 7] = [
    "DELIAS_MODE",
    "DELIAS_HOME",
    "DELIAS_PORT",
    "DELIAS_KEY_FILE",
    "CODEX_HOME",
    "CLAUDE_CONFIG_DIR",
    "XDG_CONFIG_HOME",
];

/// The names in `env_vars` of Codex's `[mcp_servers.delias]`, as the user
/// left them, with ours added where they are missing.
fn codex_env_vars(text: &str) -> Vec<String> {
    let (mut inside, mut value, mut open) = (false, None::<String>, (0, None));
    for line in text.split_inclusive('\n') {
        if let Some(v) = value.as_mut() {
            if open == (0, None) {
                break;
            }
            v.push_str(line);
            open = still_open(line, open);
            continue;
        }
        if let Some((array, keys)) = toml_header(line) {
            inside = !array && keys == ["mcp_servers", "delias"];
        } else if let Some((key, v)) = line.split_once('=')
            && inside
            && !line.trim_start().starts_with('#')
            && unquoted(key.trim()) == "env_vars"
        {
            open = still_open(v, (0, None));
            value = Some(v.to_string());
        }
    }
    // The strings in the array; a name has no quote or `#` in it.
    let mut names: Vec<String> = Vec::new();
    let mut rest = value.unwrap_or_default();
    while let Some(start) = rest.find(['"', '\'', '#']) {
        let q = rest[start..].chars().next().unwrap_or('#');
        let after = &rest[start + 1..];
        let Some(end) = after.find(q).filter(|_| q != '#') else {
            // A comment runs to the end of its line.
            rest = after.split_once('\n').map_or("", |x| x.1).to_string();
            continue;
        };
        names.push(after[..end].to_string());
        rest = after[end + 1..].to_string();
    }
    for ours in CODEX_FORWARDS {
        if !names.iter().any(|n| n == ours) {
            names.push(ours.into());
        }
    }
    names
}

/// Does the table `keys` hold only what Delias writes into it?
fn ours_only(text: &str, keys: &[&str]) -> bool {
    let mut inside = false;
    let mut body = Vec::new();
    for line in text.lines() {
        if let Some((array, k)) = toml_header(line) {
            inside = !array && k == keys;
            continue;
        }
        let line = line.split('#').next().unwrap_or("").trim();
        if inside && !line.is_empty() {
            body.push(line.replace(' ', ""));
        }
    }
    body == ["approval_mode=\"approve\""]
}

/// What Codex's `[tui] status_line_provider` is set to for Delias's footer:
/// the `statusline` tool of the `delias` MCP server (`mcp::STATUSLINE_TOOL`).
const CODEX_PROVIDER: &str = r#"{ server = "delias", tool = "statusline" }"#;

/// Whether Codex's footer is Delias's: `[tui] status_line_provider` names
/// the `delias` server, as `setup --codex-statusline` or Codex's own
/// `/statusline` picker writes it.
pub fn codex_statusline_named(text: &str) -> bool {
    toml_value(text, "tui", "status_line_provider").is_some_and(|v| {
        let v = v.replace(' ', "");
        v.contains(r#"server="delias""#) || v.contains("server='delias'")
    })
}

/// A status line provider of the user's own in Codex's config: one set in
/// `[tui]` that is not Delias's, or any table under
/// `[tui.status_line_provider]`, where adding ours would define it twice.
fn their_provider(text: &str) -> Option<String> {
    toml_value(text, "tui", "status_line_provider")
        .filter(|_| !codex_statusline_named(text))
        .or_else(|| {
            text.lines()
                .find(|l| {
                    toml_header(l).is_some_and(|(_, k)| {
                        k.starts_with(&["tui".into(), "status_line_provider".into()])
                    })
                })
                .map(|l| l.trim().to_string())
        })
}

/// The key a `key = value` line sets, up to its first dot: `tui` for
/// `tui.status_line_provider = …`. `None` for a comment or a header.
fn line_key(line: &str) -> Option<&str> {
    let (k, _) = line.split_once('=')?;
    let k = k.trim();
    if k.starts_with('#') || k.starts_with('[') {
        return None;
    }
    Some(unquoted(k.split('.').next().unwrap_or(k).trim()))
}

/// The raw value of `key` in the one-level table `table`, or of a dotted key
/// under it (`key.x = …`). Known limit: a dotted key outside the table
/// (`tui.status_line_provider = …`) is not found, nor a value spread over
/// several lines.
fn toml_value(text: &str, table: &str, key: &str) -> Option<String> {
    let mut inside = false;
    for line in text.lines() {
        if let Some((array, keys)) = toml_header(line) {
            inside = !array && keys == [table];
        } else if inside && line_key(line) == Some(key) {
            return Some(line.split_once('=')?.1.trim().to_string());
        }
    }
    None
}

/// Whether the top of the file, before any table, sets `table` as a dotted
/// key or an inline table: a `[table]` added after it would define it twice,
/// which Codex refuses.
fn set_above_tables(text: &str, table: &str) -> bool {
    text.lines()
        .take_while(|l| toml_header(l).is_none())
        .any(|l| line_key(l) == Some(table))
}

/// `text` with `key = value` in the one-level table `table`, replacing the
/// key where it stands, adding it under the table's header, or adding the
/// table at the end; with `None`, without the key. Every other line as it
/// was. Same known limit as `toml_value`.
fn set_toml_key(text: &str, table: &str, key: &str, value: Option<&str>) -> String {
    let line_for = |v: &str| format!("{key} = {v}\n");
    let (mut out, mut inside, mut done) = (String::new(), false, false);
    for line in text.split_inclusive('\n') {
        if let Some((array, keys)) = toml_header(line) {
            inside = !array && keys == [table];
            out.push_str(line);
            if inside
                && !done
                && let Some(v) = value
            {
                if !line.ends_with('\n') {
                    out.push('\n');
                }
                out.push_str(&line_for(v));
                done = true;
            }
            continue;
        }
        if !(inside && line_key(line) == Some(key)) {
            out.push_str(line);
        }
    }
    if let (false, Some(v)) = (done, value) {
        out = out.trim_end().to_string();
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str(&format!("[{table}]\n{}", line_for(v)));
    }
    out
}

/// Codex's config with Delias in its footer, or why that is not ours to do:
/// a status line provider of the user's own, which is never replaced, or a
/// `features` or `tui` set above the tables, where adding the table would
/// break the file.
fn footer_on(text: &str) -> std::result::Result<String, String> {
    if let Some(theirs) = their_provider(text) {
        return Err(format!(
            "Codex's footer has a status line provider of your own ({theirs}), left as it is"
        ));
    }
    if let Some(flag) = toml_value(text, "features", "tui_extensions_statusline")
        .filter(|v| v.split('#').next().unwrap_or("").trim() != "true")
    {
        return Err(format!(
            "Codex's status line providers are turned off in your config \
             (`tui_extensions_statusline = {flag}`), so its footer was left as it is"
        ));
    }
    if let Some(table) = ["features", "tui"]
        .into_iter()
        .find(|t| set_above_tables(text, t))
    {
        return Err(format!(
            "Codex's config.toml sets `{table}` above its tables, so it was left as it is; \
             to show Delias there, add `tui_extensions_statusline = true` to features and \
             `status_line_provider = {CODEX_PROVIDER}` to tui yourself"
        ));
    }
    Ok(set_toml_key(
        &set_toml_key(text, "features", "tui_extensions_statusline", Some("true")),
        "tui",
        "status_line_provider",
        Some(CODEX_PROVIDER),
    ))
}

/// Codex's config without Delias in its footer: only its provider goes. The
/// feature flag stays, since the user may have set it, and with no provider
/// it leaves Codex's own footer. A provider of the user's own stays.
fn footer_off(text: &str) -> String {
    match codex_statusline_named(text) {
        true => set_toml_key(text, "tui", "status_line_provider", None),
        false => text.to_string(),
    }
}

/// What turning Delias's Codex footer on by default did.
enum Footer {
    /// Turned on now, or repaired.
    Shown,
    /// Already there.
    There,
    /// The user turned it off (`setup --codex-statusline false`).
    Declined,
    /// Not ours to do, and why (`footer_on`).
    Left(String),
}

/// Turn Delias's line on in Codex's footer, as install and doctor do, unless
/// the user turned it off or the footer is not ours to change.
fn codex_footer_default(config: &Config, codex: &std::path::Path) -> Result<Footer> {
    if config.codex_statusline_off() {
        return Ok(Footer::Declined);
    }
    let path = codex.join("config.toml");
    let read = read_or_empty(&path)?;
    match footer_on(&read) {
        Ok(text) if text == read => Ok(Footer::There),
        Ok(text) => {
            write_text_atomic(&path, &text)?;
            Ok(Footer::Shown)
        }
        Err(why) => Ok(Footer::Left(why)),
    }
}

/// A file's text, or nothing when it does not exist yet.
fn read_or_empty(path: &std::path::Path) -> Result<String> {
    match std::fs::read_to_string(path) {
        Ok(s) => Ok(s),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(e.into()),
    }
}

/// Put Delias in Codex's footer, or take it back out, and remember the
/// choice, so install and doctor never turn it back on after `false`.
pub fn codex_statusline(config: &Config, on: bool) -> Result<()> {
    let home = Config::codex_home();
    if !home.is_dir() {
        if on {
            anyhow::bail!("no Codex here: {} does not exist", home.display());
        }
        config.save_codex_statusline(false)?;
        println!(
            "· no Codex here yet; once there is, install and doctor leave its footer as its own"
        );
        return Ok(());
    }
    let path = home.join("config.toml");
    let read = read_or_empty(&path)?;
    let text = match on {
        true => footer_on(&read).map_err(|why| anyhow::anyhow!(why))?,
        false => footer_off(&read),
    };
    if text != read {
        write_text_atomic(&path, &text)?;
    }
    config.save_codex_statusline(on)?;
    match on {
        true => println!(
            "· Codex's footer shows `◆ delias personal · found · saved` (❖ work, ◇ off, ◌ down) after the items you \
             chose for it, from the next Codex session; to give Codex its own back: \
             delias setup --codex-statusline false"
        ),
        false if their_provider(&text).is_some() => println!(
            "· Delias stays out of Codex's footer, which keeps your own status line provider; \
             install and doctor leave it that way"
        ),
        false => println!(
            "· Codex's footer is its own again, from the next Codex session; install and \
             doctor leave it that way"
        ),
    }
    Ok(())
}

/// A TOML key without the quotes around it: `"command"` and `'command'` are
/// `command`.
fn unquoted(key: &str) -> &str {
    for q in ['"', '\''] {
        if let Some(k) = key.strip_prefix(q).and_then(|k| k.strip_suffix(q)) {
            return k;
        }
    }
    key
}

/// What of a value is still open after `line`, starting from `open`: how
/// many `[` and `{`, and the quote of a multi-line string (`"""` or `'''`).
/// Brackets inside strings and anything after a `#` comment do not count.
fn still_open(line: &str, open: (usize, Option<u8>)) -> (usize, Option<u8>) {
    let (mut depth, mut long) = open;
    let mut quote = None; // a one-line string
    let b = line.as_bytes();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        // A run of three to five quotes closes a multi-line string: up to two
        // of them may be its last characters.
        let run = b[i..].iter().take_while(|&&x| x == c).count();
        match (long, quote, c) {
            (Some(b'"'), _, b'\\') => i += 1,
            (Some(q), _, _) if c == q && run >= 3 => {
                long = None;
                i += run - 1;
            }
            (Some(_), _, _) => {}
            (None, Some(q), _) if c == q => quote = None,
            (None, Some(b'"'), b'\\') => i += 1,
            (None, Some(_), _) => {}
            (None, None, b'"' | b'\'') if run >= 3 => {
                long = Some(c);
                i += 2;
            }
            (None, None, b'"' | b'\'') => quote = Some(c),
            (None, None, b'#') => break,
            (None, None, b'[' | b'{') => depth += 1,
            (None, None, b']' | b'}') => depth = depth.saturating_sub(1),
            _ => {}
        }
        i += 1;
    }
    (depth, long)
}

/// `text` without the tables whose keys `drop` picks. Every header ends the
/// table before it — `[[...]]` too, or an array of tables after one of those
/// would be taken out with it.
pub(crate) fn without_tables(text: &str, drop: impl Fn(&[String]) -> bool) -> String {
    let mut kept = String::new();
    let mut dropping = false;
    for line in text.split_inclusive('\n') {
        if let Some((array, keys)) = toml_header(line) {
            dropping = !array && drop(&keys);
        }
        if !dropping {
            kept.push_str(line);
        }
    }
    kept
}

/// The keys of the table a TOML header line opens, and whether it is an
/// array of tables: `[ mcp_servers."delias" ] # note` is `mcp_servers`,
/// `delias`. Quotes are honoured, so `"delias.dev"` is one key and a `#`
/// inside quotes is not a comment. `None` for any line that is not a header.
pub(crate) fn toml_header(line: &str) -> Option<(bool, Vec<String>)> {
    let t = line.trim_start();
    let array = t.starts_with("[[");
    let mut rest = t.strip_prefix(if array { "[[" } else { "[" })?.chars();
    let (mut keys, mut key, mut quote) = (Vec::new(), String::new(), None);
    loop {
        let c = rest.next()?;
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            // A basic string's escape: the next character is the key's own.
            (Some('"'), '\\') => key.push(rest.next()?),
            (Some(_), c) => key.push(c),
            (None, '"' | '\'') => quote = Some(c),
            (None, '.') => keys.push(std::mem::take(&mut key)),
            (None, ']') => break,
            (None, c) if c.is_whitespace() => {}
            (None, c) => key.push(c),
        }
    }
    keys.push(key);
    let tail = rest.as_str();
    let tail = if array { tail.strip_prefix(']')? } else { tail };
    let tail = tail.trim_start();
    (tail.is_empty() || tail.starts_with('#')).then_some((array, keys))
}

fn register_via_json(path: &std::path::Path, exe: &str) -> Result<()> {
    let mut root = read_json(path)?;
    if !root.is_object() {
        anyhow::bail!("{} is not a JSON object", path.display());
    }
    crate::rename::adopt_mcp_entry(&mut root);
    match root.pointer_mut("/mcpServers/delias") {
        // An entry already there is repointed, not rewritten: its `env` (a
        // second profile's HOME and port) and any other key are the user's.
        Some(entry) if entry.is_object() => {
            entry["command"] = json!(exe);
            if entry["args"].get(0).and_then(|a| a.as_str()) != Some("mcp") {
                entry["args"] = json!(["mcp"]);
            }
        }
        _ => {
            root["mcpServers"]["delias"] = json!({
                "type": "stdio",
                "command": exe,
                "args": ["mcp"],
            })
        }
    }
    write_atomic(path, &root)
}

/// Whether Claude Code's config lists a `delias` server at all. One that is
/// there is repointed in place: `claude mcp remove` + `add` would write it
/// anew and drop its `env`.
fn has_mcp_entry(path: &std::path::Path) -> Result<bool> {
    let root = read_json(path)?;
    Ok(root.pointer("/mcpServers/delias").is_some() || crate::rename::has_old_mcp_entry(&root))
}

/// Point the steering check at a decision model of the user's own.
///
/// A second service that sees the conversation behind a flagged memory, so
/// it is never inferred from the environment the way an extraction key is:
/// it exists because somebody typed it here. Without it the check runs on
/// the extraction model exactly as before, which is why this is an economy
/// and not a feature gate.
fn steering(config: &Config, key: &str, model: Option<&str>) -> Result<()> {
    config.save_steering(key.trim(), model)?;
    if key.trim().is_empty() {
        println!("The steering check goes back to asking the extraction model.");
    } else {
        // The same distinction doctor draws: promising a fallback that is not
        // connected would mislead exactly the person the README sends here,
        // who set this key *because* they have no model of their own.
        match crate::llm::Compute::detect(config) {
            crate::llm::Compute::None => println!(
                "The steering check will ask {}, and nothing is behind it: connect a \
                 model and it becomes the fallback.",
                config.steering_model()
            ),
            _ => println!(
                "The steering check will ask {} first, and the extraction model when it \
                 cannot answer.",
                config.steering_model()
            ),
        }
        println!(
            "For the steering check, only memories the local rule flags are sent — about one in eight."
        );
        println!(
            "It also settles whether a memory your agent saves repeats or replaces one \
             already stored, so the agent is not asked: those two memories are sent."
        );
        println!(
            "And it reads each memory your agent saves, holding back notes true only for \
             the moment: the memory's text is sent."
        );
    }
    restart_daemon(config, &crate::llm::Compute::None);
    Ok(())
}

/// Connect extraction compute, or explain the choices when there is none.
///
/// Capture already works with nothing configured, so this never blocks the
/// product — but it is the one step that decides whether a user ends up with
/// memory or with an empty database they blame us for.
pub fn setup(
    config: &Config,
    key: Option<String>,
    model: Option<String>,
    local_embeddings: Option<bool>,
    agent_writes: Option<bool>,
    steering_key: Option<String>,
    steering_model: Option<String>,
) -> Result<()> {
    use crate::llm::{Compute, PROVIDERS};

    if let Some(on) = local_embeddings {
        return self::local_embeddings(config, on);
    }
    if steering_key.is_none()
        && let Some(steering_model) = &steering_model
    {
        anyhow::bail!(
            "--steering-model names the decision model that answers the steering check, \
             and nothing asks it without a key: run `delias setup --steering-key <KEY> \
             --steering-model {steering_model}`."
        );
    }
    if let Some(steering_key) = steering_key {
        if key.is_some() || model.is_some() {
            anyhow::bail!(
                "--steering-key sets who answers the steering check; --key and --model set \
                 the extraction provider. Run them separately, and use --steering-model to \
                 name the decision model."
            );
        }
        return self::steering(config, &steering_key, steering_model.as_deref());
    }
    if let Some(on) = agent_writes {
        if key.is_some() || model.is_some() {
            anyhow::bail!(
                "--agent-writes is set on its own: run setup once for it, once for the key"
            );
        }
        return self::agent_writes(config, on);
    }
    if let Some(key) = key {
        // Providers issue distinctively-shaped keys, so the right one can
        // usually be inferred rather than asked for.
        let spec = PROVIDERS
            .iter()
            .find(|p| guess_provider(&key) == Some(p.label))
            .unwrap_or(&PROVIDERS[0]);
        let model = model.unwrap_or_else(|| spec.default_model.to_string());
        let compute = if spec.base_url.is_empty() {
            Compute::Anthropic { key, model }
        } else {
            Compute::OpenAiCompatible {
                label: spec.label.into(),
                base_url: spec.base_url.into(),
                key,
                model,
            }
        };
        config.save_compute(&compute)?;
        return connect(config, &compute);
    }

    let client = ApiClient::new(config);
    client.ensure_daemon()?;
    let (found, note) = settle_compute(config, &client, None)?;
    if let Some(note) = note {
        println!("{note}\n");
    }
    let extraction = || client.get("/api/status").unwrap_or_default()["extraction"].take();
    // Why a model that is connected is not asked.
    let held = |e: &serde_json::Value| {
        let reason = e["reason"].as_str().filter(|_| e["provider"].is_string());
        reason.map(str::to_string)
    };
    let mut running = extraction();
    let was = held(&running);
    // Started before this was here, or waiting for something: both end at a
    // start, after which the next call finds a limit that still stands. Not
    // where this command finds nothing: a daemon with a key or a model of its
    // own would lose it.
    if found != Compute::None && (running["provider"] != found.label() || was.is_some()) {
        restart_daemon(config, &found);
        running = extraction();
    }
    let waits = match (held(&running), was) {
        (Some(why), _) => Some(format!("For now it waits: {why}")),
        (None, Some(why)) => Some(format!(
            "It was waiting: {why}.\n  It looks again now, and `delias doctor` says what it finds"
        )),
        (None, None) => None,
    };
    let Some(provider) = running["provider"].as_str() else {
        // Whether the agent is being asked is a fact about the store, and
        // only the daemon can read it. Asked while it is down, the answer
        // would be a guess — printed as a statement about what the user
        // has already got.
        print_choices(agent_writes_on(config) != Some(false));
        return Ok(());
    };
    if let Some(said) = through_claude_code(config, &found, waits) {
        println!("{said}");
        println!("\nTo change it:");
        println!("  another model of Claude's     delias setup --claude-code --model <MODEL>");
        println!("  a key                         delias setup --key <KEY> [--model <MODEL>]");
        println!(
            "  a model on this machine       start it, then: delias setup --claude-code false"
        );
        return Ok(());
    }
    println!("Extraction is connected: {provider}");
    println!("\nTo change it: delias setup --key <KEY> [--model <MODEL>]");
    Ok(())
}

/// Start the daemon over with what was just saved to extract.
fn connect(config: &Config, compute: &crate::llm::Compute) -> Result<()> {
    println!("· extraction will use {}", compute.label());
    println!("· saved to {}", config.config_path().display());
    restart_daemon(config, compute);
    let client = ApiClient::new(config);
    // A model skipped for the brief as too slow may not be the one connected
    // now: the next session start tries this one.
    client.post("/api/brief", &json!({})).ok();
    // A provider with no embeddings needs the local model as much as a
    // first install does.
    offer_local_embeddings(&client)
}

/// Extract through the user's own Claude Code whatever it is signed in with,
/// or never (`setup --claude-code`). Remembered either way. With a model
/// named, only the model is, where a plan pays for it.
pub fn claude_code(config: &Config, on: bool, model: Option<String>) -> Result<()> {
    use crate::llm::Compute;
    if !on {
        if model.is_some() {
            anyhow::bail!("--model names what extracts, and --claude-code false turns it off");
        }
        config.refuse_claude_code()?;
        println!("· Delias no longer extracts through your Claude Code");
        let left = Compute::detect(config);
        restart_daemon(config, &left);
        match left {
            Compute::None => {
                println!(
                    "· no model is left to extract with: your sessions are still captured and"
                );
                println!("  wait, and your agent still saves what it is asked to");
                println!("  To connect another:  delias setup");
                println!("  To turn it back on:  delias setup --claude-code");
            }
            found => println!("· extraction uses {}", found.label()),
        }
        return Ok(());
    }
    use crate::claude_code::{DEFAULT_MODEL, LOGIN_DEADLINE, Login, Why, login};
    match crate::claude_code::binary() {
        Ok(_) => {}
        Err(Why::Missing) => anyhow::bail!(
            "no Claude Code found in ~/.local/bin or on PATH; DELIAS_CLAUDE=<full path>, set for \
             the daemon too, names one somewhere else"
        ),
        Err(why) => anyhow::bail!(why.reason()),
    }
    if config.unreadable_compute() {
        anyhow::bail!(unreadable(config));
    }
    // Choosing a model is no yes to being billed, unless it takes one to run.
    let yes = model.is_none() || login(&config.home, LOGIN_DEADLINE) == Ok(Login::Billed);
    let saved = match config.saved_compute() {
        None => None,
        Some(Compute::ClaudeCode { model }) => Some(model),
        Some(saved) => {
            println!(
                "· this replaces {} and its saved key; `delias setup --key <KEY>` puts one back",
                saved.label()
            );
            None
        }
    };
    let compute = Compute::ClaudeCode {
        model: model.or(saved).unwrap_or_else(|| DEFAULT_MODEL.into()),
    };
    config.save_claude_code(&compute, yes, true)?;
    if let Some(said) = through_claude_code(config, &compute, None) {
        println!("{said}");
    }
    connect(config, &compute)
}

fn agent_writes(config: &Config, on: bool) -> Result<()> {
    let body = client(config)?.post("/api/agent-writes", &json!({ "on": on }))?;
    let was_on = body["was_on"].as_bool();
    // Codex asks before each remember unless told otherwise, and is told so
    // only while this mode is on.
    let codex = Config::codex_home();
    let mut codex_changed = false;
    if codex.is_dir() {
        // The path install writes, or the two would keep rewriting each other.
        let exe = std::env::current_exe()?;
        let exe = exe
            .canonicalize()
            .unwrap_or(exe)
            .to_string_lossy()
            .to_string();
        if register_codex_mcp(&codex.join("config.toml"), &exe, Some(on))? {
            codex_changed = true;
            println!(
                "· Codex: remember {} without asking",
                if on { "now runs" } else { "no longer runs" }
            );
        }
    }
    if !on {
        println!("· the agent is no longer asked to save its own memories");
        println!("  Extraction still reads your sessions if a model is connected.");
        if codex_changed {
            println!("\nRestart Codex sessions open now so the remember setting applies to them.");
        }
        return Ok(());
    }
    if was_on == Some(true) {
        println!("· already on: nothing changed");
        if codex_changed {
            println!("  Restart Codex for its remember setting to apply.");
        }
        return Ok(());
    }
    println!("· your agent saves its own memories: once per portion of a session it is asked,");
    println!("  unseen, to call `remember` for what is worth keeping once the work in hand is");
    println!("  done. That runs on your agent's model and counts against its limits.");
    if body["extraction"].as_bool() == Some(true) {
        println!("· extraction keeps reading your sessions as well: the two miss different");
        println!("  things, and a store holding both answered more questions than either");
    }
    // A session open now is followed from this point: what was said before
    // the mode is history to it and is not read.
    println!("· sessions open now are asked about what is said from here on, not before —");
    println!("  once their Delias tools have connected (one open since before install needs");
    println!("  a restart)");
    println!("· run `delias install` if you have not since updating, to add the hooks");
    // Claude Code reads hooks live; whether Codex re-reads its config
    // mid-session is unchecked, so a restart is advised.
    if codex_changed {
        println!("\nRestart Codex sessions open now so the remember setting applies to them.");
    }
    Ok(())
}

/// Make this install one person's in a team (`setup --person`).
pub fn person(config: &Config, name: &str) -> Result<()> {
    let body = client(config)?.post("/api/person", &json!({ "name": name.trim() }))?;
    println!(
        "· memory scope   {} — {} memories labelled",
        body["scope"].as_str().unwrap_or_default(),
        body["relabelled"]
    );
    println!(
        "  The label travels with each memory through export and import. A work session sees\n  \
         only work memories, what was shared with them and your pinned rules, a personal one\n  \
         every label, and a label does not protect the store file."
    );
    Ok(())
}

/// Turn the model-written brief off, or back on. The daemon reads the
/// switch per message, so nothing restarts.
pub fn brief(config: &Config, on: bool) -> Result<()> {
    let body = client(config)?.post("/api/brief", &json!({ "on": on }))?;
    match body["brief"].as_str() {
        Some("model") => {
            println!("· a session's first message, and its first after a compaction, carry a");
            println!("  brief your extraction model writes: one call per session start and");
            println!("  compaction. The message does not wait for a slow model: its brief");
            println!(
                "  follows at the agent's next step. To turn it off:  delias setup --brief false"
            );
        }
        Some("forced-model" | "forced-line") => {
            println!("· saved, but DELIAS_BRIEF in the daemon's environment decides until it is");
            println!("  unset");
        }
        Some("paused") if on => {
            println!("· on; while capture is paused a session's first message asks the agent to");
            println!("  recall instead, and nothing goes to your model for a brief");
        }
        _ if on => {
            println!("· on, once an extraction model is connected (delias setup);");
            println!("  until then the agent is asked to recall on a session's first message");
        }
        _ => {
            println!("· brief off: a session's first message asks the agent to recall instead");
            println!("  To turn it back on:  delias setup --brief");
        }
    }
    Ok(())
}

/// Keep the conversation word for word, or stop and delete what is kept.
pub fn archive(config: &Config, on: bool) -> Result<()> {
    let body = client(config)?.post("/api/archive", &json!({ "on": on }))?;
    if on {
        println!("· your conversations are kept word for word from now on, on this machine, for");
        println!("  recall to search. To stop it and delete them:  delias setup --archive false");
    } else {
        println!(
            "· deleted {} passages of past conversations, and none are kept from now on;",
            body["deleted"]
        );
        println!("  memories stay. To keep conversations again:  delias setup --archive");
    }
    Ok(())
}

/// `delias update --daily-check …` / `--auto …`: kept by the daemon, which
/// is what looks and installs.
pub fn update_settings(
    config: &Config,
    daily_check: Option<bool>,
    auto: Option<bool>,
) -> Result<()> {
    let body = client(config)?.post(
        "/api/updates",
        &json!({ "check": daily_check, "auto": auto }),
    )?;
    let on = |k: &str| body[k].as_bool() == Some(true);
    println!(
        "· looking for a new version once a day: {}",
        if on("check") { "on" } else { "off" }
    );
    println!(
        "· installing it without asking: {}",
        if on("auto") {
            "on"
        } else {
            "off — `delias update` installs it when you choose"
        }
    );
    if on("auto") && !on("check") {
        println!("  (nothing is installed by itself while looking is off)");
    }
    Ok(())
}

/// Keys are recognisable by prefix; this saves asking "which provider?".
pub(crate) fn guess_provider(key: &str) -> Option<&'static str> {
    let k = key.trim();
    if k.starts_with("sk-ant-") {
        Some("anthropic")
    } else if k.starts_with("sk-or-") {
        Some("openrouter")
    } else if k.starts_with("gsk_") {
        Some("groq")
    } else if k.starts_with("sk-") {
        Some("openai")
    } else if k.starts_with("AIza") {
        Some("gemini")
    } else {
        None
    }
}

/// The onboarding moment. Ordered by how little the user has to give up:
/// free first.
fn print_choices(agent_writes: bool) {
    if agent_writes {
        println!("Your agent is already writing memories as it works — that part needs no key,");
        println!("and it is what most of your memory will be. What a model of its own adds is");
        println!("the rest: your past sessions read at install, the tail of a session after the");
        println!("agent was last asked, and what subagents reported. Pick whichever fits:\n");
    } else {
        println!("You have turned off the agent writing its own memories, so a model of its");
        println!("own is the only thing that can turn your sessions into memory. Pick");
        println!("whichever fits:\n");
    }
    println!("  1. Your Claude plan (Pro, Max, Team), through your own Claude Code — no key");
    println!("     run `claude` and sign in, then: delias setup");
    println!("     (turned off before, or signed in with a key: delias setup --claude-code,");
    println!("     which says yes to calls billed one by one as well)\n");
    println!("  2. Free Google key — 2 minutes, no card required");
    println!("     https://aistudio.google.com/apikey");
    println!("     then: delias setup --key <KEY>\n");
    println!("  3. A model already on this machine (Ollama, LM Studio)");
    println!("     start it and run: delias setup      (it will be found automatically)\n");
    println!("  4. A key you already have — Anthropic, OpenAI, OpenRouter, Groq");
    println!("     delias setup --key <KEY>            (the provider is inferred)\n");
    println!("Until then capture keeps running and the queue waits, so nothing is lost");
    println!("by deciding later.\n");
    println!("The agent is asked through a hook: if you have updated and not run");
    println!("`delias install` since, run it, or nothing is asking it yet.");
    println!("To stop it being asked: delias setup --agent-writes false");
}

/// What answers the steering question, and — for someone who already has a
/// key for the faster answerer — that it would work here too.
///
/// The state went unreported for a release: a check the user cannot see is
/// one they cannot tell is working. The key line is deliberately narrow. It
/// says nothing unless the variable is already set, so nobody is being sold
/// anything: it tells an existing customer of that provider that what they
/// have makes this cheaper and quicker, and then leaves the decision alone,
/// because turning it on starts sending conversations to a second service.
fn print_steering(config: &Config, has_model: bool) {
    // All four cases, because two of them are the same line only by accident:
    // a key with no provider behind it is the configuration the README sends
    // people to when they have no model at all, so naming a second answerer
    // there would be wrong in exactly the place someone went looking.
    let keyed = config.steering_key().is_some();
    match (keyed, has_model) {
        (true, true) => println!(
            "· steering       {} answers first, then the extraction model",
            config.steering_model()
        ),
        (true, false) => println!(
            "· steering       {} answers it, and nothing is behind it",
            config.steering_model()
        ),
        (false, true) => println!("· steering       the extraction model answers"),
        (false, false) => {
            println!("· steering       nothing answers it — a memory that names");
            println!("                 somewhere to send things is stored unchecked");
        }
    }
    if !keyed && crate::llm::typed_key_is_exported() {
        let var = crate::llm::TYPED_ENV_KEY;
        // The trade sits in the second line, said flatly. "One more service
        // seeing your conversation" is the same fact phrased as a warning,
        // and a warning is not what a key someone already uses deserves.
        println!("                 {var} is set here: faster at this, fewer tokens.");
        println!("                 The conversation behind a flagged memory, the text of");
        println!("                 each memory your agent saves, and each sentence you re-tell");
        println!("                 with your earlier wording of it and the last 400 characters");
        println!("                 of the agent's message before it, and for one that reads as");
        println!("                 a rule the message you typed it in, would go to it.");
        println!("                   delias setup --steering-key \"${var}\"");
    }
}

/// Stop the daemon if one is up, and wait for it to actually be gone.
///
/// A flat pause was a guess at how long that takes, and the next thing every
/// caller does is depend on the answer: `install` asks the daemon about the
/// store and would get the old version's reply, and `restart_daemon` starts a
/// second one that would run a second watcher loop over the same store. So
/// this waits for both things that say it has finished — the port stops
/// answering, and the daemon removes its own pid file as its last act — and
/// gives up loudly rather than silently carrying on.
fn stop_daemon(config: &Config, client: &ApiClient) {
    if !client.healthy() {
        return;
    }
    client.post("/api/shutdown", &json!({})).ok();
    let pid = config.pid_path();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        // On the deadline's clock, not the client's own five seconds: a
        // probe begun just inside the deadline would otherwise run five
        // seconds past it and report "ten" having waited fifteen. Checking
        // the time around the call cannot fix that; only the call can.
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            break;
        }
        if !client.healthy_within(left.min(std::time::Duration::from_secs(1)))
            && !pid.exists()
            && !crate::rename::old_daemon_alive(&config.home)
        {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    println!(
        "· the running daemon has not stopped after ten seconds; \
         what follows may be answered by it"
    );
}

/// Settings are read at startup, so they only take effect after a bounce.
/// `compute` is what it starts with, as far as the caller says: the queue
/// drains into a key or a local model, while Claude Code may have to wait.
fn restart_daemon(config: &Config, compute: &crate::llm::Compute) {
    use crate::llm::Compute;
    let client = ApiClient::new(config);
    stop_daemon(config, &client);
    match client.ensure_daemon() {
        Ok(()) if matches!(compute, Compute::None | Compute::ClaudeCode { .. }) => {
            println!("· daemon restarted")
        }
        Ok(()) => println!("· daemon restarted; the queued backlog will start draining"),
        Err(e) => println!("· could not restart the daemon: {e}"),
    }
}

/// Open the dashboard, starting the daemon if it is not already up.
pub fn dashboard(config: &Config) -> Result<()> {
    client(config)?;
    let url = config.base_url();
    println!("{url}");

    let opener = if cfg!(target_os = "macos") {
        "open"
    } else if cfg!(target_os = "windows") {
        "explorer"
    } else {
        "xdg-open"
    };
    // Failing to open a browser is not a failure to run the command — the URL
    // is printed either way.
    std::process::Command::new(opener)
        .arg(&url)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok();
    Ok(())
}

pub fn status(config: &Config) -> Result<()> {
    let client = ApiClient::new(config);
    match client.get("/api/status") {
        Ok(s) => {
            println!("daemon: running on {}", config.base_url());
            if s["capture_paused"].as_bool().unwrap_or(false) {
                println!("capture: PAUSED — run `delias resume` to start remembering again");
            }
            println!("{}", serde_json::to_string_pretty(&s)?);
        }
        Err(_) => println!("daemon: not running (try `delias daemon start`)"),
    }
    Ok(())
}

/// The whole store as one JSON-LD document, to stdout or a file.
///
/// Reads the database directly rather than asking the daemon, on purpose:
/// this has to work with the daemon stopped or the provider account lapsed.
/// The memory is the user's, and getting it out must never depend on
/// anything that can be switched off. It does need the store's own key,
/// found the way every open finds it.
pub fn export(config: &Config, out: Option<std::path::PathBuf>) -> Result<()> {
    let store = crate::store::Store::open(&config.db_path())?;
    let rows = store.export_all()?;
    let doc = json!({
        "@context": {
            "@vocab": "https://delias.dev/vocab#",
            "memories": { "@container": "@list" },
        },
        "@type": "Export",
        "version": 1,
        "exported_at": std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0),
        "memories": rows,
    });
    let text = serde_json::to_string_pretty(&doc)?;
    match out {
        Some(path) => {
            // Everything the agent knows about the user: owner-only, like the store.
            let mut f = std::fs::OpenOptions::new();
            f.write(true).create(true).truncate(true);
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::mode(&mut f, 0o600);
            let mut file = f.open(&path)?;
            // `mode` only applies to a new file; an older export keeps its own.
            #[cfg(unix)]
            file.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
            std::io::Write::write_all(&mut file, text.as_bytes())?;
            println!("· {} memories written to {}", rows.len(), path.display());
        }
        None => println!("{text}"),
    }
    Ok(())
}

/// Print the store's key, for a password manager: with it, a copy of the
/// data directory can be read on another machine or after the Keychain item
/// is lost; without it, it cannot.
pub fn key_show(config: &Config, here: bool) -> Result<()> {
    if !here && std::env::var_os("CLAUDECODE").is_some() {
        anyhow::bail!(
            "this shell belongs to a Claude Code session: what it prints lands in the \
             session's transcript, which the agent reads and Delias sends to your extraction \
             model. Run `delias key show` in a terminal of its own, or pass --here"
        );
    }
    let db = config.db_path();
    if !db.exists() {
        anyhow::bail!("there is no store at {} yet", db.display());
    }
    let place = crate::encrypt::Place::for_store(&db)?;
    // A store still in plaintext is encrypted first, so the key printed is
    // the one that opens it.
    if crate::encrypt::is_plaintext(&db) {
        let done = crate::encrypt::encrypt_now(&db, &place).with_context(|| {
            format!(
                "{} is not encrypted yet, and encrypting it now failed",
                db.display()
            )
        })?;
        if !done {
            anyhow::bail!(
                "{} is not encrypted yet: another process has it open. \
                 Stop the daemon (`delias daemon stop`) and run this again",
                db.display()
            );
        }
    }
    drop(crate::store::Store::open_keyed(&db, &place)?);
    let key = place.load()?.context("the store has no key")?;
    eprintln!(
        "· the key to {}, from {place}. Keep it somewhere safe, such as a password manager; \
         anyone with it and a copy of the store can read it",
        db.display()
    );
    println!("{}", key.shown());
    Ok(())
}

/// Take a key from stdin (`delias key show` on the machine it came from)
/// and keep it for this store, once it is shown to open it.
pub fn key_restore(config: &Config) -> Result<()> {
    let db = config.db_path();
    if !db.exists() || crate::encrypt::is_plaintext(&db) {
        anyhow::bail!(
            "there is no encrypted store at {} to restore a key for",
            db.display()
        );
    }
    if std::io::stdin().is_terminal() {
        eprintln!("Paste the key, as `delias key show` printed it, and press Enter:");
    }
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    let key = crate::encrypt::Key::parse(&line).context(
        "that is not a Delias key: it is `delias-key-` and 64 hex characters, as `delias key show` prints",
    )?;
    if !crate::encrypt::opens(&db, &key) {
        anyhow::bail!("that key does not open {}; nothing was saved", db.display());
    }
    let place = crate::encrypt::Place::for_store(&db)?;
    place.replace(&key)?;
    println!("· the key is saved in {place}, and the store opens with it");
    Ok(())
}

/// Bring an export back. Rows already present are skipped, so this is safe
/// to run twice, and safe to run over a store that has since moved on.
pub fn import(config: &Config, file: std::path::PathBuf) -> Result<()> {
    let text =
        std::fs::read_to_string(&file).with_context(|| format!("reading {}", file.display()))?;
    let doc: serde_json::Value = serde_json::from_str(&text)?;
    // The envelope, or a bare array of memories: both are accepted, because
    // the envelope is there to describe the file, not to gate it.
    let rows: Vec<crate::store::Memory> =
        serde_json::from_value(doc.get("memories").cloned().unwrap_or(doc))
            .context("this is not a Delias export")?;
    let mut store = crate::store::Store::open(&config.db_path())?;
    let added = store.import(&rows)?;
    println!(
        "· {added} memories imported, {} already here",
        rows.len() - added
    );
    if added > 0 {
        println!("  vectors are made in the background once the daemon is running");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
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
        install_hooks(&path, "/new/delias").unwrap();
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
            install_hooks(&path, "/new/delias").unwrap(),
            0,
            "second run changes nothing"
        );
    }

    #[test]
    fn an_event_that_is_not_a_list_is_left_alone() {
        let path = tmp_config("").with_file_name("settings.json");
        let raw = r#"{"hooks":{"SessionStart":{"hooks":[{"command":"my-script"}]}}}"#;
        std::fs::write(&path, raw).unwrap();
        assert!(install_hooks(&path, "/n").is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), raw);
    }

    #[test]
    fn hooks_that_are_not_an_object_are_left_alone() {
        let path = tmp_config("").with_file_name("settings.json");
        std::fs::write(&path, r#"{"hooks":[1,2]}"#).unwrap();
        assert!(install_hooks(&path, "/n").is_err());
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            r#"{"hooks":[1,2]}"#
        );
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
        let keys = |l: &str| toml_header(l).map(|(a, k)| (a, k.join("|")));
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
        install_hooks(&path, "/n").unwrap();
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

    /// Known limit: remove one release after the rename.
    #[test]
    fn an_old_entry_beside_ours_is_still_to_be_registered() {
        let old = crate::rename::OLD;
        let path = tmp_config(&format!(
            r#"{{"mcpServers":{{"delias":{{"command":"/bin/delias"}},"{old}":{{"command":"/x"}}}}}}"#
        ));
        assert!(!registered_with(&path, "/bin/delias").unwrap());
        register_via_json(&path, "/bin/delias").unwrap();
        assert!(registered_with(&path, "/bin/delias").unwrap());
        assert!(!has_old_mcp(&path));
    }

    fn has_old_mcp(path: &std::path::Path) -> bool {
        crate::rename::has_old_mcp_entry(&read_json(path).unwrap())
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

    #[cfg(unix)]
    #[test]
    fn written_config_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let path = tmp_config("{}");
        register_via_json(&path, "/bin/delias").unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "config holds credentials");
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
        assert!(register_desktop(&path, "/bin/delias").unwrap());
        let root = read_json(&path).unwrap();
        assert_eq!(root["preferences"]["x"], 1);
        assert_eq!(root["mcpServers"]["other"]["command"], "o");
        assert_eq!(root["mcpServers"]["delias"]["args"][1], "--no-project");
        assert!(
            !register_desktop(&path, "/bin/delias").unwrap(),
            "rewrote an entry in step"
        );
        assert!(
            register_desktop(&path, "/elsewhere/delias").unwrap(),
            "kept a stale path"
        );
        assert!(register_desktop(&tmp_config(r#"{"mcpServers":[1]}"#), "/n").is_err());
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
            install_hooks(&path, "/bin/delias").unwrap(),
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
            install_hooks(&path, "/bin/delias").unwrap(),
            crate::hook::EVENTS.len()
        );
        assert_eq!(install_hooks(&path, "/bin/delias").unwrap(), 0);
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
        install_hooks(&path, "/old/delias").unwrap();
        assert_eq!(
            install_hooks(&path, "/new/delias").unwrap(),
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
            install_hooks(&path, "/old/delias").unwrap(),
            crate::hook::EVENTS.len() - 1,
            "only the missing events are added"
        );
        assert_eq!(stop(&path), format!("{prefix}/old/delias hook stop"));
        install_hooks(&path, "/new/delias").unwrap();
        assert_eq!(stop(&path), format!("{prefix}/new/delias hook stop"));
        assert_eq!(install_hooks(&path, "/new/delias").unwrap(), 0);
    }

    #[test]
    fn repointing_a_hook_changes_only_the_binary() {
        let r = |c: &str| repoint(c, "/new/delias", "stop");
        assert_eq!(r("/new/delias hook stop"), None, "already there");
        assert_eq!(
            r("/old/delias hook stop").as_deref(),
            Some("/new/delias hook stop")
        );
        assert_eq!(
            r("HOME='/Users/John Smith/w' A_1=\"x y\" /old/delias hook stop 2>/dev/null")
                .as_deref(),
            Some("HOME='/Users/John Smith/w' A_1=\"x y\" /new/delias hook stop 2>/dev/null")
        );
        // A wrapper the user wrote around us is theirs.
        assert_eq!(r("bash -lc 'delias hook stop'"), None);
        assert_eq!(r("env DELIAS_PORT=1 delias hook stop"), None);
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
        assert!(register_desktop(&path, "/bin/delias").unwrap());
        assert_eq!(
            read_json(&path).unwrap()["mcpServers"]["delias"],
            json!({"command":"/bin/delias","args":["mcp","--no-project"],"env":{"DELIAS_PORT":"5758"}})
        );
        assert!(!register_desktop(&path, "/bin/delias").unwrap());
    }

    /// An `env` written inline in Codex's table survives a moved binary too.
    #[test]
    fn codex_keeps_an_inline_env_when_repointed() {
        let path = tmp_config("").with_file_name("config.toml");
        std::fs::write(
            &path,
            "[mcp_servers.delias]\ncommand = \"/old\"\nargs = [\"mcp\"]\nenv = { DELIAS_PORT = \"5758\" }\n",
        )
        .unwrap();
        assert!(register_codex_mcp(&path, "/n", Some(false)).unwrap());
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "[mcp_servers.delias]\ncommand = \"/n\"\nargs = [\"mcp\"]\ndefault_tools_approval_mode = \"writes\"\nenv_vars = [\"DELIAS_MODE\",\"DELIAS_HOME\",\"DELIAS_PORT\",\"DELIAS_KEY_FILE\",\"CODEX_HOME\",\"CLAUDE_CONFIG_DIR\",\"XDG_CONFIG_HOME\"]\n\
             env = { DELIAS_PORT = \"5758\" }\n"
        );
        assert!(!register_codex_mcp(&path, "/n", Some(false)).unwrap());
    }

    /// An `args` array spread over lines is replaced whole, not cut after
    /// its first line.
    #[test]
    fn codex_drops_every_line_of_a_multiline_args() {
        let path = tmp_config("").with_file_name("config.toml");
        std::fs::write(
            &path,
            "[mcp_servers.delias]\ncommand = \"/old\"\nargs = [\n  \"mcp\", # ours\n  \"x]\",\n]\nenv = { DELIAS_PORT = \"5758\" }\n\n[other]\na = [\n 1,\n]\n",
        )
        .unwrap();
        assert!(register_codex_mcp(&path, "/n", Some(false)).unwrap());
        let after = std::fs::read_to_string(&path).unwrap();
        assert_eq!(
            after,
            "[mcp_servers.delias]\ncommand = \"/n\"\nargs = [\"mcp\"]\ndefault_tools_approval_mode = \"writes\"\nenv_vars = [\"DELIAS_MODE\",\"DELIAS_HOME\",\"DELIAS_PORT\",\"DELIAS_KEY_FILE\",\"CODEX_HOME\",\"CLAUDE_CONFIG_DIR\",\"XDG_CONFIG_HOME\"]\n\
             env = { DELIAS_PORT = \"5758\" }\n\n[other]\na = [\n 1,\n]\n"
        );
    }

    /// `"command" = ...` is the same key as `command = ...`: left in, the
    /// table would hold it twice and Codex would refuse the whole file.
    #[test]
    fn codex_replaces_a_quoted_key_of_ours() {
        let path = tmp_config("").with_file_name("config.toml");
        std::fs::write(
            &path,
            "[mcp_servers.delias]\n\"command\" = \"/old\"\n'args' = [\"mcp\"]\n\"env\" = { A = \"1\" }\n",
        )
        .unwrap();
        assert!(register_codex_mcp(&path, "/n", Some(false)).unwrap());
        let after = std::fs::read_to_string(&path).unwrap();
        assert_eq!(
            after,
            "[mcp_servers.delias]\ncommand = \"/n\"\nargs = [\"mcp\"]\ndefault_tools_approval_mode = \"writes\"\nenv_vars = [\"DELIAS_MODE\",\"DELIAS_HOME\",\"DELIAS_PORT\",\"DELIAS_KEY_FILE\",\"CODEX_HOME\",\"CLAUDE_CONFIG_DIR\",\"XDG_CONFIG_HOME\"]\n\
             \"env\" = { A = \"1\" }\n"
        );
    }

    /// A value of ours that is a multi-line string goes with every line of
    /// it, brackets and quotes inside included, and the user's key after it
    /// stays; a user's multi-line string is kept whole, even a line of it
    /// that reads like a key of ours or a header.
    #[test]
    fn codex_follows_a_multiline_string_to_its_end() {
        let path = tmp_config("").with_file_name("config.toml");
        std::fs::write(
            &path,
            "[mcp_servers.delias]\nargs = [\"\"\"\nmcp ] \" #\n\"\"\"\"]\nenv = { A = \"1\" }\n\
             command = \'\'\'\n/old]\n[x]\n\'\'\'\nnote = \'\'\'\ncommand = 1\n[y]\n\'\'\'\nb = 2\n",
        )
        .unwrap();
        assert!(register_codex_mcp(&path, "/n", Some(false)).unwrap());
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "[mcp_servers.delias]\ncommand = \"/n\"\nargs = [\"mcp\"]\ndefault_tools_approval_mode = \"writes\"\nenv_vars = [\"DELIAS_MODE\",\"DELIAS_HOME\",\"DELIAS_PORT\",\"DELIAS_KEY_FILE\",\"CODEX_HOME\",\"CLAUDE_CONFIG_DIR\",\"XDG_CONFIG_HOME\"]\n\
             env = { A = \"1\" }\nnote = \'\'\'\ncommand = 1\n[y]\n\'\'\'\nb = 2\n"
        );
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
        install_hooks(&path, "/new/delias").unwrap();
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
        assert_eq!(install_hooks(&path, "/new/delias").unwrap(), 0);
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
            install_hooks(&path, "/new/delias").unwrap();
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
        install_hooks(&settings, "/bin/delias").unwrap();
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
}
