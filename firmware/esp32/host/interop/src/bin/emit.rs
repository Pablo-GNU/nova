use nova_proto::*;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let messages = vec![
        Message::HelloAck(HelloAck { accepted_version:1, heartbeat_interval_secs:15, server_time_ms:123, accepted_minor:13, features:vec!["voice".into()], limits:Some(AckLimits { max_listen_secs:Some(30), follow_up_secs:None, confirm_timeout_secs:None, rate_limit_per_min:None }) }),
        Message::Heartbeat(Heartbeat { timestamp_ms:124 }),
        Message::ControlListenAccept(ControlListenAccept { stream_id:1, codec:"pcm16".into(), sample_rate:16000, frame_ms:20, max_secs:30 }),
        Message::ControlListenReject(ControlListenReject { reason:ControlListenRejectReason::Busy }),
        Message::ControlListenEnd(ControlListenEnd { stream_id:1, reason:ControlListenEndReason::Limit }),
        Message::ControlTranscript(ControlTranscript { stream_id:1, text:"hola".into(), final_:true, provider:Some("stt".into()) }),
        Message::ControlSpeakStart(ControlSpeakStart { turn_id:2, stream_id:3, codec:"pcm16".into(), sample_rate:16000, text:"hola".into() }),
        Message::ControlSpeakEnd(ControlSpeakEnd { stream_id:3, reason:None }),
        Message::ControlTextReply(ControlTextReply { r#ref:"req".into(), turn_id:Some(2), kind:ControlTextReplyKind::Final, text:Some("hola".into()), tool:None, aborted:Some(false), code:None, message:None }),
        Message::ControlTurnEvent(ControlTurnEvent { conversation_id:Some("conv".into()), turn_id:2, origin:"node".into(), kind:ControlTurnEventKind::Delta, text:Some("hola".into()), tool:None, aborted:None, code:None, message:None, position:Some(1) }),
        Message::Error(ErrorPayload { code:ErrorCode::Busy, message:"busy now".into(), r#ref:Some("req".into()) }),
        Message::Unknown(UnknownMessage { type_name:"future".into(), payload:Value::Null }),
    ];
    for message in messages { println!("{}", encode_frame(&Envelope::new("id", "node", Some("req".into()), message))?); }
    Ok(())
}
