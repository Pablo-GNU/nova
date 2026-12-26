#![cfg(unix)]
use nova_link::{Acceptor, CertStatus, Config, Event, HelloPolicy};
use nova_pair::BoundCredentials;
use nova_pki::{Ca, PkiKey, Role};
use nova_proto::{Envelope, Message, SessionOpen};
use std::{sync::Arc, time::{Duration, SystemTime, UNIX_EPOCH}};
use tokio::{io::{AsyncBufReadExt, AsyncWriteExt, BufReader}, net::{TcpListener, UnixListener}};

#[tokio::test]
async fn eof_during_dispatch_replies_and_core_link_remains_usable() {
    tokio::time::timeout(Duration::from_secs(15), async {
        let dir = tempfile::tempdir().unwrap();
        let gss_listener = UnixListener::bind(dir.path().join("server.sock")).unwrap();
        std::env::set_var("GENTLE_SHELL_SERVER_DIR", dir.path());
        let gss = tokio::spawn(async move {
            let mut connections = tokio::task::JoinSet::new();
            loop {
                let (socket, _) = gss_listener.accept().await.unwrap();
                connections.spawn(async move {
                    let (read, mut write) = socket.into_split();
                    let mut lines = BufReader::new(read).lines();
                    lines.next_line().await.unwrap().unwrap();
                    write.write_all(b"{\"type\":\"hello\",\"version\":1}\n").await.unwrap();
                    let request: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
                    match request["type"].as_str() {
                        Some("open") => { drop(write); drop(lines); }
                        Some("list") => {
                            write.write_all(b"{\"type\":\"sessions\",\"sessions\":[]}\n").await.unwrap();
                            while let Some(line) = lines.next_line().await.unwrap() {
                                let request: serde_json::Value = serde_json::from_str(&line).unwrap();
                                assert_eq!(request["type"], "list");
                                write.write_all(b"{\"type\":\"sessions\",\"sessions\":[]}\n").await.unwrap();
                            }
                        }
                        other => panic!("unexpected GSS request: {other:?}"),
                    }
                });
            }
        });
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
        let ca = Ca::generate(now).unwrap();
        let server_key = PkiKey::generate().unwrap();
        let server = ca.issue_server(&["127.0.0.1".into()], &server_key, now).unwrap();
        let tls = nova_pki::server_config(ca.cert_der(), vec![server.der.into()], &server_key).unwrap();
        let acceptor = Acceptor::new(tls, ca.cert_der().to_vec(), Config::new("core"), Arc::new(|_| CertStatus::Valid));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let key = Arc::new(PkiKey::generate().unwrap());
        let cert = ca.issue_client(&key.csr_der().unwrap(), "node", Role::Node, now).unwrap();
        let credentials = BoundCredentials {
            node_id: "node".into(),
            role: "node".into(),
            ca_cert_der: ca.cert_der().to_vec(),
            ca_certs: vec![ca.cert_der().to_vec()],
            ca_certs_all: vec![ca.cert_der().to_vec()],
            core_addrs: vec![listener.local_addr().unwrap().to_string()],
            client_cert_chain: vec![cert.der],
            key,
        };
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let client = tokio::spawn(nova_client::run::serve(credentials, Config::new("node"), async { let _ = stopped.await; }));
        let (socket, _) = listener.accept().await.unwrap();
        let mut session = acceptor.accept(socket).await.unwrap();
        session.serve_hello(&HelloPolicy { heartbeat_interval_secs: Some(1), ..HelloPolicy::default() }).await.unwrap();
        assert!(matches!(session.next().await.unwrap(), Event::Message(e) if matches!(e.message, Message::InventoryReport(_))));
        session.send(&Envelope::new("eof", "core", None, Message::SessionOpen(SessionOpen { cwd: "/tmp".into(), title: None, prompt: None }))).await.unwrap();
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if let Event::Message(e) = session.next().await.unwrap() {
                    if e.r#ref.as_deref() == Some("eof") {
                        match e.message {
                            Message::Error(error) => {
                                assert_eq!(error.code, nova_proto::ErrorCode::Internal);
                                assert_eq!(error.message, "server connection closed: EOF");
                            }
                            other => panic!("unexpected EOF reply: {other:?}"),
                        }
                        break;
                    }
                }
            }
        }).await.expect("EOF did not fail the pending dispatcher request promptly");
        session.send(&Envelope::new("after", "core", None, Message::SessionList(nova_proto::SessionList {}))).await.unwrap();
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if let Event::Message(e) = session.next().await.unwrap() {
                    if e.r#ref.as_deref() == Some("after") {
                        assert!(matches!(e.message, Message::SessionListResult(result) if result.sessions.is_empty()));
                        break;
                    }
                }
            }
        }).await.expect("core link did not serve a request after EOF");
        stop.send(()).unwrap();
        client.await.unwrap().unwrap();
        gss.abort();
        std::env::remove_var("GENTLE_SHELL_SERVER_DIR");
    }).await.unwrap();
}
