//! Client/control side: states, announce, listener, Bound store (§4.1-§4.4).

use std::collections::HashMap;
use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};
use std::time::Duration;

use nova_pki::{pairing_server_config, PkiKey};
use serde::{Deserialize, Serialize};
use tokio::net::TcpListener;
use tokio::sync::{Notify, Semaphore};
use tokio::task::JoinSet;
use tokio::time::{sleep, timeout};
use tokio_rustls::TlsAcceptor;

use crate::wire::{hex, is_lan_via, unhex, Bundle, Chan, Hello, Msg, SignedBundle, STEP_TIMEOUT};
use crate::{now, App, PairError};

/// Private key file of the client (PKCS#8 PEM, `0600`).
const KEY_FILE: &str = "identity.pem";
const BOUND_FILE: &str = "bound.json";
const PENDING_FILE: &str = "renewal.json";
/// Advisory lock file: held for the lifetime of every handle on the directory.
const LOCK_FILE: &str = "state.lock";
/// Whole budget of one pairing connection (deadline per connection).
const CONN_BUDGET: Duration = Duration::from_secs(30);
/// Concurrent pairing connections: a few stalled peers cannot starve core's approve.
const MAX_CONNS: usize = 4;
const BACKOFF_MIN: Duration = Duration::from_millis(100);
const BACKOFF_MAX: Duration = Duration::from_secs(5);
/// Accept errors kept for [`Listening::accept_errors`].
const MAX_ERRORS: usize = 32;

/// Local facts announced for review (§4.2 step 2).
#[derive(Debug, Clone)]
pub struct ClientInfo {
    pub name: String,
    pub os: String,
    pub user: String,
}

/// mDNS announcement: service `_nova-client._tcp` with these TXT records.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Announcement {
    pub app: App,
    pub name: String,
    pub os: String,
    pub user: String,
    pub fingerprint: String,
    /// `host:port` of the pairing listener.
    pub endpoint: String,
}

impl Announcement {
    pub fn txt(&self) -> Vec<(&'static str, String)> {
        vec![
            ("name", self.name.clone()),
            ("os", self.os.clone()),
            ("user", self.user.clone()),
            ("fingerprint", self.fingerprint.clone()),
            ("endpoint", self.endpoint.clone()),
            ("app", self.app.as_str().into()),
        ]
    }
}

/// mDNS behind a trait so tests need no multicast. `withdraw` is called when the listener closes.
pub trait Announcer: Send + Sync {
    fn announce(&self, a: &Announcement) -> std::io::Result<()>;
    fn withdraw(&self);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Unpaired,
    Announcing,
    Bound,
}

/// `nova-client status` data (§8.2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    pub state: State,
    pub fingerprint: String,
    pub node_id: Option<String>,
    pub role: Option<String>,
    /// SHA-384 of the pinned core CA certificate; compare with `nova core status`.
    pub core_fingerprint: Option<String>,
    pub core_addrs: Vec<String>,
}

/// Verified credentials for dialing the pinned core. Treat the key as secret.
pub struct BoundCredentials {
    pub node_id: String,
    pub role: String,
    pub ca_cert_der: Vec<u8>,
    pub ca_certs: Vec<Vec<u8>>,
    /// All authorised CA certificates before local-clock filtering.
    pub ca_certs_all: Vec<Vec<u8>>,
    pub core_addrs: Vec<String>,
    pub client_cert_chain: Vec<Vec<u8>>,
    pub key: Arc<PkiKey>,
}

impl std::fmt::Debug for BoundCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BoundCredentials")
            .field("node_id", &self.node_id)
            .field("role", &self.role)
            .field("ca_cert_der", &self.ca_cert_der)
            .field("ca_certs", &self.ca_certs)
            .field("core_addrs", &self.core_addrs)
            .field("client_cert_chain", &self.client_cert_chain)
            .field("key", &"[REDACTED]")
            .finish()
    }
}

/// CSR and single-use nonce to send to the core.
pub struct RenewalRequest {
    /// PKCS#10 CSR in DER format, using the existing identity key.
    pub csr: Vec<u8>,
    /// Fresh nonce to be copied into the signed response.
    pub nonce: String,
}

/// Opaque identifier of the exact pending file selected for a dial.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenewalToken(String);

/// Credentials selected for a dial, with their expiry and pending identity if applicable.
pub struct DialCredentials {
    pub(crate) bound_ca: Vec<u8>,
    /// Credentials to use for this connection attempt.
    pub credentials: BoundCredentials,
    /// Certificate expiry as UTC Unix seconds.
    pub not_after: i64,
    /// Token to promote or set aside after a definitive result, if pending was selected.
    pub pending: Option<RenewalToken>,
}

/// Result of one served pairing connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Served {
    Bound,
    AlreadyBound,
}

enum Phase {
    Unpaired,
    Announcing,
    Bound(Box<Bundle>),
}

struct Guts {
    key: Arc<PkiKey>,
    phase: Phase,
}

struct Inner {
    dir: PathBuf,
    app: App,
    info: ClientInfo,
    lock: Arc<DirLock>,
    trust_clock: Arc<dyn Fn() -> i64 + Send + Sync>,
    guts: Mutex<Guts>,
}

/// Ownership of one state directory: an exclusive advisory lock file (`state.lock`, released
/// when the last handle in this process is dropped) plus a gate that serializes every
/// read-modify-write of the state files inside this process (OS file locks do not separate two
/// handles of one process).
pub(crate) struct DirLock {
    _file: std::fs::File,
    gate: Mutex<()>,
    listening: AtomicBool,
}

struct ListenerOwner(Arc<Inner>);

impl Drop for ListenerOwner {
    fn drop(&mut self) {
        let mut g = self.0.guts.lock().unwrap_or_else(|e| e.into_inner());
        if matches!(g.phase, Phase::Announcing) {
            g.phase = Phase::Unpaired;
        }
        self.0.lock.listening.store(false, Ordering::Release);
    }
}

fn registry() -> &'static Mutex<HashMap<PathBuf, Weak<DirLock>>> {
    static R: OnceLock<Mutex<HashMap<PathBuf, Weak<DirLock>>>> = OnceLock::new();
    R.get_or_init(Default::default)
}

/// One lock per directory per process (handles share it); another process holding the
/// directory is an error, never a second owner.
pub(crate) fn lock_dir(dir: &Path) -> Result<Arc<DirLock>, PairError> {
    let canon = dir.canonicalize()?;
    let mut reg = registry().lock().unwrap_or_else(|e| e.into_inner());
    reg.retain(|_, w| w.strong_count() > 0);
    if let Some(l) = reg.get(&canon).and_then(Weak::upgrade) {
        return Ok(l);
    }
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create(true).truncate(false);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    let file = o.open(canon.join(LOCK_FILE))?;
    match file.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => {
            return Err(PairError::State("state directory is in use by another process".into()));
        }
        Err(std::fs::TryLockError::Error(e)) => return Err(e.into()),
    }
    let l = Arc::new(DirLock {
        _file: file,
        gate: Mutex::new(()),
        listening: AtomicBool::new(false),
    });
    reg.insert(canon, Arc::downgrade(&l));
    Ok(l)
}

/// Retry transient cross-process lock contention for background work only.
pub(crate) fn lock_dir_wait(dir: &Path) -> Result<Arc<DirLock>, PairError> {
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        match lock_dir(dir) {
            Err(PairError::State(message))
                if message == "state directory is in use by another process"
                    && std::time::Instant::now() < deadline =>
            {
                std::thread::sleep(Duration::from_millis(10));
            }
            result => return result,
        }
    }
}

/// The peer of a pairing connection, as far as the transport knows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Peer {
    pub remote: IpAddr,
    /// Address of *our* end of the connection (the interface it arrived on).
    pub local: Option<IpAddr>,
}

#[derive(Serialize, Deserialize)]
struct BoundFile {
    bound_at: i64,
    signed: SignedBundle,
}

/// One program's pairing state. Use a different state directory for the client and the control
/// of the same user.
#[derive(Clone)]
pub struct PairingClient(Arc<Inner>);

/// The running temporary listener.
pub struct Listening {
    pub endpoint: SocketAddr,
    task: tokio::task::JoinHandle<()>,
    stop: Arc<Notify>,
    errors: Arc<Mutex<Vec<String>>>,
}

impl Listening {
    /// `accept()` failures so far (oldest dropped after 32). The listener backs off 100 ms,
    /// doubling to 5 s, between consecutive failures instead of spinning.
    pub fn accept_errors(&self) -> Vec<String> {
        self.errors
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
    /// Closes the listener without binding (state returns to Unpaired).
    pub async fn stop(self) {
        self.stop.notify_one();
        let _ = self.task.await;
    }
    /// Waits until the listener closed (after a successful bind).
    pub async fn wait(self) {
        let _ = self.task.await;
    }
}

/// Publishes `data` as a **new** file at `path` (mode `0600`): a uniquely named temp file made
/// with `create_new` (never reused or truncated), fsync, then a hard link to `path`, which
/// fails if anything (file, symlink, even a dangling one) is already there.
fn publish_new(path: &Path, data: &[u8]) -> Result<(), PairError> {
    use std::io::Write;
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("state");
    let tmp = path.with_file_name(format!(".{name}.{}.tmp", nonce()?));
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    let mut f = o.open(&tmp)?;
    let res = (|| {
        f.write_all(data)?;
        f.sync_all()?;
        drop(f);
        match std::fs::hard_link(&tmp, path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Err(PairError::AlreadyBound),
            // No hard links on this filesystem: we own the directory lock, so check then rename.
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::Unsupported | std::io::ErrorKind::PermissionDenied
                ) =>
            {
                if std::fs::symlink_metadata(path).is_ok() {
                    Err(PairError::AlreadyBound)
                } else {
                    std::fs::rename(&tmp, path).map_err(Into::into)
                }
            }
            Err(e) => Err(e.into()),
        }
    })();
    let _ = std::fs::remove_file(&tmp);
    if let Some(d) = path.parent() {
        if let Ok(d) = std::fs::File::open(d) {
            let _ = d.sync_all();
        }
    }
    res
}

/// Loads the pin: only a truly absent entry is `None` (Unpaired). A symlink, directory or
/// unreadable file is an error, as is a file that fails verification.
fn read_pin(dir: &Path, key: &PkiKey, app: App) -> Result<Option<Box<Bundle>>, PairError> {
    let p = dir.join(BOUND_FILE);
    match std::fs::symlink_metadata(&p) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
        Ok(m) if !m.is_file() => Err(PairError::State(format!(
            "{BOUND_FILE} is not a regular file"
        ))),
        Ok(_) => {
            let raw = std::fs::read(&p)?;
            let f: BoundFile = serde_json::from_slice(&raw)
                .map_err(|e| PairError::State(format!("{BOUND_FILE} unreadable: {e}")))?;
            let own = key.spki_fingerprint();
            Ok(Some(Box::new(
                f.signed.verify(None, &own, app, f.bound_at)?,
            )))
        }
    }
}

fn expiry(b: &Bundle) -> Result<i64, PairError> {
    Ok(nova_pki::cert_validity(&unhex(&b.client_cert)?)?.1)
}

fn credentials(
    b: &Bundle, key: &Arc<PkiKey>, ca_certs: Vec<Vec<u8>>, ca_certs_all: Vec<Vec<u8>>,
) -> Result<BoundCredentials, PairError> {
    Ok(BoundCredentials {
        node_id: b.node_id.clone(),
        role: b.role.clone(),
        ca_cert_der: unhex(&b.ca_cert)?,
        ca_certs,
        ca_certs_all,
        core_addrs: b.core_addrs.clone(),
        client_cert_chain: vec![unhex(&b.client_cert)?],
        key: Arc::clone(key),
    })
}

// Invalid pending data is deliberately ignored; the pin remains authoritative.
fn pending(dir: &Path, key: &PkiKey, app: App, bound: &Bundle, held: &[Vec<u8>], t: i64)
    -> Option<(Vec<u8>, Bundle)> {
    let path = dir.join(PENDING_FILE);
    if !std::fs::symlink_metadata(&path).ok()?.is_file() {
        return None;
    }
    let raw = std::fs::read(path).ok()?;
    let file: BoundFile = serde_json::from_slice(&raw).ok()?;
    let b = file
        .signed
        .verify(None, &key.spki_fingerprint(), app, file.bound_at)
        .ok()?;
    let (start, end) = nova_pki::cert_validity(&unhex(&b.client_cert).ok()?).ok()?;
    let issuer = unhex(&b.ca_cert).ok()?;
    if !held.contains(&issuer)
        || b.node_id != bound.node_id
        || b.role != bound.role
        || end <= expiry(bound).ok()?
        || t < start
        || t >= end
    {
        return None;
    }
    Some((raw, b))
}

pub(crate) struct TrustAnchor {
    pub(crate) ca: Vec<u8>,
    pub(crate) identity: String,
}

fn resolve_trust(
    dir: &Path, key: &PkiKey, bound: &[u8], held: &[Vec<u8>],
    anchor: Option<&TrustAnchor>,
) -> Vec<Vec<u8>> {
    let same_identity = anchor.is_some_and(|anchor| anchor.identity == key.spki_fingerprint());
    match crate::trust::read_trust(dir, key, bound) {
        crate::trust::TrustRead::Current(cas) => cas,
        crate::trust::TrustRead::Unavailable(_kind) => {
            if same_identity && (anchor.is_some_and(|a| a.ca == bound)
                || held.iter().any(|ca| ca == bound))
            {
                held.to_vec()
            } else {
                vec![bound.to_vec()]
            }
        }
    }
}

/// Backoff after `failures` consecutive accept errors (>= 1): 100 ms doubling, capped at 5 s.
fn backoff(failures: u32) -> Duration {
    BACKOFF_MIN
        .saturating_mul(1u32 << failures.saturating_sub(1).min(6))
        .min(BACKOFF_MAX)
}

struct Accepted<S> {
    stream: S,
    peer: Option<Peer>,
}

/// Serves up to `max` connections at once until `stop` fires. `serve` returns true when the
/// client is Bound (the loop then ends). Accept errors are recorded and retried with backoff.
async fn accept_loop<S, A, AF, H, HF>(
    mut accept: A,
    serve: H,
    stop: Arc<Notify>,
    errors: Arc<Mutex<Vec<String>>>,
    max: usize,
) where
    S: Send + 'static,
    A: FnMut() -> AF,
    AF: Future<Output = std::io::Result<Accepted<S>>>,
    H: Fn(Accepted<S>) -> HF + Clone + Send + 'static,
    HF: Future<Output = bool> + Send + 'static,
{
    let (slots, mut conns, mut failures) = (Arc::new(Semaphore::new(max)), JoinSet::new(), 0u32);
    let ips = Arc::new(Mutex::new(std::collections::HashSet::new()));
    loop {
        let permit = tokio::select! {
            biased;
            _ = stop.notified() => break,
            p = slots.clone().acquire_owned() => p.expect("semaphore is never closed"),
        };
        tokio::select! {
            biased;
            _ = stop.notified() => break,
            r = accept() => match r {
                Ok(acc) => {
                    failures = 0;
                    let ip = acc.peer.map(|p| p.remote.to_canonical());
                    if let Some(ip) = ip {
                        if !ips.lock().unwrap_or_else(|e| e.into_inner()).insert(ip) {
                            let mut v = errors.lock().unwrap_or_else(|e| e.into_inner());
                            if v.len() == MAX_ERRORS { v.remove(0); }
                            v.push(format!("rejected: concurrent connection from {ip}"));
                            continue;
                        }
                    }
                    let (serve, stop, ips) = (serve.clone(), stop.clone(), ips.clone());
                    conns.spawn(async move {
                        struct IpGuard(Arc<Mutex<std::collections::HashSet<IpAddr>>>, Option<IpAddr>);
                        impl Drop for IpGuard {
                            fn drop(&mut self) {
                                if let Some(ip) = self.1 { self.0.lock().unwrap_or_else(|e| e.into_inner()).remove(&ip); }
                            }
                        }
                        let _ip = IpGuard(ips, ip);
                        let _slot = permit;
                        if serve(acc).await {
                            stop.notify_one();
                        }
                    });
                }
                Err(e) => {
                    drop(permit);
                    failures = failures.saturating_add(1);
                    {
                        let mut v = errors.lock().unwrap_or_else(|e| e.into_inner());
                        if v.len() == MAX_ERRORS {
                            v.remove(0);
                        }
                        v.push(format!("accept: {e}"));
                    }
                    tokio::select! {
                        biased;
                        _ = stop.notified() => break,
                        _ = sleep(backoff(failures)) => {}
                    }
                }
            },
        }
        while conns.try_join_next().is_some() {}
    }
}

fn nonce() -> Result<String, PairError> {
    let mut b = [0u8; 32];
    aws_lc_rs::rand::fill(&mut b).map_err(|_| PairError::State("random failure".into()))?;
    Ok(hex(&b))
}

impl PairingClient {
    /// Opens (creating) the state directory (`0700`), takes the directory's exclusive lock
    /// (`state.lock`; another process owning it is an error, handles of this process share it)
    /// and loads the keypair (`0600`) and the pin. A valid `bound.json` means Bound; only an
    /// absent entry means Unpaired. Anything else (a state file that fails verification, a
    /// symlink, a directory, an unreadable file) is an **error**: silently reopening the
    /// listener would let a LAN peer re-bind the client.
    pub fn open(dir: &Path, app: App, info: ClientInfo) -> Result<Self, PairError> {
        Self::open_with_trust_clock(dir, app, info, Arc::new(now))
    }

    /// Open with an injectable clock for trust and renewal tests. TLS uses its own clock.
    #[doc(hidden)]
    pub fn open_with_trust_clock(
        dir: &Path, app: App, info: ClientInfo, trust_clock: Arc<dyn Fn() -> i64 + Send + Sync>,
    ) -> Result<Self, PairError> {
        std::fs::create_dir_all(dir)?;
        #[cfg(unix)]
        std::fs::set_permissions(dir, std::os::unix::fs::PermissionsExt::from_mode(0o700))?;
        let lock = lock_dir(dir)?;
        let (identity, phase) = {
            let _gate = gate(&lock);
            let identity = load_or_create_identity(&dir.join(KEY_FILE))?;
            let phase = read_pin(dir, &identity, app)?.map_or(Phase::Unpaired, Phase::Bound);
            (identity, phase)
        };
        Ok(PairingClient(Arc::new(Inner {
            dir: dir.to_owned(),
            app,
            info,
            lock,
            trust_clock,
            guts: Mutex::new(Guts {
                key: Arc::new(identity),
                phase,
            }),
        })))
    }

    /// Read a durable status snapshot without locking, creating, or modifying state.
    /// Concurrent reset can cause an error rather than a consistent snapshot.
    pub fn inspect(dir: &Path, app: App) -> Result<Status, PairError> {
        let key = PkiKey::load(&dir.join(KEY_FILE))?;
        let pin = read_pin(dir, &key, app)?;
        let mut status = Status {
            state: State::Unpaired,
            fingerprint: key.spki_fingerprint(),
            node_id: None,
            role: None,
            core_fingerprint: None,
            core_addrs: vec![],
        };
        if let Some(b) = pin {
            status.state = State::Bound;
            status.node_id = Some(b.node_id.clone());
            status.role = Some(b.role.clone());
            status.core_fingerprint = Some(nova_pki::sha384_hex(&unhex(&b.ca_cert)?));
            status.core_addrs = b.core_addrs.clone();
        }
        Ok(status)
    }

    /// Reloads the durable state (identity and pin) that another handle may have changed. The
    /// caller holds the directory gate. An Announcing handle stays Announcing unless the disk
    /// says Bound.
    fn reload(&self, g: &mut Guts) -> Result<(), PairError> {
        let identity = PkiKey::load(&self.0.dir.join(KEY_FILE))?;
        if identity.spki_fingerprint() != g.key.spki_fingerprint() {
            g.key = Arc::new(identity);
        }
        match read_pin(&self.0.dir, &g.key, self.0.app)? {
            Some(b) => g.phase = Phase::Bound(b),
            None => {
                if matches!(g.phase, Phase::Bound(_)) {
                    g.phase = Phase::Unpaired;
                }
            }
        }
        Ok(())
    }

    /// Reload and verify the pin under the directory gate before exposing dial credentials.
    /// Returns `None` only when no pin exists; corrupt or unreadable state is an error.
    pub fn bound_credentials(&self) -> Result<Option<BoundCredentials>, PairError> {
        let _gate = gate(&self.0.lock);
        let mut g = self.0.guts.lock().unwrap_or_else(|e| e.into_inner());
        self.reload(&mut g)?;
        match &g.phase {
            Phase::Bound(b) => {
                let bound = unhex(&b.ca_cert)?;
                let time = (self.0.trust_clock)();
                let all = match crate::trust::read_trust(&self.0.dir, &g.key, &bound) {
                    crate::trust::TrustRead::Current(cas) => cas,
                    crate::trust::TrustRead::Unavailable(_) => {
                        eprintln!("trust unavailable at startup; using bound CA");
                        vec![bound.clone()]
                    }
                };
                let cas = crate::trust::filter_cas(&self.0.dir, &bound, &all, time);
                Ok(Some(credentials(b, &g.key, cas, all)?))
            }
            _ => Ok(None),
        }
    }

    /// Build a request from the current identity; a pin is required.
    pub fn renewal_request(&self) -> Result<RenewalRequest, PairError> {
        let _gate = gate(&self.0.lock);
        let mut g = self.0.guts.lock().unwrap_or_else(|e| e.into_inner());
        self.reload(&mut g)?;
        if !matches!(g.phase, Phase::Bound(_)) {
            return Err(PairError::State("not bound".into()));
        }
        Ok(RenewalRequest {
            csr: g.key.csr_der()?,
            nonce: nonce()?,
        })
    }

    /// Verify the response against the current pin and atomically stage it for the next dial.
    pub fn store_renewal(&self, signed: &SignedBundle, nonce: &str) -> Result<(), PairError> {
        let _gate = gate(&self.0.lock);
        let mut g = self.0.guts.lock().unwrap_or_else(|e| e.into_inner());
        self.reload(&mut g)?;
        let Phase::Bound(bound) = &g.phase else {
            return Err(PairError::State("not bound".into()));
        };
        let t = (self.0.trust_clock)();
        let b = signed.verify(Some(nonce), &g.key.spki_fingerprint(), self.0.app, t)?;
        let issuer = unhex(&b.ca_cert)?;
        let bound_ca = unhex(&bound.ca_cert)?;
        if (issuer != bound_ca && !crate::trusted_cas(&self.0.dir, &g.key, &bound_ca, t)
            .map_err(|_| PairError::State("trust storage unavailable".into()))?
            .contains(&issuer))
            || b.node_id != bound.node_id
            || b.role != bound.role
            || expiry(&b)? <= expiry(bound)?
        {
            return Err(PairError::BadBundle(
                "renewal does not match pin or expire later".into(),
            ));
        }
        let raw = serde_json::to_vec(&BoundFile {
            bound_at: t,
            signed: signed.clone(),
        })
        .map_err(|e| PairError::State(e.to_string()))?;
        nova_pki::write_secret(&self.0.dir.join(PENDING_FILE), &raw)?;
        Ok(())
    }

    /// Select pending credentials when valid, otherwise the existing pin.
    pub fn dial_credentials(&self) -> Result<Option<DialCredentials>, PairError> {
        self.dial_credentials_with_trust(&[], None)
    }

    pub(crate) fn dial_credentials_with_trust(
        &self, held: &[Vec<u8>], anchor: Option<&TrustAnchor>,
    ) -> Result<Option<DialCredentials>, PairError> {
        let _gate = gate(&self.0.lock);
        let mut g = self.0.guts.lock().unwrap_or_else(|e| e.into_inner());
        self.reload(&mut g)?;
        let Phase::Bound(bound) = &g.phase else {
            return Ok(None);
        };
        let bound_ca = unhex(&bound.ca_cert)?;
        let time = (self.0.trust_clock)();
        let all = resolve_trust(&self.0.dir, &g.key, &bound_ca, held, anchor);
        let ca_certs = crate::trust::filter_cas(&self.0.dir, &bound_ca, &all, time);
        if let Some((raw, b)) = pending(&self.0.dir, &g.key, self.0.app, bound, &ca_certs, time) {
            return Ok(Some(DialCredentials {
                bound_ca,
                credentials: credentials(&b, &g.key, ca_certs, all)?,
                not_after: expiry(&b)?,
                pending: Some(RenewalToken(nova_pki::sha384_hex(&raw))),
            }));
        }
        Ok(Some(DialCredentials {
            bound_ca,
            credentials: credentials(bound, &g.key, ca_certs, all)?,
            not_after: expiry(bound)?,
            pending: None,
        }))
    }

    /// Promote only the exact pending snapshot accepted by the core.
    pub fn promote_renewal(&self, token: &RenewalToken) -> Result<bool, PairError> {
        self.promote_renewal_with_trust(token, &std::cell::RefCell::new(Vec::new()), None)
    }

    pub(crate) fn promote_renewal_with_trust(
        &self, token: &RenewalToken, held: &std::cell::RefCell<Vec<Vec<u8>>>,
        anchor: Option<&TrustAnchor>,
    ) -> Result<bool, PairError> {
        let _gate = gate(&self.0.lock);
        let mut g = self.0.guts.lock().unwrap_or_else(|e| e.into_inner());
        self.reload(&mut g)?;
        let Phase::Bound(bound) = &g.phase else {
            return Ok(false);
        };
        let bound_ca = unhex(&bound.ca_cert)?;
        let time = (self.0.trust_clock)();
        let all = resolve_trust(&self.0.dir, &g.key, &bound_ca, &held.borrow(), anchor);
        let cas = crate::trust::filter_cas(&self.0.dir, &bound_ca, &all, time);
        held.replace(all);
        let Some((raw, bundle)) = pending(&self.0.dir, &g.key, self.0.app, bound, &cas, time) else {
            return Ok(false);
        };
        if nova_pki::sha384_hex(&raw) != token.0 {
            return Ok(false);
        }
        nova_pki::write_secret(&self.0.dir.join(BOUND_FILE), &raw)?;
        g.phase = Phase::Bound(Box::new(bundle));
        // The atomic replacement committed the promotion. An undeletable leftover is harmless:
        // it cannot be selected because its expiry is no later than the new pin.
        let _ = std::fs::remove_file(self.0.dir.join(PENDING_FILE));
        Ok(true)
    }

    /// Read the bound credentials only if the exact pending snapshot still exists.
    pub(crate) fn bound_for_pending(
        &self, token: &RenewalToken, held: &std::cell::RefCell<Vec<Vec<u8>>>,
        anchor: Option<&TrustAnchor>,
    ) -> Result<Option<DialCredentials>, PairError> {
        let _gate = gate(&self.0.lock);
        let mut g = self.0.guts.lock().unwrap_or_else(|e| e.into_inner());
        self.reload(&mut g)?;
        let Phase::Bound(bound) = &g.phase else { return Ok(None) };
        let bound_ca = unhex(&bound.ca_cert)?;
        let time = (self.0.trust_clock)();
        let all = resolve_trust(&self.0.dir, &g.key, &bound_ca, &held.borrow(), anchor);
        let cas = crate::trust::filter_cas(&self.0.dir, &bound_ca, &all, time);
        held.replace(all.clone());
        let Some((raw, _)) = pending(&self.0.dir, &g.key, self.0.app, bound, &cas, time) else {
            return Ok(None);
        };
        if nova_pki::sha384_hex(&raw) != token.0 { return Ok(None) }
        Ok(Some(DialCredentials {
            bound_ca,
            credentials: credentials(bound, &g.key, cas, all)?,
            not_after: expiry(bound)?,
            pending: None,
        }))
    }

    /// SHA-384 of the public key (`nova-client fingerprint`).
    pub fn fingerprint(&self) -> String {
        self.status().fingerprint
    }

    pub fn state(&self) -> State {
        self.status().state
    }

    /// Best effort reload first; if the disk cannot be read the in-memory state is reported.
    pub fn status(&self) -> Status {
        let _gate = gate(&self.0.lock);
        let mut g = self.0.guts.lock().unwrap_or_else(|e| e.into_inner());
        let _ = self.reload(&mut g);
        let mut s = Status {
            state: State::Unpaired,
            fingerprint: g.key.spki_fingerprint(),
            node_id: None,
            role: None,
            core_fingerprint: None,
            core_addrs: vec![],
        };
        match &g.phase {
            Phase::Unpaired => {}
            Phase::Announcing => s.state = State::Announcing,
            Phase::Bound(b) => {
                s.state = State::Bound;
                s.node_id = Some(b.node_id.clone());
                s.role = Some(b.role.clone());
                s.core_fingerprint = unhex(&b.ca_cert).ok().map(|c| nova_pki::sha384_hex(&c));
                s.core_addrs = b.core_addrs.clone();
            }
        }
        s
    }

    /// What a Bound client says to everyone (§4.4): the pinned certificate fingerprints.
    fn bound_msg(&self) -> Option<Msg> {
        let _gate = gate(&self.0.lock);
        let mut g = self.0.guts.lock().unwrap_or_else(|e| e.into_inner());
        let _ = self.reload(&mut g);
        match &g.phase {
            Phase::Bound(b) => Some(Msg::AlreadyBound {
                core: unhex(&b.ca_cert).ok().map(|c| nova_pki::sha384_hex(&c)),
                cert_fingerprint: unhex(&b.client_cert).ok().map(|c| nova_pki::sha384_hex(&c)),
            }),
            _ => None,
        }
    }

    /// Unpaired -> Announcing: reloads the durable state (a pin made through another handle or
    /// process means [`PairError::AlreadyBound`]), binds the listener, announces, serves until
    /// one bundle is accepted, then closes the listener for good, withdraws the announcement and
    /// is Bound. Up to four connections are served at once, each under a 30 s deadline.
    /// Bind to a LAN address (never `0.0.0.0` by default, §5.2).
    pub async fn start(
        &self,
        announcer: Arc<dyn Announcer>,
        bind: SocketAddr,
    ) -> Result<Listening, PairError> {
        {
            let _gate = gate(&self.0.lock);
            let mut g = self.0.guts.lock().unwrap_or_else(|e| e.into_inner());
            if matches!(g.phase, Phase::Announcing) {
                return Err(PairError::State("already announcing".into()));
            }
            self.reload(&mut g)?;
            match g.phase {
                Phase::Unpaired => {}
                Phase::Announcing => return Err(PairError::State("already announcing".into())),
                Phase::Bound(_) => return Err(PairError::AlreadyBound),
            }
            if self.0.lock.listening.swap(true, Ordering::AcqRel) {
                return Err(PairError::State("already announcing".into()));
            }
            g.phase = Phase::Announcing;
        }
        let owner = ListenerOwner(self.0.clone());
        let listener = TcpListener::bind(bind).await?;
        let endpoint = listener.local_addr()?;
        let a = Announcement {
            app: self.0.app,
            name: self.0.info.name.clone(),
            os: self.0.info.os.clone(),
            user: self.0.info.user.clone(),
            fingerprint: self.fingerprint(),
            endpoint: endpoint.to_string(),
        };
        if let Err(e) = announcer.announce(&a) {
            use std::io::Write;
            let _ = writeln!(std::io::stderr(), "pairing announcement failed: {e}");
        }
        let (me, stop) = (self.clone(), Arc::new(Notify::new()));
        let errors = Arc::new(Mutex::new(Vec::new()));
        let (stop2, errors2) = (stop.clone(), errors.clone());
        let task = tokio::spawn(async move {
            let _owner = owner;
            let l = Arc::new(listener);
            let accept = {
                let l = l.clone();
                move || {
                    let l = l.clone();
                    async move {
                        let (stream, remote) = l.accept().await?;
                        let local = stream.local_addr().ok().map(|a| a.ip());
                        Ok(Accepted {
                            stream,
                            peer: Some(Peer {
                                remote: remote.ip(),
                                local,
                            }),
                        })
                    }
                }
            };
            let serve = {
                let me = me.clone();
                move |acc: Accepted<tokio::net::TcpStream>| {
                    let me = me.clone();
                    async move {
                        let _ =
                            timeout(CONN_BUDGET, me.serve_connection_from(acc.stream, acc.peer))
                                .await;
                        me.state() == State::Bound
                    }
                }
            };
            accept_loop(accept, serve, stop2, errors2, MAX_CONNS).await;
            drop(l);
            announcer.withdraw();
        });
        Ok(Listening {
            endpoint,
            task,
            stop,
            errors,
        })
    }

    /// Serves one pairing connection over TLS. `peer` is the remote IP when known; a non-LAN
    /// peer is refused before any bytes are exchanged. Without the local address a 100.64/10
    /// peer is refused too (see [`PairingClient::serve_connection_from`]). A Bound client
    /// answers `already_bound` to everything (§4.4).
    pub async fn serve_connection<S>(
        &self,
        stream: S,
        peer: Option<IpAddr>,
    ) -> Result<Served, PairError>
    where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send,
    {
        let peer = peer.map(|remote| Peer {
            remote,
            local: None,
        });
        self.serve_connection_from(stream, peer).await
    }

    /// Like [`PairingClient::serve_connection`] with the local address of the connection: a
    /// 100.64.0.0/10 peer is accepted only when the connection arrived on that range too (the
    /// Tailscale interface); on a LAN interface that range is just some provider's CGNAT.
    pub async fn serve_connection_from<S>(
        &self,
        stream: S,
        peer: Option<Peer>,
    ) -> Result<Served, PairError>
    where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send,
    {
        if peer.is_some_and(|p| !is_lan_via(p.remote, p.local)) {
            return Err(PairError::NotLan);
        }
        let own = self
            .0
            .guts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .key
            .clone();
        let acceptor = TlsAcceptor::from(Arc::new(pairing_server_config(&own)?));
        let tls = timeout(STEP_TIMEOUT, acceptor.accept(stream))
            .await
            .map_err(|_| PairError::Timeout("tls"))?
            .map_err(|e| PairError::Tls(e.to_string()))?;
        let mut ch = Chan::new(tls);
        if let Some(m) = self.bound_msg() {
            ch.send(&m).await?;
            return Ok(Served::AlreadyBound);
        }
        let nonce = nonce()?;
        let hello = Hello {
            name: self.0.info.name.clone(),
            os: self.0.info.os.clone(),
            user: self.0.info.user.clone(),
            app: self.0.app,
            fingerprint: own.spki_fingerprint(),
            nonce: nonce.clone(),
        };
        ch.send(&Msg::Hello(hello)).await?;
        for _ in 0..4 {
            match ch.recv().await? {
                Msg::CsrRequest => {
                    ch.send(&Msg::Csr {
                        csr: hex(&own.csr_der()?),
                    })
                    .await?
                }
                Msg::Bundle { bundle, sig } => {
                    let signed = SignedBundle {
                        bundle: unhex(&bundle)?,
                        sig: unhex(&sig)?,
                    };
                    return match self.bind(&signed, &nonce, &own) {
                        Ok(()) => {
                            ch.send(&Msg::Bound).await?;
                            Ok(Served::Bound)
                        }
                        Err(PairError::AlreadyBound) => {
                            let m = self.bound_msg().unwrap_or(Msg::AlreadyBound {
                                core: None,
                                cert_fingerprint: None,
                            });
                            ch.send(&m).await?;
                            Ok(Served::AlreadyBound)
                        }
                        Err(e) => {
                            let _ = ch
                                .send(&Msg::Rejected {
                                    reason: e.to_string(),
                                })
                                .await;
                            Err(e)
                        }
                    };
                }
                _ => return Err(PairError::Protocol("unexpected message".into())),
            }
        }
        Err(PairError::Protocol("too many messages".into()))
    }

    /// For core's own gateway: issue and bind without a network or announcement.
    /// The signed bundle passes the same checks and publication as ordinary pairing.
    pub fn bind_in_process(&self, nonce: &str,
        issue: impl FnOnce(&[u8]) -> Result<SignedBundle, PairError>) -> Result<(), PairError> {
        let key = self.0.guts.lock().unwrap_or_else(|e| e.into_inner()).key.clone();
        let signed = issue(&key.csr_der()?)?;
        self.bind(&signed, nonce, &key)
    }

    /// Verifies, then publishes the pin as a *new* file under the directory gate and lock. An
    /// existing pin (made by any handle or process) is never replaced.
    fn bind(
        &self,
        signed: &SignedBundle,
        nonce: &str,
        used: &Arc<PkiKey>,
    ) -> Result<(), PairError> {
        let t = now();
        let _gate = gate(&self.0.lock);
        let mut g = self.0.guts.lock().unwrap_or_else(|e| e.into_inner());
        self.reload(&mut g)?;
        if matches!(g.phase, Phase::Bound(_)) {
            return Err(PairError::AlreadyBound);
        }
        if g.key.spki_fingerprint() != used.spki_fingerprint() {
            return Err(PairError::State("key changed during pairing".into()));
        }
        let bundle = signed.verify(Some(nonce), &used.spki_fingerprint(), self.0.app, t)?;
        let raw = serde_json::to_vec(&BoundFile {
            bound_at: t,
            signed: signed.clone(),
        })
        .map_err(|e| PairError::State(e.to_string()))?;
        remove_trust(&self.0.dir)?;
        publish_new(&self.0.dir.join(BOUND_FILE), &raw)?;
        g.phase = Phase::Bound(Box::new(bundle));
        Ok(())
    }

    /// Reset a directory without opening a client. Returns the new fingerprint, or `None`
    /// if the durable state is valid and unpaired. Invalid state is recoverable.
    pub fn reset_dir(dir: &Path, app: App) -> Result<Option<String>, PairError> {
        let lock = lock_dir(dir)?;
        let _gate = gate(&lock);
        remove_pending(dir)?;
        remove_trust(dir)?;
        let old = PkiKey::load(&dir.join(KEY_FILE)).ok();
        if let Some(key) = &old {
            if matches!(read_pin(dir, key, app), Ok(None)) {
                return Ok(None);
            }
        }
        let fresh = reset_files(dir, old.as_ref())?;
        Ok(Some(fresh.spki_fingerprint()))
    }

    /// `nova-client reset` (§4.2 step 11, §4.3): local only. Forgets the pinned core and the
    /// certificate and returns to Unpaired. Design is silent on the keypair: it is **replaced**
    /// (new fingerprint), so the old certificate is useless without any revocation. No network.
    /// Does nothing when the durable state is valid and Unpaired. Missing or corrupt identity or
    /// pin is also recoverable on a live handle. The new keypair is saved first, then `bound.json`
    /// is removed; if removal fails the cached keypair is restored. A crash between the two steps
    /// leaves a mismatched pin, so `open` fails closed.
    pub fn reset(&self) -> Result<(), PairError> {
        let _gate = gate(&self.0.lock);
        let mut g = self.0.guts.lock().unwrap_or_else(|e| e.into_inner());
        remove_pending(&self.0.dir)?;
        remove_trust(&self.0.dir)?;
        if self.reload(&mut g).is_ok() && !matches!(g.phase, Phase::Bound(_)) {
            return Ok(());
        }
        let fresh = reset_files(&self.0.dir, Some(&g.key))?;
        g.key = Arc::new(fresh);
        g.phase = Phase::Unpaired;
        Ok(())
    }
}

fn remove_trust(dir: &Path) -> Result<(), PairError> {
    match std::fs::remove_file(dir.join("trust.json")) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

fn remove_pending(dir: &Path) -> Result<(), PairError> {
    match std::fs::remove_file(dir.join(PENDING_FILE)) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

fn reset_files(dir: &Path, old: Option<&PkiKey>) -> Result<PkiKey, PairError> {
    let path = dir.join(KEY_FILE);
    let fresh = PkiKey::generate()?;
    fresh.save(&path)?;
    match std::fs::remove_file(dir.join(BOUND_FILE)) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(match old.map(|key| key.save(&path)) {
                Some(Ok(())) => e.into(),
                Some(Err(r)) => PairError::State(format!(
                    "{e}; restoring the previous keypair also failed ({r}): remove {BOUND_FILE} by hand"
                )),
                None => PairError::State(format!(
                    "{e}; previous identity unavailable: remove {BOUND_FILE} by hand"
                )),
            });
        }
    }
    Ok(fresh)
}

pub(crate) fn gate(l: &DirLock) -> MutexGuard<'_, ()> {
    l.gate.lock().unwrap_or_else(|e| e.into_inner())
}

fn load_or_create_identity(path: &Path) -> Result<PkiKey, PairError> {
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.is_file() => Ok(PkiKey::load(path)?),
        Ok(_) => Err(PairError::State(format!(
            "{KEY_FILE} is not a regular file"
        ))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let k = PkiKey::generate()?;
            k.save(path)?;
            Ok(k)
        }
        Err(e) => Err(e.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::time::Instant;

    #[test]
    fn in_process_binding_checks_nonce_and_persists_identity() {
        let dir = tempfile::tempdir().unwrap();
        let client = PairingClient::open(dir.path(), App::Control, ClientInfo {
            name: "phone".into(), os: "ios".into(), user: "pwa".into(),
        }).unwrap();
        let now = crate::now();
        let ca = nova_pki::Ca::generate(now).unwrap();
        let make = |csr: &[u8], nonce: &str| {
            let cert = ca.issue_client(csr, "pwa-12345678", nova_pki::Role::Control, now)
                .unwrap();
            crate::Bundle {
                node_id: "pwa-12345678".into(), role: "control".into(), nonce: nonce.into(),
                core_addrs: vec!["127.0.0.1:1234".into()],
                ca_cert: crate::hex(ca.cert_der()), client_cert: crate::hex(&cert.der),
            }.sign(&ca).unwrap()
        };
        assert!(client.bind_in_process("right", |csr| Ok(make(csr, "wrong"))).is_err());
        assert!(client.bound_credentials().unwrap().is_none());
        client.bind_in_process("right", |csr| Ok(make(csr, "right"))).unwrap();
        assert_eq!(client.bound_credentials().unwrap().unwrap().node_id, "pwa-12345678");
        assert!(client.bind_in_process("right", |csr| Ok(make(csr, "right"))).is_err());
        drop(client);
        assert_eq!(PairingClient::inspect(dir.path(), App::Control).unwrap().state, State::Bound);
    }

    #[test]
    fn directory_lock_waits_for_brief_external_owner() {
        use std::io::{BufRead, Write};
        use std::process::{Command, Stdio};
        const CHILD: &str = "NOVA_TEST_LOCK_DIR";
        if let Some(dir) = std::env::var_os(CHILD) {
            let file = std::fs::OpenOptions::new().write(true).create(true).truncate(false)
                .open(PathBuf::from(dir).join(LOCK_FILE)).unwrap();
            file.try_lock().unwrap();
            println!("locked");
            std::io::stdout().flush().unwrap();
            std::thread::sleep(Duration::from_millis(350));
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "client::tests::directory_lock_waits_for_brief_external_owner",
                "--nocapture"])
            .env(CHILD, dir.path()).stdout(Stdio::piped()).spawn().unwrap();
        let mut lines = std::io::BufReader::new(child.stdout.take().unwrap()).lines();
        while !lines.next().unwrap().unwrap().contains("locked") {}
        let started = std::time::Instant::now();
        let immediate = lock_dir(dir.path());
        assert!(immediate.is_err(), "interactive lock acquisition must fail immediately");
        assert!(started.elapsed() < Duration::from_millis(250));
        let lock = lock_dir_wait(dir.path());
        assert!(child.wait().unwrap().success());
        assert!(lock.is_ok(), "brief owner must not cause a permanent error");
    }

    #[test]
    fn unavailable_trust_drops_expired_held_authorities() {
        let time = crate::now();
        let current = nova_pki::Ca::generate(time - 86400).unwrap();
        let expired = nova_pki::Ca::generate(time - 11 * 365 * 86400).unwrap();
        let key = PkiKey::generate().unwrap();
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("trust.json")).unwrap();
        let held = vec![current.cert_der().to_vec(), expired.cert_der().to_vec()];
        let mut anchor = TrustAnchor {
            ca: current.cert_der().to_vec(), identity: key.spki_fingerprint(),
        };
        let actual = resolve_trust(
            dir.path(), &key, current.cert_der(), &held, Some(&anchor),
        );
        assert_eq!(actual.len(), 2);
        let filtered = crate::trust::filter_cas(dir.path(), current.cert_der(), &actual, time);
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0], current.cert_der());
        anchor.ca = expired.cert_der().to_vec();
        let all = resolve_trust(dir.path(), &key, expired.cert_der(), &held, Some(&anchor));
        let filtered = crate::trust::filter_cas(dir.path(), expired.cert_der(), &all, time);
        assert_eq!(filtered.len(), 2);
        assert!(filtered.contains(&expired.cert_der().to_vec()));
        assert!(filtered.contains(&current.cert_der().to_vec()));
    }

    #[test]
    fn unreadable_trust_recovers_after_clock_correction() {
        let time = crate::now();
        let current = nova_pki::Ca::generate(time - 86400).unwrap();
        let next = nova_pki::Ca::generate_next(time, &current).unwrap();
        let key = PkiKey::generate().unwrap();
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("trust.json")).unwrap();
        let held = vec![current.cert_der().to_vec(), next.cert_der().to_vec()];
        let anchor = TrustAnchor {
            ca: current.cert_der().to_vec(), identity: key.spki_fingerprint(),
        };
        let before = nova_pki::cert_validity(next.cert_der()).unwrap().0 - 1;
        let all = resolve_trust(dir.path(), &key, current.cert_der(), &held, Some(&anchor));
        assert_eq!(crate::trust::filter_cas(dir.path(), current.cert_der(), &all, before).len(), 1);
        let all = resolve_trust(dir.path(), &key, current.cert_der(), &all, Some(&anchor));
        assert_eq!(crate::trust::filter_cas(dir.path(), current.cert_der(), &all, time).len(), 2);
    }

    #[test]
    fn backoff_doubles_from_100ms_to_5s() {
        let v: Vec<u128> = (1..=9).map(|n| backoff(n).as_millis()).collect();
        assert_eq!(v, [100, 200, 400, 800, 1600, 3200, 5000, 5000, 5000]);
        assert_eq!(backoff(u32::MAX).as_millis(), 5000);
    }

    #[tokio::test(start_paused = true)]
    async fn accept_errors_back_off_and_are_surfaced() {
        type Fake = Accepted<tokio::io::DuplexStream>;
        let calls = Arc::new(Mutex::new(Vec::<Instant>::new()));
        let n = Arc::new(AtomicUsize::new(0));
        let (stop, errors) = (Arc::new(Notify::new()), Arc::new(Mutex::new(Vec::new())));
        let (c2, n2) = (calls.clone(), n.clone());
        let accept = move || {
            let (c, n) = (c2.clone(), n2.clone());
            async move {
                c.lock().unwrap().push(Instant::now());
                if n.fetch_add(1, Ordering::SeqCst) < 3 {
                    Err(std::io::Error::other("boom"))
                } else {
                    std::future::pending::<std::io::Result<Fake>>().await
                }
            }
        };
        let task = tokio::spawn(accept_loop(
            accept,
            |_: Fake| async { false },
            stop.clone(),
            errors.clone(),
            MAX_CONNS,
        ));
        sleep(Duration::from_secs(2)).await;
        stop.notify_one();
        task.await.unwrap();
        let t = calls.lock().unwrap().clone();
        let gaps: Vec<u128> = t.windows(2).map(|w| (w[1] - w[0]).as_millis()).collect();
        assert_eq!(gaps, [100, 200, 400]);
        assert_eq!(*errors.lock().unwrap(), ["accept: boom"; 3]);
    }
}
