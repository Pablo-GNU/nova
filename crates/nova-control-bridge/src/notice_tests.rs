use crate::{host::HostKind, quiet::QuietNow,
    subscribe::{attention_decision, desktop_decision, NoticeDecision}};

#[test]
fn desktop_requests_follow_current_device_and_quiet_rules() {
    // bridge.rs:533-542: desktop always opens the window; quiet suppresses notification.
    for (kind, quiet, show, notify) in [
        (HostKind::Desktop, false, true, Some(false)), // bridge.rs:533-542
        (HostKind::Desktop, true, true, None),        // bridge.rs:533-536
        (HostKind::Mobile, false, false, None),       // bridge.rs:532
        (HostKind::Mobile, true, false, None),        // bridge.rs:532
        (HostKind::Browser, false, false, None),      // browser: event only
        (HostKind::Browser, true, false, None),       // browser: event only
    ] {
        let d = desktop_decision(kind, quiet, "controller", "node");
        assert_eq!(d, NoticeDecision { show_main: show, count: None, unseen: false,
            notify: notify.map(|silent| ("controller quiere controlar node".into(), silent)),
            summary: None });
    }
}

#[test]
fn attention_table_and_summary_follow_current_mobile_rules() {
    // bridge.rs:636-664: counts always update on device; only mobile can notify.
    for kind in [HostKind::Desktop, HostKind::Mobile, HostKind::Browser] {
        for (previous, count) in [(0, 1), (1, 1), (2, 1)] { // bridge.rs:638
            for focused in [false, true] { // bridge.rs:640
                for widget in [false, true] { // widget is not consulted in bridge.rs:636-664
                    for active in [false, true] {
                        for (session, permission) in [("other", false), ("nova.desktop:1", true)] {
                            let mut quiet = QuietNow::default(); quiet.update(active, None);
                            let d = attention_decision(kind, previous, count, focused, widget,
                                Some((session, "title", false)), &mut quiet, 0);
                            let eligible = kind == HostKind::Mobile && count > previous && !focused;
                            let notify = if !eligible || (active && !permission) { None }
                                else { Some(("title".into(), active && permission)) };
                            assert_eq!(d, NoticeDecision { show_main:false,
                                count: (kind != HostKind::Browser).then_some(count),
                                unseen:false, notify, summary:None },
                                "{kind:?} {previous} {count} {focused} {widget} {active} {session}");
                        }
                    }
                }
            }
        }
    }
    // bridge.rs:639-640: absent or resolved items cannot produce a notification.
    for item in [None, Some(("other", "title", true))] {
        let mut quiet = QuietNow::default();
        let d = attention_decision(HostKind::Mobile, 0, 1, false, false, item, &mut quiet, 0);
        assert_eq!(d.notify, None);
    }
    // bridge.rs:642-649: a held notice is summarized when quiet has ended.
    let mut quiet = QuietNow::default(); quiet.update(true, None);
    let held = attention_decision(HostKind::Mobile, 0, 1, false, false,
        Some(("other", "held", false)), &mut quiet, 0);
    assert_eq!(held.notify, None);
    quiet.update(false, None);
    let next = attention_decision(HostKind::Mobile, 1, 2, false, false,
        Some(("other", "next", false)), &mut quiet, 1);
    assert_eq!(next.summary.as_deref(), Some("Mientras estabas en no molestar ha llegado 1 aviso."));
    assert_eq!(next.notify, Some(("next".into(), false)));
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
    fn attention_count(&self) -> u64 { self.count.load(Ordering::SeqCst) }
    fn set_attention_count(&self, count: u64) {
        self.count.store(count, Ordering::SeqCst);
        self.calls.lock().unwrap().push(("count".into(), json!(count)));
    }
    fn focused(&self) -> bool { false }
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
async fn mobile_attention_quiet_summary_and_permission() {
    let (session, host) = session(HostKind::Mobile);
    session.state.quiet.lock().unwrap().update(true, None);
    let (_desktop_tx, desktop) = watch::channel(json!({"pending":[]}));
    let (attention_tx, attention) = broadcast::channel::<Value>(4);
    let (quiet_tx, quiet) = broadcast::channel::<Value>(4);
    let handle = start_notice_subscribers(session.clone(), Arc::new(FakeSource),
        NoticeChannels { desktop, attention, quiet });
    attention_tx.send(json!({"counts":{"attention":1},
        "item":{"id":1,"session":"other","title":"held"}})).unwrap();
    wait(&host, "attention-changed", json!({"counts":{"attention":1},
        "item":{"id":1,"session":"other","title":"held"}})).await;
    assert!(!host.calls.lock().unwrap().iter().any(|(e, _)| e == "notify"));
    quiet_tx.send(json!({"snapshot":{"state":{"active":false}}})).unwrap();
    wait(&host, "notify", json!(["Mientras estabas en no molestar ha llegado 1 aviso.",false])).await;
    wait(&host, "quiet-changed", json!({"snapshot":{"state":{"active":false}}})).await;
    quiet_tx.send(json!({"snapshot":{"state":{"active":true}}})).unwrap();
    wait(&host, "quiet-changed", json!({"snapshot":{"state":{"active":true}}})).await;
    attention_tx.send(json!({"counts":{"attention":2},
        "item":{"id":2,"session":"nova.desktop:1","title":"permission"}})).unwrap();
    wait(&host, "notify", json!(["permission",true])).await;
    assert_eq!(host.count.load(Ordering::SeqCst), 2);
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
    let (session, host) = session(HostKind::Mobile);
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
    wait(&host, "count", json!(7)).await;
    wait(&host, "quiet-changed", json!({"snapshot":{"state":{"active":false}}})).await;
    drop(session); drop(desktop_tx); drop(attention_tx); drop(quiet_tx);
    timeout(Duration::from_secs(2), async {
        while weak.upgrade().is_some() { tokio::task::yield_now().await; }
    }).await.unwrap();
    drop(handle);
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
