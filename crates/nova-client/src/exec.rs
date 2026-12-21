use crate::{io_error, signal::exit_signal, Handler, CHUNK};
use base64::{engine::general_purpose::STANDARD, Engine};
use nova_proto::{
    ErrorCode, ErrorPayload, ExecCommand, ExecResult, ExecStream, Message, StreamKind,
};
use std::{
    collections::HashMap,
    io,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::mpsc,
};

const STREAM_GRACE: Duration = Duration::from_secs(2);

pub(super) struct ExecHandle {
    pub(super) stdin: Option<mpsc::Sender<(String, Vec<u8>, bool)>>,
    pub(super) cancel: Option<mpsc::UnboundedSender<()>>,
}
pub(super) type Running = Arc<Mutex<HashMap<String, ExecHandle>>>;
#[derive(Default)]
struct OutputBudget {
    used: u64,
    truncated: bool,
}

impl Handler {
    pub(super) async fn handle_exec(
        &self,
        reference: &str,
        envelope: &nova_proto::Envelope,
    ) -> bool {
        if let Message::ExecStdin(input) = &envelope.message {
            let target = envelope.r#ref.as_deref().unwrap_or("");
            let result = {
                let mut running = self.running.lock().expect("running mutex poisoned");
                match running.get_mut(target) {
                    None => Err((ErrorCode::NotFound, "command not found".into())),
                    Some(handle) => match &handle.stdin {
                        None => Err((ErrorCode::NotFound, "stdin closed".into())),
                        Some(sender) => match STANDARD.decode(&input.chunk) {
                            Err(e) => Err((ErrorCode::Invalid, e.to_string())),
                            Ok(data) => {
                                match sender.try_send((reference.to_owned(), data, input.eof)) {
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
                                }
                            }
                        },
                    },
                }
            };
            if let Err((code, message)) = result {
                let _ = self
                    .outbound
                    .send(self.error(reference, code, &message))
                    .await;
            }
            return true;
        }
        if let Message::ExecCancel(_) = &envelope.message {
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
                    .send(self.error(reference, ErrorCode::NotFound, "command not found"))
                    .await;
            }
            return true;
        }
        if let Message::ExecRequest(req) = &envelope.message {
            if let Err((code, message)) = self.start_exec(reference, req.clone(), None) {
                let _ = self
                    .outbound
                    .send(self.error(reference, code, &message))
                    .await;
            }
            return true;
        }
        false
    }

    pub(super) fn start_exec(
        &self,
        reference: &str,
        req: nova_proto::ExecRequest,
        desktop_session: Option<String>,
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
        if let Some(session) = desktop_session {
            self.desktop_exec.lock().expect("desktop exec mutex poisoned").insert(reference.to_owned(), session);
        }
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
            let mut running = handler.running.lock().expect("running mutex poisoned");
            running.remove(&reference);
            handler.desktop_exec.lock().expect("desktop exec mutex poisoned").remove(&reference);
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
        #[cfg(windows)]
        let mut decoder = crate::oem::Decoder::new(
            tokio::task::spawn_blocking(crate::oem::system_codepage)
                .await
                .unwrap_or(437),
        );
        #[cfg(windows)]
        let mut stream_truncated = false;
        loop {
            let n = reader.read(&mut buffer).await?;
            #[cfg(windows)]
            if stream_truncated {
                if n == 0 {
                    return Ok(());
                }
                continue;
            }
            #[cfg(windows)]
            let decoded = if n == 0 {
                decoder.finish()
            } else {
                decoder.decode(&buffer[..n])
            };
            #[cfg(windows)]
            let source = decoded.as_slice();
            #[cfg(not(windows))]
            let source = &buffer[..n];
            let data = {
                let mut budget = budget.lock().expect("output mutex poisoned");
                #[cfg(windows)]
                let (data, truncated) = crate::oem::limit_output(source, cap - budget.used);
                #[cfg(not(windows))]
                let (data, truncated) = {
                    let allowed = (cap - budget.used).min(n as u64) as usize;
                    (&source[..allowed], allowed < n)
                };
                budget.used += data.len() as u64;
                budget.truncated |= truncated;
                #[cfg(windows)]
                if truncated {
                    stream_truncated = true;
                    decoder.discard_pending();
                }
                data
            };
            for chunk in data.chunks(CHUNK) {
                let message = Message::ExecStream(ExecStream {
                    stream,
                    chunk: STANDARD.encode(chunk),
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
            if n == 0 {
                return Ok(());
            }
        }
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
