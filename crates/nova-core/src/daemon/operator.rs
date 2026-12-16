//! Local operator protocol: one JSON request and response per line.
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Op {
    #[serde(rename = "node.list")]
    NodeList,
    #[serde(rename = "node.add")]
    NodeAdd,
    #[serde(rename = "node.approve")]
    NodeApprove,
    #[serde(rename = "node.revoke")]
    NodeRevoke,
    Exec,
    Fs,
    Inventory,
    Session,
    Attention,
    #[serde(rename = "brain.ask")]
    BrainAsk,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum OperatorRole {
    Node,
    Control,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Request {
    pub id: Value,
    pub op: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<String>,
    #[serde(default)]
    pub pending: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub refresh: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
}
#[derive(Debug, Serialize, Deserialize)]
pub struct Node {
    pub id: String,
    #[serde(default)]
    pub parent: Option<String>,
    pub role: String,
    pub status: String,
    pub last_seen: Option<i64>,
    #[serde(default)]
    pub os: Option<String>,
}
#[derive(Debug, Serialize, Deserialize)]
pub struct PendingNode {
    pub id: String,
    #[serde(default)]
    pub parent: Option<String>,
    pub name: String,
    pub address: String,
    pub os: String,
    pub user: String,
    pub fingerprint: String,
    pub app: String,
    pub expires_at: i64,
}
#[derive(Debug, Serialize, Deserialize)]
pub struct ApprovedNode {
    pub id: String,
    pub role: String,
}
#[derive(Debug, Serialize, Deserialize)]
pub struct OperatorError {
    pub code: String,
    pub message: String,
}
#[derive(Debug, Serialize, Deserialize)]
pub struct Response {
    pub id: Value,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nodes: Option<Vec<Node>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending: Option<Vec<PendingNode>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending_node: Option<PendingNode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node: Option<ApprovedNode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inventory: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<Option<i64>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<OperatorError>,
}

#[cfg(unix)]
mod server {
    use super::*;
    use crate::{
        daemon::serve::{dispatch, now, Shared},
        pairing::{Pairing, PairingConfig, PairingError},
        runtime::{Dispatch, DispatchRequest},
        storage::{self, NodeStatus, Role, Store},
    };
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    use nova_proto::{
        Envelope, ExecCommand, ExecRequest, FsList, FsRead, FsStat, FsWrite, InventoryRequest,
        Message, StreamKind, WriteMode,
    };
    use std::sync::{Arc, Mutex};

    const MAX_REQUEST_BYTES: usize = 65_536;
    const MAX_BRAIN_MESSAGE_BYTES: usize = 48 * 1024;
    const REQUEST_READ_LIMIT: u64 = MAX_REQUEST_BYTES as u64 + 2;

    #[derive(Deserialize)]
    struct OperatorExec {
        id: Value,
        node: Option<String>,
        argv: Option<Vec<String>>,
        cwd: Option<String>,
        timeout_secs: Option<u64>,
        queue_ttl_secs: Option<i64>,
        actor: Option<String>,
    }

    pub(crate) struct PairingState {
        pub store: Mutex<Store>,
        pub ca: nova_pki::Ca,
        pub config: PairingConfig,
    }
    use std::{
        io,
        os::unix::{
            ffi::OsStrExt,
            fs::{FileTypeExt, PermissionsExt},
        },
        path::Path,
    };
    use tokio::{
        io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
        net::{UnixListener, UnixStream},
        sync::watch,
    };

    pub(crate) async fn bind(path: &Path) -> io::Result<UnixListener> {
        #[cfg(any(target_os = "linux", target_os = "android"))]
        const MAX_PATH: usize = 108 - 1;
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        const MAX_PATH: usize = 104 - 1;
        if path.as_os_str().as_bytes().len() > MAX_PATH {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "operator socket path too long: {} (max {MAX_PATH} bytes)",
                    path.display()
                ),
            ));
        }
        match std::fs::symlink_metadata(path) {
            Ok(meta) if meta.file_type().is_socket() => match UnixStream::connect(path).await {
                Ok(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::AddrInUse,
                        "operator socket is in use",
                    ))
                }
                Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => {
                    std::fs::remove_file(path)?
                }
                Err(e) => return Err(e),
            },
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "operator path is not a socket",
                ))
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        let listener = UnixListener::bind(path)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        Ok(listener)
    }

    fn same_uid(peer: u32, current: u32) -> bool {
        peer == current
    }

    #[cfg(test)]
    #[test]
    fn uid_comparison() {
        assert!(same_uid(42, 42));
        assert!(!same_uid(43, 42));
    }

    pub(crate) async fn connection(
        stream: UnixStream,
        shared: Shared,
        pairing: Arc<PairingState>,
        mut shutdown: watch::Receiver<bool>,
        brain: watch::Receiver<Option<crate::brain::client::BrainClient>>,
        brain_override: Arc<Mutex<Option<crate::brain::client::BrainClient>>>,
    ) {
        match stream.peer_cred() {
            Ok(cred) if same_uid(cred.uid(), rustix::process::geteuid().as_raw()) => {}
            Ok(cred) => {
                eprintln!("operator: refused uid {}", cred.uid());
                return;
            }
            Err(error) => {
                eprintln!("operator: peer credentials: {error}");
                return;
            }
        }
        let (reader, mut writer) = stream.into_split();
        let mut reader = BufReader::new(reader);
        loop {
            let mut line = Vec::new();
            let mut limited = (&mut reader).take(REQUEST_READ_LIMIT);
            let read = tokio::select! { _ = shutdown.changed() => break, result = limited.read_until(b'\n', &mut line) => match result { Ok(n) => n, Err(_) => break } };
            if read == 0 {
                break;
            }
            let too_large =
                line.len() - usize::from(line.last() == Some(&b'\n')) > MAX_REQUEST_BYTES;
            if !too_large {
                if let Ok(value) = serde_json::from_slice::<Value>(&line) {
                    if value
                        .get("actor")
                        .is_some_and(|actor| !matches!(actor.as_str(), Some("operator" | "mcp")))
                    {
                        let _ = write_json(&mut writer, &serde_json::json!({"id":value.get("id"),"ok":false,"error":{"code":"invalid","message":"invalid actor"}})).await;
                        break;
                    }
                    let op = value
                        .get("op")
                        .and_then(|op| serde_json::from_value::<Op>(op.clone()).ok());
                    if op == Some(Op::BrainAsk) {
                        let client = brain_override
                            .lock()
                            .unwrap()
                            .clone()
                            .or_else(|| brain.borrow().clone());
                        brain_ask(value, &shared, &mut writer, &mut shutdown, client).await;
                        break;
                    }
                    if op == Some(Op::Attention) {
                        let response = attention_request(&value, &shared);
                        let _ = write_json(&mut writer, &response).await;
                        break;
                    }
                    if op == Some(Op::Session) {
                        session_request(value, &shared, &mut writer, &mut shutdown).await;
                        break;
                    }
                    if op == Some(Op::Fs) {
                        fs_request(value, &shared, &mut writer, &mut shutdown).await;
                        break;
                    }
                    if op == Some(Op::Exec) {
                        match serde_json::from_value::<OperatorExec>(value) {
                            Ok(request) => exec(request, &shared, &mut writer, &mut shutdown).await,
                            Err(error) => {
                                let _ = write_json(&mut writer, &serde_json::json!({"id":null,"ok":false,"error":{"code":"invalid","message":error.to_string()}})).await;
                            }
                        }
                        break;
                    }
                }
            }
            let response = if too_large {
                failure(Value::Null, "invalid", "request too large")
            } else {
                match serde_json::from_slice::<Request>(&line) {
                    Ok(request) => {
                        tokio::select! { _ = shutdown.changed() => break, response = respond(request, &shared, &pairing) => response }
                    }
                    Err(e) => failure(Value::Null, "invalid", &e.to_string()),
                }
            };
            let mut json = match serde_json::to_vec(&response) {
                Ok(json) => json,
                Err(_) => break,
            };
            json.push(b'\n');
            tokio::select! { _ = shutdown.changed() => break, result = writer.write_all(&json) => if result.is_err() { break } }
            if too_large {
                break;
            }
        }
    }
    async fn write_json(
        writer: &mut tokio::net::unix::OwnedWriteHalf,
        value: &Value,
    ) -> io::Result<()> {
        let mut bytes = serde_json::to_vec(value)?;
        bytes.push(b'\n');
        writer.write_all(&bytes).await
    }

    fn attention_request(request: &Value, shared: &Shared) -> Value {
        let id = request.get("id").cloned().unwrap_or(Value::Null);
        let Ok(guard) = shared.lock() else {
            return serde_json::json!({"id":id,"ok":false,"error":{"code":"internal","message":"store unavailable"}});
        };
        let action = request["action"].as_str().unwrap_or("");
        let result: storage::Result<Value> = (|| match action {
            "list" => {
                let all = match request.get("all") {
                    None => false,
                    Some(v) => v
                        .as_bool()
                        .ok_or_else(|| storage::Error::InvalidState("invalid all".into()))?,
                };
                let open = guard.0.list_attention(true)?;
                let count = |kind: &str| open.iter().filter(|item| item.kind == kind).count();
                let needs_you = count("needs_you");
                let failed = count("failed");
                let counts = serde_json::json!({"needs_you":needs_you,"failed":failed,"finished":count("finished"),"notice":count("notice"),"attention":needs_you+failed});
                let items = if all {
                    guard.0.list_attention(false)?
                } else {
                    open
                };
                Ok(serde_json::json!({"id":id,"ok":true,"items":items,"counts":counts}))
            }
            "resolve" | "dismiss" => {
                let item_id = request
                    .get("attention_id")
                    .and_then(Value::as_i64)
                    .ok_or_else(|| storage::Error::InvalidState("missing attention id".into()))?;
                let note = match request.get("note") {
                    None | Some(Value::Null) => None,
                    Some(v) => Some(
                        v.as_str()
                            .ok_or_else(|| storage::Error::InvalidState("invalid note".into()))?,
                    ),
                };
                let at = now();
                guard.0.transaction(|store| {
                    let item = store.resolve_attention(
                        item_id,
                        if action == "resolve" {
                            "resolved"
                        } else {
                            "dismissed"
                        },
                        at,
                    )?;
                    super::super::serve::audit_attention(
                        store,
                        &item,
                        request["actor"].as_str().unwrap_or("operator"),
                        "attention.resolve",
                        note,
                        at,
                    )?;
                    Ok(serde_json::json!({"id":id,"ok":true,"item":item}))
                })
            }
            _ => Err(storage::Error::InvalidState(
                "invalid attention action".into(),
            )),
        })();
        match result {
            Ok(value) => value,
            Err(error) => {
                let code = match error {
                    storage::Error::NotFound { .. } => "not_found",
                    storage::Error::InvalidState(_) => "invalid",
                    _ => "internal",
                };
                serde_json::json!({"id":id,"ok":false,"error":{"code":code,"message":error.to_string()}})
            }
        }
    }

    async fn brain_ask(
        request: Value,
        shared: &Shared,
        writer: &mut tokio::net::unix::OwnedWriteHalf,
        shutdown: &mut watch::Receiver<bool>,
        client: Option<crate::brain::client::BrainClient>,
    ) {
        use crate::brain::client::BrainError;
        use sha2::{Digest, Sha256};
        let id = request.get("id").cloned().unwrap_or(Value::Null);
        let message = request["message"].as_str().unwrap_or("");
        let timeout = match request.get("timeout_secs") {
            None => Some(300),
            Some(value) => value.as_u64().filter(|n| (1..=1800).contains(n)),
        };
        let response = if message.len() > MAX_BRAIN_MESSAGE_BYTES {
            serde_json::json!({"id":id,"ok":false,"error":{"code":"invalid","message":"message too large (max 49152 bytes)"}})
        } else if message.is_empty() || timeout.is_none() {
            serde_json::json!({"id":id,"ok":false,"error":{"code":"invalid","message":"invalid message or timeout_secs"}})
        } else if let Some(client) = client {
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let ask = client.ask_with_events(
                message,
                std::time::Duration::from_secs(timeout.unwrap_or(300)),
                move |event| {
                    let event = match event["type"].as_str() {
                        Some("tool_execution_start") => event["toolName"]
                            .as_str()
                            .map(|name| serde_json::json!({"event":"tool","name":name})),
                        Some("message_update")
                            if event["assistantMessageEvent"]["type"] == "text_delta" =>
                        {
                            event["assistantMessageEvent"]["delta"]
                                .as_str()
                                .map(|delta| serde_json::json!({"event":"text","delta":delta}))
                        }
                        _ => None,
                    };
                    if let Some(event) = event {
                        let _ = tx.send(event);
                    }
                },
            );
            tokio::pin!(ask);
            let result = loop {
                tokio::select! {
                    biased;
                    _ = shutdown.changed() => break Err(BrainError::Closed),
                    Some(mut event) = rx.recv() => {
                        event["id"] = id.clone();
                        if write_json(writer, &event).await.is_err() { break Err(BrainError::Closed); }
                    }
                    result = &mut ask => break result,
                }
            };
            while let Ok(mut event) = rx.try_recv() {
                event["id"] = id.clone();
                let _ = write_json(writer, &event).await;
            }
            match result {
                Ok(answer) => {
                    serde_json::json!({"id":id,"ok":true,"event":"answer","text":answer.text,"aborted":answer.aborted})
                }
                Err(error) => {
                    let code = match error {
                        BrainError::Timeout => "timeout",
                        BrainError::Closed => "unavailable",
                        BrainError::Model(_) => "model",
                        _ => "internal",
                    };
                    serde_json::json!({"id":id,"ok":false,"error":{"code":code,"message":error.to_string()}})
                }
            }
        } else {
            serde_json::json!({"id":id,"ok":false,"error":{"code":"unavailable","message":"brain is not running (run nova-core brain setup, then restart nova-core)"}})
        };
        let digest = format!("{:x}", Sha256::digest(message.as_bytes()));
        let audit = storage::NewAuditEntry {
            ts: now(),
            actor: request["actor"].as_str().unwrap_or("operator").into(),
            action: "brain.ask".into(),
            target_node: None,
            params_json:
                serde_json::json!({"message_sha256":&digest[..16],"chars":message.chars().count()})
                    .to_string(),
            outcome: if response["ok"] == true {
                "ok"
            } else {
                "error"
            }
            .into(),
        };
        let audit_result = shared
            .lock()
            .map_err(|e| e.to_string())
            .and_then(|guard| guard.0.append_audit(&audit).map_err(|e| e.to_string()));
        let response = match audit_result {
            Ok(_) => response,
            Err(error) => {
                serde_json::json!({"id":id,"ok":false,"error":{"code":"internal","message":error}})
            }
        };
        let _ = write_json(writer, &response).await;
    }

    async fn session_request(
        request: Value,
        shared: &Shared,
        writer: &mut tokio::net::unix::OwnedWriteHalf,
        shutdown: &mut watch::Receiver<bool>,
    ) {
        use nova_proto::{
            SessionAnswer, SessionClose, SessionList, SessionOpen, SessionRead, SessionSend,
        };
        use sha2::{Digest, Sha256};
        let id = request.get("id").cloned().unwrap_or(Value::Null);
        let Some(node) = request["node"].as_str().filter(|s| !s.is_empty()) else {
            let _ = write_json(writer, &serde_json::json!({"id":id,"ok":false,"error":{"code":"invalid","message":"missing node"}})).await;
            return;
        };
        let action = request["action"].as_str().unwrap_or("");
        let message = match action {
            "list" => Ok(Message::SessionList(SessionList {})),
            "open" => {
                serde_json::from_value::<SessionOpen>(request.clone()).map(Message::SessionOpen)
            }
            "send" => {
                serde_json::from_value::<SessionSend>(request.clone()).map(Message::SessionSend)
            }
            "read" => {
                serde_json::from_value::<SessionRead>(request.clone()).map(Message::SessionRead)
            }
            "answer" => {
                serde_json::from_value::<SessionAnswer>(request.clone()).map(Message::SessionAnswer)
            }
            "close" => {
                serde_json::from_value::<SessionClose>(request.clone()).map(Message::SessionClose)
            }
            _ => {
                let _ = write_json(writer, &serde_json::json!({"id":id,"ok":false,"error":{"code":"invalid","message":"invalid session action"}})).await;
                return;
            }
        };
        let message = match message {
            Ok(message) => message,
            Err(error) => {
                let _ = write_json(writer, &serde_json::json!({"id":id,"ok":false,"error":{"code":"invalid","message":error.to_string()}})).await;
                return;
            }
        };
        let mut random = [0u8; 16];
        if getrandom::fill(&mut random).is_err() {
            let _ = write_json(writer, &serde_json::json!({"id":id,"ok":false,"error":{"code":"internal","message":"task id generation failed"}})).await;
            return;
        }
        let task_id: String = random.iter().map(|b| format!("{b:02x}")).collect();
        let kind = message.type_name().to_owned();
        let envelope = Envelope::new(task_id.clone(), node.to_owned(), None, message);
        let dispatched = dispatch(
            shared,
            DispatchRequest {
                task_id: task_id.clone(),
                node_id: node.into(),
                kind,
                request_json: serde_json::to_string(&envelope).expect("serialize envelope"),
                queue_ttl_secs: None,
            },
            envelope,
            request["actor"].as_str().unwrap_or("operator"),
        )
        .await;
        let mut response = match dispatched {
            Err(error) => {
                serde_json::json!({"id":id,"ok":false,"error":{"code":"internal","message":error.to_string()}})
            }
            Ok(result) => match result.outcome {
                Dispatch::Rejected { code, message } => {
                    serde_json::json!({"id":id,"ok":false,"error":{"code":code,"message":message}})
                }
                _ => {
                    let mut subscriber = result.subscriber;
                    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(60);
                    loop {
                        let received = if let Some(rx) = &mut subscriber {
                            tokio::select! {
                                _ = shutdown.changed() => return,
                                value = tokio::time::timeout_at(deadline, rx.recv()) => value,
                            }
                        } else {
                            Ok(None)
                        };
                        let payload = match received {
                            Err(_) => {
                                if let Ok(mut guard) = shared.lock() {
                                    if let Ok(task) = guard.0.get_task(&task_id) {
                                        if task.state == storage::TaskState::Running {
                                            let _ = crate::daemon::serve::fail_queued_request(
                                                &guard.0,
                                                &task,
                                                "session timeout",
                                            );
                                            guard.2.remove(&task_id);
                                        }
                                    }
                                }
                                break serde_json::json!({"id":id,"ok":false,"error":{"code":"timeout","message":"session request timed out"}});
                            }
                            Ok(None) => {
                                break serde_json::json!({"id":id,"ok":false,"error":{"code":"internal","message":"subscriber closed without result"}})
                            }
                            Ok(Some(envelope)) => match envelope.message {
                                Message::SessionListResult(v) if action == "list" => {
                                    serde_json::json!(v)
                                }
                                Message::SessionOpenResult(v) if action == "open" => {
                                    serde_json::json!(v)
                                }
                                Message::SessionSendResult(v) if action == "send" => {
                                    serde_json::json!(v)
                                }
                                Message::SessionReadResult(v) if action == "read" => {
                                    serde_json::json!(v)
                                }
                                Message::SessionAnswerResult(v) if action == "answer" => {
                                    serde_json::json!(v)
                                }
                                Message::SessionCloseResult(v) if action == "close" => {
                                    serde_json::json!(v)
                                }
                                Message::Error(error) => {
                                    break serde_json::json!({"id":id,"ok":false,"error":{"code":error.code,"message":error.message}})
                                }
                                _ => continue,
                            },
                        };
                        break serde_json::json!({"id":id,"ok":true,"result":payload});
                    }
                }
            },
        };
        if matches!(action, "open" | "send" | "answer" | "close") {
            let mut params =
                serde_json::json!({"node":node,"session":request.get("session"),"action":action});
            for field in ["cwd", "title", "prompt", "message", "question", "value"] {
                if let Some(text) = request[field].as_str() {
                    let digest = format!("{:x}", Sha256::digest(text.as_bytes()));
                    params[field] =
                        serde_json::json!({"sha256":&digest[..16],"chars":text.chars().count()});
                }
            }
            let audit = storage::NewAuditEntry {
                ts: now(),
                actor: request["actor"].as_str().unwrap_or("operator").into(),
                action: format!("session.{action}"),
                target_node: Some(node.into()),
                params_json: params.to_string(),
                outcome: if response["ok"] == true {
                    "ok"
                } else {
                    "error"
                }
                .into(),
            };
            let audit_result = shared
                .lock()
                .map_err(|e| e.to_string())
                .and_then(|guard| guard.0.append_audit(&audit).map_err(|e| e.to_string()));
            if let Err(error) = audit_result {
                response = serde_json::json!({"id":id,"ok":false,"error":{"code":"internal","message":error}});
            }
        }
        let _ = write_json(writer, &response).await;
    }

    async fn fs_request(
        request: Value,
        shared: &Shared,
        writer: &mut tokio::net::unix::OwnedWriteHalf,
        shutdown: &mut watch::Receiver<bool>,
    ) {
        let id = request.get("id").cloned().unwrap_or(Value::Null);
        let (Some(node), Some(path)) = (request["node"].as_str(), request["path"].as_str()) else {
            let _ = write_json(writer, &serde_json::json!({"id":id,"ok":false,"error":{"code":"invalid","message":"missing node or path"}})).await;
            return;
        };
        let message = match request["action"].as_str() {
            Some("list") => Message::FsList(FsList { path: path.into() }),
            Some("stat") => Message::FsStat(FsStat { path: path.into() }),
            Some("read") => {
                let (Some(offset), Some(length)) =
                    (request["offset"].as_u64(), request["length"].as_u64())
                else {
                    let _ = write_json(writer, &serde_json::json!({"id":id,"ok":false,"error":{"code":"invalid","message":"missing or invalid offset or length"}})).await;
                    return;
                };
                Message::FsRead(FsRead {
                    path: path.into(),
                    offset,
                    length,
                })
            }
            Some("write") => {
                let (Some(transfer), Some(seq), Some(data), Some(last)) = (
                    request["transfer"].as_str().filter(|s| !s.is_empty()),
                    request["seq"].as_u64(),
                    request["data_base64"].as_str(),
                    request["last"].as_bool(),
                ) else {
                    let _ = write_json(writer, &serde_json::json!({"id":id,"ok":false,"error":{"code":"invalid","message":"missing or invalid write fields"}})).await;
                    return;
                };
                let write_mode = match request["write_mode"].as_str() {
                    Some("create") => WriteMode::Create,
                    Some("overwrite") => WriteMode::Overwrite,
                    _ => {
                        let _ = write_json(writer, &serde_json::json!({"id":id,"ok":false,"error":{"code":"invalid","message":"invalid write mode"}})).await;
                        return;
                    }
                };
                Message::FsWrite(FsWrite {
                    path: path.into(),
                    data: data.into(),
                    seq,
                    last,
                    transfer: (seq != 0).then(|| transfer.to_owned()),
                    unix_mode: None,
                    write_mode,
                })
            }
            _ => {
                let _ = write_json(writer, &serde_json::json!({"id":id,"ok":false,"error":{"code":"unsupported","message":"unsupported fs action"}})).await;
                return;
            }
        };
        let kind = message.type_name().to_owned();
        // The node identifies a transfer by the first (seq 0) envelope's id.
        let first_transfer = match &message {
            Message::FsWrite(write) if write.seq == 0 => request["transfer"].as_str(),
            _ => None,
        };
        let task_id = if let Some(transfer) = first_transfer {
            transfer.to_owned()
        } else {
            let mut random = [0u8; 16];
            if getrandom::fill(&mut random).is_err() {
                let _ = write_json(writer, &serde_json::json!({"id":id,"ok":false,"error":{"code":"internal","message":"task id generation failed"}})).await;
                return;
            }
            random.iter().map(|b| format!("{b:02x}")).collect()
        };
        let mut envelope = Envelope::new(task_id.clone(), node.to_owned(), None, message);
        if matches!(&envelope.message, Message::FsWrite(write) if crate::daemon::is_chunked(write))
        {
            envelope.crit = Some(vec!["last".into(), "transfer".into()]);
        }
        let result = dispatch(
            shared,
            DispatchRequest {
                task_id,
                node_id: node.into(),
                kind,
                request_json: serde_json::to_string(&envelope).expect("serialize envelope"),
                queue_ttl_secs: None,
            },
            envelope,
            request["actor"].as_str().unwrap_or("operator"),
        )
        .await;
        let mut subscriber = match result {
            Ok(result) => match result.outcome {
                Dispatch::Rejected { code, message } => {
                    let _ = write_json(writer, &serde_json::json!({"id":id,"ok":false,"error":{"code":code,"message":message}})).await;
                    return;
                }
                _ => result.subscriber,
            },
            Err(error) => {
                let _ = write_json(writer, &serde_json::json!({"id":id,"ok":false,"error":{"code":"internal","message":error.to_string()}})).await;
                return;
            }
        };
        let Some(subscriber) = &mut subscriber else {
            return;
        };
        let mut entries = Vec::new();
        let mut read_data = Vec::new();
        let mut read_seq = 0u64;
        let response = loop {
            let message = tokio::select! {
                _ = shutdown.changed() => return,
                message = subscriber.recv() => message,
            };
            match message.map(|e| e.message) {
                Some(Message::FsStatResult(stat)) if request["action"] == "stat" => {
                    break serde_json::json!({"id":id,"ok":true,"stat":stat});
                }
                Some(Message::FsResult(result)) if request["action"] == "read" => {
                    let chunk = result
                        .data
                        .as_deref()
                        .and_then(|data| STANDARD.decode(data).ok());
                    let Some(chunk) = chunk.filter(|chunk| {
                        result.seq == read_seq
                            && (read_data.len() as u64).saturating_add(chunk.len() as u64)
                                <= request["length"].as_u64().unwrap_or(0)
                    }) else {
                        break serde_json::json!({"id":id,"ok":false,"error":{"code":"internal","message":"invalid read result"}});
                    };
                    read_data.extend(chunk);
                    read_seq += 1;
                    if result.last {
                        break serde_json::json!({"id":id,"ok":true,"data_base64":STANDARD.encode(&read_data)});
                    }
                }
                Some(Message::FsResult(result)) if result.last && request["action"] == "write" => {
                    break serde_json::json!({"id":id,"ok":true,"seq":result.seq,"last":result.last});
                }
                Some(Message::FsResult(result)) if request["action"] == "list" => {
                    entries.extend(result.entries.unwrap_or_default().into_iter().map(|e| serde_json::json!({"name":e.name,"kind":e.kind,"size":e.size,"mtime":e.mtime_ms})));
                    if result.last {
                        break serde_json::json!({"id":id,"ok":true,"entries":entries});
                    }
                }
                Some(Message::Error(error)) => {
                    break serde_json::json!({"id":id,"ok":false,"error":{"code":error.code,"message":error.message}})
                }
                None => {
                    break serde_json::json!({"id":id,"ok":false,"error":{"code":"internal","message":"subscriber closed without result"}})
                }
                _ => continue,
            }
        };
        let _ = write_json(writer, &response).await;
    }

    async fn exec(
        request: OperatorExec,
        shared: &Shared,
        writer: &mut tokio::net::unix::OwnedWriteHalf,
        shutdown: &mut watch::Receiver<bool>,
    ) {
        let id = request.id;
        let Some(node) = request.node else {
            let _ = write_json(writer, &serde_json::json!({"id":id,"ok":false,"error":{"code":"invalid","message":"missing node"}})).await;
            return;
        };
        let Some(mut argv) = request.argv.filter(|a| !a.is_empty()) else {
            let _ = write_json(writer, &serde_json::json!({"id":id,"ok":false,"error":{"code":"invalid","message":"missing argv"}})).await;
            return;
        };
        let mut random = [0u8; 16];
        if getrandom::fill(&mut random).is_err() {
            let _ = write_json(writer, &serde_json::json!({"id":id,"ok":false,"error":{"code":"internal","message":"task id generation failed"}})).await;
            return;
        }
        let task_id: String = random.iter().map(|b| format!("{b:02x}")).collect();
        let envelope = Envelope::new(
            task_id.clone(),
            node.clone(),
            None,
            Message::ExecRequest(ExecRequest {
                command: ExecCommand::Argv {
                    program: argv.remove(0),
                    args: argv,
                },
                cwd: request.cwd,
                env: Default::default(),
                stdin: false,
                timeout_secs: request.timeout_secs,
                max_output_bytes: None,
            }),
        );
        let dispatch_request = DispatchRequest {
            task_id,
            node_id: node,
            kind: "exec.request".into(),
            request_json: serde_json::to_string(&envelope).expect("serialize envelope"),
            queue_ttl_secs: request.queue_ttl_secs,
        };
        let result = dispatch(
            shared,
            dispatch_request,
            envelope,
            request.actor.as_deref().unwrap_or("operator"),
        )
        .await;
        let (event, mut subscriber) = match result {
            Ok(result) => match result.outcome {
                Dispatch::Rejected { code, message } => {
                    let _ = write_json(writer, &serde_json::json!({"id":id,"ok":false,"error":{"code":code,"message":message}})).await;
                    return;
                }
                Dispatch::Deliver(_) => ("accepted", result.subscriber),
                Dispatch::Queued(_) => ("queued", result.subscriber),
            },
            Err(error) => {
                let _ = write_json(writer, &serde_json::json!({"id":id,"ok":false,"error":{"code":"internal","message":error.to_string()}})).await;
                return;
            }
        };
        if write_json(writer, &serde_json::json!({"id":id,"event":event}))
            .await
            .is_err()
        {
            return;
        }
        let Some(subscriber) = &mut subscriber else {
            return;
        };
        loop {
            let message = tokio::select! {
                _ = shutdown.changed() => return,
                message = subscriber.recv() => message,
            };
            let (response, terminal) = match message.map(|e| e.message) {
                Some(Message::ExecStream(stream)) => {
                    let name = match stream.stream {
                        StreamKind::Stdout => "stdout",
                        StreamKind::Stderr => "stderr",
                        StreamKind::Unknown => continue,
                    };
                    match STANDARD.decode(stream.chunk) {
                        Ok(bytes) => (
                            serde_json::json!({"id":id,"event":name,"data":String::from_utf8_lossy(&bytes)}),
                            false,
                        ),
                        Err(error) => (
                            serde_json::json!({"id":id,"ok":false,"error":{"code":"invalid","message":error.to_string()}}),
                            true,
                        ),
                    }
                }
                Some(Message::ExecResult(result)) => (
                    serde_json::json!({"id":id,"ok":true,"event":"exit","code":result.exit_code,"timed_out":result.timed_out,"cancelled":result.cancelled}),
                    true,
                ),
                Some(Message::Error(error)) => (
                    serde_json::json!({"id":id,"ok":false,"error":{"code":error.code,"message":error.message}}),
                    true,
                ),
                None => (
                    serde_json::json!({"id":id,"ok":false,"error":{"code":"internal","message":"subscriber closed without result"}}),
                    true,
                ),
                _ => continue,
            };
            if write_json(writer, &response).await.is_err() || terminal {
                return;
            }
        }
    }

    fn pending_node(n: crate::storage::PendingNode) -> PendingNode {
        PendingNode {
            id: n.id,
            parent: n.parent_id,
            name: n.name,
            address: n.address,
            os: n.os,
            user: n.user,
            fingerprint: n.fingerprint,
            app: n.app.as_str().into(),
            expires_at: n.expires_at,
        }
    }
    fn failure(id: Value, code: &str, message: &str) -> Response {
        Response {
            id,
            ok: false,
            nodes: None,
            pending: None,
            pending_node: None,
            node: None,
            inventory: None,
            updated_at: None,
            error: Some(OperatorError {
                code: code.into(),
                message: message.into(),
            }),
        }
    }
    async fn respond(request: Request, shared: &Shared, state: &PairingState) -> Response {
        let op = serde_json::from_value::<Op>(Value::String(request.op.clone())).ok();
        if matches!(op, Some(Op::NodeAdd | Op::NodeApprove)) {
            let pairing = Pairing::new(&state.store, &state.ca, state.config.clone());
            let id = request.id;
            let mut response = Response {
                id: id.clone(),
                ok: true,
                nodes: None,
                pending: None,
                pending_node: None,
                node: None,
                inventory: None,
                updated_at: None,
                error: None,
            };
            let result = if op == Some(Op::NodeAdd) {
                let Some(address) = request.address else {
                    return failure(id, "invalid", "missing address");
                };
                pairing.add(&address, now()).await.map(|p| {
                    response.pending_node = Some(pending_node(p));
                })
            } else {
                let Some(node_id) = request.node_id else {
                    return failure(id, "invalid", "missing node_id or fingerprint");
                };
                let child = match shared.lock() {
                    Ok(guard) => guard
                        .0
                        .transaction(|store| {
                            let pending = match store.get_pending(&node_id) {
                                Ok(p) if p.parent_id.is_some() => p,
                                Ok(_) | Err(storage::Error::NotFound { .. }) => return Ok(None),
                                Err(e) => return Err(e),
                            };
                            if request.fingerprint.is_some() {
                                return Err(storage::Error::InvalidState(
                                    "children are approved through their parent; no fingerprint"
                                        .into(),
                                ));
                            }
                            if request.role.as_deref().is_some_and(|role| {
                                serde_json::from_value::<OperatorRole>(Value::String(role.into()))
                                    .ok()
                                    != Some(OperatorRole::Node)
                            }) {
                                return Err(storage::Error::InvalidState(
                                    "child role must be node".into(),
                                ));
                            }
                            let parent = pending.parent_id.as_ref().expect("child parent");
                            if pending.expires_at <= now() {
                                return Err(storage::Error::Constraint(
                                    "pending child expired".into(),
                                ));
                            }
                            match store.exec_target(parent) {
                                Ok(_) => {}
                                Err(storage::Error::NotFound { .. }) => {
                                    return Err(storage::Error::Constraint(
                                        "parent must be an approved, non-revoked node".into(),
                                    ))
                                }
                                Err(e) => return Err(e),
                            }
                            let node = storage::Node {
                                id: pending.id.clone(),
                                display_name: pending.name,
                                parent_id: pending.parent_id.clone(),
                                os: pending.os,
                                user: pending.user,
                                host: pending.address,
                                fingerprint: pending.fingerprint,
                                role: Role::Node,
                                status: NodeStatus::Offline,
                                bound_at: now(),
                                last_seen: None,
                                client_version: None,
                                inventory_json: pending.inventory_json,
                            };
                            store.insert_node(&node)?;
                            if guard.1.get(parent).is_some_and(|session| {
                                !session.sender.is_closed() && session.announced.contains(&node_id)
                            }) {
                                crate::runtime::Runtime::new(store).mark_online(&node_id, now())?;
                            }
                            store.delete_pending(&node_id)?;
                            store.append_audit(&storage::NewAuditEntry {
                                ts: now(),
                                actor: "operator".into(),
                                action: "node.approve".into(),
                                target_node: Some(node_id.clone()),
                                params_json: serde_json::json!({"parent": parent}).to_string(),
                                outcome: "ok".into(),
                            })?;
                            Ok(Some(node))
                        })
                        .inspect(|result| {
                            if let Some(node) = result {
                                if let Some(session) = node
                                    .parent_id
                                    .as_ref()
                                    .and_then(|parent| guard.1.get(parent))
                                {
                                    if session.announced.contains(&node.id)
                                        && !session.sender.is_closed()
                                    {
                                        let _ = session.child_online.send(node.id.clone());
                                    }
                                }
                            }
                        }),
                    Err(_) => return failure(id, "internal", "store unavailable"),
                };
                match child {
                    Ok(Some(node)) => {
                        response.node = Some(ApprovedNode {
                            id: node.id,
                            role: node.role.as_str().into(),
                        });
                        return response;
                    }
                    Ok(None) => {}
                    Err(storage::Error::InvalidState(message)) => {
                        return failure(id, "invalid", &message)
                    }
                    Err(storage::Error::Constraint(message)) => {
                        return failure(id, "conflict", &message)
                    }
                    Err(e) => {
                        eprintln!("operator node.approve: {e}");
                        return failure(id, "internal", &e.to_string());
                    }
                }
                let Some(fingerprint) = request.fingerprint else {
                    return failure(id, "invalid", "missing node_id or fingerprint");
                };
                let role = match request.role {
                    None => None,
                    Some(role) => match serde_json::from_value::<OperatorRole>(Value::String(role))
                    {
                        Ok(OperatorRole::Node) => Some(Role::Node),
                        Ok(OperatorRole::Control) => Some(Role::Control),
                        Err(_) => return failure(id, "invalid", "invalid role"),
                    },
                };
                pairing
                    .approve(&node_id, &fingerprint, role, now())
                    .await
                    .map(|n| {
                        response.node = Some(ApprovedNode {
                            id: n.id,
                            role: n.role.as_str().into(),
                        });
                    })
            };
            return match result {
                Ok(()) => response,
                Err(e) => {
                    let code = match &e {
                        PairingError::NotFound(_) => "not_found",
                        PairingError::Expired(_)
                        | PairingError::RoleMismatch { .. }
                        | PairingError::FingerprintChanged(_)
                        | PairingError::IssuedKeyMismatch(_)
                        | PairingError::Conflict(_)
                        | PairingError::BoundUnrecorded => "conflict",
                        PairingError::InvalidFingerprint => "invalid",
                        PairingError::Unreachable { .. } | PairingError::AddUnreachable { .. } => {
                            "offline"
                        }
                        PairingError::Pair(nova_pair::PairError::AlreadyBound) => "already_bound",
                        PairingError::Pair(
                            nova_pair::PairError::NotLan
                            | nova_pair::PairError::Rejected(_)
                            | nova_pair::PairError::BadBundle(_),
                        ) => "denied",
                        PairingError::Pair(nova_pair::PairError::Timeout(_)) => "timeout",
                        PairingError::Store(_) => {
                            eprintln!("operator {}: {e}", request.op);
                            "internal"
                        }
                        PairingError::Pair(_) | PairingError::Pki(_) => "internal",
                    };
                    failure(id, code, &e.to_string())
                }
            };
        }
        if op == Some(Op::NodeRevoke) {
            let Some(node_id) = request.node_id else {
                return failure(request.id, "invalid", "missing node_id");
            };
            let mut guard = match shared.lock() {
                Ok(guard) => guard,
                Err(e) => {
                    eprintln!("operator {} lock: {e}", request.op);
                    return failure(request.id, "internal", "store unavailable");
                }
            };
            let result = guard.0.transaction(|store| {
                store.get_node(&node_id)?;
                let mut failed = Vec::new();
                let at = now();
                let mut ids = vec![node_id.clone()];
                ids.extend(store.list_nodes()?.into_iter().filter_map(|node| {
                    (node.parent_id.as_deref() == Some(node_id.as_str())).then_some(node.id)
                }));
                for id in ids {
                    for cert in store.list_certificates(&id)? {
                        if cert.revoked_at.is_none() {
                            store.revoke_certificate(&cert.serial, at, "operator")?;
                        }
                    }
                    store.set_node_status(&id, NodeStatus::Revoked)?;
                    if store.get_node(&id)?.parent_id.is_some() {
                        let tasks = store.running_interactive_task_ids(&id)?;
                        crate::runtime::Runtime::new(store).requeue_undelivered(&id, &tasks, at)?;
                        failed.extend(tasks);
                    }
                    store.append_audit(&storage::NewAuditEntry {
                        ts: at,
                        actor: "operator".into(),
                        action: "node.revoke".into(),
                        target_node: Some(id),
                        params_json: "{}".into(),
                        outcome: "ok".into(),
                    })?;
                }
                Ok(failed)
            });
            match result {
                Ok(failed) => {
                    for task in failed {
                        crate::daemon::serve::close_subscriber(&mut guard.2, &task, "node revoked");
                    }
                    if let Some(session) = guard.1.get(&node_id) {
                        session.revoked.notify_one();
                    }
                    return Response {
                        id: request.id,
                        ok: true,
                        nodes: None,
                        pending: None,
                        pending_node: None,
                        node: None,
                        inventory: None,
                        updated_at: None,
                        error: None,
                    };
                }
                Err(storage::Error::NotFound { .. }) => {
                    return failure(request.id, "not_found", &format!("unknown node {node_id}"))
                }
                Err(e) => {
                    eprintln!("operator {}: {e}", request.op);
                    return failure(request.id, "internal", &e.to_string());
                }
            }
        }
        if op == Some(Op::Inventory) {
            let Some(node) = request.node else {
                return failure(request.id, "invalid", "missing node");
            };
            let mut fresh = None;
            if request.refresh {
                let mut random = [0u8; 16];
                if getrandom::fill(&mut random).is_err() {
                    return failure(request.id, "internal", "task id generation failed");
                }
                let task_id: String = random.iter().map(|b| format!("{b:02x}")).collect();
                let envelope = Envelope::new(
                    task_id.clone(),
                    node.clone(),
                    None,
                    Message::InventoryRequest(InventoryRequest {}),
                );
                let result = dispatch(
                    shared,
                    DispatchRequest {
                        task_id: task_id.clone(),
                        node_id: node.clone(),
                        kind: "inventory.request".into(),
                        request_json: serde_json::to_string(&envelope).expect("serialize envelope"),
                        queue_ttl_secs: None,
                    },
                    envelope,
                    request.actor.as_deref().unwrap_or("operator"),
                )
                .await;
                let mut subscriber = match result {
                    Ok(result) => match result.outcome {
                        Dispatch::Rejected { code, message } => {
                            return failure(
                                request.id,
                                serde_json::to_value(code)
                                    .ok()
                                    .and_then(|v| v.as_str().map(str::to_owned))
                                    .as_deref()
                                    .unwrap_or("internal"),
                                &message,
                            )
                        }
                        _ => result.subscriber,
                    },
                    Err(error) => return failure(request.id, "internal", &error.to_string()),
                };
                let Some(subscriber) = &mut subscriber else {
                    return failure(request.id, "internal", "subscriber closed without result");
                };
                let timeout = match shared.lock() {
                    Ok(guard) => guard.6,
                    Err(_) => return failure(request.id, "internal", "store unavailable"),
                };
                let deadline = tokio::time::Instant::now() + timeout;
                loop {
                    let message = match tokio::time::timeout_at(deadline, subscriber.recv()).await {
                        Ok(message) => message,
                        Err(_) => {
                            let mut guard = match shared.lock() {
                                Ok(guard) => guard,
                                Err(_) => {
                                    return failure(request.id, "internal", "store unavailable")
                                }
                            };
                            let result = guard.0.get_task(&task_id).and_then(|task| {
                                if task.state != storage::TaskState::Running {
                                    return Ok(false);
                                }
                                crate::daemon::serve::fail_queued_request(
                                    &guard.0,
                                    &task,
                                    "inventory timeout",
                                )?;
                                Ok(true)
                            });
                            match result {
                                Ok(true) => {
                                    guard.2.remove(&task_id);
                                    return failure(
                                        request.id,
                                        "timeout",
                                        &format!("no inventory report from {node}"),
                                    );
                                }
                                Ok(false) => match subscriber.try_recv() {
                                    Ok(message) => Some(message),
                                    Err(_) => {
                                        return failure(
                                            request.id,
                                            "internal",
                                            "subscriber closed without result",
                                        )
                                    }
                                },
                                Err(error) => {
                                    return failure(request.id, "internal", &error.to_string())
                                }
                            }
                        }
                    };
                    match message.map(|e| e.message) {
                        Some(Message::InventoryReport(report)) => {
                            fresh = Some(serde_json::json!(report));
                            break;
                        }
                        Some(Message::Error(error)) => {
                            return failure(
                                request.id,
                                serde_json::to_value(error.code)
                                    .ok()
                                    .and_then(|v| v.as_str().map(str::to_owned))
                                    .as_deref()
                                    .unwrap_or("internal"),
                                &error.message,
                            )
                        }
                        None => {
                            return failure(
                                request.id,
                                "internal",
                                "subscriber closed without result",
                            )
                        }
                        _ => continue,
                    }
                }
            }
            let guard = match shared.lock() {
                Ok(guard) => guard,
                Err(e) => {
                    eprintln!("operator {} lock: {e}", request.op);
                    return failure(request.id, "internal", "store unavailable");
                }
            };
            let row = match guard.0.get_node(&node) {
                Ok(row) => row,
                Err(storage::Error::NotFound { .. }) => {
                    return failure(request.id, "not_found", &format!("unknown node {node}"))
                }
                Err(e) => {
                    eprintln!("operator {}: {e}", request.op);
                    return failure(request.id, "internal", &e.to_string());
                }
            };
            let Some(json) = row.inventory_json else {
                return failure(request.id, "not_found", &format!("no inventory for {node}"));
            };
            let inventory = match fresh.or_else(|| serde_json::from_str(&json).ok()) {
                Some(value) => value,
                None => return failure(request.id, "internal", "invalid stored inventory"),
            };
            let updated_at = match guard.0.inventory_updated_at(&node) {
                Ok(ts) => ts,
                Err(e) => return failure(request.id, "internal", &e.to_string()),
            };
            return Response {
                id: request.id,
                ok: true,
                nodes: None,
                pending: None,
                pending_node: None,
                node: None,
                inventory: Some(inventory),
                updated_at: Some(updated_at),
                error: None,
            };
        }
        if op != Some(Op::NodeList) {
            return failure(request.id, "unsupported", "unsupported operation");
        }
        let guard = match shared.lock() {
            Ok(guard) => guard,
            Err(e) => {
                eprintln!("operator {} lock: {e}", request.op);
                return failure(request.id, "internal", "store unavailable");
            }
        };
        let mut response = Response {
            id: request.id,
            ok: true,
            nodes: None,
            pending: None,
            pending_node: None,
            node: None,
            inventory: None,
            updated_at: None,
            error: None,
        };
        if request.pending {
            match guard.0.list_pending(now()) {
                Ok(rows) => response.pending = Some(rows.into_iter().map(pending_node).collect()),
                Err(e) => {
                    eprintln!("operator {}: {e}", request.op);
                    return failure(response.id, "internal", &e.to_string());
                }
            }
        } else {
            match guard.0.list_nodes() {
                Ok(rows) => {
                    response.nodes = Some(
                        rows.into_iter()
                            .map(|n| {
                                let os = n.inventory_json.as_deref().and_then(|json| {
                                    let inventory: Value = serde_json::from_str(json).ok()?;
                                    let os = inventory.get("os")?.as_str()?;
                                    let version = inventory
                                        .get("os_version")
                                        .and_then(Value::as_str)
                                        .unwrap_or("");
                                    Some(if version.is_empty() {
                                        os.to_owned()
                                    } else {
                                        format!("{os} {version}")
                                    })
                                });
                                Node {
                                    id: n.id,
                                    parent: n.parent_id,
                                    role: n.role.as_str().into(),
                                    status: n.status.as_str().into(),
                                    last_seen: n.last_seen,
                                    os,
                                }
                            })
                            .collect(),
                    )
                }
                Err(e) => {
                    eprintln!("operator {}: {e}", request.op);
                    return failure(response.id, "internal", &e.to_string());
                }
            }
        }
        response
    }
}
#[cfg(unix)]
pub(super) use server::{bind, connection, PairingState};
