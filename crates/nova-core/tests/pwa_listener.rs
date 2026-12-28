use nova_core::daemon::pwa::{parse_listen, run, run_with_issuer, IssueError, Issuer,
    PwaCertStore, PwaConfig, serve};
use std::{sync::{Arc, atomic::{AtomicI64, AtomicUsize, Ordering}},
    time::{Duration, SystemTime, UNIX_EPOCH}};
use tokio::{io::{AsyncReadExt, AsyncWriteExt}, net::TcpListener, sync::watch};
use tokio_rustls::{rustls, TlsConnector};

const NAME: &str = "nova.example.ts.net";
fn csp(host: &str) -> String {
    format!(concat!("default-src 'none'; script-src 'self'; style-src 'self'; ",
        "img-src 'self' blob: data:; connect-src 'self' wss://{host}; ",
        "manifest-src 'self'; worker-src 'self'; media-src 'self' blob:; ",
        "form-action 'none'; base-uri 'none'; frame-ancestors 'none'"), host = host)
}

#[test]
fn listen_requires_tailnet_ipv4_and_nonzero_port() {
    for (address, accepted) in [
        ("100.63.255.255:443", false), ("100.64.0.0:443", true),
        ("100.127.255.255:65535", true), ("100.128.0.0:443", false),
        ("100.64.0.1:0", false), ("127.0.0.1:443", false),
        ("[fd7a:115c:a1e0::1]:443", false), ("invalid", false),
    ] {
        assert_eq!(parse_listen(address).is_ok(), accepted, "{address}");
    }
    assert!(PwaConfig::new("100.64.0.1:443".parse().unwrap(), NAME).is_ok());
    assert!(PwaConfig::new("127.0.0.1:443".parse().unwrap(), NAME).is_err());
    assert!(PwaConfig::new("100.64.0.1:0".parse().unwrap(), NAME).is_err());
    assert!(PwaConfig::new("100.64.0.1:443".parse().unwrap(), "bad/name").is_err());
}

struct Fixture {
    addr: std::net::SocketAddr,
    client: Arc<rustls::ClientConfig>,
    stop: watch::Sender<bool>,
    task: tokio::task::JoinHandle<()>,
}

impl Fixture {
    async fn new() -> Self {
        Self::with_idle(Duration::from_secs(60)).await
    }

    async fn with_idle(idle: Duration) -> Self {
        Self::with_pages(idle, None).await
    }

    async fn with_pages(idle: Duration, pages: Option<Arc<nova_core::daemon::pwa::Pages>>)
        -> Self {
        let key = rcgen::KeyPair::generate().unwrap();
        let cert = rcgen::CertificateParams::new(vec![NAME.to_owned()]).unwrap()
            .self_signed(&key).unwrap();
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let server = rustls::ServerConfig::builder_with_provider(provider.clone())
            .with_safe_default_protocol_versions().unwrap().with_no_client_auth()
            .with_single_cert(vec![cert.der().clone()],
                rustls::pki_types::PrivatePkcs8KeyDer::from(key.serialize_der()).into()).unwrap();
        let mut roots = rustls::RootCertStore::empty();
        roots.add(cert.der().clone()).unwrap();
        let client = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions().unwrap().with_root_certificates(roots)
            .with_no_client_auth();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (stop, rx) = watch::channel(false);
        let mut config = PwaConfig::for_tests(addr, NAME).with_idle_for_tests(idle);
        if let Some(pages) = pages { config = config.with_pages(pages); }
        let task = tokio::spawn(serve(listener, Arc::new(server), config, rx));
        Self { addr, client: Arc::new(client), stop, task }
    }

    async fn connect(&self) -> tokio_rustls::client::TlsStream<tokio::net::TcpStream> {
        let tcp = tokio::net::TcpStream::connect(self.addr).await.unwrap();
        TlsConnector::from(self.client.clone()).connect(NAME.try_into().unwrap(), tcp)
            .await.unwrap()
    }

    async fn request(&self, method: &str, path: &str, host: &str, extra: &str)
        -> (String, Vec<u8>) {
        let mut stream = self.connect().await;
        stream.write_all(format!("{method} {path} HTTP/1.1\r\nHost: {host}\r\n{extra}\
            Connection: close\r\n\r\n").as_bytes()).await.unwrap();
        let mut bytes = Vec::new();
        tokio::time::timeout(Duration::from_secs(3), stream.read_to_end(&mut bytes))
            .await.unwrap().unwrap();
        let split = bytes.windows(4).position(|part| part == b"\r\n\r\n").unwrap();
        (String::from_utf8(bytes[..split].to_vec()).unwrap(), bytes[split + 4..].to_vec())
    }
}

fn header<'a>(head: &'a str, name: &str) -> &'a str {
    head.lines().skip(1).find_map(|line| {
        let (key, value) = line.split_once(':')?;
        key.eq_ignore_ascii_case(name).then_some(value.trim())
    }).unwrap_or_else(|| panic!("missing {name}: {head}"))
}

fn security_headers(head: &str, host: &str) {
    assert_eq!(header(head, "content-security-policy"), csp(host));
    for (key, value) in [
        ("x-content-type-options", "nosniff"),
        ("referrer-policy", "no-referrer"), ("cross-origin-opener-policy", "same-origin"),
        ("permissions-policy", "microphone=(self), camera=(), geolocation=()"),
    ] { assert_eq!(header(head, key), value); }
    assert!(!head.lines().any(|line| line.to_ascii_lowercase()
        .starts_with("strict-transport-security:")));
}

#[tokio::test]
async fn files_and_errors() {
    let fixture = Fixture::new().await;
    let host = format!("{NAME}:{}", fixture.addr.port());
    for (path, kind) in [
        ("/", "text/html; charset=utf-8"),
        ("/manifest.webmanifest", "application/manifest+json"),
        ("/sw.js", "text/javascript; charset=utf-8"),
        ("/icon-192.png", "image/png"), ("/icon-512.png", "image/png"),
        ("/apple-touch-icon.png", "image/png"),
    ] {
        let (head, body) = fixture.request("GET", path, &host, "").await;
        assert!(head.starts_with("HTTP/1.1 200"), "{head}");
        security_headers(&head, &host);
        assert_eq!(header(&head, "content-type"), kind);
        assert_eq!(header(&head, "cache-control"), "no-cache");
        assert!(!body.is_empty());
        let etag = header(&head, "etag");
        let (not_modified, body) = fixture.request("GET", path, &host,
            &format!("If-None-Match: {etag}\r\n")).await;
        assert!(not_modified.starts_with("HTTP/1.1 304"), "{not_modified}");
        security_headers(&not_modified, &host);
        assert_eq!(header(&not_modified, "etag"), etag);
        assert!(body.is_empty());
        let (head, body) = fixture.request("HEAD", path, &host, "").await;
        assert!(head.starts_with("HTTP/1.1 200"), "{head}");
        security_headers(&head, &host);
        assert!(body.is_empty());
    }
    let (uppercase, _) = fixture.request("GET", "/", &host.to_ascii_uppercase(), "").await;
    assert!(uppercase.starts_with("HTTP/1.1 200"), "{uppercase}");
    for (method, path, host, status) in [
        ("GET", "/", NAME, 421),
        ("GET", "/", "wrong", 421), ("GET", "/missing", host.as_str(), 404),
        ("POST", "/", host.as_str(), 405),
    ] {
        let (head, _) = fixture.request(method, path, host, "").await;
        assert!(head.starts_with(&format!("HTTP/1.1 {status}")), "{head}");
        security_headers(&head, &format!("{NAME}:{}", fixture.addr.port()));
    }
    fixture.stop.send(true).unwrap();
    fixture.task.await.unwrap();
}

#[tokio::test]
async fn built_pages_are_public_and_conditional() {
    use nova_core::daemon::pwa::Pages;
    let dir = tempfile::tempdir().unwrap();
    for (name, body) in [("index.html", &b"built index"[..]), ("app.css", b"css"),
        ("a.png", b"png"), ("unlisted.js", b"hidden")] {
        std::fs::write(dir.path().join(name), body).unwrap();
    }
    std::fs::write(dir.path().join("files.json"), r#"[
        {"path":"/index.html","file":"index.html","type":"text/html; charset=utf-8"},
        {"path":"/app.css","file":"app.css","type":"text/css; charset=utf-8"},
        {"path":"/a.png","file":"a.png","type":"image/png"}
    ]"#).unwrap();
    let pages = Arc::new(Pages::load(dir.path()).unwrap());
    let fixture = Fixture::with_pages(Duration::from_secs(60), Some(pages)).await;
    let host = format!("{NAME}:{}", fixture.addr.port());
    for (path, kind, expected, cache) in [
        ("/", "text/html; charset=utf-8", &b"built index"[..], "no-cache"),
        ("/app.css", "text/css; charset=utf-8", &b"css"[..], "no-cache"),
        ("/a.png", "image/png", &b"png"[..], "private, max-age=86400"),
    ] {
        let (head, body) = fixture.request("GET", path, &host, "Cookie: sid=anything\r\n").await;
        assert!(head.starts_with("HTTP/1.1 200"), "{head}");
        assert_eq!(body, expected);
        assert_eq!(header(&head, "content-type"), kind);
        assert_eq!(header(&head, "cache-control"), cache);
        let policy = header(&head, "content-security-policy");
        assert_eq!(policy, format!("{}; frame-src 'self'", csp(&host)));
        assert_eq!(header(&head, "x-content-type-options"), "nosniff");
        assert_eq!(header(&head, "referrer-policy"), "no-referrer");
        assert_eq!(header(&head, "cross-origin-opener-policy"), "same-origin");
        assert_eq!(header(&head, "permissions-policy"),
            "microphone=(self), camera=(), geolocation=()");
        let tag = header(&head, "etag");
        for condition in [tag.to_owned(), format!("W/{tag}"),
            format!("\"other\", W/{tag}"), "*".to_owned()] {
            let (response, body) = fixture.request("GET", path, &host,
                &format!("If-None-Match: {condition}\r\n")).await;
            assert!(response.starts_with("HTTP/1.1 304"), "{response}");
            assert_eq!(header(&response, "content-security-policy"), policy);
            assert_eq!(header(&response, "etag"), tag);
            assert_eq!(header(&response, "cache-control"), cache);
            assert!(body.is_empty());
        }
        let (head, body) = fixture.request("HEAD", path, &host, "").await;
        assert!(head.starts_with("HTTP/1.1 200"));
        assert_eq!(header(&head, "content-length"), expected.len().to_string());
        assert!(body.is_empty());
    }
    let (missing, _) = fixture.request("GET", "/unlisted.js", &host, "").await;
    assert!(missing.starts_with("HTTP/1.1 404"));
    security_headers(&missing, &host);
    let (fixed, body) = fixture.request("GET", "/sw.js", &host, "").await;
    assert!(fixed.starts_with("HTTP/1.1 200"));
    security_headers(&fixed, &host);
    assert!(!body.is_empty());
    fixture.stop.send(true).unwrap();
    fixture.task.await.unwrap();
    let placeholder = Fixture::new().await;
    let host = format!("{NAME}:{}", placeholder.addr.port());
    let (head, body) = placeholder.request("GET", "/", &host, "").await;
    security_headers(&head, &host);
    assert!(String::from_utf8(body).unwrap()
        .contains("Nova está en marcha, pero faltan sus pantallas."));
    placeholder.stop.send(true).unwrap();
    placeholder.task.await.unwrap();
}

#[tokio::test]
async fn per_peer_handshake_limit_and_release() {
    let fixture = Fixture::new().await;
    let mut sockets = Vec::new();
    for _ in 0..16 {
        sockets.push(tokio::net::TcpStream::connect(fixture.addr).await.unwrap());
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    let mut rejected = tokio::net::TcpStream::connect(fixture.addr).await.unwrap();
    let mut byte = [0; 1];
    let result = tokio::time::timeout(Duration::from_secs(1), rejected.read(&mut byte)).await;
    assert!(matches!(result, Ok(Ok(0)) | Ok(Err(_))), "connection was not rejected");
    drop(sockets.pop());
    tokio::time::sleep(Duration::from_millis(100)).await;
    let connection = tokio::time::timeout(Duration::from_secs(1), fixture.connect()).await;
    assert!(connection.is_ok(), "a released slot was not available");
    fixture.stop.send(true).unwrap();
    fixture.task.await.unwrap();
}

#[tokio::test]
async fn certificate_appears_rotates_and_survives_damage() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("cert");
    let store = PwaCertStore::new(dir.clone(), NAME).unwrap();
    let writer = PwaCertStore::new(dir.clone(), NAME).unwrap();
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
    let clock = Arc::new(AtomicI64::new(now));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    let (stop, rx) = watch::channel(false);
    let read_clock = clock.clone();
    let task = tokio::spawn(run(PwaConfig::for_tests(addr, NAME), store,
        Arc::new(move || read_clock.load(Ordering::SeqCst)), Duration::from_millis(40), rx));
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(tokio::net::TcpStream::connect(addr).await.is_err());

    let make = || {
        let key = rcgen::KeyPair::generate().unwrap();
        let cert = rcgen::CertificateParams::new(vec![NAME.to_owned()]).unwrap()
            .self_signed(&key).unwrap();
        (format!("{}{}", cert.pem(), key.serialize_pem()).into_bytes(), cert.der().clone())
    };
    let (first, der1) = make();
    let (second, der2) = make();
    let mut roots = rustls::RootCertStore::empty();
    roots.add(der1.clone()).unwrap();
    roots.add(der2.clone()).unwrap();
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let client = Arc::new(rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions().unwrap().with_root_certificates(roots)
        .with_no_client_auth());
    writer.replace(&first, now).unwrap();
    async fn connect(addr: std::net::SocketAddr, client: Arc<rustls::ClientConfig>)
        -> tokio_rustls::client::TlsStream<tokio::net::TcpStream> {
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if let Ok(tcp) = tokio::net::TcpStream::connect(addr).await {
                    if let Ok(tls) = TlsConnector::from(client.clone())
                        .connect(NAME.try_into().unwrap(), tcp).await { break tls; }
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }).await.unwrap()
    }
    let mut old = connect(addr, client.clone()).await;
    assert_eq!(old.get_ref().1.peer_certificates().unwrap()[0], der1);
    writer.replace(&second, now).unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let new = connect(addr, client.clone()).await;
            if new.get_ref().1.peer_certificates().unwrap()[0] == der2 { break; }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }).await.unwrap();
    old.write_all(format!("GET / HTTP/1.1\r\nHost: {NAME}:{}\r\n\
        Connection: close\r\n\r\n", addr.port()).as_bytes()).await.unwrap();
    let mut reply = Vec::new();
    old.read_to_end(&mut reply).await.unwrap();
    assert!(reply.starts_with(b"HTTP/1.1 200"));
    std::fs::write(dir.join("pwa.pem"), b"damaged").unwrap();
    tokio::time::sleep(Duration::from_millis(120)).await;
    let new = connect(addr, client.clone()).await;
    assert_eq!(new.get_ref().1.peer_certificates().unwrap()[0], der2);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        writer.replace(&first, now).unwrap();
        let path = dir.join("pwa.pem");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        tokio::time::sleep(Duration::from_millis(150)).await;
        let still_old = connect(addr, client.clone()).await;
        assert_eq!(still_old.get_ref().1.peer_certificates().unwrap()[0], der2);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let next = connect(addr, client.clone()).await;
                if next.get_ref().1.peer_certificates().unwrap()[0] == der1 { break; }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }).await.expect("unchanged file was not retried");
    }
    stop.send(true).unwrap();
    task.await.unwrap();
}

#[tokio::test]
async fn bind_retry_and_expired_certificate_stop_accepts() {
    let tmp = tempfile::tempdir().unwrap();
    let store = PwaCertStore::new(tmp.path().join("cert"), NAME).unwrap();
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
    let key = rcgen::KeyPair::generate().unwrap();
    let mut params = rcgen::CertificateParams::new(vec![NAME.to_owned()]).unwrap();
    params.not_before = time::OffsetDateTime::from_unix_timestamp(now - 100).unwrap();
    params.not_after = time::OffsetDateTime::from_unix_timestamp(now + 100).unwrap();
    let cert = params.self_signed(&key).unwrap();
    store.replace(format!("{}{}", cert.pem(), key.serialize_pem()).as_bytes(), now).unwrap();
    let occupied = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = occupied.local_addr().unwrap();
    let clock = Arc::new(AtomicI64::new(now));
    let clock_copy = clock.clone();
    let (stop, rx) = watch::channel(false);
    let task = tokio::spawn(run(PwaConfig::for_tests(addr, NAME), store,
        Arc::new(move || clock_copy.load(Ordering::SeqCst)), Duration::from_millis(40), rx));
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert!(!task.is_finished());
    drop(occupied);
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if tokio::net::TcpStream::connect(addr).await.is_ok() { break; }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }).await.unwrap();
    clock.store(now + 101, Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if tokio::net::TcpStream::connect(addr).await.is_err() { break; }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }).await.unwrap();
    assert!(!task.is_finished());
    stop.send(true).unwrap();
    task.await.unwrap();
}

struct FailingIssuer(AtomicUsize);
impl Issuer for FailingIssuer {
    fn issue(&self, _: &str) -> Result<Vec<u8>, IssueError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Err(IssueError::NotPermitted)
    }
}

#[tokio::test]
async fn missing_certificate_retries_with_increasing_delays() {
    let tmp = tempfile::tempdir().unwrap();
    let store = PwaCertStore::new(tmp.path().join("cert"), NAME).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    let issuer = Arc::new(FailingIssuer(AtomicUsize::new(0)));
    let clock = Arc::new(AtomicI64::new(1000));
    let now = clock.clone();
    let (stop, rx) = watch::channel(false);
    let task = tokio::spawn(run_with_issuer(PwaConfig::for_tests(addr, NAME), store,
        Arc::new(move || now.load(Ordering::SeqCst)), Duration::from_millis(20), rx,
        Some(issuer.clone())));
    for (index, delay) in [60, 120, 300, 600, 900, 900].into_iter().enumerate() {
        tokio::time::timeout(Duration::from_secs(3), async {
            while issuer.0.load(Ordering::SeqCst) < index + 1 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        clock.fetch_add(delay - 1, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(issuer.0.load(Ordering::SeqCst), index + 1);
        clock.fetch_add(1, Ordering::SeqCst);
    }
    tokio::time::timeout(Duration::from_secs(3), async {
        while issuer.0.load(Ordering::SeqCst) < 7 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    assert!(tokio::net::TcpStream::connect(addr).await.is_err());
    stop.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(2), task).await.unwrap().unwrap();
}

struct InitialIssuer(Vec<u8>);
impl Issuer for InitialIssuer {
    fn issue(&self, _: &str) -> Result<Vec<u8>, IssueError> { Ok(self.0.clone()) }
}

#[tokio::test]
async fn core_pwa_is_off_on_invalid_and_serves_when_enabled() {
    use nova_core::daemon::{init, serve::{self, AnnouncementConfig, Config}};
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
    init::init(&dir, &["127.0.0.1".into()], now).unwrap();
    let probe = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = probe.local_addr().unwrap();
    drop(probe);
    for settings in [nova_core::daemon::pwa::parse_settings(None, None),
        nova_core::daemon::pwa::parse_settings(Some("127.0.0.1:1234"), Some(NAME))] {
        let server = serve::start_with_pwa(Config { state_dir: dir.clone(),
            listen: "127.0.0.1:0".parse().unwrap() },
            vec!["127.0.0.1:0".parse().unwrap()], None, AnnouncementConfig::default(),
            None, settings).await.unwrap();
        assert!(!dir.join("pwa").exists());
        assert!(tokio::net::TcpStream::connect(addr).await.is_err());
        tokio::time::timeout(Duration::from_secs(10), server.shutdown()).await.unwrap();
    }
    let cert_store = PwaCertStore::new(dir.join("pwa"), NAME).unwrap();
    let stale = dir.join("pwa").join(format!("pwa-issue-{}", "a".repeat(32)));
    std::fs::create_dir(&stale).unwrap();
    std::fs::create_dir(stale.join("key")).unwrap();
    let key = rcgen::KeyPair::generate().unwrap();
    let cert = rcgen::CertificateParams::new(vec![NAME.to_owned()]).unwrap()
        .self_signed(&key).unwrap();
    cert_store.replace(format!("{}{}", cert.pem(), key.serialize_pem()).as_bytes(), now).unwrap();
    let server = serve::start_with_pwa(Config { state_dir: dir.clone(),
        listen: "127.0.0.1:0".parse().unwrap() }, vec!["127.0.0.1:0".parse().unwrap()],
        None, AnnouncementConfig::default(), None, Ok(Some(PwaConfig::for_tests(addr, NAME))))
        .await.unwrap();
    let mut roots = rustls::RootCertStore::empty();
    roots.add(cert.der().clone()).unwrap();
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let client = Arc::new(rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions().unwrap().with_root_certificates(roots)
        .with_no_client_auth());
    let mut tls = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Ok(tcp) = tokio::net::TcpStream::connect(addr).await {
                if let Ok(tls) = TlsConnector::from(client.clone())
                    .connect(NAME.try_into().unwrap(), tcp).await { break tls; }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }).await.unwrap();
    tls.write_all(format!("GET / HTTP/1.1\r\nHost: {NAME}:{}\r\n\
        Connection: close\r\n\r\n", addr.port()).as_bytes()).await.unwrap();
    let mut reply = Vec::new();
    tls.read_to_end(&mut reply).await.unwrap();
    assert!(reply.starts_with(b"HTTP/1.1 200"));
    assert!(stale.join("key").is_dir());
    tokio::time::timeout(Duration::from_secs(10), server.shutdown()).await.unwrap();
    assert!(tokio::net::TcpStream::connect(addr).await.is_err());
}

#[tokio::test]
async fn missing_certificate_is_issued_then_served() {
    let tmp = tempfile::tempdir().unwrap();
    let store = PwaCertStore::new(tmp.path().join("cert"), NAME).unwrap();
    let key = rcgen::KeyPair::generate().unwrap();
    let cert = rcgen::CertificateParams::new(vec![NAME.to_owned()]).unwrap()
        .self_signed(&key).unwrap();
    let issuer = Arc::new(InitialIssuer(format!("{}{}", cert.pem(), key.serialize_pem())
        .into_bytes()));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    let (stop, rx) = watch::channel(false);
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
    let task = tokio::spawn(run_with_issuer(PwaConfig::for_tests(addr, NAME), store,
        Arc::new(move || now), Duration::from_millis(30), rx, Some(issuer)));
    let mut roots = rustls::RootCertStore::empty();
    roots.add(cert.der().clone()).unwrap();
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let client = Arc::new(rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions().unwrap().with_root_certificates(roots)
        .with_no_client_auth());
    let mut tls = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Ok(tcp) = tokio::net::TcpStream::connect(addr).await {
                if let Ok(tls) = TlsConnector::from(client.clone())
                    .connect(NAME.try_into().unwrap(), tcp).await { break tls; }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }).await.unwrap();
    tls.write_all(format!("GET / HTTP/1.1\r\nHost: {NAME}:{}\r\n\
        Connection: close\r\n\r\n", addr.port()).as_bytes()).await.unwrap();
    let mut reply = Vec::new();
    tls.read_to_end(&mut reply).await.unwrap();
    assert!(reply.starts_with(b"HTTP/1.1 200"));
    stop.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(2), task).await.unwrap().unwrap();
}

struct RetryIssuer { calls: AtomicUsize, pem: Vec<u8> }
impl Issuer for RetryIssuer {
    fn issue(&self, _: &str) -> Result<Vec<u8>, IssueError> {
        if self.calls.fetch_add(1, Ordering::SeqCst) == 0 { Err(IssueError::NotPermitted) }
        else { Ok(self.pem.clone()) }
    }
}

#[tokio::test]
async fn renewal_retries_after_failure_and_serves_old_certificate() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("cert");
    let store = PwaCertStore::new(dir.clone(), NAME).unwrap();
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
    let make = || {
        let key = rcgen::KeyPair::generate().unwrap();
        let mut params = rcgen::CertificateParams::new(vec![NAME.to_owned()]).unwrap();
        params.not_before = time::OffsetDateTime::from_unix_timestamp(now - 100).unwrap();
        params.not_after = time::OffsetDateTime::from_unix_timestamp(now + 86400).unwrap();
        let cert = params.self_signed(&key).unwrap();
        (format!("{}{}", cert.pem(), key.serialize_pem()).into_bytes(), cert.der().clone())
    };
    let (old, old_der) = make();
    let (new, new_der) = make();
    store.replace(&old, now).unwrap();
    let issuer = Arc::new(RetryIssuer { calls: AtomicUsize::new(0), pem: new });
    let occupied = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = occupied.local_addr().unwrap();
    drop(occupied);
    let clock = Arc::new(AtomicI64::new(now));
    let current = clock.clone();
    let (stop, rx) = watch::channel(false);
    let task = tokio::spawn(run_with_issuer(PwaConfig::for_tests(addr, NAME), store,
        Arc::new(move || current.load(Ordering::SeqCst)), Duration::from_millis(30), rx,
        Some(issuer.clone())));
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if issuer.calls.load(Ordering::SeqCst) >= 1
                && tokio::net::TcpStream::connect(addr).await.is_ok() { break; }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }).await.unwrap();
    let mut roots = rustls::RootCertStore::empty();
    roots.add(old_der.clone()).unwrap();
    roots.add(new_der.clone()).unwrap();
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let client = Arc::new(rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions().unwrap().with_root_certificates(roots)
        .with_no_client_auth());
    async fn cert_for(addr: std::net::SocketAddr, client: Arc<rustls::ClientConfig>)
        -> rustls::pki_types::CertificateDer<'static> {
        let tcp = tokio::net::TcpStream::connect(addr).await.unwrap();
        let tls = TlsConnector::from(client).connect(NAME.try_into().unwrap(), tcp).await.unwrap();
        tls.get_ref().1.peer_certificates().unwrap()[0].clone()
    }
    assert_eq!(cert_for(addr, client.clone()).await, old_der);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(issuer.calls.load(Ordering::SeqCst), 1);
    clock.store(now + 3600, Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if issuer.calls.load(Ordering::SeqCst) >= 2 { break; }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }).await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if cert_for(addr, client.clone()).await == new_der { break; }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }).await.unwrap();
    stop.send(true).unwrap();
    task.await.unwrap();
}

#[tokio::test]
async fn idle_connection_is_closed() {
    let fixture = Fixture::with_idle(Duration::from_millis(100)).await;
    let mut stream = fixture.connect().await;
    let mut byte = [0; 1];
    let result = tokio::time::timeout(Duration::from_secs(2), stream.read(&mut byte)).await;
    assert!(matches!(result, Ok(Ok(0)) | Ok(Err(_))));
    fixture.stop.send(true).unwrap();
    fixture.task.await.unwrap();
}

#[tokio::test]
async fn open_connection_ends_on_shutdown() {
    let fixture = Fixture::new().await;
    let mut stream = fixture.connect().await;
    fixture.stop.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(2), fixture.task).await.unwrap().unwrap();
    let mut bytes = [0; 1];
    let n = tokio::time::timeout(Duration::from_secs(2), stream.read(&mut bytes)).await.unwrap();
    assert!(matches!(n, Ok(0) | Err(_)));
}
