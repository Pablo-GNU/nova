use nova_link::{Acceptor, CertStatus, Event, HelloPolicy};
use nova_pair::{Announcement, Announcer, App, ClientInfo, PairingClient, State};
use nova_proto::Message;
use std::{
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::sync::{mpsc, oneshot};

struct Capture(mpsc::UnboundedSender<Announcement>);
impl Announcer for Capture {
    fn announce(&self, a: &Announcement) -> std::io::Result<()> {
        self.0.send(a.clone()).unwrap();
        Ok(())
    }
    fn withdraw(&self) {}
}

#[tokio::test]
async fn shutdown_stops_unpaired_listener() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let dir = tempfile::tempdir().unwrap();
        let client = PairingClient::open(
            dir.path(),
            App::Client,
            ClientInfo {
                name: "node".into(),
                os: "test".into(),
                user: "user".into(),
            },
        )
        .unwrap();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let (stop, stopped) = oneshot::channel();
        let running = tokio::spawn(nova_client::run::pair_then_serve(
            client.clone(),
            "127.0.0.1:0".parse().unwrap(),
            Arc::new(Capture(tx)),
            async {
                let _ = stopped.await;
            },
        ));
        let a = rx.recv().await.unwrap();
        stop.send(()).unwrap();
        running.await.unwrap().unwrap();
        assert_eq!(client.status().state, State::Unpaired);
        assert!(tokio::net::TcpStream::connect(&a.endpoint).await.is_err());
    })
    .await
    .unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn desktop_ipc_forwards_to_core_and_returns_result() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use std::os::unix::fs::PermissionsExt;
    tokio::time::timeout(Duration::from_secs(20), async {
        let dir = tempfile::tempdir().unwrap();
        let client = PairingClient::open(dir.path(), App::Client, ClientInfo { name: "node".into(), os: "test".into(), user: "user".into() }).unwrap();
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
        let ca = nova_pki::Ca::generate(now).unwrap();
        let key = nova_pki::PkiKey::generate().unwrap();
        let server = ca.issue_server(&["127.0.0.1".into()], &key, now).unwrap();
        let tls = nova_pki::server_config(ca.cert_der(), vec![server.der.into()], &key).unwrap();
        let acceptor = Acceptor::new(tls, ca.cert_der().to_vec(), nova_link::Config::new("core"), Arc::new(|_| CertStatus::Valid));
        let core = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let (stop, stopped) = oneshot::channel();
        let state_dir = dir.path().to_owned();
        let running = tokio::spawn(async move { nova_client::run::pair_then_serve_with_state_dir(client, "127.0.0.1:0".parse().unwrap(), Arc::new(Capture(tx)), async { let _ = stopped.await; }, None, &state_dir).await });
        let a = rx.recv().await.unwrap();
        let mut contact = nova_pair::connect(&a.endpoint, Some(&a.fingerprint)).await.unwrap();
        let csr = contact.fetch_csr().await.unwrap();
        let cert = ca.issue_client(&csr, "node", App::Client.role(), now).unwrap();
        let bundle = nova_pair::Bundle { node_id: "node".into(), role: "node".into(), nonce: contact.hello.nonce.clone(), core_addrs: vec![core.local_addr().unwrap().to_string()], ca_cert: nova_pair::hex(ca.cert_der()), client_cert: nova_pair::hex(&cert.der) };
        contact.send_bundle(&bundle.sign(&ca).unwrap()).await.unwrap();
        let (socket, _) = core.accept().await.unwrap();
        let mut session = acceptor.accept(socket).await.unwrap();
        session.serve_hello(&HelloPolicy::default()).await.unwrap();
        assert!(matches!(session.next().await.unwrap(), Event::Message(e) if matches!(e.message, Message::InventoryReport(_))));
        let path = dir.path().join("desktop.sock");
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        let mut ipc = tokio::net::UnixStream::connect(path).await.unwrap();
        ipc.write_all(b"{\"caller\":\"gentle-shell node\",\"op\":\"wait\",\"args\":{\"ticket\":\"t\"}}\n").await.unwrap();
        let Event::Message(call) = session.next().await.unwrap() else { panic!("expected desktop call") };
        let Message::NodeDesktopCall(request) = call.message else { panic!("expected desktop call") };
        assert_eq!(request.caller, "gentle-shell node");
        assert_eq!(request.op, "wait");
        assert_eq!(request.args, serde_json::json!({"ticket":"t"}));
        session.send(&nova_proto::Envelope::new("wrong", "core", None, Message::NodeDesktopResult(nova_proto::NodeDesktopResult { call_id: "unrelated".into(), ok: true, result: Some(serde_json::json!({"token":"wrong"})), error: None }))).await.unwrap();
        assert!(tokio::time::timeout(Duration::from_millis(100), ipc.readable()).await.is_err(), "unrelated result completed the call");
        session.send(&nova_proto::Envelope::new("result", "core", None, Message::NodeDesktopResult(nova_proto::NodeDesktopResult { call_id: request.call_id, ok: true, result: Some(serde_json::json!({"token":"secret"})), error: None }))).await.unwrap();
        let mut line = String::new();
        BufReader::new(ipc).read_line(&mut line).await.unwrap();
        assert_eq!(serde_json::from_str::<serde_json::Value>(&line).unwrap(), serde_json::json!({"ok":true,"result":{"token":"secret"}}));
        stop.send(()).unwrap();
        running.await.unwrap().unwrap();
    }).await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn unavailable_desktop_ipc_does_not_stop_daemon() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("desktop.sock");
        std::fs::write(&path, b"keep").unwrap();
        let client = PairingClient::open(dir.path(), App::Client, ClientInfo { name: "node".into(), os: "test".into(), user: "user".into() }).unwrap();
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
        let ca = nova_pki::Ca::generate(now).unwrap();
        let key = nova_pki::PkiKey::generate().unwrap();
        let server = ca.issue_server(&["127.0.0.1".into()], &key, now).unwrap();
        let tls = nova_pki::server_config(ca.cert_der(), vec![server.der.into()], &key).unwrap();
        let acceptor = Acceptor::new(tls, ca.cert_der().to_vec(), nova_link::Config::new("core"), Arc::new(|_| CertStatus::Valid));
        let core = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let (stop, stopped) = oneshot::channel();
        let state_dir = dir.path().to_owned();
        let running = tokio::spawn(async move { nova_client::run::pair_then_serve_with_state_dir(client, "127.0.0.1:0".parse().unwrap(), Arc::new(Capture(tx)), async { let _ = stopped.await; }, None, &state_dir).await });
        let a = rx.recv().await.unwrap();
        let mut contact = nova_pair::connect(&a.endpoint, Some(&a.fingerprint)).await.unwrap();
        let csr = contact.fetch_csr().await.unwrap();
        let cert = ca.issue_client(&csr, "node", App::Client.role(), now).unwrap();
        let bundle = nova_pair::Bundle { node_id: "node".into(), role: "node".into(), nonce: contact.hello.nonce.clone(), core_addrs: vec![core.local_addr().unwrap().to_string()], ca_cert: nova_pair::hex(ca.cert_der()), client_cert: nova_pair::hex(&cert.der) };
        contact.send_bundle(&bundle.sign(&ca).unwrap()).await.unwrap();
        let (socket, _) = core.accept().await.unwrap();
        let mut session = acceptor.accept(socket).await.unwrap();
        session.serve_hello(&HelloPolicy::default()).await.unwrap();
        assert!(matches!(session.next().await.unwrap(), Event::Message(e) if matches!(e.message, Message::InventoryReport(_))));
        assert_eq!(std::fs::read(&path).unwrap(), b"keep");
        stop.send(()).unwrap();
        running.await.unwrap().unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"keep");
    }).await.unwrap();
}

#[tokio::test]
async fn pairs_then_sends_hello_and_inventory() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let dir = tempfile::tempdir().unwrap();
        let client = PairingClient::open(dir.path(), App::Client, ClientInfo { name: "node".into(), os: "test".into(), user: "user".into() }).unwrap();
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
        let ca = nova_pki::Ca::generate(now).unwrap();
        let key = nova_pki::PkiKey::generate().unwrap();
        let server = ca.issue_server(&["127.0.0.1".into()], &key, now).unwrap();
        let tls = nova_pki::server_config(ca.cert_der(), vec![server.der.into()], &key).unwrap();
        let acceptor = Acceptor::new(tls, ca.cert_der().to_vec(), nova_link::Config::new("core"), Arc::new(|_| CertStatus::Valid));
        let core = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let (stop, stopped) = oneshot::channel();
        let running = tokio::spawn(nova_client::run::pair_then_serve(client.clone(), "127.0.0.1:0".parse().unwrap(), Arc::new(Capture(tx)), async { let _ = stopped.await; }));
        let a = rx.recv().await.unwrap();
        assert_eq!(nova_client::run::pairing_message(&a), format!("pairing: on core run `nova node add {}` then `nova node approve <id> --fingerprint {}`", a.endpoint, a.fingerprint));
        assert_eq!(a.fingerprint, client.fingerprint());
        let mut contact = nova_pair::connect(&a.endpoint, Some(&a.fingerprint)).await.unwrap();
        let csr = contact.fetch_csr().await.unwrap();
        let cert = ca.issue_client(&csr, "node", App::Client.role(), now).unwrap();
        let bundle = nova_pair::Bundle { node_id: "node".into(), role: "node".into(), nonce: contact.hello.nonce.clone(), core_addrs: vec![core.local_addr().unwrap().to_string()], ca_cert: nova_pair::hex(ca.cert_der()), client_cert: nova_pair::hex(&cert.der) };
        contact.send_bundle(&bundle.sign(&ca).unwrap()).await.unwrap();
        let (socket, _) = core.accept().await.unwrap();
        let mut session = acceptor.accept(socket).await.unwrap();
        session.serve_hello(&HelloPolicy::default()).await.unwrap();
        assert_eq!(client.status().state, State::Bound);
        assert!(matches!(session.next().await.unwrap(), Event::Message(e) if matches!(e.message, Message::InventoryReport(_))));
        stop.send(()).unwrap();
        running.await.unwrap().unwrap();
    }).await.unwrap();
}
