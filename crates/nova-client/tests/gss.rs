#![cfg(unix)]
use nova_client::{gss::{Answer, AnswerOutcome, GssClient}, Handler};
use nova_proto::{Envelope, ErrorCode, Message, SessionList, SessionRead};
use serde_json::{json, Value};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::UnixListener,
    sync::mpsc,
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
        assert_eq!(client.answer("s", "q", Answer::Confirmed(true)).await.unwrap(), AnswerOutcome::Resolved);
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
        let starts = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = starts.clone();
        let client = GssClient::connect_with_start(Some(path), move || async move {
            count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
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
        assert_eq!(starts.load(std::sync::atomic::Ordering::SeqCst), 1);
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

#[tokio::test]
async fn attach_waits_beyond_thirty_seconds() {
    let (_dir, client, mut lines, mut w) = fake().await;
    tokio::time::pause();
    let server = async {
        let req: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(req["type"], "attach");
        tokio::time::sleep(Duration::from_secs(31)).await;
        w.write_all(b"{\"type\":\"snapshot\",\"session\":\"s\",\"messages\":[],\"state\":\"idle\",\"questions\":[]}\n").await.unwrap();
    };
    let (result, ()) = tokio::join!(client.attach("s"), server);
    assert!(result.is_ok(), "{result:?}");
}

async fn fake() -> (
    tempfile::TempDir,
    GssClient,
    tokio::io::Lines<BufReader<tokio::net::unix::OwnedReadHalf>>,
    tokio::net::unix::OwnedWriteHalf,
) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("server.sock");
    let listener = UnixListener::bind(&path).unwrap();
    let (client, accepted) = tokio::join!(GssClient::connect(Some(path)), async {
        let (socket, _) = listener.accept().await.unwrap();
        let (r, mut w) = socket.into_split();
        let mut lines = BufReader::new(r).lines();
        assert_eq!(
            serde_json::from_str::<Value>(&lines.next_line().await.unwrap().unwrap()).unwrap()
                ["type"],
            "hello"
        );
        w.write_all(b"{\"type\":\"hello\",\"version\":1}\n")
            .await
            .unwrap();
        (lines, w)
    });
    let (lines, w) = accepted;
    (dir, client.unwrap(), lines, w)
}

#[tokio::test]
async fn burst_does_not_consume_reply() {
    timeout(Duration::from_secs(20), async {
        let (_dir, client, mut lines, mut w) = fake().await;
        let mut events = client.subscribe();
        let server = async {
            let req: Value =
                serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            let event = "{\"type\":\"event\",\"session\":\"s\",\"record\":{}}\n".repeat(400);
            w.write_all(event.as_bytes()).await.unwrap();
            w.write_all(
                format!(
                    "{}\n",
                    json!({"type":"response","id":req["id"],"record":{"ok":true}})
                )
                .as_bytes(),
            )
            .await
            .unwrap();
            tokio::time::sleep(Duration::from_millis(100)).await;
        };
        let (reply, ()) = tokio::join!(client.request("s", json!({"type":"test"})), server);
        assert_eq!(reply.unwrap(), json!({"ok":true}));
        assert!(matches!(
            events.recv().await,
            Err(tokio::sync::broadcast::error::RecvError::Lagged(_))
        ));
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn eof_fails_all_waiters_and_future_calls() {
    timeout(Duration::from_secs(20), async {
        let (_dir, client, mut lines, w) = fake().await;
        let server = async {
            for _ in 0..2 {
                lines.next_line().await.unwrap().unwrap();
            }
            drop(w);
        };
        let (a, b, ()) = tokio::join!(
            client.request("s", json!({"type":"a"})),
            client.request("s", json!({"type":"b"})),
            server
        );
        for result in [a, b] {
            assert!(result
                .unwrap_err()
                .to_string()
                .contains("server connection closed: EOF"));
        }
        assert!(client
            .list()
            .await
            .unwrap_err()
            .to_string()
            .contains("closed"));
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn answer_outcomes_and_variants() {
    timeout(Duration::from_secs(20), async {
        let (_dir, client, mut lines, mut w) = fake().await;
        let server = async {
            for expected in [
                json!({"confirmed":false}),
                json!({"value":"yes"}),
                json!({"cancelled":true}),
            ] {
                let v: Value =
                    serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
                for (key, val) in expected.as_object().unwrap() {
                    assert_eq!(&v[key], val);
                }
                w.write_all(
                    format!(
                        "{}\n",
                        json!({"type":"resolved","session":"s","id":v["id"]})
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
            }
            lines.next_line().await.unwrap().unwrap();
            tokio::time::sleep(Duration::from_secs(10)).await;
        };
        let calls = async {
            for (id, answer) in [
                ("a", Answer::Confirmed(false)),
                ("b", Answer::Value("yes".into())),
                ("c", Answer::Cancelled),
            ] {
                assert_eq!(
                    client.answer("s", id, answer).await.unwrap(),
                    AnswerOutcome::Resolved
                );
            }
            tokio::time::pause();
            let result = client.answer("s", "d", Answer::Cancelled).await.unwrap();
            assert_eq!(result, AnswerOutcome::Unconfirmed);
            tokio::time::resume();
        };
        tokio::select! { _ = calls => (), _ = server => panic!("server ended early") }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn line_size_limit_accepts_boundary_and_closes_on_excess() {
    timeout(Duration::from_secs(20), async {
        let (_dir, client, mut lines, mut w) = fake().await;
        let server = async {
            for extra in 0..=1 {
                let req: Value =
                    serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
                let prefix = format!("{{\"type\":\"response\",\"id\":{},\"record\":\"", req["id"]);
                let suffix = "\"}";
                let len = 8 * 1024 * 1024 + extra;
                let line = format!(
                    "{}{}{}\n",
                    prefix,
                    "x".repeat(len - prefix.len() - suffix.len()),
                    suffix
                );
                w.write_all(line.as_bytes()).await.unwrap();
            }
        };
        let calls = async {
            assert!(
                client
                    .request("s", json!({}))
                    .await
                    .unwrap()
                    .as_str()
                    .unwrap()
                    .len()
                    > 8_000_000
            );
            assert!(client
                .request("s", json!({}))
                .await
                .unwrap_err()
                .to_string()
                .contains("server connection closed: invalid or oversized server line"));
        };
        tokio::join!(server, calls);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn stale_reattach_does_not_block_list_or_waiting_session() {
    timeout(Duration::from_secs(10), async {
        let dir = tempfile::tempdir().unwrap();
        let listener = UnixListener::bind(dir.path().join("server.sock")).unwrap();
        std::env::set_var("GENTLE_SHELL_SERVER_DIR", dir.path());
        let (drop_tx, mut drop_rx) = tokio::sync::mpsc::channel::<()>(1);
        let (dropped_tx, mut dropped_rx) = mpsc::channel::<()>(1);
        let server = tokio::spawn(async move {
            for generation in 0..3 {
                let (socket, _) = listener.accept().await.unwrap();
                let (r, mut w) = socket.into_split();
                let mut lines = BufReader::new(r).lines();
                let mut stale_attempts = 0;
                let mut list_attempts = 0;
                loop {
                    tokio::select! {
                        _ = drop_rx.recv(), if generation < 2 => { drop(w); dropped_tx.send(()).await.unwrap(); break; }
                        line = lines.next_line() => {
                            let Some(line) = line.unwrap() else { break };
                            let m: Value = serde_json::from_str(&line).unwrap();
                            let reply = match m["type"].as_str().unwrap() {
                                "hello" => json!({"type":"hello","version":1}),
                                "attach" if generation > 0 && m["session"] == "stale" && (generation == 2 || stale_attempts < 2) => { stale_attempts += 1; json!({"type":"error","session":"stale","message":"there is no such session"}) },
                                "attach" => { assert!(m["session"] == "valid" || m["session"] == "stale"); json!({"type":"snapshot","session":m["session"],"messages":[],"state":"waiting","questions":[{"type":"extension_ui_request","method":"select","id":"q","title":"Choose","options":["one","two","three"]}]}) },
                                "list" => { list_attempts += 1; if generation == 2 && list_attempts == 3 { json!({"type":"error","message":"there is no such session"}) } else { json!({"type":"sessions","sessions":[{"id":"valid","title":"t","cwd":"/tmp","state":"waiting","since":1}]}) } },
                                _ => panic!("unexpected {m}"),
                            };
                            w.write_all(format!("{reply}\n").as_bytes()).await.unwrap();
                        }
                    }
                }
            }
        });
        let (tx, mut rx) = mpsc::channel(4);
        let handler = Handler::new("node", tx);
        macro_rules! call { ($m:expr) => {{ handler.handle(Envelope::new("id", "node", None, $m)).await; rx.recv().await.unwrap().message }}; }
        let read = |s: &str| Message::SessionRead(SessionRead { session:s.into(), since_seq:None, max:None });
        for id in ["stale", "valid"] {
            assert!(matches!(call!(read(id)), Message::SessionReadResult(_)));
        }
        drop_tx.send(()).await.unwrap();
        dropped_rx.recv().await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        match call!(read("valid")) {
            Message::SessionReadResult(r) => {
                assert_eq!(r.questions, vec![json!({"type":"extension_ui_request","method":"select","id":"q","title":"Choose","options":["one","two","three"]})]);
                assert!(r.records.iter().any(|r| r.record["type"] == "nova_reattached"));
            },
            m => panic!("{m:?}"),
        }
        match call!(read("stale")) {
            Message::Error(e) => { assert_eq!(e.code, ErrorCode::NotFound); assert_eq!(e.message, "there is no such session"); },
            m => panic!("{m:?}"),
        }
        assert!(matches!(call!(read("stale")), Message::SessionReadResult(_)));
        drop_tx.send(()).await.unwrap();
        dropped_rx.recv().await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(matches!(call!(Message::SessionList(SessionList {})), Message::SessionListResult(r) if r.sessions.len() == 1 && r.sessions[0].id == "valid"));
        match call!(read("valid")) {
            Message::SessionReadResult(r) => {
                assert_eq!(r.questions, vec![json!({"type":"extension_ui_request","method":"select","id":"q","title":"Choose","options":["one","two","three"]})]);
                assert_eq!(r.records.iter().filter(|r| r.record["type"] == "nova_reattached").count(), 2);
            },
            m => panic!("{m:?}"),
        }
        match call!(Message::SessionList(SessionList {})) {
            Message::Error(e) => { assert_eq!(e.code, ErrorCode::Internal); assert_eq!(e.message, "there is no such session"); },
            m => panic!("{m:?}"),
        }
        server.abort();
        std::env::remove_var("GENTLE_SHELL_SERVER_DIR");
    }).await.unwrap();
}
