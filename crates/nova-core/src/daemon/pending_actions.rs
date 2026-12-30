use crate::storage::{Attention, Error, NewAuditEntry, Store};
use serde_json::{json, Value};

pub(crate) const PREFIX: &str = "nova.action.";
const TTL: i64 = 3600;
const MAX_PENDING: usize = 20;

fn request_identity(request: &Value) -> Value {
    let mut request = request.clone();
    if let Some(object) = request.as_object_mut() {
        object.remove("id");
        if object.get("op").and_then(Value::as_str) == Some("schedule") {
            object.remove("requester");
        }
    }
    request
}

fn vault_values(store: &Store, dir: &std::path::Path) -> Result<Vec<String>, String> {
    let vault = crate::services::secret_store::SecretStore::new(store, dir);
    let entries = vault.list()?;
    if entries.is_empty() {
        match std::fs::symlink_metadata(dir.join("secrets.key")) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(_) => return Err("Clave ilegible".into()),
            Ok(metadata) if !metadata.file_type().is_file() => return Err("Clave ilegible".into()),
            Ok(_) => (),
        }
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

fn fingerprint(text: &str) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(text.as_bytes()))[..16].to_owned()
}

fn decode_query(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() { return text.into(); }
            let Some(high) = (bytes[i + 1] as char).to_digit(16) else { return text.into(); };
            let Some(low) = (bytes[i + 2] as char).to_digit(16) else { return text.into(); };
            decoded.push((high * 16 + low) as u8);
            i += 3;
        } else {
            decoded.push(if bytes[i] == b'+' { b' ' } else { bytes[i] });
            i += 1;
        }
    }
    String::from_utf8(decoded).unwrap_or_else(|_| text.into())
}

fn visible(text: &str, secrets: &Result<Vec<String>, String>, incomplete: &mut bool) -> String {
    visible_limit(text, secrets, incomplete, 200)
}

fn visible_limit(text: &str, secrets: &Result<Vec<String>, String>, incomplete: &mut bool, limit: usize) -> String {
    let length = text.chars().count();
    match secrets {
        Err(_) => { *incomplete = true; format!("(texto no mostrado) ({length} caracteres; sha256:{})", fingerprint(text)) },
        Ok(secrets) if has_secret(text, secrets) => "(contiene un secreto)".into(),
        Ok(_) => {
            let safe = printable(text);
            let hidden: String = text.chars().enumerate().filter_map(|(i, c)| if i >= limit || !super::secret_proposals::safe_text(&c.to_string()) { Some(c) } else { None }).collect();
            if !hidden.is_empty() {
                *incomplete = true;
                let shown: String = safe.chars().take(limit).collect();
                if length > limit { format!("{shown}…({length} caracteres) sha256:{}", fingerprint(&hidden)) }
                else { format!("{shown} [sha256:{}]", fingerprint(&hidden)) }
            } else { safe }
        }
    }
}

pub(crate) fn credential_name(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    matches!(name.as_str(), "authorization" | "proxy-authorization" | "cookie")
        || ["token", "secret", "password", "passwd", "apikey", "api-key", "api_key",
            "session", "signature"].iter().any(|part| name.contains(part))
}

pub(crate) fn credential_value(value: &str) -> bool {
    value.len() >= 32
        && value.bytes().all(|c| c.is_ascii_alphanumeric() || b"+/_=.-".contains(&c))
        && value.bytes().any(|c| c.is_ascii_digit())
        && value.bytes().any(|c| c.is_ascii_alphabetic())
}

fn visible_field(name: &str, value: &str, secrets: &Result<Vec<String>, String>,
    incomplete: &mut bool) -> String
{
    if !value.is_empty() && (credential_name(name) || credential_value(value))
        && !secrets.as_ref().is_ok_and(|values| has_secret(value, values))
    {
        *incomplete = true;
        return format!("(texto no mostrado) ({} caracteres; sha256:{})",
            value.chars().count(), fingerprint(value));
    }
    visible(value, secrets, incomplete)
}

fn visible_field_parts(name: &str, value: &str, secrets: &Result<Vec<String>, String>,
    incomplete: &mut bool) -> String
{
    use crate::services::secret_store::{parse_references, Part};
    let parts = parse_references(value).unwrap_or_default();
    if !parts.iter().any(|part| matches!(part, Part::Reference(_))) {
        return visible_field(name, value, secrets, incomplete);
    }
    parts.iter().map(|part| match part {
        Part::Text(text) if text.bytes().all(|byte| byte == b' ')
            || ["Bearer ", "Basic ", "Token "].iter().any(|scheme| {
                text.eq_ignore_ascii_case(scheme)
            }) => text.to_string(),
        Part::Text(text) => visible_field(name, text, secrets, incomplete),
        Part::Reference(name) => format!("[secreto {}]", printable(name)),
    }).collect()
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
            safe_path.push_str(&format!("[sha256:{}]", fingerprint(&segment.chars().skip(4).collect::<String>())));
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
            let (name, value) = parameter.split_once('=').unwrap_or((parameter, ""));
            let name = decode_query(name);
            let value = decode_query(value);
            let shown_name = visible(&name, secrets, &mut incomplete);
            let shown_value = visible_field_parts(&name, &value, secrets, &mut incomplete);
            lines.push(format!("Parámetro: {shown_name}: {shown_value}"));
        }
    }
    for (name, value) in &parsed.headers {
        let rendered = visible_field_parts(name.as_str(), value, secrets, &mut incomplete);
        lines.push(format!("Cabecera: {}: {rendered}", visible(name.as_str(), secrets, &mut incomplete)));
        if matches!(name.as_str(), "x-http-method-override" | "x-method-override" | "x-http-method") {
            lines.push(format!("Atención: cambia el método a {rendered}"));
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

#[cfg(test)]
mod notice_tests {
    use super::*;

    use std::sync::{Arc, Mutex};
    use crate::services::email_store::{EmailAccount, EmailInput, EmailStore};
    use super::super::email_ops::{MailError, MailFactory, MailTransport, MailSummary, RawMail, MailSearchQuery};

    #[derive(Clone, Default)]
    struct FakeMail {
        sent: Arc<Mutex<Vec<Vec<u8>>>>,
        trashed: Arc<Mutex<Vec<(String, u32)>>>,
        unknown: bool,
    }
    impl MailFactory for FakeMail {
        type Transport = Self;
        fn transport(&self, _: &EmailStore<'_>, _: &EmailAccount) -> Result<Self, MailError> {
            Ok(self.clone())
        }
        async fn test_connection(&self, _: &EmailStore<'_>, _: &EmailAccount) -> Result<(), MailError> { Ok(()) }
    }
    impl MailTransport for FakeMail {
        async fn list_folders(&self) -> Result<Vec<String>, MailError> { Ok(vec![]) }
        async fn search(&self, _: &str, _: &MailSearchQuery, _: usize) -> Result<Vec<MailSummary>, MailError> { Ok(vec![]) }
        async fn fetch(&self, _: &str, _: u32) -> Result<RawMail, MailError> { Err(MailError::NotFound) }
        async fn trash(&self, folder: &str, uid: u32) -> Result<(), MailError> {
            self.trashed.lock().unwrap().push((folder.into(), uid));
            if self.unknown { Err(MailError::Unknown) } else { Ok(()) }
        }
        async fn send(&self, raw: Vec<u8>) -> Result<(), MailError> {
            self.sent.lock().unwrap().push(raw);
            if self.unknown { Err(MailError::Unknown) } else { Ok(()) }
        }
    }
    fn email_fixture(dir: &std::path::Path) -> Store {
        let store = Store::open(dir.join("core.db")).unwrap();
        let account = EmailAccount { id:"a".into(), name:"Principal".into(),
            address:"me@example.com".into(), imap_host:"imap.example.com".into(), imap_port:993,
            imap_tls:"tls".into(), smtp_host:"smtp.example.com".into(), smtp_port:465,
            smtp_tls:"tls".into(), username:"me".into(), can_read:true, can_send:true,
            can_reply:true, can_delete:true, created_at:1, updated_at:1 };
        EmailStore::new(&store, dir).create(&EmailInput { account, password:Some("mail-password".into()) }).unwrap();
        store
    }
    fn email_request() -> Value {
        json!({"op":"email", "action":"send_request", "account_id":"a", "id":7,
            "actor":"mcp", "brain_token":"sensitive", "to":["ana@example.com", "b@example.com"],
            "cc":["c@example.com"], "subject":"Hola", "body":"El cuerpo"})
    }
    fn email_shared(store: Store) -> crate::daemon::serve::Shared {
        use std::time::Duration;
        Arc::new(Mutex::new((store, Default::default(), Default::default(), Default::default(),
            Duration::from_secs(1), Default::default(), Duration::from_secs(1), Default::default(),
            tokio::sync::broadcast::channel(4).0, tokio::sync::mpsc::channel(4).0)))
    }

    #[tokio::test]
    async fn pending_email_execution_success_and_unknown() {
        for unknown in [false, true] {
            let tmp = tempfile::tempdir().unwrap();
            let store = email_fixture(tmp.path());
            let factory = FakeMail { unknown, ..Default::default() };
            let request = email_request();
            let id = hold_email(&store, tmp.path(), &request, "Pedido desde salón: «envía»", 1).unwrap();
            let row = store.pending_action(id).unwrap().unwrap();
            let saved: Value = serde_json::from_str(&row.request).unwrap();
            for field in ["brain_token", "actor", "id"] { assert!(saved.get(field).is_none()); }
            assert!(factory.sent.lock().unwrap().is_empty());
            let mut duplicate = request.clone();
            duplicate["id"] = json!(99);
            assert_eq!(hold_email(&store, tmp.path(), &duplicate, "otro", 2).unwrap(), id);
            let approved = decide(&store, id, "Permitir", "operator", 2).unwrap().unwrap();
            assert!(decide(&store, id, "Permitir", "operator", 2).is_err());
            let shared = email_shared(store);
            run_with(shared.clone(), tmp.path().to_owned(), approved, id,
                Arc::new(tokio::sync::Semaphore::new(1)), factory.clone(),
                Arc::new(tokio::sync::Notify::new())).await;
            let guard = shared.lock().unwrap();
            assert!(guard.0.pending_action(id).unwrap().is_none());
            let notice = guard.0.list_attention(true).unwrap().into_iter()
                .find(|a| a.session == format!("{PREFIX}outcome.{id}")).unwrap();
            assert_eq!(notice.title, format!("{}: Enviar un correo a ana@example.com y 2 más",
                if unknown { "No se sabe si se completó" } else { "Hecho" }));
            recover(&guard.0, 3).unwrap();
            let sent = factory.sent.lock().unwrap();
            assert_eq!(sent.len(), 1);
            let raw = String::from_utf8_lossy(&sent[0]);
            for text in ["ana@example.com", "b@example.com", "c@example.com", "Hola", "El cuerpo"] {
                assert!(raw.contains(text), "{raw}");
            }
        }
    }

    #[test]
    fn pending_email_rejects_hidden_fields_and_shows_long_body() {
        let tmp = tempfile::tempdir().unwrap();
        let store = email_fixture(tmp.path());
        let mut request = email_request();
        request["hidden"] = json!("surprise");
        assert!(hold_email(&store, tmp.path(), &request, "", 1).is_err());
        assert!(store.list_pending_actions().unwrap().is_empty());
        request.as_object_mut().unwrap().remove("hidden");
        let body = "a".repeat(2000);
        request["body"] = json!(body);
        let id = hold_email(&store, tmp.path(), &request, "", 1).unwrap();
        assert!(store.get_attention(id).unwrap().detail.unwrap().contains(&body));
    }

    #[test]
    fn pending_email_truncated_body_is_stored_in_full() {
        let tmp = tempfile::tempdir().unwrap();
        let store = email_fixture(tmp.path());
        let mut request = email_request();
        let body = "a".repeat(2001);
        request["body"] = json!(body);
        let id = hold_email(&store, tmp.path(), &request, "", 1).unwrap();
        let detail = store.get_attention(id).unwrap().detail.unwrap();
        let marker = format!("Cuerpo: {}…(2001 caracteres) sha256:{}", "a".repeat(2000),
            fingerprint("a"));
        assert!(detail.lines().any(|line| line == marker));
        assert!(detail.lines().any(|line| line == "Aviso: parte del texto no se muestra completa."));
        let saved: Value = serde_json::from_str(&store.pending_action(id).unwrap().unwrap().request)
            .unwrap();
        assert_eq!(saved["body"], body);
    }

    #[tokio::test]
    async fn pending_email_delete_audit_failure_reports_unknown() {
        let tmp = tempfile::tempdir().unwrap();
        let store = email_fixture(tmp.path());
        let factory = FakeMail::default();
        let delete = json!({"op":"email", "action":"delete", "account_id":"a",
            "folder":"INBOX", "uid":42});
        let success = super::super::email_ops::request(
            &store, tmp.path(), &factory, &delete, "mcp", 1).await;
        assert_eq!(success["ok"], true);
        assert_eq!(success["status"], "trashed");
        assert!(success.get("unknown").is_none());
        store.conn.execute_batch(
            "CREATE TRIGGER fail_delete_audit BEFORE INSERT ON audit_log \
             WHEN NEW.action = 'email.delete' BEGIN SELECT RAISE(ABORT, 'audit failed'); END;",
        ).unwrap();
        let response = super::super::email_ops::request(
            &store, tmp.path(), &factory, &delete, "mcp", 2).await;
        assert_eq!(factory.trashed.lock().unwrap().as_slice(),
            &[("INBOX".to_owned(), 42), ("INBOX".to_owned(), 42)]);
        assert_eq!(response["ok"], false);
        assert_eq!(response["error"]["code"], "internal");
        assert_eq!(response["unknown"], true);
    }

    #[test]
    fn pending_email_notices_and_nonexecution() {
        let tmp = tempfile::tempdir().unwrap();
        let store = email_fixture(tmp.path());
        let factory = FakeMail::default();
        let mut send = email_request();
        send["subject"] = json!("Ho\u{202e}la");
        let id = hold_email(&store, tmp.path(), &send, "Pedido desde salón: «envía»", 1).unwrap();
        let item = store.get_attention(id).unwrap();
        assert_eq!(item.title, "Enviar un correo a ana@example.com y 2 más");
        assert_eq!(item.detail.unwrap(), format!("{}\nPedido desde salón: «envía»\nCuenta: Principal\nPara: ana@example.com\nPara: b@example.com\nCC: c@example.com\nAsunto: Ho�la [sha256:{}]\nCuerpo: El cuerpo\nAviso: parte del texto no se muestra completa.", item.title, fingerprint("\u{202e}")));
        assert!(decide(&store, id, "Rechazar", "operator", 2).unwrap().is_none());
        assert!(decide(&store, id, "Permitir", "operator", 2).is_err());
        let reply = json!({"op":"email", "action":"reply_request", "account_id":"a",
            "folder":"INBOX", "uid":42, "reply_all":true, "body":"Respuesta"});
        let id = hold_email(&store, tmp.path(), &reply, "", 3).unwrap();
        let item = store.get_attention(id).unwrap();
        assert_eq!(item.title, "Responder a un correo a todos");
        assert_eq!(item.detail.unwrap(), "Responder a un correo a todos\nCuenta: Principal\nCarpeta: INBOX\nUID: 42\nNova no puede mostrar el mensaje original aquí.\nCuerpo: Respuesta");
        expire(&store, 3603).unwrap();
        assert!(decide(&store, id, "Permitir", "operator", 3603).is_err());
        let delete = json!({"op":"email", "action":"delete", "account_id":"a", "folder":"INBOX", "uid":42});
        let id = hold_email(&store, tmp.path(), &delete, "", 3604).unwrap();
        let item = store.get_attention(id).unwrap();
        assert_eq!(item.title, "Borrar un correo");
        assert_eq!(item.detail.unwrap(), "Borrar un correo\nCuenta: Principal\nCarpeta: INBOX\nUID: 42\nNova no puede mostrar el mensaje original aquí.");
        decide(&store, id, "Permitir", "operator", 3605).unwrap();
        recover(&store, 3606).unwrap();
        assert!(store.pending_action(id).unwrap().is_none());
        assert!(store.list_attention(true).unwrap().iter().any(|a| a.title == "No se sabe si se completó: Borrar un correo"));
        assert!(factory.sent.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn pending_email_delete_unknown_and_rejected_detail() {
        let tmp = tempfile::tempdir().unwrap();
        let store = email_fixture(tmp.path());
        let delete = json!({"op":"email", "action":"delete", "account_id":"a", "folder":"INBOX", "uid":42});
        let id = hold_email(&store, tmp.path(), &delete, "", 1).unwrap();
        let approved = decide(&store, id, "Permitir", "operator", 2).unwrap().unwrap();
        let shared = email_shared(store);
        run_with(shared.clone(), tmp.path().to_owned(), approved, id,
            Arc::new(tokio::sync::Semaphore::new(1)),
            FakeMail { unknown:true, ..Default::default() },
            Arc::new(tokio::sync::Notify::new())).await;
        let guard = shared.lock().unwrap();
        assert!(guard.0.list_attention(true).unwrap().iter()
            .any(|a| a.title == "No se sabe si se completó: Borrar un correo"));
        let id = hold_email(&guard.0, tmp.path(), &delete, "", 3).unwrap();
        decide(&guard.0, id, "Permitir", "operator", 4).unwrap();
        finish(&guard.0, id, "Borrar un correo", &Outcome::Rejected(format!("\u{202e}{}", "x".repeat(400))), 5).unwrap();
        let notice = guard.0.list_attention(true).unwrap().into_iter()
            .find(|a| a.session == format!("{PREFIX}outcome.{id}")).unwrap();
        assert_eq!(notice.detail.unwrap(), format!("�{}", "x".repeat(299)));
    }

    #[tokio::test]
    async fn pending_email_permission_removed_before_execution() {
        let tmp = tempfile::tempdir().unwrap();
        let store = email_fixture(tmp.path());
        let id = hold_email(&store, tmp.path(), &email_request(), "", 1).unwrap();
        let email = EmailStore::new(&store, tmp.path());
        let mut account = email.get("a").unwrap();
        account.can_send = false;
        email.update(&EmailInput { account, password:None }).unwrap();
        let approved = decide(&store, id, "Permitir", "operator", 2).unwrap().unwrap();
        let factory = FakeMail::default();
        let shared = email_shared(store);
        run_with(shared.clone(), tmp.path().to_owned(), approved, id,
            Arc::new(tokio::sync::Semaphore::new(1)), factory.clone(),
            Arc::new(tokio::sync::Notify::new())).await;
        let guard = shared.lock().unwrap();
        let notice = guard.0.list_attention(true).unwrap().into_iter()
            .find(|a| a.session == format!("{PREFIX}outcome.{id}")).unwrap();
        assert_eq!(notice.title, "No se pudo: Enviar un correo a ana@example.com y 2 más");
        assert_eq!(notice.detail.as_deref(), Some("La cuenta no tiene permiso para enviar"));
        assert!(factory.sent.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn pending_file_session_uncertain_and_explicit_rejection() {
        use crate::storage::{Node, NodeStatus, Role};
        use nova_proto::{Envelope, Message};
        for mode in ["wait", "disconnect", "reject", "missing_path"] {
            let tmp = tempfile::tempdir().unwrap();
            let work = tmp.path().join("brain/root/work");
            std::fs::create_dir_all(&work).unwrap();
            std::fs::write(work.join("doc.txt"), b"hello").unwrap();
            let store = Store::open(tmp.path().join("core.db")).unwrap();
            store.insert_node(&Node { id:"n".into(), display_name:"PC".into(), parent_id:None,
                os:"linux".into(), user:"u".into(), host:"h".into(), fingerprint:"f".into(),
                role:Role::Node, status:NodeStatus::Online, bound_at:1, last_seen:None,
                client_version:None, inventory_json:None }).unwrap();
            let shared = email_shared(store);
            let (sender, mut receiver) = tokio::sync::mpsc::channel(8);
            shared.lock().unwrap().1.insert("n".into(), crate::daemon::serve::SessionEntry {
                minor: 17, screen:None, sender, replaced:Arc::new(tokio::sync::Notify::new()),
                revoked:Arc::new(tokio::sync::Notify::new()), announced:Default::default(),
                child_online:tokio::sync::mpsc::unbounded_channel().0,
            });
            let request = json!({"op":"file","action":"send","to":"node:n",
                "path":"doc.txt","session":"agent"});
            let digest = crate::services::file_store::work_file_digest(&work, &work.join("doc.txt"))
                .unwrap();
            let id = hold_file(&shared.lock().unwrap().0, tmp.path(), &request, "", 1,
                Some(digest)).unwrap();
            let approved = decide(&shared.lock().unwrap().0, id, "Permitir", "operator", 2)
                .unwrap().unwrap();
            let peer_shared = shared.clone();
            let peer = tokio::spawn(async move {
                while let Some(envelope) = receiver.recv().await {
                    let is_offer = matches!(&envelope.message, Message::FileOffer(_));
                    let reply = match envelope.message {
                        Message::SessionList(_) => Message::SessionListResult(
                            nova_proto::SessionListResult { sessions:vec![nova_proto::SessionInfo {
                                id:"agent".into(), title:"agent".into(), cwd:"/workspace".into(),
                                state:"idle".into(), since:json!(0),
                            }] }),
                        Message::FileOffer(offer) if mode == "wait" => {
                            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                            Message::FileAccept(nova_proto::FileAccept {
                                transfer_id:offer.transfer_id, offset:0 })
                        },
                        Message::FileOffer(offer) if mode == "reject" => Message::FileReject(
                            nova_proto::FileReject { transfer_id:offer.transfer_id,
                                code:"denied".into(), message:"Rechazado".into() }),
                        Message::FileOffer(offer) => Message::FileAccept(nova_proto::FileAccept {
                            transfer_id:offer.transfer_id, offset:0 }),
                        Message::FileChunk(chunk) if mode == "missing_path" => {
                            Message::FileAck(nova_proto::FileAck {
                                transfer_id:chunk.transfer_id,
                                offset:5,
                            })
                        },
                        Message::FileDone(done) if mode == "missing_path" => {
                            Message::FileResult(nova_proto::FileResult {
                                transfer_id:done.transfer_id, ok:true, path:None, error:None,
                            })
                        },
                        Message::FileChunk(_) if mode == "disconnect" => {
                            let mut guard = peer_shared.lock().unwrap();
                            crate::daemon::serve::close_subscriber(&mut guard.2, &envelope.id,
                                "node went offline");
                            break;
                        },
                        _ => panic!("unexpected node request"),
                    };
                    let finished = matches!(reply, Message::FileResult(_));
                    let tx = peer_shared.lock().unwrap().2.get(&envelope.id).cloned().unwrap();
                    tx.send(Envelope::new("reply", "n", Some(envelope.id), reply)).await.unwrap();
                    if (mode == "reject" && is_offer) || (mode == "missing_path" && finished) {
                        break;
                    }
                }
            });
            let wait = if mode == "wait" { std::time::Duration::from_millis(60) }
                else { std::time::Duration::from_secs(10) };
            let outcome = run_file_with_wait(&shared, tmp.path(), approved, wait).await;
            let summary = "Enviar el archivo «doc.txt» a PC";
            finish(&shared.lock().unwrap().0, id, summary, &outcome, 3).unwrap();
            let guard = shared.lock().unwrap();
            let item = guard.0.list_attention(true).unwrap().into_iter()
                .find(|item| item.session == format!("{PREFIX}outcome.{id}")).unwrap();
            let prefix = if mode == "reject" { "No se pudo" } else { "No se sabe si se completó" };
            assert_eq!(item.title, format!("{prefix}: {summary}"));
            assert!(guard.0.pending_action(id).unwrap().is_none());
            assert_eq!(guard.0.list_audit().unwrap().iter()
                .filter(|entry| entry.action == "file.offer").count(), 1);
            if mode != "wait" {
                assert!(crate::services::file_store::FileStore::new(&guard.0, tmp.path())
                    .pending_deliveries(3).unwrap().is_empty());
            }
            drop(guard);
            if mode != "wait" { peer.await.unwrap(); }
        }
    }

    #[test]
    fn pending_file_titles_details_and_validation() {
        use crate::storage::{Node, NodeStatus, Role};
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::open_in_memory().unwrap();
        for (id, name, role) in [("n", "PC", Role::Node), ("c", "Móvil", Role::Control)] {
            store.insert_node(&Node { id:id.into(), display_name:name.into(), parent_id:None,
                os:"linux".into(), user:"u".into(), host:"h".into(), fingerprint:id.into(), role,
                status:NodeStatus::Offline, bound_at:1, last_seen:None, client_version:None,
                inventory_json:None }).unwrap();
        }
        let digest = Some(("doc.txt".into(), 5, "a".repeat(64)));
        for (to, destination) in [("control", "todos tus dispositivos conectados"),
            ("control:c", "Móvil"), ("node:n", "PC")]
        {
            let request = json!({"op":"file","action":"send","path":"doc.txt","to":to});
            let id = hold_file(&store, tmp.path(), &request, "Pedido", 1, digest.clone()).unwrap();
            let item = store.get_attention(id).unwrap();
            assert_eq!(item.title, format!("Enviar el archivo «doc.txt» a {destination}"));
            let detail = format!("Pedido\nArchivo: doc.txt\nTamaño: 5 B\nDestino: {destination}");
            assert!(item.detail.unwrap().contains(&detail));
        }
        let fetch = json!({"op":"file","action":"fetch","node":"n",
            "path":"/tmp/doc.txt","to":"nova"});
        let id = hold_file(&store, tmp.path(), &fetch, "Pedido", 1, None).unwrap();
        let item = store.get_attention(id).unwrap();
        assert_eq!(item.title, "Traer el archivo «doc.txt» de PC");
        assert!(item.detail.unwrap().contains(concat!("Destino: Nova\n",
            "Nova no puede comprobar el contenido antes de traerlo.")));
        let mut bad = json!({"op":"file","action":"send","to":"control","path":"doc.txt"});
        bad["expected_sha256"] = json!("fake");
        assert_eq!(hold_file(&store, tmp.path(), &bad, "", 1, digest.clone()).unwrap_err(),
            "Campo desconocido: expected_sha256");
        bad.as_object_mut().unwrap().remove("expected_sha256");
        assert!(hold_file(&store, tmp.path(), &bad, "", 1, None).is_err());
        bad["to"] = json!("node:n");
        bad["session"] = json!("agent");
        bad["dest_path"] = json!("/untrusted");
        assert_eq!(hold_file(&store, tmp.path(), &bad, "", 1, digest).unwrap_err(),
            "Con una sesión no se puede elegir la carpeta de destino");
        assert_eq!(store.list_pending_actions().unwrap().len(), 4);
    }

    #[test]
    fn pending_schedule_requester_identity_and_delivery() {
        use crate::storage::{Node, NodeStatus, Role, ScheduledTask};
        use crate::daemon::scheduler::MANUAL_RUNS;
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::open_in_memory().unwrap();
        store.insert_node(&Node { id:"requester-test".into(), display_name:"Phone".into(), parent_id:None, os:"linux".into(), user:"u".into(), host:"h".into(), fingerprint:"requester-test".into(), role:Role::Control, status:NodeStatus::Offline, bound_at:1, last_seen:None, client_version:None, inventory_json:None }).unwrap();
        let task = ScheduledTask { id:"pending-requester-test".into(), name:"Test".into(), instruction:"Do it".into(), cron:"0 0 * * *".into(), enabled:true, deliver_ntfy:false, deliver_voice_device:None, voice_targets:vec![], deliver_conversation:false, created_at:1, updated_at:1, last_run_at:None, next_run_at:Some(999) };
        store.create_scheduled_task(&task).unwrap();
        let request = json!({"op":"schedule","action":"run_now","task_id":task.id});
        let forged = json!({"op":"schedule","action":"run_now","task_id":task.id,"requester":"requester-test"});
        let forged_id = hold_schedule_run(&store, tmp.path(), &forged, "", None, 0).unwrap();
        let held = decide(&store, forged_id, "Permitir", "operator", 0).unwrap().unwrap();
        assert!(held.get("requester").is_none());
        let id = hold_schedule_run(&store, tmp.path(), &request, "", Some("requester-test"), 1).unwrap();
        assert_eq!(hold_schedule_run(&store, tmp.path(), &request, "", Some("other"), 1).unwrap(), id);
        assert_eq!(store.list_pending_actions().unwrap().len(), 2);
        let held = decide(&store, id, "Permitir", "operator", 2).unwrap().unwrap();
        assert_eq!(held["requester"], "requester-test");
        let shared = email_shared(store);
        assert!(matches!(run_schedule(&shared, &held, &tokio::sync::Notify::new()), Outcome::Done));
        assert_eq!(MANUAL_RUNS.take(&task.id), Some(Some("requester-test".into())));
        let guard = shared.lock().unwrap();
        let id = hold_schedule_run(&guard.0, tmp.path(), &request, "", Some("requester-test"), 3).unwrap();
        let held = decide(&guard.0, id, "Permitir", "operator", 4).unwrap().unwrap();
        guard.0.set_node_status("requester-test", NodeStatus::Revoked).unwrap();
        drop(guard);
        assert!(matches!(run_schedule(&shared, &held, &tokio::sync::Notify::new()), Outcome::Done));
        assert_eq!(MANUAL_RUNS.take(&task.id), Some(None));
    }

    #[test]
    fn pending_schedule_notice_validation_and_hash() {
        use crate::storage::ScheduledTask;
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::open_in_memory().unwrap();
        crate::services::secret_store::SecretStore::new(&store, tmp.path())
            .create("TOKEN", "private-value", vec![], "test", 1).unwrap();
        let mut task = ScheduledTask { id:"t".into(), name:"Informe".into(),
            instruction:"Hazlo".into(), cron:"0 0 * * *".into(), enabled:true,
            deliver_ntfy:true, deliver_voice_device:Some("phone".into()), voice_targets: vec![],
            deliver_conversation:true, created_at:1, updated_at:1, last_run_at:None,
            next_run_at:Some(999) };
        store.create_scheduled_task(&task).unwrap();
        let request = json!({"op":"schedule","action":"run_now","task_id":"t"});
        let id = hold_schedule_run(&store, tmp.path(), &request, "Pedido", None, 1).unwrap();
        let notice = store.get_attention(id).unwrap();
        assert_eq!(notice.title, "Ejecutar ahora la tarea «Informe»");
        assert_eq!(notice.detail.as_deref(), Some(concat!("Ejecutar ahora la tarea «Informe»\n",
            "Pedido\nTarea: Informe\nInstrucción: Hazlo\n",
            "Entrega: en la conversación, por voz en phone, por notificación")));
        assert_eq!(hold_schedule_run(&store, tmp.path(), &request, "Otro", None, 2).unwrap(), id);
        let hash = schedule_hash(&task);
        task.last_run_at = Some(2);
        assert_eq!(schedule_hash(&task), hash);
        task.instruction = "Otro".into();
        assert_ne!(schedule_hash(&task), hash);
        task.instruction = "Hazlo".into();
        task.name = "Otro".into();
        assert_ne!(schedule_hash(&task), hash);
        task.name = "Informe".into();
        task.deliver_ntfy = false;
        assert_ne!(schedule_hash(&task), hash);
        task.enabled = false;
        store.update_scheduled_task(&task).unwrap();
        assert_eq!(hold_schedule_run(&store, tmp.path(), &request, "", None, 2).unwrap_err(),
            "La tarea está desactivada");
        let unknown = json!({"op":"schedule","action":"run_now","task_id":"missing"});
        assert_eq!(hold_schedule_run(&store, tmp.path(), &unknown, "", None, 2).unwrap_err(),
            "No conozco esa tarea");
        assert_eq!(store.list_pending_actions().unwrap().len(), 1);
    }

    #[test]
    fn pending_schedule_multi_target_notice_and_changed_approval() {
        use crate::storage::{Node, NodeStatus, Role, ScheduledTask};
        use nova_proto::VoiceTarget::{Device, Group};
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::open_in_memory().unwrap();
        for (id, name) in [("a", "Cocina"), ("b", "Salón"), ("c", "Despacho")] {
            store.insert_node(&Node { id:id.into(), display_name:name.into(), parent_id:None, os:"linux".into(), user:"u".into(), host:"h".into(), fingerprint:id.into(), role:Role::Control, status:NodeStatus::Offline, bound_at:1, last_seen:None, client_version:None, inventory_json:None }).unwrap();
        }
        let group = crate::services::voice_groups::put(&store, None, "Planta baja", &[], "operator", 1).unwrap();
        let mut task = ScheduledTask { id:"t".into(), name:"Informe".into(), instruction:"Hazlo".into(), cron:"0 0 * * *".into(), enabled:true, deliver_ntfy:false, deliver_voice_device:None, voice_targets:vec![], deliver_conversation:false, created_at:1, updated_at:1, last_run_at:None, next_run_at:Some(999) };
        task.set_voice_targets(vec![Device("a".into()), Device("b".into()), Group(group.id.clone())]);
        store.create_scheduled_task(&task).unwrap();
        let request = json!({"op":"schedule","action":"run_now","task_id":"t"});
        let id = hold_schedule_run(&store, tmp.path(), &request, "", None, 1).unwrap();
        let detail = store.get_attention(id).unwrap().detail.unwrap();
        assert!(detail.contains("Entrega: por voz en Cocina, Salón y el grupo Planta baja"), "{detail}");
        crate::services::voice_groups::delete(&store, &group.id, "operator", 2).unwrap();
        let held = decide(&store, id, "Permitir", "operator", 2).unwrap().unwrap();
        let shared = email_shared(store);
        let wake = tokio::sync::Notify::new();
        let before = shared.lock().unwrap().0.get_scheduled_task("t").unwrap();
        assert!(matches!(run_schedule(&shared, &held, &wake), Outcome::Rejected(message) if message == "La tarea ha cambiado desde que se pidió; pídela otra vez."));
        assert_eq!(shared.lock().unwrap().0.get_scheduled_task("t").unwrap(), before);
        let guard = shared.lock().unwrap();
        let id = hold_schedule_run(&guard.0, tmp.path(), &request, "", None, 3).unwrap();
        let mut changed = guard.0.get_scheduled_task("t").unwrap();
        changed.set_voice_targets(vec![Device("a".into()), Device("b".into()), Device("c".into())]);
        guard.0.update_scheduled_task(&changed).unwrap();
        let held = decide(&guard.0, id, "Permitir", "operator", 3).unwrap().unwrap();
        drop(guard);
        assert!(matches!(run_schedule(&shared, &held, &wake), Outcome::Rejected(message) if message == "La tarea ha cambiado desde que se pidió; pídela otra vez."));
        assert_eq!(shared.lock().unwrap().0.get_scheduled_task("t").unwrap(), changed);
        let guard = shared.lock().unwrap();
        changed.set_voice_targets(vec![Device("a".into())]);
        guard.0.update_scheduled_task(&changed).unwrap();
        let id = hold_schedule_run(&guard.0, tmp.path(), &request, "", None, 4).unwrap();
        let held = decide(&guard.0, id, "Permitir", "operator", 4).unwrap().unwrap();
        guard.0.set_node_status("a", NodeStatus::Revoked).unwrap();
        drop(guard);
        assert!(matches!(run_schedule(&shared, &held, &wake), Outcome::Done));
        assert_eq!(crate::daemon::scheduler::MANUAL_RUNS.take("t"), Some(None));
        let guard = shared.lock().unwrap();
        changed.set_voice_targets(vec![]);
        guard.0.update_scheduled_task(&changed).unwrap();
        let id = hold_schedule_run(&guard.0, tmp.path(), &request, "", None, 5).unwrap();
        assert!(guard.0.get_attention(id).unwrap().detail.unwrap().contains("Entrega: no avisará en ningún sitio; solo queda guardado"));
    }

    #[test]
    fn pending_session_notices_and_validation() {
        use crate::storage::{Node, NodeStatus, Role};
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::open_in_memory().unwrap();
        crate::services::secret_store::SecretStore::new(&store, tmp.path())
            .create("TOKEN", "private-value", vec![], "test", 1).unwrap();
        store.insert_node(&Node { id:"n".into(), display_name:"Equipo".into(),
            parent_id:None, os:"linux".into(), user:"u".into(), host:"h".into(),
            fingerprint:"f".into(), role:Role::Node, status:NodeStatus::Offline,
            bound_at:1, last_seen:None, client_version:None, inventory_json:None }).unwrap();
        let cases = [
            (json!({"op":"session","action":"open","node":"n","cwd":"/tmp",
                "title":"Trabajo","prompt":"Hola"}), "Abrir un agente en Equipo",
                "Pedido\nEquipo: Equipo\nCarpeta: /tmp\nTítulo: Trabajo\nEncargo: Hola"),
            (json!({"op":"session","action":"send","node":"n","session":"s",
                "message":"Hola"}), "Escribir a un agente en Equipo",
                "Pedido\nEquipo: Equipo\nSesión: s\nMensaje: Hola"),
            (json!({"op":"session","action":"close","node":"n","session":"s"}),
                "Cerrar un agente en Equipo", "Pedido\nEquipo: Equipo\nSesión: s"),
        ];
        for (request, title, detail) in cases {
            let id = hold_session(&store, tmp.path(), &request, "Pedido", 1).unwrap();
            let item = store.get_attention(id).unwrap();
            assert_eq!(item.title, title);
            assert_eq!(item.detail.as_deref(), Some(format!("{title}\n{detail}").as_str()));
        }
        let request = json!({"op":"session","action":"open","node":"n","cwd":"/tmp"});
        let mut bad = request.clone();
        bad["extra"] = json!("x");
        assert_eq!(hold_session(&store, tmp.path(), &bad, "", 1).unwrap_err(),
            "Campo desconocido: extra");
        bad = request.clone();
        bad["prompt"] = json!("private-value");
        assert_eq!(hold_session(&store, tmp.path(), &bad, "", 1).unwrap_err(), CLEAR_SECRET);
        bad = request.clone();
        bad["node"] = json!("missing");
        assert_eq!(hold_session(&store, tmp.path(), &bad, "", 1).unwrap_err(),
            "No conozco ese equipo");
        bad = request;
        bad.as_object_mut().unwrap().remove("cwd");
        assert!(hold_session(&store, tmp.path(), &bad, "", 1).is_err());
        assert_eq!(store.list_pending_actions().unwrap().len(), 3);
        let attention = Attention { question: None, id:0, node:"n".into(), session:"s".into(),
            kind:"notice".into(), title:"Título previo".into(), cwd:"/tmp".into(),
            detail:None, question_id:None, options:None, since:1, created_at:1,
            updated_at:1, resolved_at:None, resolution:None };
        store.upsert_attention(&attention).unwrap();
        let request = json!({"op":"session","action":"send","node":"n","session":"s",
            "message":"x".repeat(2001)});
        let id = hold_session(&store, tmp.path(), &request, "Pedido", 2).unwrap();
        let item = store.get_attention(id).unwrap();
        let detail = item.detail.unwrap();
        assert!(detail.contains("Sesión: s\nTítulo: Título previo\nMensaje: "));
        assert!(detail.ends_with("Aviso: parte del texto no se muestra completa."));
        let stored: Value = serde_json::from_str(
            &store.pending_action(id).unwrap().unwrap().request).unwrap();
        assert_eq!(stored["message"], "x".repeat(2001));
    }

    #[test]
    fn pending_email_rejects_secret_in_action_field() {
        let tmp = tempfile::tempdir().unwrap();
        let store = email_fixture(tmp.path());
        crate::services::secret_store::SecretStore::new(&store, tmp.path())
            .create("TOKEN", "send_request", vec![], "test", 1).unwrap();
        assert_eq!(hold_email(&store, tmp.path(), &email_request(), "", 1).unwrap_err(),
            CLEAR_SECRET);
        assert!(store.list_pending_actions().unwrap().is_empty());
        assert!(store.list_audit().unwrap().iter().any(|entry| entry.action == "action.refused"));
    }

    #[test]
    fn pending_email_rejects_plain_secret_without_storing_it() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::open_in_memory().unwrap();
        crate::services::secret_store::SecretStore::new(&store, tmp.path())
            .create("TOKEN", "private-value", vec![], "test", 1).unwrap();
        let request = json!({"op":"email", "action":"send_request", "account_id":"a",
            "to":["ana@example.com"], "subject":"Hola", "body":"private-value"});
        assert_eq!(hold_email(&store, tmp.path(), &request, "", 1).unwrap_err(), CLEAR_SECRET);
        assert!(store.list_pending_actions().unwrap().is_empty());
        assert!(store.list_attention(true).unwrap().is_empty());
        assert!(store.list_audit().unwrap().iter().any(|entry| entry.action == "action.refused"));
    }

    #[test]
    fn pending_vault_reference_whitespace_is_visible() {
        let mut incomplete = false;
        let detail = visible_field_parts("X-Test", "\n\t ${secret:TOKEN}", &Ok(vec![]),
            &mut incomplete);
        assert!(detail.contains(&format!("sha256:{}", fingerprint("\n\t"))), "{detail}");
        assert!(detail.contains("[secreto TOKEN]"), "{detail}");
        assert!(incomplete);
        let mut incomplete = false;
        let detail = visible_field_parts("X-Test", "  ${secret:TOKEN}", &Ok(vec![]),
            &mut incomplete);
        assert_eq!(detail, "  [secreto TOKEN]");
        assert!(!incomplete);
    }

    #[test]
    fn pending_authentication_scheme_with_vault_reference() {
        let notice = |authorization: &str| {
            let request = json!({
                "method": "POST",
                "url": "https://example.com/path",
                "headers": {"Authorization": authorization, "X-Vault": "${secret:OTHER}"}
            });
            notice_detail(&request, &Ok(vec![])).0
        };
        for scheme in ["Bearer", "basic", "TOKEN"] {
            let detail = notice(&format!("{scheme} ${{secret:TOKEN}}"));
            assert!(detail.contains(&format!("{scheme} [secreto TOKEN]")), "{detail}");
            assert!(!detail.contains("incompleto: true"), "{detail}");
        }
        let detail = notice("Bearer abc${secret:TOKEN}");
        assert!(!detail.contains("Bearer abc"), "{detail}");
        assert!(detail.contains(&format!("sha256:{}", fingerprint("Bearer abc"))), "{detail}");
        assert!(detail.contains("[secreto TOKEN]"), "{detail}");
        let detail = notice("Bearer literal");
        assert!(!detail.contains("Bearer literal"), "{detail}");
        assert!(detail.contains(&format!("sha256:{}", fingerprint("Bearer literal"))), "{detail}");
    }

    #[test]
    fn pending_masks_literal_credentials() {
        let token = "abc12345678901234567890123456789";
        let request = json!({
            "method":"POST",
            "url":format!("https://example.com/path?Password=short&mode={token}&plain=hello"),
            "headers":{"Authorization":"literal", "X-Mode":token,
                "X-Other":"hello", "Cookie":"${secret:COOKIE}"},
            "body":"{\"password\":\"visible\"}"
        });
        let (detail, _) = notice_detail(&request, &Ok(vec![]));
        assert!(!detail.contains("literal"), "{detail}");
        assert!(!detail.contains("short"), "{detail}");
        assert!(!detail.contains(token), "{detail}");
        assert!(detail.contains(&format!("sha256:{}", fingerprint(token))), "{detail}");
        assert!(detail.contains("[secreto COOKIE]"), "{detail}");
        assert!(detail.contains("plain: hello"), "{detail}");
        assert!(detail.contains("password: visible"), "{detail}");
    }

    #[test]
    fn pending_empty_vault_without_key_is_readable() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::open_in_memory().unwrap();
        assert_eq!(vault_values(&store, tmp.path()).unwrap(), Vec::<String>::new());
        std::fs::write(tmp.path().join("secrets.key"), b"invalid").unwrap();
        assert!(vault_values(&store, tmp.path()).is_err());
    }

    #[test]
    fn pending_unreadable_vault_has_distinct_refusal() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::open_in_memory().unwrap();
        crate::services::secret_store::SecretStore::new(&store, tmp.path()).create("TOKEN", "private-value", vec![], "test", 1).unwrap();
        let request = json!({"method":"POST", "url":"http://localhost:12345/path", "headers":{"Authorization":"${secret:TOKEN}"}});
        let unreadable = tempfile::tempdir().unwrap();
        let before = store.list_attention(true).unwrap().len();
        assert_eq!(
            hold(&store, unreadable.path(), &request, "test", 1).unwrap_err(),
            "No puedo comprobar los secretos guardados, así que no preparo esta acción."
        );
        assert_eq!(store.list_attention(true).unwrap().len(), before);
        let audit = store.list_audit().unwrap();
        let refusal = audit.iter().find(|row| row.action == "action.refused").unwrap();
        assert_eq!(refusal.params_json, "{}");
        assert_eq!(refusal.outcome, "denied");
    }

    #[tokio::test]
    async fn approved_action_waits_until_permit_is_released() {
        use std::{sync::{Arc, Mutex}, time::Duration};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::open_in_memory().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://localhost:{}", listener.local_addr().unwrap().port());
        crate::services::secret_store::SecretStore::new(&store, tmp.path()).create("TOKEN", "private-value", vec![crate::services::secret_store::Destination::parse(&origin).unwrap()], "test", 1).unwrap();
        let request = json!({"method":"POST", "url":format!("{origin}/path"), "headers":{"Authorization":"${secret:TOKEN}"}});
        let id = hold(&store, tmp.path(), &request, "test", 1).unwrap();
        decide(&store, id, "permitir", "operator", 2).unwrap();
        let shared = Arc::new(Mutex::new((store, Default::default(), Default::default(), Default::default(), Duration::from_secs(1), Default::default(), Duration::from_secs(1), Default::default(), tokio::sync::broadcast::channel(4).0, tokio::sync::mpsc::channel(4).0)));
        let permits = Arc::new(tokio::sync::Semaphore::new(1));
        let permit = permits.acquire().await.unwrap();
        let task = tokio::spawn(run(shared.clone(), tmp.path().to_owned(), request, id,
            permits.clone(), Arc::new(tokio::sync::Notify::new())));
        assert!(tokio::time::timeout(Duration::from_millis(100), listener.accept()).await.is_err());
        assert!(!task.is_finished());
        drop(permit);
        let (mut peer, _) = tokio::time::timeout(Duration::from_secs(3), listener.accept()).await.unwrap().unwrap();
        let mut bytes = [0; 4096]; peer.read(&mut bytes).await.unwrap();
        peer.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n").await.unwrap();
        task.await.unwrap();
        let guard = shared.lock().unwrap();
        assert!(guard.0.pending_action(id).unwrap().is_none());
        let secret = crate::services::secret_store::SecretStore::new(&guard.0, tmp.path()).get("TOKEN").unwrap();
        assert!(secret.last_used_at.is_some());
        let audit = guard.0.list_audit().unwrap();
        let event = audit.iter().find(|row| row.action == "secret.http_request").unwrap();
        let params: Value = serde_json::from_str(&event.params_json).unwrap();
        assert_eq!(params["names"], json!(["TOKEN"]));
        assert_eq!(params["method"], "POST");
        assert_eq!(params["origin"], origin);
        assert_eq!(event.outcome, "200");
    }

    #[tokio::test(start_paused = true)]
    async fn approved_action_reports_busy_after_thirty_seconds() {
        use std::{sync::{Arc, Mutex}, time::Duration};
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::open_in_memory().unwrap();
        crate::services::secret_store::SecretStore::new(&store, tmp.path()).create("TOKEN", "private-value", vec![], "test", 1).unwrap();
        let request = json!({"method":"POST", "url":"http://localhost:12345/path", "headers":{"Authorization":"${secret:TOKEN}"}});
        let id = hold(&store, tmp.path(), &request, "test", 1).unwrap();
        decide(&store, id, "permitir", "operator", 2).unwrap();
        let shared = Arc::new(Mutex::new((store, Default::default(), Default::default(), Default::default(), Duration::from_secs(1), Default::default(), Duration::from_secs(1), Default::default(), tokio::sync::broadcast::channel(4).0, tokio::sync::mpsc::channel(4).0)));
        let permits = Arc::new(tokio::sync::Semaphore::new(0));
        let task = tokio::spawn(run(shared.clone(), tmp.path().to_owned(), request, id, permits,
            Arc::new(tokio::sync::Notify::new())));
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_secs(29)).await;
        assert!(!task.is_finished());
        tokio::time::advance(Duration::from_secs(1)).await;
        task.await.unwrap();
        let guard = shared.lock().unwrap();
        assert!(guard.0.pending_action(id).unwrap().is_none());
        assert!(guard.0.list_attention(true).unwrap().iter().any(|item| item.title == "No se pudo: test (Nova está ocupada)"));
    }

    #[test]
    fn decodes_query_and_displays_mixed_header_with_fingerprints() {
        let request = json!({"method":"POST", "url":"https://example.com/path?mode=hello%20world&bad=%ZZ&token=prefix%20hiddenvalue", "headers":{"Authorization":"Bearer ${secret:TOKEN} suffix"}, "body":"x".repeat(205)});
        let (detail, _) = notice_detail(&request, &Ok(vec!["hiddenvalue".into()]));
        assert!(detail.contains("mode: hello world"), "{detail}");
        assert!(detail.contains("bad: %ZZ"), "{detail}");
        assert!(!detail.contains("hiddenvalue"), "{detail}");
        assert!(detail.contains("[secreto TOKEN]"), "{detail}");
        assert!(detail.contains(&format!("sha256:{}", fingerprint("xxxxx"))), "{detail}");
        assert_eq!(fingerprint("xxxxx").len(), 16);
        let mut changed = request.clone();
        changed["url"] = json!("https://example.com/path?mode=other&bad=%ZZ&token=prefix%20hiddenvalue");
        assert_ne!(detail, notice_detail(&changed, &Ok(vec!["hiddenvalue".into()])).0);
        changed = request.clone();
        changed["headers"]["X-Test"] = json!("different");
        assert_ne!(detail, notice_detail(&changed, &Ok(vec!["hiddenvalue".into()])).0);
    }

    #[test]
    fn displays_headers_query_values_and_override_without_secrets() {
        let request = json!({"method":"POST", "url":"https://example.com/path?mode=first&token=hiddenvalue", "headers":{"Authorization":"Bearer ${secret:TOKEN}", "X-Method-Override":"DELETE", "X-Mode":"one"}});
        let (detail, _) = notice_detail(&request, &Ok(vec!["hiddenvalue".into()]));
        assert!(detail.contains("Parámetro: mode: first"), "{detail}");
        assert!(detail.contains("Parámetro: token: (contiene un secreto)"), "{detail}");
        assert!(detail.contains("[secreto TOKEN]"), "{detail}");
        assert!(detail.contains("x-mode: one"), "{detail}");
        assert!(detail.contains("Atención: cambia el método a DELETE"), "{detail}");
        assert!(!detail.contains("hiddenvalue"));
    }
}

pub(crate) const CLEAR_SECRET: &str = "La orden contiene un secreto escrito en claro; usa una referencia al secreto.";
pub(crate) const VAULT_UNREADABLE: &str =
    "No puedo comprobar los secretos guardados, así que no preparo esta acción.";
pub(crate) const QUEUE_FULL: &str = "Hay demasiadas acciones esperando tu aprobación. Revisa los avisos.";

fn contains_plain_secret(request: &super::http_request::Request, secrets: &[String]) -> bool {
    use crate::services::secret_store::{parse_references, Part};
    let body_secret = request.body.as_deref().is_some_and(|body| {
        has_secret(body, secrets) || normalize_numbers(body).and_then(|(text, _)| serde_json::from_str::<NoticeValue>(&text).ok()).is_some_and(|value| value_has_secret(&value, secrets))
    });
    let bytes = request.url.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(high), Some(low)) = ((bytes[i + 1] as char).to_digit(16), (bytes[i + 2] as char).to_digit(16)) {
                decoded.push((high * 16 + low) as u8);
                i += 3;
                continue;
            }
        }
        decoded.push(if bytes[i] == b'+' { b' ' } else { bytes[i] });
        i += 1;
    }
    let encoded_secret = secrets.iter().any(|secret| !secret.is_empty() && decoded.windows(secret.len()).any(|part| part == secret.as_bytes()));
    has_secret(&request.url, secrets) || encoded_secret || body_secret || request.headers.iter().any(|(name, value)| {
        has_secret(name.as_str(), secrets) || parse_references(value).map(|parts| parts.iter().any(|part| matches!(part, Part::Text(text) if has_secret(text, secrets)))).unwrap_or(true)
    })
}

/// Stores the request and creates the approval item. Sends nothing.
pub(crate) fn hold(store: &Store, dir: &std::path::Path, request: &Value, summary: &str, now: i64) -> Result<i64, String> {
    let secrets = vault_values(store, dir);
    let parsed = super::http_request::parse(request).map_err(|_| "Solicitud inválida".to_owned())?;
    let refusal = match &secrets {
        Err(_) => {
            eprintln!("pending action: vault unreadable");
            Some(VAULT_UNREADABLE)
        }
        Ok(list) if contains_plain_secret(&parsed, list) => Some(CLEAR_SECRET),
        Ok(_) => None,
    };
    if let Some(message) = refusal {
        if store.append_audit(&NewAuditEntry { ts: now, actor: "mcp".into(), action: "action.refused".into(), target_node: None, params_json: "{}".into(), outcome: "denied".into() }).is_err() { eprintln!("pending action: could not record refusal"); }
        return Err(message.into());
    }
    let (detail, entity_count) = notice_detail(request, &secrets);
    let mut unused = false;
    let summary = visible(summary, &secrets, &mut unused);
    let title = if entity_count > 20 { format!("Nova pide permiso: {summary} ({entity_count} dispositivos)") } else { format!("Nova pide permiso: {summary}") };
    hold_action(store, request, &summary, &title, &detail, now)
}

fn hold_action(store: &Store, request: &Value, summary: &str, title: &str, detail: &str, now: i64) -> Result<i64, String> {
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
            return Err(Error::InvalidState(QUEUE_FULL.into()));
        }
        let mut random = [0u8; 16];
        getrandom::fill(&mut random)
            .map_err(|_| Error::InvalidState("No se pudo generar identificador".into()))?;
        let token: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
        let marker = format!("{PREFIX}{token}");
        let item = Attention { question: None,
            id: 0,
            node: "core".into(),
            session: marker.clone(),
            kind: "needs_you".into(),
            detail: Some(format!("{title}\n{detail}")),
            title: title.into(),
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
    }).map_err(|error| match error { Error::InvalidState(ref message) if message == QUEUE_FULL => QUEUE_FULL.into(), error => error.to_string() })
}

/// Copies only the known fields and refuses secrets and unknown fields.
fn prepare(store: &Store, dir: &std::path::Path, request: &Value, allowed: &[&str], now: i64)
    -> Result<(Value, Result<Vec<String>, String>), String>
{
    let mut request = request.clone();
    let object = request.as_object_mut().ok_or("Solicitud inválida")?;
    for key in ["brain_token", "actor", "id"] { object.remove(key); }
    if let Some(key) = object.keys().find(|key| !allowed.contains(&key.as_str())) {
        return Err(format!("Campo desconocido: {key}"));
    }
    let secrets = vault_values(store, dir);
    let refusal = match &secrets {
        Err(_) => Some(VAULT_UNREADABLE),
        Ok(list) if object.values().any(|value| match value {
            Value::String(text) => has_secret(text, list),
            Value::Array(values) => values.iter().filter_map(Value::as_str)
                .any(|text| has_secret(text, list)),
            _ => false,
        }) => Some(CLEAR_SECRET),
        _ => None,
    };
    if let Some(message) = refusal {
        let audit = NewAuditEntry { ts: now, actor: "mcp".into(), action: "action.refused".into(),
            target_node: None, params_json: "{}".into(), outcome: "denied".into() };
        if store.append_audit(&audit).is_err() {
            eprintln!("pending action: could not record refusal");
        }
        return Err(message.into());
    }
    Ok((request, secrets))
}

/// Holds an email request without retaining caller credentials.
pub(crate) fn hold_email(store: &Store, dir: &std::path::Path, request: &Value,
    asked: &str, now: i64) -> Result<i64, String>
{
    let action = request["action"].as_str().ok_or("Solicitud inválida")?;
    if request["op"] != "email" || !matches!(action, "send_request" | "reply_request" | "delete") {
        return Err("Solicitud inválida".into());
    }
    let allowed: &[&str] = match action {
        "send_request" => &["op", "action", "account_id", "to", "cc", "subject", "body"],
        "reply_request" => &["op", "action", "account_id", "folder", "uid", "reply_all", "body"],
        _ => &["op", "action", "account_id", "folder", "uid"],
    };
    let (request, secrets) = prepare(store, dir, request, allowed, now)?;
    let action = request["action"].as_str().ok_or("Solicitud inválida")?;
    let required = |key: &str| request[key].as_str().filter(|s| !s.trim().is_empty())
        .ok_or_else(|| format!("El campo {key} es obligatorio"));
    let account_id = required("account_id")?;
    let email = crate::services::email_store::EmailStore::new(store, dir);
    let account = email.get(account_id)?;
    let mut incomplete = false;
    let mut lines = Vec::new();
    if !asked.is_empty() { lines.push(visible(asked, &secrets, &mut incomplete)); }
    lines.push(format!("Cuenta: {}", visible(&account.name, &secrets, &mut incomplete)));
    let title = if action == "send_request" {
        let recipients = |key: &str, mandatory: bool| -> Result<Vec<&str>, String> {
            match request.get(key) {
                None if !mandatory => Ok(vec![]),
                Some(Value::Array(values)) if !mandatory || !values.is_empty() => values.iter()
                    .map(|v| v.as_str().filter(|s| !s.trim().is_empty()).ok_or_else(|| format!("{key} inválido")))
                    .collect(),
                _ => Err(format!("{key} inválido")),
            }
        };
        let to = recipients("to", true)?;
        let cc = recipients("cc", false)?;
        for address in &to { lines.push(format!("Para: {}", visible(address, &secrets, &mut incomplete))); }
        for address in &cc { lines.push(format!("CC: {}", visible(address, &secrets, &mut incomplete))); }
        lines.push(format!("Asunto: {}", visible(required("subject")?, &secrets, &mut incomplete)));
        let first = visible(to[0], &secrets, &mut incomplete);
        let others = to.len() + cc.len() - 1;
        format!("Enviar un correo a {first}{}", if others > 0 { format!(" y {others} más") } else { String::new() })
    } else {
        let folder = required("folder")?;
        let uid = request["uid"].as_u64().filter(|n| *n > 0 && *n <= u32::MAX as u64).ok_or("UID inválido")?;
        lines.push(format!("Carpeta: {}", visible(folder, &secrets, &mut incomplete)));
        lines.push(format!("UID: {uid}"));
        lines.push("Nova no puede mostrar el mensaje original aquí.".into());
        if action == "delete" { "Borrar un correo".into() } else {
            let all = match request.get("reply_all") { None => false, Some(v) => v.as_bool().ok_or("reply_all inválido")? };
            format!("Responder a un correo{}", if all { " a todos" } else { "" })
        }
    };
    if action != "delete" {
        let body = request["body"].as_str().ok_or("El campo body es obligatorio")?;
        lines.push(format!("Cuerpo: {}", visible_limit(body, &secrets, &mut incomplete, 2000)));
    }
    if incomplete { lines.push("Aviso: parte del texto no se muestra completa.".into()); }
    hold_action(store, &request, &title, &title, &lines.join("\n"), now).map_err(|error| {
        if error == QUEUE_FULL { error } else { "No se pudo guardar la solicitud de aprobación".into() }
    })
}

/// Holds a validated session request without retaining caller credentials.
pub(crate) fn hold_session(store: &Store, dir: &std::path::Path, request: &Value,
    asked: &str, now: i64) -> Result<i64, String>
{
    let action = request["action"].as_str().ok_or("Solicitud inválida")?;
    let allowed: &[&str] = match (request["op"].as_str(), action) {
        (Some("session"), "open") => &["op", "action", "node", "cwd", "title", "prompt"],
        (Some("session"), "send") => &["op", "action", "node", "session", "message"],
        (Some("session"), "close") => &["op", "action", "node", "session"],
        _ => return Err("Solicitud inválida".into()),
    };
    let (request, secrets) = prepare(store, dir, request, allowed, now)?;
    let action = request["action"].as_str().ok_or("Solicitud inválida")?;
    match action {
        "open" => serde_json::from_value::<nova_proto::SessionOpen>(request.clone()).map(|_| ()),
        "send" => serde_json::from_value::<nova_proto::SessionSend>(request.clone()).map(|_| ()),
        "close" => serde_json::from_value::<nova_proto::SessionClose>(request.clone()).map(|_| ()),
        _ => unreachable!(),
    }.map_err(|error| format!("Solicitud inválida: {error}"))?;
    let node_id = request["node"].as_str().ok_or("No conozco ese equipo")?;
    let node = store.get_node(node_id).ok()
        .filter(|node| node.status != crate::storage::NodeStatus::Revoked)
        .ok_or("No conozco ese equipo")?;
    let mut incomplete = false;
    let name = visible(&node.display_name, &secrets, &mut incomplete);
    let title = match action {
        "open" => format!("Abrir un agente en {name}"),
        "send" => format!("Escribir a un agente en {name}"),
        _ => format!("Cerrar un agente en {name}"),
    };
    let mut lines = Vec::new();
    if !asked.is_empty() { lines.push(visible(asked, &secrets, &mut incomplete)); }
    lines.push(format!("Equipo: {name}"));
    if action == "open" {
        let cwd = visible(request["cwd"].as_str().unwrap(), &secrets, &mut incomplete);
        let session_title = visible(request["title"].as_str().unwrap_or(""), &secrets,
            &mut incomplete);
        let prompt = visible_limit(request["prompt"].as_str().unwrap_or(""), &secrets,
            &mut incomplete, 2000);
        lines.push(format!("Carpeta: {cwd}"));
        lines.push(format!("Título: {session_title}"));
        lines.push(format!("Encargo: {prompt}"));
    } else {
        let session = request["session"].as_str().unwrap();
        lines.push(format!("Sesión: {}", visible(session, &secrets, &mut incomplete)));
        if let Some(item) = store.list_attention(true).map_err(|error| error.to_string())?
            .into_iter().find(|item| item.node == node_id && item.session == session)
        {
            lines.push(format!("Título: {}", visible(&item.title, &secrets, &mut incomplete)));
        }
        if action == "send" {
            let message = visible_limit(request["message"].as_str().unwrap(), &secrets,
                &mut incomplete, 2000);
            lines.push(format!("Mensaje: {message}"));
        }
    }
    if incomplete { lines.push("Aviso: parte del texto no se muestra completa.".into()); }
    hold_action(store, &request, &title, &title, &lines.join("\n"), now).map_err(|error| {
        if error == QUEUE_FULL { error } else {
            "No se pudo guardar la solicitud de aprobación".into()
        }
    })
}

pub(crate) fn hold_file(store: &Store, dir: &std::path::Path, request: &Value,
    asked: &str, now: i64, digest: Option<(String, u64, String)>) -> Result<i64, String>
{
    let allowed: &[&str] = match (request["op"].as_str(), request["action"].as_str()) {
        (Some("file"), Some("send")) => &[
            "op", "action", "to", "path", "dest_path", "session", "note"],
        (Some("file"), Some("fetch")) => &["op", "action", "node", "path", "to", "dest_path"],
        _ => return Err("Solicitud inválida".into()),
    };
    let (mut request, secrets) = prepare(store, dir, request, allowed, now)?;
    let args = super::file_ops::parse_file(&request).map_err(str::to_owned)?;
    if args.session.is_some() && request.get("dest_path").is_some() {
        return Err("Con una sesión no se puede elegir la carpeta de destino".into());
    }
    if args.session.is_some() && !args.destination.starts_with("node:") {
        return Err("Destino inválido".into());
    }
    let fetch = args.fetch;
    let path = args.path.to_owned();
    let destination = args.destination.to_owned();
    let source_node = args.node.to_owned();
    let dest_path = args.dest_path.clone();
    let session = args.session.clone();
    let note = args.note.clone();
    let size = if fetch { None } else { digest.as_ref().map(|(_, size, _)| *size) };
    let display = |id: &str| -> Result<String, String> {
        store.get_node(id).ok().filter(|node| node.status != crate::storage::NodeStatus::Revoked)
            .map(|node| node.display_name).ok_or_else(|| "No conozco ese dispositivo".into())
    };
    let target = match destination.as_str() {
        "control" => "todos tus dispositivos conectados".into(),
        "nova" => "Nova".into(),
        _ => display(destination.split_once(':').map(|(_, id)| id).unwrap_or(""))?,
    };
    let mut incomplete = false;
    let target = visible(&target, &secrets, &mut incomplete);
    let name = if fetch {
        path.rsplit(['/', '\\']).next().filter(|s| !s.is_empty())
            .ok_or("Nombre de archivo inválido")?.to_owned()
    } else {
        let (name, size, hash) = digest.ok_or("No se pudo leer el archivo")?;
        request["expected_sha256"] = json!(hash);
        request["size"] = json!(size);
        name
    };
    let name = visible(&name, &secrets, &mut incomplete);
    let title = if fetch {
        let source = visible(&display(&source_node)?, &secrets, &mut incomplete);
        format!("Traer el archivo «{name}» de {source}")
    } else { format!("Enviar el archivo «{name}» a {target}") };
    let mut lines = Vec::new();
    if !asked.is_empty() { lines.push(visible(asked, &secrets, &mut incomplete)); }
    lines.push(format!("Archivo: {}", visible(&path, &secrets, &mut incomplete)));
    if let Some(size) = size {
        let text = if size < 1000 { format!("{size} B") } else {
            let (value, unit) = if size < 1_000_000 { (size as f64 / 1000.0, "KB") }
                else { (size as f64 / 1_000_000.0, "MB") };
            format!("{value:.1} {unit}").replace('.', ",")
        };
        lines.push(format!("Tamaño: {text}"));
    }
    lines.push(format!("Destino: {target}"));
    for (value, label, limit) in [(dest_path.as_deref(), "Se guardará en", 200),
        (session.as_deref(), "Sesión", 200), (note.as_deref(), "Nota", 2000)] {
        if let Some(value) = value {
            let shown = visible_limit(value, &secrets, &mut incomplete, limit);
            lines.push(format!("{label}: {shown}"));
        }
    }
    if fetch { lines.push("Nova no puede comprobar el contenido antes de traerlo.".into()); }
    if incomplete { lines.push("Aviso: parte del texto no se muestra completa.".into()); }
    hold_action(store, &request, &title, &title, &lines.join("\n"), now).map_err(|error| {
        if error == QUEUE_FULL { error } else {
            "No se pudo guardar la solicitud de aprobación".into()
        }
    })
}

fn schedule_hash(task: &crate::storage::ScheduledTask) -> String {
    use sha2::{Digest, Sha256};
    let fields = json!([task.id, task.name, task.instruction, task.cron, task.enabled,
        task.deliver_ntfy, task.deliver_voice_device, task.voice_targets, task.deliver_conversation]);
    format!("{:x}", Sha256::digest(fields.to_string().as_bytes()))
}

pub(crate) fn hold_schedule_run(store: &Store, dir: &std::path::Path, request: &Value,
    asked: &str, requester: Option<&str>, now: i64) -> Result<i64, String>
{
    if request["op"] != "schedule" || request["action"] != "run_now" {
        return Err("Solicitud inválida".into());
    }
    let mut untrusted = request.clone();
    if let Some(object) = untrusted.as_object_mut() { object.remove("requester"); }
    let (mut request, secrets) = prepare(store, dir, &untrusted, &["op", "action", "task_id"], now)?;
    let id = request["task_id"].as_str().ok_or("No conozco esa tarea")?;
    let task = store.get_scheduled_task(id).map_err(|_| "No conozco esa tarea")?;
    if !task.enabled { return Err("La tarea está desactivada".into()); }
    request["task_hash"] = json!(schedule_hash(&task));
    if let Some(requester) = requester { request["requester"] = json!(requester); }
    let mut incomplete = false;
    let name = visible(&task.name, &secrets, &mut incomplete);
    let title = format!("Ejecutar ahora la tarea «{name}»");
    let mut lines = Vec::new();
    if !asked.is_empty() { lines.push(visible(asked, &secrets, &mut incomplete)); }
    lines.push(format!("Tarea: {name}"));
    let instruction = visible_limit(&task.instruction, &secrets, &mut incomplete, 2000);
    lines.push(format!("Instrucción: {instruction}"));
    let delivery = super::schedule_ops::delivery(store, &task)
        .map_err(|_| "No se pudo consultar la entrega")?;
    lines.push(format!("Entrega: {}", visible_limit(&delivery, &secrets, &mut incomplete, 2000)));
    if incomplete { lines.push("Aviso: parte del texto no se muestra completa.".into()); }
    hold_action(store, &request, &title, &title, &lines.join("\n"), now).map_err(|error| {
        if error == QUEUE_FULL { error } else { "No se pudo guardar la solicitud de aprobación".into() }
    })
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

pub(crate) enum Outcome { Status(u16), Failed, Busy, Unknown, Done, Rejected(String) }

pub(crate) fn finish(store: &Store, attention_id: i64, summary: &str, outcome: &Outcome, now: i64) -> Result<(), Error> {
    store.transaction(|store| {
        let row = store.pending_action(attention_id)?.ok_or_else(|| Error::InvalidState("Esta solicitud ya no está pendiente".into()))?;
        if row.state != "executing" { return Err(Error::InvalidState("Esta solicitud no se está ejecutando".into())); }
        store.delete_pending_action(attention_id)?;
        let success = matches!(outcome, Outcome::Done) || matches!(outcome, Outcome::Status(status) if (200..300).contains(status));
        let unknown = matches!(outcome, Outcome::Unknown);
        let status = match outcome { Outcome::Status(status) => status.to_string(), Outcome::Done => "ok".into(), _ => "error".into() };
        let params = if unknown { json!({"attention_id":attention_id}) } else { json!({"attention_id":attention_id,"status":status}) };
        store.append_audit(&NewAuditEntry { ts: now, actor: "core".into(), action: if unknown { "action.unknown" } else { "action.executed" }.into(), target_node: None, params_json: params.to_string(), outcome: if unknown { "unknown" } else if success { "ok" } else { "error" }.into() })?;
        let marker = format!("{PREFIX}outcome.{attention_id}");
        let notice = Attention { question: None, id: 0, node: "core".into(), session: marker.clone(), kind: "notice".into(), title: format!("{}: {summary}{}", if unknown { "No se sabe si se completó" } else if success { "Hecho" } else { "No se pudo" }, if matches!(outcome, Outcome::Busy) { " (Nova está ocupada)" } else { "" }), cwd: marker, detail: if unknown { Some("Comprueba su estado antes de pedirlo otra vez.".into()) } else if success { None } else if let Outcome::Rejected(message) = outcome { Some(printable(message).chars().take(300).collect()) } else { Some(format!("Resultado: {status}")) }, question_id: None, options: None, since: now, created_at: now, updated_at: now, resolved_at: None, resolution: None };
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
            let item = Attention { question: None, id: 0, node: "core".into(), session: marker.clone(), kind: "notice".into(), title: format!("No se sabe si se completó: {}", row.summary), cwd: marker, detail: None, question_id: None, options: None, since: now, created_at: now, updated_at: now, resolved_at: None, resolution: None };
            store.upsert_attention(&item)?;
        }
        Ok(())
    })?;
    expire(store, now)?;
    Ok(())
}

pub(crate) async fn run(shared: crate::daemon::serve::Shared, dir: std::path::PathBuf,
    request: Value, attention_id: i64, permits: std::sync::Arc<tokio::sync::Semaphore>,
    wake: std::sync::Arc<tokio::sync::Notify>)
{
    run_with(shared, dir, request, attention_id, permits, super::email_ops::NetworkFactory, wake)
        .await;
}

async fn run_email<F: super::email_ops::MailFactory + Send + 'static>(dir: std::path::PathBuf, request: Value, factory: F) -> Outcome {
    let handle = tokio::runtime::Handle::current();
    match tokio::task::spawn_blocking(move || {
        let store = match Store::open(dir.join("core.db")) {
            Ok(store) => store,
            Err(_) => return Outcome::Rejected("Almacenamiento no disponible".into()),
        };
        let reply = handle.block_on(super::email_ops::request(&store, &dir, &factory, &request, "mcp", super::serve::now()));
        if reply["ok"] == true { Outcome::Done }
        else if reply["unknown"] == true { Outcome::Unknown }
        else { Outcome::Rejected(reply["error"]["message"].as_str().unwrap_or("Operación de correo fallida").into()) }
    }).await {
        Ok(outcome) => outcome,
        Err(_) => Outcome::Unknown,
    }
}

async fn run_session(shared: &crate::daemon::serve::Shared, request: Value) -> Outcome {
    let node = request["node"].as_str().unwrap_or("");
    let action = request["action"].as_str().unwrap_or("");
    let online = shared.lock().ok().is_some_and(|guard| {
        guard.0.get_node(node).ok().is_some_and(|node| {
            node.status == crate::storage::NodeStatus::Online
                && guard.1.get(node.parent_id.as_deref().unwrap_or(&node.id))
                    .is_some_and(|entry| !entry.sender.is_closed())
        })
    });
    if !online { return Outcome::Rejected("El equipo no está conectado".into()); }
    let actor = crate::services::Actor::from_operator(Some("mcp"));
    let uncertain = std::sync::atomic::AtomicBool::new(false);
    match crate::services::sessions::request_marked(
        shared, &actor, node, action, &request, &uncertain).await {
        Ok(_) => Outcome::Done,
        Err(_) if uncertain.load(std::sync::atomic::Ordering::Relaxed) => Outcome::Unknown,
        Err(error) => Outcome::Rejected(error.message),
    }
}

fn run_schedule(shared: &crate::daemon::serve::Shared, request: &Value,
    wake: &tokio::sync::Notify) -> Outcome
{
    let Ok(guard) = shared.lock() else {
        return Outcome::Rejected("Almacenamiento no disponible".into());
    };
    let id = request["task_id"].as_str().unwrap_or("");
    let current = guard.0.get_scheduled_task(id).ok();
    if !current.as_ref().is_some_and(|task| request["task_hash"] == schedule_hash(task)) {
        return Outcome::Rejected(
            "La tarea ha cambiado desde que se pidió; pídela otra vez.".into());
    }
    let call = json!({"op":"schedule","action":"run_now","task_id":id});
    let requester = request["requester"].as_str().filter(|id| {
        guard.0.get_node(id).is_ok_and(|node| node.role == crate::storage::Role::Control
            && node.status != crate::storage::NodeStatus::Revoked)
    });
    let response = super::schedule_ops::run_now_registered(&guard.0, wake, &call, "mcp", super::serve::now(), requester);
    if let Some(id) = response["attention_id"].as_i64() {
        if let Ok(item) = guard.0.get_attention(id) {
            crate::services::attention::broadcast_change(&guard.0, &guard.8, Some(&item), vec![]);
        }
    }
    if response["ok"] == true { Outcome::Done } else {
        Outcome::Rejected(response["error"]["message"].as_str()
            .unwrap_or("No se pudo ejecutar la tarea").into())
    }
}

async fn run_file(shared: &crate::daemon::serve::Shared, dir: &std::path::Path,
    request: Value) -> Outcome
{
    run_file_with_wait(shared, dir, request, std::time::Duration::from_secs(120)).await
}

pub(super) async fn run_file_with_wait(shared: &crate::daemon::serve::Shared,
    dir: &std::path::Path, mut request: Value, wait: std::time::Duration) -> Outcome
{
    let Some(object) = request.as_object_mut() else { return Outcome::Failed };
    let expected = object.remove("expected_sha256")
        .and_then(|value| value.as_str().map(str::to_owned));
    object.remove("size");
    if request["action"] == "send" && expected.is_none() {
        return Outcome::Rejected("Solicitud pendiente inválida".into());
    }
    let reply = if wait == std::time::Duration::from_secs(120) {
        super::file_ops::approved_send(shared, dir, &request, expected).await
    } else {
        super::file_ops::operator_send_with_wait(shared, dir, &request, wait, expected).await
    };
    if reply["unknown"] == true { return Outcome::Unknown; }
    if reply["ok"] != true && reply["errors"].as_array().is_some_and(|errors| {
        !errors.is_empty() && errors.iter().all(|error|
            error["error"] == crate::services::file_store::FILE_CHANGED)
    }) {
        return Outcome::Rejected(crate::services::file_store::FILE_CHANGED.into());
    }
    let errors: Vec<String> = reply["errors"].as_array().into_iter().flatten().map(|error| {
        format!("{}: {}", error["to"].as_str().unwrap_or("destino"),
            error["error"].as_str().unwrap_or("Error"))
    }).collect();
    if reply["ok"] == true {
        if errors.is_empty() { return Outcome::Done; }
        let sent = reply["transfers"].as_array().into_iter().flatten()
            .filter_map(|transfer| transfer["to"].as_str()).collect::<Vec<_>>().join(", ");
        let failed = errors.join("; ");
        return Outcome::Rejected(format!("Solo se envió a: {sent}. Falló: {failed}"));
    }
    let message = if errors.is_empty() {
        reply["error"]["message"].as_str().unwrap_or("No se pudo enviar el archivo").to_owned()
    } else { errors.join("; ") };
    Outcome::Rejected(message)
}

async fn run_with<F: super::email_ops::MailFactory + Send + 'static>(
    shared: crate::daemon::serve::Shared, dir: std::path::PathBuf, request: Value,
    attention_id: i64, permits: std::sync::Arc<tokio::sync::Semaphore>, factory: F,
    wake: std::sync::Arc<tokio::sync::Notify>)
{
    use super::http_request;
    let summary = shared.lock().ok().and_then(|guard| guard.0.pending_action(attention_id).ok().flatten()).map(|row| row.summary).unwrap_or_else(|| "la acción".into());
    let outcome = if request["op"].as_str() == Some("email") {
        run_email(dir.clone(), request, factory).await
    } else if request["op"].as_str() == Some("session") {
        run_session(&shared, request).await
    } else if request["op"].as_str() == Some("schedule") {
        run_schedule(&shared, &request, &wake)
    } else if request["op"].as_str() == Some("file") {
        run_file(&shared, &dir, request).await
    } else {
    let actor = request.get("actor").and_then(Value::as_str).unwrap_or("operator").to_owned();
    async {
        let request = http_request::parse(&request).map_err(|_| Outcome::Failed)?;
        let _permit = match tokio::time::timeout(std::time::Duration::from_secs(30), permits.acquire()).await {
            Ok(Ok(permit)) => permit,
            _ => { http_request::audit(&shared, &dir, &request, &actor, "error", false); return Err(Outcome::Busy); }
        };
        let resolved = match shared.lock().map_err(|_| http_request::Refused::Internal("store unavailable".into())).and_then(|guard| http_request::resolve(&guard.0, &dir, &request)) {
            Ok(resolved) => resolved,
            Err(error) => { http_request::audit(&shared, &dir, &request, &actor, if matches!(error, http_request::Refused::Denied(_)) { "denied" } else { "error" }, false); return Err(Outcome::Failed); }
        };
        let sent = std::sync::atomic::AtomicBool::new(false);
        match http_request::execute(&request, resolved, &sent).await {
            Ok(reply) => { http_request::audit(&shared, &dir, &request, &actor, &reply.status.to_string(), true); Ok(Outcome::Status(reply.status)) }
            Err(failure) => {
                let used = !matches!(failure, http_request::Failure::Connect(_) | http_request::Failure::Timeout { sent: false });
                let result = match &failure { http_request::Failure::Timeout { .. } => "timeout".to_owned(), http_request::Failure::Encoding(status) => status.to_string(), _ => "error".to_owned() };
                http_request::audit(&shared, &dir, &request, &actor, &result, used);
                Err(if matches!(failure, http_request::Failure::Unknown | http_request::Failure::Timeout { sent: true }) || sent.load(std::sync::atomic::Ordering::Relaxed) { Outcome::Unknown } else { Outcome::Failed })
            }
        }
    }.await.unwrap_or_else(|outcome| outcome)
    };
    if let Ok(guard) = shared.lock() {
        if finish(&guard.0, attention_id, &summary, &outcome, super::serve::now()).is_err() { eprintln!("pending action: could not record outcome"); }
        crate::services::attention::broadcast_change(&guard.0, &guard.8, None, vec![]);
    }
}
