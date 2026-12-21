#![forbid(unsafe_code)]

use clap::{Parser, Subcommand};
use nova_pair::{App, ClientInfo, PairingClient, State, Status};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

mod mcp;
mod registration;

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
    /// Serve local desktop tools over MCP stdio
    Mcp {
        /// Override the controller label sent to core
        #[arg(long, value_parser = nonempty_name)]
        caller: Option<String>,
    },
    /// Pair if needed, then run the client
    Run {
        /// Serve newline-delimited envelopes over stdin/stdout (trusted parent only)
        #[arg(long)]
        stdio: bool,
        /// Pairing listener address; LAN pairing needs an explicit address
        #[arg(long, default_value = "127.0.0.1:0")]
        pair_listen: std::net::SocketAddr,
        /// Override the hostname announced for pairing (must not be blank)
        #[arg(long, value_parser = nonempty_name)]
        name: Option<String>,
        /// Configure a child node relayed over this client's session
        #[arg(long, requires = "child_cmd", conflicts_with = "stdio", value_parser = child_name)]
        child: Option<String>,
        /// Child executable, without shell parsing
        #[arg(long, requires = "child", conflicts_with = "stdio")]
        child_cmd: Option<String>,
        /// Argument passed verbatim to the child executable (repeatable)
        #[arg(long, requires = "child_cmd", allow_hyphen_values = true)]
        child_arg: Vec<String>,
    },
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

fn child_name(value: &str) -> Result<String, String> {
    nova_pki::validate_node_id(value).map_err(|e| format!("invalid --child name: {e}"))?;
    if value.contains('/') {
        return Err("invalid --child name: must be a single path segment".into());
    }
    Ok(value.into())
}

fn nonempty_name(value: &str) -> Result<String, &'static str> {
    if value.trim().is_empty() {
        Err("name must not be empty")
    } else {
        Ok(value.into())
    }
}

fn pairing_name(name: Option<String>, hostname: Option<String>) -> String {
    name.or(hostname)
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "nova-client".into())
}

fn execute(cli: Cli) -> Result<(), String> {
    if let Command::Run { stdio: true, .. } = &cli.command {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?;
        runtime.block_on(nova_client::stdio::serve())?;
        return Ok(());
    }
    let dir = match state_dir(cli.state_dir) {
        #[cfg(windows)]
        Err(_) if matches!(cli.command, Command::Run { .. } | Command::Mcp { .. }) => {
            std::env::var_os("USERPROFILE").filter(|home| !home.is_empty())
                .map(|home| PathBuf::from(home).join(".local/state/nova-client"))
                .ok_or("cannot determine state directory; use --state-dir")?
        }
        result => result?,
    };
    match cli.command {
        Command::Mcp { caller } => {
            let caller = match caller {
                Some(caller) => caller,
                None => {
                    let node = inspect(&dir)?.and_then(|status| status.node_id).ok_or("client is not paired; use --caller or pair the daemon")?;
                    format!("gentle-shell {node}")
                }
            };
            mcp::serve(&dir, &caller)?;
        }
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
            let snapshot = inspect(&dir);
            if matches!(
                snapshot,
                Ok(None)
                    | Ok(Some(Status {
                        state: State::Unpaired,
                        ..
                    }))
            ) {
                println!("not bound; nothing to reset");
                return Ok(());
            }
            if let Err(error) = &snapshot {
                // Only an absent or unparseable identity is eligible for automatic recovery.
                // A loadable identity with an invalid pin may belong to a different app.
                match nova_pki::PkiKey::load(&dir.join("identity.pem")) {
                    Err(nova_pki::Error::Io(e))
                        if matches!(
                            e.kind(),
                            io::ErrorKind::NotFound | io::ErrorKind::InvalidData
                        ) => {}
                    Err(nova_pki::Error::InvalidMaterial(_)) => {}
                    _ => return Err(format!("cannot inspect state; refusing reset: {error}")),
                }
            }
            if !yes && snapshot.is_ok() {
                eprint!("Forget the pinned core and rotate the identity? [y/N] ");
                io::stderr().flush().map_err(|e| e.to_string())?;
                let mut answer = String::new();
                io::stdin()
                    .read_line(&mut answer)
                    .map_err(|e| e.to_string())?;
                if !matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
                    println!("reset cancelled");
                    return Ok(());
                }
            }
            match PairingClient::reset_dir(&dir, App::Client).map_err(|e| e.to_string())? {
                Some(fingerprint) => println!("reset; new fingerprint: {fingerprint}"),
                None => println!("not bound; nothing to reset"),
            }
        }
        Command::Run {
            pair_listen,
            name,
            child,
            child_cmd,
            child_arg,
            ..
        } => {
            let child = child
                .zip(child_cmd)
                .map(|(name, program)| nova_client::run::ChildConfig {
                    name,
                    program: program.into(),
                    args: child_arg,
                });
            let info = ClientInfo {
                name: pairing_name(name, nova_client::inventory::hostname()),
                os: std::env::consts::OS.into(),
                #[cfg(windows)]
                user: nova_client::inventory::user(),
                #[cfg(not(windows))]
                user: std::env::var("USER").unwrap_or_default(),
            };
            let client = PairingClient::open(&dir, App::Client, info).map_err(|e| e.to_string())?;
            if let Err(error) = registration::register_current_user() { eprintln!("desktop MCP registration: {error}"); }
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|e| e.to_string())?;
            runtime.block_on(nova_client::run::pair_then_serve_with_state_dir(
                client,
                pair_listen,
                std::sync::Arc::new(nova_client::run::ManualAnnouncer),
                shutdown(),
                child,
                &dir,
            ))?;
        }
    }
    Ok(())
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
        Ok(()) => {}
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::pairing_name;

    #[test]
    fn empty_or_missing_hostname_falls_back() {
        assert_eq!(pairing_name(None, None), "nova-client");
        assert_eq!(pairing_name(None, Some(String::new())), "nova-client");
    }
}
