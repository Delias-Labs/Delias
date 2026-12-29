use clap::{Parser, Subcommand};
use delias::config::Config;
use delias::{api_client, cli, daemon, hook, mcp};

#[derive(Parser)]
#[command(
    name = "delias",
    version,
    about = "Delias — local memory layer for AI agents"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Daemon management
    Daemon {
        #[command(subcommand)]
        action: DaemonAction,
    },
    /// Register Delias with Claude Code and Codex, and start the daemon
    Install {
        /// Run by `delias update` with the new binary: register, restart the
        /// daemon, and leave out the first-install onboarding
        #[arg(long, hide = true)]
        after_update: bool,
    },
    /// Install a newer version if there is one, after asking. Also where
    /// looking for one and installing it unasked are switched
    Update {
        /// Only say whether a newer version is out
        #[arg(long)]
        check: bool,
        /// Install without asking
        #[arg(long, short)]
        yes: bool,
        /// Whether the daemon looks for a new version once a day (on by
        /// default; it sends one request to GitHub naming this version)
        #[arg(long)]
        daily_check: Option<bool>,
        /// Whether a new version is installed without asking (off by default)
        #[arg(long)]
        auto: Option<bool>,
    },
    /// Connect a model for extraction (your Claude Code, a key, or one
    /// running locally)
    Setup {
        /// API key — the provider is inferred from its shape
        #[arg(short, long)]
        key: Option<String>,
        /// Override the model to use
        #[arg(short, long)]
        model: Option<String>,
        /// The local embedding model, for recall by meaning without a
        /// provider that offers embeddings: downloads it (the default where
        /// it is needed), or with `false` stops using it and deletes it
        #[arg(long, num_args = 0..=1, default_missing_value = "true")]
        local_embeddings: Option<bool>,
        /// Whether the agent you already use is asked to save its own
        /// memories, once per portion of a session. On by default; `false`
        /// stops it being asked
        #[arg(long, num_args = 0..=1, default_missing_value = "true")]
        agent_writes: Option<bool>,
        /// Whether a session's first message, and its first after a
        /// compaction, carry a brief your extraction model writes from what
        /// memory has for it: one call per session start and compaction. On
        /// whenever a model is connected; `false` asks the agent to recall
        /// instead
        #[arg(long, num_args = 0..=1, default_missing_value = "true",
              conflicts_with_all = ["key", "model", "local_embeddings", "agent_writes",
                                    "steering_key", "steering_model"])]
        brief: Option<bool>,
        /// Whether your conversations are kept word for word on this machine
        /// for recall to search. On by default; `false` stops it and deletes
        /// what is kept
        #[arg(long, num_args = 0..=1, default_missing_value = "true",
              conflicts_with_all = ["key", "model", "local_embeddings", "agent_writes",
                                    "steering_key", "steering_model", "brief"])]
        archive: Option<bool>,
        /// Key for a decision model to answer the steering check — faster
        /// and cheaper than the model doing extraction, which answers it
        /// otherwise. Optional: with no key nothing about the check changes.
        /// Setting it sends the conversation behind a flagged memory to that
        /// service, and each sentence you re-tell with your earlier wording
        /// of it and the last 400 characters of the agent's message before
        /// it, and, for one that reads as a rule, the message you typed it
        /// in. A memory your agent saves goes there too, with the stored one
        /// it may repeat or replace; `""` takes it back out
        #[arg(long)]
        steering_key: Option<String>,
        /// Which decision model answers the steering check, when a key for
        /// one is set
        #[arg(long)]
        steering_model: Option<String>,
        /// Make this install one person's in a team: its unlabelled memories,
        /// and everything it stores from now on, are labelled
        /// `person:<name>`, and work memories `work:<name>`. A short alias is
        /// enough; it travels with exports
        #[arg(long, conflicts_with_all = ["key", "model", "local_embeddings", "agent_writes",
                                          "steering_key", "steering_model", "brief", "archive"])]
        person: Option<String>,
        /// Whether Claude Code keeps Delias's row under the prompt
        /// (`❖ delias work · 2 found now · 4 saved this session`). On unless
        /// you set false
        #[arg(long, num_args = 0..=1, default_missing_value = "true",
              conflicts_with_all = ["key", "model", "local_embeddings", "agent_writes",
                                    "steering_key", "steering_model", "brief", "archive",
                                    "person"])]
        claude_indicator: Option<bool>,
        /// Whether Codex's footer shows Delias (`❖ delias work · 2 found now ·
        /// 4 saved this session`) after the items you chose for it, through
        /// its experimental status line providers. On unless you set false, or
        /// have a status line provider of your own
        #[arg(long, num_args = 0..=1, default_missing_value = "true",
              conflicts_with_all = ["key", "model", "local_embeddings", "agent_writes",
                                    "steering_key", "steering_model", "brief", "archive",
                                    "person", "claude_indicator"])]
        codex_statusline: Option<bool>,
        /// Whether Delias extracts through your own Claude Code (`claude
        /// -p`), spending the limits of the plan it is signed in to and
        /// stopping at 80% of them. `install` and plain `setup` choose it when
        /// you have a Claude plan and neither a key nor a local model. `true`
        /// is a lasting yes to whatever it is signed in with, also when calls
        /// are billed one by one or the plan's use is not reported; with
        /// `--model` on a plan it only picks the model. `false` never uses it
        #[arg(long, num_args = 0..=1, default_missing_value = "true",
              conflicts_with_all = ["key", "local_embeddings", "agent_writes", "steering_key",
                                    "steering_model", "brief", "archive", "person",
                                    "claude_indicator",
                                    "codex_statusline"])]
        claude_code: Option<bool>,
    },
    /// Run the MCP server over stdio (used by agents, not by humans)
    #[command(hide = true)]
    Mcp {
        /// Serve no single project: recall searches every one, and what is
        /// remembered goes to the global shelf (Claude Desktop's chat)
        #[arg(long)]
        no_project: bool,
    },
    /// The local embedding model, run as a child of the daemon (not for humans)
    #[command(hide = true)]
    EmbedWorker {
        dir: std::path::PathBuf,
        /// Convert a fresh download to f16 and exit
        #[arg(long)]
        halve: bool,
    },
    /// Claude Code hook entrypoint (not for humans)
    #[command(hide = true)]
    Hook {
        /// session-start | prompt | tool-done | pre-compact | session-end | stop
        event: String,
    },
    /// Check everything and repair what can be repaired
    Doctor {
        /// Check only: repair, start and write nothing (what /delias:doctor shows)
        #[arg(long, hide = true)]
        report: bool,
    },
    /// Stop remembering anything until resumed
    Pause,
    /// Start remembering again
    Resume,
    /// Distil sessions that happened before Delias was installed
    History {
        /// Do not read them — follow transcripts from here on instead
        #[arg(long)]
        forward: bool,
    },
    /// Open the local dashboard in a browser
    Dashboard,
    /// Show daemon status and memory counts
    Status,
    /// Store a memory by hand
    Remember {
        /// The memory text
        content: String,
        /// episodic | semantic | procedural
        #[arg(short, long, default_value = "semantic")]
        r#type: String,
        /// Short topic key, e.g. "package manager"
        #[arg(short, long)]
        subject: Option<String>,
        /// Project this belongs to (defaults to global)
        #[arg(short, long)]
        project: Option<String>,
        /// Replace an existing memory instead of adding one
        #[arg(long, value_name = "ID")]
        supersedes: Option<String>,
    },
    /// Write every memory to a JSON-LD file (works with the daemon stopped)
    Export {
        /// Where to write; stdout if omitted
        #[arg(short, long)]
        out: Option<std::path::PathBuf>,
    },
    /// Read memories back from an export; rows already present are skipped
    Import { file: std::path::PathBuf },
    /// The key the store is encrypted with: print it to keep a copy, or
    /// restore it on a new machine
    Key {
        #[command(subcommand)]
        action: KeyAction,
    },
    /// List stored memories
    List {
        #[arg(short, long)]
        project: Option<String>,
        #[arg(short, long)]
        r#type: Option<String>,
        /// Include superseded and forgotten memories
        #[arg(short, long)]
        all: bool,
        #[arg(short, long, default_value_t = 50)]
        limit: i64,
    },
    /// Search memories, by words and, when something makes vectors, by meaning
    Search {
        #[arg(required = true)]
        terms: Vec<String>,
        #[arg(short, long)]
        project: Option<String>,
        #[arg(short, long)]
        r#type: Option<String>,
        #[arg(short, long, default_value_t = 20)]
        limit: i64,
        /// Raw JSON output
        #[arg(long)]
        json: bool,
    },
    /// Show one memory with its provenance and supersede chain
    Show { id: String },
    /// Edit a memory in place (opens $EDITOR when no flags are given)
    Edit {
        id: String,
        #[arg(short, long)]
        content: Option<String>,
        #[arg(short, long)]
        subject: Option<String>,
    },
    /// Forget everything one session saved, and bring back what it replaced
    /// (e.g. a fork that tried an idea you dropped)
    Discard {
        /// The session id, or at least its first 8 characters
        session: String,
    },
    /// Make one session personal, work or no-record from now on. A work
    /// session sees only work memories, what was shared with them and your
    /// pinned rules, and what it saves is work; a no-record session keeps nothing. What it saved
    /// before keeps its label
    Session {
        /// personal | work | off
        #[arg(value_parser = ["personal", "work", "off"])]
        mode: String,
        /// The session id, or at least its first 8 characters. Without it:
        /// the agent's session this runs in, else the newest in this folder
        session: Option<String>,
    },
    /// Move one memory to personal or work. A memory keeps the mode of the
    /// session stretch it was said in; this is how to change your mind
    Move {
        id: String,
        /// personal | work
        #[arg(value_parser = ["personal", "work"])]
        mode: String,
    },
    /// Tell Delias a project folder was moved or renamed, so its memory is
    /// found from the new place. Only for a move it could not see: to another
    /// disk or machine, or made before this version. Any other is noticed
    /// when a session starts there. It cannot be undone
    Relocate {
        /// Where the folder was
        old: std::path::PathBuf,
        /// Where it is now
        new: std::path::PathBuf,
    },
    /// Rules you had to tell your agent twice: those pinned, shown at every
    /// session start, and candidates waiting for you
    Rules {
        /// Pin a waiting candidate, so sessions are shown it
        #[arg(long, value_name = "ID")]
        pin: Option<String>,
        #[command(subcommand)]
        action: Option<RulesAction>,
    },
    /// Hide a memory; --hard deletes it and its whole version history
    Forget {
        id: String,
        #[arg(long)]
        hard: bool,
    },
}

#[derive(Subcommand)]
enum KeyAction {
    /// Print the key (`delias-key-` and 64 hex characters) to keep in a password manager
    Show {
        /// Print it even inside an agent's session, where it lands in the
        /// transcript the agent and Delias read
        #[arg(long)]
        here: bool,
    },
    /// Read a key from stdin and keep it, once it opens the store
    Restore,
}

#[derive(Subcommand)]
enum RulesAction {
    /// Remove a pin or a candidate, or with `waiting` every candidate
    Forget {
        #[arg(value_name = "ID|waiting")]
        id: String,
    },
}

#[derive(Subcommand)]
enum DaemonAction {
    /// Run the daemon in the foreground
    Run,
    /// Start the daemon in the background
    Start,
    /// Stop a running daemon
    Stop,
}

fn main() -> anyhow::Result<()> {
    use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt};
    // `DELIAS_LOG=debug` for the timings and decisions the daemon otherwise
    // keeps to itself; anything unparseable means INFO. Only for Delias's own
    // lines: below INFO the libraries write out whole requests, with the keys
    // and the memories in them.
    let level = std::env::var("DELIAS_LOG")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(tracing::Level::INFO);
    let shown = tracing_subscriber::filter::Targets::new()
        .with_default(level.min(tracing::Level::INFO))
        .with_target("delias", level);
    tracing_subscriber::fmt()
        .with_max_level(level)
        // Colour on a terminal, plain in the log file a background daemon
        // writes: escape codes in a file are noise the doctor would show.
        .with_ansi(std::io::IsTerminal::is_terminal(&std::io::stderr()))
        .with_target(false)
        // stderr, always: stdout is the MCP stdio transport and a stray log
        // line there corrupts the protocol.
        .with_writer(std::io::stderr)
        .finish()
        .with(shown)
        .init();
    let cli = Cli::parse();
    // Only the commands that ask the daemon and print. One that changes or
    // starts something must not be ended by its reader halfway through.
    if matches!(
        cli.command,
        Command::List { .. }
            | Command::Search { .. }
            | Command::Show { .. }
            | Command::Rules { action: None, .. }
            | Command::Status
            | Command::Doctor { report: true }
    ) {
        cli::end_quietly_on_a_closed_pipe();
    }
    let config = Config::load();
    match cli.command {
        Command::Daemon { action } => match action {
            DaemonAction::Run => daemon::run(config),
            DaemonAction::Start => {
                let client = api_client::ApiClient::new(&config);
                if client.healthy() {
                    println!("daemon already running on {}", config.base_url());
                    return Ok(());
                }
                client.ensure_daemon()?;
                println!("daemon started on {}", config.base_url());
                Ok(())
            }
            DaemonAction::Stop => {
                let client = api_client::ApiClient::new(&config);
                if client.post("/api/shutdown", &serde_json::json!({})).is_ok() {
                    println!("daemon stopped");
                } else if let Ok(pid) = std::fs::read_to_string(config.pid_path())
                    && is_ours(pid.trim())
                {
                    // pidfile fallback for a wedged daemon — only if that pid
                    // is still ours: a pidfile left by a crash can name a
                    // process that has since reused the number.
                    std::process::Command::new("kill")
                        .arg(pid.trim())
                        .status()?;
                    println!("daemon killed (pid {})", pid.trim());
                } else {
                    println!("daemon not running");
                }
                Ok(())
            }
        },
        Command::Install { after_update } => cli::install(&config, after_update),
        Command::Update {
            check,
            yes,
            daily_check,
            auto,
        } => match (daily_check, auto) {
            (None, None) => delias::update::run(check, yes),
            (daily_check, auto) => cli::update_settings(&config, daily_check, auto),
        },
        Command::Setup {
            brief: Some(on), ..
        } => cli::brief(&config, on),
        Command::Setup {
            archive: Some(on), ..
        } => cli::archive(&config, on),
        Command::Setup {
            person: Some(name), ..
        } => cli::person(&config, &name),
        Command::Setup {
            claude_indicator: Some(on),
            ..
        } => cli::claude_indicator(&config, on),
        Command::Setup {
            codex_statusline: Some(on),
            ..
        } => cli::codex_statusline(&config, on),
        Command::Setup {
            claude_code: Some(on),
            model,
            ..
        } => cli::claude_code(&config, on, model),
        Command::Setup {
            key,
            model,
            local_embeddings,
            agent_writes,
            steering_key,
            steering_model,
            brief: None,
            archive: None,
            person: None,
            claude_indicator: None,
            codex_statusline: None,
            claude_code: None,
        } => cli::setup(
            &config,
            key,
            model,
            local_embeddings,
            agent_writes,
            steering_key,
            steering_model,
        ),
        Command::History { forward } => cli::history(&config, forward),
        Command::Doctor { report } => cli::doctor(&config, report),
        Command::Pause => cli::capture(&config, true),
        Command::Resume => cli::capture(&config, false),
        Command::Mcp { no_project } => mcp::serve_stdio(&config, no_project),
        Command::EmbedWorker { dir, halve: true } => delias::local_embed::halve(&dir),
        Command::EmbedWorker { dir, .. } => delias::local_embed::serve_worker(&dir),
        // Always succeeds: a failing hook would break the user's agent.
        Command::Hook { event } => {
            hook::run(&event, &config);
            Ok(())
        }
        Command::Dashboard => cli::dashboard(&config),
        Command::Status => cli::status(&config),
        Command::Remember {
            content,
            r#type,
            subject,
            project,
            supersedes,
        } => cli::remember(&config, content, r#type, subject, project, supersedes),
        Command::Export { out } => cli::export(&config, out),
        Command::Import { file } => cli::import(&config, file),
        Command::Key {
            action: KeyAction::Show { here },
        } => cli::key_show(&config, here),
        Command::Key {
            action: KeyAction::Restore,
        } => cli::key_restore(&config),
        Command::List {
            project,
            r#type,
            all,
            limit,
        } => cli::list(&config, project, r#type, all, limit),
        Command::Search {
            terms,
            project,
            r#type,
            limit,
            json,
        } => cli::search(&config, terms, project, r#type, limit, json),
        Command::Show { id } => cli::show(&config, id),
        Command::Edit {
            id,
            content,
            subject,
        } => cli::edit(&config, id, content, subject),
        Command::Rules { pin, action } => {
            cli::rules(&config, pin, action.map(|RulesAction::Forget { id }| id))
        }
        Command::Forget { id, hard } => cli::forget(&config, id, hard),
        Command::Discard { session } => cli::discard(&config, &session),
        Command::Session { mode, session } => cli::session(&config, &mode, session),
        Command::Relocate { old, new } => cli::relocate(&config, &old, &new),
        Command::Move { id, mode } => cli::move_label(&config, &id, &mode),
    }
}

/// Is `pid` a running process of ours?
fn is_ours(pid: &str) -> bool {
    std::process::Command::new("ps")
        .args(["-p", pid, "-o", "comm="])
        .output()
        .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("delias"))
}
