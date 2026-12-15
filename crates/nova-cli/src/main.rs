#![forbid(unsafe_code)]
use clap::{Parser, Subcommand};
use std::path::PathBuf;

#[derive(Parser)]
#[command(version, about = "Operate the local nova core")]
struct Cli {
    /// Core state directory (default: $XDG_STATE_HOME/nova-core or ~/.local/state/nova-core)
    #[arg(long, global = true)]
    state_dir: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}
#[derive(Subcommand)]
enum Command {
    /// Inspect nodes
    Node {
        #[command(subcommand)]
        command: NodeCommand,
    },
}
#[derive(Subcommand)]
enum NodeCommand {
    /// List approved or pending nodes
    List {
        #[arg(long)]
        pending: bool,
    },
}
fn main() {
    if let Err(e) = run() {
        eprintln!("{e}");
        std::process::exit(1);
    }
}
#[cfg(unix)]
fn run() -> Result<(), Box<dyn std::error::Error>> {
    use nova_core::daemon::operator::{Request, Response};
    use std::{
        io::{BufRead, BufReader, Write},
        os::unix::net::UnixStream,
    };
    let cli = Cli::parse();
    let dir = cli
        .state_dir
        .or_else(nova_core::daemon::default_state_dir)
        .ok_or("cannot determine state directory; pass --state-dir")?;
    let Command::Node {
        command: NodeCommand::List { pending },
    } = cli.command;
    let mut stream = UnixStream::connect(dir.join("operator.sock"))?;
    let request = Request {
        id: 1.into(),
        op: "node.list".into(),
        pending,
    };
    writeln!(stream, "{}", serde_json::to_string(&request)?)?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line)?;
    let response: Response = serde_json::from_str(&line)?;
    if response.id != request.id {
        return Err("operator response id mismatch".into());
    }
    if !response.ok {
        return Err(response
            .error
            .map_or_else(
                || "operator request failed".into(),
                |e| format!("{}: {}", e.code, e.message),
            )
            .into());
    }
    if pending {
        let rows = response.pending.ok_or("missing pending nodes")?;
        if rows.is_empty() {
            println!("no pending nodes");
        } else {
            println!("ID\tNAME\tADDRESS\tOS\tUSER\tFINGERPRINT");
            for n in rows {
                println!(
                    "{}\t{}\t{}\t{}\t{}\t{}",
                    n.id, n.name, n.address, n.os, n.user, n.fingerprint
                );
            }
        }
    } else {
        let rows = response.nodes.ok_or("missing nodes")?;
        if rows.is_empty() {
            println!("no nodes");
        } else {
            println!("ID\tROLE\tSTATUS\tLAST SEEN");
            for n in rows {
                println!(
                    "{}\t{}\t{}\t{}",
                    n.id,
                    n.role,
                    n.status,
                    n.last_seen.map_or_else(|| "-".into(), |s| s.to_string())
                );
            }
        }
    }
    Ok(())
}
#[cfg(not(unix))]
fn run() -> Result<(), Box<dyn std::error::Error>> {
    Err("operator socket requires Unix".into())
}
