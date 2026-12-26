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
        ca_cert_der: ca.cert_der().to_vec(), ca_certs: vec![ca.cert_der().to_vec()],
        ca_certs_all: vec![ca.cert_der().to_vec()],
        core_addrs: vec![listener.local_addr().unwrap().to_string()],
        client_cert_chain: vec![cert.der],
        key,
    };
    (listener, acceptor, credentials)
}

#[tokio::test]
async fn stalled_gss_does_not_stop_core_reads() {
    use tokio::{io::{AsyncBufReadExt, AsyncWriteExt, BufReader}, net::UnixListener};
    let dir = tempfile::tempdir().unwrap();
    let listener = UnixListener::bind(dir.path().join("server.sock")).unwrap();
    std::env::set_var("GENTLE_SHELL_SERVER_DIR", dir.path());
    let (request_tx, mut request_rx) = tokio::sync::mpsc::channel(1);
    let gss = tokio::spawn(async move {
        let mut connections = tokio::task::JoinSet::new();
        loop {
            let (socket, _) = listener.accept().await.unwrap();
            let (read, mut write) = socket.into_split();
            let mut lines = BufReader::new(read).lines();
            let tx = request_tx.clone();
            connections.spawn(async move {
                lines.next_line().await.unwrap().unwrap();
                write.write_all(b"{\"type\":\"hello\",\"version\":1}\n").await.unwrap();
                let request: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
                match request["type"].as_str() {
                    Some("list") => {
                        write.write_all(b"{\"type\":\"sessions\",\"sessions\":[]}\n").await.unwrap();
                        while let Some(line) = lines.next_line().await.unwrap() {
                            let request: serde_json::Value = serde_json::from_str(&line).unwrap();
                            assert_eq!(request["type"], "list");
                            write.write_all(b"{\"type\":\"sessions\",\"sessions\":[]}\n").await.unwrap();
                        }
                    }
                    Some("open") => {
                        tx.send(()).await.unwrap();
                        std::future::pending::<()>().await;
                    }
                    other => panic!("unexpected first GSS request: {other:?}"),
                }
            });
        }
    });
    let (listener, acceptor, credentials) = fixture(CertStatus::Valid).await;
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let client = tokio::spawn(nova_client::run::serve(credentials, Config::new("node"), async { let _ = stopped.await; }));
    let (socket, _) = listener.accept().await.unwrap();
    let mut session = acceptor.accept(socket).await.unwrap();
    session.serve_hello(&HelloPolicy { heartbeat_interval_secs: Some(1), ..HelloPolicy::default() }).await.unwrap();
    assert!(matches!(session.next().await.unwrap(), Event::Message(e) if matches!(e.message, Message::InventoryReport(_))));
    session.send(&Envelope::new("first", "core", None, Message::SessionOpen(nova_proto::SessionOpen { cwd: "/tmp".into(), title: None, prompt: None }))).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), request_rx.recv()).await.unwrap().unwrap();
    for i in 0..70 {
        session.send(&Envelope::new(format!("request-{i}"), "core", None, Message::SessionList(nova_proto::SessionList {}))).await.unwrap();
    }
    tokio::time::timeout(Duration::from_secs(4), async {
        let mut busy = false;
        let mut heartbeat = false;
        while !busy || !heartbeat {
            if let Event::Message(e) = session.next().await.unwrap() {
                match e.message {
                    Message::Error(error) if error.code == nova_proto::ErrorCode::Busy => busy = true,
                    Message::Heartbeat(_) => heartbeat = true,
                    _ => {}
                }
            }
        }
    }).await.expect("core link stopped reading or heartbeating while GSS stalled");
    stop.send(()).unwrap();
    client.await.unwrap().unwrap();
    gss.abort();
    std::env::remove_var("GENTLE_SHELL_SERVER_DIR");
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

#[tokio::test]
async fn child_relay_inventory_exec_and_reconnect() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (listener, acceptor, credentials) = fixture(CertStatus::Valid).await;
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let child = nova_client::run::ChildConfig {
            name: "wsl".into(),
            program: env!("CARGO_BIN_EXE_nova-client").into(),
            args: vec!["run".into(), "--stdio".into()],
        };
        let client = tokio::spawn(nova_client::run::serve_with_child(credentials, Config::new("node"), async { let _ = stopped.await; }, Some(child)));
        let (socket, _) = listener.accept().await.unwrap();
        let mut session = acceptor.accept(socket).await.unwrap();
        session.serve_hello(&HelloPolicy::default()).await.unwrap();
        loop {
            if let Event::Message(e) = session.next().await.unwrap() {
                if e.node == "node/wsl" && matches!(e.message, Message::InventoryReport(_)) { break; }
            }
        }
        session.send(&Envelope::new("child-exec", "node/wsl", None, Message::ExecRequest(ExecRequest { command: ExecCommand::Shell { line: "echo hello".into() }, cwd: None, env: BTreeMap::new(), stdin: false, timeout_secs: None, max_output_bytes: None }))).await.unwrap();
        let mut output = Vec::new();
        loop {
            if let Event::Message(e) = session.next().await.unwrap() {
                assert_eq!(e.node, "node/wsl");
                assert_eq!(e.r#ref.as_deref(), Some("child-exec"));
                match e.message {
                    Message::ExecStream(stream) => output.extend(STANDARD.decode(stream.chunk).unwrap()),
                    Message::ExecResult(result) => { assert_eq!(result.exit_code, Some(0)); break; },
                    other => panic!("unexpected {other:?}"),
                }
            }
        }
        assert_eq!(output, b"hello\n");
        drop(session);
        let (socket, _) = listener.accept().await.unwrap();
        let mut session = acceptor.accept(socket).await.unwrap();
        session.serve_hello(&HelloPolicy::default()).await.unwrap();
        assert!(matches!(session.next().await.unwrap(), Event::Message(e) if e.node == "node" && matches!(e.message, Message::InventoryReport(_))));
        assert!(matches!(session.next().await.unwrap(), Event::Message(e) if e.node == "node/wsl" && matches!(e.message, Message::InventoryReport(_))));
        stop.send(()).unwrap();
        client.await.unwrap().unwrap();
    }).await.unwrap();
}

#[tokio::test]
async fn stalled_child_does_not_block_parent_and_reports_backpressure() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (listener, acceptor, credentials) = fixture(CertStatus::Valid).await;
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let script = "printf '%s\\n' '{\"v\":1,\"id\":\"ready\",\"node\":\"x\",\"type\":\"heartbeat\",\"payload\":{\"timestamp_ms\":1}}'; exec sleep 30";
        let child = nova_client::run::ChildConfig { name: "wsl".into(), program: "sh".into(), args: vec!["-c".into(), script.into()] };
        let client = tokio::spawn(nova_client::run::serve_with_child(credentials, Config::new("node"), async { let _ = stopped.await; }, Some(child)));
        let (socket, _) = listener.accept().await.unwrap();
        let mut session = acceptor.accept(socket).await.unwrap();
        session.serve_hello(&HelloPolicy::default()).await.unwrap();
        loop { if matches!(session.next().await.unwrap(), Event::Message(e) if e.node == "node" && matches!(e.message, Message::InventoryReport(_))) { break; } }
        for i in 0..66 {
            session.send(&Envelope::new(format!("child-{i}"), "node/wsl", None, Message::FsList(nova_proto::FsList { path: "x".repeat(100_000) }))).await.unwrap();
        }
        session.send(&Envelope::new("local", "node", None, Message::FsList(nova_proto::FsList { path: ".".into() }))).await.unwrap();
        let mut local = false;
        let mut busy = false;
        let mut timed_out = 0;
        while !local || !busy || timed_out < 65 {
            let Event::Message(reply) = session.next().await.unwrap() else { continue };
            if reply.r#ref.as_deref() == Some("local") {
                assert_eq!(reply.node, "node");
                assert!(matches!(reply.message, Message::FsResult(_)));
                assert_eq!(timed_out, 0, "local request must finish before the child write timeout");
                local = true;
            } else if let Message::Error(error) = reply.message {
                assert_eq!(reply.node, "node/wsl");
                assert_eq!(reply.r#ref, error.r#ref);
                if error.code == nova_proto::ErrorCode::Busy {
                    assert_eq!(error.message, "child wsl is busy");
                    busy = true;
                } else {
                    assert_eq!(error.code, nova_proto::ErrorCode::Offline);
                    assert_eq!(error.message, "child wsl did not accept the request in time");
                    timed_out += 1;
                }
            }
        }
        stop.send(()).unwrap();
        client.await.unwrap().unwrap();
    }).await.unwrap();
}

#[tokio::test]
async fn child_terminal_survives_parent_disconnect() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (listener, acceptor, credentials) = fixture(CertStatus::Valid).await;
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let script = "read line; sleep 2; printf '%s\\n' '{\"v\":1,\"id\":\"done\",\"node\":\"x\",\"ref\":\"request\",\"type\":\"error\",\"payload\":{\"code\":\"invalid\",\"message\":\"test\",\"ref\":\"request\"}}'; exec cat >/dev/null";
        let child = nova_client::run::ChildConfig { name: "wsl".into(), program: "sh".into(), args: vec!["-c".into(), script.into()] };
        let client = tokio::spawn(nova_client::run::serve_with_child(credentials, Config::new("node"), async { let _ = stopped.await; }, Some(child)));
        let (socket, _) = listener.accept().await.unwrap();
        let mut session = acceptor.accept(socket).await.unwrap();
        session.serve_hello(&HelloPolicy::default()).await.unwrap();
        assert!(matches!(session.next().await.unwrap(), Event::Message(e) if matches!(e.message, Message::InventoryReport(_))));
        session.send(&Envelope::new("request", "node/wsl", None, Message::FsList(nova_proto::FsList { path: ".".into() }))).await.unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        drop(session);
        tokio::time::sleep(Duration::from_secs(3)).await;
        let (socket, _) = listener.accept().await.unwrap();
        let mut session = acceptor.accept(socket).await.unwrap();
        session.serve_hello(&HelloPolicy::default()).await.unwrap();
        let reply = tokio::time::timeout(Duration::from_secs(3), async { loop { if let Event::Message(e) = session.next().await.unwrap() { if e.r#ref.as_deref() == Some("request") { break e; } } } }).await.unwrap();
        assert_eq!(reply.node, "node/wsl");
        let Message::Error(error) = reply.message else { panic!("expected error") };
        assert_eq!(error.message, "test");
        assert_eq!(error.r#ref.as_deref(), Some("request"));
        stop.send(()).unwrap();
        client.await.unwrap().unwrap();
    }).await.unwrap();
}

#[tokio::test]
async fn unavailable_child_returns_offline() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (listener, acceptor, credentials) = fixture(CertStatus::Valid).await;
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let child = nova_client::run::ChildConfig { name: "wsl".into(), program: "/nonexistent/nova-child".into(), args: vec![] };
        let client = tokio::spawn(nova_client::run::serve_with_child(credentials, Config::new("node"), async { let _ = stopped.await; }, Some(child)));
        let (socket, _) = listener.accept().await.unwrap();
        let mut session = acceptor.accept(socket).await.unwrap();
        session.serve_hello(&HelloPolicy::default()).await.unwrap();
        assert!(matches!(session.next().await.unwrap(), Event::Message(e) if matches!(e.message, Message::InventoryReport(_))));
        session.send(&Envelope::new("missing", "node/wsl", None, Message::ExecRequest(ExecRequest { command: ExecCommand::Shell { line: "echo wrong".into() }, cwd: None, env: BTreeMap::new(), stdin: false, timeout_secs: None, max_output_bytes: None }))).await.unwrap();
        let Event::Message(reply) = session.next().await.unwrap() else { panic!("missing reply") };
        assert_eq!(reply.node, "node/wsl");
        assert_eq!(reply.r#ref.as_deref(), Some("missing"));
        let Message::Error(error) = reply.message else { panic!("expected error") };
        assert_eq!(error.code, nova_proto::ErrorCode::Offline);
        assert_eq!(error.message, "child wsl is not running");
        assert_eq!(error.r#ref.as_deref(), Some("missing"));
        stop.send(()).unwrap();
        client.await.unwrap().unwrap();
    }).await.unwrap();
}
