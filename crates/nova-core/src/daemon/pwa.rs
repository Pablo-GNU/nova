use std::{collections::HashMap, convert::Infallible, future::Future, io,
    net::{IpAddr, SocketAddr}, pin::Pin, sync::{Arc, Weak, atomic::{AtomicBool, Ordering}},
    task::{Context, Poll},
    time::{Duration, Instant}};

use http_body_util::{combinators::UnsyncBoxBody, BodyExt, Full};
use hyper::{body::{Bytes, Incoming}, service::service_fn, Method, Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use sha2::{Digest, Sha256};
use tokio::{io::{AsyncRead, AsyncWrite, ReadBuf}, net::TcpListener,
    sync::{watch, Semaphore}, task::JoinSet};
use tokio_rustls::{rustls, TlsAcceptor};

pub use crate::services::pwa_cert::Store as PwaCertStore;
pub use crate::services::pwa_issue::{IssueError, Issuer};
pub use crate::services::pwa_pages::Pages;
use crate::services::pwa_pages::Page;
mod door;
#[cfg(unix)]
pub(super) mod gateway;
pub use door::{Backend, Channel, DoorTimeouts, FileBody, Frame, PairRefusal, Session};

/// Parse a listener address restricted to the Tailscale IPv4 range.
pub fn parse_listen(value: &str) -> Result<SocketAddr, String> {
    let address: SocketAddr = value.parse().map_err(|_| "invalid PWA listen address")?;
    match address.ip() {
        IpAddr::V4(ip) if u32::from(ip) & 0xffc0_0000 == 0x6440_0000
            && address.port() != 0 => Ok(address),
        _ => Err("PWA listen address must be a Tailscale IPv4 address with a nonzero port".into()),
    }
}

#[derive(Clone)]
pub struct PwaConfig {
    listen: SocketAddr,
    host: String,
    loopback: bool,
    idle: Duration,
    backend: Option<Arc<dyn Backend>>,
    pages: Option<Arc<Pages>>,
    timeouts: DoorTimeouts,
}

impl PwaConfig {
    pub fn new(listen: SocketAddr, name: &str) -> Result<Self, String> {
        parse_listen(&listen.to_string())?;
        if !crate::services::pwa_cert::valid_name(name) {
            return Err("invalid PWA host name".into());
        }
        let host = if listen.port() == 443 { name.to_owned() }
            else { format!("{name}:{}", listen.port()) };
        Ok(Self { listen, host, loopback: false, idle: Duration::from_secs(60), backend: None,
            pages: None, timeouts: DoorTimeouts::default() })
    }

    pub(crate) fn name(&self) -> &str {
        self.host.split(':').next().unwrap_or("")
    }

    pub(crate) fn origin(&self) -> String {
        format!("https://{}:{}", self.name(), self.listen.port())
    }

    #[doc(hidden)]
    pub fn for_tests(listen: SocketAddr, name: &str) -> Self {
        assert_eq!(listen.ip(), IpAddr::V4(std::net::Ipv4Addr::LOCALHOST));
        let host = if listen.port() == 443 { name.to_owned() }
            else { format!("{name}:{}", listen.port()) };
        Self { listen, host, loopback: true, idle: Duration::from_secs(60), backend: None,
            pages: None, timeouts: DoorTimeouts::default() }
    }

    pub fn with_pages(mut self, pages: Arc<Pages>) -> Self {
        self.pages = Some(pages);
        self
    }

    pub fn with_backend(mut self, backend: Arc<dyn Backend>) -> Self {
        self.backend = Some(backend);
        self
    }

    #[doc(hidden)]
    pub fn with_timeouts_for_tests(mut self, timeouts: DoorTimeouts) -> Self {
        assert!(self.loopback);
        self.timeouts = timeouts;
        self
    }

    #[doc(hidden)]
    pub fn with_idle_for_tests(mut self, idle: Duration) -> Self {
        assert!(self.loopback);
        self.idle = idle;
        self
    }
}

pub fn parse_settings(listen: Option<&str>, name: Option<&str>)
    -> Result<Option<PwaConfig>, String> {
    match (listen.filter(|value| !value.is_empty()), name.filter(|value| !value.is_empty())) {
        (None, None) => Ok(None),
        (Some(address), Some(name)) => PwaConfig::new(parse_listen(address)?, name).map(Some),
        _ => Err("PWA requires both listen address and Tailscale name".into()),
    }
}

fn peer_allowed(peer: IpAddr, loopback: bool) -> bool {
    match peer {
        IpAddr::V4(ip) => {
            u32::from(ip) & 0xffc0_0000 == 0x6440_0000
                || loopback && ip == std::net::Ipv4Addr::LOCALHOST
        }
        IpAddr::V6(ip) => match ip.to_ipv4_mapped() {
            Some(ip) => peer_allowed(IpAddr::V4(ip), loopback),
            None => ip.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0],
        },
    }
}

struct StaticFile {
    path: &'static str,
    kind: &'static str,
    bytes: &'static [u8],
}

const FILES: &[StaticFile] = &[
    StaticFile { path: "/", kind: "text/html; charset=utf-8",
        bytes: include_bytes!("../../pwa/index.html") },
    StaticFile { path: "/manifest.webmanifest", kind: "application/manifest+json",
        bytes: include_bytes!("../../pwa/manifest.webmanifest") },
    StaticFile { path: "/sw.js", kind: "text/javascript; charset=utf-8",
        bytes: include_bytes!("../../pwa/sw.js") },
    StaticFile { path: "/icon-192.png", kind: "image/png",
        bytes: include_bytes!("../../pwa/icon-192.png") },
    StaticFile { path: "/icon-512.png", kind: "image/png",
        bytes: include_bytes!("../../pwa/icon-512.png") },
    StaticFile { path: "/apple-touch-icon.png", kind: "image/png",
        bytes: include_bytes!("../../pwa/apple-touch-icon.png") },
];

type PwaBody = UnsyncBoxBody<Bytes, io::Error>;

fn response(status: StatusCode, body: Bytes, kind: &'static str, host: &str)
    -> Response<PwaBody> {
    let csp = format!(concat!("default-src 'none'; script-src 'self'; style-src 'self'; ",
        "img-src 'self' blob: data:; connect-src 'self' wss://{host}; manifest-src 'self'; ",
        "worker-src 'self'; media-src 'self' blob:; form-action 'none'; ",
        "base-uri 'none'; frame-ancestors 'none'"), host = host);
    Response::builder().status(status).header("content-type", kind)
        .header("content-security-policy", csp)
        .header("x-content-type-options", "nosniff")
        .header("referrer-policy", "no-referrer")
        .header("cross-origin-opener-policy", "same-origin")
        .header("permissions-policy", "microphone=(self), camera=(), geolocation=()")
        // HSTS applies to the host across ports, including unrelated services.
        .header("cache-control", "no-store")
        .body(Full::new(body).map_err(|never| match never {}).boxed_unsync()).unwrap()
}

fn host_matches(actual: &str, expected: &str) -> bool {
    actual.eq_ignore_ascii_case(expected) || !expected.contains(':')
        && actual.strip_suffix(":443").is_some_and(|host| host.eq_ignore_ascii_case(expected))
}

fn valid_host(request: &Request<Incoming>, host: &str) -> bool {
    let mut hosts = request.headers().get_all(hyper::header::HOST).iter();
    hosts.next().and_then(|v| v.to_str().ok()).is_some_and(|v| host_matches(v, host))
        && hosts.next().is_none()
}

// WebKit PDF rendering in a CSP sandbox has not been established.
#[allow(dead_code)]
pub(super) fn file_policy() -> &'static str {
    "default-src 'none'; frame-ancestors 'self'"
}

fn matches_etag(request: &Request<Incoming>, etag: &str) -> bool {
    request.headers().get_all(hyper::header::IF_NONE_MATCH).iter()
        .filter_map(|value| value.to_str().ok()).flat_map(|value| value.split(','))
        .map(str::trim).any(|value| value == "*" || value.strip_prefix("W/")
            .unwrap_or(value) == etag)
}

fn page_response(request: &Request<Incoming>, page: &Page, host: &str) -> Response<PwaBody> {
    let unchanged = matches_etag(request, &page.etag);
    let status = if unchanged { StatusCode::NOT_MODIFIED } else { StatusCode::OK };
    let body = if unchanged || request.method() == Method::HEAD { Bytes::new() }
        else { page.body.clone() };
    let mut result = response(status, body, page.kind, host);
    let headers = result.headers_mut();
    let policy = format!("{}; frame-src 'self'", headers["content-security-policy"]
        .to_str().unwrap());
    headers.insert("content-security-policy", policy.parse().unwrap());
    let cache = if page.kind.starts_with("image/") { "private, max-age=86400" }
        else { "no-cache" };
    headers.insert(hyper::header::CACHE_CONTROL, cache.parse().unwrap());
    headers.insert(hyper::header::ETAG, page.etag.parse().unwrap());
    if !unchanged {
        headers.insert(hyper::header::CONTENT_LENGTH, page.body.len().to_string().parse().unwrap());
    }
    result
}

fn respond(request: &Request<Incoming>, host: &str, pages: Option<&Pages>) -> Response<PwaBody> {
    if !valid_host(request, host) {
        return response(StatusCode::MISDIRECTED_REQUEST, Bytes::new(), "text/plain", host);
    }
    let path = request.uri().path();
    let file = FILES.iter().find(|file| file.path == path && !(path == "/" && pages.is_some()));
    let page = if file.is_none() { pages.and_then(|pages| pages.get(path)) } else { None };
    if file.is_none() && page.is_none() {
        return response(StatusCode::NOT_FOUND, Bytes::new(), "text/plain", host);
    }
    if !matches!(*request.method(), Method::GET | Method::HEAD) {
        let mut result = response(StatusCode::METHOD_NOT_ALLOWED, Bytes::new(), "text/plain", host);
        result.headers_mut().insert(hyper::header::ALLOW,
            hyper::header::HeaderValue::from_static("GET, HEAD"));
        return result;
    }
    if let Some(page) = page { return page_response(request, page, host); }
    let file = file.unwrap();
    let digest = Sha256::digest(file.bytes);
    let etag = format!("\"{}\"", digest.iter().map(|b| format!("{b:02x}"))
        .collect::<String>());
    let unchanged = matches_etag(request, &etag);
    let status = if unchanged { StatusCode::NOT_MODIFIED } else { StatusCode::OK };
    let body = if unchanged || request.method() == Method::HEAD {
        Bytes::new()
    } else {
        Bytes::from_static(file.bytes)
    };
    let mut result = response(status, body, file.kind, host);
    let headers = result.headers_mut();
    headers.insert(hyper::header::CACHE_CONTROL,
        hyper::header::HeaderValue::from_static("no-cache"));
    headers.insert(hyper::header::ETAG, etag.parse().unwrap());
    if !unchanged {
        headers.insert(hyper::header::CONTENT_LENGTH,
            file.bytes.len().to_string().parse().unwrap());
    }
    result
}

struct IdleStream<T> {
    inner: T,
    deadline: Pin<Box<tokio::time::Sleep>>,
    idle: Duration,
}

impl<T> IdleStream<T> {
    fn new(inner: T, idle: Duration) -> Self {
        Self { inner, deadline: Box::pin(tokio::time::sleep(idle)), idle }
    }

    fn reset(&mut self) {
        self.deadline.as_mut().reset(tokio::time::Instant::now() + self.idle);
    }

    fn timeout(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.deadline.as_mut().poll(cx) {
            Poll::Ready(()) => Poll::Ready(Err(io::Error::new(io::ErrorKind::TimedOut,
                "pwa connection idle"))),
            Poll::Pending => Poll::Pending,
        }
    }
}

impl<T: AsyncRead + Unpin> AsyncRead for IdleStream<T> {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>)
        -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        match Pin::new(&mut self.inner).poll_read(cx, buf) {
            Poll::Ready(result) => {
                if result.is_ok() && buf.filled().len() > before { self.reset(); }
                Poll::Ready(result)
            }
            Poll::Pending => self.timeout(cx),
        }
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for IdleStream<T> {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8])
        -> Poll<io::Result<usize>> {
        match Pin::new(&mut self.inner).poll_write(cx, buf) {
            Poll::Ready(result) => {
                if result.as_ref().is_ok_and(|n| *n > 0) { self.reset(); }
                Poll::Ready(result)
            }
            Poll::Pending => match self.timeout(cx) {
                Poll::Ready(Err(error)) => Poll::Ready(Err(error)),
                _ => Poll::Pending,
            },
        }
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match Pin::new(&mut self.inner).poll_flush(cx) {
            Poll::Ready(result) => Poll::Ready(result),
            Poll::Pending => self.timeout(cx),
        }
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match Pin::new(&mut self.inner).poll_shutdown(cx) {
            Poll::Ready(result) => Poll::Ready(result),
            Poll::Pending => self.timeout(cx),
        }
    }
}

fn accept_retry(_: &io::Error, last: &mut Option<Instant>, now: Instant) -> (Duration, bool) {
    let log = last.is_none_or(|at| now.duration_since(at) >= Duration::from_secs(60));
    if log { *last = Some(now); }
    (Duration::from_millis(100), log)
}

fn certificate_problem(error: &crate::services::pwa_cert::Error) -> &'static str {
    if let Some(error) = error.downcast_ref::<io::Error>() {
        return if error.kind() == io::ErrorKind::NotFound { "missing" } else { "unreadable" };
    }
    match error.to_string().as_str() {
        "certificate name does not match" => "other name",
        "certificate not valid yet" => "not valid yet",
        "certificate expired" => "expired",
        _ => "invalid",
    }
}

fn renewal_delay(success: bool, has_certificate: bool, failures: &mut usize) -> i64 {
    if success { *failures = 0; return 12 * 3600; }
    if has_certificate { *failures = 0; return 3600; }
    let delay = [60, 120, 300, 600, 900][(*failures).min(4)];
    *failures = failures.saturating_add(1);
    delay
}

fn certificate_log_state(category: &'static str, has_certificate: bool) -> (&'static str, bool) {
    (category, has_certificate)
}

fn replace_issued(store: &PwaCertStore, pem: &[u8], now: i64) -> Result<(), IssueError> {
    store.replace_classified(pem, now).map(|_| ()).map_err(|error| match error {
        crate::services::pwa_cert::ReplaceError::Invalid(_) => IssueError::BadOutput,
        crate::services::pwa_cert::ReplaceError::Storage(_) => IssueError::LocalStorage,
    })
}

fn issue_problem(error: &IssueError) -> &'static str {
    match error {
        IssueError::NotFound => "not found",
        IssueError::NotPermitted => "not permitted",
        IssueError::TimedOut => "timed out",
        IssueError::Failed(_) => "process failed",
        IssueError::BadOutput => "bad output",
        IssueError::LocalStorage => "local storage",
    }
}

fn bind_problem(kind: io::ErrorKind) -> &'static str {
    match kind {
        io::ErrorKind::AddrInUse => "in use",
        io::ErrorKind::AddrNotAvailable => "not available (Tailscale down?)",
        io::ErrorKind::PermissionDenied => "not permitted",
        _ => "other",
    }
}

async fn wait_for_stop(stop: &mut watch::Receiver<bool>) {
    loop {
        if *stop.borrow() { return; }
        if stop.changed().await.is_err() { return; }
    }
}

struct ConnectionLimits {
    total: Arc<Semaphore>,
    peers: HashMap<IpAddr, Weak<Semaphore>>,
}

impl ConnectionLimits {
    fn new() -> Self {
        Self { total: Arc::new(Semaphore::new(64)), peers: HashMap::new() }
    }

    fn acquire(&mut self, peer: IpAddr)
        -> Option<(tokio::sync::OwnedSemaphorePermit, tokio::sync::OwnedSemaphorePermit)> {
        let total = self.total.clone().try_acquire_owned().ok()?;
        let peer = match peer {
            IpAddr::V6(ip) => ip.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(peer),
            ip => ip,
        };
        self.peers.retain(|_, entry| entry.strong_count() > 0);
        let slots = self.peers.get(&peer).and_then(Weak::upgrade).unwrap_or_else(|| {
            let slots = Arc::new(Semaphore::new(16));
            self.peers.insert(peer, Arc::downgrade(&slots));
            slots
        });
        let peer = slots.try_acquire_owned().ok()?;
        Some((total, peer))
    }
}

pub async fn serve(listener: TcpListener, tls: Arc<rustls::ServerConfig>, config: PwaConfig,
    stop: watch::Receiver<bool>) {
    let (_sender, receiver) = watch::channel(tls);
    serve_with_tls(listener, receiver, config, stop).await;
}

async fn serve_with_tls(listener: TcpListener, tls: watch::Receiver<Arc<rustls::ServerConfig>>,
    config: PwaConfig, mut stop: watch::Receiver<bool>) {
    if listener.local_addr().ok() != Some(config.listen) { return; }
    let mut connections = JoinSet::new();
    let hub = Arc::new(door::Hub::new(config.timeouts));
    let mut limits = ConnectionLimits::new();
    let mut last_accept_log: Option<Instant> = None;
    loop {
        if *stop.borrow() { break; }
        tokio::select! {
            biased;
            changed = stop.changed() => {
                if changed.is_err() || *stop.borrow() { break; }
            }
            Some(_) = connections.join_next(), if !connections.is_empty() => (),
            accepted = listener.accept() => {
                let (socket, peer) = match accepted {
                    Ok(result) => result,
                    Err(error) => {
                        let (delay, log) = accept_retry(&error, &mut last_accept_log,
                            Instant::now());
                        if log { eprintln!("pwa: accept failed; retrying"); }
                        tokio::select! {
                            _ = stop.changed() => (),
                            _ = tokio::time::sleep(delay) => (),
                        }
                        continue;
                    }
                };
                if !peer_allowed(peer.ip(), config.loopback) { continue; }
                let Some(permits) = limits.acquire(peer.ip()) else { continue };
                let acceptor = TlsAcceptor::from(tls.borrow().clone());
                let host = config.host.clone();
                let backend = config.backend.clone();
                let pages = config.pages.clone();
                let hub = hub.clone();
                let idle = config.idle;
                let mut connection_stop = stop.clone();
                connections.spawn(async move {
                    let permits = Arc::new(permits);
                    let stream = tokio::select! {
                        _ = wait_for_stop(&mut connection_stop) => return,
                        result = tokio::time::timeout(Duration::from_secs(10),
                            acceptor.accept(socket)) => match result {
                                Ok(Ok(stream)) => stream,
                                _ => return,
                            },
                    };
                    let mut builder = hyper::server::conn::http1::Builder::new();
                    builder.timer(TokioTimer::new()).header_read_timeout(Duration::from_secs(10));
                    let service_stop = connection_stop.clone();
                    let service = service_fn(move |request: Request<Incoming>| {
                        let host = host.clone();
                        let backend = backend.clone();
                        let pages = pages.clone();
                        let hub = hub.clone();
                        let stop = service_stop.clone();
                        let permits = permits.clone();
                        async move {
                            let result = if request.uri().path().starts_with("/api/") {
                                door::route(request, &host, backend, hub, stop, permits).await
                            } else { respond(&request, &host, pages.as_deref()) };
                            Ok::<_, Infallible>(result)
                        }
                    });
                    let connection = builder.serve_connection(
                        TokioIo::new(IdleStream::new(stream, idle)), service).with_upgrades();
                    tokio::pin!(connection);
                    tokio::select! {
                        _ = &mut connection => (),
                        _ = wait_for_stop(&mut connection_stop) => {
                            connection.as_mut().graceful_shutdown();
                            let _ = connection.await;
                        }
                    }
                });
            }
        }
    }
    drop(listener);
    if tokio::time::timeout(config.timeouts.stop, async {
        while connections.join_next().await.is_some() {}
        hub.finish().await;
    }).await.is_err() {
        connections.abort_all();
        hub.abort().await;
        while connections.join_next().await.is_some() {}
    }
}

/// Run the PWA listener, retrying certificate and bind failures until stopped.
pub async fn run(config: PwaConfig, store: PwaCertStore,
    clock: Arc<dyn Fn() -> i64 + Send + Sync>, every: Duration, stop: watch::Receiver<bool>) {
    run_with_issuer(config, store, clock, every, stop, None).await;
}

pub async fn run_with_issuer(config: PwaConfig, store: PwaCertStore,
    clock: Arc<dyn Fn() -> i64 + Send + Sync>, every: Duration, mut stop: watch::Receiver<bool>,
    issuer: Option<Arc<dyn Issuer>>) {
    assert!(!every.is_zero());
    let store = Arc::new(store);
    let mut revision = None;
    let mut attempted = false;
    let mut retry_load = false;
    let mut active: Option<(Arc<crate::services::pwa_cert::Loaded>,
        Arc<rustls::ServerConfig>)> = None;
    let mut issue_task: Option<tokio::task::JoinHandle<Result<(), IssueError>>> = None;
    let issue_cancel = Arc::new(AtomicBool::new(false));
    let mut next_issue = i64::MIN;
    let mut issue_result: Option<Result<(), IssueError>> = None;
    let mut issue_failures = 0;
    let mut listener_task: Option<(watch::Sender<bool>, tokio::task::JoinHandle<()>)> = None;
    let mut tls_sender: Option<watch::Sender<Arc<rustls::ServerConfig>>> = None;
    let mut cert_reason: Option<(&str, bool)> = None;
    let mut bind_reason: Option<&str> = None;
    loop {
        if *stop.borrow() { break; }
        let now = clock();
        if active.as_ref().is_some_and(|(cert, _)| now > cert.not_after) {
            active = None;
            if let Some((sender, task)) = listener_task.take() {
                sender.send_replace(true);
                let _ = task.await;
            }
            tls_sender = None;
        }
        let load_store = store.clone();
        let old_revision = revision.clone();
        let need_valid = active.is_none();
        let load = tokio::task::spawn_blocking(move || {
            let result = load_store.revision();
            let current = result.as_ref().ok().cloned();
            let changed = !attempted || current != old_revision;
            let loaded = match result {
                Err(error) => Some(Err(error.into())),
                Ok(_) if changed || need_valid || retry_load => {
                    Some(load_store.load(now).and_then(|loaded| {
                        let config = Arc::new(loaded.server_config()?);
                        Ok((Arc::new(loaded), config))
                    }))
                }
                _ => None,
            };
            let stable = load_store.revision().ok() == current;
            (current, loaded, stable)
        });
        let outcome = tokio::select! {
            _ = wait_for_stop(&mut stop) => break,
            outcome = load => outcome,
        };
        if let Ok((current, loaded, true)) = outcome {
            attempted = true;
            revision = current.clone();
            match loaded {
                Some(Ok((cert, next))) => {
                    retry_load = false;
                    active = Some((cert, next.clone()));
                    if let Some(sender) = &tls_sender { sender.send_replace(next); }
                    cert_reason = None;
                }
                Some(Err(error)) => {
                    retry_load = true;
                    let category = certificate_problem(&error);
                    let log_state = certificate_log_state(category, active.is_some());
                    if cert_reason != Some(log_state) {
                        if active.is_some() {
                            eprintln!("pwa: certificate {category}; retaining last good certificate");
                        } else {
                            eprintln!("pwa: certificate {category}; no valid certificate");
                        }
                        cert_reason = Some(log_state);
                    }
                }
                None => (),
            }
        }
        if issue_task.as_ref().is_some_and(|task| task.is_finished()) {
            let result = issue_task.take().unwrap().await.unwrap_or(Err(IssueError::Failed(None)));
            let delay = renewal_delay(result.is_ok(), active.is_some(), &mut issue_failures);
            next_issue = clock().saturating_add(delay);
            if issue_result.as_ref() != Some(&result) {
                match &result {
                    Ok(()) => eprintln!("pwa: certificate renewal succeeded"),
                    Err(error) => eprintln!("pwa: certificate renewal failed: {}",
                        issue_problem(error)),
                }
                issue_result = Some(result);
            }
        }
        if let Some(issuer) = &issuer {
            if issue_task.is_none() && now >= next_issue
                && PwaCertStore::due(active.as_ref().map(|(cert, _)| cert.as_ref()), now) {
                let issuer = issuer.clone();
                let store = store.clone();
                let clock = clock.clone();
                let cancel = issue_cancel.clone();
                let name = config.host.split(':').next().unwrap_or("").to_owned();
                issue_task = Some(tokio::task::spawn_blocking(move || {
                    let pem = issuer.issue_cancellable(&name, &cancel)?;
                    if cancel.load(Ordering::Acquire) { return Err(IssueError::TimedOut); }
                    replace_issued(&store, &pem, clock())
                }));
            }
        }
        if active.is_some() && listener_task.is_none() {
            match TcpListener::bind(config.listen).await {
                Ok(listener) => {
                    let (_, tls) = active.as_ref().unwrap();
                    let (sender, receiver) = watch::channel(tls.clone());
                    let (shutdown, rx) = watch::channel(false);
                    let task = tokio::spawn(serve_with_tls(listener, receiver, config.clone(), rx));
                    tls_sender = Some(sender);
                    listener_task = Some((shutdown, task));
                    bind_reason = None;
                }
                Err(error) => {
                    let category = bind_problem(error.kind());
                    if bind_reason != Some(category) {
                        eprintln!("pwa: listen address {category}; retrying");
                        bind_reason = Some(category);
                    }
                }
            }
        }
        tokio::select! {
            _ = wait_for_stop(&mut stop) => break,
            _ = tokio::time::sleep(every) => (),
        }
    }
    issue_cancel.store(true, Ordering::Release);
    if let Some((sender, _)) = &listener_task { sender.send_replace(true); }
    let shutdown = async {
        if let Some((_, task)) = listener_task { let _ = task.await; }
    };
    let issuance = async {
        if let Some(task) = issue_task { let _ = task.await; }
    };
    let _ = tokio::time::timeout(config.timeouts.stop, async {
        tokio::join!(shutdown, issuance);
    }).await;
}

#[cfg(test)]
mod tests {
    #[test]
    fn push_subject_is_pwa_origin_including_port() {
        for port in [443, 8443] {
            let config = super::PwaConfig::for_tests(
                format!("127.0.0.1:{port}").parse().unwrap(), "nova.example.ts.net");
            assert_eq!(config.origin(), format!("https://nova.example.ts.net:{port}"));
        }
    }
    use super::*;

    #[test]
    fn failed_certificate_replace_distinguishes_content_from_storage() {
        let tmp = tempfile::tempdir().unwrap();
        let store = PwaCertStore::new(tmp.path().join("cert"), "nova.example.ts.net").unwrap();
        assert_eq!(replace_issued(&store, b"invalid", 0), Err(IssueError::BadOutput));
        assert!(!tmp.path().join("cert/pwa.pem").exists());
        let now = crate::daemon::serve::now();
        let key = rcgen::KeyPair::generate().unwrap();
        let cert = rcgen::CertificateParams::new(vec!["nova.example.ts.net".into()]).unwrap()
            .self_signed(&key).unwrap();
        let pem = format!("{}{}", cert.pem(), key.serialize_pem());
        std::fs::create_dir(tmp.path().join("cert/pwa.pem")).unwrap();
        assert_eq!(replace_issued(&store, pem.as_bytes(), now), Err(IssueError::LocalStorage));
        assert!(tmp.path().join("cert/pwa.pem").is_dir());
    }

    #[test]
    fn failed_renewal_backoff_and_certificate_log_state() {
        let mut failures = 0;
        for minutes in [1, 2, 5, 10, 15, 15] {
            assert_eq!(renewal_delay(false, false, &mut failures), minutes * 60);
        }
        assert_eq!(renewal_delay(false, true, &mut failures), 3600);
        assert_eq!(renewal_delay(true, false, &mut failures), 12 * 3600);
        assert_eq!(renewal_delay(false, false, &mut failures), 60);
        assert_ne!(certificate_log_state("expired", true),
            certificate_log_state("expired", false));
        assert_eq!(certificate_log_state("expired", false), ("expired", false));
        assert_eq!(issue_problem(&IssueError::LocalStorage), "local storage");
    }

    #[test]
    fn accept_error_retry_is_bounded_and_rate_limited() {
        let now = Instant::now();
        let mut last = None;
        let error = io::Error::from(io::ErrorKind::Other);
        assert_eq!(accept_retry(&error, &mut last, now), (Duration::from_millis(100), true));
        assert_eq!(accept_retry(&error, &mut last, now + Duration::from_secs(59)),
            (Duration::from_millis(100), false));
        assert_eq!(accept_retry(&error, &mut last, now + Duration::from_secs(60)),
            (Duration::from_millis(100), true));
    }

    #[test]
    fn errors_are_reduced_to_safe_categories() {
        for (error, expected) in [
            (io::ErrorKind::NotFound, "missing"),
            (io::ErrorKind::PermissionDenied, "unreadable"),
            (io::ErrorKind::Other, "unreadable"),
        ] {
            let error: crate::services::pwa_cert::Error = io::Error::from(error).into();
            assert_eq!(certificate_problem(&error), expected);
        }
        for (error, expected) in [
            ("certificate name does not match", "other name"),
            ("certificate not valid yet", "not valid yet"),
            ("certificate expired", "expired"),
            ("other sensitive text", "invalid"),
        ] {
            let error: crate::services::pwa_cert::Error = error.into();
            assert_eq!(certificate_problem(&error), expected);
        }
        for (kind, expected) in [(io::ErrorKind::AddrInUse, "in use"),
            (io::ErrorKind::AddrNotAvailable, "not available (Tailscale down?)"),
            (io::ErrorKind::PermissionDenied, "not permitted"), (io::ErrorKind::Other, "other")] {
            assert_eq!(bind_problem(kind), expected);
        }
    }

    #[test]
    fn host_header_default_port_and_case() {
        let config = PwaConfig::new("100.64.0.1:443".parse().unwrap(), "nova.example.ts.net")
            .unwrap();
        assert_eq!(config.host, "nova.example.ts.net");
        let test_config = PwaConfig::for_tests("127.0.0.1:443".parse().unwrap(),
            "nova.example.ts.net");
        assert_eq!(test_config.host, config.host);
        for (expected, actual, accepted) in [
            ("nova.example.ts.net", "nova.example.ts.net", true),
            ("nova.example.ts.net", "nova.example.ts.net:443", true),
            ("nova.example.ts.net:8444", "nova.example.ts.net:8444", true),
            ("nova.example.ts.net:8444", "nova.example.ts.net", false),
            ("nova.example.ts.net", "other.example.ts.net", false),
            ("nova.example.ts.net", "nova.example.ts.net:8444", false),
            ("nova.example.ts.net", "NOVA.EXAMPLE.TS.NET", true),
            ("nova.example.ts.net:8444", "NOVA.EXAMPLE.TS.NET:8444", true),
            ("nova.example.ts.net", "", false),
        ] {
            assert_eq!(host_matches(actual, expected), accepted, "{expected} {actual}");
        }
    }

    #[test]
    fn connection_limit_guards_release_both_counters() {
        let mut limits = ConnectionLimits::new();
        let mut guards = Vec::new();
        for last in 1..=4 {
            let ip = IpAddr::V4(std::net::Ipv4Addr::new(100, 64, 0, last));
            for _ in 0..16 { guards.push(limits.acquire(ip).unwrap()); }
            assert!(limits.acquire(ip).is_none());
        }
        let other = "100.64.0.5".parse().unwrap();
        assert!(limits.acquire(other).is_none());
        drop(guards.pop());
        assert!(limits.acquire(other).is_some());
        let peer = "100.64.0.1".parse().unwrap();
        let mapped = "::ffff:100.64.0.1".parse().unwrap();
        drop(guards.pop());
        assert!(limits.acquire(peer).is_none());
        assert!(limits.acquire(mapped).is_none());
    }

    #[test]
    fn peer_boundaries_and_mapped_addresses() {
        for (ip, production, test) in [
            ("100.63.255.255", false, false), ("100.64.0.0", true, true),
            ("100.127.255.255", true, true), ("100.128.0.0", false, false),
            ("fd7a:115c:a1df:ffff::1", false, false), ("fd7a:115c:a1e0::", true, true),
            ("fd7a:115c:a1e0:ffff:ffff:ffff:ffff:ffff", true, true),
            ("fd7a:115c:a1e1::", false, false), ("::ffff:100.64.0.1", true, true),
            ("::ffff:127.0.0.1", false, true), ("127.0.0.1", false, true),
            ("127.0.0.2", false, false), ("::1", false, false),
        ] {
            let ip = ip.parse().unwrap();
            assert_eq!(peer_allowed(ip, false), production, "{ip}");
            assert_eq!(peer_allowed(ip, true), test, "{ip}");
        }
    }
}
