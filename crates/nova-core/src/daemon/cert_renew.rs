use nova_proto::{CertRenewReason, CertRenewResult, Envelope, ErrorCode, ErrorPayload, Message};

#[derive(Clone)]
pub(super) struct Peer {
    pub id: String,
    pub role: crate::storage::Role,
    pub serial: String,
}

#[cfg(unix)]
pub(super) type Issuer = std::sync::Arc<super::operator::PairingState>;
#[cfg(not(unix))]
pub(super) type Issuer = ();

pub(super) fn unavailable(id: &str) -> Envelope {
    Envelope::new(format!("cert-renew-{id}"), "core", Some(id.to_owned()), Message::CertRenewResult(CertRenewResult { bundle: None, reason: Some(CertRenewReason::Unavailable) }))
}

fn error(id: &str, code: ErrorCode) -> Envelope {
    Envelope::new(format!("cert-renew-{id}"), "core", Some(id.to_owned()), Message::Error(ErrorPayload { code, message: "invalid or unsupported renewal request".into(), r#ref: Some(id.to_owned()) }))
}

pub(super) fn busy(minor: u64, id: &str) -> Envelope {
    if minor < nova_proto::CERT_RENEW_MINOR { error(id, ErrorCode::Unsupported) } else { unavailable(id) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[tokio::test]
    async fn dropped_renewal_reply_still_wakes_reconciler() {
        use crate::storage::{Certificate, Node, NodeStatus, Role, Store};
        use std::sync::{Arc, Mutex};
        use std::time::Duration;

        let now = 1_704_067_200;
        let ca = nova_pki::Ca::generate(now - 28 * 86_400).unwrap();
        let key = nova_pki::PkiKey::generate().unwrap();
        let csr = key.csr_der().unwrap();
        let old = ca.issue_client(&csr, "node", nova_pki::Role::Node, now - 27 * 86_400)
            .unwrap();
        let store = Store::open_in_memory().unwrap();
        store.insert_node(&Node {
            id: "node".into(), display_name: "node".into(), parent_id: None,
            os: "test".into(), user: "test".into(), host: "test".into(),
            fingerprint: key.spki_fingerprint(), role: Role::Node, status: NodeStatus::Offline,
            bound_at: now, last_seen: None, client_version: None, inventory_json: None,
        }).unwrap();
        store.insert_certificate(&Certificate {
            serial: old.serial.clone(), node_id: "node".into(), role: Role::Node,
            fingerprint: key.spki_fingerprint(), bundle_sent_at: None,
            not_before: old.not_before, not_after: old.not_after, revoked_at: None,
            revoke_reason: None,
        }).unwrap();
        let warning = crate::cert_expiry::reconcile(&store, now).unwrap().raised[0].id;
        let issuer = Arc::new(super::super::operator::PairingState {
            store: Mutex::new(store), ca,
            config: crate::pairing::PairingConfig::new(Vec::new()),
            cert_expiry_wake: Arc::new(tokio::sync::Notify::new()),
            slot: Mutex::new(None),
        });
        let guard = issuer.store.lock().unwrap();
        let (started, ready) = tokio::sync::oneshot::channel();
        let worker = issuer.clone();
        let peer = Peer { id: "node".into(), role: Role::Node, serial: old.serial };
        let request = Envelope::new("renew", "node", None, Message::CertRenew(
            nova_proto::CertRenew { csr: nova_pair::hex(&csr), nonce: "nonce".into() },
        ));
        let task = tokio::task::spawn_blocking(move || {
            let _ = started.send(());
            handle(&worker, &peer, 12, &request, now)
        });
        ready.await.unwrap();
        drop(task);
        drop(guard);
        tokio::time::timeout(Duration::from_secs(3), issuer.cert_expiry_wake.notified())
            .await.expect("committed renewal did not wake reconciler");
        let store = issuer.store.lock().unwrap();
        assert_eq!(store.list_certificates("node").unwrap().len(), 2);
        let result = crate::cert_expiry::reconcile(&store, now).unwrap();
        assert_eq!(result.resolved.len(), 1);
        assert_eq!(result.resolved[0].id, warning);
        assert!(store.list_attention(true).unwrap().is_empty());
    }

    #[test]
    fn busy_minor_11_is_unsupported() {
        let reply = busy(11, "request");
        assert_eq!(reply.r#ref.as_deref(), Some("request"));
        assert!(matches!(reply.message, Message::Error(ErrorPayload { code: ErrorCode::Unsupported, .. })), "{:?}", reply.message);
    }

    #[test]
    fn busy_minor_12_is_unavailable() {
        let reply = busy(12, "request");
        assert_eq!(reply.r#ref.as_deref(), Some("request"));
        assert!(matches!(reply.message, Message::CertRenewResult(CertRenewResult { bundle: None, reason: Some(CertRenewReason::Unavailable) })));
    }
}

/// Blocking: call from spawn_blocking.
pub(super) fn handle(issuer: &Issuer, peer: &Peer, minor: u64, envelope: &Envelope, now: i64) -> Envelope {
    let id = &envelope.id;
    if let Some(code) = if minor < nova_proto::CERT_RENEW_MINOR { Some(ErrorCode::Unsupported) } else { envelope.refusal() } {
        return error(id, code);
    }
    #[cfg(unix)]
    {
        let Message::CertRenew(request) = &envelope.message else { return unavailable(id) };
        let Ok(store) = issuer.store.lock() else { return unavailable(id) };
        let result = crate::renewal::renew(&store, &issuer.ca, &issuer.config.core_addrs, crate::renewal::Presented { id: &peer.id, role: peer.role, serial: &peer.serial }, &request.csr, &request.nonce, now);
        if result.is_ok() {
            issuer.cert_expiry_wake.notify_one();
        }
        let (bundle, reason) = match result {
            Ok(bundle) => match serde_json::to_string(&bundle) { Ok(bundle) => (Some(bundle), None), Err(_) => (None, Some(CertRenewReason::Unavailable)) },
            Err(reason) => (None, Some(reason.into())),
        };
        Envelope::new(format!("cert-renew-{id}"), "core", Some(id.clone()), Message::CertRenewResult(CertRenewResult { bundle, reason }))
    }
    #[cfg(not(unix))]
    { let _ = (issuer, peer, now); unavailable(id) }
}
