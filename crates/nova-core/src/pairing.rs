//! Core side of pairing (design phase-1 §4.2 steps 3-6, nova-control §4.1): pending registry,
//! `add`, `approve`. The wire exchange is `nova_pair::connect`; certificates come from
//! `nova_pki::Ca`; everything is recorded through [`Store`].

use std::sync::{Mutex, MutexGuard};

pub use crate::services::pwa_device::Devices as PwaDevices;

use nova_pair::{Announcement, Bundle, Dialed, PairError};
use nova_pki::{Ca, IssuedCert};

use crate::storage::{
    self, App, Certificate, NewAuditEntry, Node, NodeStatus, PendingNode, PendingSource, Role,
    Store,
};

/// Pending entries expire after 24 h (§4.3).
pub const PENDING_TTL_SECS: i64 = 86_400;

#[derive(Debug, Clone)]
pub struct PairingConfig {
    /// Core address(es) put in the signed bundle (`host:port` of the mTLS listener).
    pub core_addrs: Vec<String>,
    pub pending_ttl_secs: i64,
}

impl PairingConfig {
    pub fn new(core_addrs: Vec<String>) -> Self {
        PairingConfig {
            core_addrs,
            pending_ttl_secs: PENDING_TTL_SECS,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum PairingError {
    #[error("pending node not found: {0}")]
    NotFound(String),
    #[error("pending node {0} expired; wait for a new announcement")]
    Expired(String),
    #[error("role {role} does not match the announced app {app}; nothing was sent")]
    RoleMismatch {
        app: &'static str,
        role: &'static str,
    },
    /// The pairing endpoint did not answer. A bound client closes its listener for good (§4.3),
    /// so "powered off" and "already bound to another core" look the same from here.
    #[error("node {id} is unreachable ({detail}): it may be powered off or already bound to another core; run `nova-client status` on that machine and compare its pinned core fingerprint with `nova core status`")]
    Unreachable { id: String, detail: String },
    #[error("node is bound to this core but unrecorded; run `nova-client reset` and re-approve")]
    BoundUnrecorded,
    #[error("pending fingerprint for {0} changed; review it again")]
    FingerprintChanged(String),
    #[error("issued certificate key fingerprint differs from the reviewed fingerprint for {0}")]
    IssuedKeyMismatch(String),
    #[error("El certificado cambió; comienza el emparejamiento de nuevo")]
    CertificateChanged,
    #[error("El certificado está cambiando; vuelve a intentarlo")]
    CertificateBusy,
    #[error("No se pudo leer el certificado")]
    IssuerUnavailable,
    #[error("conflict: {0}")]
    Conflict(String),
    #[error("address {addr} is unreachable: {cause}")]
    AddUnreachable { addr: String, cause: std::io::Error },
    #[error(
        "fingerprint must contain exactly 96 hex characters (colons and whitespace are allowed)"
    )]
    InvalidFingerprint,
    #[error("{0}")]
    Pair(#[from] PairError),
    #[error("pki: {0}")]
    Pki(#[from] nova_pki::Error),
    #[error("storage: {0}")]
    Store(#[from] storage::Error),
}

type Result<T> = std::result::Result<T, PairingError>;

#[cfg(test)]
thread_local! {
    static BEFORE_ISSUER: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        std::cell::RefCell::new(None);
}

async fn send_bundle_bounded<F>(send: F) -> std::result::Result<(), PairError>
where
    F: std::future::Future<Output = std::result::Result<(), PairError>>,
{
    tokio::time::timeout(std::time::Duration::from_secs(10), send)
        .await.map_err(|_| PairError::Timeout("bundle"))?
}

#[cfg(test)]
mod bundle_timeout_tests {
    use super::*;

    struct Noop;

    impl nova_pair::Announcer for Noop {
        fn announce(&self, _: &nova_pair::Announcement) -> std::io::Result<()> { Ok(()) }
        fn withdraw(&self) {}
    }

    #[tokio::test(flavor = "current_thread")]
    async fn renewal_busy_after_csr_allows_retry() {
        use std::sync::Arc;
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("core");
        let now = chrono::Utc::now().timestamp();
        crate::daemon::init::init(&dir, &["127.0.0.1".into()], now).unwrap();
        let ca = Ca::load(&dir.join("ca")).unwrap();
        let leaf = crate::daemon::server_cert::load(&dir).unwrap().der;
        let store = Mutex::new(Store::open(dir.join("core.db")).unwrap());
        let pairing = Pairing::new(&store, &ca, PairingConfig::new(vec!["127.0.0.1:1".into()]))
            .with_server_guard(dir.clone(), leaf);
        let client = nova_pair::PairingClient::open(
            &tmp.path().join("client"), nova_pair::App::Client,
            nova_pair::ClientInfo { name: "node".into(), os: "linux".into(), user: "user".into() },
        ).unwrap();
        let listener = client.start(Arc::new(Noop), "127.0.0.1:0".parse().unwrap())
            .await.unwrap();
        let pending = pairing.add(&listener.endpoint.to_string(), now).await.unwrap();
        let held = Arc::new(Mutex::new(None));
        let hook_held = held.clone();
        BEFORE_ISSUER.with(|hook| *hook.borrow_mut() = Some(Box::new(move || {
            let file = std::fs::OpenOptions::new().write(true).create(true).truncate(false)
                .open(dir.join("server/renew.lock")).unwrap();
            file.lock().unwrap();
            *hook_held.lock().unwrap() = Some(file);
        })));
        let error = pairing.approve(&pending.id, &pending.fingerprint, None, now)
            .await.unwrap_err();
        assert!(matches!(error, PairingError::CertificateBusy), "{error:?}");
        {
            let db = store.lock().unwrap();
            assert!(db.list_nodes().unwrap().is_empty());
            assert!(db.list_certificates(&pending.id).unwrap().is_empty());
            assert!(db.get_pending(&pending.id).is_ok());
        }
        assert_eq!(client.state(), nova_pair::State::Announcing);
        drop(held.lock().unwrap().take());
        pairing.approve(&pending.id, &pending.fingerprint, None, now).await.unwrap();
        listener.wait().await;
        assert_eq!(client.state(), nova_pair::State::Bound);
    }

    #[tokio::test(start_paused = true)]
    async fn bundle_exchange_is_limited_to_ten_seconds() {
        let start = tokio::time::Instant::now();
        let slow = async {
            tokio::time::sleep(std::time::Duration::from_secs(11)).await;
            Ok(())
        };
        assert!(matches!(send_bundle_bounded(slow).await, Err(PairError::Timeout("bundle"))));
        assert_eq!(start.elapsed(), std::time::Duration::from_secs(10));
    }

    #[tokio::test]
    async fn successful_bundle_exchange_is_preserved() {
        assert!(send_bundle_bounded(async { Ok(()) }).await.is_ok());
    }

    #[test]
    fn interrupted_web_exchange_records_web_actor_and_address() {
        let store = Mutex::new(Store::open(":memory:").unwrap());
        drop(WebIssuedTrace { store: &store, id: "device".into(), serial: "serial".into(),
            fingerprint: "fingerprint".into(), now: 1, armed: true,
            actor: "web:admin".into(), address: "127.0.0.1".parse().unwrap() });
        let rows = store.lock().unwrap().list_audit().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].actor, "web:admin");
        let params: serde_json::Value = serde_json::from_str(&rows[0].params_json).unwrap();
        assert_eq!(params["address"], "127.0.0.1");
        assert_eq!(rows[0].outcome, "failed: exchange interrupted");
    }
}

pub(crate) fn pki_role(r: Role) -> nova_pki::Role {
    match r {
        Role::Node => nova_pki::Role::Node,
        Role::Control => nova_pki::Role::Control,
    }
}

pub(crate) fn signed_bundle(ca: &Ca, core_addrs: &[String], id: &str, role: Role, nonce: &str, issued: &IssuedCert) -> std::result::Result<nova_pair::SignedBundle, PairError> {
    Bundle {
        node_id: id.into(), role: role.as_str().into(), nonce: nonce.into(),
        core_addrs: core_addrs.to_vec(), ca_cert: nova_pair::hex(ca.cert_der()),
        client_cert: nova_pair::hex(&issued.der),
    }.sign(ca)
}

fn app_of(a: nova_pair::App) -> App {
    match a {
        nova_pair::App::Client => App::Client,
        nova_pair::App::Control => App::Control,
    }
}

pub(crate) fn hello_id(hello: &nova_pair::Hello) -> Option<String> {
    slug(&hello.name, app_of(hello.app))
}

fn default_role(a: App) -> Role {
    match a {
        App::Client => Role::Node,
        App::Control => Role::Control,
    }
}

/// Node id from the announced name: lowercase `[a-z0-9-]` (plus `.` and `_` for nodes), other
/// characters become `-`. Design is silent on how an id is derived; a control id always
/// satisfies `^[a-z0-9-]+$` (nova-control §4.1).
fn slug(name: &str, app: App) -> Option<String> {
    let s: String = name
        .to_lowercase()
        .chars()
        .map(|c| match c {
            'a'..='z' | '0'..='9' | '-' => c,
            '.' | '_' if app == App::Client => c,
            _ => '-',
        })
        .collect();
    let s = s.trim_matches('-').chars().take(128).collect::<String>();
    (!s.is_empty()).then_some(s)
}

struct WebIssuedTrace<'a> {
    store: &'a Mutex<Store>,
    id: String,
    serial: String,
    fingerprint: String,
    now: i64,
    armed: bool,
    actor: String,
    address: std::net::IpAddr,
}

impl Drop for WebIssuedTrace<'_> {
    fn drop(&mut self) {
        if self.armed {
            let store = self.store.lock().unwrap_or_else(|error| error.into_inner());
            let _ = Pairing::audit(&store, self.now, &self.actor, "node.approve", &self.id,
                serde_json::json!({"serial":self.serial,"fingerprint":self.fingerprint,
                    "recovered":false,"address":self.address.to_string()}),
                "failed: exchange interrupted");
        }
    }
}

pub struct Pairing<'a> {
    store: &'a Mutex<Store>,
    ca: &'a Ca,
    cfg: PairingConfig,
    server_guard: Option<(std::path::PathBuf, Vec<u8>)>,
}

impl<'a> Pairing<'a> {
    /// The store sits behind a mutex that is never held across a network wait.
    pub fn new(store: &'a Mutex<Store>, ca: &'a Ca, cfg: PairingConfig) -> Self {
        Pairing { store, ca, cfg, server_guard: None }
    }

    pub(crate) fn with_server_guard(mut self, dir: std::path::PathBuf, leaf: Vec<u8>) -> Self {
        self.server_guard = Some((dir, leaf));
        self
    }

    fn db(&self) -> MutexGuard<'_, Store> {
        self.store.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn audit(
        s: &Store,
        now: i64,
        actor: &str,
        action: &str,
        id: &str,
        params: serde_json::Value,
        outcome: &str,
    ) -> storage::Result<()> {
        s.append_audit(&NewAuditEntry {
            ts: now,
            actor: actor.into(),
            action: action.into(),
            target_node: Some(id.into()),
            params_json: params.to_string(),
            outcome: outcome.into(),
        })
        .map(|_| ())
    }

    /// Records an announcement (mDNS, same-host socket or stdio relay) as a pending row. An
    /// unexpired entry with the same fingerprint is returned unchanged (announcements repeat).
    pub fn register(
        &self,
        a: &Announcement,
        source: PendingSource,
        now: i64,
    ) -> Result<PendingNode> {
        let host = a
            .endpoint
            .rsplit_once(':')
            .map_or(a.endpoint.as_str(), |h| h.0);
        self.add_pending(
            &a.name,
            &a.os,
            &a.user,
            app_of(a.app),
            &a.fingerprint,
            host,
            &a.endpoint,
            source,
            now,
        ).map(|(pending, _)| pending)
    }

    /// `nova node add <address>`: contacts the pairing listener without mDNS, learns its key and
    /// announcement and creates the same pending row (source `manual`). Binds nothing.
    pub async fn add(&self, address: &str, now: i64) -> Result<PendingNode> {
        self.add_with_ownership(address, now).await.map(|(pending, _)| pending)
    }

    pub(crate) async fn probe(address: &str) -> Result<nova_pair::Hello> {
        nova_pair::connect(address, None).await.map(|contact| contact.hello).map_err(|error| {
            match error {
                PairError::Unreachable { addr, cause } => PairingError::AddUnreachable { addr, cause },
                error => error.into(),
            }
        })
    }

    pub(crate) fn add_hello(&self, address: &str, hello: &nova_pair::Hello, now: i64)
        -> Result<(PendingNode, bool)> {
        let host = address.rsplit_once(':').map_or(address, |part| part.0);
        self.add_pending(&hello.name, &hello.os, &hello.user, app_of(hello.app),
            &hello.fingerprint, host, address, PendingSource::Manual, now)
    }

    pub(crate) async fn add_with_ownership(&self, address: &str, now: i64)
        -> Result<(PendingNode, bool)> {
        let result = match Self::probe(address).await {
            Ok(hello) => self.add_hello(address, &hello, now),
            Err(error) => Err(error),
        };
        if let Err(e) = &result {
            let _ = Self::audit(
                &self.db(),
                now,
                "operator",
                "node.add",
                address,
                serde_json::json!({"address": address}),
                &format!("failed: {e}"),
            );
        }
        result
    }

    #[allow(clippy::too_many_arguments)]
    fn add_pending(
        &self,
        name: &str,
        os: &str,
        user: &str,
        app: App,
        fp: &str,
        host: &str,
        endpoint: &str,
        source: PendingSource,
        now: i64,
    ) -> Result<(PendingNode, bool)> {
        let id = slug(name, app)
            .ok_or_else(|| PairingError::Conflict(format!("name {name:?} gives no usable id")))?;
        let result = self.db().transaction(|s| {
            let live = s.list_pending(now)?;
            if let Some(old) = live.iter().find(|p| p.fingerprint == fp) {
                if old.pairing_endpoint != endpoint {
                    let key = format!("pairing.fallback.{}", old.id);
                    let hint = serde_json::json!({"fingerprint": fp, "primary": old.pairing_endpoint, "expires_at": old.expires_at, "endpoint": endpoint}).to_string();
                    if s.get_setting(&key)?.as_deref() != Some(&hint) {
                        s.set_setting(&key, &hint)?;
                        Self::audit(s, now, "core", "pairing.pending", &old.id, serde_json::json!({"fingerprint": fp, "endpoint": endpoint}), "updated: fallback")?;
                    }
                }
                return Ok((old.clone(), false));
            }
            if s.get_node(&id).is_ok() {
                return Err(storage::Error::Constraint(format!("a node with id {id} already exists")));
            }
            // Same id, other key (the client was reset): the old row was never approved, so the
            // new announcement replaces it. Approval pins whichever fingerprint is shown at
            // approve time; nothing is transferred.
            let replaced = live.iter().find(|p| p.id == id).map(|p| p.fingerprint.clone());
            if replaced.is_some() {
                s.delete_pending(&id)?;
            }
            let p = PendingNode { parent_id: None,
                id: id.clone(), name: name.into(), address: host.into(), pairing_endpoint: endpoint.into(), inventory_json: None,
                os: os.into(), user: user.into(), fingerprint: fp.into(), app, role: None, source,
                first_seen: now, expires_at: now + self.cfg.pending_ttl_secs,
            };
            s.insert_pending(&p, now)?;
            let outcome = match &replaced {
                Some(old) => format!("replaced: fingerprint {old} -> {fp}"),
                None => "ok".to_string(),
            };
            Self::audit(s, now, "core", "pairing.pending", &id, serde_json::json!({"app": app.as_str(), "fingerprint": fp, "source": source.as_str(), "replaced_fingerprint": replaced}), &outcome)?;
            Ok((p, true))
        })
        .map_err(|e| match e {
            storage::Error::Constraint(m) => PairingError::Conflict(m),
            e => e.into(),
        });
        if let Err(e @ PairingError::Conflict(_)) = &result {
            let _ = Self::audit(
                &self.db(),
                now,
                "core",
                "pairing.pending",
                &id,
                serde_json::json!({"fingerprint": fp, "source": source.as_str()}),
                &format!("refused: {e}"),
            );
        }
        result
    }

    /// `nova node approve <id> [--role]`: refuses an expired entry and a role that disagrees
    /// with the announced app (nothing is sent), connects once to the pairing endpoint pinned to
    /// the approved fingerprint, issues the certificate from the client's CSR, sends the signed
    /// bundle, and only after the client reports Bound records node, certificate, pending
    /// removal and audit in one transaction. If recording fails the certificate is unknown to
    /// the store and therefore rejected (`cert_status` fails closed); `nova-client reset` heals.
    pub async fn approve(
        &self,
        id: &str,
        expected_fingerprint: &str,
        role: Option<Role>,
        now: i64,
    ) -> Result<Node> {
        self.approve_inner(id, expected_fingerprint, role, now, None).await
    }

    pub(crate) async fn approve_web(
        &self,
        id: &str,
        expected_fingerprint: &str,
        now: i64,
        user: &str,
        address: std::net::IpAddr,
    ) -> Result<Node> {
        self.approve_inner(id, expected_fingerprint, None, now, Some((user, address))).await
    }

    async fn approve_inner(
        &self,
        id: &str,
        expected_fingerprint: &str,
        role: Option<Role>,
        now: i64,
        web: Option<(&str, std::net::IpAddr)>,
    ) -> Result<Node> {
        let expected: String = expected_fingerprint
            .chars()
            .filter(|c| *c != ':' && !c.is_whitespace())
            .collect();
        if expected.len() != 96 || !expected.bytes().all(|c| c.is_ascii_hexdigit()) {
            self.refuse(
                id,
                now,
                &format!("refused: {}", PairingError::InvalidFingerprint),
                serde_json::json!({}),
            );
            return Err(PairingError::InvalidFingerprint);
        }
        let pending = { self.db().get_pending(id) };
        let p = match pending {
            Ok(p) => p,
            Err(e) => {
                let err = match e {
                    storage::Error::NotFound { .. } => PairingError::NotFound(id.into()),
                    e => e.into(),
                };
                self.refuse(id, now, &format!("refused: {err}"), serde_json::json!({}));
                return Err(err);
            }
        };
        if p.expires_at <= now {
            self.refuse(id, now, "refused: expired", serde_json::json!({}));
            return Err(PairingError::Expired(id.into()));
        }
        if !p.fingerprint.eq_ignore_ascii_case(&expected) {
            self.refuse(id, now, "refused: fingerprint changed", serde_json::json!({"expected_fingerprint": expected_fingerprint, "pending_fingerprint": p.fingerprint}));
            return Err(PairingError::FingerprintChanged(id.into()));
        }
        let role = role.unwrap_or_else(|| default_role(p.app));
        if role != default_role(p.app) {
            let (app, r) = (p.app.as_str(), role.as_str());
            self.refuse(
                id,
                now,
                &format!("refused: role {r} does not match app {app}"),
                serde_json::json!({}),
            );
            return Err(PairingError::RoleMismatch { app, role: r });
        }
        let node_exists = { self.db().get_node(id).is_ok() };
        if node_exists {
            let err = PairingError::Conflict(format!("a node with id {id} already exists"));
            self.refuse(id, now, &format!("refused: {err}"), serde_json::json!({}));
            return Err(err);
        }
        match self.exchange(&p, role, now, web).await {
            Ok((issued, recovered, _guard, confirmation)) => {
                self.record(&p, role, &issued, recovered, confirmation.as_deref(), now,
                    web.is_some())
                    .inspect_err(|e| {
                        // The client is Bound but the store has no record: leave a trace with
                        // the issued serial (unknown to the store, so rejected) and fingerprint.
                        self.refuse(
                            id,
                            now,
                            &format!("{}: record: {e}", if matches!(e, PairingError::FingerprintChanged(_) | PairingError::IssuedKeyMismatch(_)) { "refused" } else { "failed" }),
                            serde_json::json!({"serial": issued.serial, "fingerprint": issued.fingerprint, "recovered": recovered}),
                        );
                    })
            }
            Err(PairingError::Pair(PairError::AlreadyBound)) => {
                self.refuse(id, now, "refused: already_bound", serde_json::json!({}));
                Err(PairError::AlreadyBound.into())
            }
            Err(e @ PairingError::Unreachable { .. }) => {
                self.refuse(
                    id,
                    now,
                    "failed: unreachable",
                    serde_json::json!({"endpoint": p.pairing_endpoint}),
                );
                Err(e)
            }
            Err(e) => {
                self.refuse(id, now, &format!("failed: {e}"), serde_json::json!({}));
                Err(e)
            }
        }
    }

    /// Best effort: a refusal is audited, but the refusal itself is what matters.
    fn refuse(&self, id: &str, now: i64, outcome: &str, params: serde_json::Value) {
        let _ = Self::audit(
            &self.db(),
            now,
            "operator",
            "node.approve",
            id,
            params,
            outcome,
        );
    }

    async fn exchange(
        &self, p: &PendingNode, role: Role, now: i64, web: Option<(&str, std::net::IpAddr)>,
    ) -> Result<(IssuedCert, bool, Option<std::fs::File>, Option<String>)> {
        let primary = nova_pair::dial(&p.pairing_endpoint, Some(&p.fingerprint)).await;
        let dial_result = if matches!(primary, Err(PairError::Unreachable { .. })) {
            let fallback = self
                .db()
                .get_setting(&format!("pairing.fallback.{}", p.id))?
                .and_then(|v| serde_json::from_str::<serde_json::Value>(&v).ok())
                .filter(|v| {
                    v["fingerprint"] == p.fingerprint
                        && v["primary"] == p.pairing_endpoint
                        && v["expires_at"] == p.expires_at
                })
                .and_then(|v| v["endpoint"].as_str().map(str::to_owned));
            if let Some(endpoint) = fallback {
                nova_pair::dial(&endpoint, Some(&p.fingerprint)).await
            } else {
                primary
            }
        } else {
            primary
        };
        let dialed = dial_result.map_err(|e| match e {
            PairError::Unreachable { addr, cause } => PairingError::Unreachable {
                id: p.id.clone(),
                detail: format!("{addr}: {cause}"),
            },
            e => e.into(),
        })?;
        let mut c = match dialed {
            Dialed::Open(c) => c,
            Dialed::Bound { core_fingerprint } => {
                return if core_fingerprint == nova_pki::sha384_hex(self.ca.cert_der()) {
                    Err(PairingError::BoundUnrecorded)
                } else {
                    Err(PairError::AlreadyBound.into())
                };
            }
        };
        if app_of(c.hello.app) != p.app {
            return Err(
                PairError::Protocol("client announced another app than approved".into()).into(),
            );
        }
        let csr = c.fetch_csr().await?;
        #[cfg(test)]
        BEFORE_ISSUER.with(|hook| if let Some(hook) = hook.borrow_mut().take() { hook() });
        let (guard, confirmation) = if let Some((dir, leaf)) = &self.server_guard {
            let (guard, issuer) = match crate::daemon::server_cert::issuing_ca(dir, leaf, now) {
                Ok(value) => value,
                Err(crate::daemon::init::Error::RenewalBusy) => {
                    return Err(PairingError::CertificateBusy);
                }
                Err(crate::daemon::init::Error::ReloadPending) => {
                    return Err(PairingError::CertificateChanged);
                }
                Err(error) => {
                    eprintln!("pairing issuer failed ({}): {error}",
                        crate::daemon::serve::error_kind(&error));
                    return Err(PairingError::IssuerUnavailable);
                }
            };
            if issuer.cert_der() != self.ca.cert_der() {
                return Err(PairingError::CertificateChanged);
            }
            let current = Ca::load(&dir.join("ca"))?;
            let confirmation = (issuer.cert_der() != current.cert_der())
                .then(|| nova_pki::sha384_hex(issuer.cert_der()));
            (Some(guard), confirmation)
        } else {
            (None, None)
        };
        let issued = self.ca.issue_client(&csr, &p.id, pki_role(role), now)?;
        let bundle = signed_bundle(self.ca, &self.cfg.core_addrs, &p.id, role, &c.hello.nonce, &issued)?;
        let mut trace = web.map(|(user, address)| WebIssuedTrace {
            store: self.store, id: p.id.clone(), serial: issued.serial.clone(),
            fingerprint: issued.fingerprint.clone(), now, armed: true,
            actor: format!("web:{user}"), address,
        });
        send_bundle_bounded(c.send_bundle(&bundle)).await?;
        if let Some(trace) = &mut trace { trace.armed = false; }
        Ok((issued, false, guard, confirmation))
    }

    fn record(
        &self,
        p: &PendingNode,
        role: Role,
        c: &IssuedCert,
        recovered: bool,
        confirmation: Option<&str>,
        now: i64,
        web: bool,
    ) -> Result<Node> {
        let node = Node {
            id: p.id.clone(),
            display_name: p.name.clone(),
            parent_id: None,
            os: p.os.clone(),
            user: p.user.clone(),
            host: p.address.clone(),
            fingerprint: p.fingerprint.clone(),
            role,
            status: NodeStatus::Offline,
            bound_at: now,
            last_seen: None,
            client_version: None,
            inventory_json: None,
        };
        let key_matches = nova_pki::cert_spki_fingerprint(&c.der)? == p.fingerprint;
        let recorded = self.db().transaction(|s| {
            if !key_matches {
                return Err(storage::Error::Constraint("issued key fingerprint mismatch".into()));
            }
            if !s.delete_pending_if_fingerprint(&p.id, &p.fingerprint)? {
                return Err(storage::Error::Constraint("pending fingerprint changed".into()));
            }
            s.insert_node(&node)?;
            if web {
                s.set_setting(&format!("approvals.device.{}", p.id), "0")?;
            }
            s.insert_certificate(&Certificate {
                serial: c.serial.clone(), node_id: p.id.clone(), role, fingerprint: c.fingerprint.clone(),
                bundle_sent_at: Some(now), not_before: c.not_before, not_after: c.not_after,
                revoked_at: None, revoke_reason: None,
            })?;
            if let Some(fingerprint) = confirmation {
                crate::daemon::trust::record_confirmation(s, &p.id, fingerprint, now)?;
            }
            Self::audit(s, now, "operator", "node.approve", &p.id, serde_json::json!({"role": role.as_str(), "fingerprint": p.fingerprint, "serial": c.serial, "recovered": recovered}), "ok")
        });
        match recorded {
            Err(storage::Error::Constraint(ref message))
                if message == "issued key fingerprint mismatch" =>
            {
                return Err(PairingError::IssuedKeyMismatch(p.id.clone()))
            }
            Err(storage::Error::Constraint(ref message))
                if message == "pending fingerprint changed" =>
            {
                return Err(PairingError::FingerprintChanged(p.id.clone()))
            }
            result => result?,
        }
        Ok(node)
    }
}
