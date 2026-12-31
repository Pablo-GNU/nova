use std::collections::HashSet;

use chrono::DateTime;
use crate::{daemon::serve::audit_attention, storage::{self, Attention, NodeStatus, Store}};

const WARN_SECS: i64 = 7 * 86_400;
const SESSION: &str = "nova.cert";
const KIND: &str = "failed";

pub struct Reconciled {
    pub raised: Vec<Attention>,
    pub resolved: Vec<Attention>,
}

pub fn reconcile(store: &Store, now: i64) -> storage::Result<Reconciled> {
    let zone = crate::services::time_zone::current();
    store.transaction(|store| {
        let mut result = Reconciled { raised: Vec::new(), resolved: Vec::new() };
        let mut eligible = HashSet::new();
        for node in store.list_nodes()? {
            if node.status == NodeStatus::Revoked { continue; }
            let expiry = store.list_certificates(&node.id)?.into_iter()
                .filter(|cert| cert.revoked_at.is_none()).map(|cert| cert.not_after).max();
            let Some(expiry) = expiry else { continue; };
            eligible.insert(node.id.clone());
            let open = store.open_attention(&node.id, SESSION, KIND)?;
            if expiry.saturating_sub(now) > WARN_SECS {
                if let Some(item) = open {
                    let item = store.resolve_attention(item.id, "cleared", now)?;
                    audit_attention(store, &item, "core", "attention.resolve", None, now)?;
                    result.resolved.push(item);
                }
                continue;
            }
            let early_since = expiry.saturating_sub(WARN_SECS);
            let since = if expiry <= now { expiry } else { early_since };
            let name = if node.display_name.is_empty() { &node.id } else { &node.display_name };
            let date = DateTime::from_timestamp(expiry, 0)
                .ok_or_else(|| storage::Error::InvalidState("invalid certificate expiry timestamp".into()))?
                .with_timezone(&zone).format("%d/%m/%Y");
            let (title, detail) = if expiry <= now {
                (format!("Certificado caducado: {name}"), format!("El certificado de {name} caducó el {date}. Hay que emparejar el equipo de nuevo."))
            } else {
                (format!("Certificado a punto de caducar: {name}"), format!("El certificado de {name} caduca el {date} y no se ha renovado. Enciende el equipo y conéctalo a Nova antes de esa fecha; si caduca, habrá que emparejarlo de nuevo."))
            };
            if let Some(old) = &open {
                if old.title == title && old.detail.as_deref() == Some(&detail) && old.since == since { continue; }
            } else {
                if store.resolved_attention_since(&node.id, SESSION, KIND, since)? { continue; }
                // Older versions stored expired notices with the early warning's timestamp.
                if expiry <= now && store.list_attention(false)?.iter().any(|item| {
                    item.node == node.id && item.session == SESSION && item.kind == KIND
                        && item.since == early_since && item.resolved_at.is_some()
                        && item.title.starts_with("Certificado caducado: ")
                }) { continue; }
            }
            let item = Attention { question: None, id: 0, node: node.id, session: SESSION.into(), kind: KIND.into(), title, cwd: String::new(), detail: Some(detail), question_id: None, options: None, since, created_at: now, updated_at: now, resolved_at: None, resolution: None };
            let (item, _) = store.upsert_attention(&item)?;
            audit_attention(store, &item, "core", "attention.create", None, now)?;
            result.raised.push(item);
        }
        for item in store.list_attention(true)? {
            if item.session == SESSION && item.kind == KIND && !eligible.contains(&item.node) {
                let item = store.resolve_attention(item.id, "cleared", now)?;
                audit_attention(store, &item, "core", "attention.resolve", None, now)?;
                result.resolved.push(item);
            }
        }
        Ok(result)
    })
}
