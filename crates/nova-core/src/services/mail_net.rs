use std::{sync::Arc, time::Duration};

use async_imap::{Client, Session};
use futures_util::TryStreamExt;
use lettre::{address::Envelope, transport::smtp::authentication::Credentials, AsyncSmtpTransport, AsyncTransport, Tokio1Executor};
use mail_parser::{AddressList, MessageParser};
use tokio::net::TcpStream;
use tokio_rustls::{client::TlsStream, rustls::{self, pki_types::ServerName}, TlsConnector};

use super::{email_store::{EmailAccount, EmailStore}, mail::{MailError, MailSummary, MailTransport, RawMail, SearchQuery}};

const TIMEOUT: Duration = Duration::from_secs(20);
type ImapSession = Session<TlsStream<TcpStream>>;

pub struct NetworkMailTransport {
    account: EmailAccount,
    password: String,
}

impl NetworkMailTransport {
    pub fn from_store(store: &EmailStore<'_>, account: EmailAccount) -> Result<Self, MailError> {
        let password = store.credentials(&account.id).map_err(|_| MailError::Other("No se pudieron leer las credenciales".into()))?;
        Ok(Self { account, password })
    }

    fn smtp(&self) -> Result<AsyncSmtpTransport<Tokio1Executor>, MailError> {
        let builder = match self.account.smtp_tls.as_str() {
            "tls" => AsyncSmtpTransport::<Tokio1Executor>::relay(&self.account.smtp_host),
            "starttls" => AsyncSmtpTransport::<Tokio1Executor>::starttls_relay(&self.account.smtp_host),
            _ => return Err(MailError::Tls),
        }.map_err(|_| MailError::Tls)?;
        let port = u16::try_from(self.account.smtp_port).map_err(|_| MailError::Unreachable)?;
        Ok(builder.port(port).credentials(Credentials::new(self.account.username.clone(), self.password.clone())).build())
    }

    async fn imap(&self) -> Result<ImapSession, MailError> {
        if !matches!(self.account.imap_tls.as_str(), "tls" | "starttls") { return Err(MailError::Tls); }
        let port = u16::try_from(self.account.imap_port).map_err(|_| MailError::Unreachable)?;
        let tcp = TcpStream::connect((self.account.imap_host.as_str(), port)).await.map_err(|_| MailError::Unreachable)?;
        let provider = rustls::crypto::ring::default_provider();
        let roots = rustls::RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let config = rustls::ClientConfig::builder_with_provider(Arc::new(provider))
            .with_safe_default_protocol_versions().map_err(|_| MailError::Tls)?
            .with_root_certificates(roots).with_no_client_auth();
        let connector = TlsConnector::from(Arc::new(config));
        let server = ServerName::try_from(self.account.imap_host.clone()).map_err(|_| MailError::Tls)?;
        let client = match self.account.imap_tls.as_str() {
            "tls" => {
                let tls = connector.connect(server, tcp).await.map_err(|_| MailError::Tls)?;
                let mut client = Client::new(tls);
                client.read_response().await.map_err(|_| MailError::Unreachable)?.ok_or(MailError::Unreachable)?;
                client
            }
            "starttls" => {
                let mut plain = Client::new(tcp);
                plain.read_response().await.map_err(|_| MailError::Unreachable)?.ok_or(MailError::Unreachable)?;
                plain.run_command_and_check_ok("STARTTLS", None).await.map_err(|_| MailError::Tls)?;
                let tls = connector.connect(server, plain.into_inner()).await.map_err(|_| MailError::Tls)?;
                Client::new(tls)
            }
            _ => return Err(MailError::Tls),
        };
        client.login(&self.account.username, &self.password).await.map_err(|(error, _)| match error {
            async_imap::error::Error::No(_) | async_imap::error::Error::Bad(_) => MailError::Auth,
            other => imap_error(other),
        })
    }

    pub async fn test_connection(&self) -> Result<(), MailError> {
        tokio::time::timeout(TIMEOUT, async {
            let mut session = self.imap().await?;
            session.logout().await.map_err(|_| MailError::Unreachable)?;
            if !self.smtp()?.test_connection().await.map_err(smtp_error)? { return Err(MailError::Unreachable); }
            Ok(())
        }).await.map_err(|_| MailError::Timeout)?
    }
}

fn smtp_error(error: lettre::transport::smtp::Error) -> MailError {
    if error.is_timeout() { MailError::Timeout } else if error.is_tls() { MailError::Tls } else if error.is_permanent() { MailError::Auth } else { MailError::Unreachable }
}

fn imap_error(error: async_imap::error::Error) -> MailError {
    match error {
        async_imap::error::Error::Io(e) if e.kind() == std::io::ErrorKind::TimedOut => MailError::Timeout,
        async_imap::error::Error::Io(_) | async_imap::error::Error::ConnectionLost => MailError::Unreachable,
        _ => MailError::Other("Error del servidor de correo".into()),
    }
}

fn search_criteria(q: &SearchQuery) -> Result<String, MailError> {
    fn quoted(value: &str) -> Result<String, MailError> {
        if value.chars().any(|c| c.is_control()) { return Err(MailError::Other("Búsqueda inválida".into())); }
        Ok(format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\"")))
    }
    let unicode = q.from.as_deref().is_some_and(|s| !s.is_ascii()) || q.subject.as_deref().is_some_and(|s| !s.is_ascii());
    let mut parts = vec![if unicode { "CHARSET UTF-8 ALL" } else { "ALL" }.to_string()];
    if let Some(from) = &q.from { parts.push(format!("FROM {}", quoted(from)?)); }
    if let Some(subject) = &q.subject { parts.push(format!("SUBJECT {}", quoted(subject)?)); }
    if let Some(since) = q.since { parts.push(format!("SINCE {}", since.format("%d-%b-%Y"))); }
    if q.unseen { parts.push("UNSEEN".into()); }
    Ok(parts.join(" "))
}

fn addresses(list: Option<AddressList<'_>>) -> Vec<String> {
    list.into_iter().flat_map(|list| list.mailboxes()).filter_map(|m| m.address().map(str::to_owned)).collect()
}

fn parse_message(uid: u32, unseen: bool, bytes: &[u8]) -> Result<RawMail, MailError> {
    let parsed = MessageParser::default().parse(bytes).ok_or_else(|| MailError::Other("Mensaje inválido".into()))?;
    let text = parsed.text_body().find(|p| matches!(p.kind(), mail_parser::PartKind::Text)).and_then(|p| p.text()).map(|s| s.into_owned());
    let html = parsed.html_body().find(|p| matches!(p.kind(), mail_parser::PartKind::Html)).and_then(|p| p.text()).map(|s| s.into_owned());
    let snippet = text.as_deref().map(str::to_owned).or_else(|| html.as_deref().map(super::mail::html_to_text)).unwrap_or_default().chars().take(200).collect();
    let summary = MailSummary {
        uid, from: addresses(parsed.from()).into_iter().next().unwrap_or_default(),
        to: addresses(parsed.to()), subject: parsed.subject().unwrap_or_default().to_owned(),
        date: parsed.date().map(|d| d.to_rfc822()), unseen, snippet,
    };
    Ok(RawMail {
        summary, cc: addresses(parsed.cc()),
        message_id: parsed.message_id().map(|id| format!("<{id}>")),
        references: parsed.references().map(|ids| ids.iter().map(|id| format!("<{id}>")).collect::<Vec<_>>().join(" ")),
        text, html,
    })
}

async fn fetch_messages(session: &mut ImapSession, uids: &str) -> Result<Vec<RawMail>, MailError> {
    let fetched: Vec<_> = session.uid_fetch(uids, "(UID FLAGS ENVELOPE BODY.PEEK[])").await.map_err(imap_error)?.try_collect().await.map_err(imap_error)?;
    fetched.iter().map(|item| {
        let uid = item.uid.ok_or_else(|| MailError::Other("UID ausente".into()))?;
        let body = item.body().ok_or_else(|| MailError::Other("Mensaje vacío".into()))?;
        parse_message(uid, !item.flags().any(|f| f == async_imap::types::Flag::Seen), body)
    }).collect()
}

impl MailTransport for NetworkMailTransport {
    async fn list_folders(&self) -> Result<Vec<String>, MailError> {
        tokio::time::timeout(TIMEOUT, async {
            let mut session = self.imap().await?;
            let names: Vec<_> = session.list(None, Some("*")).await.map_err(imap_error)?.try_collect().await.map_err(imap_error)?;
            let result = names.iter().map(|name| name.name().to_owned()).collect();
            session.logout().await.map_err(imap_error)?;
            Ok(result)
        }).await.map_err(|_| MailError::Timeout)?
    }

    async fn search(&self, folder: &str, q: &SearchQuery, limit: usize) -> Result<Vec<MailSummary>, MailError> {
        let criteria = search_criteria(q)?;
        if limit == 0 { return Ok(vec![]); }
        tokio::time::timeout(TIMEOUT, async {
            let mut session = self.imap().await?;
            session.select(folder).await.map_err(imap_error)?;
            let mut uids: Vec<_> = session.uid_search(criteria).await.map_err(imap_error)?.into_iter().collect();
            uids.sort_unstable_by(|a, b| b.cmp(a));
            uids.truncate(limit);
            let mut result = if uids.is_empty() { vec![] } else {
                let set = uids.iter().map(u32::to_string).collect::<Vec<_>>().join(",");
                fetch_messages(&mut session, &set).await?.into_iter().map(|raw| raw.summary).collect::<Vec<_>>()
            };
            result.sort_unstable_by(|a, b| b.uid.cmp(&a.uid));
            session.logout().await.map_err(imap_error)?;
            Ok(result)
        }).await.map_err(|_| MailError::Timeout)?
    }

    async fn fetch(&self, folder: &str, uid: u32) -> Result<RawMail, MailError> {
        tokio::time::timeout(TIMEOUT, async {
            let mut session = self.imap().await?;
            session.select(folder).await.map_err(imap_error)?;
            let raw = fetch_messages(&mut session, &uid.to_string()).await?.into_iter().find(|raw| raw.summary.uid == uid).ok_or(MailError::NotFound)?;
            session.logout().await.map_err(imap_error)?;
            Ok(raw)
        }).await.map_err(|_| MailError::Timeout)?
    }

    async fn send(&self, raw: Vec<u8>) -> Result<(), MailError> {
        let parsed = MessageParser::default().parse(&raw).ok_or_else(|| MailError::Other("Mensaje inválido".into()))?;
        let from = addresses(parsed.from()).into_iter().next().ok_or_else(|| MailError::Other("Remitente inválido".into()))?;
        let recipients = [parsed.to(), parsed.cc(), parsed.bcc()].into_iter().flat_map(addresses).map(|s| s.parse().map_err(|_| MailError::Other("Dirección de correo inválida".into()))).collect::<Result<Vec<_>, _>>()?;
        let envelope = Envelope::new(Some(from.parse().map_err(|_| MailError::Other("Remitente inválido".into()))?), recipients).map_err(|_| MailError::Other("Destinatario inválido".into()))?;
        tokio::time::timeout(TIMEOUT, self.smtp()?.send_raw(&envelope, &raw)).await.map_err(|_| MailError::Timeout)?.map_err(smtp_error)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_escapes_values_and_rejects_command_injection() {
        let q = SearchQuery { from: Some("a\"b\\c".into()), subject: Some("español".into()), since: Some(chrono::NaiveDate::from_ymd_opt(2024, 1, 2).unwrap()), unseen: true };
        assert_eq!(search_criteria(&q).unwrap(), "CHARSET UTF-8 ALL FROM \"a\\\"b\\\\c\" SUBJECT \"español\" SINCE 02-Jan-2024 UNSEEN");
        let bad = SearchQuery { subject: Some("x\r\nLOGOUT".into()), ..Default::default() };
        assert!(search_criteria(&bad).is_err());
    }

    #[test]
    fn mime_decoding_and_reply_headers() {
        let raw = b"From: Sender <sender@example.com>\r\nTo: me@example.com, other@example.com\r\nCc: copy@example.com\r\nSubject: =?UTF-8?B?SG9sYQ==?=\r\nMessage-ID: <one@example.com>\r\nReferences: <old@example.com> <older@example.com>\r\nMIME-Version: 1.0\r\nContent-Type: text/html; charset=utf-8\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\n<p>Hola=20&amp;=20mundo</p>";
        let mail = parse_message(7, true, raw).unwrap();
        assert_eq!(mail.summary.from, "sender@example.com");
        assert_eq!(mail.summary.to, ["me@example.com", "other@example.com"]);
        assert_eq!(mail.cc, ["copy@example.com"]);
        assert_eq!(mail.summary.subject, "Hola");
        assert_eq!(mail.summary.snippet, "Hola & mundo");
        assert_eq!(mail.message_id.as_deref(), Some("<one@example.com>"));
        assert_eq!(mail.references.as_deref(), Some("<old@example.com> <older@example.com>"));
        assert!(mail.text.is_none());
        assert_eq!(mail.html.as_deref(), Some("<p>Hola &amp; mundo</p>"));
    }

    #[tokio::test]
    async fn rejects_plaintext_modes_before_connecting() {
        let account = EmailAccount { id: "x".into(), name: "x".into(), address: "a@example.com".into(), imap_host: "invalid".into(), imap_port: 143, imap_tls: "plain".into(), smtp_host: "invalid".into(), smtp_port: 25, smtp_tls: "plain".into(), username: "u".into(), can_read: true, can_send: true, can_reply: true, created_at: 0, updated_at: 0 };
        let transport = NetworkMailTransport { account, password: String::new() };
        assert!(matches!(transport.smtp(), Err(MailError::Tls)));
        assert!(matches!(transport.imap().await, Err(MailError::Tls)));
    }

    #[tokio::test]
    #[ignore = "requires a configured live mail account"]
    async fn live_connection() {
        let env = |name| std::env::var(name).expect("missing live mail test configuration");
        let account = EmailAccount {
            id: "live".into(), name: "live".into(), address: env("NOVA_MAIL_TEST_ADDRESS"),
            imap_host: env("NOVA_MAIL_TEST_IMAP_HOST"), imap_port: env("NOVA_MAIL_TEST_IMAP_PORT").parse().unwrap(), imap_tls: env("NOVA_MAIL_TEST_IMAP_TLS"),
            smtp_host: env("NOVA_MAIL_TEST_SMTP_HOST"), smtp_port: env("NOVA_MAIL_TEST_SMTP_PORT").parse().unwrap(), smtp_tls: env("NOVA_MAIL_TEST_SMTP_TLS"),
            username: env("NOVA_MAIL_TEST_USER"), can_read: true, can_send: true, can_reply: true, created_at: 0, updated_at: 0,
        };
        let transport = NetworkMailTransport { account, password: env("NOVA_MAIL_TEST_PASSWORD") };
        assert!(transport.test_connection().await.is_ok());
    }
}
