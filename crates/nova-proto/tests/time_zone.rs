use nova_proto::{decode_frame, encode_frame, ErrorCode, Message};
use serde_json::{json, Value};

fn frame(kind: &str, payload: Value) -> nova_proto::Envelope {
    decode_frame(&json!({"v":1,"id":"1","node":"n","type":kind,"payload":payload}).to_string()).unwrap()
}

#[test]
fn timezone_wire_and_validation() {
    for (kind, payload) in [
        ("control.timezone.get", json!({})),
        ("control.timezone.set", json!({"setting":"auto"})),
        ("control.timezone.result", json!({"setting":"auto","effective":"Europe/Madrid","source":"location","server":"UTC","location":"Europe/Madrid"})),
        ("control.timezone.changed", json!({"setting":"America/Mexico_City","effective":"America/Mexico_City","source":"manual"})),
    ] {
        let envelope = frame(kind, payload.clone());
        assert!(!matches!(envelope.message, Message::Unknown(_)), "{kind}");
        assert_eq!(envelope.refusal(), None);
        assert_eq!(serde_json::from_str::<Value>(&encode_frame(&envelope).unwrap()).unwrap()["payload"], payload);
    }
    for (name, valid) in [("",false), ("a",true), ("x/y_+ -",false), ("x\ny",false), ("é",false), ("A/B_C+-",true), ("A/B/C_D+-",true), (&"x".repeat(64),true), (&"x".repeat(65),false)] {
        assert_eq!(frame("control.timezone.set", json!({"setting":name})).refusal(), if valid { None } else { Some(ErrorCode::Invalid) });
    }
    for source in ["manual", "location", "server", "default", "invalid"] {
        assert_eq!(frame("control.timezone.result", json!({"setting":"auto","effective":"UTC","source":source})).refusal(), if source == "invalid" { Some(ErrorCode::Invalid) } else { None });
    }
}

#[test]
fn optional_snapshot_and_schedule_fields_roundtrip() {
    let base = json!({"version":1,"tz":"Europe/Madrid","schedules":[],"manual":[],"skips":[],"state":{"active":false,"source":"none","schedule_name":null,"until_ms":null},"revision":1});
    for (value, valid) in [(None,true), (Some("CST6".to_string()),true), (Some("x".repeat(48)),true), (Some("x".repeat(49)),false), (Some("x\n".to_string()),false), (Some("é".to_string()),false)] {
        let mut snapshot = base.clone();
        if let Some(value) = value { snapshot["tz_posix"] = json!(value); }
        let envelope = frame("control.quiet.changed", json!({"snapshot":snapshot}));
        assert_eq!(envelope.refusal(), if valid { None } else { Some(ErrorCode::Invalid) });
        assert_eq!(serde_json::from_str::<Value>(&encode_frame(&envelope).unwrap()).unwrap()["payload"]["snapshot"], snapshot);
    }
    let next: nova_proto::ScheduleNextRun = serde_json::from_value(json!({"iso":"x","madrid":"local","time_zone":"UTC"})).unwrap();
    assert_eq!(serde_json::to_value(next).unwrap()["time_zone"], "UTC");
}
