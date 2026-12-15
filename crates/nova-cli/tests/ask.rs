#![cfg(unix)]
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::process::{Command, Stdio};

fn run(
    lines: &[&str],
    args: &[&str],
    input: Option<&str>,
) -> (std::process::Output, serde_json::Value) {
    let tmp = tempfile::tempdir().unwrap();
    let listener = UnixListener::bind(tmp.path().join("operator.sock")).unwrap();
    listener.set_nonblocking(true).unwrap();
    let lines: Vec<String> = lines.iter().map(|s| s.to_string()).collect();
    let server = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut socket = loop {
            match listener.accept() {
                Ok((s, _)) => break s,
                Err(e)
                    if e.kind() == std::io::ErrorKind::WouldBlock
                        && std::time::Instant::now() < deadline =>
                {
                    std::thread::sleep(std::time::Duration::from_millis(10))
                }
                Err(_) => return serde_json::Value::Null,
            }
        };
        let mut line = String::new();
        BufReader::new(&socket).read_line(&mut line).unwrap();
        for response in lines {
            writeln!(socket, "{response}").unwrap();
        }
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
    let out = child.wait_with_output().unwrap();
    (out, server.join().unwrap())
}

#[test]
fn streamed_and_answer_only() {
    let (out, req) = run(
        &[
            r#"{"id":1,"event":"tool","name":"node_list"}"#,
            r#"{"id":1,"event":"text","delta":"hello "}"#,
            r#"{"id":1,"event":"text","delta":"world"}"#,
            r#"{"id":1,"ok":true,"event":"answer","text":"hello world","aborted":false}"#,
        ],
        &["ask", "hello", "brain", "--timeout", "9"],
        None,
    );
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(out.stdout, b"hello world\n");
    assert_eq!(out.stderr, "· node_list\n".as_bytes());
    assert_eq!(
        req,
        serde_json::json!({"id":1,"op":"brain.ask","message":"hello brain","timeout_secs":9})
    );
    let (out, _) = run(
        &[r#"{"id":1,"ok":true,"event":"answer","text":"answer\n","aborted":false}"#],
        &["ask", "hello"],
        None,
    );
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(out.stdout, b"answer\n");
    assert!(out.stderr.is_empty());
}

#[test]
fn json_and_errors() {
    let lines = [
        r#"{ "id": 1, "event": "text", "delta": "x" }"#,
        r#"{"id":1,"ok":true,"event":"answer","text":"x","aborted":false}"#,
    ];
    let (out, _) = run(&lines, &["ask", "hello", "--json"], None);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        format!("{}\n{}\n", lines[0], lines[1])
    );
    assert!(out.stderr.is_empty());
    for (code, status, message) in [
        ("timeout", 124, "slow"),
        ("unavailable", 1, "not ready\u{1b}"),
    ] {
        let response =
            serde_json::json!({"id":1,"ok":false,"error":{"code":code,"message":message}})
                .to_string();
        let (out, _) = run(&[&response], &["ask", "hello"], None);
        assert_eq!(out.status.code(), Some(status));
        assert!(out.stdout.is_empty());
        assert_eq!(
            String::from_utf8(out.stderr).unwrap(),
            format!("{code}: {}\n", message.replace('\u{1b}', "�"))
        );
    }
}

#[test]
fn stdin_and_limit() {
    let (out, req) = run(
        &[r#"{"id":1,"ok":true,"event":"answer","text":"ok","aborted":false}"#],
        &["ask", "-"],
        Some("one\ntwo\n"),
    );
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(out.stdout, b"ok\n");
    assert!(out.stderr.is_empty());
    assert_eq!(req["message"], "one\ntwo\n");
    let tmp = tempfile::tempdir().unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_nova"))
        .arg("--state-dir")
        .arg(tmp.path())
        .args(["ask", &"x".repeat(49153)])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
    assert_eq!(out.stderr, b"message too large (max 49152 bytes)\n");
}
