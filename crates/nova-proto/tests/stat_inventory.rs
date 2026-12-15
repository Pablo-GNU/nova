use nova_proto::*;
use serde_json::json;

#[test]
fn new_messages_roundtrip_and_refusal() {
    for (kind, payload, fields) in [
        ("fs.stat", json!({"path":"/tmp/a"}), vec!["path"]),
        (
            "fs.stat.result",
            json!({"kind":"file","size":3,"mtime_ms":42,"unix_mode":420,"readonly":false}),
            vec!["kind", "size", "mtime_ms", "unix_mode", "readonly"],
        ),
        ("inventory.request", json!({}), vec![]),
    ] {
        let mut wire = json!({"v":1,"id":"a","node":"n","type":kind,"ref":null,"payload":payload});
        wire["payload"]["future"] = json!(1);
        let e = decode_frame(&wire.to_string()).unwrap();
        assert!(!matches!(e.message, Message::Unknown(_)), "{kind}");
        assert_eq!(e.refusal(), None);
        assert_eq!(e.message.understood_fields(), fields);
        assert_eq!(decode_frame(&encode_frame(&e).unwrap()).unwrap(), e);
        wire["crit"] = json!(["future"]);
        assert_eq!(
            decode_frame(&wire.to_string()).unwrap().refusal(),
            Some(ErrorCode::Unsupported)
        );
    }
}

#[test]
fn stat_validation_and_unknown_kind() {
    let mut wire = json!({"v":1,"id":"a","node":"n","type":"fs.stat.result","ref":"req","payload":{"kind":"future","size":3,"mtime_ms":42,"unix_mode":420,"readonly":false}});
    let e = decode_frame(&wire.to_string()).unwrap();
    assert_eq!(e.refusal(), None);
    assert_eq!(e.r#ref.as_deref(), Some("req"));
    assert_eq!(
        serde_json::to_value(&e.message).unwrap()["payload"]["kind"],
        "unknown"
    );
    wire["payload"]["size"] = json!(-1);
    assert!(matches!(
        decode_frame(&wire.to_string()),
        Err(ProtoError::Malformed(_))
    ));
    wire["type"] = json!("fs.stat");
    wire["payload"] = json!({});
    assert!(matches!(
        decode_frame(&wire.to_string()),
        Err(ProtoError::Malformed(_))
    ));
}
