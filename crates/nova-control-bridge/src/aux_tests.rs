use crate::{conversations::{ConversationFuture, OwnedSession}, host::{Bridge, Host},
    subscribe::{start_auxiliary_subscribers, AuxiliaryChannels, AuxiliarySource}};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tokio::{sync::{broadcast, watch}, time::{timeout, Duration}};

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
    fn emit_to(&self, _: &str, _: &str, _: Value) { panic!("unexpected targeted event") }
}
struct FakeSource(Mutex<Value>);
impl AuxiliarySource for FakeSource {
    fn received_snapshot(&self) -> Result<Value, String> { Ok(self.0.lock().unwrap().clone()) }
    fn persona(&self) -> ConversationFuture<'_> { Box::pin(async { Ok(json!("gentleman")) }) }
    fn location(&self) -> ConversationFuture<'_> { Box::pin(async { Ok(json!("Villa Ejemplo")) }) }
    fn time_zone(&self) -> ConversationFuture<'_> { Box::pin(async { Ok(json!({"setting":"auto","effective":"UTC","source":"server"})) }) }
    fn voice_devices(&self) -> ConversationFuture<'_> { Box::pin(async { Ok(json!({"devices":[], "groups":[]})) }) }
    fn style(&self) -> ConversationFuture<'_> { Box::pin(async { Ok(json!("pablo")) }) }
}
async fn wait_for(host: &FakeHost, event: &str, payload: &Value) {
    timeout(Duration::from_secs(2), async {
        while !host.0.lock().unwrap().iter().any(|(e, p)| e == event && p == payload) {
            tokio::task::yield_now().await;
        }
    }).await.unwrap();
}
fn outgoing(value: &Vec<Value>) -> Value { json!(value) }

#[tokio::test]
async fn voice_devices_events_and_resync() {
    let host = Arc::new(FakeHost::default());
    let session = Arc::new(OwnedSession { state: Arc::new(Bridge::default()), host: host.clone(), runtime: tokio::runtime::Handle::current() });
    let source = Arc::new(FakeSource(Mutex::new(json!([]))));
    let (tx, rx) = broadcast::channel::<Value>(4);
    let _handle = crate::subscribe::start_voice_devices_subscriber(session.clone(), source.clone(), rx);
    let push = json!({"devices":[{"id":"one"}],"groups":[]});
    tx.send(push.clone()).unwrap();
    wait_for(&host, "voice-targets-changed", &push).await;
    crate::subscribe::resync_voice_devices(&session, &*source).await;
    wait_for(&host, "voice-targets-changed", &json!({"devices":[], "groups":[]})).await;
}

#[tokio::test]
async fn time_zone_events_and_resync() {
    let host = Arc::new(FakeHost::default());
    let session = Arc::new(OwnedSession { state: Arc::new(Bridge::default()), host: host.clone(), runtime: tokio::runtime::Handle::current() });
    let source = Arc::new(FakeSource(Mutex::new(json!([]))));
    let (tx, rx) = broadcast::channel::<Value>(4);
    let _handle = crate::subscribe::start_time_zone_subscriber(session.clone(), source.clone(), rx);
    let push = json!({"setting":"UTC","effective":"UTC","source":"manual","server":"UTC"});
    tx.send(push.clone()).unwrap();
    wait_for(&host, "time-zone-changed", &push).await;
    crate::subscribe::resync_time_zone(&session, &*source).await;
    wait_for(&host, "time-zone-changed", &json!({"setting":"auto","effective":"UTC","source":"server"})).await;
}

#[tokio::test]
async fn location_events_and_resync() {
    let host = Arc::new(FakeHost::default());
    let session = Arc::new(OwnedSession { state: Arc::new(Bridge::default()), host: host.clone(), runtime: tokio::runtime::Handle::current() });
    let source = Arc::new(FakeSource(Mutex::new(json!([]))));
    let (tx, rx) = broadcast::channel::<Value>(4);
    let _handle = crate::subscribe::start_location_subscriber(session.clone(), source.clone(), rx);
    tx.send(json!({"location":""})).unwrap();
    wait_for(&host, "location-changed", &json!({"location":""})).await;
    crate::subscribe::resync_location(&session, &*source).await;
    wait_for(&host, "location-changed", &json!({"location":"Villa Ejemplo"})).await;
}

#[tokio::test]
async fn auxiliary_subscribers_publish_payloads_and_drop() {
    let host = Arc::new(FakeHost::default());
    let session = Arc::new(OwnedSession { state: Arc::new(Bridge::default()),
        host: host.clone(), runtime: tokio::runtime::Handle::current() });
    let weak = Arc::downgrade(&session);
    let source = Arc::new(FakeSource(Mutex::new(json!([{"name":"received"}]))));
    let (received_tx, received) = watch::channel(0u32);
    let (outgoing_tx, outgoing_rx) = watch::channel(vec![json!({"id":"initial"})]);
    let (settings_tx, settings) = broadcast::channel::<Value>(4);
    let (styles_tx, styles) = broadcast::channel::<Value>(4);
    let (brain_tx, brain_models) = broadcast::channel::<Value>(4);
    let handle = start_auxiliary_subscribers(session.clone(), source.clone(), AuxiliaryChannels {
        received, outgoing: outgoing_rx, settings, styles, brain_models,
    }, outgoing);
    wait_for(&host, "files-received-changed", &json!([{"name":"received"}])).await;
    wait_for(&host, "files-outgoing-changed", &json!([{"id":"initial"}])).await;
    *source.0.lock().unwrap() = json!([{"name":"new"}]);
    received_tx.send(1).unwrap();
    outgoing_tx.send(vec![json!({"id":"new"})]).unwrap();
    settings_tx.send(json!({"persona":"neutral"})).unwrap();
    styles_tx.send(json!({"avatar":"pablo"})).unwrap();
    brain_tx.send(json!({})).unwrap();
    for (event, payload) in [
        ("files-received-changed", json!([{"name":"new"}])),
        ("files-outgoing-changed", json!([{"id":"new"}])),
        ("persona-changed", json!({"persona":"neutral"})),
        ("style-changed", json!({"avatar":"pablo"})),
        ("brain-model-changed", json!({})),
    ] { wait_for(&host, event, &payload).await; }
    assert_eq!(session.state.snapshot.lock().unwrap()["style-changed"], json!({"avatar":"pablo"}));
    drop(session); drop(handle);
    timeout(Duration::from_secs(2), async {
        while weak.upgrade().is_some() { tokio::task::yield_now().await; }
    }).await.unwrap();
}

#[tokio::test]
async fn lagged_streams_refresh_and_closed_streams_end() {
    let host = Arc::new(FakeHost::default());
    let session = Arc::new(OwnedSession { state: Arc::new(Bridge::default()),
        host: host.clone(), runtime: tokio::runtime::Handle::current() });
    let weak = Arc::downgrade(&session);
    let source = Arc::new(FakeSource(Mutex::new(json!([]))));
    let (received_tx, received) = watch::channel(0u32);
    let (outgoing_tx, outgoing_rx) = watch::channel(Vec::<Value>::new());
    let (settings_tx, settings) = broadcast::channel::<Value>(1);
    let (styles_tx, styles) = broadcast::channel::<Value>(1);
    let (brain_tx, brain_models) = broadcast::channel::<Value>(1);
    for _ in 0..2 {
        settings_tx.send(json!({"persona":"neutral"})).unwrap();
        styles_tx.send(json!({"avatar":"neutral"})).unwrap();
        brain_tx.send(json!({})).unwrap();
    }
    let handle = start_auxiliary_subscribers(session.clone(), source, AuxiliaryChannels {
        received, outgoing: outgoing_rx, settings, styles, brain_models,
    }, outgoing);
    wait_for(&host, "persona-changed", &json!({"persona":"gentleman"})).await;
    wait_for(&host, "style-changed", &json!({"avatar":"pablo"})).await;
    wait_for(&host, "brain-model-changed", &json!({})).await;
    drop(session); drop(received_tx); drop(outgoing_tx); drop(settings_tx);
    drop(styles_tx); drop(brain_tx);
    timeout(Duration::from_secs(2), async {
        while weak.upgrade().is_some() { tokio::task::yield_now().await; }
    }).await.unwrap();
    drop(handle);
}
