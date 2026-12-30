use nova_proto::{decode_frame, encode_frame, ErrorCode, Message};
use serde_json::json;

fn wire(payload: serde_json::Value) -> String {
    json!({"v":1,"id":"a","node":"node","type":"attention.event","ref":null,"payload":payload})
        .to_string()
}

#[test]
fn multi_question_metadata_round_trips_and_checks_lengths() {
    let mut payload = json!({"session":"s","kind":"needs_you","title":"t","cwd":"/tmp","since":42,"options":["A","B"],"question":{"multi":true,"header":"header","text":"question","descriptions":["first",null],"checked":[true,false],"free_text":true,"position":1,"total":2}});
    let decoded = decode_frame(&wire(payload.clone())).unwrap();
    assert_eq!(decoded.refusal(), None);
    assert_eq!(serde_json::from_str::<serde_json::Value>(&encode_frame(&decoded).unwrap()).unwrap()["payload"]["question"], payload["question"]);
    payload["question"]["checked"] = json!([true]);
    assert_eq!(decode_frame(&wire(payload)).unwrap().refusal(), Some(ErrorCode::Invalid));
}

#[test]
fn question_position_total_bounds() {
    let base = json!({"session":"s","kind":"needs_you","title":"t","cwd":"/tmp","since":42,"options":["A"],"question":{"descriptions":[null],"checked":[false]}});
    for (position, total, valid) in [(None,None,true), (Some(1),Some(1),true), (Some(16),Some(16),true), (Some(0),Some(1),false), (Some(2),Some(1),false), (Some(1),Some(17),false), (Some(1),None,false), (None,Some(1),false)] {
        let mut payload = base.clone();
        if let Some(v) = position { payload["question"]["position"] = json!(v); }
        if let Some(v) = total { payload["question"]["total"] = json!(v); }
        assert_eq!(decode_frame(&wire(payload)).unwrap().refusal(), if valid { None } else { Some(ErrorCode::Invalid) }, "{position:?} {total:?}");
    }
}

#[test]
fn controls_reject_invalid_question_metadata() {
    let item = json!({"id":1,"node":"n","session":"s","kind":"needs_you","title":"t","cwd":"/tmp","since":42,"created_at":42,"updated_at":42,"options":["A"],"question":{"descriptions":[],"checked":[false]}});
    let counts = json!({"needs_you":1,"failed":0,"finished":0,"notice":0,"attention":1});
    for (kind, payload) in [("control.attention.list.result", json!({"items":[item.clone()],"counts":counts.clone()})), ("control.attention.changed", json!({"item":item,"counts":counts,"resolved_ids":[]}))] {
        let envelope = json!({"v":1,"id":"a","node":"core","type":kind,"ref":null,"payload":payload});
        assert_eq!(decode_frame(&envelope.to_string()).unwrap().refusal(), Some(ErrorCode::Invalid), "{kind}");
    }
}

#[test]
fn values_only_and_incompatible_answer_fields() {
    for kind in ["session.answer", "session.answer.verified", "control.session.answer"] {
        let base = json!({"node":"n","session":"s","question":"q","values":[]});
        let envelope = |payload| json!({"v":1,"id":"a","node":"n","type":kind,"ref":null,"payload":payload}).to_string();
        assert_eq!(decode_frame(&envelope(base.clone())).unwrap().refusal(), None, "{kind}");
        for field in ["confirmed", "cancelled"] {
            let mut payload = base.clone(); payload[field] = json!(true);
            assert_eq!(decode_frame(&envelope(payload)).unwrap().refusal(), Some(ErrorCode::Invalid), "{kind} {field}");
        }
    }
    let envelope = json!({"v":1,"id":"a","node":"n","type":"control.attention.answer","ref":null,"payload":{"attention_id":1,"value":"","values":[]}});
    assert_eq!(decode_frame(&envelope.to_string()).unwrap().refusal(), None);
}

#[test]
fn question_metadata_bounds() {
    let base = json!({"session":"s","kind":"needs_you","title":"t","cwd":"/tmp","since":42,"options":["A"],"question":{"descriptions":["é".repeat(500)],"checked":[false],"header":"é".repeat(80),"text":"x".repeat(16384)}});
    assert_eq!(decode_frame(&wire(base.clone())).unwrap().refusal(), None);
    for (field, value) in [("descriptions", json!([])), ("descriptions", json!(["é".repeat(501)])), ("checked", json!([])), ("header", json!("é".repeat(81))), ("text", json!("x".repeat(16385)))] {
        let mut payload = base.clone();
        payload["question"][field] = value;
        assert_eq!(decode_frame(&wire(payload)).unwrap().refusal(), Some(ErrorCode::Invalid), "{field}");
    }
    let mut payload = base;
    payload.as_object_mut().unwrap().remove("options");
    assert_eq!(decode_frame(&wire(payload)).unwrap().refusal(), Some(ErrorCode::Invalid));
}

#[test]
fn answer_values_and_legacy_payloads() {
    for (kind, base) in [
        ("session.answer", json!({"session":"s","question":"q","value":"text"})),
        ("session.answer.verified", json!({"session":"s","question":"q","value":"text"})),
        ("control.session.answer", json!({"node":"n","session":"s","question":"q","value":"text"})),
        ("control.attention.answer", json!({"attention_id":1,"value":"text"})),
    ] {
        let envelope = |payload| json!({"v":1,"id":"a","node":"n","type":kind,"ref":null,"payload":payload}).to_string();
        let decoded = decode_frame(&envelope(base.clone())).unwrap();
        assert_eq!(decoded.refusal(), None);
        assert_eq!(serde_json::from_str::<serde_json::Value>(&encode_frame(&decoded).unwrap()).unwrap()["payload"], base);
        let mut payload = base.clone();
        payload["values"] = json!(["A", "B"]);
        let decoded = decode_frame(&envelope(payload.clone())).unwrap();
        assert_eq!(decoded.refusal(), None);
        assert_eq!(serde_json::from_str::<serde_json::Value>(&encode_frame(&decoded).unwrap()).unwrap()["payload"], payload);
        payload["values"] = json!(["A", "A"]);
        assert_eq!(decode_frame(&envelope(payload.clone())).unwrap().refusal(), Some(ErrorCode::Invalid));
        payload["values"] = json!(vec!["x"; 17]);
        assert_eq!(decode_frame(&envelope(payload.clone())).unwrap().refusal(), Some(ErrorCode::Invalid));
        payload["values"] = json!(["é".repeat(201)]);
        assert_eq!(decode_frame(&envelope(payload)).unwrap().refusal(), Some(ErrorCode::Invalid));
    }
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
fn attention_update_only_is_critical_and_limited_to_supported_kinds() {
    let mut envelope = json!({"v":1,"id":"a","node":"node","type":"attention.event","crit":["update_only"],"payload":{"session":"s","kind":"needs_you","title":"t","cwd":"/tmp","since":42,"update_only":true}});
    let decoded = decode_frame(&envelope.to_string()).unwrap();
    assert_eq!(decoded.refusal(), None);
    assert_eq!(serde_json::from_str::<serde_json::Value>(&encode_frame(&decoded).unwrap()).unwrap()["payload"]["update_only"], true);
    for kind in ["finished", "failed"] {
        envelope["payload"]["kind"] = json!(kind);
        assert_eq!(decode_frame(&envelope.to_string()).unwrap().refusal(), None);
    }
    envelope["payload"]["kind"] = json!("cleared");
    assert_eq!(decode_frame(&envelope.to_string()).unwrap().refusal(), Some(ErrorCode::Invalid));
    envelope["payload"]["kind"] = json!("needs_you");
    envelope["payload"].as_object_mut().unwrap().remove("update_only");
    envelope.as_object_mut().unwrap().remove("crit");
    let encoded = encode_frame(&decode_frame(&envelope.to_string()).unwrap()).unwrap();
    assert!(serde_json::from_str::<serde_json::Value>(&encoded).unwrap()["payload"].get("update_only").is_none());
}

#[test]
fn control_attention_item_round_trips_question_and_options() {
    let payload = json!({"items":[{"id":1,"node":"n","session":"s","kind":"needs_you","title":"Session","cwd":"/tmp","detail":"¿Cuál? 🐈","question_id":"q","options":[" rojo ","azúl 🐈"],"since":42,"created_at":42,"updated_at":42}],"counts":{"needs_you":1,"failed":0,"finished":0,"notice":0,"attention":1}});
    let input = json!({"v":1,"id":"a","node":"core","type":"control.attention.list.result","ref":"request","payload":payload});
    let decoded = decode_frame(&input.to_string()).unwrap();
    let encoded = encode_frame(&decoded).unwrap();
    assert_eq!(serde_json::from_str::<serde_json::Value>(&encoded).unwrap()["payload"], payload);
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
