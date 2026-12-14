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
