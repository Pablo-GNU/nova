#![cfg(unix)]
use nova_core::{brain::{BrainEnv, sandbox::{command, Mode, Mounts}}, daemon::init, secret_store::{Destination,SecretStore}, storage::{McpInput, McpStore, Store}};
use std::{collections::BTreeMap, fs, os::unix::fs::PermissionsExt, process::{Command, Stdio}, time::Duration};
use tokio::{io::{AsyncReadExt, AsyncWriteExt}, net::{TcpListener, TcpStream}};

struct Core(std::process::Child);
impl Drop for Core { fn drop(&mut self) { let _ = self.0.kill(); let _ = self.0.wait(); } }

async fn request(port: u16, path: &str, token: &str) -> String {
    let mut socket = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    socket.write_all(format!("GET {path} HTTP/1.1\r\nHost: local\r\nX-Nova-Proxy-Token: {token}\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
    let mut data = Vec::new(); socket.read_to_end(&mut data).await.unwrap(); String::from_utf8(data).unwrap()
}

fn bwrap_available() -> bool {
    if !std::path::Path::new("/usr/bin/bwrap").is_file() { eprintln!("skipped: /usr/bin/bwrap unavailable"); return false; }
    let tmp = tempfile::tempdir().unwrap();
    let env = BrainEnv::new(tmp.path());
    fs::create_dir_all(&env.root).unwrap();
    let output = command(&env, Mode::Daemon, std::path::Path::new("/bin/sh"), &["-c".into(), "true".into()], &env.root, &Mounts::default()).unwrap().output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    if stderr.contains("Operation not permitted") || stderr.contains("No permissions to create new namespace") { eprintln!("skipped: bubblewrap namespaces unavailable: {stderr}"); return false; }
    assert!(output.status.success(), "bubblewrap probe: {stderr}");
    true
}

#[tokio::test(flavor = "multi_thread")]
async fn generated_entry_reaches_upstream_and_disable_takes_effect() {
    if !bwrap_available() { return; }
    tokio::time::timeout(Duration::from_secs(30), async {
        let temp = tempfile::tempdir().unwrap(); let state = temp.path().join("state");
        init::init(&state, &["127.0.0.1".into()], 100).unwrap();
        let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap(); let port = upstream.local_addr().unwrap().port();
        let input = McpInput { id:"remote".into(), name:"remote".into(), kind:"remote".into(), description:"test".into(), enabled:true, command:None, args:vec![], url:Some(format!("http://localhost:{port}/mcp?x=1")), env:BTreeMap::new(), headers:BTreeMap::from([("Authorization".into(), Some("Bearer ${secret:TOKEN}".into()))]), network:true, binds:vec![], created_at:1, updated_at:1 };
        { let db = Store::open(state.join("core.db")).unwrap(); SecretStore::new(&db,&state).create("TOKEN","abcdefgh",vec![Destination::parse(&format!("http://localhost:{port}")).unwrap()],"test",1).unwrap(); McpStore::new(&db, &state).create(&input).unwrap(); }
        let task = tokio::spawn(async move {
            let (mut socket, _) = upstream.accept().await.unwrap(); let mut bytes=[0;4096]; let n = socket.read(&mut bytes).await.unwrap();
            let request = String::from_utf8_lossy(&bytes[..n]).to_ascii_lowercase();
            assert!(request.starts_with("get /mcp?x=1 http/1.1")); assert!(request.contains("authorization: bearer abcdefgh")); assert!(!request.contains("x-nova-proxy-token"));
            socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 8\r\nConnection: close\r\n\r\nabcdefgh").await.unwrap(); upstream
        });
        let core_bin = temp.path().join("nova-core"); fs::copy(std::env::var_os("NOVA_TEST_CORE_BIN").unwrap_or_else(|| env!("CARGO_BIN_EXE_nova-core").into()), &core_bin).unwrap();
        fs::write(temp.path().join("nova"), "").unwrap();
        let root = state.join("brain/root/.gentle-shell"); let launcher = root.join("bin/gentle-shell"); fs::create_dir_all(launcher.parent().unwrap()).unwrap(); fs::write(&launcher, "#!/bin/sh\nexec sleep 60\n").unwrap(); fs::set_permissions(&launcher, fs::Permissions::from_mode(0o755)).unwrap();
        let runtime = root.join("runtime/engram-test"); fs::create_dir_all(&runtime).unwrap(); fs::write(runtime.join("engram"), "").unwrap();
        let child = Command::new(core_bin).arg("serve").arg("--state-dir").arg(&state).args(["--listen", "127.0.0.1:0"]).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap(); let mut core = Core(child);
        let path = root.join("agent/mcp.json");
        let config = loop { if let Ok(bytes) = fs::read(&path) { let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap(); if value["mcpServers"]["remote"].is_object() { assert!(!String::from_utf8_lossy(&bytes).contains("abcdefgh")); assert!(!String::from_utf8_lossy(&bytes).contains("${secret:")); break value; } } tokio::time::sleep(Duration::from_millis(20)).await; };
        let entry = &config["mcpServers"]["remote"]; let url = entry["url"].as_str().unwrap(); let rest = url.strip_prefix("http://127.0.0.1:").unwrap(); let (port, path) = rest.split_once('/').unwrap(); let port: u16 = port.parse().unwrap(); let path = format!("/{path}"); let token = entry["headers"]["X-Nova-Proxy-Token"].as_str().unwrap();
        let response = request(port, &path, token).await; assert!(response.starts_with("HTTP/1.1 200")); assert!(response.ends_with("********")); let upstream=task.await.unwrap();
        { let db=Store::open(state.join("core.db")).unwrap(); let vault=SecretStore::new(&db,&state); let used=vault.get("TOKEN").unwrap().last_used_at.expect("proxy records use"); vault.mark_used("TOKEN",used+59).unwrap(); assert_eq!(vault.get("TOKEN").unwrap().last_used_at,Some(used)); vault.update("TOKEN",None,Some(vec![]),"test",used+1).unwrap(); }
        assert!(request(port,&path,token).await.starts_with("HTTP/1.1 404")); assert!(tokio::time::timeout(Duration::from_millis(150),upstream.accept()).await.is_err());
        { let db=Store::open(state.join("core.db")).unwrap(); SecretStore::new(&db,&state).update("TOKEN",None,Some(vec![Destination::of_url(input.url.as_deref().unwrap()).unwrap()]),"test",2).unwrap(); }
        { let db = Store::open(state.join("core.db")).unwrap(); let reply = nova_core::daemon::mcp_ops::request(&db, &state, "control:test", "upsert", &serde_json::json!({"id":"remote","enabled":false})).await; assert_eq!(reply["ok"], true); }
        assert!(request(port, &path, token).await.starts_with("HTTP/1.1 404"));
        let pid = rustix::process::Pid::from_raw(core.0.id() as i32).unwrap(); rustix::process::kill_process(pid, rustix::process::Signal::TERM).unwrap();
        loop { if core.0.try_wait().unwrap().is_some() { break; } tokio::time::sleep(Duration::from_millis(20)).await; }
        assert!(TcpStream::connect(("127.0.0.1", port)).await.is_err());
    }).await.expect("core proxy test timed out");
}
