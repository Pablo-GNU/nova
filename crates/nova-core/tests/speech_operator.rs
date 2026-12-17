#![cfg(unix)]
use nova_core::daemon::{init, serve::{self, Config}};
use std::{io::{BufRead, BufReader, Write}, os::unix::net::UnixStream, time::Duration};
use serde_json::{json, Value};

fn request(dir: &std::path::Path, value: Value) -> Vec<Value> {
    let mut socket = UnixStream::connect(dir.join("operator.sock")).unwrap();
    socket.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    writeln!(socket, "{value}").unwrap();
    let mut events = Vec::new();
    for line in BufReader::new(socket).lines() {
        let event: Value = serde_json::from_str(&line.unwrap()).unwrap();
        let terminal = event.get("ok").is_some();
        events.push(event);
        if terminal { break; }
    }
    events
}

#[tokio::test(flavor = "multi_thread")]
async fn unavailable_and_invalid_wav() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("state");
    init::init(&dir, &["127.0.0.1".into()], 100).unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("tcp://{}", listener.local_addr().unwrap());
    drop(listener);
    std::fs::write(dir.join("speech.json"), json!({"tts":{"endpoint":endpoint}}).to_string()).unwrap();
    let server = serve::start(Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
    let events = request(&dir, json!({"id":1,"op":"speech","action":"tts","text":"hola"}));
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["id"], 1); assert_eq!(events[0]["ok"], false); assert_eq!(events[0]["error"]["code"], "unavailable");
    let wav = tmp.path().join("bad.wav"); std::fs::write(&wav, b"not wav").unwrap();
    let events = request(&dir, json!({"id":2,"op":"speech","action":"stt","path":wav}));
    assert_eq!(events.len(), 1); assert_eq!(events[0]["id"], 2); assert_eq!(events[0]["ok"], false); assert_eq!(events[0]["error"]["code"], "invalid");
    server.shutdown().await;
}
