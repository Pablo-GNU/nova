//! Phase-1 message kinds (design §6.2).

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// A message kind with its payload, tagged by `type` / `payload` on the wire.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "payload")]
pub enum Message {
    #[serde(rename = "hello")]
    Hello(Hello),
    #[serde(rename = "hello_ack")]
    HelloAck(HelloAck),
    #[serde(rename = "heartbeat")]
    Heartbeat(Heartbeat),
    #[serde(rename = "inventory.report")]
    InventoryReport(InventoryReport),
    #[serde(rename = "exec.request")]
    ExecRequest(ExecRequest),
    #[serde(rename = "exec.stream")]
    ExecStream(ExecStream),
    #[serde(rename = "exec.stdin")]
    ExecStdin(ExecStdin),
    #[serde(rename = "exec.cancel")]
    ExecCancel(ExecCancel),
    #[serde(rename = "exec.result")]
    ExecResult(ExecResult),
    #[serde(rename = "fs.list")]
    FsList(FsList),
    #[serde(rename = "fs.read")]
    FsRead(FsRead),
    #[serde(rename = "fs.write")]
    FsWrite(FsWrite),
    #[serde(rename = "fs.mkdir")]
    FsMkdir(FsMkdir),
    #[serde(rename = "fs.result")]
    FsResult(FsResult),
    #[serde(rename = "error")]
    Error(ErrorPayload),
}

/// client → core.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Hello {
    pub node_id: String,
    pub client_version: String,
    pub protocol_version: u64,
    pub os: String,
    pub child_nodes: Vec<String>,
}

/// core → client.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HelloAck {
    pub accepted_version: u64,
    pub heartbeat_interval_secs: u64,
    /// Server time, milliseconds since the Unix epoch.
    pub server_time_ms: u64,
}

/// Both directions; 3 missed in a row mark the node offline.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Heartbeat {
    /// Milliseconds since the Unix epoch.
    pub timestamp_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Tool {
    pub name: String,
    pub version: Option<String>,
}

/// client → core; sent on connect and on change.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InventoryReport {
    pub hostname: String,
    pub os: String,
    pub os_version: String,
    pub arch: String,
    pub user: String,
    pub cpu_cores: u32,
    pub ram_total_bytes: u64,
    pub disk_total_bytes: u64,
    pub ips: Vec<String>,
    pub tools: Vec<Tool>,
}

/// Program with args, or a shell string.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ExecCommand {
    Argv { program: String, args: Vec<String> },
    Shell { line: String },
}

/// core → client.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExecRequest {
    pub command: ExecCommand,
    pub cwd: Option<String>,
    pub env: BTreeMap<String, String>,
    /// Whether `exec.stdin` messages will follow.
    pub stdin: bool,
    pub timeout_secs: Option<u64>,
    pub max_output_bytes: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StreamKind {
    Stdout,
    Stderr,
}

/// client → core.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExecStream {
    pub stream: StreamKind,
    /// Base64.
    pub chunk: String,
    pub seq: u64,
}

/// core → client.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExecStdin {
    /// Base64.
    pub chunk: String,
}

/// core → client; `ref` of the envelope names the running command.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExecCancel {}

/// client → core.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExecResult {
    pub exit_code: Option<i32>,
    pub signal: Option<String>,
    pub duration_ms: u64,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FsList {
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FsRead {
    pub path: String,
    pub offset: u64,
    pub length: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WriteMode {
    Create,
    Overwrite,
    Append,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FsWrite {
    pub path: String,
    /// Base64 chunk.
    pub data: String,
    pub seq: u64,
    pub mode: Option<u32>,
    pub write_mode: WriteMode,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FsMkdir {
    pub path: String,
    pub parents: bool,
    pub mode: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FsEntryKind {
    File,
    Dir,
    Symlink,
    Other,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FsEntry {
    pub name: String,
    pub kind: FsEntryKind,
    pub size: u64,
    pub mtime_ms: u64,
    pub mode: u32,
}

/// client → core; result of an fs op or one chunk of it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FsResult {
    /// Present for `fs.list`.
    pub entries: Option<Vec<FsEntry>>,
    /// Base64 chunk, present for `fs.read`.
    pub data: Option<String>,
    pub seq: u64,
    /// True on the final (or only) chunk.
    pub last: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    NotFound,
    Denied,
    Timeout,
    Offline,
    Invalid,
    AlreadyBound,
    Internal,
}

/// Both directions.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ErrorPayload {
    pub code: ErrorCode,
    pub message: String,
    #[serde(rename = "ref")]
    pub r#ref: Option<String>,
}
