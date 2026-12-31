use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;
use std::fmt::Display;
use nova_control_core::{ClientError, ControlClient};

/// The complete set of client-only commands exposed to pages.
pub const COMMANDS: &[&str] = &[
    "attention_answer", "attention_dismiss", "desktop_answer", "desktop_stop",
    "desktop_dequeue", "mcp_list", "mcp_upsert", "mcp_delete", "mcp_test",
    "secret_list", "secret_upsert", "secret_delete", "email_accounts", "email_upsert",
    "email_delete", "email_test", "files_targets", "files_sessions", "schedule_upsert",
    "schedule_delete", "schedule_enable", "schedule_run_now", "schedule_runs",
    "conversation_list", "persona_set", "location_get", "location_set", "time_zone_get", "time_zone_set", "voice_targets_get", "voice_group_put", "voice_group_delete", "skills_get", "skill_set", "skill_delete", "style_get", "style_set", "brain_options_get",
    "brain_model_set", "quiet_get", "quiet_set", "quiet_schedule_save", "quiet_schedule_remove",
];

pub(crate) fn arg<T: DeserializeOwned>(args: &Value, name: &str) -> Result<T, String> {
    args.get(name).cloned().ok_or_else(|| format!("falta o no es válido: {name}"))
        .and_then(|value| serde_json::from_value(value)
            .map_err(|_| format!("falta o no es válido: {name}")))
}

pub(crate) fn optional<T: DeserializeOwned>(args: &Value, name: &str) -> Result<Option<T>, String> {
    if args.get(name).is_none() { Ok(None) } else { arg(args, name) }
}

fn json(result: Result<impl Serialize, impl Display>) -> Result<Value, String> {
    serde_json::to_value(result.map_err(|error| error.to_string())?)
        .map_err(|error| error.to_string())
}

fn brain_error(error: ClientError) -> String {
    match error {
        ClientError::Core { message, .. } => message,
        other => other.to_string(),
    }
}

/// Dispatch the closed set of commands that only need a control client.
pub async fn call(client: &ControlClient, name: &str, args: &Value) -> Result<Value, String> {
    match name {
        "attention_answer" => json(client.attention_answer(
            arg(args, "attentionId")?, arg(args, "value")?, optional(args, "values")?,
            optional(args, "following")?.unwrap_or_default()).await),
        "attention_dismiss" => json(client.attention_resolve(
            arg(args, "attentionId")?, None, true).await),
        "desktop_answer" => json(client.desktop_answer(
            arg(args, "requestId")?, arg(args, "accept")?).await),
        "desktop_stop" => json(client.desktop_stop(optional(args, "node")?).await),
        "desktop_dequeue" => json(client.desktop_dequeue(arg(args, "queueId")?).await),
        "mcp_list" => json(client.mcp_list().await),
        "mcp_upsert" => json(client.mcp_upsert(arg(args, "server")?).await),
        "mcp_delete" => json(client.mcp_delete(&arg::<String>(args, "id")?).await),
        "mcp_test" => json(client.mcp_test(&arg::<String>(args, "id")?).await),
        "secret_list" => json(client.secret_list().await),
        "secret_upsert" => json(client.secret_upsert(arg(args, "create")?, arg(args, "name")?,
            optional(args, "value")?, arg(args, "destinations")?).await),
        "secret_delete" => json(client.secret_delete(&arg::<String>(args, "name")?).await),
        "email_accounts" => json(client.email_accounts().await),
        "email_upsert" => json(client.email_upsert(arg(args, "account")?).await),
        "email_delete" => json(client.email_delete(&arg::<String>(args, "id")?).await),
        "email_test" => json(client.email_test(&arg::<String>(args, "id")?).await),
        "files_targets" => json(client.file_targets().await),
        "files_sessions" => json(client.session_list(&arg::<String>(args, "node")?).await
            .map(|result| result.sessions)),
        "schedule_upsert" => json(client.schedule_upsert(arg(args, "task")?).await),
        "schedule_delete" => json(client.schedule_delete(&arg::<String>(args, "id")?).await),
        "schedule_enable" => json(client.schedule_enable(
            &arg::<String>(args, "id")?, arg(args, "enabled")?).await),
        "schedule_run_now" => json(client.schedule_run_now(&arg::<String>(args, "id")?).await),
        "schedule_runs" => json(client.schedule_runs(
            &arg::<String>(args, "id")?, optional(args, "limit")?).await),
        "conversation_list" => json(client.conversation_list(optional(args, "cursor")?).await),
        "skills_get" => json(client.skills_get(optional(args, "name")?).await.map_err(brain_error)),
        "skill_set" => json(client.skill_set(arg(args, "name")?, arg(args, "enabled")?).await.map_err(brain_error)),
        "skill_delete" => json(client.skill_delete(arg(args, "name")?).await.map_err(brain_error)),
        "voice_targets_get" => json(client.voice_devices().await.map_err(brain_error)),
        "voice_group_put" => json(client.voice_group_put(optional(args, "id")?, arg(args, "name")?, arg(args, "devices")?).await.map_err(brain_error)),
        "voice_group_delete" => json(client.voice_group_delete(arg(args, "id")?).await.map_err(brain_error)),
        "location_get" => json(client.location().await),
        "location_set" => json(client.set_location(&arg::<String>(args, "location")?).await),
        "time_zone_get" => json(client.time_zone_get().await),
        "time_zone_set" => json(client.time_zone_set(arg(args, "setting")?).await),
        "persona_set" => {
            let persona: String = arg(args, "persona")?;
            if !matches!(persona.as_str(), "gentleman" | "neutral") {
                return Err("Personalidad inválida. Elegí Gentleman o Neutral.".into());
            }
            json(client.settings_set(&persona).await)
        }
        "style_get" => json(client.style_get().await),
        "style_set" => {
            let avatar: String = arg(args, "avatar")?;
            if !matches!(avatar.as_str(), "pablo" | "gentleman") {
                return Err("Avatar inválido".into());
            }
            let avatar = serde_json::from_value(Value::String(avatar))
                .map_err(|_| "falta o no es válido: avatar".to_string())?;
            json(client.style_set(avatar).await)
        }
        "brain_options_get" => json(client.brain_options_get().await.map_err(brain_error)),
        "brain_model_set" => {
            let provider: String = arg(args, "provider")?;
            let model: String = arg(args, "model")?;
            let level: String = arg(args, "level")?;
            let valid = (provider.is_empty() && model.is_empty() && level == "off")
                || (!provider.is_empty() && !model.is_empty()
                    && matches!(level.as_str(), "off" | "minimal" | "low" | "medium" |
                        "high" | "xhigh" | "max"));
            if !valid { return Err("Selección de cerebro inválida.".into()); }
            json(client.brain_model_set(&provider, &model, &level).await.map_err(brain_error))
        }
        "quiet_get" => json(client.quiet_get().await),
        "quiet_set" => json(client.quiet_set(arg(args, "targets")?, arg(args, "on")?).await),
        "quiet_schedule_save" => json(client.quiet_schedule_save(arg(args, "schedule")?).await),
        "quiet_schedule_remove" => json(client.quiet_schedule_remove(arg(args, "id")?).await),
        _ => Err("orden desconocida".into()),
    }
}

/// Dispatch a command against the session or its client.
pub async fn dispatch(
    session: std::sync::Arc<crate::conversations::OwnedSession>, name: &str, args: &Value,
) -> Result<Value, String> {
    let result = dispatch_inner(session.clone(), name, args).await;
    if session.host.kind() != crate::host::HostKind::Browser { return result; }
    let view = crate::host::Session { state: &session.state, host: &*session.host };
    match result {
        Ok(value) => Ok(crate::browser_files::seal(&view, value)),
        Err(error) => {
            let value = crate::browser_files::seal(&view, serde_json::json!({"error":error}));
            Err(value["error"].as_str().unwrap_or("No se pudo acceder al archivo").into())
        }
    }
}

async fn dispatch_inner(
    session: std::sync::Arc<crate::conversations::OwnedSession>, name: &str, args: &Value,
) -> Result<Value, String> {
    if session.host.kind() == crate::host::HostKind::Browser
        && matches!(name, "files_targets" | "files_sessions" | "files_received" |
            "files_outgoing" | "file_delete" | "file_send" | "attachment_preview") {
        crate::browser_files::entropy(&session)?;
    }
    if crate::session_commands::SESSION_COMMANDS.contains(&name) {
        return crate::session_commands::call_session(session, name, args).await;
    }
    if !COMMANDS.contains(&name) { return Err("orden desconocida".into()); }
    let client = session.state.client.lock().unwrap().clone().ok_or("Sin conexión")?;
    call(&client, name, args).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn voice_target_commands_are_registered() {
        for command in ["voice_targets_get", "voice_group_put", "voice_group_delete"] {
            assert!(COMMANDS.contains(&command), "missing {command}");
        }
    }

    #[test]
    fn time_zone_commands_are_registered_and_require_string_setting() {
        assert!(COMMANDS.contains(&"time_zone_get"));
        assert!(COMMANDS.contains(&"time_zone_set"));
        assert_eq!(arg::<String>(&json!({"setting":"auto"}), "setting").unwrap(), "auto");
        assert_eq!(arg::<String>(&json!({}), "setting").unwrap_err(), "falta o no es válido: setting");
    }

    #[test]
    fn location_commands_are_registered_and_require_string_location() {
        assert!(COMMANDS.contains(&"location_get"));
        assert!(COMMANDS.contains(&"location_set"));
        assert_eq!(arg::<String>(&json!({"location":"Villa Ejemplo"}), "location").unwrap(), "Villa Ejemplo");
        assert_eq!(arg::<String>(&json!({}), "location").unwrap_err(), "falta o no es válido: location");
    }

    #[test]
    fn arguments_are_checked_without_echoing_values() {
        assert_eq!(arg::<String>(&json!({}), "id").unwrap_err(), "falta o no es válido: id");
        assert_eq!(arg::<Option<String>>(&json!({"id": null}), "id").unwrap(), None);
        assert_eq!(arg::<u64>(&json!({"id": "secret"}), "id").unwrap_err(),
            "falta o no es válido: id");
        assert_eq!(arg::<u64>(&json!({"id": 9, "extra": true}), "id").unwrap(), 9);
    }
}
