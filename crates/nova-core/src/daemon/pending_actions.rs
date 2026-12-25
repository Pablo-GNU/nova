use crate::storage::{Attention, Error, NewAuditEntry, Store};
use serde_json::{json, Value};

pub(crate) const PREFIX: &str = "nova.action.";
const TTL: i64 = 3600;
const MAX_PENDING: usize = 20;

fn request_identity(request: &Value) -> Value {
    let mut request = request.clone();
    if let Some(object) = request.as_object_mut() {
        object.remove("id");
    }
    request
}

fn notice_detail(request: &Value) -> Value {
    use crate::services::action_policy::{known_notice_path, safe_segment};
    let parsed = super::http_request::parse(request).ok();
    let method = parsed.as_ref().map(|r| r.method.as_str()).unwrap_or("HTTP");
    let host = parsed.as_ref().map(|r| r.origin.to_string()).unwrap_or_default();
    let path = parsed.as_ref().and_then(|r| r.url.split_once("://")).and_then(|(_, rest)| rest.find('/').map(|i| &rest[i..])).map(|s| s.split(['?', '#']).next().unwrap_or(""));
    let path = path.filter(|path| path.len() <= 80 && known_notice_path(path) && path.split('/').all(safe_segment));
    let body = parsed.as_ref().and_then(|r| r.body.as_deref()).and_then(|body| serde_json::from_str::<Value>(body).ok());
    let mut entities = Vec::new();
    let mut data = serde_json::Map::new();
    if let Some(fields) = body.as_ref().and_then(Value::as_object) {
        if let Some(value) = fields.get("entity_id") {
            let list: Vec<&str> = match value { Value::String(s) => vec![s], Value::Array(values) => values.iter().filter_map(Value::as_str).collect(), _ => vec![] };
            for id in list.into_iter().take(20) {
                if id.len() <= 60 && id.split('.').all(|part| !part.is_empty() && safe_segment(part)) { entities.push(id.to_owned()); }
            }
        }
        for (key, value) in fields {
            if key != "entity_id" && safe_segment(key) && (value.is_number() || value.is_boolean()) { data.insert(key.clone(), value.clone()); }
        }
    }
    json!({"method":method,"host":host,"path":path,"entity_ids":entities,"data":data})
}

/// Stores the request and creates the approval item. Sends nothing.
pub(crate) fn hold(store: &Store, request: &Value, summary: &str, now: i64) -> Result<i64, String> {
    store.transaction(|store| {
        let pending = store.list_pending_actions()?;
        let identity = request_identity(request);
        for action in &pending {
            if action.state == "pending" && action.expires_at > now {
                let existing: Value = serde_json::from_str(&action.request)
                    .map_err(|_| Error::InvalidState("Solicitud pendiente inválida".into()))?;
                if request_identity(&existing) == identity {
                    return Ok(action.attention_id);
                }
            }
        }
        if pending.len() >= MAX_PENDING {
            return Err(Error::InvalidState("Demasiadas acciones pendientes de aprobación".into()));
        }
        let mut random = [0u8; 16];
        getrandom::fill(&mut random)
            .map_err(|_| Error::InvalidState("No se pudo generar identificador".into()))?;
        let token: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
        let marker = format!("{PREFIX}{token}");
        let item = Attention {
            id: 0,
            node: "core".into(),
            session: marker.clone(),
            kind: "needs_you".into(),
            title: format!("Nova pide permiso: {summary}"),
            cwd: marker.clone(),
            detail: Some(notice_detail(request).to_string()),
            question_id: Some(marker),
            options: Some(vec!["Permitir".into(), "Rechazar".into()]),
            since: now,
            created_at: now,
            updated_at: now,
            resolved_at: None,
            resolution: None,
        };
        let (item, _) = store.upsert_attention(&item)?;
        store.insert_pending_action(item.id, &request.to_string(), summary, now, now.saturating_add(TTL))?;
        store.append_audit(&NewAuditEntry {
            ts: now,
            actor: "mcp".into(),
            action: "action.held".into(),
            target_node: None,
            params_json: json!({"attention_id": item.id}).to_string(),
            outcome: "ok".into(),
        })?;
        Ok(item.id)
    }).map_err(|error| error.to_string())
}

pub(crate) fn decide(store: &Store, attention_id: i64, value: &str, actor: &str, now: i64) -> Result<Option<Value>, crate::services::ServiceError> {
    use crate::services::{approvals, ServiceError};
    let invalid = |message: &str| ServiceError { code: "invalid".into(), message: message.into() };
    let accept = match value.trim().to_lowercase().as_str() {
        "sí" | "si" | "permitir" | "acepto" | "hazlo" | "ok" | "yes" | "y" | "allow" | "accept" => true,
        "no" | "rechazar" | "deniego" | "n" | "deny" | "reject" => false,
        _ => return Err(invalid("Responde Permitir o Rechazar")),
    };
    const FORBIDDEN: &str = "Apruébalo en el móvil o en el PC";
    store.transaction(|store| {
        if let Some(id) = actor.strip_prefix("control:") {
            approvals::refuse_unless_approver(store, id).map_err(|_| Error::InvalidState(FORBIDDEN.into()))?;
        } else if actor != "operator" {
            return Err(Error::InvalidState(FORBIDDEN.into()));
        }
        let item = store.get_attention(attention_id)?;
        let row = store.pending_action(attention_id)?.ok_or_else(|| Error::InvalidState("Esta solicitud ya no está pendiente".into()))?;
        if item.resolved_at.is_some() || !item.session.starts_with(PREFIX) || row.state != "pending" {
            return Err(Error::InvalidState("Esta solicitud ya no está pendiente".into()));
        }
        if now >= row.expires_at {
            return Err(Error::InvalidState("Esta solicitud ha caducado".into()));
        }
        let request = if accept {
            let request = serde_json::from_str(&row.request).map_err(|_| Error::InvalidState("Solicitud pendiente inválida".into()))?;
            if !store.claim_pending_action(attention_id)? { return Err(Error::InvalidState("Esta solicitud ya no está pendiente".into())); }
            Some(request)
        } else {
            store.delete_pending_action(attention_id)?;
            None
        };
        store.resolve_attention(attention_id, if accept { "allowed" } else { "rejected" }, now)?;
        store.append_audit(&NewAuditEntry { ts: now, actor: actor.into(), action: if accept { "action.allowed" } else { "action.rejected" }.into(), target_node: None, params_json: json!({"attention_id": attention_id}).to_string(), outcome: "ok".into() })?;
        Ok(request)
    }).map_err(|error| match error {
        Error::InvalidState(ref message) if message == FORBIDDEN => ServiceError { code: "forbidden".into(), message: FORBIDDEN.into() },
        error => ServiceError::from(error),
    })
}

pub(crate) fn finish(store: &Store, attention_id: i64, summary: &str, outcome: &Result<u16, String>, now: i64) -> Result<(), Error> {
    store.transaction(|store| {
        let row = store.pending_action(attention_id)?.ok_or_else(|| Error::InvalidState("Esta solicitud ya no está pendiente".into()))?;
        if row.state != "executing" { return Err(Error::InvalidState("Esta solicitud no se está ejecutando".into())); }
        store.delete_pending_action(attention_id)?;
        let success = matches!(outcome, Ok(status) if (200..300).contains(status));
        let status = outcome.as_ref().map(|status| status.to_string()).unwrap_or_else(|_| "error".into());
        store.append_audit(&NewAuditEntry { ts: now, actor: "core".into(), action: "action.executed".into(), target_node: None, params_json: json!({"attention_id":attention_id,"status":status}).to_string(), outcome: if success { "ok" } else { "error" }.into() })?;
        let marker = format!("{PREFIX}outcome.{attention_id}");
        let notice = Attention { id: 0, node: "core".into(), session: marker.clone(), kind: "notice".into(), title: format!("{}: {summary}", if success { "Hecho" } else { "No se pudo" }), cwd: marker, detail: if success { None } else { Some(format!("Resultado: {status}")) }, question_id: None, options: None, since: now, created_at: now, updated_at: now, resolved_at: None, resolution: None };
        store.upsert_attention(&notice)?;
        Ok(())
    })
}

/// Expire only unclaimed actions; execution is never started by maintenance.
pub(crate) fn expire(store: &Store, now: i64) -> Result<Vec<i64>, Error> {
    store.transaction(|store| {
        let mut expired = Vec::new();
        for row in store.list_pending_actions()? {
            if row.state != "pending" || now < row.expires_at { continue; }
            store.delete_pending_action(row.attention_id)?;
            let item = store.get_attention(row.attention_id)?;
            if item.resolved_at.is_none() {
                store.resolve_attention(row.attention_id, "expired", now)?;
                expired.push(row.attention_id);
            }
            store.append_audit(&NewAuditEntry { ts: now, actor: "core".into(), action: "action.expired".into(), target_node: None, params_json: json!({"attention_id":row.attention_id}).to_string(), outcome: "ok".into() })?;
        }
        Ok(expired)
    })
}

/// A previously claimed action has an unknown outcome and must never be retried.
pub(crate) fn recover(store: &Store, now: i64) -> Result<(), Error> {
    store.transaction(|store| {
        for row in store.list_pending_actions()? {
            if row.state != "executing" { continue; }
            store.delete_pending_action(row.attention_id)?;
            store.append_audit(&NewAuditEntry { ts: now, actor: "core".into(), action: "action.unknown".into(), target_node: None, params_json: json!({"attention_id":row.attention_id}).to_string(), outcome: "unknown".into() })?;
            let marker = format!("{PREFIX}outcome.{}", row.attention_id);
            let item = Attention { id: 0, node: "core".into(), session: marker.clone(), kind: "notice".into(), title: format!("No se sabe si se completó: {}", row.summary), cwd: marker, detail: None, question_id: None, options: None, since: now, created_at: now, updated_at: now, resolved_at: None, resolution: None };
            store.upsert_attention(&item)?;
        }
        Ok(())
    })?;
    expire(store, now)?;
    Ok(())
}

pub(crate) async fn run(shared: crate::daemon::serve::Shared, dir: std::path::PathBuf, request: Value, attention_id: i64, permits: std::sync::Arc<tokio::sync::Semaphore>) {
    use super::http_request;
    let summary = shared.lock().ok().and_then(|guard| guard.0.pending_action(attention_id).ok().flatten()).map(|row| row.summary).unwrap_or_else(|| "la acción".into());
    let outcome = async {
        let _permit = permits.try_acquire().map_err(|_| "busy".to_owned())?;
        let request = http_request::parse(&request).map_err(|_| "invalid".to_owned())?;
        let resolved = shared.lock().map_err(|_| "store".to_owned()).and_then(|guard| http_request::resolve(&guard.0, &dir, &request).map_err(|_| "denied".to_owned()))?;
        let sent = std::sync::atomic::AtomicBool::new(false);
        http_request::execute(&request, resolved, &sent).await.map(|reply| reply.status).map_err(|_| "failed".to_owned())
    }.await;
    if let Ok(guard) = shared.lock() {
        if finish(&guard.0, attention_id, &summary, &outcome, super::serve::now()).is_err() { eprintln!("pending action: could not record outcome"); }
        crate::services::attention::broadcast_change(&guard.0, &guard.8, None, vec![]);
    }
}
