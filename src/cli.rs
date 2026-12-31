mod claude;
mod codex;
mod doctor;
mod files;
#[cfg(test)]
mod tests;

use crate::api_client::{ApiClient, encode};
use crate::config::Config;
use crate::store::{Memory, iso};
use anyhow::{Context, Result};
pub use claude::claude_indicator;
use claude::{
    COMMANDS, Start, command_names, desktop_configs, desktop_elsewhere, has_mcp_entry,
    hooks_do_not_run, install_commands, install_hooks, install_indicator, register_desktop,
    register_via_cli, register_via_json, registered_with,
};
pub use codex::{codex_statusline, codex_statusline_named};
use codex::{install_codex, register_codex_mcp};
pub use doctor::doctor;
use serde_json::json;
use std::io::IsTerminal;
use std::time::{Duration, Instant};

/// An install has no docs folder, so a message names the page's address.
const MODELS_PAGE: &str = "https://github.com/Delias-Labs/Delias/blob/main/docs/models.md";

fn client(config: &Config) -> Result<ApiClient> {
    // Run from an agent's shell, a command acts for that agent's session.
    let c = ApiClient::new(config).for_session(agent_session());
    c.ensure_current()?;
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
        println!("{}", for_saving(serde_json::to_string_pretty(&body)?));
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
            if edited == lines(&current.content) {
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

/// A text as an editor gives it back: the Notepad of Windows ends a line in two
/// characters, and most editors end the last one too.
fn lines(text: &str) -> String {
    text.replace("\r\n", "\n").trim_end().to_string()
}

fn via_editor(initial: &str) -> Result<String> {
    // The Notepad of Windows 11 ends when the text is closed there, also where
    // it was open before (tried, 2026-12).
    let editor = std::env::var("EDITOR")
        .or_else(|_| std::env::var("VISUAL"))
        .unwrap_or_else(|_| if cfg!(windows) { "notepad" } else { "vi" }.into());
    // The store is encrypted and the shared temp folder is not: a folder only
    // the owner can open, removed with whatever the editor left in it.
    // Known limit: a signal that ends `delias` meanwhile leaves the folder.
    let dir = std::env::temp_dir().join(format!("delias-edit-{}", uuid::Uuid::now_v7()));
    crate::os::private_dir(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let edited = (|| {
        let path = dir.join("memory.txt");
        std::fs::write(&path, initial)?;
        let open = |editor: &str| std::process::Command::new(editor).arg(&path).status();
        let missing = |e: &std::io::Error| e.kind() == std::io::ErrorKind::NotFound;
        let status = open(&editor)
            // Windows itself finds only an `.exe` by its bare name.
            .or_else(|e| match cfg!(windows) && missing(&e) {
                true => open(&format!("{editor}.cmd")),
                false => Err(e),
            })
            .with_context(|| format!("starting the editor {editor:?}; EDITOR names another"))?;
        if !status.success() {
            anyhow::bail!("{editor} exited with {status}");
        }
        Ok(lines(&crate::os::read_text(&path)?))
    })();
    if let Err(e) = std::fs::remove_dir_all(&dir) {
        eprintln!(
            "could not remove {}, which holds this memory's text: {e}. Delete it yourself.",
            dir.display()
        );
    }
    let edited = edited?;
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

/// A project folder is somewhere else now, and no session start could tell
/// (`delias relocate`).
pub fn relocate(config: &Config, from: &std::path::Path, to: &std::path::Path) -> Result<()> {
    let given = from;
    let (from, to) = (std::path::absolute(from)?, std::path::absolute(to)?);
    let out = client(config)?.post_within(
        "/api/projects/relocate",
        &json!({ "from": from, "given": given, "to": to }),
        Duration::from_secs(60),
    )?;
    println!(
        "moved {} notes and {} passages of conversation from {} to {}",
        out["notes"],
        out["passages"],
        out["from"].as_str().unwrap_or_default(),
        out["to"].as_str().unwrap_or_default()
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
            .and_then(|p| p.rsplit(std::path::is_separator).next())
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

/// This binary as hooks and MCP entries name it.
fn own_exe() -> Result<String> {
    Ok(crate::update::lasting_exe()?.to_string_lossy().to_string())
}

/// Register Delias with Claude Code, Claude Desktop and Codex, start the daemon
/// and see what extracts. A missing MCP entry of Claude Code's is added by the
/// `claude` CLI (it owns its config format); where that fails, or a stale one is
/// there, ~/.claude.json is edited in place.
pub fn install(config: &Config, after_update: bool) -> Result<()> {
    let exe = own_exe()?;
    let path = Config::claude_json_path();
    // No entry at all, as opposed to one pointing at an old path: the server
    // was not there, so sessions opened since an earlier install had no tool,
    // whatever greeting the store remembers from before (see below).
    // Codex is asked too: a greeting may have come from there, and its
    // sessions lean on the store-wide flag alone.
    let was_missing = !has_mcp_entry(&path)?
        && !crate::os::read_text(&Config::codex_home().join("config.toml"))
            .is_ok_and(|t| t.contains("[mcp_servers.delias]"));

    if registered_with(&path, &exe)? {
        println!("· MCP server already registered");
    } else if !has_mcp_entry(&path)? && register_via_cli(&exe) {
        println!("· registered MCP server via `claude mcp add`");
    } else {
        register_via_json(&path, &exe)?;
        println!("· registered MCP server in {}", path.display());
    }

    let hooks = Config::claude_settings_path();
    match install_hooks(&hooks, &exe, Start::CLAUDE_CODE)? {
        0 => println!("· hooks already registered"),
        n => println!("· registered {n} hooks in {}", hooks.display()),
    }
    if let Some(why) = hooks_do_not_run() {
        println!("  but {why}");
    }
    match install_commands(&Config::claude_dir())?.as_slice() {
        [] => println!(
            "· {} already there",
            command_names(&COMMANDS.map(|(name, ..)| name))
        ),
        written => println!("· wrote {} (new sessions)", command_names(written)),
    }
    let indicator = (!config.claude_indicator_off())
        .then(|| install_indicator(&Config::claude_dir(), config))
        .transpose()?;
    match indicator {
        None => println!(
            "· status line indicator left out, as you chose (delias setup --claude-indicator \
             true puts it back)"
        ),
        Some(0) => println!("· status line indicator already there"),
        _ => println!(
            "· added a status line row in Claude Code, `◆ delias personal · 2 found now · 4 saved this session` \
             (❖ work, ◇ off, ◌ down) (new sessions)"
        ),
    }
    for desktop in desktop_configs() {
        match register_desktop(&desktop, &exe, codex::set_here()) {
            Ok(false) => println!("· Claude Desktop chat: MCP server already registered"),
            Ok(true) => println!(
                "· registered MCP server for Claude Desktop chat — quit and reopen the app to use it"
            ),
            Err(e) => println!("· Claude Desktop chat: not registered: {e:#}"),
        }
        if let Some(said) = desktop_elsewhere(&desktop, &codex::set_here()) {
            println!("· Claude Desktop chat: {said}");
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
    client.stop_daemon();
    // While the daemon is down, so nothing greets in between. Only a store
    // that exists: a fresh one has no greeting to forget.
    if was_missing
        && config.db_path().exists()
        && let Ok(store) = crate::store::Store::open(&config.db_path())
    {
        crate::watcher::forget_first_greeting(&store).ok();
    }
    let daemon = client.ensure_current();
    // Held like the local model below: a choice that could not be saved is
    // reported, and what is left of the install is still done.
    let settled = settle_compute(config, &client);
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
/// Known limit: a store whose daemon never started with its model leaves
/// nothing to ask. Claude Code is then chosen over a local model that is down
/// or a key this shell lacks.
fn settle_compute(
    config: &Config,
    client: &ApiClient,
) -> Result<(crate::llm::Compute, Option<String>)> {
    use crate::claude_code::{DEFAULT_MODEL, LOGIN_DEADLINE, Why, usable};
    use crate::llm::Compute;

    match Compute::detect(config) {
        Ok(Compute::None) => {}
        Ok(found) => return Ok((found, None)),
        Err(why) => {
            // A file that cannot be read at all takes no other choice: an error.
            config.saved_compute()?;
            return Ok((Compute::None, Some(why)));
        }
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
        let cloud = match was.starts_with("ollama (") || was.starts_with("local (") {
            true => format!(
                "\nIf it is one of Ollama's cloud models, name it yourself: \"Fully local\" in\n\
                 {MODELS_PAGE}"
            ),
            false => String::new(),
        };
        return Ok((
            Compute::None,
            Some(format!(
                "Extraction last ran on {was}, which is not here now. Start it, or export its\n\
                 key, and run `delias setup`. To use your Claude Code instead:\n\
                 delias setup --claude-code{cloud}"
            )),
        ));
    }
    let asked_for = config.claude_code() == Some(true);
    // Nor is one that is here and not yet known to be local.
    if let Some(url) = crate::llm::unsure_of().filter(|_| !asked_for) {
        return Ok((
            Compute::None,
            Some(format!(
                "A model server answers at {url}, but did not say which of its models run in a\n\
                 cloud, so none was chosen. Run `delias setup` again, or name the model yourself:\n\
                 \"Fully local\" in {MODELS_PAGE}\n\
                 To use your Claude Code instead:\n\
                 delias setup --claude-code"
            )),
        ));
    }
    if config.claude_code() == Some(false) {
        return Ok((Compute::None, None));
    }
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
    client.stop_daemon();
    client.ensure_current()?;
    Ok((compute, None))
}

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
    let codex = crate::os::read_text(&Config::codex_home().join("hooks.json"))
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
    let calls = crate::watcher::history_calls(compute.stretch_chars());
    if matches!(compute, crate::llm::Compute::ClaudeCode { .. }) {
        println!(
            "  About {calls} calls through your Claude Code, against your Claude plan's limits, or"
        );
        println!("  billed one by one if it is signed in with a key.");
        // docs/models.md: $0.13 of calls to a percent. A stretch was measured
        // at $0.008 to $0.015.
        println!("  Roughly ten of them to one percent of a Team plan's five-hour window, worked");
        println!("  out from an earlier measurement; a smaller plan has less.");
        println!("  Past 80% of a limit Delias stops, and goes on once it resets.\n");
    } else {
        // The per-call figure in docs/models.md.
        println!(
            "  About {calls} calls: about ${:.2} on Anthropic's default model,",
            calls as f64 * 0.02
        );
        println!("  a quarter of that on OpenAI's, nothing on Google's free tier — and nothing at");
        println!("  all until a model is connected, since without one the queue simply waits.\n");
    }

    if !ask("  Distil these past sessions?", false)? {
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
    client.ensure_current()?;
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
    if let Some(unread) = out["unread"].as_u64().filter(|n| *n > 0) {
        println!(
            "· {unread} transcript(s) could not be read, which the log names \
             (deliasd.log). To read them too:  delias history"
        );
    }

    match crate::llm::Compute::detect(config).unwrap_or(crate::llm::Compute::None) {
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

    while Instant::now() < deadline {
        let status = client.get("/api/status")?;
        total = status["memories"]["total"].as_u64().unwrap_or(0);
        let left = status["jobs"]["queued"].as_u64().unwrap_or(0);

        if tty {
            use std::io::Write;
            print!("\r  {left} portion(s) left · {total} memories so far   ");
            std::io::stdout().flush().ok();
        }
        // Three is enough to prove it works. Waiting for all of them would
        // hold the terminal for several minutes.
        if total >= 3 || left == 0 {
            break;
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    if tty {
        print!("\r{:60}\r", "");
    }

    if total == 0 {
        // True whether the calls are still running or the filter found
        // nothing worth keeping, and we cannot tell those apart here.
        println!("  Nothing has landed yet — `delias list` will show memories as they appear.\n");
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
    let yes = !std::io::stdin().is_terminal() || ask("  Download it?", true)?;
    client.post("/api/local-embeddings", &json!({ "on": yes }))?;
    if !yes {
        println!("· left off; recall stays keyword-only. Later:  delias setup --local-embeddings");
    }
    Ok(())
}

/// Stop following transcripts, or start again.
pub fn capture(config: &Config, paused: bool) -> Result<()> {
    let client = ApiClient::new(config);
    client.ensure_current()?;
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

/// A yes/no question, answered by `answered`.
fn ask(question: &str, default: bool) -> Result<bool> {
    use std::io::Write;
    print!("{question} {} ", if default { "[Y/n]" } else { "[y/N]" });
    std::io::stdout().flush()?;
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    Ok(answered(&line, default))
}

/// `default`, unless `line` is the other answer spelled out.
fn answered(line: &str, default: bool) -> bool {
    let other: &[&str] = if default {
        &["n", "N", "no"]
    } else {
        &["y", "Y", "yes"]
    };
    default != other.contains(&line.trim())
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
        // connected would mislead exactly the person who set this key
        // *because* they have no model of their own.
        match crate::llm::Compute::detect(config).unwrap_or(crate::llm::Compute::None) {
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
        let guessed = guess_provider(&key);
        let Some(spec) = PROVIDERS.iter().find(|p| guessed == Some(p.label)) else {
            // Sent to the wrong one, it would take the conversations with it.
            anyhow::bail!(
                "this does not look like a key from Anthropic, Google, OpenAI, OpenRouter or \
                 Groq, so it was not saved. For any other: \"Which model Delias picks\" in \
                 {MODELS_PAGE}"
            );
        };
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
    client.ensure_current()?;
    let (found, note) = settle_compute(config, &client)?;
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
        let left = Compute::detect(config).unwrap_or(Compute::None);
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
    let saved = config
        .saved_compute()?
        .transpose()
        .map_err(anyhow::Error::msg)?;
    // Choosing a model is no yes to being billed, unless it takes one to run.
    let yes = model.is_none() || login(&config.home, LOGIN_DEADLINE) == Ok(Login::Billed);
    let saved = match saved {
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
        if register_codex_mcp(&codex.join("config.toml"), &own_exe()?, Some(on))? {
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
    } else if k.starts_with("AIza") || k.starts_with("AQ.") {
        Some("gemini")
    } else {
        None
    }
}

/// The onboarding moment. Ordered by how little the user has to give up:
/// what costs no extra money first.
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
    println!("     start it and run: delias setup      (it will be found automatically,");
    println!("     but not one of Ollama's cloud models: \"Fully local\" in");
    println!("     {MODELS_PAGE})\n");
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
    // All four cases: with a key and no provider behind it, naming a second
    // answerer would be wrong.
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
        // As the shell there names it.
        let var = match cfg!(windows) {
            true => format!("$env:{var}"),
            false => format!("${var}"),
        };
        println!("                   delias setup --steering-key \"{var}\"");
    }
}

/// Settings are read at startup, so they only take effect after a bounce.
/// `compute` is what it starts with, as far as the caller says: the queue
/// drains into a key or a local model, while Claude Code may have to wait.
fn restart_daemon(config: &Config, compute: &crate::llm::Compute) {
    use crate::llm::Compute;
    let client = ApiClient::new(config);
    client.stop_daemon();
    match client.ensure_current() {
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
            println!("{}", for_saving(serde_json::to_string_pretty(&s)?));
        }
        // By this very answer: asked again, one that has come up would say so.
        Err(e) if e.is::<ureq::Error>() => {
            println!("daemon: not running (try `delias daemon start`)");
        }
        Err(e) => println!("daemon: {e}"),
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
            let mut file = crate::os::private_file(&path)?;
            std::io::Write::write_all(&mut file, text.as_bytes())?;
            println!("· {} memories written to {}", rows.len(), path.display());
        }
        None => {
            // Not before the store is open: opening can hand a new key to a
            // child process, where a failed write has to stay an error.
            end_quietly_on_a_closed_pipe();
            println!("{}", for_saving(text));
        }
    }
    Ok(())
}

/// JSON for a program or a file to take from our output. PowerShell reads what
/// a program prints in its console's own code page, and passes on what it read.
fn for_saving(json: String) -> String {
    match cfg!(windows) {
        true => ascii(&json),
        false => json,
    }
}

/// The same JSON in ASCII alone, which every code page reads alike.
fn ascii(json: &str) -> String {
    let mut out = String::with_capacity(json.len());
    for c in json.chars() {
        if c.is_ascii() {
            out.push(c);
            continue;
        }
        for unit in c.encode_utf16(&mut [0; 2]) {
            out += &format!("\\u{unit:04x}");
        }
    }
    out
}

/// From here on `delias search x | head -1` ends as `grep` would, instead of
/// aborting on the closed pipe. The end is at once, so nothing but printing
/// may be left to do.
pub fn end_quietly_on_a_closed_pipe() {
    #[cfg(unix)]
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL)
    };
    // Windows has no signal for it: `println!` panics.
    #[cfg(windows)]
    {
        let others = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |panic| {
            let said = panic.payload_as_str().unwrap_or_default();
            // Its two words for a pipe that nobody reads.
            let closed = ["(os error 109)", "(os error 232)"];
            if closed.iter().any(|e| said.ends_with(e)) {
                std::process::exit(1);
            }
            others(panic)
        }));
    }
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
    // One line, in whatever way a program or a file writes it.
    let mut line = Vec::new();
    std::io::BufRead::read_until(&mut std::io::stdin().lock(), b'\n', &mut line)?;
    let key = crate::encrypt::Key::parse(&crate::os::text(line).unwrap_or_default()).context(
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
        crate::os::read_text(&file).with_context(|| format!("reading {}", file.display()))?;
    let doc: serde_json::Value = serde_json::from_str(&text)?;
    let rows: Vec<crate::store::Memory> =
        serde_json::from_value(doc.get("memories").cloned().unwrap_or_default())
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
