use nova_core::{daemon::{init, serve::{self, Config}}, storage::{Attention, Store}};
use std::{process::Command, time::Duration};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn item(kind: &str, session: &str, detail: &str) -> Attention {
    Attention { id: 0, node: "homelab".into(), session: session.into(), kind: kind.into(), title: "Session".into(), cwd: "/".into(), detail: Some(detail.into()), question_id: None, options: None, since: 1, created_at: 1, updated_at: 1, resolved_at: None, resolution: None }
}

#[tokio::test]
async fn publishes_visible_pending_once_across_restart() {
    if std::env::var_os("NOVA_TEST_NTFY_CHILD").is_none() {
        let output = Command::new(std::env::current_exe().unwrap()).args(["--exact", "publishes_visible_pending_once_across_restart", "--nocapture"]).env("NOVA_TEST_NTFY_CHILD", "1").output().unwrap();
        assert!(output.status.success(), "{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
        return;
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    std::env::set_var("NOVA_NTFY_URL", format!("http://{}", listener.local_addr().unwrap()));
    std::env::set_var("NOVA_NTFY_TOPIC", "nova-private");
    std::env::set_var("NOVA_NTFY_TOKEN", "test-token");
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("state");
    init::init(&dir, &["127.0.0.1".into()], 1).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    store.upsert_attention(&item("needs_you", "a", "What now?")).unwrap();
    store.upsert_attention(&item("notice", "b", "Hidden")).unwrap();
    let start = || serve::start(Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() });
    let server = start().await.unwrap();
    let (mut socket, _) = tokio::time::timeout(Duration::from_secs(3), listener.accept()).await.expect("expected ntfy request").unwrap();
    let mut bytes = vec![0; 4096];
    let size = socket.read(&mut bytes).await.unwrap();
    let request = String::from_utf8_lossy(&bytes[..size]).to_lowercase();
    for value in ["post /nova-private http/1.1", "authorization: bearer test-token", "title: nova · homelab", "priority: high", "tags:", "click: nova://notifications", "what now?"] { assert!(request.contains(value), "missing {value}: {request}"); }
    socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n").await.unwrap();
    tokio::time::sleep(Duration::from_millis(150)).await;
    server.shutdown().await;
    let server = start().await.unwrap();
    assert!(tokio::time::timeout(Duration::from_millis(500), listener.accept()).await.is_err(), "duplicate or hidden notification");
    server.shutdown().await;
}

#[tokio::test]
async fn failed_publish_retries_without_blocking_and_logs() {
    if std::env::var_os("NOVA_TEST_NTFY_RETRY_CHILD").is_none() {
        let output = Command::new(std::env::current_exe().unwrap()).args(["--exact", "failed_publish_retries_without_blocking_and_logs", "--nocapture"]).env("NOVA_TEST_NTFY_RETRY_CHILD", "1").output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{}\n{stderr}", String::from_utf8_lossy(&output.stdout));
        assert!(stderr.contains("ntfy publish: attention 1 failed after 3 attempts"), "{stderr}");
        assert!(!stderr.contains("private-test-token"));
        return;
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    std::env::set_var("NOVA_NTFY_URL", format!("http://{}", listener.local_addr().unwrap()));
    std::env::set_var("NOVA_NTFY_TOPIC", "nova-private");
    std::env::set_var("NOVA_NTFY_TOKEN", "private-test-token");
    let tmp = tempfile::tempdir().unwrap(); let dir = tmp.path().join("state");
    init::init(&dir, &["127.0.0.1".into()], 1).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    let (row, _) = store.upsert_attention(&item("failed", "a", "failed summary")).unwrap();
    let server = serve::start(Config { state_dir: dir, listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
    for _ in 0..3 {
        let (mut socket, _) = tokio::time::timeout(Duration::from_secs(3), listener.accept()).await.unwrap().unwrap();
        let mut bytes = vec![0; 4096]; let size = socket.read(&mut bytes).await.unwrap();
        let request = String::from_utf8_lossy(&bytes[..size]).to_lowercase();
        assert!(request.contains("priority: default")); assert!(request.contains("failed summary"));
        socket.write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\n\r\n").await.unwrap();
        assert!(store.get_attention(row.id).unwrap().resolved_at.is_none());
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    server.shutdown().await;
}

#[tokio::test]
async fn resolved_item_is_not_retried() {
    if std::env::var_os("NOVA_TEST_NTFY_RESOLVED_CHILD").is_none() {
        let output = Command::new(std::env::current_exe().unwrap()).args(["--exact", "resolved_item_is_not_retried", "--nocapture"]).env("NOVA_TEST_NTFY_RESOLVED_CHILD", "1").output().unwrap();
        assert!(output.status.success(), "{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr)); return;
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    std::env::set_var("NOVA_NTFY_URL", format!("http://{}", listener.local_addr().unwrap()));
    std::env::set_var("NOVA_NTFY_TOPIC", "nova-private"); std::env::set_var("NOVA_NTFY_TOKEN", "test-token");
    let tmp = tempfile::tempdir().unwrap(); let dir = tmp.path().join("state"); init::init(&dir, &["127.0.0.1".into()], 1).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap(); let (row, _) = store.upsert_attention(&item("finished", "a", "summary")).unwrap();
    let server = serve::start(Config { state_dir: dir, listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
    let (mut socket, _) = tokio::time::timeout(Duration::from_secs(3), listener.accept()).await.unwrap().unwrap();
    let mut bytes = vec![0; 4096]; let size = socket.read(&mut bytes).await.unwrap(); let request = String::from_utf8_lossy(&bytes[..size]).to_lowercase();
    assert!(request.contains("priority: default") && request.contains("summary"));
    store.resolve_attention(row.id, "resolved", 2).unwrap();
    socket.write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\n\r\n").await.unwrap();
    assert!(tokio::time::timeout(Duration::from_millis(700), listener.accept()).await.is_err()); server.shutdown().await;
}

#[tokio::test]
async fn unconfigured_does_not_publish() {
    if std::env::var_os("NOVA_TEST_NTFY_OFF_CHILD").is_none() {
        let output = Command::new(std::env::current_exe().unwrap()).args(["--exact", "unconfigured_does_not_publish", "--nocapture"]).env("NOVA_TEST_NTFY_OFF_CHILD", "1").env_remove("NOVA_NTFY_URL").env_remove("NOVA_NTFY_TOPIC").env_remove("NOVA_NTFY_TOKEN").output().unwrap();
        assert!(output.status.success(), "{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr)); return;
    }
    let tmp = tempfile::tempdir().unwrap(); let dir = tmp.path().join("state");
    init::init(&dir, &["127.0.0.1".into()], 1).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap(); store.upsert_attention(&item("needs_you", "a", "question")).unwrap();
    let server = serve::start(Config { state_dir: dir, listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(store.get_setting("ntfy.sent.1").unwrap().is_none());
    server.shutdown().await;
}
