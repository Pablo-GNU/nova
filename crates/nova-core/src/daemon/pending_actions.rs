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
