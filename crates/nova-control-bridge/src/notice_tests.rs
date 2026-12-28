use crate::{host::HostKind, subscribe::{desktop_decision, NoticeDecision}};

#[test]
fn desktop_requests_follow_current_device_and_quiet_rules() {
    // bridge.rs:533-542: desktop always opens the window; quiet suppresses notification.
    for (kind, quiet, notify) in [
        (HostKind::Desktop, false, Some(false)),
        (HostKind::Desktop, true, None),
        (HostKind::Browser, false, None),
        (HostKind::Browser, true, None),
    ] {
        let d = desktop_decision(kind, quiet, "controller", "node");
        assert_eq!(d, NoticeDecision {
            notify: notify.map(|silent| ("controller quiere controlar node".into(), silent)) });
    }
}

use crate::{conversations::{ConversationFuture, OwnedSession}, host::{Bridge, Host},
    subscribe::{start_notice_subscribers, NoticeChannels, NoticeSource}};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex, atomic::{AtomicU64, Ordering}};
use tokio::{sync::{broadcast, watch}, time::{timeout, Duration}};

struct FakeHost {
    kind: HostKind,
    count: AtomicU64,
    calls: Mutex<Vec<(String, Value)>>,
}
impl Host for FakeHost {
        fn files_dir(&self) -> Result<std::path::PathBuf, String> {
            Ok("/__nova_test_files__".into())
        }
        fn state_dir(&self) -> Result<std::path::PathBuf, String> {
            Ok("/__nova_test_state__".into())
        }
    fn emit(&self, event: &str, value: Value) { self.calls.lock().unwrap().push((event.into(), value)); }
    fn emit_to(&self, _: &str, _: &str, _: Value) { panic!("unexpected targeted emit") }
    fn kind(&self) -> HostKind { self.kind }
    fn set_attention_count(&self, count: u64) {
        self.count.store(count, Ordering::SeqCst);
        self.calls.lock().unwrap().push(("count".into(), json!(count)));
    }
    fn show_main(&self) { self.calls.lock().unwrap().push(("show".into(), Value::Null)); }
    fn notify(&self, body: &str, silent: bool) {
        self.calls.lock().unwrap().push(("notify".into(), json!([body,silent])));
    }
}
struct FakeSource;
impl NoticeSource for FakeSource {
    fn attention_count(&self) -> crate::subscribe::CountFuture<'_> {
        Box::pin(async { Ok(7) })
    }
    fn quiet_snapshot(&self) -> ConversationFuture<'_> {
        Box::pin(async { Ok(json!({"state":{"active":false}})) })
    }
}
async fn wait(host: &FakeHost, event: &str, value: Value) {
    timeout(Duration::from_secs(2), async {
        while !host.calls.lock().unwrap().iter().any(|(e, v)| e == event && *v == value) {
            tokio::task::yield_now().await;
        }
    }).await.unwrap();
}
fn session(kind: HostKind) -> (Arc<OwnedSession>, Arc<FakeHost>) {
    let host = Arc::new(FakeHost { kind, count:AtomicU64::new(0), calls:Mutex::new(Vec::new()) });
    (Arc::new(OwnedSession { state: Arc::new(Bridge::default()), host:host.clone(),
        runtime:tokio::runtime::Handle::current() }), host)
}
#[tokio::test]
async fn desktop_attention_updates_count_and_publishes_change() {
    let (session, host) = session(HostKind::Desktop);
    let (_desktop_tx, desktop) = watch::channel(json!({"pending":[]}));
    let (attention_tx, attention) = broadcast::channel::<Value>(4);
    let (_quiet_tx, quiet) = broadcast::channel::<Value>(4);
    let handle = start_notice_subscribers(session, Arc::new(FakeSource),
        NoticeChannels { desktop, attention, quiet });
    let change = json!({"counts":{"attention":2}});
    attention_tx.send(change.clone()).unwrap();
    wait(&host, "attention-changed", change).await;
    assert_eq!(host.count.load(Ordering::SeqCst), 2);
    assert!(!host.calls.lock().unwrap().iter().any(|(event, _)| event == "notify" || event == "show"));
    drop(handle);
}

#[tokio::test]
async fn browser_gets_events_but_no_device_calls() {
    let (session, host) = session(HostKind::Browser);
    let (desktop_tx, desktop) = watch::channel(json!({"pending":[]}));
    let (attention_tx, attention) = broadcast::channel::<Value>(4);
    let (_quiet_tx, quiet) = broadcast::channel::<Value>(4);
    let handle = start_notice_subscribers(session, Arc::new(FakeSource),
        NoticeChannels { desktop, attention, quiet });
    desktop_tx.send(json!({"pending":[{"request_id":1,"controller":"c","node":"n"}]})).unwrap();
    attention_tx.send(json!({"counts":{"attention":1}})).unwrap();
    wait(&host, "attention-changed", json!({"counts":{"attention":1}})).await;
    wait(&host, "desktop-changed", json!({"pending":[{"request_id":1,"controller":"c","node":"n"}]})).await;
    assert!(host.calls.lock().unwrap().iter().all(|(event, _)| event.ends_with("-changed")));
    drop(handle);
}


impl crate::subscribe::AuxiliarySource for FakeSource {
    fn received_snapshot(&self) -> Result<Value, String> { Ok(json!([])) }
    fn persona(&self) -> ConversationFuture<'_> { Box::pin(async { Ok(json!("neutral")) }) }
    fn style(&self) -> ConversationFuture<'_> { Box::pin(async { Ok(json!("pablo")) }) }
}
impl crate::conversations::ConversationClient for FakeSource {
    fn change(&self, _: Option<String>) -> ConversationFuture<'_> { Box::pin(async { Ok(json!({})) }) }
    fn history(&self) -> ConversationFuture<'_> { Box::pin(async { Ok(json!({"id":"a","messages":[],"last_turn_id":0})) }) }
}
fn outgoing(value: &Vec<Value>) -> Value { json!(value) }

#[tokio::test]
async fn lagged_notices_refresh_and_closed_end() {
    for kind in [HostKind::Desktop, HostKind::Browser] {
        let (session, host) = session(kind);
        let weak = Arc::downgrade(&session);
        let (desktop_tx, desktop) = watch::channel(json!({"pending":[]}));
        let (attention_tx, attention) = broadcast::channel::<Value>(1);
        let (quiet_tx, quiet) = broadcast::channel::<Value>(1);
        for _ in 0..2 {
            attention_tx.send(json!({"counts":{"attention":1}})).unwrap();
            quiet_tx.send(json!({"snapshot":{"state":{"active":false}}})).unwrap();
        }
        let handle = start_notice_subscribers(session.clone(), Arc::new(FakeSource),
            NoticeChannels { desktop, attention, quiet });
        wait(&host, "attention-refresh", json!({})).await;
        if kind == HostKind::Desktop { wait(&host, "count", json!(7)).await; }
        wait(&host, "quiet-changed", json!({"snapshot":{"state":{"active":false}}})).await;
        drop(session); drop(desktop_tx); drop(attention_tx); drop(quiet_tx);
        timeout(Duration::from_secs(2), async {
            while weak.upgrade().is_some() { tokio::task::yield_now().await; }
        }).await.unwrap();
        drop(handle);
    }
}

#[tokio::test]
async fn one_handle_cancels_all_groups_and_releases_session() {
    use crate::subscribe::*;
    let (session, _) = session(HostKind::Browser);
    let weak = Arc::downgrade(&session);
    let (_email_tx, email) = watch::channel(Vec::<Value>::new());
    let (_mcp_tx, mcp) = watch::channel(Vec::<Value>::new());
    let (_schedule_tx, schedule) = watch::channel(Vec::<Value>::new());
    let (_secret_tx, secrets) = watch::channel(nova_control_core::SecretSnapshot::default());
    let (_push_tx, push) = broadcast::channel(2);
    let (_turn_tx, turns) = broadcast::channel(2);
    let (_conv_tx, conversations) = broadcast::channel::<Value>(2);
    let (_received_tx, received) = watch::channel(0u32);
    let (_outgoing_tx, outgoing_rx) = watch::channel(Vec::<Value>::new());
    let (_settings_tx, settings) = broadcast::channel::<Value>(2);
    let (_styles_tx, styles) = broadcast::channel::<Value>(2);
    let (_brain_tx, brain_models) = broadcast::channel::<Value>(2);
    let (_desktop_tx, desktop) = watch::channel(json!({"pending":[]}));
    let (_attention_tx, attention) = broadcast::channel::<Value>(2);
    let (_quiet_tx, quiet) = broadcast::channel::<Value>(2);
    let starters: Vec<SubscriptionStarter> = vec![
        Box::new(move |s| start_snapshot_subscribers(s, SnapshotChannels { email, mcp, schedule, secrets })),
        Box::new(move |s| start_conversation_subscribers(s, Arc::new(FakeSource),
            ConversationChannels { push, turns, conversations })),
        Box::new(move |s| start_auxiliary_subscribers(s, Arc::new(FakeSource),
            AuxiliaryChannels { received, outgoing:outgoing_rx, settings, styles, brain_models }, outgoing)),
        Box::new(move |s| start_notice_subscribers(s, Arc::new(FakeSource),
            NoticeChannels { desktop, attention, quiet })),
    ];
    let handle = start_all_subscribers(session.clone(), starters);
    tokio::task::yield_now().await;
    drop(session); assert!(weak.upgrade().is_some()); drop(handle);
    timeout(Duration::from_secs(2), async {
        while weak.upgrade().is_some() { tokio::task::yield_now().await; }
    }).await.unwrap();
}


#[tokio::test]
async fn desktop_requests_open_before_notification_and_respect_quiet() {
    let (session, host) = session(HostKind::Desktop);
    session.state.quiet.lock().unwrap().update(true, None);
    let first = json!({"request_id":1,"controller":"c","node":"n"});
    let second = json!({"request_id":2,"controller":"d","node":"m"});
    let (desktop_tx, desktop) = watch::channel(json!({"pending":[first.clone()]}));
    let (_attention_tx, attention) = broadcast::channel::<Value>(4);
    let (_quiet_tx, quiet) = broadcast::channel::<Value>(4);
    let handle = start_notice_subscribers(session.clone(), Arc::new(FakeSource),
        NoticeChannels { desktop, attention, quiet });
    wait(&host, "desktop-changed", json!({"pending":[first.clone()]})).await;
    assert!(!host.calls.lock().unwrap().iter().any(|(e, _)| e == "notify"));
    session.state.quiet.lock().unwrap().update(false, None);
    desktop_tx.send(json!({"pending":[first,second]})).unwrap();
    wait(&host, "notify", json!(["d quiere controlar m",false])).await;
    let calls = host.calls.lock().unwrap();
    let shows: Vec<_> = calls.iter().enumerate().filter(|(_, (event, _))| event == "show")
        .map(|(index, _)| index).collect();
    let notice = calls.iter().position(|(event, _)| event == "notify").unwrap();
    assert_eq!(shows.len(), 2);
    assert!(shows[1] < notice);
    drop(calls); drop(handle);
}
