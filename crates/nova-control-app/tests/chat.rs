use nova_control_app::{validate_chat, Transcript, TranscriptLine};
use nova_control_core::ChatEvent;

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
fn validation_uses_utf8_bytes_and_rejects_empty() {
    assert!(validate_chat("").is_err());
    assert!(validate_chat(" \n\t").is_err());
    assert!(validate_chat(&"é".repeat(24 * 1024)).is_ok());
    assert!(validate_chat(&"é".repeat(24 * 1024 + 1)).is_err());
    assert!(validate_chat(" hola ").is_ok());
}
