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
}
fn main() {
    if let Err(e) = run() {
        eprintln!("{e}");
        std::process::exit(1);
    }
}
fn run() -> Result<(), Box<dyn std::error::Error>> {
    let Command::Init { state_dir, name } = Cli::parse().command;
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
