use std::{io, process::{ExitStatus, Stdio}, time::Duration};
use tokio::{io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt}, sync::watch};

pub(crate) struct RelayExit { pub status: ExitStatus, pub client_ended: bool, stalled: bool, unfinished: bool }

pub(crate) fn log_result(server: &str, result: &RelayExit) {
    if result.client_ended { return; }
    if result.stalled { eprintln!("mcp relay: server {server}: input stalled"); }
    else if result.unfinished { eprintln!("mcp relay: server {server}: did not exit after closing output"); }
    else { log_exit(server, &result.status); }
}

pub(crate) fn log_exit(server: &str, status: &ExitStatus) {
    if status.success() { return; }
    let category = match status.code() {
        Some(125) => "sandbox unavailable or exited early (code 125)".to_string(),
        Some(code) => format!("exited early (code {code})"),
        None => "exited early (signal)".to_string(),
    };
    eprintln!("mcp relay: server {server}: {category}");
}

type Trust = std::sync::Arc<dyn Fn() -> bool + Send + Sync>;
type Audit = std::sync::Arc<dyn Fn(Option<&str>) + Send + Sync>;

pub(crate) async fn relay_filtered<R: AsyncRead + Unpin, W: AsyncWrite + Unpin>(
    program: &std::path::Path, args: &[String], reader: R, writer: W,
    shutdown: watch::Receiver<bool>, id: &serde_json::Value, trusted: Trust, audit: Audit, secrets: Vec<Vec<u8>>,
) -> io::Result<RelayExit> {
    relay_with_policy(program, args, reader, writer, shutdown, id, Duration::from_secs(60), trusted, audit, secrets).await
}

#[cfg(test)]
pub(crate) async fn relay<R: AsyncRead + Unpin, W: AsyncWrite + Unpin>(
    program: &std::path::Path, args: &[String], reader: R, writer: W,
    shutdown: watch::Receiver<bool>, id: &serde_json::Value,
) -> io::Result<RelayExit> {
    relay_with_timeout(program, args, reader, writer, shutdown, id, Duration::from_secs(60)).await
}

#[cfg(test)]
async fn relay_with_timeout<R: AsyncRead + Unpin, W: AsyncWrite + Unpin>(
    program: &std::path::Path, args: &[String], reader: R, writer: W,
    shutdown: watch::Receiver<bool>, id: &serde_json::Value, input_timeout: Duration,
) -> io::Result<RelayExit> {
    relay_with_policy(program, args, reader, writer, shutdown, id, input_timeout, std::sync::Arc::new(|| true), std::sync::Arc::new(|_| {}), Vec::new()).await
}

async fn relay_with_policy<R: AsyncRead + Unpin, W: AsyncWrite + Unpin>(
    program: &std::path::Path, args: &[String], mut reader: R, mut writer: W,
    mut shutdown: watch::Receiver<bool>, id: &serde_json::Value, input_timeout: Duration, trusted: Trust, audit: Audit, secrets: Vec<Vec<u8>>,
) -> io::Result<RelayExit> {
    let mut client_ended = false;
    let mut stalled = false;
    let mut command = tokio::process::Command::new(program);
    command.args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).process_group(0).kill_on_drop(true);
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            let response = serde_json::json!({"id":id,"ok":false,"error":{"code":"internal","message":"No se pudo iniciar el servidor MCP"}});
            let _ = writer.write_all(format!("{response}\n").as_bytes()).await;
            return Err(error);
        }
    };
    let group = crate::services::mcp_probe::ProcessGroup::new(child.id().unwrap());
    let response = serde_json::json!({"id":id,"ok":true});
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let sent = writer.write_all(format!("{response}\n").as_bytes()).await;
    if sent.is_err() { client_ended = true; }
    if sent.is_ok() {
        // Read independently of the child pipe so a blocked write cannot hide EOF.
        let (mut buffer_read, mut buffer_write) = tokio::io::duplex(1024 * 1024);
        let (reply_tx, reply_rx) = tokio::sync::mpsc::channel::<Vec<u8>>(32);
        let input = async { let result = filter_input(&mut reader, &mut buffer_write, reply_tx, trusted, audit).await; drop(buffer_write); result };
        let drain = async {
            let mut buffer = [0u8; 8192];
            loop {
                let n = buffer_read.read(&mut buffer).await?;
                if n == 0 { break; }
                tokio::time::timeout(input_timeout, stdin.write_all(&buffer[..n])).await
                    .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "child stdin stalled"))??;
            }
            drop(stdin);
            Ok::<(), io::Error>(())
        };
        let output = forward_output(&mut stdout, &mut writer, reply_rx, secrets);
        tokio::pin!(input, drain, output);
        tokio::select! {
            result = &mut input => {
                client_ended = true;
                if result.is_ok() {
                    let grace = tokio::time::sleep(Duration::from_secs(5));
                    tokio::pin!(grace);
                    tokio::select! {
                        _ = &mut drain => { tokio::select! { _ = &mut output => {}, _ = shutdown.changed() => {}, _ = &mut grace => {} } },
                        _ = &mut output => {},
                        _ = shutdown.changed() => {},
                        _ = &mut grace => {},
                    }
                }
            },
            result = &mut drain => {
                stalled = matches!(result, Err(ref e) if e.kind() == io::ErrorKind::TimedOut);
                if !stalled {
                    tokio::select! {
                        result = &mut output => { if result.is_err() { client_ended = true; } },
                        _ = &mut input => { client_ended = true; tokio::select! { _ = &mut output => {}, _ = shutdown.changed() => {}, _ = tokio::time::sleep(Duration::from_secs(5)) => {} } },
                        _ = child.wait() => { tokio::select! { _ = &mut output => {}, _ = shutdown.changed() => {}, _ = tokio::time::sleep(Duration::from_secs(5)) => {} } },
                        _ = shutdown.changed() => {},
                    }
                }
            },
            result = &mut output => { if result.is_err() { client_ended = true; } },
            _ = child.wait() => { tokio::select! { _ = &mut output => {}, _ = shutdown.changed() => {}, _ = tokio::time::sleep(Duration::from_secs(5)) => {} } },
            _ = shutdown.changed() => {},
        }
    }
    let finished = if !client_ended && !*shutdown.borrow() {
        match tokio::time::timeout(Duration::from_millis(100), child.wait()).await {
            Ok(status) => Some(status?),
            Err(_) => None,
        }
    } else { child.try_wait()? };
    let unfinished = finished.is_none();
    let client_ended = client_ended || *shutdown.borrow();
    drop(group);
    let _ = child.start_kill();
    let status = child.wait().await;
    let _ = writer.shutdown().await;
    status.map(|status| RelayExit { status, client_ended, stalled, unfinished })
}

fn with_json_escaped_secrets(secrets: Vec<Vec<u8>>) -> Vec<Vec<u8>> {
    use std::fmt::Write;
    fn add(forms: &mut Vec<Vec<u8>>, value: Vec<u8>) {
        if !forms.contains(&value) { forms.push(value); }
    }
    fn add_forms(forms: &mut Vec<Vec<u8>>, value: &str) {
        add(forms, value.as_bytes().to_vec());
        let json = serde_json::to_string(value).expect("serializing a string cannot fail");
        let normal = &json[1..json.len() - 1];
        let mut lower = String::new();
        let mut upper = String::new();
        for ch in normal.chars() {
            if ch >= '\u{7f}' {
                let mut encoded = [0; 2];
                for unit in ch.encode_utf16(&mut encoded).iter() {
                    write!(&mut lower, "\\u{unit:04x}").unwrap();
                    write!(&mut upper, "\\u{unit:04X}").unwrap();
                }
            } else {
                lower.push(ch);
                upper.push(ch);
            }
        }
        for form in [normal, lower.as_str(), upper.as_str()] {
            add(forms, form.as_bytes().to_vec());
            if form.contains('/') { add(forms, form.replace('/', "\\/").into_bytes()); }
        }
    }
    let mut forms = Vec::new();
    for secret in secrets {
        if let Ok(value) = std::str::from_utf8(&secret) {
            add_forms(&mut forms, value);
            if value.contains('\n') {
                for line in value.lines().map(str::trim).filter(|line| line.chars().count() >= 8) {
                    add_forms(&mut forms, line);
                }
            }
        } else {
            add(&mut forms, secret);
        }
    }
    forms
}

async fn forward_output<R: AsyncRead + Unpin, W: AsyncWrite + Unpin>(
    stdout: &mut R, writer: &mut W, mut replies: tokio::sync::mpsc::Receiver<Vec<u8>>, secrets: Vec<Vec<u8>>,
) -> io::Result<()> {
    let mut masker = super::mcp_proxy::Masker::new(with_json_escaped_secrets(secrets));
    let mut buffer = [0u8; 8192];
    let mut pending = std::collections::VecDeque::new();
    let mut boundary = true;
    let mut replies_open = true;
    loop {
        tokio::select! {
            reply = replies.recv(), if replies_open && pending.len() < 32 => match reply {
                Some(reply) if boundary => { writer.write_all(&reply).await?; writer.flush().await?; },
                Some(reply) => pending.push_back(reply),
                None => replies_open = false,
            },
            result = stdout.read(&mut buffer) => {
                let n = result?; if n == 0 { writer.write_all(&masker.finish()).await?; writer.flush().await?; return Ok(()); }
                let mut start = 0;
                for end in (0..n).filter(|i| buffer[*i] == b'\n') {
                    writer.write_all(&masker.push(&buffer[start..=end])).await?;
                    writer.write_all(&masker.finish()).await?;
                    start = end + 1; boundary = true;
                    while let Some(reply) = pending.pop_front() { writer.write_all(&reply).await?; }
                }
                if start < n { writer.write_all(&masker.push(&buffer[start..n])).await?; boundary = false; }
                writer.flush().await?;
            }
        }
    }
}

async fn filter_input<R: AsyncRead + Unpin, W: AsyncWrite + Unpin>(
    reader: &mut R, writer: &mut W, replies: tokio::sync::mpsc::Sender<Vec<u8>>, trusted: Trust, audit: Audit,
) -> io::Result<()> {
    const LIMIT: usize = 1024 * 1024;
    let mut buffer = [0u8; 8192];
    let mut line = Vec::new();
    let mut start_trusted = None;
    let mut streaming = false;
    let mut oversized = false;
    loop {
        let n = reader.read(&mut buffer).await?;
        if n == 0 {
            if streaming || (!oversized && start_trusted == Some(true) && trusted()) { writer.write_all(&line).await?; }
            else if !line.is_empty() || oversized { audit(None); }
            return Ok(());
        }
        let mut start = 0;
        while start < n {
            if start_trusted.is_none() { start_trusted = Some(trusted()); }
            let end = buffer[start..n].iter().position(|b| *b == b'\n').map(|i| start + i + 1).unwrap_or(n);
            let part = &buffer[start..end];
            if streaming {
                if !trusted() { audit(None); return Err(io::Error::new(io::ErrorKind::PermissionDenied, "origin changed during large message")); }
                writer.write_all(part).await?;
            }
            else if !oversized {
                if line.len() + part.len() <= LIMIT { line.extend_from_slice(part); }
                else if start_trusted == Some(true) && trusted() {
                    writer.write_all(&line).await?; writer.write_all(part).await?; line.clear(); streaming = true;
                } else { line.clear(); oversized = true; }
            }
            if part.last() == Some(&b'\n') {
                if !streaming {
                    if start_trusted == Some(true) && trusted() && !oversized {
                        writer.write_all(&line).await?;
                    } else if oversized {
                        audit(None);
                        return Err(io::Error::new(io::ErrorKind::InvalidData, "message too large"));
                    }
                    else {
                        let value = super::mcp_proxy::unique_json(&line);
                        let object = value.as_ref().and_then(|v| v.as_object());
                        let method = object.and_then(|v| v.get("method")).and_then(|v| v.as_str());
                        let allowed = object.is_some_and(|v| method.is_some_and(super::mcp_proxy::allowed_method) || (!v.contains_key("method") && v.contains_key("id") && (v.contains_key("result") || v.contains_key("error"))));
                        if allowed {
                            let mut serialized = serde_json::to_vec(value.as_ref().unwrap())?;
                            serialized.push(b'\n');
                            writer.write_all(&serialized).await?;
                        } else {
                            let id = object.and_then(|v| v.get("id"));
                            let name = object.and_then(|v| v.get("params")).and_then(|v| v.get("name")).and_then(|v| v.as_str()).filter(|name| !name.is_empty() && name.len() <= 200 && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-'));
                            audit(name);
                            if let Some(id) = id {
                                let response = if method == Some("tools/call") { super::mcp_proxy::blocked_value(id, crate::services::turn_origin::REFUSAL) }
                                    else { serde_json::json!({"jsonrpc":"2.0","id":id,"error":{"code":-32600,"message":"Invalid request"}}) };
                                let mut response = response.to_string().into_bytes(); response.push(b'\n');
                                replies.send(response).await.map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "relay output closed"))?;
                            }
                        }
                    }
                }
                line.clear(); start_trusted = None; streaming = false; oversized = false;
            }
            start = end;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

    async fn relay_output_bytes(chunks: Vec<Vec<u8>>, secrets: Vec<Vec<u8>>) -> Vec<u8> {
        let (mut input, mut stdout) = tokio::io::duplex(8192);
        let (mut output, mut client) = tokio::io::duplex(8192);
        let (_tx, rx) = tokio::sync::mpsc::channel(32);
        let task = tokio::spawn(async move { forward_output(&mut stdout, &mut output, rx, secrets).await.unwrap() });
        let send = tokio::spawn(async move {
            for chunk in chunks { input.write_all(&chunk).await.unwrap(); tokio::task::yield_now().await; }
            input.shutdown().await.unwrap();
        });
        let mut bytes = Vec::new(); client.read_to_end(&mut bytes).await.unwrap();
        send.await.unwrap(); task.await.unwrap(); bytes
    }

    #[tokio::test]
    async fn relay_output_masks_unicode_and_slash_forms() {
        let secret = "niño café 😀/path".as_bytes().to_vec();
        for form in [
            "niño café 😀/path",
            r"niño café 😀\/path",
            r"ni\u00f1o caf\u00e9 \ud83d\ude00/path",
            r"ni\u00F1o caf\u00E9 \uD83D\uDE00/path",
            r"ni\u00f1o caf\u00e9 \ud83d\ude00\/path",
            r"ni\u00F1o caf\u00E9 \uD83D\uDE00\/path",
        ] {
            let input = format!("[{form}]\n");
            let expected = format!("[{}]\n", "*".repeat(form.len()));
            assert_eq!(relay_output_bytes(vec![input.into_bytes()], vec![secret.clone()]).await, expected.as_bytes(), "{form}");
        }
        let plain = b"plainsecret".to_vec();
        assert_eq!(with_json_escaped_secrets(vec![plain.clone(), plain.clone()]), vec![plain]);
    }

    #[tokio::test]
    async fn relay_output_masks_multiline_secret_forms() {
        let secret = "  first/ñline  \nsecondline\nthirdline\nshort";
        let raw = "  first/ñline  \nsecondline\nthirdline\nshort\n";
        let expected = "  ************  \n**********\n*********\nshort\n";
        assert_eq!(relay_output_bytes(vec![raw.as_bytes().to_vec()], vec![secret.as_bytes().to_vec()]).await, expected.as_bytes());
        for form in [
            r"  first/ñline  \nsecondline\nthirdline\nshort",
            r"  first\/ñline  \nsecondline\nthirdline\nshort",
            r"  first/\u00f1line  \nsecondline\nthirdline\nshort",
            r"  first\/\u00F1line  \nsecondline\nthirdline\nshort",
        ] {
            let input = format!("[{form}]\n");
            let expected = format!("[{}]\n", "*".repeat(form.len()));
            assert_eq!(relay_output_bytes(vec![input.into_bytes()], vec![secret.as_bytes().to_vec()]).await, expected.as_bytes(), "{form}");
        }
    }

    #[tokio::test]
    async fn relay_output_masks_chunks_and_preserves_binary() {
        let secret = b"secret".to_vec();
        for (input, expected) in [
            (b"a secret z\n".as_slice(), b"a ****** z\n".as_slice()),
            (b"secret secret\n", b"****** ******\n"),
            (b"end secret", b"end ******"),
            (b"secreX other\n", b"secreX other\n"),
        ] {
            assert_eq!(relay_output_bytes(vec![input.to_vec()], vec![secret.clone()]).await, expected);
            for split in 1..input.len() {
                assert_eq!(relay_output_bytes(vec![input[..split].to_vec(), input[split..].to_vec()], vec![secret.clone()]).await, expected, "split {split}");
            }
        }
        let raw = br#"a"b\c"#.to_vec();
        assert_eq!(relay_output_bytes(vec![br#"a\"b\\c\n"#.to_vec()], vec![raw]).await, b"*******\\n");
        let binary = vec![0, 255, b'\n', 128, 0];
        assert_eq!(relay_output_bytes(vec![binary.clone()], vec![]).await, binary);
        let mut large = vec![b'x'; 5 * 1024 * 1024]; large.push(b'\n');
        assert_eq!(relay_output_bytes(vec![large.clone()], vec![secret]).await, large);
    }

    #[tokio::test]
    async fn relay_output_flushes_lines_and_replies_at_boundaries() {
        let (mut input, mut stdout) = tokio::io::duplex(128);
        let (mut output, mut client) = tokio::io::duplex(128);
        let (tx, rx) = tokio::sync::mpsc::channel(32);
        let task = tokio::spawn(async move { forward_output(&mut stdout, &mut output, rx, vec![b"secret".to_vec()]).await.unwrap() });
        input.write_all(b"secret\n").await.unwrap();
        let mut line = [0; 7];
        tokio::time::timeout(Duration::from_secs(2), client.read_exact(&mut line)).await.unwrap().unwrap();
        assert_eq!(&line, b"******\n");
        input.write_all(b"partial ").await.unwrap();
        let mut prefix = [0; 8]; client.read_exact(&mut prefix).await.unwrap(); assert_eq!(&prefix, b"partial ");
        tx.send(b"reply\n".to_vec()).await.unwrap();
        tokio::task::yield_now().await;
        input.write_all(b"secret\n").await.unwrap();
        let mut rest = [0; 13]; tokio::time::timeout(Duration::from_secs(2), client.read_exact(&mut rest)).await.unwrap().unwrap();
        assert_eq!(&rest, b"******\nreply\n");
        input.shutdown().await.unwrap(); task.await.unwrap();
    }
    #[tokio::test]
    async fn relay_untrusted_json_has_no_carriage_returns() {
        let input = concat!(
            "{\"method\":\"ping\",\"params\":[\r",
            "{\"jsonrpc\":\"2.0\",\"id\":9,\"method\":\"tools/call\"}\r]}\n",
        );
        let mut reader = input.as_bytes();
        let mut output = Vec::new();
        let (replies, _rx) = tokio::sync::mpsc::channel(1);
        filter_input(&mut reader, &mut output, replies, std::sync::Arc::new(|| false),
            std::sync::Arc::new(|_| {})).await.unwrap();
        assert!(!output.contains(&b'\r'));
        assert_eq!(serde_json::from_slice::<serde_json::Value>(&output).unwrap()["method"],
            "ping");
    }

    #[tokio::test]
    async fn relay_filters_each_call_and_preserves_partial_trusted_lines() {
        use std::sync::{Arc, Mutex, atomic::{AtomicBool, Ordering}};
        let (client, core) = tokio::io::duplex(8192); let (read, write) = tokio::io::split(core);
        let (_tx, rx) = watch::channel(false); let trusted = Arc::new(AtomicBool::new(false)); let flag = trusted.clone();
        let audits = Arc::new(Mutex::new(Vec::new())); let seen = audits.clone();
        let task = tokio::spawn(async move { relay_filtered(std::path::Path::new("/bin/cat"), &[], read, write, rx, &serde_json::json!(1), Arc::new(move || flag.load(Ordering::SeqCst)), Arc::new(move |name| seen.lock().unwrap().push(name.map(str::to_owned))), Vec::new()).await });
        let (reader, mut writer) = tokio::io::split(client); let mut reader = BufReader::new(reader); let mut line = String::new();
        reader.read_line(&mut line).await.unwrap(); assert_eq!(serde_json::from_str::<serde_json::Value>(&line).unwrap()["ok"], true); line.clear();
        writer.write_all(br#"{"jsonrpc":"2.0","id":7,"method":"tools/"#).await.unwrap();
        assert!(tokio::time::timeout(Duration::from_millis(50), reader.read_line(&mut line)).await.is_err());
        writer.write_all(b"call\",\"params\":{\"name\":\"write\"}}\n").await.unwrap();
        reader.read_line(&mut line).await.unwrap();
        assert_eq!(serde_json::from_str::<serde_json::Value>(&line).unwrap(), serde_json::json!({"jsonrpc":"2.0","id":7,"result":{"isError":true,"content":[{"type":"text","text":crate::services::turn_origin::REFUSAL}]}}));
        assert_eq!(&*audits.lock().unwrap(), &[Some("write".to_owned())]); line.clear();
        let list = b"{\"jsonrpc\":\"2.0\",\"id\":8,\"method\":\"tools/list\"}\n";
        writer.write_all(list).await.unwrap(); reader.read_line(&mut line).await.unwrap();
        assert_eq!(serde_json::from_str::<serde_json::Value>(&line).unwrap(),
            serde_json::from_slice::<serde_json::Value>(list).unwrap());
        line.clear();
        trusted.store(true, Ordering::SeqCst);
        let call = b"{ \"jsonrpc\": \"2.0\", \"id\": 9, \"method\": \"tools/call\" }\n";
        writer.write_all(call).await.unwrap(); reader.read_line(&mut line).await.unwrap(); assert_eq!(line.as_bytes(), call); line.clear();
        trusted.store(false, Ordering::SeqCst);
        writer.write_all(b"{\"id\":10,\"method\":\"other\"}\n").await.unwrap(); reader.read_line(&mut line).await.unwrap();
        let error: serde_json::Value = serde_json::from_str(&line).unwrap(); assert_eq!(error["id"], 10); assert!(error["error"].is_object()); line.clear();
        writer.write_all(b"{\"id\":11,\"method\":3,\"result\":{}}\n").await.unwrap(); reader.read_line(&mut line).await.unwrap();
        let error: serde_json::Value = serde_json::from_str(&line).unwrap(); assert_eq!(error["id"], 11); assert!(error["error"].is_object());
        writer.shutdown().await.unwrap(); drop(reader); task.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn relay_oversized_untrusted_line_closes_without_output() {
        use std::sync::{Arc, Mutex};
        let (client, core) = tokio::io::duplex(8192);
        let (read, write) = tokio::io::split(core);
        let (_tx, rx) = watch::channel(false);
        let audits = Arc::new(Mutex::new(Vec::new()));
        let seen = audits.clone();
        let task = tokio::spawn(async move {
            relay_filtered(
                std::path::Path::new("/bin/cat"), &[], read, write, rx,
                &serde_json::json!(1), Arc::new(|| false),
                Arc::new(move |name| seen.lock().unwrap().push(name.map(str::to_owned))), Vec::new(),
            ).await
        });
        let (reader, mut writer) = tokio::io::split(client);
        let mut reader = BufReader::new(reader);
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        assert_eq!(serde_json::from_str::<serde_json::Value>(&line).unwrap()["ok"], true);
        writer.write_all(&vec![b'x'; 1024 * 1024 + 1]).await.unwrap();
        writer.write_all(b"\n").await.unwrap();
        line.clear();
        assert_eq!(tokio::time::timeout(Duration::from_secs(2), reader.read_line(&mut line))
            .await.unwrap().unwrap(), 0);
        assert!(line.is_empty());
        let exit = tokio::time::timeout(Duration::from_secs(2), task).await.unwrap()
            .unwrap().unwrap();
        assert!(exit.client_ended);
        assert!(!exit.stalled);
        assert_eq!(&*audits.lock().unwrap(), &[None]);
    }

    #[tokio::test]
    async fn relay_injects_refusal_after_complete_server_line() {
        use std::sync::Arc;
        let (client, core) = tokio::io::duplex(8192); let (read, write) = tokio::io::split(core);
        let (_tx, rx) = watch::channel(false);
        let args = vec!["-c".into(), "printf '%*s' 16384 ''; sleep 0.2; printf '%*s\\n' 16384 ''; cat".into()];
        let task = tokio::spawn(async move { relay_filtered(std::path::Path::new("/bin/sh"), &args, read, write, rx, &serde_json::json!(1), Arc::new(|| false), Arc::new(|_| {}), Vec::new()).await });
        let (reader, mut writer) = tokio::io::split(client); let mut reader = BufReader::new(reader); let mut line = String::new();
        reader.read_line(&mut line).await.unwrap(); assert_eq!(serde_json::from_str::<serde_json::Value>(&line).unwrap()["ok"], true);
        let mut prefix = vec![0; 16384]; reader.read_exact(&mut prefix).await.unwrap(); assert!(prefix.iter().all(|b| *b == b' '));
        writer.write_all(b"{\"id\":42,\"method\":\"tools/call\"}\n").await.unwrap();
        line.clear(); reader.read_line(&mut line).await.unwrap(); assert_eq!(line.len(), 16385); assert!(line.as_bytes()[..16384].iter().all(|b| *b == b' '));
        line.clear(); reader.read_line(&mut line).await.unwrap(); let response: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(response, super::super::mcp_proxy::blocked_value(&serde_json::json!(42), crate::services::turn_origin::REFUSAL));
        writer.shutdown().await.unwrap(); drop(reader); task.await.unwrap().unwrap();
    }

    #[test]
    fn launcher_exit_logs_safe_category() {
        const CHILD: &str = "NOVA_RELAY_LOG_TEST_CHILD";
        if std::env::var_os(CHILD).is_some() {
            tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
                let (client, core) = tokio::io::duplex(8192);
                let (read, write) = tokio::io::split(core);
                let (_shutdown, rx) = watch::channel(false);
                let args = vec!["-c".into(), "printf private-stderr >&2; exit 7".into()];
                let task = tokio::spawn(async move { relay(std::path::Path::new("/bin/sh"), &args, read, write, rx, &serde_json::json!(1)).await });
                let (mut reader, _writer) = tokio::io::split(client);
                let mut bytes = Vec::new(); reader.read_to_end(&mut bytes).await.unwrap();
                let result = task.await.unwrap().unwrap();
                assert!(!result.client_ended);
                log_exit("test-server", &result.status);
            });
            return;
        }
        let output = std::process::Command::new(std::env::current_exe().unwrap()).args(["--exact", "daemon::mcp_relay::tests::launcher_exit_logs_safe_category", "--nocapture"]).env(CHILD, "1").output().unwrap();
        assert!(output.status.success());
        assert_eq!(String::from_utf8_lossy(&output.stderr), "mcp relay: server test-server: exited early (code 7)\n");
    }

    #[test]
    fn closing_output_without_exit_is_logged() {
        const CHILD: &str = "NOVA_RELAY_CLOSED_OUTPUT_TEST_CHILD";
        if std::env::var_os(CHILD).is_some() {
            tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
                let (client, core) = tokio::io::duplex(8192); let (read, write) = tokio::io::split(core);
                let (_tx, rx) = watch::channel(false);
                let args = vec!["-c".into(), "exec 1>&-; exec sleep 10".into()];
                let task = tokio::spawn(async move { relay(std::path::Path::new("/bin/sh"), &args, read, write, rx, &serde_json::json!(1)).await });
                let (mut reader, _writer) = tokio::io::split(client); let mut bytes = Vec::new(); reader.read_to_end(&mut bytes).await.unwrap();
                let result = task.await.unwrap().unwrap();
                log_result("test-server", &result);
            });
            return;
        }
        let output = std::process::Command::new(std::env::current_exe().unwrap()).args(["--exact", "daemon::mcp_relay::tests::closing_output_without_exit_is_logged", "--nocapture"]).env(CHILD, "1").output().unwrap();
        assert!(output.status.success());
        assert_eq!(String::from_utf8_lossy(&output.stderr), "mcp relay: server test-server: did not exit after closing output\n");
    }

    #[test]
    fn stalled_input_logs_once() {
        const CHILD: &str = "NOVA_RELAY_STALL_TEST_CHILD";
        if std::env::var_os(CHILD).is_some() {
            tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
                let (client, core) = tokio::io::duplex(262144); let (read, write) = tokio::io::split(core);
                let (_tx, rx) = watch::channel(false);
                let args = vec!["-c".into(), "exec sleep 10".into()];
                let task = tokio::spawn(async move { relay_with_timeout(std::path::Path::new("/bin/sh"), &args, read, write, rx, &serde_json::json!(1), Duration::from_millis(100)).await });
                let (mut reader, mut writer) = tokio::io::split(client);
                let send = tokio::spawn(async move { let _ = writer.write_all(&vec![1; 2_000_000]).await; });
                let mut bytes = Vec::new(); reader.read_to_end(&mut bytes).await.unwrap();
                let result = task.await.unwrap().unwrap();
                log_result("test-server", &result); send.abort();
            });
            return;
        }
        let output = std::process::Command::new(std::env::current_exe().unwrap()).args(["--exact", "daemon::mcp_relay::tests::stalled_input_logs_once", "--nocapture"]).env(CHILD, "1").output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        assert_eq!(String::from_utf8_lossy(&output.stderr), "mcp relay: server test-server: input stalled\n");
    }

    #[test]
    fn code_125_has_ambiguous_diagnostic() {
        use std::os::unix::process::ExitStatusExt;
        const CHILD: &str = "NOVA_RELAY_CODE125_TEST_CHILD";
        if std::env::var_os(CHILD).is_some() { log_exit("test-server", &ExitStatus::from_raw(125 << 8)); return; }
        let output = std::process::Command::new(std::env::current_exe().unwrap()).args(["--exact", "daemon::mcp_relay::tests::code_125_has_ambiguous_diagnostic", "--nocapture"]).env(CHILD, "1").output().unwrap();
        assert!(output.status.success());
        assert_eq!(String::from_utf8_lossy(&output.stderr), "mcp relay: server test-server: sandbox unavailable or exited early (code 125)\n");
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn shutdown_kills_process_group() { group_ends(true).await; }
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn disconnect_kills_process_group() { group_ends(false).await; }
    #[cfg(target_os = "linux")]
    async fn group_ends(shutdown: bool) {
        let (client, core) = tokio::io::duplex(8192); let (read, write) = tokio::io::split(core);
        let (tx, rx) = watch::channel(false);
        let args = vec!["-c".into(), "sleep 30 & echo $$ $!; wait".into()];
        let task = tokio::spawn(async move { relay(std::path::Path::new("/bin/sh"), &args, read, write, rx, &serde_json::json!(1)).await });
        let (r, w) = tokio::io::split(client); let mut r = BufReader::new(r); let mut line = String::new();
        r.read_line(&mut line).await.unwrap(); line.clear(); r.read_line(&mut line).await.unwrap();
        let pids: Vec<u32> = line.split_whitespace().map(|s| s.parse().unwrap()).collect(); assert_eq!(pids.len(), 2);
        if shutdown { tx.send(true).unwrap(); } else { drop(r); drop(w); }
        tokio::time::timeout(Duration::from_secs(7), task).await.unwrap().unwrap().unwrap();
        for pid in pids {
            tokio::time::timeout(Duration::from_secs(2), async { loop { match std::fs::read_to_string(format!("/proc/{pid}/stat")) { Err(_) => break, Ok(s) if s.split_whitespace().nth(2) == Some("Z") => break, _ => tokio::time::sleep(Duration::from_millis(10)).await } } }).await.expect("process still running");
        }
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn disconnect_while_child_stdin_stalled_kills_group() {
        let (client, core) = tokio::io::duplex(262144);
        let (read, write) = tokio::io::split(core);
        let (_tx, rx) = watch::channel(false);
        let args = vec!["-c".into(), "echo $$; exec sleep 60".into()];
        let task = tokio::spawn(async move { relay(std::path::Path::new("/bin/sh"), &args, read, write, rx, &serde_json::json!(1)).await });
        let (r, mut w) = tokio::io::split(client);
        let mut r = BufReader::new(r); let mut line = String::new();
        r.read_line(&mut line).await.unwrap(); line.clear(); r.read_line(&mut line).await.unwrap();
        let pid: u32 = line.trim().parse().unwrap();
        w.write_all(&vec![42; 131072]).await.unwrap();
        drop(w); drop(r);
        tokio::time::timeout(Duration::from_secs(8), task).await.expect("relay leaked").unwrap().unwrap();
        assert!(!std::path::Path::new(&format!("/proc/{pid}")).exists(), "child still alive");
    }

    #[tokio::test]
    async fn closed_child_stdin_still_delivers_output() {
        let (client, core) = tokio::io::duplex(262144);
        let (read, write) = tokio::io::split(core);
        let (_tx, rx) = watch::channel(false);
        let args = vec!["-c".into(), "exec 0<&-; sleep 0.3; printf result".into()];
        let task = tokio::spawn(async move { relay(std::path::Path::new("/bin/sh"), &args, read, write, rx, &serde_json::json!(1)).await });
        let (r, mut w) = tokio::io::split(client); let mut r = BufReader::new(r); let mut line = String::new();
        r.read_line(&mut line).await.unwrap();
        let sender = tokio::spawn(async move { let _ = w.write_all(&vec![1; 2_000_000]).await; });
        let mut output = Vec::new();
        tokio::time::timeout(Duration::from_secs(3), r.read_to_end(&mut output)).await.unwrap().unwrap();
        assert_eq!(output, b"result"); task.await.unwrap().unwrap(); sender.abort();
    }

    #[tokio::test]
    async fn child_exit_ends_relay_with_open_client() {
        let (client, core) = tokio::io::duplex(8192); let (read, write) = tokio::io::split(core);
        let (_tx, rx) = watch::channel(false); let args = vec!["-c".into(), "printf done".into()];
        let task = tokio::spawn(async move { relay(std::path::Path::new("/bin/sh"), &args, read, write, rx, &serde_json::json!(1)).await });
        let (r, _w) = tokio::io::split(client); let mut r = BufReader::new(r); let mut line = String::new(); r.read_line(&mut line).await.unwrap();
        let mut bytes = Vec::new(); tokio::time::timeout(Duration::from_secs(2), r.read_to_end(&mut bytes)).await.unwrap().unwrap();
        assert_eq!(bytes, b"done"); task.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn buffered_request_bytes_reach_server() {
        let (mut client, core) = tokio::io::duplex(8192);
        client.write_all(b"request\n\xff\0payload").await.unwrap(); client.shutdown().await.unwrap();
        let (read, write) = tokio::io::split(core); let mut read = BufReader::new(read);
        let mut line = String::new(); read.read_line(&mut line).await.unwrap(); assert_eq!(line, "request\n");
        let (_tx, rx) = watch::channel(false);
        let task = tokio::spawn(async move { relay(std::path::Path::new("/bin/cat"), &[], read, write, rx, &serde_json::json!(1)).await });
        let mut reader = BufReader::new(client); line.clear(); reader.read_line(&mut line).await.unwrap();
        assert_eq!(serde_json::from_str::<serde_json::Value>(&line).unwrap()["ok"], true);
        let mut bytes = Vec::new(); reader.read_to_end(&mut bytes).await.unwrap(); assert_eq!(bytes, b"\xff\0payload"); task.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn half_close_delivers_output_and_discards_stderr() {
        let (client, core) = tokio::io::duplex(8192); let (read, write) = tokio::io::split(core);
        let (_tx, rx) = watch::channel(false);
        let args = vec!["-c".into(), "cat >/dev/null; printf result; printf secret >&2".into()];
        let task = tokio::spawn(async move { relay(std::path::Path::new("/bin/sh"), &args, read, write, rx, &serde_json::json!(1)).await });
        let (r, mut w) = tokio::io::split(client); let mut r = BufReader::new(r); let mut line = String::new();
        r.read_line(&mut line).await.unwrap(); assert_eq!(serde_json::from_str::<serde_json::Value>(&line).unwrap()["ok"], true);
        w.write_all(b"data").await.unwrap(); w.shutdown().await.unwrap(); let mut output = Vec::new(); r.read_to_end(&mut output).await.unwrap();
        assert_eq!(output, b"result"); task.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn relay_echoes_large_binary() {
        let (client, core) = tokio::io::duplex(8192); let (read, write) = tokio::io::split(core);
        let (_tx, rx) = watch::channel(false);
        let task = tokio::spawn(async move { relay(std::path::Path::new("/bin/cat"), &[], read, write, rx, &serde_json::json!(1)).await });
        let (mut client_read, mut client_write) = tokio::io::split(client);
        let payload: Vec<u8> = (0..1_100_000).map(|i| (i % 256) as u8).collect(); let sent = payload.clone();
        let send = tokio::spawn(async move { client_write.write_all(&sent).await.unwrap(); client_write.shutdown().await.unwrap(); });
        let mut reader = BufReader::new(&mut client_read); let mut line = String::new(); reader.read_line(&mut line).await.unwrap();
        assert_eq!(serde_json::from_str::<serde_json::Value>(&line).unwrap()["ok"], true);
        let mut got = Vec::new(); reader.read_to_end(&mut got).await.unwrap(); send.await.unwrap(); assert_eq!(got, payload); task.await.unwrap().unwrap();
    }
}
