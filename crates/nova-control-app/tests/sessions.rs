use nova_control_app::{
    merge_nodes, parse_session_answer, render_session_record, SessionCursor, SessionLine,
};
use nova_control_core::Answer;
use serde_json::json;

#[test]
fn renders_messages_and_events() {
    assert_eq!(
        render_session_record(&json!({"role":"user","content":"hello"})),
        vec![SessionLine::User("> hello".into())]
    );
    assert_eq!(
        render_session_record(
            &json!({"role":"assistant","content":[{"type":"text","text":"hi"},{"type":"toolCall","name":"read"}]})
        ),
        vec![
            SessionLine::Tool("· read".into()),
            SessionLine::Assistant("hi".into())
        ]
    );
    assert_eq!(
        render_session_record(
            &json!({"type":"message_end","message":{"role":"assistant","content":"hi"}})
        ),
        vec![SessionLine::Assistant("hi".into())]
    );
    assert_eq!(
        render_session_record(
            &json!({"role":"toolResult","toolName":"read","isError":true,"content":[{"type":"text","text":"bad"}]})
        ),
        vec![SessionLine::Error("! tool read: bad".into())]
    );
    assert_eq!(
        render_session_record(&json!({"type":"tool_execution_start","toolName":"read"})),
        vec![SessionLine::Tool("· read".into())]
    );
    assert_eq!(
        render_session_record(
            &json!({"type":"extension_ui_request","method":"notify","message":"hello"})
        ),
        vec![SessionLine::Notice("! [info] hello".into())]
    );
    assert_eq!(
        render_session_record(&json!({"type":"nova_error","step":"read","message":"bad"})),
        vec![SessionLine::Error("! read: bad".into())]
    );
    assert_eq!(
        render_session_record(&json!({"type":"nova_gap","dropped":3})),
        vec![SessionLine::Error("! 3 records dropped".into())]
    );
    assert_eq!(
        render_session_record(&json!({"type":"agent_settled"})),
        vec![SessionLine::Done("— done".into())]
    );
}

#[test]
fn renders_snapshot_pending_question_without_type() {
    assert_eq!(
        render_session_record(&json!({"id":"q", "title":"Proceed?", "method":"confirm"})),
        vec![SessionLine::Ask {
            id: "q".into(),
            kind: "confirm".into(),
            text: "? [confirm] Proceed?".into(),
            options: vec![]
        }]
    );
}

#[test]
fn renders_questions_with_action_data() {
    for (kind, options) in [
        ("confirm", vec![]),
        ("select", vec!["one".to_string(), "two".to_string()]),
        ("input", vec![]),
    ] {
        let record = json!({"type":"extension_ui_request","method":kind,"id":"q1","title":"Question","options":options});
        assert_eq!(
            render_session_record(&record),
            vec![SessionLine::Ask {
                id: "q1".into(),
                kind: kind.into(),
                text: format!("? [{kind}] Question — {}", options.join(", ")),
                options
            }]
        );
    }
}

#[test]
fn merges_nodes_stably_without_blanks_or_duplicates() {
    assert_eq!(
        merge_nodes(
            &[
                "win-desktop".into(),
                "linux-1".into(),
                "win-desktop".into(),
                " ".into()
            ],
            &["win-desktop".into(), "win-desktop/wsl".into()]
        ),
        vec!["win-desktop", "linux-1", "win-desktop/wsl"]
    );
}

#[test]
fn maps_answer_choices() {
    assert_eq!(parse_session_answer("yes", None), Ok(Answer::Yes));
    assert_eq!(parse_session_answer("no", None), Ok(Answer::No));
    assert_eq!(parse_session_answer("cancel", None), Ok(Answer::Cancel));
    assert_eq!(
        parse_session_answer("value", Some("hello".into())),
        Ok(Answer::Value("hello".into()))
    );
    assert!(parse_session_answer("value", None).is_err());
    assert!(parse_session_answer("bogus", None).is_err());
}

#[test]
fn cursor_advances_without_rewinding_and_resets() {
    let mut cursor = SessionCursor::default();
    assert_eq!(cursor.since(), None);
    cursor.advance(3);
    assert_eq!(cursor.since(), Some(3));
    cursor.advance(2);
    assert_eq!(cursor.since(), Some(3));
    cursor.advance(8);
    assert_eq!(cursor.since(), Some(8));
    cursor.reset();
    assert_eq!(cursor.since(), None);
}
