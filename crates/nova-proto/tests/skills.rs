use nova_proto::{decode_frame, encode_frame, ErrorCode, PROTOCOL_MINOR};
use serde_json::{json, Value};

fn envelope(kind: &str, payload: Value) -> nova_proto::Envelope {
    decode_frame(&json!({"v":1,"id":"a","node":"n","ref":null,"type":kind,"payload":payload}).to_string()).unwrap()
}

#[test]
fn skills_wire_and_minor() {
    assert_eq!(PROTOCOL_MINOR, 21);
    for (kind, payload) in [
        ("control.skills.get", json!({})),
        ("control.skills.get", json!({"name":"skill"})),
        ("control.skill.set", json!({"name":"skill","enabled":false})),
        ("control.skill.delete", json!({"name":"skill"})),
        ("control.skills.result", json!({"skills":[{"name":"skill","description":"desc","enabled":true,"updated_at":123,"instructions":"text"}]})),
    ] {
        let env = envelope(kind, payload);
        assert_eq!(env.refusal(), None);
        assert!(nova_proto::skills_unsupported(&env.message, 20));
        assert!(!nova_proto::skills_unsupported(&env.message, 21));
        assert_eq!(decode_frame(&encode_frame(&env).unwrap()).unwrap(), env);
    }
}

#[test]
fn skills_limits() {
    for name in [String::new(), "é".repeat(33)] {
        for (kind, payload) in [("control.skills.get", json!({"name":name})), ("control.skill.set", json!({"name":name,"enabled":true})), ("control.skill.delete", json!({"name":name}))] {
            assert_eq!(envelope(kind, payload).refusal(), Some(ErrorCode::Invalid));
        }
    }
    let skill = json!({"name":"x".repeat(64),"description":"d".repeat(4096),"enabled":true,"updated_at":123,"instructions":"i".repeat(8192)});
    assert_eq!(envelope("control.skills.result", json!({"skills":vec![skill.clone();50]})).refusal(), None);
    for bad in [json!({"name":"","description":"","enabled":true,"updated_at":123}), json!({"name":"x","description":"d".repeat(4097),"enabled":true,"updated_at":123}), json!({"name":"x","description":"","enabled":true,"updated_at":123,"instructions":"i".repeat(8193)})] {
        assert_eq!(envelope("control.skills.result", json!({"skills":[bad]})).refusal(), Some(ErrorCode::Invalid));
    }
    assert_eq!(envelope("control.skills.result", json!({"skills":vec![skill;51]})).refusal(), Some(ErrorCode::Invalid));
}
