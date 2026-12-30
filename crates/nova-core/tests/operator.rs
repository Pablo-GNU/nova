#![cfg(unix)]
use nova_core::{
    daemon::{
        init,
        serve::{self, Config},
    },
    storage::{App, Node, NodeStatus, PendingNode, PendingSource, Role, Store},
};
use std::{
    io::{BufRead, BufReader, Write},
    os::unix::{fs::PermissionsExt, net::UnixStream},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

#[tokio::test(flavor = "multi_thread")]
async fn web_credentials_operator_socket() {
    use serde_json::{json, Value};
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("state");
    init::init(&dir, &["127.0.0.1".into()], 100).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    let server = serve::start(Config {
        state_dir: dir.clone(),
        listen: "127.0.0.1:0".parse().unwrap(),
    }).await.unwrap();
    let call = |socket: &str, request: Value| -> Value {
        let mut stream = UnixStream::connect(dir.join(socket)).unwrap();
        writeln!(stream, "{request}").unwrap();
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).unwrap();
        assert!(!line.contains("very-private-password"));
        serde_json::from_str(&line).unwrap()
    };
    let status = call("operator.sock", json!({"id":1,"op":"web.status"}));
    assert_eq!(status, json!({"id":1,"ok":true,"configured":false,"user":null,
        "listening":false,"address":null,"fingerprint":null,"reason":"sin contraseña"}));
    for op in ["web.status", "web.password"] {
        let response = call("brain/ipc/operator.sock", json!({"id":2,"op":op,
            "user":"admin","password":"very-private-password"}));
        assert_eq!(response["error"]["code"], "forbidden");
    }
    let saved = call("operator.sock", json!({"id":3,"op":"web.password",
        "user":"admin","password":"very-private-password"}));
    assert_eq!(saved["ok"], true);
    let before = store.get_setting("web.credentials").unwrap();
    let status = call("operator.sock", json!({"id":4,"op":"web.status"}));
    assert_eq!(status["user"], "admin");
    assert_eq!(status["configured"], true);
    assert_eq!(status["listening"], false);
    for (user, password) in [("INVALID", "very-private-password"), ("admin", "short"),
        ("admin", &"a".repeat(257))] {
        let response = call("operator.sock", json!({"id":5,"op":"web.password",
            "user":user,"password":password}));
        assert_eq!(response["ok"], false);
        assert_eq!(store.get_setting("web.credentials").unwrap(), before);
    }
    let audits = store.list_audit().unwrap();
    let audit = audits.iter().find(|entry| entry.action == "web.password").unwrap();
    assert_eq!(audit.actor, "operator");
    assert_eq!(serde_json::from_str::<Value>(&audit.params_json).unwrap(), json!({"user":"admin"}));
    assert!(!format!("{audits:?}").contains("very-private-password"));
    assert!(!std::fs::read(dir.join("core.db")).unwrap()
        .windows(b"very-private-password".len()).any(|w| w == b"very-private-password"));
    store.set_setting("web.credentials", "invalid-json").unwrap();
    let failed = call("operator.sock", json!({"id":6,"op":"web.password",
        "user":"admin","password":"very-private-password"}));
    assert_eq!(failed["error"]["code"], "internal");
    assert_eq!(store.get_setting("web.credentials").unwrap().as_deref(), Some("invalid-json"));
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn web_password_hash_does_not_hold_store_lock() {
    use std::sync::{Arc, Condvar, Mutex};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};

    struct Release(Arc<(Mutex<bool>, Condvar)>);
    impl Drop for Release {
        fn drop(&mut self) {
            let (lock, wake) = &*self.0;
            *lock.lock().unwrap() = true;
            wake.notify_all();
        }
    }

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("state");
    init::init(&dir, &["127.0.0.1".into()], 100).unwrap();
    let server = serve::start(Config {
        state_dir: dir.clone(),
        listen: "127.0.0.1:0".parse().unwrap(),
    }).await.unwrap();
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let release = Release(gate.clone());
    let (entered, entered_rx) = tokio::sync::oneshot::channel();
    let entered = Mutex::new(Some(entered));
    server.set_password_hash_hook_for_test(Arc::new(move || {
        if let Some(entered) = entered.lock().unwrap().take() {
            let _ = entered.send(());
        }
        let (lock, wake) = &*gate;
        let mut released = lock.lock().unwrap();
        while !*released {
            released = wake.wait(released).unwrap();
        }
    }));
    let socket = dir.join("operator.sock");
    let password_socket = socket.clone();
    let password_task = tokio::spawn(async move {
        let mut stream = tokio::net::UnixStream::connect(password_socket).await.unwrap();
        let input = serde_json::json!({"id":1,"op":"web.password","user":"admin",
            "password":"test-password-123"});
        stream.write_all(format!("{input}\n").as_bytes()).await.unwrap();
        let mut lines = tokio::io::BufReader::new(stream).lines();
        serde_json::from_str::<serde_json::Value>(&lines.next_line().await.unwrap().unwrap())
            .unwrap()
    });
    tokio::time::timeout(Duration::from_secs(5), entered_rx).await.unwrap().unwrap();
    let status = tokio::time::timeout(Duration::from_secs(5), async {
        let mut stream = tokio::net::UnixStream::connect(socket).await.unwrap();
        stream.write_all(b"{\"id\":2,\"op\":\"web.status\"}\n").await.unwrap();
        let mut lines = tokio::io::BufReader::new(stream).lines();
        serde_json::from_str::<serde_json::Value>(&lines.next_line().await.unwrap().unwrap())
            .unwrap()
    }).await.expect("store lock was held while hashing");
    assert_eq!(status["ok"], true);
    assert_eq!(status["configured"], false);
    drop(release);
    let result = tokio::time::timeout(Duration::from_secs(5), password_task)
        .await.unwrap().unwrap();
    assert_eq!(result["ok"], true);
    server.shutdown().await;
}

async fn trusted_brain_turn(server: &serve::ServeHandle, dir: &std::path::Path) -> (tokio::task::JoinHandle<()>, tokio::io::ReadHalf<tokio::io::DuplexStream>, tokio::io::WriteHalf<tokio::io::DuplexStream>) {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
    let (stream, peer) = tokio::io::duplex(8192);
    let (reader, writer) = tokio::io::split(stream);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(reader, writer));
    let socket = dir.join("operator.sock");
    let task = tokio::spawn(async move {
        let mut stream = tokio::net::UnixStream::connect(socket).await.unwrap();
        stream.write_all(b"{\"id\":1,\"op\":\"brain.ask\",\"message\":\"fixture\"}\n").await.unwrap();
        let mut line = String::new();
        let _ = tokio::io::BufReader::new(stream).read_line(&mut line).await;
    });
    let (reader, writer) = tokio::io::split(peer);
    let mut reader = tokio::io::BufReader::new(reader);
    let mut line = String::new(); reader.read_line(&mut line).await.unwrap();
    assert_eq!(serde_json::from_str::<serde_json::Value>(&line).unwrap()["type"], "prompt");
    (task, reader.into_inner(), writer)
}

#[tokio::test(flavor = "multi_thread")]
async fn approvals_operator_settings_and_brain_refusal() {
    use serde_json::{json, Value};
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("state");
    init::init(&dir, &["127.0.0.1".into()], 100).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    store.insert_node(&Node { id:"phone".into(), display_name:"Phone".into(), parent_id:None, os:"android".into(), user:"u".into(), host:"h".into(), fingerprint:"fingerprint".into(), role:Role::Control, status:NodeStatus::Offline, bound_at:1, last_seen:None, client_version:None, inventory_json:None }).unwrap();
    store.insert_node(&Node { id:"terminal".into(), display_name:"Terminal".into(), parent_id:None, os:"esp32".into(), user:"u".into(), host:"h".into(), fingerprint:"terminal-fp".into(), role:Role::Control, status:NodeStatus::Offline, bound_at:1, last_seen:None, client_version:None, inventory_json:None }).unwrap();
    let server = serve::start(Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
    let call = |socket: &str, request: Value| -> Value {
        let mut stream = UnixStream::connect(dir.join(socket)).unwrap();
        writeln!(stream, "{request}").unwrap();
        let mut line = String::new(); BufReader::new(stream).read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    };
    assert_eq!(call("operator.sock", json!({"id":0,"op":"approvals","action":"allow","node":"terminal"}))["ok"], false);
    assert_eq!(call("operator.sock", json!({"id":1,"op":"approvals","action":"deny","node":"phone"}))["ok"], true);
    assert_eq!(store.get_setting("approvals.device.phone").unwrap().as_deref(), Some("0"));
    assert_eq!(call("operator.sock", json!({"id":2,"op":"approvals","action":"allow","node":"phone"}))["ok"], true);
    assert_eq!(store.get_setting("approvals.device.phone").unwrap().as_deref(), Some("1"));
    assert_eq!(call("operator.sock", json!({"id":3,"op":"approvals","action":"home_assistant","origin":"https://EXAMPLE.com:443"}))["origin"], "https://example.com:443");
    assert_eq!(call("operator.sock", json!({"id":4,"op":"approvals","action":"home_assistant","origin":"https://example.com/path"}))["ok"], false);
    assert_eq!(store.get_setting("approvals.home_assistant").unwrap().as_deref(), Some("https://example.com:443"));
    assert_eq!(call("brain/ipc/operator.sock", json!({"id":5,"op":"approvals","action":"deny","node":"phone"}))["error"]["code"], "forbidden");
    assert_eq!(call("operator.sock", json!({"id":6,"op":"approvals","actor":"mcp","action":"deny","node":"phone"}))["error"]["code"], "forbidden");
    assert_eq!(store.get_setting("approvals.device.phone").unwrap().as_deref(), Some("1"));
    assert!(store.list_audit().unwrap().iter().any(|entry| entry.action.starts_with("approvals.")));
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn brain_socket_holds_session_open_without_turn_and_refuses_answer() {
    let tmp = tempfile::tempdir().unwrap(); let dir = tmp.path().join("state");
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
    init::init(&dir, &["127.0.0.1".into()], now).unwrap();
    let server = serve::start(Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    store.insert_node(&Node { id:"node".into(), display_name:"Node".into(), parent_id:None,
        os:"linux".into(), user:"u".into(), host:"h".into(), fingerprint:"node-fp".into(),
        role:Role::Node, status:NodeStatus::Offline, bound_at:1, last_seen:None,
        client_version:None, inventory_json:None }).unwrap();
    let call = |request: serde_json::Value| -> serde_json::Value {
        let mut stream = UnixStream::connect(dir.join("brain/ipc/operator.sock")).unwrap();
        writeln!(stream, "{request}").unwrap();
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    };
    let invalid = call(serde_json::json!({"id":7,"op":"session","action":"open","node":"node"}));
    assert_eq!(invalid["ok"], false);
    assert_eq!(invalid["error"]["message"], "Solicitud inválida: missing field `cwd`");
    assert!(store.list_pending_actions().unwrap().is_empty());
    let held = call(serde_json::json!({"id":8,"op":"session","action":"open",
        "node":"node","cwd":"/tmp"}));
    assert_eq!(held["pending_approval"], true);
    assert_eq!(store.list_pending_actions().unwrap().len(), 1);
    assert_eq!(store.list_attention(true).unwrap().len(), 1);
    assert!(!store.list_audit().unwrap().iter().any(|e| e.action == "task.dispatched"));
    let reply = call(serde_json::json!({"id":9,"op":"session","action":"answer",
        "node":"node","session":"s","question_id":"q","answer":"yes"}));
    assert_eq!(reply, serde_json::json!({"id":9,"ok":false,"error":{"code":"forbidden",
        "message":"Desde este dispositivo no puedo hacer eso. Pídemelo desde el móvil o el PC."}}));
    let audits = store.list_audit().unwrap();
    let audit = audits.last().unwrap();
    assert_eq!(audit.actor, "mcp"); assert_eq!(audit.action, "action.refused"); assert_eq!(audit.outcome, "denied");
    assert_eq!(serde_json::from_str::<serde_json::Value>(&audit.params_json).unwrap(),
        serde_json::json!({"op":"session","action":"answer","origin":"unknown"}));
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn brain_socket_mcp_refuses_missing_server() {
    let tmp = tempfile::tempdir().unwrap(); let dir = tmp.path().join("state");
    init::init(&dir, &["127.0.0.1".into()], 100).unwrap();
    let server = serve::start(Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
    let (_turn, _reader, _writer) = trusted_brain_turn(&server, &dir).await;
    let mut stream = UnixStream::connect(dir.join("brain/ipc/operator.sock")).unwrap();
    writeln!(stream, "{}", serde_json::json!({"id":1,"op":"mcp.run","server":"missing"})).unwrap();
    let mut line = String::new(); BufReader::new(stream).read_line(&mut line).unwrap();
    let reply: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(reply["ok"], false); assert_eq!(reply["error"]["code"], "invalid");
    assert!(!dir.join("mcp").exists());
    let store = Store::open(dir.join("core.db")).unwrap();
    let mcp = nova_core::storage::McpStore::new(&store, &dir);
    let mut entry = nova_core::storage::McpInput { id:"disabled".into(), name:"disabled".into(), kind:"local".into(), description:"test".into(), enabled:false, command:Some("/bin/cat".into()), args:vec![], url:None, env:Default::default(), headers:Default::default(), network:false, binds:vec![], created_at:1, updated_at:1 };
    mcp.create(&entry).unwrap(); entry.id = "remote".into(); entry.name = "remote".into(); entry.enabled = true; entry.kind = "remote".into(); entry.command = None; entry.url = Some("https://example.com".into()); mcp.create(&entry).unwrap();
    for id in ["disabled", "remote"] {
        let mut stream = UnixStream::connect(dir.join("brain/ipc/operator.sock")).unwrap();
        writeln!(stream, "{}", serde_json::json!({"id":1,"op":"mcp.run","server":id})).unwrap();
        let mut line = String::new(); BufReader::new(stream).read_line(&mut line).unwrap();
        let reply: serde_json::Value = serde_json::from_str(&line).unwrap(); assert_eq!(reply["error"]["code"], "invalid");
    }
    assert!(!dir.join("mcp").exists());
    if !std::path::Path::new("/usr/bin/bwrap").is_file() {
        entry.id = "local".into(); entry.name = "local".into(); entry.kind = "local".into(); entry.command = Some("/bin/cat".into()); entry.url = None; mcp.create(&entry).unwrap();
        let mut stream = UnixStream::connect(dir.join("brain/ipc/operator.sock")).unwrap();
        writeln!(stream, "{}", serde_json::json!({"id":1,"op":"mcp.run","server":"local"})).unwrap();
        let mut line = String::new(); BufReader::new(stream).read_line(&mut line).unwrap();
        let reply: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(reply["error"]["message"], "bwrap no está instalado");
    }
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn brain_socket_refuses_privileged_operations() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("state");
    init::init(&dir, &["127.0.0.1".into()], 100).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    let server = serve::start(Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
    let socket = dir.join("brain/ipc/operator.sock");
    // Before the restricted listener exists, exercise the current operator endpoint.
    let endpoint = if socket.exists() { socket.clone() } else { dir.join("operator.sock") };
    let before = store.list_audit().unwrap().len();
    for request in [
        serde_json::json!({"id":1,"op":"node.add"}),
        serde_json::json!({"id":1,"op":"node.approve"}),
        serde_json::json!({"id":1,"op":"node.revoke"}),
        serde_json::json!({"id":1,"op":"exec"}),
        serde_json::json!({"id":1,"op":"brain.ask"}),
        serde_json::json!({"id":1,"op":"speech","action":"stt"}),
        serde_json::json!({"id":1,"op":"fs","action":"write"}),
        serde_json::json!({"id":1,"op":"desktop","action":"answer"}),
        serde_json::json!({"id":1,"op":"desktop","action":"dequeue"}),
        serde_json::json!({"id":1,"op":"desktop","action":"list"}),
        serde_json::json!({"id":1,"op":"desktop","action":"stop"}),
        serde_json::json!({"id":1,"op":"desktop","action":"act","request":{"type":"desktop.unknown"}}),
        serde_json::json!({"id":1,"op":"email","action":"accounts_create"}),
        serde_json::json!({"id":1,"op":"email","action":"accounts_update"}),
        serde_json::json!({"id":1,"op":"email","action":"accounts_delete"}),
        serde_json::json!({"id":1,"op":"email","action":"accounts_test"}),
        serde_json::json!({"id":1,"op":"schedule","action":"get"}),
        serde_json::json!({"id":1,"op":"session","action":"answer_verified"}),
        serde_json::json!({"id":1,"op":"session","action":"unknown"}),
        serde_json::json!({"id":1,"op":"attention","action":"unknown"}),
        serde_json::json!({"id":1,"op":"file","action":"unknown"}),
        serde_json::json!({"id":1,"op":"control.secret.list"}),
        serde_json::json!({"id":1,"op":"control.secret.upsert","name":"TOKEN","value":"hidden-value"}),
        serde_json::json!({"id":1,"op":"control.secret.delete","name":"TOKEN"}),
        serde_json::json!({"id":1,"op":"future.operation"}),
    ] {
        let mut stream = UnixStream::connect(&endpoint).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        writeln!(stream, "{request}").unwrap();
        let mut line = String::new(); BufReader::new(stream).read_line(&mut line).unwrap();
        let response: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(response["error"]["code"], "forbidden", "{request}: {response}");
        assert_eq!(store.list_audit().unwrap().len(), before);
    }
    assert_eq!(std::fs::metadata(dir.join("brain/ipc")).unwrap().permissions().mode() & 0o777, 0o700);
    assert_eq!(std::fs::metadata(&socket).unwrap().permissions().mode() & 0o777, 0o600);
    server.shutdown().await;
    assert!(!socket.exists());
    assert!(!dir.join("operator.sock").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn brain_socket_allowed_actions_and_identity() {
    let tmp = tempfile::tempdir().unwrap(); let dir = tmp.path().join("state");
    init::init(&dir, &["127.0.0.1".into()], 100).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    store.insert_node(&Node { id: "alpha".into(), display_name: "Alpha".into(), parent_id: None, os: "linux".into(), user: "user".into(), host: "host".into(), fingerprint: "fingerprint".into(), role: Role::Node, status: NodeStatus::Offline, bound_at: 1, last_seen: None, client_version: None, inventory_json: None }).unwrap();
    let server = serve::start(Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
    let (_turn, _reader, _writer) = trusted_brain_turn(&server, &dir).await;
    let request = |socket: &str, value: serde_json::Value| -> serde_json::Value {
        let mut stream = UnixStream::connect(dir.join(socket)).unwrap(); stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        writeln!(stream, "{value}").unwrap(); let mut line = String::new(); BufReader::new(stream).read_line(&mut line).unwrap(); serde_json::from_str(&line).unwrap()
    };
    for value in [serde_json::json!({"id":1,"op":"node.list"}), serde_json::json!({"id":1,"op":"inventory","node":"alpha"}), serde_json::json!({"id":1,"op":"attention","action":"list"}), serde_json::json!({"id":1,"op":"schedule","action":"list"})] {
        assert_eq!(request("brain/ipc/operator.sock", value.clone()), request("operator.sock", value));
    }
    for actor in ["operator", "control:other", "core", "mcp"] {
        for action in ["list", "stat", "read"] {
            let value = serde_json::json!({"id":1,"op":"fs","action":action,"node":"alpha","path":"/","offset":0,"length":1,"actor":actor});
            assert_eq!(request("brain/ipc/operator.sock", value)["error"]["code"], "offline");
            assert_eq!(store.list_audit().unwrap().last().unwrap().actor, "mcp");
        }
    }
    let value = serde_json::json!({"id":1,"op":"schedule","action":"create","name":"test","instruction":"test","cron":"0 0 * * *","actor":"operator"});
    let reply = request("brain/ipc/operator.sock", value);
    assert!(reply["attention_id"].is_number());
    assert!(request("operator.sock", serde_json::json!({"id":1,"op":"schedule","action":"list"}))["tasks"].as_array().unwrap().is_empty());
    assert_eq!(store.list_audit().unwrap().last().unwrap().actor, "mcp");
    for (op, actions) in [
        ("session", &["list", "read", "open", "send", "answer", "close"][..]),
        ("attention", &["resolve", "dismiss"][..]),
        ("schedule", &["create", "update", "delete", "set_enabled", "run_now", "runs"][..]),
        ("desktop", &["open", "wait", "close"][..]),
    ] {
        for action in actions {
            let value = serde_json::json!({"id":1,"op":op,"action":action,"actor":"mcp"});
            let brain = request("brain/ipc/operator.sock", value.clone());
            let full = request("operator.sock", value);
            assert_eq!(brain, full, "{op} {action}");
        }
    }
    for kind in ["desktop.screenshot", "desktop.pointer.move", "desktop.pointer.click", "desktop.pointer.scroll", "desktop.key", "desktop.type", "desktop.launch", "desktop.exec"] {
        let value = serde_json::json!({"id":1,"op":"desktop","action":"act","actor":"mcp","request":{"type":kind}});
        assert_eq!(request("brain/ipc/operator.sock", value.clone()), request("operator.sock", value), "{kind}");
    }
    for op in ["email", "file"] {
        let action = if op == "email" { "accounts_list" } else { "send" };
        for token in [None, Some("wrong")] {
            let value = serde_json::json!({"id":1,"op":op,"action":action,"brain_token":token});
            assert_eq!(request("brain/ipc/operator.sock", value)["error"]["code"], "forbidden");
        }
    }
    assert_eq!(request("operator.sock", serde_json::json!({"id":1,"op":"exec"}))["error"]["code"], "invalid");
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn brain_socket_refusals_do_not_change_public_state() {
    let tmp = tempfile::tempdir().unwrap(); let dir = tmp.path().join("state");
    init::init(&dir, &["127.0.0.1".into()], 100).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    store.insert_node(&Node { id: "alpha".into(), display_name: "Alpha".into(), parent_id: None, os: "linux".into(), user: "user".into(), host: "host".into(), fingerprint: "fingerprint".into(), role: Role::Node, status: NodeStatus::Offline, bound_at: 1, last_seen: None, client_version: None, inventory_json: None }).unwrap();
    let server = serve::start(Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
    let send = |socket: &str, value: serde_json::Value| -> serde_json::Value {
        let mut stream = UnixStream::connect(dir.join(socket)).unwrap(); stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        writeln!(stream, "{value}").unwrap(); let mut line = String::new(); BufReader::new(stream).read_line(&mut line).unwrap(); serde_json::from_str(&line).unwrap()
    };
    let nodes = send("operator.sock", serde_json::json!({"id":1,"op":"node.list"}));
    let schedules = send("operator.sock", serde_json::json!({"id":1,"op":"schedule","action":"list"}));
    let audit = store.list_audit().unwrap();
    for value in [
        serde_json::json!({"id":1,"op":"node.add","address":"unused"}),
        serde_json::json!({"id":1,"op":"node.approve","node_id":"alpha"}),
        serde_json::json!({"id":1,"op":"node.revoke","node_id":"alpha"}),
        serde_json::json!({"id":1,"op":"exec","node":"alpha","argv":["true"]}),
        serde_json::json!({"id":1,"op":"fs","action":"write","node":"alpha","path":"/test","transfer":"x","seq":0,"last":true,"write_mode":"create","data_base64":""}),
        serde_json::json!({"id":1,"op":"schedule","action":"get","task_id":"x"}),
        serde_json::json!({"id":1,"op":"email","action":"accounts_create","brain_token":"wrong"}),
        serde_json::json!({"id":1,"op":"email","action":"accounts_delete","account_id":"x","brain_token":"wrong"}),
        serde_json::json!({"id":1,"op":"email","action":"accounts_update","account_id":"x","brain_token":"wrong"}),
        serde_json::json!({"id":1,"op":"email","action":"accounts_test","account_id":"x","brain_token":"wrong"}),
    ] {
        let response = send("brain/ipc/operator.sock", value.clone());
        assert_eq!(response["error"]["code"], "forbidden", "{value}: {response}");
        assert_eq!(send("operator.sock", serde_json::json!({"id":1,"op":"node.list"})), nodes);
        assert_eq!(send("operator.sock", serde_json::json!({"id":1,"op":"schedule","action":"list"})), schedules);
        assert_eq!(store.list_audit().unwrap(), audit);
    }
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn brain_socket_duplicate_keys_use_checked_value() {
    let tmp = tempfile::tempdir().unwrap(); let dir = tmp.path().join("state");
    init::init(&dir, &["127.0.0.1".into()], 100).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    let server = serve::start(Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
    let send = |raw: &str| -> serde_json::Value {
        let mut stream = UnixStream::connect(dir.join("brain/ipc/operator.sock")).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap(); writeln!(stream, "{raw}").unwrap();
        let mut line = String::new(); BufReader::new(stream).read_line(&mut line).unwrap(); serde_json::from_str(&line).unwrap()
    };
    let audit = store.list_audit().unwrap().len();
    for (raw, allowed) in [
        (r#"{"id":1,"op":"node.revoke","op":"node.list","node_id":"alpha"}"#, true),
        (r#"{"id":1,"op":"node.list","op":"node.revoke","node_id":"alpha"}"#, false),
        (r#"{"id":1,"op":"schedule","action":"delete","action":"list","task_id":"x"}"#, true),
        (r#"{"id":1,"op":"schedule","action":"list","action":"get","task_id":"x"}"#, false),
        (r#"{"id":1,"op":"fs","action":"write","action":"stat","node":"missing","path":"/"}"#, true),
        (r#"{"id":1,"op":"fs","action":"stat","action":"write"}"#, false),
    ] {
        let response = send(raw);
        if allowed { assert_ne!(response["error"]["code"], "forbidden", "{raw}: {response}"); assert_ne!(response["error"]["code"], "invalid", "{raw}: {response}"); }
        else { assert_eq!(response["error"]["code"], "forbidden", "{raw}: {response}"); }
        assert_eq!(store.list_audit().unwrap().len(), audit);
    }
    assert_eq!(send("{")["error"]["code"], "invalid");
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn brain_socket_unparseable_values_never_dispatch() {
    use std::io::Read;
    let tmp = tempfile::tempdir().unwrap(); let dir = tmp.path().join("state");
    init::init(&dir, &["127.0.0.1".into()], 100).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    for i in 0..4 {
        let id = format!("target{i}");
        store.insert_node(&Node { id: id.clone(), display_name: id.clone(), parent_id: None, os: "linux".into(), user: "user".into(), host: "host".into(), fingerprint: id, role: Role::Node, status: NodeStatus::Offline, bound_at: 1, last_seen: None, client_version: None, inventory_json: None }).unwrap();
    }
    let server = serve::start(Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
    let values = [
        ("number", b"1e999".to_vec()),
        ("surrogate", br#""\ud800""#.to_vec()),
        ("nesting", format!("{}0{}", "[".repeat(150), "]".repeat(150)).into_bytes()),
        ("utf8", vec![b'"', 0xff, b'"']),
    ];
    let mut failures = Vec::new();
    for (i, (kind, extra)) in values.iter().enumerate() {
        for (op, fields) in [
            ("node.revoke", format!(r#", "node_id":"target{i}""#)),
            ("node.add", r#", "address":":""#.into()),
            ("exec", format!(r#", "node":"target{i}","argv":["true"]"#)),
        ] {
            let before = store.get_node(&format!("target{i}")).unwrap().status;
            let audit = store.list_audit().unwrap();
            let mut raw = format!(r#"{{"id":1,"op":"{op}"{fields},"unused":"#).into_bytes();
            raw.extend(extra); raw.extend(b"}\n");
            let mut stream = UnixStream::connect(dir.join("brain/ipc/operator.sock")).unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap(); stream.write_all(&raw).unwrap();
            let mut reader = BufReader::new(stream); let mut line = String::new(); reader.read_line(&mut line).unwrap();
            let response: serde_json::Value = serde_json::from_str(&line).unwrap();
            let closed = if response["id"].is_null() { let mut byte = [0]; matches!(reader.read(&mut byte), Ok(0)) } else { false };
            if response["id"] != serde_json::Value::Null || response["error"]["code"] != "invalid" || !closed || store.get_node(&format!("target{i}")).unwrap().status != before || store.list_audit().unwrap() != audit {
                failures.push(format!("{kind} {op}: {response}, closed={closed}"));
            }
        }
    }
    let before = store.list_audit().unwrap();
    let mut stream = UnixStream::connect(dir.join("brain/ipc/operator.sock")).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let raw = format!("{{\"id\":1,\"op\":\"node.revoke\",\"node_id\":\"target0\",\"unused\":\"{}\"}}\n", "x".repeat(65_536));
    stream.write_all(raw.as_bytes()).unwrap(); let mut reader = BufReader::new(stream); let mut line = String::new(); reader.read_line(&mut line).unwrap();
    let response: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(response["error"]["code"], "invalid"); assert_eq!(response["id"], serde_json::Value::Null);
    assert_eq!(store.list_audit().unwrap(), before); assert_eq!(store.get_node("target0").unwrap().status, NodeStatus::Offline);
    server.shutdown().await;
    assert!(failures.is_empty(), "unchecked requests: {}", failures.join("; "));
}

#[tokio::test(flavor = "multi_thread")]
async fn dispatch_audit_uses_operator_actor() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("state");
        init::init(&dir, &["127.0.0.1".into()], 100).unwrap();
        let store = Store::open(dir.join("core.db")).unwrap();
        store.insert_node(&Node { id: "alpha".into(), display_name: "Alpha".into(), parent_id: None, os: "linux".into(), user: "user".into(), host: "host".into(), fingerprint: "fingerprint".into(), role: Role::Node, status: NodeStatus::Offline, bound_at: 1, last_seen: None, client_version: None, inventory_json: None }).unwrap();
        let server = serve::start(Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
        for (request, actor) in [
            (serde_json::json!({"id":1,"op":"exec","node":"alpha","argv":["true"],"actor":"mcp"}), "mcp"),
            (serde_json::json!({"id":1,"op":"exec","node":"alpha","argv":["true"]}), "operator"),
            (serde_json::json!({"id":1,"op":"fs","action":"stat","node":"alpha","path":"/","actor":"mcp"}), "mcp"),
            (serde_json::json!({"id":1,"op":"inventory","node":"alpha","refresh":true,"actor":"mcp"}), "mcp"),
        ] {
            let mut stream = UnixStream::connect(dir.join("operator.sock")).unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
            writeln!(stream, "{request}").unwrap();
            let mut line = String::new();
            BufReader::new(stream).read_line(&mut line).unwrap();
            let response: serde_json::Value = serde_json::from_str(&line).unwrap();
            assert_eq!(response["error"]["code"], "offline");
            assert_eq!(store.list_audit().unwrap().last().unwrap().actor, actor);
        }
        let before = store.list_audit().unwrap().len();
        let mut stream = UnixStream::connect(dir.join("operator.sock")).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        writeln!(stream, "{}", serde_json::json!({"id":1,"op":"exec","node":"alpha","argv":["true"],"actor":"bogus"})).unwrap();
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).unwrap();
        let response: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(response["error"]["code"], "invalid");
        assert_eq!(store.list_audit().unwrap().len(), before);
        server.shutdown().await;
    }).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn attention_operator_socket() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let tmp = tempfile::tempdir().unwrap(); let dir = tmp.path().join("state");
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
        init::init(&dir, &["127.0.0.1".into()], now).unwrap();
        let store = Store::open(dir.join("core.db")).unwrap();
        let item = nova_core::storage::Attention { question: None, id: 0, node: "n".into(), session: "s".into(), kind: "needs_you".into(), title: "title".into(), cwd: "/".into(), detail: Some("private detail".into()), question_id: None, options: None, since: 1, created_at: 1, updated_at: 1, resolved_at: None, resolution: None };
        let (one, _) = store.upsert_attention(&item).unwrap();
        let mut second = item.clone(); second.kind = "failed".into();
        let (two, _) = store.upsert_attention(&second).unwrap();
        let server = serve::start(Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
        let request = |value: serde_json::Value| -> serde_json::Value {
            let mut stream = UnixStream::connect(dir.join("operator.sock")).unwrap(); stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap(); writeln!(stream, "{value}").unwrap(); let mut line = String::new(); BufReader::new(stream).read_line(&mut line).unwrap(); serde_json::from_str(&line).unwrap()
        };
        let list = request(serde_json::json!({"id":99,"op":"attention","action":"list"}));
        assert_eq!(list["counts"], serde_json::json!({"needs_you":1,"failed":1,"finished":0,"notice":0,"attention":2})); assert_eq!(list["items"].as_array().unwrap().len(), 2);
        let audit_before = store.list_audit().unwrap().len();
        let missing = request(serde_json::json!({"id":one.id,"op":"attention","action":"resolve"}));
        assert_eq!(missing["id"], one.id); assert_eq!(missing["error"]["code"], "invalid");
        assert_eq!(store.list_attention(true).unwrap().len(), 2); assert_eq!(store.list_audit().unwrap().len(), audit_before);
        let resolved = request(serde_json::json!({"id":"correlation","op":"attention","action":"resolve","attention_id":one.id,"note":"private note","actor":"mcp"}));
        assert_eq!(resolved["id"], "correlation"); assert_eq!(resolved["ok"], true);
        assert_eq!(request(serde_json::json!({"id":99,"op":"attention","action":"resolve","attention_id":one.id}))["error"]["code"], "invalid");
        assert_eq!(request(serde_json::json!({"id":99,"op":"attention","action":"dismiss","attention_id":999}))["error"]["code"], "not_found");
        assert_eq!(request(serde_json::json!({"id":99,"op":"attention","action":"dismiss","attention_id":two.id}))["ok"], true);
        let list = request(serde_json::json!({"id":99,"op":"attention","action":"list","all":true})); assert_eq!(list["items"].as_array().unwrap().len(), 2); assert_eq!(list["counts"]["attention"], 0);
        let audit = store.list_audit().unwrap(); let entry = audit.iter().find(|a| a.actor == "mcp" && a.action == "attention.resolve").unwrap(); assert!(!entry.params_json.contains("private"));
        server.shutdown().await;
    }).await.unwrap();
}

#[test]
fn operator_op_wire_roundtrip() {
    use nova_core::daemon::operator::Op;
    for (op, wire) in [
        (Op::NodeList, "node.list"),
        (Op::NodeAdd, "node.add"),
        (Op::NodeApprove, "node.approve"),
        (Op::NodeRevoke, "node.revoke"),
        (Op::Exec, "exec"),
        (Op::Fs, "fs"),
        (Op::Inventory, "inventory"),
    ] {
        assert_eq!(serde_json::to_value(op).unwrap(), wire);
        assert_eq!(
            serde_json::from_value::<Op>(serde_json::json!(wire)).unwrap(),
            op
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn child_approval_and_listing() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("state");
        init::init(&dir, &["127.0.0.1".into()], 100).unwrap();
        let old = tmp.path().join("v2.db");
        let db = rusqlite::Connection::open(&old).unwrap();
        db.execute_batch(include_str!("fixtures/schema-v2.sql")).unwrap();
        db.pragma_update(None, "user_version", 2).unwrap();
        db.execute_batch(r#"INSERT INTO pending_nodes (id,name,address,pairing_endpoint,os,user,fingerprint,source,first_seen,expires_at,parent_id) VALUES ('parent/wsl','WSL','via parent','{"hostname":"wsl"}','linux','user','child:parent/wsl','relayed',1,9223372036854775807,'parent');"#).unwrap();
        drop(db);
        std::fs::copy(&old, dir.join("core.db")).unwrap();
        let store = Store::open(dir.join("core.db")).unwrap();
        store.insert_node(&Node { id: "parent".into(), display_name: "Parent".into(), parent_id: None, os: "windows".into(), user: "u".into(), host: "host".into(), fingerprint: "fp".into(), role: Role::Node, status: NodeStatus::Offline, bound_at: 1, last_seen: None, client_version: None, inventory_json: None }).unwrap();
        store.upsert_pending_child("parent/other", "parent", "WSL", "linux", "user", 1, i64::MAX).unwrap();
        let inventory = r#"{"hostname":"wsl"}"#;
        let server = serve::start(Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
        let mut stream = UnixStream::connect(dir.join("operator.sock")).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut request = |value: serde_json::Value| -> serde_json::Value {
            writeln!(stream, "{value}").unwrap();
            let mut line = String::new(); reader.read_line(&mut line).unwrap();
            serde_json::from_str(&line).unwrap()
        };
        let pending = request(serde_json::json!({"id":1,"op":"node.list","pending":true}));
        assert_eq!(pending["pending"][0]["parent"], "parent");
        let child = pending["pending"].as_array().unwrap().iter().find(|n| n["id"] == "parent/wsl").unwrap();
        assert_eq!(child["address"], "via parent");
        assert!(child.get("pairing_endpoint").is_none());
        let before = store.list_audit().unwrap().len();
        let refused = request(serde_json::json!({"id":2,"op":"node.approve","node_id":"parent/wsl","fingerprint":"abc"}));
        assert_eq!(refused["error"], serde_json::json!({"code":"invalid","message":"children are approved through their parent; no fingerprint"}));
        assert!(store.get_node("parent/wsl").is_err());
        assert!(store.get_pending("parent/wsl").is_ok());
        assert_eq!(store.list_audit().unwrap().len(), before);
        let approved = request(serde_json::json!({"id":3,"op":"node.approve","node_id":"parent/wsl"}));
        assert_eq!(approved["node"], serde_json::json!({"id":"parent/wsl","role":"node"}));
        let node = store.get_node("parent/wsl").unwrap();
        assert_eq!(node.parent_id.as_deref(), Some("parent"));
        assert_eq!(node.inventory_json.as_deref(), Some(inventory));
        assert_eq!((node.display_name.as_str(), node.os.as_str(), node.user.as_str(), node.status), ("WSL", "linux", "user", NodeStatus::Offline));
        assert!(store.get_pending("parent/wsl").is_err());
        assert!(store.list_certificates("parent/wsl").unwrap().is_empty());
        let audit = store.list_audit().unwrap();
        assert_eq!(audit.len(), before + 1);
        assert_eq!(audit.last().unwrap().action, "node.approve");
        assert_eq!(serde_json::from_str::<serde_json::Value>(&audit.last().unwrap().params_json).unwrap(), serde_json::json!({"parent":"parent"}));
        let list = request(serde_json::json!({"id":4,"op":"node.list"}));
        assert!(list["nodes"].as_array().unwrap().iter().any(|n| n["id"] == "parent/wsl" && n["parent"] == "parent"));
        store.set_node_status("parent", NodeStatus::Revoked).unwrap();
        let before = store.list_audit().unwrap().len();
        let refused = request(serde_json::json!({"id":5,"op":"node.approve","node_id":"parent/other"}));
        assert_eq!(refused["error"]["code"], "conflict");
        assert!(store.get_pending("parent/other").is_ok());
        assert!(store.get_node("parent/other").is_err());
        assert_eq!(store.list_audit().unwrap().len(), before);
        let normal = request(serde_json::json!({"id":6,"op":"node.approve","node_id":"normal"}));
        assert_eq!(normal["error"], serde_json::json!({"code":"invalid","message":"missing node_id or fingerprint"}));
        server.shutdown().await;
    }).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn revoke_parent_revokes_children_but_child_revoke_is_local() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("state");
        init::init(&dir, &["127.0.0.1".into()], 100).unwrap();
        let store = Store::open(dir.join("core.db")).unwrap();
        for (id, parent) in [
            ("parent", None),
            ("parent/a", Some("parent")),
            ("parent/b", Some("parent")),
        ] {
            store
                .insert_node(&Node {
                    id: id.into(),
                    display_name: id.into(),
                    parent_id: parent.map(str::to_string),
                    os: "linux".into(),
                    user: "user".into(),
                    host: "host".into(),
                    fingerprint: id.into(),
                    role: Role::Node,
                    status: NodeStatus::Offline,
                    bound_at: 1,
                    last_seen: None,
                    client_version: None,
                    inventory_json: None,
                })
                .unwrap();
        }
        let server = serve::start(Config {
            state_dir: dir.clone(),
            listen: "127.0.0.1:0".parse().unwrap(),
        })
        .await
        .unwrap();
        for id in ["parent/a", "parent"] {
            let mut stream = UnixStream::connect(dir.join("operator.sock")).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(10)))
                .unwrap();
            writeln!(
                stream,
                "{}",
                serde_json::json!({"id":1,"op":"node.revoke","node_id":id})
            )
            .unwrap();
            let mut line = String::new();
            BufReader::new(stream).read_line(&mut line).unwrap();
            let response: serde_json::Value = serde_json::from_str(&line).unwrap();
            assert_eq!(response["ok"], true, "{response}");
            if id == "parent/a" {
                assert_eq!(
                    store.get_node("parent").unwrap().status,
                    NodeStatus::Offline
                );
                assert_eq!(
                    store.get_node("parent/b").unwrap().status,
                    NodeStatus::Offline
                );
            }
        }
        assert_eq!(
            store.get_node("parent/b").unwrap().status,
            NodeStatus::Revoked
        );
        assert!(store
            .list_audit()
            .unwrap()
            .iter()
            .any(|a| a.action == "node.revoke" && a.target_node.as_deref() == Some("parent/b")));
        server.shutdown().await;
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn store_errors_include_cause() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("state");
        init::init(&dir, &["127.0.0.1".into()], 100).unwrap();
        let server = serve::start(Config {
            state_dir: dir.clone(),
            listen: "127.0.0.1:0".parse().unwrap(),
        })
        .await
        .unwrap();
        let db = rusqlite::Connection::open(dir.join("core.db")).unwrap();
        db.execute_batch("ALTER TABLE nodes RENAME TO nodes_unavailable")
            .unwrap();
        let mut stream = UnixStream::connect(dir.join("operator.sock")).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        writeln!(stream, "{}", serde_json::json!({"id":1,"op":"node.list"})).unwrap();
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).unwrap();
        let response: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(response["error"]["code"], "internal");
        assert!(response["error"]["message"]
            .as_str()
            .unwrap()
            .contains("no such table: nodes"));
        server.shutdown().await;
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn exec_offline_unknown_and_queue() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("state");
        init::init(&dir, &["127.0.0.1".into()], 100).unwrap();
        let store = Store::open(dir.join("core.db")).unwrap();
        store.insert_node(&Node { id: "alpha".into(), display_name: "Alpha".into(), parent_id: None, os: "linux".into(), user: "user".into(), host: "host".into(), fingerprint: "fingerprint".into(), role: Role::Node, status: NodeStatus::Offline, bound_at: 1, last_seen: None, client_version: None, inventory_json: None }).unwrap();
        let server = serve::start(Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
        for (request, expected) in [
            (serde_json::json!({"id":1,"op":"exec","node":"missing","argv":["true"]}), serde_json::json!({"id":1,"ok":false,"error":{"code":"not_found","message":"node not found: missing"}})),
            (serde_json::json!({"id":2,"op":"exec","node":"alpha","argv":["true"]}), serde_json::json!({"id":2,"ok":false,"error":{"code":"offline","message":"node alpha is offline"}})),
            (serde_json::json!({"id":3,"op":"exec","node":"alpha","argv":["true"],"queue_ttl_secs":60}), serde_json::json!({"id":3,"event":"queued"})),
        ] {
            let mut stream = UnixStream::connect(dir.join("operator.sock")).unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
            writeln!(stream, "{request}").unwrap();
            let mut line = String::new();
            BufReader::new(stream).read_line(&mut line).unwrap();
            assert_eq!(serde_json::from_str::<serde_json::Value>(&line).unwrap(), expected);
        }
        server.shutdown().await;
    }).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn stored_inventory_and_missing_nodes() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("state");
        init::init(&dir, &["127.0.0.1".into()], 100).unwrap();
        let store = Store::open(dir.join("core.db")).unwrap();
        for id in ["alpha", "empty"] {
            store.insert_node(&Node { id: id.into(), display_name: id.into(), parent_id: None, os: "linux".into(), user: "user".into(), host: "host".into(), fingerprint: id.into(), role: Role::Node, status: NodeStatus::Offline, bound_at: 1, last_seen: None, client_version: None, inventory_json: None }).unwrap();
        }
        let inventory = serde_json::json!({"hostname":"host","os":"linux","extra":"retained"});
        store.set_node_inventory("alpha", &inventory.to_string(), 42).unwrap();
        let server = serve::start(Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
        let mut stream = UnixStream::connect(dir.join("operator.sock")).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        for (request, expected) in [
            (serde_json::json!({"id":1,"op":"inventory","node":"alpha"}), serde_json::json!({"id":1,"ok":true,"inventory":inventory,"updated_at":42})),
            (serde_json::json!({"id":2,"op":"inventory","node":"missing"}), serde_json::json!({"id":2,"ok":false,"error":{"code":"not_found","message":"unknown node missing"}})),
            (serde_json::json!({"id":3,"op":"inventory","node":"empty"}), serde_json::json!({"id":3,"ok":false,"error":{"code":"not_found","message":"no inventory for empty"}})),
            (serde_json::json!({"id":4,"op":"inventory","node":"alpha","refresh":true}), serde_json::json!({"id":4,"ok":false,"error":{"code":"offline","message":"node alpha is offline"}})),
        ] {
            writeln!(stream, "{request}").unwrap();
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert_eq!(serde_json::from_str::<serde_json::Value>(&line).unwrap(), expected);
        }
        server.shutdown().await;
    }).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn insecure_state_directory_is_rejected() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("state");
        init::init(&dir, &["127.0.0.1".into()], 100).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let error = match serve::start(Config {
            state_dir: dir,
            listen: "127.0.0.1:0".parse().unwrap(),
        })
        .await
        {
            Ok(server) => {
                server.shutdown().await;
                panic!("insecure directory accepted")
            }
            Err(error) => error,
        };
        assert!(
            error
                .to_string()
                .contains("state directory must be private"),
            "{error}"
        );
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn oversized_request_is_rejected_and_closed() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("state");
        init::init(&dir, &["127.0.0.1".into()], 100).unwrap();
        let server = serve::start(Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
        let mut stream = UnixStream::connect(dir.join("operator.sock")).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        writeln!(stream, "{}", "x".repeat(65537)).unwrap();
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        assert_eq!(serde_json::from_str::<serde_json::Value>(&line).unwrap(), serde_json::json!({"id":null,"ok":false,"error":{"code":"invalid","message":"request too large"}}));
        line.clear();
        assert_eq!(reader.read_line(&mut line).unwrap(), 0);
        server.shutdown().await;
    }).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn operator_lists_nodes_and_rejects_unknown_operations() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("state");
        init::init(&dir, &["127.0.0.1".into()], 100).unwrap();
        let store = Store::open(dir.join("core.db")).unwrap();
        store.insert_node(&Node { id: "alpha".into(), display_name: "Alpha".into(), parent_id: None, os: "linux".into(), user: "user".into(), host: "host".into(), fingerprint: "fingerprint".into(), role: Role::Node, status: NodeStatus::Offline, bound_at: 1, last_seen: Some(42), client_version: None, inventory_json: None }).unwrap();
        store.insert_node(&Node { id: "zeta".into(), display_name: "Zeta".into(), parent_id: None, os: "linux".into(), user: "user".into(), host: "host".into(), fingerprint: "fingerprint2".into(), role: Role::Node, status: NodeStatus::Offline, bound_at: 1, last_seen: None, client_version: None, inventory_json: Some(r#"{"os":"linux","os_version":"6.8"}"#.into()) }).unwrap();
        store.insert_pending(&PendingNode { parent_id: None, id: "beta".into(), name: "Beta".into(), address: "host".into(), pairing_endpoint: "host:123".into(), inventory_json: None, os: "linux".into(), user: "user".into(), fingerprint: "fp".into(), app: App::Client, role: None, source: PendingSource::Manual, first_seen: 1, expires_at: i64::MAX }, 1).unwrap();
        let server = serve::start(Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
        let path = dir.join("operator.sock");
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        let mut stream = UnixStream::connect(path).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        for (request, expected) in [
            (serde_json::json!({"id":1,"op":"node.list","pending":false}), serde_json::json!({"id":1,"ok":true,"nodes":[{"id":"alpha","parent":null,"role":"node","status":"offline","last_seen":42,"os":null},{"id":"zeta","parent":null,"role":"node","status":"offline","last_seen":null,"os":"linux 6.8"}]})),
            (serde_json::json!({"id":2,"op":"node.list","pending":true}), serde_json::json!({"id":2,"ok":true,"pending":[{"id":"beta","parent":null,"name":"Beta","address":"host","os":"linux","user":"user","fingerprint":"fp","app":"client","expires_at":i64::MAX}]})),
            (serde_json::json!({"id":3,"op":"unknown"}), serde_json::json!({"id":3,"ok":false,"error":{"code":"unsupported","message":"unsupported operation"}})),
        ] {
            writeln!(stream, "{request}").unwrap();
            let mut line = String::new(); reader.read_line(&mut line).unwrap();
            assert_eq!(serde_json::from_str::<serde_json::Value>(&line).unwrap(), expected);
        }
        server.shutdown().await;
    }).await.unwrap();
}
