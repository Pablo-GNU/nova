use nova_proto::*;
use serde_json::{json, Value};
use std::collections::BTreeMap;

fn env(m: Message) -> Envelope {
    Envelope::new("01J0000000000000000000000A", "win-desktop/wsl", None, m)
}

fn all_messages() -> Vec<Message> {
    vec![
        Message::Hello(Hello {
            node_id: "win-desktop".into(),
            client_version: "0.1.0".into(),
            protocol_version: 1,
            os: "windows".into(),
            child_nodes: vec!["win-desktop/wsl".into()],
        }),
        Message::HelloAck(HelloAck {
            accepted_version: 1,
            heartbeat_interval_secs: 15,
            server_time_ms: 1,
        }),
        Message::Heartbeat(Heartbeat { timestamp_ms: 5 }),
        Message::InventoryReport(InventoryReport {
            hostname: "h".into(),
            os: "linux".into(),
            os_version: "6".into(),
            arch: "x86_64".into(),
            user: "u".into(),
            cpu_cores: 8,
            ram_total_bytes: 1,
            disk_total_bytes: 2,
            ips: vec!["10.0.0.2".into()],
            tools: vec![Tool {
                name: "git".into(),
                version: Some("2".into()),
            }],
        }),
        Message::ExecRequest(ExecRequest {
            command: ExecCommand::Argv {
                program: "ls".into(),
                args: vec!["-l".into()],
            },
            cwd: Some("/".into()),
            env: BTreeMap::from([("A".into(), "b".into())]),
            stdin: true,
            timeout_secs: Some(10),
            max_output_bytes: Some(100),
        }),
        Message::ExecRequest(ExecRequest {
            command: ExecCommand::Shell {
                line: "echo hi".into(),
            },
            cwd: None,
            env: BTreeMap::new(),
            stdin: false,
            timeout_secs: None,
            max_output_bytes: None,
        }),
        Message::ExecStream(ExecStream {
            stream: StreamKind::Stderr,
            chunk: "aGk=".into(),
            seq: 3,
        }),
        Message::ExecStdin(ExecStdin {
            chunk: "aGk=".into(),
        }),
        Message::ExecCancel(ExecCancel {}),
        Message::ExecResult(ExecResult {
            exit_code: Some(0),
            signal: None,
            duration_ms: 12,
            truncated: false,
        }),
        Message::FsList(FsList {
            path: "/tmp".into(),
        }),
        Message::FsRead(FsRead {
            path: "/a".into(),
            offset: 0,
            length: 10,
        }),
        Message::FsWrite(FsWrite {
            path: "/a".into(),
            data: "aGk=".into(),
            seq: 0,
            unix_mode: Some(0o644),
            write_mode: WriteMode::Append,
        }),
        Message::FsMkdir(FsMkdir {
            path: "/a/b".into(),
            parents: true,
            unix_mode: None,
        }),
        Message::FsResult(FsResult {
            entries: Some(vec![FsEntry {
                name: "x".into(),
                kind: FsEntryKind::File,
                size: 1,
                mtime_ms: 2,
                unix_mode: 0o600,
            }]),
            data: None,
            seq: 0,
            last: true,
        }),
        Message::Error(ErrorPayload {
            code: ErrorCode::AlreadyBound,
            message: "no".into(),
            r#ref: Some("01J0000000000000000000000B".into()),
        }),
    ]
}

#[test]
fn roundtrip_every_kind() {
    for m in all_messages() {
        let e = env(m);
        let line = encode_line(&e).unwrap();
        assert_eq!(decode_line(&line).unwrap(), e);
        let frame = encode_frame(&e).unwrap();
        assert_eq!(decode_frame(&frame).unwrap(), e);
    }
}

#[test]
fn exact_field_names_and_type_strings() {
    let types: Vec<String> = all_messages()
        .into_iter()
        .map(|m| {
            let v: Value = serde_json::from_str(&encode_frame(&env(m)).unwrap()).unwrap();
            let mut keys: Vec<_> = v.as_object().unwrap().keys().cloned().collect();
            keys.sort();
            assert_eq!(keys, ["id", "node", "payload", "ref", "type", "v"]);
            assert_eq!(v["v"], 1);
            assert_eq!(v["node"], "win-desktop/wsl");
            assert!(v["ref"].is_null());
            assert!(v["payload"].is_object());
            v["type"].as_str().unwrap().to_string()
        })
        .collect();
    let mut want = vec![
        "hello",
        "hello_ack",
        "heartbeat",
        "inventory.report",
        "exec.request",
        "exec.request",
        "exec.stream",
        "exec.stdin",
        "exec.cancel",
        "exec.result",
        "fs.list",
        "fs.read",
        "fs.write",
        "fs.mkdir",
        "fs.result",
        "error",
    ];
    let mut got: Vec<&str> = types.iter().map(String::as_str).collect();
    want.sort();
    got.sort();
    assert_eq!(got, want);
}

#[test]
fn error_codes_wire_names() {
    for (c, s) in [
        (ErrorCode::NotFound, "not_found"),
        (ErrorCode::Denied, "denied"),
        (ErrorCode::Timeout, "timeout"),
        (ErrorCode::Offline, "offline"),
        (ErrorCode::Invalid, "invalid"),
        (ErrorCode::AlreadyBound, "already_bound"),
        (ErrorCode::Internal, "internal"),
    ] {
        assert_eq!(serde_json::to_value(c).unwrap(), json!(s));
    }
}

#[test]
fn decodes_design_example_with_ref() {
    let s = r#"{"v":1,"id":"A","node":"n","type":"exec.cancel","ref":"B","payload":{}}"#;
    let e = decode_frame(s).unwrap();
    assert_eq!(e.r#ref.as_deref(), Some("B"));
    assert_eq!(e.message, Message::ExecCancel(ExecCancel {}));
}

#[test]
fn rejects_unknown_version() {
    let s =
        r#"{"v":2,"id":"A","node":"n","type":"heartbeat","ref":null,"payload":{"timestamp_ms":1}}"#;
    assert!(matches!(
        decode_frame(s),
        Err(ProtoError::UnsupportedVersion(2))
    ));
    // even if the rest is unknown to this version
    let s = r#"{"v":9,"id":"A","node":"n","type":"future.kind","ref":null,"payload":{}}"#;
    assert!(matches!(
        decode_frame(s),
        Err(ProtoError::UnsupportedVersion(9))
    ));
}

#[test]
fn rejects_malformed() {
    for s in [
        "",
        "not json",
        "[]",
        r#"{"id":"A"}"#,
        r#"{"v":1,"id":"A","node":"n","type":"nope","ref":null,"payload":{}}"#,
        r#"{"v":1,"id":"A","node":"n","type":"heartbeat","ref":null,"payload":{}}"#, // missing required field
        r#"{"v":1,"id":"A","node":"n","type":"heartbeat","ref":null}"#,
        r#"{"v":"1","id":"A","node":"n","type":"heartbeat","ref":null,"payload":{"timestamp_ms":1}}"#,
    ] {
        assert!(
            matches!(decode_frame(s), Err(ProtoError::Malformed(_))),
            "{s}"
        );
    }
}

#[test]
fn line_encoding_has_single_trailing_newline_and_no_embedded() {
    let e = env(Message::ExecRequest(ExecRequest {
        command: ExecCommand::Shell {
            line: "a\nb\r\n\"c\"".into(),
        },
        cwd: None,
        env: BTreeMap::new(),
        stdin: false,
        timeout_secs: None,
        max_output_bytes: None,
    }));
    let line = encode_line(&e).unwrap();
    assert!(line.ends_with('\n'));
    assert_eq!(line.matches('\n').count(), 1);
    assert!(!line.contains('\r'));
    let frame = encode_frame(&e).unwrap();
    assert!(!frame.contains('\n'));
    assert_eq!(line, format!("{frame}\n"));
    assert_eq!(decode_line(&line).unwrap(), e);
    assert_eq!(decode_line(line.trim_end_matches('\n')).unwrap(), e);
    assert_eq!(decode_line(&line.replace('\n', "\r\n")).unwrap(), e);
}

#[test]
fn line_rejects_embedded_newline() {
    let s = "{\"v\":1,\n\"id\":\"A\"}\n";
    assert!(matches!(decode_line(s), Err(ProtoError::Framing(_))));
}

#[test]
fn rejects_unknown_payload_field_even_when_required_present() {
    for s in [
        r#"{"v":1,"id":"A","node":"n","type":"heartbeat","ref":null,"payload":{"timestamp_ms":1,"x":1}}"#,
        // misspelled optional safety limits
        r#"{"v":1,"id":"A","node":"n","type":"exec.request","ref":null,"payload":{"command":{"kind":"shell","line":"x"},"cwd":null,"env":{},"stdin":false,"timeout_secs":null,"max_output_bytes":null,"timeout_sec":5}}"#,
        r#"{"v":1,"id":"A","node":"n","type":"exec.request","ref":null,"payload":{"command":{"kind":"shell","line":"x"},"cwd":null,"env":{},"stdin":false,"timeout_secs":null,"max_output":5}}"#,
        // nested internally-tagged command
        r#"{"v":1,"id":"A","node":"n","type":"exec.request","ref":null,"payload":{"command":{"kind":"shell","line":"x","extra":1},"cwd":null,"env":{},"stdin":false,"timeout_secs":null,"max_output_bytes":null}}"#,
        r#"{"v":1,"id":"A","node":"n","type":"exec.cancel","ref":"B","payload":{"x":1}}"#,
        r#"{"v":1,"id":"A","node":"n","type":"fs.mkdir","ref":null,"payload":{"path":"/a","parents":true,"unix_mode":null,"mode":null,"extra":1}}"#,
    ] {
        assert!(
            matches!(decode_frame(s), Err(ProtoError::Malformed(_))),
            "{s}"
        );
    }
}

#[test]
fn rejects_unknown_top_level_field() {
    let s = r#"{"v":1,"id":"A","node":"n","type":"heartbeat","ref":null,"payload":{"timestamp_ms":1},"extra":true}"#;
    assert!(matches!(decode_frame(s), Err(ProtoError::Malformed(_))));
    assert!(matches!(
        decode_line(&format!("{s}\n")),
        Err(ProtoError::Malformed(_))
    ));
}

#[test]
fn line_rejects_lone_trailing_cr() {
    let e = env(Message::Heartbeat(Heartbeat { timestamp_ms: 1 }));
    let frame = encode_frame(&e).unwrap();
    assert!(matches!(
        decode_line(&format!("{frame}\r")),
        Err(ProtoError::Framing(_))
    ));
    assert_eq!(decode_line(&format!("{frame}\r\n")).unwrap(), e);
}

#[test]
fn line_rejects_interior_carriage_return() {
    let e = env(Message::Heartbeat(Heartbeat { timestamp_ms: 1 }));
    let frame = encode_frame(&e).unwrap();
    let bad = frame.replacen("\"id\"", "\r\"id\"", 1);
    for s in [bad.clone(), format!("{bad}\n"), format!("{bad}\r\n")] {
        assert!(
            matches!(decode_line(&s), Err(ProtoError::Framing(_))),
            "{s:?}"
        );
    }
}

#[test]
fn unix_mode_wire_name_and_constants() {
    let v = serde_json::to_value(FsMkdir {
        path: "/a".into(),
        parents: false,
        unix_mode: Some(0o755),
    })
    .unwrap();
    assert_eq!(v["unix_mode"], 0o755);
    assert!(v.get("mode").is_none());
    assert_eq!(OFFLINE_MISSED_HEARTBEATS, 3);
}
