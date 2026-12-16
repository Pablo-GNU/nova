use nova_proto::{decode_frame, encode_frame, ErrorCode, Message};
use serde_json::json;

fn wire(payload: serde_json::Value) -> String {
    json!({"v":1,"id":"a","node":"node","type":"attention.event","ref":null,"payload":payload})
        .to_string()
}

#[test]
fn attention_round_trip_and_validation() {
    for kind in ["needs_you", "failed", "finished", "notice", "cleared"] {
        let payload = json!({"session":"s","kind":kind,"title":"t","cwd":"/tmp","since":42,"detail":"detail","question_id":"q"});
        let e = decode_frame(&wire(payload)).unwrap();
        assert!(!matches!(e.message, Message::Unknown(_)));
        assert_eq!(e.refusal(), None);
        assert_eq!(decode_frame(&encode_frame(&e).unwrap()).unwrap(), e);
    }
    let mut payload = json!({"session":"s","kind":"notice","title":"t","cwd":"/tmp","since":42});
    let e = decode_frame(&wire(payload.clone())).unwrap();
    assert_eq!(e.refusal(), None);
    payload["kind"] = json!("future");
    assert!(decode_frame(&wire(payload.clone())).is_err());
    payload["kind"] = json!("notice");
    payload["session"] = json!("");
    assert_eq!(
        decode_frame(&wire(payload.clone())).unwrap().refusal(),
        Some(ErrorCode::Invalid)
    );
    payload["session"] = json!("s");
    payload["detail"] = json!("x".repeat(16_385));
    assert_eq!(
        decode_frame(&wire(payload)).unwrap().refusal(),
        Some(ErrorCode::Invalid)
    );
}
