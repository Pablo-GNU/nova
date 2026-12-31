#![cfg(unix)]

use nova_core::{daemon::{init, serve::{self, Config}, web::{AdminConfig, AdminLimits, AdminNet}},
    storage::Store};
use std::{sync::Arc, time::{Duration, SystemTime, UNIX_EPOCH}};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_rustls::rustls::{self, client::danger::{HandshakeSignatureValid, ServerCertVerified,
    ServerCertVerifier}, pki_types::{CertificateDer, ServerName, UnixTime}, DigitallySignedStruct,
    Error, SignatureScheme};

#[derive(Debug)]
struct AnyCertificate;

impl ServerCertVerifier for AnyCertificate {
    fn verify_server_cert(&self, _: &CertificateDer<'_>, _: &[CertificateDer<'_>],
        _: &ServerName<'_>, _: &[u8], _: UnixTime) -> Result<ServerCertVerified, Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(&self, message: &[u8], cert: &CertificateDer<'_>,
        signature: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, Error> {
        rustls::crypto::verify_tls12_signature(message, cert, signature,
            &rustls::crypto::ring::default_provider().signature_verification_algorithms)
    }

    fn verify_tls13_signature(&self, message: &[u8], cert: &CertificateDer<'_>,
        signature: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, Error> {
        rustls::crypto::verify_tls13_signature(message, cert, signature,
            &rustls::crypto::ring::default_provider().signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        rustls::crypto::ring::default_provider().signature_verification_algorithms
            .supported_schemes()
    }
}

async fn start_fixture(admin_listen: std::net::SocketAddr, net: AdminNet,
    mut limits: AdminLimits) -> (tempfile::TempDir, Store, serve::ServeHandle) {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
    init::init(&dir, &["127.0.0.1".into()], now).unwrap();
    limits.credential_poll = Duration::from_millis(40);
    limits.bind_retry = Duration::from_millis(60);
    let listen = "127.0.0.1:0".parse().unwrap();
    let admin = AdminConfig { listen: admin_listen, net, limits };
    let server = serve::start_with_admin(Config { state_dir: dir.clone(), listen },
        vec![listen], Some(admin)).await.unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    (tmp, store, server)
}

fn enable(store: &Store) {
    store.set_setting("web.credentials", r#"{"user":"admin","hash":"test","generation":1}"#)
        .unwrap();
}

async fn bound(server: &serve::ServeHandle) -> std::net::SocketAddr {
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            if let Some(addr) = server.admin_addr() { break addr; }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }).await.expect("admin listener did not start")
}

async fn set_password(dir: &std::path::Path, password: &str) {
    use tokio::io::AsyncBufReadExt;
    let stream = tokio::net::UnixStream::connect(dir.join("core/operator.sock")).await.unwrap();
    let (reader, mut writer) = stream.into_split();
    let request = serde_json::json!({"id": 1, "op": "web.password", "user": "admin",
        "password": password});
    writer.write_all(format!("{request}\n").as_bytes()).await.unwrap();
    let mut lines = tokio::io::BufReader::new(reader).lines();
    let response: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap()
        .unwrap()).unwrap();
    assert_eq!(response["ok"], true, "{response}");
}

async fn request_bytes(
    address: std::net::SocketAddr,
    method: &str,
    path: &str,
    headers: &str,
    body: &str,
) -> (String, Vec<u8>) {
    request_bytes_with_timeout(address, method, path, headers, body, Duration::from_secs(5)).await
}

async fn request_bytes_with_timeout(
    address: std::net::SocketAddr, method: &str, path: &str, headers: &str, body: &str,
    timeout: Duration,
) -> (String, Vec<u8>) {
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider())).with_safe_default_protocol_versions().unwrap()
        .dangerous().with_custom_certificate_verifier(Arc::new(AnyCertificate))
        .with_no_client_auth();
    let stream = tokio::net::TcpStream::connect(address).await.unwrap();
    let mut tls = tokio_rustls::TlsConnector::from(Arc::new(config))
        .connect(ServerName::try_from("127.0.0.1").unwrap(), stream).await.unwrap();
    let request = format!("{method} {path} HTTP/1.1\r\nHost: {address}\r\n\
        Connection: close\r\nContent-Length: {}\r\n{headers}\r\n{body}", body.len());
    tls.write_all(request.as_bytes()).await.unwrap();
    let mut bytes = Vec::new();
    tokio::time::timeout(timeout, tls.read_to_end(&mut bytes)).await.unwrap()
        .unwrap();
    let split = bytes.windows(4).position(|part| part == b"\r\n\r\n").unwrap();
    let head = String::from_utf8(bytes[..split].to_vec()).unwrap();
    (head, bytes[split + 4..].to_vec())
}

async fn request(address: std::net::SocketAddr, method: &str, path: &str, headers: &str,
    body: &str) -> (String, serde_json::Value) {
    let (head, body) = request_bytes(address, method, path, headers, body).await;
    (head, serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null))
}

async fn web_pwa_pair(address: std::net::SocketAddr, code: &str) -> (String, String) {
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider())).with_safe_default_protocol_versions().unwrap()
        .dangerous().with_custom_certificate_verifier(Arc::new(AnyCertificate))
        .with_no_client_auth();
    let stream = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Ok(stream) = tokio::net::TcpStream::connect(address).await { break stream; }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }).await.unwrap();
    let mut tls = tokio_rustls::TlsConnector::from(Arc::new(config))
        .connect(ServerName::try_from("nova.example.ts.net").unwrap(), stream).await.unwrap();
    let body = serde_json::json!({"code":code,"name":"iPhone"}).to_string();
    let request = format!("POST /api/pair HTTP/1.1\r\nHost: nova.example.ts.net:{}\r\n\
        Origin: https://nova.example.ts.net:{}\r\nContent-Type: application/json\r\n\
        Connection: close\r\nContent-Length: {}\r\n\r\n{body}",
        address.port(), address.port(), body.len());
    tls.write_all(request.as_bytes()).await.unwrap();
    let mut bytes = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), tls.read_to_end(&mut bytes)).await.unwrap()
        .unwrap();
    let response = String::from_utf8(bytes).unwrap();
    let (head, body) = response.split_once("\r\n\r\n").unwrap();
    (head.to_owned(), body.to_owned())
}

#[tokio::test(flavor = "multi_thread")]
async fn web_pwa_code_protections_and_lifecycle() {
    use nova_core::daemon::{pwa::{PwaCertStore, PwaConfig}, serve::AnnouncementConfig};
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
    init::init(&dir, &["127.0.0.1".into()], now).unwrap();
    let listen = "127.0.0.1:0".parse().unwrap();
    let admin = AdminConfig { listen, net: AdminNet::for_listen(listen),
        limits: AdminLimits::default() };
    let reserved = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let pwa_address = reserved.local_addr().unwrap();
    drop(reserved);
    let key = rcgen::KeyPair::generate().unwrap();
    let cert = rcgen::CertificateParams::new(vec!["nova.example.ts.net".into()]).unwrap()
        .self_signed(&key).unwrap();
    PwaCertStore::new(dir.join("pwa"), "nova.example.ts.net").unwrap()
        .replace(format!("{}{}", cert.pem(), key.serialize_pem()).as_bytes(), now).unwrap();
    let pwa = PwaConfig::for_tests(pwa_address, "nova.example.ts.net");
    let server = serve::start_with_pwa(Config { state_dir: dir.clone(), listen }, vec![listen],
        Some(admin), AnnouncementConfig::default(), None, Ok(Some(pwa))).await.unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    set_password(tmp.path(), "test-password-123").await;
    let address = bound(&server).await;
    let (auth, _) = pairing_login(address).await;
    let base = format!("Origin: https://{address}\r\nContent-Type: application/json\r\n");
    let no_csrf = auth.lines().filter(|line| !line.starts_with("X-Nova-CSRF:"))
        .map(|line| format!("{line}\r\n")).collect::<String>();
    let wrong = auth.replace(&format!("https://{address}"), "https://foreign.invalid");
    for path in ["/api/devices/pwa/code", "/api/devices/pwa/cancel"] {
        for (headers, status) in [(&base, 401), (&no_csrf, 403), (&wrong, 403)] {
            let (head, _) = request(address, "POST", path, headers, "{}").await;
            assert!(head.starts_with(&format!("HTTP/1.1 {status}")), "{head}");
        }
    }
    let (_, before) = request(address, "GET", "/api/devices", &no_csrf, "").await;
    assert_eq!(before["pwa"]["origin"], format!("https://nova.example.ts.net:{}",
        pwa_address.port()));
    assert!(before["pwa"]["code_expires_in"].is_null());
    let (head, created) = request(address, "POST", "/api/devices/pwa/code", &auth, "{}").await;
    assert!(head.starts_with("HTTP/1.1 200"), "{head} {created}");
    assert!(head.to_ascii_lowercase().contains("cache-control: no-store"));
    assert_eq!(created["expires_in"], 600);
    let code = created["code"].as_str().unwrap();
    let (_, listed) = request(address, "GET", "/api/devices", &no_csrf, "").await;
    assert!(listed["pwa"]["code_expires_in"].as_u64().unwrap() > 0);
    assert!(!listed.to_string().contains(code));
    let (head, _) = web_pwa_pair(pwa_address, code).await;
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    let (_, paired) = request(address, "GET", "/api/devices", &no_csrf, "").await;
    let phone = paired["devices"].as_array().unwrap().iter()
        .find(|device| device["name"] == "iPhone").unwrap();
    assert_eq!(phone["approver"], false);
    let (_, next) = request(address, "POST", "/api/devices/pwa/code", &auth, "{}").await;
    let cancelled = next["code"].as_str().unwrap();
    let (head, _) = request(address, "POST", "/api/devices/pwa/cancel", &auth, "{}").await;
    assert!(head.starts_with("HTTP/1.1 204"), "{head}");
    let (_, after) = request(address, "GET", "/api/devices", &no_csrf, "").await;
    assert!(after["pwa"]["code_expires_in"].is_null());
    let (head, body) = web_pwa_pair(pwa_address, cancelled).await;
    assert!(head.starts_with("HTTP/1.1 403"), "{head}");
    assert!(body.contains("no_code"), "{body}");
    let (_, live) = request(address, "POST", "/api/devices/pwa/code", &auth, "{}").await;
    let live_code = live["code"].as_str().unwrap();
    rusqlite::Connection::open(dir.join("core.db")).unwrap().execute_batch(
        "CREATE TRIGGER reject_pwa_cancel BEFORE INSERT ON audit_log \
         WHEN NEW.action = 'web.pwa_code_cancel' BEGIN SELECT RAISE(FAIL, 'audit failure'); END;")
        .unwrap();
    let (head, _) = request(address, "POST", "/api/devices/pwa/cancel", &auth, "{}").await;
    assert!(head.starts_with("HTTP/1.1 503"), "{head}");
    let (_, after) = request(address, "GET", "/api/devices", &no_csrf, "").await;
    assert!(after["pwa"]["code_expires_in"].is_null());
    let (head, body) = web_pwa_pair(pwa_address, live_code).await;
    assert!(head.starts_with("HTTP/1.1 403"), "{head}");
    assert!(body.contains("no_code"), "{body}");
    let (_, live) = request(address, "POST", "/api/devices/pwa/code", &auth, "{}").await;
    let live_code = live["code"].as_str().unwrap();
    rusqlite::Connection::open(dir.join("core.db")).unwrap().execute_batch(
        "CREATE TRIGGER reject_web_pwa BEFORE INSERT ON audit_log \
         WHEN NEW.action = 'web.pwa_code' BEGIN SELECT RAISE(FAIL, 'audit failure'); END;")
        .unwrap();
    let (head, failure) = request(address, "POST", "/api/devices/pwa/code", &auth, "{}").await;
    assert!(head.starts_with("HTTP/1.1 503"), "{head}");
    assert!(failure.get("code").is_none());
    let (head, body) = web_pwa_pair(pwa_address, live_code).await;
    assert!(head.starts_with("HTTP/1.1 403"), "{head}");
    assert!(body.contains("no_code"), "{body}");
    let rows = store.list_audit().unwrap();
    for action in ["web.pwa_code", "web.pwa_code_cancel"] {
        let row = rows.iter().find(|row| row.action == action && row.outcome == "ok").unwrap();
        assert_eq!(row.actor, "web:admin");
        assert!(!format!("{row:?}").contains(code));
    }
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn web_pwa_code_off() {
    let listen = "127.0.0.1:0".parse().unwrap();
    let (dir, _, server) = start_fixture(listen, AdminNet::for_listen(listen),
        AdminLimits::default()).await;
    set_password(dir.path(), "test-password-123").await;
    let address = bound(&server).await;
    let (auth, _) = pairing_login(address).await;
    let (_, devices) = request(address, "GET", "/api/devices", &auth, "").await;
    assert!(devices.get("pwa").unwrap().is_null());
    let (head, value) = request(address, "POST", "/api/devices/pwa/code", &auth, "{}").await;
    assert!(head.starts_with("HTTP/1.1 503"), "{head}");
    assert_eq!(value["message"], "La PWA no está activada en este Nova.");
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn post_bodies_reject_unknown_fields_and_non_objects() {
    use nova_core::brain_jobs::BrainJobs;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let listen = "127.0.0.1:0".parse().unwrap();
    let (dir, store, server) = start_fixture(listen, AdminNet::for_listen(listen),
        AdminLimits::default()).await;
    set_password(dir.path(), "test-password-123").await;
    let address = bound(&server).await;
    let (auth, _) = pairing_login(address).await;
    let calls = Arc::new(AtomicUsize::new(0));
    let observed = calls.clone();
    server.set_brain_jobs_for_test(Arc::new(BrainJobs::new(
        move |_, _: &mut dyn FnMut(&[u8])| { observed.fetch_add(1, Ordering::SeqCst); 0 },
        || false, dir.path().join("strict.lock"), || 42)));
    let login = format!("Origin: https://{address}\r\nContent-Type: application/json\r\n");
    for (path, body, status, headers) in [
        ("/api/login", r#"{"user":"admin","password":"test-password-123","extra":1}"#, 400,
            login.as_str()),
        ("/api/logout", r#"{"extra":1}"#, 400, auth.as_str()),
        ("/api/brain/job", r#"{"kind":"upgrade","dry_run":true}"#, 400, auth.as_str()),
        ("/api/devices/pair", r#"{"address":"localhost","extra":1}"#, 422, auth.as_str()),
        ("/api/devices/pair/confirm", r#"{"request":"x","extra":1}"#, 422, auth.as_str()),
        ("/api/devices/pair/cancel", r#"{"request":"x","extra":1}"#, 422, auth.as_str()),
        ("/api/devices/remove", r#"{"id":"x","name":"x","extra":1}"#, 422, auth.as_str()),
        ("/api/restart", r#"{"confirm":true,"extra":1}"#, 422, auth.as_str()),
        ("/api/brain/job", "[]", 400, auth.as_str()),
        ("/api/restart", "\"hello\"", 422, auth.as_str()),
    ] {
        let (head, result) = request(address, "POST", path, headers, body).await;
        assert!(head.starts_with(&format!("HTTP/1.1 {status}")), "{path}: {head} {result}");
        assert_eq!(result["error"], "invalid");
    }
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert!(!store.list_audit().unwrap().iter()
        .any(|row| row.action == "web.brain.job" && row.outcome == "ok"));
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn provider_routes_require_session_and_validate_changes() {
    let listen = "127.0.0.1:0".parse().unwrap();
    let (dir, store, server) = start_fixture(listen, AdminNet::for_listen(listen),
        AdminLimits::default()).await;
    set_password(dir.path(), "test-password-123").await;
    let address = bound(&server).await;
    let (head, _) = request(address, "GET", "/api/providers", "", "").await;
    assert!(head.starts_with("HTTP/1.1 401"), "{head}");
    let anonymous = format!("Origin: https://{address}\r\nContent-Type: application/json\r\n");
    let (head, _) = request(address, "POST", "/api/providers/login", &anonymous,
        r#"{"provider":"maple","method":"oauth"}"#).await;
    assert!(head.starts_with("HTTP/1.1 401"), "{head}");
    assert!(!store.list_audit().unwrap().iter()
        .any(|row| row.action.starts_with("web.provider.")));
    let (headers, _) = pairing_login(address).await;
    let wrong = headers.replace("X-Nova-CSRF:", "X-Wrong-CSRF:");
    let (head, _) = request(address, "POST", "/api/providers/login", &wrong,
        r#"{"provider":"maple","method":"oauth"}"#).await;
    assert!(head.starts_with("HTTP/1.1 403"), "{head}");
    let (head, result) = request(address, "POST", "/api/providers/login", &headers,
        r#"{"provider":"maple","method":"oauth","extra":1}"#).await;
    assert!(head.starts_with("HTTP/1.1 422"), "{head}");
    assert_eq!(result["error"], "invalid");
    let audits: Vec<_> = store.list_audit().unwrap().into_iter()
        .filter(|row| row.action == "web.provider.login").collect();
    assert_eq!(audits.len(), 2);
    assert!(audits.iter().all(|row| row.actor == "web:admin" && row.outcome == "refused"));
    server.shutdown().await;
}

struct SlowProviderLauncher { list_started: std::path::PathBuf, login_started: std::path::PathBuf }
impl nova_core::provider_login::Launcher for SlowProviderLauncher {
    fn command(&self) -> Result<std::process::Command, &'static str> {
        let mut command = std::process::Command::new("node");
        command.args(["-e", r#"
          const fs = require('fs');
          require('readline').createInterface({input:process.stdin}).on('line', line => {
            const r = JSON.parse(line);
            if (r.command === 'list') {
              fs.writeFileSync(process.env.LIST, 'started');
              setTimeout(() => console.log(JSON.stringify({event:'list', providers:[
                {id:'maple',name:'Maple',oauth:true,api_key:true,connected:false}]})), 1000);
            }
            if (r.command === 'login' || r.command === 'logout') {
              fs.writeFileSync(process.env.LOGIN, 'started');
              console.log(JSON.stringify({event:'progress'}));
            }
          });
        "#]);
        command.env("LIST", &self.list_started).env("LOGIN", &self.login_started);
        Ok(command)
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn provider_login_does_not_start_after_logout_during_list() {
    use nova_core::{brain_jobs::BrainJobs, provider_login::{Launcher, ProviderLogin}};
    let listen = "127.0.0.1:0".parse().unwrap();
    let (dir, store, server) = start_fixture(listen, AdminNet::for_listen(listen),
        AdminLimits::default()).await;
    set_password(dir.path(), "test-password-123").await;
    let address = bound(&server).await;
    let path = dir.path().join("slow-provider.lock");
    let list_started = dir.path().join("list-started");
    let login_started = dir.path().join("login-started");
    let jobs = Arc::new(BrainJobs::new(|_, _: &mut dyn FnMut(&[u8])| 0,
        || false, path.clone(), || 0));
    let launcher = Box::new(SlowProviderLauncher {
        list_started: list_started.clone(), login_started: login_started.clone(),
    }) as Box<dyn Launcher + Send + Sync>;
    server.set_providers_for_test(ProviderLogin::new(launcher), jobs, path);
    let (headers, _) = pairing_login(address).await;
    let request_headers = headers.clone();
    let login = tokio::spawn(async move {
        request(address, "POST", "/api/providers/login", &request_headers,
            r#"{"provider":"maple","method":"oauth"}"#).await
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        while !list_started.exists() { tokio::time::sleep(Duration::from_millis(10)).await; }
    }).await.unwrap();
    let (head, _) = request(address, "POST", "/api/logout", &headers, "{}").await;
    assert!(head.starts_with("HTTP/1.1 204"), "{head}");
    let (head, body) = login.await.unwrap();
    assert!(head.starts_with("HTTP/1.1 401"), "{head}");
    assert_eq!(body["error"], "session");
    assert!(!login_started.exists());
    let rows: Vec<_> = store.list_audit().unwrap().into_iter()
        .filter(|row| row.action == "web.provider.login").collect();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].outcome, "refused");
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn provider_logout_does_not_start_after_web_logout_during_list() {
    use nova_core::{brain_jobs::BrainJobs, provider_login::{Launcher, ProviderLogin}};
    let listen = "127.0.0.1:0".parse().unwrap();
    let (dir, store, server) = start_fixture(listen, AdminNet::for_listen(listen),
        AdminLimits::default()).await;
    set_password(dir.path(), "test-password-123").await;
    let address = bound(&server).await;
    let path = dir.path().join("slow-provider.lock");
    let list_started = dir.path().join("list-started");
    let operation_started = dir.path().join("operation-started");
    let jobs = Arc::new(BrainJobs::new(|_, _: &mut dyn FnMut(&[u8])| 0,
        || false, path.clone(), || 0));
    let launcher = Box::new(SlowProviderLauncher {
        list_started: list_started.clone(), login_started: operation_started.clone(),
    }) as Box<dyn Launcher + Send + Sync>;
    server.set_providers_for_test(ProviderLogin::new(launcher), jobs, path);
    let (headers, _) = pairing_login(address).await;
    let request_headers = headers.clone();
    let logout = tokio::spawn(async move {
        request(address, "POST", "/api/providers/logout", &request_headers,
            r#"{"provider":"maple"}"#).await
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        while !list_started.exists() { tokio::time::sleep(Duration::from_millis(10)).await; }
    }).await.unwrap();
    let (head, _) = request(address, "POST", "/api/logout", &headers, "{}").await;
    assert!(head.starts_with("HTTP/1.1 204"), "{head}");
    let (head, body) = logout.await.unwrap();
    assert!(head.starts_with("HTTP/1.1 401"), "{head}");
    assert_eq!(body["error"], "session");
    assert!(!operation_started.exists());
    assert_eq!(store.list_audit().unwrap().iter()
        .filter(|row| row.action == "web.provider.logout").count(), 1);
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn disconnected_provider_login_is_audited_once() {
    use nova_core::{brain_jobs::BrainJobs, provider_login::{Launcher, ProviderLogin}};
    let listen = "127.0.0.1:0".parse().unwrap();
    let (dir, store, server) = start_fixture(listen, AdminNet::for_listen(listen),
        AdminLimits::default()).await;
    set_password(dir.path(), "test-password-123").await;
    let address = bound(&server).await;
    let path = dir.path().join("slow-provider.lock");
    let list_started = dir.path().join("list-started");
    let login_started = dir.path().join("login-started");
    let jobs = Arc::new(BrainJobs::new(|_, _: &mut dyn FnMut(&[u8])| 0,
        || false, path.clone(), || 0));
    let launcher = Box::new(SlowProviderLauncher {
        list_started: list_started.clone(), login_started: login_started.clone(),
    }) as Box<dyn Launcher + Send + Sync>;
    server.set_providers_for_test(ProviderLogin::new(launcher), jobs, path);
    let (headers, _) = pairing_login(address).await;
    let request_task = tokio::spawn(async move {
        request(address, "POST", "/api/providers/login", &headers,
            r#"{"provider":"maple","method":"oauth"}"#).await
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        while !list_started.exists() { tokio::time::sleep(Duration::from_millis(10)).await; }
    }).await.unwrap();
    request_task.abort();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let rows: Vec<_> = store.list_audit().unwrap().into_iter()
                .filter(|row| row.action == "web.provider.login").collect();
            if !rows.is_empty() {
                assert_eq!(rows.len(), 1);
                assert_eq!(rows[0].outcome, "ok");
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while !login_started.exists() { tokio::time::sleep(Duration::from_millis(10)).await; }
    }).await.unwrap();
    server.shutdown().await;
}

struct WebProviderLauncher;
impl nova_core::provider_login::Launcher for WebProviderLauncher {
    fn command(&self) -> Result<std::process::Command, &'static str> {
        let mut command = std::process::Command::new("node");
        command.args(["-e", r#"
          require('readline').createInterface({input:process.stdin}).on('line', line => {
            const r = JSON.parse(line), emit = e => console.log(JSON.stringify(e));
            if (r.command === 'list') emit({event:'list', providers:[{id:'maple',name:'Maple',
              oauth:true,api_key:true,connected:false}]});
            if (r.command === 'login' && r.method === 'oauth') {
              emit({event:'page',url:'https://example.test/'});
              emit({event:'prompt',type:'manual_code',id:'prompt'});
            }
            if (r.command === 'login' && r.method === 'api_key')
              emit({event:'prompt',type:'secret',id:'prompt'});
            if (r.command === 'answer' || r.command === 'logout') emit({event:'done'});
          });
        "#]);
        Ok(command)
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn providers_over_https_are_isolated_and_secret_free() {
    use nova_core::{brain_jobs::BrainJobs, provider_login::{Launcher, ProviderLogin}};
    let listen = "127.0.0.1:0".parse().unwrap();
    let (dir, store, server) = start_fixture(listen, AdminNet::for_listen(listen),
        AdminLimits::default()).await;
    set_password(dir.path(), "test-password-123").await;
    let address = bound(&server).await;
    let path = dir.path().join("provider.lock");
    let jobs = Arc::new(BrainJobs::new(|_, _: &mut dyn FnMut(&[u8])| 0,
        || false, path.clone(), || 0));
    let launcher = Box::new(WebProviderLauncher) as Box<dyn Launcher + Send + Sync>;
    server.set_providers_for_test(ProviderLogin::new(launcher), jobs, path);
    let (first, _) = pairing_login(address).await;
    let (second, _) = pairing_login(address).await;
    let start = r#"{"provider":"maple","method":"oauth"}"#;
    let (head, _) = request(address, "POST", "/api/providers/login", &first, start).await;
    assert!(head.starts_with("HTTP/1.1 202"), "{head}");
    let view = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let (head, view) = request(address, "GET", "/api/providers", &first, "").await;
            assert!(head.starts_with("HTTP/1.1 200"), "{head}");
            if view["login"]["awaiting"] == true { break view; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    assert_eq!(view["login"]["url"], "https://example.test/");
    let id = view["login"]["id"].as_str().unwrap();
    let (_, other) = request(address, "GET", "/api/providers", &second, "").await;
    assert!(other["login"].is_null());
    let (head, _) = request(address, "POST", "/api/providers/login", &second, start).await;
    assert!(head.starts_with("HTTP/1.1 409"), "{head}");
    let answer = serde_json::json!({"id":id,"value":"DistinctiveAuthCode"}).to_string();
    let (head, _) = request(address, "POST", "/api/providers/answer", &second, &answer).await;
    assert!(head.starts_with("HTTP/1.1 404"), "{head}");
    let cancel = serde_json::json!({"id":id}).to_string();
    let (head, _) = request(address, "POST", "/api/providers/cancel", &second, &cancel).await;
    assert!(head.starts_with("HTTP/1.1 404"), "{head}");
    let (head, response) = request(address, "POST", "/api/providers/answer", &first, &answer).await;
    assert!(head.starts_with("HTTP/1.1 202"), "{head}");
    assert!(!response.to_string().contains("DistinctiveAuthCode"));
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let (_, view) = request(address, "GET", "/api/providers", &first, "").await;
            assert!(!view.to_string().contains("DistinctiveAuthCode"));
            if view["login"]["state"] == "done" { break; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    let (_, second_view) = request(address, "GET", "/api/providers", &second, "").await;
    assert!(second_view["login"].is_null());
    assert_eq!(second_view["restart_required"], true);
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let rows: Vec<_> = store.list_audit().unwrap().into_iter()
                .filter(|row| row.action == "web.provider.login.end").collect();
            if !rows.is_empty() {
                assert_eq!(rows.len(), 1);
                assert_eq!(rows[0].actor, "web:admin");
                assert_eq!(rows[0].outcome, "ok");
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    let rejected = r#"{"provider":"maple","method":"api_key","key":"!refused"}"#;
    let (head, _) = request(address, "POST", "/api/providers/login", &first, rejected).await;
    assert!(head.starts_with("HTTP/1.1 422"), "{head}");
    let key = r#"{"provider":"maple","method":"api_key","key":"DistinctivePrivateKey"}"#;
    let (head, _) = request(address, "POST", "/api/providers/login", &first, key).await;
    assert!(head.starts_with("HTTP/1.1 202"), "{head}");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let (_, view) = request(address, "GET", "/api/providers", &first, "").await;
            assert!(!view.to_string().contains("DistinctivePrivateKey"));
            if view["login"]["state"] == "done" { break; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    let audits = format!("{:?}", store.list_audit().unwrap());
    assert!(!audits.contains("DistinctivePrivateKey"));
    assert!(!audits.contains("DistinctiveAuthCode"));
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn provider_logout_and_brain_job_exclusion_over_https() {
    use nova_core::{brain_jobs::BrainJobs, provider_login::{Launcher, ProviderLogin},
        restart::RestartService};
    use std::sync::{Condvar, Mutex};
    let listen = "127.0.0.1:0".parse().unwrap();
    let (dir, store, server) = start_fixture(listen, AdminNet::for_listen(listen),
        AdminLimits::default()).await;
    set_password(dir.path(), "test-password-123").await;
    let address = bound(&server).await;
    let path = dir.path().join("provider-jobs.lock");
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let worker = gate.clone();
    let jobs = Arc::new(BrainJobs::new(move |_, _: &mut dyn FnMut(&[u8])| {
        let (lock, wake) = &*worker;
        let mut released = lock.lock().unwrap();
        while !*released { released = wake.wait(released).unwrap(); }
        0
    }, || false, path.clone(), || 0));
    let launcher = Box::new(WebProviderLauncher) as Box<dyn Launcher + Send + Sync>;
    server.set_providers_for_test(ProviderLogin::new(launcher), jobs.clone(), path.clone());
    server.set_brain_jobs_for_test(jobs.clone());
    server.set_restart_for_test(Arc::new(RestartService::with_brain_jobs(
        Some("test"), |_| {}, jobs.clone())));
    let (first, _) = pairing_login(address).await;
    let (second, _) = pairing_login(address).await;
    let start = r#"{"provider":"maple","method":"oauth"}"#;
    let (head, _) = request(address, "POST", "/api/providers/login", &first, start).await;
    assert!(head.starts_with("HTTP/1.1 202"), "{head}");
    let (head, _) = request(address, "POST", "/api/brain/job", &second,
        r#"{"kind":"update"}"#).await;
    assert!(head.starts_with("HTTP/1.1 409"), "{head}");
    let (head, _) = request(address, "POST", "/api/restart", &second,
        r#"{"confirm":true}"#).await;
    assert!(head.starts_with("HTTP/1.1 409"), "{head}");
    let (head, _) = request(address, "POST", "/api/logout", &first, "{}").await;
    assert!(head.starts_with("HTTP/1.1 204"), "{head}");
    tokio::time::timeout(Duration::from_secs(5), async {
        while nova_core::brain::operator::lock(&path).is_err() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    let (_, view) = request(address, "GET", "/api/providers", &second, "").await;
    assert!(view["login"].is_null());
    let ends: Vec<_> = store.list_audit().unwrap().into_iter()
        .filter(|row| row.action == "web.provider.login.end").collect();
    assert_eq!(ends.len(), 1);
    assert_eq!(ends[0].actor, "web:admin");
    assert_eq!(ends[0].outcome, "failed");
    assert!(ends[0].params_json.contains("127.0.0.1"));
    let (head, _) = request(address, "POST", "/api/brain/job", &second,
        r#"{"kind":"update"}"#).await;
    assert!(head.starts_with("HTTP/1.1 202"), "{head}");
    let (head, _) = request(address, "POST", "/api/providers/login", &second, start).await;
    let (lock, wake) = &*gate;
    *lock.lock().unwrap() = true;
    wake.notify_all();
    assert!(head.starts_with("HTTP/1.1 409"), "{head}");
    server.shutdown().await;
}

struct UnsafeProviderLauncher;
impl nova_core::provider_login::Launcher for UnsafeProviderLauncher {
    fn command(&self) -> Result<std::process::Command, &'static str> {
        let mut command = std::process::Command::new("node");
        command.args(["-e", r#"
          require('readline').createInterface({input:process.stdin}).on('line', line => {
            const r = JSON.parse(line);
            if (r.command === 'list') console.log(JSON.stringify({event:'list', providers:[
              {id:'maple',name:'Maple',oauth:true,api_key:true,connected:false}]}));
            if (r.command === 'login') console.log(JSON.stringify({event:'page',
              url:'http://evil.test/'}));
          });
        "#]);
        Ok(command)
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn provider_http_address_is_withheld_over_https() {
    use nova_core::{brain_jobs::BrainJobs, provider_login::{Launcher, ProviderLogin}};
    let listen = "127.0.0.1:0".parse().unwrap();
    let (dir, _store, server) = start_fixture(listen, AdminNet::for_listen(listen),
        AdminLimits::default()).await;
    set_password(dir.path(), "test-password-123").await;
    let address = bound(&server).await;
    let path = dir.path().join("unsafe-provider.lock");
    let jobs = Arc::new(BrainJobs::new(|_, _: &mut dyn FnMut(&[u8])| 0,
        || false, path.clone(), || 0));
    let launcher = Box::new(UnsafeProviderLauncher) as Box<dyn Launcher + Send + Sync>;
    server.set_providers_for_test(ProviderLogin::new(launcher), jobs, path);
    let (headers, _) = pairing_login(address).await;
    let (head, _) = request(address, "POST", "/api/providers/login", &headers,
        r#"{"provider":"maple","method":"oauth"}"#).await;
    assert!(head.starts_with("HTTP/1.1 202"), "{head}");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let (_, view) = request(address, "GET", "/api/providers", &headers, "").await;
            assert!(!view.to_string().contains("http://evil.test"));
            if view["login"]["state"] == "failed" {
                assert!(view["login"]["url"].is_null());
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    server.shutdown().await;
}

const PROOF_KEY: &str = "ProofDistinctiveProviderKey";
const PROOF_CODE: &str = "ProofDistinctiveProviderCode";

async fn proof_request(address: std::net::SocketAddr, method: &str, path: &str, headers: &str,
    body: &str) -> (String, serde_json::Value)
{
    let (head, bytes) = request_bytes(address, method, path, headers, body).await;
    let raw = String::from_utf8_lossy(&bytes);
    assert!(!head.contains(PROOF_KEY) && !head.contains(PROOF_CODE));
    assert!(!raw.contains(PROOF_KEY) && !raw.contains(PROOF_CODE));
    (head, serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null))
}

struct ProofProviderLauncher { mode: &'static str }
impl nova_core::provider_login::Launcher for ProofProviderLauncher {
    fn command(&self) -> Result<std::process::Command, &'static str> {
        let mut command = std::process::Command::new("node");
        command.args(["-e", r#"
          require('readline').createInterface({input:process.stdin}).on('line', line => {
            const r = JSON.parse(line), emit = e => console.log(JSON.stringify(e));
            if (r.command === 'list') emit({event:'list', providers:[{id:'maple',name:'Maple',
              oauth:true,api_key:true,connected:false}]});
            if (r.command === 'login') emit({event:'prompt',id:'prompt',
              type:r.method === 'api_key' ? 'secret' : 'manual_code'});
            if (r.command === 'answer') {
              if (process.env.MODE === 'stderr') console.error(r.value);
              if (process.env.MODE === 'crash') process.exit(1);
              emit({event:'done'});
            }
          });
        "#]).env("MODE", self.mode);
        Ok(command)
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn provider_secrets_never_reach_responses_audit_activity_or_process_logs() {
    use nova_core::{brain_jobs::BrainJobs, provider_login::{Launcher, ProviderLogin}};
    const KEY: &str = PROOF_KEY;
    const CODE: &str = PROOF_CODE;
    if std::env::var_os("NOVA_PROVIDER_PROOF_CHILD").is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact",
                "provider_secrets_never_reach_responses_audit_activity_or_process_logs", "--nocapture"])
            .env("NOVA_PROVIDER_PROOF_CHILD", "1").output().unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "child failed: {stderr}");
        assert!(!stdout.contains(KEY) && !stdout.contains(CODE));
        assert!(!stderr.contains(KEY) && !stderr.contains(CODE));
        return;
    }
    let listen = "127.0.0.1:0".parse().unwrap();
    let (dir, store, server) = start_fixture(listen, AdminNet::for_listen(listen),
        AdminLimits::default()).await;
    set_password(dir.path(), "test-password-123").await;
    let address = bound(&server).await;
    let (headers, _) = pairing_login(address).await;
    for mode in ["success", "stderr", "crash"] {
        let path = dir.path().join("proof-provider.lock");
        let jobs = Arc::new(BrainJobs::new(|_, _: &mut dyn FnMut(&[u8])| 0,
            || false, path.clone(), || 0));
        let launcher = Box::new(ProofProviderLauncher { mode }) as Box<dyn Launcher + Send + Sync>;
        server.set_providers_for_test(ProviderLogin::new(launcher), jobs, path.clone());
        for method in ["oauth", "api_key"] {
            let input = if method == "oauth" {
                serde_json::json!({"provider":"maple", "method":method})
            } else { serde_json::json!({"provider":"maple", "method":method, "key":KEY}) };
            let (head, response) = proof_request(address, "POST", "/api/providers/login", &headers,
                &input.to_string()).await;
            assert!(head.starts_with("HTTP/1.1 202"), "{head}");
            assert!(!response.to_string().contains(KEY) && !response.to_string().contains(CODE));
            if method == "oauth" {
                let view = tokio::time::timeout(Duration::from_secs(5), async {
                    loop {
                        let (_, view) = proof_request(address, "GET", "/api/providers",
                            &headers, "").await;
                        assert!(!view.to_string().contains(KEY));
                        assert!(!view.to_string().contains(CODE));
                        if view["login"]["awaiting"] == true { break view; }
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                }).await.unwrap();
                let input = serde_json::json!({"id":view["login"]["id"],"value":CODE});
                let (head, response) = proof_request(address, "POST", "/api/providers/answer",
                    &headers, &input.to_string()).await;
                assert!(head.starts_with("HTTP/1.1 202"), "{head}");
                assert!(!response.to_string().contains(KEY));
                assert!(!response.to_string().contains(CODE));
            }
            tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    let (_, view) = proof_request(address, "GET", "/api/providers",
                        &headers, "").await;
                    assert!(!view.to_string().contains(KEY) && !view.to_string().contains(CODE));
                    if matches!(view["login"]["state"].as_str(), Some("done" | "failed"))
                        && nova_core::brain::operator::lock(&path).is_ok() {
                        assert_eq!(view["login"]["state"],
                            if mode == "crash" { "failed" } else { "done" });
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }).await.unwrap();
        }
        for input in [format!(r#"{{"provider":"maple","method":"api_key","key":"!{KEY}"}}"#),
            format!(r#"{{"provider":"maple","method":"api_key","key":"{KEY}","extra":1}}"#),
            format!(r#"{{"provider":"{KEY}""#)] {
            let (head, response) = proof_request(address, "POST", "/api/providers/login",
                &headers, &input).await;
            assert!(head.starts_with("HTTP/1.1 422"), "{head}");
            assert!(!response.to_string().contains(KEY) && !response.to_string().contains(CODE));
        }
    }
    let mut path = "/api/activity".to_owned();
    loop {
        let (_, activity) = proof_request(address, "GET", &path, &headers, "").await;
        assert!(!activity.to_string().contains(KEY) && !activity.to_string().contains(CODE));
        if activity["more"] != true { break; }
        let id = activity["items"].as_array().unwrap().last().unwrap()["id"].as_str().unwrap();
        path = format!("/api/activity?before={id}");
    }
    let audits = format!("{:?}", store.list_audit().unwrap());
    assert!(!audits.contains(KEY) && !audits.contains(CODE));
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn provider_logout_validates_and_audits_over_https() {
    use nova_core::{brain_jobs::BrainJobs, provider_login::{Launcher, ProviderLogin}};
    let listen = "127.0.0.1:0".parse().unwrap();
    let (dir, store, server) = start_fixture(listen, AdminNet::for_listen(listen),
        AdminLimits::default()).await;
    set_password(dir.path(), "test-password-123").await;
    let address = bound(&server).await;
    let path = dir.path().join("logout-provider.lock");
    let jobs = Arc::new(BrainJobs::new(|_, _: &mut dyn FnMut(&[u8])| 0,
        || false, path.clone(), || 0));
    let launcher = Box::new(WebProviderLauncher) as Box<dyn Launcher + Send + Sync>;
    server.set_providers_for_test(ProviderLogin::new(launcher), jobs, path);
    let (headers, _) = pairing_login(address).await;
    let wrong = headers.replace("X-Nova-CSRF:", "X-Wrong-CSRF:");
    for (headers, body, expected) in [
        (wrong.as_str(), r#"{"provider":"maple"}"#, 403),
        (headers.as_str(), r#"{"provider":"unknown"}"#, 404),
        (headers.as_str(), r#"{"provider":"maple","extra":1}"#, 422),
        (headers.as_str(), r#"{"provider":"maple""#, 422),
        (headers.as_str(), r#"{"provider":"maple"}"#, 200),
    ] {
        let (head, result) = request(address, "POST", "/api/providers/logout", headers, body).await;
        assert!(head.starts_with(&format!("HTTP/1.1 {expected}")), "{head}");
        if expected == 200 { assert_eq!(result, serde_json::json!({})); }
    }
    let (_, view) = request(address, "GET", "/api/providers", &headers, "").await;
    assert_eq!(view["restart_required"], true);
    let rows: Vec<_> = store.list_audit().unwrap().into_iter()
        .filter(|row| row.action == "web.provider.logout").collect();
    assert_eq!(rows.len(), 5);
    assert_eq!(rows.iter().filter(|row| row.outcome == "ok").count(), 1);
    assert_eq!(rows.iter().filter(|row| row.outcome == "refused").count(), 4);
    assert!(rows.iter().all(|row| row.actor == "web:admin"));
    server.shutdown().await;
}

struct PidProviderLauncher { pid: std::path::PathBuf }
impl nova_core::provider_login::Launcher for PidProviderLauncher {
    fn command(&self) -> Result<std::process::Command, &'static str> {
        let mut command = std::process::Command::new("node");
        command.args(["-e", r#"
          require('readline').createInterface({input:process.stdin}).on('line', line => {
            const r = JSON.parse(line);
            if (r.command === 'list') console.log(JSON.stringify({event:'list', providers:[
              {id:'maple',name:'Maple',oauth:true,api_key:true,connected:false}]}));
            if (r.command === 'login') {
              require('fs').writeFileSync(process.env.PID, String(process.pid));
              console.log(JSON.stringify({event:'progress'}));
            }
          });
        "#]).env("PID", &self.pid);
        Ok(command)
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn password_change_and_shutdown_reap_provider_process() {
    use nova_core::{brain_jobs::BrainJobs, provider_login::{Launcher, ProviderLogin}};
    for shutdown in [false, true] {
        let listen = "127.0.0.1:0".parse().unwrap();
        let (dir, _store, server) = start_fixture(listen, AdminNet::for_listen(listen),
            AdminLimits::default()).await;
        let mut server = Some(server);
        set_password(dir.path(), "test-password-123").await;
        let address = bound(server.as_ref().unwrap()).await;
        let path = dir.path().join("pid-provider.lock");
        let pidfile = dir.path().join("pid");
        let jobs = Arc::new(BrainJobs::new(|_, _: &mut dyn FnMut(&[u8])| 0,
            || false, path.clone(), || 0));
        let launcher = Box::new(PidProviderLauncher { pid: pidfile.clone() })
            as Box<dyn Launcher + Send + Sync>;
        server.as_ref().unwrap().set_providers_for_test(ProviderLogin::new(launcher), jobs,
            path.clone());
        let (headers, _) = pairing_login(address).await;
        let (head, _) = request(address, "POST", "/api/providers/login", &headers,
            r#"{"provider":"maple","method":"oauth"}"#).await;
        assert!(head.starts_with("HTTP/1.1 202"), "{head}");
        let pid = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Ok(value) = std::fs::read_to_string(&pidfile) {
                    if let Ok(pid) = value.parse::<i32>() { break pid; }
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.unwrap();
        let group = rustix::process::Pid::from_raw(pid).unwrap();
        assert!(rustix::process::test_kill_process_group(group).is_ok());
        assert!(nova_core::brain::operator::lock(&path).is_err());
        if shutdown { server.take().unwrap().shutdown().await; }
        else { set_password(dir.path(), "different-password-123").await; }
        tokio::time::timeout(Duration::from_secs(5), async {
            while rustix::process::test_kill_process_group(group).is_ok()
                || nova_core::brain::operator::lock(&path).is_err() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.unwrap();
        if let Some(server) = server { server.shutdown().await; }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn provider_login_excludes_cli_operator_lock() {
    use nova_core::{brain_jobs::BrainJobs, provider_login::{Launcher, ProviderLogin}};
    let listen = "127.0.0.1:0".parse().unwrap();
    let (dir, _store, server) = start_fixture(listen, AdminNet::for_listen(listen),
        AdminLimits::default()).await;
    set_password(dir.path(), "test-password-123").await;
    let address = bound(&server).await;
    let path = dir.path().join("update.lock");
    let jobs = Arc::new(BrainJobs::new(|_, _: &mut dyn FnMut(&[u8])| 0,
        || false, path.clone(), || 0));
    let launcher = Box::new(WebProviderLauncher) as Box<dyn Launcher + Send + Sync>;
    server.set_providers_for_test(ProviderLogin::new(launcher), jobs, path.clone());
    let (headers, _) = pairing_login(address).await;
    let input = r#"{"provider":"maple","method":"oauth"}"#;
    let cli_lock = nova_core::brain::operator::lock(&path).unwrap();
    let (head, _) = request(address, "POST", "/api/providers/login", &headers, input).await;
    assert!(head.starts_with("HTTP/1.1 409"), "{head}");
    drop(cli_lock);
    let (head, _) = request(address, "POST", "/api/providers/login", &headers, input).await;
    assert!(head.starts_with("HTTP/1.1 202"), "{head}");
    assert_eq!(nova_core::brain::operator::lock(&path).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock);
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn every_provider_post_rejects_bad_origin_host_size_and_anonymous_requests() {
    let listen = "127.0.0.1:0".parse().unwrap();
    let (dir, store, server) = start_fixture(listen, AdminNet::for_listen(listen),
        AdminLimits::default()).await;
    set_password(dir.path(), "test-password-123").await;
    let address = bound(&server).await;
    let (headers, _) = pairing_login(address).await;
    let anonymous = format!("Origin: https://{address}\r\nContent-Type: application/json\r\n");
    for (path, body) in [
        ("/api/providers/login", r#"{"provider":"maple","method":"oauth"}"#),
        ("/api/providers/answer", r#"{"id":"abc","value":"answer"}"#),
        ("/api/providers/cancel", r#"{"id":"abc"}"#),
        ("/api/providers/logout", r#"{"provider":"maple"}"#),
    ] {
        let before = store.list_audit().unwrap().iter()
            .filter(|row| row.action.starts_with("web.provider.")).count();
        let (head, _) = request(address, "POST", path, &anonymous, body).await;
        assert!(head.starts_with("HTTP/1.1 401"), "{path}: {head}");
        let bad_origin = anonymous.replace(&format!("Origin: https://{address}"),
            "Origin: https://wrong.test");
        let (head, _) = request(address, "POST", path, &bad_origin, body).await;
        assert!(head.starts_with("HTTP/1.1 403"), "{path}: {head}");
        let bad_host = format!("{anonymous}Host: wrong.test\r\n");
        let (head, _) = request(address, "POST", path, &bad_host, body).await;
        assert!(head.starts_with("HTTP/1.1 421"), "{path}: {head}");
        let oversized = "x".repeat(16 * 1024 + 1);
        let (head, _) = request(address, "POST", path, &anonymous, &oversized).await;
        assert!(head.starts_with("HTTP/1.1 413"), "{path}: {head}");
        let after = store.list_audit().unwrap().iter()
            .filter(|row| row.action.starts_with("web.provider.")).count();
        assert_eq!(before, after);
        let wrong_origin = headers.replace(&format!("Origin: https://{address}"),
            "Origin: https://wrong.test");
        let (head, _) = request(address, "POST", path, &wrong_origin, body).await;
        assert!(head.starts_with("HTTP/1.1 403"), "{path}: {head}");
        let wrong_host = format!("{headers}Host: wrong.test\r\n");
        let (head, _) = request(address, "POST", path, &wrong_host, body).await;
        assert!(head.starts_with("HTTP/1.1 421"), "{path}: {head}");
        let oversized = "x".repeat(16 * 1024 + 1);
        let (head, _) = request(address, "POST", path, &headers, &oversized).await;
        assert!(head.starts_with("HTTP/1.1 413"), "{path}: {head}");
    }
    server.shutdown().await;
}

async fn backup_request(address: std::net::SocketAddr, method: &str, path: &str, headers: &str,
    body: &str) -> (String, serde_json::Value) {
    let (head, bytes) = request_bytes_with_timeout(address, method, path, headers, body,
        Duration::from_secs(30)).await;
    let raw = String::from_utf8_lossy(&bytes);
    for secret in ["test-password-123", "Distinctive backup passphrase 123", "Distinctive wrong passphrase 456"] {
        assert!(!head.contains(secret) && !raw.contains(secret));
    }
    (head, serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null))
}

#[tokio::test(flavor = "multi_thread")]
async fn backups_https_lifecycle_and_protections() {
    const PASS: &str = "Distinctive backup passphrase 123";
    const WRONG: &str = "Distinctive wrong passphrase 456";
    let listen = "127.0.0.1:0".parse().unwrap();
    let (dir, store, server) = start_fixture(listen, AdminNet::for_listen(listen),
        AdminLimits::default()).await;
    set_password(dir.path(), "test-password-123").await;
    let address = bound(&server).await;
    let (headers, _) = pairing_login(address).await;
    let anonymous = format!("Origin: https://{address}\r\nContent-Type: application/json\r\n");
    for (method, path, body) in [
        ("GET", "/api/backups", ""), ("GET", "/api/backups/download?file=x", ""),
        ("POST", "/api/backups/passphrase", "{}"), ("POST", "/api/backups/run", "{}"),
        ("POST", "/api/backups/delete", "{}"),
    ] {
        let (head, _) = backup_request(address, method, path, &anonymous, body).await;
        assert!(head.starts_with("HTTP/1.1 401"), "{path}: {head}");
        if method == "POST" {
            let bad = headers.replace(&format!("Origin: https://{address}"), "Origin: https://wrong.test");
            let (head, _) = backup_request(address, method, path, &bad, body).await;
            assert!(head.starts_with("HTTP/1.1 403"), "{head}");
            let (head, _) = backup_request(address, method, path, &headers, r#"{"extra":1}"#).await;
            assert!(head.starts_with("HTTP/1.1 422"), "{head}");
        }
    }
    let (head, result) = backup_request(address, "POST", "/api/backups/run", &headers, "{}").await;
    assert!(head.starts_with("HTTP/1.1 409"), "{head} {result}");
    assert_eq!(result["error"], "not_configured");
    let (head, result) = backup_request(address, "POST", "/api/backups/passphrase", &headers,
        &serde_json::json!({"new":PASS}).to_string()).await;
    assert!(head.starts_with("HTTP/1.1 403"), "{head} {result}");
    assert_eq!(result, serde_json::json!({"error":"wrong_account"}));
    let (head, result) = backup_request(address, "POST", "/api/backups/passphrase", &headers,
        &serde_json::json!({"account":"test-password-123","new":PASS}).to_string()).await;
    assert!(head.starts_with("HTTP/1.1 200"), "{head} {result}");
    assert_eq!(result, serde_json::json!({}));
    let (head, result) = backup_request(address, "POST", "/api/backups/passphrase", &headers,
        &serde_json::json!({"current":WRONG,"new":PASS}).to_string()).await;
    assert!(head.starts_with("HTTP/1.1 403"), "{head} {result}");
    assert_eq!(result["error"], "wrong_passphrase");
    for input in [serde_json::json!({"current":WRONG,"new":PASS,"extra":1}).to_string(),
        format!(r#"{{"current":"{WRONG}","new":"{PASS}""#)] {
        let (head, _) = backup_request(address, "POST", "/api/backups/passphrase", &headers, &input).await;
        assert!(head.starts_with("HTTP/1.1 422"), "{head}");
    }
    let (head, result) = backup_request(address, "POST", "/api/backups/run", &headers, "{}").await;
    assert!(head.starts_with("HTTP/1.1 202"), "{head} {result}");
    let view = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let (_, view) = backup_request(address, "GET", "/api/backups", &headers, "").await;
            assert!(!view.to_string().contains(PASS) && !view.to_string().contains(WRONG));
            if view["items"].as_array().is_some_and(|items| !items.is_empty()) { break view; }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }).await.unwrap();
    let name = view["items"][0]["file"].as_str().unwrap();
    let (head, bytes) = request_bytes_with_timeout(address, "GET", &format!("/api/backups/download?file={name}"), &headers, "", Duration::from_secs(30)).await;
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    let lower = head.to_ascii_lowercase();
    assert!(lower.contains("content-type: application/octet-stream"));
    assert!(lower.contains(&format!("content-length: {}", bytes.len())));
    assert!(head.contains(&format!("filename=\"{name}\"")));
    assert!(lower.contains("cache-control: no-store") && lower.contains("x-content-type-options: nosniff"));
    assert_eq!(bytes, std::fs::read(dir.path().join("core/backups").join(name)).unwrap());
    for bad in ["../keys.json", "%2e%2e%2fkeys.json", "unknown"] {
        let (head, _) = backup_request(address, "GET", &format!("/api/backups/download?file={bad}"), &headers, "").await;
        assert!(head.starts_with("HTTP/1.1 404"), "{head}");
    }
    let (head, result) = backup_request(address, "POST", "/api/backups/delete", &headers,
        &serde_json::json!({"file":name}).to_string()).await;
    assert!(head.starts_with("HTTP/1.1 409"), "{head} {result}");
    assert_eq!(result["error"], "last_copy");
    let audits = format!("{:?}", store.list_audit().unwrap());
    assert!(!audits.contains(PASS) && !audits.contains(WRONG));
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn backup_account_refusals_and_rate_limit() {
    let listen = "127.0.0.1:0".parse().unwrap();
    let limits = AdminLimits { clock: Arc::new(|| 1000), ..Default::default() };
    let (dir, _, server) = start_fixture(listen, AdminNet::for_listen(listen), limits).await;
    set_password(dir.path(), "test-password-123").await;
    let address = bound(&server).await;
    let (headers, _) = pairing_login(address).await;
    let invalid = r#"{"account":42,"new":"Distinctive backup passphrase 123"}"#;
    let (head, _) = backup_request(address, "POST", "/api/backups/passphrase", &headers, invalid).await;
    assert!(head.starts_with("HTTP/1.1 403") || head.starts_with("HTTP/1.1 422"), "{head}");
    let wrong = r#"{"account":"incorrect-account","new":"Distinctive backup passphrase 123"}"#;
    for _ in 0..5 {
        let (head, result) = backup_request(address, "POST", "/api/backups/passphrase", &headers, wrong).await;
        assert!(head.starts_with("HTTP/1.1 403"), "{head} {result}");
        assert_eq!(result, serde_json::json!({"error":"wrong_account"}));
        let (head, view) = backup_request(address, "GET", "/api/backups", &headers, "").await;
        assert!(head.starts_with("HTTP/1.1 200"), "{head}");
        assert_eq!(view["configured"], false);
    }
    for account in ["incorrect-account", "test-password-123"] {
        let body = serde_json::json!({"account":account,"new":"Distinctive backup passphrase 123"}).to_string();
        let (head, result) = backup_request(address, "POST", "/api/backups/passphrase", &headers, &body).await;
        assert!(head.starts_with("HTTP/1.1 429"), "{head} {result}");
        assert_eq!(result["error"], "wait");
        assert!(result["seconds"].as_u64().unwrap() > 0);
        assert_eq!(result.as_object().unwrap().len(), 2);
    }
    let (_, view) = backup_request(address, "GET", "/api/backups", &headers, "").await;
    assert_eq!(view["configured"], false);
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn backup_activation_preserves_session_and_requires_current() {
    let listen = "127.0.0.1:0".parse().unwrap();
    let (dir, store, server) = start_fixture(listen, AdminNet::for_listen(listen),
        AdminLimits::default()).await;
    set_password(dir.path(), "test-password-123").await;
    let address = bound(&server).await;
    let (headers, _) = pairing_login(address).await;
    let initial = r#"{"account":"test-password-123","new":"Distinctive backup passphrase 123"}"#;
    let (head, result) = backup_request(address, "POST", "/api/backups/passphrase", &headers, initial).await;
    assert!(head.starts_with("HTTP/1.1 200"), "{head} {result}");
    assert!(!head.to_ascii_lowercase().contains("set-cookie:"));
    assert!(request(address, "GET", "/api/session", &headers, "").await.0.starts_with("HTTP/1.1 200"));
    assert!(request(address, "GET", "/api/session", "", "").await.0.starts_with("HTTP/1.1 401"));
    let change = r#"{"account":"test-password-123","new":"Distinctive wrong passphrase 456"}"#;
    let (head, _) = backup_request(address, "POST", "/api/backups/passphrase", &headers, change).await;
    assert!(head.starts_with("HTTP/1.1 403"), "{head}");
    let verify = r#"{"current":"Distinctive backup passphrase 123","new":"Distinctive wrong passphrase 456"}"#;
    let (head, _) = backup_request(address, "POST", "/api/backups/passphrase", &headers, verify).await;
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    let (head, activity) = backup_request(address, "GET", "/api/activity", &headers, "").await;
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    for secret in ["test-password-123", "Distinctive backup passphrase 123", "Distinctive wrong passphrase 456"] {
        assert!(!activity.to_string().contains(secret));
        assert!(!format!("{:?}", store.list_audit().unwrap()).contains(secret));
    }
    set_password(dir.path(), "different-password-123").await;
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if request(address, "GET", "/api/session", &headers, "").await.0.starts_with("HTTP/1.1 401") { break; }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }).await.unwrap();
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn backup_delete_one_of_two_preserves_other_download() {
    let listen = "127.0.0.1:0".parse().unwrap();
    let (dir, _, server) = start_fixture(listen, AdminNet::for_listen(listen), AdminLimits::default()).await;
    set_password(dir.path(), "test-password-123").await;
    let address = bound(&server).await;
    let (headers, _) = pairing_login(address).await;
    let initial = r#"{"account":"test-password-123","new":"Distinctive backup passphrase 123"}"#;
    assert!(backup_request(address, "POST", "/api/backups/passphrase", &headers, initial).await.0.starts_with("HTTP/1.1 200"));
    for count in 1..=2 {
        let (head, result) = backup_request(address, "POST", "/api/backups/run", &headers, "{}").await;
        assert!(head.starts_with("HTTP/1.1 202"), "{head} {result}");
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                let (_, view) = backup_request(address, "GET", "/api/backups", &headers, "").await;
                if view["items"].as_array().unwrap().len() >= count { break; }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        }).await.unwrap();
    }
    let (_, view) = backup_request(address, "GET", "/api/backups", &headers, "").await;
    let deleted = view["items"][0]["file"].as_str().unwrap();
    let kept = view["items"][1]["file"].as_str().unwrap();
    let (head, result) = backup_request(address, "POST", "/api/backups/delete", &headers,
        &serde_json::json!({"file":deleted}).to_string()).await;
    assert!(head.starts_with("HTTP/1.1 200"), "{head} {result}");
    let (_, view) = backup_request(address, "GET", "/api/backups", &headers, "").await;
    let items = view["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["file"], kept);
    let (head, bytes) = request_bytes_with_timeout(address, "GET", &format!("/api/backups/download?file={kept}"), &headers, "", Duration::from_secs(30)).await;
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    assert!(!bytes.is_empty());
    server.shutdown().await;
}

#[tokio::test]
async fn brain_requires_a_session() {
    let (tmp, store, server) = start_fixture("127.0.0.1:0".parse().unwrap(),
        AdminNet("127.0.0.0".parse().unwrap(), 8), AdminLimits::default()).await;
    enable(&store);
    let address = bound(&server).await;
    let (head, _) = request(address, "GET", "/api/brain", "", "").await;
    assert!(head.starts_with("HTTP/1.1 401"), "{head}");
    drop(server);
    drop(tmp);
}

#[tokio::test(flavor = "multi_thread")]
async fn restart_routes_require_session_and_confirmation() {
    let listen = "127.0.0.1:0".parse().unwrap();
    let (dir, store, server) = start_fixture(listen, AdminNet::for_listen(listen),
        AdminLimits::default()).await;
    set_password(dir.path(), "test-password-123").await;
    let address = bound(&server).await;
    let (head, _) = request(address, "GET", "/api/restart", "", "").await;
    assert!(head.starts_with("HTTP/1.1 401"), "{head}");
    let anonymous = format!("Origin: https://{address}\r\nContent-Type: application/json\r\n");
    let (head, _) = request(address, "POST", "/api/restart", &anonymous,
        r#"{"confirm":true}"#).await;
    assert!(head.starts_with("HTTP/1.1 401"), "{head}");
    assert!(!store.list_audit().unwrap().iter().any(|row| row.action == "web.restart"));
    let (headers, _) = pairing_login(address).await;
    let wrong = headers.replace("X-Nova-CSRF:", "X-Wrong-CSRF:");
    let (head, _) = request(address, "POST", "/api/restart", &wrong,
        r#"{"confirm":true}"#).await;
    assert!(head.starts_with("HTTP/1.1 403"), "{head}");
    let (head, _) = request(address, "POST", "/api/restart", &headers, "{}").await;
    assert!(head.starts_with("HTTP/1.1 422"), "{head}");
    let audits: Vec<_> = store.list_audit().unwrap().into_iter()
        .filter(|row| row.action == "web.restart").collect();
    assert_eq!(audits.len(), 2);
    assert!(audits.iter().all(|row| row.actor == "web:admin" && row.outcome == "refused"));
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn restart_fires_once_after_client_disconnect() {
    use nova_core::brain_jobs::BrainJobs;
    use nova_core::restart::RestartService;
    let listen = "127.0.0.1:0".parse().unwrap();
    let (dir, store, server) = start_fixture(listen, AdminNet::for_listen(listen),
        AdminLimits::default()).await;
    set_password(dir.path(), "test-password-123").await;
    let address = bound(&server).await;
    let (headers, _) = pairing_login(address).await;
    let jobs = Arc::new(BrainJobs::new(|_, _: &mut dyn FnMut(&[u8])| 0,
        || false, dir.path().join("restart-disconnect.lock"), || 1));
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    server.set_restart_for_test(Arc::new(RestartService::with_brain_jobs(Some("test"),
        move |code| { let _ = tx.send(code); }, jobs)));
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider())).with_safe_default_protocol_versions().unwrap()
        .dangerous().with_custom_certificate_verifier(Arc::new(AnyCertificate))
        .with_no_client_auth();
    let connector = tokio_rustls::TlsConnector::from(Arc::new(config));
    let socket = tokio::net::TcpStream::connect(address).await.unwrap();
    let mut tls = connector.connect(ServerName::try_from("127.0.0.1").unwrap(), socket)
        .await.unwrap();
    let body = r#"{"confirm":true}"#;
    let prefix = format!("POST /api/restart HTTP/1.1\r\nHost: {address}\r\n\
        Content-Length: {}\r\n{headers}\r\n", body.len());
    tls.write_all(format!("{prefix}{{").as_bytes()).await.unwrap();
    tls.flush().await.unwrap();
    drop(tls);
    assert!(tokio::time::timeout(Duration::from_millis(200), rx.recv()).await.is_err());
    assert!(!store.list_audit().unwrap().iter()
        .any(|row| row.action == "web.restart" && row.outcome == "ok"));
    let socket = tokio::net::TcpStream::connect(address).await.unwrap();
    let mut tls = connector.connect(ServerName::try_from("127.0.0.1").unwrap(), socket)
        .await.unwrap();
    tls.write_all(format!("{prefix}{body}").as_bytes()).await.unwrap();
    tls.flush().await.unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if store.list_audit().unwrap().iter()
                .any(|row| row.action == "web.restart" && row.outcome == "ok") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.expect("restart was not accepted");
    drop(tls);
    assert_eq!(tokio::time::timeout(Duration::from_secs(5), rx.recv()).await.unwrap(), Some(75));
    assert!(tokio::time::timeout(Duration::from_millis(100), rx.recv()).await.is_err());
    let audits: Vec<_> = store.list_audit().unwrap().into_iter()
        .filter(|row| row.action == "web.restart" && row.outcome == "ok").collect();
    assert_eq!(audits.len(), 1);
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn restart_closes_keep_alive_connection() {
    use nova_core::brain_jobs::BrainJobs;
    use nova_core::restart::RestartService;
    let listen = "127.0.0.1:0".parse().unwrap();
    let (dir, _store, server) = start_fixture(listen, AdminNet::for_listen(listen),
        AdminLimits::default()).await;
    set_password(dir.path(), "test-password-123").await;
    let address = bound(&server).await;
    let (headers, _) = pairing_login(address).await;
    let jobs = Arc::new(BrainJobs::new(|_, _: &mut dyn FnMut(&[u8])| 0,
        || false, dir.path().join("restart-keepalive.lock"), || 1));
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    server.set_restart_for_test(Arc::new(RestartService::with_brain_jobs(Some("test"),
        move |code| { let _ = tx.send(code); }, jobs)));
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider())).with_safe_default_protocol_versions().unwrap()
        .dangerous().with_custom_certificate_verifier(Arc::new(AnyCertificate))
        .with_no_client_auth();
    let socket = tokio::net::TcpStream::connect(address).await.unwrap();
    let mut tls = tokio_rustls::TlsConnector::from(Arc::new(config))
        .connect(ServerName::try_from("127.0.0.1").unwrap(), socket).await.unwrap();
    tls.write_all(format!("GET /api/session HTTP/1.1\r\nHost: {address}\r\n{headers}\r\n")
        .as_bytes()).await.unwrap();
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        head.push(tls.read_u8().await.unwrap());
    }
    let head = String::from_utf8(head).unwrap();
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    let length: usize = head.lines().find_map(|line| line.to_ascii_lowercase()
        .strip_prefix("content-length: ").and_then(|value| value.parse().ok())).unwrap();
    let mut body = vec![0; length];
    tls.read_exact(&mut body).await.unwrap();
    let post = r#"{"confirm":true}"#;
    tls.write_all(format!("POST /api/restart HTTP/1.1\r\nHost: {address}\r\n\
        Content-Length: {}\r\n{headers}\r\n{post}", post.len()).as_bytes()).await.unwrap();
    let mut response = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), tls.read_to_end(&mut response))
        .await.unwrap().unwrap();
    let response = String::from_utf8(response).unwrap();
    assert!(response.starts_with("HTTP/1.1 202"), "{response}");
    assert!(response.to_ascii_lowercase().contains("connection: close\r\n"));
    assert!(response.ends_with("\r\n\r\n{}"));
    assert_eq!(tokio::time::timeout(Duration::from_secs(5), rx.recv()).await.unwrap(), Some(75));
    assert!(tokio::time::timeout(Duration::from_millis(100), rx.recv()).await.is_err());
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn restart_response_survives_orderly_shutdown_repeatedly() {
    use nova_core::brain_jobs::BrainJobs;
    use nova_core::restart::RestartService;
    use std::sync::Mutex;
    for _ in 0..20 {
        let listen = "127.0.0.1:0".parse().unwrap();
        let (dir, _store, server) = start_fixture(listen, AdminNet::for_listen(listen),
            AdminLimits::default()).await;
        set_password(dir.path(), "test-password-123").await;
        let address = bound(&server).await;
        let (headers, _) = pairing_login(address).await;
        let jobs = Arc::new(BrainJobs::new(|_, _: &mut dyn FnMut(&[u8])| 0,
            || false, dir.path().join("restart-order.lock"), || 1));
        let handle = Arc::new(Mutex::new(Some(server)));
        let captured = handle.clone();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let runtime = tokio::runtime::Handle::current();
        let restart = RestartService::with_brain_jobs(Some("test"), move |code| {
            let server = captured.lock().unwrap().take().unwrap();
            let tx = tx.clone();
            runtime.spawn(async move {
                server.shutdown().await;
                let _ = tx.send(code);
            });
        }, jobs);
        handle.lock().unwrap().as_ref().unwrap().set_restart_for_test(Arc::new(restart));
        let (head, body) = request_bytes(address, "POST", "/api/restart", &headers,
            r#"{"confirm":true}"#).await;
        assert!(head.starts_with("HTTP/1.1 202"), "{head}");
        assert_eq!(body, b"{}");
        assert_eq!(tokio::time::timeout(Duration::from_secs(10), rx.recv()).await.unwrap(),
            Some(75));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn restart_proceeds_when_audit_insert_fails() {
    use nova_core::brain_jobs::BrainJobs;
    use nova_core::restart::RestartService;
    let listen = "127.0.0.1:0".parse().unwrap();
    let (dir, store, server) = start_fixture(listen, AdminNet::for_listen(listen),
        AdminLimits::default()).await;
    set_password(dir.path(), "test-password-123").await;
    let address = bound(&server).await;
    let (headers, _) = pairing_login(address).await;
    let database = rusqlite::Connection::open(dir.path().join("core/core.db")).unwrap();
    database.execute_batch("CREATE TRIGGER fail_restart BEFORE INSERT ON audit_log \
        WHEN NEW.action='web.restart' BEGIN SELECT RAISE(FAIL, 'test failure'); END;")
        .unwrap();
    let jobs = Arc::new(BrainJobs::new(|_, _: &mut dyn FnMut(&[u8])| 0,
        || false, dir.path().join("restart-audit.lock"), || 1));
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    server.set_restart_for_test(Arc::new(RestartService::with_brain_jobs(Some("test"),
        move |code| { let _ = tx.send(code); }, jobs)));
    let (head, body) = request(address, "POST", "/api/restart", &headers,
        r#"{"confirm":true}"#).await;
    assert!(head.starts_with("HTTP/1.1 202"), "{head}");
    assert_eq!(body, serde_json::json!({}));
    assert_eq!(tokio::time::timeout(Duration::from_secs(5), rx.recv()).await.unwrap(), Some(75));
    assert!(!store.list_audit().unwrap().iter().any(|row| row.action == "web.restart"));
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn restart_requires_systemd() {
    use nova_core::brain_jobs::BrainJobs;
    use nova_core::restart::RestartService;
    let listen = "127.0.0.1:0".parse().unwrap();
    let (dir, store, server) = start_fixture(listen, AdminNet::for_listen(listen),
        AdminLimits::default()).await;
    set_password(dir.path(), "test-password-123").await;
    let address = bound(&server).await;
    let (headers, _) = pairing_login(address).await;
    let jobs = Arc::new(BrainJobs::new(|_, _: &mut dyn FnMut(&[u8])| 0,
        || false, dir.path().join("restart-unsupported.lock"), || 1));
    server.set_restart_for_test(Arc::new(RestartService::with_brain_jobs(None, |_| {
        panic!("unsupported restart fired");
    }, jobs)));
    let (head, body) = request(address, "POST", "/api/restart", &headers,
        r#"{"confirm":true}"#).await;
    assert!(head.starts_with("HTTP/1.1 503"), "{head}");
    assert_eq!(body["error"], "unsupported");
    let audits: Vec<_> = store.list_audit().unwrap().into_iter()
        .filter(|row| row.action == "web.restart").collect();
    assert_eq!(audits.len(), 1);
    assert_eq!(audits[0].actor, "web:admin");
    assert_eq!(audits[0].outcome, "refused");
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn restart_reports_busy_job_without_private_output() {
    use nova_core::brain_jobs::{BrainJobs, Kind, Start};
    use nova_core::restart::RestartService;
    use std::sync::{Condvar, Mutex};
    let listen = "127.0.0.1:0".parse().unwrap();
    let (dir, store, server) = start_fixture(listen, AdminNet::for_listen(listen),
        AdminLimits::default()).await;
    set_password(dir.path(), "test-password-123").await;
    let address = bound(&server).await;
    let (headers, _) = pairing_login(address).await;
    let release = Arc::new((Mutex::new(false), Condvar::new()));
    let worker = release.clone();
    let jobs = Arc::new(BrainJobs::new(move |_, output: &mut dyn FnMut(&[u8])| {
        output(b"private-value\n");
        let (lock, cond) = &*worker;
        let mut ready = lock.lock().unwrap();
        while !*ready { ready = cond.wait(ready).unwrap(); }
        0
    }, || false, dir.path().join("restart-busy.lock"), || 1));
    let restart = Arc::new(RestartService::with_brain_jobs(Some("test"), |_| {
        panic!("busy restart fired");
    }, jobs.clone()));
    server.set_brain_jobs_for_test(jobs.clone());
    server.set_restart_for_test(restart);
    assert_eq!(jobs.start(Kind::Update), Start::Started);
    let (head, running) = request(address, "GET", "/api/restart", &headers, "").await;
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    assert_eq!(running["running"], serde_json::json!([
        {"kind":"agent", "name":"Una tarea del cerebro"}
    ]));
    assert!(!running.to_string().contains("private-value"));
    let (head, body) = request(address, "POST", "/api/restart", &headers,
        r#"{"confirm":true}"#).await;
    assert!(head.starts_with("HTTP/1.1 409"), "{head}");
    assert_eq!(body["error"], "busy");
    let audits: Vec<_> = store.list_audit().unwrap().into_iter()
        .filter(|row| row.action == "web.restart").collect();
    assert_eq!(audits.len(), 1);
    assert_eq!(audits[0].actor, "web:admin");
    assert_eq!(audits[0].outcome, "refused");
    let (lock, cond) = &*release;
    *lock.lock().unwrap() = true;
    cond.notify_all();
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn restart_accepts_once_and_records_shutdown() {
    use nova_core::brain_jobs::BrainJobs;
    use nova_core::restart::RestartService;
    let listen = "127.0.0.1:0".parse().unwrap();
    let (dir, store, server) = start_fixture(listen, AdminNet::for_listen(listen),
        AdminLimits::default()).await;
    set_password(dir.path(), "test-password-123").await;
    let address = bound(&server).await;
    let (headers, _) = pairing_login(address).await;
    let jobs = Arc::new(BrainJobs::new(|_, _: &mut dyn FnMut(&[u8])| 0,
        || false, dir.path().join("restart-test.lock"), || 1));
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let restart = Arc::new(RestartService::with_brain_jobs(Some("test"), move |code| {
        let _ = tx.send(code);
    }, jobs));
    server.set_restart_for_test(restart);
    let (head, body) = request(address, "POST", "/api/restart", &headers,
        r#"{"confirm":true}"#).await;
    assert!(head.starts_with("HTTP/1.1 202"), "{head}");
    assert_eq!(body, serde_json::json!({}));
    assert_eq!(tokio::time::timeout(Duration::from_secs(5), rx.recv()).await.unwrap(), Some(75));
    let (head, body) = request(address, "POST", "/api/restart", &headers,
        r#"{"confirm":true}"#).await;
    assert!(head.starts_with("HTTP/1.1 409"), "{head}");
    assert_eq!(body["error"], "busy");
    let audits: Vec<_> = store.list_audit().unwrap().into_iter()
        .filter(|row| row.action == "web.restart").collect();
    assert_eq!(audits.len(), 2);
    assert_eq!(audits.iter().filter(|row| row.outcome == "ok").count(), 1);
    assert_eq!(audits.iter().filter(|row| row.outcome == "refused").count(), 1);
    assert!(audits.iter().all(|row| row.actor == "web:admin"));
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn brain_jobs_over_https() {
    use nova_core::brain_jobs::{BrainJobs, Kind};
    use std::sync::{Condvar, Mutex};

    let listen = "127.0.0.1:0".parse().unwrap();
    let (dir, store, server) = start_fixture(listen, AdminNet::for_listen(listen),
        AdminLimits::default()).await;
    set_password(dir.path(), "test-password-123").await;
    let address = bound(&server).await;
    let (headers, _) = pairing_login(address).await;
    let calls = Arc::new(Mutex::new(Vec::new()));
    let recorded = calls.clone();
    let release = Arc::new((Mutex::new(false), Condvar::new()));
    let worker_release = release.clone();
    let gate = Arc::new(tokio::sync::Mutex::new(()));
    let version_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted_versions = version_calls.clone();
    let jobs = Arc::new(BrainJobs::new(move |kind, output: &mut dyn FnMut(&[u8])| {
        recorded.lock().unwrap().push(kind);
        output(b"password=private-value\n");
        for _ in 0..300 {
            output(&vec![b'x'; 1023]);
            output(b"\n");
        }
        output(b"password=private-value\n");
        if kind == Kind::Update {
            let (lock, cond) = &*worker_release;
            let mut ready = lock.lock().unwrap();
            while !*ready { ready = cond.wait(ready).unwrap(); }
        }
        if kind == Kind::Upgrade { 7 } else { 0 }
    }, || false, dir.path().join("fake-update.lock"), || 42)
        .with_turn_gate(gate.clone())
        .with_versions(move || {
            counted_versions.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(serde_json::json!({"nova":"2","brain":"1","extensions":"3"}))
        }));
    server.set_brain_jobs_for_test(jobs.clone());
    let (_, first) = request(address, "GET", "/api/brain", &headers, "").await;
    let (_, second) = request(address, "GET", "/api/brain", &headers, "").await;
    assert_eq!(first["versions"], second["versions"]);
    assert_eq!(version_calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    let anonymous = format!("Origin: https://{address}\r\nContent-Type: application/json\r\n");
    let (head, _) = request(address, "POST", "/api/brain/job", &anonymous,
        r#"{"kind":"update"}"#).await;
    assert!(head.starts_with("HTTP/1.1 401"), "{head}");
    assert!(calls.lock().unwrap().is_empty());
    assert!(!store.list_audit().unwrap().iter().any(|row| row.action == "web.brain.job"));

    let wrong = headers.replace("X-Nova-CSRF:", "X-Wrong-CSRF:");
    let (head, _) = request(address, "POST", "/api/brain/job", &wrong,
        r#"{"kind":"update"}"#).await;
    assert!(head.starts_with("HTTP/1.1 403"), "{head}");
    assert!(calls.lock().unwrap().is_empty());
    let held = gate.try_lock().unwrap();
    let (head, body) = request(address, "POST", "/api/brain/job", &headers,
        r#"{"kind":"update"}"#).await;
    assert!(head.starts_with("HTTP/1.1 409"), "{head}");
    assert_eq!(body["error"], "turn");
    assert!(calls.lock().unwrap().is_empty());
    drop(held);
    let (head, _) = request(address, "POST", "/api/brain/job", &headers,
        r#"{"kind":"update"}"#).await;
    assert!(head.starts_with("HTTP/1.1 202"), "{head}");
    let (head, body) = request(address, "POST", "/api/brain/job", &headers,
        r#"{"kind":"upgrade"}"#).await;
    assert!(head.starts_with("HTTP/1.1 409"), "{head}");
    assert_eq!(body["error"], "busy");
    let (head, body) = request(address, "GET", "/api/brain", &headers, "").await;
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    assert_eq!(body["versions"]["brain"], "1");
    assert_eq!(body["job"]["state"], "running");
    let (lock, cond) = &*release;
    *lock.lock().unwrap() = true;
    cond.notify_all();
    for (kind, expected) in [("update", "done"), ("upgrade", "failed"),
        ("extensions", "done")] {
        if kind != "update" {
            let body = format!("{{\"kind\":\"{kind}\"}}");
            let (head, _) = request(address, "POST", "/api/brain/job", &headers, &body).await;
            assert!(head.starts_with("HTTP/1.1 202"), "{head}");
        }
        let result = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let (_, body) = request(address, "GET", "/api/brain", &headers, "").await;
                if body["job"]["state"] != "running" { break body; }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.unwrap();
        assert_eq!(result["job"]["kind"], kind);
        assert_eq!(result["job"]["state"], expected);
        let lines = result["job"]["lines"].as_array().unwrap();
        let output = lines.iter().map(|line| line.as_str().unwrap()).collect::<String>();
        assert!(!output.contains("private-value"));
        assert!(output.contains("[línea oculta: podía contener una clave]"));
        assert!(output.len() <= 256 * 1024);
    }
    let (head, _) = request(address, "POST", "/api/brain/job", &headers,
        r#"{"kind":"unknown"}"#).await;
    assert!(head.starts_with("HTTP/1.1 400"), "{head}");
    assert_eq!(*calls.lock().unwrap(), vec![Kind::Update, Kind::Upgrade, Kind::Extensions]);
    let audits: Vec<_> = store.list_audit().unwrap().into_iter()
        .filter(|row| row.action == "web.brain.job").collect();
    assert_eq!(audits.len(), 7);
    assert_eq!(audits.iter().filter(|row| row.outcome == "ok").count(), 3);
    assert_eq!(audits.iter().filter(|row| row.outcome == "refused").count(), 4);
    assert_eq!(audits.iter().filter(|row| row.actor == "web:admin").count(), 7);
    assert!(!format!("{audits:?}").contains("private-value"));
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn web_jobs_audit_final_outcomes_after_response() {
    use nova_core::brain_jobs::{BrainJobs, Kind};
    let listen = "127.0.0.1:0".parse().unwrap();
    let (dir, store, server) = start_fixture(listen, AdminNet::for_listen(listen),
        AdminLimits::default()).await;
    set_password(dir.path(), "test-password-123").await;
    let address = bound(&server).await;
    let (headers, _) = pairing_login(address).await;
    let jobs = BrainJobs::new(|kind, output: &mut dyn FnMut(&[u8])| {
        output(b"private job content");
        if kind == Kind::Update { 0 } else { 7 }
    }, || false, dir.path().join("audit-end.lock"), || 42);
    server.set_brain_jobs_for_test(Arc::new(jobs));
    for (kind, outcome, count) in [("update", "ok", 1), ("upgrade", "failed", 2)] {
        let body = format!("{{\"kind\":\"{kind}\"}}");
        let (head, _) = request(address, "POST", "/api/brain/job", &headers, &body).await;
        assert!(head.starts_with("HTTP/1.1 202"), "{head}");
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let rows = store.list_audit().unwrap();
                let ends: Vec<_> = rows.iter().filter(|row| row.action == "web.brain.job.end")
                    .collect();
                if ends.len() == count {
                    let end = ends.last().unwrap();
                    assert_eq!(end.outcome, outcome);
                    assert_eq!(end.actor, "web:admin");
                    assert_eq!(end.params_json, r#"{"address":"127.0.0.1"}"#);
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.expect("missing job completion audit");
    }
    let (_, activity) = request(address, "GET", "/api/activity", &headers, "").await;
    let ends: Vec<_> = activity["items"].as_array().unwrap().iter()
        .filter(|item| item["action"] == "brain_update_end").collect();
    assert_eq!(ends.len(), 2);
    assert_eq!(ends[0]["result"], "failed");
    assert_eq!(ends[1]["result"], "ok");
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn shutdown_during_job_does_not_audit_an_end() {
    use nova_core::brain_jobs::BrainJobs;
    use std::sync::{Condvar, Mutex};
    let listen = "127.0.0.1:0".parse().unwrap();
    let (dir, store, server) = start_fixture(listen, AdminNet::for_listen(listen),
        AdminLimits::default()).await;
    set_password(dir.path(), "test-password-123").await;
    let address = bound(&server).await;
    let (headers, _) = pairing_login(address).await;
    let release = Arc::new((Mutex::new(false), Condvar::new()));
    let worker = release.clone();
    let jobs = Arc::new(BrainJobs::new(move |_, _: &mut dyn FnMut(&[u8])| {
        let (lock, cond) = &*worker;
        let mut ready = lock.lock().unwrap();
        while !*ready { ready = cond.wait(ready).unwrap(); }
        0
    }, || false, dir.path().join("shutdown-job.lock"), || 42));
    server.set_brain_jobs_for_test(jobs.clone());
    let (head, _) = request(address, "POST", "/api/brain/job", &headers,
        r#"{"kind":"update"}"#).await;
    assert!(head.starts_with("HTTP/1.1 202"), "{head}");
    server.shutdown().await;
    let (lock, cond) = &*release;
    *lock.lock().unwrap() = true;
    cond.notify_all();
    tokio::time::timeout(Duration::from_secs(5), async {
        while jobs.is_running() { tokio::time::sleep(Duration::from_millis(5)).await; }
    }).await.unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!store.list_audit().unwrap().iter().any(|row| row.action == "web.brain.job.end"));
}

#[tokio::test(flavor = "multi_thread")]
async fn brain_job_lock_error_is_unavailable() {
    use nova_core::brain_jobs::BrainJobs;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let listen = "127.0.0.1:0".parse().unwrap();
    let (dir, store, server) = start_fixture(listen, AdminNet::for_listen(listen),
        AdminLimits::default()).await;
    set_password(dir.path(), "test-password-123").await;
    let address = bound(&server).await;
    let (headers, _) = pairing_login(address).await;
    let calls = Arc::new(AtomicUsize::new(0));
    let observed = calls.clone();
    let jobs = BrainJobs::new(move |_, _: &mut dyn FnMut(&[u8])| {
        observed.fetch_add(1, Ordering::SeqCst);
        0
    }, || false, dir.path().join("missing/lock"), || 42);
    server.set_brain_jobs_for_test(Arc::new(jobs));
    let (head, body) = request(address, "POST", "/api/brain/job", &headers,
        r#"{"kind":"update"}"#).await;
    assert!(head.starts_with("HTTP/1.1 503"), "{head}");
    assert_eq!(body["error"], "unavailable");
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let audits: Vec<_> = store.list_audit().unwrap().into_iter()
        .filter(|row| row.action == "web.brain.job").collect();
    assert_eq!(audits.len(), 1);
    assert_eq!(audits[0].outcome, "refused");
    server.shutdown().await;
}

fn asset_references(path: &str, source: &str) -> Vec<String> {
    let mut found = Vec::new();
    if path == "/" || path.ends_with(".html") {
        for marker in ["src=\"", "src='", "href=\"", "href='"] {
            for (index, _) in source.match_indices(marker) {
                let rest = &source[index + marker.len()..];
                let value = rest.split(marker.chars().last().unwrap()).next().unwrap();
                found.push(value.to_owned());
            }
        }
    } else if path.ends_with(".js") {
        for marker in ["from '", "from \""] {
            for (index, _) in source.match_indices(marker) {
                let rest = &source[index + marker.len()..];
                let value = rest.split(marker.chars().last().unwrap()).next().unwrap();
                found.push(value.to_owned());
            }
        }
    } else if path.ends_with(".css") {
        for (index, _) in source.match_indices("url(") {
            let rest = &source[index + 4..];
            let value = rest.split(')').next().unwrap().trim().trim_matches(['\'', '"']);
            found.push(value.to_owned());
        }
    }
    found.into_iter().filter(|value| {
        !value.is_empty() && !value.starts_with('#') && !value.starts_with("data:")
    }).map(|value| {
        let parent = path.rsplit_once('/').map_or("", |(parent, _)| parent);
        let value = value.strip_prefix("./").unwrap_or(&value);
        if value.starts_with('/') { value.to_owned() } else { format!("{parent}/{value}") }
    }).collect()
}

#[tokio::test]
async fn recursively_reachable_product_assets_are_served() {
    use std::collections::{BTreeSet, VecDeque};
    let listen = "127.0.0.1:0".parse().unwrap();
    let (_dir, store, server) = start_fixture(listen, AdminNet::for_listen(listen),
        AdminLimits::default()).await;
    enable(&store);
    let address = bound(&server).await;
    let mut todo = VecDeque::from(["/".to_owned()]);
    let mut visited = BTreeSet::new();
    while let Some(path) = todo.pop_front() {
        if !visited.insert(path.clone()) {
            continue;
        }
        let (head, body) = request_bytes(address, "GET", &path, "", "").await;
        assert!(head.starts_with("HTTP/1.1 200"), "{path}: {head}");
        let kind = if path == "/" || path.ends_with(".html") {
            "text/html; charset=utf-8"
        } else if path.ends_with(".js") {
            "text/javascript; charset=utf-8"
        } else if path.ends_with(".css") {
            "text/css; charset=utf-8"
        } else if path.ends_with(".webp") {
            "image/webp"
        } else {
            panic!("unknown asset type: {path}");
        };
        assert!(head.contains(&format!("content-type: {kind}")), "{path}: {head}");
        if kind != "image/webp" {
            let source = String::from_utf8(body).unwrap();
            todo.extend(asset_references(&path, &source));
        }
    }
    for path in ["/activity.js", "/devices.js", "/providers.js", "/restart.js"] {
        assert!(visited.contains(path), "module not reached: {path}");
    }
    assert!(request(address, "GET", "/tools/preview.cjs", "", "").await.0
        .starts_with("HTTP/1.1 404"));
    server.shutdown().await;
}

#[tokio::test]
async fn devices_are_authenticated_and_do_not_expose_private_fields() {
    use nova_core::storage::{Node, NodeStatus, Role};
    let listen = "127.0.0.1:0".parse().unwrap();
    let (dir, store, server) = start_fixture(listen, AdminNet::for_listen(listen),
        AdminLimits::default()).await;
    store.insert_node(&Node {
        id: "maple".into(),
        display_name: "Maple".into(),
        parent_id: None,
        os: "linux".into(),
        user: "private-user".into(),
        host: "10.20.30.40".into(),
        fingerprint: "private-fingerprint".into(),
        role: Role::Node,
        status: NodeStatus::Offline,
        bound_at: 1,
        last_seen: Some(2),
        client_version: None,
        inventory_json: None,
    }).unwrap();
    set_password(dir.path(), "test-password-123").await;
    let address = bound(&server).await;
    let (head, body) = request(address, "GET", "/api/devices", "", "").await;
    assert!(head.starts_with("HTTP/1.1 401"), "{head} {body}");
    let headers = format!("Origin: https://{address}\r\nContent-Type: application/json\r\n");
    let (head, _) = request(address, "POST", "/api/login", &headers,
        r#"{"user":"admin","password":"test-password-123"}"#).await;
    let cookie = head.lines().find_map(|line| line.strip_prefix("set-cookie: ")).unwrap()
        .split(';').next().unwrap();
    let (head, body) = request(address, "GET", "/api/devices",
        &format!("Cookie: {cookie}\r\n"), "").await;
    assert!(head.starts_with("HTTP/1.1 200"), "{head} {body}");
    assert_eq!(body, serde_json::json!({"devices":[{
        "id":"maple", "name":"Maple", "kind":"node", "parent":null,
        "online":false, "last_seen":2, "approver":false, "revoked":false
    }], "pwa":null}));
    server.shutdown().await;
}

#[tokio::test]
async fn home_and_activity_are_private_authenticated_and_paginated() {
    use nova_core::storage::{Attention, NewAuditEntry, Node, NodeStatus, Role};
    let listen = "127.0.0.1:0".parse().unwrap();
    let (dir, store, server) = start_fixture(listen, AdminNet::for_listen(listen),
        AdminLimits::default()).await;
    store.insert_node(&Node {
        id: "maple".into(),
        display_name: "Maple".into(),
        parent_id: None,
        os: "linux".into(),
        user: "private-user".into(),
        host: "10.20.30.40".into(),
        fingerprint: "private-fingerprint".into(),
        role: Role::Node,
        status: NodeStatus::Offline,
        bound_at: 1,
        last_seen: None,
        client_version: None,
        inventory_json: None,
    }).unwrap();
    nova_core::secret_store::SecretStore::new(&store, &dir.path().join("core"))
        .create("PRIVATE_VAULT_NAME", "private-vault-value", vec![], "operator", 1).unwrap();
    store.upsert_attention(&Attention { question: None,
        id: 0,
        node: "maple".into(),
        session: "magnet".into(),
        kind: "needs_you".into(),
        title: "private message text".into(),
        cwd: String::new(),
        detail: Some("private vault name".into()),
        question_id: Some("question".into()),
        options: None,
        since: 1,
        created_at: 1,
        updated_at: 1,
        resolved_at: None,
        resolution: None,
    }).unwrap();
    set_password(dir.path(), "test-password-123").await;
    let address = bound(&server).await;
    for path in ["/api/home", "/api/activity"] {
        let (head, body) = request(address, "GET", path, "", "").await;
        assert!(head.starts_with("HTTP/1.1 401"), "{path}: {head} {body}");
    }
    let headers = format!("Origin: https://{address}\r\nContent-Type: application/json\r\n");
    let (head, _) = request(address, "POST", "/api/login", &headers,
        r#"{"user":"admin","password":"test-password-123"}"#).await;
    let cookie = head.lines().find_map(|line| line.strip_prefix("set-cookie: ")).unwrap()
        .split(';').next().unwrap();
    let auth = format!("Cookie: {cookie}\r\n");
    let (head, home) = request(address, "GET", "/api/home", &auth, "").await;
    assert!(head.starts_with("HTTP/1.1 200"), "{head} {home}");
    assert_eq!(home["brain"]["state"], "down");
    assert_eq!(home["devices"], serde_json::json!({"online":0, "total":1,
        "list":[{"name":"Maple", "online":false}]}));
    assert_eq!(home["pending"], 1);
    assert!(home["started_at"].as_i64().unwrap() > 0);
    assert!(home["version"].is_string());
    assert!(home["theme"].is_string());
    for secret in ["private message text", "private vault name", "PRIVATE_VAULT_NAME",
        "private-vault-value", "10.20.30.40"] {
        assert!(!home.to_string().contains(secret));
    }
    let (_, activity) = request(address, "GET", "/api/activity", &auth, "").await;
    assert_eq!(activity["items"].as_array().unwrap().len(), 1);
    assert_eq!(activity["items"][0]["action"], "login");
    assert_eq!(activity["more"], false);
    for index in 0..7 {
        store.append_audit(&NewAuditEntry {
            ts: 100 + index,
            actor: "web:admin".into(),
            action: "web.logout".into(),
            target_node: None,
            params_json: r#"{"address":"127.0.0.2","message":"private message text",
                "vault":"private vault name","host":"10.20.30.40"}"#.into(),
            outcome: "ok".into(),
        }).unwrap();
    }
    let (head, first) = request(address, "GET", "/api/activity", &auth, "").await;
    assert!(head.starts_with("HTTP/1.1 200"), "{head} {first}");
    assert_eq!(first["items"].as_array().unwrap().len(), 5);
    assert_eq!(first["items"][0]["at"], 106);
    assert_eq!(first["items"][0]["address"], "127.0.0.2");
    assert_eq!(first["items"][0]["result"], "ok");
    assert_eq!(first["more"], true);
    let before = first["items"][4]["id"].as_str().unwrap();
    let (_, second) = request(address, "GET", &format!("/api/activity?before={before}"),
        &auth, "").await;
    assert_eq!(second["items"].as_array().unwrap().len(), 3);
    assert_eq!(second["more"], false);
    for secret in ["private message text", "private vault name", "PRIVATE_VAULT_NAME",
        "private-vault-value", "10.20.30.40"] {
        assert!(!first.to_string().contains(secret));
        assert!(!second.to_string().contains(secret));
    }
    server.shutdown().await;
}

#[tokio::test]
async fn interrupted_pair_audit_has_one_activity_entry() {
    use nova_core::storage::NewAuditEntry;
    let listen = "127.0.0.1:0".parse().unwrap();
    let (dir, store, server) = start_fixture(listen, AdminNet::for_listen(listen),
        AdminLimits::default()).await;
    set_password(dir.path(), "test-password-123").await;
    let address = bound(&server).await;
    let (headers, _) = pairing_login(address).await;
    for (action, outcome) in [("node.approve", "failed: exchange interrupted"),
        ("web.pair.confirm", "refused")] {
        store.append_audit(&NewAuditEntry {
            ts: 1, actor: "web:admin".into(), action: action.into(), target_node: None,
            params_json: r#"{"address":"127.0.0.1"}"#.into(), outcome: outcome.into(),
        }).unwrap();
    }
    let (head, activity) = request(address, "GET", "/api/activity", &headers, "").await;
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    let items = activity["items"].as_array().unwrap();
    assert_eq!(items.iter().map(|item| item["action"].as_str().unwrap()).collect::<Vec<_>>(),
        ["device_paired", "login"]);
    assert_eq!(items[0]["result"], "refused");
    assert_eq!(activity["more"], false);
    let rows = store.list_audit().unwrap();
    assert_eq!(rows.iter().filter(|row| row.action == "node.approve").count(), 1);
    assert_eq!(rows.iter().filter(|row| row.action == "web.pair.confirm").count(), 1);
    server.shutdown().await;
}

#[tokio::test]
async fn activity_reports_job_and_refused_pair_start() {
    use nova_core::storage::NewAuditEntry;
    let listen = "127.0.0.1:0".parse().unwrap();
    let (dir, store, server) = start_fixture(listen, AdminNet::for_listen(listen),
        AdminLimits::default()).await;
    set_password(dir.path(), "test-password-123").await;
    let address = bound(&server).await;
    let (headers, _) = pairing_login(address).await;
    for (action, outcome) in [("web.brain.job", "ok"), ("web.brain.job", "refused"),
        ("web.pair.start", "refused"), ("web.pair.start", "ok")] {
        store.append_audit(&NewAuditEntry { ts: 1, actor: "web:admin".into(),
            action: action.into(), target_node: None, params_json: "{}".into(),
            outcome: outcome.into() }).unwrap();
    }
    let (head, body) = request(address, "GET", "/api/activity", &headers, "").await;
    assert!(head.starts_with("HTTP/1.1 200"), "{head} {body}");
    let items = body["items"].as_array().unwrap();
    let kinds: Vec<_> = items.iter().take(4)
        .map(|item| (item["action"].as_str().unwrap(), item["result"].as_str().unwrap()))
        .collect();
    assert_eq!(kinds, [("other", "ok"), ("device_pair_start", "refused"),
        ("brain_update", "refused"), ("brain_update", "ok")]);
    server.shutdown().await;
}

#[tokio::test]
async fn home_and_activity_handle_empty_data() {
    let listen = "127.0.0.1:0".parse().unwrap();
    let (dir, store, server) = start_fixture(listen, AdminNet::for_listen(listen),
        AdminLimits::default()).await;
    set_password(dir.path(), "test-password-123").await;
    let database = rusqlite::Connection::open(dir.path().join("core/core.db")).unwrap();
    database.execute_batch("CREATE TRIGGER skip_web_login BEFORE INSERT ON audit_log \
        WHEN NEW.action = 'web.login' BEGIN SELECT RAISE(IGNORE); END;").unwrap();
    let address = bound(&server).await;
    let headers = format!("Origin: https://{address}\r\nContent-Type: application/json\r\n");
    let (head, _) = request(address, "POST", "/api/login", &headers,
        r#"{"user":"admin","password":"test-password-123"}"#).await;
    let cookie = head.lines().find_map(|line| line.strip_prefix("set-cookie: ")).unwrap()
        .split(';').next().unwrap();
    let auth = format!("Cookie: {cookie}\r\n");
    let (head, home) = request(address, "GET", "/api/home", &auth, "").await;
    assert!(head.starts_with("HTTP/1.1 200"), "{head} {home}");
    assert_eq!(home["devices"], serde_json::json!({"online":0,"total":0,"list":[]}));
    assert_eq!(home["pending"], 0);
    let (head, activity) = request(address, "GET", "/api/activity", &auth, "").await;
    assert!(head.starts_with("HTTP/1.1 200"), "{head} {activity}");
    assert_eq!(activity, serde_json::json!({"items":[],"more":false}));
    drop(store);
    server.shutdown().await;
}

#[tokio::test]
async fn operator_operations_have_no_generic_web_dispatch() {
    use nova_core::daemon::operator::Op;
    let listen = "127.0.0.1:0".parse().unwrap();
    let (dir, store, server) = start_fixture(listen, AdminNet::for_listen(listen),
        AdminLimits::default()).await;
    set_password(dir.path(), "test-password-123").await;
    let address = bound(&server).await;
    let headers = format!("Origin: https://{address}\r\nContent-Type: application/json\r\n");
    let (head, login) = request(address, "POST", "/api/login", &headers,
        r#"{"user":"admin","password":"test-password-123"}"#).await;
    let cookie = head.lines().find_map(|line| line.strip_prefix("set-cookie: ")).unwrap()
        .split(';').next().unwrap();
    let csrf = login["csrf"].as_str().unwrap();
    let auth = format!("{headers}Cookie: {cookie}\r\nX-Nova-CSRF: {csrf}\r\n");
    let before = store.list_audit().unwrap();
    let variants = serde_json::from_str::<Op>("\"invalid-operation\"")
        .unwrap_err().to_string();
    let variants = variants.split_once("expected one of ").unwrap().1;
    for op in variants.split('`').skip(1).step_by(2) {
        let body = serde_json::json!({"op":op,"action":"answer"}).to_string();
        for path in [format!("/api/{op}"), "/api/operator".to_owned()] {
            let (head, result) = request(address, "POST", &path, &auth, &body).await;
            assert!(head.starts_with("HTTP/1.1 404"), "{op} {path}: {head} {result}");
        }
    }
    assert_eq!(store.list_audit().unwrap(), before);
    server.shutdown().await;
}

#[tokio::test]
async fn revoke_confirms_name_audits_and_disconnects_the_live_device() {
    use nova_core::storage::{Certificate, Node, NodeStatus, Role};
    use nova_link::{Dialer, Event};
    use nova_proto::Hello;
    let listen = "127.0.0.1:0".parse().unwrap();
    let (dir, store, server) = start_fixture(listen, AdminNet::for_listen(listen),
        AdminLimits::default()).await;
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
    let ca = nova_pki::Ca::load(&dir.path().join("core/ca")).unwrap();
    let key = nova_pki::PkiKey::generate().unwrap();
    let cert = ca.issue_client(&key.csr_der().unwrap(), "maple", nova_pki::Role::Node, now)
        .unwrap();
    store.insert_node(&Node {
        id: "maple".into(), display_name: "Maple".into(), parent_id: None,
        os: "linux".into(), user: "user".into(), host: "host".into(),
        fingerprint: key.spki_fingerprint(), role: Role::Node, status: NodeStatus::Offline,
        bound_at: now, last_seen: None, client_version: None, inventory_json: None,
    }).unwrap();
    store.insert_certificate(&Certificate {
        serial: cert.serial.clone(), node_id: "maple".into(), role: Role::Node,
        fingerprint: key.spki_fingerprint(), bundle_sent_at: Some(now),
        not_before: cert.not_before, not_after: cert.not_after, revoked_at: None,
        revoke_reason: None,
    }).unwrap();
    let tls = nova_pki::client_config(ca.cert_der(), vec![cert.der.into()], &key).unwrap();
    let dial = Dialer::new(server.local_addr.to_string(), "127.0.0.1", Arc::new(tls),
        nova_link::Config::new("maple"));
    let hello = Hello {
        node_id: "maple".into(), client_version: "1".into(), protocol_version: 1,
        os: "linux".into(), child_nodes: vec![], protocol_minor: 12, app: None,
        capabilities: None,
    };
    let (mut device, _) = dial.connect(&hello, Some(1)).await.unwrap();
    set_password(dir.path(), "test-password-123").await;
    let address = bound(&server).await;
    let base = format!("Origin: https://{address}\r\nContent-Type: application/json\r\n");
    let (head, login) = request(address, "POST", "/api/login", &base,
        r#"{"user":"admin","password":"test-password-123"}"#).await;
    let cookie = head.lines().find_map(|line| line.strip_prefix("set-cookie: ")).unwrap()
        .split(';').next().unwrap();
    let csrf = login["csrf"].as_str().unwrap();
    let auth = format!("{base}Cookie: {cookie}\r\nX-Nova-CSRF: {csrf}\r\n");
    let no_csrf = format!("{base}Cookie: {cookie}\r\n");
    let wrong_origin = format!("Origin: https://foreign.invalid\r\n\
        Content-Type: application/json\r\nCookie: {cookie}\r\nX-Nova-CSRF: {csrf}\r\n");
    let before_node = store.get_node("maple").unwrap();
    let before_cert = store.list_certificates("maple").unwrap();
    for (headers, body, status) in [
        (auth.as_str(), r#"{"id":"maple","name":"Magnet"}"#, 409),
        (auth.as_str(), r#"{"id":"missing","name":"Maple"}"#, 404),
        (no_csrf.as_str(), r#"{"id":"maple","name":"Maple"}"#, 403),
        (wrong_origin.as_str(), r#"{"id":"maple","name":"Maple"}"#, 403),
        (base.as_str(), r#"{"id":"maple","name":"Maple"}"#, 401),
    ] {
        let (head, response) = request(address, "POST", "/api/devices/remove", headers, body)
            .await;
        assert!(head.starts_with(&format!("HTTP/1.1 {status}")), "{head} {response}");
        assert_eq!(store.get_node("maple").unwrap(), before_node);
        assert_eq!(store.list_certificates("maple").unwrap(), before_cert);
        if let Ok(event) = tokio::time::timeout(Duration::from_millis(30), device.next()).await {
            assert!(!matches!(event, Err(_) | Ok(Event::Offline)), "device disconnected");
        }
    }
    let refusals = store.list_audit().unwrap();
    let refusals: Vec<_> = refusals.iter().filter(|row| row.actor == "web:admin"
        && row.action == "web.revoke" && row.outcome == "refused").collect();
    assert_eq!(refusals.len(), 4);
    for row in refusals {
        assert_eq!(row.params_json, r#"{"address":"127.0.0.1"}"#);
    }
    let (head, _) = request(address, "POST", "/api/devices/remove", &auth,
        r#"{"id":"maple","name":"Maple"}"#).await;
    assert!(head.starts_with("HTTP/1.1 204"), "{head}");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if matches!(device.next().await, Err(_) | Ok(Event::Offline)) { break; }
        }
    }).await.expect("device connection was not closed");
    assert!(dial.connect(&hello, Some(1)).await.is_err());
    assert_eq!(store.get_node("maple").unwrap().status, NodeStatus::Revoked);
    let audits = store.list_audit().unwrap();
    assert_eq!(audits.iter().filter(|row| row.actor == "web:admin"
        && row.action == "web.revoke" && row.outcome == "ok").count(), 1);
    let (_, activity) = request(address, "GET", "/api/activity",
        &format!("Cookie: {cookie}\r\n"), "").await;
    assert!(activity["items"].as_array().unwrap().iter()
        .any(|item| item["action"] == "device_removed" && item["result"] == "ok"));
    let count = store.list_audit().unwrap().len();
    let (head, _) = request(address, "POST", "/api/devices/remove", &auth,
        r#"{"id":"maple","name":"Maple"}"#).await;
    assert!(head.starts_with("HTTP/1.1 204"), "{head}");
    assert_eq!(store.list_audit().unwrap().len(), count);
    server.shutdown().await;
}

#[tokio::test]
async fn web_parent_revocation_audits_each_child_once_but_one_activity() {
    use nova_core::storage::{Node, NodeStatus, Role};
    let listen = "127.0.0.1:0".parse().unwrap();
    let (dir, store, server) = start_fixture(listen, AdminNet::for_listen(listen),
        AdminLimits::default()).await;
    for (id, parent) in [("parent", None), ("parent/a", Some("parent")),
        ("parent/b", Some("parent"))] {
        store.insert_node(&Node { id: id.into(), display_name: id.into(),
            parent_id: parent.map(str::to_string), os: "linux".into(), user: "user".into(),
            host: "host".into(), fingerprint: id.into(), role: Role::Node,
            status: NodeStatus::Offline, bound_at: 1, last_seen: None,
            client_version: None, inventory_json: None }).unwrap();
    }
    set_password(dir.path(), "test-password-123").await;
    let address = bound(&server).await;
    let (auth, _) = pairing_login(address).await;
    let (_, before) = request(address, "GET", "/api/activity", &auth, "").await;
    let previous: Vec<_> = before["items"].as_array().unwrap().iter()
        .map(|item| item["id"].clone()).collect();
    for _ in 0..2 {
        let (head, result) = request(address, "POST", "/api/devices/remove", &auth,
            r#"{"id":"parent","name":"parent"}"#).await;
        assert!(head.starts_with("HTTP/1.1 204"), "{head} {result}");
    }
    let audit = store.list_audit().unwrap();
    for id in ["parent", "parent/a", "parent/b"] {
        assert_eq!(store.get_node(id).unwrap().status, NodeStatus::Revoked);
        assert_eq!(audit.iter().filter(|row| row.actor == "web:admin"
            && (row.action == "web.revoke" || row.action == "node.revoke")
            && row.target_node.as_deref() == Some(id) && row.outcome == "ok").count(), 1,
            "missing or duplicate audit for {id}: {audit:?}");
    }
    let (_, activity) = request(address, "GET", "/api/activity", &auth, "").await;
    let added: Vec<_> = activity["items"].as_array().unwrap().iter()
        .filter(|item| !previous.contains(&item["id"]))
        .map(|item| item["action"].as_str().unwrap()).collect();
    assert_eq!(added, ["device_removed"]);
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn web_pair_confirms_device_and_does_not_grant_approval() {
    use nova_pair::{Announcement, Announcer, App, ClientInfo, PairingClient, State};
    struct Noop;
    impl Announcer for Noop {
        fn announce(&self, _: &Announcement) -> std::io::Result<()> { Ok(()) }
        fn withdraw(&self) {}
    }
    let listen = "127.0.0.1:0".parse().unwrap();
    let (dir, store, server) = start_fixture(listen, AdminNet::for_listen(listen),
        AdminLimits::default()).await;
    set_password(dir.path(), "test-password-123").await;
    let address = bound(&server).await;
    let headers = format!("Origin: https://{address}\r\nContent-Type: application/json\r\n");
    let (head, login) = request(address, "POST", "/api/login", &headers,
        r#"{"user":"admin","password":"test-password-123"}"#).await;
    let cookie = head.lines().find_map(|line| line.strip_prefix("set-cookie: ")).unwrap()
        .split(';').next().unwrap();
    let csrf = login["csrf"].as_str().unwrap();
    let auth = format!("{headers}Cookie: {cookie}\r\nX-Nova-CSRF: {csrf}\r\n");
    let client = PairingClient::open(&dir.path().join("maple"), App::Control, ClientInfo {
        name: "Maple".into(), os: "android".into(), user: "user".into(),
    }).unwrap();
    let listening = client.start(Arc::new(Noop), "127.0.0.1:0".parse().unwrap()).await.unwrap();
    let body = serde_json::json!({"address":listening.endpoint.to_string()}).to_string();
    let (head, pair) = request(address, "POST", "/api/devices/pair", &auth, &body).await;
    assert!(head.starts_with("HTTP/1.1 202"), "{head} {pair}");
    assert_eq!(pair["fingerprint"], client.fingerprint());
    let request_id = pair["request"].as_str().unwrap();
    let body = serde_json::json!({"request":request_id}).to_string();
    let (head, result) = request(address, "POST", "/api/devices/pair/confirm", &auth, &body).await;
    assert!(head.starts_with("HTTP/1.1 200"), "{head} {result}");
    listening.wait().await;
    assert_eq!(client.state(), State::Bound);
    let node = store.get_node("maple").unwrap();
    assert_eq!(node.role, nova_core::storage::Role::Control);
    let (_, devices) = request(address, "GET", "/api/devices", &format!("Cookie: {cookie}\r\n"),
        "").await;
    assert_eq!(devices["devices"][0]["approver"], false);
    let bound = client.bound_credentials().unwrap().unwrap();
    let tls = nova_pki::client_config(&bound.ca_cert_der,
        bound.client_cert_chain.iter().cloned().map(Into::into).collect(), &bound.key).unwrap();
    let dial = nova_link::Dialer::new(server.local_addr.to_string(), "127.0.0.1",
        Arc::new(tls), nova_link::Config::new("maple"));
    let hello = nova_proto::Hello { node_id: "maple".into(), client_version: "1".into(),
        protocol_version: 1, os: "android".into(), child_nodes: vec![], protocol_minor: 12,
        app: Some("control".into()), capabilities: Some(nova_proto::Capabilities {
            audio_out: Some(Default::default()), ..Default::default()
        }) };
    let (_session, _) = dial.connect(&hello, Some(1)).await.unwrap();
    use tokio::io::AsyncBufReadExt;
    let mut operator = tokio::net::UnixStream::connect(dir.path().join("core/operator.sock"))
        .await.unwrap();
    operator.write_all(b"{\"id\":1,\"op\":\"approvals\",\"action\":\"devices\"}\n")
        .await.unwrap();
    let line = tokio::io::BufReader::new(operator).lines().next_line().await.unwrap().unwrap();
    let approvals: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(approvals["devices"][0]["approved"], false, "{approvals}");
    let (head, _) = request(address, "POST", "/api/devices/remove", &auth,
        r#"{"id":"maple","name":"Maple"}"#).await;
    assert!(head.starts_with("HTTP/1.1 204"), "{head}");
    let revoke = store.list_audit().unwrap().into_iter()
        .find(|row| row.action == "web.revoke" && row.outcome == "ok").unwrap();
    assert_eq!(revoke.target_node.as_deref(), Some("maple"));
    let jobs = Arc::new(nova_core::brain_jobs::BrainJobs::new(
        |_, _: &mut dyn FnMut(&[u8])| 0, || false, dir.path().join("activity.lock"), || 1));
    server.set_brain_jobs_for_test(jobs.clone());
    let restart = nova_core::restart::RestartService::with_brain_jobs(Some("test"), |_| {}, jobs);
    server.set_restart_for_test(Arc::new(restart));
    let (head, _) = request(address, "POST", "/api/brain/job", &auth,
        r#"{"kind":"unknown"}"#).await;
    assert!(head.starts_with("HTTP/1.1 400"), "{head}");
    let (head, _) = request(address, "POST", "/api/restart", &auth,
        r#"{"confirm":true}"#).await;
    assert!(head.starts_with("HTTP/1.1 202"), "{head}");
    let (head, activity) = request(address, "GET", "/api/activity", &auth, "").await;
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    let items = activity["items"].as_array().unwrap();
    for (action, outcome) in [("device_paired", "ok"), ("device_removed", "ok"),
        ("restart", "ok"), ("brain_update", "refused")] {
        assert!(items.iter().any(|item| item["action"] == action && item["result"] == outcome),
            "missing {action}: {activity}");
    }
    assert!(!activity.to_string().contains("maple"));
    server.shutdown().await;
}

async fn check_pair_issuer_failure(failure: &str) {
    let listen = "127.0.0.1:0".parse().unwrap();
    let (dir, store, server) = start_fixture(listen, AdminNet::for_listen(listen),
        AdminLimits::default()).await;
    set_password(dir.path(), "test-password-123").await;
    let address = bound(&server).await;
    let (auth, _) = pairing_login(address).await;
    let client = nova_pair::PairingClient::open(&dir.path().join("issuer-device"),
        nova_pair::App::Client, nova_pair::ClientInfo {
            name: "Issuer Device".into(), os: "linux".into(), user: "user".into(),
        }).unwrap();
    let listening = client.start(Arc::new(PairNoop), listen).await.unwrap();
    let body = serde_json::json!({"address":listening.endpoint.to_string()}).to_string();
    let (head, pair) = request(address, "POST", "/api/devices/pair", &auth, &body).await;
    assert!(head.starts_with("HTTP/1.1 202"), "{head} {pair}");
    let confirm = serde_json::json!({"request":pair["request"]}).to_string();
    let before_pending = store.list_pending(0).unwrap();
    let before_audit = refused_pair_confirms(&store);
    let guard = std::fs::OpenOptions::new().read(true).write(true)
        .open(dir.path().join("core/server/renew.lock")).unwrap();
    let cert_path = dir.path().join("core/server/server.crt");
    let original = std::fs::read(&cert_path).unwrap();
    if failure == "busy" {
        guard.lock().unwrap();
    } else {
        std::fs::write(&cert_path, b"invalid certificate").unwrap();
    }
    let (head, result) = request(address, "POST", "/api/devices/pair/confirm", &auth, &confirm)
        .await;
    drop(guard);
    if failure == "unreadable" {
        std::fs::write(&cert_path, original).unwrap();
    }
    let (status, error) = if failure == "busy" { ("409", "busy") } else { ("503", "unavailable") };
    assert!(head.starts_with(&format!("HTTP/1.1 {status}")), "{head} {result}");
    assert_eq!(result["error"], error);
    assert_eq!(refused_pair_confirms(&store), before_audit + 1);
    assert_eq!(store.list_pending(0).unwrap(), before_pending);
    assert!(store.get_node("issuer-device").is_err());
    let (head, result) = request(address, "POST", "/api/devices/pair/confirm", &auth, &confirm)
        .await;
    assert!(head.starts_with("HTTP/1.1 200"), "{head} {result}");
    listening.wait().await;
    assert_eq!(client.state(), nova_pair::State::Bound);
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn web_pair_busy_issuer_is_audited_and_retry_succeeds() {
    check_pair_issuer_failure("busy").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn web_pair_unreadable_issuer_is_audited_and_retry_succeeds() {
    check_pair_issuer_failure("unreadable").await;
}

fn refused_pair_confirms(store: &Store) -> usize {
    store.list_audit().unwrap().iter().filter(|row| row.actor == "web:admin"
        && row.action == "web.pair.confirm" && row.outcome == "refused"
        && row.params_json == r#"{"address":"127.0.0.1"}"#).count()
}

#[tokio::test(flavor = "multi_thread")]
async fn web_pair_uses_presented_next_ca() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now).unwrap();
    let current = nova_pki::Ca::load(&dir.join("ca")).unwrap();
    let next = nova_pki::Ca::generate_next(now + 60, &current).unwrap();
    next.save_next(&dir.join("ca")).unwrap();
    assert!(matches!(nova_core::daemon::server_cert::switch_server_cert(&dir, now).unwrap(),
        nova_core::daemon::server_cert::Outcome::Renewed(_)));
    let listen = "127.0.0.1:0".parse().unwrap();
    let mut limits = AdminLimits::default();
    limits.credential_poll = Duration::from_millis(40);
    limits.bind_retry = Duration::from_millis(60);
    let admin = AdminConfig { listen, net: AdminNet::for_listen(listen), limits };
    let server = serve::start_with_admin(Config { state_dir: dir, listen }, vec![listen],
        Some(admin)).await.unwrap();
    set_password(tmp.path(), "test-password-123").await;
    let address = bound(&server).await;
    let (auth, _) = pairing_login(address).await;
    let client = nova_pair::PairingClient::open(&tmp.path().join("next-device"),
        nova_pair::App::Client, nova_pair::ClientInfo {
            name: "Next Device".into(), os: "linux".into(), user: "user".into(),
        }).unwrap();
    let listening = client.start(Arc::new(PairNoop), listen).await.unwrap();
    let body = serde_json::json!({"address":listening.endpoint.to_string()}).to_string();
    let (head, pair) = request(address, "POST", "/api/devices/pair", &auth, &body).await;
    assert!(head.starts_with("HTTP/1.1 202"), "{head} {pair}");
    let confirm = serde_json::json!({"request":pair["request"]}).to_string();
    let (head, result) = request(address, "POST", "/api/devices/pair/confirm", &auth, &confirm)
        .await;
    assert!(head.starts_with("HTTP/1.1 200"), "{head} {result}");
    listening.wait().await;
    let credentials = client.bound_credentials().unwrap().unwrap();
    assert_eq!(credentials.ca_cert_der, next.cert_der());
    assert_ne!(credentials.ca_cert_der, current.cert_der());
    let chain: Vec<CertificateDer<'_>> = credentials.client_cert_chain.iter().cloned()
        .map(Into::into).collect();
    assert!(nova_pki::verify_client_chain(&chain, next.cert_der(), now).is_ok());
    assert!(nova_pki::verify_client_chain(&chain, current.cert_der(), now).is_err());
    server.shutdown().await;
}

fn add_expiring_node(store: &Store, id: &str, now: i64) {
    use nova_core::storage::{Certificate, Node, NodeStatus, Role};
    store.insert_node(&Node {
        id: id.into(), display_name: id.into(), parent_id: None, os: "linux".into(),
        user: "user".into(), host: "host".into(), fingerprint: id.into(), role: Role::Node,
        status: NodeStatus::Offline, bound_at: now, last_seen: None, client_version: None,
        inventory_json: None,
    }).unwrap();
    store.insert_certificate(&Certificate {
        serial: id.into(), node_id: id.into(), role: Role::Node, fingerprint: id.into(),
        bundle_sent_at: None, not_before: now - 100, not_after: now + 100,
        revoked_at: None, revoke_reason: None,
    }).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn web_pair_success_wakes_certificate_expiry_worker() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    add_expiring_node(&store, "initial", now);
    let listen = "127.0.0.1:0".parse().unwrap();
    let mut limits = AdminLimits::default();
    limits.credential_poll = Duration::from_millis(40);
    let admin = AdminConfig { listen, net: AdminNet::for_listen(listen), limits };
    let server = serve::start_with_admin(Config { state_dir: dir, listen }, vec![listen],
        Some(admin)).await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if store.list_attention(true).unwrap().iter().any(|item| item.node == "initial") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }).await.expect("initial certificate check did not run");
    set_password(tmp.path(), "test-password-123").await;
    let address = bound(&server).await;
    let (auth, _) = pairing_login(address).await;
    let client = nova_pair::PairingClient::open(&tmp.path().join("wake-device"),
        nova_pair::App::Client, nova_pair::ClientInfo {
            name: "Wake Device".into(), os: "linux".into(), user: "user".into(),
        }).unwrap();
    let listening = client.start(Arc::new(PairNoop), listen).await.unwrap();
    let body = serde_json::json!({"address":listening.endpoint.to_string()}).to_string();
    let (head, pair) = request(address, "POST", "/api/devices/pair", &auth, &body).await;
    assert!(head.starts_with("HTTP/1.1 202"), "{head} {pair}");
    add_expiring_node(&store, "after-start", now);
    assert!(!store.list_attention(true).unwrap().iter().any(|item| item.node == "after-start"));
    let confirm = serde_json::json!({"request":pair["request"]}).to_string();
    let (head, result) = request(address, "POST", "/api/devices/pair/confirm", &auth, &confirm)
        .await;
    assert!(head.starts_with("HTTP/1.1 200"), "{head} {result}");
    listening.wait().await;
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if store.list_attention(true).unwrap().iter().any(|item| item.node == "after-start") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }).await.expect("web pairing did not wake certificate expiry worker");
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn pairing_disconnected_slow_start_releases_slot() {
    let listen = "127.0.0.1:0".parse().unwrap();
    let (dir, store, server) = start_fixture(listen, AdminNet::for_listen(listen),
        AdminLimits::default()).await;
    set_password(dir.path(), "test-password-123").await;
    let address = bound(&server).await;
    let (auth, _) = pairing_login(address).await;
    let slow = tokio::net::TcpListener::bind(listen).await.unwrap();
    let body = serde_json::json!({"address":slow.local_addr().unwrap().to_string()}).to_string();
    let auth_clone = auth.clone();
    let start = tokio::spawn(async move {
        request(address, "POST", "/api/devices/pair", &auth_clone, &body).await
    });
    let (_socket, _) = tokio::time::timeout(Duration::from_secs(3), slow.accept())
        .await.unwrap().unwrap();
    start.abort();
    let client = nova_pair::PairingClient::open(&dir.path().join("second"),
        nova_pair::App::Client, nova_pair::ClientInfo {
            name: "Second".into(), os: "linux".into(), user: "user".into(),
        }).unwrap();
    let listener = client.start(Arc::new(PairNoop), listen).await.unwrap();
    let body = serde_json::json!({"address":listener.endpoint.to_string()}).to_string();
    let (head, pair) = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let response = request(address, "POST", "/api/devices/pair", &auth, &body).await;
            if response.0.starts_with("HTTP/1.1 202") { break response; }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }).await.expect("disconnected probe retained slot");
    assert!(head.starts_with("HTTP/1.1 202"));
    let cancel = serde_json::json!({"request":pair["request"]}).to_string();
    assert!(request(address, "POST", "/api/devices/pair/cancel", &auth, &cancel).await.0
        .starts_with("HTTP/1.1 204"));
    let added = operator_request_for_pair(&dir.path().join("core"),
        serde_json::json!({"id":1,"op":"node.add","address":listener.endpoint.to_string()}))
        .await;
    assert_eq!(added["ok"], true, "{added}");
    assert!(store.get_pending("second").is_ok());
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn pairing_cancel_aborts_inflight_probe() {
    let listen = "127.0.0.1:0".parse().unwrap();
    let (dir, store, server) = start_fixture(listen, AdminNet::for_listen(listen),
        AdminLimits::default()).await;
    set_password(dir.path(), "test-password-123").await;
    let address = bound(&server).await;
    let (auth, _) = pairing_login(address).await;
    let slow = tokio::net::TcpListener::bind(listen).await.unwrap();
    let body = serde_json::json!({"address":slow.local_addr().unwrap().to_string()}).to_string();
    let start_auth = auth.clone();
    let task = tokio::spawn(async move {
        request(address, "POST", "/api/devices/pair", &start_auth, &body).await
    });
    let (mut socket, _) = slow.accept().await.unwrap();
    let (head, result) = request(address, "POST", "/api/devices/pair/cancel", &auth, "{}").await;
    assert!(head.starts_with("HTTP/1.1 204"), "{head} {result}");
    let mut buffer = [0; 1024];
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            match socket.read(&mut buffer).await {
                Ok(0) | Err(_) => break,
                Ok(_) => (),
            }
        }
    }).await.expect("probe survived cancellation");
    assert!(store.list_pending(0).unwrap().is_empty());
    assert!(task.await.unwrap().0.starts_with("HTTP/1.1 404"));
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn pairing_shutdown_aborts_inflight_probe() {
    let listen = "127.0.0.1:0".parse().unwrap();
    let (dir, store, server) = start_fixture(listen, AdminNet::for_listen(listen),
        AdminLimits::default()).await;
    set_password(dir.path(), "test-password-123").await;
    let address = bound(&server).await;
    let (auth, _) = pairing_login(address).await;
    let slow = tokio::net::TcpListener::bind(listen).await.unwrap();
    let body = serde_json::json!({"address":slow.local_addr().unwrap().to_string()}).to_string();
    let task = tokio::spawn(async move {
        request(address, "POST", "/api/devices/pair", &auth, &body).await
    });
    let (mut socket, _) = slow.accept().await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), server.shutdown()).await.unwrap();
    let mut buffer = [0; 1024];
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            match socket.read(&mut buffer).await {
                Ok(0) | Err(_) => break,
                Ok(_) => (),
            }
        }
    }).await.expect("probe survived shutdown");
    assert!(store.list_pending(0).unwrap().is_empty());
    task.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn pairing_other_session_waits_only_for_probe_bound() {
    let listen = "127.0.0.1:0".parse().unwrap();
    let limits = AdminLimits { pair_probe: Duration::from_millis(400), ..Default::default() };
    let (dir, _store, server) = start_fixture(listen, AdminNet::for_listen(listen), limits).await;
    set_password(dir.path(), "test-password-123").await;
    let address = bound(&server).await;
    let (first_auth, _) = pairing_login(address).await;
    let (other_auth, _) = pairing_login(address).await;
    let slow = tokio::net::TcpListener::bind(listen).await.unwrap();
    let body = serde_json::json!({"address":slow.local_addr().unwrap().to_string()}).to_string();
    let task = tokio::spawn(async move {
        request(address, "POST", "/api/devices/pair", &first_auth, &body).await
    });
    let (_socket, _) = slow.accept().await.unwrap();
    let client = nova_pair::PairingClient::open(&dir.path().join("other"), nova_pair::App::Client,
        nova_pair::ClientInfo { name: "Other".into(), os: "linux".into(), user: "user".into() })
        .unwrap();
    let listener = client.start(Arc::new(PairNoop), listen).await.unwrap();
    let body = serde_json::json!({"address":listener.endpoint.to_string()}).to_string();
    let added = operator_request_for_pair(&dir.path().join("core"),
        serde_json::json!({"id":1,"op":"node.add","address":listener.endpoint.to_string()}))
        .await;
    assert_eq!(added["ok"], true, "{added}");
    assert!(request(address, "POST", "/api/devices/pair", &other_auth, &body).await.0
        .starts_with("HTTP/1.1 409"));
    let (head, result) = task.await.unwrap();
    assert!(head.starts_with("HTTP/1.1 422"), "{head} {result}");
    assert_eq!(result["error"], "unreachable");
    let (head, result) = request(address, "POST", "/api/devices/pair", &other_auth, &body).await;
    assert!(head.starts_with("HTTP/1.1 202"), "{head} {result}");
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn pairing_other_session_recovers_after_disconnected_probe() {
    let listen = "127.0.0.1:0".parse().unwrap();
    let limits = AdminLimits { pair_probe: Duration::from_millis(400), ..Default::default() };
    let (dir, _store, server) = start_fixture(listen, AdminNet::for_listen(listen), limits).await;
    set_password(dir.path(), "test-password-123").await;
    let address = bound(&server).await;
    let (first_auth, _) = pairing_login(address).await;
    let (other_auth, _) = pairing_login(address).await;
    let slow = tokio::net::TcpListener::bind(listen).await.unwrap();
    let body = serde_json::json!({"address":slow.local_addr().unwrap().to_string()}).to_string();
    let task = tokio::spawn(async move {
        request(address, "POST", "/api/devices/pair", &first_auth, &body).await
    });
    let (_socket, _) = slow.accept().await.unwrap();
    task.abort();
    let client = nova_pair::PairingClient::open(&dir.path().join("other"), nova_pair::App::Client,
        nova_pair::ClientInfo { name: "Other".into(), os: "linux".into(), user: "user".into() })
        .unwrap();
    let listener = client.start(Arc::new(PairNoop), listen).await.unwrap();
    let body = serde_json::json!({"address":listener.endpoint.to_string()}).to_string();
    let result = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let response = request(address, "POST", "/api/devices/pair", &other_auth, &body).await;
            if response.0.starts_with("HTTP/1.1 202") { break response; }
            assert!(response.0.starts_with("HTTP/1.1 409"), "{:?}", response);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }).await.expect("disconnected probe outlived its bound");
    assert!(result.0.starts_with("HTTP/1.1 202"));
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn pairing_replacement_removes_only_owned_pending() {
    let listen = "127.0.0.1:0".parse().unwrap();
    let (dir, store, server) = start_fixture(listen, AdminNet::for_listen(listen),
        AdminLimits::default()).await;
    set_password(dir.path(), "test-password-123").await;
    let address = bound(&server).await;
    let (auth, _) = pairing_login(address).await;
    let a = nova_pair::PairingClient::open(&dir.path().join("a"), nova_pair::App::Client,
        nova_pair::ClientInfo { name: "Alpha".into(), os: "linux".into(), user: "user".into() })
        .unwrap();
    let b = nova_pair::PairingClient::open(&dir.path().join("b"), nova_pair::App::Client,
        nova_pair::ClientInfo { name: "Bravo".into(), os: "linux".into(), user: "user".into() })
        .unwrap();
    let al = a.start(Arc::new(PairNoop), listen).await.unwrap();
    let bl = b.start(Arc::new(PairNoop), listen).await.unwrap();
    let first = serde_json::json!({"address":al.endpoint.to_string()}).to_string();
    let second = serde_json::json!({"address":bl.endpoint.to_string()}).to_string();
    assert!(request(address, "POST", "/api/devices/pair", &auth, &first).await.0
        .starts_with("HTTP/1.1 202"));
    assert!(request(address, "POST", "/api/devices/pair", &auth, &second).await.0
        .starts_with("HTTP/1.1 202"));
    assert!(store.get_pending("alpha").is_err());
    let core = dir.path().join("core");
    let added = operator_request_for_pair(&core,
        serde_json::json!({"id":1,"op":"node.add","address":al.endpoint.to_string()})).await;
    assert_eq!(added["ok"], true, "{added}");
    assert!(request(address, "POST", "/api/devices/pair", &auth, &first).await.0
        .starts_with("HTTP/1.1 202"));
    assert!(request(address, "POST", "/api/devices/pair", &auth, &second).await.0
        .starts_with("HTTP/1.1 202"));
    assert!(store.get_pending("alpha").is_ok());
    server.shutdown().await;
}

async fn operator_request_for_pair(dir: &std::path::Path, command: serde_json::Value)
    -> serde_json::Value {
    use tokio::io::AsyncBufReadExt;
    let mut socket = tokio::net::UnixStream::connect(dir.join("operator.sock")).await.unwrap();
    socket.write_all(format!("{command}\n").as_bytes()).await.unwrap();
    let line = tokio::io::BufReader::new(socket).lines().next_line().await.unwrap().unwrap();
    serde_json::from_str(&line).unwrap()
}

struct PairNoop;

impl nova_pair::Announcer for PairNoop {
    fn announce(&self, _: &nova_pair::Announcement) -> std::io::Result<()> { Ok(()) }
    fn withdraw(&self) {}
}

async fn pairing_login(address: std::net::SocketAddr) -> (String, String) {
    let headers = format!("Origin: https://{address}\r\nContent-Type: application/json\r\n");
    let (head, login) = request(address, "POST", "/api/login", &headers,
        r#"{"user":"admin","password":"test-password-123"}"#).await;
    assert!(head.starts_with("HTTP/1.1 200"), "{head} {login}");
    let cookie = head.lines().find_map(|line| line.strip_prefix("set-cookie: ")).unwrap()
        .split(';').next().unwrap();
    let csrf = login["csrf"].as_str().unwrap();
    (format!("{headers}Cookie: {cookie}\r\nX-Nova-CSRF: {csrf}\r\n"),
        format!("Origin: https://{address}\r\nCookie: {cookie}\r\nX-Nova-CSRF: {csrf}\r\n"))
}

#[tokio::test(flavor = "multi_thread")]
async fn pairing_web_pending_allows_operator_add() {
    use tokio::io::AsyncBufReadExt;
    let listen = "127.0.0.1:0".parse().unwrap();
    let (dir, store, server) = start_fixture(listen, AdminNet::for_listen(listen),
        AdminLimits::default()).await;
    set_password(dir.path(), "test-password-123").await;
    let address = bound(&server).await;
    let (auth, _) = pairing_login(address).await;
    let client = nova_pair::PairingClient::open(&dir.path().join("maple"),
        nova_pair::App::Client, nova_pair::ClientInfo {
            name: "Maple".into(), os: "linux".into(), user: "user".into(),
        }).unwrap();
    let listener = client.start(Arc::new(PairNoop), "127.0.0.1:0".parse().unwrap())
        .await.unwrap();
    let body = serde_json::json!({"address":listener.endpoint.to_string()}).to_string();
    let (head, pair) = request(address, "POST", "/api/devices/pair", &auth, &body).await;
    assert!(head.starts_with("HTTP/1.1 202"), "{head} {pair}");
    let before = store.list_pending(0).unwrap();
    let mut operator = tokio::net::UnixStream::connect(dir.path().join("core/operator.sock"))
        .await.unwrap();
    let op = serde_json::json!({"id":1,"op":"node.add",
        "address":listener.endpoint.to_string()});
    operator.write_all(format!("{op}\n").as_bytes()).await.unwrap();
    let line = tokio::io::BufReader::new(operator).lines().next_line().await.unwrap().unwrap();
    let result: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(result["ok"], true, "{result}");
    assert_eq!(result["pending_node"]["id"], "maple");
    assert_eq!(store.list_pending(0).unwrap(), before);
    let other = nova_pair::PairingClient::open(&dir.path().join("other"),
        nova_pair::App::Client, nova_pair::ClientInfo {
            name: "Other".into(), os: "linux".into(), user: "user".into(),
        }).unwrap();
    let other_listener = other.start(Arc::new(PairNoop), listen).await.unwrap();
    let core = dir.path().join("core");
    let added = operator_request_for_pair(&core, serde_json::json!({"id":2,"op":"node.add",
        "address":other_listener.endpoint.to_string()})).await;
    assert_eq!(added["ok"], true, "{added}");
    let approved = operator_request_for_pair(&core, serde_json::json!({"id":3,
        "op":"node.approve","node_id":"other","fingerprint":other.fingerprint()})).await;
    assert_eq!(approved["ok"], true, "{approved}");
    other_listener.wait().await;
    let cancel = serde_json::json!({"request":pair["request"]}).to_string();
    assert!(request(address, "POST", "/api/devices/pair/cancel", &auth, &cancel).await.0
        .starts_with("HTTP/1.1 204"));
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn pairing_cancel_preserves_pending_during_operator_approval() {
    let listen = "127.0.0.1:0".parse().unwrap();
    let (dir, store, server) = start_fixture(listen, AdminNet::for_listen(listen),
        AdminLimits::default()).await;
    set_password(dir.path(), "test-password-123").await;
    let address = bound(&server).await;
    let (auth, _) = pairing_login(address).await;
    let client = nova_pair::PairingClient::open(&dir.path().join("maple"), nova_pair::App::Client,
        nova_pair::ClientInfo { name: "Maple".into(), os: "linux".into(), user: "user".into() })
        .unwrap();
    let listener = client.start(Arc::new(PairNoop), listen).await.unwrap();
    let (proxy, started, release, relay) = paused_pair_device(listener.endpoint, false).await;
    let body = serde_json::json!({"address":proxy.to_string()}).to_string();
    let (head, pair) = request(address, "POST", "/api/devices/pair", &auth, &body).await;
    assert!(head.starts_with("HTTP/1.1 202"), "{head} {pair}");
    let pending = store.get_pending("maple").unwrap();
    let core = dir.path().join("core");
    let fingerprint = client.fingerprint();
    let approval = tokio::spawn(async move {
        operator_request_for_pair(&core, serde_json::json!({"id":1,"op":"node.approve",
            "node_id":"maple","fingerprint":fingerprint})).await
    });
    tokio::time::timeout(Duration::from_secs(3), started).await.unwrap().unwrap();
    let cancel = serde_json::json!({"request":pair["request"]}).to_string();
    let (head, result) = request(address, "POST", "/api/devices/pair/cancel", &auth, &cancel).await;
    assert!(head.starts_with("HTTP/1.1 204"), "{head} {result}");
    assert_eq!(store.get_pending("maple").unwrap(), pending);
    release.send(()).unwrap();
    let result = approval.await.unwrap();
    assert_eq!(result["ok"], true, "{result}");
    relay.await.unwrap();
    listener.wait().await;
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn pairing_cancel_preserves_a_reused_pending_entry() {
    use nova_core::storage::{App, PendingNode, PendingSource};
    let listen = "127.0.0.1:0".parse().unwrap();
    let (dir, store, server) = start_fixture(listen, AdminNet::for_listen(listen),
        AdminLimits::default()).await;
    set_password(dir.path(), "test-password-123").await;
    let address = bound(&server).await;
    let (auth, _) = pairing_login(address).await;
    let client = nova_pair::PairingClient::open(&dir.path().join("maple"),
        nova_pair::App::Client, nova_pair::ClientInfo {
            name: "Maple".into(), os: "linux".into(), user: "user".into(),
        }).unwrap();
    let listener = client.start(Arc::new(PairNoop), "127.0.0.1:0".parse().unwrap())
        .await.unwrap();
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
    let pending = PendingNode { id: "maple".into(), parent_id: None, name: "Maple".into(),
        address: "127.0.0.1".into(), pairing_endpoint: listener.endpoint.to_string(),
        inventory_json: None, os: "linux".into(), user: "user".into(),
        fingerprint: client.fingerprint(), app: App::Client, role: None,
        source: PendingSource::Mdns, first_seen: now, expires_at: now + 86400 };
    store.insert_pending(&pending, now).unwrap();
    let body = serde_json::json!({"address":listener.endpoint.to_string()}).to_string();
    let (head, pair) = request(address, "POST", "/api/devices/pair", &auth, &body).await;
    assert!(head.starts_with("HTTP/1.1 202"), "{head} {pair}");
    let cancel = serde_json::json!({"request":pair["request"]}).to_string();
    let (head, result) = request(address, "POST", "/api/devices/pair/cancel", &auth, &cancel).await;
    assert!(head.starts_with("HTTP/1.1 204"), "{head} {result}");
    assert_eq!(store.get_pending("maple").unwrap(), pending);
    let (head, _) = request(address, "POST", "/api/devices/pair/confirm", &auth, &cancel).await;
    assert!(head.starts_with("HTTP/1.1 404"), "{head}");
    assert!(store.get_node("maple").is_err());
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn pairing_logout_frees_slot_and_audits_cancellation() {
    let listen = "127.0.0.1:0".parse().unwrap();
    let (dir, store, server) = start_fixture(listen, AdminNet::for_listen(listen),
        AdminLimits::default()).await;
    set_password(dir.path(), "test-password-123").await;
    let address = bound(&server).await;
    let (auth, logout) = pairing_login(address).await;
    let client = nova_pair::PairingClient::open(&dir.path().join("maple"),
        nova_pair::App::Client, nova_pair::ClientInfo {
            name: "Maple".into(), os: "linux".into(), user: "user".into(),
        }).unwrap();
    let listener = client.start(Arc::new(PairNoop), "127.0.0.1:0".parse().unwrap())
        .await.unwrap();
    let body = serde_json::json!({"address":listener.endpoint.to_string()}).to_string();
    let (head, pair) = request(address, "POST", "/api/devices/pair", &auth, &body).await;
    assert!(head.starts_with("HTTP/1.1 202"), "{head} {pair}");
    assert!(request(address, "POST", "/api/logout", &logout, "").await.0
        .starts_with("HTTP/1.1 204"));
    assert!(store.get_pending("maple").is_err());
    assert!(store.list_audit().unwrap().iter().any(|row| row.actor == "web:admin"
        && row.action == "web.pair.cancel" && row.outcome == "logout"));
    let (other, _) = pairing_login(address).await;
    let late = serde_json::json!({"request":pair["request"]}).to_string();
    assert!(request(address, "POST", "/api/devices/pair/confirm", &other, &late).await.0
        .starts_with("HTTP/1.1 404"));
    assert!(store.get_node("maple").is_err());
    let (head, _) = request(address, "POST", "/api/devices/pair", &other, &body).await;
    assert!(head.starts_with("HTTP/1.1 202"), "{head}");
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn pairing_session_expiry_frees_slot_and_audits() {
    use std::sync::atomic::{AtomicU64, Ordering};
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
    let clock = Arc::new(AtomicU64::new(now));
    let injected = clock.clone();
    let limits = AdminLimits { clock: Arc::new(move || injected.load(Ordering::SeqCst)),
        ..Default::default() };
    let listen = "127.0.0.1:0".parse().unwrap();
    let (dir, store, server) = start_fixture(listen, AdminNet::for_listen(listen), limits).await;
    set_password(dir.path(), "test-password-123").await;
    let address = bound(&server).await;
    let (auth, _) = pairing_login(address).await;
    let client = nova_pair::PairingClient::open(&dir.path().join("maple"),
        nova_pair::App::Client, nova_pair::ClientInfo {
            name: "Maple".into(), os: "linux".into(), user: "user".into(),
        }).unwrap();
    let listener = client.start(Arc::new(PairNoop), "127.0.0.1:0".parse().unwrap())
        .await.unwrap();
    let body = serde_json::json!({"address":listener.endpoint.to_string()}).to_string();
    let (head, pair) = request(address, "POST", "/api/devices/pair", &auth, &body).await;
    assert!(head.starts_with("HTTP/1.1 202"), "{head} {pair}");
    clock.store(now + 1800, Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if store.get_pending("maple").is_err() && store.list_audit().unwrap().iter()
                .any(|row| row.actor == "web:admin" && row.action == "web.pair.cancel"
                    && row.outcome == "expired") {
                break;
            }
            tokio::task::yield_now().await;
        }
    }).await.expect("expired session retained pairing");
    assert!(store.list_audit().unwrap().iter().any(|row| row.actor == "web:admin"
        && row.action == "web.pair.cancel" && row.outcome == "expired"));
    let (other, _) = pairing_login(address).await;
    let late = serde_json::json!({"request":pair["request"]}).to_string();
    assert!(request(address, "POST", "/api/devices/pair/confirm", &other, &late).await.0
        .starts_with("HTTP/1.1 404"));
    assert!(store.get_node("maple").is_err());
    let (head, _) = request(address, "POST", "/api/devices/pair", &other, &body).await;
    assert!(head.starts_with("HTTP/1.1 202"), "{head}");
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn pairing_logout_cancels_an_inflight_device_exchange() {
    let listen = "127.0.0.1:0".parse().unwrap();
    let (dir, store, server) = start_fixture(listen, AdminNet::for_listen(listen),
        AdminLimits::default()).await;
    set_password(dir.path(), "test-password-123").await;
    let address = bound(&server).await;
    let (auth, logout) = pairing_login(address).await;
    let device = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let body = serde_json::json!({"address":device.local_addr().unwrap().to_string()}).to_string();
    let task = tokio::spawn(async move {
        request(address, "POST", "/api/devices/pair", &auth, &body).await
    });
    let (mut socket, _) = tokio::time::timeout(Duration::from_secs(3), device.accept())
        .await.unwrap().unwrap();
    assert!(request(address, "POST", "/api/logout", &logout, "").await.0
        .starts_with("HTTP/1.1 204"));
    let mut buffer = [0; 1024];
    let closed = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            match socket.read(&mut buffer).await {
                Ok(0) | Err(_) => break,
                Ok(_) => (),
            }
        }
    }).await;
    assert!(closed.is_ok(), "exchange was not cancelled: {closed:?}");
    assert!(store.list_pending(0).unwrap().is_empty());
    let (head, _) = task.await.unwrap();
    assert!(head.starts_with("HTTP/1.1 404"), "{head}");
    server.shutdown().await;
}

// Proxy a real pairing device and pause before forwarding the confirm connection.
async fn paused_pair_device(endpoint: std::net::SocketAddr, fail: bool) -> (
    std::net::SocketAddr, tokio::sync::oneshot::Receiver<()>, tokio::sync::oneshot::Sender<()>,
    tokio::task::JoinHandle<()>,
) {
    let proxy = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = proxy.local_addr().unwrap();
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(async move {
        let (mut first, _) = proxy.accept().await.unwrap();
        let mut device = tokio::net::TcpStream::connect(endpoint).await.unwrap();
        let _ = tokio::io::copy_bidirectional(&mut first, &mut device).await;
        let (mut second, _) = proxy.accept().await.unwrap();
        started_tx.send(()).unwrap();
        release_rx.await.unwrap();
        if !fail {
            let mut device = tokio::net::TcpStream::connect(endpoint).await.unwrap();
            let _ = tokio::io::copy_bidirectional(&mut second, &mut device).await;
        }
    });
    (address, started_rx, release_tx, task)
}

#[tokio::test]
async fn failed_pair_start_has_no_cancel_audit() {
    let listen = "127.0.0.1:0".parse().unwrap();
    let (dir, store, server) = start_fixture(listen, AdminNet::for_listen(listen),
        AdminLimits::default()).await;
    set_password(dir.path(), "test-password-123").await;
    let address = bound(&server).await;
    let (auth, _) = pairing_login(address).await;
    let (head, result) = request(address, "POST", "/api/devices/pair", &auth,
        r#"{"address":"not-an-address"}"#).await;
    assert!(head.starts_with("HTTP/1.1 422"), "{head} {result}");
    let rows = store.list_audit().unwrap();
    assert_eq!(rows.iter().filter(|row| row.actor == "web:admin"
        && row.action == "web.pair.start" && row.outcome == "refused").count(), 1);
    assert_eq!(rows.iter().filter(|row| row.actor == "web:admin"
        && row.action == "web.pair.cancel").count(), 0);
    server.shutdown().await;
}

async fn pairing_confirm_failure(kind: &str) {
    let listen = "127.0.0.1:0".parse().unwrap();
    let (dir, store, server) = start_fixture(listen, AdminNet::for_listen(listen),
        AdminLimits::default()).await;
    set_password(dir.path(), "test-password-123").await;
    let address = bound(&server).await;
    let (auth, _) = pairing_login(address).await;
    let client = nova_pair::PairingClient::open(&dir.path().join("failure"),
        nova_pair::App::Client, nova_pair::ClientInfo {
            name: "Failure".into(), os: "linux".into(), user: "user".into(),
        }).unwrap();
    let listener = client.start(Arc::new(PairNoop), listen).await.unwrap();
    let body = serde_json::json!({"address":listener.endpoint.to_string()}).to_string();
    let (head, pair) = request(address, "POST", "/api/devices/pair", &auth, &body).await;
    assert!(head.starts_with("HTTP/1.1 202"), "{head} {pair}");
    let pending = store.get_pending("failure").unwrap();
    if kind == "unreachable" {
        listener.stop().await;
    } else if kind == "changed" {
        let db = rusqlite::Connection::open(dir.path().join("core/core.db")).unwrap();
        db.execute("UPDATE pending_nodes SET fingerprint = ?1 WHERE id = 'failure'",
            ["a".repeat(96)]).unwrap();
    } else {
        let db = rusqlite::Connection::open(dir.path().join("core/core.db")).unwrap();
        db.execute_batch("CREATE TRIGGER fail_pair BEFORE INSERT ON nodes \
            BEGIN SELECT RAISE(FAIL, 'injected'); END;").unwrap();
    }
    let confirm = serde_json::json!({"request":pair["request"]}).to_string();
    let (head, result) = request(address, "POST", "/api/devices/pair/confirm", &auth, &confirm)
        .await;
    let (status, error) = match kind {
        "unreachable" => ("422", "unreachable"),
        "changed" => ("409", "changed"),
        _ => ("503", "unavailable"),
    };
    assert!(head.starts_with(&format!("HTTP/1.1 {status}")), "{head} {result}");
    assert_eq!(result["error"], error);
    if kind != "changed" { assert_eq!(store.get_pending("failure").unwrap(), pending); }
    assert!(store.get_node("failure").is_err());
    if kind == "storage" {
        assert!(store.list_audit().unwrap().iter().any(|entry| entry.action == "node.approve"
            && entry.outcome.starts_with("failed: record") && entry.params_json.contains("serial")));
    }
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn pairing_confirmation_reports_unreachable() {
    pairing_confirm_failure("unreachable").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn pairing_confirmation_reports_changed_fingerprint() {
    pairing_confirm_failure("changed").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn pairing_confirmation_reports_storage_failure() {
    pairing_confirm_failure("storage").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn pairing_confirmation_timeout_releases_commit_and_shutdown() {
    let listen = "127.0.0.1:0".parse().unwrap();
    let limits = AdminLimits { pair_confirm: Duration::from_millis(300), ..Default::default() };
    let (dir, store, server) = start_fixture(listen, AdminNet::for_listen(listen), limits).await;
    set_password(dir.path(), "test-password-123").await;
    let address = bound(&server).await;
    let (auth, _) = pairing_login(address).await;
    let client = nova_pair::PairingClient::open(&dir.path().join("device"),
        nova_pair::App::Client, nova_pair::ClientInfo {
            name: "Device".into(), os: "linux".into(), user: "user".into(),
        }).unwrap();
    let listener = client.start(Arc::new(PairNoop), listen).await.unwrap();
    let (proxy, started, release, relay) = paused_pair_device(listener.endpoint, true).await;
    let body = serde_json::json!({"address":proxy.to_string()}).to_string();
    let (head, pair) = request(address, "POST", "/api/devices/pair", &auth, &body).await;
    assert!(head.starts_with("HTTP/1.1 202"), "{head} {pair}");
    let confirm = serde_json::json!({"request":pair["request"]}).to_string();
    let task = tokio::spawn(async move {
        request(address, "POST", "/api/devices/pair/confirm", &auth, &confirm).await
    });
    tokio::time::timeout(Duration::from_secs(3), started).await.unwrap().unwrap();
    let (head, response) = tokio::time::timeout(Duration::from_secs(2), task)
        .await.expect("confirmation exceeded its limit").unwrap();
    assert!(head.starts_with("HTTP/1.1 503"), "{head} {response}");
    assert_eq!(response["error"], "unavailable");
    assert!(store.get_node("device").is_err());
    release.send(()).unwrap();
    relay.await.unwrap();
    tokio::time::timeout(Duration::from_secs(2), server.shutdown()).await
        .expect("shutdown waited for an expired confirmation");
}

async fn confirm_interruption(mode: &str) {
    let listen = "127.0.0.1:0".parse().unwrap();
    let (dir, store, server) = start_fixture(listen, AdminNet::for_listen(listen),
        AdminLimits::default()).await;
    set_password(dir.path(), "test-password-123").await;
    let address = bound(&server).await;
    let (auth, logout) = pairing_login(address).await;
    let client = nova_pair::PairingClient::open(&dir.path().join("device"),
        nova_pair::App::Control, nova_pair::ClientInfo {
            name: "Device".into(), os: "linux".into(), user: "user".into(),
        }).unwrap();
    let listener = client.start(Arc::new(PairNoop), "127.0.0.1:0".parse().unwrap())
        .await.unwrap();
    let (proxy, started, release, device_task) = paused_pair_device(listener.endpoint,
        mode == "fail").await;
    let body = serde_json::json!({"address":proxy.to_string()}).to_string();
    let (head, pair) = request(address, "POST", "/api/devices/pair", &auth, &body).await;
    assert!(head.starts_with("HTTP/1.1 202"), "{head} {pair}");
    let confirm = serde_json::json!({"request":pair["request"]}).to_string();
    let confirm_auth = auth.clone();
    let busy_confirm = confirm.clone();
    let task = tokio::spawn(async move {
        request(address, "POST", "/api/devices/pair/confirm", &confirm_auth, &confirm).await
    });
    tokio::time::timeout(Duration::from_secs(5), started).await.unwrap().unwrap();
    let mut server = Some(server);
    let mut shutdown = None;
    if mode == "operator" {
        let core = dir.path().join("core");
        let same = operator_request_for_pair(&core, serde_json::json!({"id":1,
            "op":"node.approve","node_id":"device","fingerprint":client.fingerprint()})).await;
        assert_eq!(same["error"]["code"], "conflict", "{same}");
        let other = nova_pair::PairingClient::open(&dir.path().join("other"),
            nova_pair::App::Client, nova_pair::ClientInfo {
                name: "Other".into(), os: "linux".into(), user: "user".into(),
            }).unwrap();
        let other_listener = other.start(Arc::new(PairNoop), listen).await.unwrap();
        let added = operator_request_for_pair(&core, serde_json::json!({"id":2,"op":"node.add",
            "address":other_listener.endpoint.to_string()})).await;
        assert_eq!(added["ok"], true, "{added}");
        let approved = operator_request_for_pair(&core, serde_json::json!({"id":3,
            "op":"node.approve","node_id":"other","fingerprint":other.fingerprint()})).await;
        assert_eq!(approved["ok"], true, "{approved}");
        other_listener.wait().await;
    } else if mode == "busy" {
        let before = refused_pair_confirms(&store);
        let pending = store.list_pending(0).unwrap();
        let (head, result) = request(address, "POST", "/api/devices/pair/confirm", &auth,
            &busy_confirm).await;
        assert!(head.starts_with("HTTP/1.1 409"), "{head} {result}");
        assert_eq!(result["error"], "busy");
        assert_eq!(refused_pair_confirms(&store), before + 1);
        assert_eq!(store.list_pending(0).unwrap(), pending);
        assert!(store.get_node("device").is_err());
    } else if mode == "cancel" {
        let before = store.list_audit().unwrap().iter()
            .filter(|row| row.action == "web.pair.cancel").count();
        let pending = store.list_pending(0).unwrap();
        let (head, result) = request(address, "POST", "/api/devices/pair/cancel", &auth,
            &busy_confirm).await;
        assert!(head.starts_with("HTTP/1.1 409"), "{head} {result}");
        assert_eq!(result["error"], "busy");
        let rows: Vec<_> = store.list_audit().unwrap().into_iter()
            .filter(|row| row.action == "web.pair.cancel").collect();
        assert_eq!(rows.len(), before + 1);
        assert_eq!(rows.last().unwrap().outcome, "refused");
        assert_eq!(store.list_pending(0).unwrap(), pending);
        assert!(store.get_node("device").is_err());
    } else if mode == "logout" {
        let (head, result) = request(address, "POST", "/api/logout", &logout, "").await;
        assert!(head.starts_with("HTTP/1.1 204"), "{head} {result}");
    } else if mode == "disconnect" {
        task.abort();
    } else if mode == "shutdown" {
        let server = server.take().unwrap();
        shutdown = Some(tokio::spawn(async move { server.shutdown().await }));
        tokio::task::yield_now().await;
        assert!(!shutdown.as_ref().unwrap().is_finished());
    }
    release.send(()).unwrap();
    if mode != "disconnect" && mode != "shutdown" {
        let (head, result) = task.await.unwrap();
        if mode == "fail" {
            assert!(head.starts_with("HTTP/1.1 503"), "{head} {result}");
            assert_eq!(result["error"], "unavailable");
        } else {
            assert!(head.starts_with("HTTP/1.1 200"), "{head} {result}");
        }
    }
    device_task.await.unwrap();
    if let Some(shutdown) = shutdown {
        tokio::time::timeout(Duration::from_secs(5), shutdown).await.unwrap().unwrap();
        assert!(store.get_node("device").is_ok());
        return;
    }
    if mode == "fail" {
        assert!(store.get_node("device").is_err());
    } else {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if store.list_audit().unwrap().iter().any(|row| row.actor == "web:admin"
                    && row.action == "web.pair.confirm" && row.outcome == "ok") {
                    break;
                }
                tokio::task::yield_now().await;
            }
        }).await.expect("successful pairing not audited");
        assert_eq!(store.get_node("device").unwrap().role, nova_core::storage::Role::Control);
        let (other, _) = pairing_login(address).await;
        let cookie = other.split("Cookie: ").nth(1).unwrap().split("\r\n").next().unwrap();
        let (_, devices) = request(address, "GET", "/api/devices",
            &format!("Cookie: {cookie}\r\n"), "").await;
        assert_eq!(devices["devices"][0]["approver"], false);
    }
    let (other, _) = pairing_login(address).await;
    let second = nova_pair::PairingClient::open(&dir.path().join("second"),
        nova_pair::App::Client, nova_pair::ClientInfo {
            name: "Second".into(), os: "linux".into(), user: "user".into(),
        }).unwrap();
    let second_listener = second.start(Arc::new(PairNoop), "127.0.0.1:0".parse().unwrap())
        .await.unwrap();
    let body = serde_json::json!({"address":second_listener.endpoint.to_string()}).to_string();
    let (head, result) = request(address, "POST", "/api/devices/pair", &other, &body).await;
    assert!(head.starts_with("HTTP/1.1 202"), "{head} {result}");
    server.unwrap().shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn pairing_web_commit_allows_other_operator_device_only() {
    confirm_interruption("operator").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn pairing_cancel_while_committing_is_refused() {
    confirm_interruption("cancel").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn pairing_busy_confirm_is_audited_and_original_succeeds() {
    confirm_interruption("busy").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn pairing_logout_during_confirm_still_binds_the_device() {
    confirm_interruption("logout").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn pairing_disconnect_during_confirm_still_binds_the_device() {
    confirm_interruption("disconnect").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn pairing_shutdown_waits_for_a_running_confirm() {
    confirm_interruption("shutdown").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn pairing_failed_confirm_frees_the_slot() {
    confirm_interruption("fail").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn pairing_operator_approval_blocks_web_start() {
    use std::sync::atomic::{AtomicU64, Ordering};
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
    let clock = Arc::new(AtomicU64::new(now));
    let injected = clock.clone();
    let limits = AdminLimits { clock: Arc::new(move || injected.load(Ordering::SeqCst)),
        ..Default::default() };
    let listen = "127.0.0.1:0".parse().unwrap();
    let (dir, store, server) = start_fixture(listen, AdminNet::for_listen(listen), limits).await;
    set_password(dir.path(), "test-password-123").await;
    let address = bound(&server).await;
    let (auth, _) = pairing_login(address).await;
    let client = nova_pair::PairingClient::open(&dir.path().join("maple"), nova_pair::App::Client,
        nova_pair::ClientInfo { name: "Maple".into(), os: "linux".into(), user: "user".into() })
        .unwrap();
    let listener = client.start(Arc::new(PairNoop), listen).await.unwrap();
    let (proxy, started, release, relay) = paused_pair_device(listener.endpoint, false).await;
    let core = dir.path().join("core");
    let added = operator_request_for_pair(&core,
        serde_json::json!({"id":1,"op":"node.add","address":proxy.to_string()})).await;
    assert_eq!(added["ok"], true, "{added}");
    let fingerprint = client.fingerprint();
    let task = tokio::spawn(async move {
        operator_request_for_pair(&core, serde_json::json!({"id":2,"op":"node.approve",
            "node_id":"maple","fingerprint":fingerprint})).await
    });
    tokio::time::timeout(Duration::from_secs(3), started).await.unwrap().unwrap();
    let body = serde_json::json!({"address":listener.endpoint.to_string()}).to_string();
    let (head, result) = request(address, "POST", "/api/devices/pair", &auth, &body).await;
    assert!(head.starts_with("HTTP/1.1 409"), "{head} {result}");
    clock.store(now + 60, Ordering::SeqCst);
    assert!(tokio::time::timeout(Duration::from_millis(300), async {
        while !task.is_finished() { tokio::task::yield_now().await; }
    }).await.is_err(), "expiry cancelled the CLI approval");
    assert!(store.get_node("maple").is_err());
    release.send(()).unwrap();
    assert_eq!(task.await.unwrap()["ok"], true);
    relay.await.unwrap();
    listener.wait().await;
    server.shutdown().await;
}

#[tokio::test]
async fn login_session_logout_flow() {
    let address = "127.0.0.1:0".parse().unwrap();
    let (dir, _store, server) = start_fixture(address, AdminNet::for_listen(address),
        AdminLimits::default()).await;
    set_password(dir.path(), "test-password-123").await;
    let address = bound(&server).await;
    let headers = format!("Origin: https://{address}\r\nContent-Type: application/json\r\n");
    let (head, body) = request(address, "POST", "/api/login", &headers,
        r#"{"user":"admin","password":"test-password-123"}"#).await;
    assert!(head.starts_with("HTTP/1.1 200"), "{head} {body}");
    assert_eq!(body["user"], "admin");
    let instance = body["instance"].as_str().expect("missing instance");
    assert_eq!(instance.len(), 16);
    assert!(instance.bytes().all(|byte| byte.is_ascii_hexdigit()));
    let csrf = body["csrf"].as_str().unwrap();
    let cookie = head.lines().find_map(|line| line.strip_prefix("set-cookie: ")).unwrap();
    assert!(cookie.ends_with("; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age=43200"));
    let cookie = cookie.split(';').next().unwrap();
    let (head, session) = request(address, "GET", "/api/session", &format!("Cookie: {cookie}\r\n"),
        "").await;
    assert!(head.starts_with("HTTP/1.1 200"), "{head} {session}");
    assert_eq!(session, serde_json::json!({"user":"admin","csrf":csrf,"instance":instance}));
    let headers = format!("Origin: https://{address}\r\nCookie: {cookie}\r\nX-Nova-CSRF: {csrf}\r\n");
    let (head, body) = request(address, "POST", "/api/logout", &headers, "").await;
    assert!(head.starts_with("HTTP/1.1 204"), "{head} {body}");
    assert!(head.contains("Max-Age=0"));
    let (head, body) = request(address, "GET", "/api/session", &format!("Cookie: {cookie}\r\n"),
        "").await;
    assert!(head.starts_with("HTTP/1.1 401"), "{head} {body}");
    assert_eq!(body, serde_json::json!({"error":"session"}));
    server.shutdown().await;
}

#[tokio::test]
async fn session_instance_changes_between_processes() {
    const CHILD: &str = "NOVA_TEST_WEB_INSTANCE_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let mut instances = Vec::new();
        for _ in 0..2 {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "session_instance_changes_between_processes", "--nocapture"])
                .env(CHILD, "1").output().unwrap();
            assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
            let stdout = String::from_utf8(output.stdout).unwrap();
            let instance = stdout.split_once("INSTANCE=").and_then(|(_, rest)| rest.lines().next())
                .expect("instance not reported");
            instances.push(instance.to_owned());
        }
        assert_ne!(instances[0], instances[1]);
        return;
    }
    let address = "127.0.0.1:0".parse().unwrap();
    let (dir, _store, server) = start_fixture(address, AdminNet::for_listen(address),
        AdminLimits::default()).await;
    set_password(dir.path(), "test-password-123").await;
    let address = bound(&server).await;
    let (_, anonymous) = request(address, "GET", "/api/session", "", "").await;
    assert_eq!(anonymous, serde_json::json!({"error":"session"}));
    let headers = format!("Origin: https://{address}\r\nContent-Type: application/json\r\n");
    let (_, failed) = request(address, "POST", "/api/login", &headers,
        r#"{"user":"admin","password":"wrong"}"#).await;
    assert_eq!(failed, serde_json::json!({"error":"rejected"}));
    let (_, body) = request(address, "POST", "/api/login", &headers,
        r#"{"user":"admin","password":"test-password-123"}"#).await;
    let instance = body["instance"].as_str().unwrap();
    assert_eq!(instance.len(), 16);
    assert!(instance.bytes().all(|byte| byte.is_ascii_hexdigit()));
    server.shutdown().await;
    let other_listen = "127.0.0.1:0".parse().unwrap();
    let (other_dir, _other_store, other_server) = start_fixture(other_listen,
        AdminNet::for_listen(other_listen), AdminLimits::default()).await;
    set_password(other_dir.path(), "test-password-123").await;
    let other_address = bound(&other_server).await;
    let other_headers = format!("Origin: https://{other_address}\r\n\
        Content-Type: application/json\r\n");
    let (_, other) = request(other_address, "POST", "/api/login", &other_headers,
        r#"{"user":"admin","password":"test-password-123"}"#).await;
    assert_eq!(other["instance"], instance);
    println!("INSTANCE={instance}");
    other_server.shutdown().await;
}

#[tokio::test]
async fn login_rejects_wrong_password_and_unknown_user_identically() {
    let address = "127.0.0.1:0".parse().unwrap();
    let (dir, _store, server) = start_fixture(address, AdminNet::for_listen(address),
        AdminLimits::default()).await;
    set_password(dir.path(), "test-password-123").await;
    let address = bound(&server).await;
    let headers = format!("Origin: https://{address}\r\nContent-Type: application/json\r\n");
    let (first_head, first) = request(address, "POST", "/api/login", &headers,
        r#"{"user":"admin","password":"wrong"}"#).await;
    let (second_head, second) = request(address, "POST", "/api/login", &headers,
        r#"{"user":"unknown","password":"wrong"}"#).await;
    assert!(first_head.starts_with("HTTP/1.1 401"), "{first_head}");
    assert!(second_head.starts_with("HTTP/1.1 401"), "{second_head}");
    assert_eq!(first, serde_json::json!({"error":"rejected"}));
    assert_eq!(first, second);
    server.shutdown().await;
}

#[tokio::test]
async fn sixth_failure_waits() {
    let address = "127.0.0.1:0".parse().unwrap();
    let limits = AdminLimits { clock: Arc::new(|| 1000), ..Default::default() };
    let (dir, _store, server) = start_fixture(address, AdminNet::for_listen(address), limits).await;
    set_password(dir.path(), "test-password-123").await;
    let address = bound(&server).await;
    let headers = format!("Origin: https://{address}\r\nContent-Type: application/json\r\n");
    for _ in 0..5 {
        let (head, body) = request(address, "POST", "/api/login", &headers,
            r#"{"user":"admin","password":"wrong"}"#).await;
        assert!(head.starts_with("HTTP/1.1 401"), "{head} {body}");
    }
    let (head, body) = request(address, "POST", "/api/login", &headers,
        r#"{"user":"admin","password":"wrong"}"#).await;
    assert!(head.starts_with("HTTP/1.1 429"), "{head} {body}");
    assert_eq!(body["error"], "wait");
    assert!(body["seconds"].as_u64().unwrap() > 0);
    server.shutdown().await;
}

#[tokio::test]
async fn login_requires_matching_origin() {
    let address = "127.0.0.1:0".parse().unwrap();
    let (dir, _store, server) = start_fixture(address, AdminNet::for_listen(address),
        AdminLimits::default()).await;
    set_password(dir.path(), "test-password-123").await;
    let address = bound(&server).await;
    for headers in ["Content-Type: application/json\r\n",
        "Origin: https://foreign.invalid\r\nContent-Type: application/json\r\n"] {
        let (head, body) = request(address, "POST", "/api/login", headers,
            r#"{"user":"admin","password":"test-password-123"}"#).await;
        assert!(head.starts_with("HTTP/1.1 403"), "{head} {body}");
        assert_eq!(body, serde_json::json!({"error":"forbidden"}));
    }
    server.shutdown().await;
}

#[tokio::test]
async fn oversized_bodies_are_rejected() {
    let address = "127.0.0.1:0".parse().unwrap();
    let (dir, _store, server) = start_fixture(address, AdminNet::for_listen(address),
        AdminLimits::default()).await;
    set_password(dir.path(), "test-password-123").await;
    let address = bound(&server).await;
    let headers = format!("Origin: https://{address}\r\nContent-Type: application/json\r\n");
    let body = format!("\"{}\"", "x".repeat(16 * 1024));
    for path in ["/api/login", "/api/logout", "/other"] {
        let (head, value) = request(address, "POST", path, &headers, &body).await;
        assert!(head.starts_with("HTTP/1.1 413"), "{path}: {head} {value}");
    }
    server.shutdown().await;
}

#[tokio::test]
async fn login_requires_json_content_type() {
    let address = "127.0.0.1:0".parse().unwrap();
    let (dir, _store, server) = start_fixture(address, AdminNet::for_listen(address),
        AdminLimits::default()).await;
    set_password(dir.path(), "test-password-123").await;
    let address = bound(&server).await;
    for content_type in ["", "Content-Type: text/plain\r\n"] {
        let headers = format!("Origin: https://{address}\r\n{content_type}");
        let (head, _) = request(address, "POST", "/api/login", &headers, "{}").await;
        assert!(head.starts_with("HTTP/1.1 415"), "{head}");
    }
    server.shutdown().await;
}

#[tokio::test]
async fn logout_requires_csrf_and_preserves_session() {
    let address = "127.0.0.1:0".parse().unwrap();
    let (dir, _store, server) = start_fixture(address, AdminNet::for_listen(address),
        AdminLimits::default()).await;
    set_password(dir.path(), "test-password-123").await;
    let address = bound(&server).await;
    let headers = format!("Origin: https://{address}\r\nContent-Type: application/json\r\n");
    let (head, _) = request(address, "POST", "/api/login", &headers,
        r#"{"user":"admin","password":"test-password-123"}"#).await;
    let cookie = head.lines().find_map(|line| line.strip_prefix("set-cookie: ")).unwrap()
        .split(';').next().unwrap();
    for csrf in ["", "X-Nova-CSRF: wrong\r\n"] {
        let headers = format!("Origin: https://{address}\r\nCookie: {cookie}\r\n{csrf}");
        let (head, body) = request(address, "POST", "/api/logout", &headers, "").await;
        assert!(head.starts_with("HTTP/1.1 403"), "{head}");
        assert_eq!(body, serde_json::json!({"error":"forbidden"}));
    }
    let (head, _) = request(address, "GET", "/api/session", &format!("Cookie: {cookie}\r\n"),
        "").await;
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    server.shutdown().await;
}

#[tokio::test]
async fn password_change_ends_session() {
    let address = "127.0.0.1:0".parse().unwrap();
    let (dir, _store, server) = start_fixture(address, AdminNet::for_listen(address),
        AdminLimits::default()).await;
    set_password(dir.path(), "test-password-123").await;
    let address = bound(&server).await;
    let headers = format!("Origin: https://{address}\r\nContent-Type: application/json\r\n");
    let (head, _) = request(address, "POST", "/api/login", &headers,
        r#"{"user":"admin","password":"test-password-123"}"#).await;
    let cookie = head.lines().find_map(|line| line.strip_prefix("set-cookie: ")).unwrap()
        .split(';').next().unwrap();
    set_password(dir.path(), "replacement-password").await;
    let (head, body) = request(address, "GET", "/api/session", &format!("Cookie: {cookie}\r\n"),
        "").await;
    assert!(head.starts_with("HTTP/1.1 401"), "{head}");
    assert_eq!(body, serde_json::json!({"error":"session"}));
    server.shutdown().await;
}

#[tokio::test]
async fn session_idle_and_absolute_expiry() {
    use std::sync::atomic::{AtomicU64, Ordering};
    let address = "127.0.0.1:0".parse().unwrap();
    let clock = Arc::new(AtomicU64::new(1000));
    let test_clock = clock.clone();
    let limits = AdminLimits { clock: Arc::new(move || test_clock.load(Ordering::SeqCst)),
        ..Default::default() };
    let (dir, _store, server) = start_fixture(address, AdminNet::for_listen(address), limits).await;
    set_password(dir.path(), "test-password-123").await;
    let address = bound(&server).await;
    let headers = format!("Origin: https://{address}\r\nContent-Type: application/json\r\n");
    let body = r#"{"user":"admin","password":"test-password-123"}"#;
    let (head, _) = request(address, "POST", "/api/login", &headers, body).await;
    let cookie = head.lines().find_map(|line| line.strip_prefix("set-cookie: ")).unwrap()
        .split(';').next().unwrap().to_owned();
    let cookie_header = format!("Cookie: {cookie}\r\n");
    clock.store(2799, Ordering::SeqCst);
    assert!(request(address, "GET", "/api/session", &cookie_header, "").await.0
        .starts_with("HTTP/1.1 200"));
    clock.store(4599, Ordering::SeqCst);
    assert!(request(address, "GET", "/api/session", &cookie_header, "").await.0
        .starts_with("HTTP/1.1 401"));
    clock.store(5000, Ordering::SeqCst);
    let (head, _) = request(address, "POST", "/api/login", &headers, body).await;
    let cookie = head.lines().find_map(|line| line.strip_prefix("set-cookie: ")).unwrap()
        .split(';').next().unwrap().to_owned();
    let cookie_header = format!("Cookie: {cookie}\r\n");
    for n in 1..=24 {
        clock.store(5000 + n * 1799, Ordering::SeqCst);
        assert!(request(address, "GET", "/api/session", &cookie_header, "").await.0
            .starts_with("HTTP/1.1 200"));
    }
    clock.store(5000 + 43_200, Ordering::SeqCst);
    assert!(request(address, "GET", "/api/session", &cookie_header, "").await.0
        .starts_with("HTTP/1.1 401"));
    server.shutdown().await;
}

#[tokio::test]
async fn static_assets_types_cache_and_methods() {
    let address = "127.0.0.1:0".parse().unwrap();
    let (_dir, store, server) = start_fixture(address, AdminNet::for_listen(address),
        AdminLimits::default()).await;
    enable(&store);
    let address = bound(&server).await;
    for (path, kind) in [
        ("/", "text/html; charset=utf-8"),
        ("/app.css", "text/css; charset=utf-8"),
        ("/app.js", "text/javascript; charset=utf-8"),
        ("/api.js", "text/javascript; charset=utf-8"),
        ("/login.js", "text/javascript; charset=utf-8"),
        ("/home.js", "text/javascript; charset=utf-8"),
        ("/brain.js", "text/javascript; charset=utf-8"),
        ("/router.js", "text/javascript; charset=utf-8"),
        ("/polling.js", "text/javascript; charset=utf-8"),
        ("/menu.js", "text/javascript; charset=utf-8"),
        ("/balloon.js", "text/javascript; charset=utf-8"),
        ("/avatar-pablo.webp", "image/webp"),
        ("/avatar-gentle.webp", "image/webp"),
    ] {
        let (head, _) = request(address, "GET", path, "", "").await;
        assert!(head.starts_with("HTTP/1.1 200"), "{path}: {head}");
        assert!(head.contains(&format!("content-type: {kind}")), "{head}");
        assert!(head.contains("cache-control: no-cache"), "{head}");
        let etag = head.lines().find_map(|line| line.strip_prefix("etag: ")).unwrap();
        let (conditional, _) = request(address, "GET", path,
            &format!("If-None-Match: {etag}\r\n"), "").await;
        assert!(conditional.starts_with("HTTP/1.1 304"), "{conditional}");
        let (head, _) = request(address, "HEAD", path, "", "").await;
        assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    }
    let (head, _) = request(address, "POST", "/app.js", "", "").await;
    assert!(head.starts_with("HTTP/1.1 405"), "{head}");
    let (head, _) = request(address, "GET", "/tools/preview.cjs", "", "").await;
    assert!(head.starts_with("HTTP/1.1 404"), "{head}");
    server.shutdown().await;
}

#[tokio::test]
async fn malformed_http_never_returns_unprotected_error() {
    let address = "127.0.0.1:0".parse().unwrap();
    let (_dir, store, server) = start_fixture(address, AdminNet::for_listen(address),
        AdminLimits::default()).await;
    enable(&store);
    let address = bound(&server).await;
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider())).with_safe_default_protocol_versions().unwrap()
        .dangerous().with_custom_certificate_verifier(Arc::new(AnyCertificate))
        .with_no_client_auth();
    for input in ["INVALID\r\n\r\n".to_owned(),
        format!("GET / HTTP/1.1\r\nHost: {address}\r\nX-Long: {}\r\n\r\n", "x".repeat(17000))] {
        let socket = tokio::net::TcpStream::connect(address).await.unwrap();
        let mut tls = tokio_rustls::TlsConnector::from(Arc::new(config.clone()))
            .connect(ServerName::try_from("127.0.0.1").unwrap(), socket).await.unwrap();
        let _ = tls.write_all(input.as_bytes()).await;
        let mut bytes = Vec::new();
        let _ = tokio::time::timeout(Duration::from_secs(3), tls.read_to_end(&mut bytes))
            .await.expect("protocol error not closed");
        if !bytes.is_empty() {
            let response = String::from_utf8_lossy(&bytes).to_ascii_lowercase();
            for name in ["content-security-policy:", "x-content-type-options:", "referrer-policy:",
                "cache-control:", "cross-origin-opener-policy:", "permissions-policy:"] {
                assert!(response.contains(name), "missing {name}: {response}");
            }
        }
    }
    let socket = tokio::net::TcpStream::connect(address).await.unwrap();
    let mut tls = tokio_rustls::TlsConnector::from(Arc::new(config))
        .connect(ServerName::try_from("127.0.0.1").unwrap(), socket).await.unwrap();
    let pipelined = format!("GET /nothing HTTP/1.1\r\nHost: {address}\r\n\r\nINVALID\r\n\r\n");
    tls.write_all(pipelined.as_bytes()).await.unwrap();
    let mut bytes = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(3), tls.read_to_end(&mut bytes)).await.unwrap();
    let response = String::from_utf8_lossy(&bytes);
    assert!(!response.contains("400 Bad Request"), "{response}");
    server.shutdown().await;
}

#[tokio::test]
async fn logins_are_audited_and_repeated_failures_raise_one_attention() {
    use std::sync::atomic::{AtomicU64, Ordering};
    let address = "127.0.0.1:0".parse().unwrap();
    let clock = Arc::new(AtomicU64::new(1000));
    let injected = clock.clone();
    let limits = AdminLimits { clock: Arc::new(move || injected.load(Ordering::SeqCst)),
        ..Default::default() };
    let (dir, store, server) = start_fixture(address, AdminNet::for_listen(address), limits).await;
    set_password(dir.path(), "test-password-123").await;
    let address = bound(&server).await;
    let headers = format!("Origin: https://{address}\r\nContent-Type: application/json\r\n");
    let (head, body) = request(address, "POST", "/api/login", &headers,
        r#"{"user":"admin","password":"test-password-123"}"#).await;
    let csrf = body["csrf"].as_str().unwrap();
    let cookie = head.lines().find_map(|line| line.strip_prefix("set-cookie: ")).unwrap()
        .split(';').next().unwrap();
    let logout = format!("Origin: https://{address}\r\nCookie: {cookie}\r\nX-Nova-CSRF: {csrf}\r\n");
    assert!(request(address, "POST", "/api/logout", &logout, "").await.0
        .starts_with("HTTP/1.1 204"));
    for seconds in [1000, 1000, 1000, 1000, 1000, 1001, 1003, 1007, 1015, 1031] {
        clock.store(seconds, Ordering::SeqCst);
        let (head, _) = request(address, "POST", "/api/login", &headers,
            r#"{"user":"typed-secret-user","password":"typed-secret-password"}"#).await;
        assert!(head.starts_with("HTTP/1.1 401"), "{head}");
    }
    let (head, _) = request(address, "POST", "/api/login", &headers,
        r#"{"user":"typed-secret-user","password":"typed-secret-password"}"#).await;
    assert!(head.starts_with("HTTP/1.1 429"), "{head}");
    let audits = store.list_audit().unwrap();
    let login: Vec<_> = audits.iter().filter(|row| row.action == "web.login").collect();
    assert_eq!(login.len(), 12);
    assert_eq!(login.iter().filter(|row| row.outcome == "rejected").count(), 10);
    assert!(login.iter().any(|row| row.outcome == "ok" && row.actor == "web:admin"));
    assert!(login.iter().any(|row| row.outcome == "wait" && row.actor == "web"));
    for row in login {
        assert_eq!(serde_json::from_str::<serde_json::Value>(&row.params_json).unwrap(),
            serde_json::json!({"address":"127.0.0.1"}));
    }
    assert!(audits.iter().any(|row| row.action == "web.logout" && row.actor == "web:admin"));
    assert!(!format!("{audits:?}").contains("typed-secret-user"));
    assert!(!format!("{audits:?}").contains("typed-secret-password"));
    assert_eq!(store.list_attention(true).unwrap().iter()
        .filter(|item| item.title == "Han intentado entrar varias veces en la web de Nova")
        .count(), 1);
    for seconds in [3000, 3000, 3000, 3000, 3000, 3001, 3003, 3007, 3015, 3031] {
        clock.store(seconds, Ordering::SeqCst);
        let (head, _) = request(address, "POST", "/api/login", &headers,
            r#"{"user":"typed-secret-user","password":"typed-secret-password"}"#).await;
        assert!(head.starts_with("HTTP/1.1 401"), "{head}");
    }
    let items = store.list_attention(false).unwrap();
    let matching: Vec<_> = items.iter()
        .filter(|item| item.title == "Han intentado entrar varias veces en la web de Nova")
        .collect();
    assert_eq!(matching.len(), 1);
    use tokio::io::AsyncBufReadExt;
    let mut operator = tokio::net::UnixStream::connect(dir.path().join("core/operator.sock"))
        .await.unwrap();
    let dismiss = serde_json::json!({"id":9,"op":"attention","action":"dismiss",
        "attention_id":matching[0].id});
    operator.write_all(format!("{dismiss}\n").as_bytes()).await.unwrap();
    let mut lines = tokio::io::BufReader::new(operator).lines();
    let response: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap()
        .unwrap()).unwrap();
    assert_eq!(response["ok"], true);
    assert!(!store.list_attention(true).unwrap().iter()
        .any(|item| item.title == "Han intentado entrar varias veces en la web de Nova"));
    server.shutdown().await;
}

#[tokio::test]
async fn wait_refusals_are_audited_once_with_a_window_summary() {
    use std::sync::atomic::{AtomicU64, Ordering};
    let address = "127.0.0.1:0".parse().unwrap();
    let clock = Arc::new(AtomicU64::new(1000));
    let injected = clock.clone();
    let limits = AdminLimits { clock: Arc::new(move || injected.load(Ordering::SeqCst)),
        ..Default::default() };
    let (dir, store, server) = start_fixture(address, AdminNet::for_listen(address), limits).await;
    set_password(dir.path(), "test-password-123").await;
    let address = bound(&server).await;
    let headers = format!("Origin: https://{address}\r\nContent-Type: application/json\r\n");
    let body = r#"{"user":"admin","password":"wrong"}"#;
    for _ in 0..5 {
        assert!(request(address, "POST", "/api/login", &headers, body).await.0
            .starts_with("HTTP/1.1 401"));
    }
    for _ in 0..10 {
        assert!(request(address, "POST", "/api/login", &headers, body).await.0
            .starts_with("HTTP/1.1 429"));
    }
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider())).with_safe_default_protocol_versions().unwrap()
        .dangerous().with_custom_certificate_verifier(Arc::new(AnyCertificate))
        .with_no_client_auth();
    for attempt in 0..8 {
        let socket = tokio::net::TcpSocket::new_v4().unwrap();
        socket.bind("127.0.0.2:0".parse().unwrap()).unwrap();
        let stream = socket.connect(address).await.unwrap();
        let mut tls = tokio_rustls::TlsConnector::from(Arc::new(config.clone()))
            .connect(ServerName::try_from("127.0.0.1").unwrap(), stream).await.unwrap();
        let request = format!("POST /api/login HTTP/1.1\r\nHost: {address}\r\n\
            {headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        tls.write_all(request.as_bytes()).await.unwrap();
        let mut response = Vec::new();
        tls.read_to_end(&mut response).await.unwrap();
        let expected = if attempt < 5 { "HTTP/1.1 401" } else { "HTTP/1.1 429" };
        assert!(response.starts_with(expected.as_bytes()));
    }
    let audits = store.list_audit().unwrap();
    assert_eq!(audits.iter().filter(|row| row.action == "web.login"
        && row.outcome == "wait").count(), 2);
    let db = rusqlite::Connection::open(dir.path().join("core/core.db")).unwrap();
    db.execute_batch("CREATE TRIGGER fail_summary BEFORE INSERT ON audit_log \
        WHEN NEW.outcome = 'wait.summary' BEGIN SELECT RAISE(FAIL, 'test'); END;").unwrap();
    clock.store(1001, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert!(!store.list_audit().unwrap().iter().any(|row| row.outcome == "wait.summary"));
    db.execute_batch("DROP TRIGGER fail_summary").unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let audits = store.list_audit().unwrap();
            let summaries: Vec<_> = audits.iter().filter(|row| row.action == "web.login"
                && row.outcome == "wait.summary").collect();
            if summaries.len() == 2 {
                let params: Vec<serde_json::Value> = summaries.iter().map(|summary|
                    serde_json::from_str(&summary.params_json).unwrap()).collect();
                assert!(params.contains(&serde_json::json!({"address":"127.0.0.1", "count":10})));
                assert!(params.contains(&serde_json::json!({"address":"127.0.0.2", "count":3})));
                break;
            }
            tokio::task::yield_now().await;
        }
    }).await.expect("missing wait summary");
    server.shutdown().await;
}

#[tokio::test]
async fn login_reports_not_configured_after_credentials_removed() {
    let address = "127.0.0.1:0".parse().unwrap();
    let (dir, _store, server) = start_fixture(address, AdminNet::for_listen(address),
        AdminLimits::default()).await;
    set_password(dir.path(), "test-password-123").await;
    let address = bound(&server).await;
    let connection = rusqlite::Connection::open(dir.path().join("core/core.db")).unwrap();
    assert_eq!(connection.execute("DELETE FROM settings WHERE key = ?1", ["web.credentials"])
        .unwrap(), 1);
    let headers = format!("Origin: https://{address}\r\nContent-Type: application/json\r\n");
    let (head, body) = request(address, "POST", "/api/login", &headers,
        r#"{"user":"admin","password":"test-password-123"}"#).await;
    assert!(head.starts_with("HTTP/1.1 503"), "{head} {body}");
    assert_eq!(body, serde_json::json!({"error":"not_configured"}));
    server.shutdown().await;
}

#[tokio::test]
async fn parallel_logins_run_at_most_two_hashes() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let active = Arc::new(AtomicUsize::new(0));
    let maximum = Arc::new(AtomicUsize::new(0));
    let seen_active = active.clone();
    let seen_maximum = maximum.clone();
    let observer = Arc::new(move |entering: bool| {
        if entering {
            let count = seen_active.fetch_add(1, Ordering::SeqCst) + 1;
            seen_maximum.fetch_max(count, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(100));
        } else {
            seen_active.fetch_sub(1, Ordering::SeqCst);
        }
    });
    let address = "127.0.0.1:0".parse().unwrap();
    let limits = AdminLimits { hash_observer_for_test: Some(observer), ..Default::default() };
    let (dir, _store, server) = start_fixture(address, AdminNet::for_listen(address), limits).await;
    set_password(dir.path(), "test-password-123").await;
    let address = bound(&server).await;
    let mut tasks = tokio::task::JoinSet::new();
    for _ in 0..6 {
        tasks.spawn(async move {
            let headers = format!("Origin: https://{address}\r\nContent-Type: application/json\r\n");
            request(address, "POST", "/api/login", &headers,
                r#"{"user":"admin","password":"test-password-123"}"#).await
        });
    }
    while let Some(result) = tasks.join_next().await {
        let (head, body) = result.unwrap();
        assert!(head.starts_with("HTTP/1.1 200"), "{head} {body}");
    }
    assert_eq!(maximum.load(Ordering::SeqCst), 2);
    assert_eq!(active.load(Ordering::SeqCst), 0);
    server.shutdown().await;
}

#[tokio::test]
async fn operator_status_reports_web_address_and_fingerprint() {
    use tokio::io::AsyncBufReadExt;
    use sha2::{Digest, Sha256};
    let address = "127.0.0.1:0".parse().unwrap();
    let (dir, _store, server) = start_fixture(address, AdminNet::for_listen(address),
        AdminLimits::default()).await;
    set_password(dir.path(), "test-password-123").await;
    let address = bound(&server).await;
    let mut stream = tokio::net::UnixStream::connect(dir.path().join("core/operator.sock"))
        .await.unwrap();
    stream.write_all(b"{\"id\":1,\"op\":\"web.status\"}\n").await.unwrap();
    let mut lines = tokio::io::BufReader::new(stream).lines();
    let value: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap())
        .unwrap();
    assert_eq!(value["listening"], true);
    assert_eq!(value["address"], address.to_string());
    let pem = pem::parse(std::fs::read(dir.path().join("core/web/web.crt")).unwrap()).unwrap();
    let fingerprint: String = Sha256::digest(pem.contents()).iter()
        .map(|byte| format!("{byte:02x}")).collect();
    assert_eq!(value["fingerprint"], fingerprint);
    server.shutdown().await;
}

#[tokio::test]
async fn waits_for_credentials_then_listens() {
    let reserved = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = reserved.local_addr().unwrap();
    drop(reserved);
    let (_tmp, store, server) = start_fixture(address, AdminNet::for_listen(address),
        AdminLimits::default()).await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(server.admin_addr().is_none());
    assert!(tokio::net::TcpStream::connect(address).await.is_err());
    enable(&store);
    assert_eq!(bound(&server).await, address);
    assert!(tokio::net::TcpStream::connect(address).await.is_ok());
    server.shutdown().await;
}

#[tokio::test]
async fn busy_port_is_retried_without_stopping_core() {
    let busy = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = busy.local_addr().unwrap();
    let (_tmp, store, server) = start_fixture(address, AdminNet::for_listen(address),
        AdminLimits::default()).await;
    enable(&store);
    tokio::time::sleep(Duration::from_millis(180)).await;
    assert!(server.admin_addr().is_none());
    assert!(tokio::net::TcpStream::connect(server.local_addr).await.is_ok());
    use tokio::io::AsyncBufReadExt;
    let mut operator = tokio::net::UnixStream::connect(_tmp.path().join("core/operator.sock"))
        .await.unwrap();
    operator.write_all(b"{\"id\":1,\"op\":\"web.status\"}\n").await.unwrap();
    let mut lines = tokio::io::BufReader::new(operator).lines();
    let status: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap())
        .unwrap();
    assert_eq!(status["reason"], "el puerto está ocupado");
    drop(busy);
    assert_eq!(bound(&server).await, address);
    assert!(tokio::net::TcpStream::connect(address).await.is_ok());
    server.shutdown().await;
}

#[tokio::test]
async fn tls_preparation_failure_is_retried() {
    let reserved = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = reserved.local_addr().unwrap();
    drop(reserved);
    let (_tmp, store, server) = start_fixture(address, AdminNet::for_listen(address),
        AdminLimits::default()).await;
    let web = _tmp.path().join("core/web");
    std::fs::write(&web, b"not a directory").unwrap();
    enable(&store);
    use tokio::io::AsyncBufReadExt;
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let mut socket = tokio::net::UnixStream::connect(_tmp.path().join("core/operator.sock"))
                .await.unwrap();
            socket.write_all(b"{\"id\":1,\"op\":\"web.status\"}\n").await.unwrap();
            let line = tokio::io::BufReader::new(socket).lines().next_line().await.unwrap().unwrap();
            let status: serde_json::Value = serde_json::from_str(&line).unwrap();
            if status["reason"] == "error TLS" { break; }
            tokio::task::yield_now().await;
        }
    }).await.expect("TLS error not reported");
    assert!(server.admin_addr().is_none());
    assert!(tokio::net::TcpStream::connect(server.local_addr).await.is_ok());
    let free = tokio::net::TcpListener::bind(address).await.expect("port held during TLS failure");
    drop(free);
    let db = rusqlite::Connection::open(_tmp.path().join("core/core.db")).unwrap();
    db.execute("DELETE FROM settings WHERE key='web.credentials'", []).unwrap();
    std::fs::rename(&web, _tmp.path().join("core/web-blocker")).unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(server.admin_addr().is_none());
    let free = tokio::net::TcpListener::bind(address).await.unwrap();
    drop(free);
    enable(&store);
    assert_eq!(bound(&server).await, address);
    server.shutdown().await;
}

#[tokio::test]
async fn silent_client_is_closed() {
    let address = "127.0.0.1:0".parse().unwrap();
    let limits = AdminLimits { handshake: Duration::from_millis(120),
        idle: Duration::from_millis(300), ..Default::default() };
    let (_tmp, store, server) = start_fixture(address, AdminNet::for_listen(address), limits).await;
    enable(&store);
    let address = bound(&server).await;
    let mut socket = tokio::net::TcpStream::connect(address).await.unwrap();
    let mut byte = [0];
    let result = tokio::time::timeout(Duration::from_secs(2), socket.read(&mut byte))
        .await.unwrap();
    assert!(matches!(result, Ok(0) | Err(_)));
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider())).with_safe_default_protocol_versions().unwrap()
        .dangerous().with_custom_certificate_verifier(Arc::new(AnyCertificate))
        .with_no_client_auth();
    let stream = tokio::net::TcpStream::connect(address).await.unwrap();
    let mut tls = tokio_rustls::TlsConnector::from(Arc::new(config))
        .connect(ServerName::try_from("127.0.0.1").unwrap(), stream).await.unwrap();
    for _ in 0..4 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        tls.write_all(format!("GET /nothing HTTP/1.1\r\nHost: {address}\r\n\r\n").as_bytes())
            .await.unwrap();
        let mut response = Vec::new();
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                tls.read_exact(&mut byte).await.unwrap();
                response.push(byte[0]);
                if response.ends_with(br#"{"error":"not_found"}"#) { break; }
            }
        }).await.unwrap();
        assert!(response.starts_with(b"HTTP/1.1 404"));
    }
    server.shutdown().await;
}

#[tokio::test]
async fn ninth_connection_from_one_address_is_refused() {
    let address = "127.0.0.1:0".parse().unwrap();
    let (_tmp, store, server) = start_fixture(address, AdminNet::for_listen(address),
        AdminLimits::default()).await;
    enable(&store);
    let address = bound(&server).await;
    let mut held = Vec::new();
    for _ in 0..8 {
        held.push(tokio::net::TcpStream::connect(address).await.unwrap());
    }
    tokio::time::sleep(Duration::from_millis(150)).await;
    let mut extra = tokio::net::TcpStream::connect(address).await.unwrap();
    let mut byte = [0];
    let result = tokio::time::timeout(Duration::from_secs(2), extra.read(&mut byte)).await.unwrap();
    assert!(matches!(result, Ok(0) | Err(_)));
    drop(held);
    server.shutdown().await;
}

#[tokio::test]
async fn invalid_admin_environment_does_not_stop_core() {
    use tokio::io::AsyncBufReadExt;
    use std::process::Stdio;
    for (listen, net, flag, reason) in [
        ("", "invalid", None, "sin contraseña"),
        ("invalid", "invalid", None, "dirección de administración no válida"),
        ("127.0.0.1:0", "invalid", None, "red de administración no válida"),
        ("127.0.0.1:0", "8.8.8.0/24", None, "red de administración no válida"),
        ("127.0.0.1:0", "100.64.0.0/10", None, "red de administración no válida"),
        ("", "invalid", Some("invalid"), "dirección de administración no válida"),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("core");
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
        init::init(&dir, &["127.0.0.1".into()], now).unwrap();
        let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_nova-core"));
        command.args(["serve", "--state-dir"]).arg(&dir).args(["--listen", "127.0.0.1:0"])
            .env("NOVA_ADMIN_LISTEN", listen).env("NOVA_ADMIN_NET", net)
            .stdout(Stdio::null()).stderr(Stdio::piped()).kill_on_drop(true);
        if let Some(flag) = flag {
            command.args(["--admin-listen", flag]);
        }
        let mut child = command.spawn().unwrap();
        let mut stderr = tokio::io::BufReader::new(child.stderr.take().unwrap()).lines();
        let logs = tokio::time::timeout(Duration::from_secs(8), async {
            let mut logs = String::new();
            loop {
                let line = stderr.next_line().await.unwrap().expect("core stopped");
                let ready = line.starts_with("listening on ");
                logs.push_str(&line);
                logs.push('\n');
                if ready { break logs; }
            }
        }).await.unwrap();
        if !listen.is_empty() || flag.is_some() {
            assert!(logs.contains(reason), "{logs}");
        }
        let mut operator = tokio::net::UnixStream::connect(dir.join("operator.sock"))
            .await.unwrap();
        operator.write_all(b"{\"id\":1,\"op\":\"web.status\"}\n").await.unwrap();
        let mut lines = tokio::io::BufReader::new(operator).lines();
        let status: serde_json::Value = serde_json::from_str(
            &lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(status["reason"], reason);
        assert_eq!(status["listening"], false);
        child.kill().await.unwrap();
        child.wait().await.unwrap();
    }
}

#[tokio::test]
async fn broad_peer_network_can_listen() {
    let address = "127.0.0.1:0".parse().unwrap();
    let net: AdminNet = "0.0.0.0/0".parse().unwrap();
    let (_tmp, store, server) = start_fixture(address, net, AdminLimits::default()).await;
    enable(&store);
    let address = bound(&server).await;
    assert!(request_bytes(address, "GET", "/", "", "").await.0.starts_with("HTTP/1.1 200"));
    server.shutdown().await;
}

#[tokio::test]
async fn peer_network_need_not_contain_the_listener() {
    let address = "127.0.0.1:0".parse().unwrap();
    let net: AdminNet = "127.0.0.2/32".parse().unwrap();
    let (_tmp, store, server) = start_fixture(address, net, AdminLimits::default()).await;
    enable(&store);
    let address = bound(&server).await;
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.bind("127.0.0.2:0".parse().unwrap()).unwrap();
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider())).with_safe_default_protocol_versions().unwrap()
        .dangerous().with_custom_certificate_verifier(Arc::new(AnyCertificate))
        .with_no_client_auth();
    let mut tls = tokio_rustls::TlsConnector::from(Arc::new(config))
        .connect(ServerName::try_from("127.0.0.1").unwrap(),
            socket.connect(address).await.unwrap()).await.unwrap();
    tls.write_all(format!("GET / HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n")
        .as_bytes()).await.unwrap();
    let mut response = Vec::new();
    tls.read_to_end(&mut response).await.unwrap();
    assert!(response.starts_with(b"HTTP/1.1 200"));
    server.shutdown().await;
}

#[tokio::test]
async fn invalid_admin_network_disables_only_the_web() {
    use tokio::io::AsyncBufReadExt;
    let address = "127.0.0.1:0".parse().unwrap();
    let net: AdminNet = "100.64.0.0/10".parse().unwrap();
    let (dir, store, server) = start_fixture(address, net, AdminLimits::default()).await;
    enable(&store);
    assert!(server.admin_addr().is_none());
    assert!(tokio::net::TcpStream::connect(server.local_addr).await.is_ok());
    let mut operator = tokio::net::UnixStream::connect(dir.path().join("core/operator.sock"))
        .await.unwrap();
    operator.write_all(b"{\"id\":1,\"op\":\"web.status\"}\n").await.unwrap();
    let mut lines = tokio::io::BufReader::new(operator).lines();
    let status: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap())
        .unwrap();
    assert_eq!(status["listening"], false);
    assert_eq!(status["reason"], "red de administración no válida");
    server.shutdown().await;
}

#[tokio::test]
async fn foreign_network_is_closed_before_tls() {
    let address = "127.0.0.1:0".parse().unwrap();
    let net: AdminNet = "127.0.0.1/32".parse().unwrap();
    let (_tmp, store, server) = start_fixture(address, net, AdminLimits::default()).await;
    enable(&store);
    let client = tokio::net::TcpSocket::new_v4().unwrap();
    client.bind("127.0.0.2:0".parse().unwrap()).unwrap();
    let mut socket = client.connect(bound(&server).await).await.unwrap();
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider())).with_safe_default_protocol_versions().unwrap()
        .dangerous().with_custom_certificate_verifier(Arc::new(AnyCertificate))
        .with_no_client_auth();
    let mut client = rustls::ClientConnection::new(Arc::new(config),
        ServerName::try_from("127.0.0.1").unwrap()).unwrap();
    let mut hello = Vec::new();
    client.write_tls(&mut hello).unwrap();
    let _ = socket.write_all(&hello).await;
    let mut bytes = [0; 1024];
    let result = tokio::time::timeout(Duration::from_secs(2), socket.read(&mut bytes))
        .await.unwrap();
    assert!(matches!(result, Ok(0) | Err(_)), "received TLS bytes: {result:?}");
    server.shutdown().await;
}

#[tokio::test]
async fn wrong_host_is_rejected() {
    let address = "127.0.0.1:0".parse().unwrap();
    let (_tmp, store, server) = start_fixture(address, AdminNet::for_listen(address),
        AdminLimits::default()).await;
    enable(&store);
    let address = bound(&server).await;
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider())).with_safe_default_protocol_versions().unwrap()
        .dangerous().with_custom_certificate_verifier(Arc::new(AnyCertificate))
        .with_no_client_auth();
    let stream = tokio::net::TcpStream::connect(address).await.unwrap();
    let mut tls = tokio_rustls::TlsConnector::from(Arc::new(config))
        .connect(ServerName::try_from("127.0.0.1").unwrap(), stream).await.unwrap();
    tls.write_all(b"GET /nothing HTTP/1.1\r\nHost: attacker.invalid\r\nConnection: close\r\n\r\n")
        .await.unwrap();
    let mut response = Vec::new();
    tls.read_to_end(&mut response).await.unwrap();
    let response = String::from_utf8(response).unwrap();
    assert!(response.starts_with("HTTP/1.1 421"), "{response}");
    assert!(response.to_ascii_lowercase().contains("x-content-type-options: nosniff"));
    server.shutdown().await;
}

#[tokio::test]
async fn slow_request_body_is_timed_out() {
    let address = "127.0.0.1:0".parse().unwrap();
    let (dir, store, server) = start_fixture(address, AdminNet::for_listen(address),
        AdminLimits::default()).await;
    set_password(dir.path(), "test-password-123").await;
    let credentials = store.get_setting("web.credentials").unwrap();
    let address = bound(&server).await;
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider())).with_safe_default_protocol_versions().unwrap()
        .dangerous().with_custom_certificate_verifier(Arc::new(AnyCertificate))
        .with_no_client_auth();
    let stream = tokio::net::TcpStream::connect(address).await.unwrap();
    let mut tls = tokio_rustls::TlsConnector::from(Arc::new(config))
        .connect(ServerName::try_from("127.0.0.1").unwrap(), stream).await.unwrap();
    let head = format!("POST /api/login HTTP/1.1\r\nHost: {address}\r\n\
        Origin: https://{address}\r\nContent-Type: application/json\r\n\
        Content-Length: 100\r\nConnection: close\r\n\r\n{{");
    tls.write_all(head.as_bytes()).await.unwrap();
    let (mut reader, mut writer) = tokio::io::split(tls);
    let sender = tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        loop {
            tick.tick().await;
            if writer.write_all(b" ").await.is_err() { break; }
        }
    });
    let mut response = Vec::new();
    let result = tokio::time::timeout(Duration::from_secs(12), reader.read_to_end(&mut response))
        .await.expect("body deadline not enforced");
    sender.abort();
    result.unwrap();
    let response = String::from_utf8(response).unwrap();
    assert!(response.starts_with("HTTP/1.1 408"), "{response}");
    assert!(response.contains("content-security-policy:"));
    assert!(response.contains(r#"{"error":"timeout"}"#));
    assert_eq!(store.get_setting("web.credentials").unwrap(), credentials);
    assert!(!store.list_audit().unwrap().iter().any(|entry| entry.action == "web.login"));
    server.shutdown().await;
}

#[tokio::test]
async fn expect_continue_receives_interim_and_protected_final_response() {
    let address = "127.0.0.1:0".parse().unwrap();
    let (dir, _store, server) = start_fixture(address, AdminNet::for_listen(address),
        AdminLimits::default()).await;
    set_password(dir.path(), "test-password-123").await;
    let address = bound(&server).await;
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider())).with_safe_default_protocol_versions().unwrap()
        .dangerous().with_custom_certificate_verifier(Arc::new(AnyCertificate))
        .with_no_client_auth();
    let stream = tokio::net::TcpStream::connect(address).await.unwrap();
    let mut tls = tokio_rustls::TlsConnector::from(Arc::new(config))
        .connect(ServerName::try_from("127.0.0.1").unwrap(), stream).await.unwrap();
    let body = r#"{"user":"admin","password":"test-password-123"}"#;
    let head = format!("POST /api/login HTTP/1.1\r\nHost: {address}\r\n\
        Origin: https://{address}\r\nContent-Type: application/json\r\n\
        Content-Length: {}\r\nExpect: 100-continue\r\nConnection: close\r\n\r\n", body.len());
    tls.write_all(head.as_bytes()).await.unwrap();
    let mut interim = Vec::new();
    tokio::time::timeout(Duration::from_secs(3), async {
        while !interim.ends_with(b"\r\n\r\n") {
            interim.push(tls.read_u8().await.unwrap());
        }
    }).await.unwrap();
    assert_eq!(interim, b"HTTP/1.1 100 Continue\r\n\r\n");
    tls.write_all(body.as_bytes()).await.unwrap();
    let mut final_response = Vec::new();
    tls.read_to_end(&mut final_response).await.unwrap();
    let final_response = String::from_utf8(final_response).unwrap();
    assert!(final_response.starts_with("HTTP/1.1 200"), "{final_response}");
    assert!(final_response.contains("content-security-policy:"));
    server.shutdown().await;
}

#[tokio::test]
async fn not_found_has_security_headers() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
    init::init(&dir, &["127.0.0.1".into()], now).unwrap();
    let listen = "127.0.0.1:0".parse().unwrap();
    let admin = AdminConfig {
        listen,
        net: AdminNet::for_listen(listen),
        limits: AdminLimits::default(),
    };
    let server = serve::start_with_admin(Config { state_dir: dir.clone(), listen },
        vec![listen], Some(admin)).await.unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    store.set_setting("web.credentials", r#"{"user":"admin","hash":"test","generation":1}"#)
        .unwrap();
    let addr = tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            if let Some(addr) = server.admin_addr() { break addr; }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }).await.unwrap();
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions().unwrap().dangerous()
        .with_custom_certificate_verifier(Arc::new(AnyCertificate)).with_no_client_auth();
    let stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    let mut tls = tokio_rustls::TlsConnector::from(Arc::new(config))
        .connect(ServerName::try_from("127.0.0.1").unwrap(), stream).await.unwrap();
    use sha2::{Digest, Sha256};
    let received = &tls.get_ref().1.peer_certificates().unwrap()[0];
    let stored = pem::parse(std::fs::read(dir.join("web/web.crt")).unwrap()).unwrap();
    assert_eq!(Sha256::digest(received.as_ref()), Sha256::digest(stored.contents()));
    tls.write_all(format!("GET /nothing HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n")
        .as_bytes()).await.unwrap();
    let mut response = Vec::new();
    tls.read_to_end(&mut response).await.unwrap();
    let response = String::from_utf8(response).unwrap();
    let (headers, body) = response.split_once("\r\n\r\n").unwrap();
    assert!(headers.starts_with("HTTP/1.1 404"), "{response}");
    assert_eq!(body, r#"{"error":"not_found"}"#);
    for (name, value) in [
        ("content-security-policy", concat!(
            "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self' data:; ",
            "connect-src 'self'; form-action 'self'; frame-ancestors 'none'; base-uri 'none'")),
        ("x-content-type-options", "nosniff"),
        ("referrer-policy", "no-referrer"),
        ("cache-control", "no-store"),
        ("cross-origin-opener-policy", "same-origin"),
        ("permissions-policy", ""),
    ] {
        assert!(headers.lines().skip(1).any(|line| {
            line.split_once(':').is_some_and(|(key, found)|
                key.eq_ignore_ascii_case(name) && found.trim() == value)
        }), "missing {name}: {headers}");
    }
    server.shutdown().await;
}
