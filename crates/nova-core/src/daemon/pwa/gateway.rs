use std::{collections::HashMap, path::{Path, PathBuf},
    sync::{Arc, Mutex, Weak, atomic::{AtomicBool, AtomicU64, Ordering}}, time::{Duration, Instant}};
use tokio::{sync::{mpsc, watch}, task::JoinHandle};
use nova_control_bridge::{browser_session, host::{Bridge, Host, HostKind, PushRequest}};
use nova_control_core::{ClientConfig, ControlClient, DeviceInfo};

use crate::{services::{pwa_auth::{Code, CodeError, Codes}, pwa_device::Devices}, storage::Store};
use super::door::{Backend, Channel, Frame, PairRefusal, Session};

pub(crate) type Revoke = Arc<dyn Fn(&str) -> bool + Send + Sync>;
pub(crate) type Linked = Arc<dyn Fn(&str, &str) + Send + Sync>;

struct Live {
    id: u64,
    stop: watch::Sender<bool>,
    closed: watch::Sender<bool>,
    task: JoinHandle<()>,
    state: Arc<Bridge>,
    host: Arc<BrowserHost>,
}

type LiveMap = Arc<tokio::sync::Mutex<HashMap<String, Live>>>;

struct PairGuard {
    node: Option<String>,
    token: String,
    name: Option<String>,
    revoke: Revoke,
    devices: Arc<Devices>,
}
impl Drop for PairGuard {
    fn drop(&mut self) {
        let Some(node) = self.node.take() else { return };
        let revoke = self.revoke.clone();
        let devices = self.devices.clone();
        tokio::spawn(async move {
            let id = node.clone();
            if tokio::task::spawn_blocking(move || revoke(&id)).await.unwrap_or(false) {
                cleanup(devices, node).await;
            } else {
                eprintln!("pwa gateway: abandoned device revocation failed");
            }
        });
    }
}

async fn cleanup(devices: Arc<Devices>, node: String) {
    let result = tokio::task::spawn_blocking(move || {
        let identity = devices.remove(&node);
        let files = devices.remove_files(&node);
        if identity.is_err() || files.is_err() { Err(()) } else { Ok(()) }
    }).await;
    if !matches!(result, Ok(Ok(()))) { eprintln!("pwa gateway: device cleanup failed"); }
}

async fn end(mut live: Live) {
    live.stop.send_replace(true);
    if tokio::time::timeout(Duration::from_secs(5), &mut live.task).await.is_err() {
        live.task.abort();
        let _ = live.task.await;
    }
}

struct BrowserHost {
    state_dir: PathBuf,
    files_dir: PathBuf,
    core_dir: PathBuf,
    node: String,
    shared: crate::daemon::serve::Shared,
    out: mpsc::Sender<Frame>,
    full: watch::Sender<bool>,
}
impl Host for BrowserHost {
    fn emit(&self, event: &str, payload: serde_json::Value) {
        let text = serde_json::json!({"event": event, "payload": payload}).to_string();
        if self.out.try_send(Frame::Text(text)).is_err() { self.full.send_replace(true); }
    }
    fn emit_to(&self, target: &str, event: &str, payload: serde_json::Value) {
        if target == "main" { self.emit(event, payload); }
    }
    fn kind(&self) -> HostKind { HostKind::Browser }
    fn push(&self, request: PushRequest)
        -> nova_control_bridge::host::BoxFuture<'static, Result<serde_json::Value, String>> {
        let shared = self.shared.clone();
        let dir = self.core_dir.clone();
        let node = self.node.clone();
        Box::pin(async move {
            use crate::services::webpush::{self, SubscribeError};
            let result = tokio::task::spawn_blocking(move || match request {
                PushRequest::Key => webpush::supervisor::public_key(&dir)
                    .map(serde_json::Value::String).map_err(|_| webpush::unavailable("key")),
                PushRequest::Subscribe(value) => webpush::subscribe(&shared, &dir, &node, &value,
                    crate::daemon::serve::now()).map(|()| serde_json::Value::Null),
                PushRequest::Unsubscribe => webpush::unsubscribe(&shared, &node)
                    .map(|()| serde_json::Value::Null),
            }).await.unwrap_or_else(|_| Err(webpush::unavailable("store")));
            result.map_err(|error| match error {
                SubscribeError::Invalid => "Los datos de los avisos no son válidos.".into(),
                SubscribeError::Unavailable => "Los avisos no están disponibles ahora.".into(),
            })
        })
    }
    fn audio(&self, frame: nova_control_bridge::browser_voice::BrowserAudio) {
        let bytes = nova_control_bridge::browser_voice::encode(&frame);
        if self.out.try_send(Frame::Binary(bytes.into())).is_err() { self.full.send_replace(true); }
    }
    fn state_dir(&self) -> Result<PathBuf, String> { Ok(self.state_dir.clone()) }
    fn files_dir(&self) -> Result<PathBuf, String> { Ok(self.files_dir.clone()) }
    fn random(&self) -> Result<[u8; 16], String> {
        let mut bytes = [0; 16];
        getrandom::fill(&mut bytes).map_err(|error| error.to_string())?;
        Ok(bytes)
    }
}

async fn wait_true(receiver: &mut watch::Receiver<bool>) {
    while !*receiver.borrow_and_update() {
        if receiver.changed().await.is_err() { return; }
    }
}

/// Pairing state for the browser gateway. It is not connected to the listener yet.
pub(crate) struct Gateway {
    devices: Arc<Devices>,
    store: Arc<Mutex<Store>>,
    codes: Codes,
    presented: Arc<Mutex<Vec<u8>>>,
    core_addrs: Vec<String>,
    revoke: Revoke,
    linked: Linked,
    shared: crate::daemon::serve::Shared,
    state_dir: PathBuf,
    live: LiveMap,
    locks: Mutex<HashMap<String, Weak<tokio::sync::Mutex<()>>>>,
    stopped: AtomicBool,
    next_id: AtomicU64,
    #[cfg(test)]
    check_errors: Arc<std::sync::atomic::AtomicUsize>,
}

impl Gateway {
    pub(crate) fn new(state_dir: &Path, presented: Arc<Mutex<Vec<u8>>>, core_addrs: Vec<String>,
        revoke: Revoke, linked: Linked, shared: crate::daemon::serve::Shared)
        -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        Ok(Self {
            devices: Arc::new(Devices::new(state_dir)?),
            store: Arc::new(Mutex::new(Store::open(state_dir.join("core.db"))?)),
            codes: Codes::default(), presented, core_addrs, revoke, linked, shared,
            state_dir: state_dir.to_path_buf(),
            live: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
            locks: Mutex::new(HashMap::new()), stopped: AtomicBool::new(false),
            next_id: AtomicU64::new(0),
            #[cfg(test)]
            check_errors: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        })
    }

    pub(crate) fn sweep(&self) { self.devices.sweep(&self.store); }

    pub(crate) fn new_code(&self) -> Result<Code, getrandom::Error> {
        self.codes.create(Instant::now())
    }

    pub(crate) fn cancel_code(&self) { self.codes.cancel(); }

    pub(crate) fn code_remaining(&self) -> Option<Duration> {
        self.codes.status(Instant::now())
    }

    fn node_lock(&self, node: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self.locks.lock().unwrap_or_else(|error| error.into_inner());
        locks.retain(|_, lock| lock.strong_count() != 0);
        if let Some(lock) = locks.get(node).and_then(Weak::upgrade) { return lock; }
        let lock = Arc::new(tokio::sync::Mutex::new(()));
        locks.insert(node.to_owned(), Arc::downgrade(&lock));
        lock
    }

    pub(crate) async fn open(&self, node: &str) -> Result<Channel, ()> {
        if !crate::services::pwa_device::valid_id(node) { return Err(()); }
        let lock = self.node_lock(node);
        let _guard = lock.lock().await;
        if self.stopped.load(Ordering::Acquire) { return Err(()); }
        {
            let store = self.store.lock().map_err(|_| ())?;
            let node = store.get_node(node).map_err(|_| ())?;
            if node.role != crate::storage::Role::Control
                || node.status == crate::storage::NodeStatus::Revoked { return Err(()); }
        }
        let old = { self.live.lock().await.remove(node) };
        if let Some(old) = old { end(old).await; }
        let root = crate::brain_fs::BrainRoot::open(&self.state_dir).map_err(|_| ())?;
        let _files = root.private_dir(&PathBuf::from("pwa/files").join(node)).map_err(|_| ())?;
        let files = self.state_dir.join("pwa/files").join(node);
        let dir = self.state_dir.join("pwa/devices").join(node);
        let client = ControlClient::connect_with_config(&dir, ClientConfig {
            alternative: None, files_dir: Some(files.clone()),
            device: Some(DeviceInfo { os: "ios".into(), user: "pwa".into() }),
        }).await.map_err(|_| ())?;
        let (to_gateway, mut from_page) = mpsc::channel(64);
        let (out, from_gateway) = mpsc::channel(1024);
        let (closed_tx, closed) = watch::channel(false);
        let (stop, mut stopped) = watch::channel(false);
        let (full, mut is_full) = watch::channel(false);
        let host = Arc::new(BrowserHost {
            state_dir: self.state_dir.join("pwa/devices").join(node), files_dir: files,
            core_dir: self.state_dir.clone(), node: node.to_owned(), shared: self.shared.clone(),
            out: out.clone(), full: full.clone(),
        });
        let state = Arc::new(Bridge::default());
        let task_state = state.clone();
        let task_host = host.clone();
        let store = self.store.clone();
        let node_id = node.to_owned();
        let devices = self.devices.clone();
        let sessions = self.live.clone();
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let mut live = self.live.lock().await;
        if self.stopped.load(Ordering::Acquire) { return Err(()); }
        {
            let store = self.store.lock().map_err(|_| ())?;
            if store.get_node(node).map_err(|_| ())?.status == crate::storage::NodeStatus::Revoked {
                return Err(());
            }
        }
        let closed_signal = closed_tx.clone();
        #[cfg(test)]
        let check_errors = self.check_errors.clone();
        let task = tokio::spawn(async move {
          let revoked = {
            let (commands, incoming) = mpsc::channel(64);
            let answer = move |text| {
                if out.try_send(Frame::Text(text)).is_err() { full.send_replace(true); }
            };
            let (abort, abort_rx) = watch::channel(false);
            let session = browser_session::run(task_state, Arc::new(client), task_host,
                incoming, answer, abort_rx);
            tokio::pin!(session);
            let mut check = tokio::time::interval(Duration::from_millis(500));
            let mut finished = false;
            let mut failures = 0;
            let mut pending = None;
            let revoked = loop {
                tokio::select! {
                    biased;
                    _ = wait_true(&mut stopped) => {
                        abort.send_replace(true);
                        break *closed_tx.borrow();
                    }
                    _ = wait_true(&mut is_full) => break false,
                    _ = check.tick() => {
                        let status = store.lock().ok()
                            .and_then(|store| store.get_node(&node_id).ok());
                        #[cfg(test)]
                        let status = if check_errors.try_update(Ordering::SeqCst,
                            Ordering::SeqCst, |n| n.checked_sub(1)).is_ok() {
                            None
                        } else { status };
                        match status {
                            Some(node) if node.status == crate::storage::NodeStatus::Revoked => {
                                abort.send_replace(true);
                                closed_tx.send_replace(true);
                                break true;
                            }
                            None => {
                                failures += 1;
                                if failures >= 3 {
                                    eprintln!("pwa gateway: revocation checks failed");
                                    abort.send_replace(true);
                                    break false;
                                }
                            }
                            _ => failures = 0,
                        }
                    }
                    _ = &mut session => { finished = true; break false; },
                    permit = commands.reserve(), if pending.is_some() => {
                        match permit {
                            Ok(permit) => permit.send(pending.take().expect("pending frame")),
                            Err(_) => break false,
                        }
                    }
                    frame = from_page.recv(), if pending.is_none() => match frame {
                        Some(Frame::Text(text)) => {
                            pending = Some(browser_session::Incoming::Text(text));
                        }
                        Some(Frame::Binary(bytes)) => {
                            pending = Some(browser_session::Incoming::Binary(bytes.to_vec()));
                        }
                        None => break false,
                    }
                }
            };
            drop(commands);
            if !finished { let _ = tokio::time::timeout(Duration::from_secs(2), &mut session).await; }
            revoked
          };
          if revoked { cleanup(devices, node_id.clone()).await; }
          let mut sessions = sessions.lock().await;
          if sessions.get(&node_id).is_some_and(|entry| entry.id == id) {
              sessions.remove(&node_id);
          }
        });
        live.insert(node.to_owned(), Live { id, stop, closed: closed_signal, task, state, host });
        Ok(Channel { to_gateway, from_gateway, closed })
    }

    pub(crate) async fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
        let entries = std::mem::take(&mut *self.live.lock().await);
        for entry in entries.values() { entry.stop.send_replace(true); }
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        for (_, mut entry) in entries {
            if tokio::time::timeout_at(deadline, &mut entry.task).await.is_err() {
                entry.task.abort();
                let _ = entry.task.await;
            }
        }
    }

    pub(crate) async fn pair(&self, code: &str, name: &str) -> Result<String, PairRefusal> {
        self.codes.take(code, Instant::now()).map_err(|error| match error {
            CodeError::NoCode => PairRefusal::NoCode,
            CodeError::Expired => PairRefusal::Expired,
            CodeError::Wrong => PairRefusal::WrongCode,
            CodeError::TooMany => PairRefusal::TooMany,
        })?;
        let devices = self.devices.clone();
        let store = self.store.clone();
        let presented = self.presented.lock().map_err(|_| PairRefusal::Busy)?.clone();
        let addrs = self.core_addrs.clone();
        let name = name.to_owned();
        let revoke = self.revoke.clone();
        let (sender, receiver) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let worker_devices = devices.clone();
            let result = tokio::task::spawn_blocking(move || {
                let paired = worker_devices.pair(&store, &presented, &addrs, &name,
                    crate::daemon::serve::now()).map_err(|_| PairRefusal::Busy)?;
                let stored_name = store.lock().ok().and_then(|store|
                    store.get_node(&paired.node_id).ok().map(|node| node.display_name));
                Ok((paired, stored_name))
            }).await.unwrap_or(Err(PairRefusal::Busy));
            let result = result.map(|(paired, name)| PairGuard {
                node: Some(paired.node_id), token: paired.session.to_string(),
                name, revoke, devices,
            });
            let _ = sender.send(result);
        });
        let mut paired = receiver.await.map_err(|_| PairRefusal::Busy)??;
        let node = paired.node.as_ref().expect("paired node").clone();
        if let Some(name) = paired.name.take() {
            let lock = self.node_lock(&node).lock_owned().await;
            let linked = self.linked.clone();
            paired.node.take();
            tokio::spawn(async move {
                let _lock = lock;
                if tokio::task::spawn_blocking(move || linked(&node, &name)).await.is_err() {
                    eprintln!("pwa: could not record linked-device notice");
                }
            });
        } else {
            eprintln!("pwa: could not record linked-device notice");
            paired.node.take();
        }
        Ok(std::mem::take(&mut paired.token))
    }
}

impl Backend for Gateway {
    fn pair<'a>(&'a self, code: &'a str, name: &'a str)
        -> futures_util::future::BoxFuture<'a, Result<String, PairRefusal>> {
        Box::pin(Gateway::pair(self, code, name))
    }
    fn resolve<'a>(&'a self, token: &'a str)
        -> futures_util::future::BoxFuture<'a, Result<Option<Session>, ()>> {
        Box::pin(async move {
            let store = self.store.clone();
            let token = token.to_owned();
            let result = tokio::task::spawn_blocking(move || {
                let store = store.lock().map_err(|_| ())?;
                crate::services::pwa_auth::resolve(&store, &token, crate::daemon::serve::now())
                    .map_err(|_| ())
            }).await;
            match result {
                Ok(Ok(session)) => Ok(session.map(|session| Session {
                    node_id: session.node_id, renewed: session.renewed,
                })),
                _ => { eprintln!("pwa gateway: session lookup failed"); Err(()) }
            }
        })
    }
    fn open<'a>(&'a self, node: &'a str)
        -> futures_util::future::BoxFuture<'a, Result<Channel, ()>> {
        Box::pin(Gateway::open(self, node))
    }
    fn file<'a>(&'a self, node: &'a str, id: &'a str)
        -> futures_util::future::BoxFuture<'a, Option<super::door::FileBody>> {
        Box::pin(async move {
            let (session, state, host) = {
                let live = self.live.lock().await;
                let live = live.get(node)?;
                (live.id, live.state.clone(), live.host.clone())
            };
            let id = id.to_owned();
            let opened = tokio::task::spawn_blocking(move || {
                nova_control_bridge::browser_files::open_file(&state, &*host, &id)
            }).await.ok()??;
            if !self.live.lock().await.get(node).is_some_and(|live| live.id == session) {
                return None;
            }
            Some(super::door::FileBody { name: opened.name, mime: opened.mime,
                length: opened.length, reader: Box::new(tokio::fs::File::from_std(opened.file)) })
        })
    }
    fn leave<'a>(&'a self, node: &'a str)
        -> futures_util::future::BoxFuture<'a, Result<(), ()>> {
        Box::pin(async move {
            if !crate::services::pwa_device::valid_id(node) { return Err(()); }
            let lock = self.node_lock(node);
            let store = self.store.clone();
            let revoke = self.revoke.clone();
            let sessions = self.live.clone();
            let devices = self.devices.clone();
            let node = node.to_owned();
            tokio::spawn(async move {
                let _guard = lock.lock().await;
                let status = store.lock().ok().and_then(|store| store.get_node(&node).ok());
                let Some(status) = status else { return Err(()); };
                let revoked = if status.status == crate::storage::NodeStatus::Revoked {
                    true
                } else {
                    let id = node.clone();
                    tokio::task::spawn_blocking(move || revoke(&id)).await.unwrap_or(false)
                };
                if !revoked { eprintln!("pwa gateway: device revocation failed"); return Err(()); }
                let current = { sessions.lock().await.remove(&node) };
                if let Some(live) = current {
                    live.closed.send_replace(true);
                    end(live).await;
                }
                cleanup(devices, node).await;
                Ok(())
            }).await.map_err(|_| ())?
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::{init, server_cert, serve};
    use std::time::Duration;

    struct Fixture {
        _tmp: tempfile::TempDir,
        state: PathBuf,
        server: serve::ServeHandle,
        gateway: Arc<Gateway>,
        calls: Arc<Mutex<Vec<String>>>,
    }
    impl Fixture {
        async fn new() -> Self {
            let tmp = tempfile::tempdir().unwrap();
            let state = tmp.path().join("core");
            let now = chrono::Utc::now().timestamp();
            init::init(&state, &["127.0.0.1".into()], now).unwrap();
            let leaf = server_cert::load(&state).unwrap().der;
            let server = serve::start_with_server_cert_clock(
                serve::Config { state_dir: state.clone(), listen: "127.0.0.1:0".parse().unwrap() },
                Arc::new(move || now), Duration::from_secs(60),
            ).await.unwrap();
            let calls = Arc::new(Mutex::new(Vec::new()));
            let recorded = calls.clone();
            let path = state.join("core.db");
            let revoke: Revoke = Arc::new(move |node| {
                recorded.lock().unwrap().push(node.to_owned());
                let store = Store::open(&path).unwrap();
                store.set_node_status(node, crate::storage::NodeStatus::Revoked).is_ok()
            });
            let gateway = Arc::new(Gateway::new(&state, Arc::new(Mutex::new(leaf)),
                vec![server.local_addr.to_string()], revoke, Arc::new(|_, _| {}),
                server.shared.clone()).unwrap());
            Self { _tmp: tmp, state, server, gateway, calls }
        }
        async fn pair(&self) -> (String, String) {
            let code = self.gateway.new_code().unwrap().to_string();
            let token = Backend::pair(&*self.gateway, &code, "phone").await.unwrap();
            let id = Backend::resolve(&*self.gateway, &token).await.unwrap().unwrap().node_id;
            (id, token)
        }
        async fn finish(self) {
            self.gateway.stop().await;
            self.server.shutdown().await;
        }
    }
    #[tokio::test]
    async fn abandoned_pairing_revokes_late_device() {
        let fixture = Fixture::new().await;
        let code = fixture.gateway.new_code().unwrap().to_string();
        let (locked, acquired) = tokio::sync::oneshot::channel();
        let (release, wait) = std::sync::mpsc::channel();
        let store = fixture.gateway.store.clone();
        let locker = std::thread::spawn(move || {
            let _guard = store.lock().unwrap();
            locked.send(()).unwrap();
            wait.recv().unwrap();
        });
        acquired.await.unwrap();
        let gateway = fixture.gateway.clone();
        let pair = tokio::spawn(async move { gateway.pair(&code, "abandoned").await });
        tokio::time::sleep(Duration::from_millis(100)).await;
        pair.abort();
        release.send(()).unwrap();
        locker.join().unwrap();
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let store = Store::open(fixture.state.join("core.db")).unwrap();
                let nodes = store.list_nodes().unwrap();
                if let Some(node) = nodes.iter().find(|node| node.display_name == "abandoned") {
                    if node.status == crate::storage::NodeStatus::Revoked
                        && !fixture.state.join("pwa/devices").join(&node.id).exists() { break; }
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }).await.expect("late device not revoked and cleaned");
        fixture.finish().await;
    }

    async fn ready(channel: &mut Channel) {
        let frame = tokio::time::timeout(Duration::from_secs(3), channel.from_gateway.recv())
            .await.unwrap().unwrap();
        let Frame::Text(text) = frame else { panic!("expected text"); };
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["event"], "ready");
    }
    async fn ended(receiver: &mut watch::Receiver<bool>, revoked: bool) {
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if *receiver.borrow() { break; }
                if receiver.changed().await.is_err() { break; }
            }
        }).await.unwrap();
        assert_eq!(*receiver.borrow(), revoked);
    }
    async fn absent(gateway: &Gateway, node: &str) {
        tokio::time::timeout(Duration::from_secs(2), async {
            while gateway.live.lock().await.contains_key(node) { tokio::task::yield_now().await; }
        }).await.unwrap();
    }

    #[tokio::test]
    async fn host_subscription_rings_the_push_supervisor() {
        use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
        let fixture = Fixture::new().await;
        let (id, _) = fixture.pair().await;
        let mut channel = Backend::open(&*fixture.gateway, &id).await.unwrap();
        ready(&mut channel).await;
        let host = fixture.gateway.live.lock().await.get(&id).unwrap().host.clone();
        let bell = crate::services::webpush::supervisor::Bell::for_dir(&fixture.state);
        assert!(host.push(PushRequest::Key).await.unwrap().is_string());
        tokio::time::timeout(Duration::from_secs(2), bell.notified()).await.unwrap();
        let private = aws_lc_rs::agreement::PrivateKey::generate(&aws_lc_rs::agreement::ECDH_P256)
            .unwrap();
        let subscription = serde_json::json!({"endpoint":"https://web.push.apple.com/example",
            "keys":{"p256dh":URL_SAFE_NO_PAD.encode(private.compute_public_key().unwrap().as_ref()),
            "auth":URL_SAFE_NO_PAD.encode([7;16])}});
        assert_eq!(host.push(PushRequest::Subscribe(subscription)).await.unwrap(),
            serde_json::Value::Null);
        tokio::time::timeout(Duration::from_secs(2), bell.notified()).await.unwrap();
        drop(channel);
        fixture.finish().await;
    }

    #[tokio::test]
    async fn notice_store_failure_does_not_fail_pairing() {
        let mut fixture = Fixture::new().await;
        let shared = fixture.gateway.shared.clone();
        shared.lock().unwrap().0 = Store::open_read_only(fixture.state.join("core.db")).unwrap();
        let notice_shared = shared.clone();
        Arc::get_mut(&mut fixture.gateway).unwrap().linked = Arc::new(move |id, name| {
            serve::pwa_linked_notice(&notice_shared, id, name);
        });
        let (id, token) = fixture.pair().await;
        assert_eq!(Backend::resolve(&*fixture.gateway, &token).await.unwrap().unwrap().node_id, id);
        let lock = fixture.gateway.node_lock(&id);
        let _guard = lock.lock().await;
        assert!(shared.lock().unwrap().0.list_attention(true).unwrap().is_empty());
        drop(_guard);
        fixture.finish().await;
    }

    #[tokio::test]
    async fn transient_revocation_check_errors_are_tolerated() {
        let fixture = Fixture::new().await;
        let (id, _) = fixture.pair().await;
        let mut channel = Backend::open(&*fixture.gateway, &id).await.unwrap();
        ready(&mut channel).await;
        fixture.gateway.check_errors.store(1, Ordering::SeqCst);
        tokio::time::timeout(Duration::from_secs(2), async {
            while fixture.gateway.check_errors.load(Ordering::SeqCst) != 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.unwrap();
        tokio::time::sleep(Duration::from_millis(600)).await;
        assert!(fixture.gateway.live.lock().await.contains_key(&id));
        fixture.gateway.check_errors.store(3, Ordering::SeqCst);
        ended(&mut channel.closed, false).await;
        assert_eq!(fixture.gateway.check_errors.load(Ordering::SeqCst), 0);
        fixture.finish().await;
    }

    #[tokio::test]
    async fn host_audio_uses_binary_encoding_and_signals_full() {
        use nova_control_bridge::browser_voice::{encode, BrowserAudio};
        let (out, mut rx) = mpsc::channel(1);
        let (full, flag) = watch::channel(false);
        let fixture = Fixture::new().await;
        let host = BrowserHost { state_dir: PathBuf::new(), files_dir: PathBuf::new(),
            core_dir: PathBuf::new(), node: String::new(), shared: fixture.gateway.shared.clone(),
            out, full };
        let frame = BrowserAudio::Start { id: 42, rate: 16000 };
        host.audio(frame.clone());
        match rx.try_recv().expect("missing audio") {
            Frame::Binary(bytes) => assert_eq!(bytes.as_ref(), encode(&frame)),
            _ => panic!("expected binary audio"),
        }
        host.audio(frame.clone());
        host.audio(frame);
        assert!(*flag.borrow());
        fixture.finish().await;
    }

    #[tokio::test]
    async fn resolve_valid_invalid_and_after_leave() {
        let fixture = Fixture::new().await;
        let (id, token) = fixture.pair().await;
        assert_eq!(Backend::resolve(&*fixture.gateway, &token).await.unwrap().unwrap().node_id, id);
        assert!(Backend::resolve(&*fixture.gateway, "garbage").await.unwrap().is_none());
        Backend::leave(&*fixture.gateway, &id).await.unwrap();
        assert!(Backend::resolve(&*fixture.gateway, &token).await.unwrap().is_none());
        fixture.finish().await;
    }

    #[tokio::test]
    async fn leave_timeout_still_revokes_and_cleans_both_directories() {
        let mut fixture = Fixture::new().await;
        let (id, _) = fixture.pair().await;
        let mut channel = Backend::open(&*fixture.gateway, &id).await.unwrap();
        ready(&mut channel).await;
        drop(channel);
        absent(&fixture.gateway, &id).await;
        assert!(fixture.state.join("pwa/devices").join(&id).exists());
        assert!(fixture.state.join("pwa/files").join(&id).exists());
        let path = fixture.state.join("core.db");
        Arc::get_mut(&mut fixture.gateway).unwrap().revoke = Arc::new(move |node| {
            std::thread::sleep(Duration::from_secs(11));
            Store::open(&path).unwrap()
                .set_node_status(node, crate::storage::NodeStatus::Revoked).is_ok()
        });
        assert!(tokio::time::timeout(Duration::from_secs(10),
            Backend::leave(&*fixture.gateway, &id)).await.is_err());
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let status = Store::open(fixture.state.join("core.db")).unwrap()
                    .get_node(&id).unwrap().status;
                if status == crate::storage::NodeStatus::Revoked
                    && !fixture.state.join("pwa/devices").join(&id).exists()
                    && !fixture.state.join("pwa/files").join(&id).exists() { break; }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }).await.expect("late leave did not finish cleanup");
        fixture.finish().await;
    }

    #[tokio::test]
    async fn leave_revokes_and_removes_both_directories_once() {
        let fixture = Fixture::new().await;
        let (id, _) = fixture.pair().await;
        let mut channel = Backend::open(&*fixture.gateway, &id).await.unwrap();
        ready(&mut channel).await;
        Backend::leave(&*fixture.gateway, &id).await.unwrap();
        ended(&mut channel.closed, true).await;
        assert_eq!(fixture.gateway.store.lock().unwrap().get_node(&id).unwrap().status,
            crate::storage::NodeStatus::Revoked);
        assert!(!fixture.state.join("pwa/devices").join(&id).exists());
        assert!(!fixture.state.join("pwa/files").join(&id).exists());
        Backend::leave(&*fixture.gateway, &id).await.unwrap();
        assert_eq!(*fixture.calls.lock().unwrap(), vec![id]);
        fixture.finish().await;
    }

    #[tokio::test]
    async fn external_revocation_closes_and_cleans() {
        let fixture = Fixture::new().await;
        let (id, _) = fixture.pair().await;
        let mut channel = Backend::open(&*fixture.gateway, &id).await.unwrap();
        ready(&mut channel).await;
        fixture.gateway.store.lock().unwrap()
            .set_node_status(&id, crate::storage::NodeStatus::Revoked).unwrap();
        ended(&mut channel.closed, true).await;
        absent(&fixture.gateway, &id).await;
        assert!(!fixture.state.join("pwa/devices").join(&id).exists());
        assert!(!fixture.state.join("pwa/files").join(&id).exists());
        fixture.finish().await;
    }

    #[tokio::test]
    async fn page_close_releases_entry_and_can_reopen() {
        let fixture = Fixture::new().await;
        let (id, _) = fixture.pair().await;
        let mut channel = Backend::open(&*fixture.gateway, &id).await.unwrap();
        ready(&mut channel).await;
        drop(channel.to_gateway);
        ended(&mut channel.closed, false).await;
        absent(&fixture.gateway, &id).await;
        let mut next = Backend::open(&*fixture.gateway, &id).await.unwrap();
        ready(&mut next).await;
        fixture.finish().await;
    }

    #[tokio::test]
    async fn reopening_keeps_new_entry_and_ends_old_without_revocation() {
        let fixture = Fixture::new().await;
        let (id, _) = fixture.pair().await;
        let mut first = Backend::open(&*fixture.gateway, &id).await.unwrap();
        ready(&mut first).await;
        let mut second = Backend::open(&*fixture.gateway, &id).await.unwrap();
        ended(&mut first.closed, false).await;
        ready(&mut second).await;
        assert!(fixture.gateway.live.lock().await.contains_key(&id));
        fixture.finish().await;
    }

    #[tokio::test]
    async fn stop_ends_both_sessions_and_refuses_open() {
        let fixture = Fixture::new().await;
        let (a, _) = fixture.pair().await;
        let (b, _) = fixture.pair().await;
        let mut first = Backend::open(&*fixture.gateway, &a).await.unwrap();
        let mut second = Backend::open(&*fixture.gateway, &b).await.unwrap();
        ready(&mut first).await;
        ready(&mut second).await;
        tokio::time::timeout(Duration::from_secs(2), fixture.gateway.stop()).await.unwrap();
        ended(&mut first.closed, false).await;
        ended(&mut second.closed, false).await;
        assert!(Backend::open(&*fixture.gateway, &a).await.is_err());
        fixture.finish().await;
    }

    #[tokio::test]
    async fn cleanup_never_follows_a_symlinked_files_directory() {
        use std::os::unix::fs::symlink;
        let fixture = Fixture::new().await;
        let (id, _) = fixture.pair().await;
        let parent = fixture.state.join("pwa/files");
        std::fs::create_dir_all(&parent).unwrap();
        let outside = fixture.state.join("outside");
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join("keep"), b"safe").unwrap();
        symlink(&outside, parent.join(&id)).unwrap();
        Backend::leave(&*fixture.gateway, &id).await.unwrap();
        assert_eq!(std::fs::read(outside.join("keep")).unwrap(), b"safe");
        fixture.finish().await;
    }

    #[tokio::test]
    async fn open_real_device_sends_ready_snapshot() {
        let tmp = tempfile::tempdir().unwrap();
        let state = tmp.path().join("core");
        let now = chrono::Utc::now().timestamp();
        init::init(&state, &["127.0.0.1".into()], now).unwrap();
        let leaf = server_cert::load(&state).unwrap().der;
        let server = serve::start_with_server_cert_clock(
            serve::Config { state_dir: state.clone(), listen: "127.0.0.1:0".parse().unwrap() },
            Arc::new(move || now), Duration::from_secs(60),
        ).await.unwrap();
        let gateway = Gateway::new(&state, Arc::new(Mutex::new(leaf)),
            vec![server.local_addr.to_string()], Arc::new(|_| false), Arc::new(|_, _| {}),
            server.shared.clone()).unwrap();
        let code = gateway.new_code().unwrap().to_string();
        let token = gateway.pair(&code, "phone").await.unwrap();
        let id = {
            let store = gateway.store.lock().unwrap();
            crate::services::pwa_auth::resolve(&store, &token, now).unwrap().unwrap().node_id
        };
        let mut channel = gateway.open(&id).await.unwrap();
        let Some(Frame::Text(text)) = tokio::time::timeout(Duration::from_secs(3),
            channel.from_gateway.recv()).await.unwrap() else { panic!("missing ready"); };
        let ready: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(ready["event"], "ready");
        assert!(ready["payload"]["messages"].is_array());
        assert!(ready["payload"].get("transcript_version").is_some());
        drop(channel);
        server.shutdown().await;
    }

    #[tokio::test]
    async fn pair_code_creates_a_real_device_and_session() {
        let tmp = tempfile::tempdir().unwrap();
        let state = tmp.path().join("core");
        let now = chrono::Utc::now().timestamp();
        init::init(&state, &["127.0.0.1".into()], now).unwrap();
        let leaf = server_cert::load(&state).unwrap().der;
        let server = serve::start_with_server_cert_clock(
            serve::Config { state_dir: state.clone(), listen: "127.0.0.1:0".parse().unwrap() },
            Arc::new(move || now), Duration::from_secs(60),
        ).await.unwrap();
        let gateway = Gateway::new(&state, Arc::new(Mutex::new(leaf)),
            vec![server.local_addr.to_string()], Arc::new(|_| false), Arc::new(|_, _| {}),
            server.shared.clone()).unwrap();
        assert_eq!(gateway.pair("bad", "phone").await, Err(PairRefusal::NoCode));
        let code = gateway.new_code().unwrap().to_string();
        assert_eq!(gateway.pair("bad", "phone").await, Err(PairRefusal::WrongCode));
        let token = gateway.pair(&code, "phone").await.unwrap();
        assert!(Backend::resolve(&gateway, "garbage").await.unwrap().is_none());
        let resolved = Backend::resolve(&gateway, &token).await.unwrap().expect("valid session");
        assert_eq!(gateway.pair(&code, "phone").await, Err(PairRefusal::NoCode));
        let store = gateway.store.lock().unwrap();
        let session = crate::services::pwa_auth::resolve(&store, &token, now).unwrap().unwrap();
        let node = store.get_node(&session.node_id).unwrap();
        assert_eq!(resolved.node_id, session.node_id);
        assert!(!resolved.renewed);
        assert_eq!(node.role, crate::storage::Role::Control);
        assert_eq!(node.display_name, "phone");
        assert!(state.join("pwa/devices").join(&session.node_id).is_dir());
        drop(store);
        server.shutdown().await;
    }
}
