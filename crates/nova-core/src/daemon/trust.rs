use std::{collections::HashMap, path::Path, sync::Arc};

use nova_pki::{Ca, TrustOffer};
use nova_proto::{Message, TrustUpdate, TrustUpdateResult};

use crate::storage::{NewAuditEntry, Node, NodeStatus, Store};

/// Record confirmation and its audit entry inside the caller's transaction.
pub(crate) fn record_confirmation(
    store: &Store, node_id: &str, fingerprint: &str, now: i64,
) -> crate::storage::Result<()> {
    let confirmed = store.trust_confirmed(node_id, fingerprint)?;
    store.confirm_trust(node_id, fingerprint, now)?;
    if !confirmed {
        store.append_audit(&NewAuditEntry {
            ts: now,
            actor: node_id.into(),
            action: "trust.confirmed".into(),
            target_node: Some(node_id.into()),
            params_json: serde_json::json!({"fingerprint": fingerprint}).to_string(),
            outcome: "ok".into(),
        })?;
    }
    Ok(())
}

#[derive(Clone)]
pub(super) struct TrustState {
    offer: Option<TrustOffer>,
    fingerprint: String,
    offered: HashMap<String, String>,
    clock: Arc<dyn Fn() -> Option<i64> + Send + Sync>,
}

impl Default for TrustState {
    fn default() -> Self {
        Self {
            offer: None,
            fingerprint: String::new(),
            offered: HashMap::new(),
            clock: Arc::new(|| Some(chrono::Utc::now().timestamp())),
        }
    }
}

impl TrustState {
    pub(super) fn load(state_dir: &Path, ca: &Ca, now: i64) -> Self {
        let ca_dir = state_dir.join("ca");
        match std::fs::symlink_metadata(ca_dir.join("next")) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Self::default(),
            Err(error) => {
                eprintln!("next CA unavailable: {error}");
                return Self::default();
            }
            Ok(_) => {}
        }
        let result = Ca::load_next(&ca_dir).and_then(|next| {
            let offer = ca.sign_offer(next.cert_der())?;
            nova_pki::verify_offer(ca.cert_der(), &offer, now)?;
            Ok(offer)
        });
        match result {
            Ok(offer) => Self::with_offer(offer),
            Err(error) => {
                eprintln!("next CA unavailable: {error}");
                Self::default()
            }
        }
    }

    pub(super) fn with_offer(offer: TrustOffer) -> Self {
        let fingerprint = nova_pki::sha384_hex(&offer.next_ca);
        Self { offer: Some(offer), fingerprint, ..Self::default() }
    }

    pub(super) fn set_clock(&mut self, clock: Arc<dyn Fn() -> Option<i64> + Send + Sync>) {
        self.clock = clock;
    }

    pub(super) fn clear_offer(&mut self) {
        self.offer = None;
        self.fingerprint.clear();
    }

    pub(super) fn update(&mut self, state: Self) {
        self.offer = state.offer;
        self.fingerprint = state.fingerprint;
    }

    pub(super) fn reset_session(&mut self, node_id: &str) {
        self.offered.remove(node_id);
    }

    pub(super) fn offer_once(&mut self, minor: u64, node: &Node) -> Option<Message> {
        if self.offered.get(&node.id) == Some(&self.fingerprint) {
            return None;
        }
        let message = self.offer_for(minor, node)?;
        self.offered.insert(node.id.clone(), self.fingerprint.clone());
        Some(message)
    }

    pub(super) fn offer_for(&self, minor: u64, node: &Node) -> Option<Message> {
        let offer = self.offer.as_ref()?;
        let now = (self.clock)()?;
        let (not_before, _) = nova_pki::cert_validity(&offer.next_ca).ok()?;
        if not_before > now.saturating_add(86_400) {
            return None;
        }
        if minor < 17 || node.parent_id.is_some() || node.status == NodeStatus::Revoked {
            return None;
        }
        Some(Message::TrustUpdate(TrustUpdate {
            next_ca: nova_pair::hex(&offer.next_ca),
            signature: nova_pair::hex(&offer.signature),
        }))
    }

    pub(super) fn handle_result(&self, store: &Store, node: &Node,
        result: &TrustUpdateResult, now: i64)
    {
        if self.offer.is_none() {
            return;
        }
        if !result.ok {
            eprintln!("trust update refused by {}: {:?}", node.id, result.reason);
            return;
        }
        if result.fingerprint != self.fingerprint {
            eprintln!("trust update from {} has unexpected fingerprint", node.id);
            return;
        }
        if let Err(error) = store.transaction(|store| {
            record_confirmation(store, &node.id, &self.fingerprint, now)
        }) {
            eprintln!("trust confirmation for {}: {error}", node.id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::Role;

    #[test]
    fn refuses_future_offer_at_delivery_time() {
        let now = chrono::Utc::now().timestamp();
        let current = Ca::generate(now).unwrap();
        let future = Ca::generate_next(now + 2 * 86_400, &current).unwrap();
        let mut state = TrustState::with_offer(current.sign_offer(future.cert_der()).unwrap());
        let clock = Arc::new(std::sync::atomic::AtomicI64::new(now + 2 * 86_400));
        let source = clock.clone();
        state.set_clock(Arc::new(move || Some(source.load(std::sync::atomic::Ordering::SeqCst))));
        let node = Node {
            id: "maple".into(), display_name: "Maple".into(), parent_id: None,
            os: "linux".into(), user: "user".into(), host: "host".into(),
            fingerprint: "fingerprint".into(), role: Role::Node, status: NodeStatus::Offline,
            bound_at: now, last_seen: None, client_version: None, inventory_json: None,
        };
        assert!(state.offer_for(17, &node).is_some());
        let (not_before, _) = nova_pki::cert_validity(future.cert_der()).unwrap();
        clock.store(not_before - 86_400, std::sync::atomic::Ordering::SeqCst);
        assert!(state.offer_for(17, &node).is_some());
        clock.store(now, std::sync::atomic::Ordering::SeqCst);
        assert!(state.offer_for(17, &node).is_none());
        state.set_clock(Arc::new(|| None));
        assert!(state.offer_for(17, &node).is_none());
    }

    #[test]
    fn offers_only_to_supported_unconfirmed_direct_peers() {
        let store = Store::open_in_memory().unwrap();
        let node = Node {
            id: "peer".into(), display_name: "peer".into(), parent_id: None,
            os: "linux".into(), user: "user".into(), host: "host".into(),
            fingerprint: "key".into(), role: Role::Node, status: NodeStatus::Offline,
            bound_at: 1, last_seen: None, client_version: None, inventory_json: None,
        };
        store.insert_node(&node).unwrap();
        let now = chrono::Utc::now().timestamp();
        let ca = Ca::generate(now).unwrap();
        let next = Ca::generate_next(now, &ca).unwrap();
        let mut state = TrustState::with_offer(ca.sign_offer(next.cert_der()).unwrap());
        assert!(state.offer_once(17, &node).is_some());
        assert!(state.offer_once(17, &node).is_none());
        state.reset_session(&node.id);
        assert!(state.offer_once(17, &node).is_some());
        assert!(state.offer_for(16, &node).is_none());
        assert!(state.offer_for(17, &node).is_some());
        let mut child = node.clone();
        child.parent_id = Some("parent".into());
        assert!(state.offer_for(17, &child).is_none());
        let mut revoked = node.clone();
        revoked.status = NodeStatus::Revoked;
        assert!(state.offer_for(17, &revoked).is_none());
        state.handle_result(&store, &node, &TrustUpdateResult {
            fingerprint: state.fingerprint.clone(), ok: false,
            reason: Some(nova_proto::TrustRefusal::Storage),
        }, 40);
        state.handle_result(&store, &node, &TrustUpdateResult {
            fingerprint: "0".repeat(96), ok: true, reason: None,
        }, 41);
        assert!(!store.trust_confirmed(&node.id, &state.fingerprint).unwrap());
        assert!(store.list_audit().unwrap().is_empty());
        assert!(state.offer_for(17, &node).is_some());
        state.handle_result(&store, &node, &TrustUpdateResult {
            fingerprint: state.fingerprint.clone(), ok: true, reason: None,
        }, 42);
        assert!(state.offer_for(17, &node).is_some());
        assert_eq!(store.list_audit().unwrap()[0].action, "trust.confirmed");
        let confirmed_at = || store.conn.query_row(
            "SELECT confirmed_at FROM trust_confirmations WHERE node_id = ?1",
            [&node.id], |row| row.get::<_, i64>(0),
        ).unwrap();
        assert_eq!(confirmed_at(), 42);
        state.handle_result(&store, &node, &TrustUpdateResult {
            fingerprint: state.fingerprint.clone(), ok: true, reason: None,
        }, 43);
        assert_eq!(confirmed_at(), 43);
        assert_eq!(store.list_audit().unwrap().len(), 1);
    }
}
