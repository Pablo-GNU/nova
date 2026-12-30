use std::sync::atomic::Ordering::SeqCst;

use nova_proto::{Envelope, Message};
use tokio::sync::Notify;

use super::serve::{broadcast_schedule, now, Shared, SharedState};
use crate::services::{voice_groups, Actor, ServiceError};
use crate::storage::{self, NodeStatus, Role};

/// Must be called with the shared state locked.
pub(super) fn snapshot(guard: &SharedState) -> storage::Result<nova_proto::ControlVoiceDevicesResult> {
    let mut devices: Vec<_> = guard.0.list_nodes()?.into_iter()
        .filter(|node| node.role == Role::Control && node.status != NodeStatus::Revoked)
        .map(|node| {
            let live = guard.7.get(&node.id);
            let voice = live.and_then(|c| c.schedule_voice.as_ref())
                .is_some_and(|(_, enabled)| enabled.load(SeqCst));
            nova_proto::VoiceDeviceInfo {
                name: if node.display_name.is_empty() { node.id.clone() } else { node.display_name },
                id: node.id, online: live.is_some(), voice,
            }
        }).collect();
    devices.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase())
        .then_with(|| a.name.cmp(&b.name)).then_with(|| a.id.cmp(&b.id)));
    Ok(nova_proto::ControlVoiceDevicesResult { devices, groups: voice_groups::list(&guard.0)? })
}

fn group_error(error: voice_groups::GroupError) -> ServiceError {
    let code = match &error {
        voice_groups::GroupError::NotFound => "not_found",
        voice_groups::GroupError::Store(_) => "internal",
        _ => "invalid",
    };
    ServiceError { code: code.into(), message: error.to_string() }
}

pub(super) fn handle(shared: &Shared, id: &str, message: Message) -> Result<Message, ServiceError> {
    let guard = shared.lock().map_err(|_| ServiceError { code: "internal".into(), message: "store unavailable".into() })?;
    let changed = match message {
        Message::ControlVoiceDevicesGet(_) => false,
        Message::ControlVoiceGroupPut(request) => {
            crate::services::approvals::refuse_unless_approver(&guard.0, id)?;
            voice_groups::put(&guard.0, request.id.as_deref(), &request.name, &request.devices, &Actor::Control(id.into()).as_audit(), now()).map_err(group_error)?;
            true
        }
        Message::ControlVoiceGroupDelete(request) => {
            crate::services::approvals::refuse_unless_approver(&guard.0, id)?;
            voice_groups::delete(&guard.0, &request.id, &Actor::Control(id.into()).as_audit(), now()).map_err(group_error)?;
            true
        }
        _ => return Err(ServiceError { code: "unsupported".into(), message: "unsupported control operation".into() }),
    };
    let result = snapshot(&guard)?;
    if changed {
        let event = Envelope::new("voice-devices-changed", "core", None, Message::ControlVoiceDevicesResult(result.clone()));
        for control in guard.7.values().filter(|c| c.id != id && c.minor >= nova_proto::VOICE_TARGETS_MINOR) {
            let _ = control.sender.try_send(event.clone());
        }
        broadcast_schedule(&guard, &Notify::new());
    }
    Ok(Message::ControlVoiceDevicesResult(result))
}
