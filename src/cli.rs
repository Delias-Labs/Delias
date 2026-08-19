use crate::api_client::ApiClient;
use crate::config::Config;
use crate::store::{iso, Memory};
use anyhow::Result;
use serde_json::json;

fn client(config: &Config) -> Result<ApiClient> {
    let c = ApiClient::new(config);
    c.ensure_daemon()?;
    Ok(c)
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
    if pairs.is_empty() { String::new() } else { format!("?{}", pairs.join("&")) }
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
    println!("  version    {}", m.version);
    println!("  source     {} ({})", m.source, m.agent);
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
            println!("  {marker} v{}  {}  {}", i + 1, iso(c.updated_at)[..10].to_string(), c.content);
        }
    }
    Ok(())
}

pub fn edit(config: &Config, id: String, content: Option<String>, subject: Option<String>) -> Result<()> {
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
    let updated: Memory = serde_json::from_value(
        client.put(&format!("/api/memories/{id}"), &json!({"content": content, "subject": subject}))?,
    )?;
    println!("updated");
    print_memory(&updated);
    Ok(())
}

fn via_editor(initial: &str) -> Result<String> {
    let editor = std::env::var("EDITOR")
        .or_else(|_| std::env::var("VISUAL"))
        .unwrap_or_else(|_| "vi".into());
    let path = std::env::temp_dir().join(format!("noesis-edit-{}.txt", std::process::id()));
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

pub fn forget(config: &Config, id: String, hard: bool) -> Result<()> {
    let q = if hard { "?hard=true" } else { "" };
    client(config)?.delete(&format!("/api/memories/{id}{q}"))?;
    println!("{} {id}", if hard { "deleted" } else { "forgotten" });
    Ok(())
}

pub fn status(config: &Config) -> Result<()> {
    let client = ApiClient::new(config);
    match client.get("/api/status") {
        Ok(s) => {
            println!("daemon: running on {}", config.base_url());
            println!("{}", serde_json::to_string_pretty(&s)?);
        }
        Err(_) => println!("daemon: not running (try `noesis daemon start`)"),
    }
    Ok(())
}
