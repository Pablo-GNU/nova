use nova_core::daemon::pwa::{parse_listen, PwaConfig, serve};
use std::{sync::Arc, time::Duration};
use tokio::{io::{AsyncReadExt, AsyncWriteExt}, net::TcpListener, sync::watch};
use tokio_rustls::{rustls, TlsConnector};

const NAME: &str = "nova.example.ts.net";
const CSP: &str = concat!("default-src 'none'; script-src 'self'; style-src 'self'; ",
    "img-src 'self' blob: data:; connect-src 'self'; manifest-src 'self'; worker-src 'self'; ",
    "media-src 'self' blob:; form-action 'none'; base-uri 'none'; frame-ancestors 'none'");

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
        let task = tokio::spawn(serve(listener, Arc::new(server),
            PwaConfig::for_tests(addr, NAME), rx));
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

fn security_headers(head: &str) {
    for (key, value) in [
        ("content-security-policy", CSP), ("x-content-type-options", "nosniff"),
        ("referrer-policy", "no-referrer"), ("cross-origin-opener-policy", "same-origin"),
        ("permissions-policy", "microphone=(self), camera=(), geolocation=()"),
        ("strict-transport-security", "max-age=31536000"),
    ] { assert_eq!(header(head, key), value); }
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
        security_headers(&head);
        assert_eq!(header(&head, "content-type"), kind);
        assert_eq!(header(&head, "cache-control"), "no-cache");
        assert!(!body.is_empty());
        let etag = header(&head, "etag");
        let (not_modified, body) = fixture.request("GET", path, &host,
            &format!("If-None-Match: {etag}\r\n")).await;
        assert!(not_modified.starts_with("HTTP/1.1 304"), "{not_modified}");
        security_headers(&not_modified);
        assert_eq!(header(&not_modified, "etag"), etag);
        assert!(body.is_empty());
        let (head, body) = fixture.request("HEAD", path, &host, "").await;
        assert!(head.starts_with("HTTP/1.1 200"), "{head}");
        security_headers(&head);
        assert!(body.is_empty());
    }
    for (method, path, host, status) in [
        ("GET", "/", "wrong", 421), ("GET", "/missing", host.as_str(), 404),
        ("POST", "/", host.as_str(), 405),
    ] {
        let (head, _) = fixture.request(method, path, host, "").await;
        assert!(head.starts_with(&format!("HTTP/1.1 {status}")), "{head}");
        security_headers(&head);
    }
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
