use nova_proto::*;
use serde_json::json;

#[test]
fn misspelled_limits_respect_policy_and_critical_fields() {
    let policy = NodeLimits {
        default_timeout_secs: 7,
        max_timeout_secs: 9,
        default_max_output_bytes: 60,
        max_output_bytes: 50,
    };
    for (key, value, timeout, output) in [
        ("timeout_sec", 0, 7, 50),
        ("max_output_byte", 0, 7, 50),
        ("timeout_secs", 10, 9, 50),
        ("max_output_bytes", 1, 7, 1),
    ] {
        let mut wire = json!({
            "v": 1, "id": "a", "node": "n", "type": "exec.request", "crit": [key],
            "payload": { "command": {"kind": "shell", "line": "x"}, "stdin": false, "env": {}, "timeout_secs": null }
        });
        wire["payload"][key] = json!(value);
        let envelope = decode_line(&wire.to_string()).unwrap();
        assert_eq!(envelope.unsupported_crit().is_empty(), value != 0);
        assert_eq!(
            envelope.refusal(),
            (value == 0).then_some(ErrorCode::Unsupported)
        );
        let Message::ExecRequest(request) = envelope.message else {
            panic!()
        };
        assert_eq!(
            request.resolve_limits(&policy).unwrap(),
            EffectiveLimits {
                timeout_secs: timeout,
                max_output_bytes: output
            }
        );
        for field in ["timeout_secs", "max_output_bytes"] {
            let mut bad = wire.clone();
            bad["payload"][field] = json!(0);
            let Message::ExecRequest(request) = decode_frame(&bad.to_string()).unwrap().message
            else {
                panic!()
            };
            assert_eq!(
                request.resolve_limits(&policy).unwrap_err().code(),
                ErrorCode::Invalid
            );
            bad["payload"][field] = json!(-1);
            assert!(decode_frame(&bad.to_string()).is_err());
        }
    }
}

#[test]
fn known_types_lists_every_typed_kind_and_decodes_to_it() {
    for t in Message::KNOWN_TYPES {
        let payload = match *t {
            "cert.renew" => json!({"csr": "aa", "nonce": "n"}),
            "cert.renew.result" => json!({"bundle": "signed"}),
            "trust.update" => json!({"next_ca": "aa", "signature": "bb"}),
            "trust.update.result" => json!({"fingerprint": "ab".repeat(48), "ok": true}),
            _ => json!({}),
        };
        let line = json!({"v": 1, "id": "a", "node": "n", "type": t, "payload": payload}).to_string();
        if matches!(*t, "cert.renew" | "cert.renew.result") {
            let e = decode_frame(&line).expect("renewal kind must decode");
            assert!(matches!(e.message, Message::CertRenew(_) | Message::CertRenewResult(_)));
            assert_eq!(e.message.type_name(), *t);
        }
        // a typed kind never decodes to Unknown, even when its (empty) payload is rejected
        if let Ok(e) = decode_frame(&line) {
            assert_eq!(e.message.type_name(), *t);
            assert!(!matches!(e.message, Message::Unknown(_)), "{t}");
        }
    }
    assert_eq!(Message::KNOWN_TYPES.len(), 160);
    assert!(Message::KNOWN_TYPES.contains(&"fs.result") && Message::KNOWN_TYPES.contains(&"error"));
}
