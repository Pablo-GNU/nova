use nova_control_app::{notification_body, should_send, Transcript};
use nova_control_core::ChatEvent;

#[test]
fn push_stream_creates_only_one_nova_message() {
    let mut transcript = Transcript::default();
    transcript.apply_push("p", &ChatEvent::Delta { text: "Ho".into() });
    transcript.apply_push("p", &ChatEvent::Delta { text: "la".into() });
    assert_eq!(transcript.messages().len(), 1);
    assert_eq!(transcript.messages()[0].role, "assistant");
    assert_eq!(transcript.messages()[0].text, "Hola");
    transcript.apply_push(
        "p",
        &ChatEvent::Final {
            text: "Hola!".into(),
            aborted: false,
        },
    );
    assert_eq!(transcript.messages()[0].text, "Hola!");
}

#[test]
fn notification_sanitizes_and_limits_unicode_characters() {
    assert_eq!(notification_body(" hola\n\t mundo\u{0} "), "hola mundo");
    assert_eq!(notification_body(&"é".repeat(141)).chars().count(), 140);
    assert_eq!(notification_body("  "), "");
}

#[test]
fn presence_throttles_active_but_never_inactive() {
    assert!(should_send(0, None, true));
    assert!(!should_send(19_999, Some(0), true));
    assert!(should_send(20_000, Some(0), true));
    assert!(should_send(1, Some(0), false));
    assert!(!should_send(0, Some(1), true));
}
