//! Local operator protocol: one JSON request and response per line.
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Serialize, Deserialize)]
pub struct Request {
    pub id: Value,
    pub op: String,
    #[serde(default)]
    pub pending: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
}
#[derive(Debug, Serialize, Deserialize)]
pub struct Node {
    pub id: String,
    pub role: String,
    pub status: String,
    pub last_seen: Option<i64>,
}
#[derive(Debug, Serialize, Deserialize)]
pub struct PendingNode {
    pub id: String,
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
    pub error: Option<OperatorError>,
}

#[cfg(unix)]
mod server {
    use super::*;
    use crate::{
        daemon::serve::{now, Shared},
        pairing::{Pairing, PairingConfig, PairingError},
        storage::{self, NodeStatus, Role, Store},
    };
    use std::sync::{Arc, Mutex};

    pub(crate) struct PairingState {
        pub store: Mutex<Store>,
        pub ca: nova_pki::Ca,
        pub config: PairingConfig,
    }
    use std::{
        io,
        os::unix::fs::{FileTypeExt, PermissionsExt},
        path::Path,
    };
    use tokio::{
        io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
        net::{UnixListener, UnixStream},
        sync::watch,
    };

    pub(crate) async fn bind(path: &Path) -> io::Result<UnixListener> {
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
            let mut limited = (&mut reader).take(65538);
            let read = tokio::select! { _ = shutdown.changed() => break, result = limited.read_until(b'\n', &mut line) => match result { Ok(n) => n, Err(_) => break } };
            if read == 0 {
                break;
            }
            let too_large = line.len() - usize::from(line.last() == Some(&b'\n')) > 65536;
            let response = if too_large {
                failure(Value::Null, "invalid", "request too large")
            } else {
                match serde_json::from_slice::<Request>(&line) {
                    Ok(request) => respond(request, &shared, &pairing).await,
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
    fn pending_node(n: crate::storage::PendingNode) -> PendingNode {
        PendingNode {
            id: n.id,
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
            error: Some(OperatorError {
                code: code.into(),
                message: message.into(),
            }),
        }
    }
    async fn respond(request: Request, shared: &Shared, state: &PairingState) -> Response {
        if request.op == "node.add" || request.op == "node.approve" {
            let pairing = Pairing::new(&state.store, &state.ca, state.config.clone());
            let id = request.id;
            let mut response = Response {
                id: id.clone(),
                ok: true,
                nodes: None,
                pending: None,
                pending_node: None,
                node: None,
                error: None,
            };
            let result = if request.op == "node.add" {
                let Some(address) = request.address else {
                    return failure(id, "invalid", "missing address");
                };
                pairing.add(&address, now()).await.map(|p| {
                    response.pending_node = Some(pending_node(p));
                })
            } else {
                let (Some(node_id), Some(fingerprint)) = (request.node_id, request.fingerprint)
                else {
                    return failure(id, "invalid", "missing node_id or fingerprint");
                };
                let role = match request.role.as_deref() {
                    None => None,
                    Some("node") => Some(Role::Node),
                    Some("control") => Some(Role::Control),
                    _ => return failure(id, "invalid", "invalid role"),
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
                        PairingError::Pair(_) | PairingError::Pki(_) | PairingError::Store(_) => {
                            "internal"
                        }
                    };
                    failure(id, code, &e.to_string())
                }
            };
        }
        if request.op == "node.revoke" {
            let Some(node_id) = request.node_id else {
                return failure(request.id, "invalid", "missing node_id");
            };
            let guard = match shared.lock() {
                Ok(guard) => guard,
                Err(_) => return failure(request.id, "internal", "store unavailable"),
            };
            let result = guard.0.transaction(|store| {
                store.get_node(&node_id)?;
                let at = now();
                for cert in store.list_certificates(&node_id)? {
                    if cert.revoked_at.is_none() {
                        store.revoke_certificate(&cert.serial, at, "operator")?;
                    }
                }
                store.set_node_status(&node_id, NodeStatus::Revoked)?;
                store.append_audit(&storage::NewAuditEntry {
                    ts: at,
                    actor: "operator".into(),
                    action: "node.revoke".into(),
                    target_node: Some(node_id.clone()),
                    params_json: "{}".into(),
                    outcome: "ok".into(),
                })?;
                Ok(())
            });
            match result {
                Ok(()) => {
                    if let Some(session) = guard.1.get(&node_id) {
                        session.replaced.notify_one();
                    }
                    return Response {
                        id: request.id,
                        ok: true,
                        nodes: None,
                        pending: None,
                        pending_node: None,
                        node: None,
                        error: None,
                    };
                }
                Err(storage::Error::NotFound { .. }) => {
                    return failure(request.id, "not_found", &format!("unknown node {node_id}"))
                }
                Err(_) => return failure(request.id, "internal", "store unavailable"),
            }
        }
        if request.op != "node.list" {
            return failure(request.id, "unsupported", "unsupported operation");
        }
        let guard = match shared.lock() {
            Ok(guard) => guard,
            Err(_) => return failure(request.id, "internal", "store unavailable"),
        };
        let mut response = Response {
            id: request.id,
            ok: true,
            nodes: None,
            pending: None,
            pending_node: None,
            node: None,
            error: None,
        };
        if request.pending {
            match guard.0.list_pending(now()) {
                Ok(rows) => response.pending = Some(rows.into_iter().map(pending_node).collect()),
                Err(_) => return failure(response.id, "internal", "store unavailable"),
            }
        } else {
            match guard.0.list_nodes() {
                Ok(rows) => {
                    response.nodes = Some(
                        rows.into_iter()
                            .map(|n| Node {
                                id: n.id,
                                role: n.role.as_str().into(),
                                status: n.status.as_str().into(),
                                last_seen: n.last_seen,
                            })
                            .collect(),
                    )
                }
                Err(_) => return failure(response.id, "internal", "store unavailable"),
            }
        }
        response
    }
}
#[cfg(unix)]
pub(super) use server::{bind, connection, PairingState};
