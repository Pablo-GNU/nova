#![cfg(unix)]
use nova_client::Handler;
use nova_proto::{
    Envelope, Message, SessionAnswer, SessionClose, SessionList, SessionOpen, SessionRead,
    SessionSend,
};
use serde_json::{json, Value};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::UnixListener,
    sync::mpsc,
    time::{timeout, Duration},
};

#[tokio::test]
async fn sessions_through_dispatch() {
    timeout(Duration::from_secs(20), async {
        let dir = tempfile::tempdir().unwrap();
        let listener = UnixListener::bind(dir.path().join("server.sock")).unwrap();
        std::env::set_var("GENTLE_SHELL_SERVER_DIR", dir.path());
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let (r, mut w) = socket.into_split();
            let mut lines = BufReader::new(r).lines();
            while let Some(line) = lines.next_line().await.unwrap() {
                let m: Value = serde_json::from_str(&line).unwrap();
                let reply = match m["type"].as_str().unwrap() {
                    "hello" => json!({"type":"hello","version":1}),
                    "list" => json!({"type":"sessions","sessions":[{"id":"s","title":"t","cwd":"/tmp","state":"working","since":1}]}),
                    "open" => json!({"type":"opened","id":m["id"],"session":"s"}),
                    "attach" => json!({"type":"snapshot","session":"s","messages":[{"text":"snapshot"}],"state":"idle","questions":[]}),
                    "request" => { if m["command"]["type"] == "prompt" { assert_eq!(m["command"]["streamingBehavior"], "followUp"); } json!({"type":"response","id":m["id"],"record":{"success":true}}) },
                    "answer" => json!({"type":"resolved","session":"s","id":m["id"]}),
                    "close" => json!({"type":"detached","session":"s"}),
                    _ => panic!("unexpected {m}"),
                };
                w.write_all(format!("{reply}\n").as_bytes()).await.unwrap();
                if m["type"] == "attach" { w.write_all(format!("{}\n", json!({"type":"event","session":"s","record":{"type":"extension_ui_request","id":"q","method":"confirm"}})).as_bytes()).await.unwrap(); }
            }
        });
        let (tx, mut rx) = mpsc::channel(4);
        let handler = Handler::new("node", tx);
        macro_rules! call { ($m:expr) => {{ handler.handle(Envelope::new("id", "node", None, $m)).await; rx.recv().await.unwrap().message }}; }
        assert!(matches!(call!(Message::SessionList(SessionList {})), Message::SessionListResult(result) if result.sessions[0].id == "s"));
        assert!(matches!(call!(Message::SessionOpen(SessionOpen { cwd:"/tmp".into(), title:Some("title".into()), prompt:Some("hi".into()) })), Message::SessionOpenResult(result) if result.session == "s"));
        assert!(matches!(call!(Message::SessionSend(SessionSend { session:"s".into(), message:"next".into() })), Message::SessionSendResult(result) if result.accepted));
        let read = || Message::SessionRead(SessionRead { session:"s".into(), since_seq:Some(1), max:Some(1) });
        match call!(read()) { Message::SessionReadResult(r) => { assert_eq!(r.seq, 2); assert_eq!(r.records.len(), 1); assert_eq!(r.records[0].seq, 2); assert_eq!(r.questions.len(), 1); assert_eq!(r.state, "working"); }, other => panic!("{other:?}") }
        assert!(matches!(call!(Message::SessionAnswer(SessionAnswer { following: vec![], values: None, session:"s".into(), question:"q".into(), confirmed:Some(true), value:None, cancelled:None })), Message::SessionAnswerResult(r) if r.ok));
        assert!(matches!(call!(read()), Message::SessionReadResult(r) if r.questions.is_empty()));
        assert!(matches!(call!(Message::SessionClose(SessionClose { session:"s".into() })), Message::SessionCloseResult(r) if r.ok));
        drop(handler); server.abort(); std::env::remove_var("GENTLE_SHELL_SERVER_DIR");
    }).await.unwrap();
}
