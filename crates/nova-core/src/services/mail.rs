use std::time::Duration;

use chrono::NaiveDate;
use lettre::{message::Mailbox, Message};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailSummary {
    pub uid: u32,
    pub from: String,
    pub to: Vec<String>,
    pub subject: String,
    pub date: Option<String>,
    pub unseen: bool,
    pub snippet: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailMessage {
    pub uid: u32,
    pub from: String,
    pub to: Vec<String>,
    pub cc: Vec<String>,
    pub subject: String,
    pub date: Option<String>,
    pub unseen: bool,
    pub snippet: String,
    pub body: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SearchQuery {
    pub from: Option<String>,
    pub subject: Option<String>,
    pub since: Option<NaiveDate>,
    pub unseen: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawMail {
    pub summary: MailSummary,
    pub cc: Vec<String>,
    pub message_id: Option<String>,
    pub references: Option<String>,
    pub text: Option<String>,
    pub html: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreparedKind { Send, Reply }

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedMessage {
    pub kind: PreparedKind,
    pub to: Vec<String>,
    pub cc: Vec<String>,
    pub subject: String,
    pub in_reply_to: Option<String>,
    pub references: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MailError {
    Auth,
    Unreachable,
    Tls,
    Timeout,
    Unknown,
    Rejected(String),
    TooLarge,
    Permission(&'static str),
    NotFound,
    Other(String),
}

impl MailError {
    pub fn user_message(&self) -> String {
        match self {
            Self::Auth => "Usuario o contraseña incorrectos".into(),
            Self::Unreachable => "No se puede conectar con el servidor".into(),
            Self::Tls => "Error de cifrado TLS".into(),
            Self::Timeout => "El servidor tardó demasiado".into(),
            Self::Unknown => "No se sabe si el correo llegó a enviarse; revisa la carpeta Enviados antes de reintentar".into(),
            Self::Rejected(text) => format!("El servidor rechazó el correo: {text}"),
            Self::TooLarge => "El mensaje es demasiado grande".into(),
            Self::Permission("borrar") => "Nova no tiene permiso para borrar correos de esta cuenta.".into(),
            Self::Permission(action) => format!("La cuenta no tiene permiso para {action}"),
            Self::NotFound => "Mensaje no encontrado".into(),
            Self::Other(message) => message.clone(),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Permissions {
    pub read: bool,
    pub send: bool,
    pub reply: bool,
    pub delete: bool,
}

#[allow(async_fn_in_trait)]
pub trait MailTransport: Send + Sync {
    async fn list_folders(&self) -> Result<Vec<String>, MailError>;
    async fn search(&self, folder: &str, q: &SearchQuery, limit: usize) -> Result<Vec<MailSummary>, MailError>;
    async fn fetch(&self, folder: &str, uid: u32) -> Result<RawMail, MailError>;
    async fn send(&self, raw: Vec<u8>) -> Result<(), MailError>;
    async fn trash(&self, folder: &str, uid: u32) -> Result<(), MailError>;
}

pub struct MailService<T: MailTransport> {
    transport: T,
    permissions: Permissions,
    account_address: String,
    timeout: Duration,
}

impl<T: MailTransport> MailService<T> {
    pub fn new(transport: T, permissions: Permissions, account_address: impl Into<String>) -> Self {
        Self { transport, permissions, account_address: account_address.into(), timeout: Duration::from_secs(20) }
    }

    pub async fn search(&self, folder: &str, q: &SearchQuery, limit: usize) -> Result<Vec<MailSummary>, MailError> {
        if !self.permissions.read {
            return Err(MailError::Permission("leer"));
        }
        tokio::time::timeout(self.timeout, self.transport.search(folder, q, limit))
            .await.map_err(|_| MailError::Timeout)?
    }

    pub async fn fetch(&self, folder: &str, uid: u32) -> Result<MailMessage, MailError> {
        if !self.permissions.read {
            return Err(MailError::Permission("leer"));
        }
        let raw = tokio::time::timeout(self.timeout, self.transport.fetch(folder, uid))
            .await.map_err(|_| MailError::Timeout)??;
        let body = raw.text.unwrap_or_else(|| raw.html.as_deref().map(html_to_text).unwrap_or_default());
        let MailSummary { uid, from, to, subject, date, unseen, snippet } = raw.summary;
        Ok(MailMessage { uid, from, to, cc: raw.cc, subject, date, unseen, snippet, body: cap_body(body) })
    }

    pub async fn trash(&self, folder: &str, uid: u32) -> Result<(), MailError> {
        if !self.permissions.delete { return Err(MailError::Permission("borrar")); }
        tokio::time::timeout(self.timeout, self.transport.trash(folder, uid)).await.map_err(|_| MailError::Timeout)?
            .map_err(|error| if error == MailError::NotFound { MailError::Other("No se encontró la Papelera".into()) } else { error })
    }

    pub async fn send(&self, to: &[String], cc: &[String], subject: &str, body: &str) -> Result<(), MailError> {
        if !self.permissions.send { return Err(MailError::Permission("enviar")); }
        let mut builder = Message::builder().from(parse_mailbox(&self.account_address)?).subject(subject);
        for address in to { builder = builder.to(parse_mailbox(address)?); }
        for address in cc { builder = builder.cc(parse_mailbox(address)?); }
        let message = builder.body(body.to_owned()).map_err(|_| MailError::Other("No se pudo crear el mensaje".into()))?;
        self.transport.send(message.formatted()).await
    }

    pub async fn prepare_reply(&self, folder: &str, uid: u32, reply_all: bool) -> Result<PreparedMessage, MailError> {
        if !self.permissions.reply { return Err(MailError::Permission("responder")); }
        let raw = tokio::time::timeout(self.timeout, self.transport.fetch(folder, uid)).await.map_err(|_| MailError::Timeout)??;
        let own = parse_mailbox(&self.account_address)?;
        let from = parse_mailbox(&raw.summary.from)?;
        let mut seen = std::collections::HashSet::new();
        seen.insert(own.email.to_string().to_ascii_lowercase());
        let mut to = Vec::new();
        let mut cc = Vec::new();
        let own_message = !seen.insert(from.email.to_string().to_ascii_lowercase());
        if !own_message { to.push(from.to_string()); }
        if reply_all || own_message {
            for address in &raw.summary.to {
                match parse_mailbox(address) {
                    Ok(mailbox) if seen.insert(mailbox.email.to_string().to_ascii_lowercase()) => to.push(mailbox.to_string()),
                    Err(_) => eprintln!("Se omitió una dirección de destinatario inválida"),
                    _ => {}
                }
            }
        }
        if reply_all {
            for address in &raw.cc {
                match parse_mailbox(address) {
                    Ok(mailbox) if seen.insert(mailbox.email.to_string().to_ascii_lowercase()) => cc.push(mailbox.to_string()),
                    Err(_) => eprintln!("Se omitió una dirección de destinatario inválida"),
                    _ => {}
                }
            }
        }
        let subject = &raw.summary.subject;
        let subject = if subject.get(..3).is_some_and(|s| s.eq_ignore_ascii_case("re:")) { subject.clone() } else { format!("Re: {subject}") };
        let references = if let Some(id) = &raw.message_id {
            if id.contains(['\r', '\n']) || raw.references.as_ref().is_some_and(|r| r.contains(['\r', '\n'])) {
                return Err(MailError::Other("Cabeceras de respuesta inválidas".into()));
            }
            Some(match raw.references.filter(|r| !r.trim().is_empty()) {
                Some(previous) => format!("{} {}", previous.trim(), id),
                None => id.clone(),
            })
        } else { None };
        Ok(PreparedMessage { kind: PreparedKind::Reply, to, cc, subject, in_reply_to: raw.message_id, references })
    }

    pub async fn send_prepared(&self, prepared: &PreparedMessage, body: &str) -> Result<(), MailError> {
        match prepared.kind {
            PreparedKind::Send if !self.permissions.send => return Err(MailError::Permission("enviar")),
            PreparedKind::Reply if !self.permissions.reply => return Err(MailError::Permission("responder")),
            _ => {}
        }
        if prepared.in_reply_to.as_ref().is_some_and(|v| v.contains(['\r', '\n'])) || prepared.references.as_ref().is_some_and(|v| v.contains(['\r', '\n'])) {
            return Err(MailError::Other("Cabeceras de respuesta inválidas".into()));
        }
        let mut builder = Message::builder().from(parse_mailbox(&self.account_address)?).subject(&prepared.subject);
        for address in &prepared.to { builder = builder.to(parse_mailbox(address)?); }
        for address in &prepared.cc { builder = builder.cc(parse_mailbox(address)?); }
        if let Some(id) = &prepared.in_reply_to { builder = builder.in_reply_to(id.clone()); }
        if let Some(references) = &prepared.references { builder = builder.references(references.clone()); }
        let message = builder.body(body.to_owned()).map_err(|_| MailError::Other("No se pudo crear el mensaje".into()))?;
        self.transport.send(message.formatted()).await
    }

    pub async fn reply(&self, folder: &str, uid: u32, body: &str, reply_all: bool) -> Result<(), MailError> {
        let prepared = self.prepare_reply(folder, uid, reply_all).await?;
        self.send_prepared(&prepared, body).await
    }
}

fn parse_mailbox(address: &str) -> Result<Mailbox, MailError> {
    address.parse().map_err(|_| MailError::Other("Dirección de correo inválida".into()))
}

fn cap_body(mut body: String) -> String {
    const MAX: usize = 64 * 1024;
    const SUFFIX: &str = "… (recortado)";
    if body.len() > MAX {
        let mut end = MAX - SUFFIX.len();
        while !body.is_char_boundary(end) { end -= 1; }
        body.truncate(end);
        body.push_str(SUFFIX);
    }
    body
}

pub(super) fn html_to_text(html: &str) -> String {
    let mut output = String::new();
    let mut rest = html;
    let mut hidden: Option<&str> = None;
    while !rest.is_empty() {
        if rest.starts_with('<') {
            if let Some(end) = rest.find('>') {
                let tag = rest[1..end].trim();
                let name = tag.trim_start_matches('/').split(|c: char| c.is_whitespace() || c == '/').next().unwrap_or("");
                if let Some(active) = hidden {
                    if tag.starts_with('/') && name.eq_ignore_ascii_case(active) { hidden = None; }
                } else if !tag.starts_with('/') && (name.eq_ignore_ascii_case("script") || name.eq_ignore_ascii_case("style")) {
                    hidden = Some(if name.eq_ignore_ascii_case("script") { "script" } else { "style" });
                } else {
                    output.push(' ');
                }
                rest = &rest[end + 1..];
                continue;
            }
        }
        let ch = rest.chars().next().unwrap();
        if hidden.is_none() {
            if ch == '&' {
                let entities = [("&amp;", "&"), ("&lt;", "<"), ("&gt;", ">"), ("&quot;", "\""), ("&#39;", "'"), ("&nbsp;", " ")];
                if let Some((entity, decoded)) = entities.iter().find(|(entity, _)| rest.starts_with(entity)) {
                    output.push_str(decoded);
                    rest = &rest[entity.len()..];
                    continue;
                }
            }
            output.push(ch);
        }
        rest = &rest[ch.len_utf8()..];
    }
    output.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{atomic::{AtomicUsize, Ordering}, Mutex};

    struct Fake {
        raw: RawMail,
        delay: Duration,
        calls: AtomicUsize,
        sent: Mutex<Vec<Vec<u8>>>,
        trashed: Mutex<Vec<(String, u32)>>,
    }

    impl MailTransport for Fake {
        async fn list_folders(&self) -> Result<Vec<String>, MailError> { Ok(vec!["INBOX".into()]) }
        async fn search(&self, _: &str, _: &SearchQuery, _: usize) -> Result<Vec<MailSummary>, MailError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(self.delay).await;
            Ok(vec![self.raw.summary.clone()])
        }
        async fn fetch(&self, _: &str, _: u32) -> Result<RawMail, MailError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(self.delay).await;
            Ok(self.raw.clone())
        }
        async fn trash(&self, folder: &str, uid: u32) -> Result<(), MailError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.trashed.lock().unwrap().push((folder.to_owned(), uid));
            tokio::time::sleep(self.delay).await;
            Ok(())
        }
        async fn send(&self, raw: Vec<u8>) -> Result<(), MailError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(self.delay).await;
            self.sent.lock().unwrap().push(raw);
            Ok(())
        }
    }

    fn service(text: Option<&str>, html: Option<&str>, read: bool) -> MailService<Fake> {
        MailService::new(Fake {
            raw: RawMail {
                summary: MailSummary { uid: 1, from: "a".into(), to: vec!["b".into()], subject: "s".into(), date: None, unseen: true, snippet: "preview".into() },
                cc: vec![], message_id: None, references: None,
                text: text.map(str::to_owned), html: html.map(str::to_owned),
            },
            delay: Duration::ZERO, calls: AtomicUsize::new(0), sent: Mutex::new(vec![]), trashed: Mutex::new(vec![]),
        }, Permissions { read, send: false, reply: false, delete: false }, "me@example.com")
    }

    #[tokio::test]
    async fn trash_checks_permission_and_forwards_folder_and_uid() {
        let mut svc = service(None, None, false);
        assert_eq!(svc.trash("INBOX", 42).await, Err(MailError::Permission("borrar")));
        assert!(svc.transport.trashed.lock().unwrap().is_empty());
        svc.permissions.delete = true;
        svc.trash("INBOX", 42).await.unwrap();
        assert_eq!(*svc.transport.trashed.lock().unwrap(), vec![("INBOX".to_string(), 42)]);
        svc.timeout = Duration::from_millis(50);
        svc.transport.delay = Duration::from_millis(200);
        assert_eq!(svc.trash("INBOX", 43).await, Err(MailError::Timeout));
    }

    #[tokio::test]
    async fn permission_denies_read_without_transport_call() {
        let svc = service(None, None, false);
        assert_eq!(svc.search("INBOX", &SearchQuery::default(), 10).await, Err(MailError::Permission("leer")));
        assert_eq!(svc.fetch("INBOX", 1).await, Err(MailError::Permission("leer")));
        assert_eq!(svc.transport.calls.load(Ordering::SeqCst), 0);
        assert_eq!(MailError::Permission("leer").user_message(), "La cuenta no tiene permiso para leer");
    }

    #[tokio::test]
    async fn html_is_cleaned_and_entities_decoded() {
        let svc = service(None, Some("<p> Hola&nbsp; &amp; &lt;x&gt; &quot;ok&quot; &#39;s&#39;</p><SCRIPT>secret</SCRIPT><style>hidden</style><p> mundo </p>"), true);
        let message = svc.fetch("INBOX", 1).await.unwrap();
        assert_eq!(message.body, "Hola & <x> \"ok\" 's' mundo");
        assert_eq!(message.uid, 1);
        assert_eq!(message.snippet, "preview");
    }

    #[tokio::test]
    async fn plain_text_is_preferred_and_search_preserved() {
        let svc = service(Some("plain\n text"), Some("<p>html</p>"), true);
        assert_eq!(svc.fetch("INBOX", 1).await.unwrap().body, "plain\n text");
        assert_eq!(svc.search("INBOX", &SearchQuery::default(), 10).await.unwrap(), vec![svc.transport.raw.summary.clone()]);
    }

    #[tokio::test]
    async fn body_cap_is_utf8_safe_and_includes_suffix() {
        let input = "é".repeat(40_000);
        let svc = service(Some(&input), None, true);
        let body = svc.fetch("INBOX", 1).await.unwrap().body;
        assert!(body.len() <= 64 * 1024);
        assert!(body.ends_with("… (recortado)"));
        assert!(input.starts_with(body.strip_suffix("… (recortado)").unwrap()));
    }

    #[tokio::test]
    async fn send_and_reply_require_their_permissions() {
        let svc = service(None, None, false);
        assert_eq!(svc.send(&["a@example.com".into()], &[], "Subject", "body").await, Err(MailError::Permission("enviar")));
        assert_eq!(svc.reply("INBOX", 1, "body", true).await, Err(MailError::Permission("responder")));
        assert_eq!(svc.transport.calls.load(Ordering::SeqCst), 0);
        assert!(svc.transport.sent.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn prepared_reply_freezes_recipients_and_requires_reply_permission_without_message_id() {
        let mut svc = service(None, None, true);
        svc.transport.raw.summary.from = "author@example.com".into();
        svc.transport.raw.summary.to = vec!["other@example.com".into()];
        svc.transport.raw.cc = vec!["cc@example.com".into()];
        assert_eq!(svc.fetch("INBOX", 1).await.unwrap().cc, vec!["cc@example.com"]);
        assert_eq!(svc.prepare_reply("INBOX", 1, true).await.unwrap_err(), MailError::Permission("responder"));
        svc.permissions.reply = true;
        let prepared = svc.prepare_reply("INBOX", 1, true).await.unwrap();
        assert_eq!(prepared.kind, PreparedKind::Reply);
        assert_eq!(prepared.to, vec!["author@example.com", "other@example.com"]);
        assert_eq!(prepared.cc, vec!["cc@example.com"]);
        assert_eq!(prepared.subject, "Re: s");
        assert_eq!(prepared.in_reply_to, None);
        assert_eq!(prepared.references, None);
        svc.transport.raw.summary.from = "changed@example.com".into();
        let calls = svc.transport.calls.load(Ordering::SeqCst);
        svc.send_prepared(&prepared, "body").await.unwrap();
        assert_eq!(svc.transport.calls.load(Ordering::SeqCst), calls + 1);
        let sent = svc.transport.sent.lock().unwrap();
        let message = String::from_utf8_lossy(&sent[0]);
        assert!(message.contains("To: author@example.com, other@example.com\r\n"), "{message}");
        assert!(message.contains("Cc: cc@example.com\r\n"), "{message}");
        assert!(!message.contains("changed@example.com"));
        drop(sent);
        svc.permissions.reply = false;
        svc.permissions.send = true;
        assert_eq!(svc.send_prepared(&prepared, "body").await, Err(MailError::Permission("responder")));
        let mut new_message = prepared.clone();
        new_message.kind = PreparedKind::Send;
        svc.send_prepared(&new_message, "body").await.unwrap();
        svc.permissions.send = false;
        assert_eq!(svc.send_prepared(&new_message, "body").await, Err(MailError::Permission("enviar")));
    }

    #[tokio::test]
    async fn reply_all_threads_and_deduplicates_recipients() {
        let mut svc = service(None, None, false);
        svc.permissions.reply = true;
        svc.transport.raw.summary.from = "Author <author@example.com>".into();
        svc.transport.raw.summary.to = vec!["Me <ME@example.com>".into(), "other@example.com".into()];
        svc.transport.raw.cc = vec!["cc@example.com".into(), "other@example.com".into()];
        svc.transport.raw.summary.subject = "re: Existing".into();
        svc.transport.raw.message_id = Some("<original@example.com>".into());
        svc.transport.raw.references = Some("<older@example.com>".into());
        svc.reply("INBOX", 1, "reply body", true).await.unwrap();
        let sent = svc.transport.sent.lock().unwrap();
        let message = String::from_utf8_lossy(&sent[0]);
        assert!(message.contains("From: me@example.com\r\n"), "{message}");
        assert!(message.contains("author@example.com"));
        assert!(message.contains("other@example.com"));
        assert!(message.contains("Cc: cc@example.com\r\n"), "{message}");
        assert!(!message.contains("ME@example.com"));
        assert_eq!(message.matches("other@example.com").count(), 1);
        assert!(message.contains("Subject: re: Existing\r\n"));
        assert!(message.contains("In-Reply-To: <original@example.com>\r\n"));
        assert!(message.contains("References: <older@example.com> <original@example.com>\r\n"));
        assert!(message.ends_with("reply body"));
    }

    #[tokio::test]
    async fn send_validates_addresses_and_sends_formatted_message() {
        let mut svc = service(None, None, false);
        svc.permissions.send = true;
        let error = svc.send(&["bad address".into()], &[], "Subject", "body").await.unwrap_err();
        assert_eq!(error.user_message(), "Dirección de correo inválida");
        assert_eq!(svc.transport.calls.load(Ordering::SeqCst), 0);
        svc.send(&["to@example.com".into()], &["cc@example.com".into()], "Subject", "body").await.unwrap();
        let sent = svc.transport.sent.lock().unwrap();
        let message = String::from_utf8_lossy(&sent[0]);
        assert!(message.contains("To: to@example.com\r\n"));
        assert!(message.contains("Cc: cc@example.com\r\n"));
        assert!(message.contains("Subject: Subject\r\n"));
        assert!(message.ends_with("body"));
    }

    #[tokio::test]
    async fn send_uses_service_account_as_sender() {
        let mut svc = service(None, None, false);
        svc.permissions.send = true;
        svc.send(&["to@example.com".into()], &[], "Subject", "body").await.unwrap();
        let sent = svc.transport.sent.lock().unwrap();
        let message = String::from_utf8_lossy(&sent[0]);
        assert!(message.contains("From: me@example.com\r\n"), "{message}");
        assert!(!message.contains("impostor@example.com"));
    }

    #[tokio::test]
    async fn reply_to_own_message_uses_original_recipients() {
        let mut svc = service(None, None, false);
        svc.permissions.reply = true;
        svc.transport.raw.summary.from = "ME@example.com".into();
        svc.transport.raw.summary.to = vec!["recipient@example.com".into()];
        svc.reply("Sent", 1, "body", false).await.unwrap();
        let sent = svc.transport.sent.lock().unwrap();
        let message = String::from_utf8_lossy(&sent[0]);
        assert!(message.contains("To: recipient@example.com\r\n"), "{message}");
    }

    #[tokio::test]
    async fn reply_all_skips_invalid_recipients() {
        let mut svc = service(None, None, false);
        svc.permissions.reply = true;
        svc.transport.raw.summary.from = "author@example.com".into();
        svc.transport.raw.summary.to = vec!["bad address".into(), "other@example.com".into()];
        svc.transport.raw.cc = vec!["bad address".into(), "cc@example.com".into()];
        svc.reply("INBOX", 1, "body", true).await.unwrap();
        let sent = svc.transport.sent.lock().unwrap();
        let message = String::from_utf8_lossy(&sent[0]);
        assert!(message.contains("author@example.com"));
        assert!(message.contains("other@example.com"));
        assert!(message.contains("cc@example.com"));
        assert!(!message.contains("bad address"));
    }

    #[tokio::test]
    async fn reply_to_sender_adds_prefix_and_times_out_sending() {
        let mut svc = service(None, None, false);
        svc.permissions.reply = true;
        svc.transport.raw.summary.from = "author@example.com".into();
        svc.transport.raw.summary.to = vec!["other@example.com".into()];
        svc.reply("INBOX", 1, "body", false).await.unwrap();
        let sent = svc.transport.sent.lock().unwrap();
        let message = String::from_utf8_lossy(&sent[0]);
        assert!(message.contains("Subject: Re: s\r\n"));
        assert!(!message.contains("other@example.com"));
        drop(sent);
        svc.timeout = Duration::from_millis(50);
        svc.transport.delay = Duration::from_millis(200);
        assert_eq!(svc.reply("INBOX", 1, "body", false).await, Err(MailError::Timeout));
    }

    #[tokio::test]
    async fn slow_transport_maps_to_timeout() {
        let mut svc = service(None, None, true);
        svc.timeout = Duration::from_millis(50);
        svc.transport.delay = Duration::from_millis(200);
        assert_eq!(svc.search("INBOX", &SearchQuery::default(), 10).await, Err(MailError::Timeout));
        assert_eq!(svc.fetch("INBOX", 1).await, Err(MailError::Timeout));
    }
}
