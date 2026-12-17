use nova_control_app::{validate_chat, Transcript, TranscriptLine};
use nova_control_core::ChatEvent;
use nova_control_app::{TurnTranscript, TurnState};
use nova_proto::{ControlTurnEvent, ControlTurnEventKind as Kind};

fn turn(id: u64, kind: Kind, text: Option<&str>) -> ControlTurnEvent {
    ControlTurnEvent { conversation_id: None, turn_id: id, origin: "remote".into(), kind,
        text: text.map(str::to_owned), tool: None, aborted: None, code: None,
        message: None, position: None }
}

#[test]
fn turn_transcript_interleaving_and_lifecycle() {
    let mut t = TurnTranscript::default();
    t.register_local(1, "local");
    t.apply_own_reply(1, &ChatEvent::Delta { text: "a".into() });
    t.apply_event(&turn(1, Kind::User, Some("local")));
    t.apply_event(&turn(1, Kind::Delta, Some("a")));
    t.apply_own_reply(1, &ChatEvent::Delta { text: "a".into() });
    assert_eq!(t.to_messages()[1].text, "a");
    t.apply_event(&turn(2, Kind::User, Some("remote")));
    let mut queued = turn(2, Kind::Queued, None); queued.position = Some(2);
    t.apply_event(&queued);
    assert_eq!(t.turns[&2].state, TurnState::Queued);
    assert_eq!(t.turns[&2].position, Some(2));
    t.apply_event(&turn(2, Kind::Started, None));
    assert_eq!(t.turns[&2].state, TurnState::Running);
    let mut tool = turn(2, Kind::Tool, None); tool.tool = Some("buscar".into());
    t.apply_event(&tool);
    let mut final_event = turn(2, Kind::Final, Some("fin")); final_event.aborted = Some(true);
    t.apply_event(&final_event);
    let messages = t.to_messages();
    assert_eq!(messages[2].text, "remote");
    assert_eq!(messages[3].text, "fin");
    assert_eq!(messages[3].lines, vec![TranscriptLine::Tool("buscar".into()), TranscriptLine::Error("Detenido".into())]);
    t.apply_event(&turn(3, Kind::User, Some("three")));
    t.apply_event(&turn(3, Kind::Cancelled, None));
    assert_eq!(t.turns[&3].state, TurnState::Cancelled);
    assert_eq!(t.to_messages()[5].lines, vec![TranscriptLine::Error("Detenido".into())]);
    t.reset(); assert!(t.to_messages().is_empty());
}

#[test]
fn turn_transcript_events_before_replies_are_not_duplicated() {
    let mut t = TurnTranscript::default();
    t.apply_event(&turn(9, Kind::User, Some("remote")));
    t.register_local(9, "local");
    t.apply_event(&turn(9, Kind::Delta, Some("hola")));
    t.apply_own_reply(9, &ChatEvent::Delta { text: "hola".into() });
    assert_eq!(t.to_messages()[0].text, "local");
    assert_eq!(t.to_messages()[1].text, "hola");
}

#[test]
fn transcript_reduces_stream_and_preserves_turns() {
    let mut t = Transcript::default();
    t.start("1", "hola");
    t.apply("1", &ChatEvent::Delta { text: "par".into() });
    t.apply(
        "1",
        &ChatEvent::Tool {
            name: "buscar".into(),
        },
    );
    t.apply(
        "1",
        &ChatEvent::Delta {
            text: "cial".into(),
        },
    );
    assert_eq!(t.messages()[1].text, "parcial");
    assert_eq!(
        t.messages()[1].lines,
        vec![TranscriptLine::Tool("buscar".into())]
    );
    t.apply(
        "1",
        &ChatEvent::Final {
            text: "completo".into(),
            aborted: false,
        },
    );
    assert_eq!(t.messages()[1].text, "completo");
    t.start("2", "otro");
    t.apply(
        "2",
        &ChatEvent::Error {
            code: "cancelled".into(),
            message: "cancelled".into(),
        },
    );
    assert_eq!(
        t.messages()[3].lines,
        vec![TranscriptLine::Error("Detenido".into())]
    );
    t.start("3", "tercero");
    t.apply(
        "3",
        &ChatEvent::Final {
            text: "fin".into(),
            aborted: true,
        },
    );
    assert_eq!(
        t.messages()[5].lines,
        vec![TranscriptLine::Error("Detenido".into())]
    );
    t.start("4", "cuarto");
    t.apply(
        "4",
        &ChatEvent::Error {
            code: "offline".into(),
            message: "perdido".into(),
        },
    );
    assert_eq!(
        t.messages()[7].lines,
        vec![TranscriptLine::Error("perdido".into())]
    );
    assert_eq!(t.messages()[0].text, "hola");
}

#[test]
fn turn_transcript_error_and_reply_fallback() {
    let mut t = TurnTranscript::default();
    t.register_local(1, "hola");
    t.apply_own_reply(1, &ChatEvent::Tool { name: "buscar".into() });
    t.apply_own_reply(1, &ChatEvent::Final { text: "fin".into(), aborted: true });
    assert_eq!(t.to_messages()[1].text, "fin");
    assert_eq!(t.to_messages()[1].lines, vec![TranscriptLine::Tool("buscar".into()), TranscriptLine::Error("Detenido".into())]);
    let mut error = turn(2, Kind::Error, None);
    error.code = Some("offline".into()); error.message = Some("perdido".into());
    t.apply_event(&error);
    assert_eq!(t.turns[&2].state, TurnState::Error);
    assert_eq!(t.to_messages().last().unwrap().lines, vec![TranscriptLine::Error("perdido".into())]);
}

#[test]
fn validation_uses_utf8_bytes_and_rejects_empty() {
    assert!(validate_chat("").is_err());
    assert!(validate_chat(" \n\t").is_err());
    assert!(validate_chat(&"é".repeat(24 * 1024)).is_ok());
    assert!(validate_chat(&"é".repeat(24 * 1024 + 1)).is_err());
    assert!(validate_chat(" hola ").is_ok());
}
