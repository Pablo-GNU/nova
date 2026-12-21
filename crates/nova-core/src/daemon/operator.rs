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
    Desktop,
    Inventory,
    Session,
    Attention,
    #[serde(rename = "brain.ask")]
    BrainAsk,
    #[serde(rename = "speech")]
    Speech,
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
        daemon::serve::{broadcast_desktop, dispatch, now, Shared},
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

    pub(crate) struct DesktopState {
        sessions: crate::services::desktop::DesktopSessions,
        ack_timeout: std::time::Duration,
        waiters: std::collections::HashMap<u64, tokio::sync::oneshot::Sender<crate::services::desktop::Event>>,
        opening: std::collections::HashMap<u64, (u64, Option<nova_proto::DesktopCloseReason>)>,
        attention: std::collections::HashMap<u64, i64>,
    }

    impl Default for DesktopState {
        fn default() -> Self {
            Self { sessions: Default::default(), ack_timeout: std::time::Duration::from_secs(30), waiters: Default::default(), opening: Default::default(), attention: Default::default() }
        }
    }

    impl DesktopState {
        pub(crate) fn set_ack_timeout(&mut self, timeout: std::time::Duration) { assert!(!timeout.is_zero()); self.ack_timeout = timeout; }
        pub(crate) fn snapshot(&self) -> nova_proto::ControlDesktopChanged { self.sessions.snapshot() }
        pub(crate) fn set_idle_limit(&mut self, idle: std::time::Duration) { self.sessions.set_idle_limit(idle); }
        pub(crate) fn set_pending_limit(&mut self, pending: std::time::Duration) { self.sessions.set_pending_limit(pending); }
    }

    fn desktop_attention_create(shared: &Shared, request_id: u64, node: &str, controller: &str) -> storage::Result<i64> {
        let guard = shared.lock().map_err(|_| storage::Error::InvalidState("serve lock poisoned".into()))?;
        let at = now();
        let text = format!("{controller} pide control remoto de {node}");
        let item = storage::Attention { id: 0, node: node.into(), session: format!("nova.desktop:{request_id}"), kind: "needs_you".into(), title: "Control remoto solicitado".into(), cwd: crate::services::attention::DESKTOP_REQUEST_MARKER.into(), detail: Some(text), question_id: Some(crate::services::attention::DESKTOP_REQUEST_MARKER.into()), options: Some(vec!["Permitir".into(), "Rechazar".into()]), since: at, created_at: at, updated_at: at, resolved_at: None, resolution: None };
        let (item, _) = guard.0.upsert_attention(&item)?;
        crate::services::attention::broadcast_change(&guard.0, &guard.8, Some(&item), vec![]);
        Ok(item.id)
    }

    fn desktop_attention_resolve(shared: &Shared, state: &mut DesktopState, request_id: u64) {
        if let Some(id) = state.attention.remove(&request_id) {
            if let Err(error) = crate::services::attention::resolve(shared, &crate::services::Actor::Core, id, None) {
                if error.code != "invalid" { eprintln!("desktop attention resolve {id}: {}", error.message); }
            }
        }
    }

    fn desktop_changed(shared: &Shared, state: &DesktopState) {
        broadcast_desktop(shared, Message::ControlDesktopChanged(state.sessions.snapshot()));
    }

    struct PendingDesktop {
        state: Arc<Mutex<DesktopState>>,
        shared: Shared,
        id: u64,
    }
    impl Drop for PendingDesktop {
        fn drop(&mut self) {
            if let Ok(mut state) = self.state.lock() {
                if state.waiters.remove(&self.id).is_some() {
                    if state.sessions.answer(self.id, false, std::time::Instant::now()).is_ok() { desktop_changed(&self.shared, &state); }
                }
                desktop_attention_resolve(&self.shared, &mut state, self.id);
                state.opening.retain(|_, (request_id, _)| *request_id != self.id);
            }
        }
    }

    struct RunningDesktopExec {
        state: Arc<Mutex<DesktopState>>,
        node: String,
        session: u64,
    }
    impl Drop for RunningDesktopExec {
        fn drop(&mut self) {
            if let Ok(mut state) = self.state.lock() {
                state.sessions.end_exec(&self.node, self.session, std::time::Instant::now());
            }
        }
    }

    struct AcceptedDesktop {
        state: Arc<Mutex<DesktopState>>,
        shared: Shared,
        node: String,
        token: Option<String>,
    }
    impl Drop for AcceptedDesktop {
        fn drop(&mut self) {
            if let Some(token) = self.token.take() {
                if let Ok(mut state) = self.state.lock() {
                    if state.sessions.close(&self.node, Some(&token), std::time::Instant::now()).is_ok() { desktop_changed(&self.shared, &state); }
                }
            }
        }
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
        brain_status: watch::Receiver<crate::brain::supervisor::BrainStatus>,
        brain_override: Arc<Mutex<Option<crate::brain::client::BrainClient>>>,
        speech: Arc<crate::services::speech::SpeechService>,
        desktop: Arc<Mutex<DesktopState>>,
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
                    if op == Some(Op::Speech) {
                        speech_request(value, &speech, &mut writer, &mut shutdown).await;
                        break;
                    }
                    if op == Some(Op::BrainAsk) {
                        let client = brain_override
                            .lock()
                            .unwrap()
                            .clone()
                            .or_else(|| brain.borrow().clone());
                        let status = *brain_status.borrow();
                        brain_ask(value, &shared, &mut writer, &mut shutdown, client, status).await;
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
                    if op == Some(Op::Desktop) {
                        desktop_request(value, &shared, &desktop, &mut writer, &mut shutdown).await;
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

    fn audit_desktop(shared: &Shared, request: &Value, action: &str, node: Option<&str>, params: Value) -> storage::Result<()> {
        audit_desktop_outcome(shared, request, action, node, params, "ok")
    }

    fn audit_desktop_outcome(shared: &Shared, request: &Value, action: &str, node: Option<&str>, params: Value, outcome: &str) -> storage::Result<()> {
        let guard = shared.lock().map_err(|_| storage::Error::InvalidState("serve lock poisoned".into()))?;
        guard.0.append_audit(&storage::NewAuditEntry { ts: now(), actor: request["actor"].as_str().unwrap_or("operator").into(), action: format!("desktop.{action}"), target_node: node.map(str::to_owned), params_json: params.to_string(), outcome: outcome.into() })?;
        Ok(())
    }

    fn summarize_desktop(value: &Value) -> Value {
        use sha2::{Digest, Sha256};
        match value {
            Value::String(text) => { let hash = format!("{:x}", Sha256::digest(text.as_bytes())); serde_json::json!({"sha256": &hash[..16], "chars":text.chars().count()}) }
            Value::Array(values) => Value::Array(values.iter().map(summarize_desktop).collect()),
            Value::Object(values) => Value::Object(values.iter().filter(|(key, _)| key.as_str() != "token").map(|(key, value)| (key.clone(), summarize_desktop(value))).collect()),
            _ => value.clone(),
        }
    }

    pub(crate) fn desktop_answer(request: &Value, shared: &Shared, desktop: &Arc<Mutex<DesktopState>>) -> Value {
        use crate::services::desktop::{Error, Event};
        use std::time::Instant;
        let id = request.get("id").cloned().unwrap_or(Value::Null);
        let failure = |code: &str, message: &str| serde_json::json!({"id":id,"ok":false,"error":{"code":code,"message":message}});
        let response = if let (Some(request_id), Some(accept)) = (request["request_id"].as_u64(), request["accept"].as_bool()) {
            match desktop.lock() {
                Ok(mut state) => match state.sessions.answer(request_id, accept, Instant::now()) {
                    Ok(event) => {
                        desktop_attention_resolve(shared, &mut state, request_id);
                        desktop_changed(shared, &state);
                        if matches!(event, Event::TimedOut { .. }) {
                            if let Some(waiter) = state.waiters.remove(&request_id) { let _ = waiter.send(event); }
                            failure("timed_out", "desktop request timed out")
                        } else if let Some(waiter) = state.waiters.remove(&request_id) {
                            if let Event::Accepted { session_id, .. } = &event { state.opening.insert(*session_id, (request_id, None)); }
                            match waiter.send(event) {
                                Ok(()) => serde_json::json!({"id":id,"ok":true}),
                                Err(Event::Accepted { node, token, session_id, .. }) => { state.opening.remove(&session_id); let _ = state.sessions.close(&node, Some(&token), Instant::now()); desktop_changed(shared, &state); failure("no_request", "requester disconnected") },
                                Err(_) => failure("no_request", "requester disconnected"),
                            }
                        } else { failure("no_request", "request not found") }
                    }
                    Err(Error::NoRequest) => failure("no_request", "request not found"),
                    Err(_) => failure("internal", "answer failed"),
                },
                Err(_) => failure("internal", "desktop state unavailable"),
            }
        } else { failure("invalid", "missing request_id or accept") };
        let outcome = if response["ok"] == true { Some("ok") } else if response["error"]["code"] == "timed_out" { Some("timed_out") } else { None };
        if let Some(outcome) = outcome {
            if let Err(error) = audit_desktop_outcome(shared, request, "answer", None, serde_json::json!({"request_id":request["request_id"],"accept":request["accept"]}), outcome) { eprintln!("desktop answer audit: {error}"); }
        }
        response
    }

    pub(crate) fn desktop_attention_answer(shared: &Shared, desktop: &Arc<Mutex<DesktopState>>, actor: &crate::services::Actor, id: i64, value: &str) -> Option<Result<(), crate::services::ServiceError>> {
        use crate::services::ServiceError;
        let invalid = |message: &str| ServiceError { code: "invalid".into(), message: message.into() };
        let item = match shared.lock() {
            Ok(guard) => match guard.0.get_attention(id) { Ok(item) => item, Err(_) => return None },
            Err(_) => return Some(Err(ServiceError { code: "internal".into(), message: "store unavailable".into() })),
        };
        let legacy = item.cwd.is_empty() && item.title == "Control remoto solicitado" && item.question_id.is_none();
        if item.kind != "needs_you" || !(item.cwd == crate::services::attention::DESKTOP_REQUEST_MARKER || legacy) { return None; }
        let request_id = match item.session.strip_prefix("nova.desktop:").and_then(|id| id.parse::<u64>().ok()) { Some(id) => id, None => return Some(Err(invalid("Esta solicitud ya no está pendiente"))) };
        if item.resolved_at.is_some() { return Some(Err(invalid("Esta solicitud ya no está pendiente"))); }
        let accept = match value.trim().to_lowercase().as_str() {
            "sí" | "si" | "permitir" | "acepto" | "hazlo" | "ok" | "yes" | "y" | "allow" | "accept" => true,
            "no" | "rechazar" | "deniego" | "n" | "deny" | "reject" => false,
            _ => return Some(Err(invalid("Responde Permitir o Rechazar"))),
        };
        let result = desktop_answer(&serde_json::json!({"actor":actor.as_audit(),"request_id":request_id,"accept":accept}), shared, desktop);
        Some(if result["ok"] == true { Ok(()) } else {
            match result["error"]["code"].as_str() {
                Some("no_request" | "timed_out") => Err(invalid("Esta solicitud ya no está pendiente")),
                _ => Err(ServiceError { code: result["error"]["code"].as_str().unwrap_or("internal").into(), message: result["error"]["message"].as_str().unwrap_or("desktop answer failed").into() }),
            }
        })
    }

    async fn desktop_request(request: Value, shared: &Shared, desktop: &Arc<Mutex<DesktopState>>, writer: &mut tokio::net::unix::OwnedWriteHalf, shutdown: &mut watch::Receiver<bool>) {
        use crate::services::desktop::{Error, Event};
        use std::time::{Duration, Instant};
        let id = request.get("id").cloned().unwrap_or(Value::Null);
        let failure = |code: &str, message: &str| serde_json::json!({"id":id,"ok":false,"error":{"code":code,"message":message}});
        let action = request["action"].as_str().unwrap_or("");
        if action == "list" {
            let response = match desktop.lock() {
                Ok(state) => {
                    let (pending, sessions) = state.sessions.list();
                    serde_json::json!({"id":id,"ok":true,"pending":pending.into_iter().map(|(node, request_id)| serde_json::json!({"node":node,"request_id":request_id})).collect::<Vec<_>>(),"sessions":sessions.into_iter().map(|(node, session_id)| serde_json::json!({"node":node,"session_id":session_id})).collect::<Vec<_>>()})
                }
                Err(_) => failure("internal", "desktop state unavailable"),
            };
            let _ = write_json(writer, &response).await;
            return;
        }
        if action == "answer" {
            let response = if request["actor"] == "mcp" {
                failure("forbidden", "automated requesters cannot answer desktop requests")
            } else {
                desktop_answer(&request, shared, desktop)
            };
            let _ = write_json(writer, &response).await;
            return;
        }
        if action == "act" {
            desktop_act(&request, shared, desktop, writer, shutdown).await;
            return;
        }
        if matches!(action, "close" | "stop") {
            desktop_close(&request, shared, desktop, writer, shutdown).await;
            return;
        }
        let Some(node) = request["node"].as_str().filter(|n| !n.is_empty()).filter(|_| action == "open") else {
            let _ = write_json(writer, &failure("unsupported", "desktop control unavailable")).await;
            return;
        };
        let check = match shared.lock() {
            Ok(guard) => match guard.0.get_node(node) {
                Err(storage::Error::NotFound { .. }) => Some(failure("not_found", &format!("node not found: {node}"))),
                Err(_) => Some(failure("internal", "store unavailable")),
                Ok(target) if target.status != NodeStatus::Online => Some(failure("offline", "node is offline")),
                Ok(target) => {
                    if let Some(session) = guard.1.get(node).filter(|session| !session.sender.is_closed()) {
                        if session.screen.is_none() { Some(failure("no_screen", "node has no screen")) } else { None }
                    } else if target.parent_id.as_deref().and_then(|parent| guard.1.get(parent)).is_some_and(|session| !session.sender.is_closed()) {
                        Some(failure("no_screen", "node has no screen"))
                    } else {
                        Some(failure("offline", "node is offline"))
                    }
                }
            },
            Err(_) => Some(failure("internal", "store unavailable")),
        };
        if let Some(response) = check { let _ = write_json(writer, &response).await; return; }
        let pending = match desktop.lock() {
            Ok(mut state) => match state.sessions.request(node, request["controller"].as_str().unwrap_or("operator"), request["actor"].as_str().unwrap_or("operator"), Instant::now()) {
                Ok((request_id, event)) => {
                    let Event::Requested { node, controller_label, .. } = event else { unreachable!() };
                    match desktop_attention_create(shared, request_id, &node, &controller_label) {
                        Ok(id) => {
                            state.attention.insert(request_id, id);
                            broadcast_desktop(shared, Message::ControlDesktopRequest(nova_proto::ControlDesktopRequest { request_id, node, controller: controller_label }));
                            desktop_changed(shared, &state);
                            let (tx, rx) = tokio::sync::oneshot::channel();
                            state.waiters.insert(request_id, tx);
                            Ok((request_id, rx, state.sessions.pending_limit()))
                        }
                        Err(error) => { eprintln!("desktop attention create: {error}"); let _ = state.sessions.answer(request_id, false, Instant::now()); Err(failure("internal", "desktop attention unavailable")) }
                    }
                }
                Err(Error::Busy) => Err(failure("busy", "desktop session already exists")),
                Err(_) => Err(failure("internal", "desktop request failed")),
            },
            Err(_) => Err(failure("internal", "desktop state unavailable")),
        };
        let (request_id, rx, pending_limit) = match pending { Ok(pending) => pending, Err(response) => { let _ = write_json(writer, &response).await; return; } };
        let _pending = PendingDesktop { state: desktop.clone(), shared: shared.clone(), id: request_id };
        if let Err(error) = audit_desktop(shared, &request, "request", Some(node), serde_json::json!({"request_id":request_id,"controller":summarize_desktop(&request["controller"])})) {
            eprintln!("desktop request audit: {error}");
            let _ = write_json(writer, &failure("internal", "desktop audit unavailable")).await;
            return;
        }
        let event = tokio::select! {
            _ = shutdown.changed() => return,
            result = tokio::time::timeout(pending_limit, rx) => result,
        };
        if matches!(&event, Err(_) | Ok(Err(_))) {
            if let Ok(mut state) = desktop.lock() { desktop_attention_resolve(shared, &mut state, request_id); }
        }
        let response = match event {
            Ok(Ok(Event::Accepted { token, session_id, .. })) => {
                let mut accepted = AcceptedDesktop { state: desktop.clone(), shared: shared.clone(), node: node.into(), token: Some(token) };
                if let Err(error) = audit_desktop(shared, &request, "open", Some(node), serde_json::json!({"session_id":session_id})) {
                    eprintln!("desktop open audit: {error}");
                    let _ = write_json(writer, &failure("internal", "desktop audit unavailable")).await;
                    return;
                }
                let mut random = [0u8; 16];
                if getrandom::fill(&mut random).is_err() {
                    failure("internal", "task id generation failed")
                } else {
                    let task_id: String = random.iter().map(|b| format!("{b:02x}")).collect();
                    let session = session_id.to_string();
                    let controller: String = request["controller"].as_str().unwrap_or("operator").chars().take(200).collect();
                    let envelope = Envelope::new(task_id.clone(), node.to_owned(), None, Message::DesktopOpen(nova_proto::DesktopOpen { session: session.clone(), controller, purple_border: true }));
                    let dispatched = tokio::select! {
                        _ = shutdown.changed() => return,
                        result = dispatch(shared, DispatchRequest { task_id, node_id: node.into(), kind: "desktop.open".into(), request_json: serde_json::to_string(&envelope).expect("serialize envelope"), queue_ttl_secs: None }, envelope, request["actor"].as_str().unwrap_or("operator")) => result,
                    };
                    match dispatched {
                        Ok(result) => match (result.outcome, result.subscriber) {
                            (Dispatch::Rejected { code, message }, _) => serde_json::json!({"id":id,"ok":false,"error":{"code":code,"message":message}}),
                            (Dispatch::Deliver(_), Some(mut subscriber)) => {
                                let ack_timeout = desktop.lock().map(|state| state.ack_timeout).unwrap_or(Duration::from_secs(30));
                                let received = tokio::select! {
                                    _ = shutdown.changed() => None,
                                    result = tokio::time::timeout(ack_timeout, subscriber.recv()) => Some(result),
                                };
                                if received.is_none() || matches!(received, Some(Err(_))) {
                                    // Shutdown must not cancel the best-effort close before it is dispatched.
                                    let (_close_tx, mut close_shutdown) = watch::channel(false);
                                    let close = dispatch_desktop_close(shared, node, session_id, nova_proto::DesktopCloseReason::Done, request["actor"].as_str().unwrap_or("operator"), &mut close_shutdown);
                                    if !matches!(tokio::time::timeout(Duration::from_secs(2), close).await, Ok(Ok(()))) {
                                        eprintln!("desktop open cleanup close {node} failed or timed out");
                                    }
                                    if received.is_none() { return; }
                                }
                                match received.expect("shutdown handled above") {
                                    Ok(Some(envelope)) => match envelope.message {
                                        Message::DesktopResult(result) if result.session == session && result.ok => {
                                            let stopped = desktop.lock().map_err(|_| ()).map(|mut state| {
                                                let reason = state.opening.remove(&session_id).and_then(|(_, reason)| reason);
                                                if state.sessions.is_active(node, session_id, Instant::now()) { None } else { Some(reason.unwrap_or(nova_proto::DesktopCloseReason::Expired)) }
                                            });
                                            match stopped {
                                                Ok(Some(reason)) => {
                                                    accepted.token.take();
                                                    let shared = shared.clone();
                                                    let node = node.to_owned();
                                                    let actor = request["actor"].as_str().unwrap_or("operator").to_owned();
                                                    let mut shutdown = shutdown.clone();
                                                    tokio::spawn(async move {
                                                        if let Err(error) = dispatch_desktop_close(&shared, &node, session_id, reason, &actor, &mut shutdown).await { eprintln!("desktop stopped open close {node}: {error}"); }
                                                    });
                                                    let _ = write_json(writer, &failure("stopped", "desktop session stopped")).await;
                                                    return;
                                                }
                                                Err(_) => {
                                                    let _ = write_json(writer, &failure("internal", "desktop state unavailable")).await;
                                                    return;
                                                }
                                                Ok(None) => {}
                                            }
                                            if let Ok(state) = desktop.lock() { desktop_changed(shared, &state); }
                                            let response = serde_json::json!({"id":id,"ok":true,"token":accepted.token.as_deref().unwrap()});
                                            if write_json(writer, &response).await.is_ok() {
                                                accepted.token.take();
                                            } else {
                                                if let Some(token) = accepted.token.take() {
                                                    if let Ok(mut state) = desktop.lock() { let _ = state.sessions.close(node, Some(&token), Instant::now()); desktop_changed(shared, &state); }
                                                }
                                                let _ = dispatch_desktop_close(shared, node, session_id, nova_proto::DesktopCloseReason::Done, request["actor"].as_str().unwrap_or("operator"), shutdown).await;
                                            }
                                            return;
                                        },
                                        Message::Error(error) => serde_json::json!({"id":id,"ok":false,"error":{"code":error.code,"message":error.message}}),
                                        _ => failure("internal", "invalid desktop open result"),
                                    },
                                    Err(_) => failure("timeout", "desktop open timed out"),
                                    _ => failure("internal", "desktop subscriber closed"),
                                }
                            }
                            _ => failure("offline", "node is offline"),
                        },
                        Err(_) => failure("internal", "desktop dispatch failed"),
                    }
                }
            },
            Ok(Ok(Event::Denied { .. })) => failure("denied", "desktop request denied"),
            Ok(Ok(Event::TimedOut { .. })) | Err(_) => failure("timed_out", "desktop request timed out"),
            _ => failure("internal", "desktop request interrupted"),
        };
        let _ = write_json(writer, &response).await;
    }

    pub(crate) async fn desktop_expiry_worker(shared: Shared, desktop: Arc<Mutex<DesktopState>>, mut tick: watch::Receiver<std::time::Duration>, mut shutdown: watch::Receiver<bool>) {
        use crate::services::desktop::Event;
        let mut jobs = tokio::task::JoinSet::new();
        loop {
            let delay = *tick.borrow_and_update();
            tokio::select! {
                _ = shutdown.changed() => break,
                result = tick.changed() => if result.is_err() { break; },
                _ = tokio::time::sleep(delay) => {
                    let events = match desktop.lock() {
                        Ok(mut state) => {
                            let now = std::time::Instant::now();
                            let mut events = state.sessions.expire_pending(now);
                            events.extend(state.sessions.expire_idle(now));
                            if !events.is_empty() { desktop_changed(&shared, &state); }
                            for event in &events {
                                if let Event::Closed { session_id, .. } = event {
                                    if let Some((_, reason)) = state.opening.get_mut(session_id) { *reason = Some(nova_proto::DesktopCloseReason::Expired); }
                                }
                                if let Event::TimedOut { request_id, node } = event {
                                    desktop_attention_resolve(&shared, &mut state, *request_id);
                                    if let Some(waiter) = state.waiters.remove(request_id) { let _ = waiter.send(Event::TimedOut { request_id: *request_id, node: node.clone() }); }
                                }
                            }
                            events.into_iter().map(|event| { let opening = matches!(&event, Event::Closed { session_id, .. } if state.opening.contains_key(session_id)); (event, opening) }).collect::<Vec<_>>()
                        }
                        Err(error) => { eprintln!("desktop expiry state: {error}"); continue; }
                    };
                    for (event, opening) in events {
                        if let Event::Closed { node, session_id, .. } = event {
                            let shared = shared.clone();
                            let mut shutdown = shutdown.clone();
                            jobs.spawn(async move {
                                let audit = serde_json::json!({"actor":"core"});
                                if let Err(error) = audit_desktop(&shared, &audit, "expire", Some(&node), serde_json::json!({"session_id":session_id})) { eprintln!("desktop expiry audit: {error}"); }
                                if !opening { if let Err(error) = dispatch_desktop_close(&shared, &node, session_id, nova_proto::DesktopCloseReason::Expired, "core", &mut shutdown).await { eprintln!("desktop expiry close {node}: {error}"); } }
                            });
                        }
                    }
                }
                Some(_) = jobs.join_next(), if !jobs.is_empty() => {},
            }
        }
        while jobs.join_next().await.is_some() {}
    }

    async fn dispatch_desktop_close(shared: &Shared, node: &str, session_id: u64, reason: nova_proto::DesktopCloseReason, actor: &str, shutdown: &mut watch::Receiver<bool>) -> Result<(), &'static str> {
        let mut random = [0u8; 16];
        getrandom::fill(&mut random).map_err(|_| "internal")?;
        let task_id: String = random.iter().map(|b| format!("{b:02x}")).collect();
        let session = session_id.to_string();
        let envelope = Envelope::new(task_id.clone(), node.to_owned(), None, Message::DesktopClose(nova_proto::DesktopClose { session: session.clone(), reason }));
        let result = tokio::select! { _ = shutdown.changed() => return Err("shutdown"), result = dispatch(shared, DispatchRequest { task_id, node_id:node.into(), kind:"desktop.close".into(), request_json:serde_json::to_string(&envelope).expect("serialize envelope"), queue_ttl_secs:None }, envelope, actor) => result.map_err(|_| "internal")? };
        let mut subscriber = match (result.outcome, result.subscriber) { (Dispatch::Deliver(_), Some(rx)) => rx, _ => return Err("offline") };
        let received = tokio::select! { _ = shutdown.changed() => return Err("shutdown"), result = tokio::time::timeout(std::time::Duration::from_secs(30), subscriber.recv()) => result };
        match received { Ok(Some(envelope)) if matches!(envelope.message, Message::DesktopResult(ref result) if result.session == session && result.ok) => Ok(()), Err(_) => Err("timeout"), _ => Err("internal") }
    }

    pub(crate) fn desktop_stop(request: &Value, shared: &Shared, desktop: &Arc<Mutex<DesktopState>>, shutdown: &watch::Receiver<bool>) -> Value {
        use crate::services::desktop::Event;
        let id = request.get("id").cloned().unwrap_or(Value::Null);
        let fail = |code: &str, message: &str| serde_json::json!({"id":id,"ok":false,"error":{"code":code,"message":message}});
        let node = request["node"].as_str().filter(|n| !n.is_empty());
        if request.get("node").is_some_and(|v| !v.is_null() && node.is_none()) { return fail("invalid", "invalid node"); }
        let events = match desktop.lock() {
            Ok(mut state) => {
                let events = state.sessions.emergency_stop(node);
                for event in &events {
                    if let Event::Closed { session_id, .. } = event {
                        if let Some((_, reason)) = state.opening.get_mut(session_id) { *reason = Some(nova_proto::DesktopCloseReason::EmergencyStop); }
                    }
                    if let Event::Denied { request_id, node } = event {
                        desktop_attention_resolve(shared, &mut state, *request_id);
                        if let Some(waiter) = state.waiters.remove(request_id) { let _ = waiter.send(Event::Denied { node: node.clone(), request_id: *request_id }); }
                    }
                }
                if !events.is_empty() { desktop_changed(shared, &state); }
                events.into_iter().filter(|event| !matches!(event, Event::Closed { session_id, .. } if state.opening.contains_key(session_id))).collect::<Vec<_>>()
            }
            Err(_) => return fail("internal", "desktop state unavailable"),
        };
        for event in events {
            if let Event::Closed { node, session_id, .. } = event {
                let shared = shared.clone(); let mut shutdown = shutdown.clone();
                let actor = request["actor"].as_str().unwrap_or("operator").to_owned();
                tokio::spawn(async move {
                    match tokio::time::timeout(std::time::Duration::from_secs(2), dispatch_desktop_close(&shared, &node, session_id, nova_proto::DesktopCloseReason::EmergencyStop, &actor, &mut shutdown)).await {
                        Ok(Ok(())) => {}, Ok(Err(error)) => eprintln!("desktop emergency close {node}: {error}"), Err(_) => eprintln!("desktop emergency close {node}: timeout"),
                    }
                });
            }
        }
        if let Err(error) = audit_desktop(shared, request, "stop", node, serde_json::json!({})) { eprintln!("desktop stop audit: {error}"); }
        serde_json::json!({"id":id,"ok":true})
    }

    async fn desktop_close(request: &Value, shared: &Shared, desktop: &Arc<Mutex<DesktopState>>, writer: &mut tokio::net::unix::OwnedWriteHalf, shutdown: &mut watch::Receiver<bool>) {
        use crate::services::desktop::{Error, Event};
        let id = request.get("id").cloned().unwrap_or(Value::Null);
        let fail = |code: &str, message: &str| serde_json::json!({"id":id,"ok":false,"error":{"code":code,"message":message}});
        let action = request["action"].as_str().unwrap_or("");
        let node = request["node"].as_str().filter(|n| !n.is_empty());
        if action == "stop" { let response = desktop_stop(request, shared, desktop, shutdown); let _ = write_json(writer, &response).await; return; }
        if node.is_none() { let _ = write_json(writer, &fail("invalid", "missing node")).await; return; }
        let events = desktop.lock().map_err(|_| ()).map(|mut state| {
            let result = state.sessions.close(node.unwrap(), request["token"].as_str(), std::time::Instant::now()).map(|event| vec![event]);
            if result.is_ok() { desktop_changed(shared, &state); }
            result
        });
        let events = match events {
            Ok(Ok(events)) => events,
            Ok(Err(Error::Forbidden)) => { let _ = write_json(writer, &fail("forbidden", "invalid token")).await; return; }
            Ok(Err(Error::NoSession)) => { let _ = write_json(writer, &fail("no_session", "no active session")).await; return; }
            _ => { let _ = write_json(writer, &fail("internal", "desktop state unavailable")).await; return; }
        };
        let mut failure = None;
        for event in events {
            if let Event::Closed { node, session_id, reason } = event {
                let reason = match reason { crate::services::desktop::CloseReason::Done => nova_proto::DesktopCloseReason::Done, crate::services::desktop::CloseReason::EmergencyStop => nova_proto::DesktopCloseReason::EmergencyStop, crate::services::desktop::CloseReason::Expired => nova_proto::DesktopCloseReason::Expired };
                if let Err(code) = dispatch_desktop_close(shared, &node, session_id, reason, request["actor"].as_str().unwrap_or("operator"), shutdown).await { failure = Some(code); }
            }
        }
        let response = match failure { Some(code) => fail(code, "desktop close failed"), None => serde_json::json!({"id":id,"ok":true}) };
        if let Err(error) = audit_desktop(shared, request, action, node, serde_json::json!({})) { eprintln!("desktop {action} audit: {error}"); }
        let _ = write_json(writer, &response).await;
    }

    fn desktop_action_timeout(exec_timeout: Option<u64>) -> std::time::Duration {
        std::time::Duration::from_secs(exec_timeout.map_or(60, |seconds| seconds.saturating_add(5)))
    }

    #[test]
    fn desktop_exec_deadline_honors_resolved_timeout() {
        use std::time::Duration;
        assert_eq!(desktop_action_timeout(Some(120)), Duration::from_secs(125));
        assert_eq!(desktop_action_timeout(Some(3600)), Duration::from_secs(3605));
        assert_eq!(desktop_action_timeout(Some(60)), Duration::from_secs(65));
        assert_eq!(desktop_action_timeout(None), Duration::from_secs(60));
    }

    async fn desktop_act(request: &Value, shared: &Shared, desktop: &Arc<Mutex<DesktopState>>, writer: &mut tokio::net::unix::OwnedWriteHalf, shutdown: &mut watch::Receiver<bool>) {
        use crate::services::desktop::Error;
        use std::time::Instant;
        let id = request.get("id").cloned().unwrap_or(Value::Null);
        let fail = |code: &str, message: &str| serde_json::json!({"id":id,"ok":false,"error":{"code":code,"message":message}});
        let Some(node) = request["node"].as_str().filter(|node| !node.is_empty()) else { let _ = write_json(writer, &fail("invalid", "missing node")).await; return; };
        let kind = request["request"]["type"].as_str().unwrap_or("");
        let session = desktop.lock().map_err(|_| ()).map(|mut state| {
            let token = request["token"].as_str();
            if kind == "desktop.exec" { state.sessions.authorize_exec(node, token, Instant::now()) } else { state.sessions.authorize(node, token, Instant::now()) }
        });
        let session = match session {
            Ok(Ok(session)) => session.to_string(),
            Ok(Err(Error::Forbidden)) => { let _ = write_json(writer, &fail("forbidden", "invalid token")).await; return; }
            Ok(Err(Error::NoSession)) => { let _ = write_json(writer, &fail("no_session", "no active session")).await; return; }
            _ => { let _ = write_json(writer, &fail("internal", "authorization failed")).await; return; }
        };
        if !matches!(kind, "desktop.screenshot" | "desktop.pointer.move" | "desktop.pointer.click" | "desktop.pointer.scroll" | "desktop.key" | "desktop.type" | "desktop.launch" | "desktop.exec") {
            let _ = write_json(writer, &fail("invalid", "invalid desktop action")).await; return;
        }
        let Some(mut payload) = request["request"]["payload"].as_object().cloned() else { let _ = write_json(writer, &fail("invalid", "missing action payload")).await; return; };
        payload.insert("session".into(), Value::String(session.clone()));
        let mut random = [0u8; 16];
        if getrandom::fill(&mut random).is_err() { let _ = write_json(writer, &fail("internal", "task id generation failed")).await; return; }
        let task_id: String = random.iter().map(|b| format!("{b:02x}")).collect();
        let wire = serde_json::json!({"v":1,"id":task_id,"node":node,"type":kind,"ref":null,"payload":payload});
        let mut envelope = match nova_proto::decode_frame(&wire.to_string()) { Ok(envelope) => envelope, Err(_) => { let _ = write_json(writer, &fail("invalid", "invalid action payload")).await; return; } };
        // Match nova-client's default policy and clamp through the shared proto resolver.
        let mut exec_timeout = None;
        let output_limit = if let Message::DesktopExec(exec) = &mut envelope.message {
            let policy = nova_proto::NodeLimits { default_timeout_secs: 60, max_timeout_secs: 3600, default_max_output_bytes: 1_048_576, max_output_bytes: 16_777_216 };
            match exec.request.resolve_limits(&policy) {
                Ok(limits) => { exec_timeout = Some(limits.timeout_secs); exec.request.timeout_secs = Some(limits.timeout_secs); exec.request.max_output_bytes = Some(limits.max_output_bytes); limits.max_output_bytes }
                Err(_) => { let _ = write_json(writer, &fail("invalid", "invalid exec limits")).await; return; }
            }
        } else { 0 };
        let mut audit_payload = summarize_desktop(&request["request"]["payload"]);
        if kind == "desktop.type" {
            if let (Some(text), Some(payload)) = (request["request"]["payload"]["text"].as_str(), audit_payload.as_object_mut()) {
                payload.insert("text".into(), serde_json::json!({"chars": text.chars().count()}));
            }
        }
        if let Err(error) = audit_desktop(shared, request, "act", Some(node), serde_json::json!({"type":kind,"payload":audit_payload})) {
            eprintln!("desktop act audit: {error}");
            let _ = write_json(writer, &fail("internal", "desktop audit unavailable")).await;
            return;
        }
        let _running_exec = if kind == "desktop.exec" {
            let started = desktop.lock().map_err(|_| ()).and_then(|mut state| state.sessions.begin_exec(node, request["token"].as_str(), Instant::now()).map_err(|_| ()));
            match started {
                Ok(generation) if generation.to_string() == session => Some(RunningDesktopExec { state: desktop.clone(), node: node.into(), session: generation }),
                Ok(generation) => { if let Ok(mut state) = desktop.lock() { state.sessions.end_exec(node, generation, Instant::now()); } let _ = write_json(writer, &fail("no_session", "no active session")).await; return; }
                Err(_) => { let _ = write_json(writer, &fail("no_session", "no active session")).await; return; }
            }
        } else { None };
        let result = tokio::select! { _ = shutdown.changed() => return, result = dispatch(shared, DispatchRequest { task_id:task_id.clone(), node_id:node.into(), kind:kind.into(), request_json:serde_json::to_string(&envelope).expect("serialize envelope"), queue_ttl_secs:None }, envelope, request["actor"].as_str().unwrap_or("operator")) => result };
        let mut subscriber = match result {
            Ok(result) => match result.outcome {
                Dispatch::Rejected { code, message } => { let _ = write_json(writer, &serde_json::json!({"id":id,"ok":false,"error":{"code":code,"message":message}})).await; return; }
                Dispatch::Deliver(_) => match result.subscriber { Some(rx) => rx, None => { let _ = write_json(writer, &fail("internal", "subscriber unavailable")).await; return; } },
                _ => { let _ = write_json(writer, &fail("offline", "node is offline")).await; return; }
            },
            Err(_) => { let _ = write_json(writer, &fail("internal", "desktop dispatch failed")).await; return; }
        };
        let mut streams = Vec::new();
        let mut output_bytes = 0u64;
        let deadline = tokio::time::Instant::now() + desktop_action_timeout(exec_timeout);
        let response = loop {
            let received = tokio::select! { _ = shutdown.changed() => return, result = tokio::time::timeout_at(deadline, subscriber.recv()) => result };
            match received {
                Ok(Some(envelope)) => match envelope.message {
                    Message::DesktopResult(v) if v.session == session && kind != "desktop.exec" && kind != "desktop.screenshot" => break serde_json::json!({"id":id,"ok":v.ok,"result":v}),
                    Message::DesktopScreenshotResult(v) if v.session == session && kind == "desktop.screenshot" => break serde_json::json!({"id":id,"ok":true,"result":v}),
                    Message::DesktopExecStream(v) if v.session == session && kind == "desktop.exec" => {
                        let decoded = match STANDARD.decode(&v.stream.chunk) { Ok(bytes) => bytes, Err(_) => break fail("invalid", "invalid exec output") };
                        if decoded.is_empty() { continue; }
                        output_bytes = output_bytes.saturating_add(decoded.len() as u64);
                        if output_bytes > output_limit || streams.len() >= 4096 { break fail("output_limit", "desktop exec output limit exceeded"); }
                        streams.push(serde_json::json!(v));
                    },
                    Message::DesktopExecResult(v) if v.session == session && kind == "desktop.exec" => break serde_json::json!({"id":id,"ok":true,"result":v,"streams":streams}),
                    Message::Error(e) => break serde_json::json!({"id":id,"ok":false,"error":{"code":e.code,"message":e.message}}),
                    _ => break fail("internal", "invalid desktop result"),
                },
                Err(_) => break fail("timeout", "desktop action timed out"),
                _ => break fail("internal", "desktop subscriber closed"),
            }
        };
        let _ = write_json(writer, &response).await;
    }

    fn attention_request(request: &Value, shared: &Shared) -> Value {
        let id = request.get("id").cloned().unwrap_or(Value::Null);
        use crate::services::{attention, Actor, ServiceError};
        if shared.lock().is_err() {
            return serde_json::json!({"id":id,"ok":false,"error":{"code":"internal","message":"store unavailable"}});
        }
        let action = request["action"].as_str().unwrap_or("");
        let result: Result<Value, ServiceError> = (|| match action {
            "list" => {
                let all = match request.get("all") {
                    None => false,
                    Some(v) => v
                        .as_bool()
                        .ok_or_else(|| storage::Error::InvalidState("invalid all".into()))?,
                };
                let result = attention::list(shared, all)?;
                Ok(
                    serde_json::json!({"id":id,"ok":true,"items":result["items"],"counts":result["counts"]}),
                )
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
                let actor = Actor::from_operator(request["actor"].as_str());
                let resolution = if action == "resolve" {
                    "resolved"
                } else {
                    "dismissed"
                };
                let item = attention::update(shared, &actor, item_id, resolution, note)?;
                Ok(serde_json::json!({"id":id,"ok":true,"item":item}))
            }
            _ => Err(storage::Error::InvalidState("invalid attention action".into()).into()),
        })();
        match result {
            Ok(value) => value,
            Err(error) => {
                serde_json::json!({"id":id,"ok":false,"error":{"code":error.code,"message":error.message}})
            }
        }
    }

    fn read_speech_wav(path: &str) -> Result<crate::services::speech::Pcm, crate::services::ServiceError> {
        use std::{io::Read, os::unix::fs::OpenOptionsExt};
        let invalid = || crate::services::ServiceError { code: "invalid".into(), message: "invalid or oversized WAV (expected PCM16 mono 8–48 kHz, at most 30 seconds)".into() };
        const LIMIT: u64 = 3_000_000;
        let file = std::fs::OpenOptions::new().read(true).custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32).open(path).map_err(|_| invalid())?;
        let metadata = file.metadata().map_err(|_| invalid())?;
        if !metadata.is_file() || metadata.len() > LIMIT { return Err(invalid()); }
        let mut bytes = Vec::new();
        file.take(LIMIT + 1).read_to_end(&mut bytes).map_err(|_| invalid())?;
        if bytes.len() > LIMIT as usize || bytes.len() < 12 || &bytes[..4] != b"RIFF" || &bytes[8..12] != b"WAVE" { return Err(invalid()); }
        let riff_len = u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize;
        if riff_len.checked_add(8) != Some(bytes.len()) { return Err(invalid()); }
        let mut pos = 12usize;
        let mut rate = None;
        let mut data = None;
        while pos < bytes.len() {
            if bytes.len() - pos < 8 { return Err(invalid()); }
            let kind = &bytes[pos..pos+4];
            let len = u32::from_le_bytes(bytes[pos+4..pos+8].try_into().unwrap()) as usize;
            let start = pos + 8;
            let end = start.checked_add(len).filter(|&end| end <= bytes.len()).ok_or_else(invalid)?;
            if kind == b"fmt " {
                if rate.is_some() || len < 16 { return Err(invalid()); }
                let f = &bytes[start..end];
                let r = u32::from_le_bytes(f[4..8].try_into().unwrap());
                if u16::from_le_bytes([f[0], f[1]]) != 1 || u16::from_le_bytes([f[2], f[3]]) != 1 || !(8000..=48000).contains(&r) || u16::from_le_bytes([f[12], f[13]]) != 2 || u16::from_le_bytes([f[14], f[15]]) != 16 { return Err(invalid()); }
                rate = Some(r);
            } else if kind == b"data" {
                if data.is_some() || len % 2 != 0 { return Err(invalid()); }
                data = Some(&bytes[start..end]);
            }
            pos = end.checked_add(len % 2).filter(|&end| end <= bytes.len()).ok_or_else(invalid)?;
        }
        let rate = rate.ok_or_else(invalid)?;
        let data = data.ok_or_else(invalid)?;
        if data.len() > rate as usize * 30 * 2 { return Err(invalid()); }
        let samples: Vec<i16> = data.chunks_exact(2).map(|s| i16::from_le_bytes([s[0], s[1]])).collect();
        Ok(crate::services::speech::Pcm { rate: 16000, samples: crate::services::speech::resample::resample_s16(&samples, rate, 16000) })
    }

    async fn speech_request(
        request: Value,
        speech: &crate::services::speech::SpeechService,
        writer: &mut tokio::net::unix::OwnedWriteHalf,
        shutdown: &mut watch::Receiver<bool>,
    ) {
        use crate::services::ServiceError;
        let id = request.get("id").cloned().unwrap_or(Value::Null);
        let invalid = |message: &str| ServiceError { code: "invalid".into(), message: message.into() };
        let operation = async {
            let language = match request.get("language") { None | Some(Value::Null) => None, Some(Value::String(s)) if s == "es" || s == "en" => Some(s.as_str()), _ => return Err(invalid("invalid language")) };
            match request["action"].as_str() {
                Some("stt") => {
                    let path = request["path"].as_str().ok_or_else(|| invalid("missing path"))?;
                    let pcm = read_speech_wav(path)?;
                    let text = speech.stt.transcribe(&pcm, language).await?.text;
                    Ok(vec![serde_json::json!({"id":id,"event":"transcript","text":text})])
                }
                Some("tts") => {
                    let text = request["text"].as_str().ok_or_else(|| invalid("missing text"))?;
                    let voice = match request.get("voice") { None | Some(Value::Null) => None, Some(Value::String(s)) => Some(s.as_str()), _ => return Err(invalid("invalid voice")) };
                    let (tx, mut rx) = tokio::sync::mpsc::channel(4);
                    let synthesize = speech.tts.synthesize_stream(text, language, voice, tx);
                    tokio::pin!(synthesize);
                    let mut result = None;
                    loop {
                        tokio::select! {
                            biased;
                            chunk = rx.recv() => match chunk {
                                Some(pcm) => {
                                    if pcm.samples.is_empty() {
                                        write_json(writer, &serde_json::json!({"id":id,"event":"audio","rate":pcm.rate,"data":""})).await.map_err(|e| invalid(&e.to_string()))?;
                                    }
                                    for chunk in pcm.samples.chunks(1152) {
                                        let bytes: Vec<u8> = chunk.iter().flat_map(|s| s.to_le_bytes()).collect();
                                        write_json(writer, &serde_json::json!({"id":id,"event":"audio","rate":pcm.rate,"data":STANDARD.encode(bytes)})).await.map_err(|e| invalid(&e.to_string()))?;
                                    }
                                }
                                None => break,
                            },
                            done = &mut synthesize, if result.is_none() => { result = Some(done); }
                        }
                    }
                    result.expect("producer must finish before channel closes")?;
                    Ok(Vec::new())
                }
                _ => Err(invalid("invalid speech action")),
            }
        };
        let result = tokio::select! { _ = shutdown.changed() => return, result = operation => result };
        match result {
            Ok(events) => {
                for event in events { if write_json(writer, &event).await.is_err() { return; } }
                let _ = write_json(writer, &serde_json::json!({"id":id,"ok":true,"event":"done"})).await;
            }
            Err(error) => {
                eprintln!("operator speech id={} action={:?} code={}", id, request["action"].as_str().unwrap_or("<invalid>"), error.code);
                let _ = write_json(writer, &serde_json::json!({"id":id,"ok":false,"error":{"code":error.code,"message":error.message}})).await;
            }
        }
    }

    #[test]
    fn speech_action_log_escapes_newlines() {
        const CHILD: &str = "NOVA_SPEECH_ACTION_LOG_CHILD";
        if std::env::var_os(CHILD).is_some() {
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            runtime.block_on(async {
                let (stream, _peer) = UnixStream::pair().unwrap();
                let (_, mut writer) = stream.into_split();
                let (_tx, mut shutdown) = watch::channel(false);
                let speech = crate::services::speech::SpeechService::new(Default::default());
                speech_request(serde_json::json!({"id":1,"action":"bad\nforged"}), &speech, &mut writer, &mut shutdown).await;
            });
            return;
        }
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "daemon::operator::server::speech_action_log_escapes_newlines", "--nocapture"])
            .env(CHILD, "1").output().unwrap();
        assert!(output.status.success());
        assert_eq!(String::from_utf8(output.stderr).unwrap(), "operator speech id=1 action=\"bad\\nforged\" code=invalid\n");
    }

    async fn brain_ask(
        request: Value,
        shared: &Shared,
        writer: &mut tokio::net::unix::OwnedWriteHalf,
        shutdown: &mut watch::Receiver<bool>,
        client: Option<crate::brain::client::BrainClient>,
        status: crate::brain::supervisor::BrainStatus,
    ) {
        use crate::services::{
            brain::{self, BrainEvent},
            Actor,
        };
        let id = request.get("id").cloned().unwrap_or(Value::Null);
        let message = request["message"].as_str().unwrap_or("");
        let timeout = request
            .get("timeout_secs")
            .map(|value| value.as_u64().unwrap_or(0));
        let actor = Actor::from_operator(request["actor"].as_str());
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let (cancel_tx, cancel_rx) = tokio::sync::oneshot::channel();
        let ask = brain::ask(shared, client, status, &actor, message, timeout, tx, cancel_rx);
        tokio::pin!(ask);
        let mut cancel = Some(cancel_tx);
        let result = loop {
            tokio::select! {
                biased;
                _ = shutdown.changed(), if cancel.is_some() => { let _ = cancel.take().unwrap().send(()); }
                Some(event) = rx.recv(), if cancel.is_some() => {
                    let event = match event {
                        BrainEvent::Tool { name } => serde_json::json!({"id":id,"event":"tool","name":name}),
                        BrainEvent::Text { delta } => serde_json::json!({"id":id,"event":"text","delta":delta}),
                    };
                    if write_json(writer, &event).await.is_err() { let _ = cancel.take().unwrap().send(()); }
                }
                result = &mut ask => break result,
            }
        };
        while let Ok(event) = rx.try_recv() {
            let event = match event {
                BrainEvent::Tool { name } => {
                    serde_json::json!({"id":id,"event":"tool","name":name})
                }
                BrainEvent::Text { delta } => {
                    serde_json::json!({"id":id,"event":"text","delta":delta})
                }
            };
            let _ = write_json(writer, &event).await;
        }
        let response = match result {
            Ok(answer) => {
                serde_json::json!({"id":id,"ok":true,"event":"answer","text":answer.text,"aborted":answer.aborted})
            }
            Err(error) => {
                serde_json::json!({"id":id,"ok":false,"error":{"code":error.code,"message":error.message}})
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
        use crate::services::{sessions, Actor};
        let id = request.get("id").cloned().unwrap_or(Value::Null);
        let node = request["node"].as_str().unwrap_or("");
        let action = request["action"].as_str().unwrap_or("");
        let actor = Actor::from_operator(request["actor"].as_str());
        let result = tokio::select! {
            _ = shutdown.changed() => return,
            result = sessions::request(shared, &actor, node, action, &request) => result,
        };
        let response = match result {
            Ok(value) => serde_json::json!({"id":id,"ok":true,"result":value}),
            Err(error) => {
                serde_json::json!({"id":id,"ok":false,"error":{"code":error.code,"message":error.message}})
            }
        };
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
                    if let Some(control) = guard.7.get(&node_id) {
                        control.revoked.notify_one();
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
pub(super) use server::{bind, connection, desktop_answer, desktop_attention_answer, desktop_expiry_worker, desktop_stop, DesktopState, PairingState};
