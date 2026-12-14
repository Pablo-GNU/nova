//! Client/control side: states, announce, listener, Bound store (§4.1-§4.4).

use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use nova_pki::{pairing_server_config, PkiKey};
use serde::{Deserialize, Serialize};
use tokio::net::TcpListener;
use tokio::sync::Notify;
use tokio::time::timeout;
use tokio_rustls::TlsAcceptor;

use crate::wire::{hex, is_lan, unhex, Bundle, Chan, Hello, Msg, SignedBundle, STEP_TIMEOUT};
use crate::{now, App, PairError};

/// Private key file of the client (PKCS#8 PEM, `0600`).
const KEY_FILE: &str = "identity.pem";
const BOUND_FILE: &str = "bound.json";
/// Whole budget of one pairing connection; the listener serves connections one at a time.
const CONN_BUDGET: Duration = Duration::from_secs(30);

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
    guts: Mutex<Guts>,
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
}

impl Listening {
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

fn private_write(path: &Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let tmp = path.with_extension("tmp");
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    let mut f = o.open(&tmp)?;
    f.write_all(data)?;
    f.sync_all()?;
    std::fs::rename(&tmp, path)
}

fn nonce() -> Result<String, PairError> {
    let mut b = [0u8; 32];
    aws_lc_rs::rand::fill(&mut b).map_err(|_| PairError::State("random failure".into()))?;
    Ok(hex(&b))
}

impl PairingClient {
    /// Opens (creating) the state directory (`0700`) and the keypair (`0600`). A valid
    /// `bound.json` means Bound. A state file that fails verification is an **error**, never
    /// Unpaired: silently reopening the listener would let a LAN peer re-bind the client.
    pub fn open(dir: &Path, app: App, info: ClientInfo) -> Result<Self, PairError> {
        std::fs::create_dir_all(dir)?;
        #[cfg(unix)]
        std::fs::set_permissions(dir, std::os::unix::fs::PermissionsExt::from_mode(0o700))?;
        let kp = dir.join(KEY_FILE);
        let key = if kp.exists() {
            PkiKey::load(&kp)?
        } else {
            let k = PkiKey::generate()?;
            k.save(&kp)?;
            k
        };
        let phase = match std::fs::read(dir.join(BOUND_FILE)) {
            Ok(raw) => {
                let f: BoundFile = serde_json::from_slice(&raw)
                    .map_err(|e| PairError::State(format!("{BOUND_FILE} unreadable: {e}")))?;
                let own = key.spki_fingerprint();
                Phase::Bound(Box::new(f.signed.verify(None, &own, app, f.bound_at)?))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Phase::Unpaired,
            Err(e) => return Err(e.into()),
        };
        Ok(PairingClient(Arc::new(Inner {
            dir: dir.to_owned(),
            app,
            info,
            guts: Mutex::new(Guts {
                key: Arc::new(key),
                phase,
            }),
        })))
    }

    /// SHA-384 of the public key (`nova-client fingerprint`).
    pub fn fingerprint(&self) -> String {
        self.0.guts.lock().unwrap().key.spki_fingerprint()
    }

    pub fn state(&self) -> State {
        self.status().state
    }

    pub fn status(&self) -> Status {
        let g = self.0.guts.lock().unwrap();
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

    /// Unpaired -> Announcing: binds the listener, announces, serves until one bundle is
    /// accepted, then closes the listener for good, withdraws the announcement and is Bound.
    /// Bind to a LAN address (never `0.0.0.0` by default, §5.2).
    pub async fn start(
        &self,
        announcer: Arc<dyn Announcer>,
        bind: SocketAddr,
    ) -> Result<Listening, PairError> {
        {
            let mut g = self.0.guts.lock().unwrap();
            match g.phase {
                Phase::Unpaired => g.phase = Phase::Announcing,
                Phase::Announcing => return Err(PairError::State("already announcing".into())),
                Phase::Bound(_) => return Err(PairError::AlreadyBound),
            }
        }
        let revert = |e: PairError| {
            self.0.guts.lock().unwrap().phase = Phase::Unpaired;
            e
        };
        let listener = TcpListener::bind(bind)
            .await
            .map_err(|e| revert(e.into()))?;
        let endpoint = listener.local_addr().map_err(|e| revert(e.into()))?;
        let a = Announcement {
            app: self.0.app,
            name: self.0.info.name.clone(),
            os: self.0.info.os.clone(),
            user: self.0.info.user.clone(),
            fingerprint: self.fingerprint(),
            endpoint: endpoint.to_string(),
        };
        announcer.announce(&a).map_err(|e| revert(e.into()))?;
        let (me, stop) = (self.clone(), Arc::new(Notify::new()));
        let stop2 = stop.clone();
        let task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = stop2.notified() => break,
                    r = listener.accept() => {
                        let Ok((s, peer)) = r else { continue };
                        let _ = timeout(CONN_BUDGET, me.serve_connection(s, Some(peer.ip()))).await;
                        if me.state() == State::Bound { break }
                    }
                }
            }
            drop(listener);
            announcer.withdraw();
            let mut g = me.0.guts.lock().unwrap();
            if matches!(g.phase, Phase::Announcing) {
                g.phase = Phase::Unpaired;
            }
        });
        Ok(Listening {
            endpoint,
            task,
            stop,
        })
    }

    /// Serves one pairing connection over TLS. `peer` is the remote IP when known; a non-LAN
    /// peer is refused before any bytes are exchanged. A Bound client answers `already_bound`
    /// to everything (§4.4).
    pub async fn serve_connection<S>(
        &self,
        stream: S,
        peer: Option<IpAddr>,
    ) -> Result<Served, PairError>
    where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send,
    {
        if peer.is_some_and(|p| !is_lan(p)) {
            return Err(PairError::NotLan);
        }
        let key = self.0.guts.lock().unwrap().key.clone();
        let acceptor = TlsAcceptor::from(Arc::new(pairing_server_config(&key)?));
        let tls = timeout(STEP_TIMEOUT, acceptor.accept(stream))
            .await
            .map_err(|_| PairError::Timeout("tls"))?
            .map_err(|e| PairError::Tls(e.to_string()))?;
        let mut ch = Chan::new(tls);
        if self.state() == State::Bound {
            ch.send(&Msg::AlreadyBound).await?;
            return Ok(Served::AlreadyBound);
        }
        let nonce = nonce()?;
        let hello = Hello {
            name: self.0.info.name.clone(),
            os: self.0.info.os.clone(),
            user: self.0.info.user.clone(),
            app: self.0.app,
            fingerprint: key.spki_fingerprint(),
            nonce: nonce.clone(),
        };
        ch.send(&Msg::Hello(hello)).await?;
        for _ in 0..4 {
            match ch.recv().await? {
                Msg::CsrRequest => {
                    ch.send(&Msg::Csr {
                        csr: hex(&key.csr_der()?),
                    })
                    .await?
                }
                Msg::Bundle { bundle, sig } => {
                    let signed = SignedBundle {
                        bundle: unhex(&bundle)?,
                        sig: unhex(&sig)?,
                    };
                    return match self.bind(&signed, &nonce, &key) {
                        Ok(()) => {
                            ch.send(&Msg::Bound).await?;
                            Ok(Served::Bound)
                        }
                        Err(PairError::AlreadyBound) => {
                            ch.send(&Msg::AlreadyBound).await?;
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

    fn bind(&self, signed: &SignedBundle, nonce: &str, key: &Arc<PkiKey>) -> Result<(), PairError> {
        let t = now();
        let bundle = signed.verify(Some(nonce), &key.spki_fingerprint(), self.0.app, t)?;
        let mut g = self.0.guts.lock().unwrap();
        if matches!(g.phase, Phase::Bound(_)) {
            return Err(PairError::AlreadyBound);
        }
        if !Arc::ptr_eq(&g.key, key) {
            return Err(PairError::State("key changed during pairing".into()));
        }
        let raw = serde_json::to_vec(&BoundFile {
            bound_at: t,
            signed: signed.clone(),
        })
        .map_err(|e| PairError::State(e.to_string()))?;
        private_write(&self.0.dir.join(BOUND_FILE), &raw)?;
        g.phase = Phase::Bound(Box::new(bundle));
        Ok(())
    }

    /// `nova-client reset` (§4.2 step 11, §4.3): local only. Forgets the pinned core and the
    /// certificate and returns to Unpaired. Design is silent on the keypair: it is **replaced**
    /// (new fingerprint), so the old certificate is useless without any revocation. No network.
    /// Does nothing unless Bound.
    pub fn reset(&self) -> Result<(), PairError> {
        let mut g = self.0.guts.lock().unwrap();
        if !matches!(g.phase, Phase::Bound(_)) {
            return Ok(());
        }
        let key = PkiKey::generate()?;
        std::fs::remove_file(self.0.dir.join(BOUND_FILE))?;
        key.save(&self.0.dir.join(KEY_FILE))?;
        g.key = Arc::new(key);
        g.phase = Phase::Unpaired;
        Ok(())
    }
}
