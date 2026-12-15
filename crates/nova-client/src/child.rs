//! Supervised local NDJSON child process; not connected to the parent session yet.
use nova_proto::{decode_line, encode_line, Envelope, Message};
use std::{
    path::PathBuf,
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{ChildStdin, Command},
    sync::{mpsc, watch, Mutex as AsyncMutex},
    task::JoinHandle,
    time::{sleep, timeout, Instant},
};

pub struct ChildSpec {
    pub child_id: String,
    pub program: PathBuf,
    pub args: Vec<String>,
}

#[derive(Debug)]
pub enum ChildError {
    InvalidId(String),
    NotRunning,
    Io(std::io::Error),
    Encoding(nova_proto::ProtoError),
}
impl std::fmt::Display for ChildError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for ChildError {}

pub struct ChildRelay {
    stdin: Arc<AsyncMutex<Option<ChildStdin>>>,
    inventory: Arc<Mutex<Option<Envelope>>>,
    stop: watch::Sender<bool>,
    task: JoinHandle<()>,
}
impl ChildRelay {
    pub fn start(spec: ChildSpec, to_core: mpsc::Sender<Envelope>) -> Result<Self, ChildError> {
        Self::start_with_backoff(
            spec,
            to_core,
            Duration::from_secs(1),
            Duration::from_secs(60),
            Duration::from_secs(60),
        )
    }
    /// Override retry timings, for deterministic, fast supervision tests.
    pub fn start_with_backoff(
        spec: ChildSpec,
        to_core: mpsc::Sender<Envelope>,
        initial: Duration,
        maximum: Duration,
        healthy: Duration,
    ) -> Result<Self, ChildError> {
        let (parent, child) = spec
            .child_id
            .split_once('/')
            .ok_or_else(|| ChildError::InvalidId(spec.child_id.clone()))?;
        if child.contains('/')
            || nova_pki::validate_node_id(parent).is_err()
            || nova_pki::validate_node_id(child).is_err()
            || nova_pki::validate_node_id(&spec.child_id).is_err()
        {
            return Err(ChildError::InvalidId(spec.child_id));
        }
        let stdin = Arc::new(AsyncMutex::new(None));
        let inventory = Arc::new(Mutex::new(None));
        let (stop, stop_rx) = watch::channel(false);
        let task = tokio::spawn(supervise(
            spec,
            to_core,
            stdin.clone(),
            inventory.clone(),
            stop_rx,
            initial,
            maximum,
            healthy,
        ));
        Ok(Self {
            stdin,
            inventory,
            stop,
            task,
        })
    }
    pub async fn send(&self, env: &Envelope) -> Result<(), ChildError> {
        let line = encode_line(env).map_err(ChildError::Encoding)?;
        let mut guard = self.stdin.lock().await;
        let input = guard.as_mut().ok_or(ChildError::NotRunning)?;
        input
            .write_all(line.as_bytes())
            .await
            .map_err(ChildError::Io)
    }
    pub fn is_running(&self) -> bool {
        self.stdin.try_lock().map(|g| g.is_some()).unwrap_or(true)
    }
    pub fn last_inventory(&self) -> Option<Envelope> {
        self.inventory.lock().expect("inventory lock").clone()
    }
    pub async fn shutdown(self) {
        let _ = self.stop.send(true);
        let _ = self.task.await;
    }
}

#[allow(clippy::too_many_arguments)]
async fn supervise(
    spec: ChildSpec,
    to_core: mpsc::Sender<Envelope>,
    stdin: Arc<AsyncMutex<Option<ChildStdin>>>,
    inventory: Arc<Mutex<Option<Envelope>>>,
    mut stop: watch::Receiver<bool>,
    initial: Duration,
    maximum: Duration,
    healthy: Duration,
) {
    let mut delay = initial;
    loop {
        if *stop.borrow() {
            break;
        }
        let mut command = Command::new(&spec.program);
        command
            .args(&spec.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        command.creation_flags(0x08000000);
        match command.spawn() {
            Ok(mut child) => {
                let started = Instant::now();
                *stdin.lock().await = child.stdin.take();
                let stdout = child.stdout.take().expect("piped stdout");
                let stderr = child.stderr.take().expect("piped stderr");
                let id = spec.child_id.clone();
                let tx = to_core.clone();
                let cache = inventory.clone();
                let reader = tokio::spawn(async move {
                    let mut lines = BufReader::new(stdout).lines();
                    while let Ok(Some(line)) = lines.next_line().await {
                        match decode_line(&line) {
                            Ok(mut env) => {
                                env.node.clone_from(&id);
                                if matches!(env.message, Message::InventoryReport(_)) {
                                    *cache.lock().expect("inventory lock") = Some(env.clone());
                                }
                                if tx.send(env).await.is_err() {
                                    break;
                                }
                            }
                            Err(e) => eprintln!("child {id}: malformed envelope: {e}"),
                        }
                    }
                });
                let id = spec.child_id.clone();
                let logger = tokio::spawn(async move {
                    let mut lines = BufReader::new(stderr).lines();
                    while let Ok(Some(line)) = lines.next_line().await {
                        eprintln!("child {id}: {line}");
                    }
                });
                tokio::select! {
                    _ = child.wait() => {},
                    _ = stop.changed() => {
                        stdin.lock().await.take();
                        if timeout(Duration::from_secs(3), child.wait()).await.is_err() { let _ = child.kill().await; }
                        reader.abort(); logger.abort();
                        break;
                    }
                }
                stdin.lock().await.take();
                // Allow buffered stdout to drain without delaying supervision indefinitely.
                let _ = timeout(Duration::from_millis(100), reader).await;
                logger.abort();
                if started.elapsed() >= healthy {
                    delay = initial;
                }
            }
            Err(e) => eprintln!("child {}: spawn failed: {e}", spec.child_id),
        }
        tokio::select! { _ = sleep(delay) => {}, _ = stop.changed() => break }
        delay = delay.saturating_mul(2).min(maximum);
    }
}
