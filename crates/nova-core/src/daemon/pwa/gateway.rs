use std::{collections::HashMap, path::{Path, PathBuf}, sync::{Arc, Mutex},
    time::{Duration, Instant}};
use tokio::{sync::{mpsc, watch}, task::JoinHandle};
use nova_control_bridge::{browser_session, host::{Host, HostKind}};
use nova_control_core::{ClientConfig, ControlClient, DeviceInfo};

use crate::{services::{pwa_auth::{Code, CodeError, Codes}, pwa_device::Devices}, storage::Store};
use super::door::{Channel, Frame, PairRefusal};

struct Live { stop: watch::Sender<bool>, task: JoinHandle<()> }

struct BrowserHost {
    state_dir: PathBuf,
    files_dir: PathBuf,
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
    state_dir: PathBuf,
    live: tokio::sync::Mutex<HashMap<String, Live>>,
}

impl Gateway {
    pub(crate) fn new(state_dir: &Path, presented: Arc<Mutex<Vec<u8>>>, core_addrs: Vec<String>)
        -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        Ok(Self {
            devices: Arc::new(Devices::new(state_dir)?),
            store: Arc::new(Mutex::new(Store::open(state_dir.join("core.db"))?)),
            codes: Codes::default(), presented, core_addrs,
            state_dir: state_dir.to_path_buf(), live: tokio::sync::Mutex::new(HashMap::new()),
        })
    }

    pub(crate) fn new_code(&self) -> Result<Code, getrandom::Error> {
        self.codes.create(Instant::now())
    }

    pub(crate) async fn open(&self, node: &str) -> Result<Channel, ()> {
        if node.len() != 12 || !node.starts_with("pwa-") || !node[4..].bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)) { return Err(()); }
        {
            let store = self.store.lock().map_err(|_| ())?;
            let node = store.get_node(node).map_err(|_| ())?;
            if node.role != crate::storage::Role::Control
                || node.status == crate::storage::NodeStatus::Revoked { return Err(()); }
        }
        let mut live = self.live.lock().await;
        if let Some(mut old) = live.remove(node) {
            old.stop.send_replace(true);
            if tokio::time::timeout(Duration::from_secs(5), &mut old.task).await.is_err() {
                old.task.abort();
                let _ = old.task.await;
            }
        }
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
            out: out.clone(), full: full.clone(),
        });
        let store = self.store.clone();
        let node_id = node.to_owned();
        let task = tokio::spawn(async move {
            let (commands, incoming) = mpsc::channel(64);
            let answer = move |text| {
                if out.try_send(Frame::Text(text)).is_err() { full.send_replace(true); }
            };
            let session = browser_session::run(Arc::new(client), host, incoming, answer);
            tokio::pin!(session);
            let mut check = tokio::time::interval(Duration::from_millis(500));
            loop {
                tokio::select! {
                    _ = &mut session => break,
                    _ = wait_true(&mut stopped) => break,
                    _ = wait_true(&mut is_full) => break,
                    frame = from_page.recv() => match frame {
                        Some(Frame::Text(text)) => {
                            if commands.send(browser_session::Incoming::Text(text)).await.is_err() {
                                break;
                            }
                        }
                        Some(Frame::Binary(_)) => (),
                        None => break,
                    },
                    _ = check.tick() => {
                        let revoked = store.lock().ok()
                            .and_then(|store| store.get_node(&node_id).ok())
                            .is_none_or(|node| node.status == crate::storage::NodeStatus::Revoked);
                        if revoked { closed_tx.send_replace(true); break; }
                    }
                }
            }
        });
        live.insert(node.to_owned(), Live { stop, task });
        Ok(Channel { to_gateway, from_gateway, closed })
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
        tokio::task::spawn_blocking(move || {
            devices.pair(&store, &presented, &addrs, &name, crate::daemon::serve::now())
                .map(|paired| paired.session.to_string()).map_err(|_| PairRefusal::Busy)
        }).await.map_err(|_| PairRefusal::Busy)?
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::{init, server_cert, serve};
    use std::time::Duration;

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
            vec![server.local_addr.to_string()]).unwrap();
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
            vec![server.local_addr.to_string()]).unwrap();
        assert_eq!(gateway.pair("bad", "phone").await, Err(PairRefusal::NoCode));
        let code = gateway.new_code().unwrap().to_string();
        assert_eq!(gateway.pair("bad", "phone").await, Err(PairRefusal::WrongCode));
        let token = gateway.pair(&code, "phone").await.unwrap();
        assert_eq!(gateway.pair(&code, "phone").await, Err(PairRefusal::NoCode));
        let store = gateway.store.lock().unwrap();
        let session = crate::services::pwa_auth::resolve(&store, &token, now).unwrap().unwrap();
        let node = store.get_node(&session.node_id).unwrap();
        assert_eq!(node.role, crate::storage::Role::Control);
        assert_eq!(node.display_name, "phone");
        assert!(state.join("pwa/devices").join(&session.node_id).is_dir());
        drop(store);
        server.shutdown().await;
    }
}
