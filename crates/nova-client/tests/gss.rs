#![cfg(unix)]
use nova_client::gss::{Answer, GssClient};
use serde_json::{json, Value};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::UnixListener,
    time::{timeout, Duration},
};

#[tokio::test]
async fn relay_round_trip() {
    timeout(Duration::from_secs(20), async {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("server.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let (r, mut w) = socket.into_split();
            let mut lines = BufReader::new(r).lines();
            while let Some(line) = lines.next_line().await.unwrap() {
                let m: Value = serde_json::from_str(&line).unwrap();
                let reply = match m["type"].as_str().unwrap() {
                    "hello" => { assert_eq!(m, json!({"type":"hello","version":1})); json!({"type":"hello","version":1}) },
                    "list" => json!({"type":"sessions","sessions":[{"id":"s","title":"t","cwd":"/tmp","state":"idle","since":1}]}),
                    "open" => json!({"type":"opened","id":m["id"],"session":"s"}),
                    "attach" => json!({"type":"snapshot","session":"s","messages":[],"state":{},"questions":[]}),
                    "request" if m["command"]["type"] == "bad" => json!({"type":"error","id":m["id"],"message":"bad command"}),
                    "request" => json!({"type":"response","id":m["id"],"record":{"ok":true}}),
                    "answer" => { assert_eq!(m["confirmed"], true); json!({"type":"resolved","session":"s","id":m["id"]}) },
                    "close" => json!({"type":"detached","session":"s"}),
                    _ => panic!("unexpected {m}"),
                };
                w.write_all(format!("{reply}\n").as_bytes()).await.unwrap();
                if m["type"] == "attach" { w.write_all(b"{\"type\":\"event\",\"session\":\"s\",\"record\":{}}\n").await.unwrap(); }
            }
        });
        let client = GssClient::connect(Some(path)).await.unwrap();
        let mut events = client.subscribe();
        assert_eq!(client.list().await.unwrap()[0].id, "s");
        assert_eq!(client.open("/tmp").await.unwrap(), "s");
        assert_eq!(client.attach("s").await.unwrap().messages, Vec::<Value>::new());
        loop { if events.recv().await.unwrap()["type"] == "event" { break; } }
        assert_eq!(client.request("s", json!({"type":"ok"})).await.unwrap(), json!({"ok":true}));
        assert!(client.request("s", json!({"type":"bad"})).await.unwrap_err().to_string().contains("bad command"));
        client.answer("s", "q", Answer::Confirmed(true)).await.unwrap();
        client.close("s").await.unwrap();
        drop(client);
        server.await.unwrap();
    }).await.unwrap();
}

#[tokio::test]
async fn starts_once_and_retries_until_listener_exists() {
    timeout(Duration::from_secs(20), async {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("server.sock");
        let server_path = path.clone();
        let client = GssClient::connect_with_start(Some(path), move || async move {
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(250)).await;
                let listener = UnixListener::bind(server_path).unwrap();
                let (mut socket, _) = listener.accept().await.unwrap();
                socket
                    .write_all(b"{\"type\":\"hello\",\"version\":1}\n")
                    .await
                    .unwrap();
                tokio::time::sleep(Duration::from_secs(1)).await;
            });
            Ok(())
        })
        .await
        .unwrap();
        drop(client);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn rejects_bad_hello() {
    timeout(Duration::from_secs(20), async {
        for reply in [
            json!({"type":"hello","version":2}),
            json!({"type":"refused","reason":"busy"}),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("server.sock");
            let listener = UnixListener::bind(&path).unwrap();
            let server = tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                socket
                    .write_all(format!("{reply}\n").as_bytes())
                    .await
                    .unwrap();
            });
            assert!(GssClient::connect(Some(path)).await.is_err());
            server.await.unwrap();
        }
    })
    .await
    .unwrap();
}
