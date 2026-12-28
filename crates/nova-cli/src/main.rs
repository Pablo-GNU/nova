#![forbid(unsafe_code)]
use clap::{Parser, Subcommand};
use std::path::PathBuf;

#[cfg(unix)]
mod mcp;
#[cfg(unix)]
mod password;

#[cfg(unix)]
#[derive(Debug)]
struct StdoutError(std::io::Error);
#[cfg(unix)]
impl std::fmt::Display for StdoutError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}
#[cfg(unix)]
impl std::error::Error for StdoutError {}

#[cfg(unix)]
macro_rules! stdoutln {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        writeln!(std::io::stdout().lock(), $($arg)*).map_err(StdoutError)?
    }};
}

fn nonempty_caller(value: &str) -> Result<String, String> {
    if value.trim().is_empty() { Err("caller must not be empty".into()) } else { Ok(value.to_owned()) }
}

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
    /// Consultar o cambiar las credenciales de la web de administración
    #[command(after_help = "Para activarla: nova web password")]
    Web { #[command(subcommand)] command: WebCommand },
    /// Obtener un código para vincular un iPhone
    Pwa { #[command(subcommand)] command: PwaCommand },
    /// Manage approving devices and the trusted Home Assistant origin
    Approvals { #[command(subcommand)] command: ApprovalsCommand },
    /// Show or change the shared avatar style
    Style { #[command(subcommand)] command: Option<StyleCommand> },
    /// Manage quiet mode and its schedules
    Quiet {
        /// Print raw JSON
        #[arg(long, global = true)]
        json: bool,
        #[command(subcommand)]
        command: Option<QuietCommand>,
    },
    /// Relay a local MCP server through the core operator socket
    McpRelay {
        /// Server identifier
        server: String,
    },
    /// Transcribe or synthesize speech via the core
    Speech {
        #[command(subcommand)]
        command: SpeechCommand,
    },
    /// Serve MCP over standard input and output
    Mcp {
        /// Enable audited commands that modify nodes
        #[arg(long)]
        allow_exec: bool,
        /// Enable audited file writes that modify nodes
        #[arg(long)]
        allow_write: bool,
        /// Enable audited session actions that modify nodes
        #[arg(long)]
        allow_sessions: bool,
        /// Enable confirmed desktop control sessions
        #[arg(long)]
        allow_desktop: bool,
        /// Enable scheduled task management
        #[arg(long)]
        allow_schedule: bool,
        /// Label identifying the desktop controller
        #[arg(long, default_value = "nova", value_parser = nonempty_caller)]
        caller: String,
    },
    /// List or manage attention items
    Attention {
        /// Include resolved items
        #[arg(long)]
        all: bool,
        /// Print raw JSON
        #[arg(long)]
        json: bool,
        #[command(subcommand)]
        command: Option<AttentionCommand>,
    },
    /// Manage Gentle Shell sessions on a node
    Session {
        #[command(subcommand)]
        command: SessionCommand,
    },
    /// Inspect, list, read and write files on a node
    Fs {
        #[command(subcommand)]
        command: FsCommand,
    },
    /// Show stored inventory, optionally refreshing it from the node
    Inventory {
        node: String,
        #[arg(long)]
        refresh: bool,
        #[arg(long)]
        json: bool,
    },
    /// Ask the brain a question (use - to read stdin)
    Ask {
        #[arg(required = true)]
        message: Vec<String>,
        /// Maximum time in seconds
        #[arg(long)]
        timeout: Option<u64>,
        /// Print raw NDJSON events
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
enum WebCommand {
    /// Mostrar el estado de las credenciales
    #[command(after_help = "Para activarla: nova web password")]
    Status,
    /// Cambiar la contraseña (desde la terminal o una línea de stdin)
    Password {
        /// Usuario; por defecto, el actual o nova
        #[arg(long)]
        user: Option<String>,
    },
}
#[derive(Subcommand)]
enum PwaCommand {
    /// Crear un código de vinculación de un solo uso
    Code,
}
#[derive(Subcommand)]
enum ApprovalsCommand {
    /// List approving control devices
    Devices,
    /// Allow a control device to approve actions
    Allow { node: String },
    /// Deny a control device approval authority
    Deny { node: String },
    /// Show, set or disable the trusted Home Assistant origin
    HomeAssistant { origin: Option<String> },
}
#[derive(Subcommand)]
enum StyleCommand {
    /// Set the shared avatar
    Set { #[arg(value_parser = ["pablo", "gentleman"])] avatar: String },
}
#[derive(Subcommand)]
enum QuietCommand {
    /// Show quiet mode status
    Status,
    /// Turn quiet mode on for targets (default: all)
    On { targets: Vec<String> },
    /// Turn quiet mode off for targets (default: all)
    Off { targets: Vec<String> },
    /// Manage weekly schedules
    Schedule { #[command(subcommand)] command: QuietScheduleCommand },
}

#[derive(clap::Args, Default)]
struct QuietFields {
    #[arg(long)]
    name: Option<String>,
    #[arg(long, value_parser = validate_days)]
    days: Option<String>,
    #[arg(long)]
    from: Option<String>,
    #[arg(long)]
    to: Option<String>,
    #[arg(long)]
    devices: Option<String>,
}

#[derive(Subcommand)]
enum QuietScheduleCommand {
    /// Add a schedule
    Add { #[command(flatten)] fields: QuietFields },
    /// Edit only the supplied fields
    Edit { id: String, #[command(flatten)] fields: QuietFields },
    /// Enable a schedule
    Enable { id: String },
    /// Disable a schedule
    Disable { id: String },
    /// Remove a schedule
    Remove { id: String },
}

fn validate_days(value: &str) -> Result<String, String> {
    parse_days(value)?;
    Ok(value.to_owned())
}

fn parse_days(value: &str) -> Result<Vec<u8>, String> {
    value.split(',').map(|day| {
        match day.trim().to_lowercase().as_str() {
            "lun" | "lún" | "1" => Ok(1),
            "mar" | "már" | "2" => Ok(2),
            "mie" | "mié" | "3" => Ok(3),
            "jue" | "jué" | "4" => Ok(4),
            "vie" | "vié" | "5" => Ok(5),
            "sab" | "sáb" | "6" => Ok(6),
            "dom" | "dóm" | "7" => Ok(7),
            _ => Err(format!("día inválido: {day}")),
        }
    }).collect()
}

#[derive(Subcommand)]
enum SpeechCommand {
    /// Transcribe a WAV file
    Stt { file: PathBuf, #[arg(long, value_parser = ["es", "en"])] language: Option<String> },
    /// Synthesize speech into a WAV file
    Tts { text: String, #[arg(short, long)] output: PathBuf, #[arg(long, value_parser = ["es", "en"])] language: Option<String>, #[arg(long)] voice: Option<String> },
}
#[derive(Subcommand)]
enum AttentionCommand {
    /// List attention items
    List {
        #[arg(long)]
        all: bool,
        #[arg(long)]
        json: bool,
    },
    /// Resolve an attention item
    Resolve {
        id: i64,
        #[arg(long)]
        note: Option<String>,
    },
    /// Dismiss an attention item
    Dismiss { id: i64 },
}
#[derive(Subcommand)]
enum SessionCommand {
    /// List sessions
    List { node: String },
    /// Open a session
    Open {
        node: String,
        cwd: String,
        #[arg(long)]
        title: Option<String>,
        #[arg(long, conflicts_with = "prompt_file")]
        prompt: Option<String>,
        #[arg(long)]
        prompt_file: Option<PathBuf>,
    },
    /// Send a message (use - to read stdin)
    Send {
        node: String,
        session: String,
        #[arg(required = true, allow_hyphen_values = true)]
        message: Vec<String>,
    },
    /// Read records and open questions
    Read {
        node: String,
        session: String,
        #[arg(long)]
        since: Option<u64>,
        #[arg(long, value_parser = clap::value_parser!(u32).range(1..=500))]
        max: Option<u32>,
        #[arg(long)]
        json: bool,
    },
    /// Answer a question with exactly one choice
    Answer {
        node: String,
        session: String,
        question: String,
        #[arg(long, group = "choice", required = true)]
        yes: bool,
        #[arg(long, group = "choice")]
        no: bool,
        #[arg(long, group = "choice")]
        value: Option<String>,
        #[arg(long, group = "choice")]
        cancel: bool,
    },
    /// Close a session
    Close { node: String, session: String },
}
#[derive(Subcommand)]
enum FsCommand {
    /// Show file metadata
    Stat { node: String, path: String },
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
    /// Approve a pending client (reviewed fingerprint required except for children)
    Approve {
        id: String,
        #[arg(long)]
        fingerprint: Option<String>,
        #[arg(long, value_parser = ["node", "control"])]
        role: Option<String>,
    },
}
fn main() {
    match run() {
        Ok(0) => {}
        Ok(code) => std::process::exit(code),
        Err(e) => {
            #[cfg(unix)]
            if e.downcast_ref::<StdoutError>()
                .is_some_and(|e| e.0.kind() == std::io::ErrorKind::BrokenPipe)
            {
                std::process::exit(141);
            }
            eprintln!("{e}");
            std::process::exit(1);
        }
    }
}
#[cfg(unix)]
fn run() -> Result<i32, Box<dyn std::error::Error>> {
    use nova_core::daemon::operator::{PendingNode, Request, Response};
    let cli = Cli::parse();
    let dir = cli
        .state_dir
        .or_else(nova_core::daemon::default_state_dir)
        .ok_or("cannot determine state directory; pass --state-dir")?;
    let command = cli.command;
    enum Regular {
        Inventory {
            node: String,
            json: bool,
            refresh: bool,
        },
        Node {
            command: NodeCommand,
        },
    }
    let command = match command {
        Command::Web { command } => return web(&dir, command),
        Command::Approvals { command } => return approvals(&dir, command),
        Command::Pwa { command } => return pwa(&dir, command),
        Command::Style { command } => return style(&dir, command),
        Command::Quiet { json, command } => return quiet(&dir, json, command),
        Command::McpRelay { server } => return mcp_relay(&dir, &server),
        Command::Speech { command } => return speech(&dir, command),
        Command::Mcp {
            allow_exec,
            allow_write,
            allow_sessions,
            allow_desktop,
            allow_schedule,
            caller,
        } => return mcp::serve(&dir, allow_exec, allow_write, allow_sessions, allow_desktop, allow_schedule, &caller),
        Command::Attention { all, json, command } => return attention(&dir, all, json, command),
        Command::Session { command } => return session(&dir, command),
        Command::Fs {
            command: FsCommand::Stat { node, path },
        } => return fs_stat(&dir, &node, &path),
        Command::Fs {
            command: FsCommand::Ls { node, path },
        } => return fs_list(&dir, &node, &path),
        Command::Fs {
            command: FsCommand::Cat { node, path },
        } => return fs_cat(&dir, &node, &path),
        Command::Fs {
            command:
                FsCommand::Put {
                    node,
                    local_file,
                    remote_path,
                    overwrite,
                },
        } => return fs_put(&dir, &node, &local_file, &remote_path, overwrite),
        Command::Ask {
            message,
            timeout,
            json,
        } => return ask(&dir, message, timeout, json),
        Command::Exec {
            node,
            cwd,
            timeout,
            queue,
            argv,
        } => return exec(&dir, &node, cwd, timeout, queue, argv),
        Command::Node { command } => Regular::Node { command },
        Command::Inventory {
            node,
            json,
            refresh,
        } => Regular::Inventory {
            node,
            json,
            refresh,
        },
    };
    let mut request = Request {
        id: 1.into(),
        op: String::new(),
        actor: None,
        pending: false,
        refresh: false,
        address: None,
        node_id: None,
        node: None,
        fingerprint: None,
        role: None,
    };
    match &command {
        Regular::Inventory { node, refresh, .. } => {
            request.op = "inventory".into();
            request.node = Some(node.clone());
            request.refresh = *refresh;
        }
        Regular::Node {
            command: NodeCommand::List { pending },
        } => {
            request.op = "node.list".into();
            request.pending = *pending;
        }
        Regular::Node {
            command: NodeCommand::Add { address },
        } => {
            request.op = "node.add".into();
            request.address = Some(address.clone());
        }
        Regular::Node {
            command: NodeCommand::Revoke { id },
        } => {
            request.op = "node.revoke".into();
            request.node_id = Some(id.clone());
        }
        Regular::Node {
            command:
                NodeCommand::Approve {
                    id,
                    fingerprint,
                    role,
                },
        } => {
            request.op = "node.approve".into();
            request.node_id = Some(id.clone());
            request.fingerprint = fingerprint.clone();
            request.role = role.clone();
        }
    }
    let mut operator = Operator::connect(&dir, &serde_json::to_value(&request)?)?;
    let value = operator.read()?;
    let rotation = value.get("rotation").cloned();
    let response: Response = serde_json::from_value(value)?;
    const FINGERPRINT_HEX_LEN: usize = 96;
    fn print_pending(rows: Vec<PendingNode>) -> Result<(), StdoutError> {
        if rows.is_empty() {
            stdoutln!("no pending nodes");
        } else {
            stdoutln!("ID\tNAME\tADDRESS\tOS\tUSER\tFINGERPRINT");
            for n in rows {
                stdoutln!(
                    "{}\t{}\t{}\t{}\t{}\t{}",
                    safe(&n.id),
                    safe(&n.name),
                    safe(&n.address),
                    safe(&n.os),
                    safe(&n.user),
                    if let Some(parent) = &n.parent {
                        format!("via {}", safe(parent))
                    } else if n.fingerprint.len() == FINGERPRINT_HEX_LEN
                        && n.fingerprint.bytes().all(|b| b.is_ascii_hexdigit())
                    {
                        n.fingerprint.clone()
                    } else {
                        "<invalid>".into()
                    }
                );
            }
        }
        Ok(())
    }
    match command {
        Regular::Inventory { json, .. } => {
            let inventory = response.inventory.ok_or("missing inventory")?;
            if json {
                stdoutln!("{}", serde_json::to_string_pretty(&inventory)?);
            } else {
                if let Some(ts) = response.updated_at.flatten() {
                    stdoutln!("Updated: {}", format_utc(ts));
                }
                print_inventory(&inventory)?;
            }
        }
        Regular::Node {
            command: NodeCommand::Add { .. },
        } => print_pending(vec![response.pending_node.ok_or("missing pending node")?])?,
        Regular::Node {
            command: NodeCommand::Revoke { id },
        } => stdoutln!("revoked {id}"),
        Regular::Node {
            command: NodeCommand::Approve { .. },
        } => {
            let n = response.node.ok_or("missing approved node")?;
            stdoutln!("approved {} as {}", safe(&n.id), safe(&n.role));
        }
        Regular::Node {
            command: NodeCommand::List { pending: true },
        } => print_pending(response.pending.ok_or("missing pending nodes")?)?,
        Regular::Node {
            command: NodeCommand::List { pending: false },
        } => {
            let rows = response.nodes.ok_or("missing nodes")?;
            if rows.is_empty() {
                stdoutln!("no nodes");
            } else {
                stdoutln!("ID\tPARENT\tROLE\tSTATUS\tLAST SEEN");
                for n in rows {
                    stdoutln!(
                        "{}\t{}\t{}\t{}\t{}",
                        safe(&n.id),
                        n.parent.as_deref().map_or_else(|| "-".into(), safe),
                        safe(&n.role),
                        safe(&n.status),
                        n.last_seen.map_or_else(|| "never".into(), format_utc)
                    );
                }
            }
            if let Some(rotation) = rotation {
                let phase = match rotation["phase"].as_str() {
                    Some("preparing") => Some("preparando"),
                    Some("distributing") => Some("repartiendo"),
                    Some("switched") => Some("cambiado"),
                    _ => None,
                };
                if let (Some(phase), Some(confirmed), Some(missing)) = (
                    phase, rotation["confirmed"].as_u64(), rotation["missing"].as_array(),
                ) {
                    stdoutln!("\nCertificado principal: {phase}");
                    stdoutln!("Confirmados: {confirmed}");
                    for entry in missing {
                        if let (Some(name), Some(reason)) = (
                            entry["name"].as_str(), entry["reason"].as_str(),
                        ) {
                            let reason = match reason {
                                "pending" => "pendiente de conectarse",
                                "unsupported" => "necesita actualizar Nova",
                                _ => continue,
                            };
                            stdoutln!("{}: {reason}", safe(name));
                        }
                    }
                }
            }
        }
    }
    Ok(0)
}
#[cfg(unix)]
fn speech(dir: &std::path::Path, command: SpeechCommand) -> Result<i32, Box<dyn std::error::Error>> {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    let (mut request, output) = match command {
        SpeechCommand::Stt { file, language } => {
            let path = std::fs::canonicalize(file)?;
            let path = path.to_str().ok_or("path is not UTF-8")?;
            (serde_json::json!({"id":1,"op":"speech","action":"stt","path":path,"language":language}), None)
        }
        SpeechCommand::Tts { text, output, language, voice } =>
            (serde_json::json!({"id":1,"op":"speech","action":"tts","text":text,"language":language,"voice":voice}), Some(output)),
    };
    if let Some(obj) = request.as_object_mut() { obj.retain(|_, v| !v.is_null()); }
    let mut operator = Operator::connect(dir, &request)?;
    let mut audio = Vec::new();
    let mut rate = None;
    let mut transcript = None;
    loop {
        let event = operator.read().map_err(|error| format!("speech {error}"))?;
        match event["event"].as_str() {
            Some("transcript") if output.is_none() && transcript.is_none() => transcript = Some(event["text"].as_str().ok_or("missing transcript")?.to_owned()),
            Some("audio") if output.is_some() => {
                let r = event["rate"].as_u64().filter(|r| *r > 0 && *r <= 192000).ok_or("invalid audio rate")? as u32;
                if rate.is_some_and(|old| old != r) { return Err("inconsistent audio rate".into()); }
                rate = Some(r);
                let encoded = event["data"].as_str().ok_or("missing audio data")?;
                if encoded.len() > 4096 { return Err("audio chunk too large".into()); }
                let chunk = STANDARD.decode(encoded)?;
                if chunk.len() > 3072 || chunk.len() % 2 != 0 || audio.len() + chunk.len() > 192000 * 60 * 2 { return Err("invalid audio chunk".into()); }
                audio.extend_from_slice(&chunk);
            }
            Some("done") if event["ok"] == true => break,
            _ => return Err("invalid operator event".into()),
        }
    }
    if let Some(path) = output {
        let rate = rate.ok_or("missing audio")?;
        let size = u32::try_from(audio.len())?;
        let mut wav = Vec::with_capacity(audio.len() + 44);
        wav.extend_from_slice(b"RIFF"); wav.extend_from_slice(&(36 + size).to_le_bytes()); wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes()); wav.extend_from_slice(&1u16.to_le_bytes()); wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&rate.to_le_bytes()); wav.extend_from_slice(&(rate * 2).to_le_bytes()); wav.extend_from_slice(&2u16.to_le_bytes()); wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data"); wav.extend_from_slice(&size.to_le_bytes()); wav.extend_from_slice(&audio);
        std::fs::write(path, wav)?;
    } else { stdoutln!("{}", transcript.ok_or("missing transcript")?); }
    Ok(0)
}
#[cfg(unix)]
fn attention(
    dir: &std::path::Path,
    all: bool,
    json: bool,
    command: Option<AttentionCommand>,
) -> Result<i32, Box<dyn std::error::Error>> {
    use serde_json::json;
    let mut request = json!({"id":1,"op":"attention"});
    let (action, all, raw, id) = match command {
        None => ("list", all, json, None),
        Some(AttentionCommand::List { all: a, json: j }) => ("list", all || a, json || j, None),
        Some(AttentionCommand::Resolve { id, note }) => {
            request["attention_id"] = json!(id);
            if let Some(note) = note {
                request["note"] = json!(note);
            }
            ("resolve", false, false, Some(id))
        }
        Some(AttentionCommand::Dismiss { id }) => {
            request["attention_id"] = json!(id);
            ("dismiss", false, false, Some(id))
        }
    };
    request["action"] = json!(action);
    if action == "list" {
        request["all"] = json!(all);
    }
    let response = Operator::connect(dir, &request)?.read()?;
    if let Some(id) = id {
        stdoutln!(
            "{} {id}",
            if action == "resolve" {
                "resolved"
            } else {
                "dismissed"
            }
        );
    } else if raw {
        stdoutln!("{}", serde_json::to_string_pretty(&response)?);
    } else {
        let items = response["items"].as_array().ok_or("missing items")?;
        if items.is_empty() {
            stdoutln!("nothing pending");
            return Ok(0);
        }
        stdoutln!("ID\tNODE\tSESSION\tKIND\tAGE\tTITLE");
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        for item in items {
            let field = |key: &str| safe(item[key].as_str().unwrap_or(""));
            let seconds = now.saturating_sub(
                item["since"]
                    .as_u64()
                    .filter(|&since| since != 0)
                    .map(|since| since / 1000)
                    .or_else(|| item["created_at"].as_u64())
                    .unwrap_or(now),
            );
            let age = if seconds < 60 {
                format!("{seconds}s")
            } else if seconds < 3600 {
                format!("{}m", seconds / 60)
            } else if seconds < 86400 {
                format!("{}h", seconds / 3600)
            } else {
                format!("{}d", seconds / 86400)
            };
            stdoutln!(
                "{}\t{}\t{}\t{}\t{}\t{}",
                item["id"],
                field("node"),
                field("session"),
                field("kind"),
                age,
                truncate(&field("title"), 80)
            );
            if matches!(item["kind"].as_str(), Some("needs_you" | "notice")) {
                if let Some(detail) = item["detail"].as_str().filter(|s| !s.is_empty()) {
                    stdoutln!("  {}", truncate(&safe(detail), 200));
                }
            }
        }
        let counts = &response["counts"];
        let parts: Vec<String> = [
            ("needs_you", "need you"),
            ("failed", "failed"),
            ("finished", "finished"),
            ("notice", "notice"),
        ]
        .iter()
        .filter_map(|(key, label)| {
            let n = counts[*key].as_u64().unwrap_or(0);
            (n > 0).then(|| format!("{n} {label}"))
        })
        .collect();
        if !parts.is_empty() {
            stdoutln!("{}", parts.join(" · "));
        }
    }
    Ok(0)
}
#[cfg(unix)]
fn truncate(s: &str, max: usize) -> String {
    let mut chars = s.chars();
    let mut result: String = chars.by_ref().take(max).collect();
    if chars.next().is_some() {
        result.push('…');
    }
    result
}
#[cfg(unix)]
fn attention_hint(dir: &std::path::Path) {
    let dir = dir.to_owned();
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let result = Operator::connect(
            &dir,
            &serde_json::json!({"id":1,"op":"attention","action":"list","all":false}),
        )
        .and_then(|mut operator| operator.read())
        .ok()
        .and_then(|response| response["counts"]["attention"].as_u64());
        let _ = tx.send(result);
    });
    if let Ok(Some(n)) = rx.recv_timeout(std::time::Duration::from_secs(3)) {
        if n > 0 {
            eprintln!("⚑ {n} pendientes — nova attention");
        }
    }
}
#[cfg(unix)]
fn session(
    dir: &std::path::Path,
    command: SessionCommand,
) -> Result<i32, Box<dyn std::error::Error>> {
    use serde_json::json;
    let mut request = json!({"id":1,"op":"session"});
    let mut raw = false;
    let action = match command {
        SessionCommand::List { node } => {
            request["node"] = json!(node);
            "list"
        }
        SessionCommand::Open {
            node,
            cwd,
            title,
            prompt,
            prompt_file,
        } => {
            request["node"] = json!(node);
            request["cwd"] = json!(cwd);
            if let Some(title) = title {
                request["title"] = json!(title);
            }
            if let Some(prompt) = prompt.or(prompt_file.map(std::fs::read_to_string).transpose()?) {
                request["prompt"] = json!(prompt);
            }
            "open"
        }
        SessionCommand::Send {
            node,
            session,
            message,
        } => {
            use std::io::Read;
            let message = if message == ["-"] {
                let mut text = String::new();
                std::io::stdin().read_to_string(&mut text)?;
                text
            } else {
                message.join(" ")
            };
            request["node"] = json!(node);
            request["session"] = json!(session);
            request["message"] = json!(message);
            "send"
        }
        SessionCommand::Read {
            node,
            session,
            since,
            max,
            json,
        } => {
            request["node"] = json!(node);
            request["session"] = json!(session);
            if let Some(since) = since {
                request["since_seq"] = json!(since);
            }
            if let Some(max) = max {
                request["max"] = json!(max);
            }
            raw = json;
            "read"
        }
        SessionCommand::Answer {
            node,
            session,
            question,
            yes,
            no,
            value,
            cancel,
        } => {
            request["node"] = json!(node);
            request["session"] = json!(session);
            request["question"] = json!(question);
            if yes || no {
                request["confirmed"] = json!(yes);
            } else if let Some(value) = value {
                request["value"] = json!(value);
            } else if cancel {
                request["cancelled"] = json!(true);
            }
            "answer"
        }
        SessionCommand::Close { node, session } => {
            request["node"] = json!(node);
            request["session"] = json!(session);
            "close"
        }
    };
    request["action"] = json!(action);
    let response = Operator::connect(dir, &request)?.read()?;
    let result = response.get("result").ok_or("missing result")?;
    match action {
        "list" => {
            let sessions = result["sessions"].as_array().ok_or("missing sessions")?;
            if sessions.is_empty() {
                stdoutln!("no sessions");
            } else {
                stdoutln!("ID\tSTATE\tTITLE\tCWD");
                for row in sessions {
                    stdoutln!(
                        "{}\t{}\t{}\t{}",
                        safe(row["id"].as_str().unwrap_or("")),
                        safe(row["state"].as_str().unwrap_or("")),
                        safe(row["title"].as_str().unwrap_or("")),
                        safe(row["cwd"].as_str().unwrap_or(""))
                    );
                }
            }
        }
        "open" => stdoutln!(
            "{}",
            safe(result["session"].as_str().ok_or("missing session")?)
        ),
        "send" => stdoutln!(
            "{}",
            if result["accepted"].as_bool().ok_or("missing accepted")? {
                "sent"
            } else {
                "not accepted"
            }
        ),
        "answer" => stdoutln!(
            "answered ({})",
            if result["ok"].as_bool().ok_or("missing answer result")? {
                "resolved"
            } else {
                "unconfirmed"
            }
        ),
        "close" => stdoutln!("closed"),
        "read" if raw => stdoutln!("{}", serde_json::to_string_pretty(result)?),
        "read" => {
            let node = request["node"].as_str().unwrap_or("");
            let session = request["session"].as_str().unwrap_or("");
            let mut shown_questions = std::collections::HashSet::new();
            let mut done = false;
            for entry in result["records"].as_array().ok_or("missing records")? {
                let record = &entry["record"];
                if record.get("type").is_none() {
                    if record["role"] == "assistant" {
                        if let Some(parts) = record["content"].as_array() {
                            for part in parts.iter().filter(|part| part["type"] == "toolCall") {
                                if let Some(name) = part["name"].as_str() {
                                    stdoutln!("· {}", safe(name));
                                }
                            }
                        }
                    }
                    if record["role"] == "toolResult" && record["isError"] == true {
                        let name = record["toolName"]
                            .as_str()
                            .or_else(|| record["toolCallId"].as_str())
                            .unwrap_or("unknown");
                        stdoutln!(
                            "{}",
                            safe(&format!(
                                "! tool {name}: {}",
                                text_content(&record["content"])
                            ))
                        );
                    } else if let Some((kind, line)) = render_message(record) {
                        print_rendered(kind, &line)?;
                    }
                    continue;
                }
                if record["type"] == "agent_start" {
                    done = false;
                }
                if let Some((kind, line)) = render_record(record, node, session) {
                    if kind == "done" && done {
                        continue;
                    }
                    if kind == "done" {
                        done = true;
                    }
                    if kind == "ask" {
                        if let Some(id) = record["id"].as_str() {
                            shown_questions.insert(id.to_owned());
                        }
                    }
                    print_rendered(kind, &line)?;
                }
            }
            if let Some(questions) = result["questions"].as_array() {
                for question in questions {
                    if question["id"]
                        .as_str()
                        .is_some_and(|id| shown_questions.contains(id))
                    {
                        continue;
                    }
                    if let Some((_, line)) = render_record(question, node, session) {
                        stdoutln!("{}", safe(&line));
                    } else {
                        stdoutln!(
                            "? {}: {}",
                            safe(question["id"].as_str().unwrap_or("")),
                            safe(
                                question["title"]
                                    .as_str()
                                    .or_else(|| question["message"].as_str())
                                    .unwrap_or("")
                            )
                        );
                    }
                }
            }
            stdoutln!("seq: {}", result["seq"].as_u64().ok_or("missing seq")?);
        }
        _ => unreachable!(),
    }
    Ok(0)
}

#[cfg(unix)]
fn print_rendered(kind: &str, text: &str) -> Result<(), StdoutError> {
    if matches!(kind, "assistant" | "user") {
        for (index, line) in text.split('\n').enumerate() {
            let prefix = if kind == "user" && index > 0 {
                "  "
            } else {
                ""
            };
            stdoutln!("{}{}", prefix, safe(&line.replace('\r', "")));
        }
    } else {
        stdoutln!("{}", safe(text));
    }
    Ok(())
}

#[cfg(unix)]
fn text_content(content: &serde_json::Value) -> String {
    if let Some(text) = content.as_str() {
        return text.to_owned();
    }
    content
        .as_array()
        .map(|parts| {
            parts
                .iter()
                .filter(|p| p["type"] == "text")
                .filter_map(|p| p["text"].as_str())
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

#[cfg(unix)]
fn render_message(message: &serde_json::Value) -> Option<(&'static str, String)> {
    let text = text_content(&message["content"]);
    match message["role"].as_str()? {
        "assistant" if !text.is_empty() => Some(("assistant", text)),
        "user" if !text.is_empty() => Some(("user", format!("> {text}"))),
        _ => None,
    }
}

/// Classify a record as assistant, user, ask, notify, tool, error, or done.
/// Ask and notify identify records requiring or conveying human attention.
#[cfg(unix)]
fn render_record(
    record: &serde_json::Value,
    node: &str,
    session: &str,
) -> Option<(&'static str, String)> {
    let s = |key: &str| record[key].as_str().unwrap_or("");
    match s("type") {
        "message_end" => render_message(&record["message"]),
        "extension_ui_request" => match s("method") {
            method @ ("select" | "confirm" | "input" | "editor") => {
                let mut detail = s("title").to_owned();
                for field in ["message", "placeholder", "prefill"] {
                    if !s(field).is_empty() {
                        detail.push_str(&format!(" — {}", s(field)));
                    }
                }
                if let Some(options) = record["options"].as_array() {
                    detail.push_str(&format!(
                        " — {}",
                        options
                            .iter()
                            .filter_map(|v| v.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    ));
                }
                let choice = if method == "confirm" {
                    "--yes|--no"
                } else {
                    "--value <value>"
                };
                Some(("ask", format!("? [{method}] {detail} (answer: nova session answer {node} {session} {} {choice})", s("id"))))
            }
            "notify" => Some((
                "notify",
                format!(
                    "! [{}] {}",
                    record["notifyType"].as_str().unwrap_or("info"),
                    s("message")
                ),
            )),
            _ => None,
        },
        "tool_execution_start" => Some(("tool", format!("· {}", s("toolName")))),
        "tool_execution_end" if record["isError"] == true => Some((
            "error",
            format!(
                "! tool {}: {}",
                s("toolName"),
                text_content(&record["result"]["content"])
            ),
        )),
        "nova_error" => Some(("error", format!("! {}: {}", s("step"), s("message")))),
        "nova_gap" => Some(("error", format!("! {} records dropped", record["dropped"]))),
        "nova_reattached" => Some(("error", "! session reattached".into())),
        "extension_error" => Some(("error", format!("! extension: {}", s("error")))),
        "agent_end" | "agent_settled" => Some(("done", "— done".into())),
        _ => None,
    }
}

#[cfg(unix)]
fn fs_stat(
    dir: &std::path::Path,
    node: &str,
    path: &str,
) -> Result<i32, Box<dyn std::error::Error>> {
    let mut operator = Operator::connect(
        dir,
        &serde_json::json!({"id":1,"op":"fs","action":"stat","node":node,"path":path}),
    )?;
    let response = operator.read()?;
    let stat = response.get("stat").ok_or("missing stat")?;
    stdoutln!("KIND: {}", safe(stat["kind"].as_str().unwrap_or("unknown")));
    stdoutln!(
        "SIZE: {}",
        stat["size"]
            .as_u64()
            .map_or_else(|| "-".into(), |v| v.to_string())
    );
    stdoutln!(
        "MTIME: {}",
        stat["mtime_ms"]
            .as_u64()
            .map_or_else(|| "-".into(), |v| format_utc((v / 1000) as i64))
    );
    stdoutln!(
        "MODE: {}",
        stat["unix_mode"]
            .as_u64()
            .map_or_else(|| "-".into(), |v| format!("{v:04o}"))
    );
    stdoutln!(
        "READONLY: {}",
        stat["readonly"]
            .as_bool()
            .map_or_else(|| "-".into(), |v| v.to_string())
    );
    Ok(0)
}
#[cfg(unix)]
fn fs_list(
    dir: &std::path::Path,
    node: &str,
    path: &str,
) -> Result<i32, Box<dyn std::error::Error>> {
    let mut operator = Operator::connect(
        dir,
        &serde_json::json!({"id":1,"op":"fs","action":"list","node":node,"path":path}),
    )?;
    let response = operator.read()?;
    let entries = response["entries"].as_array().ok_or("missing entries")?;
    stdoutln!("KIND\tNAME\tSIZE\tMTIME");
    for entry in entries {
        stdoutln!(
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
    use std::io::Write;
    const CHUNK: u64 = 256 * 1024;
    let mut offset = 0u64;
    let stdout = std::io::stdout();
    let mut output = stdout.lock();
    loop {
        let mut operator = Operator::connect(
            dir,
            &serde_json::json!({"id":1,"op":"fs","action":"read","node":node,"path":path,"offset":offset,"length":CHUNK}),
        )?;
        let response = operator.read()?;
        let bytes = STANDARD.decode(
            response["data_base64"]
                .as_str()
                .ok_or("missing read data")?,
        )?;
        if bytes.len() as u64 > CHUNK {
            return Err("read response exceeds requested length".into());
        }
        output.write_all(&bytes).map_err(StdoutError)?;
        if bytes.len() as u64 != CHUNK {
            break;
        }
        offset = offset.checked_add(CHUNK).ok_or("read offset overflow")?;
    }
    output.flush().map_err(StdoutError)?;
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
    use std::io::{BufRead, BufReader, Read};
    const CHUNK: u64 = 32 * 1024;
    let mut random = [0u8; 16];
    getrandom::fill(&mut random)
        .map_err(|e| format!("internal: transfer id generation failed: {e}"))?;
    let transfer: String = random.iter().map(|b| format!("{b:02x}")).collect();
    let io_error = |e: std::io::Error| format!("cannot read {}: {e}", local.display());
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
        let mut operator = Operator::connect(
            dir,
            &serde_json::json!({"id":1,"op":"fs","action":"write","node":node,"path":path,"transfer":transfer,"seq":seq,"data_base64":STANDARD.encode(&bytes),"last":last,"write_mode":if overwrite { "overwrite" } else { "create" }}),
        )?;
        operator.read()?;
        total += bytes.len() as u64;
        if last {
            break;
        }
        seq = seq
            .checked_add(1)
            .ok_or("internal: write sequence overflow")?;
    }
    stdoutln!("wrote {total} bytes to {node}:{path}");
    Ok(0)
}
#[cfg(unix)]
fn ask(
    dir: &std::path::Path,
    words: Vec<String>,
    timeout: Option<u64>,
    json: bool,
) -> Result<i32, Box<dyn std::error::Error>> {
    use std::io::{BufRead, Read, Write};
    const MAX: usize = 48 * 1024;
    let message = if words == ["-"] {
        let mut bytes = Vec::new();
        std::io::stdin()
            .lock()
            .take((MAX + 1) as u64)
            .read_to_end(&mut bytes)?;
        if bytes.len() > MAX {
            return Err("message too large (max 49152 bytes)".into());
        }
        String::from_utf8(bytes)?
    } else {
        words.join(" ")
    };
    if message.len() > MAX {
        return Err("message too large (max 49152 bytes)".into());
    }
    let mut request = serde_json::json!({"id":1,"op":"brain.ask","message":message});
    if let Some(timeout) = timeout {
        request["timeout_secs"] = timeout.into();
    }
    let mut operator = Operator::connect(dir, &request)?;
    let mut had_delta = false;
    let mut ends_newline = false;
    loop {
        let mut line = String::new();
        if operator.reader.read_line(&mut line)? == 0 {
            return Err("core closed the connection".into());
        }
        let event: serde_json::Value = serde_json::from_str(&line)?;
        if event["id"] != 1 {
            return Err("operator response id mismatch".into());
        }
        operator.reader.get_ref().set_read_timeout(None)?;
        if json {
            let mut out = std::io::stdout().lock();
            out.write_all(line.as_bytes()).map_err(StdoutError)?;
            out.flush().map_err(StdoutError)?;
        }
        if event["ok"] == false {
            let error = &event["error"];
            let code = error["code"].as_str().unwrap_or("internal");
            eprintln!(
                "{}: {}",
                safe(code),
                safe(
                    error["message"]
                        .as_str()
                        .unwrap_or("operator request failed")
                )
            );
            return Ok(if code == "timeout" { 124 } else { 1 });
        }
        match event["event"].as_str() {
            Some("tool") => {
                if !json {
                    eprintln!(
                        "· {}",
                        safe(event["name"].as_str().ok_or("missing tool name")?)
                    );
                }
            }
            Some("text") => {
                let delta = event["delta"].as_str().ok_or("missing text delta")?;
                had_delta = true;
                if !delta.is_empty() {
                    ends_newline = delta.ends_with('\n');
                }
                if !json {
                    let mut out = std::io::stdout().lock();
                    out.write_all(delta.as_bytes()).map_err(StdoutError)?;
                    out.flush().map_err(StdoutError)?;
                }
            }
            Some("answer") if event["ok"] == true => {
                if !json {
                    let mut out = std::io::stdout().lock();
                    if !had_delta {
                        let text = event["text"].as_str().ok_or("missing answer text")?;
                        out.write_all(text.as_bytes()).map_err(StdoutError)?;
                        ends_newline = text.ends_with('\n');
                    }
                    if !ends_newline {
                        out.write_all(b"\n").map_err(StdoutError)?;
                    }
                    out.flush().map_err(StdoutError)?;
                    drop(out);
                    attention_hint(dir);
                }
                return Ok(0);
            }
            _ => return Err("invalid operator event".into()),
        }
    }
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
    use std::io::Write;
    let mut operator = Operator::connect(
        dir,
        &serde_json::json!({"id":1,"op":"exec","node":node,"argv":argv,"cwd":cwd,"timeout_secs":timeout,"queue_ttl_secs":queue}),
    )?;
    loop {
        let event = operator.read()?;
        operator.reader.get_ref().set_read_timeout(None)?;
        match event["event"].as_str() {
            Some("accepted") => {}
            Some("queued") => eprintln!("queued for {node}"),
            Some("stdout") | Some("stderr") => {
                let data = event["data"].as_str().ok_or("missing stream data")?;
                if event["event"] == "stdout" {
                    let mut out = std::io::stdout().lock();
                    out.write_all(data.as_bytes()).map_err(StdoutError)?;
                    out.flush().map_err(StdoutError)?;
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
                if event["code"].is_null() {
                    return Err("remote process ended without an exit code".into());
                }
                let code = event["code"].as_i64().ok_or("invalid exit code")?;
                if (0..=255).contains(&code) {
                    return Ok(code as i32);
                }
                return Err(format!("remote exit code {code}").into());
            }
            _ => return Err("invalid operator event".into()),
        }
    }
}
#[cfg(unix)]
fn mcp_relay(dir: &std::path::Path, server: &str) -> Result<i32, Box<dyn std::error::Error>> {
    use std::{io::BufRead, sync::{Arc, atomic::{AtomicBool, Ordering}}};
    let mut operator = Operator::connect(dir, &serde_json::json!({"id": 1, "op": "mcp.run", "server": server})).map_err(|_| "mcp relay: core connection failed")?;
    operator.reader.get_ref().set_read_timeout(None).map_err(|_| "mcp relay: core connection failed")?;
    operator.reader.get_ref().set_write_timeout(None).map_err(|_| "mcp relay: core connection failed")?;
    let mut line = String::new();
    if operator.reader.read_line(&mut line).map_err(|_| "mcp relay: core handshake failed")? == 0 { return Err("mcp relay: core handshake failed".into()); }
    let response: serde_json::Value = serde_json::from_str(&line).map_err(|_| "mcp relay: core handshake failed")?;
    if response["id"] != 1 || !response["ok"].is_boolean() { return Err("mcp relay: core handshake failed".into()); }
    if response["ok"] == false {
        if let (Some(code), Some(message)) = (response["error"]["code"].as_str(), response["error"]["message"].as_str()) {
            return Err(format!("{}: {}", safe(code), safe(message)).into());
        }
        return Err("mcp relay: core rejected request".into());
    }
    let mut input_stream = operator.reader.get_ref().try_clone().map_err(|_| "mcp relay: core connection failed")?;
    let eof = Arc::new(AtomicBool::new(false));
    let input_eof = eof.clone();
    std::thread::spawn(move || {
        if std::io::copy(&mut std::io::stdin().lock(), &mut input_stream).is_ok() { input_eof.store(true, Ordering::Release); }
        let _ = input_stream.shutdown(std::net::Shutdown::Write);
    });
    std::io::copy(&mut operator.reader, &mut std::io::stdout().lock()).map_err(|_| "mcp relay: core connection failed")?;
    if !eof.load(Ordering::Acquire) { return Err("mcp relay: core closed unexpectedly".into()); }
    Ok(0)
}

#[cfg(unix)]
struct Operator {
    reader: std::io::BufReader<std::os::unix::net::UnixStream>,
}
#[cfg(unix)]
fn web(dir: &std::path::Path, command: WebCommand) -> Result<i32, Box<dyn std::error::Error>> {
    let status = || {
        Operator::connect(dir, &serde_json::json!({"id":1,"op":"web.status"}))?.read()
    };
    match command {
        WebCommand::Status => {
            let response = status()?;
            let configured = response["configured"].as_bool().ok_or("invalid web status")?;
            let listening = response["listening"].as_bool().ok_or("invalid web status")?;
            let address = response["address"].as_str();
            if let Some(address) = address {
                stdoutln!("Web de administración: https://{}", safe(address));
                if !listening {
                    let fallback = if configured { "el puerto está ocupado" } else { "sin contraseña" };
                    let reason = response["reason"].as_str().unwrap_or(fallback);
                    stdoutln!("No escucha: {}.", safe(reason));
                }
            } else {
                let fallback = if configured { "dirección no configurada" } else { "sin contraseña" };
                let reason = response["reason"].as_str().unwrap_or(fallback);
                stdoutln!("Web de administración: no escucha ({}).", safe(reason));
            }
            if let Some(fingerprint) = response["fingerprint"].as_str() {
                if fingerprint.len() % 2 != 0 || !fingerprint.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Err("invalid web fingerprint".into());
                }
                let fingerprint = fingerprint.as_bytes().chunks(2)
                    .map(|pair| String::from_utf8_lossy(pair).to_ascii_uppercase())
                    .collect::<Vec<_>>().join(":");
                stdoutln!("Huella del certificado: {fingerprint}");
            }
            if configured {
                let user = response["user"].as_str().ok_or("missing web user")?;
                stdoutln!("Usuario: {}", safe(user));
            }
        }
        WebCommand::Password { user } => {
            let password = password::read_new()?;
            let user = match user {
                Some(user) => user,
                None => status()?["user"].as_str().unwrap_or("nova").to_owned(),
            };
            Operator::connect(dir, &serde_json::json!({
                "id":1,"op":"web.password","user":user,"password":password
            }))?.read()?;
            stdoutln!("Contraseña guardada. Las sesiones abiertas se han cerrado.");
        }
    }
    Ok(0)
}

#[cfg(unix)]
fn pwa(dir: &std::path::Path, command: PwaCommand) -> Result<i32, Box<dyn std::error::Error>> {
    use std::io::BufRead;
    match command {
        PwaCommand::Code => {
            let request = serde_json::json!({"id":1,"op":"pwa.code"});
            let mut operator = Operator::connect(dir, &request)?;
            let mut line = String::new();
            operator.reader.read_line(&mut line)?;
            let response: serde_json::Value = serde_json::from_str(&line)?;
            if response["id"] != 1 { return Err("operator response id mismatch".into()); }
            if response["ok"] != true {
                return Err(safe(response["error"]["message"].as_str()
                    .unwrap_or("No se pudo obtener el código.")).into());
            }
            let code = response["code"].as_str().ok_or("invalid code response")?;
            let origin = response["origin"].as_str().ok_or("invalid origin response")?;
            stdoutln!("Código: {}", safe(code));
            stdoutln!("Vale 10 minutos y un solo uso.");
            stdoutln!("Escríbelo en Nova, en el iPhone: {}", safe(origin));
            Ok(0)
        }
    }
}

#[cfg(unix)]
fn approvals(dir: &std::path::Path, command: ApprovalsCommand) -> Result<i32, Box<dyn std::error::Error>> {
    let (request, action) = match command {
        ApprovalsCommand::Devices => (serde_json::json!({"id":1,"op":"approvals","action":"devices"}), "devices"),
        ApprovalsCommand::Allow { node } => (serde_json::json!({"id":1,"op":"approvals","action":"allow","node":node}), "change"),
        ApprovalsCommand::Deny { node } => (serde_json::json!({"id":1,"op":"approvals","action":"deny","node":node}), "change"),
        ApprovalsCommand::HomeAssistant { origin } => {
            let mut request = serde_json::json!({"id":1,"op":"approvals","action":"home_assistant"});
            if let Some(origin) = origin { request["origin"] = origin.into(); }
            (request, "origin")
        }
    };
    let mut operator = Operator::connect(dir, &request)?;
    let response = operator.read()?;
    match action {
        "origin" => stdoutln!("{}", safe(response["origin"].as_str().unwrap_or("off"))),
        "devices" => {
            for device in response["devices"].as_array().ok_or("invalid device response")? {
                stdoutln!("{}\t{}\t{}", safe(device["id"].as_str().unwrap_or("")), safe(device["name"].as_str().unwrap_or("")), if device["approved"] == true { "allow" } else { "deny" });
            }
        }
        _ => stdoutln!("{}: {}", safe(response["node"].as_str().unwrap_or("")), if response["approved"] == true { "allow" } else { "deny" }),
    }
    Ok(0)
}

#[cfg(unix)]
fn style(dir: &std::path::Path, command: Option<StyleCommand>) -> Result<i32, Box<dyn std::error::Error>> {
    use std::io::BufRead;
    let request = match command {
        None => serde_json::json!({"id":1,"actor":"operator","op":"style.get"}),
        Some(StyleCommand::Set { avatar }) => serde_json::json!({"id":1,"actor":"operator","op":"style.set","avatar":avatar}),
    };
    let mut operator = Operator::connect(dir, &request)?;
    let mut line = String::new();
    operator.reader.read_line(&mut line)?;
    let response: serde_json::Value = serde_json::from_str(&line)?;
    if response["ok"] != true { return Err(response["error"]["message"].as_str().unwrap_or("style request failed").to_owned().into()); }
    let avatar = response["avatar"].as_str().ok_or("invalid style response")?;
    stdoutln!("{avatar}");
    Ok(0)
}

#[cfg(unix)]
fn quiet_request(
    dir: &std::path::Path,
    request: serde_json::Value,
) -> Result<serde_json::Value, Box<dyn std::error::Error>> {
    use std::io::BufRead;
    let mut operator = Operator::connect(dir, &request)?;
    let mut line = String::new();
    operator.reader.read_line(&mut line)?;
    let response: serde_json::Value = serde_json::from_str(&line)?;
    if response["ok"] != true {
        return Err(response["error"]["message"].as_str()
            .unwrap_or("quiet request failed").to_owned().into());
    }
    Ok(response)
}

#[cfg(unix)]
fn quiet(
    dir: &std::path::Path,
    json_output: bool,
    command: Option<QuietCommand>,
) -> Result<i32, Box<dyn std::error::Error>> {
    use serde_json::json;
    let get = || quiet_request(dir, json!({"id":1,"actor":"operator","op":"quiet.get"}));
    let response = match command {
        None | Some(QuietCommand::Status) => get()?,
        Some(QuietCommand::On { targets }) => quiet_request(dir, json!({
            "id":1,"actor":"operator","op":"quiet.set","on":true,
            "targets":if targets.is_empty() { vec!["all".to_owned()] } else { targets }
        }))?,
        Some(QuietCommand::Off { targets }) => quiet_request(dir, json!({
            "id":1,"actor":"operator","op":"quiet.set","on":false,
            "targets":if targets.is_empty() { vec!["all".to_owned()] } else { targets }
        }))?,
        Some(QuietCommand::Schedule { command }) => {
            let (id, fields, enabled, add) = match command {
                QuietScheduleCommand::Remove { id } => {
                    let response = quiet_request(dir, json!({
                        "id":1,"actor":"operator","op":"quiet.schedule_remove","schedule_id":id
                    }))?;
                    return quiet_print(&response, json_output);
                }
                QuietScheduleCommand::Add { fields } => (String::new(), fields, None, true),
                QuietScheduleCommand::Edit { id, fields } => (id, fields, None, false),
                QuietScheduleCommand::Enable { id } => {
                    (id, QuietFields::default(), Some(true), false)
                }
                QuietScheduleCommand::Disable { id } => {
                    (id, QuietFields::default(), Some(false), false)
                }
            };
            let mut schedule = if add {
                json!({"id":"","enabled":true,"targets":["all"]})
            } else {
                let current = get()?;
                current["quiet"]["schedules"].as_array().ok_or("invalid quiet response")?
                    .iter().find(|item| item["id"] == id).cloned()
                    .ok_or("horario no encontrado")?
            };
            if let Some(value) = fields.name { schedule["name"] = json!(value); }
            if let Some(value) = fields.days { schedule["days"] = json!(parse_days(&value)?); }
            if let Some(value) = fields.from { schedule["start"] = json!(value); }
            if let Some(value) = fields.to { schedule["end"] = json!(value); }
            if let Some(value) = fields.devices {
                schedule["targets"] = json!(value.split(',').collect::<Vec<_>>());
            }
            if let Some(value) = enabled { schedule["enabled"] = json!(value); }
            for key in ["name", "days", "start", "end"] {
                if schedule.get(key).is_none() {
                    return Err(format!("falta el campo {key}").into());
                }
            }
            quiet_request(dir, json!({"id":1,"actor":"operator",
                "op":"quiet.schedule_save","schedule":schedule}))?
        }
    };
    quiet_print(&response, json_output)
}

#[cfg(unix)]
fn quiet_print(response: &serde_json::Value, json_output: bool)
    -> Result<i32, Box<dyn std::error::Error>>
{
    if json_output {
        stdoutln!("{response}");
        return Ok(0);
    }
    let quiet = &response["quiet"];
    let devices = quiet["devices"].as_array().ok_or("invalid quiet response")?;
    let schedules = quiet["schedules"].as_array().ok_or("invalid quiet response")?;
    stdoutln!("DISPOSITIVO\tESTADO\tMOTIVO\tHASTA");
    for device in devices {
        let reason = match device["source"].as_str() {
            Some("manual") => "manual",
            Some("schedule") => "horario",
            _ => "ninguno",
        };
        stdoutln!("{}\t{}\t{}\t{}", safe(device["name"].as_str().unwrap_or("")),
            if device["active"] == true { "silencio" } else { "activo" }, reason,
            safe(device["until"].as_str().unwrap_or("-")));
    }
    stdoutln!("\nHORARIOS");
    for schedule in schedules {
        stdoutln!("{}\t{}\t{}\t{}–{}\t{}\t{}",
            safe(schedule["id"].as_str().unwrap_or("")),
            safe(schedule["name"].as_str().unwrap_or("")), schedule["days"],
            safe(schedule["start"].as_str().unwrap_or("")),
            safe(schedule["end"].as_str().unwrap_or("")), schedule["targets"],
            if schedule["enabled"] == true { "activado" } else { "desactivado" });
    }
    Ok(0)
}

#[cfg(unix)]
impl Operator {
    fn connect(
        dir: &std::path::Path,
        request: &serde_json::Value,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        use std::io::Write;
        let path = dir.join("operator.sock");
        let mut stream = std::os::unix::net::UnixStream::connect(&path).map_err(|e| {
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
        stream.set_read_timeout(Some(std::time::Duration::from_secs(75)))?;
        stream.set_write_timeout(Some(std::time::Duration::from_secs(30)))?;
        writeln!(stream, "{request}")?;
        Ok(Self {
            reader: std::io::BufReader::new(stream),
        })
    }
    fn read(&mut self) -> Result<serde_json::Value, Box<dyn std::error::Error>> {
        use std::io::BufRead;
        let mut line = String::new();
        if self.reader.read_line(&mut line)? == 0 {
            return Err("core closed the connection".into());
        }
        let value: serde_json::Value = serde_json::from_str(&line)?;
        if value["id"] != 1 {
            return Err("operator response id mismatch".into());
        }
        if value["ok"] == false || (value["ok"].is_null() && value["event"].is_null()) {
            let error = &value["error"];
            return Err(format!(
                "{}: {}",
                safe(error["code"].as_str().unwrap_or("internal")),
                safe(
                    error["message"]
                        .as_str()
                        .unwrap_or("operator request failed")
                )
            )
            .into());
        }
        Ok(value)
    }
}
#[cfg(unix)]
fn print_inventory(value: &serde_json::Value) -> Result<(), StdoutError> {
    for (key, label, suffix) in [
        ("hostname", "Hostname", ""),
        ("arch", "Arch", ""),
        ("user", "User", ""),
        ("cpu_cores", "CPU cores", ""),
        ("ram_total_bytes", "Memory", " bytes"),
        ("disk_total_bytes", "Disk", " bytes"),
    ] {
        if let Some(v) = value.get(key).filter(|v| !v.is_null()) {
            let text = v.as_str().map_or_else(|| v.to_string(), safe);
            stdoutln!("{label}: {text}{suffix}");
        }
        if key == "hostname" {
            let parts: Vec<_> = ["os", "os_version"]
                .iter()
                .filter_map(|k| value[*k].as_str())
                .map(safe)
                .collect();
            if !parts.is_empty() {
                stdoutln!("OS: {}", parts.join(" "));
            }
        }
    }
    if let Some(ips) = value["ips"].as_array() {
        stdoutln!(
            "IPs: {}",
            ips.iter()
                .filter_map(|v| v.as_str())
                .map(safe)
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    if let Some(tools) = value["tools"].as_array() {
        stdoutln!(
            "Tools: {}",
            tools
                .iter()
                .filter_map(|v| v["name"].as_str().map(|name| {
                    match v["version"].as_str() {
                        Some(version) => format!("{} {}", safe(name), safe(version)),
                        None => safe(name),
                    }
                }))
                .collect::<Vec<_>>()
                .join(", ")
        );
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
fn run() -> Result<i32, Box<dyn std::error::Error>> {
    Err("operator socket requires Unix".into())
}
