use nova_proto::*;
use serde_json::json;

fn envelope(kind: &str, payload: serde_json::Value) -> Envelope {
    decode_frame(&json!({"v":1,"id":"a","node":"n","type":kind,"payload":payload}).to_string()).unwrap()
}

#[test]
fn desktop_round_trips() {
    for (kind, payload) in [
        ("node.desktop.call", json!({"call_id":"nodes","caller":"agent","op":"nodes","args":{}})),
        ("node.desktop.call", json!({"call_id":"c1","caller":"gentle-shell n","op":"open","args":{"node":"n","controller":"test"}})),
        ("node.desktop.call", json!({"call_id":"c2","caller":"gentle-shell n","op":"wait","args":{"ticket":"t"}})),
        ("node.desktop.call", json!({"call_id":"c3","caller":"gentle-shell n","op":"act","args":{"node":"n","token":"t","request":{"type":"desktop.type","payload":{"text":"hi"}}}})),
        ("node.desktop.call", json!({"call_id":"c4","caller":"gentle-shell n","op":"close","args":{"node":"n","token":"t"}})),
        ("node.desktop.call", json!({"call_id":"c5","caller":"gentle-shell n","op":"dequeue","args":{"ticket":"t"}})),
        ("node.desktop.result", json!({"call_id":"c1","ok":true,"result":{"queued":true,"ticket":"t","position":1}})),
        ("node.desktop.result", json!({"call_id":"c2","ok":false,"error":{"code":"offline","message":"offline"}})),
        ("desktop.open", json!({"session":"s","controller":"c","purple_border":true})),
        ("desktop.close", json!({"session":"s","reason":"emergency_stop"})),
        ("desktop.screenshot", json!({"session":"s","display":0,"max_dimension":800})),
        ("desktop.screenshot.result", json!({"session":"s","png":"aGVsbG8=","width":1,"height":1,"display":0})),
        ("desktop.pointer.move", json!({"session":"s","x":10,"y":20})),
        ("desktop.pointer.click", json!({"session":"s","button":"left","count":2})),
        ("desktop.pointer.scroll", json!({"session":"s","x":-1,"y":2})),
        ("desktop.key", json!({"session":"s","key":"a","modifiers":["control","shift"]})),
        ("desktop.type", json!({"session":"s","text":"hola"})),
        ("desktop.launch", json!({"session":"s","program":"notepad","args":[]})),
        ("desktop.exec", json!({"session":"s","request":{"command":{"kind":"shell","line":"echo ok"},"cwd":null,"env":{},"stdin":false,"timeout_secs":null,"max_output_bytes":null}})),
        ("desktop.exec.stream", json!({"session":"s","stream":"stdout","chunk":"aGk=","seq":0})),
        ("desktop.exec.result", json!({"session":"s","exit_code":0,"signal":null,"duration_ms":1,"truncated":false})),
        ("desktop.result", json!({"session":"s","ok":true})),
        ("control.desktop.request", json!({"request_id":1,"node":"n","controller":"c"})),
        ("control.desktop.answer", json!({"request_id":1,"accept":true})),
        ("control.desktop.stop", json!({"node":null})),
        ("control.desktop.stop", json!({"node":"n"})),
        ("control.desktop.list", json!({})),
        ("control.desktop.dequeue", json!({"queue_id":17})),
        ("control.desktop.changed", json!({"pending":[],"active":[],"queue":[{"queue_id":17,"node":"n","controller":"c","position":1,"since_ms":123}]})),
        ("control.desktop.changed", json!({"pending":[],"active":[],"queue":[]})),
        ("control.desktop.changed", json!({"pending":[{"request_id":1,"node":"n","controller":"c","expires_ms":123}],"active":[{"node":"m","controller":"d","since_ms":100,"idle_expires_ms":456}],"queue":[]})),
        ("error", json!({"code":"no_screen","message":"no screen","ref":null})),
    ] {
        let e = envelope(kind, payload.clone());
        assert!(!matches!(e.message, Message::Unknown(_)), "{kind}");
        if kind == "error" { assert!(!matches!(e.message, Message::Error(ErrorPayload { code: ErrorCode::Unknown, .. }))); }
        assert_eq!(e.refusal(), None, "{kind}");
        assert_eq!(decode_frame(&encode_frame(&e).unwrap()).unwrap(), e, "{kind}");
        assert_eq!(serde_json::from_str::<serde_json::Value>(&encode_frame(&e).unwrap()).unwrap()["payload"], payload, "{kind}");
    }
}

#[test]
fn screenshot_bound_and_action_unknowns() {
    for (size, expected) in [(512 * 1024, None), (512 * 1024 + 4, Some(ErrorCode::Invalid))] {
        let e = envelope("desktop.screenshot.result", json!({"session":"s","png":"A".repeat(size),"width":1,"height":1,"display":0}));
        assert_eq!(e.refusal(), expected);
        assert!(encode_frame(&e).unwrap().len() < 1024 * 1024);
    }
    assert_eq!(envelope("desktop.close", json!({"session":"s","reason":"future"})).refusal(), Some(ErrorCode::Unsupported));
    assert_eq!(envelope("desktop.pointer.click", json!({"session":"s","button":"future","count":1})).refusal(), Some(ErrorCode::Unsupported));
}
