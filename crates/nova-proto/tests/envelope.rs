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
            protocol_minor: 0,
            app: None,
            capabilities: None,
        }),
        Message::Hello(Hello {
            node_id: "win-desktop-control".into(),
            client_version: "0.1.0".into(),
            protocol_version: 1,
            os: "windows".into(),
            child_nodes: vec![],
            protocol_minor: 1,
            app: Some("control".into()),
            capabilities: Some(Capabilities {
                audio_in: Some(AudioIn {
                    codecs: vec!["opus".into(), "pcm16".into()],
                    sample_rates: vec![16000],
                    channels: 1,
                    frame_ms: vec![20],
                }),
                audio_out: Some(AudioOut {
                    codecs: vec!["opus".into()],
                    sample_rates: vec![24000, 16000],
                    channels: 1,
                }),
                text_in: true,
                text_out: true,
                screen: Some(Screen {
                    width: 480,
                    height: 320,
                    color: "rgba8".into(),
                    fps_max: 30,
                }),
                leds: None,
                button: false,
                wake_word: Some(WakeWord {
                    local: true,
                    phrases: vec!["hola nova".into()],
                    model: Some("nova-es-en-v1".into()),
                }),
                follow_up: true,
                avatar: Some(AvatarCaps {
                    formats: vec!["nvav1-rgba8".into()],
                    storage_bytes: 33554432,
                    installed: vec![InstalledAvatar {
                        id: "nova.default".into(),
                        version: "1".into(),
                        variant: "m".into(),
                        sha256: "ab".into(),
                    }],
                }),
                limits: Some(CapabilityLimits {
                    max_envelope_bytes: Some(1048576),
                    max_frame_bytes: Some(4096),
                }),
                language: Some("es-ES".into()),
            }),
        }),
        Message::HelloAck(HelloAck {
            accepted_version: 1,
            heartbeat_interval_secs: 15,
            server_time_ms: 1,
            accepted_minor: 0,
            features: vec![],
            limits: None,
        }),
        Message::HelloAck(HelloAck {
            accepted_version: 1,
            heartbeat_interval_secs: 15,
            server_time_ms: 1,
            accepted_minor: 1,
            features: vec!["binary_frames".into()],
            limits: Some(AckLimits {
                max_listen_secs: Some(30),
                follow_up_secs: Some(8),
                confirm_timeout_secs: Some(60),
                rate_limit_per_min: Some(120),
            }),
        }),
        Message::Unknown(UnknownMessage {
            type_name: "control.wake".into(),
            payload: json!({"phrase": "hola nova"}),
        }),
        Message::Heartbeat(Heartbeat { timestamp_ms: 5 }),
        Message::InventoryRequest(InventoryRequest {}),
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
            eof: true,
        }),
        Message::ExecCancel(ExecCancel {}),
        Message::ExecResult(ExecResult {
            exit_code: Some(0),
            signal: None,
            duration_ms: 12,
            truncated: false,
            timed_out: true,
            cancelled: true,
        }),
        Message::FsList(FsList {
            path: "/tmp".into(),
        }),
        Message::FsStat(FsStat {
            path: "/tmp".into(),
        }),
        Message::FsStatResult(FsStatResult {
            kind: FsEntryKind::File,
            size: 3,
            mtime_ms: 42,
            unix_mode: 0o644,
            readonly: false,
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
            last: false,
            transfer: Some("first".into()),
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
        "hello",
        "hello_ack",
        "hello_ack",
        "control.wake",
        "heartbeat",
        "inventory.report",
        "inventory.request",
        "exec.request",
        "exec.request",
        "exec.stream",
        "exec.stdin",
        "exec.cancel",
        "exec.result",
        "fs.list",
        "fs.stat",
        "fs.stat.result",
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
        (ErrorCode::Unsupported, "unsupported"),
        (ErrorCode::Busy, "busy"),
        (ErrorCode::RateLimited, "rate_limited"),
        (ErrorCode::Limit, "limit"),
        (ErrorCode::Unauthorized, "unauthorized"),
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
        r#"{"v":1,"id":"A","node":"n","ref":null,"payload":{}}"#, // no type
        r#"{"v":1,"id":"A","node":"n","type":7,"ref":null,"payload":{}}"#,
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
fn unknown_payload_fields_are_ignored_on_every_kind() {
    for m in all_messages() {
        if matches!(m, Message::Unknown(_)) {
            continue;
        }
        let e = env(m);
        let mut v: Value = serde_json::from_str(&encode_frame(&e).unwrap()).unwrap();
        v["payload"]["zz_future"] = json!({"a": [1, 2]});
        let got = decode_frame(&v.to_string()).unwrap();
        assert_eq!(got, e);
    }
}

#[test]
fn unknown_fields_ignored_in_nested_and_envelope() {
    let s = r#"{"v":1,"id":"A","node":"n","type":"exec.request","ref":null,"future":1,"payload":{"command":{"kind":"shell","line":"x","extra":1},"cwd":null,"env":{},"stdin":false,"timeout_secs":null,"max_output_bytes":null,"timeout_sec":5}}"#;
    let e = decode_frame(s).unwrap();
    let Message::ExecRequest(r) = e.message else {
        panic!("not exec.request")
    };
    assert_eq!(r.command, ExecCommand::Shell { line: "x".into() });
    // the misspelled limit is ignored: absent, not 5
    assert_eq!(r.timeout_secs, None);
    let s = r#"{"v":1,"id":"A","node":"n","type":"heartbeat","ref":null,"payload":{"timestamp_ms":1},"extra":true}"#;
    assert!(decode_frame(s).is_ok());
    assert!(decode_line(&format!("{s}\n")).is_ok());
}

#[test]
fn unknown_type_decodes_to_unknown_keeping_raw_type() {
    let s = r#"{"v":1,"id":"A","node":"n","type":"future.kind","ref":null,"payload":{"a":1}}"#;
    let e = decode_frame(s).unwrap();
    assert_eq!(
        e.message,
        Message::Unknown(UnknownMessage {
            type_name: "future.kind".into(),
            payload: json!({"a": 1}),
        })
    );
    // control kinds are not defined in phase 1: they are Unknown too
    let s = r#"{"v":1,"id":"A","node":"c","type":"control.wake","ref":null,"payload":{}}"#;
    assert!(matches!(
        decode_frame(s).unwrap().message,
        Message::Unknown(_)
    ));
    // re-encoding preserves the type string
    let again: Value = serde_json::from_str(&encode_frame(&e).unwrap()).unwrap();
    assert_eq!(again["type"], "future.kind");
    assert_eq!(again["payload"], json!({"a": 1}));
    // a missing payload on an unknown type is tolerated
    let s = r#"{"v":1,"id":"A","node":"n","type":"future.kind","ref":"B"}"#;
    let e = decode_frame(s).unwrap();
    assert_eq!(e.r#ref.as_deref(), Some("B"));
    assert!(matches!(e.message, Message::Unknown(_)));
}

#[test]
fn unknown_enum_values_map_to_unknown() {
    assert_eq!(
        serde_json::from_value::<ErrorCode>(json!("brand_new")).unwrap(),
        ErrorCode::Unknown
    );
    assert_eq!(
        serde_json::from_value::<StreamKind>(json!("stdlog")).unwrap(),
        StreamKind::Unknown
    );
    assert_eq!(
        serde_json::from_value::<WriteMode>(json!("truncate")).unwrap(),
        WriteMode::Unknown
    );
    assert_eq!(
        serde_json::from_value::<FsEntryKind>(json!("wormhole")).unwrap(),
        FsEntryKind::Unknown
    );
    assert_eq!(
        serde_json::from_value::<ExecCommand>(json!({"kind": "wasm", "module": "x"})).unwrap(),
        ExecCommand::Unknown
    );
    // known values still decode to themselves
    assert_eq!(
        serde_json::from_value::<ErrorCode>(json!("denied")).unwrap(),
        ErrorCode::Denied
    );
    // inside a full message
    let s = r#"{"v":1,"id":"A","node":"n","type":"error","ref":null,"payload":{"code":"teapot","message":"m","ref":null}}"#;
    let Message::Error(p) = decode_frame(s).unwrap().message else {
        panic!()
    };
    assert_eq!(p.code, ErrorCode::Unknown);
}

#[test]
fn exec_eof_and_termination_fields_roundtrip_and_default() {
    for (kind, legacy, updated, fields) in [
        (
            "exec.stdin",
            json!({"chunk":"eA=="}),
            json!({"chunk":"eA==","eof":true}),
            vec!["eof"],
        ),
        (
            "exec.result",
            json!({"exit_code":null,"signal":"SIGKILL","duration_ms":1,"truncated":false}),
            json!({"exit_code":null,"signal":"SIGKILL","duration_ms":1,"truncated":false,"timed_out":true,"cancelled":true}),
            vec!["timed_out", "cancelled"],
        ),
    ] {
        for (payload, enabled) in [(legacy, false), (updated, true)] {
            let wire = json!({"v":1,"id":"A","node":"n","type":kind,"payload":payload});
            let e = decode_frame(&wire.to_string()).unwrap();
            let encoded: Value = serde_json::from_str(&encode_frame(&e).unwrap()).unwrap();
            for field in &fields {
                assert_eq!(
                    encoded["payload"].get(field),
                    enabled.then_some(&Value::Bool(true))
                );
            }
            assert_eq!(decode_frame(&encode_frame(&e).unwrap()).unwrap(), e);
            if enabled {
                let mut critical = e.clone();
                critical.crit = Some(fields.iter().map(|s| s.to_string()).collect());
                assert_eq!(critical.refusal(), None);
            }
        }
    }
    assert_eq!(PROTOCOL_MINOR, 21);
}

#[test]
fn chunked_write_wire_fields_and_legacy_default() {
    let legacy = r#"{"v":1,"id":"A","node":"n","type":"fs.write","payload":{"path":"/a","data":"","seq":0,"write_mode":"create"}}"#;
    let e = decode_frame(legacy).unwrap();
    let value: Value = serde_json::from_str(&encode_frame(&e).unwrap()).unwrap();
    assert_eq!(value["payload"]["last"], true);
    let chunk = r#"{"v":1,"id":"B","node":"n","type":"fs.write","crit":["last","transfer"],"payload":{"path":"/a","data":"","seq":1,"write_mode":"create","last":false,"transfer":"A"}}"#;
    let e = decode_frame(chunk).unwrap();
    assert_eq!(e.refusal(), None);
    let value: Value = serde_json::from_str(&encode_frame(&e).unwrap()).unwrap();
    assert_eq!(value["payload"]["last"], false);
    assert_eq!(value["payload"]["transfer"], "A");
    assert_eq!(PROTOCOL_MINOR, 21);
}

#[test]
fn higher_minor_is_tolerated() {
    assert_eq!(PROTOCOL_MINOR, 21);
    let s = r#"{"v":1,"id":"A","node":"c","type":"hello","ref":null,"payload":{"node_id":"c","client_version":"9","protocol_version":1,"protocol_minor":10,"os":"linux","child_nodes":[],"app":"control","new_thing":true}}"#;
    let Message::Hello(h) = decode_frame(s).unwrap().message else {
        panic!()
    };
    assert_eq!(h.protocol_minor, 10);
    assert_eq!(h.app.as_deref(), Some("control"));
    assert!(h.capabilities.is_none());
    let s = r#"{"v":1,"id":"A","node":"c","type":"hello_ack","ref":"B","payload":{"accepted_version":1,"accepted_minor":3,"heartbeat_interval_secs":15,"server_time_ms":1,"features":["x"],"limits":{"max_listen_secs":30,"new_limit":1}}}"#;
    let Message::HelloAck(a) = decode_frame(s).unwrap().message else {
        panic!()
    };
    assert_eq!(a.accepted_minor, 3);
    assert_eq!(a.features, ["x"]);
    assert_eq!(a.limits.unwrap().max_listen_secs, Some(30));
    // a different major is still rejected
    let s =
        r#"{"v":2,"id":"A","node":"c","type":"heartbeat","ref":null,"payload":{"timestamp_ms":1}}"#;
    assert!(matches!(
        decode_frame(s),
        Err(ProtoError::UnsupportedVersion(2))
    ));
}

#[test]
fn phase1_hello_without_new_fields_is_valid_and_serializes_compactly() {
    let s = r#"{"v":1,"id":"A","node":"p","type":"hello","ref":null,"payload":{"node_id":"p","client_version":"0.1.0","protocol_version":1,"os":"linux","child_nodes":[]}}"#;
    let Message::Hello(h) = decode_frame(s).unwrap().message else {
        panic!()
    };
    assert_eq!(h.protocol_minor, 0);
    assert_eq!(h.app, None);
    assert_eq!(h.capabilities, None);
    let v = serde_json::to_value(&h).unwrap();
    assert!(v.get("app").is_none());
    assert!(v.get("capabilities").is_none());
    assert!(
        v.get("protocol_minor").is_none(),
        "0 is omitted from the wire"
    );
    let s = r#"{"v":1,"id":"A","node":"p","type":"hello_ack","ref":"B","payload":{"accepted_version":1,"heartbeat_interval_secs":15,"server_time_ms":1}}"#;
    let Message::HelloAck(a) = decode_frame(s).unwrap().message else {
        panic!()
    };
    assert_eq!(a.accepted_minor, 0);
    assert!(a.features.is_empty());
    assert_eq!(a.limits, None);
    let v = serde_json::to_value(&a).unwrap();
    assert!(
        v.get("accepted_minor").is_none(),
        "0 is omitted from the wire"
    );
}

#[test]
fn nonzero_minors_are_serialized() {
    let hello = Message::Hello(Hello {
        node_id: "n".into(),
        client_version: "0.1.0".into(),
        protocol_version: 1,
        os: "linux".into(),
        child_nodes: vec![],
        protocol_minor: 3,
        app: None,
        capabilities: None,
    });
    let ack = Message::HelloAck(HelloAck {
        accepted_version: 1,
        heartbeat_interval_secs: 15,
        server_time_ms: 1,
        accepted_minor: 2,
        features: vec![],
        limits: None,
    });
    let v: Value = serde_json::from_str(&encode_frame(&env(hello)).unwrap()).unwrap();
    assert_eq!(v["payload"]["protocol_minor"], 3);
    let v: Value = serde_json::from_str(&encode_frame(&env(ack)).unwrap()).unwrap();
    assert_eq!(v["payload"]["accepted_minor"], 2);
}

#[test]
fn capabilities_are_tolerant() {
    let c: Capabilities = serde_json::from_value(json!({
        "audio_out": {"codecs": ["pcm16", "future-codec"], "sample_rates": [16000], "channels": 1},
        "leds": null, "screen": null, "future_cap": {"x": 1}
    }))
    .unwrap();
    assert!(c.audio_in.is_none() && c.screen.is_none() && c.leds.is_none());
    assert_eq!(c.audio_out.unwrap().codecs, ["pcm16", "future-codec"]);
    assert!(!c.button);
    let empty: Capabilities = serde_json::from_value(json!({})).unwrap();
    assert_eq!(empty, Capabilities::default());
}

#[test]
fn role_wire_names() {
    assert_eq!(serde_json::to_value(Role::Node).unwrap(), json!("node"));
    assert_eq!(
        serde_json::to_value(Role::Control).unwrap(),
        json!("control")
    );
    assert_eq!(
        serde_json::from_value::<Role>(json!("control")).unwrap(),
        Role::Control
    );
    // role is authority: an unknown value is an error, never a fallback
    assert!(serde_json::from_value::<Role>(json!("admin")).is_err());
    assert_eq!(Role::Node.as_str(), "node");
    assert_eq!(Role::Control.as_str(), "control");
}

#[test]
fn crit_roundtrips_and_is_omitted_when_absent() {
    let e = env(Message::Heartbeat(Heartbeat { timestamp_ms: 1 }));
    let v: Value = serde_json::from_str(&encode_frame(&e).unwrap()).unwrap();
    assert!(v.get("crit").is_none());
    assert!(e.unsupported_crit().is_empty());

    let s = r#"{"v":1,"id":"A","node":"n","type":"heartbeat","ref":null,"crit":["timestamp_ms"],"payload":{"timestamp_ms":1}}"#;
    let e = decode_frame(s).unwrap();
    assert_eq!(e.crit.as_deref(), Some(&["timestamp_ms".to_string()][..]));
    assert!(e.unsupported_crit().is_empty(), "understood field");
    assert_eq!(decode_frame(&encode_frame(&e).unwrap()).unwrap(), e);

    let s = r#"{"v":1,"id":"A","node":"n","type":"exec.request","ref":null,"crit":["timeout_secs","sandbox"],"payload":{"command":{"kind":"shell","line":"x"},"cwd":null,"env":{},"stdin":false,"timeout_secs":null,"max_output_bytes":null,"sandbox":"strict"}}"#;
    let e = decode_frame(s).unwrap();
    assert_eq!(e.unsupported_crit(), ["sandbox"]);

    // unknown type: every crit name is unsupported
    let s =
        r#"{"v":1,"id":"A","node":"n","type":"future.kind","ref":null,"crit":["a"],"payload":{}}"#;
    assert_eq!(decode_frame(s).unwrap().unsupported_crit(), ["a"]);

    // crit must be a list of strings
    let s = r#"{"v":1,"id":"A","node":"n","type":"heartbeat","ref":null,"crit":"x","payload":{"timestamp_ms":1}}"#;
    assert!(matches!(decode_frame(s), Err(ProtoError::Malformed(_))));
}

#[test]
fn known_field_lists_cover_every_serialized_field() {
    // drift guard: every field a message serializes must be a "understood" field for crit
    for m in all_messages() {
        if matches!(m, Message::Unknown(_)) {
            continue;
        }
        let mut e = env(m);
        let v: Value = serde_json::from_str(&encode_frame(&e).unwrap()).unwrap();
        let names: Vec<String> = v["payload"].as_object().unwrap().keys().cloned().collect();
        e.crit = Some(names);
        assert!(
            e.unsupported_crit().is_empty(),
            "{}",
            encode_frame(&e).unwrap()
        );
    }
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

#[test]
fn understood_lists_name_only_fields_that_are_serialized() {
    // reverse drift guard: a list entry no variant ever serializes is a typo or a removed field
    let mut serialized: BTreeMap<String, std::collections::BTreeSet<String>> = BTreeMap::new();
    let mut listed: BTreeMap<String, Vec<&'static str>> = BTreeMap::new();
    for m in all_messages() {
        if matches!(m, Message::Unknown(_)) {
            continue;
        }
        listed.insert(m.type_name().to_string(), m.understood_fields().to_vec());
        let v: Value = serde_json::to_value(&m).unwrap();
        serialized
            .entry(m.type_name().to_string())
            .or_default()
            .extend(v["payload"].as_object().unwrap().keys().cloned());
    }
    assert_eq!(listed.len(), 18, "all_messages must cover every kind");
    for (kind, fields) in listed {
        for f in fields {
            assert!(
                serialized[&kind].contains(f),
                "{kind}: understood field `{f}` is never serialized"
            );
        }
    }
}

fn dec(s: &str) -> Envelope {
    decode_frame(s).unwrap()
}

#[test]
fn refusal_passes_ordinary_messages() {
    for m in all_messages() {
        if matches!(m, Message::Unknown(_)) {
            continue;
        }
        assert_eq!(env(m.clone()).refusal(), None, "{m:?}");
    }
}

#[test]
fn refusal_unsupported_crit() {
    let s = r#"{"v":1,"id":"A","node":"n","type":"heartbeat","crit":["nope"],"payload":{"timestamp_ms":1}}"#;
    assert_eq!(dec(s).refusal(), Some(ErrorCode::Unsupported));
    let s = r#"{"v":1,"id":"A","node":"n","type":"heartbeat","crit":["timestamp_ms"],"payload":{"timestamp_ms":1}}"#;
    assert_eq!(dec(s).refusal(), None);
}

#[test]
fn refusal_unknown_message_and_nested_unknowns() {
    let s = r#"{"v":1,"id":"A","node":"n","type":"future.kind","payload":{}}"#;
    assert_eq!(dec(s).refusal(), Some(ErrorCode::Unsupported));
    let s = r#"{"v":1,"id":"A","node":"n","type":"exec.request","payload":{"command":{"kind":"powershell","x":1},"cwd":null,"env":{},"stdin":false,"timeout_secs":null,"max_output_bytes":null}}"#;
    assert_eq!(dec(s).refusal(), Some(ErrorCode::Unsupported));
    let s = r#"{"v":1,"id":"A","node":"n","type":"fs.write","payload":{"path":"/x","data":"","seq":0,"unix_mode":null,"write_mode":"truncate"}}"#;
    assert_eq!(dec(s).refusal(), Some(ErrorCode::Unsupported));
}

#[test]
fn unknown_error_code_is_not_refused() {
    // an error report only informs; dropping it would hide the failure
    let s = r#"{"v":1,"id":"A","node":"n","type":"error","payload":{"code":"brand_new","message":"m","ref":null}}"#;
    assert_eq!(dec(s).refusal(), None);
}

#[test]
fn error_with_unknown_crit_is_not_refused() {
    let s = r#"{"v":1,"id":"A","node":"n","type":"error","crit":["nope"],"payload":{"code":"denied","message":"m","ref":null}}"#;
    let e = dec(s);
    assert_eq!(e.unsupported_crit(), ["nope"]);
    assert_eq!(e.refusal(), None);
    // other kinds with the same crit are still refused
    let s = r#"{"v":1,"id":"A","node":"n","type":"heartbeat","crit":["nope"],"payload":{"timestamp_ms":1}}"#;
    assert_eq!(dec(s).refusal(), Some(ErrorCode::Unsupported));
}

#[test]
fn duplicate_safety_limit_keys_are_malformed() {
    for key in ["timeout_secs", "max_output_bytes"] {
        let s = format!(
            r#"{{"v":1,"id":"A","node":"n","type":"exec.request","payload":{{"command":{{"kind":"shell","line":"x"}},"cwd":null,"env":{{}},"stdin":false,"{key}":5,"{key}":9}}}}"#
        );
        assert!(
            matches!(decode_frame(&s), Err(ProtoError::Malformed(_))),
            "{key}"
        );
        assert!(
            matches!(decode_line(&s), Err(ProtoError::Malformed(_))),
            "{key}"
        );
        // payload before type, duplicate null/value mix
        let s = format!(
            r#"{{"payload":{{"command":{{"kind":"shell","line":"x"}},"env":{{}},"stdin":false,"{key}":null,"{key}":0}},"type":"exec.request","v":1,"id":"A","node":"n"}}"#
        );
        assert!(
            matches!(decode_frame(&s), Err(ProtoError::Malformed(_))),
            "{key}"
        );
    }
    // single occurrences still decode, and nested duplicates are not this rule
    let s = r#"{"v":1,"id":"A","node":"n","type":"exec.request","payload":{"command":{"kind":"shell","line":"x"},"env":{"timeout_secs":"a"},"stdin":false,"timeout_secs":5,"max_output_bytes":9}}"#;
    assert!(decode_frame(s).is_ok());
    let s = r#"{"v":1,"id":"A","node":"n","type":"future.kind","payload":{"x":{"a":1,"a":2}}}"#;
    assert!(decode_frame(s).is_ok());
}

#[test]
fn any_duplicate_top_level_or_payload_key_is_malformed() {
    let cases = [
        // envelope top level
        r#"{"v":1,"v":1,"id":"A","node":"n","type":"heartbeat","payload":{"timestamp_ms":1}}"#,
        r#"{"v":1,"id":"A","id":"B","node":"n","type":"heartbeat","payload":{"timestamp_ms":1}}"#,
        r#"{"v":1,"id":"A","node":"n","node":"m","type":"heartbeat","payload":{"timestamp_ms":1}}"#,
        r#"{"v":1,"id":"A","node":"n","ref":null,"ref":"x","type":"heartbeat","payload":{"timestamp_ms":1}}"#,
        r#"{"v":1,"id":"A","node":"n","type":"heartbeat","type":"exec.cancel","payload":{"timestamp_ms":1}}"#,
        r#"{"v":1,"id":"A","node":"n","type":"heartbeat","payload":{"timestamp_ms":1},"payload":{}}"#,
        r#"{"v":1,"id":"A","node":"n","type":"heartbeat","crit":[],"crit":["timestamp_ms"],"payload":{"timestamp_ms":1}}"#,
        r#"{"v":1,"id":"A","node":"n","extra":1,"extra":2,"type":"heartbeat","payload":{"timestamp_ms":1}}"#,
        // a duplicate `v` must not hide behind a version error
        r#"{"v":2,"v":1,"id":"A","node":"n","type":"heartbeat","payload":{"timestamp_ms":1}}"#,
        // payload top level, any kind
        r#"{"v":1,"id":"A","node":"n","type":"heartbeat","payload":{"timestamp_ms":1,"timestamp_ms":2}}"#,
        r#"{"v":1,"id":"A","node":"n","type":"fs.read","payload":{"path":"/a","path":"/b","offset":0,"length":1}}"#,
        r#"{"v":1,"id":"A","node":"n","type":"future.kind","payload":{"x":1,"x":2}}"#,
        r#"{"v":1,"id":"A","node":"n","type":"error","payload":{"code":"denied","message":"a","message":"b","ref":null}}"#,
    ];
    for s in cases {
        assert!(
            matches!(decode_frame(s), Err(ProtoError::Malformed(_))),
            "{s}"
        );
        assert!(
            matches!(decode_line(s), Err(ProtoError::Malformed(_))),
            "{s}"
        );
    }
    // nested duplicates and a non-object payload are not this rule
    let ok = r#"{"v":1,"id":"A","node":"n","type":"future.kind","payload":[{"a":1,"a":2}]}"#;
    assert!(decode_frame(ok).is_ok());
}

#[test]
fn fs_listing_with_unknown_entry_is_shown_not_refused() {
    let s = r#"{"v":1,"id":"A","node":"n","type":"fs.result","payload":{"entries":[{"name":"a","kind":"file","size":3,"mtime_ms":1,"unix_mode":420},{"name":"b","kind":"wormhole","size":0,"mtime_ms":2,"unix_mode":420},{"name":"c","kind":"dir","size":0,"mtime_ms":3,"unix_mode":493}],"data":null,"seq":0,"last":true}}"#;
    let e = dec(s);
    assert_eq!(e.refusal(), None);
    let Message::FsResult(r) = e.message else {
        panic!()
    };
    let entries = r.entries.unwrap();
    let kinds: Vec<_> = entries.iter().map(|e| (e.name.as_str(), e.kind)).collect();
    assert_eq!(
        kinds,
        [
            ("a", FsEntryKind::File),
            ("b", FsEntryKind::Unknown),
            ("c", FsEntryKind::Dir)
        ]
    );
    assert_eq!((entries[0].size, entries[2].unix_mode), (3, 493));
}

#[test]
fn unknown_stream_kind_is_displayed_not_refused() {
    // exec.stream is output to show; it drives no action.
    let s = r#"{"v":1,"id":"A","node":"n","type":"exec.stream","payload":{"stream":"stdlog","chunk":"","seq":0}}"#;
    assert_eq!(dec(s).refusal(), None);
}

#[test]
fn special_fs_entry_kinds_wire_names_and_roundtrip() {
    for (k, name) in [
        (FsEntryKind::Socket, "socket"),
        (FsEntryKind::Fifo, "fifo"),
        (FsEntryKind::BlockDevice, "block_device"),
        (FsEntryKind::CharDevice, "char_device"),
    ] {
        assert_eq!(serde_json::to_value(k).unwrap(), json!(name));
        assert_eq!(
            serde_json::from_value::<FsEntryKind>(json!(name)).unwrap(),
            k
        );
        let m = Message::FsResult(FsResult {
            entries: Some(vec![FsEntry {
                name: "s".into(),
                kind: k,
                size: 0,
                mtime_ms: 0,
                unix_mode: 0o600,
            }]),
            data: None,
            seq: 0,
            last: true,
        });
        let e = env(m);
        let back = decode_frame(&encode_frame(&e).unwrap()).unwrap();
        assert_eq!(back, e);
        assert_eq!(back.refusal(), None);
    }
}
