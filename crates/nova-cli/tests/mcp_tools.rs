#![cfg(unix)]
use serde_json::{json, Value};
use std::{
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixListener,
    process::{Command, Stdio},
    time::Duration,
};

fn run(name: &str, args: Value, response: Option<Value>) -> (Value, Option<Value>) {
    let dir = tempfile::tempdir().unwrap();
    let server = response.map(|response| {
        let listener = UnixListener::bind(dir.path().join("operator.sock")).unwrap();
        listener.set_nonblocking(true).unwrap();
        std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + Duration::from_secs(3);
            let mut socket = loop {
                match listener.accept() {
                    Ok((socket, _)) => break socket,
                    Err(e)
                        if e.kind() == std::io::ErrorKind::WouldBlock
                            && std::time::Instant::now() < deadline =>
                    {
                        std::thread::sleep(Duration::from_millis(10))
                    }
                    Err(_) => return None,
                }
            };
            socket
                .set_read_timeout(Some(Duration::from_secs(20)))
                .unwrap();
            let mut line = String::new();
            BufReader::new(&socket).read_line(&mut line).unwrap();
            writeln!(socket, "{response}").unwrap();
            Some(serde_json::from_str(&line).unwrap())
        })
    });
    let mut child = Command::new("timeout")
        .args(["20", env!("CARGO_BIN_EXE_nova"), "--state-dir"])
        .arg(dir.path())
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(child.stdin.take().unwrap(), "{}", json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":args}})).unwrap();
    let out = child.wait_with_output().unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.stderr.is_empty());
    let result: Value = serde_json::from_slice(&out.stdout).unwrap();
    (
        result["result"].clone(),
        server.and_then(|s| s.join().unwrap()),
    )
}

#[test]
fn tools_forward_requests_and_results() {
    for (name, args, response, expected, op, action) in [
        (
            "node_list",
            json!({"pending":true}),
            json!({"pending":[{"id":"child"}]}),
            json!({"pending":[{"id":"child"}]}),
            "node.list",
            "",
        ),
        (
            "node_list",
            json!({}),
            json!({"nodes":[{"id":"win-desktop/wsl"}]}),
            json!({"nodes":[{"id":"win-desktop/wsl"}]}),
            "node.list",
            "",
        ),
        (
            "inventory",
            json!({"node":"win-desktop/wsl","refresh":true}),
            json!({"inventory":{"os":"linux"},"updated_at":42}),
            json!({"inventory":{"os":"linux"},"updated_at":42}),
            "inventory",
            "",
        ),
        (
            "fs_list",
            json!({"node":"win-desktop/wsl","path":"/"}),
            json!({"entries":[{"name":"x"}]}),
            json!({"entries":[{"name":"x"}]}),
            "fs",
            "list",
        ),
        (
            "fs_stat",
            json!({"node":"win-desktop/wsl","path":"/x"}),
            json!({"stat":{"kind":"file","size":3,"mtime_ms":2,"unix_mode":420,"readonly":false}}),
            json!({"stat":{"kind":"file","size":3,"mtime_ms":2,"unix_mode":420,"readonly":false}}),
            "fs",
            "stat",
        ),
        (
            "fs_read",
            json!({"node":"win-desktop/wsl","path":"/x","offset":2,"length":4}),
            json!({"data_base64":"aGk="}),
            json!({"content":"hi","encoding":"utf-8","eof":true,"size":2}),
            "fs",
            "read",
        ),
        (
            "fs_read",
            json!({"node":"win-desktop/wsl","path":"/x"}),
            json!({"data_base64":"/w=="}),
            json!({"content":"/w==","encoding":"base64","eof":true,"size":1}),
            "fs",
            "read",
        ),
    ] {
        let mut response = response;
        response["id"] = json!(1);
        response["ok"] = json!(true);
        let (result, request) = run(name, args.clone(), Some(response));
        assert_eq!(result["structuredContent"], expected, "{name}: {result}");
        assert_eq!(
            serde_json::from_str::<Value>(result["content"][0]["text"].as_str().unwrap()).unwrap(),
            expected
        );
        let request = request.unwrap();
        assert_eq!(request["op"], op);
        if !action.is_empty() {
            assert_eq!(request["action"], action);
        }
        for (k, v) in args.as_object().unwrap() {
            assert_eq!(&request[k], v);
        }
        if name == "fs_read" && args.get("length").is_none() {
            assert_eq!(request["length"], 1048576);
            assert_eq!(request["offset"], 0);
        }
    }
}

#[test]
fn errors_are_tool_results() {
    for (name, args) in [
        ("node_list", json!({})),
        ("inventory", json!({"node":"win-desktop"})),
        ("fs_list", json!({"node":"win-desktop","path":"/"})),
        ("fs_stat", json!({"node":"win-desktop","path":"/"})),
        ("fs_read", json!({"node":"win-desktop","path":"/"})),
    ] {
        let (result, _) = run(
            name,
            args,
            Some(
                json!({"id":1,"ok":false,"error":{"code":"offline","message":"node win-desktop is offline"}}),
            ),
        );
        assert_eq!(result["isError"], true);
        assert_eq!(
            result["content"][0]["text"],
            "offline: node win-desktop is offline"
        );
    }
    for (name, args) in [
        ("inventory", json!({})),
        ("node_list", json!({"pending":"yes"})),
        ("fs_list", json!({"node":"x"})),
        ("fs_stat", json!({"node":"x","path":1})),
        ("fs_read", json!({"node":"x","path":"/","length":1048577})),
    ] {
        let (result, _) = run(name, args, None);
        assert_eq!(result["isError"], true);
        assert!(result["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("argument"));
    }
    let (result, _) = run("node_list", json!({}), None);
    assert_eq!(result["isError"], true);
    assert!(result["content"][0]["text"]
        .as_str()
        .unwrap()
        .starts_with("core is not running (no operator socket at "));
}
