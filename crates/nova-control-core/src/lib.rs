#![forbid(unsafe_code)]
//! Platform-independent backend building blocks for nova-control.

mod client;
pub use client::{
    Answer, AttentionChanged, AttentionList, ChatEvent, ClientError, ConnState, ControlClient,
};

use nova_pair::{Announcement, Announcer, App, ClientInfo, PairError, PairingClient, State};
use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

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
    Ok(PairingClient::open(dir, App::Control, info("nova-control"))?.fingerprint())
}

/// Reset a binding using nova-pair's locked reset operation.
pub fn reset(dir: &Path) -> Result<(), PairError> {
    if matches!(status(dir)?, Status::Unpaired) {
        return Ok(());
    }
    PairingClient::reset_dir(dir, App::Control)?;
    Ok(())
}

struct Callback<F>(Mutex<Option<F>>);
impl<F: FnOnce(Announcement) + Send> Announcer for Callback<F> {
    fn announce(&self, announcement: &Announcement) -> std::io::Result<()> {
        if let Some(callback) = self.0.lock().unwrap_or_else(|e| e.into_inner()).take() {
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
    let client = PairingClient::open(dir, App::Control, info(name))?;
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
    let listener = client
        .start(
            Arc::new(Callback(Mutex::new(Some(on_announcement)))),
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
        tokio::time::sleep(Duration::from_millis(100)).await;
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
