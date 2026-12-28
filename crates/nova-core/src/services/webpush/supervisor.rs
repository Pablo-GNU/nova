use crate::{daemon::serve::Shared, services::notice_engine, storage::Store};
use std::{collections::{HashMap, HashSet}, path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock, Weak}, time::Duration};
use tokio::{sync::{watch, Notify}, task::JoinHandle, time::Instant};
use super::{notify::PushDestination, Connector, Vapid};

#[derive(Clone)]
pub(crate) struct Bell(Arc<Notify>);

impl Bell {
    pub(crate) fn for_dir(dir: &Path) -> Self {
        static BELLS: OnceLock<Mutex<HashMap<PathBuf, Weak<Notify>>>> = OnceLock::new();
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
    hash: [u8; 32],
}

fn cleanup(store: &Store, node_id: &str) -> crate::storage::Result<()> {
    let prefix = format!("webpush.{node_id}.");
    store.guard_write()?;
    store.conn.execute("DELETE FROM settings WHERE substr(key,1,?1)=?2",
        rusqlite::params![prefix.chars().count(), prefix])?;
    Ok(())
}

#[cfg(test)]
struct TestHook {
    panic_once: Mutex<HashSet<String>>,
    started: tokio::sync::mpsc::UnboundedSender<String>,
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
    let mut key: Option<Arc<Vapid>> = None;
    let mut tick = tokio::time::interval(Duration::from_secs(60));
    tick.tick().await;
    loop {
        let rows = shared.lock().ok().and_then(|guard| guard.0.push_subscriptions().ok());
        if let Some(rows) = rows {
            let active: HashSet<_> = rows.iter().map(|(node, _, _)| node.clone()).collect();
            let removed: Vec<_> = engines.keys().filter(|id| !active.contains(*id))
                .cloned().collect();
            for id in removed {
                if let Some(engine) = engines.remove(&id) {
                    let _ = engine.stop.send(true);
                    let _ = engine.task.await;
                }
                if let Ok(guard) = shared.lock() {
                    match guard.0.push_subscriptions() {
                        Ok(rows) if !rows.iter().any(|(node, _, _)| node == &id) => {
                            if let Err(error) = cleanup(&guard.0, &id) {
                                eprintln!("web push: cannot remove markers: {error}");
                            }
                        }
                        _ => (),
                    }
                }
            }
            if !rows.is_empty() {
                match vapid(&state_dir) {
                    Ok(value) => {
                        if key.as_ref().is_some_and(|old| old.public_key != value.public_key) {
                            for (_, engine) in engines.drain() {
                                let _ = engine.stop.send(true);
                                let _ = engine.task.await;
                            }
                        }
                        key = Some(Arc::new(value));
                    }
                    Err(_) => {
                        for (_, engine) in engines.drain() {
                            let _ = engine.stop.send(true);
                            let _ = engine.task.await;
                        }
                        key = None;
                        eprintln!("web push: VAPID key unavailable");
                    }
                }
            }
            for (id, sealed, _) in rows {
                let hash: [u8; 32] = aws_lc_rs::digest::digest(
                    &aws_lc_rs::digest::SHA256, &sealed).as_ref().try_into().unwrap();
                if let Some(engine) = engines.get_mut(&id) {
                    engine.hash = hash;
                    if !engine.task.is_finished() { continue; }
                    let restart = *engine.restart.get_or_insert_with(|| {
                        Instant::now() + restart_delay
                    });
                    if Instant::now() < restart { continue; }
                    engines.remove(&id);
                }
                let Some(vapid) = key.clone() else { continue };
                let initialized = shared.lock().ok()
                    .is_some_and(|guard| initialize(&guard.0, &id).is_ok());
                if !initialized { continue; }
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
                let notify = bell.clone();
                let task = tokio::spawn(async move {
                    let _ = inner.await;
                    notify.ring();
                });
                engines.insert(id, Engine { stop, task, restart: None, hash });
            }
        }
        let next_restart = engines.values().filter_map(|engine| engine.restart).min()
            .unwrap_or_else(|| Instant::now() + Duration::from_secs(60));
        tokio::select! {
            _ = shutdown.changed() => break,
            _ = tick.tick() => (),
            _ = bell.0.notified() => (),
            _ = tokio::time::sleep_until(next_restart) => (),
        }
    }
    for (_, engine) in engines {
        let _ = engine.stop.send(true);
        let _ = engine.task.await;
    }
}

fn initialize(store: &Store, node_id: &str) -> crate::storage::Result<()> {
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
        Attention { id: 0, node: "host".into(), session: session.into(), kind: "finished".into(),
            title: "title".into(), cwd: "/".into(), detail: Some("detail".into()),
            question_id: None, options: None, since: 10, created_at: 10, updated_at: 10,
            resolved_at: None, resolution: None }
    }

    #[cfg(unix)]
    #[tokio::test]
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
            started: started_tx });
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
            bell, connector, receiver));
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
