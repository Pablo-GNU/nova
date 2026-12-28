use super::{vapid::origin, Request};
use http_body_util::Full;
use hyper::body::Bytes;
use hyper_util::rt::TokioIo;
use std::{sync::Arc, time::Duration};
use tokio::net::TcpStream;
use tokio_rustls::{rustls, TlsConnector};

pub struct Connector {
    pub(super) config: Arc<rustls::ClientConfig>,
    #[cfg(test)] pub(super) address: Option<std::net::SocketAddr>,
    #[cfg(test)] pub(super) timeout: Duration,
    #[cfg(test)] pub(super) error: Option<SendError>,
}

impl Connector {
    pub fn new() -> Result<Self, SendError> {
        let provider = rustls::crypto::ring::default_provider();
        let roots = rustls::RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let config = rustls::ClientConfig::builder_with_provider(Arc::new(provider))
            .with_safe_default_protocol_versions().map_err(|_| SendError::Connect)?
            .with_root_certificates(roots).with_no_client_auth();
        Ok(Self { config: Arc::new(config), #[cfg(test)] address: None,
            #[cfg(test)] timeout: Duration::from_secs(10), #[cfg(test)] error: None })
    }
}

impl std::fmt::Debug for Connector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Connector { .. }")
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SendError { InvalidRequest, Connect, Http, Timeout }

struct Driver(tokio::task::JoinHandle<()>);
impl Drop for Driver { fn drop(&mut self) { self.0.abort(); } }

#[derive(Debug, PartialEq, Eq)]
pub struct Sent { pub status: u16, pub retry_after: Option<String> }

pub async fn send(request: Request, connector: &Connector) -> Result<Sent, SendError> {
    #[cfg(test)]
    if let Some(error) = &connector.error { return Err(error.clone()); }
    #[cfg(test)]
    let timeout = connector.timeout;
    #[cfg(not(test))]
    let timeout = Duration::from_secs(10);
    tokio::time::timeout(timeout, send_inner(request, connector)).await
        .map_err(|_| SendError::Timeout)?
}

pub(crate) enum Prepared {
    Send { request: Request, sealed: Vec<u8> },
    Outcome(super::Outcome),
}

pub(crate) fn prepare(store: &super::PushStore<'_>, vapid: &super::Vapid, subject: &str,
    node_id: &str, plain: &[u8], ttl: u32, urgency: super::Urgency, now: i64) -> Prepared {
    let rows = match store.list() {
        Ok(rows) => rows,
        Err(_) => { store.local_error(); return Prepared::Outcome(super::Outcome::Local); }
    };
    let Some(row) = rows.into_iter().find(|row| row.node_id == node_id) else {
        store.local_success();
        return Prepared::Outcome(super::Outcome::Gone);
    };
    if row.vapid.as_deref() != Some(vapid.public_key.as_str()) {
        let outcome = if store.delete(node_id, &row.sealed).is_err() {
            store.local_error(); super::Outcome::Local
        } else { store.local_success(); super::Outcome::Gone };
        return Prepared::Outcome(outcome);
    }
    match super::request(&row.subscription, plain, vapid, subject, ttl, urgency, now) {
        Ok(request) => Prepared::Send { request, sealed: row.sealed },
        Err(_) => { store.local_success(); Prepared::Outcome(super::Outcome::Rejected) }
    }
}

pub(crate) fn finish(store: &super::PushStore<'_>, node_id: &str, sealed: &[u8],
    sent: Result<Sent, SendError>) -> super::Outcome {
    let outcome = match sent {
        Ok(sent) => super::classify(sent.status, sent.retry_after.as_deref()),
        Err(SendError::InvalidRequest) => super::Outcome::Rejected,
        Err(_) => super::Outcome::Retry(None),
    };
    if outcome == super::Outcome::Gone && store.delete(node_id, sealed).is_err() {
        store.local_error();
        return super::Outcome::Local;
    }
    store.local_success();
    outcome
}

pub async fn deliver(store: &super::PushStore<'_>, vapid: &super::Vapid, subject: &str,
    node_id: &str, plain: &[u8], ttl: u32, urgency: super::Urgency, now: i64,
    connector: &Connector) -> super::Outcome {
    match prepare(store, vapid, subject, node_id, plain, ttl, urgency, now) {
        Prepared::Outcome(outcome) => outcome,
        Prepared::Send { request, sealed } => {
            finish(store, node_id, &sealed, send(request, connector).await)
        }
    }
}

async fn send_inner(request: Request, connector: &Connector) -> Result<Sent, SendError> {
    let base = origin(&request.url).map_err(|_| SendError::InvalidRequest)?;
    let host = base.strip_prefix("https://").ok_or(SendError::InvalidRequest)?;
    let path = &request.url[base.len()..];
    let path = if path.is_empty() { "/".to_owned() } else if path.starts_with('?') {
        format!("/{path}")
    } else { path.to_owned() };
    let mut builder = hyper::Request::builder().method(hyper::Method::POST).uri(path)
        .header(hyper::header::HOST, host);
    for (name, value) in request.headers {
        if ["host", "content-length", "transfer-encoding", "connection"]
            .iter().any(|reserved| name.eq_ignore_ascii_case(reserved)) {
            return Err(SendError::InvalidRequest);
        }
        builder = builder.header(name, value);
    }
    let request = builder.body(Full::new(Bytes::from(request.body)))
        .map_err(|_| SendError::InvalidRequest)?;
    #[cfg(test)]
    let stream = if let Some(address) = connector.address {
        TcpStream::connect(address).await
    } else { TcpStream::connect((host, 443)).await }.map_err(|_| SendError::Connect)?;
    #[cfg(not(test))]
    let stream = TcpStream::connect((host, 443)).await.map_err(|_| SendError::Connect)?;
    let name = rustls::pki_types::ServerName::try_from(host.to_owned())
        .map_err(|_| SendError::InvalidRequest)?;
    let stream = TlsConnector::from(connector.config.clone()).connect(name, stream).await
        .map_err(|_| SendError::Connect)?;
    let (mut client, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await.map_err(|_| SendError::Http)?;
    let _driver = Driver(tokio::spawn(async move { let _ = connection.await; }));
    let response = client.send_request(request).await.map_err(|_| SendError::Http)?;
    let retry_after = response.headers().get(hyper::header::RETRY_AFTER).and_then(|header| {
        let bytes = header.as_bytes();
        if bytes.is_empty() || bytes.len() > 32 || !bytes.iter().all(u8::is_ascii_digit) {
            return None;
        }
        std::str::from_utf8(bytes).ok().map(str::to_owned)
    });
    Ok(Sent { status: response.status().as_u16(), retry_after })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::webpush::{self, Receiver, Subscription, Urgency, Vapid};
    use aws_lc_rs::{aead, agreement};
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine};
    use http_body_util::{BodyExt, Full, StreamBody};
    use hyper::{body::Bytes, service::service_fn};
    use hyper_util::rt::TokioIo;
    use serde_json::json;
    use tokio::{net::TcpListener, sync::oneshot};
    use tokio_rustls::{rustls, TlsAcceptor};

    async fn server(status: u16, size: usize, gate: Option<oneshot::Receiver<()>>,
        retry_after: Option<&'static str>) -> (Connector, oneshot::Receiver<Vec<u8>>) {
        let rcgen::CertifiedKey { cert, signing_key } =
            rcgen::generate_simple_self_signed(vec!["web.push.apple.com".into()]).unwrap();
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut roots = rustls::RootCertStore::empty();
        roots.add(cert.der().clone()).unwrap();
        let config = rustls::ClientConfig::builder_with_provider(provider.clone())
            .with_safe_default_protocol_versions().unwrap().with_root_certificates(roots)
            .with_no_client_auth();
        let tls = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions().unwrap().with_no_client_auth()
            .with_single_cert(vec![cert.der().clone()], signing_key.into()).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (tx, rx) = oneshot::channel();
        tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let socket = TlsAcceptor::from(Arc::new(tls)).accept(socket).await.unwrap();
            let tx = std::sync::Mutex::new(Some(tx));
            let gate = std::sync::Mutex::new(gate);
            let service = service_fn(move |request: hyper::Request<hyper::body::Incoming>| {
                let tx = tx.lock().unwrap().take().unwrap();
                let gate = gate.lock().unwrap().take();
                async move {
                    assert_eq!(request.method(), hyper::Method::POST);
                    assert_eq!(request.uri().to_string(), "/abc?x=1");
                    assert_eq!(request.headers()["host"], "web.push.apple.com");
                    assert_eq!(request.headers()["content-encoding"], "aes128gcm");
                    assert_eq!(request.headers()["content-type"], "application/octet-stream");
                    assert_eq!(request.headers()["ttl"], "42");
                    assert_eq!(request.headers()["urgency"], "high");
                    assert!(request.headers()["authorization"].to_str().unwrap().starts_with("vapid t="));
                    let body = request.into_body().collect().await.unwrap().to_bytes().to_vec();
                    tx.send(body).unwrap();
                    if let Some(gate) = gate { let _ = gate.await; }
                    let response_body = if size == usize::MAX {
                        let stream = futures_util::stream::unfold((), |()| async {
                            tokio::time::sleep(Duration::from_millis(10)).await;
                            Some((Ok::<_, std::convert::Infallible>(hyper::body::Frame::data(
                                Bytes::from_static(b"x"))), ()))
                        });
                        StreamBody::new(stream).boxed_unsync()
                    } else {
                        Full::new(Bytes::from(vec![0; size])).boxed_unsync()
                    };
                    let mut response = hyper::Response::builder().status(status)
                        .header("location", "https://evil.example/");
                    if let Some(value) = retry_after {
                        response = response.header("retry-after", value);
                    }
                    Ok::<_, std::convert::Infallible>(response.body(response_body).unwrap())
                }
            });
            let _ = hyper::server::conn::http1::Builder::new()
                .serve_connection(TokioIo::new(socket), service).await;
        });
        (Connector { config: Arc::new(config), address: Some(address),
            timeout: Duration::from_secs(10), error: None }, rx)
    }

    #[tokio::test]
    async fn times_out_and_errors_are_redacted() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut connector = Connector::new().unwrap();
        connector.address = Some(listener.local_addr().unwrap());
        connector.timeout = Duration::from_millis(30);
        let server = tokio::spawn(async move {
            let (_stream, _) = listener.accept().await.unwrap();
            std::future::pending::<()>().await;
        });
        let req = Request { url: "https://web.push.apple.com/private".into(),
            headers: vec![], body: b"secret text".to_vec() };
        let error = send(req, &connector).await.unwrap_err();
        assert_eq!(error, SendError::Timeout);
        assert!(!format!("{error:?} {connector:?}").contains("private"));
        assert!(!format!("{error:?} {connector:?}").contains("secret text"));
        server.abort();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn local_error_and_old_vapid_are_not_sent() {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::storage::Store::open_in_memory().unwrap();
        db.conn.execute("INSERT INTO nodes(id,display_name,os,user,host,fingerprint,status,bound_at)
            VALUES('a','a','x','x','x','a','offline',1)", []).unwrap();
        let private = agreement::PrivateKey::generate(&agreement::ECDH_P256).unwrap();
        let data = json!({"endpoint":"https://web.push.apple.com/abc?x=1", "keys": {
            "p256dh": B64.encode(private.compute_public_key().unwrap().as_ref()),
            "auth": B64.encode([7;16]) }, "vapid":"old-key"});
        let store = super::super::PushStore::new(&db, dir.path());
        let vapid = Vapid::load_or_create(&dir.path().join("vapid.key")).unwrap();
        let old_vapid = Vapid::load_or_create(&dir.path().join("old-vapid.key")).unwrap();
        assert_ne!(vapid.public_key, old_vapid.public_key);
        store.set("a", &data, &old_vapid.public_key, 1).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut connector = Connector::new().unwrap();
        connector.address = Some(listener.local_addr().unwrap());
        let key = dir.path().join("secrets.key");
        let saved = dir.path().join("saved.key");
        std::fs::rename(&key, &saved).unwrap();
        let outcome = deliver(&store, &vapid, "mailto:a@b", "a", b"text", 42,
            Urgency::High, 1, &connector).await;
        assert_eq!(format!("{outcome:?}"), "Local");
        assert_eq!(store.local_log_count(), 1);
        assert_eq!(deliver(&store, &vapid, "mailto:a@b", "a", b"text", 42,
            Urgency::High, 1, &connector).await, webpush::Outcome::Local);
        assert_eq!(store.local_log_count(), 1);
        std::fs::rename(&saved, &key).unwrap();
        let outcome = deliver(&store, &vapid, "mailto:a@b", "a", b"text", 42,
            Urgency::High, 1, &connector).await;
        assert_eq!(format!("{outcome:?}"), "Gone");
        assert!(store.list().unwrap().is_empty());
        assert!(tokio::time::timeout(Duration::from_millis(30), listener.accept()).await.is_err());
        store.set("a", &data, &vapid.public_key, 1).unwrap();
        std::fs::rename(&key, &saved).unwrap();
        assert_eq!(deliver(&store, &vapid, "mailto:a@b", "a", b"text", 42,
            Urgency::High, 1, &connector).await, webpush::Outcome::Local);
        assert_eq!(store.local_log_count(), 2);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn revoked_subscription_is_gone_without_a_connection() {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::storage::Store::open_in_memory().unwrap();
        db.conn.execute("INSERT INTO nodes(id,display_name,os,user,host,fingerprint,status,bound_at)
            VALUES('a','a','x','x','x','a','offline',1)", []).unwrap();
        let private = agreement::PrivateKey::generate(&agreement::ECDH_P256).unwrap();
        let data = json!({"endpoint":"https://web.push.apple.com/abc?x=1", "keys": {
            "p256dh": B64.encode(private.compute_public_key().unwrap().as_ref()),
            "auth": B64.encode([7;16]) }});
        let store = super::super::PushStore::new(&db, dir.path());
        let vapid = Vapid::load_or_create(&dir.path().join("vapid.key")).unwrap();
        store.set("a", &data, &vapid.public_key, 1).unwrap();
        db.set_node_status("a", crate::storage::NodeStatus::Revoked).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut connector = Connector::new().unwrap();
        connector.address = Some(listener.local_addr().unwrap());
        assert_eq!(deliver(&store, &vapid, "mailto:a@b", "a", b"new notice", 42,
            Urgency::High, 1, &connector).await, webpush::Outcome::Gone);
        assert!(tokio::time::timeout(Duration::from_millis(30), listener.accept()).await.is_err());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn missing_vapid_is_deleted_without_connecting() {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::storage::Store::open_in_memory().unwrap();
        db.conn.execute("INSERT INTO nodes(id,display_name,os,user,host,fingerprint,status,bound_at)
            VALUES('a','a','x','x','x','a','offline',1)", []).unwrap();
        let private = agreement::PrivateKey::generate(&agreement::ECDH_P256).unwrap();
        let data = json!({"endpoint":"https://web.push.apple.com/abc?x=1", "keys": {
            "p256dh": B64.encode(private.compute_public_key().unwrap().as_ref()),
            "auth": B64.encode([7;16]) }});
        let store = super::super::PushStore::new(&db, dir.path());
        let vapid = Vapid::load_or_create(&dir.path().join("vapid.key")).unwrap();
        store.set("a", &data, &vapid.public_key, 1).unwrap();
        let secrets = crate::services::secrets::Secrets::load_for_store(dir.path(), &db).unwrap();
        let sealed = secrets.seal(&serde_json::to_vec(&data).unwrap(),
            b"nova:webpush:subscription\0a").unwrap();
        db.set_push_subscription("a", sealed.as_bytes(), 2).unwrap();
        assert_eq!(store.list().unwrap()[0].vapid, None);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut connector = Connector::new().unwrap();
        connector.address = Some(listener.local_addr().unwrap());
        assert_eq!(deliver(&store, &vapid, "mailto:a@b", "a", b"text", 42,
            Urgency::High, 1, &connector).await, webpush::Outcome::Gone);
        assert!(store.list().unwrap().is_empty());
        assert!(tokio::time::timeout(Duration::from_millis(30), listener.accept()).await.is_err());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn deliver_maps_send_errors() {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::storage::Store::open_in_memory().unwrap();
        db.conn.execute("INSERT INTO nodes(id,display_name,os,user,host,fingerprint,status,bound_at)
            VALUES('a','a','x','x','x','a','offline',1)", []).unwrap();
        let private = agreement::PrivateKey::generate(&agreement::ECDH_P256).unwrap();
        let data = json!({"endpoint":"https://web.push.apple.com/abc?x=1", "keys": {
            "p256dh": B64.encode(private.compute_public_key().unwrap().as_ref()),
            "auth": B64.encode([7;16]) }});
        let store = super::super::PushStore::new(&db, dir.path());
        let vapid = Vapid::load_or_create(&dir.path().join("vapid.key")).unwrap();
        store.set("a", &data, &vapid.public_key, 1).unwrap();
        let mut connector = Connector::new().unwrap();
        for (error, expected) in [(SendError::InvalidRequest, webpush::Outcome::Rejected),
            (SendError::Connect, webpush::Outcome::Retry(None)),
            (SendError::Http, webpush::Outcome::Retry(None)),
            (SendError::Timeout, webpush::Outcome::Retry(None))] {
            connector.error = Some(error);
            assert_eq!(deliver(&store, &vapid, "mailto:a@b", "a", b"text", 42,
                Urgency::High, 1, &connector).await, expected);
            assert_eq!(store.list().unwrap().len(), 1);
        }
        assert_eq!(deliver(&store, &vapid, "mailto:a@b", "a", &[0; 3001], 42,
            Urgency::High, 1, &connector).await, webpush::Outcome::Rejected);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn deliver_classifies_and_preserves_replacements() {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::storage::Store::open_in_memory().unwrap();
        db.conn.execute("INSERT INTO nodes(id,display_name,os,user,host,fingerprint,status,bound_at)
            VALUES('a','a','x','x','x','a','offline',1)", []).unwrap();
        let private = agreement::PrivateKey::generate(&agreement::ECDH_P256).unwrap();
        let data = json!({"endpoint":"https://web.push.apple.com/abc?x=1", "keys": {
            "p256dh": B64.encode(private.compute_public_key().unwrap().as_ref()),
            "auth": B64.encode([7;16]) }});
        let store = super::super::PushStore::new(&db, dir.path());
        let vapid = Vapid::load_or_create(&dir.path().join("vapid.key")).unwrap();
        for (status, expected, remains) in [(201, webpush::Outcome::Delivered, true),
            (429, webpush::Outcome::Retry(None), true), (500, webpush::Outcome::Retry(None), true),
            (404, webpush::Outcome::Gone, false), (410, webpush::Outcome::Gone, false)] {
            store.set("a", &data, &vapid.public_key, 1).unwrap();
            let (connector, body) = server(status, 1, None, None).await;
            assert_eq!(deliver(&store, &vapid, "mailto:a@b", "a", b"private text", 42,
                Urgency::High, 1, &connector).await, expected);
            body.await.unwrap();
            assert_eq!(!store.list().unwrap().is_empty(), remains);
        }
        store.set("a", &data, &vapid.public_key, 1).unwrap();
        let (connector, body) = server(429, 0, None, Some("5")).await;
        assert_eq!(deliver(&store, &vapid, "mailto:a@b", "a", b"private text", 42,
            Urgency::High, 1, &connector).await,
            webpush::Outcome::Retry(Some(Duration::from_secs(5))));
        body.await.unwrap();
        let old = store.list().unwrap().pop().unwrap().sealed;
        let (gate_tx, gate_rx) = oneshot::channel();
        let (connector, body) = server(410, 1, Some(gate_rx), None).await;
        let send = deliver(&store, &vapid, "mailto:a@b", "a", b"private text", 42,
            Urgency::High, 1, &connector);
        let replace = async {
            body.await.unwrap();
            store.set("a", &data, &vapid.public_key, 2).unwrap();
            gate_tx.send(()).unwrap();
        };
        let (outcome, ()) = tokio::join!(send, replace);
        assert_eq!(outcome, webpush::Outcome::Gone);
        let remaining = store.list().unwrap();
        assert_eq!(remaining.len(), 1);
        assert_ne!(remaining[0].sealed, old);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn response_returns_without_waiting_for_unending_body() {
        let private = agreement::PrivateKey::generate(&agreement::ECDH_P256).unwrap();
        let sub = Subscription::parse(&json!({"endpoint":"https://web.push.apple.com/abc?x=1",
            "keys": {"p256dh": B64.encode(private.compute_public_key().unwrap().as_ref()),
                "auth": B64.encode([7;16])}})).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let vapid = Vapid::load_or_create(&dir.path().join("vapid.key")).unwrap();
        let (mut connector, body) = server(201, usize::MAX, None, None).await;
        connector.timeout = Duration::from_millis(500);
        let req = webpush::request(&sub, b"private text", &vapid, "mailto:a@b", 42,
            Urgency::High, 1).unwrap();
        assert_eq!(send(req, &connector).await, Ok(Sent { status: 201, retry_after: None }));
        body.await.unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn response_retry_after_header_is_bounded_ascii_digits() {
        let private = agreement::PrivateKey::generate(&agreement::ECDH_P256).unwrap();
        let sub = Subscription::parse(&json!({"endpoint":"https://web.push.apple.com/abc?x=1",
            "keys": {"p256dh": B64.encode(private.compute_public_key().unwrap().as_ref()),
                "auth": B64.encode([7;16])}})).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let vapid = Vapid::load_or_create(&dir.path().join("vapid.key")).unwrap();
        for (header, expected) in [(None, None), (Some("5"), Some("5")),
            (Some("00000000000000000000000000000001"), Some("00000000000000000000000000000001")),
            (Some("000000000000000000000000000000001"), None), (Some("soon"), None),
            (Some("Wed, 21 Oct 2015 07:28:00 GMT"), None)] {
            let (connector, body) = server(429, 0, None, header).await;
            let req = webpush::request(&sub, b"text", &vapid, "mailto:a@b", 42,
                Urgency::High, 1).unwrap();
            let result = send(req, &connector).await.unwrap();
            assert_eq!(result.status, 429);
            assert_eq!(result.retry_after.as_deref(), expected);
            body.await.unwrap();
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn tls_http_request_and_statuses() {
        let private = agreement::PrivateKey::generate(&agreement::ECDH_P256).unwrap();
        let public = B64.encode(private.compute_public_key().unwrap().as_ref());
        let auth = B64.encode([7;16]);
        let receiver = Receiver::new(&public, &auth).unwrap();
        let sub = Subscription::parse(&json!({"endpoint":"https://web.push.apple.com/abc?x=1",
            "keys":{"p256dh":public,"auth":auth}})).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let vapid = Vapid::load_or_create(&dir.path().join("vapid.key")).unwrap();
        for (status, size) in [(201, 0), (404, 1), (410, 1), (429, 1), (500, 1), (302, 1), (201, 8192)] {
            let (connector, body) = server(status, size, None, None).await;
            let req = webpush::request(&sub, b"private text", &vapid, "mailto:a@b", 42,
                Urgency::High, 1).unwrap();
            assert_eq!(send(req, &connector).await.unwrap(), Sent { status, retry_after: None });
            let body = body.await.unwrap();
            let salt = body[..16].try_into().unwrap();
            let sender = &body[21..86];
            let peer = agreement::UnparsedPublicKey::new(&agreement::ECDH_P256, sender);
            agreement::agree(&private, &peer, (), |shared| {
                let (key, nonce) = webpush::keys(&receiver, &salt, sender, shared).unwrap();
                let key = aead::LessSafeKey::new(aead::UnboundKey::new(&aead::AES_128_GCM,
                    &key).unwrap());
                let mut ciphertext = body[86..].to_vec();
                let plain = key.open_in_place(aead::Nonce::assume_unique_for_key(nonce),
                    aead::Aad::empty(), &mut ciphertext).unwrap();
                assert!(plain.starts_with(b"private text\x02"));
                Ok(())
            }).unwrap();
        }
    }
}
