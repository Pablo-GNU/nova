#![forbid(unsafe_code)]

use clap::{Parser, Subcommand};
use nova_pair::{App, ClientInfo, PairingClient, State, Status};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

const UNINITIALIZED: &str =
    "uninitialized: no identity yet (created by the first `nova-client run`)";

#[derive(Parser)]
#[command(version, about = "Manage the local nova client")]
struct Cli {
    /// State directory (default: $XDG_STATE_HOME/nova-client or ~/.local/state/nova-client)
    #[arg(long, global = true)]
    state_dir: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Show durable state and fingerprints (not live connection status)
    Status,
    /// Print the local key fingerprint for pairing review
    Fingerprint,
    /// Forget the pinned core and certificate; return to unpaired
    Reset {
        /// Do not ask for confirmation
        #[arg(long)]
        yes: bool,
    },
    /// Run the bound client (WSL stdio mode not yet implemented)
    Run,
}

fn state_dir(path: Option<PathBuf>) -> Result<PathBuf, String> {
    if let Some(path) = path {
        return Ok(path);
    }
    if let Some(xdg) = std::env::var_os("XDG_STATE_HOME").filter(|s| !s.is_empty()) {
        let path = PathBuf::from(xdg);
        if path.is_absolute() {
            return Ok(path.join("nova-client"));
        }
    }
    std::env::var_os("HOME")
        .filter(|s| !s.is_empty())
        .map(|home| PathBuf::from(home).join(".local/state/nova-client"))
        .ok_or_else(|| "cannot determine state directory; use --state-dir".into())
}

fn inspect(dir: &Path) -> Result<Option<Status>, String> {
    match std::fs::symlink_metadata(dir.join("identity.pem")) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            match std::fs::symlink_metadata(dir.join("bound.json")) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
                Ok(_) => return Err("bound state exists without an identity".into()),
                Err(e) => return Err(e.to_string()),
            }
        }
        Err(e) => return Err(e.to_string()),
        Ok(_) => {}
    }
    PairingClient::inspect(dir, App::Client)
        .map(Some)
        .map_err(|e| e.to_string())
}

enum ExitStatus {
    Success,
    Unpaired,
}

fn execute(cli: Cli) -> Result<ExitStatus, String> {
    let dir = state_dir(cli.state_dir)?;
    match cli.command {
        Command::Status => match inspect(&dir)? {
            None => println!("{UNINITIALIZED}"),
            Some(s) => {
                let state = match s.state {
                    State::Unpaired => "unpaired",
                    State::Announcing => "announcing",
                    State::Bound => "bound",
                };
                println!("state: {state}\nfingerprint: {}", s.fingerprint);
                if let Some(id) = s.node_id {
                    println!("node id: {id}");
                }
                if let Some(role) = s.role {
                    println!("role: {role}");
                }
                if let Some(fp) = s.core_fingerprint {
                    println!("pinned core fingerprint: {fp}");
                }
                if s.state == State::Bound {
                    println!("core addresses: {}", s.core_addrs.join(", "));
                    println!("connection: unavailable (status is read-only and cannot see the live connection)");
                }
            }
        },
        Command::Fingerprint => match inspect(&dir)? {
            Some(s) => println!("{}", s.fingerprint),
            None => return Err(UNINITIALIZED.into()),
        },
        Command::Reset { yes } => {
            if !matches!(
                inspect(&dir)?,
                Some(Status {
                    state: State::Bound,
                    ..
                })
            ) {
                println!("not bound; nothing to reset");
                return Ok(ExitStatus::Success);
            }
            if !yes {
                eprint!("Forget the pinned core and rotate the identity? [y/N] ");
                io::stderr().flush().map_err(|e| e.to_string())?;
                let mut answer = String::new();
                io::stdin()
                    .read_line(&mut answer)
                    .map_err(|e| e.to_string())?;
                if !matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
                    println!("reset cancelled");
                    return Ok(ExitStatus::Success);
                }
            }
            let info = ClientInfo {
                name: String::new(),
                os: String::new(),
                user: String::new(),
            };
            let client = PairingClient::open(&dir, App::Client, info).map_err(|e| e.to_string())?;
            if client.state() != State::Bound {
                println!("not bound; nothing to reset");
                return Ok(ExitStatus::Success);
            }
            client.reset().map_err(|e| e.to_string())?;
            println!("reset; new fingerprint: {}", client.fingerprint());
        }
        Command::Run => {
            let info = ClientInfo {
                name: String::new(),
                os: String::new(),
                user: String::new(),
            };
            let client = PairingClient::open(&dir, App::Client, info).map_err(|e| e.to_string())?;
            let credentials = match client.bound_credentials().map_err(|e| e.to_string())? {
                Some(credentials) => credentials,
                None => {
                    eprintln!("not paired: pairing mode is not yet available; on core use `nova node add <address>`, and check `nova-client status`");
                    return Ok(ExitStatus::Unpaired);
                }
            };
            let config = nova_link::Config::new(&credentials.node_id);
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|e| e.to_string())?;
            runtime.block_on(nova_client::run::serve(credentials, config, shutdown()))?;
        }
    }
    Ok(ExitStatus::Success)
}

async fn shutdown() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        match signal(SignalKind::terminate()) {
            Ok(mut term) => {
                tokio::select! { _ = tokio::signal::ctrl_c() => {}, _ = term.recv() => {} }
            }
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

fn main() {
    match execute(Cli::parse()) {
        Ok(ExitStatus::Success) => {}
        Ok(ExitStatus::Unpaired) => std::process::exit(2),
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    }
}
