#![cfg(target_os = "linux")]
use std::{sync::Arc, time::Duration};
use nova_core::daemon::{init, pwa::{PwaCertStore, PwaConfig}, serve::{self, Config,
    AnnouncementConfig}};
use tokio::{io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt}, net::TcpListener};
use tokio_rustls::{rustls, TlsConnector};

const NAME: &str = "nova.example.ts.net";

async fn operator(state: &std::path::Path, socket: &str) -> serde_json::Value {
    let mut stream = tokio::net::UnixStream::connect(state.join(socket)).await.unwrap();
    stream.write_all(b"{\"id\":1,\"op\":\"pwa.code\"}\n").await.unwrap();
    let mut line = String::new();
    tokio::io::BufReader::new(stream).read_line(&mut line).await.unwrap();
    serde_json::from_str(&line).unwrap()
}

#[tokio::test]
async fn code_replaces_and_pairs_and_is_not_audited() {
    let tmp = tempfile::tempdir().unwrap();
    let state = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&state, &["127.0.0.1".into()], now).unwrap();
    let key = rcgen::KeyPair::generate().unwrap();
    let cert = rcgen::CertificateParams::new(vec![NAME.to_owned()]).unwrap()
        .self_signed(&key).unwrap();
    PwaCertStore::new(state.join("pwa"), NAME).unwrap()
        .replace(format!("{}{}", cert.pem(), key.serialize_pem()).as_bytes(), now).unwrap();
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut roots = rustls::RootCertStore::empty();
    roots.add(cert.der().clone()).unwrap();
    let client = Arc::new(rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions().unwrap().with_root_certificates(roots)
        .with_no_client_auth());
    let reserved = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = reserved.local_addr().unwrap();
    drop(reserved);
    let listen = "127.0.0.1:0".parse().unwrap();
    let core = serve::start_with_pwa(Config { state_dir: state.clone(), listen }, vec![listen],
        None, AnnouncementConfig::default(), None,
        Ok(Some(PwaConfig::for_tests(addr, NAME)))).await.unwrap();
    let first = operator(&state, "operator.sock").await;
    let second = operator(&state, "operator.sock").await;
    assert_eq!(first["ok"], true, "{first}");
    assert_eq!(second["ok"], true, "{second}");
    assert_eq!(second["expires_in"], 600);
    let origin = format!("https://{NAME}:{}", addr.port());
    assert_eq!(second["origin"], origin);
    let old = first["code"].as_str().unwrap();
    let new = second["code"].as_str().unwrap();
    assert_ne!(old, new);
    for (code, expected) in [(old, false), (new, true)] {
        let tcp = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if let Ok(tcp) = tokio::net::TcpStream::connect(addr).await { break tcp; }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }).await.unwrap();
        let mut tls = TlsConnector::from(client.clone()).connect(NAME.try_into().unwrap(), tcp)
            .await.unwrap();
        let body = serde_json::json!({"code":code,"name":"phone"}).to_string();
        let request = format!("POST /api/pair HTTP/1.1\r\nHost: {NAME}:{}\r\n\
            Connection: close\r\nOrigin: {origin}\r\nContent-Type: application/json\r\n\
            Content-Length: {}\r\n\r\n{body}", addr.port(), body.len());
        tls.write_all(request.as_bytes()).await.unwrap();
        let mut bytes = Vec::new();
        tls.read_to_end(&mut bytes).await.unwrap();
        let response = String::from_utf8(bytes).unwrap();
        assert_eq!(response.starts_with("HTTP/1.1 200"), expected, "{response}");
        if !expected { assert!(response.contains("wrong"), "{response}"); }
    }
    let store = nova_core::storage::Store::open(state.join("core.db")).unwrap();
    let audit = store.list_audit().unwrap();
    let entries: Vec<_> = audit.iter().filter(|entry| entry.action == "pwa.code").collect();
    assert_eq!(entries.len(), 2);
    for entry in entries {
        assert_eq!(entry.actor, "operator");
        assert_eq!(entry.params_json, "{}");
        assert!(!format!("{entry:?}").contains(old));
        assert!(!format!("{entry:?}").contains(new));
    }
    let brain = operator(&state, "brain/ipc/operator.sock").await;
    assert_eq!(brain["error"]["code"], "forbidden");
    let live = operator(&state, "operator.sock").await;
    let live_code = live["code"].as_str().unwrap();
    rusqlite::Connection::open(state.join("core.db")).unwrap()
        .execute_batch("CREATE TRIGGER reject_pwa_audit BEFORE INSERT ON audit_log \
        WHEN NEW.action = 'pwa.code' BEGIN SELECT RAISE(FAIL, 'audit failure'); END;")
        .unwrap();
    let refused = operator(&state, "operator.sock").await;
    assert_eq!(refused["ok"], false);
    assert_eq!(refused["error"]["message"], "No se pudo registrar la auditoría.");
    assert!(refused.get("code").is_none());
    let tcp = tokio::net::TcpStream::connect(addr).await.unwrap();
    let mut tls = TlsConnector::from(client).connect(NAME.try_into().unwrap(), tcp).await.unwrap();
    let body = serde_json::json!({"code":live_code,"name":"phone"}).to_string();
    let request = format!("POST /api/pair HTTP/1.1\r\nHost: {NAME}:{}\r\n\
        Connection: close\r\nOrigin: {origin}\r\nContent-Type: application/json\r\n\
        Content-Length: {}\r\n\r\n{body}", addr.port(), body.len());
    tls.write_all(request.as_bytes()).await.unwrap();
    let mut bytes = Vec::new();
    tls.read_to_end(&mut bytes).await.unwrap();
    let response = String::from_utf8(bytes).unwrap();
    assert!(response.starts_with("HTTP/1.1 403"), "{response}");
    assert!(response.contains("no_code"), "{response}");
    drop(store);
    core.shutdown().await;
}

#[tokio::test]
async fn disabled_pwa_returns_error() {
    let tmp = tempfile::tempdir().unwrap();
    let state = tmp.path().join("core");
    init::init(&state, &["127.0.0.1".into()], chrono::Utc::now().timestamp()).unwrap();
    let listen = "127.0.0.1:0".parse().unwrap();
    let core = serve::start(Config { state_dir: state.clone(), listen }).await.unwrap();
    let response = operator(&state, "operator.sock").await;
    assert_eq!(response["ok"], false);
    assert_eq!(response["error"]["message"], "La PWA no está activada en este Nova.");
    core.shutdown().await;
}
