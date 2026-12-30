use nova_core::{cert_expiry::reconcile, storage::{Attention, Certificate, Node, NodeStatus, Role, Store}};

const NOW: i64 = 1_704_067_200;
const WEEK: i64 = 7 * 86_400;
fn setup(role: Role) -> Store {
    let s = Store::open_in_memory().unwrap();
    s.insert_node(&Node { id: "node".into(), display_name: "Equipo".into(), parent_id: None, os: "test".into(), user: "test".into(), host: "test".into(), fingerprint: "fingerprint".into(), role, status: NodeStatus::Offline, bound_at: NOW, last_seen: None, client_version: None, inventory_json: None }).unwrap();
    s
}
fn cert(s: &Store, serial: &str, expiry: i64, role: Role) {
    s.insert_certificate(&Certificate { serial: serial.into(), node_id: "node".into(), role, fingerprint: "fingerprint".into(), bundle_sent_at: None, not_before: NOW - 100, not_after: expiry, revoked_at: None, revoke_reason: None }).unwrap();
}
fn raised(s: &Store, now: i64) -> Attention { reconcile(s, now).unwrap().raised.into_iter().next().unwrap() }
#[cfg(unix)]
mod running_core {
    use super::*;
    use nova_core::daemon::{init, serve::{self, Config, ServeHandle}};
    use nova_link::{Dialer, Event, Session};
    use nova_pki::{Ca, PkiKey};
    use nova_proto::{CertRenew, ControlAttentionList, Envelope, Hello, Message};
    use std::{sync::Arc, time::{Duration, SystemTime, UNIX_EPOCH}};

    fn now() -> i64 { SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64 }
    struct Identity { id: String, role: Role, key: PkiKey, cert: Vec<u8> }
    struct Fixture { _tmp: tempfile::TempDir, ca: Ca, store: Store, server: ServeHandle, node: Identity, control: Identity }
    fn enroll(store: &Store, ca: &Ca, id: &str, role: Role, issued: i64) -> Identity {
        let key = PkiKey::generate().unwrap();
        let cert = ca.issue_client(&key.csr_der().unwrap(), id, if role == Role::Control { nova_pki::Role::Control } else { nova_pki::Role::Node }, issued).unwrap();
        store.insert_node(&Node { id: id.into(), display_name: id.into(), parent_id: None, os: "linux".into(), user: "u".into(), host: "h".into(), fingerprint: key.spki_fingerprint(), role, status: NodeStatus::Offline, bound_at: issued, last_seen: None, client_version: None, inventory_json: None }).unwrap();
        store.insert_certificate(&Certificate { serial: cert.serial.clone(), node_id: id.into(), role, fingerprint: key.spki_fingerprint(), bundle_sent_at: Some(issued), not_before: cert.not_before, not_after: cert.not_after, revoked_at: None, revoke_reason: None }).unwrap();
        Identity { id: id.into(), role, key, cert: cert.der }
    }
    impl Fixture {
        async fn new() -> Self {
            let tmp = tempfile::tempdir().unwrap(); let dir = tmp.path().join("state");
            init::init(&dir, &["127.0.0.1".into()], now() - 28 * 86_400).unwrap();
            let ca = Ca::load(&dir.join("ca")).unwrap(); let store = Store::open(dir.join("core.db")).unwrap();
            let node = enroll(&store, &ca, "node", Role::Node, now() - 27 * 86_400);
            let control = enroll(&store, &ca, "control", Role::Control, now());
            let server = serve::start_with_hello_policy(Config { state_dir: dir, listen: "127.0.0.1:0".parse().unwrap() }, None, None, Duration::from_secs(60), Duration::from_secs(3), nova_link::HelloPolicy { heartbeat_interval_secs: Some(1), ..Default::default() }).await.unwrap();
            Self { _tmp: tmp, ca, store, server, node, control }
        }
        async fn dial(&self, who: &Identity) -> Session {
            let tls = nova_pki::client_config(self.ca.cert_der(), vec![who.cert.clone().into()], &who.key).unwrap();
            let dial = Dialer::new(self.server.local_addr.to_string(), "127.0.0.1", Arc::new(tls), nova_link::Config::new(&who.id));
            let control = who.role == Role::Control;
            let hello = Hello { node_id: who.id.clone(), client_version: "1".into(), protocol_version: 1, os: "linux".into(), child_nodes: vec![], protocol_minor: 12, app: control.then(|| "control".into()), capabilities: control.then(|| nova_proto::Capabilities { audio_out: Some(Default::default()), ..Default::default() }) };
            dial.connect(&hello, Some(1)).await.unwrap().0
        }
    }
    async fn list(control: &mut Session) -> Vec<nova_proto::ControlAttentionItem> {
        control.send(&Envelope::new("list", "control", None, Message::ControlAttentionList(ControlAttentionList { all: None }))).await.unwrap();
        loop { if let Event::Message(e) = control.next().await.unwrap() { if e.r#ref.as_deref() == Some("list") { let Message::ControlAttentionListResult(result) = e.message else { panic!("expected list") }; return result.items; } } }
    }
    async fn warning(control: &mut Session) -> i64 {
        tokio::time::timeout(Duration::from_secs(3), async { loop { let items = list(control).await; if !items.is_empty() { assert_eq!(items.len(), 1); assert_eq!(items[0].node, "node"); assert_eq!(items[0].title, "Certificado a punto de caducar: node"); return items[0].id; } tokio::time::sleep(Duration::from_millis(30)).await; } }).await.expect("startup warning missing")
    }
    #[tokio::test]
    async fn startup_lists_certificate_warning() {
        let f = Fixture::new().await; let mut control = f.dial(&f.control).await; warning(&mut control).await; f.server.shutdown().await;
    }
    #[tokio::test]
    async fn renewal_promptly_resolves_and_broadcasts_warning() {
        let f = Fixture::new().await; let mut control = f.dial(&f.control).await; let id = warning(&mut control).await; let mut node = f.dial(&f.node).await;
        node.send(&Envelope::new("renew", "node", None, Message::CertRenew(CertRenew { csr: nova_pair::hex(&f.node.key.csr_der().unwrap()), nonce: "nonce".into() }))).await.unwrap();
        tokio::time::timeout(Duration::from_secs(3), async { loop { if let Event::Message(e) = node.next().await.unwrap() { if e.r#ref.as_deref() == Some("renew") { assert!(matches!(e.message, Message::CertRenewResult(r) if r.bundle.is_some())); break; } } } }).await.unwrap();
        tokio::time::timeout(Duration::from_secs(3), async { loop { if let Event::Message(e) = control.next().await.unwrap() { if let Message::ControlAttentionChanged(change) = e.message { if change.resolved_ids.contains(&id) { break; } } } } }).await.expect("resolution broadcast missing");
        assert!(list(&mut control).await.is_empty()); assert!(f.store.get_attention(id).unwrap().resolved_at.is_some()); f.server.shutdown().await;
    }
}
#[test]
fn threshold_and_exact_text() {
    let s = setup(Role::Node); cert(&s, "a", NOW + WEEK + 1, Role::Node);
    assert!(reconcile(&s, NOW).unwrap().raised.is_empty()); assert!(s.list_attention(true).unwrap().is_empty());
    let a = raised(&s, NOW + 1);
    assert_eq!(a.title, "Certificado a punto de caducar: Equipo");
    assert_eq!(a.detail.as_deref(), Some("El certificado de Equipo caduca el 08/01/2024 y no se ha renovado. Enciende el equipo y conéctalo a Nova antes de esa fecha; si caduca, habrá que emparejarlo de nuevo."));
    assert_eq!(a.since, NOW + 1); assert_eq!(a.cwd, ""); assert!(a.question_id.is_none()); assert!(a.options.is_none());
}
#[test]
fn unchanged_run_does_not_update() {
    let s = setup(Role::Node); cert(&s, "a", NOW + WEEK, Role::Node); let a = raised(&s, NOW);
    let r = reconcile(&s, NOW + 1).unwrap(); assert!(r.raised.is_empty()); assert!(r.resolved.is_empty());
    let items = s.list_attention(true).unwrap(); assert_eq!(items.len(), 1); assert_eq!(items[0].updated_at, a.updated_at);
}
#[test]
fn newest_nonrevoked_certificate_wins() {
    let s = setup(Role::Node); cert(&s, "old", NOW + 10, Role::Node); cert(&s, "fresh", NOW + WEEK + 100, Role::Node);
    assert!(reconcile(&s, NOW).unwrap().raised.is_empty()); s.revoke_certificate("fresh", NOW, "test").unwrap(); assert_eq!(reconcile(&s, NOW).unwrap().raised.len(), 1);
}
#[test]
fn renewal_clears_warning() {
    let s = setup(Role::Node); cert(&s, "old", NOW + 10, Role::Node); let a = raised(&s, NOW);
    cert(&s, "fresh", NOW + WEEK + 100, Role::Node); let r = reconcile(&s, NOW + 1).unwrap();
    assert!(r.raised.is_empty()); assert_eq!(r.resolved.len(), 1); assert_eq!(r.resolved[0].id, a.id); assert_eq!(r.resolved[0].resolution.as_deref(), Some("cleared")); assert!(s.list_attention(true).unwrap().is_empty());
}
#[test]
fn revoked_node_is_cleared() {
    let s = setup(Role::Node); cert(&s, "old", NOW + 10, Role::Node); let a = raised(&s, NOW); s.set_node_status("node", NodeStatus::Revoked).unwrap();
    let r = reconcile(&s, NOW + 1).unwrap(); assert_eq!(r.resolved.len(), 1); assert_eq!(r.resolved[0].id, a.id); assert_eq!(r.resolved[0].resolution.as_deref(), Some("cleared")); assert!(s.list_attention(true).unwrap().is_empty());
}
#[test]
fn dismissed_only_for_same_certificate() {
    let s = setup(Role::Node); cert(&s, "old", NOW + 10, Role::Node); let a = raised(&s, NOW); s.resolve_attention(a.id, "dismissed", NOW + 1).unwrap();
    assert!(reconcile(&s, NOW + 2).unwrap().raised.is_empty()); cert(&s, "new", NOW + WEEK + 10, Role::Node);
    assert!(reconcile(&s, NOW + 2).unwrap().raised.is_empty()); let b = raised(&s, NOW + 10); assert_ne!(a.id, b.id);
}
#[test]
fn dismissed_warning_still_raises_expired_once_after_restart() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("core.db");
    let s = Store::open(&path).unwrap();
    s.insert_node(&Node { id: "node".into(), display_name: "Equipo".into(), parent_id: None, os: "test".into(), user: "test".into(), host: "test".into(), fingerprint: "fingerprint".into(), role: Role::Node, status: NodeStatus::Offline, bound_at: NOW, last_seen: None, client_version: None, inventory_json: None }).unwrap();
    cert(&s, "old", NOW + 10, Role::Node);
    let early = raised(&s, NOW);
    s.resolve_attention(early.id, "dismissed", NOW + 1).unwrap();
    let expired = raised(&s, NOW + 10);
    assert_ne!(early.id, expired.id);
    assert_eq!(expired.title, "Certificado caducado: Equipo");
    drop(s);
    let s = Store::open(&path).unwrap();
    assert!(reconcile(&s, NOW + 11).unwrap().raised.is_empty());
    assert_eq!(s.list_attention(true).unwrap().len(), 1);
    s.resolve_attention(expired.id, "dismissed", NOW + 12).unwrap();
    drop(s);
    let s = Store::open(&path).unwrap();
    assert!(reconcile(&s, NOW + 13).unwrap().raised.is_empty());
    assert!(s.list_attention(true).unwrap().is_empty());
}
#[test]
fn legacy_notices_are_not_duplicated() {
    for state in ["open", "early dismissed", "expired dismissed"] {
        let s = setup(Role::Node);
        let expiry = NOW + 10;
        cert(&s, "old", expiry, Role::Node);
        let early = raised(&s, NOW);
        if state == "early dismissed" {
            s.resolve_attention(early.id, "dismissed", NOW + 1).unwrap();
        } else if state == "expired dismissed" {
            let mut legacy = early.clone();
            legacy.title = "Certificado caducado: Equipo".into();
            s.upsert_attention(&legacy).unwrap();
            s.resolve_attention(early.id, "dismissed", NOW + 1).unwrap();
        }
        let result = reconcile(&s, expiry).unwrap();
        if state == "expired dismissed" {
            assert!(result.raised.is_empty());
            assert!(s.list_attention(true).unwrap().is_empty());
        } else {
            assert_eq!(result.raised.len(), 1);
            assert_eq!(result.raised[0].title, "Certificado caducado: Equipo");
            assert_eq!(s.list_attention(true).unwrap().len(), 1);
        }
        assert!(reconcile(&s, expiry + 1).unwrap().raised.is_empty());
        assert_eq!(s.list_attention(false).unwrap().len(), if state == "early dismissed" { 2 } else { 1 });
    }
}

#[test]
fn renewal_and_revocation_clear_either_notice() {
    for expired in [false, true] {
        for revoke in [false, true] {
            let s = setup(Role::Node);
            cert(&s, "old", NOW + 10, Role::Node);
            let early = raised(&s, NOW);
            let current = if expired { raised(&s, NOW + 10) } else { early };
            if revoke {
                s.set_node_status("node", NodeStatus::Revoked).unwrap();
            } else {
                cert(&s, "new", NOW + WEEK + 100, Role::Node);
            }
            let result = reconcile(&s, NOW + 11).unwrap();
            assert_eq!(result.resolved.len(), 1);
            assert_eq!(result.resolved[0].id, current.id);
            assert_eq!(result.resolved[0].resolution.as_deref(), Some("cleared"));
            assert!(s.list_attention(true).unwrap().is_empty());
            assert!(reconcile(&s, NOW + 12).unwrap().raised.is_empty());
        }
    }
}

#[test]
fn expiration_updates_same_row() {
    let s = setup(Role::Node); cert(&s, "old", NOW + 10, Role::Node); let a = raised(&s, NOW); let b = raised(&s, NOW + 10);
    assert_eq!(a.id, b.id); assert_eq!(b.title, "Certificado caducado: Equipo"); assert_eq!(b.detail.as_deref(), Some("El certificado de Equipo caducó el 01/01/2024. Hay que emparejar el equipo de nuevo.")); assert_eq!(s.list_attention(false).unwrap().len(), 1);
}
#[test]
fn control_and_other_items() {
    let s = setup(Role::Control); cert(&s, "a", NOW + 10, Role::Control);
    let other = Attention { question: None, id: 0, node: "node".into(), session: "other".into(), kind: "failed".into(), title: "other".into(), cwd: "".into(), detail: None, question_id: None, options: None, since: NOW, created_at: NOW, updated_at: NOW, resolved_at: None, resolution: None };
    let other = s.upsert_attention(&other).unwrap().0; let a = raised(&s, NOW); assert_ne!(a.id, other.id); s.set_node_status("node", NodeStatus::Revoked).unwrap(); reconcile(&s, NOW + 1).unwrap(); assert!(s.get_attention(other.id).unwrap().resolved_at.is_none());
}
#[test]
fn audit_raise_and_resolve() {
    let s = setup(Role::Node); cert(&s, "a", NOW + 10, Role::Node); raised(&s, NOW); s.set_node_status("node", NodeStatus::Revoked).unwrap(); reconcile(&s, NOW + 1).unwrap();
    let audit = s.list_audit().unwrap(); assert_eq!(audit.len(), 2); assert!(audit.iter().any(|a| a.actor == "core" && a.action == "attention.create")); assert!(audit.iter().any(|a| a.actor == "core" && a.action == "attention.resolve"));
}
