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
            title: summary.into(),
            cwd: marker.clone(),
            detail: None,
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
