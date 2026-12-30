use super::notice_engine::{self, Destination, Notice, Sent};
use std::sync::Arc;
use tokio::{net::{TcpListener, TcpStream}, sync::watch, task::JoinHandle};

/// Test output for exercising the shared notice engine.
struct TestOutput { host: String }
impl Destination for TestOutput {
    fn prefix(&self) -> &str { "ntfy" }
    fn quiet(&self, store: &Store, now: chrono::DateTime<chrono_tz::Tz>) -> bool {
        crate::daemon::quiet_ops::is_quiet(store, "phone", now)
    }
    async fn send(&self, notice: Notice) -> Sent {
        let title: String = notice.node.chars()
            .map(|c| if c.is_control() { ' ' } else { c }).collect();
        let (priority, tags) = if notice.kind == "needs_you" { ("high", "question") }
            else if notice.kind == "failed" { ("default", "x") }
            else { ("default", "white_check_mark") };
        let priority = if notice.silent { "min" } else { priority };
        let tags = if notice.silent { String::new() } else { format!("Tags: {tags}\r\n") };
        let request = format!(
            concat!("POST /nova-private HTTP/1.1\r\nHost: {}\r\nTitle: Nova · {}\r\n",
                "Priority: {}\r\n{}Click: nova://notifications\r\n",
                "Content-Length: {}\r\nConnection: close\r\n\r\n{}"),
            self.host, title, priority, tags, notice.body.len(), notice.body,
        );
        let result = async {
            let mut stream = TcpStream::connect(&self.host).await?;
            stream.write_all(request.as_bytes()).await?;
            let mut response = Vec::new();
            loop {
                let mut byte = [0; 1];
                if stream.read(&mut byte).await? == 0 { break; }
                response.push(byte[0]);
                if response.ends_with(b"\r\n") || response.len() >= 1024 { break; }
            }
            let status = std::str::from_utf8(&response).ok()
                .and_then(|s| s.split_whitespace().nth(1))
                .and_then(|s| s.parse::<u16>().ok());
            if status.is_some_and(|s| (200..300).contains(&s)) { Ok(()) }
            else { Err(std::io::Error::other("unsuccessful response")) }
        }.await;
        if result.is_ok() { Sent::Done } else { Sent::Failed }
    }
}
struct Output { stop: watch::Sender<bool>, task: JoinHandle<()> }
fn start_output(server: &serve::ServeHandle, listener: &TcpListener) -> Output {
    let (stop, rx) = watch::channel(false);
    let output = Arc::new(TestOutput { host: listener.local_addr().unwrap().to_string() });
    let task = tokio::spawn(notice_engine::run(server.shared.clone(), output, rx));
    Output { stop, task }
}
impl Output {
    async fn stop(self) { let _ = self.stop.send(true); self.task.await.unwrap(); }
}

use crate::{daemon::{init, serve::{self, Config}}, storage::{Attention, Store}};
use std::{process::Command, time::Duration};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

async fn read_request(socket: &mut tokio::net::TcpStream) -> String {
    let mut bytes = Vec::new();
    loop {
        let mut buf = [0; 1024];
        let n = socket.read(&mut buf).await.unwrap();
        assert!(n > 0);
        bytes.extend_from_slice(&buf[..n]);
        if let Some(pos) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
            let headers = String::from_utf8_lossy(&bytes[..pos]).to_lowercase();
            let len: usize = headers.lines().find_map(|line| line.strip_prefix("content-length: ")).unwrap().parse().unwrap();
            if bytes.len() >= pos + 4 + len { return String::from_utf8(bytes).unwrap().to_lowercase(); }
        }
    }
}

// The daemon can have spawn_blocking work in flight, which prevents Tokio's
// paused clock from auto-advancing. Register the timeout before advancing it.
async fn assert_no_request(listener: &tokio::net::TcpListener, duration: Duration, message: &str) {
    let check = tokio::time::timeout(duration, listener.accept());
    tokio::pin!(check);
    tokio::select! {
        result = &mut check => panic!("{message}: {result:?}"),
        _ = tokio::task::yield_now() => {},
    }
    tokio::time::advance(duration + Duration::from_millis(1)).await;
    for _ in 0..100 { tokio::task::yield_now().await; }
    assert!(check.await.is_err(), "{message}");
}

// The publisher closes its connection once it has consumed the status line.
// This synchronizes clock advancement with processing the response instead of
// assuming a fixed number of scheduler yields is enough for socket I/O.
async fn respond(socket: &mut tokio::net::TcpStream, response: &[u8]) {
    socket.write_all(response).await.unwrap();
    let mut byte = [0; 1];
    match socket.read(&mut byte).await {
        Ok(0) => {},
        Err(error) if error.kind() == std::io::ErrorKind::ConnectionReset => {},
        result => panic!("expected publisher to close after response: {result:?}"),
    }
}

#[cfg(unix)]
async fn set_quiet(dir: &std::path::Path, on: bool) {
    use tokio::io::AsyncBufReadExt;
    let mut socket = tokio::net::UnixStream::connect(dir.join("operator.sock")).await.unwrap();
    let request = serde_json::json!({"id": 1, "op": "quiet.set", "targets": ["all"], "on": on});
    socket.write_all(format!("{request}\n").as_bytes()).await.unwrap();
    let mut reader = tokio::io::BufReader::new(socket);
    let mut line = String::new();
    reader.read_line(&mut line).await.unwrap();
    assert_eq!(serde_json::from_str::<serde_json::Value>(&line).unwrap()["ok"], true);
}

async fn wait_for_marker(store: &Store, key: &str) {
    for _ in 0..10_000 {
        if store.get_setting(key).unwrap().is_some() { return; }
        tokio::task::yield_now().await;
    }
    panic!("marker not persisted: {key}");
}

fn fixture_now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64
}

fn item(kind: &str, session: &str, detail: &str) -> Attention {
    let now = fixture_now();
    Attention { question: None, id: 0, node: "homelab".into(), session: session.into(), kind: kind.into(), title: "Session".into(), cwd: "/".into(), detail: Some(detail.into()), question_id: None, options: None, since: now, created_at: now, updated_at: now, resolved_at: None, resolution: None }
}

#[tokio::test(start_paused = true)]
async fn quiet_held_notices() {
    use crate::storage::{Node, NodeStatus, Role};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("state");
    init::init(&dir, &["127.0.0.1".into()], fixture_now()).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    store.insert_node(&Node {
        id: "phone".into(), display_name: "phone".into(), parent_id: None, os: "ios".into(),
        user: "user".into(), host: "host".into(), fingerprint: "phone".into(),
        role: Role::Control, status: NodeStatus::Online, bound_at: 0, last_seen: None,
        client_version: None, inventory_json: None,
    }).unwrap();
    let config = |on| serde_json::json!({
        "revision": 1,
        "config": {"version": 1, "schedules": [], "manual": [
            {"target": "all", "on": on}
        ], "skips": []}
    }).to_string();
    store.set_setting("quiet.config", &config(true)).unwrap();
    let (one, _) = store.upsert_attention(&item("finished", "one", "one detail")).unwrap();
    let server = serve::start(Config { state_dir: dir, listen: "127.0.0.1:0".parse().unwrap() })
        .await.unwrap();
    let output = start_output(&server, &listener);
    let notices = store.list_attention(true).unwrap();
    assert!(!notices.iter().any(|item| item.session == "nova.server.cert"), "{notices:?}");
    assert_no_request(&listener, Duration::from_secs(1), "quiet notice escaped").await;
    assert!(store.get_setting(&format!("ntfy.sent.{}.finished.s{}", one.id, one.since))
        .unwrap().is_none());
    store.set_setting("quiet.config", &config(false)).unwrap();
    tokio::time::advance(Duration::from_secs(60)).await;
    let (mut socket, _) = listener.accept().await.unwrap();
    assert!(read_request(&mut socket).await.contains("one detail"));
    respond(&mut socket, b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n").await;
    wait_for_marker(&store, &format!("ntfy.sent.{}.finished.s{}", one.id, one.since)).await;
    store.set_setting("quiet.config", &config(true)).unwrap();
    let mut rows = Vec::new();
    for session in ["two", "three", "four", "resolved"] {
        let (row, _) = store.upsert_attention(&item("finished", session, session)).unwrap();
        rows.push(row);
    }
    tokio::time::advance(Duration::from_secs(60)).await;
    assert_no_request(&listener, Duration::from_secs(1), "quiet notices escaped").await;
    store.resolve_attention(rows[3].id, "resolved", rows[3].since + 1).unwrap();
    store.set_setting("quiet.config", &config(false)).unwrap();
    tokio::time::advance(Duration::from_secs(60)).await;
    let (mut socket, _) = listener.accept().await.unwrap();
    let request = read_request(&mut socket).await;
    assert!(request.contains("mientras estabas en no molestar han llegado 3 avisos."));
    assert!(request.contains("priority: default"));
    assert!(request.contains("tags: white_check_mark"));
    respond(&mut socket, b"HTTP/1.1 503 Service Unavailable\r\n\r\n").await;
    tokio::time::advance(Duration::from_secs(1)).await;
    let (mut socket, _) = listener.accept().await.unwrap();
    assert!(read_request(&mut socket).await.contains("han llegado 3 avisos."));
    respond(&mut socket, b"HTTP/1.1 200 OK\r\n\r\n").await;
    for row in &rows[..3] {
        wait_for_marker(&store, &format!("ntfy.sent.{}.finished.s{}", row.id, row.since)).await;
    }
    assert!(store.get_setting(&format!("ntfy.sent.{}.finished.s{}", rows[3].id, rows[3].since))
        .unwrap().is_none());
    tokio::time::advance(Duration::from_secs(60)).await;
    assert_no_request(&listener, Duration::from_secs(1), "duplicate notice").await;
    output.stop().await; server.shutdown().await;
}

#[tokio::test]
async fn quiet_reminder_and_interrupted_retry() {
    use crate::storage::{Node, NodeStatus, Role};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("state");
    init::init(&dir, &["127.0.0.1".into()], fixture_now()).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    store.insert_node(&Node {
        id: "phone".into(), display_name: "phone".into(), parent_id: None, os: "ios".into(),
        user: "user".into(), host: "host".into(), fingerprint: "phone".into(),
        role: Role::Control, status: NodeStatus::Online, bound_at: 0, last_seen: None,
        client_version: None, inventory_json: None,
    }).unwrap();
    let config = |on| serde_json::json!({"revision": 1, "config": {"version": 1,
        "schedules": [], "manual": [{"target": "all", "on": on}], "skips": []}}).to_string();
    store.set_setting("quiet.config", &config(true)).unwrap();
    let ordinary = store.upsert_attention(&item("finished", "ordinary", "ordinary detail")).unwrap().0;
    let reminder = store.upsert_attention(&item("finished", "nova.schedule:42", "reminder detail")).unwrap().0;
    let server = serve::start(Config { state_dir: dir, listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
    let output = start_output(&server, &listener);
    let (mut socket, _) = tokio::time::timeout(Duration::from_secs(3), listener.accept()).await.unwrap().unwrap();
    let request = read_request(&mut socket).await;
    assert!(request.contains("reminder detail") && request.contains("priority: default"));
    respond(&mut socket, b"HTTP/1.1 200 OK\r\n\r\n").await;
    wait_for_marker(&store, &format!("ntfy.sent.{}.finished.s{}", reminder.id, reminder.since)).await;
    assert!(tokio::time::timeout(Duration::from_millis(200), listener.accept()).await.is_err());
    assert!(store.get_setting(&format!("ntfy.sent.{}.finished.s{}", ordinary.id, ordinary.since)).unwrap().is_none());
    output.stop().await; server.shutdown().await;
}

#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn quiet_manual_wakes_held_notice() {
    use crate::storage::{Node, NodeStatus, Role};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("state");
    init::init(&dir, &["127.0.0.1".into()], fixture_now()).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    store.insert_node(&Node {
        id: "phone".into(), display_name: "phone".into(), parent_id: None, os: "ios".into(),
        user: "user".into(), host: "host".into(), fingerprint: "phone".into(),
        role: Role::Control, status: NodeStatus::Online, bound_at: 0, last_seen: None,
        client_version: None, inventory_json: None,
    }).unwrap();
    store.set_setting("quiet.config", &serde_json::json!({"revision": 1, "config": {
        "version": 1, "schedules": [], "manual": [{"target": "all", "on": true}],
        "skips": []}}).to_string()).unwrap();
    let row = store.upsert_attention(&item("finished", "wake", "wake detail")).unwrap().0;
    let server = serve::start(Config {
        state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap(),
    }).await.unwrap();
    let output = start_output(&server, &listener);
    wait_for_marker(&store, &format!("ntfy.held.{}.finished.s{}", row.id, row.since)).await;
    set_quiet(&dir, false).await;
    let accept = tokio::time::timeout(Duration::from_millis(500), listener.accept());
    tokio::pin!(accept);
    for _ in 0..100 { tokio::task::yield_now().await; }
    tokio::time::advance(Duration::from_millis(500)).await;
    let (mut socket, _) = accept.await.expect("manual quiet change did not wake ntfy").unwrap();
    assert!(read_request(&mut socket).await.contains("wake detail"));
    respond(&mut socket, b"HTTP/1.1 200 OK\r\n\r\n").await;
    wait_for_marker(&store, &format!("ntfy.sent.{}.finished.s{}", row.id, row.since)).await;
    output.stop().await; server.shutdown().await;
}

#[tokio::test]
async fn quiet_interrupts_retry() {
    use crate::storage::{Node, NodeStatus, Role};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("state");
    init::init(&dir, &["127.0.0.1".into()], fixture_now()).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    store.insert_node(&Node {
        id: "phone".into(), display_name: "phone".into(), parent_id: None, os: "ios".into(),
        user: "user".into(), host: "host".into(), fingerprint: "phone".into(),
        role: Role::Control, status: NodeStatus::Online, bound_at: 0, last_seen: None,
        client_version: None, inventory_json: None,
    }).unwrap();
    let config = |on| serde_json::json!({"revision": 1, "config": {"version": 1,
        "schedules": [], "manual": [{"target": "all", "on": on}], "skips": []}}).to_string();
    let row = store.upsert_attention(&item("finished", "retry", "retry detail")).unwrap().0;
    let key = format!("ntfy.sent.{}.finished.s{}", row.id, row.since);
    let held = key.replacen("ntfy.sent.", "ntfy.held.", 1);
    let server = serve::start(Config {
        state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap(),
    }).await.unwrap();
    let output = start_output(&server, &listener);
    let (mut socket, _) = tokio::time::timeout(Duration::from_secs(3), listener.accept()).await.unwrap().unwrap();
    assert!(read_request(&mut socket).await.contains("retry detail"));
    store.set_setting("quiet.config", &config(true)).unwrap();
    respond(&mut socket, b"HTTP/1.1 503 Service Unavailable\r\n\r\n").await;
    assert!(tokio::time::timeout(Duration::from_secs(2), listener.accept()).await.is_err());
    assert!(store.get_setting(&key).unwrap().is_none());
    assert_eq!(store.get_setting(&held).unwrap().as_deref(), Some("1"));
    set_quiet(&dir, false).await;
    let (mut socket, _) = tokio::time::timeout(Duration::from_millis(500), listener.accept())
        .await.expect("manual quiet change did not wake ntfy").unwrap();
    assert!(read_request(&mut socket).await.contains("retry detail"));
    respond(&mut socket, b"HTTP/1.1 200 OK\r\n\r\n").await;
    wait_for_marker(&store, &key).await;
    assert!(tokio::time::timeout(Duration::from_millis(200), listener.accept()).await.is_err());
    output.stop().await; server.shutdown().await;
}

#[tokio::test]
async fn quiet_interrupts_summary() {
    use crate::storage::{Node, NodeStatus, Role};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("state");
    init::init(&dir, &["127.0.0.1".into()], fixture_now()).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    store.insert_node(&Node {
        id: "phone".into(), display_name: "phone".into(), parent_id: None, os: "ios".into(),
        user: "user".into(), host: "host".into(), fingerprint: "phone".into(),
        role: Role::Control, status: NodeStatus::Online, bound_at: 0, last_seen: None,
        client_version: None, inventory_json: None,
    }).unwrap();
    let config = |on| serde_json::json!({"revision": 1, "config": {"version": 1,
        "schedules": [], "manual": [{"target": "all", "on": on}], "skips": []}}).to_string();
    store.set_setting("quiet.config", &config(true)).unwrap();
    let rows: Vec<_> = ["one", "two"].into_iter().map(|session| {
        store.upsert_attention(&item("finished", session, session)).unwrap().0
    }).collect();
    let server = serve::start(Config {
        state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap(),
    }).await.unwrap();
    let output = start_output(&server, &listener);
    for row in &rows {
        wait_for_marker(&store, &format!("ntfy.held.{}.finished.s{}", row.id, row.since)).await;
    }
    set_quiet(&dir, false).await;
    let (mut socket, _) = tokio::time::timeout(Duration::from_secs(3), listener.accept()).await.unwrap().unwrap();
    assert!(read_request(&mut socket).await.contains("han llegado 2 avisos"));
    store.set_setting("quiet.config", &config(true)).unwrap();
    respond(&mut socket, b"HTTP/1.1 503 Service Unavailable\r\n\r\n").await;
    assert!(tokio::time::timeout(Duration::from_secs(2), listener.accept()).await.is_err());
    for row in &rows {
        assert!(store.get_setting(&format!("ntfy.sent.{}.finished.s{}", row.id, row.since)).unwrap().is_none());
    }
    set_quiet(&dir, false).await;
    let (mut socket, _) = tokio::time::timeout(Duration::from_secs(3), listener.accept()).await.unwrap().unwrap();
    assert!(read_request(&mut socket).await.contains("han llegado 2 avisos"));
    respond(&mut socket, b"HTTP/1.1 200 OK\r\n\r\n").await;
    for row in &rows {
        wait_for_marker(&store, &format!("ntfy.sent.{}.finished.s{}", row.id, row.since)).await;
    }
    output.stop().await; server.shutdown().await;
}

#[tokio::test]
async fn quiet_held_survives_restart() {
    use crate::storage::{Node, NodeStatus, Role};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    for (count, resolve) in [(2, false), (1, false), (2, true)] {
        let dir = tmp.path().join(format!("{count}-{resolve}"));
        init::init(&dir, &["127.0.0.1".into()], fixture_now()).unwrap();
        let store = Store::open(dir.join("core.db")).unwrap();
        store.insert_node(&Node {
            id: "phone".into(), display_name: "phone".into(), parent_id: None, os: "ios".into(),
            user: "user".into(), host: "host".into(), fingerprint: "phone".into(),
            role: Role::Control, status: NodeStatus::Online, bound_at: 0, last_seen: None,
            client_version: None, inventory_json: None,
        }).unwrap();
        let config = |on| serde_json::json!({
            "revision": 1,
            "config": {"version": 1, "schedules": [], "manual": [
                {"target": "all", "on": on}
            ], "skips": []}
        }).to_string();
        store.set_setting("quiet.config", &config(true)).unwrap();
        let mut rows = Vec::new();
        for session in ["one", "two"].into_iter().take(count) {
            let mut notice = item("finished", session, session);
            notice.created_at -= 601;
            rows.push(store.upsert_attention(&notice).unwrap().0);
        }
        let key = |row: &Attention| format!("ntfy.sent.{}.finished.s{}", row.id, row.since);
        let start = || serve::start(Config {
            state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap(),
        });
        let server = start().await.unwrap();
    let output = start_output(&server, &listener);
        assert!(tokio::time::timeout(Duration::from_millis(300), listener.accept()).await.is_err());
        output.stop().await; server.shutdown().await;
        if resolve {
            store.resolve_attention(rows[1].id, "resolved", rows[1].since + 1).unwrap();
        }
        store.set_setting("quiet.config", &config(false)).unwrap();
        let server = start().await.unwrap();
    let output = start_output(&server, &listener);
        let (mut socket, _) = tokio::time::timeout(Duration::from_secs(3), listener.accept())
            .await.expect("held notice lost after restart").unwrap();
        let request = read_request(&mut socket).await;
        if count == 2 && !resolve {
            assert!(request.contains("han llegado 2 avisos."), "{request}");
        } else {
            assert!(request.contains("one"), "{request}");
        }
        respond(&mut socket, b"HTTP/1.1 200 OK\r\n\r\n").await;
        for row in rows.iter().take(if resolve { 1 } else { count }) {
            wait_for_marker(&store, &key(row)).await;
        }
        if resolve {
            assert!(store.get_setting(&key(&rows[1])).unwrap().is_none());
        }
        output.stop().await; server.shutdown().await;
        let server = start().await.unwrap();
    let output = start_output(&server, &listener);
        assert!(tokio::time::timeout(Duration::from_millis(300), listener.accept()).await.is_err());
        output.stop().await; server.shutdown().await;
    }
}

#[tokio::test]
async fn quiet_held_fail_open() {
    use crate::storage::{Node, NodeStatus, Role};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    for case in ["no_phone", "mixed", "corrupt"] {
        let dir = tmp.path().join(case);
        init::init(&dir, &["127.0.0.1".into()], fixture_now()).unwrap();
        let store = Store::open(dir.join("core.db")).unwrap();
        if case != "no_phone" {
            store.insert_node(&Node {
                id: "phone".into(), display_name: "phone".into(), parent_id: None,
                os: "ios".into(), user: "user".into(), host: "host".into(),
                fingerprint: "phone".into(), role: Role::Control, status: NodeStatus::Online,
                bound_at: 0, last_seen: None, client_version: None, inventory_json: None,
            }).unwrap();
            for id in if case == "mixed" { vec!["one", "two"] } else { vec!["one"] } {
                store.insert_node(&Node {
                    id: id.into(), display_name: id.into(), parent_id: None, os: "ios".into(),
                    user: "user".into(), host: "host".into(), fingerprint: id.into(),
                    role: Role::Control, status: NodeStatus::Online, bound_at: 0, last_seen: None,
                    client_version: None, inventory_json: None,
                }).unwrap();
            }
        }
        let config = serde_json::json!({
            "revision": 1,
            "config": {"version": 1, "schedules": [], "manual": [
                {"target": {"device": "one"}, "on": true}
            ], "skips": []}
        }).to_string();
        store.set_setting("quiet.config", if case == "corrupt" { "broken" } else { &config })
            .unwrap();
        let (row, _) = store.upsert_attention(&item("finished", case, case)).unwrap();
        let server = serve::start(Config { state_dir: dir, listen: "127.0.0.1:0".parse().unwrap() })
            .await.unwrap();
        let output = start_output(&server, &listener);
        let (mut socket, _) = tokio::time::timeout(Duration::from_secs(3), listener.accept())
            .await.unwrap().unwrap();
        let request = read_request(&mut socket).await;
        assert!(request.contains(case), "{case}: {request}");
        assert!(request.contains("priority: default"));
        respond(&mut socket, b"HTTP/1.1 200 OK\r\n\r\n").await;
        wait_for_marker(&store, &format!("ntfy.sent.{}.finished.s{}", row.id, row.since)).await;
        output.stop().await; server.shutdown().await;
    }
}

#[tokio::test]
async fn quiet_permission_is_silent() {
    use crate::storage::{Node, NodeStatus, Role};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("state");
    init::init(&dir, &["127.0.0.1".into()], fixture_now()).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    store.insert_node(&Node {
        id: "phone".into(), display_name: "phone".into(), parent_id: None, os: "ios".into(),
        user: "user".into(), host: "host".into(), fingerprint: "phone".into(),
        role: Role::Control, status: NodeStatus::Online, bound_at: 0, last_seen: None,
        client_version: None, inventory_json: None,
    }).unwrap();
    store.set_setting("quiet.config", &serde_json::json!({
        "revision": 1,
        "config": {"version": 1, "schedules": [], "manual": [
            {"target": "all", "on": true}
        ], "skips": []}
    }).to_string()).unwrap();
    store.upsert_attention(&item("needs_you", "nova.desktop:42", "allow?")).unwrap();
    let server = serve::start(Config { state_dir: dir, listen: "127.0.0.1:0".parse().unwrap() })
        .await.unwrap();
    let output = start_output(&server, &listener);
    let (mut socket, _) = tokio::time::timeout(Duration::from_secs(3), listener.accept())
        .await.unwrap().unwrap();
    let request = read_request(&mut socket).await;
    assert!(request.contains("priority: min"), "{request}");
    assert!(!request.contains("tags:"), "{request}");
    socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n").await.unwrap();
    output.stop().await; server.shutdown().await;
}

#[tokio::test]
async fn secret_proposal_publishes_title_without_private_url() {
    let listener=tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("state");
    init::init(&dir, &["127.0.0.1".into()], fixture_now()).unwrap();
    let store=Store::open(dir.join("core.db")).unwrap();
    let mut proposal=item("needs_you","nova.secret.confirm:0123456789abcdef0123456789abcdef","URL: https://private.example/path"); proposal.title="Solicitud de secreto".into(); store.upsert_attention(&proposal).unwrap();
    let server=serve::start(Config{state_dir:dir,listen:"127.0.0.1:0".parse().unwrap()}).await.unwrap();
    let output = start_output(&server, &listener);
    let (mut socket,_)=tokio::time::timeout(Duration::from_secs(3),listener.accept()).await.unwrap().unwrap();
    let request=read_request(&mut socket).await; let body=request.split_once("\r\n\r\n").unwrap().1;
    assert_eq!(body,"solicitud de secreto"); assert!(!request.contains("private.example"));
    socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n").await.unwrap();
    output.stop().await;
    server.shutdown().await;
}

#[tokio::test]
async fn skill_proposal_publishes_title_without_instructions() {
    let listener=tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let tmp=tempfile::tempdir().unwrap();
    let dir=tmp.path().join("state");
    init::init(&dir, &["127.0.0.1".into()], fixture_now()).unwrap();
    let store=Store::open(dir.join("core.db")).unwrap();
    let mut proposal=item("needs_you","nova.skill.confirm:0123456789abcdef0123456789abcdef","private instructions");
    proposal.title="Solicitud de skill".into(); store.upsert_attention(&proposal).unwrap();
    let server=serve::start(Config{state_dir:dir,listen:"127.0.0.1:0".parse().unwrap()}).await.unwrap();
    let output=start_output(&server,&listener);
    let (mut socket,_)=tokio::time::timeout(Duration::from_secs(3),listener.accept()).await.unwrap().unwrap();
    let request=read_request(&mut socket).await;
    assert_eq!(request.split_once("\r\n\r\n").unwrap().1,"solicitud de skill");
    assert!(!request.contains("private instructions"));
    socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n").await.unwrap();
    output.stop().await; server.shutdown().await;
}

#[tokio::test]
async fn publishes_visible_pending_once_across_restart() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("state");
    init::init(&dir, &["127.0.0.1".into()], fixture_now()).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    store.upsert_attention(&item("needs_you", "a", "What now?")).unwrap();
    store.upsert_attention(&item("notice", "b", "Hidden")).unwrap();
    let start = || serve::start(Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() });
    let server = start().await.unwrap();
    let output = start_output(&server, &listener);
    let (mut socket, _) = tokio::time::timeout(Duration::from_secs(3), listener.accept()).await.expect("expected ntfy request").unwrap();
    let request = read_request(&mut socket).await;
    for value in ["post /nova-private http/1.1", "title: nova · homelab", "priority: high",
        "tags:", "click: nova://notifications", "what now?"] {
        assert!(request.contains(value), "missing {value}: {request}");
    }
    socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n").await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        while store.get_setting(&format!("ntfy.sent.1.needs_you.s{}", store.get_attention(1).unwrap().since)).unwrap().is_none() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.expect("delivery marker");
    output.stop().await; server.shutdown().await;
    let server = start().await.unwrap();
    let output = start_output(&server, &listener);
    assert!(tokio::time::timeout(Duration::from_millis(500), listener.accept()).await.is_err(), "duplicate or hidden notification");
    output.stop().await; server.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn legacy_sent_marker_prevents_republication() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let tmp = tempfile::tempdir().unwrap(); let dir = tmp.path().join("state");
    init::init(&dir, &["127.0.0.1".into()], fixture_now()).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    let mut question = item("needs_you", "legacy", "already sent");
    let (row, _) = store.upsert_attention(&question).unwrap();
    store.set_setting(&format!("ntfy.sent.{}", row.id), "1").unwrap();
    let server = serve::start(Config { state_dir: dir, listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
    let output = start_output(&server, &listener);
    assert_no_request(&listener, Duration::from_millis(500), "legacy sent item was published again").await;
    question.question_id = Some("new-question".into()); question.detail = Some("new question".into());
    store.upsert_attention(&question).unwrap();
    tokio::time::advance(Duration::from_secs(60)).await;
    let (mut socket, _) = listener.accept().await.unwrap();
    assert!(read_request(&mut socket).await.contains("new question"));
    socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n").await.unwrap();
    output.stop().await; server.shutdown().await;
}

#[tokio::test]
async fn old_pending_is_not_published() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let tmp = tempfile::tempdir().unwrap(); let dir = tmp.path().join("state");
    init::init(&dir, &["127.0.0.1".into()], fixture_now()).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    let mut old = item("needs_you", "old", "old question"); old.created_at -= 601;
    store.upsert_attention(&old).unwrap();
    let server = serve::start(Config { state_dir: dir, listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
    let output = start_output(&server, &listener);
    assert!(tokio::time::timeout(Duration::from_millis(500), listener.accept()).await.is_err(), "old item was published");
    output.stop().await; server.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn final_failure_defers_retry_and_publishes_other_items() {
    if std::env::var_os("NOVA_TEST_NTFY_DEFER_CHILD").is_none() {
        let output = Command::new(std::env::current_exe().unwrap()).args([
            "--exact",
            "services::notice_tests::final_failure_defers_retry_and_publishes_other_items",
            "--nocapture",
        ]).env("NOVA_TEST_NTFY_DEFER_CHILD", "1").output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{}\n{stderr}", String::from_utf8_lossy(&output.stdout));
        assert!(stderr.contains("ntfy publish: attention 1 failed after 7 attempts"), "missing final failure log: {stderr}");
        return;
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let tmp = tempfile::tempdir().unwrap(); let dir = tmp.path().join("state");
    init::init(&dir, &["127.0.0.1".into()], fixture_now()).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    let (row, _) = store.upsert_attention(&item("failed", "first", "first failure")).unwrap();
    let server = serve::start(Config { state_dir: dir, listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
    let output = start_output(&server, &listener);
    for attempt in 0..7 {
        let (mut socket, _) = listener.accept().await.unwrap();
        assert!(read_request(&mut socket).await.contains("first failure"));
        if attempt == 0 {
            let mut other = item("finished", "other", "other summary"); other.created_at -= 1;
            store.upsert_attention(&other).unwrap();
        }
        respond(&mut socket, b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\n\r\n").await;
        if attempt < 6 { tokio::time::advance(Duration::from_secs([1, 2, 5, 15, 30, 60][attempt])).await; }
    }
    assert!(store.get_setting(&format!("ntfy.sent.{}.failed.s{}", row.id, row.since)).unwrap().is_none());
    let (mut socket, _) = listener.accept().await.unwrap();
    assert!(read_request(&mut socket).await.contains("other summary"), "failed item restarted before other pending item");
    respond(&mut socket, b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n").await;
    let other = store.list_attention(true).unwrap().into_iter().find(|item| item.session == "other").unwrap();
    wait_for_marker(&store, &format!("ntfy.sent.{}.finished.s{}", other.id, other.since)).await;
    tokio::time::advance(Duration::from_secs(120)).await;
    assert_no_request(&listener, Duration::from_millis(100), "retry occurred before deferral expired").await;
    tokio::time::advance(Duration::from_secs(120)).await;
    let (mut socket, _) = listener.accept().await.unwrap();
    assert!(read_request(&mut socket).await.contains("first failure"));
    respond(&mut socket, b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n").await;
    wait_for_marker(&store, &format!("ntfy.sent.{}.failed.s{}", row.id, row.since)).await;
    assert!(store.get_setting(&format!("ntfy.sent.{}.failed.s{}", row.id, row.since)).unwrap().is_some());
    output.stop().await; server.shutdown().await;
}

#[tokio::test]
async fn failed_publish_retries_without_blocking_and_logs() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let tmp = tempfile::tempdir().unwrap(); let dir = tmp.path().join("state");
    init::init(&dir, &["127.0.0.1".into()], fixture_now()).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    let (row, _) = store.upsert_attention(&item("failed", "a", "failed summary")).unwrap();
    let server = serve::start(Config { state_dir: dir, listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
    let output = start_output(&server, &listener);
    for _ in 0..3 {
        let (mut socket, _) = tokio::time::timeout(Duration::from_secs(3), listener.accept()).await.unwrap().unwrap();
        let request = read_request(&mut socket).await;
        assert!(request.contains("priority: default")); assert!(request.contains("failed summary"));
        socket.write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\n\r\n").await.unwrap();
        assert!(store.get_attention(row.id).unwrap().resolved_at.is_none());
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    output.stop().await; server.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn resolved_item_is_not_retried() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("state");
    init::init(&dir, &["127.0.0.1".into()], fixture_now()).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap(); let (row, _) = store.upsert_attention(&item("finished", "a", "summary")).unwrap();
    let server = serve::start(Config { state_dir: dir, listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
    let output = start_output(&server, &listener);
    let (mut socket, _) = tokio::time::timeout(Duration::from_secs(3), listener.accept()).await.unwrap().unwrap();
    let request = read_request(&mut socket).await;
    assert!(request.contains("priority: default") && request.contains("summary"));
    store.resolve_attention(row.id, "resolved", 2).unwrap();
    respond(&mut socket, b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\n\r\n").await;
    tokio::time::advance(Duration::from_secs(2)).await;
    assert_no_request(&listener, Duration::from_millis(100), "resolved item was retried").await;
    assert!(store.get_setting(&format!("ntfy.sent.{}.finished.s{}", row.id, row.since)).unwrap().is_none());
    output.stop().await; server.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn events_publish_once_in_sequence() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("state");
    init::init(&dir, &["127.0.0.1".into()], fixture_now()).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    let (question, _) = store.upsert_attention(&item("needs_you", "session", "first question")).unwrap();
    let server = serve::start(Config { state_dir: dir, listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
    let output = start_output(&server, &listener);
    let (mut socket, _) = listener.accept().await.unwrap(); assert!(read_request(&mut socket).await.contains("first question"));
    store.resolve_attention(question.id, "answered", question.since + 1).unwrap();
    let (terminal, _) = store.upsert_attention(&item("finished", "session", "terminal summary")).unwrap();
    tokio::time::advance(Duration::from_secs(1)).await;
    assert_no_request(&listener, Duration::from_millis(100), "parallel request before first response").await;
    respond(&mut socket, b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n").await;
    let (mut socket, _) = listener.accept().await.unwrap(); assert!(read_request(&mut socket).await.contains("terminal summary"));
    respond(&mut socket, b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n").await;
    wait_for_marker(&store, &format!("ntfy.sent.{}.finished.s{}", terminal.id, terminal.since)).await;
    assert!(store.get_setting(&format!("ntfy.sent.{}.finished.s{}", terminal.id, terminal.since)).unwrap().is_some());
    tokio::time::advance(Duration::from_secs(60)).await;
    assert_no_request(&listener, Duration::from_millis(100), "duplicate event").await;
    output.stop().await; server.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn enrichment_waits_then_uses_summary_or_fallback() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("state");
    init::init(&dir, &["127.0.0.1".into()], fixture_now()).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    let mut pending = item("finished", "one", "Session terminó"); store.upsert_attention(&pending).unwrap();
    let server = serve::start(Config { state_dir: dir, listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
    let output = start_output(&server, &listener);
    for _ in 0..20 { tokio::task::yield_now().await; }
    tokio::time::advance(Duration::from_secs(7)).await;
    pending.detail = Some("enriched summary".into()); store.upsert_attention(&pending).unwrap();
    tokio::time::advance(Duration::from_millis(200)).await;
    let (mut socket, _) = listener.accept().await.unwrap(); assert!(read_request(&mut socket).await.contains("enriched summary"));
    socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n").await.unwrap();
    let fallback = item("failed", "two", "Session falló"); store.upsert_attention(&fallback).unwrap();
    for _ in 0..20 { tokio::task::yield_now().await; }
    tokio::time::advance(Duration::from_secs(60)).await;
    for _ in 0..20 { tokio::task::yield_now().await; }
    tokio::time::advance(Duration::from_secs(9)).await;
    let (mut socket, _) = listener.accept().await.unwrap(); assert!(read_request(&mut socket).await.contains("session falló"));
    socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n").await.unwrap();
    output.stop().await; server.shutdown().await;
}

#[tokio::test]
async fn exact_notice_wire_format_for_question_failure_and_completion() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    for (kind, priority, tags) in [("needs_you", "high", "question"),
        ("failed", "default", "x"), ("finished", "default", "white_check_mark")] {
        let dir = tmp.path().join(kind);
        init::init(&dir, &["127.0.0.1".into()], fixture_now()).unwrap();
        let store = Store::open(dir.join("core.db")).unwrap();
        let detail = "á".repeat(301);
        store.upsert_attention(&item(kind, kind, &detail)).unwrap();
        let server = serve::start(Config { state_dir: dir, listen: "127.0.0.1:0".parse().unwrap() })
            .await.unwrap();
        let output = start_output(&server, &listener);
        let (mut socket, _) = tokio::time::timeout(Duration::from_secs(3), listener.accept())
            .await.unwrap().unwrap();
        let request = read_request(&mut socket).await;
        let (headers, body) = request.split_once("\r\n\r\n").unwrap();
        assert!(headers.lines().any(|line| line == "title: nova · homelab"));
        assert!(headers.lines().any(|line| line == format!("priority: {priority}")));
        assert!(headers.lines().any(|line| line == format!("tags: {tags}")));
        assert_eq!(body, "á".repeat(300));
        respond(&mut socket, b"HTTP/1.1 200 OK\r\n\r\n").await;
        output.stop().await; server.shutdown().await;
    }
}
