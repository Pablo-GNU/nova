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
    /// Manage the existing core server certificate
    Cert {
        #[command(subcommand)]
        command: CertCommand,
    },
    /// Accept approved nodes and track presence
    Serve {
        /// Initialized core state directory
        #[arg(long)]
        state_dir: PathBuf,
        /// TCP addresses in advertised order (repeat or comma-separate; duplicates rejected; first required, others retried)
        #[arg(long, required = true, value_delimiter = ',')]
        listen: Vec<std::net::SocketAddr>,
        /// Seconds of inactivity before proactive announcements
        #[arg(long, default_value_t = 120)]
        announcement_idle_secs: u64,
    },
}
#[derive(Subcommand)]
enum CertCommand {
    /// Reissue the server leaf with additional DNS/IP names using the existing CA (restart required)
    Reissue {
        /// State directory (default: $XDG_STATE_HOME/nova-core or ~/.local/state/nova-core)
        #[arg(long)]
        state_dir: Option<PathBuf>,
        /// Additional server DNS name or IP address (repeatable)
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
#[cfg(test)]
mod listen_tests {
    use super::*;

    #[test]
    fn serve_accepts_single_and_ordered_multiple_addresses() {
        let parse = |args: &[&str]| match Cli::try_parse_from(args).unwrap().command {
            Command::Serve { listen, .. } => listen.iter().map(ToString::to_string).collect::<Vec<_>>(),
            _ => panic!("expected serve"),
        };
        assert_eq!(parse(&["nova-core", "serve", "--state-dir", "state", "--listen", "127.0.0.1:7443"]), ["127.0.0.1:7443"]);
        assert_eq!(parse(&["nova-core", "serve", "--state-dir", "state", "--listen", "127.0.0.1:7443,127.0.0.1:7444"]), ["127.0.0.1:7443", "127.0.0.1:7444"]);
        assert_eq!(parse(&["nova-core", "serve", "--state-dir", "state", "--listen", "127.0.0.1:7443", "--listen", "127.0.0.1:7444"]), ["127.0.0.1:7443", "127.0.0.1:7444"]);
        assert!(Cli::try_parse_from(["nova-core", "serve", "--state-dir", "state", "--listen", "127.0.0.1:7443,"]).is_err());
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
        Command::Cert { command: CertCommand::Reissue { state_dir, name } } => {
            let dir = state_dir.or_else(nova_core::daemon::default_state_dir)
                .ok_or("cannot determine state directory; pass --state-dir")?;
            let now = i64::try_from(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())?;
            let report = nova_core::daemon::init::reissue_server(&dir, &name, now)?;
            println!("CA fingerprint (SHA-384): {}", report.ca_fingerprint);
            println!("Server names: {}", report.names.join(", "));
            println!("Previous certificate: {}", dir.join("server/server.crt.bak").display());
            println!("Restart nova-core to load the reissued certificate.");
            return Ok(());
        }
        Command::Serve {
            state_dir,
            listen,
            announcement_idle_secs,
        } => {
            tokio::runtime::Runtime::new()?.block_on(async {
                let mut server = nova_core::daemon::serve::start_multi_with_announcement_config(nova_core::daemon::serve::Config { state_dir, listen: listen[0] }, listen, nova_core::daemon::serve::AnnouncementConfig { idle: std::time::Duration::from_secs(announcement_idle_secs) }).await.map_err(|e| e.to_string())?;
                for addr in &server.local_addrs { eprintln!("configured listener {addr}"); }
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
