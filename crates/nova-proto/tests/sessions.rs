use nova_proto::*;
use serde_json::{json, Value};

fn envelope(kind: &str, payload: Value) -> Envelope {
    decode_frame(
        &json!({"v":1,"id":"a","node":"n","type":kind,"ref":null,"payload":payload}).to_string(),
    )
    .unwrap()
}

#[test]
fn session_kinds_round_trip_and_tolerate_unknown_fields() {
    let session = json!({"id":"s","title":"t","cwd":"/tmp","state":"idle","since":42});
    for (kind, payload) in [
        ("session.list", json!({})),
        ("session.list.result", json!({"sessions":[session.clone()]})),
        (
            "session.open",
            json!({"cwd":"/tmp","title":"t","prompt":"hello"}),
        ),
        ("session.open.result", json!({"session":"s"})),
        ("session.send", json!({"session":"s","message":"hello"})),
        ("session.send.result", json!({"accepted":true})),
        ("session.read", json!({"session":"s","since_seq":1,"max":5})),
        (
            "session.read.result",
            json!({"state":"waiting","seq":2,"records":[{"seq":2,"record":{"nested":[1]}}],"questions":[{"id":"q"}]}),
        ),
        (
            "session.answer",
            json!({"session":"s","question":"q","confirmed":false}),
        ),
        ("session.answer.result", json!({"ok":true})),
        ("session.close", json!({"session":"s"})),
        ("session.close.result", json!({"ok":true})),
    ] {
        let mut payload = payload;
        payload["future"] = json!(1);
        let mut e = envelope(kind, payload);
        assert!(!matches!(e.message, Message::Unknown(_)), "{kind}");
        assert_eq!(e.refusal(), None, "{kind}");
        assert_eq!(decode_frame(&encode_frame(&e).unwrap()).unwrap(), e);
        e.crit = Some(vec!["future".into()]);
        assert_eq!(e.refusal(), Some(ErrorCode::Unsupported));
    }
}

#[test]
fn invalid_session_requests_are_refused() {
    for (kind, payload) in [
        ("session.open", json!({"cwd":""})),
        ("session.send", json!({"session":"","message":"x"})),
        ("session.read", json!({"session":""})),
        ("session.close", json!({"session":""})),
        (
            "session.answer",
            json!({"session":"","question":"q","confirmed":true}),
        ),
        ("session.answer", json!({"session":"s","question":"q"})),
        (
            "session.answer",
            json!({"session":"s","question":"q","confirmed":false,"value":"x"}),
        ),
        (
            "session.answer",
            json!({"session":"s","question":"q","confirmed":true,"value":"x","cancelled":false}),
        ),
    ] {
        assert_eq!(
            envelope(kind, payload).refusal(),
            Some(ErrorCode::Invalid),
            "{kind}"
        );
    }
    for field in [
        json!({"confirmed":false}),
        json!({"value":""}),
        json!({"cancelled":false}),
    ] {
        let mut payload = json!({"session":"s","question":"q"});
        payload
            .as_object_mut()
            .unwrap()
            .extend(field.as_object().unwrap().clone());
        assert_eq!(envelope("session.answer", payload).refusal(), None);
    }
}
