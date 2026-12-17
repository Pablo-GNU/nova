use nova_control_app::{Transcript, Turn, TurnState, TurnTranscript};
use serde_json::{json, Value};

#[test]
fn snapshot_serializes_turn_lifecycle_and_ownership() {
    let mut transcript = TurnTranscript::default();
    for (id, state, local, finished, position) in [
        (1, TurnState::Queued, true, false, Some(2)),
        (2, TurnState::Running, false, false, None),
        (3, TurnState::Done, false, false, None),
        (4, TurnState::Cancelled, false, false, None),
        (5, TurnState::Error, false, false, None),
        (6, TurnState::Queued, true, true, None),
    ] {
        transcript.turns.insert(id, Turn { state, local, finished, position, user: Some("hello".into()), ..Default::default() });
    }
    let messages = serde_json::to_value(transcript.to_messages()).unwrap();
    for (index, status) in ["queued", "running", "done", "done", "done", "done"].iter().enumerate() {
        let user = &messages[index * 2];
        let assistant = &messages[index * 2 + 1];
        assert_eq!(assistant["status"], *status);
        assert_eq!(assistant.get("local"), if index == 0 || index == 5 { Some(&json!(true)) } else { None });
        assert_eq!(assistant.get("position").cloned(), if index == 0 { Some(json!(2)) } else { None });
        assert!(user.get("status").is_none());
        assert!(user.get("position").is_none());
        assert!(user.get("local").is_none());
    }
    let mut legacy = Transcript::default();
    legacy.start("legacy", "hello");
    let legacy: Value = serde_json::to_value(legacy.messages()).unwrap();
    assert!(legacy.as_array().unwrap().iter().all(|message| message.get("status").is_none() && message.get("position").is_none() && message.get("local").is_none()));
}
