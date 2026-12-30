use nova_proto::*;
use serde_json::{json, Value};

fn env(kind: &str, payload: Value) -> Envelope {
    decode_frame(&json!({"v":1,"id":"a","node":"control","ref":null,"type":kind,"payload":payload}).to_string()).unwrap()
}

#[test]
fn wire_roundtrips_and_debug() {
    let entry = json!({"name":"TOKEN","destinations":["https://example.com:443"],"created_at":1,"updated_at":2,"last_used_at":null,"used_by":["server"]});
    for (kind, payload) in [
        ("control.secret.list", json!({})),
        ("control.secret.upsert", json!({"create":true,"name":"TOKEN","value":"sensitive-value","destinations":[]})),
        ("control.secret.upsert", json!({"create":false,"name":"TOKEN","destinations":[]})),
        ("control.secret.delete", json!({"name":"TOKEN"})),
        ("control.secret.result", json!({"ok":true,"secrets":[entry.clone()],"secret":entry.clone()})),
        ("control.secret.result", json!({"ok":false,"error":{"code":"invalid","message":"bad"}})),
        ("control.secret.changed", json!({"secrets":[entry]})),
    ] {
        let e = env(kind, payload.clone());
        assert!(!matches!(e.message, Message::Unknown(_)), "{kind}");
        assert_eq!(e.refusal(), None);
        let encoded = encode_frame(&e).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&encoded).unwrap()["payload"], payload);
        assert_eq!(decode_frame(&encoded).unwrap(), e);
        if kind == "control.secret.upsert" && payload.get("value").is_some() {
            let Message::ControlSecretUpsert(ref upsert) = e.message else { panic!("wrong variant") };
            for debug in [format!("{upsert:?}"), format!("{:?}", e.message), format!("{e:?}")] {
                assert!(!debug.contains("sensitive-value"));
                assert!(debug.contains("<redacted>"));
            }
        }
    }
}

#[test]
fn secret_bounds_and_minor() {
    assert_eq!(PROTOCOL_MINOR, 20);
    assert_eq!(SECRETS_MINOR, 13);
    assert_eq!(CERT_RENEW_MINOR, 12);
    let upsert = |name: String, value: String, destinations: Vec<String>| env("control.secret.upsert", json!({"create":true,"name":name,"value":value,"destinations":destinations}));
    let max = upsert("N".repeat(64), "\u{1}".repeat(16384), vec!["d".repeat(300);16]);
    assert_eq!(max.refusal(), None);
    assert!(encode_frame(&max).unwrap().len() < 1024 * 1024);
    for e in [upsert("N".repeat(65), "v".into(), vec![]), upsert("é".repeat(33), "v".into(), vec![]), upsert("N".into(), "v".repeat(16385), vec![]), upsert("N".into(), "v".into(), vec!["d".into();17]), upsert("N".into(), "v".into(), vec!["d".repeat(301)]), env("control.secret.delete", json!({"name":"N".repeat(65)})), env("control.secret.changed", json!({"secrets":[{"name":"N".repeat(65),"destinations":[],"created_at":0,"updated_at":0,"last_used_at":null,"used_by":[]}]}))] {
        assert_eq!(e.refusal(), Some(ErrorCode::Invalid));
    }
}

#[test]
fn old_mcp_secret_view_is_compatible() {
    let old = json!({"name":"TOKEN","has_value":true});
    let view: McpSecretView = serde_json::from_value(old.clone()).unwrap();
    assert_eq!(serde_json::to_value(view).unwrap(), old);
    let with_refs: McpSecretView = serde_json::from_value(json!({"name":"TOKEN","has_value":true,"refs":["A"]})).unwrap();
    #[derive(serde::Deserialize)]
    struct OldView { name: String, has_value: bool }
    let old: OldView = serde_json::from_value(serde_json::to_value(with_refs).unwrap()).unwrap();
    assert_eq!((old.name.as_str(), old.has_value), ("TOKEN", true));
}
