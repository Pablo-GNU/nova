use crate::{conversations::OwnedSession, host::Session, subscribe::{CountFuture, SubscriptionHandle}};
use nova_control_core::ConnState;
use serde_json::json;
use std::{future::Future, pin::Pin, sync::Arc};
use tokio::sync::watch;

pub type SyncFuture<'a> = Pin<Box<dyn Future<Output = ()> + Send + 'a>>;

pub trait ConnectionSync: Send + Sync + 'static {
    fn offline(&self) -> SyncFuture<'_>;
    fn voice(&self) -> SyncFuture<'_>;
    fn conversation(&self) -> SyncFuture<'_>;
    fn persona(&self) -> SyncFuture<'_>;
    fn location(&self) -> SyncFuture<'_> { Box::pin(async {}) }
    fn time_zone(&self) -> SyncFuture<'_> { Box::pin(async {}) }
    fn voice_devices(&self) -> SyncFuture<'_> { Box::pin(async {}) }
    fn style(&self) -> SyncFuture<'_>;
    fn quiet(&self) -> SyncFuture<'_>;
    fn brain(&self);
    fn attention(&self) -> CountFuture<'_>;
}

/// Runs the existing connection-state supervisor; dropping it aborts its subscribers.
pub async fn run_connected(
    session: Arc<OwnedSession>, mut connection: watch::Receiver<ConnState>,
    sync: Arc<dyn ConnectionSync>, _subscriptions: SubscriptionHandle,
) {
    let mut voice_subscription = None;
    if session.host.kind() == crate::host::HostKind::Browser {
        let client = session.state.client.lock().unwrap().clone();
        if let Some(client) = client {
            let mut events = client.subscribe_voice();
            let weak = Arc::downgrade(&session);
            let task = session.runtime.spawn(async move {
                loop {
                    match events.recv().await {
                        Ok(event) => {
                            let Some(session) = weak.upgrade() else { break };
                            session.state.browser_voice.voice_event(&session, &*client, event).await;
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                            if let Some(session) = weak.upgrade() {
                                session.state.browser_voice.desync(&*client).await;
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    }
                }
            });
            voice_subscription = Some(SubscriptionHandle::from_abort_handle(task.abort_handle()));
        }
        if let Err(error) = crate::browser_files::initialize(&session) {
            eprintln!("No se pudieron inicializar las cargas: {error}");
        }
    }
    let _voice_subscription = voice_subscription;
    loop {
        let current = connection.borrow().clone();
        let connected = matches!(current, ConnState::Connected);
        if matches!(current, ConnState::Offline { .. }) { sync.offline().await; }
        let payload = match current {
            ConnState::Connected => json!({"state":"Conectado"}),
            ConnState::Connecting => json!({"state":"Conectando"}),
            ConnState::Offline { reason } => json!({"state":"Sin conexión", "reason":reason}),
        };
        let publisher = Session { state: &session.state, host: &*session.host };
        publisher.publish("conn-state", payload);
        if connected {
            publisher.publish("attention-refresh", json!({}));
            sync.voice().await;
            sync.conversation().await;
            sync.persona().await;
            sync.location().await;
            sync.time_zone().await;
            sync.voice_devices().await;
            sync.style().await;
            sync.quiet().await;
            sync.brain();
            if let Ok(count) = sync.attention().await {
                session.host.set_attention_count(count);
                publisher.publish("attention-refresh", json!({}));
            }
        }
        if connection.changed().await.is_err() { break; }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{host::{Bridge, Host}, subscribe::start_all_subscribers};
    use serde_json::{json, Value};
    use std::sync::{Arc, Mutex, atomic::{AtomicBool, Ordering}};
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
        fn emit(&self, event: &str, value: Value) {
            self.0.lock().unwrap().push((event.into(), value));
        }
        fn emit_to(&self, _: &str, _: &str, _: Value) { panic!("unexpected targeted event") }
        fn set_attention_count(&self, count: u64) {
            self.0.lock().unwrap().push(("count".into(), json!(count)));
        }
    }
    struct FakeSync { host: Arc<FakeHost>, block: AtomicBool }
    impl FakeSync {
        fn mark(&self, label: &str) { self.host.0.lock().unwrap().push((label.into(), Value::Null)); }
    }
    impl ConnectionSync for FakeSync {
        fn offline(&self) -> SyncFuture<'_> { Box::pin(async move { self.mark("offline"); }) }
        fn voice(&self) -> SyncFuture<'_> { Box::pin(async move { self.mark("voice"); }) }
        fn conversation(&self) -> SyncFuture<'_> { Box::pin(async move { self.mark("conversation"); }) }
        fn persona(&self) -> SyncFuture<'_> { Box::pin(async move {
            self.mark("persona");
            if self.block.load(Ordering::SeqCst) { std::future::pending::<()>().await; }
        }) }
        fn location(&self) -> SyncFuture<'_> { Box::pin(async move { self.mark("location"); }) }
        fn style(&self) -> SyncFuture<'_> { Box::pin(async move { self.mark("style"); }) }
        fn quiet(&self) -> SyncFuture<'_> { Box::pin(async move { self.mark("quiet"); }) }
        fn brain(&self) { self.mark("brain"); }
        fn attention(&self) -> crate::subscribe::CountFuture<'_> {
            Box::pin(async move { self.mark("attention"); Ok(4) })
        }
    }
    async fn wait(host: &FakeHost, n: usize) {
        timeout(Duration::from_secs(2), async {
            while host.0.lock().unwrap().len() < n { tokio::task::yield_now().await; }
        }).await.unwrap();
    }
    fn setup() -> (Arc<OwnedSession>, Arc<FakeHost>, Arc<FakeSync>) {
        let host = Arc::new(FakeHost::default());
        let session = Arc::new(OwnedSession { state: Arc::new(Bridge::default()),
            host: host.clone(), runtime: tokio::runtime::Handle::current() });
        let sync = Arc::new(FakeSync { host: host.clone(), block: AtomicBool::new(false) });
        (session, host, sync)
    }
    #[tokio::test]
    async fn startup_cleans_stale_browser_uploads_before_connection_events() {
        struct Scratch(std::path::PathBuf);
        impl Drop for Scratch {
            fn drop(&mut self) { std::fs::remove_dir_all(&self.0).unwrap(); }
        }
        struct DirectoryHost(std::path::PathBuf);
        impl Host for DirectoryHost {
            fn files_dir(&self) -> Result<std::path::PathBuf, String> { Ok(self.0.clone()) }
            fn state_dir(&self) -> Result<std::path::PathBuf, String> { Ok(self.0.join("state")) }
            fn emit(&self, _: &str, _: Value) {}
            fn emit_to(&self, _: &str, _: &str, _: Value) {}
        }
        let path = std::env::temp_dir().join(format!("nova-startup-{}-{}", std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
                .unwrap().as_nanos()));
        std::fs::create_dir(&path).unwrap();
        let root = Scratch(path);
        let stale = root.0.join(format!(".nova-upload-{}", "a".repeat(32)));
        std::fs::create_dir(&stale).unwrap();
        let session = Arc::new(OwnedSession { state: Arc::new(Bridge::default()),
            host: Arc::new(DirectoryHost(root.0.clone())),
            runtime: tokio::runtime::Handle::current() });
        let fake = Arc::new(FakeSync { host: Arc::new(FakeHost::default()),
            block: AtomicBool::new(false) });
        let (tx, rx) = watch::channel(ConnState::Connecting);
        drop(tx);
        let subscriptions = start_all_subscribers(session.clone(), vec![]);
        run_connected(session, rx, fake, subscriptions).await;
        assert!(!stale.exists());
    }
    #[tokio::test]
    async fn state_and_resync_order_survive_disconnect_and_reconnect() {
        let (session, host, sync) = setup();
        let (tx, rx) = watch::channel(ConnState::Connecting);
        let subscriptions = start_all_subscribers(session.clone(), vec![]);
        let task = tokio::spawn(run_connected(session, rx, sync, subscriptions));
        wait(&host, 1).await;
        tx.send(ConnState::Connected).unwrap();
        wait(&host, 13).await;
        assert_eq!(*host.0.lock().unwrap(), vec![
            ("conn-state".into(), json!({"state":"Conectando"})),
            ("conn-state".into(), json!({"state":"Conectado"})),
            ("attention-refresh".into(), json!({})),
            ("voice".into(), Value::Null), ("conversation".into(), Value::Null),
            ("persona".into(), Value::Null), ("location".into(), Value::Null), ("style".into(), Value::Null),
            ("quiet".into(), Value::Null), ("brain".into(), Value::Null),
            ("attention".into(), Value::Null), ("count".into(), json!(4)),
            ("attention-refresh".into(), json!({})),
        ]);
        tx.send(ConnState::Offline { reason:"lost".into() }).unwrap();
        wait(&host, 15).await;
        assert_eq!(&host.0.lock().unwrap()[13..], &[
            ("offline".into(), Value::Null),
            ("conn-state".into(), json!({"state":"Sin conexión","reason":"lost"})),
        ]);
        tx.send(ConnState::Connected).unwrap();
        wait(&host, 27).await;
        assert_eq!(host.0.lock().unwrap()[15], ("conn-state".into(), json!({"state":"Conectado"})));
        assert_eq!(host.0.lock().unwrap().iter().filter(|(event, _)| event == "location").count(), 2);
        drop(tx); task.await.unwrap();
    }
    #[tokio::test]
    async fn dropping_while_sync_is_pending_cancels_subscribers_and_releases_session() {
        let (session, host, sync) = setup();
        sync.block.store(true, Ordering::SeqCst);
        let weak = Arc::downgrade(&session);
        let (_tx, rx) = watch::channel(ConnState::Connected);
        let starter: crate::subscribe::SubscriptionStarter = Box::new(|s| {
            let runtime = s.runtime.clone();
            let task = runtime.spawn(async move { let _session = s; std::future::pending::<()>().await; });
            crate::subscribe::SubscriptionHandle::from_abort_handle(task.abort_handle())
        });
        let subscriptions = start_all_subscribers(session.clone(), vec![starter]);
        let task = tokio::spawn(run_connected(session.clone(), rx, sync, subscriptions));
        wait(&host, 5).await;
        drop(session); task.abort(); assert!(task.await.unwrap_err().is_cancelled());
        timeout(Duration::from_secs(2), async {
            while weak.upgrade().is_some() { tokio::task::yield_now().await; }
        }).await.unwrap();
    }

    #[tokio::test]
    async fn cancellation_releases_session_in_each_connection_state() {
        for (state, expected) in [(ConnState::Connecting, 1),
            (ConnState::Offline { reason:"lost".into() }, 2), (ConnState::Connected, 12)] {
            let (session, host, sync) = setup();
            let weak = Arc::downgrade(&session);
            let (_tx, rx) = watch::channel(state);
            let subscriptions = start_all_subscribers(session.clone(), vec![]);
            let task = tokio::spawn(run_connected(session.clone(), rx, sync, subscriptions));
            wait(&host, expected).await;
            drop(session); task.abort(); let _ = task.await;
            timeout(Duration::from_secs(2), async {
                while weak.upgrade().is_some() { tokio::task::yield_now().await; }
            }).await.unwrap();
        }
    }

}
