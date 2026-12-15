//! TLS listener with presence and queued delivery.
use crate::{
    runtime::Runtime,
    storage::{self, Store},
};
use nova_link::{Acceptor, CertStatus, Event, HelloPolicy};
use nova_proto::Envelope;
use std::{
    collections::{HashMap, VecDeque},
    net::SocketAddr,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::{mpsc, watch, Notify},
    task::{JoinHandle, JoinSet},
};

type Error = Box<dyn std::error::Error + Send + Sync>;

pub struct Config {
    pub state_dir: PathBuf,
    pub listen: SocketAddr,
}
pub struct ServeHandle {
    pub local_addr: SocketAddr,
    stop: watch::Sender<bool>,
    task: JoinHandle<()>,
}
impl ServeHandle {
    pub async fn finished(&mut self) -> Result<(), tokio::task::JoinError> {
        (&mut self.task).await
    }

    pub async fn shutdown(self) {
        let _ = self.stop.send(true);
        let _ = self.task.await;
    }
}
fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// Start the listener and reset stale presence before accepting connections.
pub async fn start(config: Config) -> Result<ServeHandle, Error> {
    start_with_outbound_gate(config, None, None).await
}

/// Test-only hook: pause outbound requests while still handling disconnects and replacements.
pub async fn start_with_outbound_gate(
    config: Config,
    gate: Option<watch::Receiver<bool>>,
    handoff: Option<Arc<tokio::sync::Notify>>,
) -> Result<ServeHandle, Error> {
    let ca = pem::parse(std::fs::read(config.state_dir.join("ca/ca.crt"))?)?.into_contents();
    let cert =
        pem::parse(std::fs::read(config.state_dir.join("server/server.crt"))?)?.into_contents();
    let key = nova_pki::PkiKey::load(&config.state_dir.join("server/server.key"))?;
    let tls = nova_pki::server_config(&ca, vec![cert.into()], &key)?;
    let store = Store::open(config.state_dir.join("core.db"))?;
    for warning in store.warnings() {
        eprintln!("store: {warning}");
    }
    let listener = TcpListener::bind(config.listen).await?;
    Runtime::new(&store).reset_all_offline(now())?;
    let local_addr = listener.local_addr()?;
    let shared = Arc::new(Mutex::new((store, HashMap::<String, SessionEntry>::new())));
    let check = shared.clone();
    let revocation = Arc::new(move |id: &nova_pki::ClientIdentity| {
        let guard = match check.lock() {
            Ok(guard) => guard,
            Err(e) => {
                eprintln!("revocation store lock: {e}");
                return CertStatus::Unknown;
            }
        };
        match guard.0.cert_status(&id.serial) {
            Ok(storage::CertStatus::Valid) => match guard.0.get_node(&id.id) {
                Ok(node)
                    if matches!(
                        (node.role, id.role),
                        (storage::Role::Node, nova_pki::Role::Node)
                            | (storage::Role::Control, nova_pki::Role::Control)
                    ) =>
                {
                    CertStatus::Valid
                }
                Ok(_) => CertStatus::Revoked,
                Err(e) => {
                    eprintln!("revocation node lookup: {e}");
                    CertStatus::Unknown
                }
            },
            Ok(storage::CertStatus::Unknown) => CertStatus::Unknown,
            Ok(storage::CertStatus::Revoked) => CertStatus::Revoked,
            Err(e) => {
                eprintln!("revocation certificate lookup: {e}");
                CertStatus::Unknown
            }
        }
    });
    let acceptor = Arc::new(Acceptor::new(
        tls,
        ca,
        nova_link::Config::new("core"),
        revocation,
    ));
    let (stop, mut shutdown) = watch::channel(false);
    let task = tokio::spawn(async move {
        let mut tasks = JoinSet::new();
        let mut delay = Duration::from_millis(50);
        loop {
            tokio::select! {
                _ = shutdown.changed() => break,
                result = listener.accept() => match result {
                    Ok((tcp, _)) => { delay = next_accept_delay(delay, true); tasks.spawn(connection(tcp, acceptor.clone(), shared.clone(), shutdown.clone(), gate.clone(), handoff.clone())); },
                    Err(e) => {
                        eprintln!("accept: {e}");
                        tokio::select! { _ = shutdown.changed() => break, _ = tokio::time::sleep(delay) => {} }
                        delay = next_accept_delay(delay, false);
                    }
                },
                Some(result) = tasks.join_next(), if !tasks.is_empty() => { if let Err(e) = result { eprintln!("connection task: {e}"); } }
            }
        }
        while let Some(result) = tasks.join_next().await {
            if let Err(e) = result {
                eprintln!("connection task: {e}");
            }
        }
    });
    Ok(ServeHandle {
        local_addr,
        stop,
        task,
    })
}

fn next_accept_delay(delay: Duration, success: bool) -> Duration {
    if success {
        Duration::from_millis(50)
    } else {
        (delay * 2).min(Duration::from_secs(1))
    }
}

struct SessionEntry {
    sender: mpsc::Sender<Envelope>,
    replaced: Arc<Notify>,
}

type Shared = Arc<Mutex<(Store, HashMap<String, SessionEntry>)>>;
async fn connection(
    tcp: TcpStream,
    acceptor: Arc<Acceptor>,
    shared: Shared,
    mut shutdown: watch::Receiver<bool>,
    mut gate: Option<watch::Receiver<bool>>,
    handoff: Option<Arc<tokio::sync::Notify>>,
) {
    let setup = async {
        let mut session = acceptor.accept(tcp).await?;
        session.serve_hello(&HelloPolicy::default()).await?;
        Ok::<_, nova_link::LinkError>(session)
    };
    let mut session = tokio::select! { _ = shutdown.changed() => return, result = setup => match result { Ok(s) => s, Err(e) => { eprintln!("connection: {e}"); return; } } };
    let id = session.peer().expect("TLS peer").id.clone();
    let deliver = {
        let Ok(guard) = shared.lock() else { return };
        match Runtime::new(&guard.0).node_online(&id, now()) {
            Ok(reconnect) => reconnect.deliver,
            Err(e) => {
                eprintln!("node online: {e}");
                return;
            }
        }
    };
    let (sender, mut receiver) = mpsc::channel::<Envelope>(64.max(deliver.len()));
    let own = sender.downgrade();
    let replaced = Arc::new(Notify::new());
    let mut delivery_failed = false;
    for task in &deliver {
        let envelope = match nova_proto::decode_frame(&task.request_json) {
            Ok(envelope) => envelope,
            Err(e) => {
                eprintln!("queued request: {e}");
                if let Ok(guard) = shared.lock() {
                    let at = now();
                    if let Err(e) = guard.0.transaction(|store| {
                        store.finish_task(&task.id, storage::TaskState::Failed, at, None)?;
                        store.append_audit(&storage::NewAuditEntry {
                            ts: at,
                            actor: "core".into(),
                            action: "task.undeliverable".into(),
                            target_node: Some(id.clone()),
                            params_json:
                                serde_json::json!({"task": task.id, "reason": e.to_string()})
                                    .to_string(),
                            outcome: "failed".into(),
                        })?;
                        Ok(())
                    }) {
                        eprintln!("fail queued task: {e}");
                    }
                }
                continue;
            }
        };
        if sender.send(envelope).await.is_err() {
            delivery_failed = true;
            break;
        }
    }
    {
        let Ok(mut guard) = shared.lock() else { return };
        if let Some(old) = guard.1.get(&id) {
            old.replaced.notify_one();
        }
        guard.1.insert(
            id.clone(),
            SessionEntry {
                sender,
                replaced: replaced.clone(),
            },
        );
    }
    let mut pending = VecDeque::new();
    let mut failed = None;
    let reason = if delivery_failed {
        "delivery failed"
    } else {
        loop {
            tokio::select! {
                _ = shutdown.changed() => break "shutdown",
                _ = replaced.notified() => break "replaced",
                outbound = receiver.recv(), if pending.is_empty() => match outbound {
                    Some(envelope) => pending.push_back(envelope),
                    None => break "replaced",
                },
                () = async {
                    if let Some(gate) = &mut gate {
                        while !*gate.borrow_and_update() {
                            if gate.changed().await.is_err() { break; }
                        }
                    }
                }, if !pending.is_empty() => {
                    let envelope = pending.pop_front().expect("pending envelope");
                    if session.send(&envelope).await.is_err() {
                        failed = Some(envelope);
                        break "delivery failed";
                    }
                },
                event = session.next() => match event {
                    Ok(Event::Message(e)) => eprintln!("node {id}: {}", e.message.type_name()),
                    Ok(Event::Frame(_)) => eprintln!("node {id}: binary frame"),
                    Ok(Event::Missed(_)) => {},
                    Ok(Event::Offline) => break "heartbeat",
                    Err(_) => break "disconnect",
                }
            }
        }
    };
    receiver.close();
    let mut unwritten: Vec<_> = failed.into_iter().chain(pending).collect();
    while let Ok(envelope) = receiver.try_recv() {
        unwritten.push(envelope);
    }
    let replacement = if let Ok(mut guard) = shared.lock() {
        let current = own.upgrade().is_some_and(|sender| {
            guard
                .1
                .get(&id)
                .is_some_and(|s| s.sender.same_channel(&sender))
        });
        if current {
            guard.1.remove(&id);
            if let Err(e) = Runtime::new(&guard.0).node_offline(&id, reason, now()) {
                eprintln!("node offline: {e}");
            }
            let ids: Vec<_> = unwritten
                .iter()
                .filter_map(|envelope| match guard.0.get_task(&envelope.id) {
                    Ok(_) => Some(envelope.id.clone()),
                    Err(e) => {
                        eprintln!("unknown unwritten task {}: {e}", envelope.id);
                        None
                    }
                })
                .collect();
            if let Err(e) = Runtime::new(&guard.0).requeue_undelivered(&id, &ids, now()) {
                eprintln!("requeue: {e}");
            }
            None
        } else {
            guard.1.get(&id).map(|entry| entry.sender.clone())
        }
    } else {
        None
    };
    if let Some(sender) = replacement {
        forward_unwritten(&shared, &id, sender, unwritten).await;
        if let Some(handoff) = handoff {
            handoff.notify_one();
        }
    }
}

async fn forward_unwritten(
    shared: &Shared,
    id: &str,
    sender: mpsc::Sender<Envelope>,
    unwritten: Vec<Envelope>,
) {
    let mut envelopes = unwritten.into_iter();
    while let Some(envelope) = envelopes.next() {
        if let Err(error) = sender.send(envelope).await {
            eprintln!("replacement delivery failed for node {id}");
            if let Ok(guard) = shared.lock() {
                let ids: Vec<_> = std::iter::once(error.0)
                    .chain(envelopes)
                    .filter_map(|envelope| match guard.0.get_task(&envelope.id) {
                        Ok(_) => Some(envelope.id),
                        Err(e) => {
                            eprintln!("unknown unwritten task {}: {e}", envelope.id);
                            None
                        }
                    })
                    .collect();
                if let Err(e) = Runtime::new(&guard.0).requeue_undelivered(id, &ids, now()) {
                    eprintln!("requeue: {e}");
                }
            }
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn closed_replacement_recovers_all_unwritten_tasks() {
        tokio::time::timeout(Duration::from_secs(20), async {
            use crate::storage::{Node, NodeStatus, Role, Task, TaskState};
            let store = Store::open_in_memory().unwrap();
            store.insert_node(&Node {
                id: "node".into(), display_name: "node".into(), parent_id: None,
                os: "linux".into(), user: "u".into(), host: "h".into(), fingerprint: "f".into(),
                role: Role::Node, status: NodeStatus::Offline, bound_at: now(), last_seen: None,
                client_version: None, inventory_json: None,
            }).unwrap();
            let mut envelopes = Vec::new();
            for id in ["task-1", "task-2"] {
                let request = serde_json::json!({"v": 1, "id": id, "node": "node", "type": "exec.request", "ref": null, "payload": {"command": {"kind": "shell", "line": "true"}, "env": {}, "stdin": false}}).to_string();
                store.insert_task(&Task { id: id.into(), node_id: "node".into(), kind: "exec.request".into(), request_json: request.clone(), state: TaskState::Running, created_at: now(), started_at: Some(now()), finished_at: None, exit_code: None, ttl_secs: Some(60) }).unwrap();
                envelopes.push(nova_proto::decode_frame(&request).unwrap());
            }
            let shared = Arc::new(Mutex::new((store, HashMap::new())));
            let (sender, receiver) = mpsc::channel(1);
            drop(receiver);
            forward_unwritten(&shared, "node", sender, envelopes).await;
            let guard = shared.lock().unwrap();
            for id in ["task-1", "task-2"] {
                assert_eq!(guard.0.get_task(id).unwrap().state, TaskState::Queued);
            }
            assert_eq!(guard.0.list_audit().unwrap().iter().filter(|a| a.action == "task.requeued").count(), 2);
        }).await.unwrap();
    }

    #[test]
    fn accept_backoff_doubles_caps_and_resets() {
        let initial = Duration::from_millis(50);
        assert_eq!(
            next_accept_delay(initial, false),
            Duration::from_millis(100)
        );
        assert_eq!(
            next_accept_delay(Duration::from_millis(800), false),
            Duration::from_secs(1)
        );
        assert_eq!(
            next_accept_delay(Duration::from_secs(1), false),
            Duration::from_secs(1)
        );
        assert_eq!(next_accept_delay(Duration::from_secs(1), true), initial);
    }
}
