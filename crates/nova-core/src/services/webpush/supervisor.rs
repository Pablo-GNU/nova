use crate::{daemon::serve::Shared, services::notice_engine, storage::Store};
use std::{collections::{HashMap, HashSet}, path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock, Weak}, time::Duration};
use tokio::{sync::{mpsc, watch, Notify}, task::JoinHandle, time::Instant};
use super::{notify::PushDestination, Connector, Vapid};

static BELLS: OnceLock<Mutex<HashMap<PathBuf, Weak<Notify>>>> = OnceLock::new();

#[derive(Clone)]
pub(crate) struct Bell(Arc<Notify>);

impl Bell {
    pub(crate) fn for_dir(dir: &Path) -> Self {
        let mut bells = BELLS.get_or_init(|| Mutex::new(HashMap::new()))
            .lock().unwrap_or_else(|e| e.into_inner());
        bells.retain(|_, bell| bell.strong_count() > 0);
        let bell = bells.get(dir).and_then(Weak::upgrade).unwrap_or_else(|| {
            let bell = Arc::new(Notify::new());
            bells.insert(dir.to_owned(), Arc::downgrade(&bell));
            bell
        });
        Self(bell)
    }
    pub(super) fn ring(&self) { self.0.notify_one(); }
    #[cfg(test)]
    pub(crate) async fn notified(&self) { self.0.notified().await; }
    pub(super) fn ring_all() {
        let mut bells = BELLS.get_or_init(|| Mutex::new(HashMap::new()))
            .lock().unwrap_or_else(|e| e.into_inner());
        bells.retain(|_, bell| {
            if let Some(bell) = bell.upgrade() { bell.notify_one(); true } else { false }
        });
    }
}

#[cfg(unix)]
fn vapid(state_dir: &Path) -> Result<Vapid, String> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    let dir = state_dir.join("pwa");
    match std::fs::DirBuilder::new().mode(0o700).create(&dir) {
        Ok(()) => (),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => (),
        Err(error) => return Err(error.to_string()),
    }
    let meta = std::fs::symlink_metadata(&dir).map_err(|error| error.to_string())?;
    if !meta.is_dir() || meta.permissions().mode() & 0o7777 != 0o700 {
        return Err("unsafe PWA directory".into());
    }
    Vapid::load_or_create(&dir.join("vapid.key")).map_err(|error| error.to_string())
}

#[cfg(not(unix))]
fn vapid(_: &Path) -> Result<Vapid, String> { Err("unsupported platform".into()) }

pub(crate) fn public_key(state_dir: &Path) -> Result<String, String> {
    let key = vapid(state_dir)?.public_key;
    Bell::for_dir(state_dir).ring();
    Ok(key)
}

struct Engine {
    stop: watch::Sender<bool>,
    task: JoinHandle<()>,
    restart: Option<Instant>,
    generation: u64,
}

pub(super) fn cleanup(store: &Store, node_id: &str) -> crate::storage::Result<()> {
    let prefix = format!("webpush.{node_id}.");
    store.guard_write()?;
    let protected: Vec<_> = store.push_subscriptions()?.into_iter().map(|(id, _, _)| id)
        .filter(|id| id.starts_with(&format!("{node_id}.")))
        .map(|id| format!("webpush.{id}.")).collect();
    let mut statement = store.conn.prepare(
        "SELECT key FROM settings WHERE substr(key,1,?1)=?2")?;
    let keys = statement.query_map(rusqlite::params![prefix.chars().count(), prefix],
        |row| row.get::<_, String>(0))?.collect::<Result<Vec<_>, _>>()?;
    for key in keys {
        if !protected.iter().any(|other| key.starts_with(other)) {
            store.conn.execute("DELETE FROM settings WHERE key=?1", [key])?;
        }
    }
    Ok(())
}

fn cleanup_orphans(store: &Store, active: &HashSet<String>) -> crate::storage::Result<()> {
    let mut statement = store.conn.prepare("SELECT key FROM settings WHERE key LIKE 'webpush.%'")?;
    let keys = statement.query_map([], |row| row.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    let mut nodes = HashSet::new();
    for key in keys {
        let Some(rest) = key.strip_prefix("webpush.") else { continue };
        let node = rest.strip_suffix(".since")
            .or_else(|| rest.rsplit_once(".sent.").map(|(node, _)| node))
            .or_else(|| rest.rsplit_once(".held.").map(|(node, _)| node))
            .or_else(|| {
                if active.iter().any(|id| rest.starts_with(&format!("{id}."))) { None }
                else { rest.rsplit_once('.').map(|(node, _)| node) }
            });
        if let Some(node) = node {
            if !active.contains(node) { nodes.insert(node.to_owned()); }
        }
    }
    for node in nodes { cleanup(store, &node)?; }
    Ok(())
}

#[derive(Default)]
struct ErrorLog(HashMap<&'static str, String>);
impl ErrorLog {
    fn error(&mut self, kind: &'static str, cause: String) {
        if self.0.get(kind) != Some(&cause) {
            eprintln!("web push: {kind}: {cause}");
            self.0.insert(kind, cause);
        }
    }
    fn success(&mut self, kind: &'static str) { self.0.remove(kind); }
}

#[cfg(test)]
struct TestHook {
    panic_once: Mutex<HashSet<String>>,
    started: tokio::sync::mpsc::UnboundedSender<String>,
    reads: std::sync::atomic::AtomicUsize,
}

pub(crate) async fn run(shared: Shared, state_dir: PathBuf, subject: String, bell: Bell,
    connector: Arc<Connector>, shutdown: watch::Receiver<bool>) {
    run_inner(shared, state_dir, subject, bell, connector, shutdown, Duration::from_secs(60),
        #[cfg(test)] None).await;
}

async fn run_inner(shared: Shared, state_dir: PathBuf, subject: String, bell: Bell,
    connector: Arc<Connector>, mut shutdown: watch::Receiver<bool>, restart_delay: Duration,
    #[cfg(test)] hook: Option<Arc<TestHook>>) {
    let mut engines: HashMap<String, Engine> = HashMap::new();
    let (finished_tx, mut finished_rx) = mpsc::unbounded_channel::<(String, u64)>();
    let mut generation = 0u64;
    let mut errors = ErrorLog::default();
    let mut key: Option<Arc<Vapid>> = None;
    let mut tick = tokio::time::interval(Duration::from_secs(60));
    tick.tick().await;
    loop {
        #[cfg(test)]
        if let Some(hook) = &hook {
            hook.reads.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        let rows = shared.lock().map_err(|_| "store lock poisoned".to_string())
            .and_then(|guard| guard.0.push_subscriptions().map_err(|e| e.to_string()));
        if let Ok(rows) = rows {
            errors.success("subscription read failed");
            let active: HashSet<_> = rows.iter().map(|(node, _, _)| node.clone()).collect();
            let removed: Vec<_> = engines.keys().filter(|id| !active.contains(*id))
                .cloned().collect();
            for id in removed {
                if let Some(engine) = engines.remove(&id) {
                    let _ = engine.stop.send(true);
                    let _ = engine.task.await;
                }
            }
            let orphan_result = shared.lock().map_err(|_| "store lock poisoned".to_string())
                .and_then(|guard| guard.0.transaction(|store| {
                    let current = store.push_subscriptions()?.into_iter()
                        .map(|(node, _, _)| node).collect();
                    cleanup_orphans(store, &current)
                }).map_err(|e| e.to_string()));
            match orphan_result {
                Ok(()) => errors.success("marker cleanup failed"),
                Err(error) => errors.error("marker cleanup failed", error),
            }
            if !rows.is_empty() {
                match vapid(&state_dir) {
                    Ok(value) => {
                        errors.success("VAPID key unavailable");
                        if key.as_ref().is_some_and(|old| old.public_key != value.public_key) {
                            for engine in engines.values() { let _ = engine.stop.send(true); }
                            for (_, engine) in engines.drain() { let _ = engine.task.await; }
                        }
                        key = Some(Arc::new(value));
                    }
                    Err(error) => {
                        for engine in engines.values() { let _ = engine.stop.send(true); }
                        for (_, engine) in engines.drain() { let _ = engine.task.await; }
                        key = None;
                        errors.error("VAPID key unavailable", error);
                    }
                }
            }
            let mut baseline_error = None;
            for (id, _, _) in rows {
                if let Some(engine) = engines.get(&id) {
                    let Some(restart) = engine.restart else { continue };
                    if Instant::now() < restart { continue; }
                    engines.remove(&id);
                }
                let Some(vapid) = key.clone() else { continue };
                let initialized = shared.lock().map_err(|_| "store lock poisoned".to_string())
                    .and_then(|guard| initialize(&guard.0, &id).map_err(|e| e.to_string()));
                if let Err(error) = initialized {
                    if baseline_error.is_none() { baseline_error = Some(error); }
                    continue;
                }
                let destination = Arc::new(PushDestination::new(id.clone(), state_dir.clone(),
                    vapid, subject.clone(), shared.clone(), connector.clone()));
                let (stop, receiver) = watch::channel(false);
                #[cfg(test)]
                let panic_now = hook.as_ref().is_some_and(|hook| {
                    let _ = hook.started.send(id.clone());
                    hook.panic_once.lock().unwrap().remove(&id)
                });
                let engine_shared = shared.clone();
                let inner = tokio::spawn(async move {
                    #[cfg(test)]
                    if panic_now { panic!("injected push engine panic"); }
                    notice_engine::run(engine_shared, destination, receiver).await;
                });
                generation = generation.wrapping_add(1);
                let current = generation;
                let completed_id = id.clone();
                let completed = finished_tx.clone();
                let task = tokio::spawn(async move {
                    let _ = inner.await;
                    let _ = completed.send((completed_id, current));
                });
                engines.insert(id, Engine { stop, task, restart: None, generation: current });
            }
            match baseline_error {
                Some(error) => errors.error("baseline failed", error),
                None => errors.success("baseline failed"),
            }
        } else if let Err(error) = rows {
            errors.error("subscription read failed", error);
            tokio::select! {
                _ = shutdown.changed() => break,
                _ = tokio::time::sleep(Duration::from_secs(5)) => (),
            }
            continue;
        }
        let next_restart = engines.values().filter_map(|engine| engine.restart).min()
            .unwrap_or_else(|| Instant::now() + Duration::from_secs(60));
        tokio::select! {
            _ = shutdown.changed() => break,
            _ = tick.tick() => (),
            _ = bell.0.notified() => (),
            Some((id, completed)) = finished_rx.recv() => {
                if let Some(engine) = engines.get_mut(&id) {
                    if engine.generation == completed {
                        engine.restart = Some(Instant::now() + restart_delay);
                    }
                }
            }
            _ = tokio::time::sleep_until(next_restart) => (),
        }
    }
    for engine in engines.values() { let _ = engine.stop.send(true); }
    for (_, engine) in engines { let _ = engine.task.await; }
}

pub(super) fn initialize(store: &Store, node_id: &str) -> crate::storage::Result<()> {
    let prefix = format!("webpush.{node_id}");
    let since = format!("{prefix}.since");
    store.transaction(|store| {
        if store.get_setting(&since)?.is_some() { return Ok(()); }
        for item in store.list_attention(true)? {
            if crate::services::attention::visible(&item.kind) {
                store.set_setting(&crate::services::notice_engine::event_key_for(&item, &prefix),
                    "1")?;
            }
        }
        store.set_setting(&since, "1")?;
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::Attention;

    fn item(session: &str) -> Attention {
        Attention { question: None, id: 0, node: "host".into(), session: session.into(), kind: "finished".into(),
            title: "title".into(), cwd: "/".into(), detail: Some("detail".into()),
            question_id: None, options: None, since: 10, created_at: 10, updated_at: 10,
            resolved_at: None, resolution: None }
    }

    #[tokio::test(start_paused = true)]
    async fn failed_store_read_waits_five_seconds_even_when_rung() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let db = Store::open_in_memory().unwrap();
        let shared = Arc::new(Mutex::new((db, HashMap::new(), HashMap::new(), HashSet::new(),
            Duration::from_secs(1), HashMap::new(), Duration::from_secs(1), HashMap::new(),
            tokio::sync::broadcast::channel(64).0, tokio::sync::mpsc::channel(256).0)));
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = shared.lock().unwrap();
            panic!("poison store lock for test");
        }));
        let dir = tempfile::tempdir().unwrap();
        let bell = Bell::for_dir(dir.path());
        let (stop, receiver) = watch::channel(false);
        let (started, _) = mpsc::unbounded_channel();
        let hook = Arc::new(TestHook { panic_once: Mutex::new(HashSet::new()), started,
            reads: AtomicUsize::new(0) });
        let task = tokio::spawn(run_inner(shared, dir.path().to_owned(), "https://example".into(),
            bell.clone(), Arc::new(Connector::new().unwrap()), receiver, Duration::ZERO,
            Some(hook.clone())));
        tokio::task::yield_now().await;
        assert_eq!(hook.reads.load(Ordering::Relaxed), 1);
        bell.ring();
        tokio::time::advance(Duration::from_secs(4)).await;
        tokio::task::yield_now().await;
        assert_eq!(hook.reads.load(Ordering::Relaxed), 1);
        tokio::time::advance(Duration::from_secs(1)).await;
        tokio::task::yield_now().await;
        assert_eq!(hook.reads.load(Ordering::Relaxed), 2);
        stop.send(true).unwrap();
        task.await.unwrap();
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn supervisor_wakes_for_subscriptions_and_cleans_gone_devices() {
        use aws_lc_rs::agreement;
        use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine};
        use http_body_util::{BodyExt, Full};
        use hyper::{body::Bytes, service::service_fn};
        use hyper_util::rt::TokioIo;
        use std::{collections::{HashMap, HashSet}, sync::Mutex, time::{SystemTime, UNIX_EPOCH}};
        use tokio::{net::TcpListener, sync::{mpsc, watch}};
        use tokio_rustls::{rustls, TlsAcceptor};
        use crate::services::webpush::PushStore;

        let dir = tempfile::tempdir().unwrap();
        let db = Store::open_in_memory().unwrap();
        for id in ["a", "b"] {
            db.conn.execute("INSERT INTO nodes(id,display_name,os,user,host,fingerprint,role,status,bound_at)
                VALUES(?1,?1,'ios','x','x',?1,'control','offline',1)", [id]).unwrap();
        }
        let shared = Arc::new(Mutex::new((db, HashMap::new(), HashMap::new(), HashSet::new(),
            Duration::from_secs(1), HashMap::new(), Duration::from_secs(1), HashMap::new(),
            tokio::sync::broadcast::channel(64).0, tokio::sync::mpsc::channel(256).0)));
        let rcgen::CertifiedKey { cert, signing_key } =
            rcgen::generate_simple_self_signed(vec!["web.push.apple.com".into()]).unwrap();
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut roots = rustls::RootCertStore::empty(); roots.add(cert.der().clone()).unwrap();
        let client = rustls::ClientConfig::builder_with_provider(provider.clone())
            .with_safe_default_protocol_versions().unwrap().with_root_certificates(roots)
            .with_no_client_auth();
        let tls = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions().unwrap().with_no_client_auth()
            .with_single_cert(vec![cert.der().clone()], signing_key.into()).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let connector = Arc::new(Connector { config: Arc::new(client),
            address: Some(listener.local_addr().unwrap()), timeout: Duration::from_secs(5),
            error: None });
        let statuses = Arc::new(Mutex::new(HashMap::from([("/a".to_string(), 503u16),
            ("/b".to_string(), 201u16), ("/old".to_string(), 410u16),
            ("/new".to_string(), 201u16)])));
        let (old_tx, old_rx) = tokio::sync::oneshot::channel();
        let old_gate = Arc::new(Mutex::new(Some(old_rx)));
        let (tx, mut rx) = mpsc::unbounded_channel();
        let responses = statuses.clone();
        let server = tokio::spawn(async move {
            let tls = Arc::new(tls);
            loop {
                let (socket, _) = listener.accept().await.unwrap();
                let tls = tls.clone(); let tx = tx.clone(); let statuses = responses.clone();
                let old_gate = old_gate.clone();
                tokio::spawn(async move {
                    let socket = TlsAcceptor::from(tls).accept(socket).await.unwrap();
                    let service = service_fn(move |request: hyper::Request<hyper::body::Incoming>| {
                        let path = request.uri().path().to_owned();
                        let status = statuses.lock().unwrap()[&path];
                        let gate = if path == "/old" { old_gate.lock().unwrap().take() }
                            else { None };
                        let tx = tx.clone();
                        async move {
                            let _ = request.into_body().collect().await.unwrap();
                            tx.send(path).unwrap();
                            if let Some(gate) = gate { gate.await.unwrap(); }
                            Ok::<_, std::convert::Infallible>(hyper::Response::builder().status(status)
                                .body(Full::new(Bytes::new())).unwrap())
                        }
                    });
                    let _ = hyper::server::conn::http1::Builder::new()
                        .serve_connection(TokioIo::new(socket), service).await;
                });
            }
        });
        let bell = Bell::for_dir(dir.path());
        let (stop, receiver) = watch::channel(false);
        let (started_tx, mut started_rx) = mpsc::unbounded_channel();
        let hook = Arc::new(TestHook { panic_once: Mutex::new(HashSet::from(["a".into()])),
            started: started_tx, reads: std::sync::atomic::AtomicUsize::new(0) });
        let task = tokio::spawn(run_inner(shared.clone(), dir.path().to_owned(),
            "mailto:a@b".into(), bell.clone(), connector.clone(), receiver,
            Duration::from_secs(3), Some(hook)));
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!dir.path().join("pwa").exists());
        assert!(tokio::time::timeout(Duration::from_millis(100), rx.recv()).await.is_err());
        let key = public_key(dir.path()).unwrap();
        let private = agreement::PrivateKey::generate(&agreement::ECDH_P256).unwrap();
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
        let mut first = item("first"); first.since = now; first.created_at = now;
        let mut second = item("second"); second.since = now; second.created_at = now;
        {
            let guard = shared.lock().unwrap();
            guard.0.upsert_attention(&first).unwrap(); guard.0.upsert_attention(&second).unwrap();
            for id in ["a", "b"] {
                let data = serde_json::json!({"endpoint": format!("https://web.push.apple.com/{id}"),
                    "keys": {"p256dh": B64.encode(private.compute_public_key().unwrap().as_ref()),
                        "auth": B64.encode([7;16])}});
                PushStore::new(&guard.0, dir.path()).set(id, &data, &key, now).unwrap();
            }
        }
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let ready = {
                    let guard = shared.lock().unwrap();
                    ["a", "b"].iter().all(|id| guard.0.get_setting(&format!(
                        "webpush.{id}.since")).unwrap().is_some())
                };
                if ready { break; }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.unwrap();
        assert!(tokio::time::timeout(Duration::from_millis(100), rx.recv()).await.is_err());
        let mut third = item("third"); third.since = now; third.created_at = now;
        let row = {
            let guard = shared.lock().unwrap();
            let row = guard.0.upsert_attention(&third).unwrap().0;
            crate::services::attention::broadcast_change(&guard.0, &guard.8, None, vec![]);
            row
        };
        let first = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await.unwrap().unwrap();
        assert_eq!(first, "/b", "healthy engine did not continue while a was restarting");
        let mut received = HashSet::from([first]);
        while received.len() < 2 {
            received.insert(tokio::time::timeout(Duration::from_secs(5), rx.recv())
                .await.unwrap().unwrap());
        }
        assert_eq!(received, HashSet::from(["/a".to_string(), "/b".to_string()]));
        let mut starts = Vec::new();
        while let Ok(id) = started_rx.try_recv() { starts.push(id); }
        assert_eq!(starts.iter().filter(|id| id.as_str() == "a").count(), 2);
        assert_eq!(starts.iter().filter(|id| id.as_str() == "b").count(), 1);
        let b_marker = format!("webpush.b.sent.{}.finished.s{}", row.id, row.since);
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if shared.lock().unwrap().0.get_setting(&b_marker).unwrap().is_some() { break; }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.unwrap();
        statuses.lock().unwrap().insert("/a".into(), 410);
        tokio::time::timeout(Duration::from_secs(4), async {
            loop {
                let gone = {
                    let guard = shared.lock().unwrap();
                    guard.0.push_subscriptions().unwrap().len() == 1
                        && guard.0.get_setting("webpush.a.since").unwrap().is_none()
                };
                if gone { break; }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.unwrap();
        stop.send(true).unwrap(); task.await.unwrap();
        let mut fourth = item("fourth"); fourth.since = now; fourth.created_at = now;
        let fourth = {
            let guard = shared.lock().unwrap(); guard.0.upsert_attention(&fourth).unwrap().0
        };
        let (stop, receiver) = watch::channel(false);
        let task = tokio::spawn(run(shared.clone(), dir.path().to_owned(), "mailto:a@b".into(),
            bell.clone(), connector.clone(), receiver));
        let mut saw_b = false;
        for _ in 0..3 {
            let path = tokio::time::timeout(Duration::from_secs(3), rx.recv())
                .await.unwrap().unwrap();
            if path == "/b" { saw_b = true; break; }
        }
        assert!(saw_b, "notice added during downtime was not delivered");
        let fourth_key = format!("webpush.b.sent.{}.finished.s{}", fourth.id, fourth.since);
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if shared.lock().unwrap().0.get_setting(&fourth_key).unwrap().is_some() { break; }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.unwrap();
        while rx.try_recv().is_ok() {}
        let subscription = |path: &str| serde_json::json!({"endpoint": format!(
            "https://web.push.apple.com/{path}"), "keys": {
                "p256dh": B64.encode(private.compute_public_key().unwrap().as_ref()),
                "auth": B64.encode([7;16])}});
        let notice = {
            let guard = shared.lock().unwrap();
            PushStore::new(&guard.0, dir.path()).set("b", &subscription("old"), &key, now).unwrap();
            let mut item = item("replacement"); item.since = now; item.created_at = now;
            let row = guard.0.upsert_attention(&item).unwrap().0;
            crate::services::attention::broadcast_change(&guard.0, &guard.8, None, vec![]);
            row
        };
        assert_eq!(tokio::time::timeout(Duration::from_secs(3), rx.recv()).await.unwrap().unwrap(),
            "/old");
        let sealed = {
            let guard = shared.lock().unwrap();
            let old = guard.0.push_subscriptions().unwrap()[0].1.clone();
            PushStore::new(&guard.0, dir.path()).set("b", &subscription("new"), &key, now).unwrap();
            let new = guard.0.push_subscriptions().unwrap()[0].1.clone();
            assert_ne!(old, new);
            new
        };
        old_tx.send(()).unwrap();
        let notice_key = format!("webpush.b.sent.{}.finished.s{}", notice.id, notice.since);
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if shared.lock().unwrap().0.get_setting(&notice_key).unwrap().is_some() { break; }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.unwrap();
        assert_eq!(shared.lock().unwrap().0.push_subscriptions().unwrap()[0].1, sealed);
        stop.send(true).unwrap(); task.await.unwrap();
        {
            let guard = shared.lock().unwrap();
            assert!(guard.0.delete_push_subscription("b", &sealed).unwrap());
            for session in ["offline-one", "offline-two"] {
                let mut notice = item(session); notice.since = now; notice.created_at = now;
                guard.0.upsert_attention(&notice).unwrap();
            }
            PushStore::new(&guard.0, dir.path()).set("b", &subscription("new"), &key, now)
                .unwrap();
        }
        let (stop, receiver) = watch::channel(false);
        let task = tokio::spawn(run(shared.clone(), dir.path().to_owned(), "mailto:a@b".into(),
            bell, connector, receiver));
        assert!(tokio::time::timeout(Duration::from_millis(300), rx.recv()).await.is_err());
        {
            let guard = shared.lock().unwrap();
            let mut third = item("after-resubscription"); third.since = now; third.created_at = now;
            guard.0.upsert_attention(&third).unwrap();
            crate::services::attention::broadcast_change(&guard.0, &guard.8, None, vec![]);
        }
        assert_eq!(tokio::time::timeout(Duration::from_secs(3), rx.recv()).await.unwrap().unwrap(),
            "/new");
        {
            let guard = shared.lock().unwrap();
            guard.0.set_node_status("b", crate::storage::NodeStatus::Revoked).unwrap();
            let mut fifth = item("fifth"); fifth.since = now; fifth.created_at = now;
            guard.0.upsert_attention(&fifth).unwrap();
            crate::services::attention::broadcast_change(&guard.0, &guard.8, None, vec![]);
        }
        assert!(tokio::time::timeout(Duration::from_millis(300), rx.recv()).await.is_err());
        stop.send(true).unwrap(); task.await.unwrap(); server.abort();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn subscription_api_validates_stores_and_wakes_on_unsubscribe() {
        use aws_lc_rs::agreement;
        use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine};
        use crate::services::webpush::{subscribe, unsubscribe, PushStore, SubscribeError};
        let dir = tempfile::tempdir().unwrap();
        let db = Store::open_in_memory().unwrap();
        db.conn.execute("INSERT INTO nodes(id,display_name,os,user,host,fingerprint,status,bound_at)
            VALUES('a','a','ios','u','h','f','offline',1)", []).unwrap();
        let shared = Arc::new(Mutex::new((db, HashMap::new(), HashMap::new(), HashSet::new(),
            Duration::from_secs(1), HashMap::new(), Duration::from_secs(1), HashMap::new(),
            tokio::sync::broadcast::channel(64).0, tokio::sync::mpsc::channel(256).0)));
        assert_eq!(subscribe(&shared, dir.path(), "a", &serde_json::json!({}), 1),
            Err(SubscribeError::Invalid));
        assert!(!dir.path().join("pwa").exists());
        let key = agreement::PrivateKey::generate(&agreement::ECDH_P256).unwrap();
        let data = serde_json::json!({"endpoint":"https://web.push.apple.com/a", "keys": {
            "p256dh": B64.encode(key.compute_public_key().unwrap().as_ref()),
            "auth": B64.encode([7;16]) }});
        let bell = Bell::for_dir(dir.path());
        subscribe(&shared, dir.path(), "a", &data, 1).unwrap();
        bell.0.notified().await;
        let current = public_key(dir.path()).unwrap();
        bell.0.notified().await;
        {
            let guard = shared.lock().unwrap();
            let saved = PushStore::new(&guard.0, dir.path()).list().unwrap();
            assert_eq!(saved.len(), 1);
            assert_eq!(saved[0].vapid.as_deref(), Some(current.as_str()));
        }
        unsubscribe(&shared, "a").unwrap();
        tokio::time::timeout(Duration::from_secs(1), bell.0.notified()).await.unwrap();
        assert!(shared.lock().unwrap().0.push_subscriptions().unwrap().is_empty());
        unsubscribe(&shared, "a").unwrap();
        assert_eq!(subscribe(&shared, dir.path(), "missing", &data, 1),
            Err(SubscribeError::Unavailable));
    }

    #[test]
    fn orphan_markers_are_removed_without_in_memory_engines() {
        let store = Store::open_in_memory().unwrap();
        store.conn.execute("INSERT INTO nodes(id,display_name,os,user,host,fingerprint,status,bound_at)
            VALUES('orphan.child','c','ios','u','h','f','offline',1)", []).unwrap();
        store.set_push_subscription("orphan.child", b"sealed", 1).unwrap();
        for key in ["webpush.orphan.since", "webpush.orphan.sent.1.finished.s1",
            "webpush.active.since", "webpush.active.held.2.finished.s1",
            "webpush.active.other.setting", "webpush.orphan.child.since",
            "webpush.orphan.child.sent.3.finished.s1"] {
            store.set_setting(key, "1").unwrap();
        }
        cleanup_orphans(&store, &HashSet::from(["active".to_string(),
            "orphan.child".to_string()])).unwrap();
        for key in ["webpush.orphan.since", "webpush.orphan.sent.1.finished.s1"] {
            assert_eq!(store.get_setting(key).unwrap(), None);
        }
        for key in ["webpush.active.since", "webpush.active.held.2.finished.s1",
            "webpush.active.other.setting", "webpush.orphan.child.since",
            "webpush.orphan.child.sent.3.finished.s1"] {
            assert_eq!(store.get_setting(key).unwrap().as_deref(), Some("1"));
        }
    }

    #[test]
    fn subscription_baseline_is_transactional_and_restart_does_not_skip_new_items() {
        let store = Store::open_in_memory().unwrap();
        let first = store.upsert_attention(&item("one")).unwrap().0;
        let second = store.upsert_attention(&item("two")).unwrap().0;
        initialize(&store, "device").unwrap();
        for row in [&first, &second] {
            let key = format!("webpush.device.sent.{}.finished.s{}", row.id, row.since);
            assert_eq!(store.get_setting(&key).unwrap().as_deref(), Some("1"));
        }
        assert!(store.get_setting("webpush.device.since").unwrap().is_some());
        let third = store.upsert_attention(&item("three")).unwrap().0;
        initialize(&store, "device").unwrap();
        let key = format!("webpush.device.sent.{}.finished.s{}", third.id, third.since);
        assert_eq!(store.get_setting(&key).unwrap(), None);
    }
}
