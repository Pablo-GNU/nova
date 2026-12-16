//! Unauthenticated local pipe: the parent is responsible for authenticating requests.
use crate::Handler;
use nova_proto::{decode_line, encode_line, ErrorCode, ErrorPayload, Message};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

/// Serve the WSL side of a trusted parent pipe, without opening pairing state or networking.
pub async fn serve() -> Result<(), String> {
    let (tx, mut rx) = mpsc::channel(64);
    let handler = std::sync::Arc::new(Handler::new("wsl", tx.clone()));
    let mut writer = tokio::spawn(async move {
        let mut stdout = tokio::io::stdout();
        while let Some(envelope) = rx.recv().await {
            let line = encode_line(&envelope).map_err(|e| e.to_string())?;
            stdout
                .write_all(line.as_bytes())
                .await
                .map_err(|e| e.to_string())?;
            stdout.flush().await.map_err(|e| e.to_string())?;
        }
        Ok::<(), String>(())
    });
    tx.send(
        handler
            .inventory_report()
            .await
            .map_err(|e| e.to_string())?,
    )
    .await
    .map_err(|e| e.to_string())?;
    // The local stdio pipe has no hello acknowledgement or negotiated minor; the
    // parent filters attention events against its core link's accepted minor.
    #[cfg(unix)]
    let _attention = crate::run::AbortOnDrop(tokio::spawn(crate::attention::watch(
        handler.clone(),
        std::sync::Arc::new(std::sync::atomic::AtomicU16::new(u16::MAX)),
    )));
    let mut input = BufReader::new(tokio::io::stdin());
    let mut line = Vec::new();
    let mut oversized = false;
    let limit = nova_link::Limits::default().max_envelope_bytes;
    loop {
        let data = tokio::select! {
            result = &mut writer => return result.map_err(|e| e.to_string())?,
            result = input.fill_buf() => result.map_err(|e| e.to_string())?,
        };
        if data.is_empty() {
            break;
        }
        let count = data
            .iter()
            .position(|b| *b == b'\n')
            .map_or(data.len(), |i| i + 1);
        let terminated = data[count - 1] == b'\n';
        if !oversized {
            if line.len() + count > limit + 2 {
                oversized = true;
                line.clear();
            } else {
                line.extend_from_slice(&data[..count]);
            }
        }
        input.consume(count);
        if !terminated {
            continue;
        }
        let body = line.strip_suffix(b"\n").unwrap_or(&line);
        let body = body.strip_suffix(b"\r").unwrap_or(body);
        if oversized || body.len() > limit {
            send_error(&handler, &tx, "envelope exceeds size limit").await?;
        } else {
            match std::str::from_utf8(&line)
                .ok()
                .and_then(|s| decode_line(s).ok())
            {
                Some(envelope) => handler.handle(envelope).await,
                None => send_error(&handler, &tx, "invalid envelope").await?,
            }
        }
        line.clear();
        oversized = false;
    }
    handler.cancel_all();
    // Give process-group cancellation time to run before shutting down the runtime.
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
    while !handler
        .running
        .lock()
        .expect("running mutex poisoned")
        .is_empty()
        && tokio::time::Instant::now() < deadline
    {
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    writer.abort();
    Ok(())
}

async fn send_error(
    handler: &Handler,
    tx: &mpsc::Sender<nova_proto::Envelope>,
    message: &str,
) -> Result<(), String> {
    let mut error = handler.reply(
        "",
        Message::Error(ErrorPayload {
            code: ErrorCode::Invalid,
            message: message.into(),
            r#ref: None,
        }),
    );
    error.r#ref = None;
    tx.send(error).await.map_err(|e| e.to_string())
}
