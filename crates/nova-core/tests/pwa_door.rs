use std::{sync::{Arc, atomic::{AtomicUsize, Ordering}}, time::Duration};
use futures_util::{future::BoxFuture, SinkExt, StreamExt};
use nova_core::daemon::pwa::{serve, Backend, Channel, Frame, PwaConfig, PairRefusal, Session};
use tokio::{io::{AsyncReadExt, AsyncWriteExt}, net::TcpListener, sync::watch};
use tokio_rustls::{rustls, TlsConnector};

const NAME: &str = "nova.example.ts.net";
const COOKIE: &str = "__Host-nova-pwa";

struct Fake { closed: watch::Sender<bool>, opens: Arc<AtomicUsize> }
impl Backend for Fake {
    fn pair<'a>(&'a self, code: &'a str, _: &'a str)
        -> BoxFuture<'a, Result<String, PairRefusal>> {
        Box::pin(async move { match code {
            "ok" => Ok("token_123".into()), "expired" => Err(PairRefusal::Expired),
            "none" => Err(PairRefusal::NoCode), "many" => Err(PairRefusal::TooMany),
            "busy" => Err(PairRefusal::Busy), _ => Err(PairRefusal::WrongCode),
        } })
    }
    fn resolve<'a>(&'a self, token: &'a str) -> BoxFuture<'a, Option<Session>> {
        Box::pin(async move { (token == "token_123").then(|| Session {
            node_id: "node".into(), renewed: true,
        }) })
    }
    fn open<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<Channel, ()>> {
        Box::pin(async move {
            self.opens.fetch_add(1, Ordering::SeqCst);
            let (to_gateway, mut incoming) = tokio::sync::mpsc::channel(8);
            let (outgoing, from_gateway) = tokio::sync::mpsc::channel(8);
            tokio::spawn(async move {
                while let Some(frame) = incoming.recv().await {
                    if outgoing.send(frame).await.is_err() { break; }
                }
            });
            Ok(Channel { to_gateway, from_gateway, closed: self.closed.subscribe() })
        })
    }
    fn leave<'a>(&'a self, _: &'a str) -> BoxFuture<'a, ()> { Box::pin(async {}) }
}

struct Fixture {
    addr: std::net::SocketAddr,
    client: Arc<rustls::ClientConfig>,
    stop: watch::Sender<bool>,
    closed: watch::Sender<bool>,
    opens: Arc<AtomicUsize>,
    task: tokio::task::JoinHandle<()>,
}
impl Fixture {
    async fn new(enabled: bool) -> Self {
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
        let opens = Arc::new(AtomicUsize::new(0));
        let mut config = PwaConfig::for_tests(addr, NAME);
        if enabled {
            config = config.with_backend(Arc::new(Fake { closed: closed.clone(),
                opens: opens.clone() }));
        }
        let task = tokio::spawn(serve(listener, Arc::new(server), config, rx));
        Self { addr, client: Arc::new(client), stop, closed, opens, task }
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
    assert_eq!(fixture.opens.load(Ordering::SeqCst), 0);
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
