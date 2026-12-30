use std::path::Path;
use nova_proto::{Envelope, Message};
use super::serve::{now, Shared};
use crate::services::{skills, Actor, ServiceError};
use crate::storage::NewAuditEntry;

fn error(code: &str, message: impl Into<String>) -> ServiceError {
    ServiceError { code: code.into(), message: message.into() }
}
fn service_error(message: String) -> ServiceError {
    let code = if message == "Nombre de skill inválido" || message == "La skill está dañada: solo se puede borrar" { "invalid" } else { "internal" };
    error(code, message)
}
fn info(item: skills::SkillInfo, instructions: bool) -> nova_proto::SkillInfo {
    nova_proto::SkillInfo { name: item.skill.name, description: item.skill.description,
        enabled: item.enabled, updated_at: item.updated_at,
        instructions: instructions.then_some(item.skill.instructions) }
}
fn list(dir: &Path) -> Result<nova_proto::ControlSkillsResult, ServiceError> {
    Ok(nova_proto::ControlSkillsResult { skills: skills::list(dir).map_err(service_error)?.into_iter().map(|s| info(s, false)).collect() })
}

pub(super) fn handle(shared: &Shared, dir: &Path, turns: &crate::services::turns::TurnHub, id: &str, message: Message) -> Result<Message, ServiceError> {
    let guard = shared.lock().map_err(|_| error("internal", "store unavailable"))?;
    let (name, action) = match message {
        Message::ControlSkillsGet(request) => {
            let result = if let Some(name) = request.name {
                nova_proto::ControlSkillsResult { skills: skills::get(dir, &name).map_err(service_error)?.into_iter().map(|s| info(s, true)).collect() }
            } else { list(dir)? };
            return Ok(Message::ControlSkillsResult(result));
        }
        Message::ControlSkillSet(request) => {
            crate::services::approvals::refuse_unless_approver(&guard.0, id)?;
            let current = skills::get(dir, &request.name).map_err(service_error)?.ok_or_else(|| error("not_found", "No existe esa skill"))?;
            if current.damaged { return Err(service_error("La skill está dañada: solo se puede borrar".into())); }
            if current.enabled == request.enabled { return Ok(Message::ControlSkillsResult(list(dir)?)); }
            skills::set_enabled(dir, &request.name, request.enabled).map_err(service_error)?;
            (request.name, if request.enabled { "skill.enabled" } else { "skill.disabled" })
        }
        Message::ControlSkillDelete(request) => {
            crate::services::approvals::refuse_unless_approver(&guard.0, id)?;
            skills::get(dir, &request.name).map_err(service_error)?.ok_or_else(|| error("not_found", "No existe esa skill"))?;
            skills::delete(dir, &request.name).map_err(service_error)?;
            (request.name, "skill.deleted")
        }
        _ => return Err(error("unsupported", "unsupported control operation")),
    };
    let audit = NewAuditEntry { ts: now(), actor: Actor::Control(id.into()).as_audit(), action: action.into(), target_node: None, params_json: serde_json::json!({"name": name}).to_string(), outcome: "ok".into() };
    if let Err(e) = guard.0.append_audit(&audit) { eprintln!("skill audit failed: {e}"); }
    turns.request_settings_restart();
    let result = list(dir)?;
    let event = Envelope::new("skills-changed", "core", None, Message::ControlSkillsResult(result.clone()));
    for control in guard.7.values().filter(|c| c.id != id && c.minor >= nova_proto::SKILLS_MINOR) { let _ = control.sender.try_send(event.clone()); }
    Ok(Message::ControlSkillsResult(result))
}
