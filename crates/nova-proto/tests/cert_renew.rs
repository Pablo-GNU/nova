use nova_proto::*;
use serde_json::{json, Value};

fn envelope(kind: &str, payload: Value) -> Envelope {
    decode_frame(&json!({"v":1,"id":"a","node":"n","ref":"request","type":kind,"payload":payload}).to_string()).unwrap()
}

#[test]
fn renewal_wire_and_bounds() {
    for (kind, payload) in [
        ("cert.renew", json!({"csr":"ab".repeat(7300),"nonce":"nonce"})),
        ("cert.renew", json!({"csr":"ab".repeat(MAX_CERT_RENEW_CSR_BYTES / 2),"nonce":"n".repeat(MAX_CERT_RENEW_NONCE_BYTES)})),
        ("cert.renew.result", json!({"bundle":"x".repeat(MAX_CERT_RENEW_BUNDLE_BYTES)})),
        ("cert.renew.result", json!({"bundle":"a".repeat(35000)})),
        ("cert.renew.result", json!({"reason":"revoked"})),
        ("cert.renew.result", json!({"reason":"key_mismatch"})),
        ("cert.renew.result", json!({"reason":"invalid_csr"})),
        ("cert.renew.result", json!({"reason":"rate_limited"})),
        ("cert.renew.result", json!({"reason":"unavailable"})),
    ] {
        let e = envelope(kind, payload.clone());
        assert!(!matches!(e.message, Message::Unknown(_)), "{kind}");
        assert_eq!(e.refusal(), None);
        let encoded = encode_frame(&e).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&encoded).unwrap()["payload"], payload);
        assert_eq!(decode_frame(&encoded).unwrap(), e);
    }
    let unknown = envelope("cert.renew.result", json!({"reason":"future"}));
    assert!(!matches!(unknown.message, Message::Unknown(_)));
    assert_eq!(unknown.refusal(), None);
    for (kind, payload) in [
        ("cert.renew", json!({"csr":"","nonce":"n"})),
        ("cert.renew", json!({"csr":"aa","nonce":""})),
        ("cert.renew", json!({"csr":"a","nonce":"n"})),
        ("cert.renew", json!({"csr":"zz","nonce":"n"})),
        ("cert.renew.result", json!({"bundle":""})),
        ("cert.renew", json!({"csr":"ab".repeat(65537),"nonce":"n"})),
        ("cert.renew", json!({"csr":"aa","nonce":"n".repeat(4097)})),
        ("cert.renew.result", json!({"bundle":"x".repeat(131073)})),
        ("cert.renew.result", json!({})),
        ("cert.renew.result", json!({"bundle":"x","reason":"revoked"})),
    ] {
        assert_eq!(envelope(kind, payload).refusal(), Some(ErrorCode::Invalid));
    }
    for payload in [json!({"nonce":"n"}), json!({"csr":"aa"})] {
        let wire = json!({"v":1,"id":"a","node":"n","type":"cert.renew","payload":payload});
        assert!(decode_frame(&wire.to_string()).is_err());
    }
}

#[test]
fn renewal_debug_redacts_secrets() {
    let request = envelope("cert.renew", json!({"csr":"cafebabe", "nonce":"nonce-secret"}));
    let debug = format!("{request:?}");
    assert!(!debug.contains("cafebabe") && !debug.contains("nonce-secret"), "{debug}");
    assert!(debug.contains("<redacted>"), "{debug}");
    let result = envelope("cert.renew.result", json!({"bundle":"bundle-secret"}));
    let debug = format!("{result:?}");
    assert!(!debug.contains("bundle-secret") && debug.contains("Some(\"<redacted>\")"), "{debug}");
    let refusal = envelope("cert.renew.result", json!({"reason":"revoked"}));
    let debug = format!("{refusal:?}");
    assert!(debug.contains("bundle: None") && debug.contains("Revoked"), "{debug}");
}
