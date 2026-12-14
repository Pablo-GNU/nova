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
#[serde(deny_unknown_fields)]
pub struct Hello {
    pub node_id: String,
    pub client_version: String,
    pub protocol_version: u64,
    pub os: String,
    pub child_nodes: Vec<String>,
}

/// core → client.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HelloAck {
    pub accepted_version: u64,
    pub heartbeat_interval_secs: u64,
    /// Server time, milliseconds since the Unix epoch.
    pub server_time_ms: u64,
}

/// Both directions; [`crate::OFFLINE_MISSED_HEARTBEATS`] missed in a row mark the node offline.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Heartbeat {
    /// Milliseconds since the Unix epoch.
    pub timestamp_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tool {
    pub name: String,
    pub version: Option<String>,
}

/// client → core; sent on connect and on change.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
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
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ExecCommand {
    Argv { program: String, args: Vec<String> },
    Shell { line: String },
}

/// core → client.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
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
#[serde(deny_unknown_fields)]
pub struct ExecStream {
    pub stream: StreamKind,
    /// Base64.
    pub chunk: String,
    pub seq: u64,
}

/// core → client.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecStdin {
    /// Base64.
    pub chunk: String,
}

/// core → client; `ref` of the envelope names the running command.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecCancel {}

/// client → core.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecResult {
    pub exit_code: Option<i32>,
    pub signal: Option<String>,
    pub duration_ms: u64,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FsList {
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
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
#[serde(deny_unknown_fields)]
pub struct FsWrite {
    pub path: String,
    /// Base64 chunk.
    pub data: String,
    pub seq: u64,
    /// Unix permission bits for the file (e.g. `0o644`). `None` = platform
    /// default (the client's umask). Ignored on Windows.
    pub unix_mode: Option<u32>,
    /// Whether to create, overwrite or append.
    pub write_mode: WriteMode,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FsMkdir {
    pub path: String,
    pub parents: bool,
    /// Unix permission bits for created directories (e.g. `0o755`). `None` =
    /// platform default (the client's umask). Ignored on Windows.
    pub unix_mode: Option<u32>,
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
#[serde(deny_unknown_fields)]
pub struct FsEntry {
    pub name: String,
    pub kind: FsEntryKind,
    pub size: u64,
    pub mtime_ms: u64,
    /// Unix permission bits as reported by the client. Always present; on
    /// Windows clients report a synthesized value and it carries no
    /// enforcement meaning.
    pub unix_mode: u32,
}

/// client → core; result of an fs op or one chunk of it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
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
///
/// Design §6.2 lists `ref` in the `error` payload, so it is kept here. The
/// **envelope** `ref` is authoritative: routers and correlators must use it.
/// The payload `ref` is informational (it lets an error be read without its
/// envelope, e.g. in logs) and should equal the envelope `ref` when both are
/// set. They may differ only in that the payload `ref` is `None`, or when an
/// error is not an answer to one request (both `None`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ErrorPayload {
    pub code: ErrorCode,
    pub message: String,
    #[serde(rename = "ref")]
    pub r#ref: Option<String>,
}
