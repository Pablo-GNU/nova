#![cfg(unix)]
use nova_client::Handler;
use nova_proto::decode_frame;
use serde_json::{json, Value};
use tokio::{io::{AsyncBufReadExt, AsyncWriteExt, BufReader}, net::UnixListener, sync::mpsc, time::{timeout, Duration}};

#[tokio::test]
async fn verified_answer_distinguishes_confirmed_and_unconfirmed_and_preserves_legacy() {
    timeout(Duration::from_secs(20), async {
        let dir = tempfile::tempdir().unwrap();
        let listener = UnixListener::bind(dir.path().join("server.sock")).unwrap();
        std::env::set_var("GENTLE_SHELL_SERVER_DIR", dir.path());
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let (read, mut write) = socket.into_split();
            let mut lines = BufReader::new(read).lines();
            let hello: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(hello["type"], "hello");
            write.write_all(b"{\"type\":\"hello\",\"version\":1}\n").await.unwrap();
            let mut answers = 0;
            while let Some(line) = lines.next_line().await.unwrap() {
                let m: Value = serde_json::from_str(&line).unwrap();
                assert_eq!(m["type"], "answer");
                answers += 1;
                if answers == 1 {
                    write.write_all(format!("{}\n", json!({"type":"resolved","session":"s","id":m["id"]})).as_bytes()).await.unwrap();
                }
            }
        });
        let (tx, mut rx) = mpsc::channel(4);
        let handler = Handler::new("node", tx);
        for (index, kind, expected) in [(0, "session.answer.verified", true), (1, "session.answer.verified", false), (2, "session.answer", true)] {
            let request = decode_frame(&json!({"v":1,"id":format!("r{index}"),"node":"node","type":kind,"payload":{"session":"s","question":format!("q{index}"),"value":"yes"}}).to_string()).unwrap();
            handler.handle(request).await;
            let response = rx.recv().await.unwrap();
            assert_eq!(response.r#ref.as_deref(), Some(format!("r{index}").as_str()));
            let encoded = serde_json::to_value(response.message).unwrap();
            assert_eq!(encoded["type"], format!("{kind}.result"));
            assert_eq!(encoded["payload"]["ok"], expected);
        }
        drop(handler);
        server.abort();
        std::env::remove_var("GENTLE_SHELL_SERVER_DIR");
    }).await.unwrap();
}
