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
        input.write_all(b"\xff\n").unwrap();
        writeln!(input, "{}", json!({"jsonrpc":"2.0","id":7,"method":"ping"})).unwrap();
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
    assert_eq!(lines.len(), 9);
    assert_eq!(
        lines[0],
        json!({"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18","serverInfo":{"name":"nova","version":env!("CARGO_PKG_VERSION")},"capabilities":{"tools":{}}}})
    );
    let tools = lines[1]["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 10);
    for name in ["style_get", "style_set"] { assert!(tools.iter().any(|tool| tool["name"] == name)); }
    for (name, required, properties) in [
        ("node_list", vec![], vec!["pending"]),
        ("inventory", vec!["node"], vec!["node", "refresh"]),
        ("fs_list", vec!["node", "path"], vec!["node", "path"]),
        ("fs_stat", vec!["node", "path"], vec!["node", "path"]),
        (
            "fs_read",
            vec!["node", "path"],
            vec!["node", "path", "offset", "length"],
        ),
    ] {
        let tool = tools.iter().find(|t| t["name"] == name).unwrap();
        assert!(tool["description"].as_str().is_some());
        let schema = &tool["inputSchema"];
        assert_eq!(schema["type"], "object");
        assert_eq!(schema["additionalProperties"], false);
        assert_eq!(
            schema.get("required").cloned().unwrap_or(json!([])),
            json!(required)
        );
        for property in properties {
            let field = &schema["properties"][property];
            assert!(field["description"].as_str().is_some());
            assert_eq!(
                field["type"],
                match property {
                    "pending" | "refresh" => "boolean",
                    "offset" | "length" => "integer",
                    _ => "string",
                }
            );
        }
        if name == "fs_read" {
            assert_eq!(schema["properties"]["length"]["maximum"], 1048576);
        }
    }
    assert_eq!(lines[2], json!({"jsonrpc":"2.0","id":3,"result":{}}));
    assert_eq!(lines[3]["error"]["code"], -32601);
    assert_eq!(lines[3]["id"], 4);
    assert_eq!(lines[4]["error"]["code"], -32602);
    assert_eq!(lines[4]["id"], 5);
    assert_eq!(lines[5]["error"]["code"], -32700);
    assert_eq!(lines[5]["id"], Value::Null);
    assert_eq!(lines[6], json!({"jsonrpc":"2.0","id":6,"result":{}}));
    assert_eq!(
        lines[7],
        json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"Parse error"}})
    );
    assert_eq!(lines[8], json!({"jsonrpc":"2.0","id":7,"result":{}}));
}
