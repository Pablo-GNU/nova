#![forbid(unsafe_code)]
mod brain;

use clap::{Parser, Subcommand};
use std::{
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Parser)]
#[command(version, about = "Manage the nova core")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}
#[derive(Subcommand)]
enum Command {
    /// Manage the private Gentle Shell brain
    Brain {
        /// State directory (default: $XDG_STATE_HOME/nova-core or ~/.local/state/nova-core)
        #[arg(long)]
        state_dir: Option<PathBuf>,
        /// setup [--node <path>], status, shell, or arguments forwarded to gentle-shell
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<std::ffi::OsString>,
    },
    /// Create the core CA, server identity, and database
    Init {
        /// State directory (default: $XDG_STATE_HOME/nova-core or ~/.local/state/nova-core)
        #[arg(long)]
        state_dir: Option<PathBuf>,
        /// Server DNS name or IP address (repeatable)
        #[arg(long, required = true)]
        name: Vec<String>,
    },
    /// Accept approved nodes and track presence
    Serve {
        /// Initialized core state directory
        #[arg(long)]
        state_dir: PathBuf,
        /// TCP address to listen on (LAN/Tailscale only)
        #[arg(long)]
        listen: std::net::SocketAddr,
        /// Seconds of inactivity before proactive announcements
        #[arg(long, default_value_t = 120)]
        announcement_idle_secs: u64,
    },
}
fn main() {
    if let Err(e) = run() {
        eprintln!("{e}");
        std::process::exit(1);
    }
}
fn run() -> Result<(), Box<dyn std::error::Error>> {
    let (state_dir, name) = match Cli::parse().command {
        Command::Init { state_dir, name } => (state_dir, name),
        Command::Brain { state_dir, args } => {
            let dir = state_dir
                .or_else(nova_core::daemon::default_state_dir)
                .ok_or("cannot determine state directory; pass --state-dir")?;
            std::process::exit(brain::run(&dir, &args)?);
        }
        Command::Serve {
            state_dir,
            listen,
            announcement_idle_secs,
        } => {
            tokio::runtime::Runtime::new()?.block_on(async {
                let mut server = nova_core::daemon::serve::start_with_announcement_config(nova_core::daemon::serve::Config { state_dir, listen }, nova_core::daemon::serve::AnnouncementConfig { idle: std::time::Duration::from_secs(announcement_idle_secs) }).await.map_err(|e| e.to_string())?;
                eprintln!("listening on {}", server.local_addr);
                #[cfg(unix)]
                {
                    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).map_err(|e| e.to_string())?;
                    tokio::select! { result = tokio::signal::ctrl_c() => { result.map_err(|e| e.to_string())?; }, _ = term.recv() => {}, result = server.finished() => return Err(format!("server stopped unexpectedly: {result:?}")) }
                }
                #[cfg(not(unix))]
                tokio::select! { result = tokio::signal::ctrl_c() => { result.map_err(|e| e.to_string())?; }, result = server.finished() => return Err(format!("server stopped unexpectedly: {result:?}")) }
                server.shutdown().await;
                Ok::<(), String>(())
            })?;
            return Ok(());
        }
    };
    let dir = match state_dir {
        Some(p) => p,
        None => nova_core::daemon::default_state_dir()
            .ok_or("cannot determine state directory; pass --state-dir")?,
    };
    let now = i64::try_from(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())?;
    let report = nova_core::daemon::init::init(&dir, &name, now)?;
    println!("CA fingerprint (SHA-384): {}", report.ca_fingerprint);
    println!("Server names: {}", report.names.join(", "));
    Ok(())
}
