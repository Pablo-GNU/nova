//! Shared JSON operations for email accounts and confirmation requests.
use std::path::Path;
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use crate::{services::{email_store::{EmailAccount, EmailInput, EmailStore}, mail::{MailService, Permissions, PreparedKind, PreparedMessage, SearchQuery}, mail_net::NetworkMailTransport}, storage::{Attention, Error, NewAuditEntry, Store}};
pub use crate::services::mail::{MailError, MailTransport, MailSummary, RawMail};
pub use crate::services::mail::SearchQuery as MailSearchQuery;

pub trait MailFactory {
    type Transport: MailTransport;
    fn transport(&self, store: &EmailStore<'_>, account: &EmailAccount) -> Result<Self::Transport, MailError>;
    async fn test_connection(&self, store: &EmailStore<'_>, account: &EmailAccount) -> Result<(), MailError>;
}

pub struct NetworkFactory;
impl MailFactory for NetworkFactory {
    type Transport = NetworkMailTransport;
    fn transport(&self, store: &EmailStore<'_>, account: &EmailAccount) -> Result<Self::Transport, MailError> {
        NetworkMailTransport::from_store(store, account.clone())
    }
    async fn test_connection(&self, store: &EmailStore<'_>, account: &EmailAccount) -> Result<(), MailError> {
        self.transport(store, account)?.test_connection().await
    }
}

fn invalid(message: impl Into<String>) -> Error { Error::InvalidState(message.into()) }
fn required<'a>(v: &'a Value, key: &str) -> Result<&'a str, Error> {
    v.get(key).and_then(Value::as_str).filter(|s| !s.trim().is_empty()).ok_or_else(|| invalid(format!("El campo {key} es obligatorio")))
}
fn mail_error(e: MailError) -> Error { invalid(e.user_message()) }
fn store_error(e: String) -> Error { invalid(e) }
fn random_id() -> Result<String, Error> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|_| invalid("No se pudo generar identificador"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}
fn strings(v: &Value, key: &str, required_field: bool) -> Result<Vec<String>, Error> {
    match v.get(key) {
        None if !required_field => Ok(vec![]),
        Some(Value::Array(values)) if !required_field || !values.is_empty() => values.iter().map(|x| x.as_str().filter(|s| !s.trim().is_empty()).map(str::to_owned).ok_or_else(|| invalid(format!("{key} inválido")))).collect(),
        _ => Err(invalid(format!("{key} inválido"))),
    }
}
fn account_input(v: &Value, previous: Option<EmailAccount>, now: i64) -> Result<EmailInput, Error> {
    let mut a = match previous.clone() { Some(a) => a, None => EmailAccount { id: random_id()?, name: String::new(), address: String::new(), imap_host: String::new(), imap_port: 0, imap_tls: String::new(), smtp_host: String::new(), smtp_port: 0, smtp_tls: String::new(), username: String::new(), can_read: false, can_send: false, can_reply: false, created_at: now, updated_at: now } };
    macro_rules! text { ($field:ident) => { if v.get(stringify!($field)).is_some() { a.$field = required(v, stringify!($field))?.into(); } }; }
    macro_rules! boolean { ($field:ident) => { if let Some(value) = v.get(stringify!($field)) { a.$field = value.as_bool().ok_or_else(|| invalid(concat!(stringify!($field), " inválido")))?; } }; }
    macro_rules! port { ($field:ident) => { if let Some(value) = v.get(stringify!($field)) { a.$field = value.as_u64().and_then(|n| u32::try_from(n).ok()).ok_or_else(|| invalid("Puerto inválido"))?; } }; }
    text!(name); text!(address); text!(imap_host); text!(imap_tls); text!(smtp_host); text!(smtp_tls); text!(username);
    boolean!(can_read); boolean!(can_send); boolean!(can_reply); port!(imap_port); port!(smtp_port);
    a.updated_at = now;
    let password = match v.get("password") { None | Some(Value::Null) => None, Some(Value::String(s)) if s.is_empty() => None, Some(Value::String(s)) => Some(s.clone()), _ => return Err(invalid("Contraseña inválida")) };
    if previous.is_none() && password.is_none() { return Err(invalid("Falta la contraseña de aplicación.")); }
    if let Some(old) = &previous {
        if password.is_none() && (old.imap_host != a.imap_host || old.imap_port != a.imap_port || old.smtp_host != a.smtp_host || old.smtp_port != a.smtp_port || old.username != a.username || old.address != a.address) {
            return Err(invalid("Si cambias el servidor o el usuario, vuelve a escribir la contraseña."));
        }
    }
    Ok(EmailInput { account: a, password })
}
fn audit(store: &Store, actor: &str, action: &str, id: &str, body: Option<&str>, now: i64) -> Result<(), Error> {
    let mut data = json!({"account_id": id});
    if let Some(body) = body {
        let hash = format!("{:x}", Sha256::digest(body.as_bytes()));
        data["body_sha256_prefix"] = json!(&hash[..16]);
        data["body_length"] = json!(body.len());
    }
    store.append_audit(&NewAuditEntry { ts: now, actor: actor.into(), action: format!("email.{action}"), target_node: None, params_json: data.to_string(), outcome: "ok".into() })?;
    Ok(())
}
fn service<F: MailFactory>(factory: &F, email: &EmailStore<'_>, a: &EmailAccount) -> Result<MailService<F::Transport>, Error> {
    let transport = factory.transport(email, a).map_err(mail_error)?;
    Ok(MailService::new(transport, Permissions { read: a.can_read, send: a.can_send, reply: a.can_reply }, &a.address))
}

/// Operator email access is restricted independently of the caller-supplied actor.
pub fn operator_forbidden(v: &Value, expected: &str) -> Option<Value> {
    let supplied = v.get("brain_token").and_then(Value::as_str).unwrap_or("").as_bytes();
    let expected = expected.as_bytes();
    if !bool::from(supplied.ct_eq(expected)) || expected.is_empty() || matches!(v["action"].as_str(), Some("accounts_create" | "accounts_update" | "accounts_delete" | "accounts_test")) {
        Some(json!({"id":v.get("id"),"ok":false,"error":{"code":"forbidden","message":"El correo solo está disponible para Nova"}}))
    } else { None }
}

/// The factory supplies a transport per account, permitting tests to inject a fake.
pub async fn operator_request<F: MailFactory>(store: &Store, dir: &Path, factory: &F, v: &Value, token: &str, now: i64) -> Value {
    if let Some(response) = operator_forbidden(v, token) { return response; }
    request(store, dir, factory, v, "mcp", now).await
}

/// The factory supplies a transport per account, permitting tests to inject a fake.
pub async fn request<F: MailFactory>(store: &Store, dir: &Path, factory: &F, v: &Value, actor: &str, now: i64) -> Value {
    let id = v.get("id").cloned().unwrap_or(Value::Null);
    let action = v["action"].as_str().unwrap_or("");
    if actor == "mcp" && matches!(action, "accounts_create" | "accounts_update" | "accounts_delete" | "accounts_test") {
        return json!({"id":id,"ok":false,"error":{"code":"forbidden","message":"Operación no permitida"}});
    }
    let result = request_inner(store, dir, factory, v, actor, now).await;
    match result {
        Ok(mut value) => { value["id"] = id; value["ok"] = json!(true); value }
        Err(Error::InvalidState(message)) if (action == "send_request" && message == MailError::Permission("enviar").user_message()) || (action == "reply_request" && message == MailError::Permission("responder").user_message()) => json!({"id":id,"ok":false,"error":{"code":"forbidden","message":message}}),
        Err(Error::InvalidState(message)) => json!({"id":id,"ok":false,"error":{"code":"invalid","message":message}}),
        Err(_) => json!({"id":id,"ok":false,"error":{"code":"internal","message":"Error de almacenamiento"}}),
    }
}

const CONFIRM_PREFIX: &str = "nova.email.confirm:";
const CONFIRM_TTL: i64 = 24 * 60 * 60;

struct OutboxMessage {
    account_id: String,
    prepared: PreparedMessage,
    body: String,
}

#[derive(Debug, PartialEq, Eq)]
pub enum DeliveryOutcome { Sent, Failed(String), Unknown(String), Discarded }

/// Claim before SMTP: a crash or cancellation can never cause a duplicate send.
pub async fn answer_confirmation<F: MailFactory>(store: &Store, dir: &Path, factory: &F, attention_id: i64, answer: &str, actor: &str, now: i64) -> Result<DeliveryOutcome, Error> {
    if actor == "mcp" { return Err(invalid("Esta solicitud requiere confirmación humana")); }
    let item = store.get_attention(attention_id)?;
    if item.resolved_at.is_some() || item.kind != "needs_you" || !item.session.starts_with(CONFIRM_PREFIX) { return Err(invalid("Este envío ya no está pendiente")); }
    let accept = match answer.trim().to_lowercase().as_str() {
        "enviar" | "sí" | "si" | "ok" | "envíalo" | "send" | "yes" => true,
        "descartar" | "no" | "rechazar" | "discard" => false,
        _ => return Err(invalid("Responde Enviar o Descartar")),
    };
    let (message, confirmed_from) = store.transaction(|store| {
        let item = store.get_attention(attention_id)?;
        let outbox_id = item.session.strip_prefix(CONFIRM_PREFIX).ok_or_else(|| invalid("Este envío ya no está pendiente"))?;
        if item.kind != "needs_you" || item.resolved_at.is_some() { return Err(invalid("Este envío ya no está pendiente")); }
        let row: Option<(String, String, String, String, String, String, Option<String>, Option<String>, i64, String)> = store.conn.query_row(
            "SELECT account_id,kind,to_json,cc_json,subject,body,in_reply_to,references_json,created_at,status FROM email_outbox WHERE id=?1", [outbox_id],
            |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get(6)?,r.get(7)?,r.get(8)?,r.get(9)?)),
        ).optional()?;
        let (account_id, kind, to, cc, subject, body, in_reply_to, references, created_at, status) = row.ok_or_else(|| invalid("Este envío ya no está pendiente"))?;
        if status != "pending" { return Err(invalid("Este envío ya no está pendiente")); }
        if now >= created_at.saturating_add(CONFIRM_TTL) { return Err(invalid("Este envío ya no está pendiente")); }
        let parse = |value: &str| serde_json::from_str(value).map_err(|e| Error::Corrupt(format!("Correo pendiente inválido: {e}")));
        let prepared = PreparedMessage {
            kind: match kind.as_str() { "send" => PreparedKind::Send, "reply" => PreparedKind::Reply, _ => return Err(Error::Corrupt("Tipo de correo inválido".into())) },
            to: parse(&to)?, cc: parse(&cc)?, subject, in_reply_to,
            references: references.map(|s| serde_json::from_str(&s).map_err(|e| Error::Corrupt(format!("Referencias inválidas: {e}")))).transpose()?,
        };
        let confirmed_from = item.detail.as_deref().and_then(|d| d.lines().next()).and_then(|s| s.strip_prefix("De: ")).ok_or_else(|| Error::Corrupt("Remitente confirmado ausente".into()))?.to_owned();
        store.guard_write()?;
        let status = if accept { "unknown" } else { "rejected" };
        let changed = store.conn.execute("UPDATE email_outbox SET status=?2,decided_at=?3 WHERE id=?1 AND status='pending'", params![outbox_id,status,now])?;
        if changed != 1 { return Err(invalid("Este envío ya no está pendiente")); }
        store.resolve_attention(attention_id, if accept { "allowed" } else { "rejected" }, now)?;
        audit(store, actor, if accept { "confirmation_allowed" } else { "confirmation_rejected" }, &account_id, None, now)?;
        Ok((OutboxMessage { account_id, prepared, body }, confirmed_from))
    })?;
    if !accept { return Ok(DeliveryOutcome::Discarded); }
    let email = EmailStore::new(store, dir);
    let result = match email.get(&message.account_id) {
        Err(_) => Err(MailError::Other("Cuenta de correo no encontrada".into())),
        Ok(account) if account.address != confirmed_from => Err(MailError::Other("La dirección de la cuenta cambió desde la confirmación".into())),
        Ok(account) => match factory.transport(&email, &account) {
            Err(error) => Err(error),
            Ok(transport) => MailService::new(transport, Permissions { read:account.can_read, send:account.can_send, reply:account.can_reply }, &account.address).send_prepared(&message.prepared, &message.body).await,
        },
    };
    let outcome = match result {
        Ok(()) => DeliveryOutcome::Sent,
        Err(error @ (MailError::Timeout | MailError::Unknown)) => DeliveryOutcome::Unknown(error.user_message()),
        Err(error) => DeliveryOutcome::Failed(error.user_message()),
    };
    let (status, result) = match &outcome {
        DeliveryOutcome::Sent => ("sent", None),
        DeliveryOutcome::Failed(message) => ("failed", Some(message)),
        DeliveryOutcome::Unknown(message) => ("unknown", Some(message)),
        DeliveryOutcome::Discarded => unreachable!(),
    };
    store.transaction(|store| {
        store.guard_write()?;
        store.conn.execute("UPDATE email_outbox SET status=?2,result=?3 WHERE id=(SELECT substr(session, ?4) FROM attention WHERE id=?1) AND status='unknown'", params![attention_id,status,result,(CONFIRM_PREFIX.len()+1) as i64])?;
        audit(store, actor, &format!("confirmation_{status}"), &message.account_id, None, now)?;
        if let Some(error) = result {
            let confirmation = store.get_attention(attention_id)?;
            let outbox_id = confirmation.session.strip_prefix(CONFIRM_PREFIX).ok_or_else(|| Error::Corrupt("Correo pendiente inválido".into()))?;
            let marker = format!("nova.email.result:{outbox_id}");
            let title = if status == "unknown" { "No se sabe si el correo se envió" } else { "No se pudo enviar el correo" };
            let warning = if status == "unknown" { "\nRevisa la carpeta Enviados antes de volver a intentarlo." } else { "" };
            let detail = format!("Asunto: {}\nPara: {}\nCc: {}\n{}{}", message.prepared.subject, message.prepared.to.join(", "), message.prepared.cc.join(", "), error, warning);
            let item = Attention { id:0, node:"core".into(), session:marker.clone(), kind:"failed".into(), title:title.into(), cwd:marker, detail:Some(detail), question_id:None, options:None, since:now, created_at:now, updated_at:now, resolved_at:None, resolution:None };
            store.upsert_attention(&item)?;
        }
        Ok(())
    })?;
    Ok(outcome)
}

pub fn expire_confirmations(store: &Store, now: i64) -> Result<Vec<i64>, Error> {
    store.transaction(|store| {
        let mut expired = Vec::new();
        for item in store.list_attention(false)? {
            let Some(id) = item.session.strip_prefix(CONFIRM_PREFIX) else { continue };
            store.guard_write()?;
            let changed = store.conn.execute("UPDATE email_outbox SET status='expired',decided_at=?2 WHERE id=?1 AND status='pending' AND created_at<=?3", params![id,now,now.saturating_sub(CONFIRM_TTL)])?;
            if changed == 1 {
                store.resolve_attention(item.id, "expired", now)?;
                let account_id: String = store.conn.query_row("SELECT account_id FROM email_outbox WHERE id=?1", [id], |r| r.get(0))?;
                audit(store, "core", "confirmation_expired", &account_id, None, now)?;
                expired.push(item.id);
            }
        }
        Ok(expired)
    })
}

async fn request_inner<F: MailFactory>(store: &Store, dir: &Path, factory: &F, v: &Value, actor: &str, now: i64) -> Result<Value, Error> {
    let email = EmailStore::new(store, dir);
    let action = v["action"].as_str().unwrap_or("");
    match action {
        "accounts_list" => Ok(json!({"accounts":email.list().map_err(store_error)?})),
        "accounts_create" | "accounts_update" => {
            let previous = if action == "accounts_update" { Some(email.get(required(v,"account_id")?).map_err(store_error)?) } else { None };
            let input = account_input(v, previous, now)?;
            store.transaction(|store| {
                let a = if action == "accounts_create" { email.create(&input) } else { email.update(&input) }.map_err(store_error)?;
                audit(store, actor, action, &a.id, None, now)?;
                Ok(json!({"account":a}))
            })
        }
        "accounts_delete" => {
            let account_id = required(v,"account_id")?;
            store.transaction(|store| { email.delete(account_id).map_err(store_error)?; audit(store, actor, action, account_id, None, now)?; Ok(json!({"deleted":true})) })
        }
        "accounts_test" => {
            let a = email.get(required(v,"account_id")?).map_err(store_error)?;
            factory.test_connection(&email, &a).await.map_err(mail_error)?;
            audit(store, actor, action, &a.id, None, now)?;
            Ok(json!({"tested":true}))
        }
        "search" | "read" | "send_request" | "reply_request" => {
            let a = email.get(required(v,"account_id")?).map_err(store_error)?;
            let svc = service(factory, &email, &a)?;
            if action == "search" {
                let folder = required(v,"folder")?;
                let since = match v.get("since") { None | Some(Value::Null) => None, Some(Value::String(s)) => Some(chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d").map_err(|_| invalid("Fecha inválida"))?), _ => return Err(invalid("Fecha inválida")) };
                let q = SearchQuery { from:v.get("from").and_then(Value::as_str).map(str::to_owned), subject:v.get("subject").and_then(Value::as_str).map(str::to_owned), since, unseen:v.get("unseen").and_then(Value::as_bool).unwrap_or(false) };
                let limit = match v.get("limit") {
                    None => 20,
                    Some(value) => match value.as_u64() {
                        Some(n @ 1..=50) => n as usize,
                        Some(n) if n > 50 => return Err(invalid("Como máximo 50 resultados.")),
                        _ => return Err(invalid("Límite inválido")),
                    },
                };
                let messages = svc.search(folder, &q, limit).await.map_err(mail_error)?;
                let mut result = json!({"messages":messages.iter().map(|m| json!({"uid":m.uid,"from":m.from,"to":m.to,"subject":m.subject,"date":m.date,"unseen":m.unseen,"snippet":m.snippet})).collect::<Vec<_>>()});
                if q.from.as_deref().is_some_and(|s| !s.is_ascii()) || q.subject.as_deref().is_some_and(|s| !s.is_ascii()) {
                    result["note"] = json!("Solo se han revisado los 50 correos más recientes de la carpeta.");
                }
                return Ok(result);
            }
            if action == "read" {
                let uid = v["uid"].as_u64().and_then(|n| u32::try_from(n).ok()).filter(|n| *n > 0).ok_or_else(|| invalid("UID inválido"))?;
                let m = svc.fetch(required(v,"folder")?, uid).await.map_err(mail_error)?;
                return Ok(json!({"message":{"uid":m.uid,"from":m.from,"to":m.to,"cc":m.cc,"subject":m.subject,"date":m.date,"unseen":m.unseen,"snippet":m.snippet,"body":m.body}}));
            }
            let body = v.get("body").and_then(Value::as_str).ok_or_else(|| invalid("El campo body es obligatorio"))?;
            let prepared = if action == "send_request" {
                if !a.can_send { return Err(mail_error(MailError::Permission("enviar"))); }
                PreparedMessage { kind:PreparedKind::Send, to:strings(v,"to",true)?, cc:strings(v,"cc",false)?, subject:required(v,"subject")?.into(), in_reply_to:None, references:None }
            } else {
                let uid = v["uid"].as_u64().and_then(|n| u32::try_from(n).ok()).filter(|n| *n > 0).ok_or_else(|| invalid("UID inválido"))?;
                let reply_all = match v.get("reply_all") { None => false, Some(value) => value.as_bool().ok_or_else(|| invalid("reply_all inválido"))? };
                svc.prepare_reply(required(v,"folder")?, uid, reply_all).await.map_err(mail_error)?
            };
            let outbox_id = random_id()?;
            // Persist an uncertain outcome before SMTP, so interruption cannot imply a safe retry.
            store.transaction(|store| {
                store.guard_write()?;
                store.conn.execute("INSERT INTO email_outbox (id,account_id,kind,to_json,cc_json,subject,body,in_reply_to,references_json,requested_by,created_at,decided_at,status) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?11,'unknown')", params![outbox_id,a.id,if prepared.kind == PreparedKind::Send { "send" } else { "reply" },serde_json::to_string(&prepared.to).map_err(|e| invalid(e.to_string()))?,serde_json::to_string(&prepared.cc).map_err(|e| invalid(e.to_string()))?,prepared.subject,body,prepared.in_reply_to,prepared.references.as_ref().map(serde_json::to_string).transpose().map_err(|e| invalid(e.to_string()))?,actor,now])?;
                audit(store, actor, action, &a.id, Some(body), now)?;
                Ok(())
            })?;
            let outcome = svc.send_prepared(&prepared, body).await;
            let (status, result) = match &outcome {
                Ok(()) => ("sent", None),
                Err(error @ (MailError::Timeout | MailError::Unknown)) => ("unknown", Some(error.user_message())),
                Err(error) => ("failed", Some(error.user_message())),
            };
            store.transaction(|store| {
                store.guard_write()?;
                store.conn.execute("UPDATE email_outbox SET status=?2,result=?3 WHERE id=?1", params![outbox_id,status,result])?;
                audit(store, actor, &format!("{action}_{status}"), &a.id, None, now)?;
                Ok(())
            })?;
            match result {
                None => Ok(json!({"status":"sent"})),
                Some(message) if status == "unknown" => Err(invalid(format!("No se sabe si el correo se envió: {message} Revisa la carpeta Enviados antes de volver a intentarlo."))),
                Some(message) => Err(invalid(format!("No se pudo enviar el correo: {message}"))),
            }
        }
        _ => Err(invalid("Acción de correo desconocida")),
    }
}
