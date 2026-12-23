use super::serve::Shared;
use crate::storage::{NodeStatus, Role};
use nova_proto::{ControlFilesTargetsResult, FileTarget};

pub(crate) fn targets(shared: &Shared, requester: &str) -> crate::storage::Result<ControlFilesTargetsResult> {
    let guard = shared.lock().unwrap_or_else(|error| error.into_inner());
    let mut nodes: Vec<_> = guard.0.list_nodes_by_role(Role::Node)?.into_iter()
        .filter(|node| node.status != NodeStatus::Revoked)
        .map(|node| {
            let online = node.status == NodeStatus::Online && guard.1.contains_key(node.parent_id.as_deref().unwrap_or(&node.id));
            FileTarget { id: node.id, online }
        }).collect();
    nodes.sort_by(|a, b| a.id.cmp(&b.id));
    let mut controls: Vec<_> = guard.7.keys().filter(|id| id.as_str() != requester)
        .map(|id| FileTarget { id:id.clone(), online:true }).collect();
    controls.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(ControlFilesTargetsResult { nodes, controls })
}
