use crate::host::Session;
use nova_control_core::ChatEvent;
use serde_json::json;

pub fn turn_event(session: &Session<'_>, event: nova_control_app::ControlTurnEvent) {
    use nova_control_app::ControlTurnEventKind as Kind;
    let state = session.state;
    let mut chats = state.chats.lock().unwrap();
    let id = event.turn_id.to_string();
    if chats.discard_included_turn(event.turn_id) { return; }
    chats.turns.apply_event(&event);
    let terminal = matches!(event.kind, Kind::Final | Kind::Error | Kind::Cancelled);
    let turn = chats.turns.turns.get_mut(&event.turn_id).unwrap();
    if terminal && turn.local && !turn.finished {
        turn.finished = true;
        chats.gate.finish_chat();
        chats.streams.remove(&id);
    }
    chats.version += 1;
    let kind = match event.kind { Kind::Queued => "queued", Kind::User => "user", Kind::Started => "started", Kind::Delta => "delta", Kind::Tool => "tool", Kind::Final => "final", Kind::Error | Kind::Cancelled => "error" };
    let mut value = json!({"kind":kind, "chat_id":id, "version":chats.version, "text":event.text, "tool":event.tool, "aborted":event.aborted, "code":event.code, "message":event.message, "position":event.position});
    chats.add_event_messages(&mut value);
    if event.kind == Kind::Cancelled { value["code"] = json!("cancelled"); value["message"] = json!("cancelled"); }
    session.host.emit("chat-event", value);
}

pub fn chat_event(session: &Session<'_>, id: &str, event: ChatEvent) -> bool {
    let state = session.state;
    let mut chats = state.chats.lock().unwrap();
    let (mut value, done) = match &event {
        ChatEvent::Tool { name } => (json!({"kind":"tool", "tool":name}), false),
        ChatEvent::Delta { text } => (json!({"kind":"delta", "text":text}), false),
        ChatEvent::Final { text, aborted } => (
            json!({"kind":"final", "text":text, "aborted":aborted}),
            true,
        ),
        ChatEvent::Error { code, message } => (
            json!({"kind":"error", "code":code, "message":message}),
            true,
        ),
    };
    chats.transcript.apply(id, &event);
    if done {
        chats.streams.remove(id);
        chats.gate.finish_chat();
    }
    chats.version += 1;
    value["version"] = json!(chats.version);
    value["chat_id"] = json!(id);
    chats.add_event_messages(&mut value);
    session.host.emit("chat-event", value);
    done
}

pub fn own_turn_reply(session: &Session<'_>, id: u64, event: ChatEvent) -> bool {
    let state = session.state;
    let mut chats = state.chats.lock().unwrap();
    let done = matches!(event, ChatEvent::Final { .. } | ChatEvent::Error { .. });
    if chats.included_local.contains(&id) || chats.discard_included_turn(id) {
        if done && chats.included_local.remove(&id) { chats.gate.finish_chat(); chats.streams.remove(&id.to_string()); }
        return done;
    }
    let (kind, text, tool, aborted, code, message) = match &event {
        ChatEvent::Delta { text } => ("delta", Some(text), None, None, None, None),
        ChatEvent::Tool { name } => ("tool", None, Some(name), None, None, None),
        ChatEvent::Final { text, aborted } => ("final", Some(text), None, Some(*aborted), None, None),
        ChatEvent::Error { code, message } => ("error", None, None, None, Some(code), Some(message)),
    };
    let seen = chats.turns.turns.get(&id).is_some_and(|turn| turn.seen_events);
    chats.turns.apply_own_reply(id, &event);
    let turn = chats.turns.turns.get_mut(&id).unwrap();
    if done && !turn.finished {
        turn.finished = true;
        chats.gate.finish_chat();
    }
    if done { chats.streams.remove(&id.to_string()); }
    if !seen {
        chats.version += 1;
        let mut value = json!({"kind":kind,"chat_id":id.to_string(),"version":chats.version,"text":text,"tool":tool,"aborted":aborted,"code":code,"message":message});
        chats.add_event_messages(&mut value);
        session.host.emit("chat-event", value);
    }
    done
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::{Bridge, Host, Session};
    use serde_json::{json, Value};
    use std::sync::{Arc, Mutex, Weak};

    struct FakeHost {
        state: Weak<Bridge>,
        events: Mutex<Vec<(String, Value)>>,
    }
    impl Host for FakeHost {
        fn emit(&self, event: &str, payload: Value) {
            assert!(self.state.upgrade().unwrap().chats.try_lock().is_err());
            self.events.lock().unwrap().push((event.into(), payload));
        }
        fn emit_to(&self, _: &str, _: &str, _: Value) { panic!("unexpected targeted emit") }
    }
    fn setup() -> (Arc<Bridge>, FakeHost) {
        let state = Arc::new(Bridge::default());
        let host = FakeHost { state: Arc::downgrade(&state), events: Mutex::new(Vec::new()) };
        (state, host)
    }

    #[test]
    fn chat_answer_emits_exact_delta_then_final() {
        let (state, host) = setup();
        {
            let mut chats = state.chats.lock().unwrap();
            chats.start_chat().unwrap();
            chats.transcript.start("c", "question");
        }
        let session = Session { state: &state, host: &host };
        assert!(!chat_event(&session, "c", ChatEvent::Delta { text: "hi".into() }));
        assert!(chat_event(&session, "c", ChatEvent::Final { text: "hello".into(), aborted: false }));
        assert_eq!(*host.events.lock().unwrap(), vec![
            ("chat-event".into(), json!({"kind":"delta","text":"hi","version":1,"chat_id":"c"})),
            ("chat-event".into(), json!({"kind":"final","text":"hello","aborted":false,
                "version":2,"chat_id":"c","messages":[
                    {"chat_id":"c","role":"user","origin":"reply","text":"question","lines":[]},
                    {"chat_id":"c","role":"assistant","origin":"reply","text":"hello","lines":[]}
                ]})),
        ]);
    }

    #[test]
    fn own_cancelled_answer_emits_exact_events() {
        let (state, host) = setup();
        {
            let mut chats = state.chats.lock().unwrap();
            chats.start_chat().unwrap();
            chats.turns.register_local(7, "question");
        }
        let session = Session { state: &state, host: &host };
        assert!(!own_turn_reply(&session, 7, ChatEvent::Delta { text: "hi".into() }));
        assert!(own_turn_reply(&session, 7, ChatEvent::Error {
            code: "cancelled".into(), message: "cancelled".into(),
        }));
        assert_eq!(*host.events.lock().unwrap(), vec![
            ("chat-event".into(), json!({"kind":"delta","chat_id":"7","version":1,"text":"hi",
                "tool":null,"aborted":null,"code":null,"message":null})),
            ("chat-event".into(), json!({"kind":"error","chat_id":"7","version":2,"text":null,
                "tool":null,"aborted":null,"code":"cancelled","message":"cancelled","messages":[
                    {"chat_id":"7","role":"user","origin":"reply","text":"question","lines":[]},
                    {"chat_id":"7","role":"assistant","origin":"reply","text":"hi",
                        "lines":[{"kind":"error","text":"Detenido"}],"status":"done","local":true}
                ]})),
        ]);
    }

    #[test]
    fn remote_turn_cancelled_emits_exact_events() {
        let (state, host) = setup();
        let session = Session { state: &state, host: &host };
        let delta = serde_json::from_value(json!({"turn_id":9,"origin":"other",
            "kind":"delta","text":"hi"})).unwrap();
        let cancelled = serde_json::from_value(json!({"turn_id":9,"origin":"other",
            "kind":"cancelled"})).unwrap();
        turn_event(&session, delta);
        turn_event(&session, cancelled);
        assert_eq!(*host.events.lock().unwrap(), vec![
            ("chat-event".into(), json!({"kind":"delta","chat_id":"9","version":1,"text":"hi",
                "tool":null,"aborted":null,"code":null,"message":null,"position":null})),
            ("chat-event".into(), json!({"kind":"error","chat_id":"9","version":2,"text":null,
                "tool":null,"aborted":null,"code":"cancelled","message":"cancelled","position":null,
                "messages":[{"chat_id":"9","role":"assistant","origin":"reply","text":"hi",
                    "lines":[{"kind":"error","text":"Detenido"}],"status":"done"}]})),
        ]);
    }
}
