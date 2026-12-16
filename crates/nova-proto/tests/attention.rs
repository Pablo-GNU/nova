use nova_proto::{decode_frame, encode_frame, ErrorCode, Message};
use serde_json::json;

fn wire(payload: serde_json::Value) -> String {
    json!({"v":1,"id":"a","node":"node","type":"attention.event","ref":null,"payload":payload})
        .to_string()
}

#[test]
fn structured_options_round_trip_and_bounds() {
    let mut payload = json!({"session":"s","kind":"needs_you","title":"t","cwd":"/tmp","since":42,"question_id":"q","options":["Sí", "No"]});
    let event = decode_frame(&wire(payload.clone())).unwrap();
    assert_eq!(event.refusal(), None);
    let encoded = encode_frame(&event).unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&encoded).unwrap()["payload"]["options"],
        payload["options"]
    );
    assert_eq!(decode_frame(&encoded).unwrap(), event);
    payload["options"] = json!(vec!["x"; 17]);
    assert_eq!(
        decode_frame(&wire(payload.clone())).unwrap().refusal(),
        Some(ErrorCode::Invalid)
    );
    payload["options"] = json!(["é".repeat(201)]);
    assert_eq!(
        decode_frame(&wire(payload)).unwrap().refusal(),
        Some(ErrorCode::Invalid)
    );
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
