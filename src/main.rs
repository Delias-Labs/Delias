mod api_client;
mod config;
mod daemon;
mod store;

use clap::{Parser, Subcommand};
use config::Config;

#[derive(Parser)]
#[command(name = "noesis", version, about = "Noesis — local memory layer for AI agents")]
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
    /// Show daemon status and memory counts
    Status,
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
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .with_target(false)
        .init();
    let cli = Cli::parse();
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
                client.ensure_daemon(&config)?;
                println!("daemon started on {}", config.base_url());
                Ok(())
            }
            DaemonAction::Stop => {
                let client = api_client::ApiClient::new(&config);
                if client.post("/api/shutdown", &serde_json::json!({})).is_ok() {
                    println!("daemon stopped");
                } else if let Ok(pid) = std::fs::read_to_string(config.pid_path()) {
                    // pidfile fallback for a wedged daemon
                    std::process::Command::new("kill").arg(pid.trim()).status()?;
                    println!("daemon killed (pid {})", pid.trim());
                } else {
                    println!("daemon not running");
                }
                Ok(())
            }
        },
        Command::Status => {
            let client = api_client::ApiClient::new(&config);
            match client.get("/api/status") {
                Ok(s) => {
                    println!("daemon: running on {}", config.base_url());
                    println!("{}", serde_json::to_string_pretty(&s)?);
                }
                Err(_) => println!("daemon: not running (try `noesis daemon start`)"),
            }
            Ok(())
        }
    }
}
