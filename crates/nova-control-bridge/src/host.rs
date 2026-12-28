use crate::{chats::Chats, picked::PickedFiles, quiet};
use nova_control_core::ControlClient;
use serde_json::{json, Value};
use std::{
    sync::{atomic::AtomicU64, Arc, Mutex},
    time::Instant,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostKind { Desktop, Mobile, Browser }

#[derive(Debug, Clone, PartialEq)]
pub enum PushRequest { Key, Subscribe(Value), Unsubscribe }

pub type BoxFuture<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;

#[derive(Clone, Copy, Debug, Default)]
pub struct WindowState {
    pub visible: Option<bool>,
    pub minimized: bool,
}

/// Device event delivery. Implementations must not block or call back into the bridge.
/// Events can be emitted while a bridge mutex is held.
pub trait Host: Send + Sync + 'static {
    fn emit(&self, event: &str, payload: Value);
    fn emit_to(&self, target: &str, event: &str, payload: Value);
    fn kind(&self) -> HostKind { HostKind::Browser }
    fn audio(&self, _frame: crate::browser_voice::BrowserAudio) {}
    fn push(&self, _request: PushRequest) -> BoxFuture<'static, Result<Value, String>> {
        Box::pin(async { Err("orden desconocida".into()) })
    }
    fn state_dir(&self) -> Result<std::path::PathBuf, String> {
        Err("Directorio de sesión no disponible".into())
    }
    fn files_dir(&self) -> Result<std::path::PathBuf, String> {
        Err("Directorio de archivos no disponible".into())
    }
    fn random(&self) -> Result<[u8; 16], String> {
        Err("Aleatoriedad no disponible".into())
    }
    fn window_state(&self) -> WindowState { WindowState::default() }
    fn widget_enabled(&self) -> bool { false }
    fn notify(&self, _body: &str, _silent: bool) {}
    fn set_unseen(&self) {}
    fn attention_count(&self) -> u64 { 0 }
    fn set_attention_count(&self, _count: u64) {}
    fn focused(&self) -> bool { true }
    fn show_main(&self) {}
}

#[derive(Default)]
pub(crate) struct Background {
    pub(crate) closed: bool,
    pub(crate) tasks: Vec<tokio::task::AbortHandle>,
}

pub struct Bridge {
    pub(crate) background: Mutex<Background>,
    pub snapshot: Mutex<Value>,
    pub client: Mutex<Option<Arc<ControlClient>>>,
    pub chats: Mutex<Chats>,
    pub next_chat: AtomicU64,
    pub next_file: AtomicU64,
    pub picked_files: Mutex<PickedFiles>,
    pub browser_files: Mutex<crate::browser_files::BrowserFiles>,
    pub browser_voice: crate::browser_voice::BrowserVoice,
    pub quiet: Mutex<quiet::QuietNow>,
    pub presence: Mutex<(Instant, Option<u64>)>,
    pub pairing_foreground: tokio::sync::Notify,
}
impl Default for Bridge {
    fn default() -> Self {
        Self {
            background: Mutex::new(Background::default()),
            snapshot: Mutex::new(json!({"screen":"loading", "connection":"Conectando"})),
            client: Mutex::new(None),
            chats: Mutex::new(Chats::default()),
            next_chat: AtomicU64::new(1),
            next_file: AtomicU64::new(1),
            picked_files: Mutex::new(PickedFiles::default()),
            browser_files: Mutex::new(crate::browser_files::BrowserFiles::default()),
            browser_voice: crate::browser_voice::BrowserVoice::default(),
            quiet: Mutex::new(quiet::QuietNow::default()),
            presence: Mutex::new((Instant::now(), None)),
            pairing_foreground: tokio::sync::Notify::new(),
        }
    }
}
/// A borrowed session keeps the existing managed Bridge as the single state owner.
pub struct Session<'a> {
    pub state: &'a Bridge,
    pub host: &'a dyn Host,
}
impl Session<'_> {
    fn seal(&self, value: Value) -> Value {
        if self.host.kind() == HostKind::Browser { crate::browser_files::seal(self, value) }
        else { value }
    }
    pub fn emit(&self, event: &str, value: Value) {
        self.host.emit(event, self.seal(value));
    }
    pub fn emit_to(&self, target: &str, event: &str, value: Value) {
        self.host.emit_to(target, event, self.seal(value));
    }
    pub fn publish(&self, event: &str, value: Value) {
        let value = self.seal(value);
        self.state.snapshot.lock().unwrap()[event] = value.clone();
        self.host.emit(event, value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::{Arc, Mutex, Weak};

    struct FakeHost {
        state: Weak<Bridge>,
        events: Mutex<Vec<(String, Value, Value)>>,
    }
    impl Host for FakeHost {
        fn files_dir(&self) -> Result<std::path::PathBuf, String> {
            Ok("/__nova_test_files__".into())
        }
        fn state_dir(&self) -> Result<std::path::PathBuf, String> {
            Ok("/__nova_test_state__".into())
        }
        fn emit(&self, event: &str, payload: Value) {
            let state = self.state.upgrade().unwrap();
            let snapshot = state.snapshot.lock().unwrap().clone();
            self.events.lock().unwrap().push((event.into(), payload, snapshot));
        }
        fn emit_to(&self, _: &str, _: &str, _: Value) {}
    }

    #[test]
    fn publish_stores_before_emit_replaces_and_preserves_order() {
        let state = Arc::new(Bridge::default());
        let host = FakeHost { state: Arc::downgrade(&state), events: Mutex::new(Vec::new()) };
        let session = Session { state: &state, host: &host };
        assert_eq!(*state.snapshot.lock().unwrap(),
            json!({"screen":"loading", "connection":"Conectando"}));
        session.publish("first", json!({"value": 1}));
        session.publish("second", json!(2));
        session.publish("first", json!({"value": 3}));
        let events = host.events.lock().unwrap();
        assert_eq!(events.iter().map(|event| event.0.as_str()).collect::<Vec<_>>(),
            ["first", "second", "first"]);
        assert_eq!(events[0].1, json!({"value":1}));
        assert_eq!(events[0].2, json!({"screen":"loading", "connection":"Conectando",
            "first":{"value":1}}));
        assert_eq!(events[1].2, json!({"screen":"loading", "connection":"Conectando",
            "first":{"value":1}, "second":2}));
        assert_eq!(events[2].2, json!({"screen":"loading", "connection":"Conectando",
            "first":{"value":3}, "second":2}));
        assert_eq!(*state.snapshot.lock().unwrap(), events[2].2);
    }
}
