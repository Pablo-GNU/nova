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

fn vault_values(store: &Store, dir: &std::path::Path) -> Result<Vec<String>, String> {
    let vault = crate::services::secret_store::SecretStore::new(store, dir);
    let entries = vault.list()?;
    if entries.is_empty() {
        if !dir.join("secrets.key").try_exists().map_err(|_| "Clave ilegible")? { return Err("Clave ilegible".into()); }
        crate::services::secrets::Secrets::load_for_vault(dir, store)?;
    }
    entries.into_iter().map(|entry| vault.open(&entry.name).map(|(_, value)| value.expose().to_owned())).collect()
}

fn printable(text: &str) -> String {
    text.chars().map(|c| if super::secret_proposals::safe_text(&c.to_string()) { c } else { '�' }).collect()
}

fn has_secret(text: &str, secrets: &[String]) -> bool {
    secrets.iter().any(|secret| !secret.is_empty() && text.contains(secret))
}

fn value_has_secret(value: &NoticeValue, secrets: &[String]) -> bool {
    match value {
        NoticeValue::String(text) => has_secret(text, secrets),
        NoticeValue::Array(values) => values.iter().any(|value| value_has_secret(value, secrets)),
        NoticeValue::Object(values) => values.iter().any(|(key, value)| has_secret(key, secrets) || value_has_secret(value, secrets)),
        _ => has_secret(&value.text(), secrets),
    }
}

fn visible(text: &str, secrets: &Result<Vec<String>, String>, incomplete: &mut bool) -> String {
    let length = text.chars().count();
    match secrets {
        Err(_) => format!("(texto no mostrado) ({length} caracteres)"),
        Ok(secrets) if has_secret(text, secrets) => "(contiene un secreto)".into(),
        Ok(_) => {
            let safe = printable(text);
            if length > 200 {
                *incomplete = true;
                format!("{}…({length} caracteres)", safe.chars().take(200).collect::<String>())
            } else { safe }
        }
    }
}

// Keep duplicate keys: they are held by policy but still part of the effect shown to the user.
enum NoticeValue {
    Scalar(Value),
    Number(String),
    String(String),
    Array(Vec<NoticeValue>),
    Object(Vec<(String, NoticeValue)>),
}

impl NoticeValue {
    fn text(&self) -> String {
        match self { Self::String(value) => value.clone(), _ => self.compact() }
    }

    fn compact(&self) -> String {
        match self {
            Self::Scalar(value) => value.to_string(),
            Self::Number(value) => value.clone(),
            Self::String(value) => serde_json::to_string(value).expect("serialize string"),
            Self::Array(values) => format!("[{}]", values.iter().map(Self::compact).collect::<Vec<_>>().join(",")),
            Self::Object(values) => format!("{{{}}}", values.iter().map(|(key, value)| format!("{}:{}", serde_json::to_string(key).expect("serialize key"), value.compact())).collect::<Vec<_>>().join(",")),
        }
    }

    fn restore_numbers<'a>(&mut self, numbers: &mut impl Iterator<Item = &'a str>) {
        match self {
            Self::Scalar(value) if value.is_number() => if let Some(number) = numbers.next() { *self = Self::Number(number.into()); },
            Self::Array(values) => for value in values { value.restore_numbers(numbers); },
            Self::Object(values) => for (_, value) in values { value.restore_numbers(numbers); },
            _ => (),
        }
    }
}

fn valid_json_number(number: &[u8]) -> bool {
    let mut i = usize::from(number.first() == Some(&b'-'));
    if number.get(i) == Some(&b'0') { i += 1; }
    else if number.get(i).is_some_and(|c| (b'1'..=b'9').contains(c)) {
        i += 1;
        while number.get(i).is_some_and(u8::is_ascii_digit) { i += 1; }
    } else { return false; }
    if number.get(i) == Some(&b'.') {
        i += 1;
        let start = i;
        while number.get(i).is_some_and(u8::is_ascii_digit) { i += 1; }
        if i == start { return false; }
    }
    if matches!(number.get(i), Some(b'e' | b'E')) {
        i += 1;
        if matches!(number.get(i), Some(b'+' | b'-')) { i += 1; }
        let start = i;
        while number.get(i).is_some_and(u8::is_ascii_digit) { i += 1; }
        if i == start { return false; }
    }
    i == number.len()
}

// Parse with placeholders so even integers and exponents outside f64 survive unchanged.
fn normalize_numbers(text: &str) -> Option<(String, Vec<&str>)> {
    let bytes = text.as_bytes();
    let mut normalized = Vec::with_capacity(bytes.len());
    let mut tokens = Vec::new();
    let (mut index, mut quoted, mut escaped) = (0, false, false);
    while index < bytes.len() {
        let byte = bytes[index];
        if quoted {
            if escaped { escaped = false; }
            else if byte == b'\\' { escaped = true; }
            else if byte == b'"' { quoted = false; }
            normalized.push(byte);
            index += 1;
        } else if byte == b'"' {
            quoted = true;
            normalized.push(byte);
            index += 1;
        } else if byte == b'-' || byte.is_ascii_digit() {
            let start = index;
            index += 1;
            while index < bytes.len() && (bytes[index].is_ascii_digit() || matches!(bytes[index], b'.' | b'e' | b'E' | b'+' | b'-')) { index += 1; }
            if !valid_json_number(&bytes[start..index]) { return None; }
            tokens.push(&text[start..index]);
            normalized.push(b'0');
        } else {
            normalized.push(byte);
            index += 1;
        }
    }
    Some((String::from_utf8(normalized).ok()?, tokens))
}

impl<'de> serde::Deserialize<'de> for NoticeValue {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::{MapAccess, SeqAccess, Visitor};
        struct Parse;
        impl<'de> Visitor<'de> for Parse {
            type Value = NoticeValue;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("a JSON value") }
            fn visit_bool<E: serde::de::Error>(self, v: bool) -> Result<NoticeValue, E> { Ok(NoticeValue::Scalar(v.into())) }
            fn visit_i64<E: serde::de::Error>(self, v: i64) -> Result<NoticeValue, E> { Ok(NoticeValue::Scalar(v.into())) }
            fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<NoticeValue, E> { Ok(NoticeValue::Scalar(v.into())) }
            fn visit_f64<E: serde::de::Error>(self, v: f64) -> Result<NoticeValue, E> { serde_json::Number::from_f64(v).map(|n| NoticeValue::Scalar(Value::Number(n))).ok_or_else(|| E::custom("invalid number")) }
            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<NoticeValue, E> { Ok(NoticeValue::String(v.into())) }
            fn visit_unit<E: serde::de::Error>(self) -> Result<NoticeValue, E> { Ok(NoticeValue::Scalar(Value::Null)) }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<NoticeValue, A::Error> {
                let mut values = Vec::new();
                while let Some(value) = seq.next_element()? { values.push(value); }
                Ok(NoticeValue::Array(values))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<NoticeValue, A::Error> {
                let mut values = Vec::new();
                while let Some(entry) = map.next_entry()? { values.push(entry); }
                Ok(NoticeValue::Object(values))
            }
        }
        deserializer.deserialize_any(Parse)
    }
}

fn notice_detail(request: &Value, secrets: &Result<Vec<String>, String>) -> (String, usize) {
    let parsed = super::http_request::parse(request).ok();
    let Some(parsed) = parsed else { return ("Orden: HTTP".into(), 0) };
    let mut incomplete = false;
    let raw = parsed.url.split_once("://").map(|(_, rest)| rest).unwrap_or("");
    let suffix = raw.find(['/', '?', '#']).map(|i| &raw[i..]).unwrap_or("/");
    let (path, query) = suffix.split_once('?').unwrap_or((suffix, ""));
    let path = path.split('#').next().unwrap_or("");
    let mut safe_path = String::new();
    for (index, segment) in path.split('/').enumerate() {
        if index > 0 { safe_path.push('/'); }
        let random_like = segment.len() >= 12 && (segment.bytes().filter(u8::is_ascii_digit).count() >= 4 || segment.bytes().all(|c| c.is_ascii_hexdigit()));
        if random_like {
            safe_path.extend(segment.chars().take(4));
            safe_path.push('…');
            incomplete = true;
        } else { safe_path.push_str(segment); }
    }
    let path = match secrets {
        Ok(values) if has_secret(path, values) => "(contiene un secreto)".into(),
        _ => visible(&safe_path, secrets, &mut incomplete),
    };
    let host = visible(&parsed.origin.to_string(), secrets, &mut incomplete);
    let mut lines = vec![format!("Orden: {} {}{}", parsed.method, host, path)];
    if !query.is_empty() {
        for parameter in query.split('&') {
            let name = parameter.split('=').next().unwrap_or("");
            lines.push(format!("Parámetro: {}", visible(name, secrets, &mut incomplete)));
        }
    }
    let body = parsed.body.as_deref();
    let json_body = body.and_then(|body| normalize_numbers(body)).and_then(|(normalized, numbers)| serde_json::from_str::<NoticeValue>(&normalized).ok().map(|mut value| {
        value.restore_numbers(&mut numbers.into_iter());
        value
    }));
    let mut count = 0;
    if let Some(NoticeValue::Object(fields)) = json_body.as_ref() {
        for (key, value) in fields {
            let safe_key = visible(key, secrets, &mut incomplete);
            if key == "entity_id" {
                let values: Vec<&NoticeValue> = match value { NoticeValue::Array(values) => values.iter().collect(), _ => vec![value] };
                count += values.len();
                if values.is_empty() { lines.push(format!("{safe_key}: []")); }
                for entity in values {
                    let text = entity.text();
                    let rendered = match secrets {
                        Ok(values) if value_has_secret(entity, values) => "(contiene un secreto)".into(),
                        _ => visible(&text, secrets, &mut incomplete),
                    };
                    lines.push(format!("Dispositivo: {rendered}"));
                }
            } else {
                let text = value.text();
                let rendered = match secrets {
                    Ok(values) if value_has_secret(value, values) => "(contiene un secreto)".into(),
                    _ => visible(&text, secrets, &mut incomplete),
                };
                lines.push(format!("{safe_key}: {rendered}"));
            }
        }
    } else if let Some(body) = body {
        let length = body.chars().count();
        lines.push(format!("cuerpo: {} ({length} caracteres)", visible(body, secrets, &mut incomplete)));
    }
    if incomplete { lines.push("incompleto: true".into()); }
    (lines.join("\n"), count)
}

/// Stores the request and creates the approval item. Sends nothing.
pub(crate) fn hold(store: &Store, dir: &std::path::Path, request: &Value, summary: &str, now: i64) -> Result<i64, String> {
    store.transaction(|store| {
        let secrets = vault_values(store, dir);
        let (detail, entity_count) = notice_detail(request, &secrets);
        let mut unused = false;
        let summary = visible(summary, &secrets, &mut unused);
        let title = if entity_count > 20 { format!("Nova pide permiso: {summary} ({entity_count} dispositivos)") } else { format!("Nova pide permiso: {summary}") };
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
            detail: Some(format!("{title}\n{detail}")),
            title,
            cwd: marker.clone(),
            question_id: Some(marker),
            options: Some(vec!["Permitir".into(), "Rechazar".into()]),
            since: now,
            created_at: now,
            updated_at: now,
            resolved_at: None,
            resolution: None,
        };
        let (item, _) = store.upsert_attention(&item)?;
        store.insert_pending_action(item.id, &request.to_string(), &summary, now, now.saturating_add(TTL))?;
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

pub(crate) enum Outcome { Status(u16), Failed, Unknown }

pub(crate) fn finish(store: &Store, attention_id: i64, summary: &str, outcome: &Outcome, now: i64) -> Result<(), Error> {
    store.transaction(|store| {
        let row = store.pending_action(attention_id)?.ok_or_else(|| Error::InvalidState("Esta solicitud ya no está pendiente".into()))?;
        if row.state != "executing" { return Err(Error::InvalidState("Esta solicitud no se está ejecutando".into())); }
        store.delete_pending_action(attention_id)?;
        let success = matches!(outcome, Outcome::Status(status) if (200..300).contains(status));
        let unknown = matches!(outcome, Outcome::Unknown);
        let status = match outcome { Outcome::Status(status) => status.to_string(), _ => "error".into() };
        let params = if unknown { json!({"attention_id":attention_id}) } else { json!({"attention_id":attention_id,"status":status}) };
        store.append_audit(&NewAuditEntry { ts: now, actor: "core".into(), action: if unknown { "action.unknown" } else { "action.executed" }.into(), target_node: None, params_json: params.to_string(), outcome: if unknown { "unknown" } else if success { "ok" } else { "error" }.into() })?;
        let marker = format!("{PREFIX}outcome.{attention_id}");
        let notice = Attention { id: 0, node: "core".into(), session: marker.clone(), kind: "notice".into(), title: format!("{}: {summary}", if unknown { "No se sabe si se completó" } else if success { "Hecho" } else { "No se pudo" }), cwd: marker, detail: if unknown { Some("Comprueba su estado antes de pedirlo otra vez.".into()) } else if success { None } else { Some(format!("Resultado: {status}")) }, question_id: None, options: None, since: now, created_at: now, updated_at: now, resolved_at: None, resolution: None };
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
        let _permit = permits.try_acquire().map_err(|_| Outcome::Failed)?;
        let request = http_request::parse(&request).map_err(|_| Outcome::Failed)?;
        let resolved = shared.lock().map_err(|_| Outcome::Failed).and_then(|guard| http_request::resolve(&guard.0, &dir, &request).map_err(|_| Outcome::Failed))?;
        let sent = std::sync::atomic::AtomicBool::new(false);
        http_request::execute(&request, resolved, &sent).await.map(|reply| Outcome::Status(reply.status)).map_err(|failure| {
            if matches!(failure, http_request::Failure::Unknown | http_request::Failure::Timeout { sent: true }) || sent.load(std::sync::atomic::Ordering::Relaxed) { Outcome::Unknown } else { Outcome::Failed }
        })
    }.await.unwrap_or_else(|outcome| outcome);
    if let Ok(guard) = shared.lock() {
        if finish(&guard.0, attention_id, &summary, &outcome, super::serve::now()).is_err() { eprintln!("pending action: could not record outcome"); }
        crate::services::attention::broadcast_change(&guard.0, &guard.8, None, vec![]);
    }
}
