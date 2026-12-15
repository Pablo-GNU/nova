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
    /// List files on a node
    Fs {
        #[command(subcommand)]
        command: FsCommand,
    },
    /// Show the inventory reported on the node's last connection
    Inventory {
        node: String,
        #[arg(long)]
        json: bool,
    },
    /// Run a command on a node and stream its output
    Exec {
        node: String,
        #[arg(long)]
        cwd: Option<String>,
        #[arg(long)]
        timeout: Option<u64>,
        #[arg(long)]
        queue: Option<i64>,
        #[arg(last = true, required = true)]
        argv: Vec<String>,
    },
    /// Inspect and pair nodes
    Node {
        #[command(subcommand)]
        command: NodeCommand,
    },
}
#[derive(Subcommand)]
enum FsCommand {
    /// List a directory
    Ls { node: String, path: String },
    /// Write file bytes to stdout without sanitizing terminal controls
    Cat { node: String, path: String },
    /// Upload a local file, creating the destination unless --overwrite is given
    Put {
        node: String,
        local_file: PathBuf,
        remote_path: String,
        #[arg(long)]
        overwrite: bool,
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
    match run() {
        Ok(0) => {}
        Ok(code) => std::process::exit(code),
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    }
}
#[cfg(unix)]
fn run() -> Result<i32, Box<dyn std::error::Error>> {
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
    let command = cli.command;
    if let Command::Fs {
        command: FsCommand::Ls { node, path },
    } = &command
    {
        return fs_list(&dir, node, path);
    }
    if let Command::Fs {
        command: FsCommand::Cat { node, path },
    } = &command
    {
        return fs_cat(&dir, node, path);
    }
    if let Command::Fs {
        command:
            FsCommand::Put {
                node,
                local_file,
                remote_path,
                overwrite,
            },
    } = &command
    {
        return fs_put(&dir, node, local_file, remote_path, *overwrite);
    }
    if let Command::Exec {
        node,
        cwd,
        timeout,
        queue,
        argv,
    } = &command
    {
        return exec(&dir, node, cwd.clone(), *timeout, *queue, argv.clone());
    }
    let mut request = Request {
        id: 1.into(),
        op: String::new(),
        pending: false,
        address: None,
        node_id: None,
        node: None,
        fingerprint: None,
        role: None,
    };
    match &command {
        Command::Inventory { node, .. } => {
            request.op = "inventory".into();
            request.node = Some(node.clone());
        }
        Command::Exec { .. } | Command::Fs { .. } => unreachable!(),
        Command::Node {
            command: NodeCommand::List { pending },
        } => {
            request.op = "node.list".into();
            request.pending = *pending;
        }
        Command::Node {
            command: NodeCommand::Add { address },
        } => {
            request.op = "node.add".into();
            request.address = Some(address.clone());
        }
        Command::Node {
            command: NodeCommand::Revoke { id },
        } => {
            request.op = "node.revoke".into();
            request.node_id = Some(id.clone());
        }
        Command::Node {
            command:
                NodeCommand::Approve {
                    id,
                    fingerprint,
                    role,
                },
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
        Command::Inventory { json, .. } => {
            let inventory = response.inventory.ok_or("missing inventory")?;
            if json {
                println!("{}", serde_json::to_string_pretty(&inventory)?);
            } else {
                let report: nova_proto::InventoryReport = serde_json::from_value(inventory)?;
                println!("Hostname: {}\nOS: {} {}\nArch: {}\nUser: {}\nCPU cores: {}\nMemory: {} bytes\nDisk: {} bytes\nIPs: {}\nTools: {}", safe(&report.hostname), safe(&report.os), safe(&report.os_version), safe(&report.arch), safe(&report.user), report.cpu_cores, report.ram_total_bytes, report.disk_total_bytes, report.ips.iter().map(|ip| safe(ip)).collect::<Vec<_>>().join(", "), report.tools.iter().map(|tool| match &tool.version { Some(version) => format!("{} {}", safe(&tool.name), safe(version)), None => safe(&tool.name) }).collect::<Vec<_>>().join(", "));
            }
        }
        Command::Exec { .. } | Command::Fs { .. } => unreachable!(),
        Command::Node {
            command: NodeCommand::Add { .. },
        } => print_pending(vec![response.pending_node.ok_or("missing pending node")?]),
        Command::Node {
            command: NodeCommand::Revoke { id },
        } => println!("revoked {id}"),
        Command::Node {
            command: NodeCommand::Approve { .. },
        } => {
            let n = response.node.ok_or("missing approved node")?;
            println!("approved {} as {}", safe(&n.id), safe(&n.role));
        }
        Command::Node {
            command: NodeCommand::List { pending: true },
        } => print_pending(response.pending.ok_or("missing pending nodes")?),
        Command::Node {
            command: NodeCommand::List { pending: false },
        } => {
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
    Ok(0)
}
#[cfg(unix)]
fn fs_list(
    dir: &std::path::Path,
    node: &str,
    path: &str,
) -> Result<i32, Box<dyn std::error::Error>> {
    use std::{
        io::{BufRead, BufReader, Write},
        os::unix::net::UnixStream,
        time::Duration,
    };
    let mut stream = UnixStream::connect(dir.join("operator.sock"))?;
    stream.set_read_timeout(Some(Duration::from_secs(30)))?;
    stream.set_write_timeout(Some(Duration::from_secs(30)))?;
    writeln!(
        stream,
        "{}",
        serde_json::json!({"id":1,"op":"fs","action":"list","node":node,"path":path})
    )?;
    let mut line = String::new();
    if BufReader::new(stream).read_line(&mut line)? == 0 {
        return Err("core closed the connection".into());
    }
    let response: serde_json::Value = serde_json::from_str(&line)?;
    if response["id"] != 1 {
        return Err("operator response id mismatch".into());
    }
    if response["ok"] == false {
        return Err(format!(
            "{}: {}",
            response["error"]["code"].as_str().unwrap_or("internal"),
            response["error"]["message"]
                .as_str()
                .unwrap_or("operator request failed")
        )
        .into());
    }
    let entries = response["entries"].as_array().ok_or("missing entries")?;
    println!("KIND\tNAME\tSIZE\tMTIME");
    for entry in entries {
        println!(
            "{}\t{}\t{}\t{}",
            safe(entry["kind"].as_str().unwrap_or("unknown")),
            safe(entry["name"].as_str().unwrap_or("")),
            entry["size"]
                .as_u64()
                .map_or_else(|| "-".into(), |v| v.to_string()),
            entry["mtime"]
                .as_u64()
                .map_or_else(|| "-".into(), |v| format_utc((v / 1000) as i64))
        );
    }
    Ok(0)
}
#[cfg(unix)]
fn fs_cat(
    dir: &std::path::Path,
    node: &str,
    path: &str,
) -> Result<i32, Box<dyn std::error::Error>> {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    use std::{
        io::{BufRead, BufReader, Write},
        os::unix::net::UnixStream,
        time::Duration,
    };
    const CHUNK: u64 = 256 * 1024;
    let mut offset = 0u64;
    let stdout = std::io::stdout();
    let mut output = stdout.lock();
    loop {
        let mut stream = UnixStream::connect(dir.join("operator.sock"))?;
        stream.set_read_timeout(Some(Duration::from_secs(30)))?;
        stream.set_write_timeout(Some(Duration::from_secs(30)))?;
        writeln!(
            stream,
            "{}",
            serde_json::json!({"id":1,"op":"fs","action":"read","node":node,"path":path,"offset":offset,"length":CHUNK})
        )?;
        let mut line = String::new();
        if BufReader::new(stream).read_line(&mut line)? == 0 {
            return Err("core closed the connection".into());
        }
        let response: serde_json::Value = serde_json::from_str(&line)?;
        if response["id"] != 1 {
            return Err("operator response id mismatch".into());
        }
        if response["ok"] == false {
            return Err(format!(
                "{}: {}",
                response["error"]["code"].as_str().unwrap_or("internal"),
                response["error"]["message"]
                    .as_str()
                    .unwrap_or("operator request failed")
            )
            .into());
        }
        let bytes = STANDARD.decode(
            response["data_base64"]
                .as_str()
                .ok_or("missing read data")?,
        )?;
        if bytes.len() as u64 > CHUNK {
            return Err("read response exceeds requested length".into());
        }
        output.write_all(&bytes)?;
        if bytes.len() as u64 != CHUNK {
            break;
        }
        offset = offset.checked_add(CHUNK).ok_or("read offset overflow")?;
    }
    Ok(0)
}
#[cfg(unix)]
fn fs_put(
    dir: &std::path::Path,
    node: &str,
    local: &std::path::Path,
    path: &str,
    overwrite: bool,
) -> Result<i32, Box<dyn std::error::Error>> {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    use std::{
        io::{BufRead, BufReader, Read, Write},
        os::unix::net::UnixStream,
        time::Duration,
    };
    const CHUNK: u64 = 32 * 1024;
    let mut random = [0u8; 16];
    getrandom::fill(&mut random)
        .map_err(|e| format!("internal: transfer id generation failed: {e}"))?;
    let transfer: String = random.iter().map(|b| format!("{b:02x}")).collect();
    let io_error = |e: std::io::Error| format!("internal: {e}");
    let mut file = BufReader::new(std::fs::File::open(local).map_err(io_error)?);
    let mut seq = 0u64;
    let mut total = 0u64;
    loop {
        let mut bytes = Vec::new();
        (&mut file)
            .take(CHUNK)
            .read_to_end(&mut bytes)
            .map_err(io_error)?;
        let last = file.fill_buf().map_err(io_error)?.is_empty();
        let mut stream = UnixStream::connect(dir.join("operator.sock")).map_err(io_error)?;
        stream
            .set_read_timeout(Some(Duration::from_secs(30)))
            .map_err(io_error)?;
        stream
            .set_write_timeout(Some(Duration::from_secs(30)))
            .map_err(io_error)?;
        writeln!(
            stream,
            "{}",
            serde_json::json!({"id":1,"op":"fs","action":"write","node":node,"path":path,"transfer":transfer,"seq":seq,"data_base64":STANDARD.encode(&bytes),"last":last,"write_mode":if overwrite { "overwrite" } else { "create" }})
        ).map_err(io_error)?;
        let mut line = String::new();
        if BufReader::new(stream)
            .read_line(&mut line)
            .map_err(io_error)?
            == 0
        {
            return Err("internal: core closed the connection".into());
        }
        let response: serde_json::Value =
            serde_json::from_str(&line).map_err(|e| format!("internal: {e}"))?;
        if response["id"] != 1 {
            return Err("internal: operator response id mismatch".into());
        }
        if response["ok"] != true {
            return Err(format!(
                "{}: {}",
                response["error"]["code"].as_str().unwrap_or("internal"),
                response["error"]["message"]
                    .as_str()
                    .unwrap_or("operator request failed")
            )
            .into());
        }
        total += bytes.len() as u64;
        if last {
            break;
        }
        seq = seq
            .checked_add(1)
            .ok_or("internal: write sequence overflow")?;
    }
    println!("wrote {total} bytes to {node}:{path}");
    Ok(0)
}
#[cfg(unix)]
fn exec(
    dir: &std::path::Path,
    node: &str,
    cwd: Option<String>,
    timeout: Option<u64>,
    queue: Option<i64>,
    argv: Vec<String>,
) -> Result<i32, Box<dyn std::error::Error>> {
    use std::{
        io::{BufRead, BufReader, Write},
        os::unix::net::UnixStream,
        time::Duration,
    };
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
    stream.set_read_timeout(Some(Duration::from_secs(30)))?;
    stream.set_write_timeout(Some(Duration::from_secs(30)))?;
    writeln!(
        stream,
        "{}",
        serde_json::json!({"id":1,"op":"exec","node":node,"argv":argv,"cwd":cwd,"timeout_secs":timeout,"queue_ttl_secs":queue})
    )?;
    let mut reader = BufReader::new(stream);
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            return Err("core closed the connection".into());
        }
        reader.get_ref().set_read_timeout(None)?;
        let event: serde_json::Value = serde_json::from_str(&line)?;
        if event["id"] != 1 {
            return Err("operator response id mismatch".into());
        }
        if event["ok"] == false {
            let error = &event["error"];
            return Err(format!(
                "{}: {}",
                error["code"].as_str().unwrap_or("internal"),
                error["message"]
                    .as_str()
                    .unwrap_or("operator request failed")
            )
            .into());
        }
        match event["event"].as_str() {
            Some("accepted") => {}
            Some("queued") => eprintln!("queued for {node}"),
            Some("stdout") | Some("stderr") => {
                let data = event["data"].as_str().ok_or("missing stream data")?;
                if event["event"] == "stdout" {
                    let mut out = std::io::stdout().lock();
                    out.write_all(data.as_bytes())?;
                    out.flush()?;
                } else {
                    let mut out = std::io::stderr().lock();
                    out.write_all(data.as_bytes())?;
                    out.flush()?;
                }
            }
            Some("exit") => {
                if event["timed_out"] == true {
                    eprintln!("timed out");
                    return Ok(124);
                }
                if event["cancelled"] == true {
                    return Ok(130);
                }
                return Ok(event["code"]
                    .as_i64()
                    .and_then(|code| i32::try_from(code).ok())
                    .ok_or("missing exit code")?);
            }
            _ => return Err("invalid operator event".into()),
        }
    }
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
fn run() -> Result<i32, Box<dyn std::error::Error>> {
    Err("operator socket requires Unix".into())
}
