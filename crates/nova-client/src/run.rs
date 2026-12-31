//! Bound client connection lifecycle.
use crate::{
    child::{ChildError, ChildRelay, ChildSpec},
    Handler,
};
use nova_link::{Backoff, Dialer, Event, LinkError};
use nova_pair::{Announcement, Announcer, BoundCredentials, PairingClient};
use nova_proto::{Hello, Message, PROTOCOL_MINOR, PROTOCOL_VERSION};
use std::{
    future::Future,
    net::SocketAddr,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::sync::mpsc;

#[cfg(unix)]
pub(crate) struct AbortOnDrop(pub(crate) tokio::task::JoinHandle<()>);
#[cfg(unix)]
impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

struct DesktopConnectionGuard(Option<Arc<Handler>>);
impl DesktopConnectionGuard {
    fn cleanup(&mut self) -> Option<tokio::task::JoinHandle<()>> {
        let handler = self.0.take()?;
        handler.invalidate_desktop_generation();
        Some(tokio::task::spawn_blocking(move || handler.disconnect_desktop()))
    }
}
impl Drop for DesktopConnectionGuard {
    fn drop(&mut self) { let _ = self.cleanup(); }
}

// Bounded queues keep offline output and incoming work from consuming unlimited memory.
const QUEUE_CAPACITY: usize = 64;

struct DispatchTicket(Arc<std::sync::atomic::AtomicUsize>);
impl DispatchTicket {
    fn new(count: Arc<std::sync::atomic::AtomicUsize>) -> Self {
        count.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        Self(count)
    }
    fn for_message(handler: &Handler, message: &Message) -> Self {
        let count = if crate::sessions::is_session(message) {
            &handler.session_dispatch_count
        } else {
            &handler.dispatch_count
        };
        Self::new(count.clone())
    }
}
impl Drop for DispatchTicket {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    }
}

fn child_terminal(env: &nova_proto::Envelope) -> bool {
    matches!(env.message, Message::ExecResult(_) | Message::Error(_) | Message::FileAccept(_) | Message::FileReject(_) | Message::FileAck(_) | Message::FileResult(_))
        || matches!(&env.message, Message::FsResult(result) if result.last)
}

pub struct ChildConfig {
    pub name: String,
    pub program: std::path::PathBuf,
    pub args: Vec<String>,
}

// A brief successful hello must not reset outage backoff.
const STABLE_SESSION: Duration = Duration::from_secs(30);
const INITIAL_BACKOFF: Duration = Duration::from_secs(1); // Avoid hot redials.
const MAX_BACKOFF: Duration = Duration::from_secs(60); // Bound ordinary recovery latency.
const ENROLLMENT_BACKOFF: Duration = Duration::from_secs(60); // Allow pairing to complete.
const MAX_ENROLLMENT_BACKOFF: Duration = Duration::from_secs(600); // Bound enrollment retries.
const DEFAULT_HEARTBEAT: Duration = Duration::from_secs(15); // Match the link default.
const DIAGNOSTIC_INTERVAL: u32 = 10; // Keep persistent outages visible without flooding.

const SESSION_SCREEN_WAIT: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DeferralKind { Dispatch, Desktop, Command, Transfer, Sessions, Child, Queue, Rate }

#[derive(Default)]
struct ScreenDeferral {
    since: Option<tokio::time::Instant>,
    reason: Option<(DeferralKind, tokio::time::Instant)>,
    logged: u8,
}

impl ScreenDeferral {
    fn observe(&mut self, now: tokio::time::Instant, kind: Option<DeferralKind>, limit: Duration) -> (bool, Option<&'static str>) {
        let Some(kind) = kind else { *self = Self::default(); return (false, None) };
        let since = *self.since.get_or_insert(now);
        if self.reason.is_none_or(|(old, _)| old != kind) { self.reason = Some((kind, now)); }
        let bit = 1u8 << (kind as u8);
        let log = if self.logged & bit == 0 && now.duration_since(since) >= Duration::from_secs(10) {
            self.logged |= bit;
            Some(match kind {
                DeferralKind::Dispatch => "desktop: screen change waits for dispatch",
                DeferralKind::Desktop => "desktop: screen change waits for desktop",
                DeferralKind::Command => "desktop: screen change waits for command",
                DeferralKind::Transfer => "desktop: screen change waits for transfer",
                DeferralKind::Sessions => "desktop: screen change waits for sessions",
                DeferralKind::Child => "desktop: screen change waits for child",
                DeferralKind::Queue => "desktop: screen change waits for queued output",
                DeferralKind::Rate => "desktop: screen change waits for reconnect rate limit",
            })
        } else { None };
        (kind == DeferralKind::Sessions && now.duration_since(self.reason.unwrap().1) >= limit, log)
    }
}

fn screen_reconnect_ready(
    last: Option<tokio::time::Instant>,
    now: tokio::time::Instant,
    period: Duration,
) -> bool {
    last.is_none_or(|last| now.saturating_duration_since(last) >= period)
}

fn address_host(addr: &str) -> Option<&str> {
    let (host, port) = addr.rsplit_once(':')?;
    port.parse::<u16>().ok().filter(|p| *p != 0)?;
    if let Some(ip) = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
        ip.parse::<std::net::Ipv6Addr>().ok()?;
        Some(ip)
    } else if !host.is_empty()
        && !host.contains([':', '[', ']'])
        && !host.chars().any(char::is_whitespace)
    {
        Some(host)
    } else {
        None
    }
}

/// Format the manual pairing instructions for an announcement.
pub fn pairing_message(a: &Announcement) -> String {
    let endpoint = match a.endpoint.parse::<SocketAddr>() {
        Ok(addr) if addr.ip().is_unspecified() => format!("<client-lan-address>:{}", addr.port()),
        _ => a.endpoint.clone(),
    };
    format!("pairing: on core run `nova node add {endpoint}` then `nova node approve <id> --fingerprint {}`", a.fingerprint)
}

/// Print manual instructions until a real discovery announcer is available.
pub struct ManualAnnouncer;
impl Announcer for ManualAnnouncer {
    fn announce(&self, announcement: &Announcement) -> std::io::Result<()> {
        use std::io::Write;
        let mut out = std::io::stdout().lock();
        writeln!(out, "{}", pairing_message(announcement))?;
        out.flush()
    }
    fn withdraw(&self) {}
}

/// Pair if necessary, then serve with the verified credentials until shutdown.
pub async fn pair_then_serve(
    client: PairingClient,
    bind: SocketAddr,
    announcer: Arc<dyn Announcer>,
    shutdown: impl Future<Output = ()>,
) -> Result<(), String> {
    pair_then_serve_with_child(client, bind, announcer, shutdown, None).await
}

pub async fn pair_then_serve_with_child(
    client: PairingClient,
    bind: SocketAddr,
    announcer: Arc<dyn Announcer>,
    shutdown: impl Future<Output = ()>,
    child: Option<ChildConfig>,
) -> Result<(), String> {
    pair_then_serve_inner(client, bind, announcer, shutdown, child, None).await
}

/// Start a daemon with local IPC in its locked state directory.
pub async fn pair_then_serve_with_state_dir(
    client: PairingClient,
    bind: SocketAddr,
    announcer: Arc<dyn Announcer>,
    shutdown: impl Future<Output = ()>,
    child: Option<ChildConfig>,
    state_dir: &std::path::Path,
) -> Result<(), String> {
    pair_then_serve_inner(client, bind, announcer, shutdown, child, Some(state_dir)).await
}

async fn pair_then_serve_inner(
    client: PairingClient,
    bind: SocketAddr,
    announcer: Arc<dyn Announcer>,
    shutdown: impl Future<Output = ()>,
    child: Option<ChildConfig>,
    state_dir: Option<&std::path::Path>,
) -> Result<(), String> {
    tokio::pin!(shutdown);
    let mut credentials = client.bound_credentials().map_err(|e| e.to_string())?;
    if credentials.is_none() {
        let listener = client
            .start(announcer, bind)
            .await
            .map_err(|e| e.to_string())?;
        loop {
            tokio::select! {
                _ = &mut shutdown => { listener.stop().await; return Ok(()); }
                _ = tokio::time::sleep(Duration::from_millis(100)) => {
                    match client.bound_credentials() {
                        Ok(found) => credentials = found,
                        Err(error) => { listener.stop().await; return Err(error.to_string()); }
                    }
                    if credentials.is_some() { break; }
                }
            }
        }
        // Stop explicitly, without letting listener cleanup mask shutdown.
        let stopping = listener.stop();
        tokio::pin!(stopping);
        tokio::select! {
            biased;
            _ = &mut stopping => {}
            _ = &mut shutdown => return Ok(()),
        }
    }
    let credentials = credentials.ok_or("pairing listener closed without credentials")?;
    let config = nova_link::Config::new(&credentials.node_id);
    let renewer = nova_pair::renewal::Renewer::new(client.clone(), &credentials);
    serve_with_child_inner(credentials, config, shutdown, child, state_dir, Some(renewer)).await
}

/// Serve a verified credential snapshot until shutdown or a final refusal.
pub async fn serve(
    credentials: BoundCredentials,
    config: nova_link::Config,
    shutdown: impl Future<Output = ()>,
) -> Result<(), String> {
    serve_with_child(credentials, config, shutdown, None).await
}

pub async fn serve_with_child(
    credentials: BoundCredentials,
    config: nova_link::Config,
    shutdown: impl Future<Output = ()>,
    child: Option<ChildConfig>,
) -> Result<(), String> {
    serve_with_child_inner(credentials, config, shutdown, child, None, None).await
}

async fn serve_with_child_inner(
    credentials: BoundCredentials,
    config: nova_link::Config,
    shutdown: impl Future<Output = ()>,
    child: Option<ChildConfig>,
    state_dir: Option<&std::path::Path>,
    renewer: Option<nova_pair::renewal::Renewer>,
) -> Result<(), String> {
    let (child_tx, child_output) = mpsc::channel(QUEUE_CAPACITY);
    let (forward_tx, child_rx) = mpsc::channel(256);
    let (online, state) = tokio::sync::watch::channel(false);
    let forwarding = tokio::spawn(forward_child_output(child_output, forward_tx, state));
    let relay = child
        .map(|child| {
            let id = format!("{}/{}", credentials.node_id, child.name);
            ChildRelay::start(
                ChildSpec {
                    child_id: id.clone(),
                    program: child.program,
                    args: child.args,
                },
                child_tx,
            )
            .map(|relay| (id, child.name, relay))
            .map_err(|e| e.to_string())
        })
        .transpose()?;
    let result = serve_with_capacity(
        credentials,
        config,
        shutdown,
        QUEUE_CAPACITY,
        relay
            .as_ref()
            .map(|(id, name, relay)| (id.as_str(), name.as_str(), relay)),
        child_rx,
        online,
        state_dir,
        None,
        renewer,
        |handler| async move { handler.inventory_report().await.map_err(|e| e.to_string()) },
    )
    .await;
    if let Some((_, _, relay)) = relay {
        relay.shutdown().await;
    }
    forwarding.abort();
    result
}

async fn forward_child_output(
    mut child_output: mpsc::Receiver<nova_proto::Envelope>,
    forward_tx: mpsc::Sender<nova_proto::Envelope>,
    mut state: tokio::sync::watch::Receiver<bool>,
) {
    let mut last_terminal_drop = None;
    while let Some(message) = child_output.recv().await {
        if child_terminal(&message) {
            let mut message = message;
            loop {
                if *state.borrow_and_update() {
                    tokio::select! {
                        permit = forward_tx.reserve() => match permit {
                            Ok(permit) => { permit.send(message); break; }
                            Err(_) => return,
                        },
                        changed = state.changed() => if changed.is_err() { return; },
                    }
                } else {
                    match forward_tx.try_send(message) {
                        Ok(()) => break,
                        Err(mpsc::error::TrySendError::Closed(_)) => return,
                        Err(mpsc::error::TrySendError::Full(rejected)) => {
                            // Recheck the state if the connection changed during try_send.
                            if *state.borrow_and_update() {
                                message = rejected;
                                continue;
                            }
                            let now = tokio::time::Instant::now();
                            if last_terminal_drop.is_none_or(|last| {
                                now.duration_since(last) >= Duration::from_secs(10)
                            }) {
                                eprintln!("dropping child terminal while offline: output queue full; task ref: {}", rejected.r#ref.as_deref().unwrap_or("<none>"));
                                last_terminal_drop = Some(now);
                            }
                            break;
                        }
                    }
                }
            }
            continue;
        }
        if !*state.borrow_and_update() {
            eprintln!("dropping child output while core is offline");
            continue;
        }
        tokio::select! {
            result = forward_tx.send(message) => if result.is_err() { break; },
            _ = state.changed() => eprintln!("dropping child output while core is offline"),
        }
    }
}

#[doc(hidden)]
pub fn dialers_for_renewal(
    credentials: &BoundCredentials,
    config: &nova_link::Config,
) -> Result<Vec<Dialer>, String> {
    if credentials.core_addrs.is_empty() {
        return Err("no core address".into());
    }
    let chain = credentials.client_cert_chain.iter().cloned()
        .map(rustls::pki_types::CertificateDer::from).collect();
    let all: Vec<&[u8]> = credentials.ca_certs.iter().map(Vec::as_slice).collect();
    let tls = Arc::new(nova_pki::client_config_with(
        &all, chain, &credentials.key, None,
    ).map_err(|e| e.to_string())?);
    let result = credentials.core_addrs.iter().filter_map(|addr| match address_host(addr) {
        Some(name) => Some(Dialer::new(addr, name, tls.clone(), config.clone())),
        None => { eprintln!("invalid core address: {addr}"); None }
    }).collect::<Vec<_>>();
    if result.is_empty() { return Err("no valid core address".into()); }
    Ok(result)
}

/// Run the connection loop with an injected desktop and refresh period.
#[cfg(target_os = "linux")]
#[doc(hidden)]
pub async fn serve_with_desktop_for_test(
    credentials: BoundCredentials,
    config: nova_link::Config,
    shutdown: impl Future<Output = ()>,
    desktop: crate::desktop::DesktopSessions,
    period: Duration,
    child: Option<ChildConfig>,
) -> Result<(), String> {
    let (child_tx, child_output) = mpsc::channel(QUEUE_CAPACITY);
    let (forward_tx, child_rx) = mpsc::channel(256);
    let (online, state) = tokio::sync::watch::channel(false);
    let forwarding = tokio::spawn(forward_child_output(child_output, forward_tx, state));
    let relay = child.map(|child| {
        let id = format!("{}/{}", credentials.node_id, child.name);
        ChildRelay::start(ChildSpec {
            child_id: id.clone(), program: child.program, args: child.args,
        }, child_tx).map(|relay| (id, child.name, relay)).map_err(|error| error.to_string())
    }).transpose()?;
    let result = serve_with_period(credentials, config, shutdown, QUEUE_CAPACITY,
        relay.as_ref().map(|(id, name, relay)| (id.as_str(), name.as_str(), relay)),
        child_rx, online, None, Some(desktop), None, period, SESSION_SCREEN_WAIT,
        |handler| async move { handler.inventory_report().await.map_err(|e| e.to_string()) },
    ).await;
    if let Some((_, _, relay)) = relay { relay.shutdown().await; }
    forwarding.abort();
    result
}

#[allow(clippy::too_many_arguments)]
async fn serve_with_capacity<F, Fut>(
    credentials: BoundCredentials,
    config: nova_link::Config,
    shutdown: impl Future<Output = ()>,
    outbound_capacity: usize,
    child: Option<(&str, &str, &ChildRelay)>,
    child_rx: mpsc::Receiver<nova_proto::Envelope>,
    online: tokio::sync::watch::Sender<bool>,
    state_dir: Option<&std::path::Path>,
    desktop_backend: Option<Box<dyn crate::desktop::DesktopBackend>>,
    renewer: Option<nova_pair::renewal::Renewer>,
    inventory_provider: F,
) -> Result<(), String>
where
    F: Fn(Arc<Handler>) -> Fut,
    Fut: Future<Output = Result<nova_proto::Envelope, String>>,
{
    let desktop = desktop_backend.map(crate::desktop::DesktopSessions::new);
    serve_with_period(credentials, config, shutdown, outbound_capacity, child, child_rx,
        online, state_dir, desktop, renewer, Duration::from_secs(10), SESSION_SCREEN_WAIT, inventory_provider).await
}

#[allow(clippy::too_many_arguments)]
async fn serve_with_period<F, Fut>(
    credentials: BoundCredentials,
    config: nova_link::Config,
    shutdown: impl Future<Output = ()>,
    outbound_capacity: usize,
    child: Option<(&str, &str, &ChildRelay)>,
    mut child_rx: mpsc::Receiver<nova_proto::Envelope>,
    online: tokio::sync::watch::Sender<bool>,
    state_dir: Option<&std::path::Path>,
    desktop_sessions: Option<crate::desktop::DesktopSessions>,
    mut renewer: Option<nova_pair::renewal::Renewer>,
    desktop_period: Duration,
    session_screen_wait: Duration,
    inventory_provider: F,
) -> Result<(), String>
where
    F: Fn(Arc<Handler>) -> Fut,
    Fut: Future<Output = Result<nova_proto::Envelope, String>>,
{
    let mut dialers = dialers_for_renewal(&credentials, &config)?;
    let mut dial_chain = credentials.client_cert_chain.clone();
    let mut dial_addrs = credentials.core_addrs.clone();
    let mut dial_ca = credentials.ca_cert_der.clone();
    let mut dial_cas = credentials.ca_certs.iter().cloned()
        .collect::<std::collections::BTreeSet<_>>();
    let (tx, mut rx) = mpsc::channel(outbound_capacity);
    let ipc = if let Some(dir) = state_dir {
        #[cfg(any(unix, windows))]
        { match crate::desktop_ipc::Broker::start(dir, &credentials.node_id, tx.clone(), online.subscribe()) {
            Ok(broker) => Some(broker),
            Err(error) => { eprintln!("warning: IPC local no disponible: {error}"); None }
        } }
        #[cfg(not(any(unix, windows)))]
        { let _ = dir; None }
    } else { None };
    let node_id = credentials.node_id.clone();
    let handler = tokio::task::spawn_blocking(move || Arc::new(match desktop_sessions {
        Some(desktop) => Handler::with_desktop_sessions(&node_id, tx, desktop),
        None => Handler::new(&node_id, tx),
    })).await.map_err(|error| error.to_string())?;
    #[cfg(unix)]
    let attention_minor = Arc::new(std::sync::atomic::AtomicU16::new(0));
    let (dispatch_tx, mut dispatch_rx) = mpsc::channel::<(u64, nova_proto::Envelope, DispatchTicket)>(QUEUE_CAPACITY);
    let dispatcher = handler.clone();
    tokio::spawn(async move {
        while let Some((generation, envelope, ticket)) = dispatch_rx.recv().await {
            if matches!(envelope.message, Message::DesktopScreenshot(_)) {
                let dispatcher = dispatcher.clone();
                tokio::spawn(async move {
                    let _ticket = ticket;
                    dispatcher.handle_generation(envelope, Some(generation)).await;
                });
            } else {
                let _ticket = ticket;
                dispatcher.handle_generation(envelope, Some(generation)).await;
            }
        }
    });
    let mut pending: Option<nova_proto::Envelope> = None;
    tokio::pin!(shutdown);
    let mut attempts = 0u32;
    let mut diagnostics = vec![(None, 0u32); dialers.len()];
    let mut last_screen_reconnect: Option<tokio::time::Instant> = None;
    loop {
        let (mut session, accepted_minor, advertised_screen) = 'round: loop {
            #[cfg(target_os = "linux")]
            {
                let handler = handler.clone();
                let refresh = tokio::task::spawn_blocking(move || handler.refresh_desktop_inner(true));
                tokio::select! {
                    _ = &mut shutdown => return Ok(()),
                    _ = tokio::time::timeout(Duration::from_secs(3), refresh) => {},
                }
            }
            let screen = {
                let handler = handler.clone();
                tokio::task::spawn_blocking(move || handler.screen()).await.map_err(|e| e.to_string())?
            };
            let hello = Hello {
                node_id: credentials.node_id.clone(),
                client_version: env!("CARGO_PKG_VERSION").into(),
                protocol_version: PROTOCOL_VERSION,
                protocol_minor: PROTOCOL_MINOR,
                os: std::env::consts::OS.into(),
                child_nodes: vec![],
                app: Some("client".into()),
                capabilities: Some(nova_proto::Capabilities { screen, ..Default::default() }),
            };
            let mut renewal_pending = None;
            if let Some(renewer) = renewer.as_mut() {
                match renewer.dial() {
                    Ok(Some(selected)) => {
                        let cas = selected.credentials.ca_certs.iter().cloned()
                            .collect::<std::collections::BTreeSet<_>>();
                        if dialers.is_empty() || selected.credentials.client_cert_chain != dial_chain
                            || selected.credentials.core_addrs != dial_addrs || cas != dial_cas
                        {
                            match dialers_for_renewal(&selected.credentials, &config) {
                                Ok(rebuilt) => {
                                    dialers = rebuilt;
                                    diagnostics = vec![(None, 0u32); dialers.len()];
                                    dial_chain = selected.credentials.client_cert_chain.clone();
                                    dial_addrs = selected.credentials.core_addrs.clone();
                                    dial_ca = selected.credentials.ca_cert_der.clone();
                                    dial_cas = cas;
                                    renewal_pending = selected.pending;
                                }
                                Err(error) => {
                                    eprintln!("renewal dialer rebuild failed: {error}");
                                    if !dial_cas.is_subset(&cas) {
                                        dialers.clear();
                                    }
                                }
                            }
                        } else { renewal_pending = selected.pending; }
                    }
                    Ok(None) => {},
                    Err(error) => eprintln!("renewal credentials unavailable: {error}"),
                }
            }
            let mut connected = None;
            let mut not_enrolled = false;
            for (index, dialer) in dialers.iter().enumerate() {
                let result = tokio::select! {
                    _ = &mut shutdown => return Ok(()),
                    result = dialer.connect(&hello, Some(1)) => result,
                };
                match result {
                    Ok((session, ack)) => {
                        if let Some(renewer) = renewer.as_mut() {
                            if let Err(error) = renewer.accepted(renewal_pending.as_ref()) {
                                eprintln!("renewal promotion failed: {error}");
                            }
                        }
                        let advertised = hello.capabilities.as_ref().and_then(|caps| caps.screen.clone());
                        connected = Some((session, ack.accepted_minor, advertised));
                        break;
                    }
                    Err(LinkError::Refused(e)) => {
                        if let Some(renewer) = renewer.as_mut().filter(|_| renewal_pending.is_some()) {
                            match renewer.refused(renewal_pending.as_ref()) {
                                Ok(true) => continue 'round,
                                Ok(false) => {},
                                Err(error) => eprintln!("renewal fallback failed: {error}"),
                            }
                        }
                        return Err(format!(
                            "core refused client certificate: {e}; re-issue or re-pair"
                        ))
                    }
                    Err(error) => {
                        if matches!(error, LinkError::NotEnrolled(_)) {
                            if let Some(renewer) = renewer.as_mut().filter(|_| renewal_pending.is_some()) {
                                match renewer.refused(renewal_pending.as_ref()) {
                                    Ok(true) => continue 'round,
                                    Ok(false) => {},
                                    Err(error) => eprintln!("renewal fallback failed: {error}"),
                                }
                            }
                            not_enrolled = true;
                        }
                        let kind = std::mem::discriminant(&error);
                        let (previous, count) = &mut diagnostics[index];
                        *count = count.saturating_add(1);
                        if *previous != Some(kind) || *count >= DIAGNOSTIC_INTERVAL {
                            eprintln!("core {}: {}", dialer.addr, error);
                            *previous = Some(kind);
                            *count = 0;
                        }
                    }
                }
            }
            if let Some(session) = connected {
                break session;
            }
            let delay = if not_enrolled {
                Backoff::new(ENROLLMENT_BACKOFF, MAX_ENROLLMENT_BACKOFF)
                    .delay(attempts)
                    .max(ENROLLMENT_BACKOFF)
            } else {
                Backoff::new(INITIAL_BACKOFF, MAX_BACKOFF).delay(attempts)
            };
            attempts = attempts.saturating_add(1);
            tokio::select! {
                _ = &mut shutdown => return Ok(()),
                _ = tokio::time::sleep(delay) => {},
            }
        };
        let generation = handler.desktop_generation();
        let mut desktop_guard = DesktopConnectionGuard(Some(handler.clone()));
        let connected_at = tokio::time::Instant::now();
        let mut screen_reconnect = false;
        let shutdown_requested = 'connected: {
        #[cfg(unix)]
        attention_minor.store(
            accepted_minor.min(u16::MAX as u64) as u16,
            std::sync::atomic::Ordering::Release,
        );
        #[cfg(unix)]
        let _attention = AbortOnDrop(tokio::spawn(crate::attention::watch(
            handler.clone(),
            attention_minor.clone(),
        )));
        let inventory = tokio::select! {
            _ = &mut shutdown => break 'connected true,
            report = inventory_provider(handler.clone()) => report,
        };
        let mut inventory_failed_to_send = false;
        online.send_replace(true);
        match inventory {
            Ok(inventory) => {
                inventory_failed_to_send = tokio::select! {
                    _ = &mut shutdown => break 'connected true,
                    result = session.send(&inventory) => result.is_err(),
                };
            }
            Err(e) => eprintln!("inventory collection failed: {e}"),
        }
        if let Some((_, _, relay)) = child {
            if let Some(inventory) = relay.last_inventory() {
                inventory_failed_to_send |= tokio::select! { _ = &mut shutdown => break 'connected true, result = session.send(&inventory) => result.is_err() };
            }
        }
        let mut renewal_interval = tokio::time::interval(Duration::from_secs(3600));
        renewal_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut renewal_id: Option<String> = None;
        let (trust_jobs, mut trust_job_rx) = mpsc::channel::<(String, Vec<u8>, Vec<u8>)>(16);
        let (trust_results, mut trust_result_rx) = mpsc::channel(16);
        let trust_dir = state_dir.map(std::path::Path::to_path_buf);
        let trust_bound = dial_ca.clone();
        let trust_key = credentials.key.clone();
        tokio::spawn(async move {
            while let Some((id, ca, signature)) = trust_job_rx.recv().await {
                let fingerprint = nova_pki::sha384_hex(&ca);
                let dir = trust_dir.clone();
                let bound = trust_bound.clone();
                let key = trust_key.clone();
                let result = tokio::task::spawn_blocking(move || {
                    let dir = dir.ok_or(nova_pair::TrustError::Storage)?;
                    nova_pair::accept_trust_offer(
                        &dir, &key, &bound, &ca, &signature,
                        SystemTime::now().duration_since(UNIX_EPOCH)
                            .unwrap_or_default().as_secs() as i64,
                    ).map(|_| ())
                }).await.unwrap_or(Err(nova_pair::TrustError::Storage));
                if trust_results.send((id, fingerprint, result)).await.is_err() { break; }
            }
        });
        let interval = session.heartbeat_interval().unwrap_or(DEFAULT_HEARTBEAT);
        let mut heartbeat =
            tokio::time::interval_at(tokio::time::Instant::now() + interval, interval);
        let mut desktop_tick = tokio::time::interval_at(
            tokio::time::Instant::now() + desktop_period, desktop_period,
        );
        desktop_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut desktop_refresh: Option<tokio::task::JoinHandle<bool>> = None;
        let mut deferral = ScreenDeferral::default();
        loop {
            if inventory_failed_to_send {
                break;
            }
            if let Some(message) = pending.take() {
                if let Message::NodeDesktopCall(call) = &message.message {
                    if !ipc.as_ref().is_some_and(|ipc| ipc.contains(&call.call_id)) { continue; }
                }
                if accepted_minor < 4 && matches!(message.message, Message::AttentionEvent(_)) {
                    continue;
                }
                let result = tokio::select! {
                    _ = &mut shutdown => break 'connected true,
                    result = session.send(&message) => result,
                };
                if result.is_err() {
                    if !matches!(message.message, Message::NodeDesktopCall(_)) { pending = Some(message); }
                    break;
                }
            }
            tokio::select! {
                _ = &mut shutdown => break 'connected true,
                _ = desktop_tick.tick(), if cfg!(target_os = "linux") && desktop_refresh.is_none() => {
                    let handler = handler.clone();
                    desktop_refresh = Some(tokio::task::spawn_blocking(move || handler.refresh_desktop()));
                },
                result = async { desktop_refresh.as_mut().unwrap().await }, if desktop_refresh.is_some() => {
                    desktop_refresh = None;
                    if let Err(error) = result {
                        eprintln!("desktop refresh failed: {error}");
                        continue;
                    }
                    let current = handler.last_screen.lock().unwrap_or_else(|e| e.into_inner()).clone();
                    let stale = current != advertised_screen;
                    let now = tokio::time::Instant::now();
                    if !stale {
                        deferral.observe(now, None, session_screen_wait);
                        continue;
                    }
                    let rate_ready = screen_reconnect_ready(last_screen_reconnect, now, desktop_period);
                    let reason = if child.is_some_and(|(_, _, relay)| relay.is_running()) {
                        Some(DeferralKind::Child)
                    } else if let Some(busy) = handler.busy_reason() {
                        Some(match busy {
                            crate::Busy::Dispatch => DeferralKind::Dispatch,
                            crate::Busy::Desktop => DeferralKind::Desktop,
                            crate::Busy::Command => DeferralKind::Command,
                            crate::Busy::Transfer => DeferralKind::Transfer,
                            crate::Busy::Sessions => DeferralKind::Sessions,
                        })
                    } else if pending.is_some() || !rx.is_empty() {
                        Some(DeferralKind::Queue)
                    } else if !rate_ready {
                        Some(DeferralKind::Rate)
                    } else { None };
                    let (force, log) = deferral.observe(now, reason, session_screen_wait);
                    if let Some(log) = log { eprintln!("{log}"); }
                    if rate_ready && pending.is_none() && rx.is_empty() && (reason.is_none() || force) {
                        if force { eprintln!("desktop: reconnecting to announce the screen; an agent session request is still running"); }
                        last_screen_reconnect = Some(now);
                        screen_reconnect = true;
                        break;
                    }
                },
                _ = heartbeat.tick() => {
                    let ts = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64;
                    let result = tokio::select! {
                        _ = &mut shutdown => break 'connected true,
                        result = session.send_heartbeat(ts) => result,
                    };
                    if result.is_err() { break; }
                },
                _ = renewal_interval.tick(), if renewer.is_some() => {
                    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() as i64;
                    if let Some(renewer) = renewer.as_mut() {
                        match renewer.poll(accepted_minor, now) {
                            Ok(Some(request)) => {
                                static NEXT_RENEWAL_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                                let id = format!("cert-renew-{now}-{}", NEXT_RENEWAL_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
                                let message = nova_proto::Envelope::new(&id, &credentials.node_id, None, Message::CertRenew(nova_proto::CertRenew { csr: request.csr, nonce: request.nonce }));
                                renewer.sent(&id, now);
                                renewal_id = Some(id);
                                let result = tokio::select! {
                                    _ = &mut shutdown => break 'connected true,
                                    result = session.send(&message) => result,
                                };
                                if let Err(error) = result { eprintln!("renewal send failed: {error}"); break; }
                            }
                            Ok(None) => {},
                            Err(error) => eprintln!("renewal poll failed: {error}"),
                        }
                    }
                },
                Some((id, fingerprint, result)) = trust_result_rx.recv() => {
                    let reason = match result {
                        Ok(()) => None,
                        Err(nova_pair::TrustError::Invalid) => {
                            Some(nova_proto::TrustRefusal::Invalid)
                        }
                        Err(nova_pair::TrustError::Storage) => {
                            Some(nova_proto::TrustRefusal::Storage)
                        }
                    };
                    let reply = nova_proto::Envelope::new(
                        format!("trust-result-{id}"), &credentials.node_id, Some(id),
                        Message::TrustUpdateResult(nova_proto::TrustUpdateResult {
                            fingerprint, ok: reason.is_none(), reason,
                        }),
                    );
                    if session.send(&reply).await.is_err() { break; }
                },
                message = rx.recv() => { pending = message; },
                Some(message) = child_rx.recv() => {
                    if accepted_minor < 4 && matches!(message.message, Message::AttentionEvent(_)) { continue; }
                    if matches!(message.message, Message::InventoryReport(_))
                        && child.is_some_and(|(_, _, relay)| relay.last_inventory().as_ref() != Some(&message)) {
                        continue;
                    }
                    if session.send(&message).await.is_err() {
                        if child_terminal(&message) { pending = Some(message); }
                        else { eprintln!("dropping child output: core disconnected"); }
                        break;
                    }
                },
                // nova-link retains partial reads when next() is cancelled.
                event = session.next() => match event {
                    Ok(Event::Message(envelope)) => {
                        if let Message::TrustUpdate(update) = &envelope.message {
                            if accepted_minor >= nova_proto::TRUST_MINOR
                                && envelope.node == credentials.node_id
                            {
                                let ca = nova_pair::unhex(&update.next_ca).unwrap_or_default();
                                let signature = nova_pair::unhex(&update.signature)
                                    .unwrap_or_default();
                                if let Err(error) = trust_jobs.try_send(
                                    (envelope.id, ca, signature),
                                ) {
                                    let (id, ca, _) = error.into_inner();
                                    let reply = nova_proto::Envelope::new(
                                        format!("trust-result-{id}"),
                                        &credentials.node_id, Some(id),
                                        Message::TrustUpdateResult(nova_proto::TrustUpdateResult {
                                            fingerprint: nova_pki::sha384_hex(&ca), ok: false,
                                            reason: Some(nova_proto::TrustRefusal::Storage),
                                        }),
                                    );
                                    if session.send(&reply).await.is_err() { break; }
                                }
                            }
                            continue;
                        }
                        if matches!(envelope.message, Message::CertRenewResult(_)) ||
                            (matches!(envelope.message, Message::Error(_)) && renewal_id.as_deref().is_some_and(|id| envelope.r#ref.as_deref() == Some(id))) {
                            if let (Some(renewer), Some(id)) = (renewer.as_mut(), envelope.r#ref.as_deref()) {
                                let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() as i64;
                                let mut reason = nova_pair::renewal::RetryReason::Unknown;
                                let bundle = match &envelope.message {
                                    Message::CertRenewResult(result) => {
                                        if let Some(value) = &result.bundle {
                                            serde_json::from_str::<nova_pair::SignedBundle>(value).ok()
                                        } else {
                                            reason = match result.reason.unwrap_or(nova_proto::CertRenewReason::Unknown) {
                                                nova_proto::CertRenewReason::Unavailable => nova_pair::renewal::RetryReason::Unavailable,
                                                nova_proto::CertRenewReason::RateLimited => nova_pair::renewal::RetryReason::RateLimited,
                                                nova_proto::CertRenewReason::Revoked => nova_pair::renewal::RetryReason::Revoked,
                                                nova_proto::CertRenewReason::KeyMismatch => nova_pair::renewal::RetryReason::KeyMismatch,
                                                nova_proto::CertRenewReason::InvalidCsr => nova_pair::renewal::RetryReason::InvalidCsr,
                                                nova_proto::CertRenewReason::Unknown => nova_pair::renewal::RetryReason::Unknown,
                                            };
                                            None
                                        }
                                    }
                                    Message::Error(error) => {
                                        if matches!(error.code, nova_proto::ErrorCode::Busy | nova_proto::ErrorCode::Internal) { reason = nova_pair::renewal::RetryReason::Unavailable; }
                                        None
                                    }
                                    _ => None,
                                };
                                let reply = match &bundle {
                                    Some(bundle) => nova_pair::renewal::RenewalReply::Bundle(bundle),
                                    None => nova_pair::renewal::RenewalReply::Refused(reason),
                                };
                                match renewer.reply(id, reply, now) {
                                    nova_pair::renewal::RenewalOutcome::Ignored => {},
                                    nova_pair::renewal::RenewalOutcome::Stored => eprintln!("renewal stored"),
                                    nova_pair::renewal::RenewalOutcome::Failed => eprintln!("renewal failed: {reason:?}"),
                                    nova_pair::renewal::RenewalOutcome::InvalidBundle(error) => eprintln!("renewal failed: invalid bundle: {error}"),
                                }
                            }
                            continue;
                        }
                        if let Some((id, name, relay)) = child.filter(|(id, _, _)| envelope.node == *id) {
                            if let Err(error) = relay.send(&envelope).await {
                                let (code, message) = match error {
                                    ChildError::Full => (nova_proto::ErrorCode::Busy, format!("child {name} is busy")),
                                    _ => (nova_proto::ErrorCode::Offline, format!("child {name} is not running")),
                                };
                                let reply = Handler::new(id, mpsc::channel(1).0).error(&envelope.id, code, &message);
                                if session.send(&reply).await.is_err() { break; }
                            }
                        } else if let Message::NodeDesktopResult(result) = &envelope.message {
                            if let Some(ipc) = &ipc { ipc.deliver(result.clone()); }
                        } else if !matches!(envelope.message, Message::Heartbeat(_)) {
                            let ticket = DispatchTicket::for_message(&handler, &envelope.message);
                            match dispatch_tx.try_send((generation, envelope, ticket)) {
                                Ok(()) => {},
                                Err(mpsc::error::TrySendError::Closed(_)) => return Err("dispatcher stopped".into()),
                                Err(mpsc::error::TrySendError::Full((_, envelope, _))) => {
                                    let reply = handler.error(&envelope.id, nova_proto::ErrorCode::Busy, "client is busy");
                                    if session.send(&reply).await.is_err() { break; }
                                }
                            }
                        }
                    },
                    Ok(Event::Offline) | Err(_) => break,
                    Ok(_) => {},
                }
            }
        }
        false
        };
        online.send_replace(false);
        if let Some(ipc) = &ipc { ipc.disconnect(); }
        if let Some(cleanup) = desktop_guard.cleanup() {
            match tokio::time::timeout(Duration::from_secs(5), cleanup).await {
                Ok(Ok(())) => {},
                Ok(Err(error)) => eprintln!("desktop cleanup worker failed: {error}"),
                Err(_) => eprintln!("desktop cleanup timed out"),
            }
        }
        if shutdown_requested { return Ok(()); }
        if let Some(renewer) = renewer.as_mut() {
            let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() as i64;
            renewer.disconnected(now);
        }
        #[cfg(unix)]
        attention_minor.store(0, std::sync::atomic::Ordering::Release);
        if connected_at.elapsed() >= STABLE_SESSION {
            attempts = 0;
        }
        if screen_reconnect { continue; }
        let delay = Backoff::new(INITIAL_BACKOFF, MAX_BACKOFF).delay(attempts);
        attempts = attempts.saturating_add(1);
        tokio::select! {
            _ = &mut shutdown => return Ok(()),
            _ = tokio::time::sleep(delay) => {},
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nova_link::{Acceptor, CertStatus, HelloPolicy};
    use nova_pair::BoundCredentials;
    use nova_pki::{Ca, PkiKey, Role};
    use nova_proto::{Envelope, FsList};
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn connected_child_terminals_wait_for_capacity() {
        tokio::time::timeout(Duration::from_secs(20), async {
            let (input, output) = mpsc::channel(2);
            let (forward, mut received) = mpsc::channel(1);
            let (_online, state) = tokio::sync::watch::channel(true);
            let handler = Handler::new("node/child", mpsc::channel(1).0);
            let first = handler.error("first", nova_proto::ErrorCode::Invalid, "first");
            let second = handler.error("second", nova_proto::ErrorCode::Invalid, "second");
            forward.send(first).await.unwrap();
            let task = tokio::spawn(forward_child_output(output, forward, state));
            input.send(second).await.unwrap();
            drop(input);
            tokio::task::yield_now().await;
            assert_eq!(
                received.recv().await.unwrap().r#ref.as_deref(),
                Some("first")
            );
            assert_eq!(
                received.recv().await.unwrap().r#ref.as_deref(),
                Some("second")
            );
            task.await.unwrap();
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn inventory_error_keeps_serving_and_retries_on_reconnect() {
        tokio::time::timeout(Duration::from_secs(20), async {
            use std::sync::atomic::{AtomicUsize, Ordering};
            let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
            let ca = Ca::generate(now).unwrap();
            let server_key = PkiKey::generate().unwrap();
            let server = ca.issue_server(&["127.0.0.1".into()], &server_key, now).unwrap();
            let tls = nova_pki::server_config(ca.cert_der(), vec![server.der.into()], &server_key).unwrap();
            let acceptor = Acceptor::new(tls, ca.cert_der().to_vec(), nova_link::Config::new("core"), Arc::new(|_| CertStatus::Valid));
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let key = Arc::new(PkiKey::generate().unwrap());
            let cert = ca.issue_client(&key.csr_der().unwrap(), "node", Role::Node, now).unwrap();
            let credentials = BoundCredentials {
                node_id: "node".into(),
                role: "node".into(),
                ca_cert_der: ca.cert_der().to_vec(),
                ca_certs: vec![ca.cert_der().to_vec()],
                core_addrs: vec![listener.local_addr().unwrap().to_string()],
                client_cert_chain: vec![cert.der],
                key,
                ca_certs_all: vec![ca.cert_der().to_vec()],
            };
            let attempts = Arc::new(AtomicUsize::new(0));
            let calls = attempts.clone();
            let (stop, stopped) = tokio::sync::oneshot::channel();
            let client = tokio::spawn(serve_with_capacity(credentials, nova_link::Config::new("node"), async { let _ = stopped.await; }, 64, None, mpsc::channel(1).1, tokio::sync::watch::channel(false).0, None, Some(Box::new(crate::desktop::NoScreen)), None, move |handler| {
                let calls = calls.clone();
                async move {
                    if calls.fetch_add(1, Ordering::SeqCst) == 0 { Err("injected failure".into()) }
                    else { handler.inventory_report().await.map_err(|e| e.to_string()) }
                }
            }));
            let (socket, _) = listener.accept().await.unwrap();
            let mut session = acceptor.accept(socket).await.unwrap();
            let negotiated = session.serve_hello(&HelloPolicy::default()).await.unwrap();
            assert_eq!(negotiated.hello.capabilities.unwrap().screen, None);
            session.send(&Envelope::new("desktop", "core", None, Message::DesktopOpen(nova_proto::DesktopOpen { session: "s".into(), controller: "test".into(), purple_border: true }))).await.unwrap();
            let Event::Message(reply) = session.next().await.unwrap() else { panic!("expected no screen error") };
            assert_eq!(reply.r#ref.as_deref(), Some("desktop"));
            assert!(matches!(reply.message, Message::Error(e) if e.code == nova_proto::ErrorCode::NoScreen));
            session.send(&Envelope::new("list", "core", None, Message::FsList(FsList { path: ".".into() }))).await.unwrap();
            let Event::Message(reply) = session.next().await.unwrap() else { panic!("expected reply") };
            assert_eq!(reply.r#ref.as_deref(), Some("list"));
            assert!(matches!(reply.message, Message::FsResult(_)));
            drop(session);
            let (socket, _) = listener.accept().await.unwrap();
            let mut session = acceptor.accept(socket).await.unwrap();
            session.serve_hello(&HelloPolicy::default()).await.unwrap();
            assert!(matches!(session.next().await.unwrap(), Event::Message(e) if matches!(e.message, Message::InventoryReport(_))));
            assert_eq!(attempts.load(Ordering::SeqCst), 2);
            stop.send(()).unwrap();
            client.await.unwrap().unwrap();
        }).await.unwrap();
    }

    #[test]
    fn screen_reconnect_is_limited_to_one_per_period() {
        let now = tokio::time::Instant::now();
        let period = Duration::from_secs(10);
        assert!(screen_reconnect_ready(None, now, period));
        assert!(!screen_reconnect_ready(Some(now), now + period - Duration::from_millis(1), period));
        assert!(screen_reconnect_ready(Some(now), now + period, period));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn screen_deferral_limits_and_single_log() {
        let now = tokio::time::Instant::now();
        let mut deferral = ScreenDeferral::default();
        let limit = Duration::from_secs(60);
        assert_eq!(deferral.observe(now, Some(DeferralKind::Sessions), limit), (false, None));
        assert_eq!(deferral.observe(now + Duration::from_secs(10), Some(DeferralKind::Sessions), limit), (false, Some("desktop: screen change waits for sessions")));
        assert_eq!(deferral.observe(now + Duration::from_secs(59), Some(DeferralKind::Sessions), limit), (false, None));
        assert_eq!(deferral.observe(now + limit, Some(DeferralKind::Sessions), limit), (true, None));
        assert_eq!(deferral.observe(now + limit * 2, Some(DeferralKind::Command), limit), (false, Some("desktop: screen change waits for command")));
        assert_eq!(deferral.observe(now + limit * 3, Some(DeferralKind::Child), limit), (false, Some("desktop: screen change waits for child")));
        assert_eq!(deferral.observe(now + limit * 4, Some(DeferralKind::Sessions), limit), (false, None));
        assert_eq!(deferral.observe(now + limit * 5, Some(DeferralKind::Command), limit), (false, None));
        deferral.observe(now + limit * 6, None, limit);
        assert_eq!(deferral.observe(now + limit * 7, Some(DeferralKind::Sessions), limit), (false, None));
        assert_eq!(deferral.observe(now + limit * 7 + Duration::from_secs(10), Some(DeferralKind::Sessions), limit), (false, Some("desktop: screen change waits for sessions")));
    }

    #[cfg(target_os = "linux")]
    async fn busy_screen_reconnect(session_busy: bool) {
        tokio::time::timeout(Duration::from_secs(12), async {
            let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
            let ca = Ca::generate(now).unwrap();
            let key = PkiKey::generate().unwrap();
            let cert = ca.issue_server(&["127.0.0.1".into()], &key, now).unwrap();
            let tls = nova_pki::server_config(ca.cert_der(), vec![cert.der.into()], &key).unwrap();
            let acceptor = Acceptor::new(tls, ca.cert_der().to_vec(), nova_link::Config::new("core"), Arc::new(|_| CertStatus::Valid));
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let key = Arc::new(PkiKey::generate().unwrap());
            let cert = ca.issue_client(&key.csr_der().unwrap(), "node", Role::Node, now).unwrap();
            let credentials = BoundCredentials { node_id: "node".into(), role: "node".into(), ca_cert_der: ca.cert_der().to_vec(), ca_certs: vec![ca.cert_der().to_vec()], ca_certs_all: vec![ca.cert_der().to_vec()], core_addrs: vec![listener.local_addr().unwrap().to_string()], client_cert_chain: vec![cert.der], key };
            let fake = crate::desktop::Fake::default();
            fake.set_screen_missing(true);
            let next = fake.clone();
            let desktop = crate::desktop::DesktopSessions::with_factory(Box::new(crate::desktop::NoScreen), Box::new(move || Some(Box::new(next.clone()))));
            let (handler_tx, mut handler_rx) = mpsc::unbounded_channel();
            let (stop, stopped) = tokio::sync::oneshot::channel();
            let limit = Duration::from_millis(400);
            let client = tokio::spawn(serve_with_period(credentials, nova_link::Config::new("node"), async { let _ = stopped.await; }, 64, None, mpsc::channel(1).1, tokio::sync::watch::channel(false).0, None, Some(desktop), None, Duration::from_millis(30), limit, move |handler| {
                let _ = handler_tx.send(handler.clone());
                async move { handler.inventory_report().await.map_err(|e| e.to_string()) }
            }));
            let (socket, _) = listener.accept().await.unwrap();
            let mut first = acceptor.accept(socket).await.unwrap();
            assert!(first.serve_hello(&HelloPolicy::default()).await.unwrap().hello.capabilities.unwrap().screen.is_none());
            let handler = handler_rx.recv().await.unwrap();
            assert!(matches!(first.next().await.unwrap(), Event::Message(_)));
            let _test_guard = if session_busy { Some(crate::sessions::REPLAY_TEST_LOCK.lock().await) } else { None };
            let bridge = if session_busy { Some(crate::sessions::lock_for_test().await) } else { None };
            if session_busy {
                first.send(&nova_proto::Envelope::new("stuck", "core", None, Message::SessionList(nova_proto::SessionList {}))).await.unwrap();
                while handler.session_dispatch_count.load(std::sync::atomic::Ordering::Acquire) == 0 { tokio::time::sleep(Duration::from_millis(5)).await; }
            } else {
                first.send(&nova_proto::Envelope::new("command", "core", None, Message::ExecRequest(nova_proto::ExecRequest { command: nova_proto::ExecCommand::Shell { line: "sleep 2".into() }, cwd: None, env: Default::default(), stdin: false, timeout_secs: None, max_output_bytes: None }))).await.unwrap();
                while handler.running.lock().unwrap().is_empty() { tokio::time::sleep(Duration::from_millis(5)).await; }
            }
            fake.set_screen_missing(false);
            assert!(tokio::time::timeout(if session_busy { Duration::from_millis(300) } else { limit * 3 }, listener.accept()).await.is_err());
            let (socket, _) = listener.accept().await.unwrap();
            let mut second = acceptor.accept(socket).await.unwrap();
            assert!(second.serve_hello(&HelloPolicy::default()).await.unwrap().hello.capabilities.unwrap().screen.is_some());
            drop(bridge);
            if session_busy {
                tokio::time::timeout(Duration::from_secs(5), async {
                    while handler.session_dispatch_count.load(std::sync::atomic::Ordering::Acquire) != 0 { tokio::time::sleep(Duration::from_millis(10)).await; }
                }).await.unwrap();
            }
            stop.send(()).unwrap();
            client.await.unwrap().unwrap();
        }).await.unwrap();
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn stuck_session_reconnects_after_limit() { busy_screen_reconnect(true).await; }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn running_command_delays_screen_reconnect() { busy_screen_reconnect(false).await; }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn idle_screen_loss_reconnects_with_updated_hello() {
        tokio::time::timeout(Duration::from_secs(8), async {
            let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
            let ca = Ca::generate(now).unwrap();
            let key = PkiKey::generate().unwrap();
            let cert = ca.issue_server(&["127.0.0.1".into()], &key, now).unwrap();
            let tls = nova_pki::server_config(ca.cert_der(), vec![cert.der.into()], &key).unwrap();
            let acceptor = Acceptor::new(tls, ca.cert_der().to_vec(), nova_link::Config::new("core"), Arc::new(|_| CertStatus::Valid));
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let key = Arc::new(PkiKey::generate().unwrap());
            let cert = ca.issue_client(&key.csr_der().unwrap(), "node", Role::Node, now).unwrap();
            let credentials = BoundCredentials { node_id: "node".into(), role: "node".into(), ca_cert_der: ca.cert_der().to_vec(), ca_certs: vec![ca.cert_der().to_vec()], ca_certs_all: vec![ca.cert_der().to_vec()], core_addrs: vec![listener.local_addr().unwrap().to_string()], client_cert_chain: vec![cert.der], key };
            let fake = crate::desktop::Fake::default();
            let (stop, stopped) = tokio::sync::oneshot::channel();
            let client = tokio::spawn(serve_with_period(credentials, nova_link::Config::new("node"), async { let _ = stopped.await; }, 64, None, mpsc::channel(1).1, tokio::sync::watch::channel(false).0, None, Some(crate::desktop::DesktopSessions::new(Box::new(fake.clone()))), None, Duration::from_millis(100), SESSION_SCREEN_WAIT, |handler| async move { handler.inventory_report().await.map_err(|e| e.to_string()) }));
            let (socket, _) = listener.accept().await.unwrap();
            let mut first = acceptor.accept(socket).await.unwrap();
            let hello = first.serve_hello(&HelloPolicy::default()).await.unwrap();
            assert!(hello.hello.capabilities.unwrap().screen.is_some());
            assert!(matches!(first.next().await.unwrap(), Event::Message(_)));
            fake.set_screen_missing(true);
            let (socket, _) = listener.accept().await.unwrap();
            let mut second = acceptor.accept(socket).await.unwrap();
            let hello = second.serve_hello(&HelloPolicy::default()).await.unwrap();
            assert!(hello.hello.capabilities.unwrap().screen.is_none());
            stop.send(()).unwrap();
            client.await.unwrap().unwrap();
        }).await.unwrap();
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn idle_screen_reconnect_uses_updated_ca_trust() {
        tokio::time::timeout(Duration::from_secs(15), async {
            struct SilentAnnouncer;
            impl Announcer for SilentAnnouncer {
                fn announce(&self, _: &Announcement) -> std::io::Result<()> { Ok(()) }
                fn withdraw(&self) {}
            }
            let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
            let dir = tempfile::tempdir().unwrap();
            let pairing = PairingClient::open(dir.path(), nova_pair::App::Client, nova_pair::ClientInfo {
                name: "node".into(), os: "test".into(), user: "test".into(),
            }).unwrap();
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let ca = Ca::generate(now - 86400).unwrap();
            let server_key = PkiKey::generate().unwrap();
            let server = ca.issue_server(&["127.0.0.1".into()], &server_key, now).unwrap();
            let tls = nova_pki::server_config(ca.cert_der(), vec![server.der.into()], &server_key).unwrap();
            let acceptor = Acceptor::new(tls, ca.cert_der().to_vec(), nova_link::Config::new("core"), Arc::new(|_| CertStatus::Valid));
            let enrollment = pairing.start(Arc::new(SilentAnnouncer), "127.0.0.1:0".parse().unwrap()).await.unwrap();
            let mut contact = nova_pair::connect(&enrollment.endpoint.to_string(), None).await.unwrap();
            let csr = contact.fetch_csr().await.unwrap();
            let cert = ca.issue_client(&csr, "node", nova_pair::App::Client.role(), now).unwrap();
            let bundle = nova_pair::Bundle {
                node_id: "node".into(), role: "node".into(), nonce: contact.hello.nonce.clone(),
                core_addrs: vec![listener.local_addr().unwrap().to_string()],
                ca_cert: nova_pair::hex(ca.cert_der()), client_cert: nova_pair::hex(&cert.der),
            };
            contact.send_bundle(&bundle.sign(&ca).unwrap()).await.unwrap();
            enrollment.wait().await;
            let credentials = pairing.bound_credentials().unwrap().unwrap();
            let renewer = nova_pair::renewal::Renewer::new(pairing, &credentials);
            let fake = crate::desktop::Fake::default();
            let desktop = crate::desktop::DesktopSessions::new(Box::new(fake.clone()));
            let state_dir = dir.path().to_owned();
            let (stop, stopped) = tokio::sync::oneshot::channel();
            let task = tokio::spawn(async move {
                serve_with_period(credentials, nova_link::Config::new("node"), async { let _ = stopped.await; },
                    64, None, mpsc::channel(1).1, tokio::sync::watch::channel(false).0,
                    Some(&state_dir), Some(desktop), Some(renewer), Duration::from_millis(100), SESSION_SCREEN_WAIT,
                    |handler| async move { handler.inventory_report().await.map_err(|e| e.to_string()) }).await
            });
            let (socket, _) = listener.accept().await.unwrap();
            let mut first = acceptor.accept(socket).await.unwrap();
            let hello = first.serve_hello(&HelloPolicy::default()).await.unwrap();
            assert!(hello.hello.capabilities.unwrap().screen.is_some());
            let next = Ca::generate_next(now, &ca).unwrap();
            let offer = ca.sign_offer(next.cert_der()).unwrap();
            first.send(&Envelope::new("offer", "node", None, Message::TrustUpdate(nova_proto::TrustUpdate {
                next_ca: nova_pair::hex(&offer.next_ca), signature: nova_pair::hex(&offer.signature),
            }))).await.unwrap();
            loop {
                if let Event::Message(envelope) = first.next().await.unwrap() {
                    if let Message::TrustUpdateResult(result) = envelope.message {
                        assert!(result.ok);
                        assert_eq!(envelope.r#ref.as_deref(), Some("offer"));
                        break;
                    }
                }
            }
            let next_key = PkiKey::generate().unwrap();
            let next_server = next.issue_server(&["127.0.0.1".into()], &next_key, now).unwrap();
            let roots = [ca.cert_der(), next.cert_der()];
            let tls = nova_pki::server_config_with(&roots, vec![next_server.der.into()], &next_key, None).unwrap();
            let acceptor = Acceptor::with_trust(tls, roots.iter().map(|root| root.to_vec()).collect(),
                nova_link::Config::new("core"), Arc::new(|_| CertStatus::Valid), Arc::new(move || now));
            fake.set_screen_missing(true);
            let (socket, _) = listener.accept().await.unwrap();
            let mut second = acceptor.accept(socket).await.expect("screen reconnect must trust successor CA");
            let hello = second.serve_hello(&HelloPolicy::default()).await.unwrap();
            assert!(hello.hello.capabilities.unwrap().screen.is_none());
            stop.send(()).unwrap();
            task.await.unwrap().unwrap();
        }).await.unwrap();
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn session_dispatch_is_classified_separately() {
        let _test_guard = crate::sessions::REPLAY_TEST_LOCK.lock().await;
        let (tx, _) = mpsc::channel(8);
        let handler = Handler::with_desktop_backend("node", tx, Box::new(crate::desktop::Fake::default()));
        let ticket = DispatchTicket::for_message(&handler, &Message::SessionList(nova_proto::SessionList {}));
        assert_eq!(handler.busy_reason(), Some(crate::Busy::Sessions));
        drop(ticket);
        assert!(handler.is_idle());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn idle_waits_for_desktop_control_to_end() {
        let fake = crate::desktop::Fake::default();
        let (tx, _) = mpsc::channel(8);
        let handler = Handler::with_desktop_backend("node", tx, Box::new(fake));
        assert!(handler.is_idle());
        {
            let mut desktop = handler.desktop.lock().unwrap();
            desktop.dispatch(Message::DesktopOpen(nova_proto::DesktopOpen {
                session: "active".into(), controller: "test".into(), purple_border: true,
            })).unwrap();
        }
        assert!(!handler.is_idle());
        handler.disconnect_desktop();
        assert!(handler.is_idle());
        let ticket = DispatchTicket::new(handler.dispatch_count.clone());
        assert!(!handler.is_idle());
        drop(ticket);
        assert!(handler.is_idle());
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn desktop_open_refresh_is_bounded() {
        let fake = crate::desktop::Fake::default();
        let (tx, mut rx) = mpsc::channel(8);
        let mut handler = Handler::with_desktop_backend("node", tx, Box::new(crate::desktop::NoScreen));
        let next = fake.clone();
        handler.desktop = Arc::new(std::sync::Mutex::new(
            crate::desktop::DesktopSessions::with_factory(
                Box::new(crate::desktop::NoScreen),
                Box::new(move || {
                    std::thread::sleep(Duration::from_secs(3));
                    Some(Box::new(next.clone()))
                }),
            ),
        ));
        let message = Message::DesktopOpen(nova_proto::DesktopOpen {
            session: "new".into(), controller: "test".into(), purple_border: true,
        });
        let start = tokio::time::Instant::now();
        handler.handle(Envelope::new("open", "core", None, message)).await;
        let reply = rx.recv().await.unwrap();
        assert!(matches!(reply.message, Message::Error(error) if error.code == nova_proto::ErrorCode::NoScreen));
        assert!(start.elapsed() < Duration::from_millis(2500));
        assert!(fake.calls().is_empty());
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn desktop_open_refreshes_missing_backend() {
        let fake = crate::desktop::Fake::default();
        let (tx, mut rx) = mpsc::channel(8);
        let mut handler = Handler::with_desktop_backend("node", tx, Box::new(crate::desktop::NoScreen));
        let next = fake.clone();
        handler.desktop = Arc::new(std::sync::Mutex::new(
            crate::desktop::DesktopSessions::with_factory(
                Box::new(crate::desktop::NoScreen),
                Box::new(move || Some(Box::new(next.clone()))),
            ),
        ));
        let message = Message::DesktopOpen(nova_proto::DesktopOpen {
            session: "new".into(), controller: "test".into(), purple_border: true,
        });
        handler.handle(Envelope::new("open", "core", None, message)).await;
        let reply = rx.recv().await.unwrap();
        assert!(matches!(reply.message, Message::DesktopResult(result) if result.ok));
        assert_eq!(handler.screen(), fake.screen());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn busy_desktop_preserves_advertised_screen() {
        let fake = crate::desktop::Fake::default();
        let (tx, _) = mpsc::channel(8);
        let handler = Handler::with_desktop_backend("node", tx, Box::new(fake.clone()));
        let expected = fake.screen();
        assert_eq!(handler.screen(), expected);
        fake.set_screen_missing(true);
        assert_eq!(handler.screen(), expected);
        let _guard = handler.desktop.lock().unwrap();
        assert_eq!(handler.screen(), expected);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn hello_refresh_skips_active_or_locked_desktop() {
        let fake = crate::desktop::Fake::default();
        let (tx, _) = mpsc::channel(8);
        let handler = Handler::with_desktop_backend("node", tx, Box::new(fake.clone()));
        let expected = fake.screen();
        handler.desktop.lock().unwrap().dispatch(Message::DesktopOpen(nova_proto::DesktopOpen {
            session: "active".into(), controller: "test".into(), purple_border: true,
        })).unwrap();
        fake.set_screen_missing(true);
        assert!(!handler.refresh_desktop_inner(true));
        assert!(!handler.refresh_desktop_inner(true));
        assert_eq!(handler.screen(), expected);
        let guard = handler.desktop.lock().unwrap();
        assert!(!handler.refresh_desktop_inner(true));
        assert_eq!(guard.active_session().as_deref(), Some("active"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn handler_refresh_ends_lost_desktop() {
        let fake = crate::desktop::Fake::default();
        let (tx, _) = mpsc::channel(8);
        let mut handler = Handler::with_desktop_backend("node", tx, Box::new(fake.clone()));
        let next = fake.clone();
        handler.desktop = Arc::new(std::sync::Mutex::new(
            crate::desktop::DesktopSessions::with_factory(
                Box::new(fake.clone()),
                Box::new(move || Some(Box::new(next.clone()))),
            ),
        ));
        {
            let mut desktop = handler.desktop.lock().unwrap();
            desktop.dispatch(Message::DesktopOpen(nova_proto::DesktopOpen {
                session: "old".into(), controller: "test".into(), purple_border: true,
            })).unwrap();
        }
        fake.set_screen_missing(true);
        assert!(!handler.refresh_desktop());
        assert!(handler.refresh_desktop());
        assert!(handler.desktop.lock().unwrap().active_session().is_none());
        assert!(fake.calls().contains(&"release_all".to_owned()));
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn reconnect_hello_uses_current_screen() {
        tokio::time::timeout(Duration::from_secs(20), async {
            let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
            let ca = Ca::generate(now).unwrap();
            let server_key = PkiKey::generate().unwrap();
            let server = ca.issue_server(&["127.0.0.1".into()], &server_key, now).unwrap();
            let tls = nova_pki::server_config(ca.cert_der(), vec![server.der.into()], &server_key).unwrap();
            let acceptor = Acceptor::new(tls, ca.cert_der().to_vec(), nova_link::Config::new("core"), Arc::new(|_| CertStatus::Valid));
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let key = Arc::new(PkiKey::generate().unwrap());
            let cert = ca.issue_client(&key.csr_der().unwrap(), "node", Role::Node, now).unwrap();
            let credentials = BoundCredentials { node_id: "node".into(), role: "node".into(), ca_cert_der: ca.cert_der().to_vec(), ca_certs: vec![ca.cert_der().to_vec()], ca_certs_all: vec![ca.cert_der().to_vec()], core_addrs: vec![listener.local_addr().unwrap().to_string()], client_cert_chain: vec![cert.der], key };
            let fake = crate::desktop::Fake::default();
            let expected = fake.screen();
            let available = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let flag = available.clone();
            let backend = fake.clone();
            let desktop = crate::desktop::DesktopSessions::with_factory(
                Box::new(crate::desktop::NoScreen), Box::new(move || {
                    flag.load(std::sync::atomic::Ordering::SeqCst)
                        .then(|| Box::new(backend.clone()) as Box<dyn crate::desktop::DesktopBackend>)
                }),
            );
            let (stop, stopped) = tokio::sync::oneshot::channel();
            let client = tokio::spawn(serve_with_period(credentials, nova_link::Config::new("node"), async { let _ = stopped.await; }, 64, None, mpsc::channel(1).1, tokio::sync::watch::channel(false).0, None, Some(desktop), None, Duration::from_secs(3600), SESSION_SCREEN_WAIT, |handler| async move { handler.inventory_report().await.map_err(|e| e.to_string()) }));
            let (socket, _) = listener.accept().await.unwrap();
            let mut session = acceptor.accept(socket).await.unwrap();
            let hello = session.serve_hello(&HelloPolicy::default()).await.unwrap();
            assert_eq!(hello.hello.capabilities.unwrap().screen, None);
            assert!(matches!(session.next().await.unwrap(), Event::Message(_)));
            available.store(true, std::sync::atomic::Ordering::SeqCst);
            drop(session);
            let (socket, _) = listener.accept().await.unwrap();
            let mut session = acceptor.accept(socket).await.unwrap();
            let hello = session.serve_hello(&HelloPolicy::default()).await.unwrap();
            assert_eq!(hello.hello.capabilities.unwrap().screen, expected);
            fake.set_screen_missing(true);
            drop(session);
            let (socket, _) = listener.accept().await.unwrap();
            let mut session = acceptor.accept(socket).await.unwrap();
            let hello = session.serve_hello(&HelloPolicy::default()).await.unwrap();
            assert_eq!(hello.hello.capabilities.unwrap().screen, expected);
            drop(session);
            let (socket, _) = listener.accept().await.unwrap();
            let mut session = acceptor.accept(socket).await.unwrap();
            let hello = session.serve_hello(&HelloPolicy::default()).await.unwrap();
            assert_eq!(hello.hello.capabilities.unwrap().screen, None);
            stop.send(()).unwrap();
            client.await.unwrap().unwrap();
        }).await.unwrap();
    }

    #[tokio::test]
    async fn disconnect_closes_desktop_and_reconnect_can_open() {
        tokio::time::timeout(Duration::from_secs(20), async {
            let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
            let ca = Ca::generate(now).unwrap();
            let server_key = PkiKey::generate().unwrap();
            let server = ca.issue_server(&["127.0.0.1".into()], &server_key, now).unwrap();
            let tls = nova_pki::server_config(ca.cert_der(), vec![server.der.into()], &server_key).unwrap();
            let acceptor = Acceptor::new(tls, ca.cert_der().to_vec(), nova_link::Config::new("core"), Arc::new(|_| CertStatus::Valid));
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let key = Arc::new(PkiKey::generate().unwrap());
            let cert = ca.issue_client(&key.csr_der().unwrap(), "node", Role::Node, now).unwrap();
            let credentials = BoundCredentials {
                node_id: "node".into(),
                role: "node".into(),
                ca_cert_der: ca.cert_der().to_vec(),
                ca_certs: vec![ca.cert_der().to_vec()],
                core_addrs: vec![listener.local_addr().unwrap().to_string()],
                client_cert_chain: vec![cert.der],
                key,
                ca_certs_all: vec![ca.cert_der().to_vec()],
            };
            let fake = crate::desktop::Fake::default();
            let (stop, stopped) = tokio::sync::oneshot::channel();
            let client = tokio::spawn(serve_with_capacity(credentials, nova_link::Config::new("node"), async { let _ = stopped.await; }, 64, None, mpsc::channel(1).1, tokio::sync::watch::channel(false).0, None, Some(Box::new(fake.clone())), None, |handler| async move { handler.inventory_report().await.map_err(|e| e.to_string()) }));
            let (socket, _) = listener.accept().await.unwrap();
            let mut session = acceptor.accept(socket).await.unwrap();
            session.serve_hello(&HelloPolicy::default()).await.unwrap();
            assert!(matches!(session.next().await.unwrap(), Event::Message(e) if matches!(e.message, Message::InventoryReport(_))));
            let open = |id: &str| Envelope::new(id, "core", None, Message::DesktopOpen(nova_proto::DesktopOpen { session: id.into(), controller: "test".into(), purple_border: true }));
            session.send(&open("first")).await.unwrap();
            assert!(matches!(session.next().await.unwrap(), Event::Message(e) if matches!(e.message, Message::DesktopResult(ref r) if r.ok)));
            #[cfg(unix)] {
                let request = nova_proto::ExecRequest { command: nova_proto::ExecCommand::Shell { line: "printf started; sleep 60".into() }, cwd: None, env: Default::default(), stdin: false, timeout_secs: None, max_output_bytes: None };
                session.send(&Envelope::new("exec", "core", None, Message::DesktopExec(nova_proto::DesktopExec { session: "first".into(), request }))).await.unwrap();
                assert!(matches!(session.next().await.unwrap(), Event::Message(e) if matches!(e.message, Message::DesktopExecStream(_))));
            }
            drop(session);
            let (socket, _) = listener.accept().await.unwrap();
            let mut session = acceptor.accept(socket).await.unwrap();
            session.serve_hello(&HelloPolicy::default()).await.unwrap();
            assert!(matches!(session.next().await.unwrap(), Event::Message(e) if matches!(e.message, Message::InventoryReport(_))));
            #[cfg(unix)]
            assert!(matches!(session.next().await.unwrap(), Event::Message(e) if matches!(e.message, Message::DesktopExecResult(ref r) if r.session == "first" && r.result.cancelled)));
            assert_eq!(fake.calls(), vec!["border:true", "release_all", "border:false"]);
            session.send(&open("second")).await.unwrap();
            assert!(matches!(session.next().await.unwrap(), Event::Message(e) if matches!(e.message, Message::DesktopResult(ref r) if r.ok)));
            stop.send(()).unwrap();
            client.await.unwrap().unwrap();
            assert_eq!(fake.calls(), vec!["border:true", "release_all", "border:false", "border:true", "release_all", "border:false"]);
        }).await.unwrap();
    }

    async fn cleanup_does_not_stop_reconnect(panic_release: bool) {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
        let ca = Ca::generate(now).unwrap();
        let server_key = PkiKey::generate().unwrap();
        let server = ca.issue_server(&["127.0.0.1".into()], &server_key, now).unwrap();
        let tls = nova_pki::server_config(ca.cert_der(), vec![server.der.into()], &server_key).unwrap();
        let acceptor = Acceptor::new(tls, ca.cert_der().to_vec(), nova_link::Config::new("core"), Arc::new(|_| CertStatus::Valid));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let key = Arc::new(PkiKey::generate().unwrap());
        let cert = ca.issue_client(&key.csr_der().unwrap(), "node", Role::Node, now).unwrap();
        let credentials = BoundCredentials {
            node_id: "node".into(),
            role: "node".into(),
            ca_cert_der: ca.cert_der().to_vec(),
            ca_certs: vec![ca.cert_der().to_vec()],
            core_addrs: vec![listener.local_addr().unwrap().to_string()],
            client_cert_chain: vec![cert.der],
            key,
            ca_certs_all: vec![ca.cert_der().to_vec()],
        };
        let fake = crate::desktop::Fake::default();
        fake.set_release_blocked(!panic_release);
        fake.set_release_panics(panic_release);
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let client = tokio::spawn(serve_with_capacity(credentials, nova_link::Config::new("node"), async { let _ = stopped.await; }, 64, None, mpsc::channel(1).1, tokio::sync::watch::channel(false).0, None, Some(Box::new(fake.clone())), None, |handler| async move { handler.inventory_report().await.map_err(|e| e.to_string()) }));
        let (socket, _) = listener.accept().await.unwrap();
        let mut session = acceptor.accept(socket).await.unwrap();
        session.serve_hello(&HelloPolicy::default()).await.unwrap();
        assert!(matches!(session.next().await.unwrap(), Event::Message(e) if matches!(e.message, Message::InventoryReport(_))));
        session.send(&Envelope::new("open", "core", None, Message::DesktopOpen(nova_proto::DesktopOpen { session: "s".into(), controller: "test".into(), purple_border: true }))).await.unwrap();
        assert!(matches!(session.next().await.unwrap(), Event::Message(e) if matches!(e.message, Message::DesktopResult(ref r) if r.ok)));
        drop(session);
        let reconnect = tokio::time::timeout(Duration::from_secs(8), listener.accept()).await;
        fake.set_release_blocked(false);
        let _ = stop.send(());
        let result = tokio::time::timeout(Duration::from_secs(8), client).await;
        assert!(fake.calls().iter().any(|call| call == "release_all"));
        assert!(reconnect.is_ok(), "reconnect stalled during cleanup");
        assert!(matches!(result, Ok(Ok(Ok(())))), "serve failed after cleanup: {result:?}");
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn disconnect_during_slow_refresh_keeps_runtime_responsive() {
        let (tx, _) = mpsc::channel(1);
        let mut handler = Handler::with_desktop_backend("node", tx, Box::new(crate::desktop::NoScreen));
        let (started, ready) = tokio::sync::oneshot::channel();
        let mut started = Some(started);
        handler.desktop = Arc::new(std::sync::Mutex::new(crate::desktop::DesktopSessions::with_factory(
            Box::new(crate::desktop::NoScreen), Box::new(move || {
                if let Some(started) = started.take() { let _ = started.send(()); }
                std::thread::sleep(Duration::from_millis(500));
                None
            }),
        )));
        let handler = Arc::new(handler);
        let worker = handler.clone();
        let refresh = tokio::task::spawn_blocking(move || worker.refresh_desktop());
        ready.await.unwrap();
        let mut guard = DesktopConnectionGuard(Some(handler));
        let start = std::time::Instant::now();
        let cleanup = guard.cleanup().unwrap();
        assert!(start.elapsed() < Duration::from_millis(250));
        tokio::time::timeout(Duration::from_millis(100), tokio::time::sleep(Duration::from_millis(10))).await.unwrap();
        assert!(!cleanup.is_finished());
        refresh.await.unwrap();
        cleanup.await.unwrap();
    }

    #[tokio::test]
    async fn blocked_cleanup_does_not_stop_reconnect() { cleanup_does_not_stop_reconnect(false).await; }

    #[tokio::test]
    async fn panicking_cleanup_does_not_stop_reconnect() { cleanup_does_not_stop_reconnect(true).await; }

    #[tokio::test]
    async fn stale_queued_desktop_open_is_discarded() {
        let fake = crate::desktop::Fake::default();
        let (tx, mut rx) = mpsc::channel(8);
        let handler = Handler::with_desktop_backend("node", tx, Box::new(fake.clone()));
        let old = handler.desktop_generation();
        let queued = Envelope::new("old", "core", None, Message::DesktopOpen(nova_proto::DesktopOpen { session: "old".into(), controller: "test".into(), purple_border: true }));
        handler.invalidate_desktop_generation();
        handler.disconnect_desktop();
        handler.handle_generation(queued, Some(old)).await;
        assert!(fake.calls().is_empty());
        assert!(rx.try_recv().is_err());
        let fresh = Envelope::new("new", "core", None, Message::DesktopOpen(nova_proto::DesktopOpen { session: "new".into(), controller: "test".into(), purple_border: true }));
        handler.handle_generation(fresh, Some(handler.desktop_generation())).await;
        assert!(matches!(rx.recv().await.unwrap().message, Message::DesktopResult(r) if r.ok));
        assert_eq!(fake.calls(), vec!["border:true"]);
    }

    #[tokio::test]
    async fn full_outbound_channel_does_not_deadlock_dispatch() {
        tokio::time::timeout(Duration::from_secs(20), async {
            let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
            let ca = Ca::generate(now).unwrap();
            let server_key = PkiKey::generate().unwrap();
            let server = ca.issue_server(&["127.0.0.1".into()], &server_key, now).unwrap();
            let tls = nova_pki::server_config(ca.cert_der(), vec![server.der.into()], &server_key).unwrap();
            let acceptor = Acceptor::new(tls, ca.cert_der().to_vec(), nova_link::Config::new("core"), Arc::new(|_| CertStatus::Valid));
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let key = Arc::new(PkiKey::generate().unwrap());
            let cert = ca.issue_client(&key.csr_der().unwrap(), "node", Role::Node, now).unwrap();
            let credentials = BoundCredentials {
                node_id: "node".into(),
                role: "node".into(),
                ca_cert_der: ca.cert_der().to_vec(),
                ca_certs: vec![ca.cert_der().to_vec()],
                core_addrs: vec![listener.local_addr().unwrap().to_string()],
                client_cert_chain: vec![cert.der],
                key,
                ca_certs_all: vec![ca.cert_der().to_vec()],
            };
            let (stop, stopped) = tokio::sync::oneshot::channel();
            let client = tokio::spawn(serve_with_capacity(credentials, nova_link::Config::new("node"), async { let _ = stopped.await; }, 1, None, mpsc::channel(1).1, tokio::sync::watch::channel(false).0, None, Some(Box::new(crate::desktop::Fake::default())), None, |handler| async move { handler.inventory_report().await.map_err(|e| e.to_string()) }));
            let (socket, _) = listener.accept().await.unwrap();
            let mut session = acceptor.accept(socket).await.unwrap();
            let negotiated = session.serve_hello(&HelloPolicy::default()).await.unwrap();
            assert_eq!(negotiated.hello.capabilities.unwrap().screen, crate::desktop::Fake::default().screen());
            assert!(matches!(session.next().await.unwrap(), Event::Message(e) if matches!(e.message, Message::InventoryReport(_))));
            for i in 0..20 {
                session.send(&Envelope::new(format!("list-{i}"), "core", None, Message::FsList(FsList { path: ".".into() }))).await.unwrap();
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
            for i in 0..20 {
                let Event::Message(e) = session.next().await.unwrap() else { panic!("expected response") };
                assert_eq!(e.r#ref.as_deref(), Some(format!("list-{i}").as_str()));
                assert!(matches!(e.message, Message::FsResult(_)), "{:?}", e.message);
            }
            stop.send(()).unwrap();
            client.await.unwrap().unwrap();
        }).await.unwrap();
    }
}
