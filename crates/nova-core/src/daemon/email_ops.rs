//! Shared JSON operations for email accounts and confirmation requests.
use std::path::Path;
use rusqlite::params;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use crate::{services::{email_store::{EmailAccount, EmailInput, EmailStore}, mail::{MailService, Permissions, PreparedKind, PreparedMessage, SearchQuery}, mail_net::NetworkMailTransport}, storage::{Error, NewAuditEntry, Store}};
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
    let mut a = match previous.clone() { Some(a) => a, None => EmailAccount { id: random_id()?, name: String::new(), address: String::new(), imap_host: String::new(), imap_port: 0, imap_tls: String::new(), smtp_host: String::new(), smtp_port: 0, smtp_tls: String::new(), username: String::new(), can_read: false, can_send: false, can_reply: false, can_delete: false, created_at: now, updated_at: now } };
    macro_rules! text { ($field:ident) => { if v.get(stringify!($field)).is_some() { a.$field = required(v, stringify!($field))?.into(); } }; }
    macro_rules! boolean { ($field:ident) => { if let Some(value) = v.get(stringify!($field)) { a.$field = value.as_bool().ok_or_else(|| invalid(concat!(stringify!($field), " inválido")))?; } }; }
    macro_rules! port { ($field:ident) => { if let Some(value) = v.get(stringify!($field)) { a.$field = value.as_u64().and_then(|n| u32::try_from(n).ok()).ok_or_else(|| invalid("Puerto inválido"))?; } }; }
    text!(name); text!(address); text!(imap_host); text!(imap_tls); text!(smtp_host); text!(smtp_tls); text!(username);
    boolean!(can_read); boolean!(can_send); boolean!(can_reply); boolean!(can_delete); port!(imap_port); port!(smtp_port);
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
    Ok(MailService::new(transport, Permissions { read: a.can_read, send: a.can_send, reply: a.can_reply, delete: a.can_delete }, &a.address))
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
    let mut outcome = RequestOutcome::default();
    let result = request_inner(store, dir, factory, v, actor, now, &mut outcome).await;
    let mut response = match result {
        Ok(mut value) => { value["id"] = id; value["ok"] = json!(true); value }
        Err(Error::InvalidState(message)) if (action == "send_request" && message == MailError::Permission("enviar").user_message()) || (action == "reply_request" && message == MailError::Permission("responder").user_message()) || (action == "delete" && message == MailError::Permission("borrar").user_message()) => json!({"id":id,"ok":false,"error":{"code":"forbidden","message":message}}),
        Err(Error::InvalidState(message)) => json!({"id":id,"ok":false,"error":{"code":"invalid","message":message}}),
        Err(_) => json!({"id":id,"ok":false,"error":{"code":"internal","message":"Error de almacenamiento"}}),
    };
    if outcome.unknown { response["unknown"] = json!(true); }
    response
}

#[derive(Default)]
struct RequestOutcome { unknown: bool }

async fn request_inner<F: MailFactory>(store: &Store, dir: &Path, factory: &F, v: &Value, actor: &str, now: i64, outcome: &mut RequestOutcome) -> Result<Value, Error> {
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
        "search" | "read" | "delete" | "send_request" | "reply_request" => {
            let a = email.get(required(v,"account_id")?).map_err(store_error)?;
            if action == "delete" && !a.can_delete { return Err(mail_error(MailError::Permission("borrar"))); }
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
            if action == "delete" {
                let uid = v["uid"].as_u64().and_then(|n| u32::try_from(n).ok()).filter(|n| *n > 0).ok_or_else(|| invalid("UID inválido"))?;
                svc.trash(required(v,"folder")?, uid).await.map_err(|error| {
                    outcome.unknown = matches!(error, MailError::Timeout | MailError::Unknown);
                    mail_error(error)
                })?;
                outcome.unknown = true;
                audit(store, actor, action, &a.id, None, now)?;
                outcome.unknown = false;
                return Ok(json!({"status":"trashed"}));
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
            let send_result = svc.send_prepared(&prepared, body).await;
            let (status, result) = match &send_result {
                Ok(()) => ("sent", None),
                Err(error @ (MailError::Timeout | MailError::Unknown)) => ("unknown", Some(error.user_message())),
                Err(error) => ("failed", Some(error.user_message())),
            };
            outcome.unknown = status == "sent" || status == "unknown";
            store.transaction(|store| {
                store.guard_write()?;
                store.conn.execute("UPDATE email_outbox SET status=?2,result=?3 WHERE id=?1", params![outbox_id,status,result])?;
                audit(store, actor, &format!("{action}_{status}"), &a.id, None, now)?;
                Ok(())
            })?;
            outcome.unknown = status == "unknown";
            match result {
                None => Ok(json!({"status":"sent"})),
                Some(message) if status == "unknown" => Err(invalid(format!("No se sabe si el correo se envió: {message} Revisa la carpeta Enviados antes de volver a intentarlo."))),
                Some(message) => Err(invalid(format!("No se pudo enviar el correo: {message}"))),
            }
        }
        _ => Err(invalid("Acción de correo desconocida")),
    }
}
