#![forbid(unsafe_code)]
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
        Command::Serve { state_dir, listen } => {
            tokio::runtime::Runtime::new()?.block_on(async {
                let mut server = nova_core::daemon::serve::start(nova_core::daemon::serve::Config { state_dir, listen }).await.map_err(|e| e.to_string())?;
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
        None => {
            let xdg = std::env::var_os("XDG_STATE_HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute());
            xdg.or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))
                .ok_or("cannot determine state directory; pass --state-dir")?
                .join("nova-core")
        }
    };
    let now = i64::try_from(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())?;
    let report = nova_core::daemon::init::init(&dir, &name, now)?;
    println!("CA fingerprint (SHA-384): {}", report.ca_fingerprint);
    println!("Server names: {}", report.names.join(", "));
    Ok(())
}
