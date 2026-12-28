#![cfg(target_os = "linux")]
use std::{net::SocketAddr, sync::Arc, time::Duration};
use futures_util::{SinkExt, StreamExt};
use nova_core::daemon::{init, pwa::{PwaCertStore, PwaConfig}, serve::{self, Config,
    AnnouncementConfig, ServeHandle}};
use tokio::{io::{AsyncReadExt, AsyncWriteExt}, net::TcpListener};
use tokio_rustls::{rustls, TlsConnector};
use tokio_tungstenite::{tungstenite::{client::IntoClientRequest, Message}, WebSocketStream};

const NAME: &str = "nova.example.ts.net";
type Socket = WebSocketStream<tokio_rustls::client::TlsStream<tokio::net::TcpStream>>;

struct Fixture {
    _tmp: tempfile::TempDir,
    state: std::path::PathBuf,
    addr: SocketAddr,
    client: Arc<rustls::ClientConfig>,
    core: ServeHandle,
}
impl Fixture {
    async fn new() -> Self { Self::new_with_listen("127.0.0.1:0").await }

    async fn new_with_listen(listen: &str) -> Self {
        Self::new_with_names(listen, &["127.0.0.1".into()]).await
    }

    async fn new_with_names(listen: &str, names: &[String]) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let state = tmp.path().join("core");
        let now = chrono::Utc::now().timestamp();
        init::init(&state, names, now).unwrap();
        let key = rcgen::KeyPair::generate().unwrap();
        let cert = rcgen::CertificateParams::new(vec![NAME.to_owned()]).unwrap()
            .self_signed(&key).unwrap();
        let store = PwaCertStore::new(state.join("pwa"), NAME).unwrap();
        store.replace(format!("{}{}", cert.pem(), key.serialize_pem()).as_bytes(), now).unwrap();
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut roots = rustls::RootCertStore::empty();
        roots.add(cert.der().clone()).unwrap();
        let client = Arc::new(rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions().unwrap().with_root_certificates(roots)
            .with_no_client_auth());
        let reserved = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = reserved.local_addr().unwrap();
        drop(reserved);
        let listen = listen.parse().unwrap();
        let core = serve::start_with_pwa(Config { state_dir: state.clone(), listen }, vec![listen],
            None, AnnouncementConfig::default(), None,
            Ok(Some(PwaConfig::for_tests(addr, NAME)))).await.unwrap();
        Self { _tmp: tmp, state, addr, client, core }
    }
    fn origin(&self) -> String { format!("https://{NAME}:{}", self.addr.port()) }
    async fn connect(&self) -> tokio_rustls::client::TlsStream<tokio::net::TcpStream> {
        let tcp = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if let Ok(tcp) = tokio::net::TcpStream::connect(self.addr).await { break tcp; }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }).await.unwrap();
        TlsConnector::from(self.client.clone()).connect(NAME.try_into().unwrap(), tcp)
            .await.unwrap()
    }
    async fn request(&self, method: &str, path: &str, headers: &str, body: &str) -> String {
        let mut tls = self.connect().await;
        let request = format!("{method} {path} HTTP/1.1\r\nHost: {NAME}:{}\r\n\
            Connection: close\r\nContent-Length: {}\r\n{headers}\r\n{body}",
            self.addr.port(), body.len());
        tls.write_all(request.as_bytes()).await.unwrap();
        let mut bytes = Vec::new();
        tokio::time::timeout(Duration::from_secs(3), tls.read_to_end(&mut bytes))
            .await.unwrap().unwrap();
        String::from_utf8(bytes).unwrap()
    }
    async fn pair(&self) -> String { self.pair_named("phone").await }
    async fn pair_named(&self, name: &str) -> String {
        let code = self.core.pwa_code().expect("PWA code");
        let body = serde_json::json!({"code":code,"name":name}).to_string();
        let response = self.request("POST", "/api/pair", &format!(
            "Origin: {}\r\nContent-Type: application/json\r\n", self.origin()), &body).await;
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        let cookie = response.lines().find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("set-cookie").then_some(value.trim())
        }).unwrap();
        cookie.split(';').next().unwrap().to_owned()
    }
    fn node(&self, cookie: &str) -> String {
        use sha2::{Digest, Sha256};
        let token = cookie.split_once('=').unwrap().1;
        let hash: [u8; 32] = Sha256::digest(token.as_bytes()).into();
        nova_core::storage::Store::open(self.state.join("core.db")).unwrap()
            .find_pwa_session(&hash).unwrap().unwrap().0
    }
    async fn operator(&self, value: serde_json::Value) -> serde_json::Value {
        use tokio::io::AsyncBufReadExt;
        let mut stream = tokio::net::UnixStream::connect(
            self.state.join("operator.sock")).await.unwrap();
        stream.write_all(format!("{value}\n").as_bytes()).await.unwrap();
        let mut line = String::new();
        tokio::io::BufReader::new(stream).read_line(&mut line).await.unwrap();
        serde_json::from_str(&line).unwrap()
    }
    async fn online(&self, id: &str) {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let store = nova_core::storage::Store::open(self.state.join("core.db")).unwrap();
                if store.get_node(id).unwrap().status == nova_core::storage::NodeStatus::Online {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }).await.unwrap();
    }
    async fn websocket(&self, cookie: &str) -> Socket {
        let tls = self.connect().await;
        let mut request = format!("wss://{NAME}:{}/api/socket", self.addr.port())
            .into_client_request().unwrap();
        request.headers_mut().insert("origin", self.origin().parse().unwrap());
        request.headers_mut().insert("cookie", cookie.parse().unwrap());
        request.headers_mut().insert("sec-websocket-protocol", "nova.pwa.1".parse().unwrap());
        tokio_tungstenite::client_async(request, tls).await.unwrap().0
    }
    async fn finish(self) { self.core.shutdown().await; }
}
async fn next_json(socket: &mut Socket) -> serde_json::Value {
    let message = tokio::time::timeout(Duration::from_secs(3), socket.next())
        .await.unwrap().unwrap().unwrap();
    let Message::Text(text) = message else { panic!("expected text"); };
    serde_json::from_str(&text).unwrap()
}

async fn next_ready(socket: &mut Socket) -> serde_json::Value {
    let pairing = next_json(socket).await;
    assert_eq!(pairing["event"], "pairing");
    assert_eq!(pairing["payload"]["active"], false);
    next_json(socket).await
}

async fn command(socket: &mut Socket, id: u64, name: &str, args: serde_json::Value)
    -> serde_json::Value {
    socket.send(Message::Text(serde_json::json!({"id":id,"cmd":name,"args":args})
        .to_string().into())).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let message = next_json(socket).await;
            if message["id"] == id { break message; }
        }
    }).await.unwrap()
}

#[tokio::test]
async fn received_file_is_available_only_to_its_live_session() {
    let fixture = Fixture::new().await;
    let cookie = fixture.pair().await;
    let node = fixture.node(&cookie);
    let mut socket = fixture.websocket(&cookie).await;
    assert_eq!(next_ready(&mut socket).await["event"], "ready");
    std::fs::write(fixture.state.join("pwa/files").join(&node).join("test.pdf"), b"pdf bytes")
        .unwrap();
    let list = command(&mut socket, 1, "files_received", serde_json::json!({})).await;
    let file = list["ok"].as_array().unwrap().iter()
        .find(|file| file["name"] == "test.pdf").unwrap();
    let id = file["path"].as_str().unwrap();
    let path = format!("/api/file/{id}");
    let headers = format!("Cookie: {cookie}\r\n");
    let response = fixture.request("GET", &path, &headers, "").await;
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(response.ends_with("pdf bytes"));
    assert!(response.contains("content-type: application/pdf"));
    assert!(response.contains("content-disposition: inline"));
    assert!(response.contains(
        "content-security-policy: default-src 'none'; frame-ancestors 'self'"));
    assert!(response.contains("x-content-type-options: nosniff"));
    let downloaded = fixture.request("GET", &format!("{path}?download=1"), &headers, "").await;
    assert!(downloaded.contains("content-disposition: attachment"));
    let other = fixture.pair().await;
    let mut other_socket = fixture.websocket(&other).await;
    assert_eq!(next_ready(&mut other_socket).await["event"], "ready");
    let response = fixture.request("GET", &path, &format!("Cookie: {other}\r\n"), "").await;
    assert!(response.starts_with("HTTP/1.1 404"), "{response}");
    drop(socket);
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let response = fixture.request("GET", &path, &headers, "").await;
            if response.starts_with("HTTP/1.1 404") { break; }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }).await.expect("ended session still serves files");
    drop(other_socket);
    fixture.finish().await;
}

#[tokio::test]
async fn push_key_and_invalid_subscription_use_real_gateway() {
    let fixture = Fixture::new().await;
    let cookie = fixture.pair().await;
    let node = fixture.node(&cookie);
    let mut socket = fixture.websocket(&cookie).await;
    assert_eq!(next_ready(&mut socket).await["event"], "ready");
    let key = command(&mut socket, 1, "push_key", serde_json::json!({})).await;
    assert!(key["ok"].as_str().is_some_and(|key| !key.is_empty()), "{key}");
    let invalid = command(&mut socket, 2, "push_subscribe",
        serde_json::json!({"subscription":{}})).await;
    assert_eq!(invalid["err"], "Los datos de los avisos no son válidos.");
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
    let private = aws_lc_rs::agreement::PrivateKey::generate(&aws_lc_rs::agreement::ECDH_P256)
        .unwrap();
    let subscription = serde_json::json!({"endpoint":"https://web.push.apple.com/example",
        "keys":{"p256dh":URL_SAFE_NO_PAD.encode(private.compute_public_key().unwrap().as_ref()),
        "auth":URL_SAFE_NO_PAD.encode([7;16])}});
    let args = serde_json::json!({"subscription":subscription});
    assert_eq!(command(&mut socket, 3, "push_subscribe", args.clone()).await.get("ok"),
        Some(&serde_json::Value::Null));
    let store = nova_core::storage::Store::open(fixture.state.join("core.db")).unwrap();
    assert!(store.push_subscriptions().unwrap().iter().any(|row| row.0 == node));
    let notice = store.list_attention(true).unwrap().into_iter()
        .find(|item| item.session == format!("pwa:{node}")).unwrap();
    let marker = format!("webpush.{node}.sent.{}.finished.s{}", notice.id, notice.since);
    assert_eq!(store.get_setting(&marker).unwrap().as_deref(), Some("1"));
    assert_eq!(command(&mut socket, 4, "push_unsubscribe", serde_json::json!({}))
        .await.get("ok"), Some(&serde_json::Value::Null));
    assert!(store.push_subscriptions().unwrap().is_empty());
    assert_eq!(command(&mut socket, 5, "push_subscribe", args).await.get("ok"),
        Some(&serde_json::Value::Null));
    assert_eq!(store.push_subscriptions().unwrap().len(), 1);
    let revoked = fixture.operator(serde_json::json!({"id":1,"op":"node.revoke",
        "node_id":node})).await;
    assert_eq!(revoked["ok"], true, "{revoked}");
    assert!(store.push_subscriptions().unwrap().is_empty());
    drop(store);
    drop(socket);
    fixture.finish().await;
}

#[tokio::test]
async fn pairing_emits_a_dismissible_link_notice() {
    let fixture = Fixture::new().await;
    let first = fixture.pair().await;
    let first_id = fixture.node(&first);
    let mut observer = fixture.websocket(&first).await;
    assert_eq!(next_ready(&mut observer).await["event"], "ready");
    fixture.online(&first_id).await;
    assert!(command(&mut observer, 1, "attention_list", serde_json::json!({})).await
        .get("ok").is_some());
    let cookie = fixture.pair_named("  phone  ").await;
    let id = fixture.node(&cookie);
    let store = nova_core::storage::Store::open(fixture.state.join("core.db")).unwrap();
    let items = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let items = store.list_attention(true).unwrap();
            if items.iter().any(|item| item.session == format!("pwa:{id}")) { break items; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    let matches: Vec<_> = items.iter().filter(|item| item.session == format!("pwa:{id}")).collect();
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0].kind, "finished");
    assert_eq!(matches[0].title, "Nuevo dispositivo vinculado");
    assert_eq!(matches[0].detail.as_deref(),
        Some("phone se ha vinculado a Nova. Si no has sido tú, revócalo."));
    let attention_id = matches[0].id;
    let changed = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let event = next_json(&mut observer).await;
            if event["event"] == "attention-changed"
                && event["payload"]["item"]["id"] == attention_id { break event; }
        }
    }).await.expect("other control did not receive link notice");
    assert_eq!(changed["payload"]["item"]["title"], "Nuevo dispositivo vinculado");
    let dismissed = command(&mut observer, 2, "attention_dismiss",
        serde_json::json!({"attentionId":attention_id})).await;
    assert!(dismissed.get("ok").is_some(), "{dismissed}");
    assert!(store.get_attention(attention_id).unwrap().resolved_at.is_some());
    drop(store);
    drop(observer);
    fixture.finish().await;
}

#[tokio::test]
async fn pairing_session_socket_and_snapshot() {
    let fixture = Fixture::new().await;
    let cookie = fixture.pair().await;
    let session = fixture.request("GET", "/api/session", &format!("Cookie: {cookie}\r\n"), "")
        .await;
    assert!(session.starts_with("HTTP/1.1 200"), "{session}");
    assert!(session.contains("\"paired\":true"), "{session}");
    let mut socket = fixture.websocket(&cookie).await;
    let ready = next_ready(&mut socket).await;
    assert_eq!(ready["event"], "ready");
    assert!(ready["payload"]["messages"].is_array());
    assert_eq!(ready["payload"]["pairing"]["active"], false);
    socket.send(Message::Text(serde_json::json!({"id":1,"cmd":"bridge_snapshot","args":{}})
        .to_string().into())).await.unwrap();
    let reply = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let message = next_json(&mut socket).await;
            if message["id"] == 1 { break message; }
        }
    }).await.unwrap();
    assert!(reply["ok"]["messages"].is_array());
    assert_eq!(reply["ok"]["pairing"]["active"], false);
    socket.close(None).await.unwrap();
    drop(socket);
    let mut socket = fixture.websocket(&cookie).await;
    let ready = next_ready(&mut socket).await;
    assert_eq!(ready["event"], "ready");
    assert_eq!(ready["payload"]["pairing"]["active"], false);
    let connection = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let event = next_json(&mut socket).await;
            if event["event"] == "conn-state" { break event; }
        }
    }).await.unwrap();
    assert!(connection["payload"]["state"].is_string());
    let reply = command(&mut socket, 2, "bridge_snapshot", serde_json::json!({})).await;
    let contract: Vec<String> = serde_json::from_str(include_str!(
        "../../../apps/nova-pwa/test/start-screen.json")).unwrap();
    for key in contract { assert!(reply["ok"].get(&key).is_some(), "missing {key}: {reply}"); }
    assert_eq!(reply["ok"]["pairing"]["active"], false);
    assert!(reply["ok"]["conn-state"]["state"].is_string());
    drop(socket);
    fixture.finish().await;
}

async fn answer_after_connect(socket: &mut Socket, first_id: u64) -> serde_json::Value {
    tokio::time::timeout(Duration::from_secs(8), async {
        let mut id = first_id;
        loop {
            let result = command(socket, id, "attention_answer",
                serde_json::json!({"attentionId":999999,"value":"yes"})).await;
            let transient = result["err"].as_str().is_some_and(|error| {
                error.contains("too many in-flight requests") || error.contains("offline")
            });
            if !transient { break result; }
            id += 1;
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }).await.unwrap()
}

#[tokio::test]
async fn approval_requires_permission_on_new_session() {
    let fixture = Fixture::new().await;
    let cookie = fixture.pair().await;
    let id = fixture.node(&cookie);
    let mut socket = fixture.websocket(&cookie).await;
    assert_eq!(next_ready(&mut socket).await["event"], "ready");
    fixture.online(&id).await;
    let denied = answer_after_connect(&mut socket, 1).await;
    assert!(denied["err"].as_str().unwrap().contains("Apruébalo en el móvil o en el PC"),
        "{denied}");
    let allowed = fixture.operator(serde_json::json!({"id":1,"op":"approvals",
        "action":"allow","node":id})).await;
    assert_eq!(allowed["ok"], true, "{allowed}");
    drop(socket);
    let mut socket = fixture.websocket(&cookie).await;
    assert_eq!(next_ready(&mut socket).await["event"], "ready");
    fixture.online(&id).await;
    let result = answer_after_connect(&mut socket, 100).await;
    assert!(result["err"].is_string(), "{result}");
    assert!(result["err"].as_str().unwrap().contains("not_found"), "{result}");
    drop(socket);
    fixture.finish().await;
}

async fn close_code(socket: &mut Socket) -> u16 {
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            match socket.next().await {
                Some(Ok(Message::Close(Some(frame)))) => break u16::from(frame.code),
                Some(Ok(_)) => (),
                other => panic!("missing close frame: {other:?}"),
            }
        }
    }).await.unwrap()
}

async fn cleaned(fixture: &Fixture, node: &str) {
    tokio::time::timeout(Duration::from_secs(2), async {
        while fixture.state.join("pwa/devices").join(node).exists()
            || fixture.state.join("pwa/files").join(node).exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }).await.unwrap();
}

#[tokio::test]
async fn revocation_interrupts_a_burst_of_commands_and_audio() {
    let fixture = Fixture::new().await;
    let cookie = fixture.pair().await;
    let node = fixture.node(&cookie);
    let mut socket = fixture.websocket(&cookie).await;
    assert_eq!(next_ready(&mut socket).await["event"], "ready");
    fixture.online(&node).await;
    let (mut sink, mut stream) = socket.split();
    let writer = tokio::spawn(async move {
        for id in 0..500 {
            let command = serde_json::json!({"id":id,"cmd":"voice_listen_start","args":{}});
            if sink.send(Message::Text(command.to_string().into())).await.is_err() { break; }
            if sink.send(Message::Binary(vec![0; 18].into())).await.is_err() { break; }
        }
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    let result = fixture.operator(serde_json::json!({"id":1,"op":"node.revoke",
        "node_id":node})).await;
    assert_eq!(result["ok"], true, "{result}");
    let code = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            match stream.next().await {
                Some(Ok(Message::Close(Some(frame)))) => break u16::from(frame.code),
                Some(Ok(_)) => (),
                other => panic!("missing close frame: {other:?}"),
            }
        }
    }).await.unwrap();
    assert_eq!(code, 4001);
    writer.abort();
    let _ = writer.await;
    fixture.finish().await;
}

#[tokio::test]
async fn operator_revoke_closes_and_removes_device() {
    let fixture = Fixture::new().await;
    let cookie = fixture.pair().await;
    let node = fixture.node(&cookie);
    let mut socket = fixture.websocket(&cookie).await;
    assert_eq!(next_ready(&mut socket).await["event"], "ready");
    fixture.online(&node).await;
    let result = fixture.operator(serde_json::json!({"id":1,"op":"node.revoke",
        "node_id":node})).await;
    assert_eq!(result["ok"], true, "{result}");
    assert_eq!(close_code(&mut socket).await, 4001);
    let session = fixture.request("GET", "/api/session", &format!("Cookie: {cookie}\r\n"), "")
        .await;
    assert!(session.contains("\"paired\":false"), "{session}");
    cleaned(&fixture, &node).await;
    fixture.finish().await;
}

#[tokio::test]
async fn leave_revokes_audits_and_closes() {
    let fixture = Fixture::new().await;
    let cookie = fixture.pair().await;
    let node = fixture.node(&cookie);
    let mut socket = fixture.websocket(&cookie).await;
    assert_eq!(next_ready(&mut socket).await["event"], "ready");
    let response = fixture.request("POST", "/api/leave", &format!(
        "Origin: {}\r\nCookie: {cookie}\r\n", fixture.origin()), "").await;
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert_eq!(close_code(&mut socket).await, 4001);
    let store = nova_core::storage::Store::open(fixture.state.join("core.db")).unwrap();
    assert_eq!(store.get_node(&node).unwrap().status, nova_core::storage::NodeStatus::Revoked);
    assert!(store.list_audit().unwrap().iter().any(|entry| entry.action == "node.revoke"
        && entry.target_node.as_deref() == Some(&node)));
    drop(store);
    cleaned(&fixture, &node).await;
    fixture.finish().await;
}

#[tokio::test]
async fn reopening_keeps_same_device() {
    let fixture = Fixture::new().await;
    let cookie = fixture.pair().await;
    let id = fixture.node(&cookie);
    let mut socket = fixture.websocket(&cookie).await;
    assert_eq!(next_ready(&mut socket).await["event"], "ready");
    socket.close(None).await.unwrap();
    drop(socket);
    let mut socket = fixture.websocket(&cookie).await;
    assert_eq!(next_ready(&mut socket).await["event"], "ready");
    let store = nova_core::storage::Store::open(fixture.state.join("core.db")).unwrap();
    let nodes = store.list_nodes().unwrap();
    assert_eq!(nodes.len(), 1);
    assert_eq!(nodes[0].id, id);
    drop(store);
    drop(socket);
    fixture.finish().await;
}

#[tokio::test]
async fn revoking_one_device_does_not_close_the_other() {
    let fixture = Fixture::new().await;
    let first = fixture.pair().await;
    let second = fixture.pair().await;
    let first_id = fixture.node(&first);
    let mut a = fixture.websocket(&first).await;
    let mut b = fixture.websocket(&second).await;
    assert_eq!(next_ready(&mut a).await["event"], "ready");
    assert_eq!(next_ready(&mut b).await["event"], "ready");
    let result = fixture.operator(serde_json::json!({"id":1,"op":"node.revoke",
        "node_id":first_id})).await;
    assert_eq!(result["ok"], true, "{result}");
    assert_eq!(close_code(&mut a).await, 4001);
    let reply = command(&mut b, 5, "bridge_snapshot", serde_json::json!({})).await;
    assert!(reply["ok"]["messages"].is_array(), "{reply}");
    drop(b);
    fixture.finish().await;
}

#[tokio::test]
async fn shutdown_closes_page_and_cookie_survives_restart() {
    let fixture = Fixture::new().await;
    let cookie = fixture.pair().await;
    let node = fixture.node(&cookie);
    let mut socket = fixture.websocket(&cookie).await;
    assert_eq!(next_ready(&mut socket).await["event"], "ready");
    fixture.online(&node).await;
    let Fixture { _tmp, state, addr, client, core } = fixture;
    let listen = core.local_addr;
    tokio::time::timeout(Duration::from_secs(3), core.shutdown()).await.unwrap();
    assert_eq!(close_code(&mut socket).await, 1001);
    let core = serve::start_with_pwa(Config { state_dir: state.clone(), listen }, vec![listen],
        None, AnnouncementConfig::default(), None,
        Ok(Some(PwaConfig::for_tests(addr, NAME)))).await.unwrap();
    let fixture = Fixture { _tmp, state, addr, client, core };
    let response = fixture.request("GET", "/api/session", &format!("Cookie: {cookie}\r\n"), "")
        .await;
    assert!(response.contains("\"paired\":true"), "{response}");
    let mut socket = fixture.websocket(&cookie).await;
    assert_eq!(next_ready(&mut socket).await["event"], "ready");
    drop(socket);
    fixture.finish().await;
}

#[tokio::test]
async fn loopback_listener_with_dns_only_certificate_connects() {
    let fixture = Fixture::new_with_names("127.0.0.1:0", &["localhost".into()]).await;
    let cookie = fixture.pair().await;
    let id = fixture.node(&cookie);
    let mut socket = fixture.websocket(&cookie).await;
    assert_eq!(next_ready(&mut socket).await["event"], "ready");
    fixture.online(&id).await;
    let reply = command(&mut socket, 1, "attention_list", serde_json::json!({})).await;
    assert!(reply.get("ok").is_some(), "{reply}");
    drop(socket);
    fixture.finish().await;
}

#[tokio::test]
async fn wildcard_device_listener_uses_reachable_loopback() {
    let fixture = Fixture::new_with_listen("0.0.0.0:0").await;
    let cookie = fixture.pair().await;
    let id = fixture.node(&cookie);
    let mut socket = fixture.websocket(&cookie).await;
    assert_eq!(next_ready(&mut socket).await["event"], "ready");
    fixture.online(&id).await;
    let reply = command(&mut socket, 1, "attention_list", serde_json::json!({})).await;
    assert!(reply.get("ok").is_some(), "{reply}");
    drop(socket);
    fixture.finish().await;
}

#[tokio::test]
async fn unsafe_gateway_storage_disables_only_pwa() {
    use std::os::unix::fs::symlink;
    let tmp = tempfile::tempdir().unwrap();
    let state = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&state, &["127.0.0.1".into()], now).unwrap();
    std::fs::create_dir(state.join("pwa")).unwrap();
    let outside = tmp.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    symlink(&outside, state.join("pwa/devices")).unwrap();
    let listen = "127.0.0.1:0".parse().unwrap();
    let config = PwaConfig::for_tests("127.0.0.1:0".parse().unwrap(), NAME);
    let core = serve::start_with_pwa(Config { state_dir: state, listen }, vec![listen],
        None, AnnouncementConfig::default(), None, Ok(Some(config))).await.unwrap();
    assert!(core.pwa_code().is_none());
    assert!(tokio::net::TcpStream::connect(core.local_addr).await.is_ok());
    assert_eq!(std::fs::read_dir(outside).unwrap().count(), 0);
    core.shutdown().await;
}

#[tokio::test]
async fn absent_pwa_creates_no_gateway_or_directory() {
    let tmp = tempfile::tempdir().unwrap();
    let state = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&state, &["127.0.0.1".into()], now).unwrap();
    let listen = "127.0.0.1:0".parse().unwrap();
    let core = serve::start_with_pwa(Config { state_dir: state.clone(), listen }, vec![listen],
        None, AnnouncementConfig::default(), None, Ok(None)).await.unwrap();
    assert!(core.pwa_code().is_none());
    assert!(!state.join("pwa").exists());
    core.shutdown().await;
}
