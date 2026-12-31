use nova_proto::{decode_frame, encode_frame, ErrorCode, PROTOCOL_MINOR};
use serde_json::{json, Value};

fn envelope(kind: &str, payload: Value) -> nova_proto::Envelope {
    decode_frame(&json!({"v":1,"id":"a","node":"n","ref":null,"type":kind,"payload":payload}).to_string()).unwrap()
}

#[test]
fn voice_messages_round_trip_and_minor() {
    assert_eq!(PROTOCOL_MINOR, 22);
    for (kind, payload) in [
        ("control.voice.devices.get", json!({})),
        ("control.voice.devices.result", json!({"devices":[{"id":"d","name":"D","online":true,"voice":true}],"groups":[{"id":"g","name":"G","devices":["d"]}]})),
        ("control.voice.group.put", json!({"name":"G","devices":["d"]})),
        ("control.voice.group.delete", json!({"id":"g"})),
    ] {
        let env = envelope(kind, payload.clone());
        assert_eq!(env.refusal(), None);
        assert!(nova_proto::voice_targets_unsupported(&env.message, 19));
        assert!(!nova_proto::voice_targets_unsupported(&env.message, 20));
        assert_eq!(decode_frame(&encode_frame(&env).unwrap()).unwrap(), env);
    }
}

#[test]
fn delivery_wire_and_limits() {
    let old = r#"{"ntfy":true,"voice_device":null,"conversation":false}"#;
    let delivery: nova_proto::ScheduleDelivery = serde_json::from_str(old).unwrap();
    assert_eq!(serde_json::to_string(&delivery).unwrap(), old);
    let value = json!({"ntfy":true,"voice_device":null,"conversation":false,"voice_targets":[{"device":"d"},{"group":"g"}]});
    let delivery: nova_proto::ScheduleDelivery = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(serde_json::to_value(delivery).unwrap(), value);
    for targets in [json!([{"device":""}]), json!([{"group":"g"},{"group":"g"}]), json!((0..17).map(|i| json!({"device":i.to_string()})).collect::<Vec<_>>())] {
        let task = json!({"id":"id","name":"n","instruction":"i","cron":"c","describe_es":"c","enabled":true,"deliver":{"ntfy":true,"voice_device":null,"conversation":false,"voice_targets":targets},"next_run_at":null,"last_run":null});
        assert_eq!(envelope("control.schedule.result", json!({"ok":true,"task":task})).refusal(), Some(ErrorCode::Invalid));
    }
}

#[test]
fn upsert_accepts_null_voice_targets() {
    let payload = json!({"task":{"name":"n","deliver":{"ntfy":false,"voice_device":null,"conversation":false,"voice_targets":null}}});
    let env = envelope("control.schedule.upsert", payload.clone());
    assert_eq!(env.refusal(), None);
    assert_eq!(decode_frame(&encode_frame(&env).unwrap()).unwrap(), env);
    let delivery: nova_proto::ScheduleDelivery = serde_json::from_value(payload["task"]["deliver"].clone()).unwrap();
    assert!(delivery.voice_targets.is_empty());
}

#[test]
fn group_limits_are_refused() {
    for (name, devices) in [(" ".to_string(), vec!["d".to_string()]), ("x".repeat(41), vec![]), ("G".into(), vec!["".into()]), ("G".into(), vec!["d".into(),"d".into()]), ("G".into(), (0..33).map(|i| i.to_string()).collect())] {
        assert_eq!(envelope("control.voice.group.put", json!({"name":name,"devices":devices})).refusal(), Some(ErrorCode::Invalid));
    }
    let groups: Vec<_> = (0..33).map(|i| json!({"id":i.to_string(),"name":"G","devices":[]})).collect();
    assert_eq!(envelope("control.voice.devices.result", json!({"devices":[],"groups":groups})).refusal(), Some(ErrorCode::Invalid));
}
