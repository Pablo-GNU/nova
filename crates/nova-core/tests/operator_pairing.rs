#![cfg(unix)]
use nova_core::daemon::{
    init,
    serve::{self, Config},
};
use nova_pair::{Announcement, Announcer, App, ClientInfo, PairingClient, State};
use serde_json::{json, Value};
use std::{
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

#[tokio::test(flavor = "multi_thread")]
async fn shutdown_cancels_inflight_add() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("core");
        init::init(&dir, &["127.0.0.1".into()], 1).unwrap();
        let server = serve::start(Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut operator = tokio::net::UnixStream::connect(dir.join("operator.sock")).await.unwrap();
        operator.write_all(format!("{}\n", json!({"id":1,"op":"node.add","address":listener.local_addr().unwrap().to_string()})).as_bytes()).await.unwrap();
        let (_peer, _) = listener.accept().await.unwrap();
        tokio::time::timeout(Duration::from_secs(1), server.shutdown()).await.expect("shutdown must cancel pairing");
        let mut response = Vec::new();
        operator.read_to_end(&mut response).await.unwrap();
        assert!(response.is_empty(), "partial response: {response:?}");
        let store = nova_core::storage::Store::open(dir.join("core.db")).unwrap();
        assert!(store.list_pending(0).unwrap().is_empty());
    }).await.unwrap();
}

#[tokio::test]
async fn long_operator_path_is_diagnostic() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("x".repeat(100));
        init::init(&dir, &["127.0.0.1".into()], 1).unwrap();
        let error = match serve::start(Config {
            state_dir: dir.clone(),
            listen: "127.0.0.1:0".parse().unwrap(),
        })
        .await
        {
            Ok(_) => panic!("long socket path accepted"),
            Err(e) => e.to_string(),
        };
        let max = if cfg!(any(target_os = "linux", target_os = "android")) {
            108 - 1
        } else {
            104 - 1
        };
        assert_eq!(
            error,
            format!(
                "operator socket path too long: {} (max {max} bytes)",
                dir.join("operator.sock").display()
            )
        );
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn shutdown_preserves_replacement_operator_sockets() {
    let tmp = tempfile::tempdir().unwrap(); let dir = tmp.path().join("core");
    init::init(&dir, &["127.0.0.1".into()], 1).unwrap();
    let server = serve::start(Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
    let paths = [dir.join("operator.sock"), dir.join("brain/ipc/operator.sock")];
    let mut listeners = Vec::new();
    for (index, path) in paths.iter().enumerate() {
        std::fs::rename(path, dir.join(format!("old-{index}.sock"))).unwrap();
        listeners.push(std::os::unix::net::UnixListener::bind(path).unwrap());
    }
    tokio::time::timeout(Duration::from_secs(10), server.shutdown()).await.unwrap();
    for path in &paths { assert!(std::os::unix::net::UnixStream::connect(path).is_ok(), "replacement removed"); }
    drop(listeners);
}

#[tokio::test]
async fn stale_socket_is_replaced_and_live_socket_refused() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("core");
        init::init(&dir, &["127.0.0.1".into()], 1).unwrap();
        let path = dir.join("operator.sock");
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let config = || Config {
            state_dir: dir.clone(),
            listen: "127.0.0.1:0".parse().unwrap(),
        };
        let error = match serve::start(config()).await {
            Ok(_) => panic!("live listener accepted"),
            Err(e) => e,
        };
        assert_eq!(error.to_string(), "operator socket is in use");
        drop(listener);
        let server = serve::start(config()).await.unwrap();
        let mut stream = tokio::net::UnixStream::connect(&path).await.unwrap();
        stream
            .write_all(b"{\"id\":1,\"op\":\"node.list\"}\n")
            .await
            .unwrap();
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).await.unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&line).unwrap(),
            json!({"id":1,"ok":true,"nodes":[]})
        );
        server.shutdown().await;
    })
    .await
    .unwrap();
}

async fn op(dir: &std::path::Path, command: Value) -> Value {
    let mut socket = tokio::net::UnixStream::connect(dir.join("operator.sock")).await.unwrap();
    socket.write_all(format!("{command}\n").as_bytes()).await.unwrap();
    let mut line = String::new();
    BufReader::new(socket).read_line(&mut line).await.unwrap();
    serde_json::from_str(&line).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn operator_multiple_pending_repeat_and_reverse_approval() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
    init::init(&dir, &["127.0.0.1".into()], now).unwrap();
    let server = serve::start(Config { state_dir: dir.clone(),
        listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
    let a = PairingClient::open(&tmp.path().join("a"), App::Client,
        ClientInfo { name: "Alpha".into(), os: "linux".into(), user: "user".into() }).unwrap();
    let b = PairingClient::open(&tmp.path().join("b"), App::Client,
        ClientInfo { name: "Bravo".into(), os: "linux".into(), user: "user".into() }).unwrap();
    let al = a.start(Arc::new(Noop), "127.0.0.1:0".parse().unwrap()).await.unwrap();
    let bl = b.start(Arc::new(Noop), "127.0.0.1:0".parse().unwrap()).await.unwrap();
    let add_a = json!({"id":1,"op":"node.add","address":al.endpoint.to_string()});
    let first = op(&dir, add_a.clone()).await;
    assert_eq!(first["ok"], true, "{first}");
    let added = op(&dir, json!({"id":2,"op":"node.add","address":bl.endpoint.to_string()})).await;
    assert_eq!(added["ok"], true, "{added}");
    let repeated = op(&dir, add_a).await;
    assert_eq!(repeated["pending_node"], first["pending_node"]);
    let denied = op(&dir, json!({"id":3,"op":"node.approve","node_id":"alpha",
        "fingerprint":"0".repeat(96)})).await;
    assert_eq!(denied["ok"], false, "{denied}");
    let repeated = op(&dir, json!({"id":4,"op":"node.add","address":al.endpoint.to_string()})).await;
    assert_eq!(repeated["ok"], true, "{repeated}");
    for (id, fingerprint) in [("bravo", b.fingerprint()), ("alpha", a.fingerprint())] {
        let result = op(&dir, json!({"id":5,"op":"node.approve","node_id":id,
            "fingerprint":fingerprint})).await;
        assert_eq!(result["ok"], true, "{result}");
    }
    al.wait().await;
    bl.wait().await;
    assert_eq!(a.state(), State::Bound);
    assert_eq!(b.state(), State::Bound);
    server.shutdown().await;
}

struct Noop;
impl Announcer for Noop {
    fn announce(&self, _: &Announcement) -> std::io::Result<()> {
        Ok(())
    }
    fn withdraw(&self) {}
}

#[tokio::test(flavor = "multi_thread")]
async fn operator_add_approve_and_refuse_changed_fingerprint() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("core");
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        init::init(&dir, &["127.0.0.1".into()], now).unwrap();
        let server = serve::start(Config {
            state_dir: dir.clone(),
            listen: "127.0.0.1:0".parse().unwrap(),
        })
        .await
        .unwrap();
        let client = PairingClient::open(
            &tmp.path().join("client"),
            App::Client,
            ClientInfo {
                name: "Desk".into(),
                os: "linux".into(),
                user: "user".into(),
            },
        )
        .unwrap();
        let listening = client
            .start(Arc::new(Noop), "127.0.0.1:0".parse().unwrap())
            .await
            .unwrap();
        let stream = tokio::net::UnixStream::connect(dir.join("operator.sock"))
            .await
            .unwrap();
        let (reader, mut writer) = stream.into_split();
        let mut reader = BufReader::new(reader).lines();
        async fn request(
            writer: &mut tokio::net::unix::OwnedWriteHalf,
            reader: &mut tokio::io::Lines<BufReader<tokio::net::unix::OwnedReadHalf>>,
            req: Value,
        ) -> Value {
            writer
                .write_all(format!("{req}\n").as_bytes())
                .await
                .unwrap();
            serde_json::from_str(&reader.next_line().await.unwrap().unwrap()).unwrap()
        }
        let added = request(
            &mut writer,
            &mut reader,
            json!({"id":1,"op":"node.add","address":listening.endpoint.to_string()}),
        )
        .await;
        assert_eq!(added["ok"], true, "{added}");
        let pending = &added["pending_node"];
        assert_eq!(
            (
                &pending["id"],
                &pending["name"],
                &pending["address"],
                &pending["os"],
                &pending["user"],
                &pending["fingerprint"]
            ),
            (
                &json!("desk"),
                &json!("Desk"),
                &json!("127.0.0.1"),
                &json!("linux"),
                &json!("user"),
                &json!(client.fingerprint())
            )
        );
        let refused = request(
            &mut writer,
            &mut reader,
            json!({"id":2,"op":"node.approve","node_id":"desk","fingerprint":"0".repeat(96)}),
        )
        .await;
        assert_eq!(
            refused["error"]["message"],
            "pending fingerprint for desk changed; review it again"
        );
        let empty = request(&mut writer, &mut reader, json!({"id":3,"op":"node.list"})).await;
        assert_eq!(empty["nodes"], json!([]));
        assert_eq!(client.state(), State::Announcing);
        let approved = request(
            &mut writer,
            &mut reader,
            json!({"id":4,"op":"node.approve","node_id":"desk","fingerprint":client.fingerprint()}),
        )
        .await;
        assert_eq!(approved["node"], json!({"id":"desk","role":"node"}));
        listening.wait().await;
        assert_eq!(client.state(), State::Bound);
        let listed = request(&mut writer, &mut reader, json!({"id":5,"op":"node.list"})).await;
        assert_eq!(listed["nodes"][0]["id"], "desk");
        server.shutdown().await;
    })
    .await
    .unwrap();
}
