#![forbid(unsafe_code)]
//! Node-side filesystem handling for decoded nova envelopes.
use base64::{engine::general_purpose::STANDARD, Engine};
use nova_proto::{
    Envelope, ErrorCode, ErrorPayload, ExecCommand, ExecResult, FsEntry, FsEntryKind, FsResult,
    FsWrite, Message, NodeLimits, WriteMode,
};
use std::{
    collections::HashMap,
    io::{self, Seek, Write},
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, UNIX_EPOCH},
};
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio::time::Instant;

const CHUNK: usize = 256 * 1024;
const READ_CAP: u64 = 16 * 1024 * 1024;

const IDLE: Duration = Duration::from_secs(60);
type Transfers = Arc<Mutex<HashMap<String, Transfer>>>;
struct Transfer {
    file: tempfile::NamedTempFile,
    path: String,
    mode: WriteMode,
    unix_mode: Option<u32>,
    default_permissions: Option<std::fs::Permissions>,
    next: u64,
    touched: Instant,
}

pub struct Handler {
    node: String,
    transfers: Transfers,
    idle: Duration,
    limits: NodeLimits,
}
impl Handler {
    pub fn new(node: &str) -> Self {
        Self::with_idle_timeout(node, IDLE)
    }
    /// Configure transfer expiry; Tokio's clock can be controlled in tests.
    pub fn with_idle_timeout(node: &str, idle: Duration) -> Self {
        Self {
            node: node.into(),
            transfers: Arc::new(Mutex::new(HashMap::new())),
            idle,
            limits: NodeLimits {
                default_timeout_secs: 60,
                max_timeout_secs: 3600,
                default_max_output_bytes: 1048576,
                max_output_bytes: 16777216,
            },
        }
    }
    /// Construct a handler with an explicit local exec policy.
    pub fn with_limits(node: &str, limits: NodeLimits) -> Self {
        let mut handler = Self::new(node);
        handler.limits = limits;
        handler
    }
    /// Accept only envelopes decoded by nova-proto or delivered by nova-link.
    pub async fn handle(&self, envelope: Envelope) -> Vec<Envelope> {
        let reference = envelope.id.clone();
        if let Some(code) = envelope.refusal() {
            return vec![self.error(&reference, code, "unsupported request")];
        }
        if matches!(envelope.message, Message::Error(_)) {
            return vec![];
        }
        match self.dispatch(&reference, envelope.message).await {
            Ok(messages) => messages
                .into_iter()
                .map(|message| self.reply(&reference, message))
                .collect(),
            Err((code, message)) => vec![self.error(&reference, code, &message)],
        }
    }
    fn reply(&self, reference: &str, message: Message) -> Envelope {
        let ms = std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        let mut random = [0; 10];
        // If the RNG fails, do not silently reuse response IDs.
        aws_lc_rs::rand::fill(&mut random).expect("OS randomness unavailable");
        let mut n =
            (u128::from(ms) << 80) | random.iter().fold(0u128, |v, b| (v << 8) | u128::from(*b));
        let mut id = [b'0'; 26];
        for c in id.iter_mut().rev() {
            *c = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ"[(n & 31) as usize];
            n >>= 5;
        }
        Envelope::new(
            String::from_utf8_lossy(&id),
            &self.node,
            Some(reference.into()),
            message,
        )
    }
    fn error(&self, reference: &str, code: ErrorCode, message: &str) -> Envelope {
        self.reply(
            reference,
            Message::Error(ErrorPayload {
                code,
                message: message.into(),
                r#ref: Some(reference.into()),
            }),
        )
    }
    async fn dispatch(
        &self,
        reference: &str,
        message: Message,
    ) -> Result<Vec<Message>, (ErrorCode, String)> {
        match message {
            Message::ExecRequest(req) => {
                req.resolve_limits(&self.limits)
                    .map_err(|e| (e.code(), e.to_string()))?;
                let mut cmd = match req.command {
                    ExecCommand::Argv { program, args } => {
                        let mut cmd = tokio::process::Command::new(program);
                        cmd.args(args);
                        cmd
                    }
                    ExecCommand::Shell { line } => {
                        #[cfg(windows)]
                        let mut cmd = tokio::process::Command::new("cmd");
                        #[cfg(not(windows))]
                        let mut cmd = tokio::process::Command::new("sh");
                        #[cfg(windows)]
                        cmd.arg("/C").arg(line);
                        #[cfg(not(windows))]
                        cmd.arg("-c").arg(line);
                        cmd
                    }
                    ExecCommand::Unknown => {
                        return Err((ErrorCode::Unsupported, "unsupported request".into()))
                    }
                };
                if let Some(cwd) = req.cwd {
                    cmd.current_dir(cwd);
                }
                cmd.envs(req.env);
                cmd.stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null());
                let start = std::time::Instant::now();
                let status = cmd.status().await.map_err(io_error)?;
                Ok(vec![Message::ExecResult(ExecResult {
                    exit_code: status.code(),
                    signal: None,
                    duration_ms: start.elapsed().as_millis().min(u128::from(u64::MAX)) as u64,
                    truncated: false,
                    timed_out: false,
                    cancelled: false,
                })])
            }
            Message::FsList(req) => {
                let mut dir = tokio::fs::read_dir(req.path).await.map_err(io_error)?;
                let mut entries = Vec::new();
                while let Some(entry) = dir.next_entry().await.map_err(io_error)? {
                    let metadata = tokio::fs::symlink_metadata(entry.path())
                        .await
                        .map_err(io_error)?;
                    let mtime_ms = metadata
                        .modified()
                        .ok()
                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                        .map_or(0, |t| t.as_millis().min(u128::from(u64::MAX)) as u64);
                    entries.push(FsEntry {
                        name: entry.file_name().to_string_lossy().into_owned(),
                        kind: kind(metadata.file_type()),
                        size: metadata.len(),
                        mtime_ms,
                        unix_mode: mode(&metadata),
                    });
                }
                entries.sort_by(|a, b| a.name.cmp(&b.name));
                Ok(vec![result(Some(entries), None, 0, true)])
            }
            Message::FsRead(req) => {
                if req.length > READ_CAP {
                    return Err((ErrorCode::Invalid, "read exceeds size cap".into()));
                }
                let mut file = tokio::fs::File::open(req.path).await.map_err(io_error)?;
                file.seek(std::io::SeekFrom::Start(req.offset))
                    .await
                    .map_err(io_error)?;
                let mut data = Vec::new();
                file.take(req.length)
                    .read_to_end(&mut data)
                    .await
                    .map_err(io_error)?;
                let count = data.len().div_ceil(CHUNK).max(1);
                Ok((0..count)
                    .map(|i| {
                        let start = i * CHUNK;
                        let end = (start + CHUNK).min(data.len());
                        result(
                            None,
                            Some(STANDARD.encode(&data[start..end])),
                            i as u64,
                            i + 1 == count,
                        )
                    })
                    .collect())
            }
            Message::FsWrite(req) => {
                self.write_chunk(reference, req)?;
                Ok(vec![result(None, None, 0, true)])
            }
            Message::FsMkdir(req) => {
                let mut builder = tokio::fs::DirBuilder::new();
                builder.recursive(req.parents);
                builder.create(&req.path).await.map_err(io_error)?;
                set_path_mode(Path::new(&req.path), req.unix_mode)
                    .await
                    .map_err(io_error)?;
                Ok(vec![result(None, None, 0, true)])
            }
            _ => Err((ErrorCode::Unsupported, "unsupported request".into())),
        }
    }

    fn write_chunk(&self, id: &str, req: FsWrite) -> Result<(), (ErrorCode, String)> {
        let invalid = || (ErrorCode::Invalid, "invalid write transfer".into());
        let mut transfers = self.transfers.lock().expect("transfer mutex poisoned");
        let now = Instant::now();
        transfers.retain(|_, t| now.duration_since(t.touched) < self.idle);
        let key = req.transfer.as_deref().unwrap_or(id);
        let mut transfer = if req.transfer.is_some() {
            let t = transfers.remove(key).ok_or_else(invalid)?;
            if req.seq != t.next
                || req.path != t.path
                || req.write_mode != t.mode
                || req.unix_mode != t.unix_mode
            {
                return Err(invalid());
            }
            t
        } else {
            if req.seq != 0 || transfers.remove(key).is_some() {
                return Err(invalid());
            }
            let path = Path::new(&req.path);
            let parent = path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new("."));
            let mut builder = tempfile::Builder::new();
            builder.prefix(".nova-write-");
            #[cfg(unix)]
            if req.unix_mode.is_none() && req.write_mode != WriteMode::Append {
                use std::os::unix::fs::PermissionsExt;
                builder.permissions(std::fs::Permissions::from_mode(0o666));
            }
            let file = builder.tempfile_in(parent).map_err(io_error)?;
            let default_permissions =
                if req.unix_mode.is_none() && req.write_mode != WriteMode::Append {
                    Some(file.as_file().metadata().map_err(io_error)?.permissions())
                } else {
                    None
                };
            if req.unix_mode.is_none() && req.write_mode == WriteMode::Overwrite {
                match std::fs::metadata(path) {
                    Ok(metadata) => file
                        .as_file()
                        .set_permissions(metadata.permissions())
                        .map_err(io_error)?,
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => return Err(io_error(e)),
                }
            }
            Transfer {
                file,
                path: req.path.clone(),
                mode: req.write_mode,
                unix_mode: req.unix_mode,
                default_permissions,
                next: 0,
                touched: now,
            }
        };
        let bytes = STANDARD
            .decode(&req.data)
            .map_err(|e| (ErrorCode::Invalid, e.to_string()))?;
        transfer.file.write_all(&bytes).map_err(io_error)?;
        transfer.next = req.seq.checked_add(1).ok_or_else(invalid)?;
        transfer.touched = now;
        if req.last {
            publish(transfer)?;
        } else {
            transfers.insert(key.to_owned(), transfer);
            if req.transfer.is_none() {
                let weak = Arc::downgrade(&self.transfers);
                let key = key.to_owned();
                let idle = self.idle;
                let mut deadline = now + idle;
                tokio::spawn(async move {
                    loop {
                        tokio::time::sleep_until(deadline).await;
                        let Some(transfers) = weak.upgrade() else {
                            break;
                        };
                        let mut transfers = transfers.lock().expect("transfer mutex poisoned");
                        let Some(transfer) = transfers.get(&key) else {
                            break;
                        };
                        deadline = transfer.touched + idle;
                        if Instant::now() >= deadline {
                            transfers.remove(&key);
                            break;
                        }
                    }
                });
            }
        }
        Ok(())
    }
}

fn publish(mut t: Transfer) -> Result<(), (ErrorCode, String)> {
    t.file.flush().map_err(io_error)?;
    if t.mode == WriteMode::Append {
        let mut target = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&t.path)
            .map_err(io_error)?;
        set_file_mode(&target, t.unix_mode).map_err(io_error)?;
        t.file.rewind().map_err(io_error)?;
        io::copy(&mut t.file, &mut target).map_err(io_error)?;
    } else {
        if t.unix_mode.is_none() {
            let existing = if t.mode == WriteMode::Overwrite {
                match std::fs::metadata(&t.path) {
                    Ok(metadata) => Some(metadata.permissions()),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => None,
                    Err(e) => return Err(io_error(e)),
                }
            } else {
                None
            };
            let permissions = existing.or(t.default_permissions);
            if let Some(permissions) = permissions {
                t.file
                    .as_file()
                    .set_permissions(permissions)
                    .map_err(io_error)?;
            }
        }
        set_file_mode(t.file.as_file(), t.unix_mode).map_err(io_error)?;
        match t.mode {
            WriteMode::Create => t.file.persist_noclobber(&t.path),
            WriteMode::Overwrite => t.file.persist(&t.path),
            _ => return Err((ErrorCode::Unsupported, "unknown write mode".into())),
        }
        .map_err(|e| io_error(e.error))?;
    }
    Ok(())
}
fn result(entries: Option<Vec<FsEntry>>, data: Option<String>, seq: u64, last: bool) -> Message {
    Message::FsResult(FsResult {
        entries,
        data,
        seq,
        last,
    })
}
fn io_error(e: io::Error) -> (ErrorCode, String) {
    let code = match e.kind() {
        io::ErrorKind::NotFound => ErrorCode::NotFound,
        io::ErrorKind::PermissionDenied => ErrorCode::Denied,
        io::ErrorKind::InvalidInput | io::ErrorKind::AlreadyExists => ErrorCode::Invalid,
        io::ErrorKind::TimedOut => ErrorCode::Timeout,
        _ => ErrorCode::Internal,
    };
    (code, e.to_string())
}
fn kind(t: std::fs::FileType) -> FsEntryKind {
    if t.is_file() {
        return FsEntryKind::File;
    }
    if t.is_dir() {
        return FsEntryKind::Dir;
    }
    if t.is_symlink() {
        return FsEntryKind::Symlink;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileTypeExt;
        if t.is_socket() {
            return FsEntryKind::Socket;
        }
        if t.is_fifo() {
            return FsEntryKind::Fifo;
        }
        if t.is_block_device() {
            return FsEntryKind::BlockDevice;
        }
        if t.is_char_device() {
            return FsEntryKind::CharDevice;
        }
    }
    FsEntryKind::Other
}
#[cfg(unix)]
fn mode(m: &std::fs::Metadata) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    m.permissions().mode() & 0o7777
}
#[cfg(not(unix))]
fn mode(_: &std::fs::Metadata) -> u32 {
    0
}
#[cfg(unix)]
fn set_file_mode(file: &std::fs::File, mode: Option<u32>) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    if let Some(mode) = mode {
        file.set_permissions(std::fs::Permissions::from_mode(mode))?;
    }
    Ok(())
}
#[cfg(not(unix))]
fn set_file_mode(_: &std::fs::File, _: Option<u32>) -> io::Result<()> {
    Ok(())
}
#[cfg(unix)]
async fn set_path_mode(path: &Path, mode: Option<u32>) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    if let Some(mode) = mode {
        tokio::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).await?;
    }
    Ok(())
}
#[cfg(not(unix))]
async fn set_path_mode(_: &Path, _: Option<u32>) -> io::Result<()> {
    Ok(())
}
