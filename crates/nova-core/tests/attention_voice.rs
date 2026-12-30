use nova_core::attention_voice::{intent, Action, Language, Session};
use nova_proto::ControlAttentionItem;

fn item(id: i64, options: Option<&[&str]>) -> ControlAttentionItem {
    ControlAttentionItem { question: None, id, node: format!("node{id}"), session: format!("session{id}"), kind: "needs_you".into(), title: "title".into(), cwd: String::new(), detail: Some(format!("Question {id}?")), question_id: Some("q".into()), options: options.map(|v| v.iter().map(|s| (*s).into()).collect()), since: 0, created_at: 0, updated_at: 0, resolved_at: None, resolution: None }
}

#[test]
fn pending_action_cannot_be_answered_by_voice() {
    let mut action = item(1, Some(&["Permitir", "Rechazar"]));
    action.session = "nova.action.0123456789abcdef".into();
    let mut session = Session::default();
    session.start("dime las notificaciones", vec![action]).unwrap();
    for input in ["permitir", "uno", "rechazar", "dos"] {
        assert_eq!(session.input(input), Action::Speak("Esta acción se aprueba en la pantalla de Control.".into()));
        assert_eq!(session.current_id(), Some(1));
    }
}

#[test]
fn secret_proposals_cannot_be_answered_by_voice() {
    let mut proposal=item(1,Some(&["Permitir","Rechazar"])); proposal.session="nova.secret.confirm:0123456789abcdef0123456789abcdef".into();
    let mut session=Session::default(); session.start("dime las notificaciones",vec![proposal]).unwrap();
    for input in ["permitir","uno","rechazar","dos"] { assert_eq!(session.input(input),Action::Speak("Las propuestas de secretos se aprueban en la pantalla de Control.".into())); assert_eq!(session.current_id(),Some(1)); }
}

#[test]
fn skill_proposals_cannot_be_answered_by_voice() {
    let mut proposal=item(1,Some(&["Permitir","Rechazar"])); proposal.session="nova.skill.confirm:0123456789abcdef0123456789abcdef".into();
    let mut session=Session::default(); session.start("dime las notificaciones",vec![proposal]).unwrap();
    for input in ["permitir","uno","rechazar","dos"] { assert_eq!(session.input(input),Action::Speak("Las propuestas de skills se aprueban en la pantalla de Control.".into())); assert_eq!(session.current_id(),Some(1)); }
}

#[test]
fn finished_is_informational_and_notice_is_not_read() {
    let mut finished = item(2, None);
    finished.kind = "finished".into();
    finished.detail = Some("Final report".into());
    let mut notice = item(1, None);
    notice.kind = "notice".into();
    let mut session = Session::default();
    let text = session.start("dime las notificaciones", vec![notice, finished]).unwrap();
    assert!(text.contains("Final report") && !text.contains("Question 1"));
    assert_eq!(session.input("vale"), Action::Dismiss { attention_id: 2 });
    assert!(session.answer_outcome(true).unwrap().contains("vista"));
}

#[test]
fn informational_notifications_skip_or_mark_seen() {
    for kind in ["finished", "failed"] {
        let mut info = item(1, None); info.kind = kind.into(); info.detail = Some("Final report".into());
        for phrase in ["siguiente", "next", "salta", "skip"] {
            let mut session = Session::default();
            assert!(session.start("dime las notificaciones", vec![info.clone(), item(2, None)]).unwrap().contains("Final report"));
            assert!(matches!(session.input(phrase), Action::Speak(text) if text.contains("Question 2?")));
            assert_eq!(session.current_id(), Some(2));
        }
        for phrase in ["vale", "visto", "ok", "okay", "entendido", "de acuerdo"] {
            let mut session = Session::default();
            assert!(session.start("dime las notificaciones", vec![info.clone()]).unwrap().contains("Final report"));
            assert_eq!(session.input(phrase), Action::Dismiss { attention_id: 1 });
        }
    }
}

#[test]
fn intent_variants_and_non_matches() {
    for text in ["DIME LAS NOTIFICACIONES", "¿Qué notificaciones tengo?", "LÉEME las notificaciones", "muestra mis notificaciones"] { assert_eq!(intent(text), Some(Language::Spanish), "{text}"); }
    for text in ["read my notifications", "What notifications do I have?", "show me the notifications"] { assert_eq!(intent(text), Some(Language::English), "{text}"); }
    for text in ["", "notificaciones", "no leas mis notificaciones", "delete my notifications", "what time is it", "dime las notificaciones de ayer"] { assert_eq!(intent(text), None, "{text}"); }
}

#[test]
fn ordered_reading_and_option_answers() {
    for phrase in ["la dos", "opción 2", "2", "AZÚL"] {
        let mut session = Session::default();
        let text = session.start("dime las notificaciones", vec![item(1, Some(&["Rojo", "Azul"])), item(2, None)]).unwrap();
        assert!(text.contains("node1") && text.contains("session1") && text.contains("Question 1?") && text.contains("1. Rojo") && text.contains("2. Azul"));
        assert_eq!(session.input(phrase), Action::Answer { attention_id: 1, value: "Azul".into() });
        assert_eq!(session.input("otro"), Action::Waiting);
        let text = session.answer_outcome(true).unwrap();
        assert!(text.contains("respondida") && text.contains("node2") && text.contains("Question 2?"));
        assert_eq!(session.input("texto libre"), Action::Answer { attention_id: 2, value: "texto libre".into() });
        let text = session.answer_outcome(true).unwrap();
        assert!(text.contains("respondida") && text.to_lowercase().contains("no tienes notificaciones pendientes"));
        assert!(!session.is_reading());
    }
}

#[test]
fn skip_exit_withdrawals_failure_and_empty() {
    let mut session = Session::default();
    assert_eq!(session.start("dime las notificaciones", vec![]).unwrap(), "No tienes notificaciones pendientes.");
    assert!(!session.is_reading());
    session.start("dime las notificaciones", vec![item(1, None), item(2, None), item(3, None)]).unwrap();
    session.withdraw(&[2]);
    let Action::Speak(text) = session.input("siguiente") else { panic!("expected speech") };
    assert!(text.contains("node3") && !text.contains("node2"));
    assert_eq!(session.input("respuesta"), Action::Answer { attention_id: 3, value: "respuesta".into() });
    let text = session.answer_outcome(false).unwrap();
    assert!(text.to_lowercase().contains("no se pudo") && text.contains("pendiente"));
    assert!(!session.is_reading());
    session.start("dime las notificaciones", vec![item(1, None), item(2, None)]).unwrap();
    let text = session.withdraw(&[1]).unwrap();
    assert!(text.contains("node2"));
    assert!(matches!(session.input("luego"), Action::Speak(_)));
    assert!(!session.is_reading());
    assert_eq!(session.input("hello"), Action::Ignored);
}

#[test]
fn all_navigation_phrases_and_withdrawn_tail() {
    for phrase in ["siguiente", "salta", "next"] {
        let mut session = Session::default();
        session.start("dime las notificaciones", vec![item(1, None), item(2, None)]).unwrap();
        assert!(matches!(session.input(phrase), Action::Speak(text) if text.contains("node2")));
    }
    for phrase in ["salir", "basta", "luego", "stop", "exit"] {
        let mut session = Session::default();
        session.start("dime las notificaciones", vec![item(1, None)]).unwrap();
        assert!(matches!(session.input(phrase), Action::Speak(_)));
        assert!(!session.is_reading());
    }
    let mut session = Session::default();
    session.start("dime las notificaciones", vec![item(1, None)]).unwrap();
    assert_eq!(session.withdraw(&[1]).as_deref(), Some("No tienes notificaciones pendientes."));
    assert!(!session.is_reading());
}

#[test]
fn reconcile_drops_withdrawn_and_ignores_new_items() {
    let mut session = Session::default();
    session.start("dime las notificaciones", vec![item(1, None), item(2, None)]).unwrap();
    let speech = session.reconcile(&[item(2, None), item(3, None)]).unwrap();
    assert!(speech.contains("node2"));
    assert!(matches!(session.input("siguiente"), Action::Speak(text) if !text.contains("node3")));
    assert!(!session.is_reading());
}

#[test]
fn answer_outcome_is_separate_from_next_question_for_withdrawal() {
    let mut session = Session::default();
    session.start("dime las notificaciones", vec![item(1, None), item(2, None)]).unwrap();
    assert!(matches!(session.input("respuesta"), Action::Answer { attention_id: 1, .. }));
    let (outcome, next) = session.answer_outcome_parts(true).unwrap();
    assert!(outcome.contains("respondida"));
    let (id, question) = next.unwrap();
    assert_eq!(id, 2);
    assert!(question.contains("node2"));
}

#[test]
fn unrecognized_option_has_spoken_feedback() {
    let mut session = Session::default();
    session.start("dime las notificaciones", vec![item(1, Some(&["sí", "no"]))]).unwrap();
    assert_eq!(session.input("no sé"), Action::Speak("No te he entendido; di el número de la opción, siguiente o salir.".into()));
    assert!(session.is_reading());
}

#[test]
fn english_and_invalid_options() {
    let mut session = Session::default();
    let text = session.start("read my notifications", vec![item(1, Some(&["Yes", "No"])), item(2, None)]).unwrap();
    assert!(text.contains("Question 1?") && text.contains("1. Yes"));
    assert!(matches!(session.input("unrelated"), Action::Speak(_)));
    assert_eq!(session.input("option two"), Action::Answer { attention_id: 1, value: "No".into() });
    assert!(session.answer_outcome(false).unwrap().contains("pending"));
    assert!(matches!(session.input("exit"), Action::Speak(_)));
    assert!(!session.is_reading());
    assert!(session.start("read my notifications", vec![]).unwrap().contains("no pending notifications"));
}
