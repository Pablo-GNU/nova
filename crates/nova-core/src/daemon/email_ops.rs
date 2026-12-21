//! Shared JSON operations for email accounts and confirmation requests.
use std::path::Path;
use rusqlite::params;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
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
    let mut a = match previous { Some(a) => a, None => EmailAccount { id: random_id()?, name: String::new(), address: String::new(), imap_host: String::new(), imap_port: 0, imap_tls: String::new(), smtp_host: String::new(), smtp_port: 0, smtp_tls: String::new(), username: String::new(), can_read: false, can_send: false, can_reply: false, created_at: now, updated_at: now } };
    macro_rules! text { ($field:ident) => { if v.get(stringify!($field)).is_some() { a.$field = required(v, stringify!($field))?.into(); } }; }
    macro_rules! boolean { ($field:ident) => { if let Some(value) = v.get(stringify!($field)) { a.$field = value.as_bool().ok_or_else(|| invalid(concat!(stringify!($field), " inválido")))?; } }; }
    macro_rules! port { ($field:ident) => { if let Some(value) = v.get(stringify!($field)) { a.$field = value.as_u64().and_then(|n| u32::try_from(n).ok()).ok_or_else(|| invalid("Puerto inválido"))?; } }; }
    text!(name); text!(address); text!(imap_host); text!(imap_tls); text!(smtp_host); text!(smtp_tls); text!(username);
    boolean!(can_read); boolean!(can_send); boolean!(can_reply); port!(imap_port); port!(smtp_port);
    a.updated_at = now;
    let password = match v.get("password") { None | Some(Value::Null) => None, Some(Value::String(s)) => Some(s.clone()), _ => return Err(invalid("Contraseña inválida")) };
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
        Err(Error::InvalidState(message)) => json!({"id":id,"ok":false,"error":{"code":"invalid","message":message}}),
        Err(_) => json!({"id":id,"ok":false,"error":{"code":"internal","message":"Error de almacenamiento"}}),
    }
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
                let limit = v.get("limit").map(|v| v.as_u64().filter(|n| (1..=100).contains(n)).ok_or_else(|| invalid("Límite inválido"))).transpose()?.unwrap_or(20) as usize;
                let messages = svc.search(folder, &q, limit).await.map_err(mail_error)?;
                return Ok(json!({"messages":messages.iter().map(|m| json!({"uid":m.uid,"from":m.from,"to":m.to,"subject":m.subject,"date":m.date,"unseen":m.unseen,"snippet":m.snippet})).collect::<Vec<_>>()}));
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
            let marker = format!("nova.email.confirm:{outbox_id}");
            let title = format!("Nova quiere {} un correo desde {}", if action == "send_request" { "enviar" } else { "responder" }, a.address);
            let detail = format!("De: {}\nPara: {}\nCc: {}\nAsunto: {}\n\n{}", a.address, prepared.to.join(", "), prepared.cc.join(", "), prepared.subject, body);
            let item = Attention { id:0, node:"core".into(), session:marker.clone(), kind:"needs_you".into(), title, cwd:marker.clone(), detail:Some(detail), question_id:Some(marker), options:Some(vec!["Enviar".into(), "Descartar".into()]), since:now, created_at:now, updated_at:now, resolved_at:None, resolution:None };
            store.transaction(|store| {
                store.guard_write()?;
                store.conn.execute("INSERT INTO email_outbox (id,account_id,kind,to_json,cc_json,subject,body,in_reply_to,references_json,requested_by,created_at,status) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,'pending')", params![outbox_id,a.id,if prepared.kind == PreparedKind::Send { "send" } else { "reply" },serde_json::to_string(&prepared.to).map_err(|e| invalid(e.to_string()))?,serde_json::to_string(&prepared.cc).map_err(|e| invalid(e.to_string()))?,prepared.subject,body,prepared.in_reply_to,prepared.references.as_ref().map(serde_json::to_string).transpose().map_err(|e| invalid(e.to_string()))?,actor,now])?;
                let (item, _) = store.upsert_attention(&item)?;
                audit(store, actor, action, &a.id, Some(body), now)?;
                Ok(json!({"message":"Pendiente de tu confirmación en la app","attention_id":item.id,"outbox_id":outbox_id}))
            })
        }
        _ => Err(invalid("Acción de correo desconocida")),
    }
}
