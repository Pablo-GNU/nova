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
    /// Revoke a node's certificates and disconnect it
    Revoke { id: String },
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
        NodeCommand::Revoke { id } => {
            request.op = "node.revoke".into();
            request.node_id = Some(id.clone());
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
    let path = dir.join("operator.sock");
    let mut stream = UnixStream::connect(&path).map_err(|e| {
        if matches!(
            e.kind(),
            std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
        ) {
            std::io::Error::new(
                e.kind(),
                format!(
                    "core is not running (no operator socket at {})",
                    path.display()
                ),
            )
        } else {
            e
        }
    })?;
    stream.set_read_timeout(Some(std::time::Duration::from_secs(30)))?;
    stream.set_write_timeout(Some(std::time::Duration::from_secs(30)))?;
    writeln!(stream, "{}", serde_json::to_string(&request)?)?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line)?;
    if line.is_empty() {
        return Err("core closed the connection".into());
    }
    let response: Response = serde_json::from_str(&line)?;
    if response.id != request.id {
        return Err("operator response id mismatch".into());
    }
    if !response.ok {
        return Err(response
            .error
            .map_or_else(
                || "operator request failed".into(),
                |e| format!("{}: {}", safe(&e.code), safe(&e.message)),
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
                    safe(&n.id),
                    safe(&n.name),
                    safe(&n.address),
                    safe(&n.os),
                    safe(&n.user),
                    if n.fingerprint.len() == 96
                        && n.fingerprint.bytes().all(|b| b.is_ascii_hexdigit())
                    {
                        n.fingerprint.as_str()
                    } else {
                        "<invalid>"
                    }
                );
            }
        }
    }
    match command {
        NodeCommand::Add { .. } => {
            print_pending(vec![response.pending_node.ok_or("missing pending node")?])
        }
        NodeCommand::Revoke { id } => println!("revoked {id}"),
        NodeCommand::Approve { .. } => {
            let n = response.node.ok_or("missing approved node")?;
            println!("approved {} as {}", safe(&n.id), safe(&n.role));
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
                        safe(&n.id),
                        safe(&n.role),
                        safe(&n.status),
                        n.last_seen.map_or_else(|| "never".into(), format_utc)
                    );
                }
            }
        }
    }
    Ok(())
}
#[cfg(unix)]
fn safe(value: &str) -> String {
    value
        .chars()
        .map(|c| if c.is_control() { '\u{fffd}' } else { c })
        .collect()
}
// Proleptic Gregorian conversion from Unix days, using Euclidean division for pre-epoch dates.
#[cfg(unix)]
fn format_utc(seconds: i64) -> String {
    let days = seconds.div_euclid(86_400) as i128 + 719_468;
    let era = days.div_euclid(146_097);
    let doe = days - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    year += i128::from(month <= 2);
    let time = seconds.rem_euclid(86_400);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02}",
        time / 3600,
        time % 3600 / 60,
        time % 60
    )
}
#[cfg(not(unix))]
fn run() -> Result<(), Box<dyn std::error::Error>> {
    Err("operator socket requires Unix".into())
}
