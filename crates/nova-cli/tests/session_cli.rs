#![cfg(unix)]
use serde_json::{json, Value};
use std::{
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixListener,
    process::{Command, Stdio},
};

fn run(args: &[&str], result: Value, input: Option<&str>) -> (std::process::Output, Value) {
    let tmp = tempfile::tempdir().unwrap();
    let listener = UnixListener::bind(tmp.path().join("operator.sock")).unwrap();
    listener.set_nonblocking(true).unwrap();
    let server = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let (mut socket, _) = loop {
            match listener.accept() {
                Ok(v) => break v,
                Err(e)
                    if e.kind() == std::io::ErrorKind::WouldBlock
                        && std::time::Instant::now() < deadline =>
                {
                    std::thread::sleep(std::time::Duration::from_millis(10))
                }
                Err(_) => return Value::Null,
            }
        };
        let mut line = String::new();
        BufReader::new(&socket).read_line(&mut line).unwrap();
        writeln!(socket, "{result}").unwrap();
        serde_json::from_str(&line).unwrap()
    });
    let mut child = Command::new(env!("CARGO_BIN_EXE_nova"))
        .arg("--state-dir")
        .arg(tmp.path())
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    if let Some(input) = input {
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
    }
    let output = child.wait_with_output().unwrap();
    (output, server.join().unwrap())
}

#[test]
fn session_commands() {
    let cases = [
        (
            vec!["session", "list", "desk"],
            json!({"sessions":[{"id":"s\u{1b}","state":"idle","title":"hi","cwd":"/tmp"}]}),
            json!({"id":1,"op":"session","action":"list","node":"desk"}),
            "ID\tSTATE\tTITLE\tCWD\ns�\tidle\thi\t/tmp\n",
        ),
        (
            vec![
                "session", "open", "desk", "/tmp", "--title", "title", "--prompt", "hi",
            ],
            json!({"session":"s"}),
            json!({"id":1,"op":"session","action":"open","node":"desk","cwd":"/tmp","title":"title","prompt":"hi"}),
            "s\n",
        ),
        (
            vec!["session", "send", "desk", "s", "hello", "world"],
            json!({"accepted":true}),
            json!({"id":1,"op":"session","action":"send","node":"desk","session":"s","message":"hello world"}),
            "sent\n",
        ),
        (
            vec!["session", "read", "desk", "s", "--since", "2", "--max", "3"],
            json!({"seq":4,"records":[{"seq":3,"record":{"type":"message","message":{"role":"assistant","content":[{"type":"text","text":"hello"}]}}},{"seq":4,"record":{"type":"tool_execution_start","toolName":"bash"}},{"seq":5,"record":{"type":"mystery"}}],"questions":[{"id":"q","title":"Sure?"}]}),
            json!({"id":1,"op":"session","action":"read","node":"desk","session":"s","since_seq":2,"max":3}),
            "hello\n· bash\n[mystery]\n? q: Sure?\nseq: 4\n",
        ),
        (
            vec!["session", "answer", "desk", "s", "q", "--no"],
            json!({"ok":false}),
            json!({"id":1,"op":"session","action":"answer","node":"desk","session":"s","question":"q","confirmed":false}),
            "answered (unconfirmed)\n",
        ),
        (
            vec!["session", "close", "desk", "s"],
            json!({"ok":true}),
            json!({"id":1,"op":"session","action":"close","node":"desk","session":"s"}),
            "closed\n",
        ),
    ];
    for (args, result, request, stdout) in cases {
        let (out, got) = run(&args, json!({"id":1,"ok":true,"result":result}), None);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(out.stdout, stdout.as_bytes());
        assert!(out.stderr.is_empty());
        assert_eq!(got, request);
    }
}

#[test]
fn stdin_json_and_error() {
    let (out, req) = run(
        &["session", "send", "n", "s", "-"],
        json!({"id":1,"ok":true,"result":{"accepted":false}}),
        Some("input\n"),
    );
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(out.stdout, b"not accepted\n");
    assert!(out.stderr.is_empty());
    assert_eq!(req["message"], "input\n");
    let result = json!({"seq":0,"records":[],"questions":[]});
    let (out, _) = run(
        &["session", "read", "n", "s", "--json"],
        json!({"id":1,"ok":true,"result":result}),
        None,
    );
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(
        serde_json::from_slice::<Value>(&out.stdout).unwrap(),
        result
    );
    assert!(out.stderr.is_empty());
    let (out, _) = run(
        &["session", "list", "n"],
        json!({"id":1,"ok":false,"error":{"code":"bad\u{1b}","message":"no\u{1b}"}}),
        None,
    );
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
    assert_eq!(out.stderr, "bad�: no�\n".as_bytes());
}

#[test]
fn session_read_rejects_invalid_max() {
    for max in ["0", "501"] {
        let out = Command::new(env!("CARGO_BIN_EXE_nova"))
            .args(["session", "read", "n", "s", "--max", max])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2));
        assert!(out.stdout.is_empty());
        assert!(!out.stderr.is_empty());
    }
}

#[test]
fn answer_requires_one_choice() {
    for args in [
        vec!["session", "answer", "n", "s", "q"],
        vec!["session", "answer", "n", "s", "q", "--yes", "--no"],
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_nova"))
            .args(args)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2));
        assert!(out.stdout.is_empty());
        assert!(!out.stderr.is_empty());
    }
}
