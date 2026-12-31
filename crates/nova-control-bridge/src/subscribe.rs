use crate::{conversations::OwnedSession, host::Session};
use nova_control_core::SecretSnapshot;
use serde::Serialize;
use serde_json::json;
use std::sync::Arc;
use tokio::{sync::watch, task::AbortHandle};

#[derive(Debug, PartialEq, Eq)]
pub struct NoticeDecision {
    pub notify: Option<(String, bool)>,
}

pub fn desktop_decision(
    kind: crate::host::HostKind, quiet: bool, controller: &str, node: &str,
) -> NoticeDecision {
    let desktop = kind == crate::host::HostKind::Desktop;
    NoticeDecision {
        notify: (desktop && !quiet).then(|| (format!("{controller} quiere controlar {node}"), false)),
    }
}

pub type CountFuture<'a> = std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<u64, String>> + Send + 'a>,
>;
pub trait NoticeSource: Send + Sync + 'static {
    fn attention_count(&self) -> CountFuture<'_>;
    fn quiet_snapshot(&self) -> crate::conversations::ConversationFuture<'_>;
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis().min(u64::MAX as u128) as u64)
        .unwrap_or_default()
}

pub fn publish_quiet(session: &OwnedSession, snapshot: serde_json::Value) {
    let mut quiet = session.state.quiet.lock().unwrap();
    quiet.update(snapshot["state"]["active"].as_bool().unwrap_or(false),
        snapshot["state"]["until_ms"].as_u64());
    drop(quiet);
    publish(session, "quiet-changed", json!({"snapshot":snapshot}));
}

pub async fn resync_quiet(session: &OwnedSession, source: &dyn NoticeSource) {
    if let Ok(snapshot) = source.quiet_snapshot().await { publish_quiet(session, snapshot); }
}

pub struct NoticeChannels<D, A: Clone, Q: Clone> {
    pub desktop: watch::Receiver<D>,
    pub attention: tokio::sync::broadcast::Receiver<A>,
    pub quiet: tokio::sync::broadcast::Receiver<Q>,
}

pub fn start_notice_subscribers<D, A, Q>(
    session: Arc<OwnedSession>, source: Arc<dyn NoticeSource>, channels: NoticeChannels<D, A, Q>,
) -> SubscriptionHandle
where
    D: Clone + Serialize + Send + Sync + 'static,
    A: Clone + Serialize + Send + 'static,
    Q: Clone + Serialize + Send + 'static,
{
    use crate::host::HostKind;
    use std::collections::HashSet;
    use tokio::sync::broadcast::error::RecvError;
    let NoticeChannels { mut desktop, mut attention, mut quiet } = channels;
    let runtime = session.runtime.clone();
    let desktop_session = session.clone();
    let mut tasks = vec![runtime.spawn(async move {
        let mut previous = HashSet::new();
        loop {
            let snapshot = json!(desktop.borrow_and_update().clone());
            if let Some(pending) = snapshot["pending"].as_array() {
                if desktop_session.host.kind() == HostKind::Desktop {
                    for request in pending.iter().filter(|request| {
                        request["request_id"].as_u64().is_some_and(|id| !previous.contains(&id))
                    }) {
                        desktop_session.host.show_main();
                        let active = desktop_session.state.quiet.lock().unwrap().is_active(now_ms());
                        let decision = desktop_decision(HostKind::Desktop, active,
                            request["controller"].as_str().unwrap_or_default(),
                            request["node"].as_str().unwrap_or_default());
                        if let Some((body, silent)) = decision.notify {
                            desktop_session.host.notify(&body, silent);
                        }
                    }
                }
                previous = pending.iter().filter_map(|r| r["request_id"].as_u64()).collect();
            }
            publish(&desktop_session, "desktop-changed", snapshot);
            if desktop.changed().await.is_err() { break; }
        }
    }).abort_handle()];
    let attention_session = session.clone();
    let attention_source = source.clone();
    tasks.push(runtime.spawn(async move {
        loop {
            match attention.recv().await {
                Ok(change) => {
                    let change = json!(change);
                    let kind = attention_session.host.kind();
                    let count = change["counts"]["attention"].as_u64().unwrap_or_default();
                    let item = change.get("item").filter(|item| !item.is_null());
                    if let Some(item) = item {
                        if !item["resolved_at"].is_null() {
                            if let Some(id) = item["id"].as_i64() {
                                attention_session.state.chats.lock().unwrap().resolve(id);
                            }
                        }
                    }
                    if kind != HostKind::Browser { attention_session.host.set_attention_count(count); }
                    publish(&attention_session, "attention-changed", change);
                }
                Err(RecvError::Lagged(_)) => {
                    if let Ok(count) = attention_source.attention_count().await {
                        if attention_session.host.kind() != HostKind::Browser {
                            attention_session.host.set_attention_count(count);
                        }
                        publish(&attention_session, "attention-refresh", json!({}));
                    }
                }
                Err(RecvError::Closed) => break,
            }
        }
    }).abort_handle());
    tasks.push(runtime.spawn(async move {
        loop {
            match quiet.recv().await {
                Ok(change) => publish_quiet(&session, json!(change)["snapshot"].clone()),
                Err(RecvError::Lagged(_)) => resync_quiet(&session, &*source).await,
                Err(RecvError::Closed) => break,
            }
        }
    }).abort_handle());
    SubscriptionHandle(tasks)
}

pub struct SnapshotChannels<E, M, S> {
    pub email: watch::Receiver<E>,
    pub mcp: watch::Receiver<M>,
    pub schedule: watch::Receiver<S>,
    pub secrets: watch::Receiver<SecretSnapshot>,
}

pub struct SubscriptionHandle(Vec<AbortHandle>);
impl SubscriptionHandle {
    pub fn from_abort_handle(handle: AbortHandle) -> Self { Self(vec![handle]) }
    pub fn add(&mut self, handle: AbortHandle) { self.0.push(handle); }
}
pub type SubscriptionStarter = Box<dyn FnOnce(Arc<OwnedSession>) -> SubscriptionHandle + Send>;

pub fn start_all_subscribers(
    session: Arc<OwnedSession>, starters: Vec<SubscriptionStarter>,
) -> SubscriptionHandle {
    let mut tasks = Vec::new();
    for start in starters {
        let mut group = start(session.clone());
        tasks.append(&mut group.0);
    }
    SubscriptionHandle(tasks)
}

impl Drop for SubscriptionHandle {
    fn drop(&mut self) {
        for task in &self.0 { task.abort(); }
    }
}

fn publish(session: &OwnedSession, event: &str, value: serde_json::Value) {
    Session { state: &session.state, host: &*session.host }.publish(event, value);
}

fn start_watch<T>(
    session: Arc<OwnedSession>, mut receiver: watch::Receiver<T>, event: &'static str,
) -> AbortHandle
where T: Clone + Serialize + Send + Sync + 'static {
    let runtime = session.runtime.clone();
    runtime.spawn(async move {
        loop {
            let snapshot = receiver.borrow_and_update().clone();
            publish(&session, event, json!(snapshot));
            if receiver.changed().await.is_err() { break; }
        }
    }).abort_handle()
}

pub fn start_snapshot_subscribers<E, M, S>(
    session: Arc<OwnedSession>, channels: SnapshotChannels<E, M, S>,
) -> SubscriptionHandle
where
    E: Clone + Serialize + Send + Sync + 'static,
    M: Clone + Serialize + Send + Sync + 'static,
    S: Clone + Serialize + Send + Sync + 'static,
{
    let SnapshotChannels { email, mcp, schedule, mut secrets } = channels;
    let mut tasks = vec![
        start_watch(session.clone(), email, "email-changed"),
        start_watch(session.clone(), mcp, "mcp-changed"),
    ];
    let runtime = session.runtime.clone();
    let secret_session = session.clone();
    tasks.push(runtime.spawn(async move {
        // The default snapshot only means "not negotiated yet"; wait for a handshake.
        while secrets.changed().await.is_ok() {
            let snapshot = secrets.borrow_and_update().clone();
            publish(&secret_session, "secrets-changed",
                json!({ "supported": snapshot.supported, "secrets": snapshot.secrets }));
        }
    }).abort_handle());
    tasks.push(start_watch(session, schedule, "schedule-changed"));
    SubscriptionHandle(tasks)
}

pub struct ConversationChannels<C: Clone> {
    pub push: tokio::sync::broadcast::Receiver<nova_control_core::ChatPush>,
    pub turns: tokio::sync::broadcast::Receiver<nova_control_app::ControlTurnEvent>,
    pub conversations: tokio::sync::broadcast::Receiver<C>,
}

pub fn start_conversation_subscribers<C>(
    session: Arc<OwnedSession>,
    client: Arc<dyn crate::conversations::ConversationClient>,
    channels: ConversationChannels<C>,
) -> SubscriptionHandle
where C: Clone + Serialize + Send + 'static {
    use tokio::sync::broadcast::error::RecvError;
    let ConversationChannels { mut push, mut turns, mut conversations } = channels;
    let runtime = session.runtime.clone();
    let push_session = session.clone();
    let push_client = client.clone();
    let mut tasks = vec![runtime.spawn(async move {
        loop {
            match push.recv().await {
                Ok(push) => crate::events::push_event(
                    &Session { state: &push_session.state, host: &*push_session.host },
                    &push.chat_id, push.event, json!(push.asks),
                ),
                Err(RecvError::Lagged(_)) =>
                    crate::conversations::resync_conversation(&push_session, &*push_client).await,
                Err(RecvError::Closed) => break,
            }
        }
    }).abort_handle()];
    let turn_session = session.clone();
    let turn_client = client.clone();
    tasks.push(runtime.spawn(async move {
        loop {
            match turns.recv().await {
                Ok(event) => crate::events::turn_event(
                    &Session { state: &turn_session.state, host: &*turn_session.host }, event,
                ),
                Err(RecvError::Lagged(_)) =>
                    crate::conversations::resync_conversation(&turn_session, &*turn_client).await,
                Err(RecvError::Closed) => break,
            }
        }
    }).abort_handle());
    tasks.push(runtime.spawn(async move {
        loop {
            match conversations.recv().await {
                Ok(change) => {
                    let mut chats = session.state.chats.lock().unwrap();
                    if chats.apply_changed(&json!(change)).is_ok() {
                        session.view().emit("conversation-sync", json!({"version":chats.version}));
                    }
                }
                Err(RecvError::Lagged(_)) =>
                    crate::conversations::resync_conversation(&session, &*client).await,
                Err(RecvError::Closed) => break,
            }
        }
    }).abort_handle());
    SubscriptionHandle(tasks)
}

pub trait AuxiliarySource: Send + Sync + 'static {
    fn received_snapshot(&self) -> Result<serde_json::Value, String>;
    fn persona(&self) -> crate::conversations::ConversationFuture<'_>;
    fn time_zone(&self) -> crate::conversations::ConversationFuture<'_> {
        Box::pin(async { Err("time zone unavailable".into()) })
    }
    fn location(&self) -> crate::conversations::ConversationFuture<'_> {
        Box::pin(async { Err("location unavailable".into()) })
    }
    fn voice_devices(&self) -> crate::conversations::ConversationFuture<'_> {
        Box::pin(async { Err("voice devices unavailable".into()) })
    }
    fn style(&self) -> crate::conversations::ConversationFuture<'_>;
}

pub async fn resync_voice_devices(session: &OwnedSession, source: &dyn AuxiliarySource) {
    if let Ok(result) = source.voice_devices().await { session.view().emit("voice-targets-changed", result); }
}

pub fn start_voice_devices_subscriber<L: Clone + Serialize + Send + 'static>(
    session: Arc<OwnedSession>, source: Arc<dyn AuxiliarySource>, mut changes: tokio::sync::broadcast::Receiver<L>,
) -> SubscriptionHandle {
    use tokio::sync::broadcast::error::RecvError;
    let runtime = session.runtime.clone();
    SubscriptionHandle(vec![runtime.spawn(async move {
        loop {
            match changes.recv().await {
                Ok(change) => session.view().emit("voice-targets-changed", json!(change)),
                Err(RecvError::Lagged(_)) => resync_voice_devices(&session, &*source).await,
                Err(RecvError::Closed) => break,
            }
        }
    }).abort_handle()])
}

pub async fn resync_time_zone(session: &OwnedSession, source: &dyn AuxiliarySource) {
    if let Ok(value) = source.time_zone().await {
        session.view().emit("time-zone-changed", value);
    }
}

pub fn start_time_zone_subscriber<L: Clone + Serialize + Send + 'static>(
    session: Arc<OwnedSession>, source: Arc<dyn AuxiliarySource>, mut changes: tokio::sync::broadcast::Receiver<L>,
) -> SubscriptionHandle {
    use tokio::sync::broadcast::error::RecvError;
    let runtime = session.runtime.clone();
    SubscriptionHandle(vec![runtime.spawn(async move {
        loop {
            match changes.recv().await {
                Ok(change) => session.view().emit("time-zone-changed", json!(change)),
                Err(RecvError::Lagged(_)) => resync_time_zone(&session, &*source).await,
                Err(RecvError::Closed) => break,
            }
        }
    }).abort_handle()])
}

pub async fn resync_location(session: &OwnedSession, source: &dyn AuxiliarySource) {
    if let Ok(location) = source.location().await {
        session.view().emit("location-changed", json!({"location":location}));
    }
}

pub fn start_location_subscriber<L: Clone + Serialize + Send + 'static>(
    session: Arc<OwnedSession>, source: Arc<dyn AuxiliarySource>, mut changes: tokio::sync::broadcast::Receiver<L>,
) -> SubscriptionHandle {
    use tokio::sync::broadcast::error::RecvError;
    let runtime = session.runtime.clone();
    SubscriptionHandle(vec![runtime.spawn(async move {
        loop {
            match changes.recv().await {
                Ok(change) => session.view().emit("location-changed", json!({"location":json!(change)["location"]})),
                Err(RecvError::Lagged(_)) => resync_location(&session, &*source).await,
                Err(RecvError::Closed) => break,
            }
        }
    }).abort_handle()])
}

pub async fn resync_persona(session: &OwnedSession, source: &dyn AuxiliarySource) {
    if let Ok(persona) = source.persona().await {
        session.view().emit("persona-changed", json!({"persona":persona}));
    }
}

pub async fn resync_style(session: &OwnedSession, source: &dyn AuxiliarySource) {
    if let Ok(avatar) = source.style().await {
        publish(session, "style-changed", json!({"avatar":avatar}));
    }
}

pub fn notify_brain_refetch(session: &OwnedSession) {
    session.view().emit("brain-model-changed", json!({}));
}

pub struct AuxiliaryChannels<R, O, P: Clone, T: Clone, B: Clone> {
    pub received: watch::Receiver<R>,
    pub outgoing: watch::Receiver<O>,
    pub settings: tokio::sync::broadcast::Receiver<P>,
    pub styles: tokio::sync::broadcast::Receiver<T>,
    pub brain_models: tokio::sync::broadcast::Receiver<B>,
}

pub fn start_auxiliary_subscribers<R, O, P, T, B>(
    session: Arc<OwnedSession>, source: Arc<dyn AuxiliarySource>,
    channels: AuxiliaryChannels<R, O, P, T, B>, outgoing_value: fn(&O) -> serde_json::Value,
) -> SubscriptionHandle
where
    R: Send + Sync + 'static,
    O: Send + Sync + 'static,
    P: Clone + Serialize + Send + 'static,
    T: Clone + Serialize + Send + 'static,
    B: Clone + Send + 'static,
{
    use tokio::sync::broadcast::error::RecvError;
    let AuxiliaryChannels { mut received, mut outgoing, mut settings, mut styles, mut brain_models } =
        channels;
    let runtime = session.runtime.clone();
    let received_session = session.clone();
    let received_source = source.clone();
    let mut tasks = vec![runtime.spawn(async move {
        loop {
            received.borrow_and_update();
            match received_source.received_snapshot() {
                Ok(snapshot) => publish(&received_session, "files-received-changed", snapshot),
                Err(error) => eprintln!("No se pudieron leer los archivos recibidos: {error}"),
            }
            if received.changed().await.is_err() { break; }
        }
    }).abort_handle()];
    let outgoing_session = session.clone();
    tasks.push(runtime.spawn(async move {
        loop {
            let value = outgoing_value(&outgoing.borrow_and_update());
            publish(&outgoing_session, "files-outgoing-changed", value);
            if outgoing.changed().await.is_err() { break; }
        }
    }).abort_handle());
    let settings_session = session.clone();
    let settings_source = source.clone();
    tasks.push(runtime.spawn(async move {
        loop {
            match settings.recv().await {
                Ok(change) => {
                    let change = json!(change);
                    settings_session.view().emit("persona-changed",
                        json!({"persona":change["persona"]}));
                }
                Err(RecvError::Lagged(_)) => {
                    resync_persona(&settings_session, &*settings_source).await;
                }
                Err(RecvError::Closed) => break,
            }
        }
    }).abort_handle());
    let style_session = session.clone();
    tasks.push(runtime.spawn(async move {
        loop {
            match styles.recv().await {
                Ok(change) => publish(&style_session, "style-changed", json!(change)),
                Err(RecvError::Lagged(_)) => {
                    resync_style(&style_session, &*source).await;
                }
                Err(RecvError::Closed) => break,
            }
        }
    }).abort_handle());
    tasks.push(runtime.spawn(async move {
        loop {
            match brain_models.recv().await {
                Ok(_) | Err(RecvError::Lagged(_)) => notify_brain_refetch(&session),
                Err(RecvError::Closed) => break,
            }
        }
    }).abort_handle());
    SubscriptionHandle(tasks)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{conversations::OwnedSession, host::{Bridge, Host}};
    use nova_control_core::SecretSnapshot;
    use serde_json::{json, Value};
    use std::sync::{Arc, Mutex};
    use tokio::{sync::watch, time::{timeout, Duration}};

    #[derive(Default)]
    struct FakeHost(Mutex<Vec<(String, Value)>>);
    impl Host for FakeHost {
        fn files_dir(&self) -> Result<std::path::PathBuf, String> {
            Ok("/__nova_test_files__".into())
        }
        fn state_dir(&self) -> Result<std::path::PathBuf, String> {
            Ok("/__nova_test_state__".into())
        }
        fn emit(&self, event: &str, payload: Value) {
            self.0.lock().unwrap().push((event.into(), payload));
        }
        fn emit_to(&self, target: &str, event: &str, payload: Value) {
            self.0.lock().unwrap().push((format!("{target}/{event}"), payload));
        }
    }
    async fn wait_for(host: &FakeHost, event: &str, value: &Value) {
        timeout(Duration::from_secs(2), async {
            while !host.0.lock().unwrap().iter().any(|(e, v)| e == event && v == value) {
                tokio::task::yield_now().await;
            }
        }).await.unwrap();
    }

    #[tokio::test]
    async fn snapshots_publish_and_handle_cancels_tasks() {
        let host = Arc::new(FakeHost::default());
        let session = Arc::new(OwnedSession { state: Arc::new(Bridge::default()),
            host: host.clone(), runtime: tokio::runtime::Handle::current() });
        let weak = Arc::downgrade(&session);
        let (email_tx, email) = watch::channel(vec![json!({"id":"initial-email"})]);
        let (mcp_tx, mcp) = watch::channel(vec![json!({"id":"initial-mcp"})]);
        let (schedule_tx, schedule) = watch::channel(vec![json!({"id":"initial-schedule"})]);
        let (secret_tx, secrets) = watch::channel(SecretSnapshot::default());
        let handle = start_snapshot_subscribers(session.clone(), SnapshotChannels {
            email, mcp, schedule, secrets,
        });
        for (event, id) in [("email-changed", "initial-email"), ("mcp-changed", "initial-mcp"),
            ("schedule-changed", "initial-schedule")] {
            wait_for(&host, event, &json!([{"id":id}])).await;
        }
        assert!(!host.0.lock().unwrap().iter().any(|(event, _)| event == "secrets-changed"));
        email_tx.send(vec![json!({"id":"new-email"})]).unwrap();
        mcp_tx.send(vec![json!({"id":"new-mcp"})]).unwrap();
        schedule_tx.send(vec![json!({"id":"new-schedule"})]).unwrap();
        secret_tx.send(SecretSnapshot { supported: true, secrets: vec![] }).unwrap();
        for (event, value) in [("email-changed", json!([{"id":"new-email"}])),
            ("mcp-changed", json!([{"id":"new-mcp"}])),
            ("schedule-changed", json!([{"id":"new-schedule"}])),
            ("secrets-changed", json!({"supported":true,"secrets":[]}))] {
            wait_for(&host, event, &value).await;
            assert_eq!(session.state.snapshot.lock().unwrap()[event], value);
        }
        drop(session);
        assert!(weak.upgrade().is_some());
        drop(handle);
        timeout(Duration::from_secs(2), async {
            while weak.upgrade().is_some() { tokio::task::yield_now().await; }
        }).await.unwrap();
        assert!(email_tx.send(vec![]).is_err());
        assert!(mcp_tx.send(vec![]).is_err());
        assert!(schedule_tx.send(vec![]).is_err());
        assert!(secret_tx.send(SecretSnapshot::default()).is_err());
    }

    struct FakeConversationClient;
    impl crate::conversations::ConversationClient for FakeConversationClient {
        fn change(&self, _: Option<String>) -> crate::conversations::ConversationFuture<'_> {
            Box::pin(async { panic!("unexpected mutation") })
        }
        fn history(&self) -> crate::conversations::ConversationFuture<'_> {
            Box::pin(async { Ok(json!({"id":"a","messages":[],"last_turn_id":0})) })
        }
    }

    #[tokio::test]
    async fn conversation_streams_emit_and_closed_channels_release_session() {
        let host = Arc::new(FakeHost::default());
        let session = Arc::new(OwnedSession { state: Arc::new(Bridge::default()),
            host: host.clone(), runtime: tokio::runtime::Handle::current() });
        let weak = Arc::downgrade(&session);
        let (push_tx, push) = tokio::sync::broadcast::channel(4);
        let (turn_tx, turns) = tokio::sync::broadcast::channel(4);
        let (change_tx, conversations) = tokio::sync::broadcast::channel::<Value>(4);
        let handle = start_conversation_subscribers(session.clone(), Arc::new(FakeConversationClient),
            ConversationChannels { push, turns, conversations });
        push_tx.send(nova_control_core::ChatPush { chat_id: "p".into(),
            event: nova_control_core::ChatEvent::Delta { text:"hello".into() },
            origin: "other".into(), asks: None }).unwrap();
        wait_for(&host, "main/nova-push", &json!({"kind":"delta","text":"hello","version":1,
            "chat_id":"p","asks":null,"messages":[{"chat_id":"p","role":"assistant",
                "origin":"push","text":"hello","lines":[]}]})).await;
        let turn = serde_json::from_value(json!({"turn_id":9,"origin":"other",
            "kind":"delta","text":"hi"})).unwrap();
        turn_tx.send(turn).unwrap();
        wait_for(&host, "chat-event", &json!({"kind":"delta","chat_id":"9","version":2,
            "text":"hi","tool":null,"aborted":null,"code":null,"message":null,
            "position":null})).await;
        change_tx.send(json!({"id":"b","messages":[]})).unwrap();
        wait_for(&host, "conversation-sync", &json!({"version":3})).await;
        drop(session); drop(push_tx); drop(turn_tx); drop(change_tx);
        timeout(Duration::from_secs(2), async {
            while weak.upgrade().is_some() { tokio::task::yield_now().await; }
        }).await.unwrap();
        drop(handle);
    }

    #[tokio::test]
    async fn lagged_push_stream_refreshes_and_handle_cancels() {
        let host = Arc::new(FakeHost::default());
        let session = Arc::new(OwnedSession { state: Arc::new(Bridge::default()),
            host: host.clone(), runtime: tokio::runtime::Handle::current() });
        let weak = Arc::downgrade(&session);
        let (push_tx, push) = tokio::sync::broadcast::channel(1);
        let (_turn_tx, turns) = tokio::sync::broadcast::channel(4);
        let (_change_tx, conversations) = tokio::sync::broadcast::channel::<Value>(4);
        for id in ["first", "second"] {
            push_tx.send(nova_control_core::ChatPush { chat_id: id.into(),
                event: nova_control_core::ChatEvent::Delta { text:"x".into() },
                origin:"other".into(), asks:None }).unwrap();
        }
        let handle = start_conversation_subscribers(session.clone(), Arc::new(FakeConversationClient),
            ConversationChannels { push, turns, conversations });
        wait_for(&host, "conversation-sync", &json!({"version":1})).await;
        wait_for(&host, "conversation-uncertain", &json!({"uncertain":false})).await;
        drop(session); drop(handle);
        timeout(Duration::from_secs(2), async {
            while weak.upgrade().is_some() { tokio::task::yield_now().await; }
        }).await.unwrap();
    }


    #[tokio::test]
    async fn lagged_turn_and_conversation_streams_refresh() {
        for stream in ["turn", "conversation"] {
            let host = Arc::new(FakeHost::default());
            let session = Arc::new(OwnedSession { state: Arc::new(Bridge::default()),
                host: host.clone(), runtime: tokio::runtime::Handle::current() });
            let (push_tx, push) = tokio::sync::broadcast::channel(4);
            let (turn_tx, turns) = tokio::sync::broadcast::channel(1);
            let (change_tx, conversations) = tokio::sync::broadcast::channel::<Value>(1);
            for id in [1, 2] {
                if stream == "turn" {
                    let event = serde_json::from_value(json!({"turn_id":id,"origin":"other",
                        "kind":"delta","text":"x"})).unwrap();
                    turn_tx.send(event).unwrap();
                } else {
                    change_tx.send(json!({"id":"b","messages":[]})).unwrap();
                }
            }
            let handle = start_conversation_subscribers(
                session, Arc::new(FakeConversationClient),
                ConversationChannels { push, turns, conversations },
            );
            wait_for(&host, "conversation-uncertain", &json!({"uncertain":false})).await;
            drop(handle);
            drop(push_tx); drop(turn_tx); drop(change_tx);
        }
    }

}
