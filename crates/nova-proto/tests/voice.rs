use nova_proto::*;
use serde_json::{json, Value};

fn decode(kind: &str, payload: Value) -> Result<Envelope, ProtoError> {
    decode_frame(&json!({"v":1,"id":"utterance","node":"n","ref":"request","type":kind,"payload":payload}).to_string())
}

#[test]
fn voice_wire_roundtrip_and_unknown_fields() {
    for (kind, payload) in [
        ("control.listen.start", json!({"format":"pcm16","rate":16000,"channels":1,"max_ms":30000})),
        ("control.listen.cancel", json!({"stream_id":1})),
        ("control.speak.cancel", json!({"stream_id":1})),
        ("control.speak.done", json!({"stream_id":1})),
        ("control.voice.set", json!({"speak":true})),
        ("control.listen.accept", json!({"stream_id":1,"codec":"pcm16","sample_rate":16000,"frame_ms":20,"max_secs":30})),
        ("control.listen.reject", json!({"reason":"busy"})),
        ("control.listen.end", json!({"stream_id":1,"reason":"limit"})),
        ("control.transcript", json!({"stream_id":1,"text":"hello","final":true,"provider":"stt"})),
        ("control.speak.start", json!({"turn_id":1,"stream_id":2,"codec":"pcm16","sample_rate":16000,"text":"hello"})),
        ("control.speak.end", json!({"stream_id":2,"reason":"error"})),
    ] {
        let e = decode(kind, payload.clone()).unwrap();
        assert!(!matches!(e.message, Message::Unknown(_)), "{kind}");
        assert_eq!(e.refusal(), None, "{kind}");
        assert_eq!(e.r#ref.as_deref(), Some("request"));
        assert_eq!(decode_frame(&encode_frame(&e).unwrap()).unwrap(), e);
        let mut extra = payload;
        extra["future"] = json!(true);
        assert_eq!(decode(kind, extra).unwrap(), e, "{kind}");
    }
    assert_eq!(PROTOCOL_MINOR, 20);
}

#[test]
fn wake_flag_wire_compatibility() {
    let payload = json!({"format":"pcm16", "rate":16000, "channels":1});
    let absent = decode("control.listen.start", payload.clone()).unwrap();
    assert!(matches!(&absent.message, Message::ControlListenStart(start) if !start.wake));
    let encoded: Value = serde_json::from_str(&encode_frame(&absent).unwrap()).unwrap();
    assert!(encoded["payload"].get("wake").is_none());
    let mut enabled = payload;
    enabled["wake"] = json!(true);
    let enabled = decode("control.listen.start", enabled).unwrap();
    assert!(matches!(&enabled.message, Message::ControlListenStart(start) if start.wake));
    assert_eq!(decode_frame(&encode_frame(&enabled).unwrap()).unwrap(), enabled);
    assert_eq!(WAKE_CHECK_MINOR, 16);
}

#[test]
fn voice_validation() {
    for rate in [8000, 48000] {
        assert_eq!(decode("control.listen.start", json!({"format":"pcm16","rate":rate,"channels":1})).unwrap().refusal(), None);
    }
    for (kind, payload) in [
        ("control.listen.start", json!({"format":"opus","rate":16000,"channels":1})),
        ("control.listen.start", json!({"format":"pcm16","rate":7999,"channels":1})),
        ("control.listen.start", json!({"format":"pcm16","rate":48001,"channels":1})),
        ("control.listen.start", json!({"format":"pcm16","rate":16000,"channels":2})),
        ("control.listen.accept", json!({"stream_id":1,"codec":"opus","sample_rate":16000,"frame_ms":20,"max_secs":30})),
        ("control.listen.accept", json!({"stream_id":1,"codec":"pcm16","sample_rate":7999,"frame_ms":20,"max_secs":30})),
        ("control.speak.start", json!({"turn_id":1,"stream_id":2,"codec":"opus","sample_rate":16000,"text":"hi"})),
        ("control.speak.start", json!({"turn_id":1,"stream_id":2,"codec":"pcm16","sample_rate":48001,"text":"hi"})),
        ("control.transcript", json!({"stream_id":1,"text":"x".repeat(MAX_CONTROL_TEXT_BYTES+1),"final":true})),
        ("control.speak.start", json!({"turn_id":1,"stream_id":2,"codec":"pcm16","sample_rate":16000,"text":"x".repeat(MAX_CONTROL_TEXT_BYTES+1)})),
        ("control.listen.reject", json!({"reason":"other"})),
        ("control.listen.end", json!({"stream_id":1,"reason":"other"})),
    ] { assert_eq!(decode(kind, payload).unwrap().refusal(), Some(ErrorCode::Invalid), "{kind}"); }
    for kind in ["control.listen.cancel", "control.speak.cancel", "control.speak.done"] {
        assert!(decode(kind, json!({"stream_id":4294967296u64})).is_err(), "{kind}");
    }
    for reason in ["busy", "stt_unavailable", "rate_limited", "muted", "unauthorized", "unsupported"] {
        assert_eq!(decode("control.listen.reject", json!({"reason":reason})).unwrap().refusal(), None);
    }
    for reason in ["limit", "cancelled", "error"] {
        assert_eq!(decode("control.listen.end", json!({"stream_id":1,"reason":reason})).unwrap().refusal(), None);
    }
}
