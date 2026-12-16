#![cfg(unix)]
use nova_client::Handler;
use nova_proto::{Envelope, Message, SessionOpen, SessionRead};
use serde_json::{json, Value};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::UnixListener,
    sync::mpsc,
    time::{timeout, Duration},
};

#[tokio::test]
async fn background_attach_reconnects_once_and_completes_open() {
    timeout(Duration::from_secs(10), async {
        let dir = tempfile::tempdir().unwrap();
        let listener = UnixListener::bind(dir.path().join("server.sock")).unwrap();
        std::env::set_var("GENTLE_SHELL_SERVER_DIR", dir.path());
        let (commands_tx, mut commands_rx) = mpsc::channel(4);
        let server = tokio::spawn(async move {
            for generation in 0..2 {
                let (socket, _) = listener.accept().await.unwrap();
                let (r, mut w) = socket.into_split();
                let mut lines = BufReader::new(r).lines();
                while let Some(line) = lines.next_line().await.unwrap() {
                    let m: Value = serde_json::from_str(&line).unwrap();
                    if m["type"] == "attach" && generation == 0 { break; }
                    let reply = match m["type"].as_str().unwrap() {
                        "hello" => json!({"type":"hello","version":1}),
                        "open" => json!({"type":"opened","id":m["id"],"session":"s"}),
                        "attach" => json!({"type":"snapshot","session":"s","messages":[],"state":"idle","questions":[]}),
                        "request" => { commands_tx.send(m["command"]["type"].clone()).await.unwrap(); json!({"type":"response","id":m["id"],"record":{"success":true}}) },
                        "list" => json!({"type":"sessions","sessions":[]}),
                        _ => panic!("unexpected {m}"),
                    };
                    w.write_all(format!("{reply}\n").as_bytes()).await.unwrap();
                }
            }
        });
        let (tx, mut rx) = mpsc::channel(4);
        let handler = Handler::new("node", tx);
        handler.handle(Envelope::new("id", "node", None, Message::SessionOpen(SessionOpen { cwd:"/tmp".into(), title:Some("title".into()), prompt:Some("prompt".into()) }))).await;
        assert!(matches!(rx.recv().await.unwrap().message, Message::SessionOpenResult(_)));
        assert_eq!(commands_rx.recv().await.unwrap(), json!("set_session_name"));
        assert_eq!(commands_rx.recv().await.unwrap(), json!("prompt"));
        handler.handle(Envelope::new("id", "node", None, Message::SessionRead(SessionRead { session:"s".into(), since_seq:None, max:None }))).await;
        match rx.recv().await.unwrap().message { Message::SessionReadResult(r) => assert!(!r.records.iter().any(|v| v.record["type"] == "nova_error")), m => panic!("{m:?}") }
        server.abort();
        std::env::remove_var("GENTLE_SHELL_SERVER_DIR");
    }).await.unwrap();
}
