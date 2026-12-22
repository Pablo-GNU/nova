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
        let password = store.credentials(&account.id).map_err(MailError::Other)?;
        Ok(Self { account, password })
    }

    fn smtp(&self) -> Result<AsyncSmtpTransport<Tokio1Executor>, MailError> {
        let builder = match self.account.smtp_tls.as_str() {
            "tls" => AsyncSmtpTransport::<Tokio1Executor>::relay(&self.account.smtp_host),
            "starttls" => AsyncSmtpTransport::<Tokio1Executor>::starttls_relay(&self.account.smtp_host),
            _ => return Err(MailError::Tls),
        }.map_err(|_| MailError::Tls)?;
        let port = u16::try_from(self.account.smtp_port).map_err(|_| MailError::Unreachable)?;
        Ok(builder.port(port).timeout(None).credentials(Credentials::new(self.account.username.clone(), self.password.clone())).build())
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

fn smtp_code_error(code: Option<u16>, text: String, during_send: bool, io_failure: bool, tls: bool) -> MailError {
    match code {
        Some(535 | 534 | 530) => MailError::Auth,
        Some(550 | 551 | 553 | 554) => MailError::Rejected(text),
        Some(552) => MailError::TooLarge,
        _ if during_send && io_failure => MailError::Unknown,
        _ if tls => MailError::Tls,
        _ => MailError::Unreachable,
    }
}

fn smtp_error(error: lettre::transport::smtp::Error) -> MailError {
    use std::error::Error;
    if error.is_timeout() { return MailError::Timeout; }
    let mut source = error.source();
    let mut io_failure = error.is_timeout();
    while let Some(err) = source {
        if err.downcast_ref::<std::io::Error>().is_some() { io_failure = true; }
        source = err.source();
    }
    let text = error.source().map(ToString::to_string).unwrap_or_default();
    smtp_code_error(error.status().map(u16::from), text, false, io_failure, error.is_tls())
}

fn smtp_send_error(error: lettre::transport::smtp::Error) -> MailError {
    use std::error::Error;
    let mut source = error.source();
    let mut io_failure = error.is_timeout();
    while let Some(err) = source {
        if err.downcast_ref::<std::io::Error>().is_some() { io_failure = true; }
        source = err.source();
    }
    let text = error.source().map(ToString::to_string).unwrap_or_default();
    smtp_code_error(error.status().map(u16::from), text, true, io_failure || (!error.is_tls() && error.status().is_none()), error.is_tls())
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
    let mut parts = vec!["ALL".to_string()];
    // Non-ASCII criteria are filtered client-side within the newest 50 hits,
    // since quoted IMAP strings cannot safely carry arbitrary UTF-8.
    if let Some(from) = &q.from { let value = quoted(from)?; if from.is_ascii() { parts.push(format!("FROM {value}")); } }
    if let Some(subject) = &q.subject { let value = quoted(subject)?; if subject.is_ascii() { parts.push(format!("SUBJECT {value}")); } }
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

const SEARCH_FETCH: &str = "(UID FLAGS ENVELOPE BODY.PEEK[TEXT]<0.2048>)";

fn matches_client_filter(summary: &MailSummary, names: &[String], q: &SearchQuery) -> bool {
    let from = q.from.as_deref().is_none_or(|term| term.is_ascii() || {
        let term = term.to_lowercase();
        summary.from.to_lowercase().contains(&term) || names.iter().any(|name| name.to_lowercase().contains(&term))
    });
    from && q.subject.as_deref().is_none_or(|term| term.is_ascii() || summary.subject.to_lowercase().contains(&term.to_lowercase()))
}

fn logout_in_background(mut session: ImapSession) {
    tokio::spawn(async move {
        match tokio::time::timeout(Duration::from_secs(2), session.logout()).await {
            Ok(Ok(())) => {},
            Ok(Err(error)) => eprintln!("Error cerrando sesión IMAP: {error}"),
            Err(_) => eprintln!("Tiempo agotado cerrando sesión IMAP"),
        }
    });
}

async fn search_messages(session: &mut ImapSession, uids: &str, q: &SearchQuery) -> Result<Vec<MailSummary>, MailError> {
    let fetched: Vec<_> = session.uid_fetch(uids, SEARCH_FETCH).await.map_err(imap_error)?.try_collect().await.map_err(imap_error)?;
    Ok(fetched.iter().filter_map(|item| {
        let uid = item.uid?;
        let env = item.envelope()?;
        let address = |addresses: &Option<Vec<async_imap::imap_proto::Address<'_>>>| -> Vec<String> {
            addresses.as_ref().into_iter().flatten().filter_map(|a| {
                let (mailbox, host) = (a.mailbox.as_deref()?, a.host.as_deref()?);
                Some(format!("{}@{}", String::from_utf8_lossy(mailbox), String::from_utf8_lossy(host)))
            }).collect()
        };
        let subject_header = format!("Subject: {}\r\n\r\n", String::from_utf8_lossy(env.subject.as_deref().unwrap_or_default()));
        let parsed = MessageParser::default().parse(subject_header.as_bytes())?;
        let names: Vec<String> = env.from.as_ref().into_iter().flatten().filter_map(|a| {
            let name = String::from_utf8_lossy(a.name.as_deref()?);
            let header = format!("Subject: {name}\r\n\r\n");
            Some(MessageParser::default().parse(header.as_bytes())?.subject()?.to_owned())
        }).collect();
        let summary = MailSummary {
            uid, from: address(&env.from).into_iter().next().unwrap_or_default(), to: address(&env.to),
            subject: parsed.subject().unwrap_or_default().to_owned(),
            date: env.date.as_deref().map(|d| String::from_utf8_lossy(d).into_owned()),
            unseen: !item.flags().any(|f| f == async_imap::types::Flag::Seen),
            snippet: String::from_utf8_lossy(item.text().unwrap_or_default()).chars().take(200).collect(),
        };
        matches_client_filter(&summary, &names, q).then_some(summary)
    }).collect())
}

async fn fetch_messages(session: &mut ImapSession, uids: &str) -> Result<Vec<RawMail>, MailError> {
    let fetched: Vec<_> = session.uid_fetch(uids, "(UID FLAGS ENVELOPE BODY.PEEK[])").await.map_err(imap_error)?.try_collect().await.map_err(imap_error)?;
    Ok(fetched.iter().filter_map(|item| {
        let uid = item.uid?;
        let body = item.body()?;
        parse_message(uid, !item.flags().any(|f| f == async_imap::types::Flag::Seen), body).ok()
    }).collect())
}

fn trash_folder<'a>(folders: &[(&'a str, bool)]) -> Option<&'a str> {
    if let Some((name, _)) = folders.iter().find(|(_, special)| *special) { return Some(*name); }
    for fallback in ["[Gmail]/Papelera", "[Gmail]/Trash", "Trash", "Papelera"] {
        if let Some((name, _)) = folders.iter().find(|(name, _)| name.eq_ignore_ascii_case(fallback)) { return Some(*name); }
    }
    None
}

impl MailTransport for NetworkMailTransport {
    async fn list_folders(&self) -> Result<Vec<String>, MailError> {
        tokio::time::timeout(TIMEOUT, async {
            let mut session = self.imap().await?;
            let names: Vec<_> = session.list(None, Some("*")).await.map_err(imap_error)?.try_collect().await.map_err(imap_error)?;
            let result = names.iter().map(|name| name.name().to_owned()).collect();
            logout_in_background(session);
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
            uids.truncate(limit.min(50));
            let mut result = if uids.is_empty() { vec![] } else {
                let set = uids.iter().map(u32::to_string).collect::<Vec<_>>().join(",");
                search_messages(&mut session, &set, q).await?
            };
            result.sort_unstable_by(|a, b| b.uid.cmp(&a.uid));
            logout_in_background(session);
            Ok(result)
        }).await.map_err(|_| MailError::Timeout)?
    }

    async fn fetch(&self, folder: &str, uid: u32) -> Result<RawMail, MailError> {
        tokio::time::timeout(TIMEOUT, async {
            let mut session = self.imap().await?;
            session.select(folder).await.map_err(imap_error)?;
            let raw = fetch_messages(&mut session, &uid.to_string()).await?.into_iter().find(|raw| raw.summary.uid == uid).ok_or(MailError::NotFound)?;
            logout_in_background(session);
            Ok(raw)
        }).await.map_err(|_| MailError::Timeout)?
    }

    async fn trash(&self, folder: &str, uid: u32) -> Result<(), MailError> {
        tokio::time::timeout(TIMEOUT, async {
            let mut session = self.imap().await?;
            let names: Vec<_> = session.list(Some(""), Some("\"*\"")).await.map_err(imap_error)?.try_collect().await.map_err(imap_error)?;
            let folders: Vec<_> = names.iter().map(|name| (name.name(), name.attributes().contains(&async_imap::types::NameAttribute::Trash))).collect();
            let trash = trash_folder(&folders).ok_or(MailError::NotFound)?;
            let capabilities = session.capabilities().await.map_err(imap_error)?;
            session.select(folder).await.map_err(imap_error)?;
            let uid = uid.to_string();
            if capabilities.has_str("MOVE") {
                session.uid_mv(&uid, trash).await.map_err(imap_error)?;
            } else {
                session.uid_copy(&uid, trash).await.map_err(imap_error)?;
                let _: Vec<_> = session.uid_store(&uid, "+FLAGS (\\Deleted)").await.map_err(imap_error)?.try_collect().await.map_err(imap_error)?;
                let _: Vec<_> = session.uid_expunge(&uid).await.map_err(imap_error)?.try_collect().await.map_err(imap_error)?;
            }
            logout_in_background(session);
            Ok(())
        }).await.map_err(|_| MailError::Timeout)?
    }

    async fn send(&self, raw: Vec<u8>) -> Result<(), MailError> {
        let parsed = MessageParser::default().parse(&raw).ok_or_else(|| MailError::Other("Mensaje inválido".into()))?;
        let from = addresses(parsed.from()).into_iter().next().ok_or_else(|| MailError::Other("Remitente inválido".into()))?;
        let recipients = [parsed.to(), parsed.cc(), parsed.bcc()].into_iter().flat_map(addresses).map(|s| s.parse().map_err(|_| MailError::Other("Dirección de correo inválida".into()))).collect::<Result<Vec<_>, _>>()?;
        let envelope = Envelope::new(Some(from.parse().map_err(|_| MailError::Other("Remitente inválido".into()))?), recipients).map_err(|_| MailError::Other("Destinatario inválido".into()))?;
        tokio::time::timeout(TIMEOUT, self.smtp()?.send_raw(&envelope, &raw)).await.map_err(|_| MailError::Unknown)?.map_err(smtp_send_error)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_special_use_trash_before_fallbacks() {
        assert_eq!(trash_folder(&[("Trash", false), ("[Gmail]/Papelera", true)]), Some("[Gmail]/Papelera"));
        assert_eq!(trash_folder(&[("Localized", true), ("Trash", false)]), Some("Localized"));
        for name in ["[Gmail]/Papelera", "[Gmail]/Trash", "Trash", "Papelera"] {
            assert_eq!(trash_folder(&[(name, false)]), Some(name));
        }
        assert_eq!(trash_folder(&[("Papelera", false), ("[Gmail]/Trash", false)]), Some("[Gmail]/Trash"));
        assert_eq!(trash_folder(&[("INBOX", false)]), None);
    }

    #[test]
    fn search_escapes_values_and_rejects_command_injection() {
        let q = SearchQuery { from: Some("a\"b\\c".into()), subject: Some("español".into()), since: Some(chrono::NaiveDate::from_ymd_opt(2024, 1, 2).unwrap()), unseen: true };
        assert_eq!(search_criteria(&q).unwrap(), "ALL FROM \"a\\\"b\\\\c\" SINCE 02-Jan-2024 UNSEEN");
        let bad = SearchQuery { subject: Some("x\r\nLOGOUT".into()), ..Default::default() };
        assert!(search_criteria(&bad).is_err());
    }

    #[test]
    fn unicode_filter_and_bounded_fetch_command() {
        assert_eq!(SEARCH_FETCH, "(UID FLAGS ENVELOPE BODY.PEEK[TEXT]<0.2048>)");
        let q = SearchQuery { from: Some("JOSÉ".into()), subject: Some("MAÑANA".into()), ..Default::default() };
        assert_eq!(search_criteria(&q).unwrap(), "ALL");
        let mut summary = MailSummary { uid: 1, from: "josé@example.com".into(), to: vec![], subject: "Hasta mañana".into(), date: None, unseen: false, snippet: String::new() };
        assert!(matches_client_filter(&summary, &[], &q));
        summary.from = "sender@example.com".into();
        assert!(matches_client_filter(&summary, &["José Pérez".into()], &q));
        assert!(!matches_client_filter(&summary, &["Otra".into()], &q));
        summary.subject = "otro".into();
        assert!(!matches_client_filter(&summary, &["José".into()], &q));
    }

    #[test]
    fn smtp_error_codes_and_unknown_delivery() {
        for code in [530, 534, 535] { assert_eq!(smtp_code_error(Some(code), "bad".into(), true, false, false), MailError::Auth); }
        for code in [550, 551, 553, 554] {
            let error = smtp_code_error(Some(code), "destinatario rechazado".into(), true, false, false);
            assert_eq!(error.user_message(), "El servidor rechazó el correo: destinatario rechazado");
        }
        assert_eq!(smtp_code_error(Some(552), String::new(), true, false, false).user_message(), "El mensaje es demasiado grande");
        assert_eq!(smtp_code_error(None, String::new(), true, true, false).user_message(), "No se sabe si el correo llegó a enviarse; revisa la carpeta Enviados antes de reintentar");
        assert_eq!(smtp_code_error(None, String::new(), false, true, false), MailError::Unreachable);
        assert_eq!(smtp_code_error(None, String::new(), true, false, true), MailError::Tls);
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

    #[cfg(unix)]
    #[test]
    fn from_store_preserves_credential_errors() {
        use super::super::email_store::EmailInput;
        let dir = tempfile::tempdir().unwrap();
        let db = crate::storage::Store::open_in_memory().unwrap();
        let store = EmailStore::new(&db, dir.path());
        let account = EmailAccount { id: "x".into(), name: "x".into(), address: "a@example.com".into(), imap_host: "host".into(), imap_port: 993, imap_tls: "tls".into(), smtp_host: "host".into(), smtp_port: 465, smtp_tls: "tls".into(), username: "u".into(), can_read: true, can_send: true, can_reply: true, can_delete: false, created_at: 0, updated_at: 0 };
        store.create(&EmailInput { account: account.clone(), password: Some("password".into()) }).unwrap();
        std::fs::rename(dir.path().join("secrets.key"), dir.path().join("saved.key")).unwrap();
        let error = NetworkMailTransport::from_store(&store, account).err().unwrap();
        assert_eq!(error.user_message(), "Falta la clave de cifrado; las contraseñas guardadas no se pueden leer");
    }

    #[tokio::test]
    async fn rejects_plaintext_modes_before_connecting() {
        let account = EmailAccount { id: "x".into(), name: "x".into(), address: "a@example.com".into(), imap_host: "invalid".into(), imap_port: 143, imap_tls: "plain".into(), smtp_host: "invalid".into(), smtp_port: 25, smtp_tls: "plain".into(), username: "u".into(), can_read: true, can_send: true, can_reply: true, can_delete: false, created_at: 0, updated_at: 0 };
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
            username: env("NOVA_MAIL_TEST_USER"), can_read: true, can_send: true, can_reply: true, can_delete: false, created_at: 0, updated_at: 0,
        };
        let transport = NetworkMailTransport { account, password: env("NOVA_MAIL_TEST_PASSWORD") };
        assert!(transport.test_connection().await.is_ok());
    }
}
