#![cfg(unix)]
use std::{io::{Read, Write, BufRead, BufReader}, os::unix::net::UnixListener, process::{Command, Stdio}, thread};

#[test]
fn relay_help_is_available() {
    let output = Command::new(env!("CARGO_BIN_EXE_nova")).args(["mcp-relay", "--help"]).output().unwrap();
    assert!(output.status.success());
}

#[test]
fn relay_preserves_bytes_and_waits_for_acceptance() {
    let dir = tempfile::tempdir().unwrap();
    let listener = UnixListener::bind(dir.path().join("operator.sock")).unwrap();
    let payload: Vec<u8> = (0..100_000).map(|i| (i % 256) as u8).collect();
    let expected = payload.clone();
    let server = thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(socket.try_clone().unwrap());
        let mut line = String::new(); reader.read_line(&mut line).unwrap();
        let request: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(request["op"], "mcp.run"); assert_eq!(request["server"], "example");
        socket.set_nonblocking(true).unwrap(); let mut b = [0];
        assert_eq!(socket.read(&mut b).unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
        socket.set_nonblocking(false).unwrap();
        socket.write_all(b"{\"id\":1,\"ok\":true}\n\xff\x00").unwrap();
        let mut got = Vec::new(); reader.read_to_end(&mut got).unwrap(); assert_eq!(got, expected);
        socket.write_all(&got).unwrap();
    });
    let mut child = Command::new(env!("CARGO_BIN_EXE_nova")).arg("--state-dir").arg(dir.path()).args(["mcp-relay", "example"]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let mut input = child.stdin.take().unwrap();
    let writer = thread::spawn(move || input.write_all(&payload).unwrap());
    let output = child.wait_with_output().unwrap(); writer.join().unwrap(); server.join().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let mut expected = vec![255, 0]; expected.extend((0..100_000).map(|i| (i % 256) as u8)); assert_eq!(output.stdout, expected); assert!(output.stderr.is_empty());
}

#[test]
fn relay_reports_refusal_without_stdout() {
    let dir = tempfile::tempdir().unwrap(); let listener = UnixListener::bind(dir.path().join("operator.sock")).unwrap();
    let server = thread::spawn(move || { let (mut socket, _) = listener.accept().unwrap(); let mut line = String::new(); BufReader::new(socket.try_clone().unwrap()).read_line(&mut line).unwrap(); socket.write_all(b"{\"id\":1,\"ok\":false,\"error\":{\"code\":\"invalid\\ncode\",\"message\":\"refused\\u001b\\nnow\"}}\n").unwrap(); });
    let output = Command::new(env!("CARGO_BIN_EXE_nova")).args(["mcp-relay", "--state-dir"]).arg(dir.path()).arg("example").output().unwrap(); server.join().unwrap();
    assert_eq!(output.status.code(), Some(1)); assert!(output.stdout.is_empty()); assert_eq!(output.stderr, "invalid�code: refused��now\n".as_bytes());
}

#[test]
fn relay_rejects_malformed_error() {
    for error in [serde_json::json!(null), serde_json::json!({"code":"invalid"}), serde_json::json!({"code":42,"message":"refused"})] {
        let dir = tempfile::tempdir().unwrap(); let listener = UnixListener::bind(dir.path().join("operator.sock")).unwrap();
        let server = thread::spawn(move || { let (mut socket, _) = listener.accept().unwrap(); let mut line = String::new(); BufReader::new(socket.try_clone().unwrap()).read_line(&mut line).unwrap(); writeln!(socket, "{}", serde_json::json!({"id":1,"ok":false,"error":error})).unwrap(); });
        let output = Command::new(env!("CARGO_BIN_EXE_nova")).arg("--state-dir").arg(dir.path()).args(["mcp-relay", "example"]).output().unwrap(); server.join().unwrap();
        assert_eq!(output.status.code(), Some(1)); assert!(output.stdout.is_empty()); assert_eq!(output.stderr, b"mcp relay: core rejected request\n");
    }
}

#[test]
fn relay_fails_safely_when_core_unavailable() {
    let dir = tempfile::tempdir().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_nova")).arg("--state-dir").arg(dir.path()).args(["mcp-relay", "example"]).output().unwrap();
    assert_eq!(output.status.code(), Some(1)); assert!(output.stdout.is_empty());
    assert_eq!(output.stderr, b"mcp relay: core connection failed\n");
}

#[test]
fn relay_fails_safely_on_bad_handshake() {
    let dir = tempfile::tempdir().unwrap(); let listener = UnixListener::bind(dir.path().join("operator.sock")).unwrap();
    let server = thread::spawn(move || { let (mut socket, _) = listener.accept().unwrap(); let mut line = String::new(); BufReader::new(socket.try_clone().unwrap()).read_line(&mut line).unwrap(); socket.write_all(b"private-invalid\n").unwrap(); });
    let output = Command::new(env!("CARGO_BIN_EXE_nova")).arg("--state-dir").arg(dir.path()).args(["mcp-relay", "example"]).output().unwrap(); server.join().unwrap();
    assert_eq!(output.status.code(), Some(1)); assert!(output.stdout.is_empty());
    assert_eq!(output.stderr, b"mcp relay: core handshake failed\n");
}

#[test]
fn relay_fails_when_core_closes_with_stdin_open() {
    let dir = tempfile::tempdir().unwrap(); let listener = UnixListener::bind(dir.path().join("operator.sock")).unwrap();
    let server = thread::spawn(move || { let (mut socket, _) = listener.accept().unwrap(); let mut line = String::new(); BufReader::new(socket.try_clone().unwrap()).read_line(&mut line).unwrap(); socket.write_all(b"{\"id\":1,\"ok\":true}\n").unwrap(); });
    let mut child = Command::new(env!("CARGO_BIN_EXE_nova")).arg("--state-dir").arg(dir.path()).args(["mcp-relay", "example"]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let input = child.stdin.take().unwrap();
    let output = child.wait_with_output().unwrap(); drop(input); server.join().unwrap();
    assert_eq!(output.status.code(), Some(1)); assert!(output.stdout.is_empty());
    assert_eq!(output.stderr, b"mcp relay: core closed unexpectedly\n");
}
