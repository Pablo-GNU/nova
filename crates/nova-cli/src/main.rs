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
    /// Inspect and pair nodes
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
    /// Contact an unpaired client and add it to the pending list
    Add { address: String },
    /// Approve a pending client using its reviewed fingerprint
    Approve {
        id: String,
        #[arg(long)]
        fingerprint: String,
        #[arg(long, value_parser = ["node", "control"])]
        role: Option<String>,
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
    use nova_core::daemon::operator::{PendingNode, Request, Response};
    use std::{
        io::{BufRead, BufReader, Write},
        os::unix::net::UnixStream,
    };
    let cli = Cli::parse();
    let dir = cli
        .state_dir
        .or_else(nova_core::daemon::default_state_dir)
        .ok_or("cannot determine state directory; pass --state-dir")?;
    let Command::Node { command } = cli.command;
    let mut request = Request {
        id: 1.into(),
        op: String::new(),
        pending: false,
        address: None,
        node_id: None,
        fingerprint: None,
        role: None,
    };
    match &command {
        NodeCommand::List { pending } => {
            request.op = "node.list".into();
            request.pending = *pending;
        }
        NodeCommand::Add { address } => {
            request.op = "node.add".into();
            request.address = Some(address.clone());
        }
        NodeCommand::Approve {
            id,
            fingerprint,
            role,
        } => {
            request.op = "node.approve".into();
            request.node_id = Some(id.clone());
            request.fingerprint = Some(fingerprint.clone());
            request.role = role.clone();
        }
    }
    let mut stream = UnixStream::connect(dir.join("operator.sock"))?;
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
    fn print_pending(rows: Vec<PendingNode>) {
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
    }
    match command {
        NodeCommand::Add { .. } => {
            print_pending(vec![response.pending_node.ok_or("missing pending node")?])
        }
        NodeCommand::Approve { .. } => {
            let n = response.node.ok_or("missing approved node")?;
            println!("approved {} as {}", n.id, n.role);
        }
        NodeCommand::List { pending: true } => {
            print_pending(response.pending.ok_or("missing pending nodes")?)
        }
        NodeCommand::List { pending: false } => {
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
    }
    Ok(())
}
#[cfg(not(unix))]
fn run() -> Result<(), Box<dyn std::error::Error>> {
    Err("operator socket requires Unix".into())
}
