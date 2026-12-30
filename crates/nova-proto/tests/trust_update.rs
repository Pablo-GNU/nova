use nova_proto::{decode_frame, encode_frame, ErrorCode, Message};
use serde_json::{json, Value};

fn envelope(kind: &str, payload: Value) -> nova_proto::Envelope {
    decode_frame(&json!({"v":1,"id":"a","node":"n","type":kind,"payload":payload}).to_string())
        .unwrap()
}

#[test]
fn trust_wire_and_bounds() {
    assert_eq!(nova_proto::PROTOCOL_MINOR, 19);
    assert_eq!(nova_proto::TRUST_MINOR, 17);
    assert_eq!(nova_proto::MAX_TRUST_CA_HEX, 2 * 16384);
    assert_eq!(nova_proto::MAX_TRUST_SIGNATURE_HEX, 2 * 8192);
    for (kind, payload) in [
        ("trust.update", json!({"next_ca":"ab", "signature":"cd"})),
        ("trust.update", json!({"next_ca":"ab".repeat(16384), "signature":"cd".repeat(8192)})),
        ("trust.update.result", json!({"fingerprint":"ab".repeat(48), "ok":true})),
        ("trust.update.result", json!({"fingerprint":"ab".repeat(48), "ok":false, "reason":"invalid"})),
        ("trust.update.result", json!({"fingerprint":"ab".repeat(48), "ok":false, "reason":"storage"})),
    ] {
        let e = envelope(kind, payload.clone());
        assert!(!matches!(e.message, Message::Unknown(_)));
        assert_eq!(e.refusal(), None);
        let encoded = encode_frame(&e).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&encoded).unwrap()["payload"], payload);
        assert_eq!(decode_frame(&encoded).unwrap(), e);
    }
    let exact = envelope("trust.update", json!({"next_ca":"ab", "signature":"cd"}));
    assert_eq!(encode_frame(&exact).unwrap(),
        "{\"v\":1,\"id\":\"a\",\"node\":\"n\",\"ref\":null,\"type\":\"trust.update\",\"payload\":{\"next_ca\":\"ab\",\"signature\":\"cd\"}}");
    let unknown = envelope("trust.update.result", json!({"fingerprint":"ab".repeat(48), "ok":false, "reason":"future"}));
    assert!(!matches!(unknown.message, Message::Unknown(_)));
    assert_eq!(unknown.refusal(), None);
    assert_eq!(serde_json::from_str::<Value>(&encode_frame(&unknown).unwrap()).unwrap()["payload"]["reason"], "unknown");
    for (kind, payload) in [
        ("trust.update", json!({"next_ca":"", "signature":"aa"})),
        ("trust.update", json!({"next_ca":"a", "signature":"aa"})),
        ("trust.update", json!({"next_ca":"zz", "signature":"aa"})),
        ("trust.update", json!({"next_ca":"aa", "signature":""})),
        ("trust.update", json!({"next_ca":"aa", "signature":"a"})),
        ("trust.update", json!({"next_ca":"aa", "signature":"zz"})),
        ("trust.update", json!({"next_ca":"aa".repeat(16385), "signature":"aa"})),
        ("trust.update", json!({"next_ca":"aa", "signature":"aa".repeat(8193)})),
        ("trust.update.result", json!({"fingerprint":"ab".repeat(47), "ok":true})),
        ("trust.update.result", json!({"fingerprint":"ab".repeat(49), "ok":true})),
        ("trust.update.result", json!({"fingerprint":"AB".repeat(48), "ok":true})),
        ("trust.update.result", json!({"fingerprint":"zz".repeat(48), "ok":true})),
    ] {
        assert_eq!(envelope(kind, payload).refusal(), Some(ErrorCode::Invalid));
    }
    for (kind, payload) in [
        ("trust.update", json!({"next_ca":"aa"})),
        ("trust.update", json!({"signature":"aa"})),
        ("trust.update.result", json!({"fingerprint":"ab".repeat(48)})),
        ("trust.update.result", json!({"ok":true})),
    ] {
        let wire = json!({"v":1,"id":"a","node":"n","type":kind,"payload":payload});
        assert!(decode_frame(&wire.to_string()).is_err());
    }
}
