#![cfg(unix)]

use nova_core::daemon::{init, serve::{self, Config}};
use nova_pair::{Announcement, Announcer, App, ClientInfo, PairingClient};
use serde_json::{json, Value};
use std::{sync::Arc, time::{Duration, SystemTime, UNIX_EPOCH}};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

struct Noop;
impl Announcer for Noop {
    fn announce(&self, _: &Announcement) -> std::io::Result<()> { Ok(()) }
    fn withdraw(&self) {}
}

#[tokio::test]
async fn multi_listen_pairing_bundle_and_control_connections() {
    tokio::time::timeout(Duration::from_secs(90), async {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("core");
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
        init::init(&dir, &["127.0.0.1".into()], now).unwrap();
        let first = "127.0.0.1:0".parse().unwrap();
        let busy = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let second = busy.local_addr().unwrap();
        let server = serve::start_multi(Config { state_dir: dir.clone(), listen: first }, vec![first, second]).await.unwrap();
        assert_eq!(server.local_addrs.len(), 2);
        assert_eq!(server.local_addr, server.local_addrs[0]);
        let client = PairingClient::open(&tmp.path().join("control"), App::Control, ClientInfo { name: "Control".into(), os: "test".into(), user: "user".into() }).unwrap();
        let listening = client.start(Arc::new(Noop), "127.0.0.1:0".parse().unwrap()).await.unwrap();
        let stream = tokio::net::UnixStream::connect(dir.join("operator.sock")).await.unwrap();
        let (reader, mut writer) = stream.into_split();
        let mut reader = BufReader::new(reader).lines();
        writer.write_all(format!("{}\n", json!({"id":1,"op":"node.add","address":listening.endpoint.to_string()})).as_bytes()).await.unwrap();
        let added: Value = serde_json::from_str(&reader.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(added["ok"], true, "{added}");
        let id = added["pending_node"]["id"].as_str().unwrap();
        writer.write_all(format!("{}\n", json!({"id":2,"op":"node.approve","node_id":id,"fingerprint":client.fingerprint(),"role":"control"})).as_bytes()).await.unwrap();
        let approved: Value = serde_json::from_str(&reader.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(approved["ok"], true, "{approved}");
        listening.wait().await;
        let creds = client.bound_credentials().unwrap().unwrap();
        assert_eq!(creds.core_addrs, server.local_addrs.iter().map(ToString::to_string).collect::<Vec<_>>());
        assert!(tokio::net::TcpStream::connect(server.local_addr).await.is_ok());
        drop(busy);
        tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                if tokio::net::TcpStream::connect(second).await.is_ok() { break; }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }).await.expect("second listener should be retried");
        let tls = Arc::new(nova_pki::client_config(&creds.ca_cert_der, creds.client_cert_chain.into_iter().map(Into::into).collect(), &creds.key).unwrap());
        let hello = nova_proto::Hello { node_id: creds.node_id.clone(), client_version: "test".into(), protocol_version: nova_proto::PROTOCOL_VERSION, protocol_minor: nova_proto::PROTOCOL_MINOR, os: "test".into(), child_nodes: vec![], app: Some("control".into()), capabilities: Some(nova_proto::Capabilities { audio_out: Some(Default::default()), ..Default::default() }) };
        for addr in &server.local_addrs {
            let dial = nova_link::Dialer::new(addr.to_string(), addr.ip().to_string(), tls.clone(), nova_link::Config::new(&creds.node_id));
            let (_session, _ack) = dial.connect(&hello, Some(1)).await.expect("control connection must succeed");
        }
        server.shutdown().await;
    }).await.unwrap();
}

#[tokio::test]
async fn duplicate_addresses_are_rejected() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    init::init(&dir, &["127.0.0.1".into()], 1_700_000_000).unwrap();
    let addr = "127.0.0.1:0".parse().unwrap();
    let error = match serve::start_multi(Config { state_dir: dir, listen: addr }, vec![addr, addr]).await {
        Ok(server) => { server.shutdown().await; panic!("duplicate must fail") },
        Err(error) => error,
    };
    assert!(error.to_string().contains("duplicate listener address"));
}

#[tokio::test]
async fn busy_first_fails_with_address_and_does_not_bind_second() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    init::init(&dir, &["127.0.0.1".into()], 1_700_000_000).unwrap();
    let busy = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let first = busy.local_addr().unwrap();
    let spare = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let second = spare.local_addr().unwrap();
    drop(spare);
    let error = match serve::start_multi(Config { state_dir: dir, listen: first }, vec![first, second]).await {
        Ok(server) => { server.shutdown().await; panic!("busy first must fail") },
        Err(error) => error,
    };
    assert!(error.to_string().contains(&first.to_string()), "{error}");
    let _free = tokio::net::TcpListener::bind(second).await.unwrap();
}

#[tokio::test]
async fn single_listen_cli_reports_bound_address() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    init::init(&dir, &["127.0.0.1".into()], 1_700_000_000).unwrap();
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_nova-core")).args(["serve", "--state-dir"]).arg(&dir).args(["--listen", "127.0.0.1:0"]).stderr(std::process::Stdio::piped()).kill_on_drop(true).spawn().unwrap();
    let mut lines = BufReader::new(child.stderr.take().unwrap()).lines();
    let line = tokio::time::timeout(Duration::from_secs(5), async { loop { let line = lines.next_line().await.unwrap().unwrap(); if line.starts_with("listening on ") || line.starts_with("configured listener ") { break line; } } }).await.unwrap();
    let addr: std::net::SocketAddr = line.strip_prefix("listening on ").expect(&line).parse().unwrap();
    assert!(tokio::net::TcpStream::connect(addr).await.is_ok());
    child.kill().await.unwrap();
}

#[tokio::test]
async fn retry_cli_logs_only_after_bind() {
    let tmp = tempfile::tempdir().unwrap(); let dir = tmp.path().join("core");
    init::init(&dir, &["127.0.0.1".into()], 1_700_000_000).unwrap();
    let busy = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap(); let second = busy.local_addr().unwrap();
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_nova-core")).args(["serve", "--state-dir"]).arg(&dir).args(["--listen", &format!("127.0.0.1:0,{second}")]).stderr(std::process::Stdio::piped()).kill_on_drop(true).spawn().unwrap();
    let mut lines = BufReader::new(child.stderr.take().unwrap()).lines();
    tokio::time::timeout(Duration::from_secs(5), async { loop { let line = lines.next_line().await.unwrap().unwrap(); assert_ne!(line, format!("listening on {second}")); if line.contains("retrying in background") { break; } } }).await.unwrap();
    drop(busy);
    tokio::time::timeout(Duration::from_secs(60), async { loop { if lines.next_line().await.unwrap().unwrap() == format!("listening on {second}") { break; } } }).await.unwrap();
    child.kill().await.unwrap();
}

#[tokio::test]
async fn single_listen_keeps_original_public_address() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
    init::init(&dir, &["127.0.0.1".into()], now).unwrap();
    let server = serve::start(Config { state_dir: dir, listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
    assert_eq!(server.local_addrs, vec![server.local_addr]);
    server.shutdown().await;
}
