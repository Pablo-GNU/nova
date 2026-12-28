#![forbid(unsafe_code)]
//! Platform-independent backend building blocks for nova-control.

/// Required PCM sample rate for voice streams.
pub const VOICE_SAMPLE_RATE: u32 = 16_000;
/// Maximum duration of one captured utterance, in seconds.
pub const VOICE_MAX_SECONDS: u32 = 30;

mod client;
mod received;
pub use received::ReceivedFile;
pub use nova_proto::{valid_file_name, valid_file_size, MAX_FILE_SIZE};
pub use client::{
    Answer, AttentionChanged, AttentionList, ChatEvent, ChatPush, ChatReply, ClientError, ConnState,
    ClientConfig, ControlClient, DeviceInfo, OutgoingFile, SecretSnapshot, VoiceCommandKind, VoiceEvent, ordered_core_addresses,
};

use nova_pair::{Announcement, Announcer, App, ClientInfo, PairError, PairingClient, State};
use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

/// Atomically replace a JSON settings file using a same-directory temporary file.
pub fn save_json_in(dir: &Path, name: &str, json: &str) -> std::io::Result<()> {
    save_bytes_in(dir, name, json.as_bytes())
}

pub(crate) fn save_bytes_in(dir: &Path, name: &str, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);
    std::fs::create_dir_all(dir)?;
    let (path, mut file) = loop {
        let path = dir.join(format!(".{name}-{}-{}.tmp", std::process::id(), NEXT_TEMP.fetch_add(1, Ordering::Relaxed)));
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => break (path, file),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    };
    let result = (|| {
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&path, dir.join(name))
    })();
    if result.is_err() { let _ = std::fs::remove_file(&path); }
    result
}

/// Load the optional endpoint, rejecting malformed or invalid saved data.
pub fn load_core_alternative(dir: &Path) -> Result<Option<String>, String> {
    let bytes = match std::fs::read(dir.join("core-alternative.json")) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.to_string()),
    };
    let value: Option<String> = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    ordered_core_addresses(&[], value.as_deref()).map_err(|e| e.to_string())?;
    Ok(value.filter(|v| !v.is_empty()))
}

/// Validate, normalize and atomically persist the optional endpoint.
pub fn save_core_alternative(dir: &Path, address: &str) -> Result<(), String> {
    let address = address.trim();
    ordered_core_addresses(&[], Some(address))
        .map_err(|_| "Dirección inválida. Usa host:puerto.".to_string())?;
    let value = if address.is_empty() { None } else { Some(address) };
    save_json_in(dir, "core-alternative.json", &serde_json::json!(value).to_string())
        .map_err(|e| e.to_string())
}

/// Durable pairing status, independent of whether the listener is running.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Unpaired,
    Pending { fingerprint: String },
    Paired { id: String, core_addr: String },
}

/// The identity and primary core address from a verified binding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paired {
    pub id: String,
    pub core_addr: String,
}

/// Return the verified paired ID or create a durable installation-specific ID.
pub fn installation_id(dir: &Path, os: &str) -> Result<String, PairError> {
    if let Status::Paired { id, .. } = status(dir)? { return Ok(id); }
    if !matches!(os, "ios" | "windows" | "macos" | "linux") {
        return Err(PairError::State("unsupported platform".into()));
    }
    std::fs::create_dir_all(dir)?;
    let lock = std::fs::OpenOptions::new().create(true).truncate(false).write(true)
        .open(dir.join("installation-id.lock"))?;
    lock.lock()?;
    let path = dir.join("installation-id.json");
    match std::fs::read(&path) {
        Ok(data) => {
            let id: String = serde_json::from_slice(&data).map_err(|e| PairError::State(e.to_string()))?;
            let valid = id.strip_prefix(&format!("nova-control-{os}-"))
                .is_some_and(|s| s.len() == 6 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));
            if !valid { return Err(PairError::State("invalid installation id".into())); }
            Ok(id)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let mut random = [0u8; 3];
            aws_lc_rs::rand::fill(&mut random).map_err(|_| PairError::State("random failure".into()))?;
            let id = format!("nova-control-{os}-{:02x}{:02x}{:02x}", random[0], random[1], random[2]);
            save_json_in(dir, "installation-id.json", &serde_json::json!(id).to_string())?;
            Ok(id)
        }
        Err(e) => Err(e.into()),
    }
}

fn info(name: &str) -> ClientInfo {
    ClientInfo {
        name: name.into(),
        os: std::env::consts::OS.into(),
        user: std::env::var("USER")
            .or_else(|_| std::env::var("USERNAME"))
            .unwrap_or_default(),
    }
}

/// Read status without creating state; malformed or orphaned state is an error.
pub fn status(dir: &Path) -> Result<Status, PairError> {
    match std::fs::symlink_metadata(dir.join("identity.pem")) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            match std::fs::symlink_metadata(dir.join("bound.json")) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Status::Unpaired),
                Ok(_) => {
                    return Err(PairError::State(
                        "bound state exists without an identity".into(),
                    ))
                }
                Err(e) => return Err(e.into()),
            }
        }
        Err(e) => return Err(e.into()),
        Ok(_) => {}
    }
    let snapshot = PairingClient::inspect(dir, App::Control)?;
    if snapshot.state == State::Bound {
        Ok(Status::Paired {
            id: snapshot
                .node_id
                .ok_or_else(|| PairError::State("missing node id".into()))?,
            core_addr: snapshot
                .core_addrs
                .first()
                .cloned()
                .ok_or_else(|| PairError::State("missing core address".into()))?,
        })
    } else {
        Ok(Status::Pending {
            fingerprint: snapshot.fingerprint,
        })
    }
}

/// Create or load the identity under nova-pair's state lock and return its fingerprint.
pub fn fingerprint(dir: &Path) -> Result<String, PairError> {
    let id = installation_id(dir, std::env::consts::OS)?;
    Ok(PairingClient::open(dir, App::Control, info(&id))?.fingerprint())
}

/// Reset a binding using nova-pair's locked reset operation.
pub fn reset(dir: &Path) -> Result<(), PairError> {
    if matches!(status(dir)?, Status::Unpaired) {
        return Ok(());
    }
    PairingClient::reset_dir(dir, App::Control)?;
    Ok(())
}

struct Callback<F> {
    callback: Mutex<Option<F>>,
    _lifetime: tokio::sync::oneshot::Sender<()>,
}
impl<F: FnOnce(Announcement) + Send> Announcer for Callback<F> {
    fn announce(&self, announcement: &Announcement) -> std::io::Result<()> {
        if let Some(callback) = self
            .callback
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            callback(announcement.clone());
        }
        Ok(())
    }
    fn withdraw(&self) {}
}

struct ListenerGuard(Option<nova_pair::Listening>);
impl Drop for ListenerGuard {
    fn drop(&mut self) {
        if let Some(listener) = self.0.take() {
            tokio::spawn(async move { listener.stop().await });
        }
    }
}

/// Announce a control identity and wait for an approved signed binding.
/// The callback receives the fingerprint and actual listener endpoint.
pub async fn pair<F>(
    dir: &Path,
    listen: SocketAddr,
    name: &str,
    on_announcement: F,
) -> Result<Paired, PairError>
where
    F: FnOnce(Announcement) + Send + 'static,
{
    if name.trim().is_empty() {
        return Err(PairError::State("name must not be empty".into()));
    }
    let dir = dir.to_owned();
    let info = info(name);
    let client = tokio::task::spawn_blocking(move || PairingClient::open(&dir, App::Control, info))
        .await.map_err(|error| PairError::State(format!("pairing open worker failed: {error}")))??;
    if let Some(credentials) = client.bound_credentials()? {
        return Ok(Paired {
            id: credentials.node_id,
            core_addr: credentials
                .core_addrs
                .first()
                .cloned()
                .ok_or_else(|| PairError::State("missing core address".into()))?,
        });
    }
    let (lifetime, mut ended) = tokio::sync::oneshot::channel();
    let listener = client
        .start(
            Arc::new(Callback {
                callback: Mutex::new(Some(on_announcement)),
                _lifetime: lifetime,
            }),
            listen,
        )
        .await?;
    let mut listener = ListenerGuard(Some(listener));
    loop {
        if let Some(credentials) = client.bound_credentials()? {
            let paired = Paired {
                id: credentials.node_id,
                core_addr: credentials
                    .core_addrs
                    .first()
                    .cloned()
                    .ok_or_else(|| PairError::State("missing core address".into()))?,
            };
            if let Some(listener) = listener.0.take() {
                listener.stop().await;
            }
            return Ok(paired);
        }
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(100)) => {},
            _ = &mut ended => {
                if let Some(credentials) = client.bound_credentials()? {
                    return Ok(Paired {
                        id: credentials.node_id,
                        core_addr: credentials.core_addrs.first().cloned().ok_or_else(|| PairError::State("missing core address".into()))?,
                    });
                }
                return Err(PairError::State("pairing listener ended before approval".into()));
            }
        }
    }
}

/// Restart a pairing attempt after failure or a foreground notification. Backoff is capped
/// at 30 seconds; returning to the foreground interrupts both an attempt and its delay.
pub async fn retry_pairing<T, E, F, Fut, Start, Error>(
    foreground: &tokio::sync::Notify,
    mut attempt: F,
    mut on_start: Start,
    mut on_error: Error,
) -> T
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T, E>>,
    Start: FnMut(),
    Error: FnMut(&E),
{
    let mut delay = Duration::from_secs(1);
    loop {
        on_start();
        tokio::select! {
            biased;
            result = attempt() => match result {
                Ok(value) => return value,
                Err(error) => on_error(&error),
            },
            _ = foreground.notified() => continue,
        }
        tokio::select! {
            _ = tokio::time::sleep(delay) => {},
            _ = foreground.notified() => {},
        }
        delay = (delay * 2).min(Duration::from_secs(30));
    }
}

/// Pair with an optional overall deadline.
pub async fn pair_with_timeout<F>(
    dir: &Path,
    listen: SocketAddr,
    name: &str,
    on_announcement: F,
    timeout: Option<Duration>,
) -> Result<Paired, PairError>
where
    F: FnOnce(Announcement) + Send + 'static,
{
    match timeout {
        Some(duration) => tokio::time::timeout(duration, pair(dir, listen, name, on_announcement))
            .await
            .map_err(|_| PairError::State("pairing timed out".into()))?,
        None => pair(dir, listen, name, on_announcement).await,
    }
}

/// Selects the platform-specific state directory convention.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Windows,
    Other,
}

/// Resolve the control state directory from supplied environment values.
///
/// Returns `None` when the required base directory is unavailable.
pub fn state_path(
    platform: Platform,
    local_appdata: Option<&Path>,
    xdg_state_home: Option<&Path>,
    home: Option<&Path>,
) -> Option<PathBuf> {
    match platform {
        Platform::Windows => local_appdata.map(|path| path.join("nova-control")),
        Platform::Other => xdg_state_home
            .map(Path::to_path_buf)
            .or_else(|| home.map(|path| path.join(".local/state")))
            .map(|path| path.join("nova-control")),
    }
}
