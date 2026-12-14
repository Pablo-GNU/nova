#![cfg(unix)]
use base64::{engine::general_purpose::STANDARD, Engine};
use nova_link::{Acceptor, CertStatus, Config, Event, HelloPolicy};
use nova_pair::BoundCredentials;
use nova_pki::{Ca, PkiKey, Role};
use nova_proto::{Envelope, ExecCommand, ExecRequest, ExecStdin, Message, StreamKind};
use std::{
    collections::BTreeMap,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::net::TcpListener;

async fn fixture(status: CertStatus) -> (TcpListener, Acceptor, BoundCredentials) {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let ca = Ca::generate(now).unwrap();
    let server_key = PkiKey::generate().unwrap();
    let server = ca
        .issue_server(&["127.0.0.1".into(), "::1".into()], &server_key, now)
        .unwrap();
    let tls = nova_pki::server_config(ca.cert_der(), vec![server.der.into()], &server_key).unwrap();
    let acceptor = Acceptor::new(
        tls,
        ca.cert_der().to_vec(),
        Config::new("core"),
        Arc::new(move |_| status),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let key = Arc::new(PkiKey::generate().unwrap());
    let cert = ca
        .issue_client(&key.csr_der().unwrap(), "node", Role::Node, now)
        .unwrap();
    let credentials = BoundCredentials {
        node_id: "node".into(),
        role: "node".into(),
        ca_cert_der: ca.cert_der().to_vec(),
        core_addrs: vec![listener.local_addr().unwrap().to_string()],
        client_cert_chain: vec![cert.der],
        key,
    };
    (listener, acceptor, credentials)
}

#[tokio::test]
async fn bracketed_ipv6_address_connects() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let listener = match TcpListener::bind("[::1]:0").await {
            Ok(listener) => listener,
            Err(e) => { eprintln!("skipping IPv6 loopback: {e}"); return; }
        };
        let (_, acceptor, mut credentials) = fixture(CertStatus::Valid).await;
        credentials.core_addrs = vec![listener.local_addr().unwrap().to_string()];
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let client = tokio::spawn(nova_client::run::serve(credentials, Config::new("node"), async { let _ = stopped.await; }));
        let (socket, _) = listener.accept().await.unwrap();
        let mut session = acceptor.accept(socket).await.unwrap();
        session.serve_hello(&HelloPolicy::default()).await.unwrap();
        assert!(matches!(session.next().await.unwrap(), Event::Message(e) if matches!(e.message, Message::InventoryReport(_))));
        stop.send(()).unwrap();
        client.await.unwrap().unwrap();
    }).await.unwrap();
}

#[tokio::test]
async fn shutdown_with_peer_not_reading_flooded_output() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (listener, acceptor, credentials) = fixture(CertStatus::Valid).await;
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let client = tokio::spawn(nova_client::run::serve(credentials, Config::new("node"), async { let _ = stopped.await; }));
        let (socket, _) = listener.accept().await.unwrap();
        let mut session = acceptor.accept(socket).await.unwrap();
        session.serve_hello(&HelloPolicy::default()).await.unwrap();
        assert!(matches!(session.next().await.unwrap(), Event::Message(e) if matches!(e.message, Message::InventoryReport(_))));
        session.send(&Envelope::new("flood", "core", None, Message::ExecRequest(ExecRequest { command: ExecCommand::Shell { line: "yes | head -c 10000000".into() }, cwd: None, env: BTreeMap::new(), stdin: false, timeout_secs: None, max_output_bytes: Some(10000000) }))).await.unwrap();
        // Leave the connection open without reading while the command produces output.
        tokio::time::sleep(Duration::from_secs(1)).await;
        stop.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(5), client).await.unwrap().unwrap().unwrap();
        drop(session);
    }).await.unwrap();
}

#[tokio::test]
async fn ordered_stdin_and_heartbeat_and_shutdown() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (listener, acceptor, credentials) = fixture(CertStatus::Valid).await;
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let client = tokio::spawn(nova_client::run::serve(credentials, Config::new("node"), async { let _ = stopped.await; }));
        let (socket, _) = listener.accept().await.unwrap();
        let mut session = acceptor.accept(socket).await.unwrap();
        session.serve_hello(&HelloPolicy { heartbeat_interval_secs: Some(1), ..HelloPolicy::default() }).await.unwrap();
        assert!(matches!(session.next().await.unwrap(), Event::Message(e) if matches!(e.message, Message::InventoryReport(_))));
        for i in 0..50 {
            let id = format!("exec-{i}");
            session.send(&Envelope::new(&id, "core", None, Message::ExecRequest(ExecRequest { command: ExecCommand::Shell { line: "cat".into() }, cwd: None, env: BTreeMap::new(), stdin: true, timeout_secs: None, max_output_bytes: None }))).await.unwrap();
            session.send(&Envelope::new(format!("stdin-{i}"), "core", Some(id.clone()), Message::ExecStdin(ExecStdin { chunk: STANDARD.encode("abc"), eof: true }))).await.unwrap();
            let mut out = Vec::new();
            loop {
                if let Event::Message(e) = session.next().await.unwrap() {
                    match e.message {
                        Message::ExecStream(s) if e.r#ref.as_deref() == Some(&id) && s.stream == StreamKind::Stdout => out.extend(STANDARD.decode(s.chunk).unwrap()),
                        Message::ExecResult(r) if e.r#ref.as_deref() == Some(&id) => { assert_eq!(r.exit_code, Some(0)); break; },
                        Message::Heartbeat(_) => {},
                        other => panic!("unexpected: {other:?}"),
                    }
                }
            }
            assert_eq!(out, b"abc");
        }
        tokio::time::timeout(Duration::from_millis(1500), async {
            loop { if matches!(session.next().await.unwrap(), Event::Message(e) if matches!(e.message, Message::Heartbeat(_))) { break; } }
        }).await.unwrap();
        stop.send(()).unwrap();
        client.await.unwrap().unwrap();
    }).await.unwrap();
}

#[tokio::test]
async fn revoked_certificate_is_final() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (listener, acceptor, credentials) = fixture(CertStatus::Revoked).await;
        let client = tokio::spawn(nova_client::run::serve(
            credentials,
            Config::new("node"),
            std::future::pending(),
        ));
        let (socket, _) = listener.accept().await.unwrap();
        assert!(acceptor.accept(socket).await.is_err());
        let error = tokio::time::timeout(Duration::from_secs(2), client)
            .await
            .unwrap()
            .unwrap()
            .unwrap_err();
        assert!(error.contains("core refused client certificate"), "{error}");
        assert!(
            tokio::time::timeout(Duration::from_millis(200), listener.accept())
                .await
                .is_err()
        );
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn falls_back_to_next_address() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (listener, acceptor, mut credentials) = fixture(CertStatus::Valid).await;
        let unavailable = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = unavailable.local_addr().unwrap();
        drop(unavailable);
        credentials.core_addrs.insert(0, addr.to_string());
        credentials.core_addrs.insert(0, "not-an-address".into());
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let client = tokio::spawn(nova_client::run::serve(credentials, Config::new("node"), async { let _ = stopped.await; }));
        let (socket, _) = tokio::time::timeout(Duration::from_secs(5), listener.accept()).await.unwrap().unwrap();
        let mut session = acceptor.accept(socket).await.unwrap();
        session.serve_hello(&HelloPolicy::default()).await.unwrap();
        assert!(matches!(session.next().await.unwrap(), Event::Message(e) if matches!(e.message, Message::InventoryReport(_))));
        stop.send(()).unwrap();
        client.await.unwrap().unwrap();
    }).await.unwrap();
}

#[tokio::test]
async fn immediate_disconnect_waits_before_redial() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (listener, acceptor, credentials) = fixture(CertStatus::Valid).await;
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let client = tokio::spawn(nova_client::run::serve(
            credentials,
            Config::new("node"),
            async {
                let _ = stopped.await;
            },
        ));
        let (socket, _) = listener.accept().await.unwrap();
        let mut session = acceptor.accept(socket).await.unwrap();
        session.serve_hello(&HelloPolicy::default()).await.unwrap();
        drop(session);
        assert!(
            tokio::time::timeout(Duration::from_millis(450), listener.accept())
                .await
                .is_err()
        );
        let _ = tokio::time::timeout(Duration::from_secs(3), listener.accept())
            .await
            .unwrap()
            .unwrap();
        stop.send(()).unwrap();
        client.await.unwrap().unwrap();
    })
    .await
    .unwrap();
}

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
