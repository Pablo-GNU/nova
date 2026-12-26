use std::{collections::HashMap, path::Path};

use nova_pki::{Ca, TrustOffer};
use nova_proto::{Message, TrustUpdate, TrustUpdateResult};

use crate::storage::{NewAuditEntry, Node, NodeStatus, Store};

#[derive(Clone, Default)]
pub(super) struct TrustState {
    offer: Option<TrustOffer>,
    fingerprint: String,
    offered: HashMap<String, String>,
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
        Self { offer: Some(offer), fingerprint, offered: HashMap::new() }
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
        let entry = NewAuditEntry {
            ts: now,
            actor: node.id.clone(),
            action: "trust.confirmed".into(),
            target_node: Some(node.id.clone()),
            params_json: serde_json::json!({"fingerprint": self.fingerprint}).to_string(),
            outcome: "ok".into(),
        };
        if let Err(error) = store.transaction(|store| {
            let confirmed = store.trust_confirmed(&node.id, &self.fingerprint)?;
            store.confirm_trust(&node.id, &self.fingerprint, now)?;
            if !confirmed {
                store.append_audit(&entry)?;
            }
            Ok(())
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
    fn offers_only_to_supported_unconfirmed_direct_peers() {
        let store = Store::open_in_memory().unwrap();
        let node = Node {
            id: "peer".into(), display_name: "peer".into(), parent_id: None,
            os: "linux".into(), user: "user".into(), host: "host".into(),
            fingerprint: "key".into(), role: Role::Node, status: NodeStatus::Offline,
            bound_at: 1, last_seen: None, client_version: None, inventory_json: None,
        };
        store.insert_node(&node).unwrap();
        let mut state = TrustState::with_offer(TrustOffer {
            next_ca: vec![1, 2, 3], signature: vec![4, 5],
        });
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
