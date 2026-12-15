use nova_core::brain::client::{BrainClient, BrainError};
use serde_json::{json, Value};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

#[tokio::test]
async fn oversized_line_is_rejected_and_next_line_is_delivered() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (client_io, mut peer) = tokio::io::duplex(8192);
        let (r, w) = tokio::io::split(client_io);
        let client = BrainClient::new(r, w);
        let mut events = client.subscribe();
        let sender = tokio::spawn(async move {
            peer.write_all(&vec![b'x'; 8 * 1024 * 1024 + 1])
                .await
                .unwrap();
            peer.write_all(b"\n{\"type\":\"next\"}\n").await.unwrap();
        });
        assert_eq!(events.recv().await.unwrap()["type"], "error");
        assert_eq!(events.recv().await.unwrap()["type"], "next");
        sender.await.unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn queued_falls_back_to_deltas_and_eof_interrupts_wait() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (client_io, peer) = tokio::io::duplex(8192);
        let (r, w) = tokio::io::split(client_io);
        let client = BrainClient::new(r, w);
        let (r, mut w) = tokio::io::split(peer);
        let mut r = BufReader::new(r);
        let peer = tokio::spawn(async move {
            let mut line = String::new(); r.read_line(&mut line).await.unwrap();
            let cmd: Value = serde_json::from_str(&line).unwrap();
            w.write_all(format!("{}\n", json!({"type":"response","id":cmd["id"],"success":true,"data":{"disposition":"queued"}})).as_bytes()).await.unwrap();
            w.write_all(b"{\"type\":\"message_update\",\"assistantMessageEvent\":{\"type\":\"text_delta\",\"delta\":\"delta\"}}\n{\"type\":\"agent_settled\",\"aborted\":true}\n").await.unwrap();
            line.clear(); r.read_line(&mut line).await.unwrap();
            let cmd: Value = serde_json::from_str(&line).unwrap();
            w.write_all(format!("{}\n", json!({"type":"response","id":cmd["id"],"success":true,"data":{"text":null}})).as_bytes()).await.unwrap();
            line.clear(); r.read_line(&mut line).await.unwrap();
            let cmd: Value = serde_json::from_str(&line).unwrap();
            w.write_all(format!("{}\n", json!({"type":"response","id":cmd["id"],"success":true,"data":{"disposition":"started"}})).as_bytes()).await.unwrap();
        });
        let outcome = client.ask("queued", Duration::from_secs(2)).await.unwrap();
        assert_eq!(outcome.text, "delta"); assert!(outcome.aborted);
        assert!(matches!(client.ask("eof", Duration::from_secs(2)).await, Err(BrainError::Closed)));
        peer.await.unwrap();
    }).await.unwrap();
}
