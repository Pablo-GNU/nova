use std::{path::{Path, PathBuf}, sync::Mutex};

use nova_pair::{App, ClientInfo, PairingClient};
use crate::storage::{self, Certificate, NewAuditEntry, Node, NodeStatus, Role, Store};
use super::pwa_auth::{self, SessionToken};

#[cfg(test)]
thread_local! { static FAIL_STEP: std::cell::Cell<Option<&'static str>> = const {
    std::cell::Cell::new(None)
}; }

#[cfg(test)]
fn failpoint(step: &str) -> Result<(), PairError> {
    if FAIL_STEP.with(|value| value.get() == Some(step)) {
        return Err(std::io::Error::other("injected device failure").into());
    }
    Ok(())
}

#[derive(Debug, thiserror::Error)]
pub enum PairError {
    #[error("invalid device name")]
    InvalidName,
    #[error("certificate issuer is busy")]
    Busy,
    #[error("certificate issuer changed")]
    IssuerChanged,
    #[error("certificate issuer unavailable")]
    IssuerUnavailable,
    #[error("randomness unavailable")]
    Random,
    #[error("device identity error: {0}")]
    Identity(#[from] nova_pair::PairError),
    #[error("storage error: {0}")]
    Storage(#[from] storage::Error),
    #[error("filesystem error: {0}")]
    Io(#[from] std::io::Error),
    #[error("certificate error: {0}")]
    Certificate(#[from] nova_pki::Error),
}

#[derive(Debug)]
pub struct Paired {
    pub node_id: String,
    pub session: SessionToken,
}

pub struct Devices {
    state_dir: PathBuf,
    root: PathBuf,
    #[cfg(unix)]
    root_fd: std::os::fd::OwnedFd,
    pair_gate: Mutex<()>,
}

struct PendingDir<'a> {
    devices: &'a Devices,
    id: String,
    keep: bool,
}

impl Drop for PendingDir<'_> {
    fn drop(&mut self) {
        if !self.keep {
            if let Err(error) = self.devices.remove(&self.id) {
                eprintln!("pwa device: cleanup failed: {error}");
            }
        }
    }
}

#[cfg(unix)]
fn private_directory(parent: &impl std::os::fd::AsFd, name: &str)
    -> std::io::Result<std::os::fd::OwnedFd> {
    use rustix::fs::{self, Mode, OFlags};
    match fs::mkdirat(parent, name, Mode::from_bits_truncate(0o700)) {
        Ok(()) | Err(rustix::io::Errno::EXIST) => (),
        Err(error) => return Err(error.into()),
    }
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let dir = fs::openat(parent, name, flags, Mode::empty())?;
    fs::fchmod(&dir, Mode::from_bits_truncate(0o700))?;
    Ok(dir)
}

fn valid_id(id: &str) -> bool {
    id.len() == 12 && id.starts_with("pwa-")
        && id.as_bytes()[4..].iter().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn clean_name(value: &str) -> Result<&str, PairError> {
    let name = value.trim();
    if !(1..=40).contains(&name.chars().count()) || name.chars().any(|c| {
        c.is_control() || matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}'
            | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    }) {
        return Err(PairError::InvalidName);
    }
    Ok(name)
}

impl Devices {
    pub fn new(state_dir: &Path) -> Result<Self, PairError> {
        #[cfg(not(unix))]
        return Err(std::io::Error::other("secure device storage unavailable").into());
        #[cfg(unix)] {
            use rustix::fs::{self, Mode, OFlags};
            let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
            let state = fs::open(state_dir, flags, Mode::empty()).map_err(std::io::Error::from)?;
            let parent = private_directory(&state, "pwa")?;
            let root_fd = private_directory(&parent, "devices")?;
            Ok(Self { state_dir: state_dir.to_path_buf(), root: state_dir.join("pwa/devices"),
                root_fd, pair_gate: Mutex::new(()) })
        }
    }

    pub fn pair(&self, shared: &Mutex<Store>, leaf: &[u8], core_addrs: &[String], name: &str,
        now: i64) -> Result<Paired, PairError> {
        let name = clean_name(name)?;
        #[cfg(unix)] self.check_root()?;
        let _pair_guard = self.pair_gate.lock().unwrap_or_else(|error| error.into_inner());
        let (issuer_guard, issuer) = match crate::daemon::server_cert::issuing_ca(
            &self.state_dir, leaf, now,
        ) {
            Ok(value) => value,
            Err(crate::daemon::init::Error::RenewalBusy) => return Err(PairError::Busy),
            Err(crate::daemon::init::Error::ReloadPending) => return Err(PairError::IssuerChanged),
            Err(_) => return Err(PairError::IssuerUnavailable),
        };
        let current = nova_pki::Ca::load(&self.state_dir.join("ca"))?;
        let confirmation = (issuer.cert_der() != current.cert_der())
            .then(|| nova_pki::sha384_hex(issuer.cert_der()));
        let store = shared.lock().unwrap_or_else(|error| error.into_inner());
        #[cfg(not(unix))]
        return Err(std::io::Error::other("secure device storage unavailable").into());
        #[cfg(unix)]
        let (mut pending, dir_fd) = loop {
            let mut random = [0u8; 4];
            getrandom::fill(&mut random).map_err(|_| PairError::Random)?;
            let id = format!("pwa-{}", nova_pair::hex(&random));
            match store.get_node(&id) {
                Ok(_) => continue,
                Err(storage::Error::NotFound { .. }) => (),
                Err(error) => return Err(error.into()),
            }
            use rustix::fs::{self, Mode, OFlags};
            match fs::mkdirat(&self.root_fd, id.as_str(), Mode::from_bits_truncate(0o700)) {
                Ok(()) => (),
                Err(rustix::io::Errno::EXIST) => continue,
                Err(error) => return Err(std::io::Error::from(error).into()),
            }
            let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
            let pending = PendingDir { devices: self, id: id.clone(), keep: false };
            #[cfg(test)] failpoint("directory")?;
            let dir = fs::openat(&self.root_fd, id.as_str(), flags, Mode::empty())
                .map_err(std::io::Error::from)?;
            break (pending, dir);
        };
        #[cfg(unix)]
        let id = pending.id.clone();
        #[cfg(unix)]
        let result = (|| {
            use std::os::fd::AsRawFd;
            let path = PathBuf::from(format!("/proc/self/fd/{}", dir_fd.as_raw_fd()));
            let client = PairingClient::open(&path, App::Control, ClientInfo {
                name: name.into(), os: "ios".into(), user: "pwa".into(),
            })?;
            #[cfg(test)] failpoint("key")?;
            let mut nonce = [0u8; 32];
            getrandom::fill(&mut nonce).map_err(|_| PairError::Random)?;
            let nonce = nova_pair::hex(&nonce);
            let mut issued = None;
            let mut fingerprint = None;
            client.bind_in_process(&nonce, |csr| {
                fingerprint = Some(nova_pki::csr_fingerprint(csr)?);
                let cert = issuer.issue_client(csr, &id, nova_pki::Role::Control, now)?;
                #[cfg(test)] failpoint("certificate")
                    .map_err(|_| nova_pair::PairError::State("injected device failure".into()))?;
                let signed = crate::pairing::signed_bundle(
                    &issuer, core_addrs, &id, Role::Control, &nonce, &cert,
                )?;
                issued = Some(cert);
                Ok(signed)
            })?;
            #[cfg(test)] failpoint("bound")?;
            let cert = issued.ok_or(PairError::IssuerUnavailable)?;
            let fingerprint = fingerprint.ok_or(PairError::IssuerUnavailable)?;
            if nova_pki::cert_spki_fingerprint(&cert.der)? != fingerprint {
                return Err(PairError::IssuerUnavailable);
            }
            let node = Node {
                id: id.clone(), display_name: name.into(), parent_id: None, os: "ios".into(),
                user: "pwa".into(), host: name.into(), fingerprint, role: Role::Control,
                status: NodeStatus::Offline, bound_at: now, last_seen: None,
                client_version: None, inventory_json: None,
            };
            let session = store.transaction(|s| {
                s.insert_node(&node)?;
                s.insert_certificate(&Certificate {
                    serial: cert.serial.clone(), node_id: id.clone(), role: Role::Control,
                    fingerprint: cert.fingerprint.clone(), bundle_sent_at: Some(now),
                    not_before: cert.not_before, not_after: cert.not_after,
                    revoked_at: None, revoke_reason: None,
                })?;
                s.set_setting(&format!("approvals.device.{id}"), "0")?;
                if let Some(fp) = &confirmation {
                    crate::daemon::trust::record_confirmation(s, &id, fp, now)?;
                }
                let session = pwa_auth::create(s, &id, now)?;
                s.append_audit(&NewAuditEntry {
                    ts: now, actor: "operator".into(), action: "pwa.pair".into(),
                    target_node: Some(id.clone()),
                    params_json: serde_json::json!({"name": name, "id": id}).to_string(),
                    outcome: "ok".into(),
                })?;
                Ok(session)
            })?;
            Ok(Paired { node_id: id.clone(), session })
        })();
        #[cfg(unix)] {
            if result.is_ok() { pending.keep = true; }
            drop(pending);
            drop(issuer_guard);
            result
        }
    }

    #[cfg(unix)]
    fn check_root(&self) -> Result<(), PairError> {
        use std::os::unix::fs::MetadataExt;
        let actual = std::fs::symlink_metadata(&self.root)?;
        let held = std::fs::File::from(rustix::io::fcntl_dupfd_cloexec(&self.root_fd, 0)
            .map_err(std::io::Error::from)?).metadata()?;
        if !actual.file_type().is_dir() || actual.dev() != held.dev()
            || actual.ino() != held.ino()
        {
            return Err(std::io::Error::other("device root changed").into());
        }
        Ok(())
    }

    #[cfg(unix)]
    pub fn remove(&self, id: &str) -> Result<(), PairError> {
        use std::{io::Write, os::unix::{ffi::OsStrExt, fs::MetadataExt}};
        use rustix::fs::{self, AtFlags, Dir, Mode, OFlags};
        if !valid_id(id) { return Err(std::io::Error::other("invalid device id").into()); }
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let root = &self.root_fd;
        let dir = match fs::openat(root, id, flags, Mode::empty()) {
            Ok(fd) => fd,
            Err(rustix::io::Errno::NOENT) => return Ok(()),
            Err(error) => return Err(std::io::Error::from(error).into()),
        };
        match fs::openat(&dir, "identity.pem", OFlags::WRONLY | OFlags::NOFOLLOW
            | OFlags::CLOEXEC | OFlags::NONBLOCK, Mode::empty()) {
            Ok(fd) => {
                let mut file = std::fs::File::from(fd);
                let metadata = file.metadata()?;
                if !metadata.is_file() || metadata.nlink() != 1 || metadata.len() > 1_048_576 {
                    return Err(std::io::Error::other("invalid identity file").into());
                }
                let zeros = [0u8; 4096];
                let mut remaining = metadata.len();
                while remaining > 0 {
                    let size = remaining.min(zeros.len() as u64) as usize;
                    file.write_all(&zeros[..size])?;
                    remaining -= size as u64;
                }
                file.sync_all()?;
            }
            Err(rustix::io::Errno::NOENT) => (),
            Err(error) => return Err(std::io::Error::from(error).into()),
        }
        for entry in Dir::read_from(&dir).map_err(std::io::Error::from)? {
            let entry = entry.map_err(std::io::Error::from)?;
            let bytes = entry.file_name().to_bytes();
            if bytes == b"." || bytes == b".." { continue; }
            let name = std::ffi::OsStr::from_bytes(bytes);
            fs::unlinkat(&dir, name, AtFlags::empty()).map_err(std::io::Error::from)?;
        }
        fs::unlinkat(root, id, AtFlags::REMOVEDIR).map_err(std::io::Error::from)?;
        Ok(())
    }

    #[cfg(not(unix))]
    pub fn remove(&self, _id: &str) -> Result<(), PairError> {
        Err(std::io::Error::other("secure device removal unavailable on this platform").into())
    }

    pub fn sweep(&self, shared: &Mutex<Store>) -> usize {
        let store = shared.lock().unwrap_or_else(|error| error.into_inner());
        #[cfg(unix)]
        let Ok(entries) = rustix::fs::Dir::read_from(&self.root_fd) else { return 0; };
        #[cfg(not(unix))]
        let Ok(entries) = std::fs::read_dir(&self.root) else { return 0; };
        let mut removed = 0;
        for entry in entries.flatten() {
            #[cfg(unix)]
            let Ok(id) = entry.file_name().to_str().map(str::to_owned) else { continue; };
            #[cfg(not(unix))]
            let Some(id) = entry.file_name().to_str().map(str::to_owned) else { continue; };
            if !valid_id(&id) { continue; }
            let inactive = match store.get_node(&id) {
                Ok(node) => node.status == NodeStatus::Revoked,
                Err(storage::Error::NotFound { .. }) => true,
                Err(_) => false,
            };
            if inactive && self.remove(&id).is_ok() { removed += 1; }
        }
        removed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_identity_stages_remove_uncommitted_state() {
        for step in ["directory", "key", "certificate", "bound"] {
            let tmp = tempfile::tempdir().unwrap();
            let state = tmp.path().join("core");
            let now = chrono::Utc::now().timestamp();
            crate::daemon::init::init(&state, &["127.0.0.1".into()], now).unwrap();
            let leaf = crate::daemon::server_cert::load(&state).unwrap().der;
            let store = Mutex::new(Store::open(state.join("core.db")).unwrap());
            let devices = Devices::new(&state).unwrap();
            FAIL_STEP.with(|value| value.set(Some(step)));
            let result = devices.pair(&store, &leaf, &["127.0.0.1:1234".into()], "phone", now);
            FAIL_STEP.with(|value| value.set(None));
            assert!(result.is_err(), "{step}");
            assert!(store.lock().unwrap().list_nodes().unwrap().is_empty(), "{step}");
            assert_eq!(std::fs::read_dir(state.join("pwa/devices")).unwrap().count(),
                0, "{step}");
        }
    }

    #[test]
    fn new_device_is_phone_and_requires_explicit_approval() {
        let tmp = tempfile::tempdir().unwrap();
        let state = tmp.path().join("core");
        let now = chrono::Utc::now().timestamp();
        crate::daemon::init::init(&state, &["127.0.0.1".into()], now).unwrap();
        let leaf = crate::daemon::server_cert::load(&state).unwrap().der;
        let store = Mutex::new(Store::open(state.join("core.db")).unwrap());
        let devices = Devices::new(&state).unwrap();
        let paired = devices.pair(&store, &leaf, &["127.0.0.1:1234".into()], "phone", now)
            .unwrap();
        let db = store.lock().unwrap();
        assert!(!crate::services::approvals::may_approve(&db, &paired.node_id));
        assert_eq!(crate::daemon::quiet_ops::kind_of(&db.get_node(&paired.node_id).unwrap()),
            Some(crate::services::quiet::Kind::Phone));
        db.set_setting(&format!("approvals.device.{}", paired.node_id), "1").unwrap();
        assert!(crate::services::approvals::may_approve(&db, &paired.node_id));
    }
}
