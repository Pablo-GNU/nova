#![cfg(unix)]
use base64::{engine::general_purpose::STANDARD, Engine};
use nova_link::{Acceptor, CertStatus, Config, Event, HelloPolicy};
use nova_pair::BoundCredentials;
use nova_pki::{Ca, PkiKey, Role};
use nova_proto::{Envelope, ExecCommand, ExecRequest, Message, StreamKind};
use std::{
    collections::BTreeMap,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::net::TcpListener;

#[tokio::test]
async fn bound_client_serves_and_reconnects() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
        let ca = Ca::generate(now).unwrap();
        let server_key = PkiKey::generate().unwrap();
        let server = ca.issue_server(&["127.0.0.1".into()], &server_key, now).unwrap();
        let tls = nova_pki::server_config(ca.cert_der(), vec![server.der.into()], &server_key).unwrap();
        let acceptor = Acceptor::new(tls, ca.cert_der().to_vec(), Config::new("core"), Arc::new(|_| CertStatus::Valid));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let key = Arc::new(PkiKey::generate().unwrap());
        let cert = ca.issue_client(&key.csr_der().unwrap(), "node", Role::Node, now).unwrap();
        let credentials = BoundCredentials { node_id: "node".into(), role: "node".into(), ca_cert_der: ca.cert_der().to_vec(), core_addrs: vec![listener.local_addr().unwrap().to_string()], client_cert_chain: vec![cert.der], key };
        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
        let client = tokio::spawn(nova_client::run::serve(credentials, Config::new("node"), async { let _ = shutdown_rx.await; }));
        for attempt in 0..2 {
            let (socket, _) = listener.accept().await.unwrap();
            let mut session = acceptor.accept(socket).await.unwrap();
            let negotiated = session.serve_hello(&HelloPolicy::default()).await.unwrap();
            assert_eq!(negotiated.hello.node_id, "node");
            assert_eq!(negotiated.hello.app.as_deref(), Some("client"));
            assert!(matches!(session.next().await.unwrap(), Event::Message(e) if matches!(e.message, Message::InventoryReport(_))));
            if attempt == 0 {
                session.send(&Envelope::new("exec", "core", None, Message::ExecRequest(ExecRequest { command: ExecCommand::Shell { line: "echo hi".into() }, cwd: None, env: BTreeMap::new(), stdin: false, timeout_secs: None, max_output_bytes: None }))).await.unwrap();
                let mut out = Vec::new();
                loop {
                    if let Event::Message(e) = session.next().await.unwrap() {
                        assert_eq!(e.r#ref.as_deref(), Some("exec"));
                        match e.message {
                            Message::ExecStream(s) if s.stream == StreamKind::Stdout => out.extend(STANDARD.decode(s.chunk).unwrap()),
                            Message::ExecResult(r) => { assert_eq!(r.exit_code, Some(0)); break; },
                            other => panic!("unexpected: {other:?}"),
                        }
                    }
                }
                assert_eq!(out, b"hi\n");
            }
        }
        shutdown_tx.send(()).unwrap();
        client.await.unwrap().unwrap();
    }).await.unwrap();
}
