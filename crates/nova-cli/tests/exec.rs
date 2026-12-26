#![cfg(unix)]
use std::{
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixListener,
    process::{Command, Output, Stdio},
    sync::RwLock,
    time::{Duration, Instant},
};

static SPAWN_LOCK: RwLock<()> = RwLock::new(());

fn output(command: &mut Command) -> Output {
    command.stdin(Stdio::null());
    command.stdout(Stdio::piped());
    command.stderr(Stdio::piped());
    let child = {
        let _guard = SPAWN_LOCK.read().unwrap();
        command.spawn().unwrap()
    };
    child.wait_with_output().unwrap()
}

fn run(events: &[&str], args: &[&str]) -> (std::process::Output, Option<serde_json::Value>) {
    let tmp = tempfile::tempdir().unwrap();
    let listener = UnixListener::bind(tmp.path().join("operator.sock")).unwrap();
    listener.set_nonblocking(true).unwrap();
    let events: Vec<String> = events.iter().map(|s| s.to_string()).collect();
    let server = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut socket = loop {
            match listener.accept() {
                Ok((socket, _)) => break socket,
                Err(e)
                    if e.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < deadline =>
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
        let request = serde_json::from_str(&line).unwrap();
        for event in events {
            writeln!(socket, "{event}").unwrap();
        }
        Some(request)
    });
    let output = output(
        Command::new("timeout")
            .args(["20", env!("CARGO_BIN_EXE_nova"), "--state-dir"])
            .arg(tmp.path())
            .args(args),
    );
    (output, server.join().unwrap())
}

#[test]
fn closed_stdout_exits_quietly() {
    for (args, response) in [
        (
            vec!["inventory", "desk"],
            serde_json::json!({"id":1,"ok":true,"inventory":{"hostname":"x".repeat(65536)}}),
        ),
        (
            vec!["exec", "desk", "--", "true"],
            serde_json::json!({"id":1,"event":"stdout","data":"x".repeat(65536)}),
        ),
        (
            vec!["fs", "cat", "desk", "/"],
            serde_json::json!({"id":1,"ok":true,"data_base64":"eA=="}),
        ),
        (
            vec!["fs", "ls", "desk", "/"],
            serde_json::json!({"id":1,"ok":true,"entries":[]}),
        ),
        (
            vec!["node", "list"],
            serde_json::json!({"id":1,"ok":true,"nodes":[]}),
        ),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let listener = UnixListener::bind(tmp.path().join("operator.sock")).unwrap();
        // Prevent another fork from inheriting the reader before it is closed.
        let writer = {
            let _guard = SPAWN_LOCK.write().unwrap();
            let (reader, writer) = std::io::pipe().unwrap();
            drop(reader);
            writer
        };
        let child = {
            let _guard = SPAWN_LOCK.read().unwrap();
            Command::new("timeout")
                .args(["20", env!("CARGO_BIN_EXE_nova"), "--state-dir"])
                .arg(tmp.path())
                .args(&args)
                .stdout(Stdio::from(writer))
                .stderr(Stdio::piped())
                .spawn()
                .unwrap()
        };
        let (mut socket, _) = listener.accept().unwrap();
        let mut request = String::new();
        BufReader::new(&socket).read_line(&mut request).unwrap();
        writeln!(socket, "{response}").unwrap();
        let output = child.wait_with_output().unwrap();
        assert_eq!(
            output.status.code(),
            Some(141),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            output.stderr.is_empty(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn cleanup_responses() {
    for (event, expected) in [
        (
            r#"{"id":1,"ok":true,"event":"exit","code":256}"#,
            "remote exit code 256\n",
        ),
        (
            r#"{"id":1,"ok":true,"event":"exit","code":null}"#,
            "remote process ended without an exit code\n",
        ),
    ] {
        let (out, _) = run(&[event], &["exec", "desk", "--", "true"]);
        assert_eq!(out.status.code(), Some(1));
        assert!(out.stdout.is_empty());
        assert_eq!(out.stderr, expected.as_bytes());
    }
    let (out, _) = run(
        &[r#"{"id":1,"ok":false,"error":{"code":"bad\u001b","message":"no\u001b"}}"#],
        &["fs", "ls", "desk", "/"],
    );
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
    assert_eq!(out.stderr, "bad�: no�\n".as_bytes());
    let (out, _) = run(
        &[r#"{"id":1,"ok":true,"inventory":{"hostname":"host"}}"#],
        &["inventory", "desk"],
    );
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(out.stdout, b"Hostname: host\n");
    assert!(out.stderr.is_empty());
}

#[test]
fn cleanup_missing_socket_and_file() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("input");
    std::fs::write(&file, b"hello").unwrap();
    for args in [
        vec!["fs", "ls", "desk", "/"],
        vec!["fs", "cat", "desk", "/"],
        vec!["fs", "put", "desk", file.to_str().unwrap(), "/"],
    ] {
        let out = output(
            Command::new("timeout")
                .args(["20", env!("CARGO_BIN_EXE_nova"), "--state-dir"])
                .arg(tmp.path())
                .args(args),
        );
        assert_eq!(out.status.code(), Some(1));
        assert!(out.stdout.is_empty());
        assert_eq!(
            String::from_utf8(out.stderr).unwrap(),
            format!(
                "core is not running (no operator socket at {})\n",
                tmp.path().join("operator.sock").display()
            )
        );
    }
    let missing = tmp.path().join("missing");
    let out = output(
        Command::new("timeout")
            .args(["20", env!("CARGO_BIN_EXE_nova"), "--state-dir"])
            .arg(tmp.path())
            .args(["fs", "put", "desk"])
            .arg(&missing)
            .arg("/"),
    );
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
    assert_eq!(
        String::from_utf8(out.stderr).unwrap(),
        format!(
            "cannot read {}: {}\n",
            missing.display(),
            std::fs::File::open(&missing).unwrap_err()
        )
    );
}

#[test]
fn child_list_and_approve() {
    let (out, _) = run(
        &[
            r#"{"id":1,"ok":true,"nodes":[{"id":"parent/wsl","parent":"parent\u001b","role":"node","status":"offline","last_seen":null},{"id":"parent","parent":null,"role":"node","status":"online","last_seen":null}]}"#,
        ],
        &["node", "list"],
    );
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(out.stdout, "ID\tPARENT\tROLE\tSTATUS\tLAST SEEN\nparent/wsl\tparent�\tnode\toffline\tnever\nparent\t-\tnode\tonline\tnever\n".as_bytes());
    assert!(out.stderr.is_empty());
    let (out, _) = run(
        &[
            r#"{"id":1,"ok":true,"pending":[{"id":"parent/wsl","parent":"parent\u001b","name":"WSL","address":"via parent","os":"linux","user":"u","fingerprint":"child:parent/wsl","app":"client","expires_at":1}]}"#,
        ],
        &["node", "list", "--pending"],
    );
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(out.stdout, "ID\tNAME\tADDRESS\tOS\tUSER\tFINGERPRINT\nparent/wsl\tWSL\tvia parent\tlinux\tu\tvia parent�\n".as_bytes());
    assert!(out.stderr.is_empty());
    let (out, req) = run(
        &[r#"{"id":1,"ok":true,"node":{"id":"parent/wsl","role":"node"}}"#],
        &["node", "approve", "parent/wsl"],
    );
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(out.stdout, b"approved parent/wsl as node\n");
    assert!(out.stderr.is_empty());
    assert!(req.unwrap().get("fingerprint").is_none());
}

#[test]
fn cleanup_valid_fingerprint() {
    let fingerprint = "a".repeat(96);
    let response = serde_json::json!({"id":1,"ok":true,"pending":[{"id":"desk","name":"Desk","address":"host","os":"linux","user":"u","fingerprint":fingerprint,"app":"client","expires_at":1}]}).to_string();
    let (out, _) = run(&[&response], &["node", "list", "--pending"]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        format!(
            "ID\tNAME\tADDRESS\tOS\tUSER\tFINGERPRINT\ndesk\tDesk\thost\tlinux\tu\t{}\n",
            fingerprint
        )
    );
    assert!(out.stderr.is_empty());
}

#[test]
fn fs_stat_output_and_error() {
    let (out, request) = run(
        &[
            r#"{"id":1,"ok":true,"stat":{"kind":"file\u001b","size":3,"mtime_ms":1000,"unix_mode":420,"readonly":false}}"#,
        ],
        &["fs", "stat", "desk", "/tmp"],
    );
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(
        out.stdout,
        "KIND: file�\nSIZE: 3\nMTIME: 1970-01-01 00:00:01\nMODE: 0644\nREADONLY: false\n"
            .as_bytes()
    );
    assert!(out.stderr.is_empty());
    assert_eq!(
        request.unwrap(),
        serde_json::json!({"id":1,"op":"fs","action":"stat","node":"desk","path":"/tmp"})
    );
    let (out, _) = run(
        &[r#"{"id":1,"ok":false,"error":{"code":"unsupported","message":"old client"}}"#],
        &["fs", "stat", "desk", "/tmp"],
    );
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
    assert_eq!(out.stderr, b"unsupported: old client\n");
}

#[test]
fn fs_list_and_error() {
    let (out, request) = run(
        &[
            r#"{"id":1,"ok":true,"entries":[{"name":"bad\u001b","kind":"unknown","size":3,"mtime":42}]}"#,
        ],
        &["fs", "ls", "desk", "/tmp"],
    );
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(
        out.stdout,
        "KIND\tNAME\tSIZE\tMTIME\nunknown\tbad�\t3\t1970-01-01 00:00:00\n".as_bytes()
    );
    assert!(out.stderr.is_empty());
    let request = request.unwrap();
    assert_eq!(request["op"], "fs");
    assert_eq!(request["action"], "list");
    assert_eq!(request["node"], "desk");
    assert_eq!(request["path"], "/tmp");
    let (out, _) = run(
        &[r#"{"id":1,"ok":false,"error":{"code":"denied","message":"no access"}}"#],
        &["fs", "ls", "desk", "/tmp"],
    );
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
    assert_eq!(out.stderr, b"denied: no access\n");
}

#[test]
fn fs_cat_chunks_empty_and_error() {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    let tmp = tempfile::tempdir().unwrap();
    let listener = UnixListener::bind(tmp.path().join("operator.sock")).unwrap();
    listener.set_nonblocking(true).unwrap();
    let server = std::thread::spawn(move || {
        let mut requests = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(20);
        for data in [
            Some(vec![0xff; 262144]),
            Some(vec![0, 27, 10]),
            Some(vec![]),
            None,
        ] {
            let mut socket = loop {
                match listener.accept() {
                    Ok((socket, _)) => break socket,
                    Err(e)
                        if e.kind() == std::io::ErrorKind::WouldBlock
                            && Instant::now() < deadline =>
                    {
                        std::thread::sleep(Duration::from_millis(10))
                    }
                    Err(e) => panic!("accept: {e}"),
                }
            };
            socket
                .set_read_timeout(Some(Duration::from_secs(20)))
                .unwrap();
            let mut line = String::new();
            BufReader::new(&socket).read_line(&mut line).unwrap();
            requests.push(serde_json::from_str::<serde_json::Value>(&line).unwrap());
            let response = match data {
                Some(data) => {
                    serde_json::json!({"id":1,"ok":true,"data_base64":STANDARD.encode(data)})
                }
                None => {
                    serde_json::json!({"id":1,"ok":false,"error":{"code":"denied","message":"no access"}})
                }
            };
            writeln!(socket, "{response}").unwrap();
        }
        requests
    });
    let invoke = || {
        output(
            Command::new("timeout")
                .args(["20", env!("CARGO_BIN_EXE_nova"), "--state-dir"])
                .arg(tmp.path())
                .args(["fs", "cat", "desk", "/file"]),
        )
    };
    let out = invoke();
    let mut expected = vec![0xff; 262144];
    expected.extend([0, 27, 10]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(out.stdout, expected);
    assert!(out.stderr.is_empty());
    let out = invoke();
    assert_eq!(out.status.code(), Some(0));
    assert!(out.stdout.is_empty());
    assert!(out.stderr.is_empty());
    let out = invoke();
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
    assert_eq!(out.stderr, b"denied: no access\n");
    let requests = server.join().unwrap();
    for (request, offset) in requests.iter().zip([0, 262144, 0, 0]) {
        assert_eq!(
            *request,
            serde_json::json!({"id":1,"op":"fs","action":"read","node":"desk","path":"/file","offset":offset,"length":262144})
        );
    }
}

#[test]
fn fs_put_chunks_empty_and_error() {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("input");
    let listener = UnixListener::bind(tmp.path().join("operator.sock")).unwrap();
    listener.set_nonblocking(true).unwrap();
    let server = std::thread::spawn(move || {
        let mut requests = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(20);
        for index in 0..4 {
            let mut socket = loop {
                match listener.accept() {
                    Ok((socket, _)) => break socket,
                    Err(e)
                        if e.kind() == std::io::ErrorKind::WouldBlock
                            && Instant::now() < deadline =>
                    {
                        std::thread::sleep(Duration::from_millis(10))
                    }
                    Err(e) => panic!("accept: {e}"),
                }
            };
            socket
                .set_read_timeout(Some(Duration::from_secs(20)))
                .unwrap();
            let mut line = String::new();
            BufReader::new(&socket).read_line(&mut line).unwrap();
            requests.push(serde_json::from_str::<serde_json::Value>(&line).unwrap());
            let response = if index == 3 {
                serde_json::json!({"id":1,"ok":false,"error":{"code":"denied","message":"no access"}})
            } else {
                serde_json::json!({"id":1,"ok":true})
            };
            writeln!(socket, "{response}").unwrap();
        }
        requests
    });
    let invoke = |overwrite: bool| {
        let mut command = Command::new("timeout");
        command
            .args(["20", env!("CARGO_BIN_EXE_nova"), "--state-dir"])
            .arg(tmp.path())
            .args(["fs", "put", "desk"])
            .arg(&file)
            .arg("/file");
        if overwrite {
            command.arg("--overwrite");
        }
        output(&mut command)
    };
    std::fs::write(&file, vec![7; 32769]).unwrap();
    let out = invoke(true);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.stdout, b"wrote 32769 bytes to desk:/file\n");
    assert!(out.stderr.is_empty());
    std::fs::write(&file, []).unwrap();
    let out = invoke(false);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(out.stdout, b"wrote 0 bytes to desk:/file\n");
    assert!(out.stderr.is_empty());
    std::fs::write(&file, vec![9; 32769]).unwrap();
    let out = invoke(false);
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
    assert_eq!(out.stderr, b"denied: no access\n");
    let requests = server.join().unwrap();
    for (i, request) in requests.iter().enumerate() {
        assert_eq!(request["action"], "write");
        assert_eq!(request["node"], "desk");
        assert_eq!(request["path"], "/file");
        assert_eq!(request["seq"], if i == 1 { 1 } else { 0 });
        assert_eq!(request["last"], i == 1 || i == 2);
        assert_eq!(
            request["write_mode"],
            if i < 2 { "overwrite" } else { "create" }
        );
        assert_eq!(
            STANDARD
                .decode(request["data_base64"].as_str().unwrap())
                .unwrap()
                .len(),
            [32768, 1, 0, 32768][i]
        );
    }
    assert_eq!(requests[0]["transfer"], requests[1]["transfer"]);
}

#[test]
fn inventory_summary_and_json() {
    let inventory = serde_json::json!({"hostname":"host\u{1b}","os":"linux","os_version":"1","arch":"x86","user":"u\nser","cpu_cores":4,"ram_total_bytes":1024,"disk_total_bytes":2048,"ips":["1\t2"],"tools":[{"name":"tool\u{1b}","version":"v\n1"}],"extra":"kept"});
    let response = serde_json::json!({"id":1,"ok":true,"inventory":inventory}).to_string();
    let (out, request) = run(&[&response], &["inventory", "desk"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.stderr, b"");
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "Hostname: host�\nOS: linux 1\nArch: x86\nUser: u�ser\nCPU cores: 4\nMemory: 1024 bytes\nDisk: 2048 bytes\nIPs: 1�2\nTools: tool� v�1\n");
    let request = request.unwrap();
    assert_eq!(request["op"], "inventory");
    assert_eq!(request["node"], "desk");
    let (out, _) = run(&[&response], &["inventory", "desk", "--json"]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(out.stderr, b"");
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        format!("{}\n", serde_json::to_string_pretty(&inventory).unwrap())
    );
}

#[test]
fn inventory_refresh_updated_time() {
    let (out, request) = run(
        &[r#"{"id":1,"ok":true,"updated_at":1,"inventory":{"hostname":"host"}}"#],
        &["inventory", "desk", "--refresh"],
    );
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(
        out.stdout,
        b"Updated: 1970-01-01 00:00:01\nHostname: host\n"
    );
    assert!(out.stderr.is_empty());
    assert_eq!(request.unwrap()["refresh"], true);
}

#[test]
fn inventory_errors() {
    for message in ["unknown node desk", "no inventory for desk"] {
        let response =
            serde_json::json!({"id":1,"ok":false,"error":{"code":"not_found","message":message}})
                .to_string();
        let (out, _) = run(&[&response], &["inventory", "desk"]);
        assert_eq!(out.status.code(), Some(1));
        assert!(out.stdout.is_empty());
        assert_eq!(
            String::from_utf8(out.stderr).unwrap(),
            format!("not_found: {message}\n")
        );
    }
}

#[test]
fn exec_stream_and_options() {
    let (out, request) = run(
        &[
            r#"{"id":1,"event":"accepted"}"#,
            r#"{"id":1,"event":"stdout","data":"hello\u001b[31m"}"#,
            r#"{"id":1,"event":"stderr","data":"bad\n"}"#,
            r#"{"id":1,"ok":true,"event":"exit","code":3,"timed_out":false,"cancelled":false}"#,
        ],
        &[
            "exec",
            "desk",
            "--cwd",
            "/tmp",
            "--timeout",
            "9",
            "--queue",
            "60",
            "--",
            "echo",
            "--help",
        ],
    );
    assert_eq!(
        out.status.code(),
        Some(3),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.stdout, b"hello\x1b[31m");
    assert_eq!(out.stderr, b"bad\n");
    let req = request.unwrap();
    assert_eq!(req["op"], "exec");
    assert_eq!(req["node"], "desk");
    assert_eq!(req["argv"], serde_json::json!(["echo", "--help"]));
    assert_eq!(req["cwd"], "/tmp");
    assert_eq!(req["timeout_secs"], 9);
    assert_eq!(req["queue_ttl_secs"], 60);
}

#[test]
fn exec_terminal_events() {
    for (events, code, stderr) in [
        (
            vec![
                r#"{"id":1,"event":"queued"}"#,
                r#"{"id":1,"ok":true,"event":"exit","code":0,"timed_out":false,"cancelled":false}"#,
            ],
            0,
            "queued for desk\n",
        ),
        (
            vec![
                r#"{"id":1,"event":"accepted"}"#,
                r#"{"id":1,"ok":true,"event":"exit","code":null,"timed_out":true,"cancelled":false}"#,
            ],
            124,
            "timed out\n",
        ),
        (
            vec![
                r#"{"id":1,"event":"accepted"}"#,
                r#"{"id":1,"ok":true,"event":"exit","code":null,"timed_out":false,"cancelled":true}"#,
            ],
            130,
            "",
        ),
        (
            vec![r#"{"id":1,"ok":false,"error":{"code":"offline","message":"node offline"}}"#],
            1,
            "offline: node offline\n",
        ),
        (
            vec![r#"{"id":1,"event":"accepted"}"#],
            1,
            "core closed the connection\n",
        ),
    ] {
        let (out, _) = run(&events, &["exec", "desk", "--", "true"]);
        assert_eq!(
            out.status.code(),
            Some(code),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(out.stdout.is_empty());
        assert_eq!(out.stderr, stderr.as_bytes());
    }
}
