use nova_proto::{decode_frame, encode_frame, ErrorCode, Message, PROTOCOL_MINOR, QUIET_MINOR};
use serde_json::{json, Value};

fn frame(kind: &str, payload: Value) -> nova_proto::Envelope {
    decode_frame(&json!({"v":1,"id":"1","node":"n","ref":null,
        "type":kind,"payload":payload}).to_string()).unwrap()
}

fn schedule() -> Value {
    json!({"id":"a","name":"week","days":[1,3,5],"start":"00:00",
        "end":"07:30","devices":["all",{"kind":"phone"},{"device":"pc"}],"enabled":true})
}

fn snapshot() -> Value {
    json!({"version":1,"tz":"Europe/Madrid","schedules":[schedule()],
        "manual":[{"target":"all","on":true}],
        "skips":[{"schedule_id":"a","target":{"device":"pc"},"until_ms":100}],
        "state":{"active":true,"source":"schedule","schedule_name":"week","until_ms":100},
        "revision":1})
}

#[test]
fn quiet_messages_round_trip() {
    assert_eq!(PROTOCOL_MINOR, 20);
    assert_eq!(QUIET_MINOR, 15);
    assert!(14 < QUIET_MINOR);
    for (kind, payload) in [
        ("control.quiet.get", json!({})),
        ("control.quiet.set_manual", json!({"targets":["all"],"on":true})),
        ("control.quiet.schedule.save", json!({"schedule":schedule()})),
        ("control.quiet.schedule.remove", json!({"id":"a"})),
        ("control.quiet.result", json!({"ok":true,"snapshot":snapshot()})),
        ("control.quiet.changed", json!({"snapshot":snapshot()})),
    ] {
        let f = frame(kind, payload.clone());
        assert!(!matches!(f.message, Message::Unknown(_)), "{kind}");
        assert_eq!(f.refusal(), None);
        let encoded: Value = serde_json::from_str(&encode_frame(&f).unwrap()).unwrap();
        assert_eq!(encoded["payload"], payload);
        assert_eq!(decode_frame(&encoded.to_string()).unwrap(), f);
    }
}

#[test]
fn quiet_limits_and_unknown_fields() {
    for (field, n, item) in [
        ("schedules", 20, schedule()),
        ("manual", 50, json!({"target":"all","on":true})),
        ("skips", 100, json!({"schedule_id":"a","target":"all","until_ms":1})),
    ] {
        for count in [n, n + 1] {
            let mut s = snapshot();
            s[field] = json!(vec![item.clone(); count]);
            assert_eq!(frame("control.quiet.changed", json!({"snapshot":s})).refusal(),
                if count == n { None } else { Some(ErrorCode::Invalid) });
        }
    }
    for (field, len, valid) in [("name", 0, false), ("name", 60, true),
        ("name", 61, false), ("id", 64, true), ("id", 65, false)] {
        let mut s = schedule();
        s[field] = json!("x".repeat(len));
        assert_eq!(frame("control.quiet.schedule.save", json!({"schedule":s})).refusal(),
            if valid { None } else { Some(ErrorCode::Invalid) });
    }
    for len in [64, 65] {
        let mut s = snapshot();
        s["tz"] = json!("x".repeat(len));
        assert_eq!(frame("control.quiet.changed", json!({"snapshot":s})).refusal(),
            if len == 64 { None } else { Some(ErrorCode::Invalid) });
    }
    for len in [64, 65] {
        let id = "x".repeat(len);
        let expected = if len == 64 { None } else { Some(ErrorCode::Invalid) };
        assert_eq!(frame("control.quiet.schedule.remove", json!({"id":id})).refusal(), expected);
        assert_eq!(frame("control.quiet.set_manual", json!({
            "targets":[{"device":id}], "on":true
        })).refusal(), expected);
        let mut s = snapshot();
        s["skips"][0]["schedule_id"] = json!(id);
        assert_eq!(frame("control.quiet.changed", json!({"snapshot":s})).refusal(), expected);
    }
    let mut s = snapshot();
    s["state"]["extra"] = json!(true);
    let wire = json!({"v":1,"id":"1","node":"n","type":"control.quiet.changed",
        "payload":{"snapshot":s}}).to_string();
    assert_eq!(decode_frame(&wire).unwrap().refusal(), None);
}
