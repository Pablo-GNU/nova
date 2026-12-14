#![forbid(unsafe_code)]
//! Node-side filesystem handling for decoded nova envelopes.
use base64::{engine::general_purpose::STANDARD, Engine};
use nova_proto::{
    Envelope, ErrorCode, ErrorPayload, ExecCommand, ExecResult, ExecStream, FsEntry, FsEntryKind,
    FsResult, FsWrite, Message, NodeLimits, StreamKind, WriteMode,
};
use std::{
    collections::HashMap,
    io::{self, Seek, Write},
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, UNIX_EPOCH},
};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::sync::mpsc;
use tokio::time::Instant;

const CHUNK: usize = 256 * 1024;
const READ_CAP: u64 = 16 * 1024 * 1024;
const STREAM_GRACE: Duration = Duration::from_secs(2);

const IDLE: Duration = Duration::from_secs(60);
type Transfers = Arc<Mutex<HashMap<String, Transfer>>>;
struct ExecHandle {
    stdin: Option<mpsc::Sender<(String, Vec<u8>, bool)>>,
    cancel: Option<mpsc::UnboundedSender<()>>,
}
type Running = Arc<Mutex<HashMap<String, ExecHandle>>>;
#[derive(Default)]
struct OutputBudget {
    used: u64,
    truncated: bool,
}
struct Transfer {
    file: tempfile::NamedTempFile,
    path: String,
    mode: WriteMode,
    unix_mode: Option<u32>,
    default_permissions: Option<std::fs::Permissions>,
    next: u64,
    size: u64,
    touched: Instant,
}

#[derive(Clone)]
pub struct Handler {
    outbound: mpsc::Sender<Envelope>,
    running: Running,
    node: String,
    transfers: Transfers,
    idle: Duration,
    limits: NodeLimits,
}
impl Handler {
    pub fn new(node: &str, outbound: mpsc::Sender<Envelope>) -> Self {
        Self::with_idle_timeout(node, IDLE, outbound)
    }
    /// Configure transfer expiry; Tokio's clock can be controlled in tests.
    pub fn with_idle_timeout(node: &str, idle: Duration, outbound: mpsc::Sender<Envelope>) -> Self {
        Self {
            outbound,
            running: Arc::new(Mutex::new(HashMap::new())),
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
    pub fn with_limits(node: &str, limits: NodeLimits, outbound: mpsc::Sender<Envelope>) -> Self {
        let mut handler = Self::new(node, outbound);
        handler.limits = limits;
        handler
    }
    /// Accept only envelopes decoded by nova-proto or delivered by nova-link.
    pub async fn handle(&self, envelope: Envelope) {
        let reference = envelope.id.clone();
        if let Some(code) = envelope.refusal() {
            let _ = self
                .outbound
                .send(self.error(&reference, code, "unsupported request"))
                .await;
            return;
        }
        if matches!(envelope.message, Message::Error(_)) {
            return;
        }
        if let Message::ExecStdin(input) = envelope.message {
            let target = envelope.r#ref.as_deref().unwrap_or("");
            let result = {
                let mut running = self.running.lock().expect("running mutex poisoned");
                match running.get_mut(target) {
                    None => Err((ErrorCode::NotFound, "command not found".into())),
                    Some(handle) => match &handle.stdin {
                        None => Err((ErrorCode::NotFound, "stdin closed".into())),
                        Some(sender) => match STANDARD.decode(&input.chunk) {
                            Err(e) => Err((ErrorCode::Invalid, e.to_string())),
                            Ok(data) => match sender.try_send((reference.clone(), data, input.eof))
                            {
                                Ok(()) => {
                                    if input.eof {
                                        handle.stdin = None;
                                    }
                                    Ok(())
                                }
                                Err(mpsc::error::TrySendError::Full(_)) => {
                                    Err((ErrorCode::Busy, "stdin queue full".into()))
                                }
                                Err(mpsc::error::TrySendError::Closed(_)) => {
                                    Err((ErrorCode::NotFound, "stdin closed".into()))
                                }
                            },
                        },
                    },
                }
            };
            if let Err((code, message)) = result {
                let _ = self
                    .outbound
                    .send(self.error(&reference, code, &message))
                    .await;
            }
            return;
        }
        if let Message::ExecCancel(_) = envelope.message {
            let target = envelope.r#ref.as_deref().unwrap_or("");
            let sent = self
                .running
                .lock()
                .expect("running mutex poisoned")
                .get(target)
                .and_then(|handle| handle.cancel.as_ref())
                .is_some_and(|cancel| cancel.send(()).is_ok());
            if !sent {
                let _ = self
                    .outbound
                    .send(self.error(&reference, ErrorCode::NotFound, "command not found"))
                    .await;
            }
            return;
        }
        if let Message::ExecRequest(req) = envelope.message {
            if let Err((code, message)) = self.start_exec(&reference, req) {
                let _ = self
                    .outbound
                    .send(self.error(&reference, code, &message))
                    .await;
            }
            return;
        }
        let messages = match self.dispatch(&reference, envelope.message).await {
            Ok(messages) => messages
                .into_iter()
                .map(|message| self.reply(&reference, message))
                .collect(),
            Err((code, message)) => vec![self.error(&reference, code, &message)],
        };
        for message in messages {
            if self.outbound.send(message).await.is_err() {
                break;
            }
        }
    }

    fn start_exec(
        &self,
        reference: &str,
        req: nova_proto::ExecRequest,
    ) -> Result<(), (ErrorCode, String)> {
        let limits = req
            .resolve_limits(&self.limits)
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
        cmd.kill_on_drop(true);
        cmd.stdin(if req.stdin {
            std::process::Stdio::piped()
        } else {
            std::process::Stdio::null()
        })
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
        #[cfg(unix)]
        cmd.process_group(0);
        let mut running = self.running.lock().expect("running mutex poisoned");
        if running.contains_key(reference) {
            return Err((ErrorCode::Busy, "duplicate request id".into()));
        }
        let start = std::time::Instant::now();
        let mut child = cmd.spawn().map_err(io_error)?;
        let child_id = child.id();
        let stdout = child.stdout.take().expect("piped stdout");
        let stderr = child.stderr.take().expect("piped stderr");
        let (cancel, mut cancelled_rx) = mpsc::unbounded_channel();
        let (stdin_tx, mut stdin_rx) = mpsc::channel::<(String, Vec<u8>, bool)>(8);
        let (stop_writer, mut writer_stop) = tokio::sync::watch::channel(false);
        let stdin = child.stdin.take();
        let stdin_tx = stdin.as_ref().map(|_| stdin_tx);
        let writer_handler = self.clone();
        tokio::spawn(async move {
            if let Some(mut stdin) = stdin {
                let mut failure = None;
                loop {
                    let item = tokio::select! {
                        biased;
                        _ = writer_stop.changed() => break,
                        item = stdin_rx.recv() => item,
                    };
                    let Some((id, data, eof)) = item else { break };
                    let result = tokio::select! {
                        biased;
                        _ = writer_stop.changed() => Err((ErrorCode::NotFound, "command finished".to_owned())),
                        result = stdin.write_all(&data) => result.map_err(io_error),
                    };
                    if let Err((code, message)) = result {
                        stdin_rx.close();
                        let _ = writer_handler
                            .outbound
                            .send(writer_handler.error(&id, code, &message))
                            .await;
                        failure = Some((code, message));
                        break;
                    }
                    if eof {
                        break;
                    }
                }
                stdin_rx.close();
                let (code, message) =
                    failure.unwrap_or((ErrorCode::NotFound, "command finished".to_owned()));
                while let Some((id, _, _)) = stdin_rx.recv().await {
                    let _ = writer_handler
                        .outbound
                        .send(writer_handler.error(&id, code, &message))
                        .await;
                }
            }
        });
        running.insert(
            reference.to_owned(),
            ExecHandle {
                stdin: stdin_tx,
                cancel: Some(cancel),
            },
        );
        drop(running);
        let handler = self.clone();
        let reference = reference.to_owned();
        tokio::spawn(async move {
            let budget = Arc::new(Mutex::new(OutputBudget::default()));
            let out_handler = handler.clone();
            let out_ref = reference.clone();
            let out_budget = budget.clone();
            let mut out = tokio::spawn(async move {
                out_handler
                    .stream(
                        &out_ref,
                        StreamKind::Stdout,
                        stdout,
                        out_budget,
                        limits.max_output_bytes,
                    )
                    .await
            });
            let err_handler = handler.clone();
            let err_ref = reference.clone();
            let err_budget = budget.clone();
            let mut err = tokio::spawn(async move {
                err_handler
                    .stream(
                        &err_ref,
                        StreamKind::Stderr,
                        stderr,
                        err_budget,
                        limits.max_output_bytes,
                    )
                    .await
            });
            let mut timed_out = false;
            let mut cancelled = false;
            let deadline = tokio::time::sleep(Duration::from_secs(limits.timeout_secs));
            tokio::pin!(deadline);
            let mut status = None;
            let mut out_result = None;
            let mut err_result = None;
            while status.is_none() || out_result.is_none() || err_result.is_none() {
                tokio::select! {
                    result = child.wait(), if status.is_none() => status = Some(result),
                    result = &mut out, if out_result.is_none() => out_result = Some(result),
                    result = &mut err, if err_result.is_none() => err_result = Some(result),
                    _ = &mut deadline => { timed_out = true; break; },
                    _ = cancelled_rx.recv() => { cancelled = true; break; },
                }
            }
            // Close cancellation under the acceptance lock, accounting for a cancel
            // accepted after the last select but before this terminal transition.
            {
                let mut running = handler.running.lock().expect("running mutex poisoned");
                if let Some(handle) = running.get_mut(&reference) {
                    handle.cancel = None;
                }
                cancelled |= cancelled_rx.try_recv().is_ok();
            }
            let _ = stop_writer.send(true);
            let mut aborted = false;
            if (timed_out || cancelled)
                && (status.is_none() || out_result.is_none() || err_result.is_none())
            {
                if let Err(e) = kill_child(&mut child, child_id).await {
                    if status.is_none() {
                        status = Some(Err(e));
                    }
                } else if status.is_none() {
                    status = tokio::time::timeout(STREAM_GRACE, child.wait()).await.ok();
                }
                if tokio::time::timeout(STREAM_GRACE, async {
                    if out_result.is_none() {
                        out_result = Some((&mut out).await);
                    }
                    if err_result.is_none() {
                        err_result = Some((&mut err).await);
                    }
                })
                .await
                .is_err()
                {
                    if out_result.is_none() {
                        out.abort();
                        aborted = true;
                        let _ = (&mut out).await;
                    }
                    if err_result.is_none() {
                        err.abort();
                        aborted = true;
                        let _ = (&mut err).await;
                    }
                }
            }
            let out = out_result.map_or(Ok(()), |r| r.unwrap_or_else(|e| Err(io::Error::other(e))));
            let err = err_result.map_or(Ok(()), |r| r.unwrap_or_else(|e| Err(io::Error::other(e))));
            let truncated = aborted || budget.lock().expect("output mutex poisoned").truncated;
            let message = match status {
                None | Some(Ok(_)) if out.is_ok() && err.is_ok() => {
                    Message::ExecResult(ExecResult {
                        exit_code: status
                            .as_ref()
                            .and_then(|s| s.as_ref().ok())
                            .and_then(|s| s.code()),
                        signal: status
                            .as_ref()
                            .and_then(|s| s.as_ref().ok())
                            .and_then(exit_signal),
                        duration_ms: start.elapsed().as_millis().min(u128::from(u64::MAX)) as u64,
                        truncated,
                        timed_out,
                        cancelled,
                    })
                }
                None | Some(Ok(_)) => {
                    let e = out.err().or_else(|| err.err()).expect("read error");
                    let (code, message) = io_error(e);
                    Message::Error(ErrorPayload {
                        code,
                        message,
                        r#ref: Some(reference.clone()),
                    })
                }
                Some(Err(e)) => {
                    let (code, message) = io_error(e);
                    Message::Error(ErrorPayload {
                        code,
                        message,
                        r#ref: Some(reference.clone()),
                    })
                }
            };
            let permit = handler.outbound.reserve().await;
            if let Ok(permit) = permit {
                permit.send(handler.reply(&reference, message));
            }
            handler
                .running
                .lock()
                .expect("running mutex poisoned")
                .remove(&reference);
        });
        Ok(())
    }

    async fn stream<R: tokio::io::AsyncRead + Unpin>(
        &self,
        reference: &str,
        stream: StreamKind,
        mut reader: R,
        budget: Arc<Mutex<OutputBudget>>,
        cap: u64,
    ) -> io::Result<()> {
        let mut buffer = vec![0; CHUNK];
        let mut seq = 0;
        loop {
            let n = reader.read(&mut buffer).await?;
            if n == 0 {
                return Ok(());
            }
            let allowed = {
                let mut budget = budget.lock().expect("output mutex poisoned");
                let allowed = (cap - budget.used).min(n as u64) as usize;
                budget.used += allowed as u64;
                budget.truncated |= allowed < n;
                allowed
            };
            if allowed == 0 {
                continue;
            }
            let message = Message::ExecStream(ExecStream {
                stream,
                chunk: STANDARD.encode(&buffer[..allowed]),
                seq,
            });
            if self
                .outbound
                .send(self.reply(reference, message))
                .await
                .is_err()
            {
                return Ok(());
            }
            seq += 1;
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
            if req.seq != 0 || transfers.contains_key(key) {
                return Err(invalid());
            }
            if transfers.len() >= 8 {
                return Err((ErrorCode::Busy, "too many write transfers".into()));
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
                size: 0,
                touched: now,
            }
        };
        let bytes = STANDARD
            .decode(&req.data)
            .map_err(|e| (ErrorCode::Invalid, e.to_string()))?;
        transfer.size = transfer
            .size
            .checked_add(bytes.len() as u64)
            .filter(|size| *size <= READ_CAP)
            .ok_or_else(invalid)?;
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

async fn kill_child(child: &mut tokio::process::Child, id: Option<u32>) -> io::Result<()> {
    #[cfg(unix)]
    {
        let _ = child;
        let id = id.ok_or_else(|| io::Error::other("missing child pid"))?;
        let pid = rustix::process::Pid::from_raw(id as i32)
            .ok_or_else(|| io::Error::other("invalid child pid"))?;
        match rustix::process::kill_process_group(pid, rustix::process::Signal::KILL) {
            Ok(()) | Err(rustix::io::Errno::SRCH) => Ok(()),
            Err(e) => Err(io::Error::from(e)),
        }
    }
    #[cfg(not(unix))]
    {
        let _ = id;
        if child.id().is_some() {
            child.start_kill()?;
        }
        Ok(())
    }
}
#[cfg(unix)]
fn exit_signal(status: &std::process::ExitStatus) -> Option<String> {
    use std::os::unix::process::ExitStatusExt;
    status.signal().map(signal_name)
}

// Real-time signals and other unnamed numbers are reported as SIG<n>.
// Aliases use SIGIO rather than SIGPOLL, and SIGABRT rather than SIGIOT.
#[cfg(unix)]
fn signal_name(signal: i32) -> String {
    use rustix::process::Signal;
    let names = [
        (Signal::HUP, "SIGHUP"),
        (Signal::INT, "SIGINT"),
        (Signal::QUIT, "SIGQUIT"),
        (Signal::ILL, "SIGILL"),
        (Signal::TRAP, "SIGTRAP"),
        (Signal::ABORT, "SIGABRT"),
        (Signal::BUS, "SIGBUS"),
        (Signal::FPE, "SIGFPE"),
        (Signal::KILL, "SIGKILL"),
        (Signal::USR1, "SIGUSR1"),
        (Signal::SEGV, "SIGSEGV"),
        (Signal::USR2, "SIGUSR2"),
        (Signal::PIPE, "SIGPIPE"),
        (Signal::ALARM, "SIGALRM"),
        (Signal::TERM, "SIGTERM"),
        (Signal::CHILD, "SIGCHLD"),
        (Signal::CONT, "SIGCONT"),
        (Signal::STOP, "SIGSTOP"),
        (Signal::TSTP, "SIGTSTP"),
        (Signal::TTIN, "SIGTTIN"),
        (Signal::TTOU, "SIGTTOU"),
        (Signal::URG, "SIGURG"),
        (Signal::XCPU, "SIGXCPU"),
        (Signal::XFSZ, "SIGXFSZ"),
        (Signal::VTALARM, "SIGVTALRM"),
        (Signal::PROF, "SIGPROF"),
        (Signal::WINCH, "SIGWINCH"),
        (Signal::SYS, "SIGSYS"),
        #[cfg(not(any(target_os = "haiku", target_os = "vita")))]
        (Signal::IO, "SIGIO"),
        #[cfg(any(
            target_os = "linux",
            target_os = "android",
            target_os = "solaris",
            target_os = "illumos",
            target_os = "aix",
            target_os = "nto",
            target_os = "cygwin"
        ))]
        (Signal::POWER, "SIGPWR"),
        #[cfg(all(
            any(target_os = "linux", target_os = "android"),
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_arch = "sparc",
                target_arch = "sparc64"
            ))
        ))]
        (Signal::STKFLT, "SIGSTKFLT"),
        #[cfg(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "freebsd",
            target_os = "openbsd",
            target_os = "netbsd",
            target_os = "dragonfly",
            target_os = "solaris",
            target_os = "illumos",
            target_os = "aix",
            all(
                any(target_os = "linux", target_os = "android"),
                any(
                    target_arch = "mips",
                    target_arch = "mips64",
                    target_arch = "sparc",
                    target_arch = "sparc64"
                )
            )
        ))]
        (Signal::EMT, "SIGEMT"),
        #[cfg(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "freebsd",
            target_os = "openbsd",
            target_os = "netbsd",
            target_os = "dragonfly"
        ))]
        (Signal::INFO, "SIGINFO"),
        #[cfg(target_os = "freebsd")]
        (Signal::THR, "SIGTHR"),
        #[cfg(target_os = "freebsd")]
        (Signal::LIBRT, "SIGLIBRT"),
    ];
    names
        .iter()
        .find(|(known, _)| known.as_raw() == signal)
        .map_or_else(|| format!("SIG{signal}"), |(_, name)| (*name).into())
}

#[cfg(all(test, target_os = "linux", target_arch = "x86_64"))]
mod signal_tests {
    use super::signal_name;

    #[test]
    fn all_linux_signal_names() {
        let names = [
            "SIGHUP",
            "SIGINT",
            "SIGQUIT",
            "SIGILL",
            "SIGTRAP",
            "SIGABRT",
            "SIGBUS",
            "SIGFPE",
            "SIGKILL",
            "SIGUSR1",
            "SIGSEGV",
            "SIGUSR2",
            "SIGPIPE",
            "SIGALRM",
            "SIGTERM",
            "SIGSTKFLT",
            "SIGCHLD",
            "SIGCONT",
            "SIGSTOP",
            "SIGTSTP",
            "SIGTTIN",
            "SIGTTOU",
            "SIGURG",
            "SIGXCPU",
            "SIGXFSZ",
            "SIGVTALRM",
            "SIGPROF",
            "SIGWINCH",
            "SIGIO",
            "SIGPWR",
            "SIGSYS",
        ];
        for (index, name) in names.iter().enumerate() {
            assert_eq!(signal_name(index as i32 + 1), *name);
        }
        assert_eq!(signal_name(0), "SIG0");
        assert_eq!(signal_name(34), "SIG34");
        assert_eq!(signal_name(999), "SIG999");
    }
}
#[cfg(not(unix))]
fn exit_signal(_: &std::process::ExitStatus) -> Option<String> {
    None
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
