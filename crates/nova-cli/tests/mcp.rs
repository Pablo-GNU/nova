#![cfg(unix)]
use serde_json::{json, Value};
use std::{
    io::Write,
    process::{Command, Stdio},
    sync::mpsc,
    time::Duration,
};

#[test]
fn stdio_protocol_without_core() {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let dir = tempfile::tempdir().unwrap();
        let mut child = Command::new(env!("CARGO_BIN_EXE_nova"))
            .args(["mcp", "--state-dir"])
            .arg(dir.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        for line in [
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}).to_string(),
            json!({"jsonrpc":"2.0","method":"notifications/initialized"}).to_string(),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}).to_string(),
            json!({"jsonrpc":"2.0","id":3,"method":"ping"}).to_string(),
            json!({"jsonrpc":"2.0","id":4,"method":"unknown"}).to_string(),
            json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"missing","arguments":{}}}).to_string(),
            "{broken".to_string(),
            json!({"jsonrpc":"2.0","id":6,"method":"ping"}).to_string(),
        ] { writeln!(input, "{line}").unwrap(); }
        drop(input);
        tx.send(child.wait_with_output().unwrap()).unwrap();
    });
    let output = rx
        .recv_timeout(Duration::from_secs(20))
        .expect("server timed out");
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stderr.is_empty());
    let stdout = String::from_utf8(output.stdout).unwrap();
    let lines: Vec<Value> = stdout
        .lines()
        .map(|line| serde_json::from_str(line).expect("stdout must contain only JSON lines"))
        .collect();
    assert_eq!(lines.len(), 7);
    assert_eq!(
        lines[0],
        json!({"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18","serverInfo":{"name":"nova","version":env!("CARGO_PKG_VERSION")},"capabilities":{"tools":{}}}})
    );
    assert_eq!(
        lines[1],
        json!({"jsonrpc":"2.0","id":2,"result":{"tools":[]}})
    );
    assert_eq!(lines[2], json!({"jsonrpc":"2.0","id":3,"result":{}}));
    assert_eq!(lines[3]["error"]["code"], -32601);
    assert_eq!(lines[3]["id"], 4);
    assert_eq!(lines[4]["error"]["code"], -32602);
    assert_eq!(lines[4]["id"], 5);
    assert_eq!(lines[5]["error"]["code"], -32700);
    assert_eq!(lines[5]["id"], Value::Null);
    assert_eq!(lines[6], json!({"jsonrpc":"2.0","id":6,"result":{}}));
}
