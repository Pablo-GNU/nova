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

pub(super) fn notify_success(issuer: &Issuer, reply: &Envelope) {
    #[cfg(unix)]
    if matches!(&reply.message, Message::CertRenewResult(result) if result.bundle.is_some()) {
        issuer.cert_expiry_wake.notify_one();
    }
    #[cfg(not(unix))]
    let _ = (issuer, reply);
}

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
        let (bundle, reason) = match result {
            Ok(bundle) => match serde_json::to_string(&bundle) { Ok(bundle) => (Some(bundle), None), Err(_) => (None, Some(CertRenewReason::Unavailable)) },
            Err(reason) => (None, Some(reason.into())),
        };
        Envelope::new(format!("cert-renew-{id}"), "core", Some(id.clone()), Message::CertRenewResult(CertRenewResult { bundle, reason }))
    }
    #[cfg(not(unix))]
    { let _ = (issuer, peer, now); unavailable(id) }
}
