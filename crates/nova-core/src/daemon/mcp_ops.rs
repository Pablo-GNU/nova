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

/// Apply successful configuration changes at the next idle boundary.
pub(crate) fn on_mcp_changed(turns: &crate::services::turns::TurnHub) {
    turns.request_settings_restart();
}

pub(crate) fn local_args(dir: &Path, id: &str) -> Result<Vec<String>, Error> {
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
            let vault=crate::services::secret_store::SecretStore::new(store,dir);
            for name in &resolved.used_secrets { if vault.mark_used(name,now).is_err() { eprintln!("mcp: no se pudo registrar el uso del secreto"); } }
            let headers: Vec<_> = resolved.headers.into_iter().collect();
            let mut secrets: Vec<_> = resolved.env.into_values().chain(headers.iter().map(|(_, v)| v.clone())).chain(resolved.secret_values).filter(|v| !v.is_empty()).collect();
            secrets.sort_unstable_by_key(|s|std::cmp::Reverse(s.len())); secrets.dedup();
            let tools = if resolved.server.kind == "remote" {
                mcp_probe::probe_http_with_secrets(resolved.server.url.as_deref().ok_or_else(|| invalid("URL remota inválida"))?, &headers, &secrets, Duration::from_secs(20)).await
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
    #[tokio::test]
    async fn probe_redacts_embedded_bare_secret_in_tools_and_errors() {
        use crate::services::secret_store::{Destination,SecretStore};
        use tokio::{net::TcpListener,io::{AsyncReadExt,AsyncWriteExt}};
        use std::collections::BTreeMap;
        for fail in [false,true] {
            let listener=TcpListener::bind("127.0.0.1:0").await.unwrap(); let port=listener.local_addr().unwrap().port();
            let task=tokio::spawn(async move {
                for step in 0..if fail {1} else {3} {
                    let (mut socket,_)=listener.accept().await.unwrap(); let mut bytes=[0;8192]; let _=socket.read(&mut bytes).await.unwrap();
                    let body=if fail { json!({"jsonrpc":"2.0","id":1,"error":{"code":-1,"message":"bare-value"}}).to_string() } else if step==0 {json!({"jsonrpc":"2.0","id":1,"result":{}}).to_string()} else if step==1 {String::new()} else {json!({"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"bare-value","description":"bare-value"}]}}).to_string()};
                    socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
                }
            });
            let dir=tempfile::tempdir().unwrap(); let db=Store::open_in_memory().unwrap(); let vault=SecretStore::new(&db,dir.path()); let url=format!("http://localhost:{port}/"); vault.create("TOKEN","bare-value",vec![Destination::of_url(&url).unwrap()],"test",1).unwrap();
            let input=McpInput {id:"one".into(),name:"one".into(),kind:"remote".into(),description:String::new(),enabled:true,command:None,args:vec![],url:Some(url),env:BTreeMap::new(),headers:BTreeMap::from([("Authorization".into(),Some("prefix-${secret:TOKEN}-suffix".into()))]),network:true,binds:vec![],created_at:1,updated_at:1}; McpStore::new(&db,dir.path()).create(&input).unwrap();
            let value=request(&db,dir.path(),"test","test",&json!({"id":"one"})).await; task.await.unwrap(); let serialized=value.to_string(); assert!(!serialized.contains("bare-value"),"{serialized}");
            if fail {assert_eq!(value["error"]["message"],"Error del servidor: -1 [redactado]");} else { assert_eq!(value["tools"][0]["name"],"[redactado]"); assert_eq!(value["tools"][0]["description"],"[redactado]"); }
            assert!(vault.get("TOKEN").unwrap().last_used_at.is_some());
        }
    }
    async fn restart_case(busy: bool, changes: usize) {
        use crate::services::turns::TurnHub;
        use std::sync::Arc;
        use tokio::sync::{mpsc, watch, Notify};
        let (clients, client_watch) = watch::channel(None);
        let restart = Arc::new(Notify::new());
        let hub = TurnHub::new().with_settings(std::path::PathBuf::new(), restart.clone(), Arc::new(Notify::new()), client_watch);
        let (stop, shutdown) = watch::channel(false);
        let started = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let worker = tokio::spawn({ let hub = hub.clone(); let started = started.clone(); let release = release.clone(); async move {
            hub.worker(shutdown, move |_, _| { let started = started.clone(); let release = release.clone(); async move { started.notify_one(); release.notified().await; } }).await;
        }});
        if busy {
            let (out, _rx) = mpsc::channel(32);
            hub.enqueue(1, "chat".into(), nova_proto::ControlTextInput { attachments: Vec::new(), text: "hello".into(), timeout_secs: None }, "control".into(), out, 8).unwrap();
            tokio::time::timeout(Duration::from_secs(2), started.notified()).await.unwrap();
        }
        for _ in 0..changes { on_mcp_changed(&hub); }
        if busy {
            assert!(tokio::time::timeout(Duration::from_millis(100), restart.notified()).await.is_err());
            release.notify_one();
        }
        tokio::time::timeout(Duration::from_secs(2), restart.notified()).await.unwrap();
        let (brain, _peer) = tokio::io::duplex(8192);
        let (read, write) = tokio::io::split(brain);
        clients.send_replace(Some(crate::brain::client::BrainClient::new(read, write)));
        assert!(tokio::time::timeout(Duration::from_millis(150), restart.notified()).await.is_err(), "duplicate restart");
        stop.send(true).unwrap();
        worker.await.unwrap();
    }

    #[tokio::test]
    async fn mcp_change_idle_restarts_once() { restart_case(false, 1).await; }
    #[tokio::test]
    async fn mcp_change_waits_for_turn() { restart_case(true, 1).await; }
    #[tokio::test]
    async fn mcp_changes_coalesce_during_turn() { restart_case(true, 2).await; }

    #[test]
    fn local_probe_uses_sandbox_subcommand() {
        assert_eq!(local_args(Path::new("/state dir"), "server-id").unwrap(), ["mcp-run", "--state-dir", "/state dir", "--server", "server-id"]);
    }
}
