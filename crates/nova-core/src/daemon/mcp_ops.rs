//! Control-only MCP server configuration operations.
use std::{path::Path, time::{Duration, SystemTime, UNIX_EPOCH}};
use serde_json::{json, Value};
use crate::{services::{mcp_probe, mcp_store::{McpInput, McpStore}}, storage::{Error, NewAuditEntry, Store}};

fn invalid(message: impl Into<String>) -> Error { Error::InvalidState(message.into()) }
fn id(payload: &Value) -> Result<&str, Error> {
    payload.get("id").and_then(Value::as_str).filter(|s| !s.trim().is_empty()).ok_or_else(|| invalid("El campo id es obligatorio"))
}
fn new_id() -> Result<String, Error> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|_| invalid("No se pudo generar identificador"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}
fn timestamp() -> i64 { SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() as i64 }
fn audit(store: &Store, actor: &str, action: &str, id: &str, now: i64) -> Result<(), Error> {
    store.append_audit(&NewAuditEntry { ts:now, actor:actor.into(), action:format!("mcp.{action}"), target_node:None, params_json:json!({"server_id":id}).to_string(), outcome:"ok".into() })?;
    Ok(())
}
fn input(mcp: &McpStore<'_>, value: &Value, now: i64) -> Result<(McpInput, bool), Error> {
    let fields = value.as_object().ok_or_else(|| invalid("El campo server debe ser un objeto"))?;
    let previous = match fields.get("id") {
        None | Some(Value::Null) => None,
        Some(Value::String(id)) if !id.trim().is_empty() => Some(mcp.get(id).map_err(invalid)?),
        _ => return Err(invalid("El campo id debe ser un identificador válido")),
    };
    let update = previous.is_some();
    let mut data = if let Some(server) = previous {
        let mut data = serde_json::to_value(server).map_err(|_| invalid("Servidor MCP inválido"))?;
        data["env"] = json!({}); data["headers"] = json!({}); data
    } else {
        json!({"id":new_id()?, "name":"", "kind":"", "description":"", "enabled":true, "command":null, "args":[], "url":null, "env":{}, "headers":{}, "network":true, "binds":[], "created_at":now, "updated_at":now})
    };
    for key in ["name", "kind", "description", "enabled", "command", "args", "url", "env", "headers", "network", "binds"] {
        if let Some(value) = fields.get(key) { data[key] = value.clone(); }
    }
    data["updated_at"] = json!(now);
    Ok((serde_json::from_value(data).map_err(|_| invalid("Configuración MCP inválida"))?, update))
}

/// Invoked after successful configuration changes. T3 will connect this to the brain.
pub fn on_mcp_changed() {
    // T3: apply when idle
}

fn local_args(dir: &Path, id: &str) -> Result<Vec<String>, Error> {
    let dir = dir.to_str().ok_or_else(|| invalid("Ruta de estado inválida"))?;
    Ok(vec!["mcp-run".into(), "--state-dir".into(), dir.into(), "--server".into(), id.into()])
}

/// Execute an MCP operation. This function is not exposed through the operator socket.
pub async fn request(store: &Store, state_dir: &Path, actor: &str, action: &str, payload: &Value) -> Value {
    let result = request_inner(store, state_dir, actor, action, payload).await;
    match result {
        Ok(mut value) => { value["ok"] = json!(true); value },
        Err(Error::InvalidState(message)) => json!({"ok":false,"error":{"code":"invalid","message":message}}),
        Err(_) => json!({"ok":false,"error":{"code":"internal","message":"Error de almacenamiento"}}),
    }
}
async fn request_inner(store: &Store, dir: &Path, actor: &str, action: &str, payload: &Value) -> Result<Value, Error> {
    let mcp = McpStore::new(store, dir);
    let now = timestamp();
    match action {
        "list" => Ok(json!({"servers":mcp.list().map_err(invalid)?})),
        "upsert" => {
            let (input, update) = input(&mcp, payload, now)?;
            store.transaction(|store| {
                let server = if update { mcp.update(&input) } else { mcp.create(&input) }.map_err(invalid)?;
                audit(store, actor, action, &server.id, now)?;
                Ok(json!({"server":server}))
            })
        },
        "delete" => {
            let id = id(payload)?;
            store.transaction(|store| { mcp.delete(id).map_err(invalid)?; audit(store, actor, action, id, now)?; Ok(json!({})) })
        },
        "test" => {
            let id = id(payload)?;
            let resolved = mcp.resolved(id).map_err(invalid)?;
            let headers: Vec<_> = resolved.headers.into_iter().collect();
            let secrets: Vec<_> = resolved.env.into_values().chain(headers.iter().map(|(_, v)| v.clone())).filter(|v| !v.is_empty()).collect();
            let tools = if resolved.server.kind == "remote" {
                mcp_probe::probe_http(resolved.server.url.as_deref().ok_or_else(|| invalid("URL remota inválida"))?, &headers, Duration::from_secs(20)).await
            } else {
                let executable = std::env::current_exe().map_err(|_| invalid("No se pudo localizar nova-core"))?;
                let executable = executable.to_str().ok_or_else(|| invalid("Ruta ejecutable inválida"))?;
                mcp_probe::probe_stdio(executable, &local_args(dir, id)?, &[], Duration::from_secs(30)).await
            }.map_err(|e| {
                let mut message = e.to_string();
                for secret in &secrets { message = message.replace(secret, "[redactado]"); }
                invalid(message)
            })?;
            let tools: Vec<_> = tools.into_iter().map(|tool| {
                let mut name = tool.name; let mut description = tool.description;
                for secret in &secrets { name = name.replace(secret, "[redactado]"); description = description.replace(secret, "[redactado]"); }
                json!({"name":name,"description":description})
            }).collect();
            audit(store, actor, action, id, now)?;
            Ok(json!({"tools":tools}))
        },
        _ => Err(invalid("Operación MCP desconocida")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn local_probe_uses_sandbox_subcommand() {
        assert_eq!(local_args(Path::new("/state dir"), "server-id").unwrap(), ["mcp-run", "--state-dir", "/state dir", "--server", "server-id"]);
    }
}
