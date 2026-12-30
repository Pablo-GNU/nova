use nova_proto::{decode_frame, encode_frame, ErrorCode, Message, PROTOCOL_MINOR};

#[test]
fn style_wire_round_trip_and_unknown() {
    assert_eq!(PROTOCOL_MINOR, 20);
    for (kind, payload) in [
        ("control.style.get", "{}"),
        ("control.style.set", "{\"avatar\":\"gentleman\"}"),
        ("control.style.result", "{\"avatar\":\"pablo\"}"),
        ("control.style.changed", "{\"avatar\":\"gentleman\"}"),
    ] {
        let wire = format!("{{\"v\":1,\"id\":\"1\",\"node\":\"n\",\"ref\":null,\"type\":\"{kind}\",\"payload\":{payload}}}");
        let frame = decode_frame(&wire).unwrap();
        assert!(!matches!(frame.message, Message::Unknown(_)));
        assert_eq!(frame.refusal(), None);
        assert_eq!(decode_frame(&encode_frame(&frame).unwrap()).unwrap(), frame);
    }
    for kind in ["control.style.set", "control.style.result", "control.style.changed"] {
        let wire = format!("{{\"v\":1,\"id\":\"1\",\"node\":\"n\",\"ref\":null,\"type\":\"{kind}\",\"payload\":{{\"avatar\":\"future\"}}}}");
        let frame = decode_frame(&wire).unwrap();
        assert!(!matches!(frame.message, Message::Unknown(_)));
        assert_eq!(frame.refusal(), if kind == "control.style.set" { Some(ErrorCode::Invalid) } else { None });
    }
}
