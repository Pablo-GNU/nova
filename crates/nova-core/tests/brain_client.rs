use nova_core::brain::client::{BrainClient, BrainError};
use serde_json::{json, Value};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, ReadHalf, WriteHalf};

type Input = BufReader<ReadHalf<DuplexStream>>;
fn setup() -> (BrainClient, Input, WriteHalf<DuplexStream>) {
    let (client, brain) = tokio::io::duplex(16384);
    let (r, w) = tokio::io::split(client);
    let (br, bw) = tokio::io::split(brain);
    (BrainClient::new(r, w), BufReader::new(br), bw)
}
async fn recv(r: &mut Input) -> Value {
    let mut line = String::new();
    assert_ne!(r.read_line(&mut line).await.unwrap(), 0);
    serde_json::from_str(&line).unwrap()
}
async fn send(w: &mut WriteHalf<DuplexStream>, v: Value) {
    w.write_all(format!("{v}\n").as_bytes()).await.unwrap();
}
async fn response(w: &mut WriteHalf<DuplexStream>, cmd: &Value, data: Value) {
    send(w, json!({"type":"response", "id":cmd["id"], "command":cmd["type"], "success":true, "data":data})).await;
}
async fn bounded<F: std::future::Future>(f: F) -> F::Output {
    tokio::time::timeout(Duration::from_secs(20), f)
        .await
        .unwrap()
}
#[tokio::test]
async fn command_roundtrip_and_failure() {
    bounded(async {
    let (client, mut r, mut w) = setup();
    let peer = tokio::spawn(async move {
        let c = recv(&mut r).await; assert_eq!(c["type"], "hello");
        response(&mut w, &c, json!({"ok":1})).await;
        let c = recv(&mut r).await;
        send(&mut w, json!({"type":"response","id":c["id"],"command":"bad","success":false,"error":"oops"})).await;
    });
    assert_eq!(client.command(json!({"type":"hello"})).await.unwrap(), json!({"ok":1}));
    assert!(matches!(client.command(json!({"type":"bad"})).await, Err(BrainError::Command(s)) if s == "oops"));
    peer.await.unwrap();
}).await
}
#[tokio::test]
async fn ask_started_and_handled() {
    bounded(async {
    let (client, mut r, mut w) = setup();
    let peer = tokio::spawn(async move {
        let c = recv(&mut r).await; assert_eq!(c["message"], "hello");
        response(&mut w, &c, json!({"disposition":"started"})).await;
        send(&mut w, json!({"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"fallback"}})).await;
        send(&mut w, json!({"type":"tool_execution_start","toolName":"read"})).await;
        send(&mut w, json!({"type":"agent_settled","aborted":false})).await;
        let c = recv(&mut r).await; assert_eq!(c["type"], "get_last_assistant_text"); response(&mut w, &c, json!({"text":"answer"})).await;
        let c = recv(&mut r).await; response(&mut w, &c, json!({"disposition":"handled"})).await;
        let c = recv(&mut r).await; assert_eq!(c["type"], "get_last_assistant_text"); response(&mut w, &c, json!({"text":null})).await;
    });
    let result = client.ask("hello", Duration::from_secs(2)).await.unwrap();
    assert_eq!(result.text, "answer"); assert_eq!(result.tools, ["read"]); assert!(!result.aborted);
    let result = client.ask("handled", Duration::from_secs(2)).await.unwrap(); assert_eq!(result.text, "");
    peer.await.unwrap();
}).await
}
#[tokio::test]
async fn dialog_is_broadcast_and_cancelled() {
    bounded(async {
        let (client, mut r, mut w) = setup();
        let mut events = client.subscribe();
        send(
            &mut w,
            json!({"type":"extension_ui_request","id":"dialog","method":"confirm"}),
        )
        .await;
        assert_eq!(events.recv().await.unwrap()["id"], "dialog");
        assert_eq!(
            recv(&mut r).await,
            json!({"type":"extension_ui_response","id":"dialog","cancelled":true})
        );
    })
    .await
}
#[tokio::test]
async fn timeout_sends_abort() {
    bounded(async {
        let (client, mut r, mut w) = setup();
        let peer = tokio::spawn(async move {
            let c = recv(&mut r).await;
            response(&mut w, &c, json!({"disposition":"started"})).await;
            let c = recv(&mut r).await;
            assert_eq!(c["type"], "abort");
        });
        assert!(matches!(
            client.ask("wait", Duration::from_millis(50)).await,
            Err(BrainError::Timeout)
        ));
        peer.await.unwrap();
    })
    .await
}
#[tokio::test]
async fn eof_closes_pending() {
    bounded(async {
        let (client, mut r, w) = setup();
        let peer = tokio::spawn(async move {
            let _ = recv(&mut r).await;
            drop(w);
        });
        assert!(matches!(
            client.command(json!({"type":"x"})).await,
            Err(BrainError::Closed)
        ));
        peer.await.unwrap();
    })
    .await
}
#[tokio::test]
async fn unicode_separator_is_not_a_line_break() {
    bounded(async {
        let (client, _r, mut w) = setup();
        let mut events = client.subscribe();
        w.write_all("{\"type\":\"event\",\"text\":\"a\u{2028}b\"}\r\n".as_bytes())
            .await
            .unwrap();
        assert_eq!(events.recv().await.unwrap()["text"], "a\u{2028}b");
    })
    .await
}
