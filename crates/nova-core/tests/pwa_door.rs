use std::{sync::{Arc, atomic::{AtomicBool, AtomicUsize, Ordering}}, time::Duration};
use futures_util::{future::BoxFuture, SinkExt, StreamExt};
use nova_core::daemon::pwa::{serve, Backend, Channel, DoorTimeouts, FileBody, Frame, PwaConfig,
    PairRefusal, Session};
use tokio::{io::{AsyncReadExt, AsyncWriteExt}, net::TcpListener, sync::watch};
use tokio_rustls::{rustls, TlsConnector};

const NAME: &str = "nova.example.ts.net";
const COOKIE: &str = "__Host-nova-pwa";

struct Fake { closed: watch::Sender<bool>, gate: watch::Sender<bool>, opens: Arc<AtomicUsize>,
    active: Arc<AtomicUsize>, peak: Arc<AtomicUsize>, drops: Arc<AtomicUsize>,
    flood: Arc<AtomicBool>, flooded: Arc<AtomicUsize>, voice: Arc<AtomicBool>,
    received: Arc<AtomicUsize>, held: Arc<std::sync::Mutex<Vec<tokio::io::DuplexStream>>>,
    read_max: Arc<AtomicUsize>, closed_mode: Arc<AtomicUsize> }
struct TrackingReader { remaining: usize, maximum: Arc<AtomicUsize> }
impl tokio::io::AsyncRead for TrackingReader {
    fn poll_read(mut self: std::pin::Pin<&mut Self>, _: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>) -> std::task::Poll<std::io::Result<()>> {
        self.maximum.fetch_max(buf.remaining(), Ordering::SeqCst);
        let count = self.remaining.min(buf.remaining());
        buf.put_slice(&vec![b'a'; count]);
        self.remaining -= count;
        std::task::Poll::Ready(Ok(()))
    }
}
struct DropSignal(Arc<AtomicUsize>);
impl Drop for DropSignal {
    fn drop(&mut self) { self.0.fetch_add(1, Ordering::SeqCst); }
}
impl Backend for Fake {
    fn pair<'a>(&'a self, code: &'a str, _: &'a str)
        -> BoxFuture<'a, Result<String, PairRefusal>> {
        Box::pin(async move {
            if code == "hang" { return futures_util::future::pending().await; }
            if code == "concurrent" {
                let active = self.active.fetch_add(1, Ordering::SeqCst) + 1;
                self.peak.fetch_max(active, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(80)).await;
                self.active.fetch_sub(1, Ordering::SeqCst);
                return Ok("token_123".into());
            }
            match code {
            "ok" => Ok("token_123".into()), "expired" => Err(PairRefusal::Expired),
            "none" => Err(PairRefusal::NoCode), "many" => Err(PairRefusal::TooMany),
            "busy" => Err(PairRefusal::Busy), _ => Err(PairRefusal::WrongCode),
        } })
    }
    fn resolve<'a>(&'a self, token: &'a str) -> BoxFuture<'a, Result<Option<Session>, ()>> {
        Box::pin(async move {
            if token == "hang" { return futures_util::future::pending().await; }
            if token == "resolve_error" { return Err(()); }
            let node_id = match token { "token_123" => "node", "token_456" => "other",
                "leave_hang" => "leave_hang", "leave_error" => "leave_error",
                _ => return Ok(None) };
            Ok(Some(Session { node_id: node_id.into(), renewed: true }))
        })
    }
    fn open<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<Channel, ()>> {
        Box::pin(async move {
            self.opens.fetch_add(1, Ordering::SeqCst);
            let mut gate = self.gate.subscribe();
            while !*gate.borrow_and_update() { gate.changed().await.map_err(|_| ())?; }
            let (to_gateway, mut incoming) = tokio::sync::mpsc::channel(8);
            let voice = self.voice.load(Ordering::SeqCst);
            let (outgoing, from_gateway) = tokio::sync::mpsc::channel(if voice { 4096 } else { 8 });
            let mode = self.closed_mode.load(Ordering::SeqCst);
            let closed = if mode == 0 { self.closed.subscribe() } else {
                let (sender, receiver) = watch::channel(false);
                if mode == 2 { sender.send_replace(true); }
                drop(sender);
                receiver
            };
            if mode == 2 || mode == 3 {
                drop(incoming);
                drop(outgoing);
                return Ok(Channel { to_gateway, from_gateway, closed });
            }
            if voice {
                let bytes = hyper::body::Bytes::from(vec![b'x'; 4096]);
                for _ in 0..4096 { outgoing.try_send(Frame::Binary(bytes.clone())).unwrap(); }
            }
            let dropped = self.drops.clone();
            let flood = self.flood.load(Ordering::SeqCst);
            let received = self.received.clone();
            let flooded = self.flooded.clone();
            tokio::spawn(async move {
                let _signal = DropSignal(dropped);
                if voice {
                    tokio::spawn(async move {
                        while incoming.recv().await.is_some() {
                            received.fetch_add(1, Ordering::SeqCst);
                        }
                    });
                    let bytes = hyper::body::Bytes::from(vec![b'x'; 4096]);
                    while outgoing.send(Frame::Binary(bytes.clone())).await.is_ok() {}
                } else if flood {
                    let bytes = hyper::body::Bytes::from(vec![b'x'; 1024 * 1024]);
                    while outgoing.send(Frame::Binary(bytes.clone())).await.is_ok() {
                        flooded.fetch_add(1, Ordering::SeqCst);
                    }
                } else {
                    while let Some(frame) = incoming.recv().await {
                        if outgoing.send(frame).await.is_err() { break; }
                    }
                }
            });
            Ok(Channel { to_gateway, from_gateway, closed })
        })
    }
    fn leave<'a>(&'a self, node: &'a str) -> BoxFuture<'a, Result<(), ()>> {
        Box::pin(async move {
            if node == "leave_hang" { return futures_util::future::pending().await; }
            if node == "leave_error" { return Err(()); }
            Ok(())
        })
    }
    fn file<'a>(&'a self, _: &'a str, id: &'a str) -> BoxFuture<'a, Option<FileBody>> {
        Box::pin(async move {
            if id == "hang" { return futures_util::future::pending().await; }
            let mime = match id {
                "image" => "image/png", "text" => "text/plain", "html" => "text/html",
                "svg" => "image/svg+xml", "pdf" => "application/pdf", "held" => "audio/ogg",
                "large" => "text/plain",
                _ if id.len() == 64 => "text/plain",
                _ => return None,
            };
            let reader: Box<dyn tokio::io::AsyncRead + Send + Unpin> = if id == "held" {
                let (reader, writer) = tokio::io::duplex(16);
                self.held.lock().unwrap().push(writer);
                Box::new(reader)
            } else if id == "large" {
                Box::new(TrackingReader { remaining: 150_000, maximum: self.read_max.clone() })
            } else { Box::new(&b"example"[..]) };
            Some(FileBody { name: "../unsafe \"name\".txt".into(), mime: mime.into(),
                length: if id == "large" { 150_000 } else { 7 }, reader })
        })
    }
}

struct Fixture {
    addr: std::net::SocketAddr,
    client: Arc<rustls::ClientConfig>,
    stop: watch::Sender<bool>,
    closed: watch::Sender<bool>,
    gate: watch::Sender<bool>,
    opens: Arc<AtomicUsize>,
    peak: Arc<AtomicUsize>,
    drops: Arc<AtomicUsize>,
    flood: Arc<AtomicBool>,
    flooded: Arc<AtomicUsize>,
    voice: Arc<AtomicBool>,
    received: Arc<AtomicUsize>,
    held: Arc<std::sync::Mutex<Vec<tokio::io::DuplexStream>>>,
    read_max: Arc<AtomicUsize>,
    closed_mode: Arc<AtomicUsize>,
    task: tokio::task::JoinHandle<()>,
}
impl Fixture {
    async fn new(enabled: bool) -> Self {
        Self::with_timeouts(enabled, DoorTimeouts::default()).await
    }
    async fn with_timeouts(enabled: bool, timeouts: DoorTimeouts) -> Self {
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
        let (closed, _) = watch::channel(false);
        let (gate, _) = watch::channel(true);
        let opens = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let drops = Arc::new(AtomicUsize::new(0));
        let flood = Arc::new(AtomicBool::new(false));
        let flooded = Arc::new(AtomicUsize::new(0));
        let voice = Arc::new(AtomicBool::new(false));
        let received = Arc::new(AtomicUsize::new(0));
        let held = Arc::new(std::sync::Mutex::new(Vec::new()));
        let read_max = Arc::new(AtomicUsize::new(0));
        let closed_mode = Arc::new(AtomicUsize::new(0));
        let mut config = PwaConfig::for_tests(addr, NAME).with_timeouts_for_tests(timeouts);
        if enabled {
            config = config.with_backend(Arc::new(Fake { closed: closed.clone(), gate: gate.clone(),
                opens: opens.clone(), active: Arc::new(AtomicUsize::new(0)), peak: peak.clone(),
                drops: drops.clone(), flood: flood.clone(), flooded: flooded.clone(),
                voice: voice.clone(), received: received.clone(), held: held.clone(),
                read_max: read_max.clone(), closed_mode: closed_mode.clone() }));
        }
        let task = tokio::spawn(serve(listener, Arc::new(server), config, rx));
        Self { addr, client: Arc::new(client), stop, closed, gate, opens, peak, drops, flood,
            flooded, voice, received, held, read_max, closed_mode, task }
    }
    fn origin(&self) -> String { format!("https://{NAME}:{}", self.addr.port()) }
    async fn request(&self, method: &str, path: &str, headers: &str, body: &str) -> String {
        let tcp = tokio::net::TcpStream::connect(self.addr).await.unwrap();
        let mut tls = TlsConnector::from(self.client.clone())
            .connect(NAME.try_into().unwrap(), tcp).await.unwrap();
        let request = format!("{method} {path} HTTP/1.1\r\nHost: {NAME}:{}\r\n\
            Connection: close\r\nContent-Length: {}\r\n{headers}\r\n{body}",
            self.addr.port(), body.len());
        tls.write_all(request.as_bytes()).await.unwrap();
        let mut bytes = Vec::new();
        tokio::time::timeout(Duration::from_secs(3), tls.read_to_end(&mut bytes))
            .await.unwrap().unwrap();
        String::from_utf8(bytes).unwrap()
    }
    async fn hold_file(&self) -> tokio_rustls::client::TlsStream<tokio::net::TcpStream> {
        self.hold_file_for("token_123").await
    }
    async fn hold_file_for(&self, token: &str)
        -> tokio_rustls::client::TlsStream<tokio::net::TcpStream> {
        let tcp = tokio::net::TcpStream::connect(self.addr).await.unwrap();
        let mut tls = TlsConnector::from(self.client.clone())
            .connect(NAME.try_into().unwrap(), tcp).await.unwrap();
        tls.write_all(format!("GET /api/file/held HTTP/1.1\r\nHost: {NAME}:{}\r\n\
            Cookie: {COOKIE}={token}\r\n\r\n", self.addr.port()).as_bytes()).await.unwrap();
        let mut head = Vec::new();
        tokio::time::timeout(Duration::from_secs(3), async {
            while !head.ends_with(b"\r\n\r\n") {
                let mut byte = [0; 1];
                assert_eq!(tls.read(&mut byte).await.unwrap(), 1);
                head.push(byte[0]);
            }
        }).await.unwrap();
        status(&String::from_utf8(head).unwrap(), 200);
        tls
    }
    async fn request_head(&self, headers: &str, body: &str) -> String {
        let tcp = tokio::net::TcpStream::connect(self.addr).await.unwrap();
        let mut tls = TlsConnector::from(self.client.clone())
            .connect(NAME.try_into().unwrap(), tcp).await.unwrap();
        tls.write_all(format!("GET /api/socket HTTP/1.1\r\nHost: {NAME}:{}\r\n\
            {headers}Content-Length: {}\r\n\r\n{body}", self.addr.port(), body.len())
            .as_bytes()).await.unwrap();
        let mut bytes = Vec::new();
        tokio::time::timeout(Duration::from_secs(3), async {
            while !bytes.ends_with(b"\r\n\r\n") {
                let mut byte = [0; 1];
                assert_eq!(tls.read(&mut byte).await.unwrap(), 1);
                bytes.push(byte[0]);
            }
        }).await.unwrap();
        String::from_utf8(bytes).unwrap()
    }
    async fn websocket(&self) -> tokio_tungstenite::WebSocketStream<
        tokio_rustls::client::TlsStream<tokio::net::TcpStream>> {
        use tokio_tungstenite::tungstenite::client::IntoClientRequest;
        let tcp = tokio::net::TcpStream::connect(self.addr).await.unwrap();
        let tls = TlsConnector::from(self.client.clone())
            .connect(NAME.try_into().unwrap(), tcp).await.unwrap();
        let mut request = format!("wss://{NAME}:{}/api/socket", self.addr.port())
            .into_client_request().unwrap();
        request.headers_mut().insert("origin", self.origin().parse().unwrap());
        request.headers_mut().insert("cookie", format!("{COOKIE}=token_123").parse().unwrap());
        request.headers_mut().insert("sec-websocket-protocol", "nova.pwa.1".parse().unwrap());
        tokio_tungstenite::client_async(request, tls).await.unwrap().0
    }
    async fn finish(self) {
        self.stop.send(true).unwrap();
        self.task.await.unwrap();
    }
}
fn status(response: &str, expected: u16) {
    assert!(response.starts_with(&format!("HTTP/1.1 {expected}")), "{response}");
}
fn header<'a>(response: &'a str, key: &str) -> Option<&'a str> {
    response.split("\r\n\r\n").next().unwrap().lines().skip(1).find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.eq_ignore_ascii_case(key).then_some(value.trim())
    })
}

#[tokio::test]
async fn pair_session_leave_and_refusals() {
    let fixture = Fixture::new(true).await;
    let origin = fixture.origin();
    let common = format!("Origin: {origin}\r\nContent-Type: application/json\r\n");
    let body = r#"{"code":"ok","name":"iPhone"}"#;
    let repeated = format!("{common}Cookie: {COOKIE}=a; {COOKIE}=b\r\n");
    status(&fixture.request("POST", "/api/pair", &repeated, body).await, 400);
    status(&fixture.request("POST", "/api/pair", "Content-Type: application/json\r\n", body)
        .await, 403);
    status(&fixture.request("POST", "/api/pair", "Origin: https://wrong\r\n\
        Content-Type: application/json\r\n", body).await, 403);
    status(&fixture.request("POST", "/api/pair", &common, "not-json").await, 400);
    status(&fixture.request("POST", "/api/pair", &common, &"x".repeat(1025)).await, 413);
    for (code, expected, message) in [("wrong", 403, "wrong_code"),
        ("expired", 403, "expired"), ("none", 403, "no_code"),
        ("many", 403, "too_many"), ("busy", 503, "busy")] {
        let result = fixture.request("POST", "/api/pair", &common,
            &format!("{{\"code\":\"{code}\",\"name\":\"Phone\"}}")).await;
        status(&result, expected);
        assert!(result.ends_with(&format!("{{\"error\":\"{message}\"}}")), "{result}");
    }
    let result = fixture.request("POST", "/api/pair", &common, body).await;
    status(&result, 200);
    assert_eq!(header(&result, "set-cookie"), Some(concat!(
        "__Host-nova-pwa=token_123; Secure; HttpOnly; SameSite=Strict; ",
        "Path=/; Max-Age=34560000")));
    let session = fixture.request("GET", "/api/session", "", "").await;
    status(&session, 200);
    assert!(session.ends_with("{\"paired\":false}"));
    let cookie = format!("Cookie: {COOKIE}=token_123\r\n");
    let session = fixture.request("GET", "/api/session", &cookie, "").await;
    status(&session, 200);
    assert!(session.ends_with("{\"paired\":true}"));
    assert_eq!(header(&session, "set-cookie"), header(&result, "set-cookie"));
    let duplicate = format!("Cookie: {COOKIE}=token_123; {COOKIE}=token_123\r\n");
    status(&fixture.request("GET", "/api/session", &duplicate, "").await, 400);
    status(&fixture.request("POST", "/api/leave", &cookie, "").await, 403);
    status(&fixture.request("POST", "/api/leave", &format!("Origin: {origin}\r\n"), "")
        .await, 401);
    let left = fixture.request("POST", "/api/leave",
        &format!("Origin: {origin}\r\n{cookie}"), "").await;
    status(&left, 200);
    assert_eq!(header(&left, "set-cookie"), Some(concat!(
        "__Host-nova-pwa=; Secure; HttpOnly; SameSite=Strict; Path=/; Max-Age=0")));
    status(&fixture.request("GET", "/api/unknown", "", "").await, 404);
    status(&fixture.request("GET", "/api/pair", "", "").await, 405);
    fixture.finish().await;
}

#[tokio::test]
async fn files_require_session_and_sanitize_types_and_names() {
    let fixture = Fixture::new(true).await;
    status(&fixture.request("GET", "/api/file/image", "", "").await, 401);
    let cookie = format!("Cookie: {COOKIE}=token_123\r\n");
    for (id, mime, disposition) in [("image", "image/png", "inline"),
        ("text", "text/plain; charset=utf-8", "inline"), ("pdf", "application/pdf", "inline"),
        ("html", "application/octet-stream", "attachment"),
        ("svg", "application/octet-stream", "attachment")] {
        let result = fixture.request("GET", &format!("/api/file/{id}"), &cookie, "").await;
        status(&result, 200);
        assert_eq!(header(&result, "content-type"), Some(mime));
        assert_eq!(header(&result, "content-length"), Some("7"));
        assert_eq!(header(&result, "cache-control"), Some("private, max-age=3600"));
        assert_eq!(header(&result, "x-content-type-options"), Some("nosniff"));
        assert_eq!(header(&result, "content-security-policy"),
            Some("default-src 'none'; frame-ancestors 'self'"));
        if let Some(frame) = header(&result, "x-frame-options") { assert_eq!(frame, "SAMEORIGIN"); }
        let name = header(&result, "content-disposition").unwrap();
        assert!(name.starts_with(disposition), "{name}");
        assert!(name.contains("filename*=UTF-8''"), "{name}");
        assert!(!name.contains('/') && !name.contains('\\'), "{name}");
        assert!(result.ends_with("example"));
    }
    for id in ["image", "pdf", "text"] {
        let downloaded = fixture.request("GET", &format!("/api/file/{id}?download=1"),
            &cookie, "").await;
        assert!(header(&downloaded, "content-disposition").unwrap().starts_with("attachment"));
    }
    status(&fixture.request("GET", "/api/file/missing", &cookie, "").await, 404);
    status(&fixture.request("GET", "/api/file/a.b", &cookie, "").await, 404);
    status(&fixture.request("GET", &format!("/api/file/{}", "a".repeat(64)), &cookie, "")
        .await, 200);
    status(&fixture.request("GET", &format!("/api/file/{}", "a".repeat(65)), &cookie, "")
        .await, 404);
    fixture.finish().await;
}

#[tokio::test]
async fn file_stream_is_bounded_and_limits_four_per_node() {
    let fixture = Fixture::with_timeouts(true, DoorTimeouts::for_tests()).await;
    let cookie = format!("Cookie: {COOKIE}=token_123\r\n");
    let large = fixture.request("GET", "/api/file/large", &cookie, "").await;
    status(&large, 200);
    assert_eq!(header(&large, "content-length"), Some("150000"));
    assert_eq!(large.split_once("\r\n\r\n").unwrap().1.len(), 150_000);
    assert_eq!(fixture.read_max.load(Ordering::SeqCst), 64 * 1024);
    let mut streams = Vec::new();
    for _ in 0..4 { streams.push(fixture.hold_file().await); }
    let busy = fixture.request("GET", "/api/file/held", &cookie, "").await;
    status(&busy, 503);
    assert_eq!(header(&busy, "retry-after"), Some("1"));
    let other_node = fixture.hold_file_for("token_456").await;
    let mut writer = fixture.held.lock().unwrap().remove(0);
    writer.write_all(b"example").await.unwrap();
    let mut body = [0; 7];
    tokio::time::timeout(Duration::from_secs(3), streams[0].read_exact(&mut body))
        .await.unwrap().unwrap();
    assert_eq!(&body, b"example");
    let fifth = fixture.hold_file().await;
    drop(fifth);
    drop(other_node);
    drop(streams);
    fixture.finish().await;
}

#[tokio::test]
async fn idle_file_releases_slot_and_slow_backend_is_busy() {
    let timeouts = DoorTimeouts::for_tests().with_file_idle_for_tests(Duration::from_millis(300));
    let fixture = Fixture::with_timeouts(true, timeouts).await;
    let mut streams = Vec::new();
    for _ in 0..4 { streams.push(fixture.hold_file().await); }
    tokio::time::sleep(Duration::from_millis(500)).await;
    let another = fixture.hold_file().await;
    let cookie = format!("Cookie: {COOKIE}=token_123\r\n");
    let result = fixture.request("GET", "/api/file/hang", &cookie, "").await;
    status(&result, 503);
    assert_eq!(header(&result, "retry-after"), Some("1"));
    drop(another);
    drop(streams);
    fixture.finish().await;
}

#[tokio::test]
async fn failed_resolution_is_busy_on_all_routes() {
    let fixture = Fixture::with_timeouts(true, DoorTimeouts::for_tests()).await;
    let headers = format!("Origin: {}\r\nCookie: {COOKIE}=resolve_error\r\n", fixture.origin());
    for (method, path) in [("GET", "/api/session"), ("POST", "/api/leave"),
        ("GET", "/api/file/image"), ("GET", "/api/socket")] {
        let response = fixture.request(method, path, &headers, "").await;
        status(&response, 503);
        assert!(!response.to_ascii_lowercase().contains("set-cookie:"));
    }
    fixture.finish().await;
}

#[tokio::test]
async fn leave_backend_timeout_is_busy_and_keeps_cookie() {
    let fixture = Fixture::with_timeouts(true, DoorTimeouts::for_tests()).await;
    let headers = format!("Origin: {}\r\nCookie: {COOKIE}=leave_hang\r\n", fixture.origin());
    let response = tokio::time::timeout(Duration::from_secs(3),
        fixture.request("POST", "/api/leave", &headers, "")).await.expect("leave hung");
    status(&response, 503);
    assert!(!response.to_ascii_lowercase().contains("set-cookie:"));
    let headers = format!("Origin: {}\r\nCookie: {COOKIE}=leave_error\r\n", fixture.origin());
    let response = fixture.request("POST", "/api/leave", &headers, "").await;
    status(&response, 503);
    assert!(!response.to_ascii_lowercase().contains("set-cookie:"));
    fixture.finish().await;
}

#[tokio::test]
async fn backend_timeouts_are_busy_and_release_pair_slot() {
    let fixture = Fixture::with_timeouts(true, DoorTimeouts::for_tests()).await;
    let headers = format!("Origin: {}\r\nContent-Type: application/json\r\n", fixture.origin());
    let result = tokio::time::timeout(Duration::from_secs(3), fixture.request("POST", "/api/pair",
        &headers, r#"{"code":"hang","name":"phone"}"#)).await.unwrap();
    status(&result, 503);
    assert!(result.ends_with("{\"error\":\"busy\"}"));
    status(&fixture.request("POST", "/api/pair", &headers,
        r#"{"code":"ok","name":"phone"}"#).await, 200);
    let result = tokio::time::timeout(Duration::from_secs(3), fixture.request("GET", "/api/session",
        &format!("Cookie: {COOKIE}=hang\r\n"), "")).await.unwrap();
    status(&result, 503);
    fixture.gate.send_replace(false);
    let basic = format!("Origin: {}\r\nCookie: {COOKIE}=token_123\r\n\
        Connection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\n\
        Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
        Sec-WebSocket-Protocol: nova.pwa.1\r\n", fixture.origin());
    let result = tokio::time::timeout(Duration::from_secs(3), fixture.request_head(&basic, ""))
        .await.unwrap();
    status(&result, 503);
    fixture.gate.send_replace(true);
    let _socket = fixture.websocket().await;
    fixture.finish().await;
}

#[tokio::test]
async fn malformed_chunked_body_is_bad_request() {
    let fixture = Fixture::new(true).await;
    let tcp = tokio::net::TcpStream::connect(fixture.addr).await.unwrap();
    let mut tls = TlsConnector::from(fixture.client.clone())
        .connect(NAME.try_into().unwrap(), tcp).await.unwrap();
    tls.write_all(format!("POST /api/pair HTTP/1.1\r\nHost: {NAME}:{}\r\nOrigin: {}\r\n\
        Content-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\
        \r\nZ\r\ninvalid\r\n", fixture.addr.port(), fixture.origin()).as_bytes()).await.unwrap();
    let mut reply = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(3), tls.read_to_end(&mut reply)).await.unwrap();
    status(&String::from_utf8(reply).unwrap(), 400);
    fixture.finish().await;
}

#[tokio::test]
async fn slow_pair_body_times_out_without_blocking_others() {
    let fixture = Fixture::with_timeouts(true, DoorTimeouts::for_tests()).await;
    let tcp = tokio::net::TcpStream::connect(fixture.addr).await.unwrap();
    let mut tls = TlsConnector::from(fixture.client.clone())
        .connect(NAME.try_into().unwrap(), tcp).await.unwrap();
    tls.write_all(format!("POST /api/pair HTTP/1.1\r\nHost: {NAME}:{}\r\n\
        Origin: {}\r\nContent-Type: application/json\r\nContent-Length: 100\r\n\
        Connection: close\r\n\r\n{{", fixture.addr.port(), fixture.origin()).as_bytes())
        .await.unwrap();
    let headers = format!("Origin: {}\r\nContent-Type: application/json\r\n", fixture.origin());
    let other = fixture.request("POST", "/api/pair", &headers,
        r#"{"code":"ok","name":"phone"}"#).await;
    status(&other, 200);
    let mut reply = Vec::new();
    tokio::time::timeout(Duration::from_secs(2), tls.read_to_end(&mut reply)).await.unwrap()
        .unwrap();
    status(&String::from_utf8(reply).unwrap(), 408);
    fixture.finish().await;
}

#[tokio::test]
async fn pairing_is_never_concurrent() {
    let fixture = Fixture::new(true).await;
    let common = format!("Origin: {}\r\nContent-Type: application/json\r\n", fixture.origin());
    let results = futures_util::future::join_all((0..10).map(|_| fixture.request(
        "POST", "/api/pair", &common, r#"{"code":"concurrent","name":"phone"}"#))).await;
    assert!(results.iter().all(|value| value.starts_with("HTTP/1.1 200")
        || value.starts_with("HTTP/1.1 503")));
    assert_eq!(fixture.peak.load(Ordering::SeqCst), 1);
    fixture.finish().await;
}

#[tokio::test]
async fn silent_socket_closes_and_pongs_keep_another_alive() {
    use tokio_tungstenite::tungstenite::Message;
    let timeouts = DoorTimeouts::for_tests();
    let fixture = Fixture::with_timeouts(true, timeouts).await;
    let mut silent = fixture.websocket().await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let ended = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            match silent.next().await {
                Some(Ok(Message::Ping(_))) => (),
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                _ => panic!("unexpected message"),
            }
        }
    }).await;
    assert!(ended.is_ok(), "silent socket remained open");
    let mut responsive = fixture.websocket().await;
    for _ in 0..6 {
        let message = tokio::time::timeout(Duration::from_secs(1), responsive.next()).await
            .unwrap().unwrap().unwrap();
        let Message::Ping(payload) = message else { panic!("expected ping") };
        responsive.send(Message::Pong(payload)).await.unwrap();
    }
    responsive.send(Message::Text("alive".into())).await.unwrap();
    let message = tokio::time::timeout(Duration::from_secs(1), responsive.next()).await
        .unwrap().unwrap().unwrap();
    assert_eq!(message, Message::Text("alive".into()));
    fixture.finish().await;
}

#[tokio::test]
async fn websocket_refusals_do_not_open_backend() {
    let fixture = Fixture::new(true).await;
    let handshake = concat!("Connection: Upgrade\r\nUpgrade: websocket\r\n",
        "Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n");
    let cookie = format!("Cookie: {COOKIE}=token_123\r\n");
    let origin = format!("Origin: {}\r\n", fixture.origin());
    let protocol = "Sec-WebSocket-Protocol: nova.pwa.1\r\n";
    status(&fixture.request("GET", "/api/socket", &format!("{handshake}{cookie}{protocol}"), "")
        .await, 403);
    status(&fixture.request("GET", "/api/socket", &format!("{handshake}{origin}{protocol}"), "")
        .await, 401);
    let duplicate = format!("Cookie: {COOKIE}=token_123; {COOKIE}=token_123\r\n");
    status(&fixture.request("GET", "/api/socket",
        &format!("{handshake}{origin}{duplicate}{protocol}"), "").await, 400);
    status(&fixture.request("GET", "/api/socket", &format!("{handshake}{origin}{cookie}\
        Sec-WebSocket-Protocol: wrong\r\n"), "").await, 400);
    let basic = format!("{origin}{cookie}{protocol}Connection: Upgrade\r\nUpgrade: websocket\r\n");
    let key = "Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n";
    status(&fixture.request_head(&format!("{basic}Sec-WebSocket-Version: 13\r\n"), "").await,
        400);
    status(&fixture.request_head(&format!("{basic}{key}Sec-WebSocket-Version: 12\r\n"), "")
        .await, 400);
    status(&fixture.request_head(&format!("{basic}{key}Sec-WebSocket-Version: 13\r\n"), "x")
        .await, 400);
    status(&fixture.request_head(&format!("{basic}{key}Sec-WebSocket-Version: 13\r\n{origin}"),
        "").await, 403);
    let duplicate_host = format!("{basic}{key}Sec-WebSocket-Version: 13\r\nHost: other\r\n");
    let response = fixture.request_head(&duplicate_host, "").await;
    assert!(response.starts_with("HTTP/1.1 400") || response.starts_with("HTTP/1.1 421"),
        "{response}");
    assert_eq!(fixture.opens.load(Ordering::SeqCst), 0);
    fixture.finish().await;
}

async fn raw_frame(socket: &mut tokio_tungstenite::WebSocketStream<
    tokio_rustls::client::TlsStream<tokio::net::TcpStream>>, opcode: u8, size: usize) {
    let mut frame = vec![opcode];
    if size <= 125 { frame.push(0x80 | size as u8); }
    else if size <= 65535 {
        frame.push(0xfe);
        frame.extend_from_slice(&(size as u16).to_be_bytes());
    } else {
        frame.push(0xff);
        frame.extend_from_slice(&(size as u64).to_be_bytes());
    }
    frame.extend_from_slice(&[1, 2, 3, 4]);
    frame.extend((0..size).map(|i| b'x' ^ [1, 2, 3, 4][i % 4]));
    socket.get_mut().write_all(&frame).await.unwrap();
}

#[tokio::test]
async fn message_limit_applies_to_whole_and_fragmented_frames() {
    use tokio_tungstenite::tungstenite::Message;
    let fixture = Fixture::new(true).await;
    for binary in [false, true] {
        let mut socket = fixture.websocket().await;
        let data = vec![b'x'; 1024 * 1024];
        let message = if binary { Message::Binary(data.into()) }
            else { Message::Text(String::from_utf8(data).unwrap().into()) };
        socket.send(message.clone()).await.unwrap();
        assert_eq!(socket.next().await.unwrap().unwrap(), message);
        let data = vec![b'x'; 1024 * 1024 + 1];
        let message = if binary { Message::Binary(data.into()) }
            else { Message::Text(String::from_utf8(data).unwrap().into()) };
        socket.send(message).await.unwrap();
        let result = tokio::time::timeout(Duration::from_secs(3), socket.next()).await.unwrap();
        assert!(matches!(result, Some(Ok(Message::Close(_))) | Some(Err(_)) | None));
    }
    for opcode in [0x01, 0x02] {
        let mut fragmented = fixture.websocket().await;
        raw_frame(&mut fragmented, opcode, 512 * 1024).await;
        raw_frame(&mut fragmented, 0x80, 512 * 1024).await;
        let reply = fragmented.next().await.unwrap().unwrap();
        match reply {
            Message::Binary(bytes) => assert_eq!(bytes.len(), 1024 * 1024),
            Message::Text(text) => assert_eq!(text.len(), 1024 * 1024),
            _ => panic!("expected reassembled message"),
        }
        raw_frame(&mut fragmented, opcode, 512 * 1024).await;
        raw_frame(&mut fragmented, 0x80, 512 * 1024 + 1).await;
        let result = tokio::time::timeout(Duration::from_secs(3), fragmented.next()).await.unwrap();
        assert!(matches!(result, Some(Ok(Message::Close(_))) | Some(Err(_)) | None));
    }
    for opcode in [0xc2, 0xa2, 0x92] {
        let mut socket = fixture.websocket().await;
        raw_frame(&mut socket, opcode, 1).await;
        let result = tokio::time::timeout(Duration::from_secs(3), socket.next()).await.unwrap();
        assert!(matches!(result, Some(Ok(Message::Close(_))) | Some(Err(_)) | None));
    }
    fixture.finish().await;
}

#[tokio::test]
async fn closed_before_or_during_open_drops_channels() {
    use tokio_tungstenite::tungstenite::Message;
    for during in [false, true] {
        let fixture = Fixture::new(true).await;
        if during { fixture.gate.send_replace(false); }
        else { fixture.closed.send_replace(true); }
        let mut socket = {
            let opening = fixture.websocket();
            tokio::pin!(opening);
            if during {
                tokio::select! {
                    _ = &mut opening => panic!("open should wait"),
                    _ = async {
                        while fixture.opens.load(Ordering::SeqCst) == 0 {
                            tokio::time::sleep(Duration::from_millis(10)).await;
                        }
                    } => (),
                }
                fixture.closed.send_replace(true);
                fixture.gate.send_replace(true);
            }
            opening.await
        };
        let result = tokio::time::timeout(Duration::from_secs(2), socket.next()).await.unwrap();
        assert!(matches!(result, Some(Ok(Message::Close(Some(frame))))
            if u16::from(frame.code) == 4001));
        tokio::time::timeout(Duration::from_secs(2), async {
            while fixture.drops.load(Ordering::SeqCst) == 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.unwrap();
        fixture.finish().await;
    }
}

#[tokio::test]
async fn slow_reader_drops_channel_and_releases_connection_slot() {
    let timeouts = DoorTimeouts::for_tests().with_silence_for_tests(Duration::from_secs(10))
        .with_slow_for_tests(Duration::from_secs(4));
    let fixture = Fixture::with_timeouts(true, timeouts).await;
    fixture.flood.store(true, Ordering::SeqCst);
    let _slow = fixture.websocket().await;
    fixture.flood.store(false, Ordering::SeqCst);
    let mut held = Vec::new();
    for _ in 0..14 { held.push(tokio::net::TcpStream::connect(fixture.addr).await.unwrap()); }
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(fixture.drops.load(Ordering::SeqCst), 0);
    let page = fixture.request("GET", "/", "", "").await;
    status(&page, 200);
    assert_eq!(fixture.drops.load(Ordering::SeqCst), 0);
    let started = tokio::time::Instant::now();
    tokio::time::timeout(Duration::from_secs(8), async {
        while fixture.drops.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }).await.expect("slow reader retained its backend channel");
    assert!(started.elapsed() < Duration::from_secs(8));
    tokio::time::sleep(Duration::from_secs(1)).await;
    held.push(tokio::net::TcpStream::connect(fixture.addr).await.unwrap());
    tokio::time::sleep(Duration::from_secs(1)).await;
    status(&fixture.request("GET", "/", "", "").await, 200);
    drop(held);
    fixture.finish().await;
}

#[tokio::test]
async fn replacement_interrupts_a_blocked_writer() {
    use tokio_tungstenite::tungstenite::Message;
    let timeouts = DoorTimeouts::for_tests().with_silence_for_tests(Duration::from_secs(10))
        .with_slow_for_tests(Duration::from_secs(4));
    let fixture = Fixture::with_timeouts(true, timeouts).await;
    fixture.flood.store(true, Ordering::SeqCst);
    let _old = fixture.websocket().await;
    fixture.flood.store(false, Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(2), async {
        while fixture.flooded.load(Ordering::SeqCst) < 9 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }).await.unwrap();
    tokio::time::sleep(Duration::from_secs(1)).await;
    let count = fixture.flooded.load(Ordering::SeqCst);
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(fixture.flooded.load(Ordering::SeqCst), count,
        "old writer did not reach backpressure");
    assert_eq!(fixture.drops.load(Ordering::SeqCst), 0);
    let mut new = fixture.websocket().await;
    tokio::time::timeout(Duration::from_secs(3), async {
        while fixture.drops.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.expect("old channel not dropped");
    new.send(Message::Text("new".into())).await.unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            match new.next().await.unwrap().unwrap() {
                Message::Text(text) => { assert_eq!(text, "new"); break; }
                Message::Ping(bytes) => new.send(Message::Pong(bytes)).await.unwrap(),
                other => panic!("unexpected message: {other:?}"),
            }
        }
    }).await.unwrap();
    fixture.finish().await;
}

#[tokio::test]
async fn reset_drops_backend_channel() {
    let fixture = Fixture::new(true).await;
    let socket = fixture.websocket().await;
    socket.get_ref().get_ref().0.set_linger(Some(Duration::ZERO)).unwrap();
    drop(socket);
    tokio::time::timeout(Duration::from_secs(2), async {
        while fixture.drops.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    fixture.finish().await;
}

#[tokio::test]
async fn concurrent_replacements_leave_one_and_drop_other_channels() {
    use tokio_tungstenite::tungstenite::Message;
    let fixture = Fixture::new(true).await;
    let sockets = futures_util::future::join_all((0..10).map(|_| fixture.websocket())).await;
    tokio::time::timeout(Duration::from_secs(3), async {
        while fixture.drops.load(Ordering::SeqCst) < 9 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    let mut alive = 0;
    for mut socket in sockets {
        match tokio::time::timeout(Duration::from_millis(100), socket.next()).await {
            Err(_) => alive += 1,
            Ok(Some(Ok(Message::Close(Some(frame))))) => assert_eq!(u16::from(frame.code), 4000),
            other => panic!("unexpected socket result: {other:?}"),
        }
    }
    assert_eq!(alive, 1);
    fixture.finish().await;
}

#[tokio::test]
async fn continuous_gateway_output_does_not_starve_client_messages() {
    use tokio_tungstenite::tungstenite::Message;
    let fixture = Fixture::with_timeouts(true, DoorTimeouts::for_tests()).await;
    fixture.voice.store(true, Ordering::SeqCst);
    let mut socket = fixture.websocket().await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
    let mut index = 0;
    while tokio::time::Instant::now() < deadline {
        index += 1;
        socket.send(Message::Text("voice".into())).await.unwrap();
        tokio::time::timeout(Duration::from_millis(200), async {
            loop {
                if fixture.received.load(Ordering::SeqCst) >= index { break; }
                match socket.next().await {
                    Some(Ok(Message::Ping(payload))) => {
                        socket.send(Message::Pong(payload)).await.unwrap();
                    }
                    Some(Ok(Message::Binary(_))) => (),
                    other => panic!("socket closed: {other:?}"),
                }
            }
        }).await.expect("client message was starved");
    }
    fixture.finish().await;
}

#[tokio::test]
async fn client_close_receives_clean_handshake() {
    use tokio_tungstenite::tungstenite::Message;
    let fixture = Fixture::new(true).await;
    let mut socket = fixture.websocket().await;
    socket.send(Message::Close(None)).await.unwrap();
    let reply = tokio::time::timeout(Duration::from_secs(2), socket.next()).await.unwrap();
    assert!(matches!(reply, Some(Ok(Message::Close(_)))), "{reply:?}");
    let end = tokio::time::timeout(Duration::from_secs(2), socket.next()).await.unwrap();
    assert!(end.is_none(), "close handshake did not finish cleanly: {end:?}");
    fixture.finish().await;
}

#[tokio::test]
async fn dropped_revocation_sender_is_not_revocation() {
    use tokio_tungstenite::tungstenite::Message;
    let fixture = Fixture::new(true).await;
    fixture.closed_mode.store(1, Ordering::SeqCst);
    let mut socket = fixture.websocket().await;
    socket.send(Message::Text("still paired".into())).await.unwrap();
    let result = tokio::time::timeout(Duration::from_secs(2), socket.next()).await.unwrap();
    assert!(matches!(result, Some(Ok(Message::Text(text))) if text == "still paired"));
    fixture.finish().await;
}

#[tokio::test]
async fn dropped_sender_and_gateway_end_are_not_revocation() {
    use tokio_tungstenite::tungstenite::Message;
    let fixture = Fixture::new(true).await;
    fixture.closed_mode.store(3, Ordering::SeqCst);
    let mut socket = fixture.websocket().await;
    let result = tokio::time::timeout(Duration::from_secs(2), socket.next()).await.unwrap();
    assert!(matches!(result, Some(Ok(Message::Close(Some(ref frame))))
        if u16::from(frame.code) == 1001), "{result:?}");
    fixture.finish().await;
}

#[tokio::test]
async fn true_revocation_wins_when_all_channels_close() {
    use tokio_tungstenite::tungstenite::Message;
    let fixture = Fixture::new(true).await;
    fixture.closed_mode.store(2, Ordering::SeqCst);
    for _ in 0..50 {
        let mut socket = fixture.websocket().await;
        let result = tokio::time::timeout(Duration::from_secs(2), socket.next()).await.unwrap();
        assert!(matches!(result, Some(Ok(Message::Close(Some(ref frame))))
            if u16::from(frame.code) == 4001), "{result:?}");
    }
    fixture.finish().await;
}

#[tokio::test]
async fn websocket_echo_replacement_revocation_and_stop() {
    use tokio_tungstenite::tungstenite::Message;
    let fixture = Fixture::new(true).await;
    let mut first = fixture.websocket().await;
    first.send(Message::Text("hello".into())).await.unwrap();
    assert_eq!(first.next().await.unwrap().unwrap(), Message::Text("hello".into()));
    first.send(Message::Binary(vec![1, 2, 3].into())).await.unwrap();
    assert_eq!(first.next().await.unwrap().unwrap(), Message::Binary(vec![1, 2, 3].into()));
    let mut second = fixture.websocket().await;
    let close = tokio::time::timeout(Duration::from_secs(2), first.next()).await.unwrap();
    assert!(matches!(close, Some(Ok(Message::Close(Some(frame))))
        if u16::from(frame.code) == 4000));
    fixture.closed.send(true).unwrap();
    let close = tokio::time::timeout(Duration::from_secs(2), second.next()).await.unwrap();
    assert!(matches!(close, Some(Ok(Message::Close(Some(frame))))
        if u16::from(frame.code) == 4001));
    fixture.finish().await;
}

#[tokio::test]
async fn stop_closes_upgraded_socket() {
    use tokio_tungstenite::tungstenite::Message;
    let fixture = Fixture::new(true).await;
    let mut socket = fixture.websocket().await;
    fixture.stop.send(true).unwrap();
    let close = tokio::time::timeout(Duration::from_secs(2), socket.next()).await.unwrap();
    assert!(matches!(close, Some(Ok(Message::Close(_))) | None | Some(Err(_))));
    tokio::time::timeout(Duration::from_secs(2), fixture.task).await.unwrap().unwrap();
}

#[tokio::test]
async fn without_backend_api_is_not_found() {
    let fixture = Fixture::new(false).await;
    status(&fixture.request("POST", "/api/pair", "", "{}").await, 404);
    fixture.finish().await;
}
