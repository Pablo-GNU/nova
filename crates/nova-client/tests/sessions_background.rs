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
async fn background_open_and_already_attached_recovery() {
    let dir = tempfile::tempdir().unwrap();
    let listener = UnixListener::bind(dir.path().join("server.sock")).unwrap();
    std::env::set_var("GENTLE_SHELL_SERVER_DIR", dir.path());
    let (commands_tx, mut commands_rx) = mpsc::channel(10);
    let server = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let (r, mut w) = socket.into_split();
        let mut lines = BufReader::new(r).lines();
        let mut opens = 0;
        while let Some(line) = lines.next_line().await.unwrap() {
            let m: Value = serde_json::from_str(&line).unwrap();
            let reply = match m["type"].as_str().unwrap() {
                "hello" => json!({"type":"hello","version":1}),
                "open" => {
                    opens += 1;
                    json!({"type":"opened","id":m["id"],"session":if opens == 1 {"good"} else {"bad"}})
                }
                "attach" if m["session"] == "already" => {
                    json!({"type":"error","session":"already","message":"this client is already attached to that session"})
                }
                "attach" => {
                    tokio::time::sleep(Duration::from_millis(400)).await;
                    json!({"type":"snapshot","session":m["session"],"messages":[],"state":"idle","questions":[]})
                }
                "request" => {
                    commands_tx
                        .send((m["session"].clone(), m["command"]["type"].clone()))
                        .await
                        .unwrap();
                    json!({"type":"response","id":m["id"],"record":{"success":m["session"] != "bad","error":"bad title"}})
                }
                "list" => json!({"type":"sessions","sessions":[]}),
                _ => panic!("unexpected {m}"),
            };
            w.write_all(format!("{reply}\n").as_bytes()).await.unwrap();
        }
    });
    let (tx, mut rx) = mpsc::channel(4);
    let handler = Handler::new("node", tx);
    macro_rules! call {
        ($m:expr) => {{
            handler.handle(Envelope::new("id", "node", None, $m)).await;
            rx.recv().await.unwrap().message
        }};
    }
    let open = Message::SessionOpen(SessionOpen {
        cwd: "/tmp".into(),
        title: Some("title".into()),
        prompt: Some("hello".into()),
    });
    assert!(
        matches!(timeout(Duration::from_millis(200), async { call!(open) }).await.unwrap(), Message::SessionOpenResult(r) if r.session == "good")
    );
    assert_eq!(
        commands_rx.recv().await.unwrap(),
        (json!("good"), json!("set_session_name"))
    );
    assert_eq!(
        commands_rx.recv().await.unwrap(),
        (json!("good"), json!("prompt"))
    );
    assert!(
        matches!(call!(Message::SessionOpen(SessionOpen {cwd:"/tmp".into(), title:Some("bad".into()),prompt:None})), Message::SessionOpenResult(r) if r.session == "bad")
    );
    let read = |s: &str| {
        Message::SessionRead(SessionRead {
            session: s.into(),
            since_seq: None,
            max: None,
        })
    };
    match call!(read("bad")) {
        Message::SessionReadResult(r) => {
            assert!(r.records.iter().any(|v| v.record["type"] == "nova_error"
                && v.record["step"] == "set_session_name"
                && v.record["message"] == "session bad: set_session_name: bad title"))
        }
        m => panic!("{m:?}"),
    }
    match call!(read("already")) {
        Message::SessionReadResult(r) => assert!(r
            .records
            .iter()
            .any(|v| v.record["type"] == "nova_reattached")),
        m => panic!("{m:?}"),
    }
    assert!(matches!(
        call!(read("already")),
        Message::SessionReadResult(_)
    ));
    server.abort();
    std::env::remove_var("GENTLE_SHELL_SERVER_DIR");
}
