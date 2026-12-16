#![cfg(unix)]
use nova_client::Handler;
use nova_proto::{Envelope, ErrorCode, Message, SessionOpen, SessionRead};
use serde_json::{json, Value};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::UnixListener,
    sync::mpsc,
    time::{timeout, Duration},
};

#[tokio::test]
async fn recovery_cap_fallback_and_open_failure() {
    timeout(Duration::from_secs(20), async {
        let dir = tempfile::tempdir().unwrap();
        let listener = UnixListener::bind(dir.path().join("server.sock")).unwrap();
        std::env::set_var("GENTLE_SHELL_SERVER_DIR", dir.path());
        let (drop_tx, mut drop_rx) = mpsc::channel::<()>(1);
        let (dropped_tx, mut dropped_rx) = mpsc::channel::<()>(1);
        let server = tokio::spawn(async move {
            for generation in 0..2 {
                let (socket, _) = listener.accept().await.unwrap();
                let (r, mut w) = socket.into_split();
                let mut lines = BufReader::new(r).lines();
                loop {
                    tokio::select! {
                        _ = drop_rx.recv(), if generation == 0 => { drop(w); dropped_tx.send(()).await.unwrap(); break; }
                        line = lines.next_line() => {
                            let Some(line) = line.unwrap() else { break }; let m: Value = serde_json::from_str(&line).unwrap();
                            let reply = match m["type"].as_str().unwrap() {
                                "hello" => json!({"type":"hello","version":1}),
                                "list" if generation == 1 => json!({"type":"error","message":"list failed"}),
                                "list" => json!({"type":"sessions","sessions":[{"id":"s","title":"t","cwd":"/tmp","state":"working","since":1}]}),
                                "open" => json!({"type":"opened","id":m["id"],"session":"failed"}),
                                "attach" => json!({"type":"snapshot","session":m["session"],"messages":(0..if m["session"] == "empty" { 0 } else if m["session"] == "pages" { 250 } else { 505 }).map(|i|json!({"i":i})).collect::<Vec<_>>(),"state":"idle","questions":[]}),
                                "request" => json!({"type":"response","id":m["id"],"record":{"success":false,"error":"bad title"}}),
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
        let read = |since_seq, max| Message::SessionRead(SessionRead { session:"s".into(), since_seq, max });
        for max in [0, 501] {
            match call!(read(None, Some(max))) { Message::Error(e) => { assert_eq!(e.code, ErrorCode::Invalid); assert_eq!(e.message, "max must be between 1 and 500"); }, m => panic!("{m:?}") }
        }
        match call!(Message::SessionRead(SessionRead { session:"empty".into(), since_seq:None, max:None })) { Message::SessionReadResult(r) => { assert_eq!(r.seq, 0); assert!(r.records.is_empty()); }, m => panic!("{m:?}") }
        let mut since = None;
        let mut all = Vec::new();
        for (max, expected_seq, expected_len) in [(None, 100, 100), (Some(100), 200, 100), (Some(100), 250, 50), (Some(100), 250, 0)] {
            let m = Message::SessionRead(SessionRead { session:"pages".into(), since_seq:since, max });
            match call!(m) { Message::SessionReadResult(r) => { assert_eq!(r.seq, expected_seq); assert_eq!(r.records.len(), expected_len); all.extend(r.records.iter().map(|record| record.seq)); since = Some(r.seq); }, m => panic!("{m:?}") }
        }
        assert_eq!(all, (1..=250).collect::<Vec<_>>());
        match call!(read(Some(600), Some(1))) { Message::SessionReadResult(r) => { assert_eq!(r.seq,600); assert!(r.records.is_empty()); }, m => panic!("{m:?}") }
        match call!(read(None, Some(500))) { Message::SessionReadResult(r) => { assert_eq!(r.seq,505); assert_eq!(r.records.len(),500); assert_eq!(r.records[0].seq,6); assert_eq!(r.state,"working"); }, m => panic!("{m:?}") }
        match call!(read(Some(503), Some(1))) { Message::SessionReadResult(r) => { assert_eq!(r.seq,504); assert_eq!(r.records[0].seq,504); }, m => panic!("{m:?}") }
        assert!(matches!(call!(Message::SessionOpen(SessionOpen { cwd:"/tmp".into(), title:Some("bad".into()), prompt:None })), Message::SessionOpenResult(_)));
        match call!(Message::SessionRead(SessionRead { session:"failed".into(), since_seq:Some(505), max:None })) { Message::SessionReadResult(r) => assert!(r.records.iter().any(|v| v.record["type"] == "nova_error" && v.record["step"] == "set_session_name" && v.record["message"] == "session failed: set_session_name: bad title")), m => panic!("{m:?}") }
        assert!(matches!(call!(Message::SessionOpen(SessionOpen { cwd:"/tmp".into(), title:None, prompt:Some("bad".into()) })), Message::SessionOpenResult(_)));
        match call!(Message::SessionRead(SessionRead { session:"failed".into(), since_seq:Some(505), max:None })) { Message::SessionReadResult(r) => assert!(r.records.iter().any(|v| v.record["type"] == "nova_error" && v.record["step"] == "prompt")), m => panic!("{m:?}") }
        drop_tx.send(()).await.unwrap(); dropped_rx.recv().await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        match call!(read(Some(505), Some(10))) { Message::SessionReadResult(r) => { assert_eq!(r.seq,506); assert_eq!(r.records.len(),1); assert_eq!(r.records[0].record["type"],"nova_reattached"); assert_eq!(r.state,"idle"); }, m => panic!("{m:?}") }
        drop(handler); server.abort(); std::env::remove_var("GENTLE_SHELL_SERVER_DIR");
    }).await.unwrap();
}
