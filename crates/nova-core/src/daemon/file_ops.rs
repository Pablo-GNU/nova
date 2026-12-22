use std::{path::Path, time::Duration};
use base64::{engine::general_purpose::STANDARD, Engine};
use nova_proto::{Envelope, FileChunk, FileDone, FilePartyKind, Message};
use crate::{runtime::{Dispatch, DispatchRequest}, services::file_store::FileStore};
use super::serve::{dispatch, Shared};

async fn request(shared: &Shared, node: &str, message: Message) -> Result<Message, String> {
    let mut random = [0u8; 16];
    getrandom::fill(&mut random).map_err(|e| e.to_string())?;
    let task_id: String = random.iter().map(|b| format!("{b:02x}")).collect();
    let kind = message.type_name().to_owned();
    let envelope = Envelope::new(task_id.clone(), node, None, message);
    let request = DispatchRequest { task_id, node_id:node.into(), kind, request_json:serde_json::to_string(&envelope).map_err(|e| e.to_string())?, queue_ttl_secs:None };
    let result = dispatch(shared, request, envelope, "core").await.map_err(|e| e.to_string())?;
    let mut subscriber = match (result.outcome, result.subscriber) { (Dispatch::Deliver(_), Some(rx)) => rx, _ => return Err("offline".into()) };
    match tokio::time::timeout(Duration::from_secs(30), subscriber.recv()).await {
        Ok(Some(reply)) => Ok(reply.message), Ok(None) => Err("offline".into()), Err(_) => Err("timeout".into()),
    }
}

struct PendingControl { shared: Shared, control: String, id: String, sender: tokio::sync::mpsc::Sender<Envelope> }
impl Drop for PendingControl {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.shared.lock() {
            if let Some(entry) = guard.7.get_mut(&self.control) {
                if entry.sender.same_channel(&self.sender) { entry.file_replies.remove(&self.id); }
            }
        }
    }
}

async fn control_request(shared: &Shared, control: &str, message: Message) -> Result<Message, String> {
    let mut random = [0u8; 16];
    getrandom::fill(&mut random).map_err(|e| e.to_string())?;
    let id: String = random.iter().map(|b| format!("{b:02x}")).collect();
    let (tx, rx) = tokio::sync::oneshot::channel();
    let sender = {
        let mut guard = shared.lock().map_err(|_| "storage unavailable".to_string())?;
        let entry = guard.7.get_mut(control).ok_or("offline")?;
        entry.file_replies.insert(id.clone(), tx);
        entry.sender.clone()
    };
    let _pending = PendingControl { shared: shared.clone(), control: control.into(), id: id.clone(), sender: sender.clone() };
    let envelope = Envelope::new(id, "core", None, message);
    tokio::time::timeout(Duration::from_secs(30), async {
        sender.send(envelope).await.map_err(|_| "offline".to_string())?;
        rx.await.map(|e| e.message).map_err(|_| "offline".to_string())
    }).await.map_err(|_| "timeout".to_string())?
}

async fn delivery_request(shared: &Shared, destination: &str, kind: FilePartyKind, message: Message) -> Result<Message, String> {
    match kind {
        FilePartyKind::Control => control_request(shared, destination, message).await,
        _ => request(shared, destination, message).await,
    }
}

struct DeliveryError { message: String, permanent: bool }
impl From<String> for DeliveryError {
    fn from(message: String) -> Self { Self { message, permanent: false } }
}
impl From<&str> for DeliveryError {
    fn from(message: &str) -> Self { message.to_owned().into() }
}
impl DeliveryError {
    fn rejected(reject: nova_proto::FileReject) -> Self {
        let permanent = !reject.code.eq_ignore_ascii_case("busy") && !reject.code.eq_ignore_ascii_case("offline");
        Self { message: reject.message, permanent }
    }
}

pub(crate) async fn deliver_to_node(shared: &Shared, state_dir: &Path, transfer_id: &str) -> Result<String, String> {
    let result = deliver_inner(shared, state_dir, transfer_id, FilePartyKind::Node).await;
    if result.is_err() { eprintln!("file delivery failed"); }
    result
}

pub(crate) async fn deliver_to_control(shared: &Shared, state_dir: &Path, transfer_id: &str) -> Result<String, String> {
    let result = deliver_inner(shared, state_dir, transfer_id, FilePartyKind::Control).await;
    if result.is_err() { eprintln!("file delivery failed"); }
    result
}

async fn deliver_inner(shared: &Shared, state_dir: &Path, transfer_id: &str, kind: FilePartyKind) -> Result<String, String> {
    let offer = {
        let guard = shared.lock().map_err(|_| "storage unavailable".to_string())?;
        let store = FileStore::new(&guard.0, state_dir);
        let transfer = store.get(transfer_id)?;
        if transfer.offer.to.kind != kind { return Err("wrong destination kind".into()); }
        store.begin_delivery(transfer_id)?;
        transfer.offer
    };
    let result: Result<String, DeliveryError> = async {
        let node = offer.to.id.as_deref().ok_or("missing node")?;
        let mut offset = match delivery_request(shared, node, kind, Message::FileOffer(offer.clone())).await? {
            Message::FileAccept(a) if a.transfer_id == transfer_id && a.offset <= offer.size => a.offset,
            Message::FileReject(r) if r.transfer_id == transfer_id => return Err(DeliveryError::rejected(r)),
            _ => return Err("invalid file offer reply".into()),
        };
        while offset < offer.size {
            let bytes = {
                let guard = shared.lock().map_err(|_| "storage unavailable".to_string())?;
                FileStore::new(&guard.0, state_dir).delivery_chunk(transfer_id, offset)?.0
            };
            let next = offset + bytes.len() as u64;
            match delivery_request(shared, node, kind, Message::FileChunk(FileChunk { transfer_id:transfer_id.into(), offset, data:STANDARD.encode(bytes) })).await? {
                Message::FileAck(a) if a.transfer_id == transfer_id && a.offset == next => offset = next,
                Message::FileReject(r) if r.transfer_id == transfer_id => return Err(DeliveryError::rejected(r)),
                _ => return Err("invalid file chunk reply".into()),
            }
        }
        match delivery_request(shared, node, kind, Message::FileDone(FileDone { transfer_id:transfer_id.into() })).await? {
            Message::FileResult(r) if r.transfer_id == transfer_id && r.ok => r.path.ok_or_else(|| DeliveryError::from("missing destination path")),
            Message::FileResult(r) if r.transfer_id == transfer_id => Err(r.error.unwrap_or_else(|| "delivery failed".into()).into()),
            Message::FileReject(r) if r.transfer_id == transfer_id => Err(DeliveryError::rejected(r)),
            _ => Err("invalid file result".into()),
        }
    }.await;
    let guard = shared.lock().map_err(|_| "storage unavailable".to_string())?;
    let store = FileStore::new(&guard.0, state_dir);
    match result { Ok(path) => {
        store.delivered(transfer_id, &path)?;
        if kind == FilePartyKind::Control && offer.from.kind == FilePartyKind::Control && offer.from.id != offer.to.id {
            if let Some(sender) = offer.from.id.as_deref().and_then(|id| guard.7.get(id)).map(|entry| entry.sender.clone()) {
                let status = Message::FileStatus(nova_proto::FileStatus { transfer_id:transfer_id.into(), state:"delivered".into(), path:Some(path.clone()), error:None });
                if let Err(error) = sender.try_send(Envelope::new("file-status", "core", None, status)) { eprintln!("file status delivery failed: {error}"); }
            }
        }
        Ok(path)
    }, Err(error) => {
        if error.permanent { store.delivery_rejected(transfer_id, &error.message)?; } else { store.delivery_failed(transfer_id, &error.message)?; }
        Err(error.message)
    } }
}
