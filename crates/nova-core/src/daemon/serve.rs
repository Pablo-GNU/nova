//! TLS listener with presence and queued delivery.
type LocationZoneLookup = std::sync::Arc<dyn Fn(String) -> Result<Option<chrono_tz::Tz>, ()> + Send + Sync>;
static LOCATION_ZONE_LOOKUP: std::sync::Mutex<Option<LocationZoneLookup>> = std::sync::Mutex::new(None);
static LOCATION_ZONE_DELAYS: std::sync::Mutex<Option<&'static [std::time::Duration]>> = std::sync::Mutex::new(None);
#[doc(hidden)]
pub fn set_location_zone_lookup_for_test(f: Option<LocationZoneLookup>) {
    *LOCATION_ZONE_LOOKUP.lock().unwrap_or_else(|e| e.into_inner()) = f;
}
#[doc(hidden)]
pub fn set_location_zone_delays_for_test(delays: Option<&'static [std::time::Duration]>) {
    assert!(delays.is_none_or(|d| !d.is_empty()));
    *LOCATION_ZONE_DELAYS.lock().unwrap_or_else(|e| e.into_inner()) = delays;
}
use crate::{
    runtime::{Dispatch, DispatchRequest, Runtime},
    storage::{self, Store},
};
use nova_link::{Acceptor, CertStatus, Event, HelloPolicy};
use nova_proto::{Envelope, Message};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    net::SocketAddr,
    path::PathBuf,
    sync::{atomic::{AtomicI64, Ordering}, Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::{mpsc, watch, Notify},
    task::{JoinHandle, JoinSet},
};

type Error = Box<dyn std::error::Error + Send + Sync>;

fn ignored_ntfy_warning<'a>(keys: impl IntoIterator<Item = &'a str>) -> Option<&'static str> {
    keys.into_iter().any(|key| key.starts_with("NOVA_NTFY_"))
        .then_some("ntfy is no longer used; NOVA_NTFY_* is ignored")
}

#[cfg(test)]
mod ignored_ntfy_tests {
    #[test]
    fn detects_ignored_ntfy_environment_without_values() {
        use super::ignored_ntfy_warning;
        let warning = "ntfy is no longer used; NOVA_NTFY_* is ignored";
        assert_eq!(ignored_ntfy_warning([]), None);
        assert_eq!(ignored_ntfy_warning(["OTHER"]), None);
        assert_eq!(ignored_ntfy_warning(["NOVA_NTFY_URL"]), Some(warning));
        assert_eq!(ignored_ntfy_warning(["NOVA_NTFY_TOKEN", "NOVA_NTFY_TOPIC"]),
            Some(warning));
    }
}

fn random_token() -> Result<String, Error> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| format!("token generation failed: {e}"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

async fn run_attachment_sweep(work_dir: PathBuf) {
    match tokio::task::spawn_blocking(move || crate::services::attachment_retention::sweep(&work_dir, SystemTime::now(), Duration::from_secs(30 * 86400))).await {
        Ok(Ok((removed, skipped))) => eprintln!("attachment retention: {removed} files removed, {skipped} entries skipped"),
        Ok(Err(error)) => eprintln!("attachment retention failed: {error}"),
        Err(error) => eprintln!("attachment retention task failed: {error}"),
    }
}
#[doc(hidden)]
pub const TURN_CANCEL_GRACE: Duration = Duration::from_secs(5);
const BRAIN_SETTLE: Duration = Duration::from_secs(10);
const ANNOUNCE_BRAIN_WAIT: Duration = Duration::from_secs(30);
// Announcer uses brain::ask's default 300-second timeout; allow 30 seconds for cleanup.
// Operator/MCP brain.ask permits up to 1800 seconds, plus time to settle.
pub(crate) const MAX_FOREIGN_RUN_WAIT: Duration = Duration::from_secs(1860);
const DISPATCH_SEND_TIMEOUT: Duration = Duration::from_secs(10);
const SUBSCRIBER_CLEANUP_INTERVAL: Duration = Duration::from_secs(30);
const INVENTORY_TIMEOUT: Duration = Duration::from_secs(30);

pub struct Config {
    pub state_dir: PathBuf,
    pub listen: SocketAddr,
}

pub struct AnnouncementConfig {
    pub idle: Duration,
}
impl Default for AnnouncementConfig {
    fn default() -> Self {
        Self {
            idle: Duration::from_secs(120),
        }
    }
}

#[doc(hidden)]
pub async fn start_with_announcement_config(
    config: Config,
    announcements: AnnouncementConfig,
) -> Result<ServeHandle, Error> {
    let listens = vec![config.listen];
    start_multi_with_announcement_config(config, listens, announcements).await
}

/// Start one shared core service on the given ordered addresses. Duplicate addresses are rejected;
/// the first must bind immediately, while additional addresses are retried in the background.
pub async fn start_multi(config: Config, listens: Vec<SocketAddr>) -> Result<ServeHandle, Error> {
    start_multi_with_announcement_config(config, listens, AnnouncementConfig::default()).await
}

/// Start one shared core service with explicit listener and announcement configuration.
pub async fn start_multi_with_announcement_config(
    config: Config,
    listens: Vec<SocketAddr>,
    announcements: AnnouncementConfig,
) -> Result<ServeHandle, Error> {
    start_with_hello_policy_and_announcements(
        config,
        listens,
        None,
        None,
        SUBSCRIBER_CLEANUP_INTERVAL,
        DISPATCH_SEND_TIMEOUT,
        HelloPolicy::default(),
        announcements,
    ).await
}
/// Start the core with an optional separate administration listener.
pub async fn start_with_admin(
    config: Config,
    listens: Vec<SocketAddr>,
    admin: Option<super::web::AdminConfig>,
) -> Result<ServeHandle, Error> {
    start_with_admin_and_announcements(config, listens, admin, AnnouncementConfig::default()).await
}

pub async fn start_with_admin_and_announcements(
    config: Config,
    listens: Vec<SocketAddr>,
    admin: Option<super::web::AdminConfig>,
    announcements: AnnouncementConfig,
) -> Result<ServeHandle, Error> {
    start_with_admin_error(config, listens, admin, announcements, None).await
}

/// Start core even when the administration settings could not be parsed.
pub async fn start_with_admin_error(
    config: Config,
    listens: Vec<SocketAddr>,
    admin: Option<super::web::AdminConfig>,
    announcements: AnnouncementConfig,
    admin_error: Option<&'static str>,
) -> Result<ServeHandle, Error> {
    let started = std::time::Instant::now();
    start_with_cert_options(config, listens, None, None, SUBSCRIBER_CLEANUP_INTERVAL,
        DISPATCH_SEND_TIMEOUT, HelloPolicy::default(), announcements,
        Arc::new(move || (now(), started.elapsed())),
        Duration::from_secs(12 * 3600), Arc::new(system_clock_synchronized),
        admin, admin_error).await
}

#[cfg(unix)]
struct PwaCodeAdapter {
    gateway: Arc<super::pwa::gateway::Gateway>,
    origin: String,
}

#[cfg(unix)]
impl super::operator::PwaCodes for PwaCodeAdapter {
    fn create(&self) -> Option<String> { self.gateway.new_code().ok().map(|c| c.to_string()) }
    fn cancel(&self) { self.gateway.cancel_code(); }
    fn remaining(&self) -> Option<Duration> { self.gateway.code_remaining() }
    fn origin(&self) -> &str { &self.origin }
}

/// Start core with optional PWA settings; invalid settings disable only the PWA.
pub async fn start_with_pwa(
    config: Config,
    listens: Vec<SocketAddr>,
    admin: Option<super::web::AdminConfig>,
    announcements: AnnouncementConfig,
    admin_error: Option<&'static str>,
    settings: Result<Option<super::pwa::PwaConfig>, String>,
) -> Result<ServeHandle, Error> {
    let state_dir = config.state_dir.clone();
    let mut handle = start_with_admin_error(config, listens, admin, announcements, admin_error)
        .await?;
    match settings {
        Err(_) => eprintln!("pwa: invalid listen address or Tailscale name; disabled"),
        Ok(None) => (),
        Ok(Some(pwa)) => {
            #[cfg(not(unix))]
            {
                let _ = pwa;
                eprintln!("pwa: secure gateway unavailable; disabled");
                return Ok(handle);
            }
            #[cfg(unix)]
            let pwa = {
                let bound = handle.bound_addrs.clone();
                let shared = handle.shared.clone();
                let pairing = handle.pairing.clone();
                let desktop = handle.desktop.clone();
                let presented = handle.presented.clone();
                let dir = state_dir.clone();
                let setup = tokio::task::spawn_blocking(move || {
                    let leaf = presented.lock().map_err(|_| "certificate unavailable")?.clone();
                    let address = gateway_address(&bound, &leaf)
                        .ok_or("no reachable certificate-matched device listener")?;
                    let revoke_shared = shared.clone();
                    let revoke: super::pwa::gateway::Revoke = Arc::new(move |id| {
                        super::operator::revoke_device(&revoke_shared, &pairing, &desktop, id, None)
                            .unwrap_or(false)
                    });
                    let notice_shared = shared.clone();
                    let linked: super::pwa::gateway::Linked = Arc::new(move |id, name| {
                        pwa_linked_notice(&notice_shared, id, name);
                    });
                    let gateway = super::pwa::gateway::Gateway::new(
                        &dir, presented, vec![address], revoke, linked, shared)?;
                    gateway.sweep();
                    Ok::<_, Error>(Arc::new(gateway))
                }).await;
                let gateway = match setup {
                    Ok(Ok(gateway)) => gateway,
                    _ => {
                        eprintln!("pwa: could not prepare gateway; disabled");
                        return Ok(handle);
                    }
                };
                handle.gateway = Some(gateway.clone());
                *handle.pairing.pwa.lock().unwrap_or_else(|error| error.into_inner()) =
                    Some(Arc::new(PwaCodeAdapter { gateway: gateway.clone(),
                        origin: pwa.origin() }));
                pwa.with_backend(gateway)
            };
            match crate::services::webpush::Connector::new() {
                Ok(connector) => {
                    let bell = crate::services::webpush::supervisor::Bell::for_dir(&state_dir);
                    handle.webpush_task = Some(tokio::spawn(
                        crate::services::webpush::supervisor::run(handle.shared.clone(),
                            state_dir.clone(), pwa.origin(), bell, Arc::new(connector),
                            handle.stop.subscribe())));
                }
                Err(_) => eprintln!("web push: connector unavailable"),
            }
            let stop = handle.stop.subscribe();
            #[cfg(unix)]
            let pairing = handle.pairing.clone();
            handle.pwa_task = Some(tokio::spawn(async move {
                let root = state_dir.join("pwa");
                let name = pwa.name().to_owned();
                let setup = tokio::task::spawn_blocking(move || {
                    let store = crate::services::pwa_cert::Store::new(root.clone(), &name)?;
                    if crate::services::pwa_issue::cleanup_stale(&root).is_err() {
                        eprintln!("pwa: could not clean old issuer files; continuing");
                    }
                    let issuer = Arc::new(crate::services::pwa_issue::AutoTailscale::new(root))
                        as Arc<dyn super::pwa::Issuer>;
                    Ok::<_, Error>((store, Some(issuer)))
                }).await;
                match setup {
                    Ok(Ok((store, issuer))) => super::pwa::run_with_issuer(pwa, store,
                        Arc::new(now), Duration::from_secs(60), stop, issuer).await,
                    _ => eprintln!("pwa: could not prepare private state; disabled"),
                }
                #[cfg(unix)]
                { *pairing.pwa.lock().unwrap_or_else(|error| error.into_inner()) = None; }
            }));
        }
    }
    Ok(handle)
}

#[cfg(unix)]
fn gateway_address(addresses: &[SocketAddr], leaf: &[u8]) -> Option<String> {
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, ToSocketAddrs, UdpSocket};
    use x509_parser::{extensions::GeneralName, prelude::parse_x509_certificate};
    let (rest, cert) = parse_x509_certificate(leaf).ok()?;
    if !rest.is_empty() { return None; }
    let names = cert.subject_alternative_name().ok()??;
    let mut candidates = Vec::new();
    for (index, listener) in addresses.iter().enumerate() {
        for name in &names.value.general_names {
            let (host, ips): (String, Vec<IpAddr>) = match name {
                GeneralName::IPAddress(bytes) => {
                    let ip = match *bytes {
                        [a, b, c, d] => IpAddr::V4(Ipv4Addr::new(*a, *b, *c, *d)),
                        bytes if bytes.len() == 16 => {
                            IpAddr::V6(Ipv6Addr::from(<[u8; 16]>::try_from(bytes).ok()?))
                        }
                        _ => continue,
                    };
                    (ip.to_string(), vec![ip])
                }
                GeneralName::DNSName(name) => {
                    let Ok(resolved) = (*name, listener.port()).to_socket_addrs() else { continue };
                    let ips: Vec<_> = resolved.map(|address| address.ip()).collect();
                    if ips.is_empty() || ips.iter().any(|ip| ip.is_unspecified()
                        || UdpSocket::bind(SocketAddr::new(*ip, 0)).is_err()) { continue; }
                    ((*name).to_owned(), ips)
                }
                _ => continue,
            };
            for ip in ips {
                if ip.is_unspecified() || listener.is_ipv4() != ip.is_ipv4()
                    || (!listener.ip().is_unspecified() && listener.ip() != ip) {
                    continue;
                }
                if UdpSocket::bind(SocketAddr::new(ip, 0)).is_err() { continue; }
                let address = match name {
                    GeneralName::IPAddress(_) => SocketAddr::new(ip, listener.port()).to_string(),
                    _ => format!("{host}:{}", listener.port()),
                };
                candidates.push((!ip.is_loopback(), index, address));
            }
        }
    }
    candidates.into_iter().min_by_key(|(remote, index, _)| (*remote, *index))
        .map(|(_, _, address)| address)
}

pub struct ServeHandle {
    pub local_addr: SocketAddr,
    /// Advertised addresses in configuration order; additional listeners may still be retrying.
    pub local_addrs: Vec<SocketAddr>,
    bound_addrs: Vec<SocketAddr>,
    admin_addr: watch::Receiver<Option<SocketAddr>>,
    password_hash_hook: super::web::PasswordHashHook,
    brain_jobs_override: super::web::BrainJobsOverride,
    restart_override: super::web::RestartOverride,
    #[cfg(unix)]
    providers_override: super::web::ProvidersOverride,
    restart_rx: tokio::sync::mpsc::UnboundedReceiver<i32>,
    stop: watch::Sender<bool>,
    task: JoinHandle<()>,
    pwa_task: Option<JoinHandle<()>>,
    webpush_task: Option<JoinHandle<()>>,
    #[cfg(unix)]
    backup_task: JoinHandle<()>,
    #[cfg(unix)]
    gateway: Option<Arc<super::pwa::gateway::Gateway>>,
    pub(crate) presented: Arc<Mutex<Vec<u8>>>,
    #[cfg(unix)]
    pub(crate) pairing: Arc<super::operator::PairingState>,
    pub(crate) shared: Shared,
    brain: crate::brain::supervisor::BrainSupervisor,
    brain_override: Arc<Mutex<Option<crate::brain::client::BrainClient>>>,
    brain_settle: Arc<Mutex<Duration>>,
    stt_probe_delay: Arc<Mutex<Duration>>,
    foreign_run_wait: Arc<Mutex<Duration>>,
    cancelled_turn: Arc<std::sync::atomic::AtomicBool>,
    brain_restart_observed: Arc<Notify>,
    model_panic: Arc<std::sync::atomic::AtomicBool>,
    #[cfg(unix)]
    desktop: Arc<Mutex<super::operator::DesktopState>>,
    #[cfg(unix)]
    desktop_tick: watch::Sender<Duration>,
}

/// Dispatch decision and its bounded, non-blocking result stream when accepted.
pub struct Dispatched {
    pub outcome: Dispatch,
    pub subscriber: Option<mpsc::Receiver<Envelope>>,
}

impl ServeHandle {
    pub fn pwa_code(&self) -> Option<String> {
        #[cfg(unix)]
        { self.gateway.as_ref()?.new_code().ok().map(|code| code.to_string()) }
        #[cfg(not(unix))]
        { None }
    }

    pub fn admin_addr(&self) -> Option<SocketAddr> {
        *self.admin_addr.borrow()
    }

    #[doc(hidden)]
    pub fn set_password_hash_hook_for_test(&self, hook: Arc<dyn Fn() + Send + Sync>) {
        *self.password_hash_hook.lock().unwrap() = Some(hook);
    }

    #[doc(hidden)]
    pub fn set_brain_jobs_for_test(&self, jobs: Arc<crate::brain_jobs::BrainJobs>) {
        *self.brain_jobs_override.lock().unwrap() = Some(jobs);
    }

    #[doc(hidden)]
    pub fn set_restart_for_test(&self, restart: Arc<crate::restart::RestartService>) {
        *self.restart_override.lock().unwrap() = Some(restart);
    }

    #[cfg(unix)]
    #[doc(hidden)]
    pub fn set_providers_for_test(
        &self,
        service: crate::provider_login::ProviderLogin<
            Box<dyn crate::provider_login::Launcher + Send + Sync>>,
        jobs: Arc<crate::brain_jobs::BrainJobs>,
        lock_path: PathBuf,
    ) {
        *self.providers_override.lock().unwrap() = Some(Arc::new(
            super::web_providers::WebProviders::new(service, jobs, lock_path)));
    }

    /// The binary receives the exit code and performs an orderly shutdown before exiting.
    pub fn take_restart_receiver(&mut self) -> tokio::sync::mpsc::UnboundedReceiver<i32> {
        let (_, replacement) = crate::restart::shutdown_channel();
        std::mem::replace(&mut self.restart_rx, replacement)
    }

    #[doc(hidden)]
    pub fn set_office_converter_for_test(&self, work: PathBuf, converter: Option<fn(&std::path::Path, &std::path::Path, Duration) -> Result<PathBuf, String>>) {
        crate::services::office_preview::set_converter_for_test(work, converter);
    }

    /// Return the current supervised brain client, if one is running.
    pub fn brain(&self) -> Option<crate::brain::client::BrainClient> {
        self.brain.client()
    }

    /// Inject a client for operator integration tests.
    #[doc(hidden)]
    pub fn set_brain_for_test(&self, client: crate::brain::client::BrainClient) {
        *self.brain_override.lock().unwrap() = Some(client);
    }

    #[doc(hidden)]
    pub fn clear_brain_for_test(&self) { *self.brain_override.lock().unwrap() = None; }

    #[doc(hidden)]
    pub fn panic_next_model_transaction_for_test(&self) { self.model_panic.store(true, std::sync::atomic::Ordering::SeqCst); }

    #[doc(hidden)]
    pub fn cancelled_turn_for_test(&self) -> bool { self.cancelled_turn.load(std::sync::atomic::Ordering::SeqCst) }

    /// Override the settlement deadline in integration tests.
    #[doc(hidden)]
    pub fn set_brain_settle_timeout_for_test(&self, timeout: Duration) {
        *self.brain_settle.lock().unwrap() = timeout;
    }

    /// Delay STT probe results in integration tests.
    #[doc(hidden)]
    pub fn set_stt_probe_delay_for_test(&self, delay: Duration) {
        *self.stt_probe_delay.lock().unwrap() = delay;
    }

    #[doc(hidden)]
    pub fn set_foreign_run_wait_for_test(&self, timeout: Duration) {
        *self.foreign_run_wait.lock().unwrap() = timeout;
    }

    /// Observe settlement-triggered supervisor restart requests in integration tests.
    #[doc(hidden)]
    pub fn brain_restart_observer_for_test(&self) -> Arc<Notify> { self.brain_restart_observed.clone() }

    /// Inject a client with an isolated supervisor-owned conversation directory for tests.
    #[doc(hidden)]
    pub fn set_brain_with_sessions_for_test(&self, client: crate::brain::client::BrainClient, sessions: PathBuf) {
        self.set_brain_for_test(client.with_sessions(sessions));
    }

    /// Dispatch and subscribe atomically with respect to connection lifecycle events.
    pub async fn dispatch(
        &self,
        request: DispatchRequest,
        envelope: Envelope,
    ) -> Result<Dispatched, Error> {
        dispatch(&self.shared, request, envelope, "core").await
    }

    #[doc(hidden)]
    pub fn inject_attention_lag_for_test(&self, id: &str, fail: bool) {
        if let Some(entry) = self.shared.lock().unwrap().7.get(id) {
            entry.lag_test.fail.store(fail, std::sync::atomic::Ordering::SeqCst);
            entry.lag_test.notify.notify_one();
        }
    }

    #[doc(hidden)]
    pub fn fill_priority_on_withdrawal_for_test(&self, id: &str) -> Arc<std::sync::atomic::AtomicBool> {
        let guard = self.shared.lock().unwrap();
        let hook = &guard.7.get(id).expect("control connected").lag_test;
        hook.fill_on_withdrawal.store(true, std::sync::atomic::Ordering::SeqCst);
        hook.pending_observed.clone()
    }

    /// Test hook for desktop expiry timing.
    #[cfg(unix)]
    #[doc(hidden)]
    pub fn set_desktop_expiry_for_test(&self, idle: Duration, tick: Duration) {
        assert!(!tick.is_zero());
        self.desktop.lock().unwrap().set_idle_limit(idle);
        self.desktop_tick.send_replace(tick);
    }

    /// Test hook for the standing desktop permission limit.
    #[cfg(unix)]
    #[doc(hidden)]
    pub fn set_desktop_permission_limit_for_test(&self, limit: Duration) {
        self.desktop.lock().unwrap().set_permission_limit(limit);
    }

    /// Test hook for the desktop open acknowledgement deadline.
    #[cfg(unix)]
    #[doc(hidden)]
    pub fn set_desktop_ack_timeout_for_test(&self, timeout: Duration) {
        self.desktop.lock().unwrap().set_ack_timeout(timeout);
    }

    /// Test hook for the uncollected desktop grant deadline.
    #[cfg(unix)]
    #[doc(hidden)]
    pub fn set_desktop_grant_timeout_for_test(&self, timeout: Duration) {
        self.desktop.lock().unwrap().set_grant_timeout(timeout);
    }

    /// Test hook for terminal desktop ticket retention.
    #[cfg(unix)]
    #[doc(hidden)]
    pub fn set_desktop_terminal_ttl_for_test(&self, timeout: Duration) {
        self.desktop.lock().unwrap().set_terminal_ttl(timeout);
    }

    /// Test hook for the desktop confirmation deadline.
    #[cfg(unix)]
    #[doc(hidden)]
    pub fn set_desktop_pending_for_test(&self, pending: Duration) {
        self.desktop.lock().unwrap().set_pending_limit(pending);
    }

    /// Test hook for shortening the inventory response deadline.
    #[doc(hidden)]
    pub fn set_inventory_timeout(&self, timeout: Duration) {
        self.shared.lock().unwrap().6 = timeout;
    }

    /// Test hook for inspecting cancellation cleanup.
    #[doc(hidden)]
    pub fn has_subscriber(&self, id: &str) -> bool {
        self.shared.lock().unwrap().2.contains_key(id)
    }

    pub async fn finished(&mut self) -> Result<(), tokio::task::JoinError> {
        (&mut self.task).await
    }

    pub async fn shutdown(self) {
        #[cfg(unix)]
        { *self.pairing.pwa.lock().unwrap_or_else(|error| error.into_inner()) = None; }
        let _ = self.stop.send(true);
        let pwa = async {
            #[cfg(unix)]
            let gateway = async { if let Some(gateway) = self.gateway { gateway.stop().await; } };
            #[cfg(not(unix))]
            let gateway = async {};
            let listener = async { if let Some(task) = self.pwa_task { let _ = task.await; } };
            tokio::join!(gateway, listener);
        };
        let webpush = async { if let Some(task) = self.webpush_task { let _ = task.await; } };
        let core = async { let _ = self.task.await; };
        #[cfg(unix)]
        let backup = async { let _ = self.backup_task.await; };
        #[cfg(not(unix))]
        let backup = async {};
        tokio::join!(core, pwa, webpush, backup);
    }
}
pub(crate) async fn dispatch(
    shared: &Shared,
    request: DispatchRequest,
    envelope: Envelope,
    actor: &str,
) -> Result<Dispatched, Error> {
    dispatch_marked(shared, request, envelope, actor, None).await
}

pub(crate) async fn dispatch_marked(
    shared: &Shared,
    request: DispatchRequest,
    envelope: Envelope,
    actor: &str,
    handed_off: Option<&std::sync::atomic::AtomicBool>,
) -> Result<Dispatched, Error> {
    let saved = nova_proto::decode_frame(&request.request_json)?;
    if request.task_id != envelope.id
        || request.node_id != envelope.node
        || request.kind != envelope.message.type_name()
        || serde_json::to_value(&saved)? != serde_json::to_value(&envelope)?
    {
        return Err(
            storage::Error::InvalidState("dispatch request and envelope differ".into()).into(),
        );
    }
    // File payloads are transient: dispatch must never persist chunk content in task records.
    let mut request = request;
    if let Message::FileChunk(_) = &envelope.message {
        if request.queue_ttl_secs.is_some() {
            return Err(storage::Error::InvalidState("file chunks cannot be queued".into()).into());
        }
        let mut redacted = envelope.clone();
        if let Message::FileChunk(chunk) = &mut redacted.message { chunk.data.clear(); }
        request.request_json = serde_json::to_string(&redacted)?;
    }
    let (mut outcome, mut subscriber, sender, mut cancellation, send_timeout, session_node) = {
        let mut guard = shared
            .lock()
            .map_err(|_| storage::Error::InvalidState("serve lock poisoned".into()))?;
        // Keep the node lookup in the same transaction as dispatch: a lookup
        // failure must roll back a newly Running task before a guard exists.
        let (outcome, session_node) = guard.0.transaction(|store| {
            let outcome = Runtime::for_actor(store, actor).dispatch(request, now())?;
            let session_node = match &outcome {
                Dispatch::Deliver(task) => {
                    let node = store.get_node(&task.node_id)?;
                    node.parent_id.unwrap_or(node.id)
                }
                _ => String::new(),
            };
            Ok((outcome, session_node))
        })?;
        let subscriber = match &outcome {
            Dispatch::Deliver(task) | Dispatch::Queued(task) => {
                let (sender, receiver) = mpsc::channel(64);
                guard.2.insert(task.id.clone(), sender);
                Some(receiver)
            }
            Dispatch::Rejected { .. } => None,
        };
        let sender = guard.1.get(&session_node).map(|s| s.sender.clone());
        let cancellation = if let Dispatch::Deliver(task) = &outcome {
            guard.3.insert(task.id.clone());
            Some(DispatchGuard {
                shared: shared.clone(),
                id: task.id.clone(),
                node: task.node_id.clone(),
                armed: true,
            })
        } else {
            None
        };
        (
            outcome,
            subscriber,
            sender,
            cancellation,
            guard.4,
            session_node,
        )
    };
    if let Dispatch::Deliver(task) = &outcome {
        let id = task.id.clone();
        let node = task.node_id.clone();
        let cancellation = cancellation.as_mut().expect("deliver guard");
        let deadline = tokio::time::Instant::now() + send_timeout;
        let mut sender = sender;
        let mut envelope = envelope;
        let failure = loop {
            if let Some(current) = sender.take() {
                match tokio::time::timeout_at(deadline, current.send(envelope)).await {
                    Ok(Ok(())) => {
                        // The session owns the envelope now, even if the lock is poisoned.
                        if let Some(marker) = handed_off {
                            marker.store(true, std::sync::atomic::Ordering::Relaxed);
                        }
                        cancellation.armed = false;
                        let mut guard = shared.lock().unwrap_or_else(|e| e.into_inner());
                        guard.3.remove(&id);
                        if !guard.1.contains_key(&session_node) {
                            close_subscriber(&mut guard.2, &id, "node went offline");
                        }
                        break None;
                    }
                    Ok(Err(error)) => {
                        envelope = error.0;
                        let guard = shared.lock().map_err(|_| {
                            storage::Error::InvalidState("serve lock poisoned".into())
                        })?;
                        match guard.1.get(&session_node) {
                            Some(entry) if !entry.sender.same_channel(&current) => {
                                sender = Some(entry.sender.clone());
                            }
                            _ => break Some((guard, true)),
                        }
                    }
                    Err(_) => {
                        let guard = shared.lock().map_err(|_| {
                            storage::Error::InvalidState("serve lock poisoned".into())
                        })?;
                        let gone = guard
                            .1
                            .get(&session_node)
                            .is_none_or(|entry| entry.sender.is_closed());
                        break Some((guard, gone));
                    }
                }
            } else {
                let guard = shared
                    .lock()
                    .map_err(|_| storage::Error::InvalidState("serve lock poisoned".into()))?;
                match guard.1.get(&session_node) {
                    Some(entry) if !entry.sender.is_closed() => sender = Some(entry.sender.clone()),
                    _ => break Some((guard, true)),
                }
            }
        };
        if let Some((mut guard, gone)) = failure {
            if gone {
                Runtime::new(&guard.0).node_offline(&node, "session missing", now())?;
            }
            let recovered = Runtime::new(&guard.0).requeue_undelivered(
                &node,
                std::slice::from_ref(&id),
                now(),
            )?;
            let task = recovered.into_iter().next().ok_or_else(|| {
                storage::Error::InvalidState("undelivered task was not recovered".into())
            })?;
            outcome = if task.state == storage::TaskState::Queued {
                Dispatch::Queued(task)
            } else {
                guard.2.remove(&id);
                subscriber = None;
                Dispatch::Rejected {
                    code: if gone {
                        nova_proto::ErrorCode::Offline
                    } else {
                        nova_proto::ErrorCode::Busy
                    },
                    message: format!("node {node} delivery failed"),
                }
            };
            guard.3.remove(&id);
            cancellation.armed = false;
        }
    }
    Ok(Dispatched {
        outcome,
        subscriber,
    })
}
#[cfg(test)]
mod proxy_usage_logging_test {
    #[test]
    fn proxy_resolver_rechecks_home_assistant_setting() {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::storage::Store::open_in_memory().unwrap();
        let input = crate::storage::McpInput { id:"one".into(),name:"one".into(),kind:"remote".into(),description:String::new(),enabled:true,command:None,args:vec![],url:Some("https://example.com/connector".into()),env:Default::default(),headers:Default::default(),network:true,binds:vec![],created_at:1,updated_at:1 };
        crate::storage::McpStore::new(&db, dir.path()).create(&input).unwrap();
        let mut failures = Default::default(); let mut usage = Default::default();
        assert!(!super::proxy_resolve(&db, dir.path(), "one", &mut failures, &mut usage).unwrap().guard_home_assistant);
        db.set_setting("approvals.home_assistant", "https://example.com:443").unwrap();
        assert!(super::proxy_resolve(&db, dir.path(), "one", &mut failures, &mut usage).unwrap().guard_home_assistant);
        db.set_setting("approvals.home_assistant", "https://other.example").unwrap();
        assert!(!super::proxy_resolve(&db, dir.path(), "one", &mut failures, &mut usage).unwrap().guard_home_assistant);
    }

    #[test]
    fn usage_failure_is_logged_once_until_recovery() {
        if std::env::var_os("NOVA_PROXY_USAGE_LOG_CHILD").is_some() {
            let dir=tempfile::tempdir().unwrap(); let path=dir.path().join("db");
            let db=crate::storage::Store::open(&path).unwrap();
            let vault=crate::services::secret_store::SecretStore::new(&db,dir.path());
            vault.create("TOKEN","value",vec![crate::services::secret_store::Destination::parse("https://example.com").unwrap()],"test",1).unwrap();
            let input=crate::storage::McpInput { id:"one".into(),name:"one".into(),kind:"remote".into(),description:String::new(),enabled:true,command:None,args:vec![],url:Some("https://example.com/mcp".into()),env:Default::default(),headers:std::collections::BTreeMap::from([("Authorization".into(),Some("${secret:TOKEN}".into()))]),network:true,binds:vec![],created_at:1,updated_at:1 };
            crate::storage::McpStore::new(&db,dir.path()).create(&input).unwrap();
            let readonly=crate::storage::Store::open_read_only(&path).unwrap(); let mut failures=Default::default(); let mut usage_failures=Default::default();
            for store in [&readonly,&readonly,&db,&readonly] { assert!(super::proxy_resolve(store,dir.path(),"one",&mut failures,&mut usage_failures).is_some()); }
            return;
        }
        let output=std::process::Command::new(std::env::current_exe().unwrap()).args(["--exact","daemon::serve::proxy_usage_logging_test::usage_failure_is_logged_once_until_recovery","--nocapture"]).env("NOVA_PROXY_USAGE_LOG_CHILD","1").output().unwrap();
        assert!(output.status.success(),"{}",String::from_utf8_lossy(&output.stderr));
        let stderr=String::from_utf8(output.stderr).unwrap();
        assert_eq!(stderr.matches("mcp proxy: server one: no se pudo registrar el uso del secreto").count(),2,"{stderr}");
    }
}
fn proxy_resolve(store:&Store, dir:&std::path::Path, id:&str, failures:&mut std::collections::BTreeMap<String,String>, usage_failures:&mut std::collections::BTreeSet<String>) -> Option<super::mcp_proxy::Upstream> {
    let mcp=storage::McpStore::new(store,dir);
    let server=mcp.get(id).ok()?;
    if !server.enabled || server.kind != "remote" { failures.remove(id); return None; }
    let resolved=match mcp.resolved(id) {
        Ok(resolved)=>{ failures.remove(id); resolved },
        Err(error)=>{
            let reason=crate::services::secret_store::safe_reference_error(&error);
            if failures.get(id)!=Some(&reason) { eprintln!("mcp proxy: server {id} unavailable: {reason}"); failures.insert(id.into(),reason); }
            return None;
        }
    };
    let vault=crate::services::secret_store::SecretStore::new(store,dir);
    if !resolved.used_secrets.is_empty() {
        let mut failed=false;
        for name in &resolved.used_secrets { if vault.mark_used(name,now()).is_err() { failed=true; } }
        if failed {
            if usage_failures.insert(id.into()) { eprintln!("mcp proxy: server {id}: no se pudo registrar el uso del secreto"); }
        } else { usage_failures.remove(id); }
    }
    let url = resolved.server.url?;
    let home_assistant = store.get_setting("approvals.home_assistant").ok()?;
    let guarded = crate::services::action_policy::guard_home_assistant_mcp(&url, home_assistant.as_deref());
    Some(super::mcp_proxy::Upstream { url, headers:resolved.headers.into_iter().collect(), secret_values:resolved.secret_values, guard_home_assistant: guarded, audit_blocked: None })
}

pub(crate) fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

struct CertTime(Arc<dyn Fn() -> (i64, Duration) + Send + Sync>);
impl std::fmt::Debug for CertTime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CertTime")
    }
}
impl tokio_rustls::rustls::time_provider::TimeProvider for CertTime {
    fn current_time(&self) -> Option<rustls_pki_types::UnixTime> {
        let seconds = (self.0)().0.try_into().ok()?;
        Some(rustls_pki_types::UnixTime::since_unix_epoch(Duration::from_secs(seconds)))
    }
}

/// Start the listener and reset stale presence before accepting connections.
pub async fn start(config: Config) -> Result<ServeHandle, Error> {
    start_with_outbound_gate(config, None, None).await
}

/// Test-only hook: pause outbound requests while still handling disconnects and replacements.
pub async fn start_with_outbound_gate(
    config: Config,
    gate: Option<watch::Receiver<bool>>,
    handoff: Option<Arc<tokio::sync::Notify>>,
) -> Result<ServeHandle, Error> {
    start_with_cleanup_interval(
        config,
        gate,
        handoff,
        SUBSCRIBER_CLEANUP_INTERVAL,
        DISPATCH_SEND_TIMEOUT,
    )
    .await
}

/// Test hook for a shorter subscriber cleanup interval.
pub async fn start_with_cleanup_interval(
    config: Config,
    gate: Option<watch::Receiver<bool>>,
    handoff: Option<Arc<tokio::sync::Notify>>,
    cleanup_interval: Duration,
    send_timeout: Duration,
) -> Result<ServeHandle, Error> {
    start_with_hello_policy(
        config,
        gate,
        handoff,
        cleanup_interval,
        send_timeout,
        HelloPolicy::default(),
    )
    .await
}

/// Test hook for a custom hello policy.
#[doc(hidden)]
pub async fn start_with_hello_policy(
    config: Config,
    gate: Option<watch::Receiver<bool>>,
    handoff: Option<Arc<tokio::sync::Notify>>,
    cleanup_interval: Duration,
    send_timeout: Duration,
    policy: HelloPolicy,
) -> Result<ServeHandle, Error> {
    let listens = vec![config.listen];
    start_with_hello_policy_and_announcements(
        config,
        listens,
        gate,
        handoff,
        cleanup_interval,
        send_timeout,
        policy,
        AnnouncementConfig::default(),
    )
    .await
}

async fn start_with_hello_policy_and_announcements(
    config: Config,
    listens: Vec<SocketAddr>,
    gate: Option<watch::Receiver<bool>>,
    handoff: Option<Arc<tokio::sync::Notify>>,
    cleanup_interval: Duration,
    send_timeout: Duration,
    policy: HelloPolicy,
    announcements: AnnouncementConfig,
) -> Result<ServeHandle, Error> {
    let started = std::time::Instant::now();
    start_with_cert_options(
        config, listens, gate, handoff, cleanup_interval, send_timeout, policy,
        announcements, Arc::new(move || (now(), started.elapsed())),
        Duration::from_secs(12 * 3600), Arc::new(system_clock_synchronized), None, None,
    ).await
}

/// Start with an injected server certificate clock and check period for tests.
#[doc(hidden)]
pub async fn start_with_server_cert_clock(
    config: Config,
    clock: Arc<dyn Fn() -> i64 + Send + Sync>,
    period: Duration,
) -> Result<ServeHandle, Error> {
    let started = std::time::Instant::now();
    start_with_server_cert_clocks(config, Arc::new(move || (clock(), started.elapsed())), period)
        .await
}

/// Start with injected wall and monotonic clocks for certificate checks.
#[doc(hidden)]
pub async fn start_with_server_cert_clocks(
    config: Config,
    clock: Arc<dyn Fn() -> (i64, Duration) + Send + Sync>,
    period: Duration,
) -> Result<ServeHandle, Error> {
    start_with_server_cert_clocks_and_sync(
        config, clock, Arc::new(system_clock_synchronized), period,
    ).await
}

/// Start with injected clocks and kernel synchronization status.
#[doc(hidden)]
pub async fn start_with_server_cert_clocks_and_sync(
    config: Config,
    clock: Arc<dyn Fn() -> (i64, Duration) + Send + Sync>,
    synchronized: Arc<dyn Fn() -> bool + Send + Sync>,
    period: Duration,
) -> Result<ServeHandle, Error> {
    let listens = vec![config.listen];
    start_with_cert_options(
        config, listens, None, None, SUBSCRIBER_CLEANUP_INTERVAL,
        DISPATCH_SEND_TIMEOUT, HelloPolicy::default(), AnnouncementConfig::default(),
        clock, period, synchronized, None, None,
    ).await
}

#[allow(unsafe_code)]
fn system_clock_synchronized() -> bool {
    #[cfg(target_os = "linux")]
    {
        let mut status = std::mem::MaybeUninit::<libc::timex>::zeroed();
        // SAFETY: zeroed modes requests a read-only query into a correctly sized buffer.
        let result = unsafe { libc::adjtimex(status.as_mut_ptr()) };
        if result < 0 { return false; }
        // SAFETY: a successful adjtimex call initialized the supplied timex structure.
        let status = unsafe { status.assume_init() };
        status.status & libc::STA_UNSYNC == 0
    }
    #[cfg(not(target_os = "linux"))]
    { false }
}

async fn start_with_cert_options(
    config: Config,
    listens: Vec<SocketAddr>,
    gate: Option<watch::Receiver<bool>>,
    handoff: Option<Arc<tokio::sync::Notify>>,
    cleanup_interval: Duration,
    send_timeout: Duration,
    policy: HelloPolicy,
    announcements: AnnouncementConfig,
    cert_clock: Arc<dyn Fn() -> (i64, Duration) + Send + Sync>,
    cert_period: Duration,
    clock_synchronized: Arc<dyn Fn() -> bool + Send + Sync>,
    admin: Option<super::web::AdminConfig>,
    supplied_admin_error: Option<&'static str>,
) -> Result<ServeHandle, Error> {
    let names: Vec<_> = std::env::vars_os().map(|(key, _)| key.to_string_lossy().into_owned())
        .collect();
    if let Some(warning) = ignored_ntfy_warning(names.iter().map(String::as_str)) {
        eprintln!("{warning}");
    }
    let started_at = now();
    let admin_error = supplied_admin_error.or_else(|| admin.as_ref().and_then(|admin| {
        if super::web::parse_listen(&admin.listen.to_string()).is_err() {
            Some("dirección de administración no válida")
        } else if !super::web::valid_admin_net(admin.listen, (admin.net.0, admin.net.1)) {
            Some("red de administración no válida")
        } else if admin.limits.handshake.is_zero() || admin.limits.headers.is_zero()
            || admin.limits.idle.is_zero() || admin.limits.credential_poll.is_zero()
            || admin.limits.bind_retry.is_zero() {
            Some("tiempos de administración no válidos")
        } else {
            None
        }
    }));
    if let Some(error) = admin_error {
        eprintln!("admin web: {error}");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if std::fs::metadata(&config.state_dir)?.permissions().mode() & 0o077 != 0 {
            return Err(format!(
                "state directory must be private (mode 0700): {}",
                config.state_dir.display()
            )
            .into());
        }
    }
    let store = Store::open(config.state_dir.join("core.db"))?;
    let zone_recalculation_pending = super::time_zone_ops::load(&store, &config.state_dir, now());
    let (cert_now, cert_monotonic) = cert_clock();
    #[cfg(unix)]
    if let Err(error) = super::ca_retire::retire_at_start(
        &config.state_dir, &store, cert_now, clock_synchronized(),
    ) {
        eprintln!("CA retirement failed: {error}");
    }
    let ca = pem::parse(std::fs::read(config.state_dir.join("ca/ca.crt"))?)?.into_contents();
    let mut loaded = super::server_cert::load(&config.state_dir)?;
    let previous = loaded.clone();
    let mut renewed_at_start = None;
    let mut startup_renewal_failed = false;
    let mut startup_clock_logged = false;
    let mut renewed_tls = None;
    let renewal = super::server_cert::renew_if_due_with(
        &config.state_dir, &loaded, cert_now, |next| {
            let roots = super::server_cert::client_roots(&config.state_dir, next, cert_now)?;
            renewed_tls = Some(super::server_cert::tls_config_with_clock(
                &config.state_dir, next, &roots, Some(Arc::new(CertTime(cert_clock.clone()))),
            )?);
            Ok(())
        },
    );
    match renewal {
        Ok(super::server_cert::Outcome::Renewed(next)) => {
            renewed_at_start = Some(next.not_after);
            loaded = next;
        }
        Ok(super::server_cert::Outcome::ChangedOnDisk(next)) => loaded = next,
        Ok(super::server_cert::Outcome::ClockNotCredible) => {
            startup_clock_logged = true;
            eprintln!("server certificate renewal: clock is earlier than certificate validity");
        }
        Ok(super::server_cert::Outcome::NotDue) => (),
        Err(error) => {
            startup_renewal_failed = !matches!(error, super::init::Error::RenewalBusy);
            eprintln!("server certificate renewal failed: {error}");
        }
    }
    let (selected, _tls) = match renewed_tls {
        Some(tls) => (loaded.clone(), tls),
        None => select_startup_server_tls(&previous, &loaded, |candidate| {
            let roots = startup_client_roots(&config.state_dir, candidate, cert_now, &ca);
            super::server_cert::tls_config_with_clock(&config.state_dir, candidate, &roots,
                Some(Arc::new(CertTime(cert_clock.clone()))))
        })?,
    };
    loaded = selected;
    if let Some(not_after) = renewed_at_start {
        let date = chrono::DateTime::from_timestamp(not_after, 0)
            .map(|date| date.to_rfc3339()).unwrap_or_else(|| not_after.to_string());
        eprintln!("server certificate renewed, valid until {date}");
        let audit = storage::NewAuditEntry {
            ts: cert_now,
            actor: "core".into(),
            action: "cert.server.reissue".into(),
            target_node: None,
            params_json: serde_json::json!({"not_after": not_after}).to_string(),
            outcome: "ok".into(),
        };
        if let Err(error) = store.append_audit(&audit) {
            eprintln!("server certificate renewal audit failed: {error}");
        }
    }
    crate::services::approvals::initialize(&store)?;
    super::pending_actions::recover(&store, now())?;
    for warning in store.warnings() {
        eprintln!("store: {warning}");
    }
    if listens.first() != Some(&config.listen) {
        return Err("listener list must start with the configured listen address".into());
    }
    let mut seen = HashSet::new();
    for addr in &listens {
        if !seen.insert(*addr) { return Err(format!("duplicate listener address: {addr}").into()); }
    }
    let first = TcpListener::bind(config.listen).await.map_err(|e| std::io::Error::new(e.kind(), format!("bind {}: {e}", config.listen)))?;
    let local_addr = first.local_addr()?;
    let mut local_addrs = vec![local_addr];
    let mut listeners = vec![first];
    let mut pending = Vec::new();
    for addr in listens.into_iter().skip(1) {
        match TcpListener::bind(addr).await {
            Ok(listener) => { local_addrs.push(listener.local_addr()?); listeners.push(listener); }
            Err(e) => { eprintln!("additional listener {addr} bind failed: {e}; retrying in background"); local_addrs.push(addr); pending.push(addr); }
        }
    }
    let bound_addrs = listeners.iter().filter_map(|listener| listener.local_addr().ok()).collect();
    #[cfg(unix)]
    let (operator, brain_operator, operator_identity, brain_operator_identity) = {
        let ipc = config.state_dir.join("brain/ipc");
        let state = std::fs::canonicalize(&config.state_dir)
            .map_err(|error| std::io::Error::new(error.kind(), format!("cannot resolve state directory for brain IPC: {error}")))?;
        crate::brain_fs::BrainRoot::open(&state)
            .and_then(|root| root.private_dir(std::path::Path::new("brain/ipc")))
            .map_err(|error| std::io::Error::new(error.kind(), format!("cannot prepare brain IPC directory without following links: {error}")))?;
        let operator_path = config.state_dir.join("operator.sock");
        let brain_path = ipc.join("operator.sock");
        let operator = super::operator::bind(&operator_path).await?;
        let operator_identity = socket_identity(&operator_path)?;
        let brain_operator = super::operator::bind(&brain_path).await?;
        let brain_operator_identity = socket_identity(&brain_path)?;
        (operator, brain_operator, operator_identity, brain_operator_identity)
    };
    if let Err(error) = crate::services::attention::resolve_stale_desktop(&store, now()) {
        eprintln!("desktop startup cleanup failed: {error}");
    }
    Runtime::new(&store).reset_all_offline(now())?;
    let cert_expiry_wake = Arc::new(Notify::new());
    let trust_ca = nova_pki::Ca::load(&config.state_dir.join("ca"))?;
    let trust = Arc::new(Mutex::new(super::trust::TrustState::load(
        &config.state_dir, &trust_ca, cert_now,
    )));
    let cert_start = Arc::new(AtomicI64::new(nova_pki::cert_validity(&loaded.der)?.0));
    {
        let clock = cert_clock.clone();
        let start = cert_start.clone();
        trust.lock().unwrap_or_else(|error| error.into_inner()).set_clock(Arc::new(move || {
            let (at, _) = clock();
            (at >= start.load(Ordering::Acquire)).then_some(at)
        }));
    }
    let presented = Arc::new(Mutex::new(loaded.der.clone()));
    let handle_presented = presented.clone();
    #[cfg(unix)]
    let pairing = Arc::new(super::operator::PairingState {
        pwa: Default::default(),
        store: Mutex::new(Store::open(config.state_dir.join("core.db"))?),
        ca: nova_pki::Ca::load(&config.state_dir.join("ca"))?,
        state_dir: Some(config.state_dir.clone()),
        presented: Some(presented.clone()),
        config: crate::pairing::PairingConfig::new(local_addrs.iter().map(ToString::to_string).collect()),
        cert_expiry_wake: cert_expiry_wake.clone(),
        slot: Mutex::new(None),
        approving: Arc::new(Mutex::new(std::collections::HashSet::new())),
    });
    #[cfg(unix)]
    let renewal_issuer = pairing.clone();
    #[cfg(not(unix))]
    let renewal_issuer: super::cert_renew::Issuer = ();
    let (conv_tx, conv_rx) = mpsc::channel(256);
    let shared: Shared = Arc::new(Mutex::new((
        store,
        HashMap::<String, SessionEntry>::new(),
        HashMap::new(),
        HashSet::new(),
        send_timeout,
        HashMap::<String, u64>::new(),
        INVENTORY_TIMEOUT,
        HashMap::new(),
        tokio::sync::broadcast::channel(64).0,
        conv_tx,
    )));
    let credible = !startup_clock_logged && nova_pki::cert_validity(&loaded.der)
        .is_ok_and(|(not_before, _)| cert_now >= not_before);
    let mut ca_gate = super::ca_preparation::DueGate::default();
    let (ca_start, ca_expiry) = nova_pki::cert_validity(trust_ca.cert_der())?;
    let may_create = ca_gate.check(
        super::ca_preparation::decide(
            ca_expiry, cert_now, credible && cert_now >= ca_start && cert_now < ca_expiry, false,
        ),
        cert_now, cert_monotonic,
    );
    prepare_ca(&config.state_dir, cert_now, credible, may_create, &trust, &shared).await;
    if let Err(error) = reconcile_switch_intents(&config.state_dir, &shared, cert_now, true) {
        eprintln!("CA switch audit reconciliation: {error}");
    }
    if let Err(error) = reconcile_ca_attention(&config.state_dir, &shared, cert_clock().0) {
        eprintln!("CA rotation attention: {error}");
    }
    if let Some(failed) = notice_state(
        loaded.not_after, credible, cert_now, startup_renewal_failed,
    ) {
        server_cert_notice(&shared, loaded.not_after, cert_now, failed);
    }
    #[cfg(unix)]
    let handle_pairing = pairing.clone();
    let handle_shared = shared.clone();
    let check = shared.clone();
    let revocation = Arc::new(move |id: &nova_pki::ClientIdentity| {
        let guard = match check.lock() {
            Ok(guard) => guard,
            Err(e) => {
                eprintln!("revocation store lock: {e}");
                return CertStatus::Unknown;
            }
        };
        match guard.0.cert_status(&id.serial) {
            Ok(storage::CertStatus::Valid) => match (guard.0.get_node(&id.id),
                guard.0.get_certificate(&id.serial)) {
                // Serials are random; fingerprints prevent collisions authenticating another key.
                (Ok(node), Ok(cert))
                    if cert.node_id == id.id
                        && (cert.fingerprint == id.fingerprint
                            || cert.fingerprint == id.key_fingerprint)
                        && node.status != storage::NodeStatus::Revoked && matches!(
                        (node.role, id.role),
                        (storage::Role::Node, nova_pki::Role::Node)
                            | (storage::Role::Control, nova_pki::Role::Control)
                    ) =>
                {
                    CertStatus::Valid
                }
                (Ok(_), Ok(_)) => CertStatus::Revoked,
                (Err(error), _) | (_, Err(error)) => {
                    eprintln!("revocation identity lookup: {error}");
                    CertStatus::Unknown
                },
            },
            Ok(storage::CertStatus::Unknown) => CertStatus::Unknown,
            Ok(storage::CertStatus::Revoked) => CertStatus::Revoked,
            Err(e) => {
                eprintln!("revocation certificate lookup: {e}");
                CertStatus::Unknown
            }
        }
    });
    let link_config = nova_link::Config::new("core");
    let heartbeat_send_timeout = link_config.timeouts.write;
    if cert_period.is_zero() {
        return Err("server certificate check period must be positive".into());
    }
    let roots = startup_client_roots(&config.state_dir, &loaded, cert_now, &ca);
    let tls = super::server_cert::tls_config_with_clock(&config.state_dir, &loaded, &roots,
        Some(Arc::new(CertTime(cert_clock.clone()))))?;
    let tls_clock = cert_clock.clone();
    let acceptor = Arc::new(Acceptor::with_trust(
        (*tls).clone(), roots.clone(), link_config.clone(), revocation.clone(),
        Arc::new(move || tls_clock().0),
    ));
    let (acceptor_tx, acceptor_rx) = watch::channel(acceptor);
    let (stop, mut shutdown) = watch::channel(false);
    let (admin_tx, admin_addr) = watch::channel(None);
    let (fingerprint_tx, admin_fingerprint) = watch::channel(None);
    let (reason_tx, admin_reason) = watch::channel("iniciando");
    let password_hash_hook: super::web::PasswordHashHook = Arc::new(Mutex::new(None));
    let admin_status = super::web::AdminStatus {
        configured: admin.as_ref().map(|config| config.listen),
        bound: admin_addr.clone(),
        fingerprint: admin_fingerprint,
        reason: admin_reason,
        config_error: admin_error,
        password_hash_hook: password_hash_hook.clone(),
    };
    let state_dir = config.state_dir.clone();
    let reconciliation = tokio::task::spawn_blocking(move || {
        crate::brain::BrainEnv::new(&state_dir).reconcile_persona(&state_dir)
    }).await;
    match reconciliation {
        Ok(Ok(())) => (),
        Ok(Err(error)) => eprintln!("startup persona reconciliation failed: {error}"),
        Err(error) => eprintln!("startup persona reconciliation task failed: {error}"),
    }
    #[cfg(unix)]
    let speech = Arc::new(crate::services::speech::SpeechService::new(crate::services::speech::SpeechConfig::load(&config.state_dir)));
    let brain_env = crate::brain::BrainEnv::new(&config.state_dir);
    let brain_token = random_token()?;
    let proxy_listener = match TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await {
        Ok(listener) => Some(listener),
        Err(_) => { eprintln!("mcp proxy: bind failed"); None }
    };
    let proxy = match &proxy_listener {
        Some(listener) => Some(crate::brain::config::McpProxy { port: listener.local_addr()?.port(), token: random_token()? }),
        None => None,
    };
    #[cfg(unix)]
    let resolver_baseline = crate::brain::sandbox::resolver_stamp(std::path::Path::new("/etc/resolv.conf"));
    // Keep Pi alive until started model transactions finish during shutdown.
    let (brain_stop, brain_shutdown) = watch::channel(false);
    let brain = crate::brain::supervisor::BrainSupervisor::start_with_proxy(
        brain_env.clone(), brain_shutdown, brain_token.clone(), proxy.clone());
    let brain_watch = brain.watch();
    let gate_watch = brain_watch.clone();
    let version_env = brain_env.clone();
    let nova = std::env::current_exe().ok().map(|path| path.with_file_name("nova"))
        .unwrap_or_default();
    let jobs = Arc::new(crate::brain_jobs::BrainJobs::new(
        crate::brain_jobs::production_runner(brain_env.clone(), nova.clone()),
        || false,
        brain_env.root.parent().expect("brain root has parent").join("update.lock"),
        now,
    ).with_turn_gate_source(move || gate_watch.borrow().as_ref().map(|client| client.job_gate()))
        .with_running_flag(brain.job_flag())
        .with_versions(move || crate::brain_jobs::production_versions(&version_env)));
    #[cfg(unix)]
    let providers = {
        let launcher = crate::provider_login::BrainLauncher::new_dynamic(
            brain_env.clone(), Some(nova));
        let service = crate::provider_login::ProviderLogin::new(
            Box::new(launcher) as Box<dyn crate::provider_login::Launcher + Send + Sync>);
        Arc::new(super::web_providers::WebProviders::new(service, jobs.clone(),
            brain_env.root.parent().expect("brain root has parent").join("update.lock")))
    };
    #[cfg(unix)]
    let providers_override: super::web::ProvidersOverride = Arc::new(Mutex::new(None));
    #[cfg(unix)]
    let handle_providers_override = providers_override.clone();
    let (restart_tx, restart_rx) = crate::restart::shutdown_channel();
    let invocation = std::env::var("INVOCATION_ID").ok();
    let restart = Arc::new(crate::restart::RestartService::with_brain_jobs(
        invocation.as_deref(), move |code| { let _ = restart_tx.send(code); }, jobs.clone()));
    let restart_override: super::web::RestartOverride = Arc::new(Mutex::new(None));
    let handle_restart_override = restart_override.clone();
    let brain_jobs_override: super::web::BrainJobsOverride = Arc::new(Mutex::new(None));
    let handle_brain_jobs_override = brain_jobs_override.clone();
    let brain_exit = brain_watch.clone();
    let brain_status = brain.watch_status();
    let brain_restart = brain.restarter();
    let brain_restart_observed = Arc::new(Notify::new());
    let handle_brain_restart_observed = brain_restart_observed.clone();
    let foreign_run_wait = Arc::new(Mutex::new(MAX_FOREIGN_RUN_WAIT));
    let handle_foreign_run_wait = foreign_run_wait.clone();
    let stt_probe_delay = Arc::new(Mutex::new(Duration::ZERO));
    let handle_stt_probe_delay = stt_probe_delay.clone();
    let brain_settle = Arc::new(Mutex::new(BRAIN_SETTLE));
    let handle_brain_settle = brain_settle.clone();
    let brain_override = Arc::new(Mutex::new(None));
    let handle_brain_override = brain_override.clone();
    let model_transactions = Arc::new(tokio::sync::Semaphore::new(1024));
    let model_panic = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let peer_shared = shared.clone();
    let turns = crate::services::turns::TurnHub::with_peers(heartbeat_send_timeout, Arc::new(move || peer_shared.lock().unwrap_or_else(|e| e.into_inner()).7.values().map(|e| (e.id.clone(), e.minor, e.sender.clone(), e.replaced.clone())).collect()))
        .with_settings(config.state_dir.clone(), brain_restart.clone(), brain_restart_observed.clone(), brain_watch.clone());
    turns.settings().zone_recalculation_pending.store(zone_recalculation_pending, std::sync::atomic::Ordering::SeqCst);
    let brain_sources = BrainSources { clients: brain_watch.clone(), client_override: brain_override.clone(), restart: brain_restart.clone(), status: brain_status.clone(), fallback: brain.fallback_handle(), model_transactions: model_transactions.clone(), model_panic: model_panic.clone(), turns: turns.clone() };
    let handle_cancelled_turn = turns.cancelled_turn_flag();
    let next_connection = Arc::new(std::sync::atomic::AtomicU64::new(1));
    let announcement_idle = announcements.idle;
    for listener in &listeners { eprintln!("listening on {}", listener.local_addr()?); }
    #[cfg(unix)]
    let desktop = Arc::new(Mutex::new(super::operator::DesktopState::default()));
    #[cfg(unix)]
    desktop.lock().unwrap().set_shutdown(shutdown.clone());
    #[cfg(unix)]
    let handle_desktop = desktop.clone();
    #[cfg(unix)]
    let (desktop_tick, desktop_tick_rx) = watch::channel(Duration::from_secs(5));
    let scheduler_store = Arc::new(Mutex::new(Store::open(config.state_dir.join("core.db"))?));
    let schedule_wake = Arc::new(tokio::sync::Notify::new());
    #[cfg(unix)]
    let backup_task = {
        let copies = Arc::new(crate::services::backup::manager::Manager::new(config.state_dir.clone()));
        let notice_shared = shared.clone();
        tokio::spawn(super::backup_job::run_loop(copies, now, move |outcome, at| {
            let mut guard = match notice_shared.lock() {
                Ok(guard) => guard,
                Err(error) => { eprintln!("backup notice lock: {error}"); return; }
            };
            match super::backup_job::apply(&mut guard.0, &outcome, at) {
                Ok((item, resolved)) => {
                    if item.is_some() || !resolved.is_empty() {
                        crate::services::attention::broadcast_change(&guard.0, &guard.8, item.as_ref(), resolved);
                    }
                }
                Err(error) => eprintln!("backup notice: {error}"),
            }
        }, Duration::from_secs(60), Duration::from_secs(60), shutdown.clone()))
    };
    super::file_ops::reset_control_retries(&config.state_dir);
    if let Ok(guard) = shared.lock() {
        let files = crate::services::file_store::FileStore::new(&guard.0, &config.state_dir);
        if let Err(error) = files.recover_deliveries() {
            eprintln!("file recovery: {error}");
        }
    } else { eprintln!("file recovery: storage unavailable"); }
    let task = tokio::spawn(async move {
        let mut tasks = JoinSet::new();
        if let Some(admin) = admin.filter(|_| admin_error.is_none()) {
            tasks.spawn(super::web::run(super::web::WebConfig {
                admin,
                state_dir: config.state_dir.clone(),
                started_at,
                brain: brain_watch.clone(),
                brain_status: brain_status.clone(),
                brain_jobs: Some(jobs.clone()),
                brain_jobs_override: brain_jobs_override.clone(),
                restart: restart.clone(),
                restart_override: restart_override.clone(),
                #[cfg(unix)]
                providers: providers.clone(),
                #[cfg(unix)]
                providers_override: providers_override.clone(),
                #[cfg(unix)]
                pairing: pairing.clone(),
                #[cfg(unix)]
                desktop: desktop.clone(),
            }, shared.clone(), shutdown.clone(), admin_tx, fingerprint_tx, reason_tx));
        }
        let notice_clock = cert_clock.clone();
        tasks.spawn(server_cert_worker(
            config.state_dir.clone(), loaded, cert_period, cert_clock.clone(), acceptor_tx,
            shared.clone(), shutdown.clone(), ca, link_config, revocation, startup_clock_logged,
            trust.clone(), ca_gate, cert_start, roots, presented, clock_synchronized,
        ));
        #[cfg(unix)]
        {
            let turns = turns.clone();
            let mut shutdown = shutdown.clone();
            tasks.spawn(async move {
                let mut watch = crate::brain::sandbox::ResolverWatch { mounted: resolver_baseline };
                let mut tick = tokio::time::interval_at(tokio::time::Instant::now() + Duration::from_secs(60), Duration::from_secs(60));
                loop {
                    tokio::select! {
                        _ = shutdown.changed() => break,
                        _ = tick.tick() => {
                            if watch.changed(crate::brain::sandbox::resolver_stamp(std::path::Path::new("/etc/resolv.conf"))) { resolver_restart(&turns); }
                        }
                    }
                }
            });
        }
        let (proxy_stop, proxy_shutdown) = watch::channel(false);
        let proxy_task = if let (Some(listener), Some(proxy)) = (proxy_listener, proxy) {
            let proxy_shared = shared.clone(); let proxy_dir = config.state_dir.clone();
            let failures=Mutex::new((std::collections::BTreeMap::new(),std::collections::BTreeSet::new()));
            let resolve: super::mcp_proxy::Resolver = Arc::new(move |id| {
                let guard = proxy_shared.lock().ok()?;
                let mut failures=failures.lock().ok()?;
                let (resolution,usage)=&mut *failures;
                let mut upstream = proxy_resolve(&guard.0,&proxy_dir,id,resolution,usage)?;
                let shared = proxy_shared.clone();
                upstream.audit_blocked = Some(Arc::new(move |name| audit_mcp_blocked(&shared, name)));
                Some(upstream)
            });
            let proxy_brain = brain_sources.clone();
            let trust_shared = shared.clone();
            let trusted = Arc::new(move || {
                let client = resolve_brain(&proxy_brain);
                crate::services::approvals::effective_origin(client.as_ref(), &trust_shared).trusted
            });
            Some(tokio::spawn(super::mcp_proxy::serve_with_trust(listener, proxy.token, resolve, proxy_shutdown, trusted)))
        } else { None };
        let executor = super::scheduler::BrainExecutor {
            brain: Arc::new(brain_sources.clone()),
            clock: Arc::new(|| chrono::Utc::now().timestamp()),
            initial_backoff: Duration::from_secs(5),
            max_backoff: Duration::from_secs(60),
            retry_limit: Duration::from_secs(600),
            ask_timeout: Duration::from_secs(300),
        };
        let executor = ScheduledDelivery { executor, shared: shared.clone() };
        tasks.spawn(super::scheduler::run(scheduler_store, Arc::new(executor), shutdown.clone(), schedule_wake.clone()));
        let weather = crate::services::weather::Weather::new().ok();
        let lookup = move |place: String| -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Option<chrono_tz::Tz>, ()>> + Send>> {
            let injected = LOCATION_ZONE_LOOKUP.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let weather = weather.clone();
            Box::pin(async move { if let Some(f) = injected { f(place) } else if let Some(weather) = weather { weather.time_zone(&place).await.map_err(|_| ()) } else { Err(()) } })
        };
        const LOCATION_RETRY_DELAYS: &[Duration] = &[Duration::from_secs(60), Duration::from_secs(300), Duration::from_secs(1800), Duration::from_secs(3600)];
        let delays = LOCATION_ZONE_DELAYS.lock().unwrap_or_else(|e| e.into_inner()).unwrap_or(LOCATION_RETRY_DELAYS);
        tasks.spawn(super::time_zone_ops::follow_location(shared.clone(), turns.clone(), schedule_wake.clone(), config.state_dir.clone(), lookup, turns.settings().location_zone_changed.clone(), shutdown.clone(), delays));
        let file_shared = shared.clone();
        let file_dir = config.state_dir.clone();
        let mut file_shutdown = shutdown.clone();
        tasks.spawn(async move {
            let work_dir = file_dir.join("brain/root/work");
            run_attachment_sweep(work_dir.clone()).await;
            let mut next_sweep = tokio::time::Instant::now() + Duration::from_secs(6 * 3600);
            let mut tick = tokio::time::interval_at(tokio::time::Instant::now() + Duration::from_secs(60), Duration::from_secs(60));
            loop {
                tokio::select! {
                    _ = file_shutdown.changed() => break,
                    _ = tick.tick() => {
                        if tokio::time::Instant::now() >= next_sweep {
                            run_attachment_sweep(work_dir.clone()).await;
                            next_sweep = tokio::time::Instant::now() + Duration::from_secs(6 * 3600);
                        }
                        let pending = if let Ok(guard) = file_shared.lock() {
                            let store = crate::services::file_store::FileStore::new(&guard.0, &file_dir);
                            if let Err(error) = store.expire(now(), 86400) { eprintln!("file expiry: {error}"); }
                            if let Err(error) = store.cleanup_fetches(now()) { eprintln!("file fetch cleanup: {error}"); }
                            match store.pending_deliveries(now()) { Ok(pending) => pending, Err(error) => { eprintln!("file retry: {error}"); Vec::new() } }
                        } else { Vec::new() };
                        for transfer in pending {
                            let shared = file_shared.clone(); let dir = file_dir.clone();
                            tokio::spawn(async move { match transfer.offer.to.kind {
                                nova_proto::FilePartyKind::Node => { let _ = super::file_ops::deliver_to_node(&shared, &dir, &transfer.offer.transfer_id).await; },
                                nova_proto::FilePartyKind::Control => { let _ = super::file_ops::deliver_to_control(&shared, &dir, &transfer.offer.transfer_id).await; },
                                _ => (),
                            } });
                        }
                    }
                }
            }
        });
        let maintenance_shared = shared.clone();
        let mut maintenance_shutdown = shutdown.clone();
        tasks.spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(86400));
            loop {
                tokio::select! {
                    _ = maintenance_shutdown.changed() => break,
                    _ = tick.tick() => {
                        if let Ok(guard) = maintenance_shared.lock() {
                            match schedule_maintenance(&guard.0, now()) {
                                Ok((_, expired)) if !expired.is_empty() => crate::services::attention::broadcast_change(&guard.0, &guard.8, None, expired),
                                Ok(_) => (),
                                Err(error) => eprintln!("schedule maintenance: {error}"),
                            }
                        }
                    }
                }
            }
        });
        let cert_shared = shared.clone();
        let cert_dir = config.state_dir.clone();
        let mut cert_shutdown = shutdown.clone();
        tasks.spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(3600));
            loop {
                tokio::select! {
                    _ = cert_shutdown.changed() => break,
                    _ = tick.tick() => (),
                    _ = cert_expiry_wake.notified() => (),
                }
                match cert_shared.lock() {
                    Ok(guard) => match crate::cert_expiry::reconcile(&guard.0, now()) {
                        Ok(result) => {
                            for item in result.raised { crate::services::attention::broadcast_change(&guard.0, &guard.8, Some(&item), vec![]); }
                            let resolved: Vec<_> = result.resolved.into_iter().map(|item| item.id).collect();
                            if !resolved.is_empty() { crate::services::attention::broadcast_change(&guard.0, &guard.8, None, resolved); }
                        }
                        Err(error) => eprintln!("certificate expiry check: {error}"),
                    },
                    Err(error) => eprintln!("certificate expiry check: {error}"),
                }
                if let Err(error) =
                    reconcile_ca_attention(&cert_dir, &cert_shared, notice_clock().0)
                {
                    eprintln!("CA rotation attention: {error}");
                }
            }
        });
        let expiry_shared = shared.clone();
        let mut expiry_shutdown = shutdown.clone();
        tasks.spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(60));
            loop {
                tokio::select! {
                    _ = expiry_shutdown.changed() => break,
                    _ = tick.tick() => if let Ok(mut guard) = expiry_shared.lock() {
                        super::quiet_ops::broadcast(
                            &mut guard,
                            chrono::Utc::now().with_timezone(&crate::services::time_zone::current()),
                        );
                        match super::schedule_ops::expire_confirmations(&guard.0, now()) {
                            Ok(expired) if !expired.is_empty() => crate::services::attention::broadcast_change(&guard.0, &guard.8, None, expired),
                            Ok(_) => (),
                            Err(error) => eprintln!("schedule confirmation expiry: {error}"),
                        }
                        match super::pending_actions::expire(&guard.0, now()) {
                            Ok(expired) if !expired.is_empty() => crate::services::attention::broadcast_change(&guard.0, &guard.8, None, expired),
                            Ok(_) => (),
                            Err(error) => eprintln!("action approval expiry: {error}"),
                        }
                    }
                }
            }
        });
        let worker_hub = turns.clone();
        let worker_shared = shared.clone();
        let worker_brain = brain_sources.clone();
        let worker_state_dir = config.state_dir.clone();
        let mut worker_shutdown = shutdown.clone();
        tasks.spawn(async move {
            let mut delay = Duration::from_millis(50);
            let mut last_log: Option<tokio::time::Instant> = None;
            loop {
                if *worker_shutdown.borrow() || worker_shutdown.has_changed().is_err() { break; }
                let started = tokio::time::Instant::now();
                let hub = worker_hub.clone();
                let cancelled_turn = hub.cancelled_turn_flag();
                let restart_observed = brain_restart_observed.clone();
                let shared = worker_shared.clone();
                let brain = worker_brain.clone();
                let state_dir = worker_state_dir.clone();
                let brain_settle = brain_settle.clone();
                let foreign_run_wait = foreign_run_wait.clone();
                let shutdown = worker_shutdown.clone();
                let gate_shutdown = shutdown.clone();
                let op_shared = shared.clone();
                let op_brain = brain.clone();
                let op_brain_settle = brain_settle.clone();
                let op_cancelled_turn = cancelled_turn.clone();
                let op_restart_observed = restart_observed.clone();
                let op_foreign_run_wait = foreign_run_wait.clone();
                let op_shutdown = gate_shutdown.clone();
                let worker = tokio::spawn(async move {
                    hub.worker_with_ops(shutdown, move |turn, cancel| {
                        let shared = shared.clone();
                        let brain = brain.clone();
                        let state_dir = state_dir.clone();
                        let brain_settle = brain_settle.clone();
                        let cancelled_turn = cancelled_turn.clone();
                        let restart_observed = restart_observed.clone();
                        let foreign_run_wait = foreign_run_wait.clone();
                        let gate_shutdown = gate_shutdown.clone();
                        async move {
                            let event = turn.event(nova_proto::ControlTurnEventKind::Started, None);
                            turn.sender.publish(event);
                            if let Some(client) = resolve_brain(&brain) { client.preempt_scheduled(); }
                            let Some((client, status)) = settle_brain(&brain, &brain_settle, &foreign_run_wait, &cancelled_turn, &restart_observed, gate_shutdown).await else { return }; 
                            let conv_tx = shared.lock().unwrap_or_else(|e| e.into_inner()).9.clone();
                            let _ = conv_tx.send(crate::services::announcer::ConvEvent::AskStarted).await;
                            let mut guard = AskGuard(Some(conv_tx));
                            control_chat(&shared, &state_dir, &turn.actor_id, &turn.request_id, &turn.input, turn.spoken, client, status, &turn.sender, turn.turn_id, cancel).await;
                            guard.finish().await;
                        }
                    }, move |op| {
                        let shared = op_shared.clone();
                        let brain = op_brain.clone();
                        let brain_settle = op_brain_settle.clone();
                        let foreign_run_wait = op_foreign_run_wait.clone();
                        let cancelled_turn = op_cancelled_turn.clone();
                        let restart_observed = op_restart_observed.clone();
                        let shutdown = op_shutdown.clone();
                        async move {
                            let Some((client, status)) = settle_brain(&brain, &brain_settle, &foreign_run_wait, &cancelled_turn, &restart_observed, shutdown).await else { return };
                            if op.reply.is_closed() { return; }
                            let request = match op.kind {
                                crate::services::turns::OpKind::New => crate::services::brain::ConversationRequest::QueuedNew,
                                crate::services::turns::OpKind::Switch { id } => crate::services::brain::ConversationRequest::QueuedSwitch(id),
                            };
                            let result = crate::services::brain::conversation(&shared, client, status, &crate::services::Actor::Control(op.actor_id), request).await;
                            let _ = op.reply.send(result);
                        }
                    }).await;
                });
                let result = worker.await;
                if *worker_shutdown.borrow() || worker_shutdown.has_changed().is_err() { break; }
                if started.elapsed() >= Duration::from_secs(30) { delay = Duration::from_millis(50); }
                if last_log.is_none_or(|last| last.elapsed() >= Duration::from_secs(5)) {
                    eprintln!("turn worker exited unexpectedly: {result:?}; restarting in {delay:?}");
                    last_log = Some(tokio::time::Instant::now());
                }
                tokio::select! { _ = worker_shutdown.changed() => break, _ = tokio::time::sleep(delay) => {} }
                delay = next_worker_restart_delay(delay);
            }
        });
        let (item_tx, item_rx) = mpsc::channel(256);
        let speaker = Arc::new(AnnouncerSpeaker {
            shared: shared.clone(),
            brain: brain_sources.clone(),
            shutdown: shutdown.clone(),
            brain_wait: ANNOUNCE_BRAIN_WAIT,
        });
        let delivery = Arc::new(AnnouncerDelivery(shared.clone()));
        let mut announcement_shutdown = shutdown.clone();
        let (stop_announcer, stop_rx) = tokio::sync::oneshot::channel();
        tasks.spawn(async move {
            let _ = announcement_shutdown.changed().await;
            let _ = stop_announcer.send(());
        });
        tasks.spawn(crate::services::announcer::run(
            announcement_idle,
            item_rx,
            conv_rx,
            speaker,
            delivery,
            stop_rx,
        ));
        tasks.spawn(attention_feed(shared.clone(), item_tx, shutdown.clone()));
        tasks.spawn(crate::services::terminal_notices::run(shared.clone(), shutdown.clone()));
        let http_requests = Arc::new(tokio::sync::Semaphore::new(8));
        #[cfg(unix)]
        {
            let operator_shared = shared.clone();
            let operator_desktop = desktop.clone();
            let schedule_wake = schedule_wake.clone();
            let desktop_brain = brain_sources.clone();
            let running_turn: Arc<dyn Fn() -> Option<u64> + Send + Sync> = Arc::new(move || {
                resolve_brain(&desktop_brain).and_then(|client| client.running_turn())
            });
            tasks.spawn(super::operator::desktop_expiry_worker(
                shared.clone(), desktop.clone(), desktop_tick_rx, shutdown.clone(), running_turn.clone(),
            ));
            let brain_watch = brain_watch.clone();
            let brain_status = brain_status.clone();
            let brain_override = brain_override.clone();
            let speech = speech.clone();
            let mut operator_shutdown = shutdown.clone();
            let operator_state_dir = config.state_dir.clone();
            let operator_brain_token = brain_token.clone();
            let mcp_relays = Arc::new(tokio::sync::Semaphore::new(32));
            let http_requests = http_requests.clone();
            let http_replies = Arc::new(tokio::sync::Semaphore::new(16));
            tasks.spawn(async move {
                let mut connections = JoinSet::new();
                let mut delay = Duration::from_millis(50);
                let mut last_log = None;
                loop {
                    tokio::select! {
                        _ = operator_shutdown.changed() => break,
                        result = async {
                            tokio::select! {
                                result = operator.accept() => result.map(|(stream, _)| (stream, super::operator::Access::Full)),
                                result = brain_operator.accept() => result.map(|(stream, _)| (stream, super::operator::Access::Brain)),
                            }
                        } => match result {
                            Ok((stream, access)) => { delay = next_accept_delay(delay, true); last_log = None; connections.spawn(super::operator::connection(stream, access, operator_shared.clone(), pairing.clone(), operator_shutdown.clone(), brain_watch.clone(), brain_status.clone(), brain_override.clone(), speech.clone(), operator_desktop.clone(), schedule_wake.clone(), operator_state_dir.clone(), operator_brain_token.clone(), mcp_relays.clone(), http_requests.clone(), http_replies.clone(), running_turn.clone(), admin_status.clone())); },
                            Err(e) => {
                                if last_log.is_none_or(|last: tokio::time::Instant| last.elapsed() >= Duration::from_secs(1)) {
                                    eprintln!("operator accept: {e}");
                                    last_log = Some(tokio::time::Instant::now());
                                }
                                tokio::select! { _ = operator_shutdown.changed() => break, _ = tokio::time::sleep(delay) => {} }
                                delay = next_accept_delay(delay, false);
                            }
                        },
                        Some(_) = connections.join_next(), if !connections.is_empty() => {},
                    }
                }
                while connections.join_next().await.is_some() {}
                for (path, identity) in [(operator_state_dir.join("operator.sock"), operator_identity), (operator_state_dir.join("brain/ipc/operator.sock"), brain_operator_identity)] {
                    if socket_identity(&path).ok() == Some(identity) {
                        if let Err(error) = std::fs::remove_file(&path) { eprintln!("operator socket cleanup {}: {error}", path.display()); }
                    }
                }
                drop(operator);
                drop(brain_operator);
            });
        }
        let mut retries = JoinSet::new();
        for addr in pending {
            retries.spawn(async move {
                let mut delay = Duration::from_secs(2);
                loop {
                    tokio::time::sleep(delay).await;
                    match TcpListener::bind(addr).await {
                        Ok(listener) => { eprintln!("listening on {}", listener.local_addr().unwrap_or(addr)); return listener; }
                        Err(e) => { eprintln!("additional listener {addr} bind retry failed: {e}"); delay = (delay * 2).min(Duration::from_secs(60)); }
                    }
                }
            });
        }
        let mut delay = Duration::from_millis(50);
        let mut next_listener = 0;
        let mut cleanup = tokio::time::interval_at(
            tokio::time::Instant::now() + cleanup_interval,
            cleanup_interval,
        );
        let mut cleanup_job: Option<tokio::task::AbortHandle> = None;
        let mut cleanup_busy_logged = false;
        loop {
            tokio::select! {
                _ = shutdown.changed() => break,
                _ = cleanup.tick() => {
                    if cleanup_job.as_ref().is_some_and(|job| !job.is_finished()) {
                        if !cleanup_busy_logged { eprintln!("subscriber cleanup: previous run still busy"); cleanup_busy_logged = true; }
                        continue;
                    }
                    cleanup_busy_logged = false;
                    let shared = shared.clone();
                    cleanup_job = Some(tasks.spawn_blocking(move || {
                        let mut guard = match shared.lock() {
                            Ok(guard) => guard,
                            Err(_) => { eprintln!("subscriber cleanup: lock poisoned"); return; }
                        };
                        if let Err(e) = Runtime::new(&guard.0).sweep(now()) { eprintln!("subscriber sweep: {e}"); }
                        let ids: Vec<_> = guard.2.keys().cloned().collect();
                        for id in ids {
                            match guard.0.get_task(&id) {
                                Ok(task) if !matches!(task.state, storage::TaskState::Running | storage::TaskState::Queued) => {
                                    close_subscriber(&mut guard.2, &id, &format!("task {}", task.state.as_str()));
                                }
                                Err(storage::Error::NotFound { .. }) => close_subscriber(&mut guard.2, &id, "task not found"),
                                Err(e) => eprintln!("subscriber {id}: {e}"),
                                _ => {}
                            }
                        }
                        let finished: Vec<_> = guard.5.keys().filter(|id| !guard.2.contains_key(*id)).cloned().collect();
                        for id in finished {
                            if let Some(count) = guard.5.remove(&id) {
                                eprintln!("subscriber {id}: total stream messages dropped: {count}");
                            }
                        }
                    }));
                },
                result = std::future::poll_fn(|cx| {
                    for offset in 0..listeners.len() {
                        let index = (next_listener + offset) % listeners.len();
                        if let std::task::Poll::Ready(result) = listeners[index].poll_accept(cx) {
                            next_listener = (index + 1) % listeners.len();
                            return std::task::Poll::Ready(result);
                        }
                    }
                    std::task::Poll::Pending
                }) => match result {
                    Ok((tcp, _)) => { delay = next_accept_delay(delay, true); tasks.spawn(connection(tcp, acceptor_rx.borrow().clone(), shared.clone(), shutdown.clone(), gate.clone(), handoff.clone(), schedule_wake.clone(), renewal_issuer.clone(), trust.clone(), cert_clock.clone(), http_requests.clone(), #[cfg(unix)] desktop.clone(), (policy.clone(), heartbeat_send_timeout, brain_sources.clone(), turns.clone(), speech.clone(), stt_probe_delay.clone(), next_connection.fetch_add(1, std::sync::atomic::Ordering::Relaxed), config.state_dir.clone()))); },
                    Err(e) => {
                        eprintln!("accept: {e}");
                        tokio::select! { _ = shutdown.changed() => break, _ = tokio::time::sleep(delay) => {} }
                        delay = next_accept_delay(delay, false);
                    }
                },
                Some(result) = retries.join_next(), if !retries.is_empty() => match result {
                    Ok(listener) => listeners.push(listener),
                    Err(e) => eprintln!("listener retry task: {e}"),
                },
                Some(result) = tasks.join_next(), if !tasks.is_empty() => { if let Err(e) = result { eprintln!("connection task: {e}"); } }
            }
        }
        let deadline = tokio::time::Instant::now() + Duration::from_secs(120);
        retries.shutdown().await;
        if tokio::time::timeout_at(deadline, async {
            while let Some(result) = tasks.join_next().await {
                if let Err(e) = result { eprintln!("connection task: {e}"); }
            }
        }).await.is_err() {
            eprintln!("timed out waiting for connection tasks during shutdown");
            tasks.abort_all();
        }
        if tokio::time::timeout_at(deadline, model_transactions.acquire_many(1024)).await.is_err() {
            eprintln!("timed out waiting for model transactions during shutdown");
        }
        #[cfg(unix)]
        {
            providers.shutdown().await;
            let injected = providers_override.lock().ok().and_then(|value| value.clone());
            if let Some(injected) = injected { injected.shutdown().await; }
        }
        let _ = brain_stop.send(true);
        if let Some(proxy_task) = proxy_task { shutdown_proxy_after_brain(brain_exit, proxy_stop, proxy_task).await; }
    });
    Ok(ServeHandle {
        local_addr,
        local_addrs,
        bound_addrs,
        admin_addr,
        password_hash_hook,
        brain_jobs_override: handle_brain_jobs_override,
        restart_override: handle_restart_override,
        #[cfg(unix)]
        providers_override: handle_providers_override,
        restart_rx,
        stop,
        task,
        pwa_task: None,
        webpush_task: None,
        #[cfg(unix)]
        backup_task,
        #[cfg(unix)]
        gateway: None,
        presented: handle_presented,
        #[cfg(unix)]
        pairing: handle_pairing,
        shared: handle_shared,
        brain,
        brain_override: handle_brain_override,
        brain_settle: handle_brain_settle,
        stt_probe_delay: handle_stt_probe_delay,
        foreign_run_wait: handle_foreign_run_wait,
        cancelled_turn: handle_cancelled_turn,
        brain_restart_observed: handle_brain_restart_observed,
        model_panic,
        #[cfg(unix)]
        desktop: handle_desktop,
        #[cfg(unix)]
        desktop_tick,
    })
}

fn startup_client_roots(
    dir: &std::path::Path, loaded: &super::server_cert::Loaded, at: i64, current: &[u8],
) -> Vec<Vec<u8>> {
    match super::server_cert::client_roots(dir, loaded, at) {
        Ok(roots) => roots,
        Err(error) => {
            eprintln!("client trust startup failed ({}): {error}", error_kind(&error));
            vec![current.to_vec()]
        }
    }
}

/// Select the renewed startup TLS config, falling back to the previously loaded leaf.
#[doc(hidden)]
pub fn select_startup_server_tls<F>(
    previous: &super::server_cert::Loaded,
    candidate: &super::server_cert::Loaded,
    build: F,
) -> Result<(super::server_cert::Loaded, Arc<tokio_rustls::rustls::ServerConfig>), super::init::Error>
where
    F: Fn(&super::server_cert::Loaded) -> Result<Arc<tokio_rustls::rustls::ServerConfig>, super::init::Error>,
{
    match build(candidate) {
        Ok(tls) => Ok((candidate.clone(), tls)),
        Err(error) if previous.der != candidate.der => {
            eprintln!("server certificate TLS reload failed; using previous certificate: {error}");
            Ok((previous.clone(), build(previous)?))
        }
        Err(error) => Err(error),
    }
}

async fn server_cert_worker(
    state_dir: PathBuf,
    mut loaded: super::server_cert::Loaded,
    period: Duration,
    clock: Arc<dyn Fn() -> (i64, Duration) + Send + Sync>,
    sender: watch::Sender<Arc<Acceptor>>,
    shared: Shared,
    mut shutdown: watch::Receiver<bool>,
    ca: Vec<u8>,
    link_config: nova_link::Config,
    revocation: nova_link::Revocation,
    mut clock_logged: bool,
    trust: Arc<Mutex<super::trust::TrustState>>,
    mut ca_gate: super::ca_preparation::DueGate,
    cert_start: Arc<AtomicI64>,
    mut roots: Vec<Vec<u8>>,
    presented: Arc<Mutex<Vec<u8>>>,
    clock_synchronized: Arc<dyn Fn() -> bool + Send + Sync>,
) {
    let mut previous_clock = clock();
    let switch_gate = Arc::new(Mutex::new(super::ca_switch::SwitchGate::default()));
    let mut skew_logged = false;
    let mut jumped = false;
    let mut preparation_blocked = false;
    let mut reload_retry = None;
    let mut reload_retry_stage = 0usize;
    let mut reload_retry_logged = false;
    let first_delay = first_server_cert_delay(period);
    let mut tick = tokio::time::interval_at(tokio::time::Instant::now() + first_delay, period);
    loop {
        tokio::select! {
            _ = shutdown.changed() => break,
            _ = tick.tick(), if reload_retry.is_none() => (),
            _ = async {
                match reload_retry {
                    Some(deadline) => tokio::time::sleep_until(deadline).await,
                    None => std::future::pending().await,
                }
            } => (),
        }
        reload_retry = None;
        let dir = state_dir.clone();
        let previous = loaded.clone();
        let (at, monotonic) = clock();
        let wall_delta = i128::from(at) - i128::from(previous_clock.0);
        let monotonic_delta = monotonic.checked_sub(previous_clock.1);
        previous_clock = (at, monotonic);
        let synchronized = clock_synchronized();
        let suspend = synchronized && monotonic_delta.is_some_and(|elapsed| {
            wall_delta - i128::from(elapsed.as_secs()) > 3600
        });
        let clock_consistent = suspend || monotonic_delta.is_some_and(|elapsed| {
            (wall_delta - i128::from(elapsed.as_secs())).abs() <= 3600
        });
        if synchronized {
            jumped = false;
        } else if !clock_consistent {
            jumped = true;
        }
        if !clock_consistent && !skew_logged {
            eprintln!("CA switch refused (clock): implausible clock change");
        }
        skew_logged = !clock_consistent;
        let switch_dir = state_dir.clone();
        let switch_shared = shared.clone();
        let current_ca = ca.clone();
        let gate = switch_gate.clone();
        let credible = clock_consistent && nova_pki::cert_validity(&loaded.der)
            .is_ok_and(|(not_before, _)| at >= not_before);
        match tokio::task::spawn_blocking(move || {
            let mut gate = gate.lock()
                .map_err(|_| std::io::Error::other("switch gate poisoned"))?;
            execute_ca_switch(&switch_dir, &switch_shared, &current_ca, at, monotonic,
                credible, synchronized, &mut gate)
        }).await {
            Ok(Ok(true)) => tick.reset_at(tokio::time::Instant::now()),
            Ok(Ok(false)) => (),
            Ok(Err(error)) => eprintln!("CA switch failed ({}): {error}", error_kind(&error)),
            Err(error) => eprintln!("CA switch task failed (join): {error}"),
        }
        let tls_clock = clock.clone();
        let result = tokio::task::spawn_blocking(move || -> Result<_, super::init::Error> {
            let mut renewed_tls = None;
            let outcome = super::server_cert::renew_if_due_with(&dir, &previous, at, |next| {
                let roots = super::server_cert::client_roots(&dir, next, at)?;
                let tls = super::server_cert::tls_config_with_clock(&dir, next, &roots,
                    Some(Arc::new(CertTime(tls_clock.clone()))))?;
                renewed_tls = Some((tls, roots));
                Ok(())
            })?;
            match outcome {
                super::server_cert::Outcome::Renewed(next) => {
                    let (tls, roots) = renewed_tls.expect("renewed TLS was built under the lock");
                    Ok((Some((next, tls, false, roots)), false))
                }
                super::server_cert::Outcome::ChangedOnDisk(next) => {
                    let roots = super::server_cert::client_roots(&dir, &next, at)?;
                    let tls = super::server_cert::tls_config_with_clock(&dir, &next, &roots,
                        Some(Arc::new(CertTime(tls_clock.clone()))))?;
                    Ok((Some((next, tls, true, roots)), false))
                }
                super::server_cert::Outcome::ClockNotCredible => Ok((None, true)),
                super::server_cert::Outcome::NotDue => Ok((None, false)),
            }
        }).await;
        let mut failed = false;
        let mut clock_invalid = false;
        match result {
            Ok(Ok((Some((next, tls, changed, next_roots)), _))) => {
                let _lock = match super::server_cert::lock(&state_dir, false) {
                    Ok(lock) => lock,
                    Err(super::init::Error::RenewalBusy) => {
                        schedule_reload_retry(&mut reload_retry, &mut reload_retry_stage,
                            &mut reload_retry_logged);
                        continue;
                    }
                    Err(error) => {
                        eprintln!("server certificate reload failed ({}): {error}",
                            error_kind(&error));
                        reload_retry_stage = 0;
                        reload_retry_logged = false;
                        continue;
                    }
                };
                if !super::server_cert::load(&state_dir).is_ok_and(|leaf| leaf.der == next.der) {
                    reload_retry = Some(tokio::time::Instant::now() + Duration::from_secs(1));
                    continue;
                }
                let Ok(mut active_leaf) = presented.lock() else { continue };
                let acceptor = Acceptor::with_trust(
                    (*tls).clone(), next_roots.clone(), link_config.clone(), revocation.clone(),
                    { let clock = clock.clone(); Arc::new(move || clock().0) },
                );
                sender.send_replace(Arc::new(acceptor));
                *active_leaf = next.der.clone();
                drop(active_leaf);
                roots = next_roots;
                loaded = next;
                reload_retry_stage = 0;
                reload_retry_logged = false;
                let start = nova_pki::cert_validity(&loaded.der).map_or(i64::MAX, |v| v.0);
                cert_start.store(start, Ordering::Release);
                clock_logged = false;
                if changed {
                    eprintln!("server certificate changed on disk, now in use");
                } else {
                let date = chrono::DateTime::from_timestamp(loaded.not_after, 0)
                    .map(|date| date.to_rfc3339()).unwrap_or_else(|| loaded.not_after.to_string());
                eprintln!("server certificate renewed, valid until {date}");
                if let Ok(guard) = shared.lock() {
                    let entry = storage::NewAuditEntry {
                        ts: at, actor: "core".into(), action: "cert.server.reissue".into(),
                        target_node: None,
                        params_json: serde_json::json!({"not_after": loaded.not_after}).to_string(),
                        outcome: "ok".into(),
                    };
                    if let Err(error) = guard.0.append_audit(&entry) {
                        eprintln!("server certificate renewal audit failed: {error}");
                    }
                }
                }
            }
            Ok(Ok((None, true))) => {
                reload_retry_stage = 0;
                reload_retry_logged = false;
                clock_invalid = true;
                if !clock_logged {
                    eprintln!("server certificate renewal: clock is earlier than certificate validity");
                    clock_logged = true;
                }
            }
            Ok(Ok((None, false))) => {
                clock_logged = false;
                reload_retry_stage = 0;
                reload_retry_logged = false;
            }
            Ok(Err(super::init::Error::RenewalBusy)) => {
                schedule_reload_retry(&mut reload_retry, &mut reload_retry_stage,
                    &mut reload_retry_logged);
                continue;
            }
            Ok(Err(error)) => {
                eprintln!("server certificate renewal failed: {error}");
                reload_retry_stage = 0;
                reload_retry_logged = false;
                failed = true;
            }
            Err(error) => {
                eprintln!("server certificate renewal task failed: {error}");
                reload_retry_stage = 0;
                reload_retry_logged = false;
                failed = true;
            }
        }
        let credible = !clock_invalid && clock_consistent && nova_pki::cert_validity(&loaded.der)
            .is_ok_and(|(not_before, _)| at >= not_before);
        let blocked = jumped && !nova_pki::cert_validity(&ca)
            .is_ok_and(|(_, expiry)| expiry.saturating_sub(at) <= 365 * 86_400);
        if blocked != preparation_blocked {
            if blocked {
                eprintln!("CA preparation blocked: unsynchronized clock jump");
            } else {
                eprintln!("CA preparation no longer blocked by clock jump");
            }
            preparation_blocked = blocked;
        }
        if credible && synchronized {
            let dir = state_dir.clone();
            let shared = shared.clone();
            let leaf = loaded.der.clone();
            match tokio::task::spawn_blocking(move || {
                super::ca_retire::mark_ready(&dir, &shared, &leaf, at)
            }).await {
                Ok(Ok(true)) => eprintln!("CA retirement waits: restart required"),
                Ok(Ok(false)) => (),
                Ok(Err(error)) => eprintln!("CA retirement readiness failed: {error}"),
                Err(error) => eprintln!("CA retirement readiness task failed: {error}"),
            }
        }
        let preparation_credible = credible && !blocked;
        let due = nova_pki::cert_validity(&ca).is_ok_and(|(start, expiry)| {
            super::ca_preparation::decide(
                expiry, at, preparation_credible && at >= start && at < expiry, false,
            )
        });
        let may_create = ca_gate.check(due, at, monotonic);
        prepare_ca(&state_dir, at, preparation_credible, may_create, &trust, &shared).await;
        if let Err(error) = reconcile_switch_intents(&state_dir, &shared, at, false) {
            eprintln!("CA switch audit reconciliation: {error}");
        }
        if let Err(error) = reconcile_ca_attention(&state_dir, &shared, clock().0) {
            eprintln!("CA rotation attention: {error}");
        }
        let dir = state_dir.clone();
        let current = loaded.clone();
        let old_roots = roots.clone();
        let tls_clock = clock.clone();
        let rebuilt = tokio::task::spawn_blocking(move || {
            let next_roots = super::server_cert::client_roots(&dir, &current, at)?;
            if next_roots == old_roots {
                return Ok(None);
            }
            let tls = super::server_cert::tls_config_with_clock(&dir, &current, &next_roots,
                Some(Arc::new(CertTime(tls_clock))))?;
            Ok::<_, super::init::Error>(Some((tls, next_roots)))
        }).await;
        match rebuilt {
            Ok(Ok(Some((tls, next_roots)))) => {
                let acceptor = Acceptor::with_trust(
                    (*tls).clone(), next_roots.clone(), link_config.clone(), revocation.clone(),
                    { let clock = clock.clone(); Arc::new(move || clock().0) },
                );
                sender.send_replace(Arc::new(acceptor));
                roots = next_roots;
            }
            Ok(Ok(None)) => (),
            Ok(Err(error)) => eprintln!("client trust reload failed: {error}"),
            Err(error) => eprintln!("client trust reload task failed: {error}"),
        }
        if let Some(failed) = notice_state(loaded.not_after, credible, at, failed) {
            server_cert_notice(&shared, loaded.not_after, at, failed);
        }
    }
}

fn schedule_reload_retry(
    next: &mut Option<tokio::time::Instant>, stage: &mut usize, logged: &mut bool,
) {
    const SECONDS: [u64; 4] = [1, 5, 30, 60];
    if !*logged {
        eprintln!("server certificate reload busy; retrying");
        *logged = true;
    }
    let delay = SECONDS[(*stage).min(SECONDS.len() - 1)];
    *stage = (*stage + 1).min(SECONDS.len() - 1);
    *next = Some(tokio::time::Instant::now() + Duration::from_secs(delay));
}

fn first_server_cert_delay(period: Duration) -> Duration {
    period.min(Duration::from_secs(5 * 60))
}

#[cfg(test)]
mod reload_retry_tests {
    #[test]
    fn first_check_is_at_most_five_minutes() {
        use std::time::Duration;
        assert_eq!(super::first_server_cert_delay(Duration::from_secs(30)),
            Duration::from_secs(30));
        assert_eq!(super::first_server_cert_delay(Duration::from_secs(300)),
            Duration::from_secs(300));
        assert_eq!(super::first_server_cert_delay(Duration::from_secs(3600)),
            Duration::from_secs(300));
    }

    #[tokio::test(start_paused = true)]
    async fn retry_delays_are_bounded_and_only_first_attempt_logs() {
        let mut next = None;
        let mut stage = 0;
        let mut logged = false;
        for seconds in [1, 5, 30, 60, 60] {
            super::schedule_reload_retry(&mut next, &mut stage, &mut logged);
            assert_eq!(next.unwrap() - tokio::time::Instant::now(),
                std::time::Duration::from_secs(seconds));
            assert!(logged);
        }
    }
}

pub(crate) fn error_kind(error: &super::init::Error) -> &'static str {
    match error {
        super::init::Error::AlreadyExists(_) => "already_exists",
        super::init::Error::InsecureDirectory(_) => "insecure_directory",
        super::init::Error::RenewalBusy => "busy",
        super::init::Error::ReloadPending => "reload_pending",
        super::init::Error::RetirementPending => "retirement_pending",
        super::init::Error::Io(_) => "io",
        super::init::Error::Pki(_) => "pki",
        super::init::Error::Store(_) => "store",
    }
}

fn device_minor(state: &SharedState, node: &storage::Node) -> storage::Result<Option<u64>> {
    let stored_minor = state.0.peer_minor(&node.id)?;
    let live_minor = state.1.get(&node.id).map(|session| session.minor).or_else(|| {
        state.7.values().find(|session| session.id == node.id).map(|session| session.minor)
    });
    Ok(match (live_minor, stored_minor) {
        (Some(live), Some(stored)) => Some(live.min(stored)),
        (live, stored) => live.or(stored),
    })
}

fn device_fact(
    state: &SharedState, node: &storage::Node, fingerprint: &str,
) -> storage::Result<super::ca_switch::Device> {
    let confirmed_at = state.0.trust_confirmed_at(&node.id, fingerprint)?;
    let minor = device_minor(state, node)?;
    // Confirmations made before protocol tracking existed imply protocol support.
    Ok(super::ca_switch::Device {
        confirmed: confirmed_at.is_some(), confirmed_at, last_seen: node.last_seen,
        protocol_supported: minor.map_or(confirmed_at.is_some(), |minor| minor >= 17),
    })
}

fn switch_devices(
    state: &SharedState, fingerprint: &str,
) -> storage::Result<Vec<super::ca_switch::Device>> {
    let mut devices = Vec::new();
    for node in state.0.list_nodes()? {
        if node.status == storage::NodeStatus::Revoked { continue; }
        // Children use their parent's connection and do not have an independent CA pin.
        if node.parent_id.is_some() { continue; }
        devices.push(device_fact(state, &node, fingerprint)?);
    }
    Ok(devices)
}

pub(super) fn rotation_status(
    dir: &std::path::Path, state: &SharedState, at: i64,
) -> Result<Option<serde_json::Value>, Error> {
    let ca_dir = dir.join("ca");
    let current = nova_pki::Ca::load(&ca_dir)?;
    let (start, expiry) = nova_pki::cert_validity(current.cert_der())?;
    let next = super::server_cert::load_optional_next(&ca_dir)?;
    if next.is_none() && (at < start || at >= expiry
        || expiry.saturating_sub(at) > 3 * 365 * 86_400)
    {
        return Ok(None);
    }
    let phase = if let Some(next) = &next {
        let leaf = super::server_cert::load(dir)?;
        let key = nova_pki::PkiKey::load(&dir.join("server/server.key"))?;
        if next.server_names_verified(&leaf.der, &key, at, true).is_ok() { "switched" }
        else { "distributing" }
    } else { "preparing" };
    let fingerprint = next.as_ref().map(|ca| nova_pki::sha384_hex(ca.cert_der()))
        .unwrap_or_default();
    let mut confirmed = 0;
    let mut missing = Vec::new();
    for node in state.0.list_nodes()? {
        if node.status == storage::NodeStatus::Revoked || node.parent_id.is_some() { continue; }
        let device = device_fact(state, &node, &fingerprint)?;
        if super::ca_switch::ready(&device, at) { confirmed += 1; } else {
            let reason = if !state.0.peer_protocol_unknown(&node.id)?
                && device_minor(state, &node)?.is_some_and(|minor| minor < 17)
            { "unsupported" } else { "pending" };
            let name = if node.display_name.is_empty() { node.id } else { node.display_name };
            missing.push(serde_json::json!({"name": name, "reason": reason}));
        }
    }
    Ok(Some(serde_json::json!({"phase": phase, "confirmed": confirmed, "missing": missing})))
}

fn reconcile_ca_attention(dir: &std::path::Path, shared: &Shared, at: i64) -> Result<(), Error> {
    const SESSION: &str = "nova.ca.rotation.device";
    const KIND: &str = "failed";
    let ca_dir = dir.join("ca");
    let current = nova_pki::Ca::load(&ca_dir)?;
    let (_, expiry) = nova_pki::cert_validity(current.cert_der())?;
    let next = super::server_cert::load_optional_next(&ca_dir)?;
    let fingerprint = next.as_ref().map(|ca| nova_pki::sha384_hex(ca.cert_der()))
        .unwrap_or_default();
    let guard = shared.lock().map_err(|_| std::io::Error::other("store lock poisoned"))?;
    let rotation = rotation_status(dir, &guard, at)?;
    let last_year = expiry.saturating_sub(at) <= 365 * 86_400;
    let date = chrono::DateTime::from_timestamp(expiry, 0)
        .ok_or_else(|| std::io::Error::other("invalid CA expiry"))?
        .with_timezone(&crate::services::time_zone::current()).format("%d/%m/%Y").to_string();
    let (raised, resolved) = guard.0.transaction(|store| {
        let mut raised = Vec::new();
        let mut resolved = Vec::new();
        let mut eligible = HashSet::new();
        let history = store.list_attention(false)?;
        for node in store.list_nodes()? {
            if rotation.is_none() || node.status == storage::NodeStatus::Revoked
                || node.parent_id.is_some() { continue; }
            let fact = device_fact(&guard, &node, &fingerprint)?;
            if super::ca_switch::ready(&fact, at) { continue; }
            if !last_year && expiry.saturating_sub(at) > 2 * 365 * 86_400 { continue; }
            let session = format!("{SESSION}:{}", node.fingerprint);
            eligible.insert((node.id.clone(), session.clone()));
            let name = if node.display_name.is_empty() { &node.id } else { &node.display_name };
            let text = if last_year && (!fact.confirmed || !fact.protocol_supported) {
                format!("{name} tendrá que vincularse otra vez.")
            } else if !store.peer_protocol_unknown(&node.id)?
                && device_minor(&guard, &node)?.is_some_and(|minor| minor < 17)
            {
                format!("{name} necesita actualizar Nova antes del {date}.")
            } else if fact.confirmed && fact.protocol_supported
                && fact.confirmed_at
                    .is_some_and(|confirmed| confirmed < at.saturating_sub(90 * 86_400))
                && fact.last_seen.is_none_or(|seen| seen < at.saturating_sub(90 * 86_400))
            {
                format!("{name} lleva mucho sin conectarse. Conéctalo a Nova antes del {date}.")
            } else {
                format!("{name} aún no ha recibido el certificado principal nuevo. \
                    Conéctalo a Nova antes del {date}.")
            };
            let open = store.open_attention(&node.id, &session, KIND)?;
            if open.as_ref().is_some_and(|item| item.detail.as_deref() == Some(&text)) { continue; }
            if open.is_none() && history.iter().find(|item| {
                item.node == node.id && item.session == session && item.kind == KIND
            }).is_some_and(|item| item.resolution.as_deref() == Some("dismissed")
                && item.detail.as_deref() == Some(&text)) { continue; }
            let item = storage::Attention { question: None,
                id: 0, node: node.id.clone(), session, kind: KIND.into(),
                title: text.clone(), cwd: String::new(),
                detail: Some(text), question_id: None, options: None,
                since: at, created_at: at, updated_at: at, resolved_at: None, resolution: None,
            };
            let (item, _) = store.upsert_attention(&item)?;
            audit_attention(store, &item, "core", "attention.create", None, at)?;
            raised.push(item);
        }
        for item in store.list_attention(true)? {
            if item.session.starts_with(SESSION) && item.kind == KIND
                && !eligible.contains(&(item.node.clone(), item.session.clone()))
            {
                let item = store.resolve_attention(item.id, "cleared", at)?;
                audit_attention(store, &item, "core", "attention.resolve", None, at)?;
                resolved.push(item.id);
            }
        }
        Ok((raised, resolved))
    })?;
    for item in raised {
        crate::services::attention::broadcast_change(&guard.0, &guard.8, Some(&item), vec![]);
    }
    if !resolved.is_empty() {
        crate::services::attention::broadcast_change(&guard.0, &guard.8, None, resolved);
    }
    Ok(())
}

fn unresolved_switch_intents(store: &Store) -> storage::Result<Vec<storage::AuditEntry>> {
    let entries = store.list_ca_switch_audit()?;
    let closed: HashSet<i64> = entries.iter().filter(|entry| {
        matches!(entry.action.as_str(), "ca.server.switch" | "ca.server.switch.cancelled")
    }).filter_map(|entry| serde_json::from_str::<serde_json::Value>(&entry.params_json).ok()?
        .get("intent_seq")?.as_i64()).collect();
    Ok(entries.into_iter().filter(|entry| {
        entry.action == "ca.server.switch.intent" && !closed.contains(&entry.seq)
    }).collect())
}

fn reconcile_switch_intents(
    dir: &std::path::Path, shared: &Shared, at: i64, cancel_old: bool,
) -> Result<(), Error> {
    {
        let guard = shared.lock().map_err(|_| std::io::Error::other("store lock poisoned"))?;
        if unresolved_switch_intents(&guard.0)?.is_empty() { return Ok(()); }
    }
    let _lock = super::server_cert::lock(dir, false)?;
    let leaf = super::server_cert::load(dir)?;
    let key = nova_pki::PkiKey::load(&dir.join("server/server.key"))?;
    let current = nova_pki::Ca::load(&dir.join("ca"))?;
    let old = current.server_names_verified(&leaf.der, &key, at, true).is_ok();
    let next = nova_pki::Ca::load_next(&dir.join("ca")).ok();
    let next_issuer = next.as_ref().is_some_and(|ca| {
        ca.server_names_verified(&leaf.der, &key, at, true).is_ok()
    });
    if !old && !next_issuer { return Err("unrecognized server certificate issuer".into()); }
    let guard = shared.lock().map_err(|_| std::io::Error::other("store lock poisoned"))?;
    guard.0.transaction(|store| {
        let mut completed: HashSet<String> = store.list_ca_switch_audit()?.iter().filter(|entry| {
            entry.action == "ca.server.switch"
        }).filter_map(|entry| serde_json::from_str::<serde_json::Value>(&entry.params_json).ok()?
            .get("fingerprint")?.as_str().map(str::to_owned)).collect();
        for intent in unresolved_switch_intents(store)?.into_iter().rev() {
            let mut params: serde_json::Value = serde_json::from_str(&intent.params_json)
                .map_err(|error| storage::Error::Corrupt(error.to_string()))?;
            let fingerprint = params["fingerprint"].as_str().unwrap_or("").to_owned();
            let matches_next = next_issuer && next.as_ref().is_some_and(|ca| {
                nova_pki::sha384_hex(ca.cert_der()) == fingerprint
            });
            let finish = matches_next && !completed.contains(&fingerprint);
            let cancel = (matches_next && !finish) || (cancel_old && old);
            if !finish && !cancel { continue; }
            params["intent_seq"] = serde_json::json!(intent.seq);
            store.append_audit(&storage::NewAuditEntry {
                ts: at, actor: "core".into(), target_node: None,
                action: if finish { "ca.server.switch" } else { "ca.server.switch.cancelled" }
                    .into(),
                params_json: params.to_string(), outcome: if finish { "ok" } else { "cancelled" }
                    .into(),
            })?;
            if finish { completed.insert(fingerprint); }
        }
        Ok(())
    })?;
    Ok(())
}

fn clear_switch_agreement(store: &storage::Store, gate: &mut super::ca_switch::SwitchGate) {
    let result = match store.get_setting("ca.switch.agreed") {
        Ok(saved) if saved.as_deref().is_none_or(str::is_empty) => Ok(()),
        _ => store.set_setting("ca.switch.agreed", ""),
    };
    match result {
        Ok(()) => {
            gate.clear_pending = false;
            gate.error_logged = false;
        }
        Err(error) => {
            if !gate.error_logged { eprintln!("CA switch agreement write failed: {error}"); }
            gate.error_logged = true;
        }
    }
}

fn switch_candidate(
    dir: &std::path::Path, shared: &Shared, current_der: &[u8], at: i64,
    credible: bool, synchronized: bool,
) -> Result<Option<(String, super::ca_switch::Reason)>, super::init::Error> {
    use super::ca_switch::{self, Decision, Facts, Issuer, Reason};
    let ca_dir = dir.join("ca");
    if !credible || !ca_dir.join("next").exists() { return Ok(None); }
    let current = nova_pki::Ca::load(&ca_dir)?;
    let next = nova_pki::Ca::load_next(&ca_dir)?;
    let leaf = super::server_cert::load(dir)?;
    let key = nova_pki::PkiKey::load(&dir.join("server/server.key"))?;
    let issuer = if current.server_names_verified(&leaf.der, &key, at, true).is_ok() {
        Issuer::Current
    } else if next.server_names_verified(&leaf.der, &key, at, true).is_ok() {
        Issuer::Next
    } else { Issuer::Other };
    let next_ready = current.sign_offer(next.cert_der())
        .and_then(|offer| nova_pki::verify_offer(current.cert_der(), &offer, at)).is_ok();
    let fingerprint = nova_pki::sha384_hex(next.cert_der());
    let (_, current_not_after) = nova_pki::cert_validity(current_der)?;
    let guard = shared.lock().map_err(|_| std::io::Error::other("store lock poisoned"))?;
    let devices = switch_devices(&guard, &fingerprint)?;
    let facts = Facts {
        next_ready, issuer, devices: &devices,
        current_not_after, now: at, clock_credible: credible,
    };
    let reason = match ca_switch::decide(&facts) {
        Decision::Switch(Reason::LastYear) if !synchronized
            && current_not_after.saturating_sub(at) > 90 * 86_400 => None,
        Decision::Switch(reason) => Some(reason),
        Decision::Stay => None,
    };
    Ok(reason.map(|reason| (fingerprint, reason)))
}

fn execute_ca_switch(
    dir: &std::path::Path, shared: &Shared, current_der: &[u8], at: i64,
    monotonic: Duration, credible: bool, synchronized: bool, gate: &mut super::ca_switch::SwitchGate,
) -> Result<bool, super::init::Error> {
    use super::ca_switch::{self, Decision, Facts, Issuer, Reason};
    if gate.clear_pending {
        let guard = shared.lock().map_err(|_| std::io::Error::other("store lock poisoned"))?;
        clear_switch_agreement(&guard.0, gate);
        if gate.clear_pending { return Ok(false); }
    }
    let candidate = switch_candidate(dir, shared, current_der, at, credible, synchronized);
    let (fingerprint, reason) = match candidate {
        Ok(Some(candidate)) => candidate,
        other => {
            gate.reset();
            if let Ok(guard) = shared.lock() {
                clear_switch_agreement(&guard.0, gate);
            }
            return match other {
                Err(error) => Err(error),
                _ => Ok(false),
            };
        }
    };
    let before_gate = || -> Result<_, super::init::Error> {
        let guard = shared.lock().map_err(|_| std::io::Error::other("store lock poisoned"))?;
        let saved = if gate.needs_record() {
            match guard.0.get_setting("ca.switch.agreed") {
                Ok(saved) => saved,
                Err(storage::Error::Sqlite(rusqlite::Error::InvalidColumnType(..)
                    | rusqlite::Error::FromSqlConversionFailure(..))) => None,
                Err(error) => return Err(error.into()),
            }
        } else { None };
        let audit = if saved.is_some() { guard.0.list_ca_switch_audit()? } else { Vec::new() };
        Ok((guard, saved, audit))
    };
    let (guard, mut saved, audit) = match before_gate() {
        Ok(result) => result,
        Err(error) => {
            gate.reset();
            if let Ok(guard) = shared.lock() { clear_switch_agreement(&guard.0, gate); }
            return Err(error);
        }
    };
    if let Some(record) = saved.as_ref().and_then(|value| {
        serde_json::from_str::<serde_json::Value>(value).ok()
    }) {
        let seen = record.get("seen").and_then(|value| value.as_i64());
        let stale = audit.iter().any(|entry| {
            entry.action == "ca.server.switch"
                && seen.is_none_or(|seen| entry.ts >= seen)
                && serde_json::from_str::<serde_json::Value>(&entry.params_json)
                    .is_ok_and(|params| params["fingerprint"] == fingerprint)
        });
        if stale {
            gate.reset();
            clear_switch_agreement(&guard.0, gate);
            if gate.clear_pending { return Ok(false); }
            saved = None;
        }
    }
    let (value, passed) = gate.check(
        &fingerprint, reason, at, monotonic, synchronized, saved.as_deref(),
    );
    match guard.0.set_setting("ca.switch.agreed", &value) {
        Ok(()) => gate.error_logged = false,
        Err(error) => {
            if !gate.error_logged { eprintln!("CA switch agreement write failed: {error}"); }
            gate.error_logged = true;
        }
    }
    drop(guard);
    if !passed { return Ok(false); }
    let reason_before_lock = Some(reason);
    let fingerprint_before_lock = fingerprint;
    let ca_dir = dir.join("ca");
    let lock = super::server_cert::lock(dir, false)?;
    let current = nova_pki::Ca::load(&ca_dir)?;
    let next = nova_pki::Ca::load_next(&ca_dir)?;
    let next_ready = match current.sign_offer(next.cert_der())
        .and_then(|offer| nova_pki::verify_offer(current.cert_der(), &offer, at))
    {
        Ok(()) => true,
        Err(error) => {
            eprintln!("CA switch failed (pki): {error}");
            false
        }
    };
    let leaf = super::server_cert::load(dir)?;
    let key = nova_pki::PkiKey::load(&dir.join("server/server.key"))?;
    let issuer = if current.server_names_verified(&leaf.der, &key, at, true).is_ok() {
        Issuer::Current
    } else if next.server_names_verified(&leaf.der, &key, at, true).is_ok() {
        Issuer::Next
    } else {
        Issuer::Other
    };
    let (_, current_not_after) = nova_pki::cert_validity(current.cert_der())?;
    let fingerprint = nova_pki::sha384_hex(next.cert_der());
    let guard = shared.lock().map_err(|_| std::io::Error::other("store lock poisoned"))?;
    let plan = guard.0.transaction(|store| {
        let devices = switch_devices(&guard, &fingerprint)?;
        let facts = Facts {
            next_ready, issuer, devices: &devices, current_not_after, now: at,
            clock_credible: credible,
        };
        let Decision::Switch(reason) = ca_switch::decide(&facts) else {
            gate.reset();
            return Ok(None);
        };
        if Some(reason) != reason_before_lock || fingerprint != fingerprint_before_lock
            || (reason == Reason::LastYear && !synchronized
                && current_not_after.saturating_sub(at) > 90 * 86_400)
        {
            gate.reset();
            return Ok(None);
        }
        let ready = devices.iter().filter(|device| ca_switch::ready(device, at)).count();
        let reason = match reason {
            Reason::AllConfirmed => "all_confirmed",
            Reason::LastYear => "last_year",
        };
        let params = serde_json::json!({
            "reason": reason, "total": devices.len(), "confirmed": ready,
            "missing": devices.len() - ready, "fingerprint": fingerprint,
        });
        let mut reusable = None;
        for intent in unresolved_switch_intents(store)?.into_iter().rev() {
            let mut saved: serde_json::Value = serde_json::from_str(&intent.params_json)
                .map_err(|error| storage::Error::Corrupt(error.to_string()))?;
            if saved["fingerprint"] == fingerprint && saved["reason"] == reason
                && reusable.is_none()
            {
                reusable = Some((intent.seq, saved));
                continue;
            }
            saved["intent_seq"] = serde_json::json!(intent.seq);
            store.append_audit(&storage::NewAuditEntry {
                ts: at, actor: "core".into(), action: "ca.server.switch.cancelled".into(),
                target_node: None, params_json: saved.to_string(), outcome: "cancelled".into(),
            })?;
        }
        if reusable.is_some() { return Ok(reusable); }
        let intent = store.append_audit(&storage::NewAuditEntry {
            ts: at, actor: "core".into(), action: "ca.server.switch.intent".into(),
            target_node: None, params_json: params.to_string(), outcome: "pending".into(),
        })?;
        Ok(Some((intent.seq, params)))
    })?;
    let Some((intent_seq, mut params)) = plan else {
        clear_switch_agreement(&guard.0, gate);
        return Ok(false);
    };
    let switched = super::server_cert::switch_server_cert_locked(dir, at, &lock)?;
    if !matches!(switched, super::server_cert::Outcome::Renewed(_)) { return Ok(false); }
    params["intent_seq"] = serde_json::json!(intent_seq);
    if let Err(error) = guard.0.append_audit(&storage::NewAuditEntry {
        ts: at, actor: "core".into(), action: "ca.server.switch".into(),
        target_node: None, params_json: params.to_string(), outcome: "ok".into(),
    }) {
        let old = pem::encode(&pem::Pem::new("CERTIFICATE", leaf.der));
        nova_pki::write_certificate(&dir.join("server/server.crt"), old.as_bytes())?;
        return Err(error.into());
    }
    gate.reset();
    clear_switch_agreement(&guard.0, gate);
    Ok(true)
}

async fn prepare_ca(
    dir: &std::path::Path,
    at: i64,
    credible: bool,
    may_create: bool,
    trust: &Arc<Mutex<super::trust::TrustState>>,
    shared: &Shared,
) {
    let dir = dir.to_owned();
    let result = tokio::task::spawn_blocking(move || {
        let result = (|| {
        let Some((next, created)) = super::ca_preparation::prepare_with_gate(&dir, at, credible, may_create)? else {
            return Ok(None);
        };
        let current = nova_pki::Ca::load(&dir.join("ca"))?;
        let offer = current.sign_offer(next.cert_der())?;
        nova_pki::verify_offer(current.cert_der(), &offer, at)?;
        let entry = storage::NewAuditEntry {
            ts: at, actor: "core".into(), action: "ca.next.created".into(),
            target_node: None,
            params_json: serde_json::json!({
                "fingerprint": nova_pki::sha384_hex(&offer.next_ca)
            }).to_string(),
            outcome: "ok".into(),
        };
        let audit = Store::open(dir.join("core.db")).and_then(|store| {
            store.transaction(|store| {
                if !store.has_audit(&entry.action, &entry.params_json)? {
                    store.append_audit(&entry)?;
                }
                Ok(())
            })
        });
        if let Err(error) = audit {
            eprintln!("next CA audit failed: {error}");
        }
        Ok::<_, super::init::Error>(Some((offer, created)))
        })();
        let invalid = nova_pki::Ca::load_next(&dir.join("ca")).ok()
            .and_then(|next| nova_pki::cert_validity(next.cert_der()).ok())
            .is_none_or(|(start, end)| start > at.saturating_add(86_400) || end < at);
        (invalid, result)
    }).await;
    if matches!(&result, Ok((true, _)) | Err(_)) {
        if let Ok(mut state) = trust.lock() {
            state.clear_offer();
        }
    }
    match result {
        Ok((false, Ok(Some((offer, _created))))) => {
            let fingerprint = nova_pki::sha384_hex(&offer.next_ca);
            let state = super::trust::TrustState::with_offer(offer);
            let Ok(guard) = shared.lock() else { return };
            let Ok(mut active) = trust.lock() else { return };
            active.update(state);
            for (id, session) in &guard.1 {
                if guard.0.trust_confirmed(id, &fingerprint).unwrap_or(false) {
                    continue;
                }
                if let Ok(node) = guard.0.get_node(id) {
                    if let Some(message) = active.offer_once(session.minor, &node) {
                        let envelope = Envelope::new("trust-update", id.clone(), None, message);
                        if session.sender.try_send(envelope).is_err() {
                            active.reset_session(id);
                            eprintln!("next CA offer to {id} could not be queued");
                        }
                    }
                }
            }
            for (id, session) in &guard.7 {
                if guard.0.trust_confirmed(id, &fingerprint).unwrap_or(false) {
                    continue;
                }
                if let Ok(node) = guard.0.get_node(id) {
                    if let Some(message) = active.offer_once(session.minor, &node) {
                        let envelope = Envelope::new("trust-update", id.clone(), None, message);
                        if session.sender.try_send(envelope).is_err() {
                            active.reset_session(id);
                            eprintln!("next CA offer to {id} could not be queued");
                        }
                    }
                }
            }
        }
        Ok((_, Ok(None))) | Ok((true, Ok(Some(_)))) => (),
        Ok((_, Err(super::init::Error::RenewalBusy))) => {
            eprintln!("next CA preparation busy; retrying at the next check");
        }
        Ok((_, Err(error))) => {
            let kind = match &error {
                super::init::Error::Io(error) => format!("{:?}", error.kind()),
                super::init::Error::Pki(nova_pki::Error::Io(error)) => {
                    format!("{:?}", error.kind())
                }
                _ => "invalid material or generation failure".into(),
            };
            eprintln!("next CA preparation failed: {kind}");
        }
        Err(_) => eprintln!("next CA preparation task failed"),
    }
}

/// Decide whether a failed renewal notice should be raised or resolved.
fn notice_state(not_after: i64, not_before_ok: bool, now: i64, failed: bool) -> Option<bool> {
    if !not_before_ok {
        None
    } else if not_after.saturating_sub(now) > 7 * 86_400 {
        Some(false)
    } else if failed {
        Some(true)
    } else {
        None
    }
}

fn server_cert_notice(shared: &Shared, expiry: i64, at: i64, failed: bool) {
    const NODE: &str = "core";
    const SESSION: &str = "nova.server.cert";
    const KIND: &str = "failed";
    let guard = match shared.lock() {
        Ok(guard) => guard,
        Err(error) => { eprintln!("server certificate notice lock: {error}"); return; }
    };
    let result = guard.0.transaction(|store| {
        let open = store.open_attention(NODE, SESSION, KIND)?;
        if !failed {
            return match open {
                Some(item) => {
                    let item = store.resolve_attention(item.id, "cleared", at)?;
                    audit_attention(store, &item, "core", "attention.resolve", None, at)?;
                    Ok((None, Some(item.id)))
                }
                None => Ok((None, None)),
            };
        }
        if expiry.saturating_sub(at) > 7 * 86_400 || open.is_some() {
            return Ok((None, None));
        }
        let since = expiry.saturating_sub(7 * 86_400);
        if store.resolved_attention_since(NODE, SESSION, KIND, since)? {
            return Ok((None, None));
        }
        let date = chrono::DateTime::from_timestamp(expiry, 0)
            .ok_or_else(|| storage::Error::InvalidState("invalid certificate expiry timestamp".into()))?
            .with_timezone(&crate::services::time_zone::current()).format("%d/%m/%Y");
        let item = storage::Attention { question: None,
            id: 0, node: NODE.into(), session: SESSION.into(), kind: KIND.into(),
            title: format!("El certificado del servidor caduca el {date}"), cwd: String::new(),
            detail: None, question_id: None, options: None, since, created_at: at,
            updated_at: at, resolved_at: None, resolution: None,
        };
        let (item, _) = store.upsert_attention(&item)?;
        audit_attention(store, &item, "core", "attention.create", None, at)?;
        Ok((Some(item), None))
    });
    match result {
        Ok((Some(item), _)) => {
            crate::services::attention::broadcast_change(&guard.0, &guard.8, Some(&item), vec![]);
        }
        Ok((_, Some(id))) => {
            crate::services::attention::broadcast_change(&guard.0, &guard.8, None, vec![id]);
        }
        Ok(_) => (),
        Err(error) => eprintln!("server certificate notice: {error}"),
    }
}

fn next_worker_restart_delay(delay: Duration) -> Duration { (delay * 2).min(Duration::from_secs(5)) }

fn next_accept_delay(delay: Duration, success: bool) -> Duration {
    if success {
        Duration::from_millis(50)
    } else {
        (delay * 2).min(Duration::from_secs(1))
    }
}

pub(crate) struct SessionEntry {
    pub(crate) minor: u64,
    pub(crate) screen: Option<nova_proto::Screen>,
    pub(crate) sender: mpsc::Sender<Envelope>,
    pub(crate) replaced: Arc<Notify>,
    pub(crate) revoked: Arc<Notify>,
    pub(crate) announced: HashSet<String>,
    pub(crate) child_online: mpsc::UnboundedSender<String>,
}

#[cfg(unix)]
fn socket_identity(path: &std::path::Path) -> std::io::Result<(u64, u64)> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    let metadata = std::fs::symlink_metadata(path)?;
    if !metadata.file_type().is_socket() { return Err(std::io::Error::other("not a socket")); }
    Ok((metadata.dev(), metadata.ino()))
}

async fn shutdown_proxy_after_brain(mut brain: watch::Receiver<Option<crate::brain::client::BrainClient>>, stop: watch::Sender<bool>, mut proxy: JoinHandle<()>) {
    if tokio::time::timeout(Duration::from_secs(6), async { while brain.changed().await.is_ok() {} }).await.is_err() {
        eprintln!("timed out waiting for brain shutdown");
    }
    let _ = stop.send(true);
    if tokio::time::timeout(Duration::from_secs(1), &mut proxy).await.is_err() { proxy.abort(); }
}

#[cfg(unix)]
fn resolver_restart(turns: &crate::services::turns::TurnHub) {
    eprintln!("brain resolver configuration changed; restarting when idle");
    turns.request_settings_restart();
}

pub(crate) type SharedState = (
    Store,
    HashMap<String, SessionEntry>,
    HashMap<String, mpsc::Sender<Envelope>>,
    HashSet<String>,
    Duration,
    HashMap<String, u64>,
    Duration,
    HashMap<String, ControlEntry>,
    tokio::sync::broadcast::Sender<nova_proto::ControlAttentionChanged>,
    mpsc::Sender<crate::services::announcer::ConvEvent>,
);
pub(crate) type Shared = Arc<Mutex<SharedState>>;

pub(crate) fn pwa_linked_notice(shared: &Shared, id: &str, name: &str) {
    let result = (|| {
        let guard = shared.lock().map_err(|_| ())?;
        let at = now();
        let item = storage::Attention { question: None,
            id: 0, node: id.into(), session: format!("pwa:{id}"), kind: "finished".into(),
            title: "Nuevo dispositivo vinculado".into(),
            detail: Some(format!("{name} se ha vinculado a Nova. Si no has sido tú, revócalo.")),
            cwd: String::new(), question_id: None, options: None, since: at, created_at: at,
            updated_at: at, resolved_at: None, resolution: None,
        };
        let (item, _) = guard.0.upsert_attention(&item).map_err(|_| ())?;
        crate::services::attention::broadcast_change(&guard.0, &guard.8, Some(&item), vec![]);
        Ok::<_, ()>(())
    })();
    if result.is_err() { eprintln!("pwa: could not record linked-device notice"); }
}

pub(crate) fn audit_mcp_blocked(shared: &Shared, name: Option<&str>) {
    if let Ok(guard) = shared.lock() {
        let params = name.map(|name| serde_json::json!({"name":name})).unwrap_or_else(|| serde_json::json!({}));
        if guard.0.append_audit(&storage::NewAuditEntry { ts: now(), actor: "mcp".into(), action: "mcp.blocked".into(), target_node: None, params_json: params.to_string(), outcome: "denied".into() }).is_err() { eprintln!("mcp: could not audit blocked call"); }
    } else { eprintln!("mcp: could not audit blocked call"); }
}

pub(crate) fn style_get(shared: &Shared) -> nova_proto::StyleAvatar {
    let guard = shared.lock().unwrap_or_else(|e| e.into_inner());
    style_from_store(&guard.0)
}

fn style_from_store(store: &Store) -> nova_proto::StyleAvatar {
    match store.get_setting("style.avatar").ok().flatten().as_deref() {
        Some("gentleman") => nova_proto::StyleAvatar::Gentleman,
        _ => nova_proto::StyleAvatar::Pablo,
    }
}

pub(crate) fn style_set(shared: &Shared, avatar: nova_proto::StyleAvatar, actor: &str) -> Result<nova_proto::StyleAvatar, crate::services::ServiceError> {
    use crate::services::ServiceError;
    let value = match avatar {
        nova_proto::StyleAvatar::Pablo => "pablo",
        nova_proto::StyleAvatar::Gentleman => "gentleman",
        nova_proto::StyleAvatar::Unknown => return Err(ServiceError { code: "invalid".into(), message: "invalid avatar".into() }),
    };
    // The shared lock serializes persistence and enqueueing, preserving event order.
    let guard = shared.lock().unwrap_or_else(|e| e.into_inner());
    if style_from_store(&guard.0) != avatar {
        guard.0.transaction(|store| {
            store.set_setting("style.avatar", value)?;
            store.append_audit(&storage::NewAuditEntry { ts: now(), actor: actor.into(), action: "settings.style.set".into(), target_node: None, params_json: serde_json::json!({"avatar": value}).to_string(), outcome: "ok".into() })?;
            Ok(())
        }).map_err(|error| ServiceError { code: "internal".into(), message: error.to_string() })?;
        let event = Envelope::new("style-changed", "core", None, Message::ControlStyleChanged(nova_proto::ControlStyleChanged { avatar }));
        for control in guard.7.values().filter(|control| control.minor >= nova_proto::STYLE_MINOR) {
            if let Err(mpsc::error::TrySendError::Full(_)) = control.sender.try_send(event.clone()) { eprintln!("control {}: style change dropped: outbound queue full", control.id); }
        }
    }
    Ok(avatar)
}

#[cfg(unix)]
pub(crate) fn broadcast_desktop(shared: &Shared, message: Message) {
    let event = Envelope::new("desktop-changed", "core", None, message);
    if let Ok(mut guard) = shared.lock() {
        for control in guard.7.values_mut() {
            if matches!(control.sender.try_send(event.clone()), Err(mpsc::error::TrySendError::Full(_))) && !control.desktop_drop_logged {
                eprintln!("control {}: desktop notification dropped; resynchronize on reconnect", control.id);
                control.desktop_drop_logged = true;
            }
        }
    }
}

pub(crate) enum ScheduledVoice {
    Scheduled(String),
    Notice(Vec<String>),
}

pub(crate) struct ControlEntry {
    pub(crate) id: String,
    pub(crate) minor: u64,
    pub(crate) quiet_last: Option<(u64, bool)>,
    pub(crate) sender: mpsc::Sender<Envelope>,
    pub(crate) file_replies: HashMap<String, tokio::sync::oneshot::Sender<Envelope>>,
    replaced: Arc<Notify>,
    pub(crate) revoked: Arc<Notify>,
    desktop_drop_logged: bool,
    lag_test: Arc<LagTest>,
    pub(crate) schedule_voice:
        Option<(mpsc::Sender<ScheduledVoice>, Arc<std::sync::atomic::AtomicBool>)>,
    pub(crate) notice_connection: u64,
    pub(crate) notice_started: Arc<Mutex<Vec<String>>>,
}

#[cfg(test)]
pub(crate) fn terminal_notice_test_entry(
    voice: mpsc::Sender<ScheduledVoice>,
) -> (ControlEntry, mpsc::Receiver<Envelope>) {
    let (sender, receiver) = mpsc::channel(8);
    (ControlEntry {
        id: "board".into(), minor: nova_proto::PROTOCOL_MINOR, quiet_last: None,
        sender, file_replies: HashMap::new(), replaced: Arc::new(Notify::new()),
        revoked: Arc::new(Notify::new()), desktop_drop_logged: false,
        lag_test: Arc::new(LagTest::default()),
        schedule_voice: Some((voice, Arc::new(std::sync::atomic::AtomicBool::new(true)))),
        notice_connection: 1, notice_started: Default::default(),
    }, receiver)
}

#[derive(Default)]
struct LagTest {
    notify: Notify,
    fail: std::sync::atomic::AtomicBool,
    fill_on_withdrawal: std::sync::atomic::AtomicBool,
    pending_observed: Arc<std::sync::atomic::AtomicBool>,
}

struct DispatchGuard {
    shared: Shared,
    id: String,
    node: String,
    armed: bool,
}

impl Drop for DispatchGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        match self.shared.lock() {
            Ok(mut guard) => {
                guard.3.remove(&self.id);
                guard.2.remove(&self.id);
                if let Err(error) = Runtime::new(&guard.0).requeue_undelivered(
                    &self.node,
                    std::slice::from_ref(&self.id),
                    now(),
                ) {
                    eprintln!("cancelled dispatch {}: {error}", self.id);
                }
            }
            Err(error) => eprintln!("cancelled dispatch {} lock: {error}", self.id),
        }
    }
}

fn schedule_maintenance(store: &Store, at: i64) -> storage::Result<(usize, Vec<i64>)> {
    let pruned = store.prune_scheduled_runs(at)?;
    let mut expired = super::schedule_ops::expire_confirmations(store, at)?;
    expired.extend(super::pending_actions::expire(store, at)?);
    match super::secret_proposals::expire(store, at) {
        Ok(ids) => expired.extend(ids),
        Err(error) => {
            if let storage::Error::Sqlite(rusqlite::Error::SqliteFailure(code, _)) = error {
                eprintln!("secret vault: proposal expiry: database ({})", code.extended_code & 0xff);
            } else {
                eprintln!("secret vault: proposal expiry: database");
            }
        }
    }
    match super::skill_proposals::expire(store, at) {
        Ok(ids) => expired.extend(ids),
        Err(error) => {
            if let storage::Error::Sqlite(rusqlite::Error::SqliteFailure(code, _)) = error {
                eprintln!("skill proposal expiry: database ({})", code.extended_code & 0xff);
            } else {
                eprintln!("skill proposal expiry: database");
            }
        }
    }
    Ok((pruned, expired))
}

fn skill_attention_answer(shared: &Shared, dir: &std::path::Path, turns: &crate::services::turns::TurnHub, actor: &crate::services::Actor, id: i64, value: &str, minor: u64) -> Option<Result<(), crate::services::ServiceError>> {
    use super::skill_proposals::Outcome;
    let guard=match shared.lock() { Ok(g)=>g, Err(_)=>return Some(Err(crate::services::ServiceError {code:"internal".into(),message:"store unavailable".into()})) };
    let item=match guard.0.get_attention(id) { Ok(item)=>item, Err(_)=>return None };
    if !super::skill_proposals::is_proposal(&item.session) {return None;}
    if minor < nova_proto::SECRETS_MINOR {return Some(Err(crate::services::ServiceError {code:"unsupported".into(),message:"Actualiza Control para responder a esta propuesta".into()}));}
    let outcome=match super::skill_proposals::answer(&guard.0,dir,id,value,&actor.as_audit(),now()) { Ok(outcome)=>outcome,Err(error)=>return Some(Err(error.into())) };
    crate::services::attention::broadcast_change(&guard.0,&guard.8,None,vec![id]);
    if outcome==Outcome::Allowed { turns.request_settings_restart(); }
    match outcome { Outcome::Stale=>Some(Err(crate::services::ServiceError {code:"invalid".into(),message:"La propuesta ya no es válida porque algo ha cambiado. Pide a Nova que la repita.".into()})), Outcome::Expired=>Some(Err(crate::services::ServiceError {code:"invalid".into(),message:"Esta solicitud ha caducado".into()})), _=>Some(Ok(())) }
}

fn secret_attention_answer(shared: &Shared, dir: &std::path::Path, turns: &crate::services::turns::TurnHub, actor: &crate::services::Actor, id: i64, value: &str, minor: u64) -> Option<Result<(), crate::services::ServiceError>> {
    use super::secret_proposals::Outcome;
    let guard=match shared.lock() { Ok(g)=>g, Err(_)=>return Some(Err(crate::services::ServiceError {code:"internal".into(),message:"store unavailable".into()})) };
    let item=match guard.0.get_attention(id) { Ok(item)=>item, Err(_)=>return None };
    if !super::secret_proposals::is_proposal(&item.session) {return None;}
    if minor < nova_proto::SECRETS_MINOR {return Some(Err(crate::services::ServiceError {code:"unsupported".into(),message:"Actualiza Control para responder a esta propuesta".into()}));}
    let outcome=match super::secret_proposals::answer(&guard.0,dir,id,value,&actor.as_audit(),now()) { Ok(outcome)=>outcome,Err(error)=>return Some(Err(error.into())) };
    crate::services::attention::broadcast_change(&guard.0,&guard.8,None,vec![id]);
    if outcome==Outcome::Allowed {
        broadcast_secret_snapshot(&guard,dir);
        match crate::storage::McpStore::new(&guard.0,dir).list().ok().and_then(|list|serde_json::to_value(list).ok()).and_then(|v|serde_json::from_value::<Vec<nova_proto::McpServer>>(v).ok()) {
            Some(servers)=>{let event=Envelope::new("mcp-changed","core",None,Message::ControlMcpChanged(nova_proto::ControlMcpChanged {servers})); for control in guard.7.values() {if let Err(error)=control.sender.try_send(event.clone()) {eprintln!("control {}: MCP change dropped: {error}",control.id);}}},
            None=>eprintln!("mcp: snapshot unavailable; change not broadcast"),
        }
        super::mcp_ops::on_mcp_changed(turns);
    }
    match outcome { Outcome::Stale=>Some(Err(crate::services::ServiceError {code:"invalid".into(),message:"La propuesta ya no es válida porque algo ha cambiado. Pide a Nova que la repita.".into()})), Outcome::Expired=>Some(Err(crate::services::ServiceError {code:"invalid".into(),message:"Esta solicitud ha caducado".into()})), _=>Some(Ok(())) }
}

fn schedule_attention_answer(shared: &Shared, wake: &Notify, actor: &crate::services::Actor, id: i64, value: &str) -> Option<Result<(), crate::services::ServiceError>> {
    let guard = match shared.lock() {
        Ok(guard) => guard,
        Err(_) => return Some(Err(crate::services::ServiceError { code:"internal".into(), message:"store unavailable".into() })),
    };
    let item = match guard.0.get_attention(id) { Ok(item) => item, Err(_) => return None };
    if item.kind != "needs_you" || !item.session.starts_with("nova.schedule.confirm:") { return None; }
    let result = super::schedule_ops::answer_confirmation(&guard.0, wake, id, value, &actor.as_audit(), now()).map_err(crate::services::ServiceError::from);
    if result.is_ok() { crate::services::attention::broadcast_change(&guard.0, &guard.8, None, vec![id]); }
    Some(result)
}

fn action_attention_answer(shared: &Shared, dir: &std::path::Path,
    permits: &Arc<tokio::sync::Semaphore>, wake: &Arc<Notify>, actor: &crate::services::Actor,
    id: i64, value: &str) -> Option<Result<(), crate::services::ServiceError>>
{
    let guard = match shared.lock() {
        Ok(guard) => guard,
        Err(_) => return Some(Err(crate::services::ServiceError { code: "internal".into(), message: "store unavailable".into() })),
    };
    let item = match guard.0.get_attention(id) { Ok(item) => item, Err(_) => return None };
    if item.kind != "needs_you" || !item.session.starts_with(super::pending_actions::PREFIX) { return None; }
    let result = super::pending_actions::decide(&guard.0, id, value, &actor.as_audit(), now());
    if result.is_ok() { crate::services::attention::broadcast_change(&guard.0, &guard.8, None, vec![id]); }
    drop(guard);
    Some(result.map(|request| {
        if let Some(request) = request {
            tokio::spawn(super::pending_actions::run(shared.clone(), dir.to_path_buf(), request,
                id, permits.clone(), wake.clone()));
        }
    }))
}

pub(super) fn broadcast_schedule(guard: &SharedState, wake: &Notify) {
    match super::schedule_ops::control_snapshot(&guard.0, wake, now()) {
        Ok(tasks) => {
            let event = Envelope::new("schedule-changed", "core", None, Message::ControlScheduleChanged(nova_proto::ControlScheduleChanged { tasks }));
            for control in guard.7.values() {
                if let Err(error) = control.sender.try_send(event.clone()) { eprintln!("control {}: schedule change dropped: {error}", control.id); }
            }
        }
        Err(error) => eprintln!("schedule snapshot: {error}"),
    }
}

fn control_schedule(shared: &Shared, wake: &Notify, actor: &str, message: &Message) -> Option<nova_proto::ControlScheduleResult> {
    use serde_json::{json, Value};
    let mut invalid = None;
    let (request, changed) = match message {
        Message::ControlScheduleList(_) => (json!({"action":"list"}), false),
        Message::ControlScheduleUpsert(upsert) => {
            let mut fields = match upsert.task.as_object() {
                Some(fields) => fields.clone(),
                None => { invalid = Some("El campo task debe ser un objeto"); serde_json::Map::new() }
            };
            let id = fields.remove("id");
            let action = match id {
                None | Some(Value::Null) => "create",
                Some(Value::String(id)) if !id.trim().is_empty() => { fields.insert("task_id".into(), Value::String(id)); "update" },
                _ => { invalid = Some("El campo id debe ser un identificador válido"); "create" },
            };
            fields.insert("action".into(), Value::String(action.into()));
            (Value::Object(fields), true)
        }
        Message::ControlScheduleDelete(v) => (json!({"action":"delete","task_id":v.id}), true),
        Message::ControlScheduleEnable(v) => (json!({"action":"set_enabled","task_id":v.id,"enabled":v.enabled}), true),
        Message::ControlScheduleRunNow(v) => (json!({"action":"run_now","task_id":v.id}), true),
        Message::ControlScheduleRuns(v) => {
            let mut request = json!({"action":"runs","task_id":v.id});
            if let Some(limit) = v.limit { request["limit"] = json!(limit); }
            (request, false)
        }
        _ => return None,
    };
    let failure = |code: &str, message: &str| nova_proto::ControlScheduleResult { ok:false, tasks:None, task:None, runs:None, error:Some(nova_proto::ScheduleError { code:code.into(), message:message.into() }) };
    if let Some(error) = invalid { return Some(failure("invalid", error)); }
    let guard = match shared.lock() { Ok(guard) => guard, Err(_) => return Some(failure("internal", "store unavailable")) };
    let response = super::schedule_ops::run_now_registered(&guard.0, wake, &request, &format!("control:{actor}"), now(), Some(actor));
    if response["ok"] != true { return Some(failure(response["error"]["code"].as_str().unwrap_or("internal"), response["error"]["message"].as_str().unwrap_or("schedule operation failed"))); }
    let result = (|| -> Result<_, String> {
        let tasks = if response.get("tasks").is_some() { Some(super::schedule_ops::control_snapshot(&guard.0, wake, now()).map_err(|e| e.to_string())?) } else { None };
        let task = response.get("task").map(|task| super::schedule_ops::control_task(&guard.0, task).map_err(|e| e.to_string())).transpose()?;
        let runs = response.get("runs").map(|runs| serde_json::from_value(runs.clone()).map_err(|e| format!("{e}"))).transpose()?;
        Ok(nova_proto::ControlScheduleResult { ok:true, tasks, task, runs, error:None })
    })();
    if changed { broadcast_schedule(&guard, wake); }
    Some(result.unwrap_or_else(|error| failure("internal", &error)))
}

fn file_request(shared: &Shared, dir: &std::path::Path, sender: nova_proto::FileParty, message: &Message) -> Message {
    use nova_proto::{FileAccept, FileAck, FileReject, FileResult};
    let reject = |id: &str, error: String| Message::FileReject(FileReject { transfer_id:id.into(), code:if error == crate::services::file_store::FORBIDDEN_OFFER { "forbidden" } else { "invalid" }.into(), message:error });
    let result = |id: &str, error: Option<String>| Message::FileResult(FileResult { transfer_id:id.into(), ok:error.is_none(), path:None, error });
    let operation = || -> Result<Message, String> {
        if let Message::FileDone(v) = message {
            let transfer = {
                let guard = shared.lock().map_err(|_| "Almacenamiento no disponible".to_string())?;
                let store = crate::services::file_store::FileStore::new(&guard.0, dir);
                if store.get(&v.transfer_id)?.offer.from != sender { return Err("Transferencia no autorizada".into()); }
                store.prepare_done(&v.transfer_id)?
            };
            // file_request itself runs in spawn_blocking at both call sites.
            let valid = crate::services::file_store::FileStore::verify_done(dir, &transfer)?;
            let guard = shared.lock().map_err(|_| "Almacenamiento no disponible".to_string())?;
            let store = crate::services::file_store::FileStore::new(&guard.0, dir);
            let done = store.finish_done(&transfer, valid).and_then(|_| store.take_fetched_attachment(&v.transfer_id, &dir.join("brain/root/work")).map(|_| ()));
            return Ok(result(&v.transfer_id, done.err()));
        }
        let guard = shared.lock().map_err(|_| "Almacenamiento no disponible".to_string())?;
        let store = crate::services::file_store::FileStore::new(&guard.0, dir);
        let owner = |id: &str| -> Result<(), String> {
            if store.get(id)?.offer.from != sender { return Err("Transferencia no autorizada".into()); }
            Ok(())
        };
        Ok(match message {
            Message::FileOffer(v) => match store.offer(v, sender.clone()) { Ok(offset) => Message::FileAccept(FileAccept { transfer_id:v.transfer_id.clone(), offset }), Err(e) => reject(&v.transfer_id, e) },
            Message::FileChunk(v) => match owner(&v.transfer_id).and_then(|_| store.chunk(&v.transfer_id, v.offset, &v.data)) { Ok(offset) => Message::FileAck(FileAck { transfer_id:v.transfer_id.clone(), offset }), Err(e) => reject(&v.transfer_id, e) },
            Message::FileDone(_) => unreachable!(),
            Message::FileCancel(v) => result(&v.transfer_id, owner(&v.transfer_id).and_then(|_| store.cancel(&v.transfer_id)).err()),
            _ => unreachable!(),
        })
    };
    let reply = operation().unwrap_or_else(|e| match message {
        Message::FileOffer(v) => reject(&v.transfer_id, e),
        Message::FileChunk(v) => reject(&v.transfer_id, e),
        Message::FileDone(v) => result(&v.transfer_id, Some(e)),
        Message::FileCancel(v) => result(&v.transfer_id, Some(e)),
        _ => unreachable!(),
    });
    if let (Message::FileDone(done), Message::FileResult(response)) = (message, &reply) {
        if response.ok {
            let destination = shared.lock().ok().and_then(|guard| crate::services::file_store::FileStore::new(&guard.0, dir).get(&done.transfer_id).ok()).map(|t| t.offer.to.kind);
            if let Some(kind) = destination {
                let shared = shared.clone(); let dir = dir.to_owned(); let id = done.transfer_id.clone();
                tokio::spawn(async move { match kind {
                    nova_proto::FilePartyKind::Node => { let _ = super::file_ops::deliver_to_node(&shared, &dir, &id).await; },
                    nova_proto::FilePartyKind::Control => { let _ = super::file_ops::deliver_to_control(&shared, &dir, &id).await; },
                    _ => (),
                } });
            }
        }
    }
    reply
}

fn is_file_request(message: &Message) -> bool {
    matches!(message, Message::FileOffer(_) | Message::FileChunk(_) | Message::FileDone(_) | Message::FileCancel(_))
}

fn broadcast_secrets(state: &SharedState, secrets: Vec<nova_proto::SecretEntry>) {
    let event = Envelope::new("secret-changed", "core", None, Message::ControlSecretChanged(nova_proto::ControlSecretChanged { secrets }));
    for control in state.7.values().filter(|control| control.minor >= nova_proto::SECRETS_MINOR) {
        if control.sender.try_send(event.clone()).is_err() { eprintln!("control {}: secret change dropped", control.id); }
    }
}

fn broadcast_secret_snapshot(state: &SharedState, dir: &std::path::Path) {
    let snapshot = super::secret_ops::request(&state.0, dir, "control:system", &Message::ControlSecretList(nova_proto::ControlSecretList {}), now());
    if let Some(secrets) = snapshot.secrets { broadcast_secrets(state, secrets); }
    else { eprintln!("secret vault: snapshot unavailable; change not broadcast"); }
}

fn control_secret(shared: &Shared, dir: &std::path::Path, actor: &str, message: &Message, turns: &crate::services::turns::TurnHub) -> nova_proto::ControlSecretResult {
    let failure = || nova_proto::ControlSecretResult { ok:false, secrets:None, secret:None, error:Some(nova_proto::ScheduleError { code:"internal".into(), message:"Error de almacenamiento".into() }) };
    let Ok(state) = shared.lock() else { super::secret_ops::log_error(message, "lock unavailable"); return failure(); };
    let actor = format!("control:{actor}");
    let name = match message { Message::ControlSecretUpsert(v) => Some(v.name.as_str()), Message::ControlSecretDelete(v) => Some(v.name.as_str()), _ => None };
    if let Some(name) = name {
        let operation = state.0.transaction(|store| {
            let before = super::secret_ops::remote_resolvability(store, dir, name).map_err(crate::storage::Error::InvalidState)?;
            let result = super::secret_ops::request(store, dir, &actor, message, now());
            if !result.ok { return Ok((result, false, None)); }
            let after = super::secret_ops::remote_resolvability(store, dir, name).map_err(crate::storage::Error::InvalidState)?;
            let snapshot = super::secret_ops::request(store, dir, &actor, &Message::ControlSecretList(nova_proto::ControlSecretList {}), now());
            let secrets = snapshot.secrets.ok_or_else(|| crate::storage::Error::InvalidState("Error de almacenamiento".into()))?;
            Ok((result, before != after, Some(secrets)))
        });
        let (result, changed, secrets) = match operation {
            Ok(result) => result,
            Err(error) => {
                match error { crate::storage::Error::InvalidState(reason) => super::secret_ops::log_error(message, &reason), _ => super::secret_ops::log_error(message, "Error de almacenamiento") }
                return failure();
            }
        };
        if changed { super::mcp_ops::on_mcp_changed(turns); }
        if let Some(secrets) = secrets { broadcast_secrets(&state, secrets); }
        result
    } else {
        super::secret_ops::request(&state.0, dir, &actor, message, now())
    }
}

fn control_mcp(shared: &Shared, dir: &std::path::Path, actor: &str, message: &Message, runtime: &tokio::runtime::Handle, turns: &crate::services::turns::TurnHub) -> nova_proto::ControlMcpResult {
    use serde_json::json;
    let failure = |code: &str, message: &str| nova_proto::ControlMcpResult { ok:false, servers:None, server:None, tools:None, error:Some(nova_proto::ScheduleError { code:code.into(), message:message.into() }) };
    let (action, payload, changed, testing) = match message {
        Message::ControlMcpList(_) => ("list", json!({}), false, false),
        Message::ControlMcpUpsert(v) => ("upsert", v.server.clone(), true, false),
        Message::ControlMcpDelete(v) => ("delete", json!({"id":v.id}), true, false),
        Message::ControlMcpTest(v) => ("test", json!({"id":v.id}), false, true),
        _ => return failure("internal", "Operación MCP desconocida"),
    };
    let actor = format!("control:{actor}");
    let guard = if testing { None } else { match shared.lock() { Ok(guard) => Some(guard), Err(_) => return failure("internal", "Almacenamiento no disponible") } };
    let test_store = if testing { match Store::open(dir.join("core.db")) { Ok(store) => Some(store), Err(_) => return failure("internal", "Almacenamiento no disponible") } } else { None };
    let store = match (&guard, &test_store) { (Some(guard), _) => &guard.0, (_, Some(store)) => store, _ => unreachable!() };
    let response = runtime.block_on(super::mcp_ops::request(store, dir, &actor, action, &payload));
    if response["ok"] != true { return failure(response["error"]["code"].as_str().unwrap_or("internal"), response["error"]["message"].as_str().unwrap_or("Operación MCP fallida")); }
    let servers = response.get("servers").cloned().map(serde_json::from_value::<Vec<nova_proto::McpServer>>).transpose();
    let server = response.get("server").cloned().map(serde_json::from_value::<nova_proto::McpServer>).transpose();
    let tools = response.get("tools").cloned().map(serde_json::from_value::<Vec<nova_proto::McpTool>>).transpose();
    let (Ok(servers), Ok(server), Ok(tools)) = (servers, server, tools) else { return failure("internal", "Respuesta MCP inválida") };
    if changed {
        super::mcp_ops::on_mcp_changed(turns);
        let snapshot = runtime.block_on(super::mcp_ops::request(store, dir, &actor, "list", &json!({})));
        if let Some(Ok(servers)) = snapshot.get("servers").cloned().map(serde_json::from_value::<Vec<nova_proto::McpServer>>) {
            let event = Envelope::new("mcp-changed", "core", None, Message::ControlMcpChanged(nova_proto::ControlMcpChanged { servers }));
            if let Some(guard) = &guard { for control in guard.7.values() { if let Err(error) = control.sender.try_send(event.clone()) { eprintln!("control {}: MCP change dropped: {error}", control.id); } } }
        }
        if let Some(guard) = &guard { broadcast_secret_snapshot(guard, dir); }
    }
    nova_proto::ControlMcpResult { ok:true, servers, server, tools, error:None }
}

fn control_email(shared: &Shared, dir: &std::path::Path, actor: &str, message: &Message, runtime: &tokio::runtime::Handle) -> nova_proto::ControlEmailResult {
    use serde_json::{json, Value};
    let failure = |code: &str, message: &str| nova_proto::ControlEmailResult { ok:false, accounts:None, account:None, test:None, error:Some(nova_proto::ScheduleError { code:code.into(), message:message.into() }) };
    let (request, changed, testing) = match message {
        Message::ControlEmailAccounts(_) => (json!({"action":"accounts_list"}), false, false),
        Message::ControlEmailUpsert(upsert) => {
            let Some(mut fields) = upsert.account.as_object().cloned() else { return failure("invalid", "El campo account debe ser un objeto") };
            let action = match fields.remove("id") {
                None | Some(Value::Null) => "accounts_create",
                Some(Value::String(id)) if !id.trim().is_empty() => { fields.insert("account_id".into(), Value::String(id)); "accounts_update" },
                _ => return failure("invalid", "El campo id debe ser un identificador válido"),
            };
            fields.insert("action".into(), Value::String(action.into()));
            (Value::Object(fields), true, false)
        }
        Message::ControlEmailDelete(v) => (json!({"action":"accounts_delete","account_id":v.id}), true, false),
        Message::ControlEmailTest(v) => (json!({"action":"accounts_test","account_id":v.id}), false, true),
        _ => return failure("internal", "Operación de correo desconocida"),
    };
    let actor = format!("control:{actor}");
    let execute = |store: &Store| runtime.block_on(super::email_ops::request(store, dir, &super::email_ops::NetworkFactory, &request, &actor, now()));
    let guard = if testing { None } else { match shared.lock() { Ok(guard) => Some(guard), Err(_) => return failure("internal", "Almacenamiento no disponible") } };
    let test_store = if testing { match Store::open(dir.join("core.db")) { Ok(store) => Some(store), Err(_) => return failure("internal", "Almacenamiento no disponible") } } else { None };
    let store = match (&guard, &test_store) { (Some(guard), _) => &guard.0, (_, Some(store)) => store, _ => unreachable!() };
    let convert = |mut value: Value| -> Result<nova_proto::EmailAccount, String> {
        let id = value.get("id").and_then(Value::as_str).ok_or("Cuenta de correo inválida")?;
        let has_password = match crate::services::email_store::EmailStore::new(store, dir).has_password(id) {
            Ok(value) => value,
            Err(error) if error == "Cuenta de correo no encontrada" => false,
            Err(error) => return Err(error),
        };
        value["has_password"] = json!(has_password);
        serde_json::from_value(value).map_err(|e| e.to_string())
    };
    let response = execute(store);
    if response["ok"] != true { return failure(response["error"]["code"].as_str().unwrap_or("internal"), response["error"]["message"].as_str().unwrap_or("Operación de correo fallida")); }
    let accounts = response.get("accounts").and_then(Value::as_array).map(|values| values.iter().cloned().map(&convert).collect::<Result<Vec<_>, _>>()).transpose();
    let account = response.get("account").cloned().map(&convert).transpose();
    let (Ok(accounts), Ok(account)) = (accounts, account) else { return failure("internal", "Respuesta de correo inválida") };
    if changed {
        let snapshot = runtime.block_on(super::email_ops::request(store, dir, &super::email_ops::NetworkFactory, &json!({"action":"accounts_list"}), &actor, now()));
        if let Some(Ok(accounts)) = snapshot.get("accounts").and_then(Value::as_array).map(|values| values.iter().cloned().map(&convert).collect::<Result<Vec<_>, _>>()) {
            let event = Envelope::new("email-changed", "core", None, Message::ControlEmailChanged(nova_proto::ControlEmailChanged { accounts }));
            if let Some(guard) = &guard { for control in guard.7.values() { if let Err(error) = control.sender.try_send(event.clone()) { eprintln!("control {}: email change dropped: {error}", control.id); } } }
        }
    }
    nova_proto::ControlEmailResult { ok:true, accounts, account, test:response.get("tested").and_then(Value::as_bool), error:None }
}

struct ScheduledDelivery<E> { executor: E, shared: Shared }
impl<E> ScheduledDelivery<E> {
    fn deliver_targets(&self, task: &storage::ScheduledTask, id: &str, text: &str, conversation: bool, requester: Option<&str>) -> Option<String> {
        let guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        let mut notes = Vec::new();
        if conversation {
            let event = Envelope::new(format!("schedule-{id}"), "core", None, Message::ControlChatPush(nova_proto::ControlChatPush {
                chat_id: format!("schedule-{id}"), kind: nova_proto::ControlChatPushKind::Final, text: Some(text.into()), aborted: Some(false), code: None, message: None, origin: nova_proto::ControlChatOrigin::Nova, asks: None,
            }));
            for control in guard.7.values() {
                if let Err(error) = control.sender.try_send(event.clone()) {
                    eprintln!("schedule {id}: control {} push: {error}", control.id);
                    if !notes.iter().any(|note| note == "conversación: no entregado") { notes.push("conversación: no entregado".to_owned()); }
                }
            }
        }
        let groups = match guard.0.voice_group_devices() {
            Ok(groups) => groups,
            Err(error) => { notes.push(format!("voz: {error}")); Default::default() }
        };
        let first = task.voice_targets.iter().find_map(|target| match target { nova_proto::VoiceTarget::Device(id) => Some(id.as_str()), _ => None });
        let targets = match task.deliver_voice_device.as_deref() {
            Some(id) if first != Some(id) => vec![nova_proto::VoiceTarget::Device(id.to_owned())],
            None if first.is_some() => vec![],
            _ => task.voice_targets.clone(),
        };
        let devices = crate::services::schedule_store::resolve_voice_devices(&targets, &groups);
        let mut spoken = false;
        let mut voice_notes = Vec::new();
        for (device, configured) in devices.iter().map(|d| (d.as_str(), true)).chain(requester.filter(|r| !devices.iter().any(|d| d == r)).map(|r| (r, false))) {
            let note = match guard.7.get(device) {
                None => Some("sin conexión"),
                Some(control) => match &control.schedule_voice {
                    Some((sender, enabled)) if enabled.load(std::sync::atomic::Ordering::SeqCst) => match sender.try_send(ScheduledVoice::Scheduled(text.into())) {
                        Ok(()) => { if configured { spoken = true; } None },
                        Err(mpsc::error::TrySendError::Closed(_)) => Some("sin conexión"),
                        Err(mpsc::error::TrySendError::Full(_)) => Some("ocupado"),
                    },
                    _ => Some("con la voz desactivada"),
                }
            };
            if configured { if let Some(note) = note {
                let name = guard.0.get_node(device).ok().map(|n| n.display_name).filter(|n| !n.is_empty()).unwrap_or_else(|| device.to_owned());
                voice_notes.push(format!("{name} {note}"));
            } }
        }
        for note in voice_notes { notes.push(format!("{}{}", if spoken { "voz parcial: " } else { "voz: " }, note)); }
        if notes.is_empty() { None } else { Some(notes.join("\n")) }
    }
}
impl<E: super::scheduler::Executor> super::scheduler::Executor for ScheduledDelivery<E> {
    fn run(&self, task: storage::ScheduledTask) -> std::pin::Pin<Box<dyn std::future::Future<Output = std::result::Result<String, String>> + Send + '_>> {
        self.executor.run(task)
    }
    fn schedule_changed(&self) {
        if let Ok(guard) = self.shared.lock() { broadcast_schedule(&guard, &Notify::new()); }
    }
    fn take_manual(&self, task_id: &str) -> Option<Option<String>> {
        let _guard = super::scheduler::MANUAL_REGISTRATION_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        super::scheduler::MANUAL_RUNS.take(task_id)
    }
    fn deliver(&self, task: &storage::ScheduledTask, id: &str, text: &str) -> Option<String> {
        self.deliver_targets(task, id, text, task.deliver_conversation, None)
    }
    fn deliver_manual(&self, task: &storage::ScheduledTask, id: &str, text: &str, requester: Option<&str>) -> Option<String> {
        self.deliver_targets(task, id, text, true, requester)
    }
    fn attention_changed(&self, item: Option<&storage::Attention>, resolved: Vec<i64>) {
        let guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        crate::services::attention::broadcast_change(&guard.0, &guard.8, item, resolved);
    }
}

struct AnnouncerSpeaker {
    shared: Shared,
    brain: BrainSources,
    shutdown: watch::Receiver<bool>,
    brain_wait: Duration,
}
impl crate::services::announcer::Speaker for AnnouncerSpeaker {
    fn speak(&self, prompt: String) -> mpsc::Receiver<crate::services::announcer::SpeakEvent> {
        use crate::services::{
            announcer::SpeakEvent,
            brain::{self, BrainEvent},
            Actor,
        };
        let shared = self.shared.clone();
        let mut brain = self.brain.clone();
        let mut shutdown = self.shutdown.clone();
        let brain_wait = self.brain_wait;
        let (tx, rx) = mpsc::channel(64);
        tokio::spawn(async move {
            if *shutdown.borrow() || shutdown.has_changed().is_err() { return; }
            let mut client = resolve_brain(&brain);
            if client.is_none() {
                tokio::select! {
                    _ = tx.closed() => return,
                    _ = shutdown.changed() => return,
                    result = tokio::time::timeout(brain_wait, brain.clients.wait_for(|client| client.is_some())) => {
                        if let Ok(Ok(value)) = result { client = value.clone(); }
                    }
                }
            }
            let (events, mut incoming) = mpsc::unbounded_channel();
            let (cancel, cancel_rx) = tokio::sync::oneshot::channel();
            let actor = Actor::Core;
            let status = *brain.status.borrow();
            let ask = brain::ask(&shared, client, status, &actor, &prompt, None, events, cancel_rx);
            tokio::pin!(ask);
            let result = loop {
                tokio::select! {
                    _ = tx.closed() => { let _ = cancel.send(()); return; }
                    Some(event) = incoming.recv() => if let BrainEvent::Text { delta } = event { if tx.send(SpeakEvent::Delta(delta)).await.is_err() { let _ = cancel.send(()); return; } },
                    result = &mut ask => break result,
                }
            };
            while let Ok(event) = incoming.try_recv() {
                if let BrainEvent::Text { delta } = event {
                    if tx.send(SpeakEvent::Delta(delta)).await.is_err() {
                        return;
                    }
                }
            }
            let event = match result {
                Ok(answer) => SpeakEvent::Final {
                    text: answer.text,
                    aborted: answer.aborted,
                },
                Err(error) => SpeakEvent::Error {
                    code: error.code,
                    message: error.message,
                },
            };
            let _ = tx.send(event).await;
        });
        rx
    }
}
const ATTENTION_MODAL_MINOR: u64 = 10;
fn receives_legacy_attention_chat(minor: u64) -> bool { minor < ATTENTION_MODAL_MINOR }

struct AnnouncerDelivery(Shared);
impl crate::services::announcer::Delivery for AnnouncerDelivery {
    fn online(&self) -> bool {
        self.0.lock().is_ok_and(|g| !g.7.is_empty())
    }
    fn modern_only(&self) -> bool {
        self.0.lock().is_ok_and(|g| !g.7.is_empty() && g.7.values().all(|entry| !receives_legacy_attention_chat(entry.minor)))
    }
    fn refresh(&self, summaries: &mut HashMap<i64, crate::services::announcer::AttentionItemSummary>) -> bool {
        let guard = match self.0.lock() {
            Ok(guard) => guard,
            Err(error) => {
                eprintln!("announce: final attention read failed: lock poisoned: {error}");
                return false;
            }
        };
        if guard.7.is_empty() { return false; }
        let rows = match guard.0.list_attention(true) {
            Ok(rows) => rows,
            Err(error) => {
                eprintln!("announce: final attention read failed: {error}");
                return false;
            }
        };
        summaries.clear();
        for row in rows {
            summaries.insert(row.id, attention_summary(row));
        }
        true
    }
    fn start(self: Arc<Self>, asks: Vec<nova_proto::PushAsk>) -> Box<dyn crate::services::announcer::DeliverySession> {
        let controls = self
            .0
            .lock()
            .map(|g| {
                g.7.iter()
                    .filter(|(_, entry)| receives_legacy_attention_chat(entry.minor))
                    .map(|(id, entry)| (id.clone(), entry.sender.clone()))
                    .collect()
            })
            .unwrap_or_default();
        Box::new(AnnouncementSession(controls, asks))
    }
}
struct AnnouncementSession(Vec<(String, mpsc::Sender<Envelope>)>, Vec<nova_proto::PushAsk>);
impl crate::services::announcer::DeliverySession for AnnouncementSession {
    fn count(&self) -> usize {
        self.0.len()
    }
    fn push<'a>(
        &'a mut self,
        chat_id: &'a str,
        event: &'a crate::services::announcer::SpeakEvent,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = usize> + Send + 'a>> {
        Box::pin(async move {
            use crate::services::announcer::SpeakEvent;
            use nova_proto::{ControlChatOrigin, ControlChatPush, ControlChatPushKind};
            let (kind, text, aborted, code, message) = match event {
                SpeakEvent::Delta(text) => (
                    ControlChatPushKind::Delta,
                    Some(text.clone()),
                    None,
                    None,
                    None,
                ),
                SpeakEvent::Final { text, aborted } => (
                    ControlChatPushKind::Final,
                    Some(text.clone()),
                    Some(*aborted),
                    None,
                    None,
                ),
                SpeakEvent::Error { code, message } => (
                    ControlChatPushKind::Error,
                    None,
                    None,
                    Some(code.clone()),
                    Some(message.clone()),
                ),
            };
            let envelope = Envelope::new(
                format!("proactive-{chat_id}"),
                "core",
                None,
                Message::ControlChatPush(ControlChatPush {
                    chat_id: chat_id.into(),
                    kind,
                    text,
                    aborted,
                    code,
                    message,
                    origin: ControlChatOrigin::Nova,
                    asks: if matches!(event, SpeakEvent::Final { .. }) && !self.1.is_empty() { Some(self.1.clone()) } else { None },
                }),
            );
            let mut index = 0;
            while index < self.0.len() {
                let (id, sender) = &self.0[index];
                let reason = match tokio::time::timeout(
                    Duration::from_secs(2),
                    sender.send(envelope.clone()),
                )
                .await
                {
                    Ok(Ok(())) => None,
                    Ok(Err(_)) => Some("closed"),
                    Err(_) => Some("timeout"),
                };
                if let Some(reason) = reason {
                    eprintln!("announce: control={id} failed: {reason}");
                    self.0.remove(index);
                } else {
                    index += 1;
                }
            }
            self.0.len()
        })
    }
}
struct AskGuard(Option<mpsc::Sender<crate::services::announcer::ConvEvent>>);

impl AskGuard {
    async fn finish(&mut self) {
        if let Some(tx) = &self.0 {
            let _ = tx
                .send(crate::services::announcer::ConvEvent::AskFinished)
                .await;
            self.0 = None;
        }
    }
}

impl Drop for AskGuard {
    fn drop(&mut self) {
        use crate::services::announcer::ConvEvent;
        if let Some(tx) = self.0.take() {
            if let Err(mpsc::error::TrySendError::Full(event)) = tx.try_send(ConvEvent::AskFinished)
            {
                if let Ok(handle) = tokio::runtime::Handle::try_current() {
                    handle.spawn(async move {
                        let _ = tx.send(event).await;
                    });
                }
            }
        }
    }
}

fn send_presence(tx: &mpsc::Sender<crate::services::announcer::ConvEvent>, active: bool) {
    let _ = tx.try_send(crate::services::announcer::ConvEvent::Presence(active));
}

fn question_for_minor(item: &mut nova_proto::ControlAttentionItem, minor: u64) {
    if minor < nova_proto::QUESTION_MINOR { item.question = None; }
}

fn attention_summary(item: crate::storage::Attention) -> crate::services::announcer::AttentionItemSummary {
    crate::services::announcer::AttentionItemSummary {
        id: item.id,
        node: item.node,
        session: item.session,
        kind: item.kind,
        title: item.title,
        detail: item.detail,
        question_id: item.question_id,
        options: item.options,
    }
}

async fn attention_feed(
    shared: Shared,
    sender: mpsc::Sender<crate::services::announcer::ItemEvent>,
    mut shutdown: watch::Receiver<bool>,
) {
    use crate::services::announcer::ItemEvent;
    let mut changes = shared
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .8
        .subscribe();
    let mut known = HashSet::new();
    loop {
        let current = shared
            .lock()
            .ok()
            .and_then(|g| g.0.list_attention(true).ok());
        if let Some(mut items) = current {
            // Storage lists newest first; feed newly discovered items oldest first.
            items.reverse();
            let ids: HashSet<_> = items.iter().map(|item| item.id).collect();
            for id in known.difference(&ids) {
                if sender.send(ItemEvent::Closed(*id)).await.is_err() {
                    return;
                }
            }
            for item in items {
                if sender
                    .send(ItemEvent::Open(attention_summary(item)))
                    .await
                    .is_err()
                {
                    return;
                }
            }
            known = ids;
        }
        tokio::select! {
            _ = shutdown.changed() => break,
            result = changes.recv() => if matches!(result, Err(tokio::sync::broadcast::error::RecvError::Closed)) { break; },
        }
    }
}

#[derive(Clone)]
struct BrainSources {
    clients: watch::Receiver<Option<crate::brain::client::BrainClient>>,
    client_override: Arc<Mutex<Option<crate::brain::client::BrainClient>>>,
    restart: Arc<Notify>,
    status: watch::Receiver<crate::brain::supervisor::BrainStatus>,
    fallback: watch::Sender<Option<(String, String)>>,
    model_transactions: Arc<tokio::sync::Semaphore>,
    model_panic: Arc<std::sync::atomic::AtomicBool>,
    turns: crate::services::turns::TurnHub,
}

struct AbortScheduledTask(tokio::task::AbortHandle);
impl Drop for AbortScheduledTask {
    fn drop(&mut self) { self.0.abort(); }
}

#[cfg(not(test))]
const SCHEDULED_SETTLE_TIMEOUT: Duration = Duration::from_secs(60);
#[cfg(test)]
const SCHEDULED_SETTLE_TIMEOUT: Duration = Duration::from_millis(100);

impl super::scheduler::ScheduledBrain for BrainSources {
    fn ask(&self, message: String, timeout: Duration) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<String, crate::brain::client::BrainError>> + Send + '_>> {
        let lease = self.turns.try_scheduled();
        let client = resolve_brain(self);
        Box::pin(async move {
            let lease = lease.ok_or(crate::brain::client::BrainError::Busy)?;
            let client = client.ok_or(crate::brain::client::BrainError::Closed)?;
            let task = tokio::spawn(async move {
                let _lease = lease;
                let result = client.try_ask_when_idle(&message, timeout).await;
                // A timed-out or preempted ask can leave the RPC run in progress.
                if !client.settle(SCHEDULED_SETTLE_TIMEOUT, false).await {
                    eprintln!("scheduler: el cerebro no terminó la ejecución programada en 60 s; se libera el turno para permitir reiniciar");
                }
                let answer = result?;
                if answer.aborted { return Err(crate::brain::client::BrainError::Command("ejecución interrumpida".into())); }
                Ok(answer.text)
            });
            let _guard = AbortScheduledTask(task.abort_handle());
            task.await.map_err(|_| crate::brain::client::BrainError::Closed)?
        })
    }
}

fn resolve_brain(brain: &BrainSources) -> Option<crate::brain::client::BrainClient> {
    brain.client_override.lock().unwrap_or_else(|e| e.into_inner()).clone().or_else(|| brain.clients.borrow().clone())
}

async fn settle_brain(
    brain: &BrainSources,
    brain_settle: &Mutex<Duration>,
    foreign_run_wait: &Mutex<Duration>,
    cancelled_turn: &std::sync::atomic::AtomicBool,
    restart_observed: &Notify,
    mut shutdown: watch::Receiver<bool>,
) -> Option<(Option<crate::brain::client::BrainClient>, crate::brain::supervisor::BrainStatus)> {
    let mut client = resolve_brain(brain);
    let mut status = *brain.status.borrow();
    let cancelled = cancelled_turn.load(std::sync::atomic::Ordering::SeqCst);
    if let Some(current) = &client {
        let timeout = *brain_settle.lock().unwrap_or_else(|e| e.into_inner());
        let settled = if cancelled {
            current.settle(timeout, false).await
        } else {
            let max_wait = *foreign_run_wait.lock().unwrap_or_else(|e| e.into_inner());
            let deadline = tokio::time::Instant::now() + max_wait;
            loop {
                let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                if remaining.is_zero() {
                    eprintln!("foreign brain run exceeded {max_wait:?}; aborting and restarting");
                    let _ = current.settle(Duration::ZERO, true).await;
                    break false;
                }
                let settled = tokio::select! {
                    _ = shutdown.changed() => return None,
                    settled = current.settle(timeout.min(remaining), false) => settled,
                };
                if settled { break true; }
                eprintln!("waiting for non-turn brain run to settle");
            }
        };
        if !settled {
            let mut watch = brain.clients.clone();
            watch.borrow_and_update();
            // A restart is in flight even if the supervisor has not processed it yet.
            status = crate::brain::supervisor::BrainStatus::Starting;
            brain.restart.notify_one();
            restart_observed.notify_one();
            let replaced = tokio::time::timeout(timeout, async {
                watch.changed().await.ok()?;
                watch.wait_for(|value| value.is_some()).await.ok()?;
                Some(())
            }).await;
            client = if matches!(replaced, Ok(Some(()))) && brain.client_override.lock().unwrap_or_else(|e| e.into_inner()).is_none() { resolve_brain(brain) } else { None };
            if client.is_none() {
                let latest = *brain.status.borrow();
                if matches!(latest, crate::brain::supervisor::BrainStatus::Failing | crate::brain::supervisor::BrainStatus::NotSetUp | crate::brain::supervisor::BrainStatus::SandboxFailed) {
                    status = latest;
                }
            }
        }
    }
    cancelled_turn.store(false, std::sync::atomic::Ordering::SeqCst);
    Some((client, status))
}

async fn connection(
    tcp: TcpStream,
    acceptor: Arc<Acceptor>,
    shared: Shared,
    mut shutdown: watch::Receiver<bool>,
    mut gate: Option<watch::Receiver<bool>>,
    handoff: Option<Arc<tokio::sync::Notify>>,
    schedule_wake: Arc<Notify>,
    renewal_issuer: super::cert_renew::Issuer,
    trust: Arc<Mutex<super::trust::TrustState>>,
    cert_clock: Arc<dyn Fn() -> (i64, Duration) + Send + Sync>,
    http_requests: Arc<tokio::sync::Semaphore>,
    #[cfg(unix)] desktop: Arc<Mutex<super::operator::DesktopState>>,
    (policy, heartbeat_send_timeout, brain, turns, speech, stt_probe_delay, conn, state_dir): (HelloPolicy, Duration, BrainSources, crate::services::turns::TurnHub, Arc<crate::services::speech::SpeechService>, Arc<Mutex<Duration>>, u64, PathBuf),
) {
    let setup = async {
        let mut session = acceptor.accept(tcp).await?;
        let negotiated = session.serve_hello(&policy).await?;
        Ok::<_, nova_link::LinkError>((session, negotiated.accepted_minor, negotiated.hello.capabilities))
    };
    let (mut session, accepted_minor, caps) = tokio::select! { _ = shutdown.changed() => return, result = setup => match result { Ok(s) => s, Err(e) => { eprintln!("connection: {e}"); return; } } };
    let peer = session.peer().expect("TLS peer");
    let id = peer.id.clone();
    {
        let Ok(guard) = shared.lock() else { return };
        if let Err(error) = guard.0.record_peer_minor(&id, accepted_minor) {
            eprintln!("protocol version storage failed: {error}");
        }
    }
    let renewal_peer = super::cert_renew::Peer { id: id.clone(), role: if peer.role == nova_proto::Role::Control { storage::Role::Control } else { storage::Role::Node }, serial: peer.serial.clone().unwrap_or_default() };
    if peer.role == nova_proto::Role::Control {
        control_connection(session, shared, shutdown, id, heartbeat_send_timeout, brain, turns, speech, stt_probe_delay, conn, accepted_minor, caps, state_dir, schedule_wake, renewal_issuer, renewal_peer, trust, cert_clock, http_requests, #[cfg(unix)] desktop).await;
        return;
    }
    #[cfg(unix)]
    let has_screen = caps.as_ref().is_some_and(|caps| caps.screen.is_some());
    let replaced = Arc::new(Notify::new());
    let revoked = Arc::new(Notify::new());
    let (child_online, mut child_events) = mpsc::unbounded_channel();
    let (own, mut receiver) = {
        #[cfg(unix)]
        let Ok(mut desktop_guard) = desktop.lock() else { return };
        let Ok(mut guard) = shared.lock() else { return };
        if guard.1.contains_key(&id) {
            let children = match guard.0.list_nodes() {
                Ok(nodes) => nodes
                    .into_iter()
                    .filter(|node| node.parent_id.as_deref() == Some(&id))
                    .map(|node| node.id)
                    .collect::<Vec<_>>(),
                Err(error) => {
                    eprintln!("replacement children: {error}");
                    Vec::new()
                }
            };
            for child in children {
                let nodes = match Runtime::new(&guard.0).node_offline(
                    &child,
                    "parent session replaced",
                    now(),
                ) {
                    Ok(nodes) => nodes,
                    Err(error) => {
                        eprintln!("replacement child offline: {error}");
                        continue;
                    }
                };
                for node in nodes {
                    match guard.0.running_interactive_task_ids(&node) {
                        Ok(ids) => {
                            for task_id in ids {
                                if !guard.3.contains(&task_id) {
                                    close_subscriber(&mut guard.2, &task_id, "node went offline");
                                }
                            }
                        }
                        Err(error) => eprintln!("replacement subscriber sweep: {error}"),
                    }
                }
            }
        }
        let deliver = match Runtime::new(&guard.0).node_online(&id, cert_clock().0) {
            Ok(reconnect) => {
                for task in reconnect.expired {
                    close_subscriber(&mut guard.2, &task.id, "task expired");
                }
                reconnect.deliver
            }
            Err(e) => {
                eprintln!("node online: {e}");
                return;
            }
        };
        let (sender, receiver) = mpsc::channel::<Envelope>(64.max(deliver.len()));
        let own = sender.downgrade();
        for task in &deliver {
            let decoded = nova_proto::decode_frame(&task.request_json)
                .map_err(|e| e.to_string())
                .and_then(|envelope| {
                    if envelope.id != task.id
                        || envelope.node != id
                        || envelope.message.type_name() != task.kind
                        || !matches!(
                            &envelope.message,
                            Message::ExecRequest(_)
                                | Message::ExecStdin(_)
                                | Message::ExecCancel(_)
                                | Message::FsList(_)
                                | Message::FsRead(_)
                                | Message::FsWrite(_)
                                | Message::FsMkdir(_)
                        )
                    {
                        Err("queued request does not match task".to_string())
                    } else {
                        Ok(envelope)
                    }
                });
            let envelope = match decoded {
                Ok(envelope) => envelope,
                Err(e) => {
                    eprintln!("queued request: {e}");
                    if let Err(error) = fail_queued_request(&guard.0, task, &e) {
                        eprintln!("fail queued task: {error}");
                    }
                    guard.2.remove(&task.id);
                    continue;
                }
            };
            sender.try_send(envelope).expect("queued delivery capacity");
        }
        if let Some(old) = guard.1.get(&id) {
            old.replaced.notify_one();
        }
        if let Ok(mut state) = trust.lock() {
            state.reset_session(&id);
        }
        guard.1.insert(
            id.clone(),
            SessionEntry {
                minor: accepted_minor,
                screen: caps.and_then(|caps| caps.screen),
                sender,
                replaced: replaced.clone(),
                revoked: revoked.clone(),
                announced: HashSet::new(),
                child_online,
            },
        );
        drop(guard);
        #[cfg(unix)]
        super::desktop_ops::node_connected(&id, has_screen, &shared, &desktop, &mut desktop_guard);
        (own, receiver)
    };
    let mut heartbeat = session.heartbeat_interval().map(|interval| {
        let mut heartbeat =
            tokio::time::interval_at(tokio::time::Instant::now() + interval, interval);
        heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        heartbeat
    });
    let mut pending = VecDeque::new();
    if let Ok(guard) = shared.lock() {
        if let Ok(node) = guard.0.get_node(&id) {
            if let Some(message) = trust.lock().ok().and_then(|mut state| {
                state.offer_once(accepted_minor, &node)
            }) {
                pending.push_back(Envelope::new("trust-update", id.clone(), None, message));
            }
        }
    }
    let mut renewal: Option<(String, JoinHandle<Envelope>)> = None;
    let mut failed = None;
    let mut desktop_calls: JoinSet<Envelope> = JoinSet::new();
    #[cfg(unix)] let mut desktop_call_ids = std::collections::HashMap::new();
    let reason = loop {
        tokio::select! {
            _ = shutdown.changed() => break "shutdown",
            _ = revoked.notified() => break "revoked",
            _ = replaced.notified() => break "replaced",
            _ = async {
                match &mut heartbeat {
                    Some(heartbeat) => { heartbeat.tick().await; }
                    None => std::future::pending().await,
                }
            } => {
                let ts = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64;
                // Unlike a task envelope, a heartbeat is safe to cancel on teardown.
                tokio::select! {
                    _ = shutdown.changed() => break "shutdown",
                    _ = revoked.notified() => break "revoked",
                    _ = replaced.notified() => break "replaced",
                    result = tokio::time::timeout(heartbeat_send_timeout, session.send_heartbeat(ts)) => {
                        if !matches!(result, Ok(Ok(()))) { break "heartbeat send failed"; }
                    }
                }
            },
            result = async { (&mut renewal.as_mut().expect("renewal").1).await }, if renewal.is_some() => {
                let (request_id, _) = renewal.take().expect("renewal");
                let reply = result.unwrap_or_else(|_| super::cert_renew::busy(accepted_minor, &request_id));
                pending.push_back(reply);
            },
            Some(result) = desktop_calls.join_next_with_id(), if !desktop_calls.is_empty() => {
                #[cfg(unix)] match result {
                    Ok((task_id, envelope)) => { desktop_call_ids.remove(&task_id); pending.push_back(envelope); }
                    Err(error) => {
                        if let Some(call_id) = desktop_call_ids.remove(&error.id()) {
                            eprintln!("node {id}: desktop call {call_id} task failed: {error}");
                            pending.push_back(node_desktop_reply(&id, call_id, Err(serde_json::json!({"code":"internal","message":"desktop request interrupted"}))));
                        }
                    }
                }
                #[cfg(not(unix))] let _ = result;
            },
            Some(child) = child_events.recv() => {
                if let Ok(mut guard) = shared.lock() {
                    let current = own.upgrade().is_some_and(|sender| guard.1.get(&id).is_some_and(|entry| entry.sender.same_channel(&sender)));
                    if current { drain_child(&mut guard, &child, &mut pending); }
                }
            },
            outbound = receiver.recv(), if pending.is_empty() => match outbound {
                Some(envelope) => pending.push_back(envelope),
                None => break "replaced",
            },
            () = async {
                if let Some(gate) = &mut gate {
                    while !*gate.borrow_and_update() {
                        if gate.changed().await.is_err() { break; }
                    }
                }
            }, if !pending.is_empty() => {
                let envelope = pending.pop_front().expect("pending envelope");
                if accepted_minor < 10 && matches!(&envelope.message, Message::SessionAnswerVerified(_)) {
                    let error = Envelope::new(format!("unsupported-answer-{}", envelope.id), id.clone(), Some(envelope.id.clone()), Message::Error(nova_proto::ErrorPayload {
                        code: nova_proto::ErrorCode::Unsupported,
                        message: "verified answers require protocol minor 10".into(),
                        r#ref: Some(envelope.id.clone()),
                    }));
                    let mut guard = shared.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                    if let Err(e) = process_inbound(&guard.0, &id, &error) {
                        eprintln!("node {id}: unsupported answer: {e}");
                    }
                    if let Some(subscriber) = guard.2.remove(&envelope.id) {
                        let _ = subscriber.try_send(error);
                    }
                    continue;
                }
                if accepted_minor == 0 && matches!(&envelope.message, Message::FsWrite(write) if super::is_chunked(write)) {
                    let error = Envelope::new(format!("unsupported-write-{}", envelope.id), id.clone(), Some(envelope.id.clone()), Message::Error(nova_proto::ErrorPayload {
                        code: nova_proto::ErrorCode::Unsupported,
                        message: "chunked writes require protocol minor 1".into(),
                        r#ref: Some(envelope.id.clone()),
                    }));
                    let mut guard = shared.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                    if let Err(e) = process_inbound(&guard.0, &id, &error) {
                        eprintln!("node {id}: unsupported write: {e}");
                    }
                    if let Some(subscriber) = guard.2.remove(&envelope.id) {
                        let _ = subscriber.try_send(error);
                    }
                    continue;
                }
                // A started write must finish on its own: cancelling it can leave a
                // delivered frame classified as unwritten and cause duplicate execution.
                let sent = session.send(&envelope).await;
                if sent.is_err() {
                    failed = Some(envelope);
                    break "delivery failed";
                }
            },
            event = session.next() => match event {
                Ok(Event::Message(e)) => {
                    if let Message::TrustUpdateResult(result) = &e.message {
                        if accepted_minor >= 17 && e.node == id && e.refusal().is_none() {
                            if let Ok(guard) = shared.lock() {
                                let current = own.upgrade().is_some_and(|sender| guard.1.get(&id)
                                    .is_some_and(|entry| entry.sender.same_channel(&sender)));
                                if current {
                                    if let Ok(node) = guard.0.get_node(&id) {
                                        if let Ok(state) = trust.lock() {
                                            state.handle_result(&guard.0, &node, result, cert_clock().0);
                                        }
                                    }
                                }
                            }
                            #[cfg(unix)]
                            renewal_issuer.cert_expiry_wake.notify_one();
                        }
                        continue;
                    }
                    if matches!(e.message, Message::CertRenew(_)) {
                        let current = e.node == id && shared.lock().is_ok_and(|guard| own.upgrade().is_some_and(|sender| guard.1.get(&id).is_some_and(|entry| entry.sender.same_channel(&sender))));
                        if !current { continue; }
                        if renewal.is_some() { pending.push_back(super::cert_renew::busy(accepted_minor, &e.id)); } else {
                            let request_id = e.id.clone(); let issuer = renewal_issuer.clone(); let peer = renewal_peer.clone();
                            let at = cert_clock().0;
                            renewal = Some((request_id, tokio::task::spawn_blocking(move || super::cert_renew::handle(&issuer, &peer, accepted_minor, &e, at))));
                        }
                        continue;
                    }
                    if is_file_request(&e.message) {
                        let current = e.node == id && shared.lock().is_ok_and(|guard| own.upgrade().is_some_and(|sender| guard.1.get(&id).is_some_and(|entry| entry.sender.same_channel(&sender))));
                        if !current { continue; }
                        let request_id = e.id.clone();
                        let shared = shared.clone(); let dir = state_dir.clone(); let peer_id = id.clone();
                        let message = e.message;
                        let reply = tokio::task::spawn_blocking(move || file_request(&shared, &dir, nova_proto::FileParty { kind:nova_proto::FilePartyKind::Node, id:Some(peer_id) }, &message)).await;
                        let message = reply.unwrap_or_else(|_| Message::Error(nova_proto::ErrorPayload { code:nova_proto::ErrorCode::Internal, message:"Operación de archivo interrumpida".into(), r#ref:Some(request_id.clone()) }));
                        pending.push_back(Envelope::new(format!("file-{request_id}"), "core", Some(request_id), message));
                        continue;
                    }
                    #[cfg(unix)]
                    if let Message::NodeDesktopCall(call) = &e.message {
                        let current = e.node == id && shared.lock().is_ok_and(|guard| own.upgrade().is_some_and(|sender| guard.1.get(&id).is_some_and(|entry| entry.sender.same_channel(&sender))));
                        if !current { continue; }
                        if desktop_calls.len() >= 4 {
                            pending.push_back(node_desktop_reply(&id, call.call_id.clone(), Err(serde_json::json!({"code":"busy","message":"too many desktop calls"}))));
                        } else {
                            let task = desktop_calls.spawn(node_desktop_call(id.clone(), call.clone(), shared.clone(), desktop.clone(), shutdown.clone()));
                            desktop_call_ids.insert(task.id(), call.call_id.clone());
                        }
                        continue;
                    }
                    if let Ok(mut guard) = shared.lock() {
                        let before = if matches!(e.message, Message::AttentionEvent(_)) { guard.0.list_attention(true).ok() } else { None };
                        let Some((result, allowed)) = session_inbound(&guard.0, &guard.1, &own, &id, &e) else { continue };
                        if allowed && matches!(result, Ok(true)) && matches!(e.message, Message::AttentionEvent(_)) {
                            let resolved_ids = match (before, guard.0.list_attention(true)) {
                                (Some(before), Ok(after)) => before.into_iter().filter(|item| !after.iter().any(|open| open.id == item.id)).map(|item| item.id).collect(),
                                _ => Vec::new(),
                            };
                            crate::services::attention::broadcast_change(&guard.0, &guard.8, None, resolved_ids);
                        }
                        if let Err(error) = &result {
                            eprintln!("node {id}: inbound: {error}");
                        }
                        if result.is_ok() && e.node != id && matches!(e.message, Message::InventoryReport(_)) {
                            if allowed {
                                drain_child(&mut guard, &e.node, &mut pending);
                            } else if guard.0.get_pending(&e.node).is_ok_and(|p| p.parent_id.as_deref() == Some(&id)) {
                                if let Some(entry) = guard.1.get_mut(&id) { entry.announced.insert(e.node.clone()); }
                            }
                        }
                        if !allowed || matches!(e.message, Message::AttentionEvent(_)) {
                            continue;
                        }
                        if let Some(task_id) = &e.r#ref {
                            if guard.0.get_task(task_id).is_ok_and(|task| task.node_id == e.node && (!matches!(&e.message, Message::InventoryReport(_)) || task.kind == "inventory.request")) {
                                let terminal = matches!(&e.message, Message::ExecResult(_) | Message::FsStatResult(_) | Message::Error(_) | Message::SessionListResult(_) | Message::SessionOpenResult(_) | Message::SessionSendResult(_) | Message::SessionReadResult(_) | Message::SessionAnswerResult(_) | Message::SessionAnswerVerifiedResult(_) | Message::SessionCloseResult(_) | Message::DesktopResult(_) | Message::DesktopScreenshotResult(_) | Message::DesktopExecResult(_) | Message::FileAccept(_) | Message::FileReject(_) | Message::FileAck(_) | Message::FileResult(_))
                                    || matches!(&e.message, Message::FsResult(result) if result.last)
                                    || (matches!(&e.message, Message::InventoryReport(_)) && guard.0.get_task(task_id).is_ok_and(|task| task.kind == "inventory.request"));
                                if terminal && matches!(result, Ok(false)) {
                                    eprintln!("subscriber {task_id}: ignoring terminal for non-running task");
                                    continue;
                                }
                                let forwarded = match (terminal, result) {
                                    (true, Err(error)) => Envelope::new(
                                        e.id.clone(), "core", Some(task_id.clone()),
                                        Message::Error(nova_proto::ErrorPayload {
                                            code: nova_proto::ErrorCode::Internal,
                                            message: format!("result persistence failed: {error}"),
                                            r#ref: Some(task_id.clone()),
                                        }),
                                    ),
                                    _ => e.clone(),
                                };
                                if let Some(sender) = guard.2.get(task_id) {
                                    if !terminal && sender.capacity() <= 1 {
                                        let count = guard.5.entry(task_id.clone()).or_default();
                                        *count = count.saturating_add(1);
                                        if *count == 1 { eprintln!("subscriber {task_id}: stream messages dropped"); }
                                    } else if let Err(error) = sender.try_send(forwarded) {
                                        eprintln!("subscriber {task_id}: {error}");
                                    }
                                }
                                if terminal {
                                    guard.2.remove(task_id);
                                    if let Some(count) = guard.5.remove(task_id) {
                                        eprintln!("subscriber {task_id}: total stream messages dropped: {count}");
                                    }
                                }
                            }
                        }
                    }
                },
                Ok(Event::Frame(_)) => eprintln!("node {id}: binary frame"),
                Ok(Event::Missed(_)) => {},
                Ok(Event::Offline) => break "heartbeat",
                Err(_) => break "disconnect",
            }
        }
    };
    desktop_calls.shutdown().await;
    eprintln!("node {id}: session closed: {reason}");
    receiver.close();
    let mut unwritten: Vec<_> = failed.into_iter().chain(pending).collect();
    while let Ok(envelope) = receiver.try_recv() {
        unwritten.push(envelope);
    }
    let replacement = {
    #[cfg(unix)]
    let mut desktop_guard = desktop.lock().ok();
    let mut current_ended = false;
    let replacement = if let Ok(mut guard) = shared.lock() {
        let current = own.upgrade().is_some_and(|sender| {
            guard
                .1
                .get(&id)
                .is_some_and(|s| s.sender.same_channel(&sender))
        });
        if current {
            current_ended = true;
            guard.1.remove(&id);
            match Runtime::new(&guard.0).node_offline(&id, reason, cert_clock().0) {
                Err(e) => eprintln!("node offline: {e}"),
                Ok(mut nodes) => {
                    if !nodes.contains(&id) {
                        nodes.push(id.clone());
                    }
                    for node in nodes {
                        match guard.0.running_interactive_task_ids(&node) {
                            Ok(ids) => {
                                for task_id in ids {
                                    if !guard.3.contains(&task_id) {
                                        close_subscriber(
                                            &mut guard.2,
                                            &task_id,
                                            "node went offline",
                                        );
                                    }
                                }
                            }
                            Err(e) => eprintln!("disconnect subscriber sweep: {e}"),
                        }
                    }
                }
            }
            let (store, _, subscribers, ..) = &mut *guard;
            recover_unwritten(store, subscribers, &id, &unwritten);
            None
        } else if guard
            .0
            .get_node(&id)
            .is_ok_and(|node| node.status != storage::NodeStatus::Revoked)
        {
            guard.1.get(&id).map(|entry| entry.sender.clone())
        } else {
            let (store, _, subscribers, ..) = &mut *guard;
            recover_unwritten(store, subscribers, &id, &unwritten);
            None
        }
    } else {
        None
    };
    #[cfg(unix)]
    if current_ended {
        if let Some(state) = desktop_guard.as_mut() {
            super::desktop_ops::node_disconnected(&id, &shared, state);
        }
    }
    #[cfg(not(unix))]
    let _ = current_ended;
    replacement
    };
    if let Some(sender) = replacement {
        forward_unwritten(&shared, &id, sender, unwritten).await;
        if let Some(handoff) = handoff {
            handoff.notify_one();
        }
    }
}

#[cfg(unix)]
fn node_desktop_reply(node: &str, call_id: String, result: Result<serde_json::Value, serde_json::Value>) -> Envelope {
    let (ok, result, error) = match result { Ok(value) => (true, Some(value), None), Err(error) => (false, None, Some(error)) };
    Envelope::new(format!("desktop-result-{call_id}"), node, None, Message::NodeDesktopResult(nova_proto::NodeDesktopResult { call_id, ok, result, error }))
}

#[cfg(unix)]
async fn node_desktop_call(node: String, call: nova_proto::NodeDesktopCall, shared: Shared, desktop: Arc<Mutex<super::operator::DesktopState>>, mut shutdown: watch::Receiver<bool>) -> Envelope {
    use tokio::io::{AsyncBufReadExt, BufReader};
    if !matches!(call.op.as_str(), "open" | "wait" | "act" | "close" | "dequeue" | "nodes") {
        return node_desktop_reply(&node, call.call_id, Err(serde_json::json!({"code":"forbidden","message":"desktop operation forbidden"})));
    }
    if call.op == "nodes" {
        if call.args.as_object().is_none_or(|args| !args.is_empty()) {
            return node_desktop_reply(&node, call.call_id, Err(serde_json::json!({"code":"invalid","message":"nodes requires empty arguments"})));
        }
        let result = shared.lock().ok().and_then(|guard| guard.0.list_nodes().ok()).map(|rows| {
            let mut rows: Vec<_> = rows.into_iter()
                .filter(|n| n.role == storage::Role::Node && n.status != storage::NodeStatus::Revoked)
                .map(|n| {
                    let os = n.inventory_json.as_deref().and_then(|text| {
                        let inventory: serde_json::Value = serde_json::from_str(text).ok()?;
                        let os = inventory.get("os")?.as_str()?;
                        let version = inventory.get("os_version").and_then(serde_json::Value::as_str).unwrap_or("");
                        Some(if version.is_empty() { os.to_owned() } else { format!("{os} {version}") })
                    });
                    serde_json::json!({"id":n.id,"os":os,"online":n.status == storage::NodeStatus::Online})
                }).collect();
            rows.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
            serde_json::json!({"nodes":rows})
        }).ok_or_else(|| serde_json::json!({"code":"internal","message":"node list unavailable"}));
        return node_desktop_reply(&node, call.call_id, result);
    }
    let fail = || serde_json::json!({"code":"internal","message":"desktop request interrupted"});
    let mut args = call.args.as_object().cloned().unwrap_or_default();
    args.insert("action".into(), call.op.clone().into());
    args.insert("actor".into(), format!("node:{node}").into());
    args.insert("id".into(), serde_json::Value::Null);
    if call.op == "open" {
        let clean = |text: &str| -> String {
            let text: String = text.chars().filter(|c| !c.is_control()).collect();
            let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
            text.chars().take(120).collect::<String>().trim_end().to_owned()
        };
        let caller = clean(&call.caller);
        let controller = clean(args.get("controller").and_then(|v| v.as_str()).unwrap_or(""));
        let label = if controller.is_empty() { caller } else if controller.starts_with(&caller) && !caller.is_empty() { controller } else { format!("{caller} — {controller}") };
        args.insert("controller".into(), format!("node:{node} — {label}").into());
    }
    let result = if let Ok((reader, writer)) = tokio::net::UnixStream::pair() {
        let (_, mut writer) = writer.into_split();
        let request = async {
            super::desktop_ops::desktop_request(
                serde_json::Value::Object(args), None, &shared, &desktop, &mut writer,
                &mut shutdown, &|| None,
            ).await;
            drop(writer);
        };
        let read = async {
            let mut line = String::new();
            BufReader::new(reader).read_line(&mut line).await.ok()?;
            serde_json::from_str::<serde_json::Value>(&line).ok()
        };
        let (_, response) = tokio::join!(request, read);
        match response {
            Some(mut value) if value["ok"] == true => {
                if call.op == "act" {
                    if let Some(streams) = value.get("streams").cloned() { Ok(serde_json::json!({"result":value["result"],"streams":streams})) }
                    else { Ok(value.get("result").cloned().unwrap_or(serde_json::json!({}))) }
                } else {
                    if let Some(object) = value.as_object_mut() { object.remove("id"); object.remove("ok"); }
                    Ok(value)
                }
            }
            Some(value) => Err(value.get("error").cloned().unwrap_or_else(fail)),
            None => Err(fail()),
        }
    } else { Err(fail()) };
    node_desktop_reply(&node, call.call_id, result)
}

fn authorize(_control_id: &str, kind: &str) -> bool {
    matches!(
        kind,
        "control.text.input"
            | "control.text.cancel"
            | "control.listen.start"
            | "control.listen.cancel"
            | "control.voice.set"
            | "control.skills.get"
            | "control.skill.set"
            | "control.skill.delete"
            | "control.voice.devices.get"
            | "control.voice.group.put"
            | "control.voice.group.delete"
            | "control.speak.cancel"
            | "control.speak.done"
            | "control.settings.get"
            | "control.settings.set"
            | "control.location.get"
            | "control.location.set"
            | "control.timezone.get"
            | "control.timezone.set"
            | "control.style.get"
            | "control.style.set"
            | "control.quiet.get"
            | "control.quiet.set_manual"
            | "control.quiet.schedule.save"
            | "control.quiet.schedule.remove"
            | "control.brain.options.get"
            | "control.brain.model.set"
            | "control.brain.list"
            | "control.brain.new"
            | "control.brain.switch"
            | "control.conversation.history"
            | "control.attention.list"
            | "control.attention.resolve"
            | "control.attention.answer"
            | "control.session.list"
            | "control.session.open"
            | "control.session.send"
            | "control.session.read"
            | "control.session.answer"
            | "control.session.close"
    )
}

const SPEAK_LEAD: Duration = Duration::from_secs(1);
enum SpeakOut { Msg(u32, Envelope), Frame(nova_proto::Frame), Done(u32) }
enum SpeechPart { Text(String), Notice }
enum SpeechSource { Full(String), Live(mpsc::UnboundedReceiver<SpeechPart>) }
impl From<String> for SpeechSource { fn from(text: String) -> Self { Self::Full(text) } }
impl From<&str> for SpeechSource { fn from(text: &str) -> Self { Self::Full(text.into()) } }

fn speak_end(stream_id: u32, reason: Option<&str>) -> Envelope {
    Envelope::new(format!("speak-end-{stream_id}"), "core", None, Message::ControlSpeakEnd(nova_proto::ControlSpeakEnd { stream_id, reason: reason.map(str::to_owned) }))
}

fn remove_withdrawn_speech(queue: &mut std::collections::VecDeque<(u64, SpeechSource, Option<i64>)>, ids: &[i64]) {
    queue.retain(|(_, _, item)| item.is_none_or(|id| !ids.contains(&id)));
}

fn queue_speak_end(sender: &mpsc::Sender<Envelope>, pending: &mut Option<Envelope>, sid: u32, reason: &str) -> bool {
    if pending.is_some() { return false; }
    match sender.try_send(speak_end(sid, Some(reason))) {
        Ok(()) => true,
        Err(mpsc::error::TrySendError::Full(end)) => { *pending = Some(end); true }
        Err(mpsc::error::TrySendError::Closed(_)) => false,
    }
}

fn flush_speak_end(sender: &mpsc::Sender<Envelope>, pending: &mut Option<Envelope>) -> bool {
    let Some(end) = pending.take() else { return true; };
    match sender.try_send(end) {
        Ok(()) => true,
        Err(mpsc::error::TrySendError::Full(end)) => { *pending = Some(end); true }
        Err(mpsc::error::TrySendError::Closed(_)) => false,
    }
}

async fn speak_audio(speech: Arc<crate::services::speech::SpeechService>, tx: mpsc::Sender<SpeakOut>, stream_id: u32, turn_id: u64, source: SpeechSource, frame_limit: usize, chunk_index: Arc<std::sync::atomic::AtomicUsize>, defer_start: bool) {
    let started = std::time::Instant::now();
    let full = matches!(&source, SpeechSource::Full(_));
    let mut source = match source { SpeechSource::Full(text) => { let (tx, rx) = mpsc::unbounded_channel(); let _ = tx.send(SpeechPart::Text(text)); rx }, SpeechSource::Live(rx) => rx };
    let first = source.recv().await;
    let text = match &first { Some(SpeechPart::Text(text)) => text.as_str(), _ => "" };
    let mut end = text.len().min(nova_proto::MAX_CONTROL_TEXT_BYTES);
    while !text.is_char_boundary(end) { end -= 1; }
    let start = Envelope::new(format!("speak-start-{stream_id}"), "core", None, Message::ControlSpeakStart(nova_proto::ControlSpeakStart { turn_id, stream_id, codec: "pcm16".into(), sample_rate: 16000, text: text[..end].to_owned() }));
    let mut start = Some(start);
    if !defer_start {
        if tx.send(SpeakOut::Msg(stream_id, start.take().unwrap())).await.is_err() {
            eprintln!("speak {stream_id}: chunk 0: start delivery channel closed");
            return;
        }
    }
    let payload_limit = frame_limit.saturating_sub(10).min(640) & !1;
    if payload_limit < 2 {
        eprintln!("speak {stream_id}: chunk 0: frame limit too small ({frame_limit})");
        let _ = tx.send(SpeakOut::Msg(stream_id, speak_end(stream_id, Some("error")))).await;
        let _ = tx.send(SpeakOut::Done(stream_id)).await;
        return;
    }
    // Bounded PCM prefetch lets synthesis overlap the paced network sender.
    let (pcm_tx, mut pcm_rx) = mpsc::channel(10);
    let synth_chunk = chunk_index.clone();
    let mut synth = tokio::task::JoinSet::new();
    synth.spawn(async move {
        let mut splitter = crate::services::speech::sentences::SentenceSplitter::default();
        let mut index = 0;
        let mut next = first;
        let mut notice = false;
        loop {
            let part = match next.take() { Some(part) => Some(part), None => source.recv().await };
            let done = part.is_none();
            let sentences = match part {
                Some(SpeechPart::Text(text)) if full => vec![text],
                Some(SpeechPart::Text(text)) => splitter.push(&text),
                Some(SpeechPart::Notice) => { notice = true; Vec::new() },
                None => splitter.finish().into_iter().collect(),
            };
            for sentence in sentences {
                if index == 0 { eprintln!("speak {stream_id}: first sentence ready {:?}", started.elapsed()); }
                let language = speech.config.tts.default_language.as_str();
                let normalized = crate::services::speech::text::normalize(&sentence, language);
                let chunks = crate::services::speech::tts::speech_chunks(&normalized, language);
                let count = chunks.len();
                for (offset, chunk) in chunks.into_iter().enumerate() {
                    synth_chunk.store(index, std::sync::atomic::Ordering::Relaxed);
                    if let Err(error) = speech.tts.synthesize_stream(&chunk, Some(language), None, pcm_tx.clone()).await {
                        eprintln!("speak {stream_id}: chunk {index}: synthesis failed: {}: {}", error.code, error.message);
                        return Err(!full || offset + 1 < count);
                    }
                    index += 1;
                }
            }
            if done { break; }
        }
        if notice {
            if let Err(error) = speech.tts.synthesize_stream("(el resto, en el texto)", None, None, pcm_tx.clone()).await {
                eprintln!("speak {stream_id}: continuation notice failed: {}: {}", error.code, error.message);
            }
            return Err(true);
        }
        Ok::<(), bool>(())
    });
    let mut pending = None;
    let mut seq = 0u32;
    let mut sent = 0u64;
    let mut t0 = None;
    loop {
        match pcm_rx.recv().await {
                Some(pcm) => {
                    if defer_start && pcm.samples.is_empty() { continue; }
                    if let Some(message) = start.take() {
                        if tx.send(SpeakOut::Msg(stream_id, message)).await.is_err() { return; }
                    }
                    let start = *t0.get_or_insert_with(tokio::time::Instant::now);
                    let samples = if pcm.rate == 16000 { pcm.samples } else { crate::services::speech::resample::resample_s16(&pcm.samples, pcm.rate, 16000) };
                    let bytes: Vec<u8> = samples.into_iter().flat_map(i16::to_le_bytes).collect();
                    for chunk in bytes.chunks(payload_limit) {
                        let payload = if full { match pending.replace(chunk.to_vec()) { Some(payload) => payload, None => continue } } else { chunk.to_vec() };
                        sent += payload.len() as u64;
                        tokio::time::sleep_until(start + Duration::from_micros(sent * 1_000_000 / 32_000).saturating_sub(SPEAK_LEAD)).await;
                        let frame = nova_proto::Frame { kind: nova_proto::FrameKind::Audio, last: false, stream_id, seq, payload };
                        if tx.send(SpeakOut::Frame(frame)).await.is_err() { eprintln!("speak {stream_id}: chunk {}: audio delivery channel closed", chunk_index.load(std::sync::atomic::Ordering::Relaxed)); return; }
                        if seq == 0 { eprintln!("speak {stream_id}: first PCM sent {:?}", started.elapsed()); }
                        let Some(next) = seq.checked_add(1) else { eprintln!("speak {stream_id}: chunk {}: audio sequence exhausted", chunk_index.load(std::sync::atomic::Ordering::Relaxed)); return }; seq = next;
                    }
                },
                None => break,
        }
    }
    let result = synth.join_next().await.unwrap_or(Ok(Err(true))).unwrap_or(Err(true));
    let error = result.is_err() && seq == 0 && pending.is_none();
    if start.is_some() {
        let _ = tx.send(SpeakOut::Done(stream_id)).await;
        return;
    }
    if !error {
        let payload = pending.unwrap_or_default();
        sent += payload.len() as u64;
        if let Some(start) = t0 { tokio::time::sleep_until(start + Duration::from_micros(sent * 1_000_000 / 32_000).saturating_sub(SPEAK_LEAD)).await; }
        if tx.send(SpeakOut::Frame(nova_proto::Frame { kind: nova_proto::FrameKind::Audio, last: true, stream_id, seq, payload })).await.is_err() { eprintln!("speak {stream_id}: chunk {}: last frame delivery channel closed", chunk_index.load(std::sync::atomic::Ordering::Relaxed)); return; }
        if seq == 0 { eprintln!("speak {stream_id}: first PCM sent {:?}", started.elapsed()); }
    }
    eprintln!("speak {stream_id}: total {:?}", started.elapsed());
    let reason = if error { Some("error") } else if result == Err(true) { Some("partial") } else { None };
    if tx.send(SpeakOut::Msg(stream_id, speak_end(stream_id, reason))).await.is_ok() { let _ = tx.send(SpeakOut::Done(stream_id)).await; }
    else { eprintln!("speak {stream_id}: chunk {}: end delivery channel closed", chunk_index.load(std::sync::atomic::Ordering::Relaxed)); }
}

enum Due { Speak, Quiet, Unavailable, Gone }

fn notice_still_due(shared: &Shared, id: &str, keys: &[String]) -> Due {
    let Ok(guard) = shared.lock() else { return Due::Unavailable };
    let Ok(items) = guard.0.list_attention(true) else { return Due::Unavailable };
    let pending = items.iter().any(|item| item.kind == "needs_you"
        && keys.contains(&crate::services::notice_engine::event_key(item)));
    if !pending { return Due::Gone; }
    let now = chrono::Utc::now().with_timezone(&crate::services::time_zone::current());
    if super::quiet_ops::is_quiet(&guard.0, id, now) { Due::Quiet } else { Due::Speak }
}

struct InFlightGuard {
    ids: Arc<Mutex<std::collections::HashSet<String>>>,
    id: String,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.ids.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.id);
    }
}

async fn control_connection(
    mut session: nova_link::Session,
    shared: Shared,
    mut shutdown: watch::Receiver<bool>,
    id: String,
    heartbeat_send_timeout: Duration,
    brain: BrainSources,
    turns: crate::services::turns::TurnHub,
    speech: Arc<crate::services::speech::SpeechService>,
    stt_probe_delay: Arc<Mutex<Duration>>,
    conn: u64,
    minor: u64,
    caps: Option<nova_proto::Capabilities>,
    state_dir: PathBuf,
    schedule_wake: Arc<Notify>,
    renewal_issuer: super::cert_renew::Issuer,
    renewal_peer: super::cert_renew::Peer,
    trust: Arc<Mutex<super::trust::TrustState>>,
    cert_clock: Arc<dyn Fn() -> (i64, Duration) + Send + Sync>,
    http_requests: Arc<tokio::sync::Semaphore>,
    #[cfg(unix)] desktop: Arc<Mutex<super::operator::DesktopState>>,
) {
    let voice_caps_ok = caps.as_ref().and_then(|c| c.audio_out.as_ref()).is_some_and(|a| a.codecs.iter().any(|c| c == "pcm16") && a.sample_rates.contains(&16000));
    let frame_limit = caps.as_ref().and_then(|c| c.limits.as_ref()).and_then(|l| l.max_frame_bytes).unwrap_or(4096).min(4096) as usize;
    let mut voice_out = false;
    let mut speak_next = 1u32;
    let mut speak_active: Option<(u32, JoinHandle<()>)> = None;
    let mut speak_active_item = None;
    let mut pending_terminal_notice: Option<Vec<String>> = None;
    let mut active_terminal_notice: Option<(u32, Vec<String>)> = None;
    let mut spoken_terminal_notices = Vec::new();
    let mut notice_check = true;
    let mut notice_quiet_changes = super::quiet_ops::subscribe_changes();
    let mut notice_retry_at = None;
    let mut notice_failures = 0usize;
    let mut speak_chunk = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut speak_queue = std::collections::VecDeque::<(u64, SpeechSource, Option<i64>)>::new();
    let mut live_speech = HashMap::<u64, (mpsc::UnboundedSender<SpeechPart>, String)>::new();
    let (speak_tx, mut speak_rx) = mpsc::channel(8);
    let replaced = Arc::new(Notify::new());
    let revoked = Arc::new(Notify::new());
    let lag_test = Arc::new(LagTest::default());
    let (schedule_voice_tx, mut schedule_voice_rx) = mpsc::channel::<ScheduledVoice>(3);
    let schedule_voice_enabled = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (sender, mut receiver) = mpsc::channel(64);
    let (priority_sender, mut priority_receiver) = mpsc::channel(8);
    let mut pending_speak_end = None;
    let mut changes;
    {
        let Ok(mut guard) = shared.lock() else { return };
        changes = guard.8.subscribe();
        if let Ok(node) = guard.0.get_node(&id) {
            if let Some(message) = trust.lock().ok().and_then(|mut state| {
                state.reset_session(&id);
                state.offer_once(minor, &node)
            }) {
                if sender.try_send(Envelope::new("trust-update", id.clone(), None, message)).is_err() {
                    if let Ok(mut state) = trust.lock() { state.reset_session(&id); }
                    eprintln!("next CA offer to {id} could not be queued");
                }
            }
        }
        if let Err(error) = Runtime::new(&guard.0).node_online(&id, cert_clock().0) {
            eprintln!("control {id}: online: {error}");
            return;
        }
        if let Some(old) = guard.7.insert(
            id.clone(),
            ControlEntry {
                id: id.clone(),
                minor,
                quiet_last: None,
                sender: sender.clone(),
                file_replies: HashMap::new(),
                replaced: replaced.clone(),
                revoked: revoked.clone(),
                desktop_drop_logged: false,
                lag_test: lag_test.clone(),
                schedule_voice: Some((schedule_voice_tx, schedule_voice_enabled.clone())),
                notice_connection: conn,
                notice_started: Default::default(),
            },
        ) {
            old.replaced.notify_one();
        }
        super::quiet_ops::broadcast(
            &mut guard,
            chrono::Utc::now().with_timezone(&crate::services::time_zone::current()),
        );
    }
    let pending = shared.lock().ok().and_then(|guard| crate::services::file_store::FileStore::new(&guard.0, &state_dir).pending_deliveries(now()).ok()).unwrap_or_default();
    for transfer in pending.into_iter().filter(|t| t.offer.to.kind == nova_proto::FilePartyKind::Control && t.offer.to.id.as_deref() == Some(id.as_str())) {
        let shared = shared.clone(); let dir = state_dir.clone();
        tokio::spawn(async move { let _ = super::file_ops::deliver_to_control(&shared, &dir, &transfer.offer.transfer_id).await; });
    }
    let mut heartbeat = session.heartbeat_interval().map(|interval| {
        let mut tick = tokio::time::interval_at(tokio::time::Instant::now() + interval, interval);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        tick
    });
    let mut requests = JoinSet::new();
    let mut renewal: Option<(String, JoinHandle<Envelope>)> = None;
    let (connection_closed, _) = watch::channel(false);
    let mut voice_task: Option<tokio::task::JoinHandle<()>> = None;
    let mut transcription: Option<(u32, std::time::Instant)> = None;
    let mut probe: Option<tokio::task::JoinHandle<bool>> = None;
    let mut pending_start: Option<(String, u32, u32, Option<String>)> = None;
    let mut wake_stream: Option<u32> = None;
    let mut voice = crate::services::voice::Voice::default();
    let mut notification_voice = crate::services::attention_voice::Session::default();
    let mut notification_generation = 0u64;
    let (transcripts_tx, mut transcripts_rx) = mpsc::channel::<(u32, String, String, bool)>(1);
    let (answers_tx, mut answers_rx) = mpsc::channel::<(u64, bool)>(4);
    let in_flight = Arc::new(Mutex::new(std::collections::HashSet::<String>::new()));
    let slots = Arc::new(tokio::sync::Semaphore::new(4));
    let session_resolution_slots = Arc::new(tokio::sync::Semaphore::new(2));
    macro_rules! log_wake {
        ($node:expr, $stream:expr, $samples:expr, $outcome:expr, $text:expr) => {{
            let node = $node.clone();
            let stream = $stream;
            let samples = $samples;
            let outcome = $outcome;
            let text: Option<String> = $text;
            tokio::task::spawn_blocking(move || {
                use crate::services::wake_phrase::{self, WakeDiagnostics, WakeOutcome};
                let audio = samples.stats(crate::services::voice::RATE);
                let (outcome, words, word_index, similarity) = if let Some(text) = text {
                    let (rest, words, index, similarity) = wake_phrase::analyze(&text);
                    let outcome = if text.trim().is_empty() {
                        WakeOutcome::EmptyTranscript
                    } else if rest.is_some() {
                        WakeOutcome::Confirmed
                    } else {
                        WakeOutcome::NotConfirmed
                    };
                    let similarity = (outcome == WakeOutcome::NotConfirmed).then_some(similarity);
                    (outcome, words, index, similarity)
                } else {
                    (outcome, 0, None, None)
                };
                let diagnostics = WakeDiagnostics { outcome, audio, words, word_index, similarity };
                eprintln!("{}", diagnostics.line(&node, stream));
            });
        }};
    }
    macro_rules! transcribe_voice {
        ($stream_id:expr, $request_id:expr, $samples:expr) => {{
            let stream_id = $stream_id;
            let request_id = $request_id;
            let samples = $samples;
            let wake = wake_stream.take() == Some(stream_id);
            let pcm = Arc::new(crate::services::speech::Pcm {
                rate: crate::services::voice::RATE,
                samples,
            });
            let wake_samples = wake.then(|| {
                crate::services::wake_phrase::WakeAudio::Pcm(pcm.clone())
            });
            transcription = Some((stream_id, std::time::Instant::now()));
            let dropped = voice.dropped();
            let speech = speech.clone();
            let sender = sender.clone();
            let transcripts_tx = transcripts_tx.clone();
            let id = id.clone();
            voice_task = Some(tokio::spawn(async move {
                let result = if pcm.samples.is_empty() { Ok(String::new()) } else {
                    let timeout = crate::services::speech::stt::timeout_for_samples(pcm.samples.len());
                    match tokio::time::timeout(timeout, speech.stt.transcribe(&pcm, None)).await {
                        Ok(result) => result.map(|t| t.text),
                        Err(_) => Err(crate::services::ServiceError { code: "timeout".into(), message: "STT timed out".into() }),
                    }
                };
                match result {
                    Ok(mut text) => {
                        if text.len() > nova_proto::MAX_CONTROL_TEXT_BYTES {
                            let mut end = nova_proto::MAX_CONTROL_TEXT_BYTES;
                            while !text.is_char_boundary(end) { end -= 1; }
                            text.truncate(end);
                            eprintln!("control {id}: transcript for stream {stream_id} truncated to {end} bytes");
                        }
                        if let Some(samples) = wake_samples {
                            log_wake!(id, stream_id, samples,
                                crate::services::wake_phrase::WakeOutcome::Confirmed,
                                Some(text.clone()));
                        }
                        let _ = transcripts_tx.send((stream_id, request_id, text, wake)).await;
                    },
                    Err(error) => {
                        if let Some(samples) = wake_samples {
                            log_wake!(id, stream_id, samples,
                                crate::services::wake_phrase::WakeOutcome::SttError, None);
                        }
                        eprintln!("control {id}: stream {stream_id} end error, dropped {dropped}: {}", error.message);
                        let reply = Envelope::new(format!("listen-end-{stream_id}"), "core", Some(request_id), Message::ControlListenEnd(nova_proto::ControlListenEnd { stream_id, reason: nova_proto::ControlListenEndReason::Error }));
                        if sender.send(reply).await.is_err() { eprintln!("control {id}: transcription error delivery failed"); }
                    },
                }
            }));
        }};
    }
    macro_rules! yield_unstarted_notice {
        () => {
            if let Some((_, keys)) = active_terminal_notice.take() {
                if let Some((_, task)) = speak_active.take() { task.abort(); }
                pending_terminal_notice.get_or_insert_with(Vec::new).extend(keys);
                notice_check = true;
            }
        };
    }
    macro_rules! retry_notice {
        () => {
            let delay = [5, 15, 60][notice_failures.min(2)];
            let count = pending_terminal_notice.as_ref().map_or(0, Vec::len);
            eprintln!("terminal notice {id}: {count} pending, retry in {delay}s");
            notice_failures = (notice_failures + 1).min(2);
            notice_retry_at = Some(tokio::time::Instant::now() + Duration::from_secs(delay));
            notice_check = false;
        };
    }
    let reason = loop {
        if !flush_speak_end(&priority_sender, &mut pending_speak_end) { break "speak end delivery failed"; }
        if speak_active.is_none() {
            if let Some((_, keys)) = active_terminal_notice.take() {
                pending_terminal_notice.get_or_insert_with(Vec::new).extend(keys);
                retry_notice!();
            }
        }
        let mut queued_notice = None;
        if speak_active.is_none() && pending_speak_end.is_none() && speak_queue.is_empty()
            && voice.active_stream().is_none() && pending_start.is_none() && voice_out
            && notice_check && notice_retry_at.is_none_or(|at| tokio::time::Instant::now() >= at) {
            if let Some(ids) = pending_terminal_notice.as_ref() {
                let state = shared.lock().ok().and_then(|guard| {
                    let quiet = super::quiet_ops::is_quiet(&guard.0, &id,
                        chrono::Utc::now().with_timezone(&crate::services::time_zone::current()));
                    guard.0.list_attention(true).ok().map(|items| {
                        let keys: Vec<_> = items.iter().filter(|item| item.kind == "needs_you")
                            .map(crate::services::notice_engine::event_key)
                            .filter(|key| ids.contains(key)).collect();
                        (quiet, keys)
                    })
                });
                match state {
                    Some((false, keys)) if !keys.is_empty() => {
                        let text = crate::services::terminal_notices::phrase(keys.len());
                        speak_queue.push_back((0, text.into(), None));
                        pending_terminal_notice = None;
                        queued_notice = Some(keys);
                    }
                    Some((_, keys)) if keys.is_empty() => pending_terminal_notice = None,
                    Some((true, _)) => notice_check = false,
                    _ => { retry_notice!(); },
                }
            }
        }
        if speak_active.is_none() && pending_speak_end.is_none() {
            if let Some((turn_id, text, item)) = speak_queue.pop_front() {
                speak_active_item = item;
                let sid = speak_next;
                let Some(next) = speak_next.checked_add(1) else { break "speak stream ids exhausted" }; speak_next = next;
                speak_chunk = Arc::new(std::sync::atomic::AtomicUsize::new(0));
                let defer_start = queued_notice.is_some();
                speak_active = Some((sid, tokio::spawn(speak_audio(speech.clone(), speak_tx.clone(), sid, turn_id, text, frame_limit, speak_chunk.clone(), defer_start))));
                active_terminal_notice = queued_notice.map(|keys| (sid, keys));
            }
        }
        tokio::select! {
            biased;
            _ = shutdown.changed() => break "shutdown",
            _ = revoked.notified() => break "revoked",
            _ = replaced.notified() => break "replaced",
            result = async { (&mut renewal.as_mut().expect("renewal").1).await }, if renewal.is_some() => {
                let (request_id, _) = renewal.take().expect("renewal");
                let reply = result.unwrap_or_else(|_| super::cert_renew::busy(minor, &request_id));
                if priority_sender.try_send(reply).is_err() { break "renewal reply delivery failed"; }
            },
            _ = notice_quiet_changes.recv() => { notice_check = true; },
            _ = async { match notice_retry_at {
                Some(at) => tokio::time::sleep_until(at).await,
                None => std::future::pending().await,
            }}, if pending_terminal_notice.is_some() => {
                notice_retry_at = None;
                notice_check = true;
            },
            Some(message) = schedule_voice_rx.recv() => {
                match message {
                    ScheduledVoice::Notice(keys) => {
                        pending_terminal_notice.get_or_insert_with(Vec::new).extend(keys);
                        notice_check = true;
                    },
                    ScheduledVoice::Scheduled(text) if voice_out => {
                        yield_unstarted_notice!();
                        if speak_queue.len() == 3 { speak_queue.pop_front(); eprintln!("control {id}: dropping oldest queued speech"); }
                        speak_queue.push_back((0, text.into(), None));
                    },
                    _ => {},
                }
            },
            _ = async { if let Some(task) = &mut voice_task { let _ = task.await; } }, if voice_task.is_some() => { voice_task = None; transcription = None; },
            result = async { match &mut probe { Some(task) => task.await.unwrap_or(false), None => false } }, if probe.is_some() => {
                probe = None;
                if let Some((request_id, stream_id, max_secs, cancel)) = pending_start.take() {
                    let message = if result {
                        Message::ControlListenAccept(nova_proto::ControlListenAccept { stream_id, codec: "pcm16".into(), sample_rate: crate::services::voice::RATE, frame_ms: crate::services::voice::FRAME_MS, max_secs })
                    } else {
                        if let Some(samples) = voice.cancel_bytes(stream_id) {
                            if wake_stream == Some(stream_id) {
                                log_wake!(id, stream_id,
                                    crate::services::wake_phrase::WakeAudio::Bytes(samples),
                                    crate::services::wake_phrase::WakeOutcome::SttError, None);
                            }
                        }
                        wake_stream = None;
                        Message::ControlListenReject(nova_proto::ControlListenReject { reason: nova_proto::ControlListenRejectReason::SttUnavailable })
                    };
                    let reply = Envelope::new(format!("listen-{request_id}"), "core", Some(request_id), message);
                    if priority_sender.try_send(reply).is_err() { break "listen reply delivery failed"; }
                    if result {
                        if let Some(request_id) = cancel {
                            if let Some(samples) = voice.cancel_bytes(stream_id) {
                                if wake_stream == Some(stream_id) {
                                    log_wake!(id, stream_id,
                                        crate::services::wake_phrase::WakeAudio::Bytes(samples),
                                        crate::services::wake_phrase::WakeOutcome::CancelledByDevice,
                                        None);
                                }
                            }
                            wake_stream = None;
                            eprintln!("control {id}: stream {stream_id} end cancelled, dropped {}", voice.dropped());
                            let reply = Envelope::new(format!("listen-cancel-{request_id}"), "core", Some(request_id), Message::ControlListenEnd(nova_proto::ControlListenEnd { stream_id, reason: nova_proto::ControlListenEndReason::Cancelled }));
                            if priority_sender.try_send(reply).is_err() { break "listen cancel delivery failed"; }
                        }
                    }
                }
            },
            reply = priority_receiver.recv() => match reply {
                Some(reply) => if !matches!(tokio::time::timeout(heartbeat_send_timeout, session.send(&reply)).await, Ok(Ok(()))) { break "delivery failed"; },
                None => break "disconnected",
            },
            _ = async { match &mut heartbeat { Some(tick) => { tick.tick().await; }, None => std::future::pending().await } } => {
                let ts = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64;
                if !matches!(tokio::time::timeout(heartbeat_send_timeout, session.send_heartbeat(ts)).await, Ok(Ok(()))) { break "heartbeat send failed"; }
            },
            change = async { tokio::select! { biased; _ = lag_test.notify.notified() => Err(tokio::sync::broadcast::error::RecvError::Lagged(1)), change = changes.recv() => change } } => match change {
                Ok(change) => {
                    notice_check = true;
                    remove_withdrawn_speech(&mut speak_queue, &change.resolved_ids);
                    if let Some(text) = notification_voice.withdraw(&change.resolved_ids) {
                        if speak_active_item.is_some_and(|item| change.resolved_ids.contains(&item)) {
                            if lag_test.fill_on_withdrawal.swap(false, std::sync::atomic::Ordering::SeqCst) {
                                while priority_sender.try_send(Envelope::new("test-fill", "core", None, Message::ControlSettingsChanged(nova_proto::ControlSettingsChanged { persona: "neutral".into() }))).is_ok() {}
                            }
                            if let Some((sid, task)) = speak_active.take() { task.abort(); if !queue_speak_end(&priority_sender, &mut pending_speak_end, sid, "superseded") { break "speak end delivery failed"; } }
                            if pending_speak_end.is_some() { lag_test.pending_observed.store(true, std::sync::atomic::Ordering::SeqCst); }
                        }
                        speak_queue.push_back((0, text.into(), notification_voice.current_id()));
                    }
                    let mut change = change;
                    if let Some(item) = change.item.as_mut() { question_for_minor(item, minor); }
                    let envelope = Envelope::new("attention-changed", "core", None, Message::ControlAttentionChanged(change));
                    if !matches!(tokio::time::timeout(heartbeat_send_timeout, session.send(&envelope)).await, Ok(Ok(()))) { break "delivery failed"; }
                },
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                    if notification_voice.is_reading() {
                        let list = if lag_test.fail.swap(false, std::sync::atomic::Ordering::SeqCst) { Err(crate::services::ServiceError { code: "internal".into(), message: "injected list failure".into() }) } else { crate::services::attention::control_list(&shared, false).and_then(|value| serde_json::from_value::<nova_proto::ControlAttentionListResult>(value).map_err(|error| crate::services::ServiceError { code: "internal".into(), message: error.to_string() })) };
                        match list {
                            Ok(list) => {
                                let missing: Vec<i64> = speak_queue.iter().filter_map(|(_, _, item)| *item).chain(speak_active_item).filter(|id| !list.items.iter().any(|item| item.id == *id)).collect();
                                remove_withdrawn_speech(&mut speak_queue, &missing);
                                if let Some(text) = notification_voice.reconcile(&list.items) {
                                    if speak_active_item.is_some_and(|item| missing.contains(&item)) {
                                        if let Some((sid, task)) = speak_active.take() { task.abort(); if !queue_speak_end(&priority_sender, &mut pending_speak_end, sid, "superseded") { break "speak end delivery failed"; } }
                                    }
                                    speak_queue.push_back((0, text.into(), notification_voice.current_id()));
                                }
                            },
                            Err(error) => {
                                eprintln!("control {id}: attention reconcile: {}", error.message);
                                notification_voice = Default::default();
                                notification_generation = notification_generation.wrapping_add(1);
                                speak_queue.retain(|(_, _, item)| item.is_none());
                                if speak_active_item.is_some() { if let Some((sid, task)) = speak_active.take() { task.abort(); if !queue_speak_end(&priority_sender, &mut pending_speak_end, sid, "superseded") { break "speak end delivery failed"; } } }
                                speak_queue.push_back((0, "No se pudieron consultar las notificaciones.".into(), None));
                            },
                        }
                    }
                },
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break "broadcast closed",
            },
            Some((generation, confirmed)) = answers_rx.recv() => {
                if generation == notification_generation {
                    if let Some((outcome, next)) = notification_voice.answer_outcome_parts(confirmed) {
                        speak_queue.push_back((0, outcome.into(), None));
                        if let Some((id, text)) = next { speak_queue.push_back((0, text.into(), Some(id))); }
                    }
                }
            },
            Some((stream_id, request_id, text, wake)) = transcripts_rx.recv() => {
                let text = if wake {
                    match crate::services::wake_phrase::strip(&text) {
                        Some(rest) => rest,
                        None => {
                            if transcription.is_some_and(|(active, _)| active == stream_id) {
                                if let Some(task) = voice_task.take() { task.abort(); }
                                transcription = None;
                            }
                            let reply = Envelope::new(
                                format!("listen-end-{stream_id}"), "core", Some(request_id),
                                Message::ControlListenEnd(nova_proto::ControlListenEnd {
                                    stream_id,
                                    reason: nova_proto::ControlListenEndReason::Cancelled,
                                }),
                            );
                            if priority_sender.try_send(reply).is_err() {
                                break "listen end delivery failed";
                            }
                            continue;
                        },
                    }
                } else { text };
                use crate::services::attention_voice::{intent, Action};
                if notification_voice.is_reading() || intent(&text).is_some() {
                    let ack = Envelope::new(format!("transcript-{stream_id}"), "core", Some(request_id.clone()), Message::ControlTranscript(nova_proto::ControlTranscript { stream_id, text: String::new(), final_: true, provider: None }));
                    let sender = sender.clone();
                    requests.spawn(async move { if sender.send(ack).await.is_err() { eprintln!("control: notification completion delivery failed"); } });
                }
                if notification_voice.is_reading() {
                    match notification_voice.input(&text) {
                        Action::Speak(text) => {
                            if !notification_voice.is_reading() { notification_generation = notification_generation.wrapping_add(1); }
                            speak_queue.push_back((0, text.into(), notification_voice.current_id()));
                        },
                        Action::Answer { attention_id, value } => {
                            let allowed = shared.lock().is_ok_and(|guard| crate::services::approvals::refuse_unless_approver(&guard.0, &id).is_ok());
                            if !allowed {
                                notification_voice = Default::default();
                                notification_generation = notification_generation.wrapping_add(1);
                                speak_queue.push_back((0, "Apruébalo en el móvil o en el PC".into(), None));
                                continue;
                            }
                            let shared = shared.clone(); let actor = crate::services::Actor::Control(id.clone());
                            let schedule_wake = schedule_wake.clone();
                            let state_dir = state_dir.clone();
                            #[cfg(unix)] let desktop = desktop.clone();
                            let tx = answers_tx.clone(); let generation = notification_generation;
                            requests.spawn(async move {
                                #[cfg(unix)]
                                let desktop_result = super::operator::desktop_attention_answer(&shared, &desktop, &actor, attention_id, &value);
                                #[cfg(not(unix))]
                                let desktop_result: Option<Result<(), crate::services::ServiceError>> = None;
                                let result = schedule_attention_answer(&shared, &schedule_wake, &actor, attention_id, &value).or(desktop_result);
                                let confirmed = match result { Some(result) => result.is_ok(), None => crate::services::attention::answer(&shared, &actor, attention_id, value, None, vec![]).await.is_ok() };
                                let _ = tx.send((generation, confirmed)).await;
                            });
                        },
                        Action::Dismiss { attention_id } => {
                            let shared = shared.clone(); let actor = crate::services::Actor::Control(id.clone());
                            let tx = answers_tx.clone(); let generation = notification_generation;
                            requests.spawn(async move {
                                let confirmed = crate::services::attention::dismiss(&shared, &actor, attention_id, None).is_ok();
                                let _ = tx.send((generation, confirmed)).await;
                            });
                        },
                        Action::Ignored | Action::Waiting => {},
                    }
                } else if intent(&text).is_some() {
                    notification_generation = notification_generation.wrapping_add(1);
                    match crate::services::attention::control_list(&shared, false).and_then(|value| serde_json::from_value::<nova_proto::ControlAttentionListResult>(value).map_err(|error| crate::services::ServiceError { code: "internal".into(), message: error.to_string() })) {
                        Ok(list) => if let Some(text) = notification_voice.start(&text, list.items) { speak_queue.push_back((0, text.into(), notification_voice.current_id())); },
                        Err(error) => { eprintln!("control {id}: notification list: {}", error.message); speak_queue.push_back((0, "No se pudieron consultar las notificaciones.".into(), None)); },
                    }
                } else {
                    let sender = sender.clone();
                    let turns = turns.clone();
                    let id = id.clone();
                    requests.spawn(async move {
                    let transcript = Envelope::new(format!("transcript-{stream_id}"), "core", Some(request_id), Message::ControlTranscript(nova_proto::ControlTranscript { stream_id, text: text.clone(), final_: true, provider: None }));
                    if sender.send(transcript).await.is_err() { return; }
                    if !text.is_empty() {
                        let request_id = format!("voice-{stream_id}");
                        let input = nova_proto::ControlTextInput { attachments: Vec::new(), text, timeout_secs: None };
                        if let Err(error) = turns.enqueue_spoken(conn, request_id.clone(), input, id.clone(), sender.clone(), minor) {
                            eprintln!("control {id}: voice enqueue failed: {}: {}", error.code, error.message);
                            let code = serde_json::from_value(serde_json::Value::String(error.code)).unwrap_or(nova_proto::ErrorCode::Internal);
                            let reply = Envelope::new(format!("error-{request_id}"), "core", Some(request_id.clone()), Message::Error(nova_proto::ErrorPayload { code, message: error.message, r#ref: Some(request_id) }));
                            if sender.send(reply).await.is_err() { eprintln!("control {id}: voice enqueue error delivery failed"); }
                        }
                    }
                    });
                }
            },
            _ = async { match voice.deadline() { Some(deadline) => tokio::time::sleep_until(deadline.into()).await, None => std::future::pending().await } } => {
                if let Some(crate::services::voice::FrameOutcome::Limit { stream_id, request_id, samples }) = voice.expire(std::time::Instant::now()) {
                    eprintln!("control {id}: stream {stream_id} end limit, dropped {}", voice.dropped());
                    let reply = Envelope::new(format!("listen-end-{stream_id}"), "core", None, Message::ControlListenEnd(nova_proto::ControlListenEnd { stream_id, reason: nova_proto::ControlListenEndReason::Limit }));
                    if priority_sender.try_send(reply).is_err() { break "listen end delivery failed"; }
                    transcribe_voice!(stream_id, request_id, samples);
                }
            },
            event = session.next() => match event {
                Ok(Event::Message(envelope)) if !matches!(envelope.message, Message::Heartbeat(_)) => {
                    if let Message::TrustUpdateResult(result) = &envelope.message {
                        if minor >= 17 && envelope.node == id && envelope.refusal().is_none() {
                            if let Ok(guard) = shared.lock() {
                                let current = guard.7.get(&id)
                                    .is_some_and(|entry| entry.sender.same_channel(&sender));
                                if current {
                                    if let Ok(node) = guard.0.get_node(&id) {
                                        if let Ok(state) = trust.lock() {
                                            state.handle_result(&guard.0, &node, result, cert_clock().0);
                                        }
                                    }
                                }
                            }
                            #[cfg(unix)]
                            renewal_issuer.cert_expiry_wake.notify_one();
                        }
                        continue;
                    }
                    if matches!(envelope.message, Message::CertRenew(_)) {
                        let current = envelope.node == id && shared.lock().is_ok_and(|guard| guard.7.get(&id).is_some_and(|entry| entry.sender.same_channel(&sender)));
                        if !current { continue; }
                        if renewal.is_some() {
                            if priority_sender.try_send(super::cert_renew::busy(minor, &envelope.id)).is_err() { break "renewal reply delivery failed"; }
                        } else {
                            let request_id = envelope.id.clone(); let issuer = renewal_issuer.clone(); let peer = renewal_peer.clone();
                            let at = cert_clock().0;
                            renewal = Some((request_id, tokio::task::spawn_blocking(move || super::cert_renew::handle(&issuer, &peer, minor, &envelope, at))));
                        }
                        continue;
                    }
                    if matches!(envelope.message, Message::FileAccept(_) | Message::FileAck(_) | Message::FileResult(_) | Message::FileReject(_)) && envelope.node == id {
                        let pending = shared.lock().ok().and_then(|mut guard| {
                            let entry = guard.7.get_mut(&id)?;
                            if !entry.sender.same_channel(&sender) { return None; }
                            entry.file_replies.remove(envelope.r#ref.as_ref()?)
                        });
                        if let Some(pending) = pending { let _ = pending.send(envelope); continue; }
                    }
                    #[cfg(unix)]
                    if matches!(envelope.message, Message::ControlDesktopList(_)) {
                        let snapshot = desktop.lock().map(|state| state.snapshot());
                        let message = match snapshot {
                            Ok(snapshot) => Message::ControlDesktopChanged(snapshot),
                            Err(_) => Message::Error(nova_proto::ErrorPayload { code: nova_proto::ErrorCode::Internal, message: "desktop state unavailable".into(), r#ref: Some(envelope.id.clone()) }),
                        };
                        let reply = Envelope::new("desktop-list", "core", Some(envelope.id), message);
                        if priority_sender.try_send(reply).is_err() { break "desktop list delivery failed"; }
                        continue;
                    }
                    #[cfg(unix)]
                    if matches!(envelope.message, Message::ControlDesktopAnswer(_) | Message::ControlDesktopStop(_) | Message::ControlDesktopDequeue(_)) {
                        let actor = format!("control:{id}");
                        let result = match &envelope.message {
                            Message::ControlDesktopAnswer(answer) => super::operator::desktop_answer(&serde_json::json!({"id":envelope.id,"actor":actor,"request_id":answer.request_id,"accept":answer.accept}), &shared, &desktop),
                            Message::ControlDesktopDequeue(entry) => super::desktop_ops::desktop_dequeue(&serde_json::json!({"id":envelope.id,"actor":actor,"queue_id":entry.queue_id}), &shared, &desktop),
                            Message::ControlDesktopStop(stop) => super::operator::desktop_stop(&serde_json::json!({"id":envelope.id,"actor":actor,"node":stop.node}), &shared, &desktop, &shutdown),
                            _ => unreachable!(),
                        };
                        let message = if result["ok"] == true {
                            match desktop.lock() {
                                Ok(state) => Message::ControlDesktopChanged(state.snapshot()),
                                Err(_) => Message::Error(nova_proto::ErrorPayload { code: nova_proto::ErrorCode::Internal, message: "desktop state unavailable".into(), r#ref: Some(envelope.id.clone()) }),
                            }
                        } else {
                            let code = match result["error"]["code"].as_str() { Some("no_request") => nova_proto::ErrorCode::NotFound, Some("invalid") => nova_proto::ErrorCode::Invalid, _ => nova_proto::ErrorCode::Internal };
                            Message::Error(nova_proto::ErrorPayload { code, message: result["error"]["message"].as_str().unwrap_or("desktop operation failed").into(), r#ref: Some(envelope.id.clone()) })
                        };
                        let reply = Envelope::new("desktop-result", "core", Some(envelope.id), message);
                        if priority_sender.try_send(reply).is_err() { break "desktop reply delivery failed"; }
                        continue;
                    }
                    if let Message::ControlAttentionAnswer(answer) = &envelope.message {
                        if authorize(&id, envelope.message.type_name()) && envelope.refusal().is_none() {
                            let permitted = shared.lock().map_err(|_| crate::services::ServiceError { code: "internal".into(), message: "store unavailable".into() }).and_then(|guard| crate::services::approvals::refuse_unless_approver(&guard.0, &id));
                            if let Err(error) = permitted {
                                let message = Message::Error(nova_proto::ErrorPayload { code: serde_json::from_value(serde_json::Value::String(error.code)).unwrap_or(nova_proto::ErrorCode::Internal), message: error.message, r#ref: Some(envelope.id.clone()) });
                                let reply = Envelope::new("attention-result", "core", Some(envelope.id), message);
                                if priority_sender.try_send(reply).is_err() { break "attention reply delivery failed"; }
                                continue;
                            }
                            let actor = crate::services::Actor::Control(id.clone());
                            let result = secret_attention_answer(
                                &shared, &state_dir, &turns, &actor, answer.attention_id,
                                &answer.value, minor)
                                .or_else(|| skill_attention_answer(&shared, &state_dir, &turns, &actor, answer.attention_id, &answer.value, minor))
                                .or_else(|| schedule_attention_answer(&shared, &schedule_wake,
                                    &actor, answer.attention_id, &answer.value))
                                .or_else(|| action_attention_answer(&shared, &state_dir,
                                    &http_requests, &schedule_wake, &actor, answer.attention_id,
                                    &answer.value));
                            if let Some(result) = result {
                                let message = match result {
                                    Ok(()) => Message::ControlAttentionAnswerResult(nova_proto::SessionAnswerResult { ok: true }),
                                    Err(error) => Message::Error(nova_proto::ErrorPayload { code: serde_json::from_value(serde_json::Value::String(error.code)).unwrap_or(nova_proto::ErrorCode::Internal), message: error.message, r#ref: Some(envelope.id.clone()) }),
                                };
                                let reply = Envelope::new("attention-result", "core", Some(envelope.id), message);
                                if priority_sender.try_send(reply).is_err() { break "attention reply delivery failed"; }
                                continue;
                            }
                        }
                    }
                    #[cfg(unix)]
                    if let Message::ControlAttentionAnswer(answer) = &envelope.message {
                        if authorize(&id, envelope.message.type_name()) && envelope.refusal().is_none() {
                            let actor = crate::services::Actor::Control(id.clone());
                            if let Some(result) = super::operator::desktop_attention_answer(&shared, &desktop, &actor, answer.attention_id, &answer.value) {
                                let message = match result {
                                    Ok(()) => Message::ControlAttentionAnswerResult(nova_proto::SessionAnswerResult { ok: true }),
                                    Err(error) => Message::Error(nova_proto::ErrorPayload { code: serde_json::from_value(serde_json::Value::String(error.code)).unwrap_or(nova_proto::ErrorCode::Internal), message: error.message, r#ref: Some(envelope.id.clone()) }),
                                };
                                let reply = Envelope::new("attention-result", "core", Some(envelope.id), message);
                                if priority_sender.try_send(reply).is_err() { break "attention reply delivery failed"; }
                                continue;
                            }
                        }
                    }
                    if minor < nova_proto::SKILLS_MINOR && matches!(&envelope.message, Message::ControlSkillsGet(_) | Message::ControlSkillSet(_) | Message::ControlSkillDelete(_)) {
                        let request_id = envelope.id;
                        let reply = Envelope::new("skills-unsupported", "core", Some(request_id.clone()), Message::Error(nova_proto::ErrorPayload { code: nova_proto::ErrorCode::Unsupported, message: "unsupported control operation".into(), r#ref: Some(request_id) }));
                        if priority_sender.try_send(reply).is_err() { break "skills reply delivery failed"; }
                        continue;
                    }
                    if minor < nova_proto::VOICE_TARGETS_MINOR && matches!(&envelope.message, Message::ControlVoiceDevicesGet(_) | Message::ControlVoiceGroupPut(_) | Message::ControlVoiceGroupDelete(_)) {
                        let request_id = envelope.id;
                        let reply = Envelope::new("voice-targets-unsupported", "core", Some(request_id.clone()), Message::Error(nova_proto::ErrorPayload { code: nova_proto::ErrorCode::Unsupported, message: "unsupported control operation".into(), r#ref: Some(request_id) }));
                        if priority_sender.try_send(reply).is_err() { break "voice targets reply delivery failed"; }
                        continue;
                    }
                    if minor < nova_proto::TIME_ZONE_MINOR && matches!(&envelope.message, Message::ControlTimeZoneGet(_) | Message::ControlTimeZoneSet(_)) {
                        let request_id = envelope.id;
                        let reply = Envelope::new("timezone-unsupported", "core", Some(request_id.clone()), Message::Error(nova_proto::ErrorPayload { code: nova_proto::ErrorCode::Unsupported, message: "unsupported control operation".into(), r#ref: Some(request_id) }));
                        if priority_sender.try_send(reply).is_err() { break "timezone reply delivery failed"; }
                        continue;
                    }
                    if minor < nova_proto::LOCATION_MINOR && matches!(&envelope.message, Message::ControlLocationGet(_) | Message::ControlLocationSet(_)) {
                        let request_id = envelope.id;
                        let reply = Envelope::new("location-unsupported", "core", Some(request_id.clone()), Message::Error(nova_proto::ErrorPayload { code: nova_proto::ErrorCode::Unsupported, message: "unsupported control operation".into(), r#ref: Some(request_id) }));
                        if priority_sender.try_send(reply).is_err() { break "location reply delivery failed"; }
                        continue;
                    }
                    if let Message::ControlPresence(presence) = &envelope.message {
                        if envelope.refusal().is_none() {
                            let tx = shared.lock().unwrap_or_else(|e| e.into_inner()).9.clone();
                            send_presence(&tx, presence.active);
                        }
                        continue;
                    }
                    if let Message::ControlTextCancel(cancel) = &envelope.message {
                        if envelope.refusal().is_none() {
                            turns.cancel(conn, (!cancel.r#ref.is_empty()).then_some(cancel.r#ref.as_str()), cancel.turn_id);
                        }
                        continue;
                    }
                    if minor >= nova_proto::VOICE_MINOR && authorize(&id, envelope.message.type_name()) {
                        if let Message::ControlVoiceSet(set) = &envelope.message {
                            // nova-link answers refused envelopes before they reach this handler.
                            let error = if set.speak && !voice_caps_ok { Some((nova_proto::ErrorCode::Unsupported, "audio_out pcm16 16 kHz required")) } else { None };
                            if let Some((code, message)) = error {
                                let request_id = envelope.id.clone();
                                let reply = Envelope::new(format!("voice-set-{request_id}"), "core", Some(request_id.clone()), Message::Error(nova_proto::ErrorPayload { code, message: message.into(), r#ref: Some(request_id) }));
                                if let Err(error) = priority_sender.try_send(reply) { eprintln!("control {id}: warning: voice set advisory dropped: {error}"); }
                            } else {
                                voice_out = set.speak;
                                schedule_voice_enabled.store(voice_out, std::sync::atomic::Ordering::SeqCst);
                                if voice_out { crate::services::terminal_notices::voice_enabled(); }
                                if !voice_out {
                                    yield_unstarted_notice!();
                                    speak_queue.clear();
                                    if let Some((sid, task)) = speak_active.take() {
                                        eprintln!("speak {sid}: chunk {}: voice disabled", speak_chunk.load(std::sync::atomic::Ordering::Relaxed));
                                        task.abort();
                                        if !queue_speak_end(&priority_sender, &mut pending_speak_end, sid, "cancelled") { break "speak end delivery failed"; }
                                    }
                                }
                            }
                            continue;
                        }
                        if let Message::ControlSpeakCancel(cancel) = &envelope.message {
                            let request_id = envelope.id.clone();
                            let error = if let Some(code) = envelope.refusal() { Some(code) } else if speak_active.as_ref().is_none_or(|(sid, _)| *sid != cancel.stream_id) { Some(nova_proto::ErrorCode::NotFound) } else { None };
                            if let Some(code) = error {
                                let reply = Envelope::new(format!("speak-cancel-{request_id}"), "core", Some(request_id.clone()), Message::Error(nova_proto::ErrorPayload { code, message: "stream not found".into(), r#ref: Some(request_id) }));
                                if priority_sender.try_send(reply).is_err() { break "speak cancel delivery failed"; }
                            } else {
                                speak_queue.clear();
                                let (sid, task) = speak_active.take().unwrap(); eprintln!("speak {sid}: chunk {}: client cancelled", speak_chunk.load(std::sync::atomic::Ordering::Relaxed)); task.abort();
                                if !queue_speak_end(&priority_sender, &mut pending_speak_end, sid, "cancelled") { break "speak end delivery failed"; }
                            }
                            continue;
                        }
                        if let Message::ControlSpeakDone(done) = &envelope.message {
                            if envelope.refusal().is_none() && speak_active.as_ref().is_some_and(|(sid, _)| *sid == done.stream_id) { let (sid, task) = speak_active.take().unwrap(); eprintln!("speak {sid}: chunk {}: client signalled done before stream end", speak_chunk.load(std::sync::atomic::Ordering::Relaxed)); task.abort(); }
                            continue;
                        }
                        if let Message::ControlListenStart(start) = &envelope.message {
                            let result = if envelope.refusal().is_some() {
                                Err(nova_proto::ControlListenRejectReason::Unsupported)
                            } else if pending_start.is_some() {
                                Err(nova_proto::ControlListenRejectReason::Busy)
                            } else if voice_task.is_some() {
                                if let Some((stream_id, started)) = transcription {
                                    eprintln!("control {id}: stream {stream_id} busy: transcription in flight, elapsed {:?}", started.elapsed());
                                }
                                Err(nova_proto::ControlListenRejectReason::Busy)
                            } else {
                                voice.start(envelope.id.clone(), start, std::time::Instant::now())
                            };
                            match result {
                                Ok((stream_id, max_secs)) => {
                                    wake_stream = (start.wake && minor >= nova_proto::WAKE_CHECK_MINOR).then_some(stream_id);
                                    speak_queue.clear();
                                    if let Some((sid, task)) = speak_active.take() { eprintln!("speak {sid}: chunk {}: superseded by listen start", speak_chunk.load(std::sync::atomic::Ordering::Relaxed)); task.abort(); if !queue_speak_end(&priority_sender, &mut pending_speak_end, sid, "superseded") { break "speak end delivery failed"; } }
                                    let speech = speech.clone();
                                    let delay = *stt_probe_delay.lock().unwrap_or_else(|e| e.into_inner());
                                    probe = Some(tokio::spawn(async move {
                                        let result = matches!(tokio::time::timeout(Duration::from_millis(500), speech.stt.health()).await, Ok(Ok(())));
                                        tokio::time::sleep(delay).await;
                                        result
                                    }));
                                    pending_start = Some((envelope.id, stream_id, max_secs, None));
                                },
                                Err(reason) => {
                                    let reply = Envelope::new(format!("listen-{}", envelope.id), "core", Some(envelope.id), Message::ControlListenReject(nova_proto::ControlListenReject { reason }));
                                    if !matches!(tokio::time::timeout(heartbeat_send_timeout, session.send(&reply)).await, Ok(Ok(()))) { break "listen reply delivery failed"; }
                                },
                            }
                            continue;
                        }
                        if let Message::ControlListenCancel(cancel) = &envelope.message {
                            if envelope.refusal().is_none() {
                                if let Some((_, stream_id, _, pending_cancel)) = &mut pending_start {
                                    if cancel.stream_id == *stream_id && pending_cancel.is_none() {
                                        *pending_cancel = Some(envelope.id);
                                        continue;
                                    }
                                    if cancel.stream_id == *stream_id && pending_cancel.is_some() {
                                        let request_id = envelope.id;
                                        let reply = Envelope::new(format!("listen-cancel-{request_id}"), "core", Some(request_id.clone()), Message::Error(nova_proto::ErrorPayload { code: nova_proto::ErrorCode::NotFound, message: "stream not found".into(), r#ref: Some(request_id) }));
                                        if priority_sender.try_send(reply).is_err() { break "listen cancel delivery failed"; }
                                        continue;
                                    }
                                }
                            }
                            let error = if let Some(code) = envelope.refusal() {
                                Some((code, "invalid cancel envelope"))
                            } else if cancel.stream_id == 0 {
                                Some((nova_proto::ErrorCode::Invalid, "invalid stream id"))
                            } else if let Some(samples) = voice.cancel_bytes(cancel.stream_id) {
                                if wake_stream == Some(cancel.stream_id) {
                                    log_wake!(id, cancel.stream_id,
                                        crate::services::wake_phrase::WakeAudio::Bytes(samples),
                                        crate::services::wake_phrase::WakeOutcome::CancelledByDevice,
                                        None);
                                }
                                None
                            } else {
                                Some((nova_proto::ErrorCode::NotFound, "stream not found"))
                            };
                            let request_id = envelope.id;
                            let message = if let Some((code, message)) = error {
                                Message::Error(nova_proto::ErrorPayload { code, message: message.into(), r#ref: Some(request_id.clone()) })
                            } else {
                                wake_stream = None;
                                eprintln!("control {id}: stream {} end cancelled, dropped {}", cancel.stream_id, voice.dropped());
                                Message::ControlListenEnd(nova_proto::ControlListenEnd { stream_id: cancel.stream_id, reason: nova_proto::ControlListenEndReason::Cancelled })
                            };
                            let reply = Envelope::new(format!("listen-cancel-{request_id}"), "core", Some(request_id), message);
                            if priority_sender.try_send(reply).is_err() { break "listen cancel delivery failed"; }
                            continue;
                        }
                    }
                    if turns.contains(conn, &envelope.id) || in_flight.lock().unwrap_or_else(|e| e.into_inner()).contains(&envelope.id) {
                        let request_id = envelope.id;
                        let error = Envelope::new(format!("duplicate-{request_id}"), "core", Some(request_id.clone()), Message::Error(nova_proto::ErrorPayload { code: nova_proto::ErrorCode::Invalid, message: "duplicate in-flight request id".into(), r#ref: Some(request_id) }));
                        if priority_sender.try_send(error).is_err() { break "duplicate reply delivery failed"; }
                        continue;
                    }
                    if let Some(result) = control_schedule(&shared, &schedule_wake, &id, &envelope.message) {
                        let reply = Envelope::new("schedule-result", "core", Some(envelope.id), Message::ControlScheduleResult(result));
                        if priority_sender.try_send(reply).is_err() { break "schedule reply delivery failed"; }
                        continue;
                    }
                    if let Message::ControlTextInput(input) = &envelope.message {
                        if authorize(&id, envelope.message.type_name()) && envelope.refusal().is_none() {
                            if let Err(error) = turns.enqueue(conn, envelope.id.clone(), input.clone(), id.clone(), sender.clone(), minor) {
                                let request_id = envelope.id;
                                let code = if error.code == "invalid" { nova_proto::ErrorCode::Invalid } else { nova_proto::ErrorCode::Busy };
                                let prefix = if code == nova_proto::ErrorCode::Busy { "busy" } else { "error" };
                                let reply = Envelope::new(format!("{prefix}-{request_id}"), "core", Some(request_id.clone()), Message::Error(nova_proto::ErrorPayload { code, message: error.message, r#ref: Some(request_id) }));
                                if priority_sender.try_send(reply).is_err() { break "busy reply delivery failed"; }
                            } else {
                                speak_queue.clear();
                                if let Some((sid, task)) = speak_active.take() { eprintln!("speak {sid}: chunk {}: superseded by text input", speak_chunk.load(std::sync::atomic::Ordering::Relaxed)); task.abort(); if !queue_speak_end(&priority_sender, &mut pending_speak_end, sid, "superseded") { break "speak end delivery failed"; } }
                            }
                            continue;
                        }
                    }
                    let op = match &envelope.message {
                        Message::ControlBrainNew(_) => Some(crate::services::turns::OpKind::New),
                        Message::ControlBrainSwitch(switch) => Some(crate::services::turns::OpKind::Switch { id: switch.id.clone() }),
                        _ => None,
                    };
                    if let Some(kind) = op {
                        if authorize(&id, envelope.message.type_name()) && envelope.refusal().is_none() {
                            let request_id = envelope.id.clone();
                            let is_new = matches!(kind, crate::services::turns::OpKind::New);
                            let (tx, rx) = tokio::sync::oneshot::channel();
                            let job = crate::services::turns::OpJob { conn, request_id: request_id.clone(), actor_id: id.clone(), kind, reply: tx };
                            if let Err(error) = turns.enqueue_op(job) {
                                let code = if error.code == "invalid" { nova_proto::ErrorCode::Invalid } else { nova_proto::ErrorCode::Busy };
                                let reply = Envelope::new(format!("error-{request_id}"), "core", Some(request_id.clone()), Message::Error(nova_proto::ErrorPayload { code, message: error.message, r#ref: Some(request_id) }));
                                if priority_sender.try_send(reply).is_err() { break "operation reply delivery failed"; }
                            } else {
                                let shared = shared.clone();
                                let sender = sender.clone();
                                let actor = id.clone();
                                in_flight.lock().unwrap_or_else(|e| e.into_inner()).insert(request_id.clone());
                                let guard = InFlightGuard { ids: in_flight.clone(), id: request_id.clone() };
                                requests.spawn(async move {
                                    let result = rx.await.unwrap_or_else(|_| Err(crate::services::ServiceError { code: "internal".into(), message: "conversation operation interrupted".into() }));
                                    if let Ok(value) = &result { broadcast_conversation(&shared, &actor, value, is_new); }
                                    let message = result.map(|result| Message::ControlBrainResult(nova_proto::ControlBrainResult { result })).unwrap_or_else(|error| {
                                        let code = serde_json::from_value(serde_json::Value::String(error.code)).unwrap_or(nova_proto::ErrorCode::Internal);
                                        Message::Error(nova_proto::ErrorPayload { code, message: error.message, r#ref: Some(request_id.clone()) })
                                    });
                                    let reply = Envelope::new(format!("reply-{request_id}"), "core", Some(request_id), message);
                                    drop(guard);
                                    let _ = sender.send(reply).await;
                                });
                            }
                            continue;
                        }
                    }
                    let Ok(permit) = slots.clone().try_acquire_owned() else {
                        let request_id = envelope.id;
                        let error = Envelope::new(format!("busy-{request_id}"), "core", Some(request_id.clone()), Message::Error(nova_proto::ErrorPayload { code: nova_proto::ErrorCode::Busy, message: "too many in-flight requests".into(), r#ref: Some(request_id) }));
                        if priority_sender.try_send(error).is_err() { break "busy reply delivery failed"; }
                        continue;
                    };
                    let shared = shared.clone();
                    let sender = sender.clone();
                    let id = id.clone();
                    let client = resolve_brain(&brain);
                    let status = *brain.status.borrow();
                    let fallback = brain.fallback.clone();
                    let turns = turns.clone();
                    let request_id = envelope.id.clone();
                    in_flight.lock().unwrap_or_else(|e| e.into_inner()).insert(request_id.clone());
                    let guard = InFlightGuard { ids: in_flight.clone(), id: request_id.clone() };
                    let cancelled = connection_closed.subscribe();
                    let model_set = matches!(&envelope.message, Message::ControlBrainModelSet(_));
                    let transaction_permit = if model_set { brain.model_transactions.clone().try_acquire_owned().ok() } else { None };
                    let model_panic = brain.model_panic.clone();
                    let email_dir = state_dir.clone();
                    let schedule_wake = schedule_wake.clone();
                    if model_set && transaction_permit.is_none() {
                        let error = Envelope::new(format!("busy-{request_id}"), "core", Some(request_id.clone()), Message::Error(nova_proto::ErrorPayload { code: nova_proto::ErrorCode::Busy, message: "too many model transactions".into(), r#ref: Some(request_id) }));
                        drop(guard);
                        if priority_sender.try_send(error).is_err() { break "busy reply delivery failed"; }
                        continue;
                    }
                    let file_slots = slots.clone();
                    let session_resolution_slots = session_resolution_slots.clone();
                    requests.spawn(async move {
                        if is_file_request(&envelope.message) {
                            let mut permit = Some(permit);
                            let reply_id = request_id.clone();
                            let mut message = envelope.message;
                            let sender_party = nova_proto::FileParty { kind:nova_proto::FilePartyKind::Control, id:Some(id.clone()) };
                            let resolution = if let Message::FileOffer(offer) = &mut message {
                                if let Some(session) = offer.session.as_deref() {
                                    if offer.from != sender_party || offer.to.kind != nova_proto::FilePartyKind::Node || !nova_proto::valid_file_party(&offer.to) || !nova_proto::valid_file_session(session) || offer.note.as_deref().is_some_and(|n| !nova_proto::valid_file_note(n)) {
                                        Err(crate::services::ServiceError { code:"invalid".into(), message:"Metadatos de archivo inválidos".into() })
                                    } else {
                                        drop(permit.take());
                                        let result = match session_resolution_slots.acquire_owned().await {
                                            Ok(_resolution_permit) => super::file_ops::session_destination(&shared, &crate::services::Actor::Control(id.clone()), offer.to.id.as_deref().unwrap_or(""), session).await.map(|path| offer.path = Some(path)),
                                            Err(_) => Err(crate::services::ServiceError { code:"busy".into(), message:"too many in-flight requests".into() }),
                                        };
                                        match file_slots.acquire_owned().await {
                                            Ok(slot) => { permit = Some(slot); result },
                                            Err(_) => Err(crate::services::ServiceError { code:"busy".into(), message:"too many in-flight requests".into() }),
                                        }
                                    }
                                } else { Ok(()) }
                            } else { Ok(()) };
                            if let Err(error) = resolution {
                                let transfer_id = match &message { Message::FileOffer(offer) => offer.transfer_id.clone(), _ => unreachable!() };
                                let code = if matches!(error.code.as_str(), "offline" | "timeout" | "unavailable" | "busy") { "busy" } else { "invalid" };
                                let reply = Envelope::new("file-result", "core", Some(request_id), Message::FileReject(nova_proto::FileReject { transfer_id, code:code.into(), message:error.message }));
                                drop(guard); drop(permit);
                                let _ = sender.send(reply).await;
                                return;
                            }
                            let result = tokio::task::spawn_blocking(move || file_request(&shared, &email_dir, sender_party, &message)).await;
                            let message = result.unwrap_or_else(|_| Message::Error(nova_proto::ErrorPayload { code:nova_proto::ErrorCode::Internal, message:"Operación de archivo interrumpida".into(), r#ref:Some(reply_id) }));
                            let reply = Envelope::new("file-result", "core", Some(request_id), message);
                            drop(guard); drop(permit);
                            let _ = sender.send(reply).await;
                            return;
                        }
                        if let Message::ControlFilesAttachmentRead(request) = &envelope.message {
                            let request = request.clone();
                            let result = tokio::task::spawn_blocking(move || super::attachment_read::read(&email_dir, &request)).await.unwrap_or_else(|_| super::attachment_read::unavailable());
                            let reply = Envelope::new("attachment-read-result", "core", Some(request_id), Message::ControlFilesAttachmentResult(result));
                            drop(guard); drop(permit);
                            let _ = sender.send(reply).await;
                            return;
                        }
                        if matches!(&envelope.message, Message::ControlFilesTargets(_)) {
                            let message = if let Some(code) = envelope.refusal() {
                                Message::Error(nova_proto::ErrorPayload { code, message:"Solicitud inválida".into(), r#ref:Some(request_id.clone()) })
                            } else {
                                match super::file_targets::targets(&shared, &id) {
                                    Ok(result) => Message::ControlFilesTargetsResult(result),
                                    Err(_) => Message::Error(nova_proto::ErrorPayload { code:nova_proto::ErrorCode::Internal, message:"No se pudieron leer los destinos".into(), r#ref:Some(request_id.clone()) }),
                                }
                            };
                            let reply = Envelope::new("files-targets-result", "core", Some(request_id), message);
                            drop(guard); drop(permit);
                            let _ = sender.send(reply).await;
                            return;
                        }
                        if matches!(&envelope.message, Message::ControlSecretList(_) | Message::ControlSecretUpsert(_) | Message::ControlSecretDelete(_)) {
                            let message = if minor >= nova_proto::SECRETS_MINOR {
                                let result = tokio::task::spawn_blocking(move || control_secret(&shared, &email_dir, &id, &envelope.message, &turns)).await.unwrap_or_else(|_| nova_proto::ControlSecretResult { ok:false, secrets:None, secret:None, error:Some(nova_proto::ScheduleError { code:"internal".into(), message:"Operación de secretos fallida".into() }) });
                                Message::ControlSecretResult(result)
                            } else {
                                Message::Error(nova_proto::ErrorPayload { code:nova_proto::ErrorCode::Unsupported, message:"Los secretos requieren la versión 13".into(), r#ref:Some(request_id.clone()) })
                            };
                            let reply = Envelope::new("secret-result", "core", Some(request_id), message);
                            drop(guard); drop(permit);
                            let _ = sender.send(reply).await;
                            return;
                        }
                        if matches!(&envelope.message, Message::ControlMcpList(_) | Message::ControlMcpUpsert(_) | Message::ControlMcpDelete(_) | Message::ControlMcpTest(_)) {
                            let handle = tokio::runtime::Handle::current();
                            let result = tokio::task::spawn_blocking(move || control_mcp(&shared, &email_dir, &id, &envelope.message, &handle, &turns)).await.unwrap_or_else(|_| nova_proto::ControlMcpResult { ok:false, servers:None, server:None, tools:None, error:Some(nova_proto::ScheduleError { code:"internal".into(), message:"Operación MCP fallida".into() }) });
                            let reply = Envelope::new("mcp-result", "core", Some(request_id), Message::ControlMcpResult(result));
                            drop(guard);
                            drop(permit);
                            let _ = sender.send(reply).await;
                            return;
                        }
                        if matches!(&envelope.message, Message::ControlEmailAccounts(_) | Message::ControlEmailUpsert(_) | Message::ControlEmailDelete(_) | Message::ControlEmailTest(_)) {
                            let handle = tokio::runtime::Handle::current();
                            let result = tokio::task::spawn_blocking(move || control_email(&shared, &email_dir, &id, &envelope.message, &handle)).await.unwrap_or_else(|_| nova_proto::ControlEmailResult { ok:false, accounts:None, account:None, test:None, error:Some(nova_proto::ScheduleError { code:"internal".into(), message:"Operación de correo fallida".into() }) });
                            let reply = Envelope::new("email-result", "core", Some(request_id), Message::ControlEmailResult(result));
                            drop(guard);
                            drop(permit);
                            let _ = sender.send(reply).await;
                            return;
                        }
                        if let Some(transaction_permit) = transaction_permit {
                            let error_shared = shared.clone();
                            let error_client = client.clone();
                            let monitor = tokio::spawn(async move {
                                let _transaction_permit = transaction_permit;
                                let operation = tokio::spawn(async move {
                                    if model_panic.swap(false, std::sync::atomic::Ordering::SeqCst) { panic!("injected model transaction panic"); }
                                    control_request(&shared, &email_dir, &id, envelope, client, status, fallback, &turns, &schedule_wake, cancelled, minor).await
                                });
                                let reply = match operation.await {
                                    Ok(reply) => reply,
                                    Err(error) => {
                                        eprintln!("brain model transaction failed: {error}");
                                        if let Some(client) = error_client {
                                            if let Ok(state) = client.command(serde_json::json!({"type":"get_state"})).await {
                                                if let (Some(provider), Some(model), Some(level)) = (state["model"]["provider"].as_str(), state["model"]["id"].as_str(), state["thinkingLevel"].as_str()) {
                                                    let actual = nova_proto::ControlBrainModel { provider: provider.into(), model: model.into(), level: level.into() };
                                                    let event = Envelope::new("brain-model-changed", "core", None, Message::ControlBrainModelChanged(actual));
                                                    let guard = error_shared.lock().unwrap_or_else(|e| e.into_inner());
                                                    for control in guard.7.values().filter(|control| control.minor >= nova_proto::BRAIN_MODEL_MINOR) { let _ = control.sender.try_send(event.clone()); }
                                                }
                                            }
                                        }
                                        Envelope::new(format!("reply-{request_id}"), "core", Some(request_id.clone()), Message::Error(nova_proto::ErrorPayload { code: nova_proto::ErrorCode::Internal, message: "brain model transaction interrupted".into(), r#ref: Some(request_id) }))
                                    }
                                };
                                let _ = sender.send(reply).await;
                            });
                            let _ = monitor.await;
                        } else {
                            let reply = control_request(&shared, &email_dir, &id, envelope, client, status, fallback, &turns, &schedule_wake, cancelled, minor).await;
                            let _ = sender.send(reply).await;
                        }
                        drop(guard);
                        drop(permit);
                    });
                },
                Ok(Event::Frame(frame)) if minor >= nova_proto::VOICE_MINOR && frame.kind == nova_proto::FrameKind::Audio => {
                    use crate::services::voice::FrameOutcome;
                    match voice.frame(frame, std::time::Instant::now()) {
                        FrameOutcome::Buffered | FrameOutcome::Dropped => {},
                        FrameOutcome::TooManyBad => break "too many bad frames",
                        FrameOutcome::Limit { stream_id, request_id, samples } => {
                            eprintln!("control {id}: stream {stream_id} end limit, dropped {}", voice.dropped());
                            let reply = Envelope::new(format!("listen-end-{stream_id}"), "core", None, Message::ControlListenEnd(nova_proto::ControlListenEnd { stream_id, reason: nova_proto::ControlListenEndReason::Limit }));
                            if priority_sender.try_send(reply).is_err() { break "listen end delivery failed"; }
                            transcribe_voice!(stream_id, request_id, samples);
                        },
                        FrameOutcome::Done { stream_id, request_id, samples } => {
                            eprintln!("control {id}: stream {stream_id} end done, dropped {}", voice.dropped());
                            transcribe_voice!(stream_id, request_id, samples);
                        },
                    }
                },
                Ok(Event::Offline) | Err(_) => break "disconnect",
                _ => {},
            },
            reply = receiver.recv() => match reply {
                Some(reply) => {
                    if matches!(reply.message, Message::ControlQuietChanged(_)) {
                        notice_check = true;
                    }
                    if let Message::ControlTextReply(r) = &reply.message {
                        if let Some(turn_id) = r.turn_id {
                            use nova_proto::ControlTextReplyKind as Kind;
                            if voice_out && matches!(r.kind, Kind::Delta | Kind::Final)
                                && r.aborted != Some(true)
                                && r.text.as_ref().is_some_and(|text| !text.is_empty()) {
                                yield_unstarted_notice!();
                            }
                            match r.kind {
                                Kind::Delta if voice_out => if let Some(text) = r.text.as_ref().filter(|t| !t.is_empty()) {
                                    let entry = live_speech.entry(turn_id).or_insert_with(|| {
                                        eprintln!("control {id}: turn {turn_id}: first delta");
                                        let (tx, rx) = mpsc::unbounded_channel();
                                        if speak_queue.len() == 3 { speak_queue.pop_front(); eprintln!("control {id}: dropping oldest queued speech"); }
                                        speak_queue.push_back((turn_id, SpeechSource::Live(rx), None));
                                        (tx, String::new())
                                    });
                                    entry.1.push_str(text);
                                    let _ = entry.0.send(SpeechPart::Text(text.clone()));
                                },
                                Kind::Final => {
                                    if let Some((tx, accumulated)) = live_speech.remove(&turn_id) {
                                        if r.aborted != Some(true) {
                                            if let Some(suffix) = r.text.as_deref().unwrap_or("").strip_prefix(&accumulated) {
                                                if !suffix.is_empty() { let _ = tx.send(SpeechPart::Text(suffix.into())); }
                                            } else {
                                                eprintln!("control {id}: turn {turn_id}: dropped speech delta; announcing remaining text is in chat");
                                                let _ = tx.send(SpeechPart::Notice);
                                            }
                                        }
                                    } else if voice_out && r.aborted != Some(true) {
                                        if let Some(text) = r.text.as_ref().filter(|t| !t.is_empty()) {
                                            if speak_queue.len() == 3 { speak_queue.pop_front(); eprintln!("control {id}: dropping oldest queued speech"); }
                                            speak_queue.push_back((turn_id, text.clone().into(), None));
                                        }
                                    }
                                },
                                Kind::Error => { live_speech.remove(&turn_id); },
                                _ => {},
                            }
                        }
                    }
                    if !matches!(tokio::time::timeout(heartbeat_send_timeout, session.send(&reply)).await, Ok(Ok(()))) { break "delivery failed"; }
                },
                None => break "disconnected",
            },
            item = speak_rx.recv() => match item {
                Some(SpeakOut::Msg(sid, msg)) if speak_active.as_ref().is_some_and(|(active, _)| *active == sid) => {
                    if matches!(msg.message, Message::ControlSpeakEnd(_)) { speak_active = None; }
                    let started = matches!(msg.message, Message::ControlSpeakStart(_));
                    if started {
                        if let Some((active, keys)) = active_terminal_notice.as_ref() {
                            if *active == sid {
                                match notice_still_due(&shared, &id, keys) {
                                    Due::Speak => {},
                                    due => {
                                        let (_, keys) = active_terminal_notice.take().unwrap();
                                        if let Some((_, task)) = speak_active.take() { task.abort(); }
                                        if !matches!(due, Due::Gone) {
                                            pending_terminal_notice.get_or_insert_with(Vec::new)
                                                .extend(keys);
                                            if matches!(due, Due::Unavailable) {
                                                retry_notice!();
                                            } else {
                                                notice_check = false;
                                            }
                                        }
                                        continue;
                                    },
                                }
                            }
                        }
                    }
                    if !matches!(tokio::time::timeout(heartbeat_send_timeout, session.send(&msg)).await, Ok(Ok(()))) { eprintln!("speak {sid}: chunk {}: message delivery failed or timed out", speak_chunk.load(std::sync::atomic::Ordering::Relaxed)); break "speak delivery failed"; }
                    if started && active_terminal_notice.as_ref()
                        .is_some_and(|(active, _)| *active == sid) {
                        let (_, keys) = active_terminal_notice.take().unwrap();
                        notice_failures = 0;
                        notice_retry_at = None;
                        spoken_terminal_notices.extend(keys.iter().cloned());
                        crate::services::terminal_notices::started(&shared, &id, conn, &keys);
                    }
                },
                Some(SpeakOut::Frame(frame)) if speak_active.as_ref().is_some_and(|(active, _)| *active == frame.stream_id) => if !matches!(tokio::time::timeout(heartbeat_send_timeout, session.send_frame(&frame)).await, Ok(Ok(()))) { eprintln!("speak {}: chunk {}: frame delivery failed or timed out", frame.stream_id, speak_chunk.load(std::sync::atomic::Ordering::Relaxed)); break "speak frame delivery failed"; },
                Some(SpeakOut::Done(sid)) if speak_active.as_ref().is_some_and(|(active, _)| *active == sid) => { speak_active = None; },
                _ => {},
            },
            Some(_) = requests.join_next(), if !requests.is_empty() => {},
        }
    };
    if matches!(reason, "shutdown" | "replaced") && !spoken_terminal_notices.is_empty() {
        crate::services::terminal_notices::persist_started(&shared, &id, &spoken_terminal_notices);
    }
    if let Some(stream_id) = voice.active_stream() {
        eprintln!("control {id}: stream {stream_id} end {reason}, dropped {}", voice.dropped());
    }
    voice.clear();
    if let Some(task) = probe { task.abort(); }
    if let Some(task) = voice_task { task.abort(); let _ = task.await; }
    if let Some((sid, task)) = speak_active { eprintln!("speak {sid}: chunk {}: connection ended: {reason}", speak_chunk.load(std::sync::atomic::Ordering::Relaxed)); task.abort(); let _ = task.await; }
    turns.disconnect(conn);
    connection_closed.send_replace(true);
    receiver.close();
    while tokio::time::timeout(heartbeat_send_timeout, requests.join_next())
        .await
        .is_ok_and(|result| result.is_some())
    {}
    requests.abort_all();
    while requests.join_next().await.is_some() {}
    if let Ok(mut guard) = shared.lock() {
        if guard
            .7
            .get(&id)
            .is_some_and(|entry| entry.sender.same_channel(&sender))
        {
            guard.7.remove(&id);
            if let Err(error) = Runtime::new(&guard.0).node_offline(&id, reason, cert_clock().0) {
                eprintln!("control {id}: offline: {error}");
            }
        }
    }
}

async fn control_chat(
    shared: &Shared,
    state_dir: &std::path::Path,
    id: &str,
    request_id: &str,
    input: &nova_proto::ControlTextInput,
    spoken: bool,
    client: Option<crate::brain::client::BrainClient>,
    status: crate::brain::supervisor::BrainStatus,
    sender: &crate::services::turns::TurnSender,
    turn_id: u64,
    mut cancel: watch::Receiver<bool>,
) {
    use crate::services::{
        brain::{self, BrainEvent},
        Actor,
    };
    use nova_proto::{ControlTextReply, ControlTextReplyKind};
    let (events, mut rx) = mpsc::unbounded_channel();
    let (cancel_tx, cancel_rx) = tokio::sync::oneshot::channel();
    let mut cancel_tx = Some(cancel_tx);
    let actor = Actor::Control(id.into());
    let send = |kind, text, tool, aborted, code, message| {
        Envelope::new(
            format!("reply-{request_id}"),
            "core",
            Some(request_id.to_string()),
            Message::ControlTextReply(ControlTextReply {
                r#ref: request_id.into(),
                turn_id: Some(turn_id),
                kind,
                text,
                tool,
                aborted,
                code,
                message,
            }),
        )
    };
    let mut message = input.text.clone();
    let mut images = Vec::new();
    if !input.attachments.is_empty() {
        // TurnSender::send enqueues synchronously (services/turns.rs:116).
        let invalid = || { if let Err(e) = sender.send(send(ControlTextReplyKind::Error, None, None, None, Some("invalid".into()), Some("Adjunto no válido".into()))) { eprintln!("control: no se pudo enviar el rechazo del adjunto: {e:?}"); } };
        let valid = shared.lock().ok().is_some_and(|guard| {
            let files = crate::services::file_store::FileStore::new(&guard.0, state_dir);
            let mut ids = std::collections::HashSet::new();
            input.attachments.iter().all(|attachment| ids.insert(attachment) && files.get(attachment).is_ok_and(|t| t.state == "received" && t.offer.to.kind == nova_proto::FilePartyKind::Core && t.offer.from.kind == nova_proto::FilePartyKind::Control && t.offer.from.id.as_deref() == Some(id)))
        });
        if !valid { invalid(); return; }
        let Some(brain_client) = client.as_ref() else { invalid(); return; };
        let state = match brain_client.command(serde_json::json!({"type":"get_state"})).await { Ok(state) => state, Err(_) => { invalid(); return; } };
        let conversation = state["sessionId"].as_str().filter(|s| !s.is_empty()).unwrap_or("inbox");
        let attachments = shared.lock().ok().and_then(|guard| {
            let files = crate::services::file_store::FileStore::new(&guard.0, state_dir);
            input.attachments.iter().map(|attachment| files.take_attachment(attachment, id, conversation, &state_dir.join("brain/root/work"))).collect::<Result<Vec<_>,_>>().ok()
        });
        let Some(attachments) = attachments else { invalid(); return; };
        let mut descriptions = Vec::new();
        for attachment in attachments {
            descriptions.push(format!("{} ({}, {})", attachment.rel_path, attachment.mime, attachment.size));
            if images.len() < 4 { if let Some(data) = attachment.image_b64 { images.push((attachment.mime, data)); } }
        }
        message.push_str(&format!("\n\n[Adjuntos: {}]",descriptions.join(", ")));
    }
    let ask = brain::ask_with_images(shared, client, status, &actor, &message, images, spoken, input.timeout_secs, events, cancel_rx);
    tokio::pin!(ask);
    if *cancel.borrow() { let _ = cancel_tx.take().unwrap().send(()); }
    let result = loop {
        tokio::select! {
            biased;
            _ = cancel.changed(), if cancel_tx.is_some() => { let _ = cancel_tx.take().unwrap().send(()); },
            Some(event) = rx.recv(), if cancel_tx.is_some() => {
                let (kind, text, tool) = match event {
                    BrainEvent::Tool { name } => (ControlTextReplyKind::Tool, None, Some(name)),
                    BrainEvent::Text { delta } => (ControlTextReplyKind::Delta, Some(delta), None),
                };
                let _ = sender.send(send(kind, text, tool, None, None, None));
            },
            result = &mut ask => break result,
        }
    };
    while let Ok(event) = rx.try_recv() {
        let (kind, text, tool) = match event {
            BrainEvent::Tool { name } => (ControlTextReplyKind::Tool, None, Some(name)),
            BrainEvent::Text { delta } => (ControlTextReplyKind::Delta, Some(delta), None),
        };
        let _ = sender.send(send(kind, text, tool, None, None, None));
    }
    let reply = match result {
        Ok(answer) => send(
            ControlTextReplyKind::Final,
            Some(answer.text),
            None,
            Some(answer.aborted),
            None,
            None,
        ),
        Err(error) => send(
            ControlTextReplyKind::Error,
            None,
            None,
            None,
            Some(error.code),
            Some(error.message),
        ),
    };
    let _ = sender.send(reply);
}

async fn control_request(shared: &Shared, state_dir: &std::path::Path, id: &str, request: Envelope, client: Option<crate::brain::client::BrainClient>, status: crate::brain::supervisor::BrainStatus, fallback: watch::Sender<Option<(String, String)>>, turns: &crate::services::turns::TurnHub, schedule_wake: &Arc<Notify>, mut cancelled: watch::Receiver<bool>, minor: u64) -> Envelope {
    use crate::services::{attention, brain, sessions, Actor, ServiceError};
    use nova_proto::{ErrorCode, ErrorPayload, SessionCloseResult};
    let request_id = request.id;
    let kind = request.message.type_name();
    let conversation_change = matches!(kind, "control.brain.new" | "control.brain.switch");
    let conversation_new = kind == "control.brain.new";
    let result: Result<Message, ServiceError> =
        if !authorize(id, kind) {
            Err(ServiceError {
                code: "unsupported".into(),
                message: "unsupported control operation".into(),
            })
        } else {
            let session = match &request.message {
                Message::ControlSessionList(v) => {
                    Some((v.node.clone(), "list", serde_json::json!({})))
                }
                Message::ControlSessionOpen(v) => {
                    Some((v.node.clone(), "open", serde_json::json!(v.request)))
                }
                Message::ControlSessionSend(v) => {
                    Some((v.node.clone(), "send", serde_json::json!(v.request)))
                }
                Message::ControlSessionRead(v) => {
                    Some((v.node.clone(), "read", serde_json::json!(v.request)))
                }
                Message::ControlSessionAnswer(v) => {
                    Some((v.node.clone(), "answer", serde_json::json!(v.request)))
                }
                Message::ControlSessionClose(v) => {
                    Some((v.node.clone(), "close", serde_json::json!(v.request)))
                }
                _ => None,
            };
            if let Some((node, action, args)) = session {
                sessions::request(shared, &Actor::Control(id.into()), &node, action, &args)
                    .await
                    .and_then(|value| {
                        let result =
                            match action {
                                "list" => serde_json::from_value(value)
                                    .map(Message::ControlSessionListResult),
                                "open" => serde_json::from_value(value)
                                    .map(Message::ControlSessionOpenResult),
                                "send" => serde_json::from_value(value)
                                    .map(Message::ControlSessionSendResult),
                                "read" => serde_json::from_value(value)
                                    .map(Message::ControlSessionReadResult),
                                "answer" => serde_json::from_value(value)
                                    .map(Message::ControlSessionAnswerResult),
                                "close" => serde_json::from_value(value)
                                    .map(Message::ControlSessionCloseResult),
                                _ => unreachable!(),
                            };
                        result.map_err(|error| ServiceError {
                            code: "internal".into(),
                            message: error.to_string(),
                        })
                    })
            } else {
                match request.message {
                    Message::ControlBrainOptionsGet(_) => {
                        match brain::options(client, status).await {
                            Err(error) => Err(error),
                            Ok(mut options) => {
                                let turns = turns.clone();
                                let selected = tokio::task::spawn_blocking(move || {
                                    let settings = turns.settings();
                                    let _lock = settings.lock.lock().unwrap_or_else(|e| e.into_inner());
                                    let saved = crate::services::settings::get_brain(&settings.state)
                                        .map_err(|error| ServiceError { code: "internal".into(), message: error.to_string() })?;
                                    saved.map(|(model, level)| {
                                        let (provider, model) = model.split_once('/').filter(|(provider, model)| !provider.is_empty() && !model.is_empty())
                                            .ok_or_else(|| ServiceError { code: "internal".into(), message: "invalid persisted brain model".into() })?;
                                        Ok(nova_proto::ControlBrainModel { provider: provider.into(), model: model.into(), level })
                                    }).transpose()
                                }).await.map_err(|error| ServiceError { code: "internal".into(), message: error.to_string() }).and_then(|result| result);
                                selected.map(|selected| {
                                    options.selected = Some(selected);
                                    if fallback.borrow().is_some() {
                                        let actual = options.current.as_ref().map(|model| format!("{}/{}", model.provider, model.model)).unwrap_or_else(|| "modelo desconocido".into());
                                        options.fallback = Some(format!("el modelo configurado no se pudo aplicar; usando {actual}"));
                                    }
                                    Message::ControlBrainOptionsResult(options)
                                })
                            }
                        }
                    },
                    Message::ControlBrainModelSet(request) => {
                        let clear = request.provider.is_empty() && request.model.is_empty();
                        let guard = turns.settings().model_gate.try_lock().ok();
                        if let Some(_model_guard) = guard {
                        let options = if *cancelled.borrow() {
                            Err(ServiceError { code: "unavailable".into(), message: "request disconnected".into() })
                        } else if clear {
                            Ok(nova_proto::ControlBrainOptionsResult { models: vec![], current: None, selected: None, levels: vec![], fallback: None })
                        } else { tokio::select! {
                            biased;
                            _ = cancelled.wait_for(|closed| *closed) => Err(ServiceError { code: "unavailable".into(), message: "request disconnected".into() }),
                            result = tokio::time::timeout(Duration::from_secs(5), brain::options(client.clone(), status)) => match result {
                                Ok(Err(mut error)) if error.code == "busy" => { error.code = "internal".into(); error.message = "brain options query failed".into(); Err(error) },
                                Ok(result) => result,
                                Err(_) => Err(ServiceError { code: "busy".into(), message: "brain options did not respond; retry shortly".into() }),
                            },
                        } };
                        match options {
                            Err(error) => Err(error),
                            Ok(options) => {
                                let selected = options.models.iter().find(|m| m.provider == request.provider && m.id == request.model);
                                let level_known = options.current.as_ref().is_some_and(|c| c.provider == request.provider && c.model == request.model);
                                if !clear && (selected.is_none() || selected.is_some_and(|m| !m.reasoning && request.level != "off")
                                    || (level_known && !options.levels.contains(&request.level))) {
                                    Err(ServiceError { code: "invalid".into(), message: "unknown brain model or unsupported thinking level".into() })
                                } else {
                                    let target = if clear { client.as_ref().and_then(|client| client.default_model()) } else { Some((request.provider.clone(), request.model.clone(), request.level.clone())) };
                                    let live = client.is_some() && target.is_some();
                                    let mutation_started = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                                    let applied = if let (Some(client), Some((provider, model, level))) = (client.as_ref(), target) {
                                                let state = client.apply_model_with_previous(&provider, &model, &level, Some(cancelled.clone()), Some(mutation_started.clone())).await;
                                                state.map_err(|error| ServiceError { code: if matches!(&error, crate::brain::client::BrainError::Busy) { "busy" } else { "internal" }.into(), message: error.to_string() }).and_then(|(state, previous, guard)| {
                                                    let invalid = || ServiceError { code: "internal".into(), message: "invalid brain state".into() };
                                                    let parse = |state: &serde_json::Value| -> Option<nova_proto::ControlBrainModel> { Some(nova_proto::ControlBrainModel {
                                                        provider: state["model"]["provider"].as_str()?.into(),
                                                        model: state["model"]["id"].as_str()?.into(),
                                                        level: state["thinkingLevel"].as_str()?.into(),
                                                    }) };
                                                    Ok((parse(&state).ok_or_else(invalid)?, parse(&previous), Some(guard)))
                                                })
                                            } else { Ok((request.clone(), None, None)) };
                                    match applied {
                                        Err(error) => {
                                            if *cancelled.borrow() && mutation_started.load(std::sync::atomic::Ordering::SeqCst) {
                                                if let Some(client) = client.as_ref() {
                                                    if let Ok(state) = client.command(serde_json::json!({"type":"get_state"})).await {
                                                        if let (Some(provider), Some(model), Some(level)) = (state["model"]["provider"].as_str(), state["model"]["id"].as_str(), state["thinkingLevel"].as_str()) {
                                                            let actual = nova_proto::ControlBrainModel { provider: provider.into(), model: model.into(), level: level.into() };
                                                            let event = Envelope::new("brain-model-changed", "core", None, Message::ControlBrainModelChanged(actual));
                                                            let guard = shared.lock().unwrap_or_else(|e| e.into_inner());
                                                            for control in guard.7.values().filter(|control| control.minor >= nova_proto::BRAIN_MODEL_MINOR) {
                                                                if let Err(mpsc::error::TrySendError::Full(_)) = control.sender.try_send(event.clone()) { eprintln!("control {}: brain model change dropped: outbound queue full", control.id); }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                            Err(error)
                                        },
                                        Ok((applied, previous, transaction_guard)) => {
                                            let live_changed = live && options.current.as_ref() != Some(&applied);
                                            let turns = turns.clone();
                                            let saved = applied.clone();
                                            let changed = tokio::task::spawn_blocking(move || {
                                                let settings = turns.settings();
                                                let _lock = settings.lock.lock().unwrap_or_else(|e| e.into_inner());
                                                let model = format!("{}/{}", saved.provider, saved.model);
                                                let old = crate::services::settings::get_brain(&settings.state)
                                                    .map_err(|error| ServiceError { code: "internal".into(), message: error.to_string() })?;
                                                let desired = if clear { None } else { Some((model.clone(), saved.level.clone())) };
                                                if old != desired {
                                                    if clear { crate::services::settings::clear_brain(&settings.state) }
                                                    else { crate::services::settings::set_brain(&settings.state, &model, &saved.level) }
                                                        .map_err(|error| ServiceError { code: "internal".into(), message: error.to_string() })?;
                                                }
                                                Ok::<_, ServiceError>(old != desired)
                                            }).await.map_err(|error| ServiceError { code: "internal".into(), message: error.to_string() }).and_then(|result| result);
                                            match changed {
                                                Err(mut error) => {
                                                    if let (Some(client), Some(transaction_guard)) = (client.as_ref(), transaction_guard.as_ref()) {
                                                        let restored = if let Some(previous) = previous.as_ref() {
                                                            client.restore_model_locked(transaction_guard, &previous.provider, &previous.model, &previous.level).await.and_then(|state| {
                                                                if state["model"]["provider"] == previous.provider && state["model"]["id"] == previous.model && state["thinkingLevel"] == previous.level { Ok(()) }
                                                                else { Err(crate::brain::client::BrainError::Protocol("restored state does not match previous model".into())) }
                                                            })
                                                        } else { Err(crate::brain::client::BrainError::Protocol("previous model unavailable".into())) };
                                                        match restored {
                                                            Ok(()) => {
                                                                if let (true, Some(previous)) = (*cancelled.borrow(), previous.as_ref()) {
                                                                    let event = Envelope::new("brain-model-changed", "core", None, Message::ControlBrainModelChanged(previous.clone()));
                                                                    let guard = shared.lock().unwrap_or_else(|e| e.into_inner());
                                                                    for control in guard.7.values().filter(|control| control.minor >= nova_proto::BRAIN_MODEL_MINOR) {
                                                                        if let Err(mpsc::error::TrySendError::Full(_)) = control.sender.try_send(event.clone()) { eprintln!("control {}: brain model change dropped: outbound queue full", control.id); }
                                                                    }
                                                                }
                                                                error.message = format!("model could not be persisted; previous model restored: {}", error.message);
                                                            },
                                                            Err(restore_error) => {
                                                                let state = client.command(serde_json::json!({"type":"get_state"})).await;
                                                                let actual = state.ok().and_then(|state| Some(nova_proto::ControlBrainModel { provider: state["model"]["provider"].as_str()?.into(), model: state["model"]["id"].as_str()?.into(), level: state["thinkingLevel"].as_str()?.into() }));
                                                                if let Some(actual) = actual {
                                                                    let event = Envelope::new("brain-model-changed", "core", None, Message::ControlBrainModelChanged(actual.clone()));
                                                                    let guard = shared.lock().unwrap_or_else(|e| e.into_inner());
                                                                    for control in guard.7.values().filter(|control| control.minor >= nova_proto::BRAIN_MODEL_MINOR) {
                                                                        if let Err(mpsc::error::TrySendError::Full(_)) = control.sender.try_send(event.clone()) { eprintln!("control {}: brain model change dropped: outbound queue full", control.id); }
                                                                    }
                                                                    error.message = format!("model could not be persisted; restoration failed ({restore_error}); actual model {}/{} level {}: {}", actual.provider, actual.model, actual.level, error.message);
                                                                } else { error.message = format!("model could not be persisted; restoration failed ({restore_error}); actual model unavailable: {}", error.message); }
                                                            }
                                                        }
                                                    } else if live {
                                                        error.message = format!("model could not be persisted; transaction state unavailable: {}", error.message);
                                                    }
                                                    Err(error)
                                                },
                                                Ok(changed) => {
                                                    let applied = if clear { request.clone() } else { applied };
                                                    let fallback_cleared = fallback.send_replace(None).is_some();
                                                    if changed || live_changed || fallback_cleared || *cancelled.borrow() {
                                                        let audit = storage::NewAuditEntry { ts: now(), actor: Actor::Control(id.into()).as_audit(), action: "settings.brain_model.set".into(), target_node: None, params_json: serde_json::json!({"provider":applied.provider,"model":applied.model,"level":applied.level}).to_string(), outcome: "ok".into() };
                                                        let guard = shared.lock().unwrap_or_else(|e| e.into_inner());
                                                        if let Err(error) = guard.0.append_audit(&audit) { eprintln!("settings brain model audit failed: actor={}: {error}", audit.actor); }
                                                        let event = Envelope::new("brain-model-changed", "core", None, Message::ControlBrainModelChanged(applied.clone()));
                                                        for control in guard.7.values().filter(|control| control.minor >= nova_proto::BRAIN_MODEL_MINOR) {
                                                            if let Err(mpsc::error::TrySendError::Full(_)) = control.sender.try_send(event.clone()) { eprintln!("control {}: brain model change dropped: outbound queue full", control.id); }
                                                        }
                                                    }
                                                    Ok(Message::ControlBrainModelResult(applied))
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        } else { Err(ServiceError { code: "busy".into(), message: "brain model change in progress; retry shortly".into() }) }
                    },
                    message @ (Message::ControlQuietGet(_)
                    | Message::ControlQuietSetManual(_)
                    | Message::ControlQuietScheduleSave(_)
                    | Message::ControlQuietScheduleRemove(_)) => {
                        Ok(Message::ControlQuietResult(super::quiet_ops::control(
                            shared, id, message,
                        )))
                    }
                    Message::ControlStyleGet(_) => {
                        Ok(Message::ControlStyleResult(nova_proto::ControlStyleResult { avatar: style_get(shared) }))
                    }
                    Message::ControlStyleSet(request) => {
                        style_set(shared, request.avatar, &Actor::Control(id.into()).as_audit())
                            .map(|avatar| Message::ControlStyleResult(nova_proto::ControlStyleResult { avatar }))
                    }
                    message @ (Message::ControlSkillsGet(_) | Message::ControlSkillSet(_) | Message::ControlSkillDelete(_)) => super::skill_ops::handle(shared, state_dir, turns, id, message),
                    message @ (Message::ControlVoiceDevicesGet(_) | Message::ControlVoiceGroupPut(_) | Message::ControlVoiceGroupDelete(_)) => super::voice_ops::handle(shared, id, message),
                    Message::ControlTimeZoneGet(_) => {
                        let turns = turns.clone();
                        tokio::task::spawn_blocking(move || {
                            let settings = turns.settings();
                            let _lock = settings.lock.lock().unwrap_or_else(|e| e.into_inner());
                            Ok(Message::ControlTimeZoneResult(super::time_zone_ops::state(&settings.state)))
                        }).await.map_err(|error| ServiceError { code: "internal".into(), message: error.to_string() }).and_then(|result| result)
                    }
                    Message::ControlTimeZoneSet(request) => {
                        let permitted = shared.lock().map_err(|_| ServiceError { code: "internal".into(), message: "store unavailable".into() }).and_then(|guard| crate::services::approvals::refuse_unless_approver(&guard.0, id));
                        if let Err(error) = permitted { Err(error) } else {
                        let turns = turns.clone();
                        let shared = shared.clone();
                        let wake = schedule_wake.clone();
                        let id = id.to_owned();
                        tokio::task::spawn_blocking(move || {
                            let settings = turns.settings();
                            let _lock = settings.lock.lock().unwrap_or_else(|e| e.into_inner());
                            crate::services::settings::set_time_zone(&settings.state, (request.setting != "auto").then_some(request.setting.as_str()))
                                .map_err(|error| ServiceError { code: if error.kind() == std::io::ErrorKind::InvalidInput { "invalid" } else { "internal" }.into(), message: error.to_string() })?;
                            let result = super::time_zone_ops::apply_and_announce(&shared, &turns, &wake, &settings.state, Some(&id));
                            let audit = storage::NewAuditEntry { ts: now(), actor: Actor::Control(id.clone()).as_audit(), action: "settings.time_zone.set".into(), target_node: None, params_json: "{}".into(), outcome: "ok".into() };
                            let guard = shared.lock().unwrap_or_else(|e| e.into_inner());
                            if let Err(error) = guard.0.append_audit(&audit) { eprintln!("settings time zone audit failed: actor={}: {error}", audit.actor); }
                            Ok(Message::ControlTimeZoneResult(result))
                        }).await.map_err(|error| ServiceError { code: "internal".into(), message: error.to_string() }).and_then(|result| result)
                        }
                    }
                    Message::ControlLocationGet(_) => {
                        let turns = turns.clone();
                        tokio::task::spawn_blocking(move || {
                            let settings = turns.settings();
                            let _lock = settings.lock.lock().unwrap_or_else(|e| e.into_inner());
                            crate::services::settings::get_location(&settings.state)
                                .map(|location| Message::ControlLocationResult(nova_proto::ControlLocationResult { location: location.unwrap_or_default() }))
                                .map_err(|error| ServiceError { code: "internal".into(), message: error.to_string() })
                        }).await.map_err(|error| ServiceError { code: "internal".into(), message: error.to_string() }).and_then(|result| result)
                    }
                    Message::ControlLocationSet(request) => {
                        let turns = turns.clone();
                        let shared = shared.clone();
                        let id = id.to_owned();
                        tokio::task::spawn_blocking(move || {
                            let settings = turns.settings();
                            let _lock = settings.lock.lock().unwrap_or_else(|e| e.into_inner());
                            let current = crate::services::settings::get_location(&settings.state)
                                .map_err(|error| ServiceError { code: "internal".into(), message: error.to_string() })?.unwrap_or_default();
                            let location = request.location.trim();
                            if current == location {
                                return Ok(Message::ControlLocationResult(nova_proto::ControlLocationResult { location: current }));
                            }
                            let location = crate::services::settings::set_location(&settings.state, &request.location)
                                .map_err(|error| ServiceError { code: if error.kind() == std::io::ErrorKind::InvalidInput { "invalid" } else { "internal" }.into(), message: error.to_string() })?.unwrap_or_default();
                            settings.location_zone_changed.notify_one();
                            let audit = storage::NewAuditEntry { ts: now(), actor: Actor::Control(id).as_audit(), action: "settings.location.set".into(), target_node: None, params_json: "{}".into(), outcome: "ok".into() };
                            let audit_result = match shared.lock() {
                                Ok(guard) => guard.0.append_audit(&audit).map_err(|error| error.to_string()),
                                Err(_) => Err("audit lock poisoned".into()),
                            };
                            if let Err(error) = audit_result { eprintln!("settings location audit failed: actor={}: {error}", audit.actor); }
                            turns.request_settings_restart();
                            let event = Envelope::new("location-changed", "core", None, Message::ControlLocationChanged(nova_proto::ControlLocationChanged { location: location.clone() }));
                            let guard = shared.lock().unwrap_or_else(|e| e.into_inner());
                            for control in guard.7.values().filter(|control| control.minor >= nova_proto::LOCATION_MINOR) {
                                if let Err(mpsc::error::TrySendError::Full(_)) = control.sender.try_send(event.clone()) { eprintln!("control {}: location change dropped: outbound queue full", control.id); }
                            }
                            Ok(Message::ControlLocationResult(nova_proto::ControlLocationResult { location }))
                        }).await.map_err(|error| ServiceError { code: "internal".into(), message: error.to_string() }).and_then(|result| result)
                    }
                    Message::ControlSettingsGet(_) => {
                        let turns = turns.clone();
                        tokio::task::spawn_blocking(move || {
                            let settings = turns.settings();
                            let _lock = settings.lock.lock().unwrap_or_else(|e| e.into_inner());
                            crate::services::settings::get(&settings.state)
                                .map(|persona| Message::ControlSettingsResult(nova_proto::ControlSettingsResult { persona }))
                                .map_err(|error| ServiceError { code: "internal".into(), message: error.to_string() })
                        }).await.map_err(|error| ServiceError { code: "internal".into(), message: error.to_string() }).and_then(|result| result)
                    }
                    Message::ControlSettingsSet(request) => {
                        let turns = turns.clone();
                        let shared = shared.clone();
                        let id = id.to_owned();
                        tokio::task::spawn_blocking(move || {
                        let settings = turns.settings();
                        let _lock = settings.lock.lock().unwrap_or_else(|e| e.into_inner());
                        let env = crate::brain::BrainEnv::new(&settings.state);
                        if crate::services::settings::matches_files(&settings.state, &env, &request.persona) {
                            Ok(Message::ControlSettingsResult(nova_proto::ControlSettingsResult { persona: request.persona }))
                        } else {
                        crate::services::settings::set(&settings.state, &env, &request.persona)
                            .map_err(|error| ServiceError { code: "internal".into(), message: error.to_string() })
                            .and_then(|()| {
                                let audit = storage::NewAuditEntry { ts: now(), actor: Actor::Control(id).as_audit(), action: "settings.persona.set".into(), target_node: None, params_json: serde_json::json!({"persona": request.persona}).to_string(), outcome: "ok".into() };
                                let audit_result = match shared.lock() {
                                    Ok(guard) => guard.0.append_audit(&audit).map_err(|error| error.to_string()),
                                    Err(_) => Err("audit lock poisoned".into()),
                                };
                                if let Err(error) = audit_result {
                                    eprintln!("settings persona audit failed: persona={} actor={}: {error}", request.persona, audit.actor);
                                }
                                turns.request_settings_restart();
                                let event = Envelope::new("settings-changed", "core", None, Message::ControlSettingsChanged(nova_proto::ControlSettingsChanged { persona: request.persona.clone() }));
                                let guard = shared.lock().unwrap_or_else(|e| e.into_inner());
                                for control in guard.7.values().filter(|control| control.minor >= crate::services::turns::TURN_EVENTS_MINOR) {
                                    if let Err(mpsc::error::TrySendError::Full(_)) = control.sender.try_send(event.clone()) { eprintln!("control {}: settings change dropped: outbound queue full", control.id); }
                                }
                                Ok(Message::ControlSettingsResult(nova_proto::ControlSettingsResult { persona: request.persona }))
                            })
                        }
                        }).await.map_err(|error| ServiceError { code: "internal".into(), message: error.to_string() }).and_then(|result| result)
                    }
                    Message::ControlConversationHistory(_) => {
                        // Capture before the RPCs so later allocated turns are never hidden by the watermark.
                        let (last_turn_id, running_turn_id) = turns.history_turn_ids();
                        brain::conversation(shared, client, status, &Actor::Control(id.into()), brain::ConversationRequest::History).await.and_then(|mut value| {
                            let invalid = || ServiceError { code: "internal".into(), message: "invalid brain history result".into() };
                            value.as_object_mut().ok_or_else(invalid)?.insert("last_turn_id".into(), last_turn_id.into());
                            if let Some(id) = running_turn_id { value.as_object_mut().ok_or_else(invalid)?.insert("running_turn_id".into(), id.into()); }
                            let result = serde_json::from_value::<nova_proto::ControlConversationHistoryResult>(value).map_err(|_| invalid())?;
                            if nova_proto::valid_conversation_history(&result) { Ok(Message::ControlConversationHistoryResult(result)) }
                            else { Err(invalid()) }
                        })
                    }
                    Message::ControlBrainList(list) => brain::conversation(shared, client, status, &Actor::Control(id.into()), brain::ConversationRequest::List(list.cursor)).await.map(|result| Message::ControlBrainResult(nova_proto::ControlBrainResult { result })),
                    Message::ControlBrainNew(_) => brain::conversation(shared, client, status, &Actor::Control(id.into()), brain::ConversationRequest::New).await.map(|result| Message::ControlBrainResult(nova_proto::ControlBrainResult { result })),
                    Message::ControlBrainSwitch(switch) => brain::conversation(shared, client, status, &Actor::Control(id.into()), brain::ConversationRequest::Switch(switch.id)).await.map(|result| Message::ControlBrainResult(nova_proto::ControlBrainResult { result })),
                    Message::ControlAttentionList(list) => {
                        attention::control_list(shared, list.all.unwrap_or(false)).and_then(|value| {
                            serde_json::from_value::<nova_proto::ControlAttentionListResult>(value)
                                .map(|mut list| { for item in &mut list.items { question_for_minor(item, minor); } Message::ControlAttentionListResult(list) })
                                .map_err(|error| ServiceError {
                                    code: "internal".into(),
                                    message: error.to_string(),
                                })
                        })
                    }
                    Message::ControlAttentionAnswer(answer) => {
                        attention::answer(shared, &Actor::Control(id.into()), answer.attention_id, answer.value, answer.values, answer.following).await
                            .map(|()| Message::ControlAttentionAnswerResult(nova_proto::SessionAnswerResult { ok: true }))
                    }
                    Message::ControlAttentionResolve(resolve) => {
                        let actor = Actor::Control(id.into());
                        let result = if resolve.dismiss.unwrap_or(false) {
                            attention::dismiss(shared, &actor, resolve.attention_id, resolve.note)
                        } else {
                            attention::resolve(shared, &actor, resolve.attention_id, resolve.note)
                        };
                        result.map(|()| {
                            Message::ControlAttentionResolveResult(SessionCloseResult { ok: true })
                        })
                    }
                    _ => Err(ServiceError {
                        code: "unsupported".into(),
                        message: "unsupported control operation".into(),
                    }),
                }
            }
        };
    if conversation_change {
        if let Ok(Message::ControlBrainResult(reply)) = &result { broadcast_conversation(shared, id, &reply.result, conversation_new); }
    }
    let message = result.unwrap_or_else(|error| {
        let code = serde_json::from_value(serde_json::Value::String(error.code))
            .unwrap_or(ErrorCode::Internal);
        Message::Error(ErrorPayload {
            code,
            message: error.message,
            r#ref: Some(request_id.clone()),
        })
    });
    Envelope::new(
        format!("reply-{request_id}"),
        "core",
        Some(request_id),
        message,
    )
}

fn broadcast_conversation(shared: &Shared, id: &str, result: &serde_json::Value, is_new: bool) {
    let change = nova_proto::ControlConversationChanged {
        id: result["id"].as_str().expect("validated conversation id").into(),
        messages: if is_new { Vec::new() } else { result["messages"].as_array().cloned().unwrap_or_default() },
        origin: Some(id.into()),
    };
    let event = Envelope::new("conversation-changed", "core", None, Message::ControlConversationChanged(change));
    let guard = shared.lock().unwrap_or_else(|e| e.into_inner());
    for control in guard.7.values().filter(|control| control.minor >= crate::services::turns::TURN_EVENTS_MINOR) {
        if let Err(mpsc::error::TrySendError::Full(_)) = control.sender.try_send(event.clone()) {
            eprintln!("control {}: conversation change dropped: outbound queue full", control.id);
        }
    }
}

fn drain_child(
    guard: &mut std::sync::MutexGuard<'_, SharedState>,
    child: &str,
    pending: &mut VecDeque<Envelope>,
) {
    match Runtime::new(&guard.0).node_online(child, now()) {
        Ok(reconnect) => {
            for task in reconnect.expired {
                close_subscriber(&mut guard.2, &task.id, "task expired");
            }
            for task in reconnect.deliver {
                let decoded = nova_proto::decode_frame(&task.request_json)
                    .map_err(|e| e.to_string())
                    .and_then(|envelope| {
                        if envelope.id == task.id
                            && envelope.node == task.node_id
                            && envelope.message.type_name() == task.kind
                            && matches!(
                                envelope.message,
                                Message::ExecRequest(_)
                                    | Message::ExecStdin(_)
                                    | Message::ExecCancel(_)
                                    | Message::FsList(_)
                                    | Message::FsRead(_)
                                    | Message::FsWrite(_)
                                    | Message::FsMkdir(_)
                            )
                        {
                            Ok(envelope)
                        } else {
                            Err("queued request does not match task".to_string())
                        }
                    });
                match decoded {
                    Ok(envelope) => pending.push_back(envelope),
                    Err(reason) => {
                        if let Err(error) = fail_queued_request(&guard.0, &task, &reason) {
                            eprintln!("fail queued task: {error}");
                        }
                        guard.2.remove(&task.id);
                    }
                }
            }
        }
        Err(error) => eprintln!("child online: {error}"),
    }
}

pub(crate) fn fail_queued_request(
    store: &Store,
    task: &storage::Task,
    reason: &str,
) -> storage::Result<()> {
    let at = now();
    store.transaction(|store| {
        store.finish_task(&task.id, storage::TaskState::Failed, at, None)?;
        store.append_audit(&storage::NewAuditEntry {
            ts: at,
            actor: "core".into(),
            action: "task.undeliverable".into(),
            target_node: Some(task.node_id.clone()),
            params_json: serde_json::json!({"task": task.id, "reason": reason}).to_string(),
            outcome: "failed".into(),
        })?;
        Ok(())
    })
}

fn recover_unwritten(
    store: &Store,
    subscribers: &mut HashMap<String, mpsc::Sender<Envelope>>,
    id: &str,
    unwritten: &[Envelope],
) {
    let ids: Vec<_> = unwritten
        .iter()
        .filter_map(|envelope| match store.get_task(&envelope.id) {
            Ok(_) => Some(envelope.id.clone()),
            Err(e) => {
                eprintln!("unknown unwritten task {}: {e}", envelope.id);
                None
            }
        })
        .collect();
    for task_id in ids {
        let node = match store.get_task(&task_id) {
            Ok(task) => task.node_id,
            Err(_) => continue,
        };
        match Runtime::new(store).requeue_undelivered(&node, &[task_id], now()) {
            Ok(tasks) => {
                for task in tasks {
                    if task.state != storage::TaskState::Queued {
                        close_subscriber(subscribers, &task.id, "node went offline");
                    }
                }
            }
            Err(e) => eprintln!("requeue: {e}"),
        }
    }
    let _ = id;
}
pub(super) fn close_subscriber(
    subscribers: &mut HashMap<String, mpsc::Sender<Envelope>>,
    id: &str,
    message: &str,
) {
    if let Some(sender) = subscribers.remove(id) {
        let _ = sender.try_send(Envelope::new(
            format!("{id}-offline"),
            "core",
            Some(id.to_string()),
            Message::Error(nova_proto::ErrorPayload {
                code: nova_proto::ErrorCode::Offline,
                message: message.to_string(),
                r#ref: Some(id.to_string()),
            }),
        ));
    }
}

fn child_allowed(store: &Store, parent: &str, envelope: &Envelope) -> storage::Result<bool> {
    let child = match store.get_node(&envelope.node) {
        Ok(child) => child,
        Err(storage::Error::NotFound { .. }) => return Ok(false),
        Err(error) => return Err(error),
    };
    if child.parent_id.as_deref() != Some(parent) || child.status == storage::NodeStatus::Revoked {
        return Ok(false);
    }
    if matches!(
        envelope.message,
        Message::InventoryReport(_) | Message::AttentionEvent(_)
    ) {
        return Ok(true);
    }
    if !matches!(
        envelope.message,
        Message::ExecStream(_)
            | Message::ExecResult(_)
            | Message::FsResult(_)
            | Message::FsStatResult(_)
            | Message::SessionListResult(_)
            | Message::SessionOpenResult(_)
            | Message::SessionSendResult(_)
            | Message::SessionReadResult(_)
            | Message::SessionAnswerResult(_)
            | Message::SessionAnswerVerifiedResult(_)
            | Message::SessionCloseResult(_)
            | Message::DesktopResult(_)
            | Message::DesktopScreenshotResult(_)
            | Message::DesktopExecStream(_)
            | Message::DesktopExecResult(_)
            | Message::FileAccept(_)
            | Message::FileReject(_)
            | Message::FileAck(_)
            | Message::FileResult(_)
            | Message::Error(_)
    ) {
        return Ok(false);
    }
    let Some(task_id) = &envelope.r#ref else {
        return Ok(false);
    };
    match store.get_task(task_id) {
        Ok(task) => Ok(task.node_id == child.id),
        Err(storage::Error::NotFound { .. }) => Ok(false),
        Err(error) => Err(error),
    }
}

fn session_inbound(
    store: &Store,
    sessions: &HashMap<String, SessionEntry>,
    own: &mpsc::WeakSender<Envelope>,
    node: &str,
    envelope: &Envelope,
) -> Option<(storage::Result<bool>, bool)> {
    if envelope.node != node
        && !own.upgrade().is_some_and(|sender| {
            sessions
                .get(node)
                .is_some_and(|entry| entry.sender.same_channel(&sender))
        })
    {
        if let Err(error) = store.append_audit(&storage::NewAuditEntry {
            ts: now(),
            actor: node.into(),
            action: "child.refused".into(),
            target_node: Some(envelope.node.clone()),
            params_json: serde_json::json!({"reason": "superseded session"}).to_string(),
            outcome: "refused".into(),
        }) {
            eprintln!("node {node}: child refusal audit: {error}");
        }
        return None;
    }
    let mut allowed = envelope.node == node;
    let result = process_inbound_authorized(store, node, envelope, &mut allowed);
    Some((result, allowed))
}

pub(crate) fn audit_attention(
    store: &Store,
    item: &storage::Attention,
    actor: &str,
    action: &str,
    note: Option<&str>,
    at: i64,
) -> storage::Result<()> {
    use sha2::{Digest, Sha256};
    let digest = |text: &str| {
        let hash = format!("{:x}", Sha256::digest(text.as_bytes()));
        serde_json::json!({"sha256": &hash[..16], "chars": text.chars().count()})
    };
    store.append_audit(&storage::NewAuditEntry { ts: at, actor: actor.into(), action: action.into(), target_node: Some(item.node.clone()), params_json: serde_json::json!({"id": item.id, "kind": item.kind, "resolution": item.resolution, "detail": item.detail.as_deref().map(digest), "note": note.map(digest)}).to_string(), outcome: "ok".into() })?;
    Ok(())
}

fn process_inbound(store: &Store, node: &str, envelope: &Envelope) -> storage::Result<bool> {
    process_inbound_authorized(store, node, envelope, &mut false)
}

fn process_inbound_authorized(
    store: &Store,
    node: &str,
    envelope: &Envelope,
    allowed: &mut bool,
) -> storage::Result<bool> {
    let at = now();
    if envelope.node != node {
        if child_allowed(store, node, envelope)? {
            *allowed = true;
            return store.transaction(|store| {
                if matches!(envelope.message, Message::InventoryReport(_)) {
                    Runtime::new(store).mark_online(&envelope.node, at)?;
                }
                process_inbound(store, &envelope.node, envelope)
            });
        }
        if let Message::InventoryReport(report) = &envelope.message {
            let announced = store.transaction(|store| {
                match store.get_node(&envelope.node) {
                    Ok(_) => return Ok(false),
                    Err(storage::Error::NotFound { .. }) => {}
                    Err(error) => return Err(error),
                }
                let created = match store.get_pending(&envelope.node) {
                    Ok(_) => false,
                    Err(storage::Error::NotFound { .. }) => true,
                    Err(error) => return Err(error),
                };
                match store.upsert_pending_child(
                    &envelope.node,
                    node,
                    &report.hostname,
                    &report.os,
                    &report.user,
                    at,
                    at + crate::pairing::PENDING_TTL_SECS,
                ) {
                    Ok(()) => {}
                    Err(storage::Error::InvalidState(_) | storage::Error::Constraint(_)) => {
                        return Ok(false)
                    }
                    Err(error) => return Err(error),
                }
                store.set_pending_child_inventory(
                    &envelope.node,
                    &serde_json::json!(report).to_string(),
                )?;
                if created {
                    store.append_audit(&storage::NewAuditEntry {
                        ts: at,
                        actor: node.into(),
                        action: "child.announce".into(),
                        target_node: Some(envelope.node.clone()),
                        params_json: "{}".into(),
                        outcome: "pending".into(),
                    })?;
                }
                Ok(true)
            })?;
            if announced {
                return Ok(false);
            }
        }
        store.append_audit(&storage::NewAuditEntry {
            ts: at,
            actor: node.into(),
            action: "child.refused".into(),
            target_node: Some(envelope.node.clone()),
            params_json: "{}".into(),
            outcome: "refused".into(),
        })?;
        return Ok(false);
    }
    if let Message::AttentionEvent(event) = &envelope.message {
        let kind = match event.kind {
            nova_proto::AttentionKind::NeedsYou => "needs_you",
            nova_proto::AttentionKind::Failed => "failed",
            nova_proto::AttentionKind::Finished => "finished",
            nova_proto::AttentionKind::Notice => "notice",
            nova_proto::AttentionKind::Cleared => "cleared",
        };
        return store.transaction(|store| {
            let mut changed = false;
            if matches!(kind, "failed" | "finished") && !event.update_only {
                if let Ok(since) = i64::try_from(event.since) {
                    if store.resolved_attention_since(node, &event.session, kind, since)? { return Ok(false); }
                }
            }
            if !event.update_only && matches!(kind, "cleared" | "finished" | "failed") {
                for item in store.auto_clear(node, &event.session, at)? {
                    changed = true;
                    audit_attention(store, &item, node, "attention.resolve", None, at)?;
                }
            }
            if kind != "cleared" {
                let item = storage::Attention { question: event.question.clone(),
                    id: 0,
                    node: node.into(),
                    session: event.session.clone(),
                    kind: kind.into(),
                    title: event.title.clone(),
                    cwd: event.cwd.clone(),
                    detail: event.detail.clone(),
                    question_id: event.question_id.clone(),
                    options: event.options.clone(),
                    since: i64::try_from(event.since).map_err(|_| {
                        storage::Error::InvalidState("attention since out of range".into())
                    })?,
                    created_at: at,
                    updated_at: at,
                    resolved_at: None,
                    resolution: None,
                };
                let existing = store.open_attention(node, &event.session, kind)?;
                if event.update_only {
                    if existing.is_none() && kind != "needs_you" { return Ok(false); }
                    if let Some(old) = &existing {
                        if old.since != item.since { return Ok(false); }
                    } else if store.resolved_attention_since(&item.node, &item.session, &item.kind, item.since)? {
                        return Ok(false);
                    }
                }
                changed |= existing.as_ref().is_none_or(|old| {
                    old.title != item.title
                        || old.cwd != item.cwd
                        || old.detail != item.detail
                        || old.question_id != item.question_id
                        || old.question != item.question
                        || old.options != item.options
                        || old.since != item.since
                });
                let (item, created) = store.upsert_attention(&item)?;
                if created {
                    audit_attention(store, &item, node, "attention.create", None, at)?;
                }
            }
            Ok(changed)
        });
    }
    if let Message::InventoryReport(report) = &envelope.message {
        let payload = serde_json::json!(report).to_string();
        return store.transaction(|store| {
            store.set_node_inventory(node, &payload, at)?;
            store.append_audit(&storage::NewAuditEntry {
                ts: at,
                actor: node.into(),
                action: "node.inventory".into(),
                target_node: Some(node.into()),
                params_json: "{}".into(),
                outcome: "ok".into(),
            })?;
            let Some(task_id) = &envelope.r#ref else {
                return Ok(false);
            };
            let task = match store.get_task(task_id) {
                Ok(task) => task,
                Err(storage::Error::NotFound { .. }) => return Ok(false),
                Err(error) => return Err(error),
            };
            if task.node_id != node
                || task.kind != "inventory.request"
                || task.state != storage::TaskState::Running
            {
                return Ok(false);
            }
            store.finish_task(task_id, storage::TaskState::Done, at, None)?;
            store.append_audit(&storage::NewAuditEntry {
                ts: at,
                actor: node.into(),
                action: "task.result".into(),
                target_node: Some(node.into()),
                params_json: serde_json::json!({"task": task_id, "details": {}}).to_string(),
                outcome: "ok".into(),
            })?;
            Ok(true)
        });
    }
    let (state, exit_code, details) = match &envelope.message {
        Message::ExecResult(result) => (
            if result.exit_code == Some(0) && !result.timed_out && !result.cancelled {
                storage::TaskState::Done
            } else {
                storage::TaskState::Failed
            },
            result.exit_code,
            serde_json::json!({"result": result}),
        ),
        Message::FsResult(result) if result.last => {
            (storage::TaskState::Done, None, serde_json::json!({}))
        }
        Message::FsStatResult(_)
        | Message::SessionListResult(_)
        | Message::SessionOpenResult(_)
        | Message::SessionSendResult(_)
        | Message::SessionReadResult(_)
        | Message::SessionAnswerResult(_)
        | Message::SessionAnswerVerifiedResult(_)
        | Message::SessionCloseResult(_)
        | Message::FileAccept(_)
        | Message::FileAck(_) => (storage::TaskState::Done, None, serde_json::json!({})),
        Message::FileReject(_) => (storage::TaskState::Failed, None, serde_json::json!({})),
        Message::FileResult(result) => (if result.ok { storage::TaskState::Done } else { storage::TaskState::Failed }, None, serde_json::json!({})),
        Message::DesktopResult(result) => (if result.ok { storage::TaskState::Done } else { storage::TaskState::Failed }, None, serde_json::json!({})),
        Message::DesktopScreenshotResult(_) => (storage::TaskState::Done, None, serde_json::json!({})),
        Message::DesktopExecResult(result) => (if result.result.exit_code == Some(0) && !result.result.timed_out && !result.result.cancelled { storage::TaskState::Done } else { storage::TaskState::Failed }, result.result.exit_code, serde_json::json!({})),
        Message::Error(error) => (
            storage::TaskState::Failed,
            None,
            serde_json::json!({"code": error.code}),
        ),
        _ => return Ok(false),
    };
    let Some(task_id) = &envelope.r#ref else {
        eprintln!("node {node}: result without ref");
        return Ok(false);
    };
    store.transaction(|store| {
        let task = match store.get_task(task_id) {
            Ok(task) => task,
            Err(storage::Error::NotFound { .. }) => {
                eprintln!("node {node}: unknown task {task_id}");
                return Ok(false);
            }
            Err(error) => return Err(error),
        };
        if task.node_id != node
            || task.state != storage::TaskState::Running
            || (envelope.message.type_name().starts_with("session.")
                && format!("{}.result", task.kind) != envelope.message.type_name())
            || match &envelope.message {
                Message::FileAccept(_) => task.kind != "file.offer",
                Message::FileReject(_) => task.kind != "file.offer" && task.kind != "file.chunk",
                Message::FileAck(_) => task.kind != "file.chunk",
                Message::FileResult(_) => task.kind != "file.done",
                _ => false,
            }
        {
            eprintln!("node {node}: task {task_id} not owned or not running");
            return Ok(false);
        }
        store.finish_task(task_id, state, at, exit_code)?;
        store.append_audit(&storage::NewAuditEntry {
            ts: at,
            actor: node.into(),
            action: "task.result".into(),
            target_node: Some(node.into()),
            params_json: serde_json::json!({"task": task_id, "details": details}).to_string(),
            outcome: if state == storage::TaskState::Done {
                "ok"
            } else {
                "failed"
            }
            .into(),
        })?;
        Ok(true)
    })
}

async fn forward_unwritten(
    shared: &Shared,
    id: &str,
    sender: mpsc::Sender<Envelope>,
    unwritten: Vec<Envelope>,
) {
    let mut envelopes = unwritten.into_iter();
    while let Some(envelope) = envelopes.next() {
        if envelope.node != id {
            let Ok(mut guard) = shared.lock() else { return };
            let online = guard
                .1
                .get(id)
                .is_some_and(|entry| entry.sender.same_channel(&sender))
                && guard.0.get_node(&envelope.node).is_ok_and(|node| {
                    node.parent_id.as_deref() == Some(id)
                        && node.status == storage::NodeStatus::Online
                });
            if !online {
                let (store, _, subscribers, ..) = &mut *guard;
                recover_unwritten(store, subscribers, id, &[envelope]);
                continue;
            }
        }
        if let Err(error) = sender.send(envelope).await {
            eprintln!("replacement delivery failed for node {id}");
            if let Ok(mut guard) = shared.lock() {
                let remaining: Vec<_> = std::iter::once(error.0).chain(envelopes).collect();
                let (store, _, subscribers, ..) = &mut *guard;
                recover_unwritten(store, subscribers, id, &remaining);
            }
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn configured_pwa_starts_and_stops_push_supervisor() {
        use super::*;
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("core");
        super::super::init::init(&dir, &["127.0.0.1".into()], now()).unwrap();
        let address = "127.0.0.1:0".parse().unwrap();
        let pwa = super::super::pwa::PwaConfig::for_tests(address, "node.example.ts.net");
        let server = start_with_pwa(Config { state_dir: dir, listen: address },
            vec![address], None, AnnouncementConfig::default(), None, Ok(Some(pwa)))
            .await.unwrap();
        assert!(!server.webpush_task.as_ref().unwrap().is_finished());
        tokio::time::timeout(Duration::from_secs(3), server.shutdown()).await.unwrap();
    }

    #[tokio::test]
    async fn no_pwa_configuration_does_not_start_push_or_create_key() {
        use super::*;
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("core");
        super::super::init::init(&dir, &["127.0.0.1".into()], now()).unwrap();
        let store = Store::open(dir.join("core.db")).unwrap();
        store.conn.execute("INSERT INTO nodes(id,display_name,os,user,host,fingerprint,role,status,bound_at)
            VALUES('p','p','ios','u','h','f','control','offline',1)", []).unwrap();
        store.set_push_subscription("p", b"sealed", now()).unwrap();
        let address = "127.0.0.1:0".parse().unwrap();
        let server = start_with_pwa(Config { state_dir: dir.clone(), listen: address },
            vec![address], None, AnnouncementConfig::default(), None, Ok(None)).await.unwrap();
        assert!(server.webpush_task.is_none());
        #[cfg(unix)]
        {
            assert!(!dir.join("backups/keys.json").exists());
            assert!(!server.backup_task.is_finished());
        }
        assert!(!dir.join("pwa").exists());
        tokio::time::timeout(Duration::from_secs(3), server.shutdown()).await.unwrap();
    }

    #[tokio::test]
    async fn damaged_next_clears_live_offer() {
        use super::*;
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("core");
        let now = chrono::Utc::now().timestamp();
        super::super::init::init(&dir, &["127.0.0.1".into()], now).unwrap();
        let ca = nova_pki::Ca::load(&dir.join("ca")).unwrap();
        let next = nova_pki::Ca::generate_next(now + 60, &ca).unwrap();
        next.save_next(&dir.join("ca")).unwrap();
        let trust = Arc::new(Mutex::new(super::super::trust::TrustState::with_offer(
            ca.sign_offer(next.cert_der()).unwrap(),
        )));
        let node = storage::Node {
            id: "maple".into(), display_name: "Maple".into(), parent_id: None,
            os: "linux".into(), user: "user".into(), host: "host".into(),
            fingerprint: "fingerprint".into(), role: storage::Role::Node,
            status: storage::NodeStatus::Offline, bound_at: now,
            last_seen: None, client_version: None, inventory_json: None,
        };
        assert!(trust.lock().unwrap().offer_for(17, &node).is_some());
        let shared: Shared = Arc::new(Mutex::new((
            Store::open(dir.join("core.db")).unwrap(), HashMap::new(), HashMap::new(),
            HashSet::new(), DISPATCH_SEND_TIMEOUT, HashMap::new(), INVENTORY_TIMEOUT,
            HashMap::new(), tokio::sync::broadcast::channel(4).0, mpsc::channel(4).0,
        )));
        std::fs::write(dir.join("ca/next/ca.key"), b"damaged").unwrap();
        prepare_ca(&dir, now, true, false, &trust, &shared).await;
        assert!(trust.lock().unwrap().offer_for(17, &node).is_none());
    }

    #[test]
    fn notice_state_respects_clock_and_expiry() {
        let now = 1_800_000_000;
        assert_eq!(super::notice_state(now + 7 * 86_400 + 1, true, now, false), Some(false));
        assert_eq!(super::notice_state(now + 7 * 86_400, true, now, true), Some(true));
        assert_eq!(super::notice_state(now + 7 * 86_400, true, now, false), None);
        assert_eq!(super::notice_state(now + 365 * 86_400, false, now, true), None);
    }

    #[tokio::test]
    async fn proxy_remains_available_during_brain_drain_and_stops_with_open_stream() {
        use super::*;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_addr = upstream.local_addr().unwrap();
        let upstream_task = tokio::spawn(async move {
            let (mut socket, _) = upstream.accept().await.unwrap();
            let mut input = [0; 4096]; assert_ne!(socket.read(&mut input).await.unwrap(), 0);
            socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n4\r\ndata\r\n").await.unwrap();
            assert_eq!(socket.read(&mut input).await.unwrap(), 0);
        });
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap(); let address = listener.local_addr().unwrap();
        let resolve: super::super::mcp_proxy::Resolver = Arc::new(move |_| Some(super::super::mcp_proxy::Upstream { url: format!("http://{upstream_addr}/"), headers: vec![], secret_values: vec![], guard_home_assistant: false, audit_blocked: None }));
        let (proxy_stop, proxy_rx) = watch::channel(false);
        let proxy = tokio::spawn(super::super::mcp_proxy::serve(listener, "token".into(), resolve, proxy_rx));
        let (brain_tx, brain_rx) = watch::channel(None::<crate::brain::client::BrainClient>);
        assert!(tokio::time::timeout_at(tokio::time::Instant::now() - Duration::from_secs(1), std::future::pending::<()>()).await.is_err());
        let shutdown = tokio::spawn(shutdown_proxy_after_brain(brain_rx, proxy_stop, proxy));
        let mut client = tokio::net::TcpStream::connect(address).await.unwrap();
        client.write_all(b"GET /mcp/id HTTP/1.1\r\nHost: local\r\nX-Nova-Proxy-Token: token\r\n\r\n").await.unwrap();
        let mut response = [0; 4096]; let n = tokio::time::timeout(Duration::from_secs(2), client.read(&mut response)).await.unwrap().unwrap();
        assert!(response[..n].starts_with(b"HTTP/1.1 200"));
        assert!(!shutdown.is_finished());
        drop(brain_tx);
        tokio::time::timeout(Duration::from_secs(2), shutdown).await.unwrap().unwrap();
        tokio::time::timeout(Duration::from_secs(2), upstream_task).await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn secret_changes_restart_only_for_changed_remote_resolvability() {
        use super::*;
        use crate::{secret_store::{Destination, SecretStore}, storage::{McpInput, McpStore, Store}};
        use std::collections::BTreeMap;
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open_in_memory().unwrap();
        SecretStore::new(&store,dir.path()).create("TOKEN","initial",vec![Destination::parse("https://example.com").unwrap()],"actor",1).unwrap();
        let input = McpInput { id:"one".into(),name:"server".into(),kind:"remote".into(),description:String::new(),enabled:true,command:None,args:vec![],url:Some("https://example.com/mcp".into()),env:BTreeMap::new(),headers:BTreeMap::from([("Authorization".into(),Some("${secret:TOKEN}".into()))]),network:true,binds:vec![],created_at:1,updated_at:1 };
        McpStore::new(&store,dir.path()).create(&input).unwrap();
        let shared: Shared = Arc::new(Mutex::new((store, HashMap::new(), HashMap::new(), HashSet::new(), DISPATCH_SEND_TIMEOUT, HashMap::new(), INVENTORY_TIMEOUT, HashMap::new(), tokio::sync::broadcast::channel(4).0, mpsc::channel(4).0)));
        for (value, destinations, expected) in [(Some("new-value"), vec!["https://example.com"], false), (None, vec![], true), (None, vec![], false), (None, vec!["https://example.com"], true)] {
            let restart = Arc::new(Notify::new());
            let (_tx, clients) = watch::channel(None);
            let turns = crate::services::turns::TurnHub::new().with_settings(dir.path().into(), restart.clone(), Arc::new(Notify::new()), clients);
            let message = Message::ControlSecretUpsert(nova_proto::ControlSecretUpsert { create:false, name:"TOKEN".into(), value:value.map(str::to_owned), destinations:destinations.into_iter().map(str::to_owned).collect() });
            assert!(control_secret(&shared,dir.path(),"tablet",&message,&turns).ok);
            assert_eq!(tokio::time::timeout(Duration::from_millis(100),restart.notified()).await.is_ok(), expected);
        }
    }

    #[test]
    fn proxy_resolution_supplies_bare_values_and_marks_use() {
        use crate::{services::secret_store::{Destination,SecretStore},storage::{McpInput,McpStore,Store}};
        use std::collections::BTreeMap;
        let dir=tempfile::tempdir().unwrap(); let db=Store::open_in_memory().unwrap(); let vault=SecretStore::new(&db,dir.path());
        vault.create("TOKEN","bare-value",vec![Destination::parse("https://example.com").unwrap()],"test",1).unwrap();
        let input=McpInput { id:"one".into(),name:"one".into(),kind:"remote".into(),description:String::new(),enabled:true,command:None,args:vec![],url:Some("https://example.com/mcp".into()),env:BTreeMap::new(),headers:BTreeMap::from([("Authorization".into(),Some("prefix-${secret:TOKEN}-suffix".into()))]),network:true,binds:vec![],created_at:1,updated_at:1 };
        McpStore::new(&db,dir.path()).create(&input).unwrap();
        let mut failures=BTreeMap::new(); let mut usage_failures=Default::default(); let resolved=super::proxy_resolve(&db,dir.path(),"one",&mut failures,&mut usage_failures).unwrap(); assert_eq!(resolved.secret_values,["bare-value"]); assert_eq!(resolved.headers[0].1,"prefix-bare-value-suffix");
        let first=vault.get("TOKEN").unwrap().last_used_at.expect("usage timestamp"); super::proxy_resolve(&db,dir.path(),"one",&mut failures,&mut usage_failures).unwrap(); assert_eq!(vault.get("TOKEN").unwrap().last_used_at,Some(first));
        vault.update("TOKEN",None,Some(vec![]),"test",2).unwrap(); assert!(super::proxy_resolve(&db,dir.path(),"one",&mut failures,&mut usage_failures).is_none()); assert_eq!(failures["one"],"El secreto TOKEN no está aprobado para https://example.com:443");
    }
    #[test]
    fn proxy_resolution_survives_usage_write_failure() {
        use crate::{services::secret_store::{Destination,SecretStore},storage::{McpInput,McpStore,Store}};
        use std::collections::BTreeMap;
        let dir=tempfile::tempdir().unwrap(); let path=dir.path().join("db"); let db=Store::open(&path).unwrap(); let vault=SecretStore::new(&db,dir.path()); vault.create("TOKEN","bare-value",vec![Destination::parse("https://example.com").unwrap()],"test",1).unwrap();
        let input=McpInput{id:"one".into(),name:"one".into(),kind:"remote".into(),description:String::new(),enabled:true,command:None,args:vec![],url:Some("https://example.com".into()),env:BTreeMap::new(),headers:BTreeMap::from([("Authorization".into(),Some("${secret:TOKEN}".into()))]),network:true,binds:vec![],created_at:1,updated_at:1}; McpStore::new(&db,dir.path()).create(&input).unwrap();
        let readonly=Store::open_read_only(&path).unwrap(); let result=super::proxy_resolve(&readonly,dir.path(),"one",&mut BTreeMap::new(),&mut Default::default()).unwrap(); assert_eq!(result.secret_values,["bare-value"]); assert_eq!(vault.get("TOKEN").unwrap().last_used_at,None);
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn ipc_symlinks_refuse_start_without_changing_target() {
        use super::*;
        use std::{fs, os::unix::fs::{symlink, PermissionsExt}};
        for component in ["ipc", "brain"] {
            let temp = tempfile::tempdir().unwrap(); let state = temp.path().join("state");
            crate::daemon::init::init(&state, &["127.0.0.1".into()], now()).unwrap();
            let outside = temp.path().join("outside"); fs::create_dir(&outside).unwrap();
            fs::set_permissions(&outside, fs::Permissions::from_mode(0o755)).unwrap();
            let link = if component == "brain" { state.join("brain") } else { fs::create_dir(state.join("brain")).unwrap(); state.join("brain/ipc") };
            symlink(&outside, link).unwrap();
            let result = start(Config { state_dir: state.clone(), listen:"127.0.0.1:0".parse().unwrap() }).await;
            let error = match result { Ok(server) => { server.shutdown().await; None }, Err(error) => Some(error.to_string()) };
            let error = error.unwrap_or_else(|| panic!("{component} symlink was accepted"));
            assert!(error.contains("cannot prepare brain IPC directory without following links"), "{error}");
            assert_eq!(fs::metadata(&outside).unwrap().permissions().mode() & 0o777, 0o755);
            assert!(!state.join("operator.sock").exists());
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn symlinked_state_directory_starts() {
        use super::*;
        use std::{fs, os::unix::fs::{symlink, PermissionsExt}};
        let temp = tempfile::tempdir().unwrap(); let state = temp.path().join("state");
        crate::daemon::init::init(&state, &["127.0.0.1".into()], now()).unwrap();
        fs::create_dir(state.join("brain")).unwrap(); fs::set_permissions(state.join("brain"), fs::Permissions::from_mode(0o755)).unwrap();
        let alias = temp.path().join("alias"); symlink(&state, &alias).unwrap();
        let server = start(Config { state_dir: alias.clone(), listen:"127.0.0.1:0".parse().unwrap() }).await.unwrap();
        assert_eq!(fs::metadata(state.join("brain")).unwrap().permissions().mode() & 0o777, 0o755);
        assert_eq!(fs::metadata(state.join("brain/ipc")).unwrap().permissions().mode() & 0o777, 0o700);
        assert!(alias.join("brain/ipc/operator.sock").exists());
        server.shutdown().await;
    }

    #[tokio::test]
    async fn brain_timeout_keeps_real_node_delivery_running() {
        use super::*;
        use base64::{Engine, engine::general_purpose::STANDARD};
        use nova_link::{Dialer, Event};
        use nova_pki::{Ca, PkiKey};
        use nova_proto::*;
        use crate::storage::{Certificate, Node, NodeStatus, Role};
        let tmp = tempfile::tempdir().unwrap(); let dir = tmp.path().join("state");
        let now = super::now();
        crate::daemon::init::init(&dir, &["127.0.0.1".into()], now).unwrap();
        let ca = Ca::load(&dir.join("ca")).unwrap(); let key = PkiKey::generate().unwrap();
        let cert = ca.issue_client(&key.csr_der().unwrap(), "node", nova_pki::Role::Node, now).unwrap();
        let store = Store::open(dir.join("core.db")).unwrap();
        store.insert_node(&Node { id:"node".into(), display_name:"node".into(), parent_id:None, os:"linux".into(), user:"u".into(), host:"h".into(), fingerprint:key.spki_fingerprint(), role:Role::Node, status:NodeStatus::Offline, bound_at:now, last_seen:None, client_version:None, inventory_json:None }).unwrap();
        store.insert_certificate(&Certificate { serial:cert.serial.clone(), node_id:"node".into(), role:Role::Node, fingerprint:key.spki_fingerprint(), bundle_sent_at:Some(now), not_before:cert.not_before, not_after:cert.not_after, revoked_at:None, revoke_reason:None }).unwrap();
        let server = start_with_announcement_config(Config { state_dir:dir.clone(), listen:"127.0.0.1:0".parse().unwrap() }, AnnouncementConfig { idle:Duration::from_secs(3600) }).await.unwrap();
        let tls = nova_pki::client_config(ca.cert_der(), vec![cert.der.into()], &key).unwrap();
        let dial = Dialer::new(server.local_addr.to_string(), "127.0.0.1", Arc::new(tls), nova_link::Config::new("node"));
        let hello = Hello { node_id:"node".into(), client_version:"1".into(), protocol_version:1, os:"linux".into(), child_nodes:vec![], protocol_minor:PROTOCOL_MINOR, app:None, capabilities:None };
        let (mut node,_) = dial.connect(&hello, Some(1)).await.unwrap();
        let (release, wait) = tokio::sync::oneshot::channel();
        let node_task = tokio::spawn(async move {
            let mut wait = Some(wait); let mut bytes = Vec::new();
            loop {
                let Event::Message(e) = tokio::time::timeout(Duration::from_secs(5), node.next()).await.unwrap().unwrap() else { continue };
                let reply = match e.message {
                    Message::SessionList(_) => Message::SessionListResult(SessionListResult { sessions:vec![SessionInfo { id:"agent".into(), title:"agent".into(), cwd:"/workspace".into(), state:"idle".into(), since:serde_json::json!(0) }] }),
                    Message::FileOffer(o) => { wait.take().unwrap().await.unwrap(); Message::FileAccept(FileAccept { transfer_id:o.transfer_id, offset:0 }) },
                    Message::FileChunk(c) => { bytes.extend(STANDARD.decode(&c.data).unwrap()); Message::FileAck(FileAck { transfer_id:c.transfer_id, offset:bytes.len() as u64 }) },
                    Message::FileDone(d) => Message::FileResult(FileResult { transfer_id:d.transfer_id,ok:true,path:Some("/workspace/.nova/recibidos/doc.pdf".into()),error:None }),
                    Message::SessionSend(s) => { assert_eq!(s.session,"agent"); assert!(s.message.contains("/workspace/.nova/recibidos/doc.pdf")); Message::SessionSendResult(SessionSendResult { accepted:true }) },
                    _ => continue,
                };
                let done = matches!(reply,Message::SessionSendResult(_));
                node.send(&Envelope::new("reply","node",Some(e.id),reply)).await.unwrap();
                if done { return bytes; }
            }
        });
        let work = dir.join("brain/root/work"); std::fs::create_dir_all(&work).unwrap(); std::fs::write(work.join("doc.pdf"),b"hello").unwrap();
        let request = serde_json::json!({"id":1,"action":"send","to":"node:node","path":"doc.pdf","session":"agent"});
        let response = tokio::time::timeout(Duration::from_secs(2),
            super::super::file_ops::operator_send_with_wait(&server.shared, &dir, &request,
                Duration::from_millis(50), None)).await.expect("operator did not stop waiting");
        let db = rusqlite::Connection::open(dir.join("core.db")).unwrap();
        let transfer_id: String = db.query_row("SELECT id FROM file_transfers WHERE session='agent'", [], |row| row.get(0)).unwrap();
        assert_eq!(response["ok"],false); assert_eq!(response["error"]["message"],format!("La entrega sigue en curso (transferencia {transfer_id})"));
        release.send(()).unwrap(); assert_eq!(node_task.await.unwrap(),b"hello");
        server.shutdown().await;
    }

    #[tokio::test]
    async fn file_store_done_verifies_without_shared_lock() {
        use super::*;
        use base64::{Engine, engine::general_purpose::STANDARD};
        use sha2::{Digest, Sha256};
        use nova_proto::{FileOffer, FileParty, FilePartyKind, FileChunk, FileDone};
        let dir = tempfile::tempdir().unwrap();
        let shared: Shared = Arc::new(Mutex::new((Store::open_in_memory().unwrap(), HashMap::new(), HashMap::new(), HashSet::new(), DISPATCH_SEND_TIMEOUT, HashMap::new(), INVENTORY_TIMEOUT, HashMap::new(), tokio::sync::broadcast::channel(4).0, mpsc::channel(4).0)));
        let sender = FileParty { kind:FilePartyKind::Control, id:Some("sender".into()) };
        let offer = FileOffer { transfer_id:"lock-test".into(), name:"test".into(), size:4, sha256:format!("{:x}",Sha256::digest(b"data")), mime:"text/plain".into(), from:sender.clone(), to:FileParty { kind:FilePartyKind::Core, id:None }, path:None, conversation:None, session:None, note:None };
        assert!(matches!(file_request(&shared,dir.path(),sender.clone(),&Message::FileOffer(offer)),Message::FileAccept(_)));
        assert!(matches!(file_request(&shared,dir.path(),sender.clone(),&Message::FileChunk(FileChunk { transfer_id:"lock-test".into(), offset:0, data:STANDARD.encode(b"data") })),Message::FileAck(_)));
        let observed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let seen = observed.clone(); let weak = Arc::downgrade(&shared);
        *crate::services::file_store::VERIFY_HOOK.lock().unwrap() = Some(Box::new(move |id| { if id == "lock-test" { seen.store(weak.upgrade().unwrap().try_lock().is_ok(), std::sync::atomic::Ordering::SeqCst); } }));
        let result = file_request(&shared,dir.path(),sender,&Message::FileDone(FileDone { transfer_id:"lock-test".into() }));
        *crate::services::file_store::VERIFY_HOOK.lock().unwrap() = None;
        assert!(matches!(result,Message::FileResult(nova_proto::FileResult { ok:true, .. })));
        assert!(observed.load(std::sync::atomic::Ordering::SeqCst), "shared lock held during verification");

        let store_guard=shared.lock().unwrap();
        let store=crate::services::file_store::FileStore::new(&store_guard.0,dir.path());
        let snapshot=store.get("lock-test").unwrap();
        assert_eq!(snapshot.state,"received");
        drop(store_guard);
    }
    #[tokio::test]
    async fn file_store_concurrent_delivery_triggers_deliver_once() {
        use super::*;
        use base64::{Engine, engine::general_purpose::STANDARD};
        use sha2::{Digest, Sha256};
        use nova_proto::{FileOffer, FileParty, FilePartyKind, FileAccept, FileAck, FileResult};
        let dir = tempfile::tempdir().unwrap();
        let db = Store::open_in_memory().unwrap();
        let store = crate::services::file_store::FileStore::new(&db, dir.path());
        let from = FileParty { kind:FilePartyKind::Control, id:Some("sender".into()) };
        let to = FileParty { kind:FilePartyKind::Control, id:Some("test".into()) };
        let offer = FileOffer { transfer_id:"concurrent".into(), name:"test.txt".into(), size:1, sha256:format!("{:x}",Sha256::digest(b"x")), mime:"text/plain".into(), from:from.clone(), to, path:None, conversation:None, session:None, note:None };
        store.offer(&offer, from).unwrap(); store.chunk("concurrent",0,&STANDARD.encode(b"x")).unwrap(); store.done("concurrent").unwrap();
        let (sender, mut receiver) = mpsc::channel(8);
        let shared: Shared = Arc::new(Mutex::new((db, HashMap::new(), HashMap::new(), HashSet::new(), DISPATCH_SEND_TIMEOUT, HashMap::new(), INVENTORY_TIMEOUT,
            HashMap::from([("test".into(), ControlEntry { id:"test".into(), minor:8, quiet_last: None, sender, file_replies:HashMap::new(), replaced:Arc::new(Notify::new()), revoked:Arc::new(Notify::new()), desktop_drop_logged:false, lag_test:Arc::new(LagTest::default()), schedule_voice:None, notice_connection:0, notice_started:Default::default() })]), tokio::sync::broadcast::channel(4).0, mpsc::channel(4).0)));
        let first = tokio::spawn({ let shared=shared.clone(); let dir=dir.path().to_owned(); async move { super::super::file_ops::deliver_to_control(&shared,&dir,"concurrent").await } });
        let first_offer = receiver.recv().await.unwrap();
        assert_eq!(super::super::file_ops::deliver_to_control(&shared,dir.path(),"concurrent").await.unwrap(), None);
        assert!(receiver.try_recv().is_err());
        let reply = |request: Envelope, message: Message| {
            let response = Envelope::new("reply", "test", Some(request.id.clone()), message);
            shared.lock().unwrap().7.get_mut("test").unwrap().file_replies.remove(&request.id).unwrap().send(response).unwrap();
        };
        reply(first_offer, Message::FileAccept(FileAccept { transfer_id:"concurrent".into(), offset:0 }));
        let chunk = receiver.recv().await.unwrap();
        assert!(matches!(chunk.message, Message::FileChunk(_)));
        reply(chunk, Message::FileAck(FileAck { transfer_id:"concurrent".into(), offset:1 }));
        let done = receiver.recv().await.unwrap();
        assert!(matches!(done.message, Message::FileDone(_)));
        reply(done, Message::FileResult(FileResult { transfer_id:"concurrent".into(), ok:true, path:Some("/inbox/test.txt".into()), error:None }));
        assert_eq!(first.await.unwrap().unwrap().as_deref(), Some("/inbox/test.txt"));
        assert!(receiver.try_recv().is_err());
        assert!(super::super::file_ops::deliver_to_control(&shared,dir.path(),"concurrent").await.is_err(), "completed delivery must release its in-flight guard");
        assert_eq!(crate::services::file_store::FileStore::new(&shared.lock().unwrap().0,dir.path()).get("concurrent").unwrap().state,"delivered");
    }

    #[tokio::test]
    async fn file_store_delivery_failure_logs_id_and_error() {
        use super::*;
        const CHILD: &str = "NOVA_DELIVERY_LOG_TEST_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "daemon::serve::tests::file_store_delivery_failure_logs_id_and_error", "--nocapture"])
                .env(CHILD, "1").output().unwrap();
            assert!(output.status.success());
            let stderr = String::from_utf8(output.stderr).unwrap();
            assert!(stderr.contains("files: entrega missing falló: Transferencia no encontrada"), "{stderr}");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let shared: Shared = Arc::new(Mutex::new((Store::open_in_memory().unwrap(), HashMap::new(), HashMap::new(), HashSet::new(), DISPATCH_SEND_TIMEOUT, HashMap::new(), INVENTORY_TIMEOUT, HashMap::new(), tokio::sync::broadcast::channel(4).0, mpsc::channel(4).0)));
        assert!(super::super::file_ops::deliver_to_control(&shared,dir.path(),"missing").await.is_err());
    }

    async fn scheduled_wedged_restart(cancel: bool) {
        use super::*;
        use crate::daemon::scheduler::ScheduledBrain;
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let (brain, fake) = tokio::io::duplex(8192);
        let (read, write) = tokio::io::split(brain);
        let client = crate::brain::client::BrainClient::new(read, write);
        let (read, mut write) = tokio::io::split(fake);
        let mut lines = BufReader::new(read).lines();
        let (_tx, clients) = watch::channel(Some(client));
        let restart = Arc::new(Notify::new());
        let turns = crate::services::turns::TurnHub::new().with_settings(std::path::PathBuf::new(), restart.clone(), Arc::new(Notify::new()), clients.clone());
        let sources = BrainSources { clients, client_override: Arc::new(Mutex::new(None)), restart: restart.clone(), status: watch::channel(crate::brain::supervisor::BrainStatus::Ready).1, fallback: watch::channel(None).0, model_transactions: Arc::new(tokio::sync::Semaphore::new(1)), model_panic: Arc::new(std::sync::atomic::AtomicBool::new(false)), turns: turns.clone() };
        let mut task = tokio::spawn(async move { sources.ask("scheduled".into(), Duration::from_millis(50)).await });
        let prompt: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        write.write_all(format!("{}\n", serde_json::json!({"type":"response","id":prompt["id"],"success":true,"data":{"disposition":"started"}})).as_bytes()).await.unwrap();
        turns.request_settings_restart();
        assert!(tokio::time::timeout(Duration::from_millis(10), restart.notified()).await.is_err());
        if cancel { task.abort(); assert!(task.await.unwrap_err().is_cancelled()); }
        else { assert!(matches!(tokio::time::timeout(Duration::from_secs(1), &mut task).await.unwrap().unwrap(), Err(crate::brain::client::BrainError::Timeout))); }
        tokio::time::timeout(Duration::from_secs(1), restart.notified()).await.expect("scheduled lease must release pending restart");
    }

    #[tokio::test]
    async fn scheduled_wedged_settle_releases_restart() { scheduled_wedged_restart(false).await; }
    #[tokio::test]
    async fn scheduled_cancel_releases_restart() { scheduled_wedged_restart(true).await; }

    #[cfg(unix)]
    #[tokio::test]
    async fn scheduled_executor_defers_mcp_and_settings_restarts() {
        use super::*;
        use crate::daemon::scheduler::ScheduledBrain;
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        for mode in 0..3 {
            let (brain, fake) = tokio::io::duplex(8192);
            let (read, write) = tokio::io::split(brain);
            let client = crate::brain::client::BrainClient::new(read, write);
            let (read, mut write) = tokio::io::split(fake);
            let mut lines = BufReader::new(read).lines();
            let (_tx, clients) = watch::channel(Some(client));
            let restart = Arc::new(Notify::new());
            let turns = crate::services::turns::TurnHub::new().with_settings(std::path::PathBuf::new(), restart.clone(), Arc::new(Notify::new()), clients.clone());
            let sources = BrainSources { clients, client_override: Arc::new(Mutex::new(None)), restart: restart.clone(), status: watch::channel(crate::brain::supervisor::BrainStatus::Ready).1, fallback: watch::channel(None).0, model_transactions: Arc::new(tokio::sync::Semaphore::new(1)), model_panic: Arc::new(std::sync::atomic::AtomicBool::new(false)), turns: turns.clone() };
            let task = tokio::spawn(async move { sources.ask("scheduled".into(), Duration::from_secs(2)).await });
            let prompt: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            write.write_all(format!("{}\n", serde_json::json!({"type":"response","id":prompt["id"],"success":true,"data":{"disposition":"started"}})).as_bytes()).await.unwrap();
            match mode { 0 => turns.request_settings_restart(), 1 => super::super::mcp_ops::on_mcp_changed(&turns), _ => resolver_restart(&turns) }
            assert!(tokio::time::timeout(Duration::from_millis(100), restart.notified()).await.is_err());
            write.write_all(b"{\"type\":\"agent_settled\",\"aborted\":false}\n").await.unwrap();
            let last: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            write.write_all(format!("{}\n", serde_json::json!({"type":"response","id":last["id"],"success":true,"data":{"text":"done"}})).as_bytes()).await.unwrap();
            assert_eq!(task.await.unwrap().unwrap(), "done");
            tokio::time::timeout(Duration::from_secs(1), restart.notified()).await.unwrap();
            assert!(tokio::time::timeout(Duration::from_millis(100), restart.notified()).await.is_err());
        }
    }

    #[test]
    fn attention_change_question_for_minor() {
        let item: nova_proto::ControlAttentionItem = serde_json::from_value(serde_json::json!({
            "id":1,"node":"node","session":"s","kind":"needs_you","title":"question","cwd":"/tmp",
            "since":1,"created_at":1,"updated_at":1,
            "question":{"multi":true,"free_text":false,"descriptions":[null],"checked":[false]}
        })).unwrap();
        let change = nova_proto::ControlAttentionChanged {
            counts: nova_proto::ControlAttentionCounts { needs_you:1, failed:0, finished:0, notice:0, attention:1 },
            item: Some(item.clone()), resolved_ids: vec![],
        };
        for (minor, expected) in [(nova_proto::QUESTION_MINOR - 1, false), (nova_proto::QUESTION_MINOR, true)] {
            let mut change = change.clone();
            super::question_for_minor(change.item.as_mut().unwrap(), minor);
            let mut expected_item = item.clone();
            if !expected { expected_item.question = None; }
            assert_eq!(change.item, Some(expected_item));
        }
    }

    #[test]
    fn withdrawn_question_preserves_outcome_and_other_speech() {
        let mut queue = std::collections::VecDeque::from([(0, "answered".into(), None), (0, "withdrawn".into(), Some(2)), (4, "conversation".into(), None), (0, "other".into(), Some(3))]);
        super::remove_withdrawn_speech(&mut queue, &[2]);
        assert_eq!(queue.into_iter().map(|(_, text, _)| match text { super::SpeechSource::Full(text) => text, _ => unreachable!() }).collect::<Vec<_>>(), vec!["answered", "conversation", "other"]);
    }
    #[test]
    fn withdrawal_end_full_queue_does_not_close_or_disconnect() {
        let (sender, mut receiver) = tokio::sync::mpsc::channel(1);
        sender.try_send(super::speak_end(1, None)).unwrap();
        let mut pending = None;
        assert!(super::queue_speak_end(&sender, &mut pending, 2, "superseded"));
        assert_eq!(receiver.try_recv().unwrap().message.type_name(), "control.speak.end");
        assert!(super::flush_speak_end(&sender, &mut pending));
        let end = receiver.try_recv().expect("full queue must retain superseded speak.end");
        assert!(matches!(end.message, nova_proto::Message::ControlSpeakEnd(e) if e.stream_id == 2 && e.reason.as_deref() == Some("superseded")));
    }
    use super::*;

    #[tokio::test]
    async fn speak_start_clamps_multibyte_text_but_synthesizes_all_of_it() {
        use crate::services::speech::wyoming::{read_event, write_event};
        use tokio::io::BufReader;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut config = crate::services::speech::SpeechConfig::default();
        config.tts.endpoint = format!("tcp://{}", listener.local_addr().unwrap());
        let text = "ñ".repeat(nova_proto::MAX_CONTROL_TEXT_BYTES / 2 + 1);
        let expected = text.clone();
        let server = tokio::spawn(async move {
            let mut observed = String::new();
            while observed.len() < expected.len() {
                let (stream, _) = listener.accept().await.unwrap();
                let (r, mut w) = stream.into_split();
                let event = read_event(&mut BufReader::new(r)).await.unwrap();
                observed.push_str(event.data["text"].as_str().unwrap());
                write_event(&mut w, "audio-start", serde_json::json!({"rate":16000,"width":2,"channels":1}), &[]).await.unwrap();
                write_event(&mut w, "audio-chunk", serde_json::json!({}), &[0, 0, 0, 0]).await.unwrap();
                write_event(&mut w, "audio-stop", serde_json::json!({}), &[]).await.unwrap();
            }
            assert_eq!(observed, expected);
        });
        let (tx, mut rx) = mpsc::channel(8);
        let task = tokio::spawn(speak_audio(Arc::new(crate::services::speech::SpeechService::new(config)), tx, 1, 1, text.clone().into(), 4096, Arc::new(std::sync::atomic::AtomicUsize::new(0)), false));
        let mut frames = 0;
        while let Some(item) = rx.recv().await {
            match item {
                SpeakOut::Msg(_, envelope) => if let Message::ControlSpeakStart(start) = envelope.message {
                    assert!(start.text.len() <= nova_proto::MAX_CONTROL_TEXT_BYTES);
                    assert!(text.starts_with(&start.text));
                },
                SpeakOut::Frame(_) => frames += 1,
                SpeakOut::Done(_) => break,
            }
        }
        assert!(frames > 1); task.await.unwrap(); server.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn foreign_run_longer_than_330_seconds_is_not_aborted() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let (speaker, brain_tx, stop) = test_announcement_speaker(Duration::from_secs(1));
        let (stream, peer) = tokio::io::duplex(8192);
        let (read, write) = tokio::io::split(stream);
        let client = crate::brain::client::BrainClient::new(read, write);
        brain_tx.send_replace(Some(client.clone()));
        let (read, mut write) = tokio::io::split(peer);
        let mut lines = BufReader::new(read).lines();
        let prompt = tokio::spawn(async move { client.command(serde_json::json!({"type":"prompt","message":"long"})).await });
        let request: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        write.write_all(format!("{}\n", serde_json::json!({"type":"response","id":request["id"],"success":true,"data":{"disposition":"started"}})).as_bytes()).await.unwrap();
        prompt.await.unwrap().unwrap();
        let settle = tokio::spawn(async move {
            settle_brain(&speaker.brain, &Mutex::new(Duration::from_secs(10)), &Mutex::new(MAX_FOREIGN_RUN_WAIT), &std::sync::atomic::AtomicBool::new(false), &Notify::new(), speaker.shutdown).await
        });
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_secs(331)).await;
        tokio::task::yield_now().await;
        assert!(!settle.is_finished(), "foreign run was aborted prematurely");
        assert!(tokio::time::timeout(Duration::from_millis(1), lines.next_line()).await.is_err(), "unexpected abort command");
        write.write_all(b"{\"type\":\"agent_settled\",\"aborted\":false}\n").await.unwrap();
        assert!(tokio::time::timeout(Duration::from_secs(1), settle).await.unwrap().unwrap().unwrap().0.is_some());
        drop(stop);
    }

    #[tokio::test]
    async fn inflight_guard_releases_id_on_panic() {
        let ids = Arc::new(Mutex::new(std::collections::HashSet::from(["same".to_string()])));
        let guard = InFlightGuard { ids: ids.clone(), id: "same".into() };
        let result = tokio::spawn(async move { let _guard = guard; panic!("request panic"); }).await;
        assert!(result.unwrap_err().is_panic());
        assert!(ids.lock().unwrap().insert("same".into()));
    }

    struct TestEcho(mpsc::UnboundedSender<String>);
    impl crate::services::announcer::Speaker for TestEcho {
        fn speak(&self, prompt: String) -> mpsc::Receiver<crate::services::announcer::SpeakEvent> {
            self.0.send(prompt.clone()).unwrap();
            let (tx, rx) = mpsc::channel(1);
            tx.try_send(crate::services::announcer::SpeakEvent::Final { text: prompt, aborted: false }).unwrap();
            rx
        }
    }

    fn test_announcement_speaker(wait: Duration) -> (AnnouncerSpeaker, watch::Sender<Option<crate::brain::client::BrainClient>>, watch::Sender<bool>) {
        let (shared, _, _) = announcement_fixture(Store::open_in_memory().unwrap());
        let (brain_tx, brain_rx) = watch::channel(None);
        let (stop, shutdown) = watch::channel(false);
        (AnnouncerSpeaker { shared, brain: BrainSources { clients: brain_rx, client_override: Arc::new(Mutex::new(None)), restart: Arc::new(Notify::new()), status: watch::channel(crate::brain::supervisor::BrainStatus::NotSetUp).1, fallback: watch::channel(None).0, model_transactions: Arc::new(tokio::sync::Semaphore::new(1024)), model_panic: Arc::new(std::sync::atomic::AtomicBool::new(false)), turns: crate::services::turns::TurnHub::new() }, shutdown, brain_wait: wait }, brain_tx, stop)
    }

    #[tokio::test]
    async fn announcer_speaker_waits_for_brain() {
        use crate::services::announcer::{SpeakEvent, Speaker};
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let (speaker, brain_tx, _stop) = test_announcement_speaker(Duration::from_secs(1));
        let mut events = speaker.speak("hello".into());
        let (client, fake) = tokio::io::duplex(8192);
        let (r, w) = tokio::io::split(client);
        let client = crate::brain::client::BrainClient::new(r, w);
        let fake_task = tokio::spawn(async move {
            let (r, mut w) = tokio::io::split(fake);
            let mut lines = BufReader::new(r).lines();
            let prompt: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            for event in [
                serde_json::json!({"type":"response","id":prompt["id"],"success":true,"data":{"disposition":"started"}}),
                serde_json::json!({"type":"agent_settled","aborted":false}),
            ] { w.write_all(format!("{event}\n").as_bytes()).await.unwrap(); }
            let last: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            w.write_all(format!("{}\n", serde_json::json!({"type":"response","id":last["id"],"success":true,"data":{"text":"ok"}})).as_bytes()).await.unwrap();
        });
        tokio::time::sleep(Duration::from_millis(100)).await;
        brain_tx.send(Some(client)).unwrap();
        let mut final_seen = false;
        while let Some(event) = tokio::time::timeout(Duration::from_secs(2), events.recv()).await.unwrap() {
            match event {
                SpeakEvent::Final { text, aborted } => { assert_eq!(text, "ok"); assert!(!aborted); final_seen = true; }
                SpeakEvent::Error { code, message } => panic!("unexpected {code}: {message}"),
                SpeakEvent::Delta(_) => {}
            }
        }
        assert!(final_seen);
        fake_task.await.unwrap();
    }

    #[tokio::test]
    async fn announcer_speaker_uses_existing_override() {
        use crate::services::announcer::{SpeakEvent, Speaker};
        let (speaker, _brain_tx, _stop) = test_announcement_speaker(Duration::from_secs(30));
        let (client, fake) = tokio::io::duplex(8192);
        let (r, w) = tokio::io::split(client);
        *speaker.brain.client_override.lock().unwrap() = Some(crate::brain::client::BrainClient::new(r, w));
        drop(fake);
        let mut events = speaker.speak("hello".into());
        match tokio::time::timeout(Duration::from_secs(1), events.recv()).await.unwrap().unwrap() {
            SpeakEvent::Error { code, message } => { assert_eq!(code, "unavailable"); assert_eq!(message, "brain connection closed"); }
            _ => panic!("expected closed brain error"),
        }
        assert!(events.recv().await.is_none());
    }

    #[tokio::test]
    async fn announcer_speaker_brain_timeout() {
        use crate::services::announcer::{SpeakEvent, Speaker};
        let (speaker, _brain_tx, _stop) = test_announcement_speaker(Duration::from_millis(100));
        let mut events = speaker.speak("hello".into());
        assert!(tokio::time::timeout(Duration::from_millis(40), events.recv()).await.is_err());
        match tokio::time::timeout(Duration::from_secs(1), events.recv()).await.unwrap().unwrap() {
            SpeakEvent::Error { code, message } => { assert_eq!(code, "unavailable"); assert_eq!(message, "brain is not running (run nova-core brain setup)"); }
            _ => panic!("expected unavailable"),
        }
        assert!(events.recv().await.is_none());
    }

    #[tokio::test]
    async fn announcer_speaker_shutdown_during_brain_wait() {
        use crate::services::announcer::Speaker;
        let (speaker, _brain_tx, stop) = test_announcement_speaker(Duration::from_secs(30));
        let mut events = speaker.speak("hello".into());
        assert!(tokio::time::timeout(Duration::from_millis(40), events.recv()).await.is_err());
        stop.send(true).unwrap();
        assert!(tokio::time::timeout(Duration::from_secs(1), events.recv()).await.unwrap().is_none());
    }

    fn announcement_fixture(store: Store) -> (Shared, crate::storage::Attention, mpsc::Receiver<Envelope>) {
        let (row, _) = store.upsert_attention(&crate::storage::Attention { question: None,
            id: 0, node: "node".into(), session: "session".into(), kind: "needs_you".into(),
            title: "before".into(), cwd: "/tmp".into(), detail: None,
            question_id: Some("q1".into()), options: Some(vec!["old".into(), "skip".into()]),
            since: 1, created_at: 1, updated_at: 1, resolved_at: None, resolution: None,
        }).unwrap();
        let (sender, receiver) = mpsc::channel(2);
        let shared = Arc::new(Mutex::new((store, HashMap::new(), HashMap::new(), HashSet::new(),
            DISPATCH_SEND_TIMEOUT, HashMap::new(), INVENTORY_TIMEOUT,
            HashMap::from([("test".into(), ControlEntry { id: "test".into(), minor: 8, quiet_last: None, sender, file_replies: HashMap::new(), replaced: Arc::new(Notify::new()), revoked: Arc::new(Notify::new()), desktop_drop_logged: false, lag_test: Arc::new(LagTest::default()), schedule_voice: None, notice_connection: 0, notice_started: Default::default() })]),
            tokio::sync::broadcast::channel(4).0, mpsc::channel(4).0)));
        (shared, row, receiver)
    }

    #[test]
    fn quiet_broadcast_window_boundaries() {
        use chrono::TimeZone;
        use crate::services::quiet::{QuietSchedule, Target};
        let (shared, _, mut receiver) = announcement_fixture(Store::open_in_memory().unwrap());
        let mut guard = shared.lock().unwrap();
        guard.0.insert_node(&storage::Node {
            id: "test".into(), display_name: "test".into(), parent_id: None, os: "linux".into(),
            user: "u".into(), host: "h".into(), fingerprint: "test".into(),
            role: storage::Role::Control, status: storage::NodeStatus::Online, bound_at: 0,
            last_seen: None, client_version: None, inventory_json: None,
        }).unwrap();
        guard.7.get_mut("test").unwrap().minor = nova_proto::QUIET_MINOR;
        let before = chrono_tz::Europe::Madrid.with_ymd_and_hms(2027, 1, 4, 0, 0, 0).unwrap();
        super::super::quiet_ops::save_schedule(&guard.0, QuietSchedule {
            id: String::new(), name: "night".into(), days: vec![1], start: "01:00".into(),
            end: "02:00".into(), devices: vec![Target::All], enabled: true,
        }, "test", before).unwrap();
        for (hour, active) in [(0, false), (1, true), (2, false)] {
            let time = chrono_tz::Europe::Madrid.with_ymd_and_hms(2027, 1, 4, hour, 0, 0)
                .unwrap();
            super::super::quiet_ops::broadcast(&mut guard, time);
            let event = receiver.try_recv().unwrap();
            assert!(matches!(event.message, Message::ControlQuietChanged(r)
                if r.snapshot.state.active == active));
            super::super::quiet_ops::broadcast(&mut guard, time);
            assert!(receiver.try_recv().is_err());
        }
    }

    #[test]
    fn schedule_attention_routes_human_answer_and_broadcasts() {
        let (shared, _, _) = announcement_fixture(Store::open_in_memory().unwrap());
        let wake = Notify::new();
        let actor = crate::services::Actor::Control("test".into());
        let mut changes = shared.lock().unwrap().8.subscribe();
        let id = {
            let guard = shared.lock().unwrap();
            super::super::schedule_ops::request(&guard.0, &wake, &serde_json::json!({"action":"create", "name":"Prueba", "instruction":"Hazlo", "cron":"0 7 * * *"}), "mcp", now())["attention_id"].as_i64().unwrap()
        };
        assert!(schedule_attention_answer(&shared, &wake, &actor, id, "allow").unwrap().is_ok());
        assert_eq!(shared.lock().unwrap().0.list_scheduled_tasks().unwrap().len(), 1);
        assert_eq!(changes.try_recv().unwrap().resolved_ids, vec![id]);
        assert!(schedule_attention_answer(&shared, &wake, &actor, id, "allow").unwrap().is_err());
    }

    #[test]
    fn schedule_maintenance_retains_schedule_ids_when_secret_expiry_fails() {
        let store = Store::open_in_memory().unwrap();
        let request = serde_json::json!({"action":"create", "name":"Prueba", "instruction":"Hazlo", "cron":"0 7 * * *"});
        let response = super::super::schedule_ops::request(&store, &Notify::new(), &request, "mcp", 1);
        let id = response["attention_id"].as_i64().unwrap();
        store.conn.execute("DROP TABLE pending_secret_proposals", []).unwrap();
        assert_eq!(schedule_maintenance(&store, 100000).unwrap(), (0, vec![id]));
        assert_eq!(store.get_attention(id).unwrap().resolution.as_deref(), Some("expired"));
    }

    #[test]
    fn schedule_maintenance_prunes_old_finished_runs_not_running_or_recent() {
        let store = Store::open_in_memory().unwrap();
        let task = storage::ScheduledTask { id:"one".into(), name:"Tarea".into(), instruction:"hazlo".into(), cron:"0 7 * * *".into(), enabled:true, deliver_ntfy:false, deliver_voice_device:None, voice_targets: vec![], deliver_conversation:false, created_at:1, updated_at:1, last_run_at:None, next_run_at:None };
        store.create_scheduled_task(&task).unwrap();
        for (id, started, status) in [("old", 1, "ok"), ("running", 1, "running"), ("recent", 2, "ok")] {
            store.insert_scheduled_run(&storage::ScheduledRun { id:id.into(), task_id:"one".into(), due_at:started, started_at:started, finished_at:if status == "running" { None } else { Some(started) }, status:status.into(), delayed:false, output:None, error:None }).unwrap();
        }
        assert_eq!(schedule_maintenance(&store, 90 * 86400 + 2).unwrap(), (1, vec![]));
        assert_eq!(store.list_scheduled_runs("one", 10).unwrap().len(), 2);
    }

    #[test]
    fn scheduled_manual_delivery_conversation_and_voice() {
        use crate::daemon::scheduler::{Executor, PendingExecutor};
        let (shared, _, mut chat) = announcement_fixture(Store::open_in_memory().unwrap());
        let (voice, mut spoken) = mpsc::channel(4);
        let enabled = Arc::new(std::sync::atomic::AtomicBool::new(true));
        shared.lock().unwrap().7.get_mut("test").unwrap().schedule_voice = Some((voice, enabled.clone()));
        let delivery = ScheduledDelivery { executor: PendingExecutor, shared };
        let mut task = storage::ScheduledTask { id:"ebad5172".into(), name:"Tarea".into(), instruction:"hazlo".into(), cron:"* * * * *".into(), enabled:true, deliver_ntfy:false, deliver_voice_device:None, voice_targets: vec![], deliver_conversation:false, created_at:1, updated_at:1, last_run_at:None, next_run_at:None };
        for device in [None, Some("test".into())] {
            task.deliver_voice_device = device;
            assert_eq!(delivery.deliver_manual(&task, "run", "resultado", Some("test")), None);
            assert!(matches!(chat.try_recv().unwrap().message, Message::ControlChatPush(push) if push.text.as_deref() == Some("resultado")));
            assert!(matches!(spoken.try_recv(), Ok(ScheduledVoice::Scheduled(text)) if text == "resultado"));
            assert!(spoken.try_recv().is_err());
        }
        task.deliver_voice_device = None;
        enabled.store(false, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(delivery.deliver_manual(&task, "run", "resultado", Some("test")), None);
        assert!(matches!(chat.try_recv().unwrap().message, Message::ControlChatPush(_)));
        assert!(spoken.try_recv().is_err());
    }

    #[test]
    fn scheduled_multiple_voice_targets_and_groups() {
        use crate::daemon::scheduler::{Executor, PendingExecutor};
        use nova_proto::VoiceTarget::{Device, Group};
        let (shared, _, _chat) = announcement_fixture(Store::open_in_memory().unwrap());
        let (one, mut one_rx) = mpsc::channel(4);
        let (two, mut two_rx) = mpsc::channel(4);
        let (sender, _other_chat) = mpsc::channel(4);
        {
            let mut guard = shared.lock().unwrap();
            guard.0.conn.execute("INSERT INTO voice_groups(id,name,devices_json,updated_at) VALUES ('home','Home','[\"test\",\"two\"]',0)", []).unwrap();
            guard.7.get_mut("test").unwrap().schedule_voice = Some((one, Arc::new(std::sync::atomic::AtomicBool::new(true))));
            guard.7.insert("two".into(), ControlEntry { id:"two".into(), minor:8, quiet_last:None, sender, file_replies:HashMap::new(), replaced:Arc::new(Notify::new()), revoked:Arc::new(Notify::new()), desktop_drop_logged:false, lag_test:Arc::new(LagTest::default()), schedule_voice:Some((two, Arc::new(std::sync::atomic::AtomicBool::new(true)))), notice_connection:0, notice_started:Default::default() });
        }
        let delivery = ScheduledDelivery { executor: PendingExecutor, shared: shared.clone() };
        let mut task = storage::ScheduledTask { id:"one".into(), name:"Tarea".into(), instruction:"hazlo".into(), cron:"* * * * *".into(), enabled:true, deliver_ntfy:false, deliver_voice_device:None, voice_targets:vec![], deliver_conversation:false, created_at:1, updated_at:1, last_run_at:None, next_run_at:None };
        task.set_voice_targets(vec![Group("home".into()), Device("test".into()), Device("two".into()), Device("absent".into()), Group("unknown".into())]);
        assert_eq!(delivery.deliver_manual(&task, "run", "resultado", Some("test")).as_deref(), Some("voz parcial: absent sin conexión"));
        assert!(matches!(one_rx.try_recv(), Ok(ScheduledVoice::Scheduled(text)) if text == "resultado"));
        assert!(matches!(two_rx.try_recv(), Ok(ScheduledVoice::Scheduled(text)) if text == "resultado"));
        assert!(one_rx.try_recv().is_err());
        assert!(two_rx.try_recv().is_err());
        task.set_voice_targets(vec![Device("absent".into())]);
        assert_eq!(delivery.deliver(&task, "run", "resultado").as_deref(), Some("voz: absent sin conexión"));
    }

    #[tokio::test]
    async fn scheduled_delivery_pushes_and_queues_only_for_selected_control() {
        use crate::daemon::scheduler::{Executor, Scheduler};
        struct Fake;
        impl Executor for Fake {
            fn run(&self, _: storage::ScheduledTask) -> std::pin::Pin<Box<dyn std::future::Future<Output = std::result::Result<String, String>> + Send + '_>> {
                Box::pin(async { Ok("resultado".into()) })
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("core.db");
        let (shared, _, mut chat) = announcement_fixture(Store::open(&path).unwrap());
        let (voice, mut spoken) = mpsc::channel(3);
        let enabled = Arc::new(std::sync::atomic::AtomicBool::new(true));
        shared.lock().unwrap().7.get_mut("test").unwrap().schedule_voice = Some((voice, enabled.clone()));
        let store = Arc::new(Mutex::new(Store::open(&path).unwrap()));
        let mut task = storage::ScheduledTask { id: "scheduled".into(), name: "Tarea".into(), instruction: "hazlo".into(), cron: "* * * * *".into(), enabled: true, deliver_ntfy: true, deliver_voice_device: Some("test".into()), voice_targets: vec![], deliver_conversation: true, created_at: 1, updated_at: 1, last_run_at: None, next_run_at: Some(1_700_000_100) };
        store.lock().unwrap().create_scheduled_task(&task).unwrap();
        let mut changes = shared.lock().unwrap().8.subscribe();
        let scheduler = Scheduler { store: store.clone(), executor: Arc::new(ScheduledDelivery { executor: Fake, shared: shared.clone() }) };
        scheduler.tick(1_700_000_100, false).await.unwrap();
        let Message::ControlChatPush(push) = chat.recv().await.unwrap().message else { panic!("expected chat push") };
        assert_eq!(push.text.as_deref(), Some("resultado"));
        assert_eq!(push.kind, nova_proto::ControlChatPushKind::Final);
        assert_eq!(push.origin, nova_proto::ControlChatOrigin::Nova);
        assert!(matches!(spoken.recv().await, Some(ScheduledVoice::Scheduled(text))
            if text == "resultado"));
        assert_eq!(changes.recv().await.unwrap().item.unwrap().kind, "finished");
        assert!(matches!(chat.try_recv().unwrap().message, Message::ControlScheduleChanged(_)));
        let run = store.lock().unwrap().list_scheduled_runs("scheduled", 1).unwrap().remove(0);
        assert_eq!(run.error, None);
        task = store.lock().unwrap().get_scheduled_task("scheduled").unwrap();
        task.deliver_ntfy = false;
        task.deliver_conversation = false;
        task.deliver_voice_device = Some("absent".into());
        task.next_run_at = Some(1_700_000_200);
        store.lock().unwrap().update_scheduled_task(&task).unwrap();
        scheduler.tick(1_700_000_200, false).await.unwrap();
        assert!(matches!(chat.try_recv().unwrap().message, Message::ControlScheduleChanged(_)));
        assert!(chat.try_recv().is_err());
        assert!(spoken.try_recv().is_err());
        let run = store.lock().unwrap().list_scheduled_runs("scheduled", 1).unwrap().remove(0);
        assert_eq!(run.error.as_deref(), Some("voz: absent sin conexión"));
        task.deliver_voice_device = Some("test".into());
        task.deliver_conversation = true;
        task.next_run_at = Some(1_700_000_300);
        enabled.store(false, std::sync::atomic::Ordering::SeqCst);
        drop(chat);
        store.lock().unwrap().update_scheduled_task(&task).unwrap();
        scheduler.tick(1_700_000_300, false).await.unwrap();
        let run = store.lock().unwrap().list_scheduled_runs("scheduled", 1).unwrap().remove(0);
        assert_eq!(run.error.as_deref(), Some("conversación: no entregado\nvoz: test con la voz desactivada"));
    }

    async fn discover_once(shared: Shared) -> crate::services::announcer::ItemEvent {
        let (tx, mut rx) = mpsc::channel(1);
        let (stop, shutdown) = watch::channel(false);
        let feed = tokio::spawn(attention_feed(shared, tx, shutdown));
        let event = tokio::time::timeout(Duration::from_secs(3), rx.recv()).await.unwrap().unwrap();
        stop.send(true).unwrap();
        feed.await.unwrap();
        event
    }

    #[tokio::test]
    async fn announcement_delivery_excludes_attention_protocol_controls() {
        use crate::services::announcer::{Delivery, SpeakEvent};
        assert!(receives_legacy_attention_chat(ATTENTION_MODAL_MINOR - 1));
        assert!(!receives_legacy_attention_chat(ATTENTION_MODAL_MINOR));
        let (shared, _, mut legacy) = announcement_fixture(Store::open_in_memory().unwrap());
        let (sender, mut modern) = mpsc::channel(2);
        shared.lock().unwrap().7.insert("modern".into(), ControlEntry {
            id: "modern".into(), minor: ATTENTION_MODAL_MINOR, quiet_last: None, sender, file_replies: HashMap::new(),
            replaced: Arc::new(Notify::new()), revoked: Arc::new(Notify::new()), desktop_drop_logged: false, lag_test: Arc::new(LagTest::default()), schedule_voice: None,
            notice_connection: 0, notice_started: Default::default(),
        });
        let delivery = Arc::new(AnnouncerDelivery(shared.clone()));
        assert!(delivery.online());
        assert!(!delivery.modern_only());
        let mut delivery = delivery.start(vec![]);
        assert_eq!(delivery.count(), 1);
        assert_eq!(delivery.push("id", &SpeakEvent::Final { text: "legacy".into(), aborted: false }).await, 1);
        assert!(matches!(legacy.recv().await.unwrap().message, Message::ControlChatPush(_)));
        assert!(modern.try_recv().is_err());
        shared.lock().unwrap().7.remove("test");
        let modern_delivery = AnnouncerDelivery(shared);
        assert!(modern_delivery.online(), "modern controls are online");
        assert!(modern_delivery.modern_only());
        assert_eq!(Arc::new(modern_delivery).start(vec![]).count(), 0);
    }

    #[tokio::test]
    async fn announcement_resolved_after_discovery_is_not_announced() {
        use crate::services::announcer::{self, ItemEvent};
        let (shared, row, mut pushes) = announcement_fixture(Store::open_in_memory().unwrap());
        let stale = discover_once(shared.clone()).await;
        assert!(matches!(&stale, ItemEvent::Open(item) if item.id == row.id));
        shared.lock().unwrap().0.resolve_attention(row.id, "done", 2).unwrap();
        let (items, input) = mpsc::channel(1);
        items.send(stale).await.unwrap();
        let (prompts, mut spoken) = mpsc::unbounded_channel();
        let (done, shutdown) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(announcer::run(Duration::ZERO, input, mpsc::channel(1).1,
            Arc::new(TestEcho(prompts)), Arc::new(AnnouncerDelivery(shared)), shutdown));
        assert!(tokio::time::timeout(Duration::from_millis(200), pushes.recv()).await.is_err());
        assert!(spoken.try_recv().is_err());
        done.send(()).unwrap();
        task.await.unwrap();
    }

    #[test]
    fn announcement_read_error_diagnostic_and_retry() {
        const CHILD: &str = "NOVA_TEST_ANNOUNCEMENT_READ_ERROR";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "daemon::serve::tests::announcement_read_error_diagnostic_and_retry", "--nocapture"])
                .env(CHILD, "1").output().unwrap();
            assert!(output.status.success(), "child failed: {}", String::from_utf8_lossy(&output.stderr));
            let stderr = String::from_utf8(output.stderr).unwrap();
            assert!(stderr.contains("announce: final attention read failed:"), "missing read diagnostic: {stderr}");
            assert!(!stderr.contains("controls offline"), "read error mislabeled: {stderr}");
            return;
        }
        tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap().block_on(async {
            use crate::services::announcer::{self, ItemEvent};
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("core.db");
            let (shared, mut row, mut pushes) = announcement_fixture(Store::open(&path).unwrap());
            let stale = discover_once(shared.clone()).await;
            assert!(matches!(&stale, ItemEvent::Open(item) if item.id == row.id));
            row.title = "fresh".into();
            row.question_id = Some("q2".into());
            row.options = Some(vec!["yes".into(), "no".into()]);
            shared.lock().unwrap().0.upsert_attention(&row).unwrap();
            let lock = rusqlite::Connection::open(path).unwrap();
            lock.execute_batch("BEGIN EXCLUSIVE").unwrap();
            let (items, input) = mpsc::channel(1);
            items.send(stale).await.unwrap();
            let (prompts, mut spoken) = mpsc::unbounded_channel();
            let (done, shutdown) = tokio::sync::oneshot::channel();
            let task = tokio::spawn(announcer::run(Duration::ZERO, input, mpsc::channel(1).1,
                Arc::new(TestEcho(prompts)), Arc::new(AnnouncerDelivery(shared)), shutdown));
            tokio::time::sleep(Duration::from_millis(5300)).await;
            assert!(pushes.try_recv().is_err());
            assert!(spoken.try_recv().is_err());
            lock.execute_batch("ROLLBACK").unwrap();
            let envelope = tokio::time::timeout(Duration::from_secs(3), pushes.recv()).await.unwrap().unwrap();
            let Message::ControlChatPush(push) = envelope.message else { panic!("expected push") };
            let asks = push.asks.unwrap();
            assert_eq!(asks.len(), 1);
            assert_eq!(asks[0].attention_id, row.id);
            assert_eq!(asks[0].options, row.options.unwrap());
            assert_eq!(asks[0].question_id, "q2");
            let prompt = spoken.recv().await.unwrap();
            assert!(prompt.contains("fresh") && prompt.contains("q2"));
            assert!(!prompt.contains("before") && !prompt.contains("q1"));
            done.send(()).unwrap();
            task.await.unwrap();
        });
    }

    #[tokio::test]
    async fn announcement_refreshes_options_without_a_second_feed_event() {
        use crate::services::announcer::{self, ItemEvent, SpeakEvent, Speaker};
        struct Echo;
        impl Speaker for Echo {
            fn speak(&self, prompt: String) -> mpsc::Receiver<SpeakEvent> {
                let (tx, rx) = mpsc::channel(1);
                tx.try_send(SpeakEvent::Final { text: prompt, aborted: false }).unwrap();
                rx
            }
        }
        let store = Store::open_in_memory().unwrap();
        let (mut row, _) = store.upsert_attention(&crate::storage::Attention { question: None,
            id: 0, node: "node".into(), session: "session".into(), kind: "needs_you".into(),
            title: "before".into(), cwd: "/tmp".into(), detail: None,
            question_id: Some("q1".into()), options: Some(vec!["old".into(), "skip".into()]),
            since: 1, created_at: 1, updated_at: 1, resolved_at: None, resolution: None,
        }).unwrap();
        let (sender, mut receiver) = mpsc::channel(2);
        let shared: Shared = Arc::new(Mutex::new((
            store, HashMap::new(), HashMap::new(), HashSet::new(), DISPATCH_SEND_TIMEOUT,
            HashMap::new(), INVENTORY_TIMEOUT,
            HashMap::from([("test".into(), ControlEntry {
                id: "test".into(), minor: 8, quiet_last: None, sender, file_replies: HashMap::new(), replaced: Arc::new(Notify::new()), revoked: Arc::new(Notify::new()), desktop_drop_logged: false, lag_test: Arc::new(LagTest::default()), schedule_voice: None,
                notice_connection: 0, notice_started: Default::default(),
            })]),
            tokio::sync::broadcast::channel(4).0, mpsc::channel(4).0,
        )));
        // Confirm discovery, then stop the feed before updating SQLite.
        let (tx, mut rx) = mpsc::channel(1);
        let (stop, shutdown) = watch::channel(false);
        let feed = tokio::spawn(attention_feed(shared.clone(), tx, shutdown));
        let stale = tokio::time::timeout(Duration::from_secs(3), rx.recv()).await.unwrap().unwrap();
        assert!(matches!(&stale, ItemEvent::Open(item) if item.id == row.id && item.title == "before"));
        stop.send(true).unwrap();
        feed.await.unwrap();
        row.options = Some(vec!["yes".into(), "no".into()]);
        row.question_id = Some("q2".into());
        row.title = "after".into();
        row.updated_at = 2;
        let (saved, inserted) = shared.lock().unwrap().0.upsert_attention(&row).unwrap();
        assert!(!inserted);
        assert_eq!(saved.id, row.id);

        let (items, input) = mpsc::channel(1);
        items.try_send(stale).unwrap();
        let (done, shutdown) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(announcer::run(
            Duration::ZERO, input, mpsc::channel(1).1, Arc::new(Echo),
            Arc::new(AnnouncerDelivery(shared)), shutdown,
        ));
        let envelope = tokio::time::timeout(Duration::from_secs(3), receiver.recv()).await.unwrap().unwrap();
        done.send(()).unwrap();
        task.await.unwrap();
        let Message::ControlChatPush(push) = envelope.message else { panic!("expected push") };
        let asks = push.asks.unwrap();
        assert_eq!(asks.len(), 1);
        assert_eq!(asks[0].attention_id, row.id);
        assert_eq!(asks[0].options, row.options.unwrap());
        assert_eq!(asks[0].question_id, "q2");
        assert_eq!(asks[0].title, "after");
        let prompt = push.text.unwrap();
        assert!(prompt.contains("after") && prompt.contains("q2"));
        assert!(!prompt.contains("before") && !prompt.contains("q1"));
    }

    #[tokio::test]
    async fn announcement_slow_control_receives_complete_stream() {
        use crate::services::announcer::{Delivery, SpeakEvent};
        let (sender, mut receiver) = mpsc::channel(64);
        let mut controls = HashMap::new();
        controls.insert(
            "slow".into(),
            ControlEntry {
                id: "slow".into(), minor: 8,
                sender, file_replies: HashMap::new(),
                replaced: Arc::new(Notify::new()),
                revoked: Arc::new(Notify::new()),
                desktop_drop_logged: false,
                lag_test: Arc::new(LagTest::default()),
                schedule_voice: None,
                notice_connection: 0,
                notice_started: Default::default(),
                quiet_last: None,
            },
        );
        let shared = Arc::new(Mutex::new((
            Store::open_in_memory().unwrap(),
            HashMap::new(),
            HashMap::new(),
            HashSet::new(),
            DISPATCH_SEND_TIMEOUT,
            HashMap::new(),
            INVENTORY_TIMEOUT,
            controls,
            tokio::sync::broadcast::channel(64).0,
            mpsc::channel(256).0,
        )));
        let reader = tokio::spawn(async move {
            let mut messages = Vec::new();
            while let Some(envelope) = receiver.recv().await {
                if let Message::ControlChatPush(push) = envelope.message {
                    messages.push(push.text.unwrap());
                    if messages.len() == 151 {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
            }
            messages
        });
        let mut delivery = Arc::new(AnnouncerDelivery(shared)).start(Vec::new());
        for n in 0..150 {
            assert_eq!(
                delivery
                    .push("chat", &SpeakEvent::Delta(n.to_string()))
                    .await,
                1
            );
        }
        assert_eq!(
            delivery
                .push(
                    "chat",
                    &SpeakEvent::Final {
                        text: "final".into(),
                        aborted: false
                    }
                )
                .await,
            1
        );
        let messages = tokio::time::timeout(Duration::from_secs(3), reader)
            .await
            .unwrap()
            .unwrap();
        let expected: Vec<_> = (0..150)
            .map(|n| n.to_string())
            .chain(std::iter::once("final".into()))
            .collect();
        assert_eq!(messages, expected);
    }

    #[tokio::test]
    async fn desktop_full_queue_does_not_replace_control() {
        let (shared, _, mut receiver) = announcement_fixture(Store::open_in_memory().unwrap());
        let (sender, replaced) = {
            let guard = shared.lock().unwrap();
            let control = guard.7.get("test").unwrap();
            (control.sender.clone(), control.replaced.clone())
        };
        let event = Envelope::new("filler", "core", None, Message::ControlDesktopChanged(nova_proto::ControlDesktopChanged { pending: vec![], active: vec![], queue: vec![] }));
        sender.try_send(event.clone()).unwrap();
        sender.try_send(event.clone()).unwrap();
        broadcast_desktop(&shared, event.message.clone());
        broadcast_desktop(&shared, event.message.clone());
        assert!(tokio::time::timeout(Duration::from_millis(50), replaced.notified()).await.is_err(), "full queue replaced control");
        assert!(receiver.recv().await.is_some());
        broadcast_desktop(&shared, event.message);
        assert!(receiver.recv().await.is_some());
        assert!(receiver.recv().await.is_some());
    }

    #[tokio::test]
    async fn announcement_skips_blocked_control_and_delivers_to_healthy() {
        use crate::services::announcer::{Delivery, SpeakEvent};
        let (blocked, mut blocked_rx) = mpsc::channel(64);
        let (healthy, mut healthy_rx) = mpsc::channel(64);
        let controls = [("blocked", blocked), ("healthy", healthy)]
            .into_iter()
            .map(|(id, sender)| {
                (
                    id.into(),
                    ControlEntry {
                        id: id.into(), minor: 8,
                        sender, file_replies: HashMap::new(),
                        replaced: Arc::new(Notify::new()),
                        revoked: Arc::new(Notify::new()),
                        desktop_drop_logged: false,
                        lag_test: Arc::new(LagTest::default()),
                        schedule_voice: None,
                        notice_connection: 0,
                        notice_started: Default::default(),
                        quiet_last: None,
                    },
                )
            })
            .collect();
        let shared = Arc::new(Mutex::new((
            Store::open_in_memory().unwrap(),
            HashMap::new(),
            HashMap::new(),
            HashSet::new(),
            DISPATCH_SEND_TIMEOUT,
            HashMap::new(),
            INVENTORY_TIMEOUT,
            controls,
            tokio::sync::broadcast::channel(64).0,
            mpsc::channel(256).0,
        )));
        let reader = tokio::spawn(async move {
            let mut messages = Vec::new();
            while let Some(envelope) = healthy_rx.recv().await {
                if let Message::ControlChatPush(push) = envelope.message {
                    messages.push(push.text.unwrap());
                    if messages.len() == 151 {
                        break;
                    }
                }
            }
            messages
        });
        let mut delivery = Arc::new(AnnouncerDelivery(shared)).start(Vec::new());
        for n in 0..150 {
            assert!(
                delivery
                    .push("chat", &SpeakEvent::Delta(n.to_string()))
                    .await
                    >= 1
            );
        }
        assert_eq!(
            delivery
                .push(
                    "chat",
                    &SpeakEvent::Final {
                        text: "final".into(),
                        aborted: false
                    }
                )
                .await,
            1
        );
        let messages = reader.await.unwrap();
        let expected: Vec<_> = (0..150)
            .map(|n| n.to_string())
            .chain(std::iter::once("final".into()))
            .collect();
        assert_eq!(messages, expected);
        let mut blocked_count = 0;
        while blocked_rx.try_recv().is_ok() {
            blocked_count += 1;
        }
        assert_eq!(blocked_count, 64);
    }

    #[tokio::test]
    async fn ask_guard_finishes_after_full_channel_drains() {
        use crate::services::announcer::ConvEvent;
        let (tx, mut rx) = mpsc::channel(1);
        tx.send(ConvEvent::AskStarted).await.unwrap();
        drop(AskGuard(Some(tx)));
        assert!(matches!(rx.recv().await, Some(ConvEvent::AskStarted)));
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(1), rx.recv()).await,
            Ok(Some(ConvEvent::AskFinished))
        ));
    }

    #[tokio::test]
    async fn ask_guard_normal_finish_waits_and_disarms() {
        use crate::services::announcer::ConvEvent;
        let (tx, mut rx) = mpsc::channel(1);
        tx.send(ConvEvent::AskStarted).await.unwrap();
        let task = tokio::spawn(async move {
            let mut guard = AskGuard(Some(tx));
            guard.finish().await;
        });
        tokio::task::yield_now().await;
        assert!(!task.is_finished());
        assert!(matches!(rx.recv().await, Some(ConvEvent::AskStarted)));
        task.await.unwrap();
        assert!(matches!(rx.recv().await, Some(ConvEvent::AskFinished)));
        assert!(rx.recv().await.is_none());
    }

    #[tokio::test]
    async fn presence_does_not_block_on_full_channel() {
        use crate::services::announcer::ConvEvent;
        let (tx, mut rx) = mpsc::channel(1);
        tx.send(ConvEvent::AskStarted).await.unwrap();
        send_presence(&tx, true);
        assert!(matches!(rx.recv().await, Some(ConvEvent::AskStarted)));
        assert!(rx.try_recv().is_err());
        send_presence(&tx, false);
        assert!(matches!(rx.recv().await, Some(ConvEvent::Presence(false))));
    }

    #[tokio::test]
    async fn ask_guard_finishes_on_abort_and_panic() {
        use crate::services::announcer::ConvEvent;
        let (tx, mut rx) = mpsc::channel(4);
        let (ready, wait) = tokio::sync::oneshot::channel();
        let tx2 = tx.clone();
        let task = tokio::spawn(async move {
            let _guard = AskGuard(Some(tx2));
            let _ = ready.send(());
            std::future::pending::<()>().await;
        });
        wait.await.unwrap();
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert!(matches!(rx.recv().await, Some(ConvEvent::AskFinished)));
        let task = tokio::spawn(async move {
            let _guard = AskGuard(Some(tx));
            panic!("test panic");
        });
        assert!(task.await.unwrap_err().is_panic());
        assert!(matches!(rx.recv().await, Some(ConvEvent::AskFinished)));
    }

    #[test]
    fn control_authorization_allows_v1_requests() {
        for kind in [
            "control.text.input",
            "control.settings.get",
            "control.settings.set",
            "control.attention.list",
            "control.attention.resolve",
            "control.session.list",
            "control.session.open",
            "control.session.send",
            "control.session.read",
            "control.session.answer",
            "control.session.close",
        ] {
            assert!(authorize("any-control", kind), "{kind}");
        }
        assert!(!authorize("any-control", "exec.request"));
    }

    #[tokio::test]
    async fn closed_replacement_recovers_all_unwritten_tasks() {
        tokio::time::timeout(Duration::from_secs(20), async {
            use crate::storage::{Node, NodeStatus, Role, Task, TaskState};
            let store = Store::open_in_memory().unwrap();
            store.insert_node(&Node {
                id: "node".into(), display_name: "node".into(), parent_id: None,
                os: "linux".into(), user: "u".into(), host: "h".into(), fingerprint: "f".into(),
                role: Role::Node, status: NodeStatus::Offline, bound_at: now(), last_seen: None,
                client_version: None, inventory_json: None,
            }).unwrap();
            let mut envelopes = Vec::new();
            for id in ["task-1", "task-2"] {
                let request = serde_json::json!({"v": 1, "id": id, "node": "node", "type": "exec.request", "ref": null, "payload": {"command": {"kind": "shell", "line": "true"}, "env": {}, "stdin": false}}).to_string();
                store.insert_task(&Task { id: id.into(), node_id: "node".into(), kind: "exec.request".into(), request_json: request.clone(), state: TaskState::Running, created_at: now(), started_at: Some(now()), finished_at: None, exit_code: None, ttl_secs: Some(60) }).unwrap();
                envelopes.push(nova_proto::decode_frame(&request).unwrap());
            }
            let shared = Arc::new(Mutex::new((store, HashMap::new(), HashMap::new(), HashSet::new(), DISPATCH_SEND_TIMEOUT, HashMap::new(), INVENTORY_TIMEOUT, HashMap::new(), tokio::sync::broadcast::channel(64).0, mpsc::channel(256).0)));
            let (sender, receiver) = mpsc::channel(1);
            drop(receiver);
            forward_unwritten(&shared, "node", sender, envelopes).await;
            let guard = shared.lock().unwrap();
            for id in ["task-1", "task-2"] {
                assert_eq!(guard.0.get_task(id).unwrap().state, TaskState::Queued);
            }
            assert_eq!(guard.0.list_audit().unwrap().iter().filter(|a| a.action == "task.requeued").count(), 2);
        }).await.unwrap();
    }

    #[tokio::test]
    async fn superseded_session_refuses_child_inventory() {
        tokio::time::timeout(Duration::from_secs(20), async {
            use crate::storage::{Node, NodeStatus, Role};
            let store = Store::open_in_memory().unwrap();
            for (id, parent) in [("parent", None), ("parent/wsl", Some("parent"))] {
                store.insert_node(&Node {
                    id: id.into(), display_name: id.into(), parent_id: parent.map(str::to_owned),
                    os: "linux".into(), user: "u".into(), host: "h".into(), fingerprint: id.into(),
                    role: Role::Node, status: NodeStatus::Offline, bound_at: now(), last_seen: None,
                    client_version: None, inventory_json: None,
                }).unwrap();
            }
            Runtime::new(&store).node_online("parent", now()).unwrap();
            let (old, _old_rx) = mpsc::channel(1);
            let (current, _current_rx) = mpsc::channel(1);
            let mut sessions = HashMap::new();
            sessions.insert("parent".into(), SessionEntry { minor: 17, screen: None, sender: current.clone(), replaced: Arc::new(Notify::new()), revoked: Arc::new(Notify::new()), announced: HashSet::new(), child_online: mpsc::unbounded_channel().0 });
            let report = nova_proto::decode_frame(&serde_json::json!({"v":1,"id":"report","node":"parent/wsl","type":"inventory.report","ref":null,"payload":{"hostname":"wsl","os":"linux","os_version":"1","arch":"x","user":"u","cpu_cores":1,"ram_total_bytes":2,"disk_total_bytes":3,"ips":[],"tools":[]}}).to_string()).unwrap();
            assert!(session_inbound(&store, &sessions, &old.downgrade(), "parent", &report).is_none());
            assert_eq!(store.get_node("parent/wsl").unwrap().status, NodeStatus::Offline);
            let audit = store.list_audit().unwrap();
            let refused = audit.last().unwrap();
            assert_eq!(refused.action, "child.refused");
            assert_eq!(refused.target_node.as_deref(), Some("parent/wsl"));
            assert_eq!(serde_json::from_str::<serde_json::Value>(&refused.params_json).unwrap(), serde_json::json!({"reason":"superseded session"}));
            session_inbound(&store, &sessions, &current.downgrade(), "parent", &report).unwrap().0.unwrap();
            assert_eq!(store.get_node("parent/wsl").unwrap().status, NodeStatus::Online);
        }).await.unwrap();
    }

    #[test]
    fn unapproved_child_result_cannot_complete_parent_task() {
        use crate::storage::{Node, NodeStatus, Role, Task, TaskState};
        let store = Store::open_in_memory().unwrap();
        store
            .insert_node(&Node {
                id: "parent".into(),
                display_name: "parent".into(),
                parent_id: None,
                os: "linux".into(),
                user: "u".into(),
                host: "h".into(),
                fingerprint: "f".into(),
                role: Role::Node,
                status: NodeStatus::Online,
                bound_at: now(),
                last_seen: None,
                client_version: None,
                inventory_json: None,
            })
            .unwrap();
        store
            .insert_task(&Task {
                id: "task".into(),
                node_id: "parent".into(),
                kind: "exec.request".into(),
                request_json: "{}".into(),
                state: TaskState::Running,
                created_at: now(),
                started_at: Some(now()),
                finished_at: None,
                exit_code: None,
                ttl_secs: None,
            })
            .unwrap();
        let envelope = nova_proto::decode_frame(&serde_json::json!({"v":1,"id":"result","node":"parent/wsl","type":"exec.result","ref":"task","payload":{"exit_code":0,"duration_ms":1,"truncated":false}}).to_string()).unwrap();
        assert!(!process_inbound(&store, "parent", &envelope).unwrap());
        assert_eq!(store.get_task("task").unwrap().state, TaskState::Running);
        assert_eq!(
            store.list_audit().unwrap().last().unwrap().action,
            "child.refused"
        );
    }

    #[test]
    fn worker_restart_backoff_doubles_and_caps() {
        assert_eq!(next_worker_restart_delay(Duration::from_millis(50)), Duration::from_millis(100));
        assert_eq!(next_worker_restart_delay(Duration::from_secs(3)), Duration::from_secs(5));
        assert_eq!(next_worker_restart_delay(Duration::from_secs(5)), Duration::from_secs(5));
    }

    #[test]
    fn accept_backoff_doubles_caps_and_resets() {
        let initial = Duration::from_millis(50);
        assert_eq!(
            next_accept_delay(initial, false),
            Duration::from_millis(100)
        );
        assert_eq!(
            next_accept_delay(Duration::from_millis(800), false),
            Duration::from_secs(1)
        );
        assert_eq!(
            next_accept_delay(Duration::from_secs(1), false),
            Duration::from_secs(1)
        );
        assert_eq!(next_accept_delay(Duration::from_secs(1), true), initial);
    }
}
