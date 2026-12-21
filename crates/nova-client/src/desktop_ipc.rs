//! Local desktop-controller IPC for the running daemon.
use nova_proto::{Envelope, Message, NodeDesktopCall, NodeDesktopResult};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{collections::HashMap, path::Path, sync::{Arc, Mutex}, time::Duration};
use tokio::sync::{mpsc, oneshot};

const MAX_REQUEST: u64 = 1024 * 1024;
const MAX_CALLS: usize = 64;
const TIMEOUT: Duration = Duration::from_secs(150);
type Pending = Arc<Mutex<HashMap<String, oneshot::Sender<NodeDesktopResult>>>>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request { caller: String, op: String, args: Value }

pub(crate) struct Broker {
    pending: Pending,
    #[cfg(unix)]
    listener: tokio::task::JoinHandle<()>,
    #[cfg(unix)]
    path: std::path::PathBuf,
}

impl Broker {
    #[cfg(unix)]
    pub(crate) fn start(dir: &Path, node: &str, outbound: mpsc::Sender<Envelope>, online: tokio::sync::watch::Receiver<bool>) -> Result<Self, String> {
        use std::os::unix::fs::{FileTypeExt, PermissionsExt};
        let path = dir.join("desktop.sock");
        // PairingClient owns the state-directory lock for the whole daemon lifetime.
        match std::fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.file_type().is_socket() => std::fs::remove_file(&path).map_err(|e| e.to_string())?,
            Ok(_) => return Err("desktop IPC path exists and is not a socket".into()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {},
            Err(e) => return Err(e.to_string()),
        }
        let socket = tokio::net::UnixListener::bind(&path).map_err(|e| e.to_string())?;
        if let Err(e) = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)) {
            let _ = std::fs::remove_file(&path);
            return Err(e.to_string());
        }
        let pending: Pending = Arc::new(Mutex::new(HashMap::new()));
        let tasks_pending = pending.clone();
        let node = node.to_owned();
        let listener = tokio::spawn(async move {
            let permits = Arc::new(tokio::sync::Semaphore::new(MAX_CALLS));
            loop {
                let (stream, _) = match socket.accept().await { Ok(v) => v, Err(e) => { eprintln!("desktop IPC accept: {e}"); break; } };
                let Ok(permit) = permits.clone().try_acquire_owned() else { continue };
                let pending = tasks_pending.clone();
                let outbound = outbound.clone();
                let online = online.clone();
                let node = node.clone();
                tokio::spawn(async move { let _permit = permit; serve_one(stream, node, outbound, online, pending).await; });
            }
        });
        Ok(Self { pending, listener, path })
    }

    #[cfg(windows)]
    pub(crate) fn start(_dir: &Path, _node: &str, _outbound: mpsc::Sender<Envelope>, _online: tokio::sync::watch::Receiver<bool>) -> Result<Self, String> {
        Err("desktop IPC is not yet supported on Windows".into())
    }

    pub(crate) fn deliver(&self, result: NodeDesktopResult) {
        if let Some(sender) = self.pending.lock().unwrap().remove(&result.call_id) { let _ = sender.send(result); }
    }

    pub(crate) fn disconnect(&self) { self.pending.lock().unwrap().clear(); }

    pub(crate) fn contains(&self, id: &str) -> bool { self.pending.lock().unwrap().contains_key(id) }
}

impl Drop for Broker {
    fn drop(&mut self) {
        self.disconnect();
        #[cfg(unix)] {
            self.listener.abort();
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

#[cfg(unix)]
async fn serve_one(stream: tokio::net::UnixStream, node: String, outbound: mpsc::Sender<Envelope>, online: tokio::sync::watch::Receiver<bool>, pending: Pending) {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    let (read, mut write) = stream.into_split();
    let mut line = Vec::new();
    let read = BufReader::new(read);
    let response = match tokio::time::timeout(TIMEOUT, read.take(MAX_REQUEST + 1).read_until(b'\n', &mut line)).await {
        Ok(Ok(_)) if line.len() as u64 <= MAX_REQUEST && line.last() == Some(&b'\n') => {
            match serde_json::from_slice::<Request>(&line) {
                Ok(request) => forward(request, &node, outbound, online, pending).await,
                Err(_) => json!({"ok":false,"error":{"code":"invalid","message":"invalid desktop IPC request"}}),
            }
        }
        _ => json!({"ok":false,"error":{"code":"invalid","message":"invalid desktop IPC request"}}),
    };
    if let Ok(mut bytes) = serde_json::to_vec(&response) {
        bytes.push(b'\n');
        let _ = tokio::time::timeout(TIMEOUT, write.write_all(&bytes)).await;
    }
}

#[cfg(unix)]
async fn forward(request: Request, node: &str, outbound: mpsc::Sender<Envelope>, online: tokio::sync::watch::Receiver<bool>, pending: Pending) -> Value {
    let failure = |code: &str, message: &str| json!({"ok":false,"error":{"code":code,"message":message}});
    if !*online.borrow() { return failure("offline", "core is offline"); }
    let mut random = [0u8; 16];
    if aws_lc_rs::rand::fill(&mut random).is_err() { return failure("internal", "call id generation failed"); }
    let id: String = random.iter().map(|b| format!("{b:02x}")).collect();
    let call = NodeDesktopCall { call_id: id.clone(), caller: request.caller, op: request.op, args: request.args };
    let envelope = Envelope::new(id.clone(), node, None, Message::NodeDesktopCall(call));
    if envelope.refusal().is_some() { return failure("invalid", "invalid desktop IPC request"); }
    let (tx, rx) = oneshot::channel();
    {
        let mut calls = pending.lock().unwrap();
        if calls.len() >= MAX_CALLS || calls.contains_key(&id) { return failure("busy", "too many desktop calls"); }
        calls.insert(id.clone(), tx);
    }
    if !*online.borrow() || outbound.try_send(envelope).is_err() {
        pending.lock().unwrap().remove(&id);
        return failure("offline", "core is offline or busy");
    }
    let result = tokio::time::timeout(TIMEOUT, rx).await;
    pending.lock().unwrap().remove(&id);
    match result {
        Ok(Ok(result)) if result.ok => json!({"ok":true,"result":result.result}),
        Ok(Ok(result)) => json!({"ok":false,"error":result.error}),
        Ok(Err(_)) => failure("offline", "core disconnected"),
        Err(_) => failure("timeout", "desktop call timed out"),
    }
}
