use crate::events::{push_decision, PushDecision};
use crate::host::{Bridge, Host, HostKind, Session, WindowState};
use nova_control_core::ChatEvent;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex, Weak};

#[test]
fn delivery_table_matches_current_platforms() {
    // tray.rs:31-39: (visible, minimized, widget, avatar, notification-eligible).
    let rows = [
        (None, false, false, false, true), // tray.rs:33
        (None, false, true, true, true),   // tray.rs:33
        (None, true, false, false, true),  // tray.rs:33
        (None, true, true, true, true),    // tray.rs:33
        (Some(false), false, false, false, true), // tray.rs:35-36
        (Some(false), false, true, true, false),  // tray.rs:35-36
        (Some(false), true, false, false, true),  // tray.rs:35-36
        (Some(false), true, true, true, false),   // tray.rs:35-36
        (Some(true), false, false, false, false), // tray.rs:35-36
        (Some(true), false, true, false, false),  // tray.rs:35-36
        (Some(true), true, false, false, true),   // tray.rs:35-36
        (Some(true), true, true, true, false),    // tray.rs:35-36
    ];
    for (visible, minimized, widget, avatar, eligible) in rows {
        for final_event in [false, true] {
            for quiet in [false, true] {
                let window = WindowState { visible, minimized };
                // bridge.rs:1139-1158: quiet is not consulted by push delivery.
                let expected = PushDecision { main: true, avatar,
                    notify: (eligible && final_event).then_some(false),
                    unseen: eligible && final_event };
                assert_eq!(push_decision(HostKind::Desktop, window, widget, final_event, quiet),
                    expected, "desktop {visible:?} {minimized} {widget} {final_event} {quiet}");
                // bridge.rs:1146-1151: mobile emits main; only a final marks unseen.
                assert_eq!(push_decision(HostKind::Mobile, window, widget, final_event, quiet),
                    PushDecision { main: true, avatar: false, notify: None, unseen: final_event });
                // Browser is specified by this slice: main only, independent of all inputs.
                assert_eq!(push_decision(HostKind::Browser, window, widget, final_event, quiet),
                    PushDecision { main: true, avatar: false, notify: None, unseen: false });
            }
        }
    }
}

struct FakeHost {
    state: Weak<Bridge>,
    calls: Mutex<Vec<(String, Value)>>,
    kind: HostKind,
    widget: bool,
}
impl Host for FakeHost {
        fn files_dir(&self) -> Result<std::path::PathBuf, String> {
            Ok("/__nova_test_files__".into())
        }
        fn state_dir(&self) -> Result<std::path::PathBuf, String> {
            Ok("/__nova_test_state__".into())
        }
    fn emit(&self, _: &str, _: Value) { panic!("unexpected broadcast") }
    fn emit_to(&self, target: &str, event: &str, value: Value) {
        assert!(self.state.upgrade().unwrap().chats.try_lock().is_err());
        self.calls.lock().unwrap().push((format!("{target}/{event}"), value));
    }
    fn kind(&self) -> HostKind { self.kind }
    fn window_state(&self) -> WindowState { WindowState { visible: Some(false), minimized: false } }
    fn widget_enabled(&self) -> bool { self.widget }
    fn set_unseen(&self) {
        assert!(self.state.upgrade().unwrap().chats.try_lock().is_ok());
        self.calls.lock().unwrap().push(("unseen".into(), Value::Null));
    }
    fn notify(&self, body: &str, silent: bool) {
        assert!(self.state.upgrade().unwrap().chats.try_lock().is_ok());
        self.calls.lock().unwrap().push(("notify".into(), json!([body, silent])));
    }
}

#[test]
fn push_sequence_preserves_other_conversation_and_quiet_behavior() {
    let state = Arc::new(Bridge::default());
    state.chats.lock().unwrap().conversation_id = Some("other-conversation".into());
    state.quiet.lock().unwrap().update(true, None);
    let host = FakeHost {
        state: Arc::downgrade(&state), calls: Mutex::new(Vec::new()),
        kind: HostKind::Desktop, widget: false,
    };
    let session = Session { state: &state, host: &host };
    crate::events::push_event(&session, "p", ChatEvent::Delta { text: "hi".into() }, json!([]));
    crate::events::push_event(&session, "p", ChatEvent::Final {
        text: "hello".into(), aborted: false,
    }, json!([]));
    assert_eq!(*host.calls.lock().unwrap(), vec![
        ("main/nova-push".into(), json!({"kind":"delta","text":"hi","version":1,
            "chat_id":"p","asks":null,"messages":[{"chat_id":"p","role":"assistant",
                "origin":"push","text":"hi","lines":[]}]})),
        ("main/nova-push".into(), json!({"kind":"final","text":"hello","aborted":false,
            "version":2,"chat_id":"p","asks":null,"messages":[{"chat_id":"p",
                "role":"assistant","origin":"push","text":"hello","lines":[]}]})),
        ("unseen".into(), Value::Null),
        ("notify".into(), json!(["hello", false])),
    ]);
    assert_eq!(state.chats.lock().unwrap().conversation_id.as_deref(), Some("other-conversation"));
}

#[test]
fn avatar_push_emits_main_then_avatar_without_notification() {
    let state = Arc::new(Bridge::default());
    let host = FakeHost {
        state: Arc::downgrade(&state), calls: Mutex::new(Vec::new()),
        kind: HostKind::Desktop, widget: true,
    };
    let session = Session { state: &state, host: &host };
    crate::events::push_event(&session, "p", ChatEvent::Final {
        text: "hello".into(), aborted: false,
    }, json!([]));
    let payload = json!({"kind":"final","text":"hello","aborted":false,
        "version":1,"chat_id":"p","asks":null,"messages":[{"chat_id":"p",
            "role":"assistant","origin":"push","text":"hello","lines":[]}]});
    assert_eq!(*host.calls.lock().unwrap(), vec![
        ("main/nova-push".into(), payload.clone()),
        ("avatar/nova-push".into(), payload),
    ]);
}
