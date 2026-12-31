use serde_json::Value;
use std::{future::Future, pin::Pin, sync::Arc};
use tokio::sync::mpsc;

pub enum Incoming { Text(String), Binary(Vec<u8>) }

type Answer = Arc<dyn Fn(String) + Send + Sync>;
type DispatchFuture = Pin<Box<dyn Future<Output = Result<Value, String>> + Send>>;
type Dispatch = Arc<dyn Fn(String, Value) -> DispatchFuture + Send + Sync>;
type CaptureFuture = Pin<Box<dyn Future<Output = ()> + Send>>;
trait Capture: Send + Sync {
    fn feed(&self, frame: Vec<u8>) -> CaptureFuture;
    fn desync(&self) -> CaptureFuture;
}

enum VoiceStep {
    Audio(Vec<u8>),
    Command { id: u64, cmd: String, args: Value },
}
struct VoiceTask(tokio::task::JoinHandle<()>);
impl Drop for VoiceTask { fn drop(&mut self) { self.0.abort(); } }

async fn voice_loop(mut rx: mpsc::Receiver<VoiceStep>, answer: Answer, dispatch: Dispatch,
    capture: Arc<dyn Capture>, desync: Arc<std::sync::atomic::AtomicBool>,
    cancel: Arc<std::sync::atomic::AtomicBool>) {
    use std::sync::atomic::Ordering;
    let mut discard = false;
    while let Some(step) = rx.recv().await {
        if desync.load(Ordering::SeqCst) && !discard {
            let _ = tokio::time::timeout(std::time::Duration::from_secs(2),
                capture.desync()).await;
            discard = true;
        }
        match step {
            VoiceStep::Audio(frame) => {
                if !discard && !cancel.load(Ordering::SeqCst) &&
                    tokio::time::timeout(std::time::Duration::from_secs(5),
                        capture.feed(frame)).await.is_err() {
                    let _ = tokio::time::timeout(std::time::Duration::from_secs(2),
                        capture.desync()).await;
                    discard = true;
                }
            }
            VoiceStep::Command { id, cmd, args } => {
                let result = dispatch(cmd.clone(), args).await;
                if cmd == "voice_listen_cancel" { cancel.store(false, Ordering::SeqCst); }
                if cmd == "voice_listen_start" && result.is_ok() {
                    discard = false;
                    desync.store(false, Ordering::SeqCst);
                }
                let value = match result {
                    Ok(value) => serde_json::json!({"id":id,"ok":value}),
                    Err(error) => serde_json::json!({"id":id,"err":error}),
                };
                answer(value.to_string());
            }
        }
    }
}

#[cfg(test)]
struct NoCapture;
#[cfg(test)]
impl Capture for NoCapture {
    fn feed(&self, _: Vec<u8>) -> CaptureFuture { Box::pin(async {}) }
    fn desync(&self) -> CaptureFuture { Box::pin(async {}) }
}
#[cfg(test)]
async fn command_loop(commands: mpsc::Receiver<Incoming>, answer: Answer, dispatch: Dispatch) {
    command_loop_with_voice(commands, answer, dispatch, Arc::new(NoCapture),
        tokio::sync::watch::channel(false).1).await;
}

#[derive(serde::Deserialize)]
struct Command {
    id: u64,
    cmd: String,
    args: serde_json::Map<String, Value>,
}

async fn send_ready(answer: &Answer, dispatch: &Dispatch) -> Result<(), String> {
    let snapshot = dispatch("bridge_snapshot".into(), serde_json::json!({})).await?;
    answer(serde_json::json!({"event":"ready","payload":snapshot}).to_string());
    Ok(())
}

async fn wait_abort(abort: &mut tokio::sync::watch::Receiver<bool>) {
    loop {
        if *abort.borrow_and_update() { return; }
        if abort.changed().await.is_err() { std::future::pending::<()>().await; }
    }
}

async fn command_loop_with_voice(mut commands: mpsc::Receiver<Incoming>, answer: Answer,
    dispatch: Dispatch, capture: Arc<dyn Capture>, mut abort: tokio::sync::watch::Receiver<bool>) {
    use std::{collections::HashMap, sync::atomic::{AtomicBool, Ordering}};
    use tokio::{sync::Semaphore, task::JoinSet};
    let permits = Arc::new(Semaphore::new(32));
    let mut tasks = JoinSet::new();
    let mut ids = HashMap::new();
    let (voice, voice_rx) = mpsc::channel(256);
    let desync = Arc::new(AtomicBool::new(false));
    let cancel = Arc::new(AtomicBool::new(false));
    let mut worker = VoiceTask(tokio::spawn(voice_loop(voice_rx, answer.clone(), dispatch.clone(),
        capture, desync.clone(), cancel.clone())));
    loop {
        tokio::select! {
            biased;
            _ = wait_abort(&mut abort) => break,
            message = commands.recv() => {
                let text = match message {
                    Some(Incoming::Binary(frame)) => {
                        if voice.try_send(VoiceStep::Audio(frame)).is_err() {
                            desync.store(true, Ordering::SeqCst);
                        }
                        continue;
                    }
                    Some(Incoming::Text(text)) => text,
                    None => break,
                };
                let Ok(command) = serde_json::from_str::<Command>(&text) else { break; };
                if command.cmd.len() > 64 { break; }
                if matches!(command.cmd.as_str(), "voice_listen_start" | "voice_listen_stop" |
                    "voice_listen_cancel") {
                    let cancelling = command.cmd == "voice_listen_cancel";
                    if cancelling { cancel.store(true, Ordering::SeqCst); }
                    let id = command.id;
                    let step = VoiceStep::Command { id, cmd: command.cmd,
                        args: Value::Object(command.args) };
                    let sent = tokio::select! {
                        biased;
                        _ = wait_abort(&mut abort) => break,
                        result = tokio::time::timeout(std::time::Duration::from_secs(2),
                            voice.send(step)) => result,
                    };
                    if !matches!(sent, Ok(Ok(()))) {
                        if cancelling { cancel.store(false, Ordering::SeqCst); }
                        answer(serde_json::json!({"id":id,
                            "err":"Demasiadas órdenes a la vez"}).to_string());
                    }
                    continue;
                }
                let Ok(permit) = permits.clone().try_acquire_owned() else {
                    answer(serde_json::json!({"id":command.id,
                        "err":"Demasiadas órdenes a la vez"}).to_string());
                    continue;
                };
                let dispatch = dispatch.clone();
                let task = tasks.spawn(async move {
                    let _permit = permit;
                    dispatch(command.cmd, Value::Object(command.args)).await
                });
                ids.insert(task.id(), command.id);
            }
            result = tasks.join_next_with_id(), if !tasks.is_empty() => {
                if let Some(result) = result {
                    let (task_id, result) = match result {
                        Ok((id, result)) => (id, result),
                        Err(error) => (error.id(), Err("Error interno".to_owned())),
                    };
                    if let Some(id) = ids.remove(&task_id) {
                        let value = match result {
                            Ok(value) => serde_json::json!({"id":id,"ok":value}),
                            Err(error) => serde_json::json!({"id":id,"err":error}),
                        };
                        answer(value.to_string());
                    }
                }
            }
        }
    }
    tasks.abort_all();
    worker.0.abort();
    while tasks.join_next().await.is_some() {}
    let _ = (&mut worker.0).await;
}

async fn feed_frame(voice: &crate::browser_voice::BrowserVoice,
    client: &dyn crate::browser_voice::VoiceClient, frame: &[u8]) {
    let Some((id, bytes)) = crate::browser_voice::decode_capture(frame) else { return };
    if voice.is_current(id) { let _ = voice.feed(client, bytes).await; }
}

struct VoiceCapture {
    session: Arc<crate::conversations::OwnedSession>,
    client: Arc<nova_control_core::ControlClient>,
}
impl Capture for VoiceCapture {
    fn feed(&self, frame: Vec<u8>) -> CaptureFuture {
        let session = self.session.clone();
        let client = self.client.clone();
        Box::pin(async move {
            feed_frame(&session.state.browser_voice, &*client, &frame).await;
        })
    }
    fn desync(&self) -> CaptureFuture {
        let session = self.session.clone();
        let client = self.client.clone();
        Box::pin(async move { session.state.browser_voice.desync(&*client).await; })
    }
}

struct Source {
    session: std::sync::Weak<crate::conversations::OwnedSession>,
    client: Arc<nova_control_core::ControlClient>,
}

impl crate::subscribe::AuxiliarySource for Source {
    fn received_snapshot(&self) -> Result<Value, String> {
        let session = self.session.upgrade().ok_or("Sesión cerrada")?;
        crate::browser_files::files_received(&session)
    }

    fn voice_devices(&self) -> crate::conversations::ConversationFuture<'_> {
        Box::pin(async move {
            self.client.voice_devices().await.map(|value| serde_json::json!(value))
                .map_err(|error| error.to_string())
        })
    }

    fn time_zone(&self) -> crate::conversations::ConversationFuture<'_> {
        Box::pin(async move { self.client.time_zone_get().await.map(|value| serde_json::json!(value)).map_err(|error| error.to_string()) })
    }

    fn location(&self) -> crate::conversations::ConversationFuture<'_> {
        Box::pin(async move {
            self.client.location().await.map(|value| serde_json::json!(value))
                .map_err(|error| error.to_string())
        })
    }

    fn persona(&self) -> crate::conversations::ConversationFuture<'_> {
        Box::pin(async move {
            self.client.settings_get().await.map(|value| serde_json::json!(value))
                .map_err(|error| error.to_string())
        })
    }

    fn style(&self) -> crate::conversations::ConversationFuture<'_> {
        Box::pin(async move {
            self.client.style_get().await.map(|value| serde_json::json!(value))
                .map_err(|error| error.to_string())
        })
    }
}

impl crate::subscribe::NoticeSource for Source {
    fn attention_count(&self) -> crate::subscribe::CountFuture<'_> {
        Box::pin(async move {
            self.client.attention_list(false).await.map(|list| list.counts.attention)
                .map_err(|error| error.to_string())
        })
    }

    fn quiet_snapshot(&self) -> crate::conversations::ConversationFuture<'_> {
        Box::pin(async move {
            self.client.quiet_get().await.map(|value| serde_json::json!(value))
                .map_err(|error| error.to_string())
        })
    }
}

struct ConnectionAdapter(Arc<Source>);

impl crate::supervisor::ConnectionSync for ConnectionAdapter {
    fn offline(&self) -> crate::supervisor::SyncFuture<'_> { Box::pin(async {}) }

    fn voice(&self) -> crate::supervisor::SyncFuture<'_> {
        Box::pin(async move {
            if let Some(session) = self.0.session.upgrade() {
                if let Ok(enabled) = session.host.state_dir()
                    .and_then(|dir| crate::settings::voice(&dir)) {
                    let _ = crate::settings::sync_result(self.0.client.set_voice(enabled).await);
                }
            }
        })
    }

    fn conversation(&self) -> crate::supervisor::SyncFuture<'_> {
        Box::pin(async move {
            if let Some(session) = self.0.session.upgrade() {
                crate::conversations::resync_conversation(&session, &*self.0.client).await;
            }
        })
    }

    fn voice_devices(&self) -> crate::supervisor::SyncFuture<'_> {
        Box::pin(async move {
            if let Some(session) = self.0.session.upgrade() {
                crate::subscribe::resync_voice_devices(&session, &*self.0).await;
            }
        })
    }

    fn time_zone(&self) -> crate::supervisor::SyncFuture<'_> {
        Box::pin(async move {
            if let Some(session) = self.0.session.upgrade() {
                crate::subscribe::resync_time_zone(&session, &*self.0).await;
            }
        })
    }

    fn location(&self) -> crate::supervisor::SyncFuture<'_> {
        Box::pin(async move {
            if let Some(session) = self.0.session.upgrade() {
                crate::subscribe::resync_location(&session, &*self.0).await;
            }
        })
    }

    fn persona(&self) -> crate::supervisor::SyncFuture<'_> {
        Box::pin(async move {
            if let Some(session) = self.0.session.upgrade() {
                crate::subscribe::resync_persona(&session, &*self.0).await;
            }
        })
    }

    fn style(&self) -> crate::supervisor::SyncFuture<'_> {
        Box::pin(async move {
            if let Some(session) = self.0.session.upgrade() {
                crate::subscribe::resync_style(&session, &*self.0).await;
            }
        })
    }

    fn quiet(&self) -> crate::supervisor::SyncFuture<'_> {
        Box::pin(async move {
            if let Some(session) = self.0.session.upgrade() {
                crate::subscribe::resync_quiet(&session, &*self.0).await;
            }
        })
    }

    fn brain(&self) {
        if let Some(session) = self.0.session.upgrade() {
            crate::subscribe::notify_brain_refetch(&session);
        }
    }

    fn attention(&self) -> crate::subscribe::CountFuture<'_> {
        crate::subscribe::NoticeSource::attention_count(&*self.0)
    }
}

// If run is externally dropped, core clears its capture when the control connection ends.
async fn shutdown_voice(session: &crate::conversations::OwnedSession,
    client: &dyn crate::browser_voice::VoiceClient) {
    let _ = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        tokio::join!(session.state.browser_voice.cancel(client),
            session.state.browser_voice.stop_playback(client));
    }).await;
}
struct SessionClose(Arc<crate::conversations::OwnedSession>);
impl Drop for SessionClose {
    fn drop(&mut self) { self.0.close(); }
}

fn outgoing_value(items: &Vec<nova_control_core::OutgoingFile>) -> Value {
    serde_json::json!(items.iter().map(|item| item.as_json()).collect::<Vec<_>>())
}

/// Runs one browser's bridge. Dropping this future cancels its tasks and releases its client.
pub async fn run(
    state: Arc<crate::host::Bridge>,
    client: Arc<nova_control_core::ControlClient>, host: Arc<dyn crate::host::Host>,
    commands: mpsc::Receiver<Incoming>, answer: impl Fn(String) + Send + Sync + 'static,
    mut abort: tokio::sync::watch::Receiver<bool>,
) {
    use crate::{conversations::OwnedSession, subscribe::{self, SubscriptionStarter}};
    *state.client.lock().unwrap_or_else(|error| error.into_inner()) = Some(client.clone());
    let session = Arc::new(OwnedSession {
        state, host, runtime: tokio::runtime::Handle::current(),
    });
    let _close = SessionClose(session.clone());
    session.state.snapshot.lock().unwrap()["pairing"] = serde_json::json!({"active":false});
    let answer: Answer = Arc::new(answer);
    let dispatch: Dispatch = {
        let session = session.clone();
        Arc::new(move |command, args| {
            let session = session.clone();
            Box::pin(async move { crate::commands::dispatch(session, &command, &args).await })
        })
    };
    tokio::select! {
        biased;
        _ = wait_abort(&mut abort) => return,
        result = send_ready(&answer, &dispatch) => if result.is_err() { return; },
    }

    let changes = client.subscribe_attention();
    let desktop = client.subscribe_desktop();
    let schedule = client.subscribe_schedule();
    let email = client.subscribe_email();
    let mcp = client.subscribe_mcp();
    let secrets = client.subscribe_secrets();
    let received = client.subscribe_received_files();
    let outgoing = client.subscribe_outgoing();
    let pushes = client.subscribe_chat_push();
    let turns = client.subscribe_turns();
    let conversations = client.subscribe_conversation();
    let settings = client.subscribe_settings();
    let locations = client.subscribe_location();
    let time_zones = client.subscribe_time_zone();
    let voice_devices = client.subscribe_voice_devices();
    let styles = client.subscribe_style();
    let quiets = client.subscribe_quiet();
    let brain_models = client.subscribe_brain_model();
    let connection = client.connection_state();
    let source = Arc::new(Source { session: Arc::downgrade(&session), client: client.clone() });
    let conversation_client = client.clone();
    let auxiliary_source = source.clone();
    let location_source = source.clone();
    let time_zone_source = source.clone();
    let voice_devices_source = source.clone();
    let notice_source = source.clone();
    let starters: Vec<SubscriptionStarter> = vec![
        Box::new(move |session| subscribe::start_snapshot_subscribers(session,
            subscribe::SnapshotChannels { email, mcp, schedule, secrets })),
        Box::new(move |session| subscribe::start_conversation_subscribers(session,
            conversation_client,
            subscribe::ConversationChannels { push: pushes, turns, conversations })),
        Box::new(move |session| subscribe::start_location_subscriber(session, location_source, locations)),
        Box::new(move |session| subscribe::start_time_zone_subscriber(session, time_zone_source, time_zones)),
        Box::new(move |session| subscribe::start_voice_devices_subscriber(session, voice_devices_source, voice_devices)),
        Box::new(move |session| subscribe::start_auxiliary_subscribers(session, auxiliary_source,
            subscribe::AuxiliaryChannels { received, outgoing, settings, styles, brain_models },
            outgoing_value)),
        Box::new(move |session| subscribe::start_notice_subscribers(session, notice_source,
            subscribe::NoticeChannels { desktop, attention: changes, quiet: quiets })),
    ];
    let subscriptions = subscribe::start_all_subscribers(session.clone(), starters);
    let sync = Arc::new(ConnectionAdapter(source));
    let capture = Arc::new(VoiceCapture { session: session.clone(), client: client.clone() });
    tokio::select! {
        biased;
        _ = command_loop_with_voice(commands, answer, dispatch, capture, abort) => (),
        _ = crate::supervisor::run_connected(session.clone(), connection, sync, subscriptions)
            => (),
    }
    shutdown_voice(&session, &*client).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::{atomic::{AtomicUsize, Ordering}, Mutex};
    use tokio::time::{timeout, Duration};

    fn answers() -> (Answer, mpsc::UnboundedReceiver<Value>) {
        let (tx, rx) = mpsc::unbounded_channel();
        (Arc::new(move |text| { tx.send(serde_json::from_str(&text).unwrap()).unwrap(); }), rx)
    }

    #[tokio::test]
    async fn revocation_discards_queued_commands() {
        let (tx, rx) = mpsc::channel(400);
        tx.send(Incoming::Text(json!({"id":0,"cmd":"test","args":{}}).to_string()))
            .await.unwrap();
        for id in 1..300 {
            tx.send(Incoming::Text(json!({"id":id,"cmd":"voice_listen_start","args":{}})
                .to_string())).await.unwrap();
        }
        drop(tx);
        let count = Arc::new(AtomicUsize::new(0));
        let called = count.clone();
        let dispatch: Dispatch = Arc::new(move |_, _| {
            called.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(Value::Null) })
        });
        let (answer, _replies) = answers();
        let (_abort, abort) = tokio::sync::watch::channel(true);
        command_loop_with_voice(rx, answer, dispatch, Arc::new(NoCapture), abort).await;
        assert_eq!(count.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn abort_stops_running_tasks_and_voice_before_queued_work() {
        struct Dropped(Arc<AtomicUsize>);
        impl Drop for Dropped {
            fn drop(&mut self) { self.0.fetch_add(1, Ordering::SeqCst); }
        }
        struct Slow { entered: Arc<tokio::sync::Notify>, dropped: Arc<AtomicUsize> }
        impl Capture for Slow {
            fn feed(&self, _: Vec<u8>) -> CaptureFuture {
                let entered = self.entered.clone();
                let dropped = self.dropped.clone();
                Box::pin(async move {
                    let _guard = Dropped(dropped);
                    entered.notify_one();
                    std::future::pending::<()>().await;
                })
            }
            fn desync(&self) -> CaptureFuture { Box::pin(async {}) }
        }
        let entered = Arc::new(tokio::sync::Notify::new());
        let voice_entered = Arc::new(tokio::sync::Notify::new());
        let dropped = Arc::new(AtomicUsize::new(0));
        let calls = Arc::new(AtomicUsize::new(0));
        let dispatch: Dispatch = {
            let entered = entered.clone(); let dropped = dropped.clone(); let calls = calls.clone();
            Arc::new(move |_, _| {
                calls.fetch_add(1, Ordering::SeqCst);
                let entered = entered.clone(); let dropped = dropped.clone();
                Box::pin(async move {
                    let _guard = Dropped(dropped);
                    entered.notify_one();
                    std::future::pending().await
                })
            })
        };
        let (tx, rx) = mpsc::channel(8);
        let (answer, _replies) = answers();
        let (signal, abort) = tokio::sync::watch::channel(false);
        let task = tokio::spawn(command_loop_with_voice(rx, answer, dispatch, Arc::new(Slow {
            entered: voice_entered.clone(), dropped: dropped.clone(),
        }), abort));
        tx.send(Incoming::Text(json!({"id":1,"cmd":"test","args":{}}).to_string()))
            .await.unwrap();
        tx.send(Incoming::Binary(vec![1])).await.unwrap();
        timeout(Duration::from_secs(2), entered.notified()).await.unwrap();
        timeout(Duration::from_secs(2), voice_entered.notified()).await.unwrap();
        signal.send_replace(true);
        let _ = tx.send(Incoming::Text(json!({"id":2,"cmd":"test","args":{}}).to_string()))
            .await;
        task.await.unwrap();
        timeout(Duration::from_secs(2), async {
            while dropped.load(Ordering::SeqCst) != 2 { tokio::task::yield_now().await; }
        }).await.unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn frames_then_stop_are_ordered_in_fifty_bursts() {
        use crate::browser_voice::{BrowserVoice, VoiceClient, BoxFuture};
        struct Client(Arc<Mutex<Vec<(u32, Vec<i16>, bool)>>>);
        impl VoiceClient for Client {
            fn listen_start(&self) -> BoxFuture<'_, Result<u32, String>> {
                Box::pin(async { Ok(7) })
            }
            fn send(&self, _: u32, seq: u32, pcm: Vec<i16>, last: bool)
                -> BoxFuture<'_, Result<u32, String>> {
                let events = self.0.clone();
                Box::pin(async move {
                    tokio::task::yield_now().await;
                    events.lock().unwrap().push((seq, pcm, last));
                    Ok(seq + 1)
                })
            }
            fn listen_cancel(&self, _: u32) -> BoxFuture<'_, Result<(), String>> {
                Box::pin(async { Ok(()) })
            }
        }
        struct Slow(Arc<BrowserVoice>, Arc<Client>);
        impl Capture for Slow {
            fn feed(&self, frame: Vec<u8>) -> CaptureFuture {
                let voice = self.0.clone();
                let client = self.1.clone();
                Box::pin(async move {
                    if let Some((id, pcm)) = crate::browser_voice::decode_capture(&frame) {
                        if voice.is_current(id) { voice.feed(&*client, pcm).await.unwrap(); }
                    }
                })
            }
            fn desync(&self) -> CaptureFuture { Box::pin(async {}) }
        }
        for _ in 0..50 {
            let events = Arc::new(Mutex::new(Vec::new()));
            let client = Arc::new(Client(events.clone()));
            let voice = Arc::new(BrowserVoice::default());
            assert_eq!(voice.start(&*client).await.unwrap(), 7);
            let (tx, rx) = mpsc::channel(256);
            let (answer, mut replies) = answers();
            let dispatch: Dispatch = {
                let voice = voice.clone(); let client = client.clone();
                Arc::new(move |_, _| {
                    let voice = voice.clone(); let client = client.clone();
                    Box::pin(async move { voice.stop(&*client).await?; Ok(Value::Null) })
                })
            };
            let task = tokio::spawn(command_loop_with_voice(rx, answer, dispatch,
                Arc::new(Slow(voice, client)), tokio::sync::watch::channel(false).1));
            for i in 0..200 {
                let mut frame = vec![1, 7, 0, 0, 0];
                for _ in 0..320 { frame.extend_from_slice(&(i as i16).to_le_bytes()); }
                tx.send(Incoming::Binary(frame)).await.unwrap();
            }
            tx.send(Incoming::Text(json!({"id":1,"cmd":"voice_listen_stop","args":{}})
                .to_string())).await.unwrap();
            assert_eq!(timeout(Duration::from_secs(2), replies.recv()).await.unwrap().unwrap(),
                json!({"id":1,"ok":null}));
            let actual = events.lock().unwrap();
            assert_eq!(actual.len(), 201);
            for i in 0..200 { assert_eq!(actual[i], (i as u32, vec![i as i16; 320], false)); }
            assert_eq!(actual[200], (200, vec![], true));
            drop(actual);
            drop(tx);
            task.await.unwrap();
        }
    }

    #[tokio::test]
    async fn full_voice_queue_desyncs_once_without_blocking_other_commands() {
        struct Slow { entered: Arc<tokio::sync::Notify>, release: Arc<tokio::sync::Notify>,
            desyncs: Arc<AtomicUsize> }
        impl Capture for Slow {
            fn feed(&self, _: Vec<u8>) -> CaptureFuture {
                let entered = self.entered.clone(); let release = self.release.clone();
                Box::pin(async move { entered.notify_one(); release.notified().await; })
            }
            fn desync(&self) -> CaptureFuture {
                self.desyncs.fetch_add(1, Ordering::SeqCst);
                Box::pin(async {})
            }
        }
        let entered = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let desyncs = Arc::new(AtomicUsize::new(0));
        let (tx, rx) = mpsc::channel(512);
        let (answer, mut replies) = answers();
        let dispatch: Dispatch = Arc::new(|_, _| Box::pin(async { Ok(Value::Null) }));
        let task = tokio::spawn(command_loop_with_voice(rx, answer, dispatch, Arc::new(Slow {
            entered: entered.clone(), release: release.clone(), desyncs: desyncs.clone(),
        }), tokio::sync::watch::channel(false).1));
        tx.send(Incoming::Binary(vec![1])).await.unwrap();
        timeout(Duration::from_secs(2), entered.notified()).await.unwrap();
        for _ in 0..300 { tx.send(Incoming::Binary(vec![1])).await.unwrap(); }
        tx.send(Incoming::Text(json!({"id":1,"cmd":"echo","args":{}}).to_string()))
            .await.unwrap();
        assert_eq!(timeout(Duration::from_secs(2), replies.recv()).await.unwrap().unwrap(),
            json!({"id":1,"ok":null}));
        release.notify_one();
        tx.send(Incoming::Text(json!({"id":2,"cmd":"voice_listen_start","args":{}})
            .to_string())).await.unwrap();
        assert_eq!(timeout(Duration::from_secs(2), replies.recv()).await.unwrap().unwrap(),
            json!({"id":2,"ok":null}));
        assert_eq!(desyncs.load(Ordering::SeqCst), 1);
        drop(tx); task.await.unwrap();
    }

    #[tokio::test]
    async fn cancel_skips_queued_audio() {
        struct Slow { entered: Arc<tokio::sync::Notify>, release: Arc<tokio::sync::Notify>,
            feeds: Arc<AtomicUsize> }
        impl Capture for Slow {
            fn feed(&self, _: Vec<u8>) -> CaptureFuture {
                let entered = self.entered.clone(); let release = self.release.clone();
                self.feeds.fetch_add(1, Ordering::SeqCst);
                Box::pin(async move { entered.notify_one(); release.notified().await; })
            }
            fn desync(&self) -> CaptureFuture { Box::pin(async {}) }
        }
        let entered = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let feeds = Arc::new(AtomicUsize::new(0));
        let (tx, rx) = mpsc::channel(256); let (answer, mut replies) = answers();
        let dispatch: Dispatch = Arc::new(|_, _| Box::pin(async { Ok(Value::Null) }));
        let task = tokio::spawn(command_loop_with_voice(rx, answer, dispatch, Arc::new(Slow {
            entered: entered.clone(), release: release.clone(), feeds: feeds.clone(),
        }), tokio::sync::watch::channel(false).1));
        tx.send(Incoming::Binary(vec![1])).await.unwrap();
        timeout(Duration::from_secs(2), entered.notified()).await.unwrap();
        for _ in 0..100 { tx.send(Incoming::Binary(vec![1])).await.unwrap(); }
        tx.send(Incoming::Text(json!({"id":1,"cmd":"voice_listen_cancel","args":{}})
            .to_string())).await.unwrap();
        tx.send(Incoming::Text(json!({"id":2,"cmd":"echo","args":{}}).to_string()))
            .await.unwrap();
        assert_eq!(timeout(Duration::from_secs(2), replies.recv()).await.unwrap().unwrap(),
            json!({"id":2,"ok":null}));
        release.notify_one();
        assert_eq!(timeout(Duration::from_secs(2), replies.recv()).await.unwrap().unwrap(),
            json!({"id":1,"ok":null}));
        assert_eq!(feeds.load(Ordering::SeqCst), 1);
        drop(tx); task.await.unwrap();
    }

    #[tokio::test]
    async fn old_and_malformed_capture_frames_are_ignored() {
        use crate::browser_voice::{BrowserVoice, VoiceClient, BoxFuture};
        #[derive(Default)]
        struct Client(Mutex<Vec<Vec<i16>>>);
        impl VoiceClient for Client {
            fn listen_start(&self) -> BoxFuture<'_, Result<u32, String>> {
                Box::pin(async { Ok(7) })
            }
            fn send(&self, _: u32, seq: u32, pcm: Vec<i16>, _: bool)
                -> BoxFuture<'_, Result<u32, String>> {
                self.0.lock().unwrap().push(pcm); Box::pin(async move { Ok(seq + 1) })
            }
            fn listen_cancel(&self, _: u32) -> BoxFuture<'_, Result<(), String>> {
                Box::pin(async { Ok(()) })
            }
        }
        let client = Client::default(); let voice = BrowserVoice::default();
        voice.start(&client).await.unwrap();
        let mut frame = vec![1, 6, 0, 0, 0]; frame.extend_from_slice(&[1, 0]);
        feed_frame(&voice, &client, &frame).await;
        feed_frame(&voice, &client, &[1, 7, 0, 0, 0, 1]).await;
        let mut too_large = vec![1, 7, 0, 0, 0]; too_large.extend(vec![0; 32770]);
        feed_frame(&voice, &client, &too_large).await;
        frame[1] = 7; feed_frame(&voice, &client, &frame).await;
        voice.stop(&client).await.unwrap();
        assert_eq!(*client.0.lock().unwrap(), vec![vec![1]]);
    }

    #[tokio::test]
    async fn session_shutdown_cancels_capture_and_playback_once() {
        use crate::browser_voice::{VoiceClient, BoxFuture};
        struct Host(std::path::PathBuf);
        impl crate::host::Host for Host {
            fn emit(&self, _: &str, _: Value) {}
            fn emit_to(&self, _: &str, _: &str, _: Value) {}
            fn state_dir(&self) -> Result<std::path::PathBuf, String> { Ok(self.0.clone()) }
        }
        struct Scratch(std::path::PathBuf);
        impl Drop for Scratch { fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); } }
        #[derive(Default)]
        struct Client(Mutex<Vec<(&'static str, u32)>>);
        impl VoiceClient for Client {
            fn listen_start(&self) -> BoxFuture<'_, Result<u32, String>> {
                Box::pin(async { Ok(7) })
            }
            fn send(&self, _: u32, _: u32, _: Vec<i16>, _: bool)
                -> BoxFuture<'_, Result<u32, String>> { unreachable!() }
            fn listen_cancel(&self, id: u32) -> BoxFuture<'_, Result<(), String>> {
                self.0.lock().unwrap().push(("listen", id)); Box::pin(async { Ok(()) })
            }
            fn speak_cancel(&self, id: u32) -> BoxFuture<'_, Result<(), String>> {
                self.0.lock().unwrap().push(("speak", id)); Box::pin(async { Ok(()) })
            }
        }
        let path = std::env::temp_dir().join(format!("nova-voice-shutdown-{}-{}",
            std::process::id(), std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::create_dir(&path).unwrap(); let _scratch = Scratch(path.clone());
        crate::settings::set_voice(&path, true).unwrap();
        let session = Arc::new(crate::conversations::OwnedSession {
            state: Arc::new(crate::host::Bridge::default()), host: Arc::new(Host(path)),
            runtime: tokio::runtime::Handle::current(),
        });
        let client = Client::default();
        session.state.browser_voice.start(&client).await.unwrap();
        session.state.browser_voice.voice_event(&session, &client,
            nova_control_core::VoiceEvent::SpeakStart { turn_id: 1, stream_id: 8,
                sample_rate: 16000, text: String::new() }).await;
        shutdown_voice(&session, &client).await;
        shutdown_voice(&session, &client).await;
        let mut calls = client.0.lock().unwrap().clone(); calls.sort();
        assert_eq!(calls, vec![("listen", 7), ("speak", 8)]);
    }

    #[tokio::test]
    async fn ready_precedes_commands() {
        let (tx, rx) = mpsc::channel(1);
        let (answer, mut replies) = answers();
        let dispatch: Dispatch = Arc::new(|command, _| Box::pin(async move {
            Ok(json!(command))
        }));
        tx.send(Incoming::Text(json!({"id":1,"cmd":"later","args":{}}).to_string()))
            .await.unwrap();
        send_ready(&answer, &dispatch).await.unwrap();
        let task = tokio::spawn(command_loop(rx, answer, dispatch));
        assert_eq!(replies.recv().await.unwrap(),
            json!({"event":"ready","payload":"bridge_snapshot"}));
        assert_eq!(replies.recv().await.unwrap(), json!({"id":1,"ok":"later"}));
        drop(tx);
        task.await.unwrap();
    }

    #[tokio::test]
    async fn commands_answer_and_ignore_unknown_fields() {
        let (tx, rx) = mpsc::channel(8);
        let (answer, mut replies) = answers();
        let dispatch: Dispatch = Arc::new(|cmd, args| Box::pin(async move {
            if cmd == "echo" { Ok(args) } else { Err("unknown".into()) }
        }));
        let task = tokio::spawn(command_loop(rx, answer, dispatch));
        tx.send(Incoming::Text(r#"{"id":1,"cmd":"echo","args":{"v":2},"extra":true}"#.into()))
            .await.unwrap();
        assert_eq!(timeout(Duration::from_secs(2), replies.recv()).await.unwrap().unwrap(),
            json!({"id":1,"ok":{"v":2}}));
        tx.send(Incoming::Text(r#"{"id":2,"cmd":"bad","args":{}}"#.into())).await.unwrap();
        assert_eq!(timeout(Duration::from_secs(2), replies.recv()).await.unwrap().unwrap(),
            json!({"id":2,"err":"unknown"}));
        drop(tx);
        task.await.unwrap();
    }

    #[tokio::test]
    async fn malformed_messages_end_the_session() {
        for text in ["no", r#"{"id":-1,"cmd":"a","args":{}}"#,
            r#"{"id":1,"cmd":"a","args":[]}"#, r#"{"id":1,"cmd":"a"}"#] {
            let (tx, rx) = mpsc::channel(2);
            let (answer, _replies) = answers();
            let calls = Arc::new(AtomicUsize::new(0));
            let count = calls.clone();
            let dispatch: Dispatch = Arc::new(move |_, _| {
                count.fetch_add(1, Ordering::SeqCst);
                Box::pin(async { Ok(Value::Null) })
            });
            let task = tokio::spawn(command_loop(rx, answer, dispatch));
            tx.send(Incoming::Text(text.into())).await.unwrap();
            timeout(Duration::from_secs(2), task).await.unwrap().unwrap();
            assert_eq!(calls.load(Ordering::SeqCst), 0);
        }
        let (tx, rx) = mpsc::channel(1);
        let (answer, _replies) = answers();
        let dispatch: Dispatch = Arc::new(|_, _| Box::pin(async { Ok(Value::Null) }));
        let task = tokio::spawn(command_loop(rx, answer, dispatch));
        tx.send(Incoming::Text(json!({"id":1,"cmd":"x".repeat(65),"args":{}}).to_string()))
            .await.unwrap();
        timeout(Duration::from_secs(2), task).await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn overload_is_refused_and_closing_cancels_running_tasks() {
        struct Guard(Arc<AtomicUsize>);
        impl Drop for Guard { fn drop(&mut self) { self.0.fetch_add(1, Ordering::SeqCst); } }
        let (tx, rx) = mpsc::channel(64);
        let (answer, mut replies) = answers();
        let started = Arc::new(AtomicUsize::new(0));
        let dropped = Arc::new(AtomicUsize::new(0));
        let dispatch: Dispatch = {
            let started = started.clone(); let dropped = dropped.clone();
            Arc::new(move |_, _| {
                let started = started.clone(); let dropped = dropped.clone();
                Box::pin(async move {
                    let _guard = Guard(dropped);
                    started.fetch_add(1, Ordering::SeqCst);
                    std::future::pending::<Result<Value, String>>().await
                })
            })
        };
        let task = tokio::spawn(command_loop(rx, answer, dispatch));
        for id in 0..32 {
            tx.send(Incoming::Text(json!({"id":id,"cmd":"wait","args":{}}).to_string()))
                .await.unwrap();
        }
        timeout(Duration::from_secs(2), async {
            while started.load(Ordering::SeqCst) != 32 { tokio::task::yield_now().await; }
        }).await.unwrap();
        tx.send(Incoming::Text(json!({"id":32,"cmd":"wait","args":{}}).to_string()))
            .await.unwrap();
        assert_eq!(timeout(Duration::from_secs(2), replies.recv()).await.unwrap().unwrap(),
            json!({"id":32,"err":"Demasiadas órdenes a la vez"}));
        drop(tx);
        timeout(Duration::from_secs(2), task).await.unwrap().unwrap();
        timeout(Duration::from_secs(2), async {
            while dropped.load(Ordering::SeqCst) != 32 { tokio::task::yield_now().await; }
        }).await.unwrap();
    }

    #[tokio::test]
    async fn panic_is_answered_and_later_commands_continue() {
        let (tx, rx) = mpsc::channel(4);
        let (answer, mut replies) = answers();
        let dispatch: Dispatch = Arc::new(|cmd, _| Box::pin(async move {
            if cmd == "panic" { panic!("private panic"); }
            Ok(json!("ok"))
        }));
        let task = tokio::spawn(command_loop(rx, answer, dispatch));
        tx.send(Incoming::Text(json!({"id":1,"cmd":"panic","args":{}}).to_string()))
            .await.unwrap();
        let reply = timeout(Duration::from_secs(2), replies.recv()).await.unwrap().unwrap();
        assert_eq!(reply["id"], 1);
        assert!(reply["err"].is_string());
        assert!(!reply.to_string().contains("private panic"));
        tx.send(Incoming::Text(json!({"id":2,"cmd":"ok","args":{}}).to_string()))
            .await.unwrap();
        assert_eq!(timeout(Duration::from_secs(2), replies.recv()).await.unwrap().unwrap(),
            json!({"id":2,"ok":"ok"}));
        drop(tx);
        task.await.unwrap();
    }

    #[tokio::test]
    async fn closing_during_mutation_releases_session() {
        use crate::conversations::{ConversationClient, ConversationFuture, OwnedSession};
        struct Host;
        impl crate::host::Host for Host {
            fn emit(&self, _: &str, _: Value) {}
            fn emit_to(&self, _: &str, _: &str, _: Value) {}
        }
        struct Client {
            started: Arc<tokio::sync::Notify>,
            resync: Arc<tokio::sync::Notify>,
        }
        impl ConversationClient for Client {
            fn change(&self, _: Option<String>) -> ConversationFuture<'_> {
                Box::pin(async move {
                    self.started.notify_one();
                    std::future::pending().await
                })
            }
            fn history(&self) -> ConversationFuture<'_> {
                Box::pin(async move {
                    self.resync.notify_one();
                    std::future::pending().await
                })
            }
        }
        let state = Arc::new(crate::host::Bridge::default());
        let session = Arc::new(OwnedSession {
            state: state.clone(), host: Arc::new(Host), runtime: tokio::runtime::Handle::current(),
        });
        let weak = Arc::downgrade(&session);
        let started = Arc::new(tokio::sync::Notify::new());
        let resync = Arc::new(tokio::sync::Notify::new());
        let client = Arc::new(Client { started: started.clone(), resync: resync.clone() });
        let close = SessionClose(session.clone());
        let dispatch: Dispatch = Arc::new(move |_, _| {
            let session = session.clone();
            let client = client.clone();
            Box::pin(async move {
                crate::conversations::conversation_mutation(session, client, None).await
            })
        });
        let (tx, rx) = mpsc::channel(1);
        let (answer, _replies) = answers();
        let task = tokio::spawn(command_loop(rx, answer, dispatch));
        tx.send(Incoming::Text(json!({"id":1,"cmd":"new","args":{}}).to_string()))
            .await.unwrap();
        timeout(Duration::from_secs(2), started.notified()).await.unwrap();
        drop(tx);
        timeout(Duration::from_secs(2), task).await.unwrap().unwrap();
        timeout(Duration::from_secs(2), resync.notified()).await.unwrap();
        drop(close);
        timeout(Duration::from_secs(2), async {
            while weak.upgrade().is_some() { tokio::task::yield_now().await; }
        }).await.expect("resync task retains the closed session");
        assert!(state.client.lock().unwrap().is_none());
    }

    #[tokio::test]
    async fn closing_aborts_chat_and_rejects_late_background_work() {
        use crate::conversations::OwnedSession;
        use crate::session_commands::{ChatClient, ChatFuture, CancelFuture};
        use nova_control_core::{ChatEvent, ChatReply};
        struct Host;
        impl crate::host::Host for Host {
            fn emit(&self, _: &str, _: Value) {}
            fn emit_to(&self, _: &str, _: &str, _: Value) {}
        }
        struct Client(Mutex<Option<mpsc::UnboundedReceiver<ChatReply>>>);
        impl ChatClient for Client {
            fn ask(&self, _: String, _: Vec<String>) -> ChatFuture<'_> {
                let rx = self.0.lock().unwrap().take().unwrap();
                Box::pin(async move { rx })
            }
            fn cancel(&self, _: u64) -> CancelFuture<'_> { Box::pin(async {}) }
        }
        let state = Arc::new(crate::host::Bridge::default());
        let session = Arc::new(OwnedSession {
            state: state.clone(), host: Arc::new(Host), runtime: tokio::runtime::Handle::current(),
        });
        let weak = Arc::downgrade(&session);
        let (tx, rx) = mpsc::unbounded_channel();
        tx.send(ChatReply { turn_id: None, event: ChatEvent::Delta { text: "a".into() } })
            .unwrap();
        let client = Arc::new(Client(Mutex::new(Some(rx))));
        crate::session_commands::chat_send(session.clone(), client, "hi".into(), None)
            .await.unwrap();
        let close = SessionClose(session.clone());
        drop(close);
        let ran = Arc::new(AtomicUsize::new(0));
        let flag = ran.clone();
        session.spawn_background(async move { flag.fetch_add(1, Ordering::SeqCst); });
        drop(session);
        timeout(Duration::from_secs(2), async {
            while weak.upgrade().is_some() { tokio::task::yield_now().await; }
        }).await.expect("chat task retains the closed session");
        assert!(state.client.lock().unwrap().is_none());
        assert_eq!(ran.load(Ordering::SeqCst), 0);
        assert!(tx.is_closed());
    }

    #[test]
    fn closure_types_are_send_and_sync() {
        fn check<T: Send + Sync>() {}
        check::<Dispatch>();
        check::<Answer>();
        let _: Mutex<()> = Mutex::new(());
    }
}
