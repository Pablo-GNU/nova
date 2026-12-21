use std::time::Duration;

use chrono::NaiveDate;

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
    pub text: Option<String>,
    pub html: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MailError {
    Auth,
    Unreachable,
    Tls,
    Timeout,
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
}

#[allow(async_fn_in_trait)]
pub trait MailTransport: Send + Sync {
    async fn list_folders(&self) -> Result<Vec<String>, MailError>;
    async fn search(&self, folder: &str, q: &SearchQuery, limit: usize) -> Result<Vec<MailSummary>, MailError>;
    async fn fetch(&self, folder: &str, uid: u32) -> Result<RawMail, MailError>;
    async fn send(&self, raw: Vec<u8>) -> Result<(), MailError>;
}

pub struct MailService<T: MailTransport> {
    transport: T,
    permissions: Permissions,
    timeout: Duration,
}

impl<T: MailTransport> MailService<T> {
    pub fn new(transport: T, permissions: Permissions) -> Self {
        Self { transport, permissions, timeout: Duration::from_secs(20) }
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
        Ok(MailMessage { uid, from, to, subject, date, unseen, snippet, body: cap_body(body) })
    }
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

fn html_to_text(html: &str) -> String {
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
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Fake {
        raw: RawMail,
        delay: Duration,
        calls: AtomicUsize,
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
        async fn send(&self, _: Vec<u8>) -> Result<(), MailError> { Ok(()) }
    }

    fn service(text: Option<&str>, html: Option<&str>, read: bool) -> MailService<Fake> {
        MailService::new(Fake {
            raw: RawMail {
                summary: MailSummary { uid: 1, from: "a".into(), to: vec!["b".into()], subject: "s".into(), date: None, unseen: true, snippet: "preview".into() },
                text: text.map(str::to_owned), html: html.map(str::to_owned),
            },
            delay: Duration::ZERO, calls: AtomicUsize::new(0),
        }, Permissions { read, send: false, reply: false })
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
    async fn slow_transport_maps_to_timeout() {
        let mut svc = service(None, None, true);
        svc.timeout = Duration::from_millis(50);
        svc.transport.delay = Duration::from_millis(200);
        assert_eq!(svc.search("INBOX", &SearchQuery::default(), 10).await, Err(MailError::Timeout));
        assert_eq!(svc.fetch("INBOX", 1).await, Err(MailError::Timeout));
    }
}
