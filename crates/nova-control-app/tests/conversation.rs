use nova_control_app::{Conversation, ConversationEvent, ConversationState};

#[test]
fn user_sent_moves_current_into_history_without_tail() {
    let mut view = Conversation::default();
    view.apply(ConversationEvent::Push("hola".into()));
    view.apply(ConversationEvent::UserSent("sí".into()));
    assert_eq!(view.history.len(), 2);
    assert!(view.history.iter().all(|message| !message.tail));
    assert_eq!(view.state, ConversationState::Thinking);
    assert!(view.current.is_none());
}

#[test]
fn delta_starts_and_appends_speaking() {
    let mut view = Conversation::default();
    view.apply(ConversationEvent::UserSent("hola".into()));
    view.apply(ConversationEvent::Delta("ho".into()));
    view.apply(ConversationEvent::Delta("la".into()));
    assert_eq!(view.current.as_ref().unwrap().text, "hola");
    assert!(view.current.as_ref().unwrap().tail);
    assert_eq!(view.state, ConversationState::Speaking);
}

#[test]
fn final_replaces_text_and_returns_idle() {
    let mut view = Conversation::default();
    view.apply(ConversationEvent::Delta("partial".into()));
    view.apply(ConversationEvent::Final("complete".into()));
    assert_eq!(view.current.unwrap().text, "complete");
    assert_eq!(view.state, ConversationState::Idle);
}

#[test]
fn error_is_visible_and_returns_idle() {
    let mut view = Conversation::default();
    view.apply(ConversationEvent::UserSent("hola".into()));
    view.apply(ConversationEvent::Error("falló".into()));
    assert_eq!(view.current.unwrap().text, "falló");
    assert_eq!(view.state, ConversationState::Idle);
}

#[test]
fn push_archives_previous_and_marks_current() {
    let mut view = Conversation::default();
    view.apply(ConversationEvent::Final("previo".into()));
    view.apply(ConversationEvent::Push("aviso".into()));
    assert_eq!(view.history[0].text, "previo");
    assert!(!view.history[0].tail);
    assert!(view.current.unwrap().push);
    assert_eq!(view.state, ConversationState::Idle);
}

#[test]
fn cancel_returns_idle_and_preserves_partial_text() {
    let mut view = Conversation::default();
    view.apply(ConversationEvent::Delta("parcial".into()));
    view.apply(ConversationEvent::Cancel);
    assert_eq!(view.current.unwrap().text, "parcial");
    assert_eq!(view.state, ConversationState::Idle);
}

#[test]
fn history_is_capped_at_200() {
    let mut view = Conversation::default();
    for i in 0..205 {
        view.apply(ConversationEvent::UserSent(i.to_string()));
    }
    assert_eq!(view.history.len(), 200);
    assert_eq!(view.history[0].text, "5");
    assert_eq!(view.history[199].text, "204");
}
