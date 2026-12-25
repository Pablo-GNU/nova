use crate::storage::Store;

pub fn may_approve(store: &Store, node_id: &str) -> bool {
    use crate::storage::{NodeStatus, Role};
    store.get_node(node_id).is_ok_and(|node| node.role == Role::Control && node.status != NodeStatus::Revoked && !node.os.eq_ignore_ascii_case("esp32"))
        && matches!(store.get_setting(&format!("approvals.device.{node_id}")), Ok(Some(value)) if value == "1")
}

pub(crate) fn origin_still_trusted(store: &Store, origin: &super::turn_origin::TurnOrigin) -> bool {
    origin.trusted && (origin.actor_id == "operator" || may_approve(store, &origin.actor_id))
}

pub(crate) fn effective_origin(
    client: Option<&crate::brain::client::BrainClient>,
    shared: &crate::daemon::serve::Shared,
) -> super::turn_origin::TurnOrigin {
    let mut origin = client.map(|client| client.effective_origin()).unwrap_or_else(|| {
        super::turn_origin::TurnOrigin { actor_id: "unknown".into(), trusted: false }
    });
    origin.trusted = shared.lock().ok()
        .is_some_and(|guard| origin_still_trusted(&guard.0, &origin));
    origin
}

pub fn refuse_unless_approver(store: &Store, node_id: &str) -> Result<(), super::ServiceError> {
    if may_approve(store, node_id) {
        Ok(())
    } else {
        Err(super::ServiceError { code: "forbidden".into(), message: "Apruébalo en el móvil o en el PC".into() })
    }
}

pub fn initialize(store: &Store) -> crate::storage::Result<()> {
    use crate::storage::Role;
    store.transaction(|store| {
        if store.get_setting("approvals.devices.initialized")?.is_some() { return Ok(()); }
        for node in store.list_nodes_by_role(Role::Control)? {
            if !node.os.eq_ignore_ascii_case("esp32") {
                let key = format!("approvals.device.{}", node.id);
                if store.get_setting(&key)?.is_none() { store.set_setting(&key, "1")?; }
            }
        }
        store.set_setting("approvals.devices.initialized", "1")
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::{Node, NodeStatus, Role};

    fn node(id: &str, os: &str, role: Role, status: NodeStatus) -> Node {
        Node { id: id.into(), display_name: id.into(), parent_id: None, os: os.into(), user: "user".into(), host: "host".into(), fingerprint: id.into(), role, status, bound_at: 1, last_seen: None, client_version: None, inventory_json: None }
    }

    #[test]
    fn approvals_initializes_once_and_checks_active_control() {
        let store = Store::open_in_memory().unwrap();
        for n in [node("phone", "android", Role::Control, NodeStatus::Offline), node("pc", "linux", Role::Control, NodeStatus::Online), node("terminal", "esp32", Role::Control, NodeStatus::Online), node("worker", "linux", Role::Node, NodeStatus::Online), node("revoked", "linux", Role::Control, NodeStatus::Revoked)] { store.insert_node(&n).unwrap(); }
        assert!(!may_approve(&store, "phone"));
        initialize(&store).unwrap();
        assert!(may_approve(&store, "phone"));
        assert!(may_approve(&store, "pc"));
        assert!(!may_approve(&store, "terminal"));
        assert!(!may_approve(&store, "worker"));
        assert!(!may_approve(&store, "revoked"));
        assert!(!may_approve(&store, "unknown"));
        store.set_setting("approvals.device.pc", "0").unwrap();
        store.insert_node(&node("new", "android", Role::Control, NodeStatus::Online)).unwrap();
        initialize(&store).unwrap();
        assert!(!may_approve(&store, "pc"));
        assert!(!may_approve(&store, "new"));
        store.set_node_status("phone", NodeStatus::Revoked).unwrap();
        assert!(!may_approve(&store, "phone"));
    }
}
