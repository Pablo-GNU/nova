use std::{collections::{HashMap, VecDeque}, convert::Infallible, future::Future, io,
    net::{IpAddr, Ipv4Addr, SocketAddr}, path::PathBuf, pin::Pin, sync::{Arc, Mutex, Weak},
    task::{Context, Poll}, time::Duration};

use http_body_util::{BodyExt, Full, Limited};
use hyper::{body::{Bytes, Incoming}, service::service_fn, Method, Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use sha2::{Digest, Sha256};
use tokio::{io::{AsyncRead, AsyncWrite, ReadBuf}, net::TcpListener,
    sync::{watch, Semaphore}, task::JoinSet};
use tokio_rustls::{rustls, TlsAcceptor};

pub fn parse_listen(value: &str) -> Result<SocketAddr, String> {
    let address: SocketAddr = value.parse().map_err(|_| {
        "admin listen must be an IPv4 address and port".to_owned()
    })?;
    match address.ip() {
        IpAddr::V4(ip) if ip.is_private() || ip.is_loopback() => Ok(address),
        _ => Err("admin listen must use a private IPv4 or loopback address".into()),
    }
}

pub(crate) fn valid_admin_net(listen: SocketAddr, net: (Ipv4Addr, u8)) -> bool {
    if net.1 > 32 { return false; }
    let mask = u32::MAX.checked_shl(u32::from(32 - net.1)).unwrap_or(0);
    let first = u32::from(net.0) & mask;
    let last = first | !mask;
    let mut ranges = vec![(0x0a00_0000, 0x0aff_ffff), (0xac10_0000, 0xac1f_ffff),
        (0xc0a8_0000, 0xc0a8_ffff)];
    if listen.ip().is_loopback() { ranges.push((0x7f00_0000, 0x7fff_ffff)); }
    ranges.iter().any(|(start, end)| first <= *end && last >= *start)
}

pub(crate) fn peer_allowed(listen: SocketAddr, net: (Ipv4Addr, u8), peer: IpAddr) -> bool {
    let IpAddr::V4(listen) = listen.ip() else { return false };
    let peer = match peer {
        IpAddr::V4(peer) => peer,
        IpAddr::V6(peer) => match peer.to_ipv4_mapped() {
            Some(peer) => peer,
            None => return false,
        },
    };
    if !(listen.is_private() || listen.is_loopback())
        || !valid_admin_net(SocketAddr::new(IpAddr::V4(listen), 0), net)
        || !(peer.is_private() || listen.is_loopback() && peer.is_loopback()) {
        return false;
    }
    let mask = u32::MAX.checked_shl(u32::from(32 - net.1)).unwrap_or(0);
    let network = u32::from(net.0) & mask;
    u32::from(peer) & mask == network
}

#[derive(Clone, Copy, Debug)]
pub struct AdminNet(pub Ipv4Addr, pub u8);

impl AdminNet {
    pub fn for_listen(listen: SocketAddr) -> Self {
        match listen.ip() {
            IpAddr::V4(ip) => Self(ip, 24),
            IpAddr::V6(_) => Self(Ipv4Addr::UNSPECIFIED, 33),
        }
    }
}

impl std::str::FromStr for AdminNet {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let (ip, prefix) = value.split_once('/').ok_or("admin network must be IPv4 CIDR")?;
        let ip = ip.parse().map_err(|_| "admin network must be IPv4 CIDR")?;
        let prefix: u8 = prefix.parse().map_err(|_| "invalid admin network prefix")?;
        if prefix > 32 {
            return Err("invalid admin network prefix".into());
        }
        Ok(Self(ip, prefix))
    }
}

#[derive(Clone)]
pub struct AdminLimits {
    pub clock: Arc<dyn Fn() -> u64 + Send + Sync>,
    #[doc(hidden)]
    pub hash_observer_for_test: Option<Arc<dyn Fn(bool) + Send + Sync>>,
    pub handshake: Duration,
    pub headers: Duration,
    pub idle: Duration,
    pub credential_poll: Duration,
    pub bind_retry: Duration,
    pub pair_probe: Duration,
    pub pair_confirm: Duration,
}

impl std::fmt::Debug for AdminLimits {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AdminLimits").field("handshake", &self.handshake)
            .field("headers", &self.headers).field("idle", &self.idle)
            .field("credential_poll", &self.credential_poll).field("bind_retry", &self.bind_retry)
            .finish_non_exhaustive()
    }
}

impl Default for AdminLimits {
    fn default() -> Self {
        Self { clock: Arc::new(|| super::serve::now().max(0) as u64), hash_observer_for_test: None,
            handshake: Duration::from_secs(10), headers: Duration::from_secs(10),
            idle: Duration::from_secs(30), credential_poll: Duration::from_secs(2),
            bind_retry: Duration::from_secs(5), pair_probe: Duration::from_secs(15),
            pair_confirm: Duration::from_secs(30) }
    }
}

#[derive(Clone, Debug)]
pub struct AdminConfig {
    pub listen: SocketAddr,
    pub net: AdminNet,
    pub limits: AdminLimits,
}

pub(crate) struct WebConfig {
    pub admin: AdminConfig,
    pub state_dir: PathBuf,
    pub started_at: i64,
    pub brain: watch::Receiver<Option<crate::brain::client::BrainClient>>,
    pub brain_status: watch::Receiver<crate::brain::supervisor::BrainStatus>,
    pub brain_jobs: Option<Arc<crate::brain_jobs::BrainJobs>>,
    pub brain_jobs_override: BrainJobsOverride,
    pub restart: Arc<crate::restart::RestartService>,
    pub restart_override: RestartOverride,
    #[cfg(unix)]
    pub providers: Arc<super::web_providers::WebProviders>,
    #[cfg(unix)]
    pub providers_override: ProvidersOverride,
    #[cfg(unix)]
    pub pairing: Arc<super::operator::PairingState>,
    #[cfg(unix)]
    pub desktop: Arc<Mutex<super::operator::DesktopState>>,
}

pub(crate) type PasswordHashHook = Arc<Mutex<Option<Arc<dyn Fn() + Send + Sync>>>>;
pub(crate) type BrainJobsOverride = Arc<Mutex<Option<Arc<crate::brain_jobs::BrainJobs>>>>;
pub(crate) type RestartOverride = Arc<Mutex<Option<Arc<crate::restart::RestartService>>>>;
#[cfg(unix)]
pub(crate) type ProvidersOverride = Arc<Mutex<Option<Arc<super::web_providers::WebProviders>>>>;

#[cfg(unix)]
#[derive(Clone)]
struct Download(Arc<Mutex<Option<std::fs::File>>>, u64);

#[cfg(unix)]
struct DownloadBody { file: tokio::fs::File, remaining: u64 }

#[cfg(unix)]
impl hyper::body::Body for DownloadBody {
    type Data = Bytes;
    type Error = io::Error;
    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>)
        -> Poll<Option<Result<hyper::body::Frame<Bytes>, io::Error>>> {
        if self.remaining == 0 { return Poll::Ready(None); }
        let mut bytes = vec![0; self.remaining.min(65536) as usize];
        let mut buf = ReadBuf::new(&mut bytes);
        match Pin::new(&mut self.file).poll_read(cx, &mut buf) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(Err(e)) => Poll::Ready(Some(Err(e))),
            Poll::Ready(Ok(())) => {
                let n = buf.filled().len();
                if n == 0 { self.remaining = 0; return Poll::Ready(Some(Err(io::Error::new(io::ErrorKind::UnexpectedEof, "backup truncated")))); }
                self.remaining -= n as u64;
                bytes.truncate(n);
                Poll::Ready(Some(Ok(hyper::body::Frame::data(Bytes::from(bytes)))))
            }
        }
    }
}

#[derive(Clone)]
struct PendingRestart(Arc<Mutex<Option<crate::restart::RestartPermit>>>);

#[derive(Clone)]
pub(crate) struct AdminStatus {
    pub configured: Option<SocketAddr>,
    pub bound: watch::Receiver<Option<SocketAddr>>,
    pub fingerprint: watch::Receiver<Option<String>>,
    pub reason: watch::Receiver<&'static str>,
    pub config_error: Option<&'static str>,
    pub password_hash_hook: PasswordHashHook,
}

fn tls_config(cfg: &WebConfig)
    -> Result<(TlsAcceptor, String), Box<dyn std::error::Error + Send + Sync>> {
    let now = super::serve::now();
    let cert = crate::services::web_cert::load_or_create(&cfg.state_dir,
        &[cfg.admin.listen.ip().to_string()], now)?;
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut tls = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?.with_no_client_auth()
        .with_single_cert(vec![cert.cert_der.into()],
            rustls::pki_types::PrivatePkcs8KeyDer::from(cert.key_der).into())?;
    tls.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok((TlsAcceptor::from(Arc::new(tls)), cert.sha256))
}

fn respond(status: StatusCode, body: impl Into<Bytes>, kind: &'static str)
    -> Response<Full<Bytes>> {
    Response::builder().status(status)
        .header("content-type", kind)
        .header("content-security-policy", concat!(
            "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self' data:; ",
            "connect-src 'self'; form-action 'self'; frame-ancestors 'none'; base-uri 'none'"))
        .header("x-content-type-options", "nosniff")
        .header("referrer-policy", "no-referrer")
        .header("cache-control", "no-store")
        .header("cross-origin-opener-policy", "same-origin")
        .header("permissions-policy", "")
        .body(Full::new(body.into())).unwrap()
}

struct StaticFile {
    path: &'static str,
    kind: &'static str,
    bytes: &'static [u8],
}

macro_rules! assets {
    ($(($path:literal, $file:literal, $kind:literal)),+ $(,)?) => {
        const STATIC_FILES: &[StaticFile] = &[$(StaticFile {
            path: $path,
            kind: $kind,
            bytes: include_bytes!(concat!("../../web/", $file)),
        }),+];
    };
}

assets!(
    ("/", "index.html", "text/html; charset=utf-8"),
    ("/app.css", "app.css", "text/css; charset=utf-8"),
    ("/app.js", "app.js", "text/javascript; charset=utf-8"),
    ("/api.js", "api.js", "text/javascript; charset=utf-8"),
    ("/login.js", "login.js", "text/javascript; charset=utf-8"),
    ("/home.js", "home.js", "text/javascript; charset=utf-8"),
    ("/brain.js", "brain.js", "text/javascript; charset=utf-8"),
    ("/router.js", "router.js", "text/javascript; charset=utf-8"),
    ("/polling.js", "polling.js", "text/javascript; charset=utf-8"),
    ("/menu.js", "menu.js", "text/javascript; charset=utf-8"),
    ("/balloon.js", "balloon.js", "text/javascript; charset=utf-8"),
    ("/activity.js", "activity.js", "text/javascript; charset=utf-8"),
    ("/devices.js", "devices.js", "text/javascript; charset=utf-8"),
    ("/providers.js", "providers.js", "text/javascript; charset=utf-8"),
    ("/backups.js", "backups.js", "text/javascript; charset=utf-8"),
    ("/backups-view.js", "backups-view.js", "text/javascript; charset=utf-8"),
    ("/restart.js", "restart.js", "text/javascript; charset=utf-8"),
    ("/avatar-pablo.webp", "avatar-pablo.webp", "image/webp"),
    ("/avatar-gentle.webp", "avatar-gentle.webp", "image/webp"),
);

fn serve_asset(request: &Request<Incoming>, file: &StaticFile) -> Response<Full<Bytes>> {
    if !matches!(*request.method(), Method::GET | Method::HEAD) {
        let mut response = error(StatusCode::METHOD_NOT_ALLOWED, "method_not_allowed");
        response.headers_mut().insert(hyper::header::ALLOW,
            hyper::header::HeaderValue::from_static("GET, HEAD"));
        response.headers_mut().insert(hyper::header::CONNECTION,
            hyper::header::HeaderValue::from_static("close"));
        return response;
    }
    let digest = Sha256::digest(file.bytes);
    let etag = format!("\"{}\"", digest.iter().map(|b| format!("{b:02x}"))
        .collect::<String>());
    let unchanged = request.headers().get_all(hyper::header::IF_NONE_MATCH).iter()
        .filter_map(|value| value.to_str().ok()).flat_map(|value| value.split(','))
        .map(str::trim).any(|value| value == "*" || value.strip_prefix("W/")
            .unwrap_or(value) == etag);
    let status = if unchanged { StatusCode::NOT_MODIFIED } else { StatusCode::OK };
    let body = if unchanged || request.method() == Method::HEAD {
        Bytes::new()
    } else {
        Bytes::from_static(file.bytes)
    };
    let mut response = respond(status, body, file.kind);
    let headers = response.headers_mut();
    headers.insert(hyper::header::CACHE_CONTROL, hyper::header::HeaderValue::from_static("no-cache"));
    headers.insert(hyper::header::ETAG, etag.parse().expect("valid ETag"));
    if !unchanged {
        headers.insert(hyper::header::CONTENT_LENGTH,
            file.bytes.len().to_string().parse().expect("valid content length"));
    }
    response
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum WebOperation {
    Login,
    Logout,
    Session,
    Devices,
    Home,
    Activity,
    Brain,
    RestartState,
    #[cfg(unix)]
    Providers,
    #[cfg(unix)]
    Backups,
    #[cfg(unix)]
    BackupDownload,
    #[cfg(unix)]
    BackupPassphrase,
    #[cfg(unix)]
    BackupRun,
    #[cfg(unix)]
    BackupDelete,
    #[cfg(unix)]
    ProviderLogin,
    #[cfg(unix)]
    ProviderAnswer,
    #[cfg(unix)]
    ProviderCancel,
    #[cfg(unix)]
    ProviderLogout,
    #[cfg(unix)]
    Restart,
    #[cfg(unix)]
    BrainJob,
    #[cfg(unix)]
    Revoke,
    #[cfg(unix)]
    PwaCode,
    #[cfg(unix)]
    PwaCancel,
    #[cfg(unix)]
    PairStart,
    #[cfg(unix)]
    PairConfirm,
    #[cfg(unix)]
    PairCancel,
}

impl WebOperation {
    fn body_fields(self) -> &'static [&'static str] {
        match self {
            Self::Login => &["user", "password"],
            #[cfg(unix)]
            Self::Revoke => &["id", "name"],
            #[cfg(unix)]
            Self::PairStart => &["address"],
            #[cfg(unix)]
            Self::PairConfirm | Self::PairCancel => &["request"],
            #[cfg(unix)]
            Self::BrainJob => &["kind"],
            #[cfg(unix)]
            Self::Restart => &["confirm"],
            #[cfg(unix)]
            Self::ProviderLogin => &["provider", "method", "key"],
            #[cfg(unix)]
            Self::ProviderAnswer => &["id", "value"],
            #[cfg(unix)]
            Self::ProviderCancel => &["id"],
            #[cfg(unix)]
            Self::ProviderLogout => &["provider"],
            #[cfg(unix)]
            Self::BackupPassphrase => &["current", "new", "account"],
            #[cfg(unix)]
            Self::BackupDelete => &["file"],
            _ => &[],
        }
    }

    #[cfg(unix)]
    fn audit_action(self) -> Option<&'static str> {
        match self {
            Self::BrainJob => Some("web.brain.job"),
            Self::Restart => Some("web.restart"),
            Self::ProviderLogin => Some("web.provider.login"),
            Self::ProviderAnswer => Some("web.provider.answer"),
            Self::ProviderCancel => Some("web.provider.cancel"),
            Self::ProviderLogout => Some("web.provider.logout"),
            Self::BackupPassphrase => Some("web.backup.passphrase"),
            Self::BackupRun => Some("web.backup.run"),
            Self::BackupDelete => Some("web.backup.delete"),
            Self::Backups | Self::BackupDownload | Self::Providers => None,
            Self::Revoke => Some("web.revoke"),
            Self::PwaCode => Some("web.pwa_code"),
            Self::PwaCancel => Some("web.pwa_code_cancel"),
            Self::PairStart => Some("web.pair.start"),
            Self::PairConfirm => Some("web.pair.confirm"),
            Self::PairCancel => Some("web.pair.cancel"),
            Self::Login | Self::Logout | Self::Session | Self::Devices | Self::Home
                | Self::Activity | Self::Brain | Self::RestartState => None,
        }
    }

    #[cfg(test)]
    fn operator_operations(self) -> &'static [super::operator::Op] {
        use super::operator::Op;
        match self {
            Self::Home => &[Op::NodeList, Op::StyleGet],
            Self::Devices => &[Op::NodeList],
            #[cfg(unix)]
            Self::Revoke => &[Op::NodeRevoke],
            #[cfg(unix)]
            Self::PairStart => &[Op::NodeAdd],
            #[cfg(unix)]
            Self::PairConfirm => &[Op::NodeApprove],
            #[cfg(unix)]
            Self::PwaCode => &[Op::PwaCode],
            #[cfg(unix)]
            Self::PairCancel | Self::PwaCancel => &[],
            #[cfg(unix)]
            Self::BrainJob | Self::Restart | Self::Providers | Self::ProviderLogin
                | Self::ProviderAnswer | Self::ProviderCancel | Self::ProviderLogout
                | Self::Backups | Self::BackupDownload | Self::BackupPassphrase
                | Self::BackupRun | Self::BackupDelete => &[],
            Self::Login | Self::Logout | Self::Session | Self::Activity | Self::Brain
                | Self::RestartState => &[],
        }
    }
}

fn parse_body(operation: WebOperation, body: &[u8]) -> Option<serde_json::Value> {
    let value: serde_json::Value = serde_json::from_slice(body).ok()?;
    let fields = operation.body_fields();
    value.as_object()?.keys().all(|key| fields.contains(&key.as_str())).then_some(value)
}

struct WebRoute {
    method: &'static str,
    path: &'static str,
    operation: WebOperation,
    writes: bool,
}

const WEB_ROUTES: &[WebRoute] = &[
    WebRoute { method: "POST", path: "/api/login", operation: WebOperation::Login, writes: true },
    WebRoute { method: "POST", path: "/api/logout", operation: WebOperation::Logout, writes: true },
    WebRoute { method: "GET", path: "/api/session", operation: WebOperation::Session,
        writes: false },
    WebRoute { method: "GET", path: "/api/devices", operation: WebOperation::Devices,
        writes: false },
    WebRoute { method: "GET", path: "/api/home", operation: WebOperation::Home, writes: false },
    WebRoute { method: "GET", path: "/api/activity", operation: WebOperation::Activity,
        writes: false },
    WebRoute { method: "GET", path: "/api/brain", operation: WebOperation::Brain,
        writes: false },
    #[cfg(unix)]
    WebRoute { method: "GET", path: "/api/backups", operation: WebOperation::Backups, writes: false },
    #[cfg(unix)]
    WebRoute { method: "GET", path: "/api/backups/download", operation: WebOperation::BackupDownload, writes: false },
    #[cfg(unix)]
    WebRoute { method: "POST", path: "/api/backups/passphrase", operation: WebOperation::BackupPassphrase, writes: true },
    #[cfg(unix)]
    WebRoute { method: "POST", path: "/api/backups/run", operation: WebOperation::BackupRun, writes: true },
    #[cfg(unix)]
    WebRoute { method: "POST", path: "/api/backups/delete", operation: WebOperation::BackupDelete, writes: true },
    #[cfg(unix)]
    WebRoute { method: "GET", path: "/api/providers", operation: WebOperation::Providers,
        writes: false },
    #[cfg(unix)]
    WebRoute { method: "POST", path: "/api/providers/login", operation: WebOperation::ProviderLogin,
        writes: true },
    #[cfg(unix)]
    WebRoute { method: "POST", path: "/api/providers/answer",
        operation: WebOperation::ProviderAnswer, writes: true },
    #[cfg(unix)]
    WebRoute { method: "POST", path: "/api/providers/cancel",
        operation: WebOperation::ProviderCancel, writes: true },
    #[cfg(unix)]
    WebRoute { method: "POST", path: "/api/providers/logout",
        operation: WebOperation::ProviderLogout, writes: true },
    WebRoute { method: "GET", path: "/api/restart", operation: WebOperation::RestartState,
        writes: false },
    #[cfg(unix)]
    WebRoute { method: "POST", path: "/api/restart", operation: WebOperation::Restart,
        writes: true },
    #[cfg(unix)]
    WebRoute { method: "POST", path: "/api/brain/job", operation: WebOperation::BrainJob,
        writes: true },
    #[cfg(unix)]
    WebRoute { method: "POST", path: "/api/devices/remove", operation: WebOperation::Revoke,
        writes: true },
    #[cfg(unix)]
    WebRoute { method: "POST", path: "/api/devices/pwa/code", operation: WebOperation::PwaCode,
        writes: true },
    #[cfg(unix)]
    WebRoute { method: "POST", path: "/api/devices/pwa/cancel", operation: WebOperation::PwaCancel,
        writes: true },
    #[cfg(unix)]
    WebRoute { method: "POST", path: "/api/devices/pair", operation: WebOperation::PairStart,
        writes: true },
    #[cfg(unix)]
    WebRoute { method: "POST", path: "/api/devices/pair/confirm",
        operation: WebOperation::PairConfirm, writes: true },
    #[cfg(unix)]
    WebRoute { method: "POST", path: "/api/devices/pair/cancel",
        operation: WebOperation::PairCancel, writes: true },
];

struct WebState {
    #[cfg(unix)]
    backups: Arc<super::web_backups::WebBackups>,
    auth: Arc<Mutex<crate::services::web_auth::WebAuth>>,
    started_at: i64,
    brain: watch::Receiver<Option<crate::brain::client::BrainClient>>,
    brain_status: watch::Receiver<crate::brain::supervisor::BrainStatus>,
    brain_jobs: Option<Arc<crate::brain_jobs::BrainJobs>>,
    brain_jobs_override: BrainJobsOverride,
    restart: Arc<crate::restart::RestartService>,
    restart_override: RestartOverride,
    #[cfg(unix)]
    providers: Arc<super::web_providers::WebProviders>,
    #[cfg(unix)]
    providers_override: ProvidersOverride,
    versions: tokio::sync::Mutex<Option<(std::time::Instant, serde_json::Value)>>,
    #[cfg(unix)]
    pairing: Arc<super::operator::PairingState>,
    #[cfg(unix)]
    desktop: Arc<Mutex<super::operator::DesktopState>>,
    hash_slots: Arc<Semaphore>,
    hash_observer_for_test: Option<Arc<dyn Fn(bool) + Send + Sync>>,
    shared: super::serve::Shared,
    shutdown: watch::Receiver<bool>,
    host: String,
    instance: &'static str,
    clock: Arc<dyn Fn() -> u64 + Send + Sync>,
    wait_audits: Mutex<HashMap<IpAddr, WaitAudit>>,
    #[cfg(unix)]
    commits: Arc<Semaphore>,
    #[cfg(unix)]
    pair_probe: Duration,
    #[cfg(unix)]
    pair_confirm: Duration,
}

#[cfg(unix)]
struct StartGuard {
    state: Arc<WebState>,
    owner: [u8; 32],
    request: String,
    delivered: bool,
    failed: bool,
}

#[cfg(unix)]
impl Drop for StartGuard {
    fn drop(&mut self) {
        if !self.delivered {
            cancel_web_pair(&self.state, self.owner, Some(&self.request),
                if self.failed { "failed" } else { "cancelled" });
        }
    }
}

#[cfg(unix)]
struct CommitGuard {
    state: Arc<WebState>,
    owner: [u8; 32],
    request: String,
    _permit: tokio::sync::OwnedSemaphorePermit,
}

#[cfg(unix)]
impl Drop for CommitGuard {
    fn drop(&mut self) {
        if let Ok(mut slot) = self.state.pairing.slot.lock() {
            if slot.as_ref().is_some_and(|pair| pair.owner == Some(self.owner)
                && pair.request == self.request) {
                *slot = None;
            }
        }
    }
}

struct WaitAudit {
    until: u64,
    count: u64,
}

fn json(status: StatusCode, value: serde_json::Value) -> Response<Full<Bytes>> {
    respond(status, value.to_string(), "application/json")
}

fn error(status: StatusCode, reason: &'static str) -> Response<Full<Bytes>> {
    json(status, serde_json::json!({"error": reason}))
}

fn audit_web(shared: &super::serve::Shared, action: &str, outcome: &str, peer: IpAddr,
    user: Option<&str>, alert: bool) {
    audit_web_count(shared, action, outcome, peer, user, alert, None);
}

fn audit_web_count(shared: &super::serve::Shared, action: &str, outcome: &str, peer: IpAddr,
    user: Option<&str>, alert: bool, count: Option<u64>) -> bool {
    let Ok(guard) = shared.lock() else {
        eprintln!("admin web: audit store unavailable");
        return false;
    };
    let at = super::serve::now();
    let mut params = serde_json::json!({"address":peer.to_string()});
    if let Some(count) = count {
        params["count"] = count.into();
    }
    let entry = crate::storage::NewAuditEntry {
        ts: at,
        actor: user.map_or_else(|| "web".into(), |user| format!("web:{user}")),
        action: action.into(),
        target_node: None,
        params_json: params.to_string(),
        outcome: outcome.into(),
    };
    let saved = match guard.0.append_audit(&entry) {
        Ok(_) => true,
        Err(error) => { eprintln!("admin web: audit failed: {error}"); false },
    };
    if !alert { return saved; }
    let result = guard.0.transaction(|store| {
        if store.open_attention("core", "nova.web.login", "failed")?.is_some() {
            return Ok(None);
        }
        let item = crate::storage::Attention { question: None,
            id: 0, node: "core".into(), session: "nova.web.login".into(), kind: "failed".into(),
            title: "Han intentado entrar varias veces en la web de Nova".into(),
            cwd: String::new(), detail: None, question_id: None, options: None,
            since: at, created_at: at, updated_at: at, resolved_at: None, resolution: None,
        };
        let (item, _) = store.upsert_attention(&item)?;
        super::serve::audit_attention(store, &item, "core", "attention.create", None, at)?;
        Ok(Some(item))
    });
    match result {
        Ok(Some(item)) => crate::services::attention::broadcast_change(&guard.0, &guard.8,
            Some(&item), vec![]),
        Ok(None) => (),
        Err(error) => eprintln!("admin web: attention failed: {error}"),
    }
    saved
}

fn flush_wait_audits(state: &WebState, all: bool) {
    let now = (state.clock)();
    let Ok(mut waits) = state.wait_audits.lock() else { return };
    waits.retain(|peer, wait| {
        if !all && now < wait.until { return true; }
        !audit_web_count(&state.shared, "web.login", "wait.summary", *peer, None, false,
            Some(wait.count))
    });
}

fn audit_wait(state: &WebState, peer: IpAddr, seconds: u64) {
    flush_wait_audits(state, false);
    let Ok(mut waits) = state.wait_audits.lock() else { return };
    if let Some(wait) = waits.get_mut(&peer) {
        wait.count = wait.count.saturating_add(1);
        return;
    }
    waits.insert(peer, WaitAudit {
        until: (state.clock)().saturating_add(seconds),
        count: 1,
    });
    audit_web(&state.shared, "web.login", "wait", peer, None, false);
}

fn cookie(request: &Request<Incoming>) -> Option<String> {
    let mut found = None;
    for value in request.headers().get_all(hyper::header::COOKIE) {
        for part in value.to_str().ok()?.split(';') {
            if let Some(value) = part.trim().strip_prefix("__Host-nova=") {
                if found.is_some() || value.is_empty() { return None; }
                found = Some(value.to_owned());
            }
        }
    }
    found
}

fn authority_matches(value: &str, expected: &str) -> bool {
    value == expected || expected.strip_suffix(":443").is_some_and(|host| value == host)
}

#[cfg(unix)]
fn pair_confirmation_error(error: &crate::pairing::PairingError) -> (StatusCode, &'static str) {
    use crate::pairing::PairingError;
    match error {
        PairingError::Unreachable { .. } | PairingError::AddUnreachable { .. }
        | PairingError::Pair(nova_pair::PairError::Unreachable { .. }) =>
            (StatusCode::UNPROCESSABLE_ENTITY, "unreachable"),
        PairingError::Expired(_) | PairingError::NotFound(_) => (StatusCode::CONFLICT, "expired"),
        PairingError::FingerprintChanged(_) => (StatusCode::CONFLICT, "changed"),
        PairingError::Conflict(_) | PairingError::CertificateBusy => (StatusCode::CONFLICT, "busy"),
        PairingError::RoleMismatch { .. } => (StatusCode::UNPROCESSABLE_ENTITY, "invalid"),
        _ => (StatusCode::SERVICE_UNAVAILABLE, "unavailable"),
    }
}

#[cfg(unix)]
#[derive(PartialEq, Eq)]
enum CancelPair { Cancelled, Busy, Missing }

#[cfg(unix)]
fn cancel_web_pair(state: &WebState, owner: [u8; 32], request: Option<&str>, outcome: &str)
    -> CancelPair {
    let pair = state.pairing.slot.lock().ok().and_then(|mut slot| {
        if slot.as_ref().is_some_and(|pair| pair.owner == Some(owner)
            && request.is_none_or(|request| request == pair.request) && pair.committing) {
            return Some(Err(CancelPair::Busy));
        }
        if slot.as_ref().is_some_and(|pair| pair.owner == Some(owner) && !pair.committing
            && request.is_none_or(|request| request == pair.request)) {
            if let Some(pair) = slot.as_ref() {
                *pair.active.lock().unwrap_or_else(|error| error.into_inner()) = false;
                pair.cancel.send_replace(true);
                if let Some(task) = &pair.probe_task { task.abort(); }
                if pair.created {
                    if let Some(pending) = &pair.pending {
                        let approving = state.pairing.approving.lock()
                            .unwrap_or_else(|error| error.into_inner());
                        if !approving.contains(&pending.id) {
                            if let Ok(store) = state.pairing.store.lock() {
                                let _ = store.delete_pending_if_fingerprint(
                                    &pending.id, &pending.fingerprint);
                            }
                        }
                    }
                }
            }
            slot.take().map(Ok)
        } else {
            None
        }
    });
    let pair = match pair {
        Some(Ok(pair)) => pair,
        Some(Err(result)) => return result,
        None => return CancelPair::Missing,
    };
    if outcome != "failed" {
        audit_web(&state.shared, "web.pair.cancel", outcome, pair.peer, Some(&pair.user), false);
    }
    CancelPair::Cancelled
}

#[cfg(unix)]
fn expire_pair(state: &WebState) {
    let pair = state.pairing.slot.lock().ok().and_then(|slot| slot.as_ref().map(|pair| {
        (pair.owner, pair.request.clone(), pair.pending.as_ref().map(|pending| pending.expires_at))
    }));
    let Some((owner, request, deadline)) = pair else { return };
    let expired = deadline.is_some_and(|deadline| deadline <= (state.clock)() as i64);
    if let Some(owner) = owner {
        let generation = state.shared.lock().ok().and_then(|guard|
            crate::services::web_auth::credentials(&guard.0).ok().flatten())
            .map(|credentials| credentials.generation);
        let live = generation.is_some_and(|generation| state.auth.lock().ok()
            .is_some_and(|mut auth| auth.has_session_hash(generation, &owner)));
        if expired || !live { cancel_web_pair(state, owner, Some(&request), "expired"); }
    }
}

#[cfg(unix)]
fn provider_service(state: &WebState) -> Arc<super::web_providers::WebProviders> {
    state.providers_override.lock().ok().and_then(|value| value.clone())
        .unwrap_or_else(|| state.providers.clone())
}

#[cfg(unix)]
fn provider_error(refusal: super::web_providers::Refusal) -> Response<Full<Bytes>> {
    use super::web_providers::Refusal;
    let (status, code) = match refusal {
        Refusal::Invalid => (StatusCode::UNPROCESSABLE_ENTITY, "invalid"),
        Refusal::Busy => (StatusCode::CONFLICT, "busy"),
        Refusal::NotFound => (StatusCode::NOT_FOUND, "not_found"),
        Refusal::SessionEnded => (StatusCode::UNAUTHORIZED, "session"),
        Refusal::Unavailable => (StatusCode::SERVICE_UNAVAILABLE, "unavailable"),
    };
    error(status, code)
}

#[cfg(unix)]
async fn expire_providers(state: &WebState) {
    let generation = state.shared.lock().ok().and_then(|guard|
        crate::services::web_auth::credentials(&guard.0).ok().flatten())
        .map(|credentials| credentials.generation);
    provider_service(state).session_ended(|session| generation.is_some_and(|generation|
        state.auth.lock().ok().is_some_and(|mut auth| auth.has_session_hash(generation, session))))
        .await;
}

fn restart_brain_running(job: bool, turn: bool) -> Vec<serde_json::Value> {
    if job || turn {
        vec![serde_json::json!({"kind":"agent", "name":"Una tarea del cerebro"})]
    } else {
        Vec::new()
    }
}

#[cfg(unix)]
fn backup_error(refusal: super::web_backups::Refusal) -> Response<Full<Bytes>> {
    use super::web_backups::Refusal::*;
    let (status, code) = match refusal {
        Invalid => (StatusCode::BAD_REQUEST, "invalid"),
        WrongAccount => (StatusCode::FORBIDDEN, "wrong_account"),
        WrongPassphrase => (StatusCode::FORBIDDEN, "wrong_passphrase"),
        NotConfigured => (StatusCode::CONFLICT, "not_configured"),
        Busy => (StatusCode::CONFLICT, "busy"),
        NotFound => (StatusCode::NOT_FOUND, "not_found"),
        LastCopy => (StatusCode::CONFLICT, "last_copy"),
        Unavailable => (StatusCode::SERVICE_UNAVAILABLE, "unavailable"),
    };
    error(status, code)
}

async fn verify_web_password(state: &WebState, credentials: &crate::services::web_auth::Credentials,
    user: &str, peer: IpAddr, password: zeroize::Zeroizing<String>)
    -> Result<(crate::services::web_auth::Ticket, bool), Option<crate::services::web_auth::LoginError>> {
    use crate::services::web_auth;
    let ticket = state.auth.lock().map_err(|_| None)?.begin(Some(credentials), user, peer).map_err(Some)?;
    let permit = state.hash_slots.clone().acquire_owned().await.map_err(|_| None)?;
    let observer = state.hash_observer_for_test.clone();
    let (ticket, verified) = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        if let Some(observer) = &observer { observer(true); }
        let verified = web_auth::verify(&ticket, &password);
        if let Some(observer) = &observer { observer(false); }
        (ticket, verified)
    }).await.map_err(|_| None)?;
    let current = state.shared.lock().ok().and_then(|guard| web_auth::credentials(&guard.0).ok().flatten());
    if current.as_ref().map(|value| value.generation) != ticket.generation() {
        return Err(Some(web_auth::LoginError::Rejected));
    }
    Ok((ticket, verified))
}

async fn route(request: Request<Incoming>, peer: IpAddr, state: &Arc<WebState>)
    -> Response<Full<Bytes>> {
    use crate::services::web_auth::{self, LoginError};
    let mut hosts = request.headers().get_all(hyper::header::HOST).iter();
    if !hosts.next().and_then(|host| host.to_str().ok())
        .is_some_and(|host| authority_matches(host, &state.host))
        || hosts.next().is_some()
        || request.uri().authority()
            .is_some_and(|authority| !authority_matches(authority.as_str(), &state.host)) {
        return error(StatusCode::MISDIRECTED_REQUEST, "host");
    }
    if let Some(file) = STATIC_FILES.iter().find(|file| file.path == request.uri().path()) {
        return serve_asset(&request, file);
    }
    let method = request.method().clone();
    let path = request.uri().path().to_owned();
    let operation = WEB_ROUTES.iter().find(|entry| entry.method == method.as_str()
        && entry.path == path);
    let is_change = operation.map_or(!matches!(method, Method::GET | Method::HEAD),
        |entry| entry.writes);
    let query = request.uri().query().map(str::to_owned);
    #[cfg(unix)]
    let change_action = operation.and_then(|entry| entry.operation.audit_action());
    #[cfg(unix)]
    let change_user = if operation.is_some_and(|entry| entry.writes
        && !matches!(entry.operation, WebOperation::Login | WebOperation::Logout)) {
        state.shared.lock().ok().and_then(|guard| web_auth::credentials(&guard.0).ok().flatten())
            .and_then(|credentials| cookie(&request).and_then(|token| state.auth.lock().ok()?
                .check(credentials.generation, &token)))
            .map(|session| session.user)
    } else {
        None
    };
    if is_change {
        let mut origins = request.headers().get_all(hyper::header::ORIGIN).iter();
        if !origins.next().and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix("https://"))
            .is_some_and(|value| authority_matches(value, &state.host))
            || origins.next().is_some() {
            #[cfg(unix)]
            if let Some(action) = change_action {
                if change_user.is_some() {
                    audit_web(&state.shared, action, "refused", peer,
                        change_user.as_deref(), false);
                }
            }
            return error(StatusCode::FORBIDDEN, "forbidden");
        }
        let empty_logout = method == Method::POST && path == "/api/logout"
            && !request.headers().contains_key(hyper::header::TRANSFER_ENCODING)
            && request.headers().get(hyper::header::CONTENT_LENGTH)
                .is_none_or(|v| v.as_bytes() == b"0");
        if !empty_logout {
            let mut types = request.headers().get_all(hyper::header::CONTENT_TYPE).iter();
            let valid = types.next().and_then(|v| v.to_str().ok()).is_some_and(|value| {
                value.split(';').next().is_some_and(|v| v.trim().eq_ignore_ascii_case(
                    "application/json"))
            }) && types.next().is_none();
            if !valid {
                #[cfg(unix)]
                if let Some(action) = change_action {
                    if change_user.is_some() {
                        audit_web(&state.shared, action, "refused", peer,
                            change_user.as_deref(), false);
                    }
                }
                return error(StatusCode::UNSUPPORTED_MEDIA_TYPE, "content_type");
            }
        }
    }
    let credentials = match state.shared.lock() {
        Ok(guard) => match web_auth::credentials(&guard.0) {
            Ok(value) => value,
            Err(_) => return error(StatusCode::SERVICE_UNAVAILABLE, "not_configured"),
        },
        Err(_) => return error(StatusCode::SERVICE_UNAVAILABLE, "not_configured"),
    };
    let token = cookie(&request);
    let mut csrf_values = request.headers().get_all("x-nova-csrf").iter();
    let csrf = csrf_values.next().and_then(|value| value.to_str().ok()).map(str::to_owned);
    let csrf = if csrf_values.next().is_none() { csrf } else { None };
    let body = if is_change {
        match tokio::time::timeout(Duration::from_secs(10),
            Limited::new(request.into_body(), 16 * 1024).collect()).await {
            Ok(Ok(body)) => body.to_bytes(),
            Ok(Err(_)) => {
                #[cfg(unix)]
                if let Some(action) = change_action {
                    if change_user.is_some() {
                        audit_web(&state.shared, action, "refused", peer,
                            change_user.as_deref(), false);
                    }
                }
                return error(StatusCode::PAYLOAD_TOO_LARGE, "too_large");
            }
            Err(_) => {
                #[cfg(unix)]
                if let Some(action) = change_action {
                    if change_user.is_some() {
                        audit_web(&state.shared, action, "refused", peer,
                            change_user.as_deref(), false);
                    }
                }
                let mut response = error(StatusCode::REQUEST_TIMEOUT, "timeout");
                response.headers_mut().insert(hyper::header::CONNECTION,
                    hyper::header::HeaderValue::from_static("close"));
                return response;
            }
        }
    } else {
        Bytes::new()
    };
    #[cfg(unix)]
    let mut change_input = if operation.is_some_and(|entry| entry.writes
        && !matches!(entry.operation, WebOperation::Login | WebOperation::Logout)) {
        let Some(user) = change_user.as_deref() else {
            return error(StatusCode::UNAUTHORIZED, "session");
        };
        let Some(action) = change_action else {
            return error(StatusCode::NOT_FOUND, "not_found");
        };
        let allowed = credentials.as_ref().and_then(|credentials| token.as_deref()
            .zip(csrf.as_deref()).and_then(|(token, csrf)| state.auth.lock().ok()?
                .check_change(credentials.generation, token, csrf))).is_some();
        if !allowed {
            audit_web(&state.shared, action, "refused", peer, Some(user), false);
            return error(StatusCode::FORBIDDEN, "forbidden");
        }
        match parse_body(operation.expect("validated route").operation, &body) {
            Some(value) => Some(value),
            None => {
                audit_web(&state.shared, action, "refused", peer, Some(user), false);
                let status = if action == "web.brain.job" { StatusCode::BAD_REQUEST }
                    else { StatusCode::UNPROCESSABLE_ENTITY };
                return error(status, "invalid");
            }
        }
    } else {
        None
    };
    match operation.map(|entry| entry.operation) {
        #[cfg(unix)]
        Some(op @ (WebOperation::Backups | WebOperation::BackupDownload)) => {
            let session = credentials.as_ref().and_then(|credentials| token.as_deref()
                .and_then(|token| state.auth.lock().ok()?.check(credentials.generation, token)));
            let Some(session) = session else { return error(StatusCode::UNAUTHORIZED, "session"); };
            if op == WebOperation::Backups {
                return match state.backups.view().await {
                    Ok(view) => json(StatusCode::OK, view), Err(e) => backup_error(e),
                };
            }
            let name = query.as_deref().and_then(|q| q.strip_prefix("file="))
                .filter(|name| !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')));
            let result = match name {
                Some(name) => state.backups.open(name.to_owned()).await,
                None => Err(super::web_backups::Refusal::NotFound),
            };
            audit_web(&state.shared, "web.backup.download", if result.is_ok() { "ok" } else { "refused" }, peer, Some(&session.user), false);
            match result {
                Ok((file, len)) => {
                    let mut response = respond(StatusCode::OK, Bytes::new(), "application/octet-stream");
                    response.headers_mut().insert(hyper::header::CONTENT_LENGTH, len.to_string().parse().unwrap());
                    response.headers_mut().insert(hyper::header::CONTENT_DISPOSITION,
                        format!("attachment; filename=\"{}\"", name.unwrap()).parse().unwrap());
                    response.extensions_mut().insert(Download(Arc::new(Mutex::new(Some(file))), len));
                    response
                }
                Err(e) => backup_error(e),
            }
        }
        #[cfg(unix)]
        Some(op @ (WebOperation::BackupPassphrase | WebOperation::BackupRun | WebOperation::BackupDelete)) => {
            use super::web_backups::Refusal;
            use zeroize::Zeroizing;
            let user = change_user.expect("validated change session");
            let action = op.audit_action().unwrap();
            let mut input = change_input.take().expect("validated body");
            let result = match op {
                WebOperation::BackupPassphrase => {
                    let account = input.as_object_mut().unwrap().remove("account");
                    let account = match account { Some(serde_json::Value::String(s)) => Some(Zeroizing::new(s)), _ => None };
                    let current = input.as_object_mut().unwrap().remove("current");
                    let new = input.as_object_mut().unwrap().remove("new");
                    let current = match current { None => Ok(None), Some(serde_json::Value::String(s)) => Ok(Some(Zeroizing::new(s))), _ => Err(Refusal::Invalid) };
                    let new = match new { Some(serde_json::Value::String(s)) => Ok(Zeroizing::new(s)), _ => Err(Refusal::Invalid) };
                    match (current, new) {
                        (Ok(current), Ok(mut new)) => {
                            let mut allowed = false;
                            if !state.backups.configured() {
                                if let (Some(account), Some(credentials)) = (account, credentials.as_ref()) {
                                    let checked = verify_web_password(state, credentials, &user, peer, account).await;
                                    let checked = match checked {
                                        Ok((ticket, verified)) => match state.auth.lock() {
                                            Ok(mut auth) => { let result = auth.finish_check(ticket, verified); let alert = auth.take_alert(); if alert { audit_web(&state.shared, "web.login", "rejected", peer, None, true); } result },
                                            Err(_) => Err(LoginError::Rejected),
                                        },
                                        Err(Some(error)) => Err(error),
                                        Err(None) => { audit_web(&state.shared, action, "refused", peer, Some(&user), false); return backup_error(Refusal::Unavailable); }
                                    };
                                    match checked {
                                        Ok(()) => allowed = true,
                                        Err(LoginError::Wait(seconds)) => {
                                            audit_wait(state, peer, seconds);
                                            audit_web(&state.shared, action, "refused", peer, Some(&user), false);
                                            return json(StatusCode::TOO_MANY_REQUESTS, serde_json::json!({"error":"wait", "seconds":seconds}));
                                        }
                                        Err(LoginError::Rejected) => {}
                                    }
                                }
                                if !allowed {
                                    audit_web(&state.shared, action, "refused", peer, Some(&user), false);
                                    return backup_error(Refusal::WrongAccount);
                                }
                            }
                            let current = current.map(|mut s| std::mem::take(&mut *s));
                            state.backups.set_passphrase(current, std::mem::take(&mut *new), allowed).await
                        }
                        _ => Err(Refusal::Invalid),
                    }
                }
                WebOperation::BackupRun => state.backups.start((state.clock)() as i64).await,
                WebOperation::BackupDelete => match input.get("file").and_then(|v| v.as_str()) {
                    Some(file) => state.backups.delete(file.to_owned()).await,
                    None => Err(Refusal::Invalid),
                },
                _ => unreachable!(),
            };
            audit_web(&state.shared, action, if result.is_ok() { "ok" } else { "refused" }, peer, Some(&user), false);
            match result { Ok(()) => json(if op == WebOperation::BackupRun { StatusCode::ACCEPTED } else { StatusCode::OK }, serde_json::json!({})), Err(e) => backup_error(e) }
        }
        #[cfg(unix)]
        Some(WebOperation::Providers) => {
            let session = credentials.as_ref().and_then(|credentials| token.as_deref()
                .and_then(|token| state.auth.lock().ok()?.check(credentials.generation, token)));
            if session.is_none() { return error(StatusCode::UNAUTHORIZED, "session"); }
            let owner = Sha256::digest(token.as_deref().unwrap().as_bytes()).into();
            match provider_service(state).view(owner).await {
                Ok(view) => json(StatusCode::OK, view),
                Err(refusal) => provider_error(refusal),
            }
        }
        #[cfg(unix)]
        Some(op @ (WebOperation::ProviderLogin | WebOperation::ProviderAnswer
            | WebOperation::ProviderCancel | WebOperation::ProviderLogout)) => {
            use crate::provider_login::Secret;
            let user = change_user.expect("validated change session");
            let action = op.audit_action().unwrap();
            let owner = Sha256::digest(token.as_deref().unwrap().as_bytes()).into();
            let mut input = change_input.take().expect("validated body");
            let state = state.clone();
            let task = tokio::spawn(async move {
            let secret = match op {
                WebOperation::ProviderLogin => input.as_object_mut().unwrap().remove("key"),
                WebOperation::ProviderAnswer => input.as_object_mut().unwrap().remove("value"),
                _ => None,
            };
            let secret = match secret {
                Some(serde_json::Value::String(value)) => Some(Secret::new(value)),
                None => None,
                Some(_) => {
                    audit_web(&state.shared, action, "refused", peer, Some(&user), false);
                    return error(StatusCode::UNPROCESSABLE_ENTITY, "invalid");
                }
            };
            let field = |name| input.get(name).and_then(|value| value.as_str());
            let service = provider_service(&state);
            let (audit_started, start_audited) = tokio::sync::oneshot::channel();
            let result = match op {
                WebOperation::ProviderLogin => match (field("provider"), field("method")) {
                    (Some(provider), Some(method)) => {
                        let check_state = state.clone();
                        let audit_state = state.shared.clone();
                        let audit_user = user.clone();
                        service.login(owner, provider, method, secret, move || {
                            let generation = check_state.shared.lock().ok().and_then(|guard|
                                web_auth::credentials(&guard.0).ok().flatten())
                                .map(|credentials| credentials.generation);
                            generation.is_some_and(|generation| check_state.auth.lock().ok()
                                .is_some_and(|mut auth| auth.has_session_hash(generation, &owner)))
                        }, move |ok| async move {
                            let _ = start_audited.await;
                            let _ = tokio::task::spawn_blocking(move || {
                                let outcome = if ok { "ok" } else { "failed" };
                                audit_web(&audit_state, "web.provider.login.end", outcome,
                                    peer, Some(&audit_user), false);
                            }).await;
                        }).await
                    },
                    _ => Err(super::web_providers::Refusal::Invalid),
                },
                WebOperation::ProviderAnswer => match (field("id"), secret) {
                    (Some(id), Some(value)) => service.answer(owner, id, value).await,
                    _ => Err(super::web_providers::Refusal::Invalid),
                },
                WebOperation::ProviderCancel => match field("id") {
                    Some(id) => service.cancel(owner, id).await,
                    None => Err(super::web_providers::Refusal::Invalid),
                },
                WebOperation::ProviderLogout => match field("provider") {
                    Some(provider) => {
                        let check_state = state.clone();
                        service.logout(owner, provider, move || {
                            let generation = check_state.shared.lock().ok().and_then(|guard|
                                web_auth::credentials(&guard.0).ok().flatten())
                                .map(|credentials| credentials.generation);
                            generation.is_some_and(|generation| check_state.auth.lock().ok()
                                .is_some_and(|mut auth| auth.has_session_hash(generation, &owner)))
                        }).await
                    },
                    None => Err(super::web_providers::Refusal::Invalid),
                },
                _ => unreachable!(),
            };
            audit_web(&state.shared, action, if result.is_ok() { "ok" } else { "refused" },
                peer, Some(&user), false);
            let _ = audit_started.send(());
            match result {
                Ok(()) => json(if matches!(op, WebOperation::ProviderLogin
                    | WebOperation::ProviderAnswer) { StatusCode::ACCEPTED }
                    else { StatusCode::OK }, serde_json::json!({})),
                Err(refusal) => provider_error(refusal),
            }
            });
            task.await.unwrap_or_else(|_| error(StatusCode::SERVICE_UNAVAILABLE, "unavailable"))
        }
        Some(WebOperation::RestartState) => {
            let session = credentials.as_ref().and_then(|credentials| token.as_deref()
                .and_then(|token| state.auth.lock().ok()?.check(credentials.generation, token)));
            if session.is_none() {
                return error(StatusCode::UNAUTHORIZED, "session");
            }
            let jobs = state.brain_jobs_override.lock().ok().and_then(|jobs| jobs.clone())
                .or_else(|| state.brain_jobs.clone());
            let job_running = jobs.as_ref().is_some_and(|jobs| jobs.is_running());
            let turn_running = state.brain.borrow().as_ref()
                .is_some_and(|client| client.job_gate().try_lock().is_err());
            let mut running = restart_brain_running(job_running, turn_running);
            let transfers = state.shared.lock().ok().and_then(|guard| {
                guard.0.conn.query_row("SELECT count(*) FROM file_transfers WHERE state IN \
                    ('receiving','received','delivering')", [], |row| row.get::<_, i64>(0)).ok()
            });
            let Some(transfers) = transfers else {
                return error(StatusCode::SERVICE_UNAVAILABLE, "unavailable");
            };
            for _ in 0..transfers {
                running.push(serde_json::json!({"kind":"transfer", "name":"Una transferencia"}));
            }
            #[cfg(unix)]
            {
                let Ok(desktop) = state.desktop.lock() else {
                    return error(StatusCode::SERVICE_UNAVAILABLE, "unavailable");
                };
                for _ in desktop.snapshot().active {
                    running.push(serde_json::json!({
                        "kind":"desktop", "name":"Una sesión de escritorio"
                    }));
                }
            }
            json(StatusCode::OK, serde_json::json!({"running":running}))
        }
        #[cfg(unix)]
        Some(WebOperation::Restart) => {
            let user = change_user.expect("validated change session");
            let confirmed = change_input.as_ref().is_some_and(|input| input["confirm"] == true);
            if !confirmed {
                audit_web(&state.shared, "web.restart", "refused", peer, Some(&user), false);
                return error(StatusCode::UNPROCESSABLE_ENTITY, "confirm");
            }
            let service = state.restart_override.lock().ok().and_then(|value| value.clone())
                .unwrap_or_else(|| state.restart.clone());
            // Do not await after accepting: the permit must reach the connection task intact.
            match service.request_restart() {
                Ok(permit) => {
                    audit_web(&state.shared, "web.restart", "ok", peer, Some(&user), false);
                    let mut response = json(StatusCode::ACCEPTED, serde_json::json!({}));
                    response.headers_mut().insert(hyper::header::CONNECTION,
                        hyper::header::HeaderValue::from_static("close"));
                    response.extensions_mut().insert(PendingRestart(Arc::new(Mutex::new(
                        Some(permit)))));
                    response
                }
                Err(error_value) => {
                    audit_web(&state.shared, "web.restart", "refused", peer, Some(&user), false);
                    match error_value {
                        crate::restart::RestartError::Busy
                        | crate::restart::RestartError::AlreadyRequested => {
                            error(StatusCode::CONFLICT, "busy")
                        }
                        crate::restart::RestartError::Unsupported(_) => {
                            error(StatusCode::SERVICE_UNAVAILABLE, "unsupported")
                        }
                    }
                }
            }
        }
        #[cfg(unix)]
        Some(WebOperation::PairStart) => {
            let user = change_user.expect("validated change session");
            let address = change_input.as_ref().and_then(|input| input["address"].as_str())
                .filter(|address| !address.is_empty());
            let Some(address) = address else {
                audit_web(&state.shared, "web.pair.start", "refused", peer, Some(&user), false);
                return error(StatusCode::UNPROCESSABLE_ENTITY, "invalid");
            };
            let mut random = [0u8; 16];
            if getrandom::fill(&mut random).is_err() {
                audit_web(&state.shared, "web.pair.start", "failed", peer, Some(&user), false);
                return error(StatusCode::SERVICE_UNAVAILABLE, "unavailable");
            }
            let request_id: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
            let owner: [u8; 32] = Sha256::digest(token.as_deref().unwrap().as_bytes()).into();
            let replace = state.pairing.slot.lock().ok().and_then(|slot| slot.as_ref()
                .filter(|pair| pair.owner == Some(owner) && !pair.committing)
                .map(|pair| pair.request.clone()));
            if let Some(old) = replace {
                cancel_web_pair(state, owner, Some(&old), "replaced");
            }
            let (cancel, mut cancelled) = watch::channel(false);
            {
                let Ok(mut slot) = state.pairing.slot.lock() else {
                    return error(StatusCode::SERVICE_UNAVAILABLE, "unavailable");
                };
                if slot.is_some() {
                    drop(slot);
                    audit_web(&state.shared, "web.pair.start", "refused", peer, Some(&user), false);
                    return error(StatusCode::CONFLICT, "busy");
                }
                *slot = Some(super::operator::PairSlot {
                    owner: Some(owner), request: request_id.clone(), pending: None,
                    created: false, busy: true, committing: false, user: user.clone(), peer,
                    cancel, probe_task: None, active: Arc::new(Mutex::new(true)),
                });
            }
            let guard = StartGuard { state: state.clone(), owner, request: request_id.clone(),
                delivered: false, failed: false };
            let address = address.to_owned();
            let (send, receive) = tokio::sync::oneshot::channel();
            let task_request = request_id.clone();
            let task = tokio::spawn(async move {
                let request_id = task_request;
                let mut guard = guard;
                let state = &guard.state;
                let pairing = state.pairing.pairing();
                let probe = tokio::select! {
                    biased;
                    _ = cancelled.wait_for(|cancelled| *cancelled) => None,
                    result = tokio::time::timeout(state.pair_probe,
                        crate::pairing::Pairing::probe(&address)) => Some(result),
                };
                let response = match probe {
                    None => error(StatusCode::NOT_FOUND, "expired"),
                    Some(Err(_)) => {
                        audit_web(&state.shared, "web.pair.start", "refused", peer, Some(&user), false);
                        error(StatusCode::UNPROCESSABLE_ENTITY, "unreachable")
                    }
                    Some(Ok(probe)) => {
                        let result = match probe {
                            Ok(hello) => {
                                let Ok(mut slot) = state.pairing.slot.lock() else { return };
                                let Some(pair) = slot.as_mut().filter(|pair|
                                    pair.request == request_id && pair.owner == Some(owner)) else {
                                    return;
                                };
                                let in_progress = crate::pairing::hello_id(&hello).is_some_and(|id|
                                    state.pairing.approving.lock().unwrap_or_else(|e| e.into_inner())
                                        .contains(&id));
                                if in_progress {
                                    drop(slot);
                                    audit_web(&state.shared, "web.pair.start", "refused", peer,
                                        Some(&user), false);
                                    guard.failed = true;
                                    let _ = send.send(error(StatusCode::CONFLICT, "busy"));
                                    return;
                                }
                                let result = pairing.add_hello(&address, &hello, (state.clock)() as i64);
                                if let Ok((pending, created)) = &result {
                                    pair.pending = Some(pending.clone());
                                    pair.created = *created;
                                    pair.busy = false;
                                }
                                result
                            }
                            Err(error) => Err(error),
                        };
                        match result {
                            Ok((pending, _)) => {
                                let body = serde_json::json!({"request":request_id,
                                    "fingerprint":pending.fingerprint,"name":pending.name,
                                    "kind":if pending.app == crate::storage::App::Control {
                                        "control"
                                    } else { "node" }});
                                audit_web(&state.shared, "web.pair.start", "ok", peer, Some(&user), false);
                                json(StatusCode::ACCEPTED, body)
                            }
                            Err(error_value) => {
                                audit_web(&state.shared, "web.pair.start", "refused", peer, Some(&user), false);
                                let reason = match error_value {
                                    crate::pairing::PairingError::AddUnreachable { .. }
                                    | crate::pairing::PairingError::Unreachable { .. } => "unreachable",
                                    crate::pairing::PairingError::Pair(nova_pair::PairError::AlreadyBound)
                                        => "already",
                                    _ => "invalid",
                                };
                                error(StatusCode::UNPROCESSABLE_ENTITY, reason)
                            }
                        }
                    }
                };
                let success = response.status() == StatusCode::ACCEPTED;
                guard.failed = !success;
                if send.send(response).is_ok() && success { guard.delivered = true; }
            });
            let registered = state.pairing.slot.lock().ok().is_some_and(|mut slot| {
                if let Some(pair) = slot.as_mut().filter(|pair| pair.request == request_id) {
                    pair.probe_task = Some(task.abort_handle());
                    true
                } else { false }
            });
            if !registered { task.abort(); }
            receive.await.unwrap_or_else(|_| error(StatusCode::NOT_FOUND, "expired"))
        }
        #[cfg(unix)]
        Some(WebOperation::PairConfirm | WebOperation::PairCancel) => {
            let user = change_user.expect("validated change session");
            let action = change_action.expect("pair action");
            let requested = change_input.as_ref().and_then(|input| input["request"].as_str());
            let owner: [u8; 32] = Sha256::digest(token.as_deref().unwrap().as_bytes()).into();
            if operation.is_some_and(|entry| entry.operation == WebOperation::PairCancel) {
                let owns = state.pairing.slot.lock().ok().is_some_and(|slot|
                    slot.as_ref().is_some_and(|pair| pair.owner == Some(owner)
                        && (Some(pair.request.as_str()) == requested
                            || requested.is_none() && pair.busy && pair.pending.is_none())));
                if !owns {
                    audit_web(&state.shared, action, "refused", peer, Some(&user), false);
                    return error(StatusCode::NOT_FOUND, "expired");
                }
                return match cancel_web_pair(state, owner, requested, "ok") {
                    CancelPair::Cancelled => {
                        respond(StatusCode::NO_CONTENT, "", "application/json")
                    }
                    result => {
                        audit_web(&state.shared, action, "refused", peer, Some(&user), false);
                        if result == CancelPair::Busy {
                            error(StatusCode::CONFLICT, "busy")
                        } else {
                            error(StatusCode::NOT_FOUND, "expired")
                        }
                    }
                };
            }
            let Ok(permit) = state.commits.clone().try_acquire_owned() else {
                audit_web(&state.shared, action, "refused", peer, Some(&user), false);
                return error(StatusCode::CONFLICT, "busy");
            };
            let issuer = match state.pairing.issuer((state.clock)() as i64) {
                Ok(issuer) => issuer,
                Err(super::operator::server::IssuerError::Changing) => {
                    audit_web(&state.shared, action, "refused", peer, Some(&user), false);
                    return error(StatusCode::CONFLICT, "busy");
                }
                Err(super::operator::server::IssuerError::Unreadable) => {
                    audit_web(&state.shared, action, "refused", peer, Some(&user), false);
                    return error(StatusCode::SERVICE_UNAVAILABLE, "unavailable");
                }
            };
            let pending = {
                let Ok(mut slot) = state.pairing.slot.lock() else {
                    audit_web(&state.shared, action, "refused", peer, Some(&user), false);
                    return error(StatusCode::SERVICE_UNAVAILABLE, "unavailable");
                };
                match slot.as_mut() {
                    Some(pair) if pair.owner == Some(owner) && !pair.busy
                        && Some(pair.request.as_str()) == requested => {
                        let pending = pair.pending.clone();
                        if let Some(pending) = &pending {
                            let Some(approval) = state.pairing.begin_approval(&pending.id) else {
                                audit_web(&state.shared, action, "refused", peer, Some(&user), false);
                                return error(StatusCode::CONFLICT, "busy");
                            };
                            pair.busy = true;
                            pair.committing = true;
                            Some((pending.clone(), pair.request.clone(), approval))
                        } else { None }
                    }
                    _ => None,
                }
            };
            let Some((pending, request_id, approval)) = pending else {
                audit_web(&state.shared, action, "refused", peer, Some(&user), false);
                return error(StatusCode::NOT_FOUND, "expired");
            };
            let guard = CommitGuard { state: state.clone(), owner, request: request_id,
                _permit: permit };
            let task = tokio::spawn(async move {
                let _approval = approval;
                let state = &guard.state;
                let pairing = state.pairing.pairing_with(issuer.as_ref());
                let result = tokio::time::timeout(state.pair_confirm,
                    pairing.approve_web(&pending.id, &pending.fingerprint,
                        (state.clock)() as i64, &user, peer)).await;
                match result {
                    Ok(Ok(node)) => {
                        state.pairing.cert_expiry_wake.notify_one();
                        audit_web(&state.shared, action, "ok", peer, Some(&user), false);
                        json(StatusCode::OK, serde_json::json!({"id":node.id}))
                    }
                    Ok(Err(error_value)) => {
                        use crate::pairing::PairingError;
                        let (status, reason) = pair_confirmation_error(&error_value);
                        let kind = match &error_value {
                            PairingError::NotFound(_) => "not_found",
                            PairingError::Expired(_) => "expired",
                            PairingError::RoleMismatch { .. } => "role_mismatch",
                            PairingError::Unreachable { .. } | PairingError::AddUnreachable { .. } => "unreachable",
                            PairingError::BoundUnrecorded => "bound_unrecorded",
                            PairingError::FingerprintChanged(_) => "fingerprint_changed",
                            PairingError::IssuedKeyMismatch(_) => "issued_key_mismatch",
                            PairingError::CertificateChanged => "certificate_changed",
                            PairingError::CertificateBusy => "certificate_busy",
                            PairingError::IssuerUnavailable => "issuer_unavailable",
                            PairingError::Conflict(_) => "conflict",
                            PairingError::InvalidFingerprint => "invalid_fingerprint",
                            PairingError::Pair(_) => "pair",
                            PairingError::Pki(_) => "pki",
                            PairingError::Store(_) => "store",
                        };
                        eprintln!("admin web: pairing confirmation failed ({kind})");
                        audit_web(&state.shared, action, "refused", peer, Some(&user), false);
                        error(status, reason)
                    }
                    Err(_) => {
                        eprintln!("admin web: pairing confirmation failed (timeout)");
                        audit_web(&state.shared, action, "refused", peer, Some(&user), false);
                        error(StatusCode::SERVICE_UNAVAILABLE, "unavailable")
                    }
                }
            });
            match task.await {
                Ok(response) => response,
                Err(_) => error(StatusCode::SERVICE_UNAVAILABLE, "unavailable"),
            }
        }
        #[cfg(unix)]
        Some(WebOperation::PwaCode) => {
            let user = change_user.expect("validated change session");
            let result = super::operator::create_pwa_code(&state.pairing, || {
                audit_web_count(&state.shared, "web.pwa_code", "ok", peer, Some(&user),
                    false, None)
            });
            match result {
                Ok((code, origin)) => json(StatusCode::OK,
                    serde_json::json!({"code":code,"expires_in":600,"origin":origin})),
                Err((kind, message)) => json(StatusCode::SERVICE_UNAVAILABLE,
                    serde_json::json!({"error":kind,"message":message})),
            }
        }
        #[cfg(unix)]
        Some(WebOperation::PwaCancel) => {
            let user = change_user.expect("validated change session");
            let slot = state.pairing.pwa.lock().unwrap_or_else(|error| error.into_inner());
            let Some(pwa) = slot.as_ref() else {
                return json(StatusCode::SERVICE_UNAVAILABLE, serde_json::json!({
                    "error":"unavailable", "message":"La PWA no está activada en este Nova."}));
            };
            pwa.cancel();
            if !audit_web_count(&state.shared, "web.pwa_code_cancel", "ok", peer, Some(&user),
                false, None) {
                return error(StatusCode::SERVICE_UNAVAILABLE, "unavailable");
            }
            respond(StatusCode::NO_CONTENT, "", "application/json")
        }
        #[cfg(unix)]
        Some(WebOperation::Revoke) => {
            let user = change_user.expect("validated change session");
            let fields = change_input.as_ref().and_then(|input| {
                Some((input.get("id")?.as_str()?, input.get("name")?.as_str()?))
            });
            let Some((id, name)) = fields.filter(|(id, name)| !id.is_empty() && !name.is_empty())
                else {
                    audit_web(&state.shared, "web.revoke", "refused", peer, Some(&user), false);
                    return error(StatusCode::UNPROCESSABLE_ENTITY, "invalid");
                };
            match super::operator::revoke_device(&state.shared, &state.pairing, &state.desktop,
                id, Some((&user, peer, name))) {
                Ok(_) => respond(StatusCode::NO_CONTENT, "", "application/json"),
                Err(error_value) => {
                    audit_web(&state.shared, "web.revoke", "refused", peer, Some(&user), false);
                    match error_value {
                        crate::storage::Error::NotFound { .. } => error(StatusCode::NOT_FOUND,
                            "not_found"),
                        crate::storage::Error::InvalidState(ref message)
                            if message == "name mismatch" => error(StatusCode::CONFLICT, "changed"),
                        _ => error(StatusCode::SERVICE_UNAVAILABLE, "unavailable"),
                    }
                }
            }
        }
        #[cfg(unix)]
        Some(WebOperation::BrainJob) => {
            use crate::brain_jobs::{Kind, Start};
            let user = change_user.expect("validated change session");
            let jobs = state.brain_jobs_override.lock().ok().and_then(|jobs| jobs.clone())
                .or_else(|| state.brain_jobs.clone());
            let kind = match change_input.as_ref().and_then(|input| input["kind"].as_str()) {
                Some("update") => Some(Kind::Update),
                Some("upgrade") => Some(Kind::Upgrade),
                Some("extensions") => Some(Kind::Extensions),
                _ => None,
            };
            let (response, outcome) = match (jobs, kind) {
                (None, _) => (error(StatusCode::SERVICE_UNAVAILABLE, "unavailable"), "refused"),
                (_, None) => (error(StatusCode::BAD_REQUEST, "invalid"), "refused"),
                (Some(jobs), Some(kind)) => {
                    *state.versions.lock().await = None;
                    let (start, mut completion) = jobs.start_with_completion(kind);
                    match start {
                    Start::Started => {
                        audit_web(&state.shared, "web.brain.job", "ok", peer, Some(&user), false);
                        let shared = state.shared.clone();
                        let mut shutdown = state.shutdown.clone();
                        let actor = user.clone();
                        tokio::spawn(async move {
                            let result = tokio::select! {
                                biased;
                                _ = shutdown.wait_for(|stopping| *stopping) => None,
                                result = completion.wait_for(|status| status.is_some()) => {
                                    result.ok().and_then(|status| status.clone())
                                }
                            };
                            let outcome = match result {
                                Some(crate::brain_jobs::Status::Ok { .. }) => "ok",
                                Some(crate::brain_jobs::Status::Failed { .. }) => "failed",
                                _ => return,
                            };
                            audit_web(&shared, "web.brain.job.end", outcome, peer,
                                Some(&actor), false);
                        });
                        let snapshot = jobs.state(0);
                        let id = match snapshot.status {
                            crate::brain_jobs::Status::Running { started, .. }
                            | crate::brain_jobs::Status::Ok { started, .. }
                            | crate::brain_jobs::Status::Failed { started, .. } => started,
                            crate::brain_jobs::Status::Idle => 0,
                        };
                        let body = serde_json::json!({"id": id.to_string()});
                        return json(StatusCode::ACCEPTED, body);
                    }
                    Start::Busy(_) => (error(StatusCode::CONFLICT, "busy"), "refused"),
                    Start::TurnRunning => (error(StatusCode::CONFLICT, "turn"), "refused"),
                    Start::Unavailable =>
                        (error(StatusCode::SERVICE_UNAVAILABLE, "unavailable"), "refused"),
                    }
                }
            };
            audit_web(&state.shared, "web.brain.job", outcome, peer, Some(&user), false);
            response
        }
        Some(WebOperation::Brain) => {
            let session = credentials.as_ref().and_then(|credentials| token.as_deref()
                .and_then(|token| state.auth.lock().ok()?.check(credentials.generation, token)));
            if session.is_none() {
                return error(StatusCode::UNAUTHORIZED, "session");
            }
            let jobs = state.brain_jobs_override.lock().ok().and_then(|jobs| jobs.clone())
                .or_else(|| state.brain_jobs.clone());
            let Some(jobs) = jobs else {
                return error(StatusCode::SERVICE_UNAVAILABLE, "unavailable");
            };
            let versions = {
                let mut cache = state.versions.lock().await;
                if cache.as_ref().is_none_or(|(at, _)| at.elapsed() >= Duration::from_secs(5)) {
                    let source = jobs.clone();
                    let value = tokio::task::spawn_blocking(move || source.versions()).await
                        .ok().and_then(Result::ok).unwrap_or_else(|| serde_json::json!({
                            "nova": env!("CARGO_PKG_VERSION"), "brain": "no se sabe",
                            "extensions": "no se sabe"
                        }));
                    *cache = Some((std::time::Instant::now(), value));
                }
                cache.as_ref().unwrap().1.clone()
            };
            let snapshot = jobs.state(0);
            let job = match snapshot.status {
                crate::brain_jobs::Status::Idle => serde_json::Value::Null,
                status => {
                    let (kind, started, job_state) = match status {
                        crate::brain_jobs::Status::Running { kind, started } =>
                            (kind, started, "running"),
                        crate::brain_jobs::Status::Ok { kind, started, .. } =>
                            (kind, started, "done"),
                        crate::brain_jobs::Status::Failed { kind, started, .. } =>
                            (kind, started, "failed"),
                        crate::brain_jobs::Status::Idle => unreachable!(),
                    };
                    let lines: Vec<_> = snapshot.output.lines().collect();
                    serde_json::json!({"id":started.to_string(), "kind":kind,
                        "state":job_state, "lines":lines, "next_cursor":snapshot.next_cursor,
                        "dropped":snapshot.dropped})
                }
            };
            let brain_state = if state.brain.borrow().is_some() {
                "ready"
            } else if *state.brain_status.borrow()
                == crate::brain::supervisor::BrainStatus::Starting {
                "starting"
            } else {
                "down"
            };
            json(StatusCode::OK, serde_json::json!({"versions":versions, "state":brain_state,
                "provider":null, "job":job}))
        }
        Some(WebOperation::Home) => {
            let session = credentials.as_ref().and_then(|credentials| token.as_deref()
                .and_then(|token| state.auth.lock().ok()?.check(credentials.generation, token)));
            if session.is_none() {
                return error(StatusCode::UNAUTHORIZED, "session");
            }
            let attention = match crate::services::attention::list(&state.shared, false) {
                Ok(value) => value,
                Err(_) => return error(StatusCode::SERVICE_UNAVAILABLE, "unavailable"),
            };
            let theme = match super::serve::style_get(&state.shared) {
                nova_proto::StyleAvatar::Gentleman => "gentle",
                _ => "pablo",
            };
            let nodes = match state.shared.lock().ok().and_then(|guard| guard.0.list_nodes().ok()) {
                Some(nodes) => nodes,
                None => return error(StatusCode::SERVICE_UNAVAILABLE, "unavailable"),
            };
            let list: Vec<_> = nodes.into_iter()
                .filter(|node| node.status != crate::storage::NodeStatus::Revoked)
                .map(|node| serde_json::json!({"name":node.display_name,
                    "online":node.status == crate::storage::NodeStatus::Online}))
                .collect();
            let online = list.iter().filter(|node| node["online"] == true).count();
            let client = state.brain.borrow().clone();
            let status = *state.brain_status.borrow();
            let brain_state = if client.is_some() {
                "ready"
            } else if status == crate::brain::supervisor::BrainStatus::Starting {
                "starting"
            } else {
                "down"
            };
            let provider = if client.is_some() {
                crate::services::brain::options(client, status).await.ok()
                    .map(|options| options.current.is_some())
            } else {
                None
            };
            json(StatusCode::OK, serde_json::json!({
                "version":env!("CARGO_PKG_VERSION"), "started_at":state.started_at,
                "brain":{"state":brain_state,"provider":provider},
                "devices":{"online":online,"total":list.len(),"list":list},
                "pending":attention["counts"]["needs_you"], "theme":theme,
            }))
        }
        Some(WebOperation::Activity) => {
            let session = credentials.as_ref().and_then(|credentials| token.as_deref()
                .and_then(|token| state.auth.lock().ok()?.check(credentials.generation, token)));
            if session.is_none() {
                return error(StatusCode::UNAUTHORIZED, "session");
            }
            let before = match query.as_deref() {
                None => None,
                Some(value) => match value.strip_prefix("before=")
                    .and_then(|value| value.parse::<i64>().ok()).filter(|value| *value > 0) {
                    Some(value) => Some(value),
                    None => return error(StatusCode::UNPROCESSABLE_ENTITY, "invalid"),
                },
            };
            let rows = match state.shared.lock().ok()
                .and_then(|guard| guard.0.web_activity(before, 6).ok()) {
                Some(rows) => rows,
                None => return error(StatusCode::SERVICE_UNAVAILABLE, "unavailable"),
            };
            let mut items: Vec<_> = rows.into_iter().map(|row| {
                    let action = match row.action.as_str() {
                        "web.login" => "login",
                        "web.logout" => "logout",
                        "web.pair" | "web.pair.confirm" => "device_paired",
                        "web.pair.start" if row.outcome == "refused" => "device_pair_start",
                        "web.revoke" => "device_removed",
                        "web.restart" => "restart",
                        "web.brain.job" => "brain_update",
                        "web.brain.job.end" => "brain_update_end",
                        "web.provider.login" => "provider_login",
                        "web.provider.login.end" => "provider_login_end",
                        "web.provider.logout" => "provider_disconnected",
                        _ => "other",
                    };
                    let result = match row.outcome.as_str() {
                        "ok" => "ok",
                        "rejected" | "refused" | "denied" => "refused",
                        _ => "failed",
                    };
                    let address = serde_json::from_str::<serde_json::Value>(&row.params_json).ok()
                        .and_then(|value| value["address"].as_str()
                            .and_then(|address| address.parse::<IpAddr>().ok()))
                        .map(|address| address.to_string());
                    serde_json::json!({"id":row.seq.to_string(),"action":action,"at":row.ts,
                        "result":result,"address":address})
                }).collect();
            let more = items.len() > 5;
            items.truncate(5);
            json(StatusCode::OK, serde_json::json!({"items":items,"more":more}))
        }
        Some(WebOperation::Devices) => {
            let session = credentials.as_ref().and_then(|credentials| token.as_deref()
                .and_then(|token| state.auth.lock().ok()?.check(credentials.generation, token)));
            if session.is_none() {
                return error(StatusCode::UNAUTHORIZED, "session");
            }
            let Ok(guard) = state.shared.lock() else {
                return error(StatusCode::SERVICE_UNAVAILABLE, "unavailable");
            };
            let Ok(nodes) = guard.0.list_nodes() else {
                return error(StatusCode::SERVICE_UNAVAILABLE, "unavailable");
            };
            let devices: Vec<_> = nodes.into_iter().map(|node| {
                let kind = if node.os.eq_ignore_ascii_case("esp32") {
                    "terminal"
                } else {
                    node.role.as_str()
                };
                serde_json::json!({
                    "id": node.id,
                    "name": node.display_name,
                    "kind": kind,
                    "parent": node.parent_id,
                    "online": node.status == crate::storage::NodeStatus::Online,
                    "last_seen": node.last_seen,
                    "approver": crate::services::approvals::may_approve(&guard.0, &node.id),
                    "revoked": node.status == crate::storage::NodeStatus::Revoked,
                })
            }).collect();
            drop(guard);
            #[cfg(unix)]
            let pwa = state.pairing.pwa.lock().ok().and_then(|slot| slot.as_ref().map(|pwa| {
                serde_json::json!({"origin":pwa.origin(),
                    "code_expires_in":pwa.remaining().map(|left| left.as_secs())})
            }));
            #[cfg(not(unix))]
            let pwa: Option<serde_json::Value> = None;
            json(StatusCode::OK, serde_json::json!({"devices": devices, "pwa":pwa}))
        }
        Some(WebOperation::Session) => {
            let session = credentials.as_ref().and_then(|credentials| token.as_deref()
                .and_then(|token| state.auth.lock().ok()?.check(credentials.generation, token)));
            match session {
                Some(session) => json(StatusCode::OK,
                    serde_json::json!({"user":session.user, "csrf":session.csrf,
                        "instance":state.instance})),
                None => error(StatusCode::UNAUTHORIZED, "session"),
            }
        }
        Some(WebOperation::Login) => {
            let Some(credentials) = credentials else {
                return error(StatusCode::SERVICE_UNAVAILABLE, "not_configured");
            };
            let parsed = match parse_body(WebOperation::Login, &body) {
                Some(value) => value,
                None => return error(StatusCode::BAD_REQUEST, "invalid"),
            };
            let user = parsed.get("user").and_then(|value| value.as_str()).unwrap_or("");
            let password = zeroize::Zeroizing::new(parsed.get("password").and_then(|value| value.as_str())
                .unwrap_or("").to_owned());
            let (ticket, verified) = match verify_web_password(state, &credentials, user, peer, password).await {
                Ok(result) => result,
                Err(Some(LoginError::Wait(seconds))) => {
                    audit_wait(state, peer, seconds);
                    return json(StatusCode::TOO_MANY_REQUESTS, serde_json::json!({"error":"wait", "seconds":seconds}));
                }
                Err(Some(LoginError::Rejected)) => {
                    audit_web(&state.shared, "web.login", "rejected", peer, None, false);
                    return error(StatusCode::UNAUTHORIZED, "rejected");
                }
                Err(None) => return error(StatusCode::SERVICE_UNAVAILABLE, "not_configured"),
            };
            let (issued, alert) = match state.auth.lock() {
                Ok(mut auth) => {
                    let issued = auth.finish(ticket, verified);
                    (issued, auth.take_alert())
                }
                Err(_) => return error(StatusCode::SERVICE_UNAVAILABLE, "not_configured"),
            };
            let (outcome, actor) = match &issued {
                Ok(_) => ("ok", Some(credentials.user.as_str())),
                Err(LoginError::Rejected) => ("rejected", None),
                Err(LoginError::Wait(_)) => ("wait", None),
            };
            if let Err(LoginError::Wait(seconds)) = &issued {
                audit_wait(state, peer, *seconds);
            } else {
                audit_web(&state.shared, "web.login", outcome, peer, actor, alert);
            }
            match issued {
                Ok(issued) => {
                    let mut response = json(StatusCode::OK,
                        serde_json::json!({"user": credentials.user, "csrf": issued.csrf,
                            "instance":state.instance}));
                    let cookie = format!("__Host-nova={}; Path=/; Secure; HttpOnly; \
                        SameSite=Strict; Max-Age=43200", issued.cookie);
                    response.headers_mut().insert(hyper::header::SET_COOKIE,
                        cookie.parse().expect("generated cookie"));
                    response
                }
                Err(LoginError::Rejected) => error(StatusCode::UNAUTHORIZED, "rejected"),
                Err(LoginError::Wait(seconds)) => json(StatusCode::TOO_MANY_REQUESTS,
                    serde_json::json!({"error":"wait", "seconds":seconds})),
            }
        }
        Some(WebOperation::Logout) => {
            let session = credentials.as_ref().and_then(|credentials| token.as_deref()
                .zip(csrf.as_deref()).and_then(|(token, csrf)| state.auth.lock().ok()?
                    .check_change(credentials.generation, token, csrf)));
            let Some(session) = session else { return error(StatusCode::FORBIDDEN, "forbidden") };
            if !body.is_empty() && parse_body(WebOperation::Logout, &body).is_none() {
                return error(StatusCode::BAD_REQUEST, "invalid");
            }
            if let Some(token) = token {
                if let Ok(mut auth) = state.auth.lock() { auth.logout(&token); }
                #[cfg(unix)]
                {
                    let owner: [u8; 32] = Sha256::digest(token.as_bytes()).into();
                    cancel_web_pair(state, owner, None, "logout");
                    provider_service(state).session_ended(|session| *session != owner).await;
                }
            }
            audit_web(&state.shared, "web.logout", "ok", peer, Some(&session.user), false);
            let mut response = respond(StatusCode::NO_CONTENT, "", "application/json");
            response.headers_mut().insert(hyper::header::SET_COOKIE,
                hyper::header::HeaderValue::from_static("__Host-nova=; Path=/; Secure; HttpOnly; \
                    SameSite=Strict; Max-Age=0"));
            response
        }
        None => error(StatusCode::NOT_FOUND, "not_found"),
    }
}

// Hyper can emit parser errors without invoking the service. Buffer each response head until
// it has been checked, so an automatically generated unprotected response never reaches TLS.
struct ResponseGuard<T> {
    inner: T,
    methods: Arc<Mutex<VecDeque<bool>>>,
    head: Vec<u8>,
    pending: Vec<u8>,
    pending_pos: usize,
    body_left: usize,
}

impl<T: AsyncWrite + Unpin> ResponseGuard<T> {
    fn flush_pending(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        while self.pending_pos < self.pending.len() {
            match Pin::new(&mut self.inner).poll_write(cx, &self.pending[self.pending_pos..]) {
                Poll::Ready(Ok(0)) => return Poll::Ready(Err(io::ErrorKind::WriteZero.into())),
                Poll::Ready(Ok(n)) => self.pending_pos += n,
                Poll::Ready(Err(error)) => return Poll::Ready(Err(error)),
                Poll::Pending => return Poll::Pending,
            }
        }
        self.pending.clear();
        self.pending_pos = 0;
        Poll::Ready(Ok(()))
    }

    fn complete_head(&mut self) -> io::Result<()> {
        if self.head == b"HTTP/1.1 100 Continue\r\n\r\n" {
            self.pending = std::mem::take(&mut self.head);
            return Ok(());
        }
        let text = std::str::from_utf8(&self.head)
            .map_err(|_| io::Error::other("invalid response head"))?;
        let mut lines = text.split("\r\n");
        let code = lines.next().and_then(|line| line.split_whitespace().nth(1))
            .and_then(|code| code.parse::<u16>().ok())
            .ok_or_else(|| io::Error::other("invalid response status"))?;
        let mut protected = 0u8;
        let mut length = None;
        for line in lines {
            let Some((name, value)) = line.split_once(':') else { continue };
            for (index, required) in ["content-security-policy", "x-content-type-options",
                "referrer-policy", "cache-control", "cross-origin-opener-policy",
                "permissions-policy"].iter().enumerate() {
                if name.eq_ignore_ascii_case(required) { protected |= 1 << index; }
            }
            if name.eq_ignore_ascii_case("content-length") {
                length = Some(value.trim().parse::<usize>()
                    .map_err(|_| io::Error::other("invalid response length"))?);
            }
            if name.eq_ignore_ascii_case("transfer-encoding") {
                return Err(io::Error::other("unsupported response framing"));
            }
        }
        if protected != 0b11_1111 {
            return Err(io::Error::other("unprotected protocol response"));
        }
        let head_request = self.methods.lock().map_err(|_| io::Error::other("response lock"))?
            .pop_front().ok_or_else(|| io::Error::other("unexpected protocol response"))?;
        self.body_left = if head_request || matches!(code, 100..=199 | 204 | 304) {
            0
        } else {
            length.ok_or_else(|| io::Error::other("response has no length"))?
        };
        self.pending = std::mem::take(&mut self.head);
        Ok(())
    }
}

impl<T: AsyncRead + Unpin> AsyncRead for ResponseGuard<T> {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>)
        -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for ResponseGuard<T> {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, data: &[u8])
        -> Poll<io::Result<usize>> {
        match self.flush_pending(cx) {
            Poll::Ready(Ok(())) => (),
            Poll::Ready(Err(error)) => return Poll::Ready(Err(error)),
            Poll::Pending => return Poll::Pending,
        }
        if self.body_left != 0 {
            let limit = data.len().min(self.body_left);
            return match Pin::new(&mut self.inner).poll_write(cx, &data[..limit]) {
                Poll::Ready(Ok(n)) => { self.body_left -= n; Poll::Ready(Ok(n)) },
                other => other,
            };
        }
        for (index, byte) in data.iter().enumerate() {
            self.head.push(*byte);
            if self.head.len() > 65_536 {
                return Poll::Ready(Err(io::Error::other("response head too large")));
            }
            if self.head.ends_with(b"\r\n\r\n") {
                if let Err(error) = self.complete_head() { return Poll::Ready(Err(error)); }
                return Poll::Ready(Ok(index + 1));
            }
        }
        Poll::Ready(Ok(data.len()))
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.flush_pending(cx) {
            Poll::Ready(Ok(())) => Pin::new(&mut self.inner).poll_flush(cx),
            other => other,
        }
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.flush_pending(cx) {
            Poll::Ready(Ok(())) => Pin::new(&mut self.inner).poll_shutdown(cx),
            other => other,
        }
    }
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
                "admin connection idle"))),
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

pub(crate) async fn run(cfg: WebConfig, shared: super::serve::Shared,
    mut shutdown: watch::Receiver<bool>, bound: watch::Sender<Option<SocketAddr>>,
    fingerprint: watch::Sender<Option<String>>, reason: watch::Sender<&'static str>) {
    let mut logged_bind = false;
    let mut logged_tls = false;
    let (listener, (mut tls, initial_fingerprint)) = loop {
        if *shutdown.borrow() { return; }
        let ready = shared.lock().ok().and_then(|guard|
            crate::services::web_auth::credentials(&guard.0).ok().flatten()).is_some();
        if ready {
            let tls = match tls_config(&cfg) {
                Ok(tls) => tls,
                Err(error) => {
                    reason.send_replace("error TLS");
                    if !logged_tls {
                        eprintln!("admin web: TLS setup failed: {error}; retrying");
                        logged_tls = true;
                    }
                    tokio::select! {
                        _ = shutdown.changed() => return,
                        _ = tokio::time::sleep(cfg.admin.limits.bind_retry) => (),
                    }
                    continue;
                }
            };
            match TcpListener::bind(cfg.admin.listen).await {
                Ok(listener) => {
                    reason.send_replace("iniciando");
                    break (listener, tls);
                }
                Err(error) => {
                    reason.send_replace(if error.kind() == io::ErrorKind::AddrInUse {
                        "el puerto está ocupado"
                    } else { "no se pudo abrir la dirección" });
                    if !logged_bind {
                        eprintln!("admin web: bind {} failed: {error}; retrying", cfg.admin.listen);
                        logged_bind = true;
                    }
                    tokio::select! {
                        _ = shutdown.changed() => return,
                        _ = tokio::time::sleep(cfg.admin.limits.bind_retry) => (),
                    }
                }
            }
        } else {
            tokio::select! {
                _ = shutdown.changed() => return,
                _ = tokio::time::sleep(cfg.admin.limits.credential_poll) => (),
            }
        }
    };
    fingerprint.send_replace(Some(initial_fingerprint));
    let local = match listener.local_addr() { Ok(local) => local, Err(_) => return };
    let clock = cfg.admin.limits.clock.clone();
    let auth = match tokio::task::spawn_blocking(move || {
        crate::services::web_auth::WebAuth::production(Box::new(move || clock()))
    }).await {
        Ok(auth) => auth,
        Err(error) => {
            reason.send_replace("error de autenticación");
            eprintln!("admin web: authentication setup failed: {error}");
            return;
        }
    };
    static INSTANCE: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    let instance = if let Some(instance) = INSTANCE.get() {
        instance
    } else {
        let mut bytes = [0u8; 8];
        if let Err(error) = getrandom::fill(&mut bytes) {
            reason.send_replace("error de autenticación");
            eprintln!("admin web: instance generation failed: {error}");
            return;
        }
        let value = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
        INSTANCE.get_or_init(|| value)
    };
    let state = Arc::new(WebState { auth: Arc::new(Mutex::new(auth)),
        #[cfg(unix)]
        backups: Arc::new(super::web_backups::WebBackups::new(cfg.state_dir.clone())),
        hash_slots: Arc::new(Semaphore::new(2)),
        hash_observer_for_test: cfg.admin.limits.hash_observer_for_test.clone(),
        clock: cfg.admin.limits.clock.clone(), wait_audits: Mutex::new(HashMap::new()),
        #[cfg(unix)]
        commits: Arc::new(Semaphore::new(1)),
        #[cfg(unix)]
        pair_probe: cfg.admin.limits.pair_probe,
        #[cfg(unix)]
        pair_confirm: cfg.admin.limits.pair_confirm,
        started_at: cfg.started_at, brain: cfg.brain.clone(), brain_status: cfg.brain_status.clone(),
        brain_jobs: cfg.brain_jobs.clone(), brain_jobs_override: cfg.brain_jobs_override.clone(),
        restart: cfg.restart.clone(), restart_override: cfg.restart_override.clone(),
        #[cfg(unix)]
        providers: cfg.providers.clone(),
        #[cfg(unix)]
        providers_override: cfg.providers_override.clone(),
        versions: tokio::sync::Mutex::new(None),
        #[cfg(unix)]
        pairing: cfg.pairing.clone(),
        #[cfg(unix)]
        desktop: cfg.desktop.clone(),
        shared, shutdown: shutdown.clone(), host: local.to_string(), instance });
    bound.send_replace(Some(local));
    let total = Arc::new(Semaphore::new(32));
    let addresses: Mutex<HashMap<IpAddr, Weak<Semaphore>>> = Mutex::new(HashMap::new());
    let mut connections = JoinSet::new();
    let mut renew = tokio::time::interval_at(
        tokio::time::Instant::now() + Duration::from_secs(86400), Duration::from_secs(86400));
    let mut audit_tick = tokio::time::interval(Duration::from_millis(250));
    loop {
        tokio::select! {
            _ = shutdown.changed() => break,
            _ = audit_tick.tick() => {
                flush_wait_audits(&state, false);
                #[cfg(unix)]
                {
                    expire_pair(&state);
                    if let Some(client) = state.brain.borrow().as_ref() {
                        provider_service(&state).acknowledge_restart_after(client.spawned_at());
                    }
                    expire_providers(&state).await;
                }
            },
            _ = renew.tick() => match tls_config(&cfg) {
                Ok((next, hash)) => {
                    tls = next;
                    fingerprint.send_replace(Some(hash));
                },
                Err(error) => eprintln!("admin web: certificate renewal failed: {error}"),
            },
            accepted = listener.accept() => match accepted {
                Ok((socket, peer)) => {
                    if !peer_allowed(cfg.admin.listen, (cfg.admin.net.0, cfg.admin.net.1),
                        peer.ip()) {
                        continue;
                    }
                    let Ok(total_permit) = total.clone().try_acquire_owned() else { continue };
                    let address = {
                        let mut addresses = addresses.lock().unwrap();
                        addresses.retain(|_, entry| entry.strong_count() > 0);
                        match addresses.get(&peer.ip()).and_then(Weak::upgrade) {
                            Some(entry) => entry,
                            None => {
                                let entry = Arc::new(Semaphore::new(8));
                                addresses.insert(peer.ip(), Arc::downgrade(&entry));
                                entry
                            }
                        }
                    };
                    let Ok(address_permit) = address.try_acquire_owned() else { continue };
                    let tls = tls.clone();
                    let limits = cfg.admin.limits.clone();
                    let state = state.clone();
                    connections.spawn(async move {
                        let _total = total_permit;
                        let _address = address_permit;
                        let Ok(Ok(stream)) = tokio::time::timeout(limits.handshake,
                            tls.accept(socket)).await else { return };
                        let mut builder = hyper::server::conn::http1::Builder::new();
                        builder.timer(TokioTimer::new()).header_read_timeout(limits.headers)
                            .max_buf_size(16 * 1024);
                        let methods = Arc::new(Mutex::new(VecDeque::new()));
                        let stream = ResponseGuard { inner: IdleStream::new(stream, limits.idle),
                            methods: methods.clone(), head: Vec::new(), pending: Vec::new(),
                            pending_pos: 0, body_left: 0 };
                        let pending = Arc::new(Mutex::new(None));
                        let notify = Arc::new(tokio::sync::Notify::new());
                        let connection_pending = pending.clone();
                        let connection_notify = notify.clone();
                        let service = service_fn(move |request: Request<Incoming>| {
                            let state = state.clone();
                            let pending = connection_pending.clone();
                            let notify = connection_notify.clone();
                            methods.lock().unwrap().push_back(request.method() == Method::HEAD);
                            async move {
                                let mut response = route(request, peer.ip(), &state).await;
                                if let Some(restart) = response.extensions_mut()
                                    .remove::<PendingRestart>() {
                                    *pending.lock().unwrap() = restart.0.lock().unwrap().take();
                                    notify.notify_one();
                                }
                                #[cfg(unix)]
                                let response = {
                                    let download = response.extensions_mut().remove::<Download>();
                                    response.map(|body| match download {
                                        Some(Download(file, remaining)) => {
                                            let file = file.lock().unwrap().take().expect("download file");
                                            http_body_util::Either::Left(DownloadBody { file: tokio::fs::File::from_std(file), remaining })
                                        }
                                        None => http_body_util::Either::Right(body.map_err(|never| match never {})),
                                    })
                                };
                                Ok::<_, Infallible>(response)
                            }
                        });
                        let connection = builder.serve_connection(TokioIo::new(stream), service);
                        tokio::pin!(connection);
                        tokio::select! {
                            _ = &mut connection => (),
                            _ = notify.notified() => {
                                let _ = tokio::time::timeout(Duration::from_secs(5),
                                    &mut connection).await;
                            }
                        }
                        let permit = pending.lock().unwrap().take();
                        if let Some(permit) = permit {
                            permit.response_sent();
                        }
                    });
                }
                Err(error) => {
                    eprintln!("admin web: accept failed: {error}");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            },
            _ = connections.join_next(), if !connections.is_empty() => (),
        }
    }
    bound.send_replace(None);
    reason.send_replace("servicio detenido");
    #[cfg(unix)]
    {
        let owner = state.pairing.slot.lock().ok().and_then(|slot|
            slot.as_ref().and_then(|pair| pair.owner));
        if let Some(owner) = owner {
            cancel_web_pair(&state, owner, None, "shutdown");
        }
    }
    connections.abort_all();
    while connections.join_next().await.is_some() {}
    #[cfg(unix)]
    let _commit = match tokio::time::timeout(state.pair_confirm.saturating_add(Duration::from_secs(5)),
        state.commits.acquire()).await {
        Ok(permit) => permit.ok(),
        Err(_) => {
            eprintln!("admin web: shutdown gave up waiting for pairing confirmation");
            None
        }
    };
    flush_wait_audits(&state, true);
    drop(listener);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    #[cfg(unix)]
    #[test]
    fn pairing_confirmation_error_mappings() {
        use crate::pairing::PairingError;
        assert_eq!(pair_confirmation_error(&PairingError::Conflict("conflict".into())),
            (StatusCode::CONFLICT, "busy"));
        assert_eq!(pair_confirmation_error(&PairingError::RoleMismatch {
            app: "client", role: "control",
        }), (StatusCode::UNPROCESSABLE_ENTITY, "invalid"));
        assert_eq!(pair_confirmation_error(&PairingError::FingerprintChanged("id".into())),
            (StatusCode::CONFLICT, "changed"));
    }

    #[test]
    fn restart_reports_one_brain_entry_for_job_and_held_gate() {
        assert_eq!(restart_brain_running(true, true).len(), 1);
        assert_eq!(restart_brain_running(true, false).len(), 1);
        assert_eq!(restart_brain_running(false, true).len(), 1);
        assert!(restart_brain_running(false, false).is_empty());
    }

    #[test]
    fn operator_operations_are_classified_against_the_routing_table() {
        use super::super::operator::Op;
        const FORBIDDEN: &[(Op, &str)] = &[
            (Op::Exec, "execution is not a web operation"),
            (Op::Fs, "filesystem access is not a web operation"),
            (Op::Desktop, "desktop control is not a web operation"),
            (Op::Schedule, "schedule changes are not a web operation"),
            (Op::VoiceDevices, "voice devices are not exposed"),
            (Op::Approvals, "changing approvers is forbidden"),
            (Op::WeatherGet, "weather is not exposed"),
            (Op::QuietGet, "quiet controls are not exposed"),
            (Op::QuietSet, "quiet controls are not exposed"),
            (Op::QuietScheduleSave, "quiet controls are not exposed"),
            (Op::QuietScheduleRemove, "quiet controls are not exposed"),
            (Op::StyleSet, "style changes are not exposed"),
            (Op::Email, "email contents are not exposed"),
            (Op::File, "files are not exposed"),
            (Op::Inventory, "device inventory is not exposed"),
            (Op::Session, "session contents and answers are not exposed"),
            (Op::Attention, "permission answers are forbidden; only counts are read"),
            (Op::BrainAsk, "brain messages are not exposed"),
            (Op::McpRun, "tool execution is not exposed"),
            (Op::SecretList, "vault values and names are not exposed"),
            (Op::SecretPropose, "secret proposals are forbidden"),
            (Op::SkillPropose, "skill proposals are forbidden"),
            (Op::SkillList, "skill contents are not exposed"),
            (Op::BackupStatus, "backup status uses the web backups route"),
            (Op::HttpRequest, "arbitrary network requests are not exposed"),
            (Op::Speech, "speech is not exposed"),
            (Op::WebStatus, "operator status is not exposed"),
            (Op::WebPassword, "credentials are not changed through the web"),
        ];
        let error = serde_json::from_str::<Op>("\"not-an-operator-operation\"")
            .unwrap_err().to_string();
        let expected = error.split_once("expected one of ").unwrap().1;
        let names: Vec<_> = expected.split('`').skip(1).step_by(2).collect();
        assert!(!names.is_empty(), "operator variants missing: {error}");
        for name in names {
            let op: Op = serde_json::from_value(serde_json::json!(name)).unwrap();
            let allowed = WEB_ROUTES.iter()
                .any(|route| route.operation.operator_operations().contains(&op));
            let forbidden: Vec<_> = FORBIDDEN.iter().filter(|(candidate, _)| *candidate == op)
                .collect();
            assert_ne!(allowed, !forbidden.is_empty(), "unclassified or duplicated: {name}");
            assert!(forbidden.len() <= 1, "duplicate forbidden entry: {name}");
            assert!(forbidden.iter().all(|(_, reason)| !reason.is_empty()));
        }
        for (index, route) in WEB_ROUTES.iter().enumerate() {
            assert!(!WEB_ROUTES[..index].iter().any(|other|
                other.method == route.method && other.path == route.path));
            assert_eq!(route.writes, route.method == "POST");
        }
    }

    #[test]
    fn every_web_reference_is_embedded_and_tools_are_private() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("web");
        assert!(STATIC_FILES.iter().all(|asset| !asset.path.starts_with("/tools/")));
        for entry in std::fs::read_dir(root).unwrap() {
            let path = entry.unwrap().path();
            if !matches!(path.extension().and_then(|s| s.to_str()), Some("js" | "html")) {
                continue;
            }
            let content = std::fs::read_to_string(&path).unwrap();
            for (offset, quote) in content.char_indices()
                .filter(|(_, c)| matches!(c, '\'' | '"')) {
                let before = content[..offset].trim_end();
                let import = before.strip_suffix("from").is_some_and(|prefix| {
                    prefix.chars().last().is_none_or(|c| !c.is_ascii_alphanumeric() && c != '_')
                });
                let attribute = before.strip_suffix('=').is_some_and(|prefix| {
                    let prefix = prefix.trim_end();
                    ["src", "href"].iter().any(|name| prefix.strip_suffix(name)
                        .is_some_and(|prefix| prefix.chars().last()
                            .is_none_or(|c| !c.is_ascii_alphanumeric() && c != '_')))
                });
                if !import && !attribute { continue; }
                let rest = &content[offset + quote.len_utf8()..];
                let value = rest.split(quote).next().unwrap();
                if value.starts_with('#') || value.is_empty() || value == "data:," { continue; }
                let value = value.strip_prefix("./").unwrap_or(value);
                let target = format!("/{}", value.trim_start_matches('/'));
                assert!(STATIC_FILES.iter().any(|asset| asset.path == target),
                    "{} references unserved {value}", path.display());
            }
        }
    }

    #[test]
    fn default_https_port_may_be_omitted_from_authority() {
        assert!(authority_matches("192.168.50.5:443", "192.168.50.5:443"));
        assert!(authority_matches("192.168.50.5", "192.168.50.5:443"));
        assert!(!authority_matches("192.168.50.5", "192.168.50.5:8443"));
        assert!(!authority_matches("192.168.50.6", "192.168.50.5:443"));
        assert!(!authority_matches("192.168.50.5:444", "192.168.50.5:443"));
    }

    #[test]
    fn listen_accepts_only_private_ipv4_and_loopback() {
        for (address, accepted) in [
            ("10.1.2.3:1234", true),
            ("172.16.5.4:1234", true),
            ("172.31.255.1:1234", true),
            ("192.168.50.7:1234", true),
            ("127.0.0.1:1234", true),
            ("100.64.0.1:1234", false),
            ("8.8.8.8:1234", false),
            ("172.32.0.1:1234", false),
            ("0.0.0.0:1234", false),
            ("[::1]:1234", false),
            ("[::ffff:10.1.2.3]:1234", false),
            ("invalid", false),
        ] {
            assert_eq!(parse_listen(address).is_ok(), accepted, "{address}");
        }
    }

    #[test]
    fn peers_use_private_boundaries_even_for_broad_networks() {
        let listen = "192.168.50.5:8443".parse().unwrap();
        let net = (Ipv4Addr::UNSPECIFIED, 0);
        for (peer, allowed) in [
            ("9.255.255.255", false), ("10.0.0.0", true), ("10.255.255.255", true),
            ("11.0.0.0", false), ("172.15.255.255", false), ("172.16.0.0", true),
            ("172.31.255.255", true), ("172.32.0.0", false), ("192.167.255.255", false),
            ("192.168.0.0", true), ("192.168.255.255", true), ("192.169.0.0", false),
            ("100.63.255.255", false), ("100.64.0.0", false), ("100.127.255.255", false),
            ("100.128.0.0", false), ("127.0.0.1", false), ("::1", false),
            ("::ffff:10.0.0.1", true), ("::ffff:100.64.0.1", false),
        ] {
            assert_eq!(peer_allowed(listen, net, peer.parse().unwrap()), allowed, "{peer}");
        }
        assert!(!peer_allowed("8.8.8.8:8443".parse().unwrap(), net,
            "10.0.0.1".parse().unwrap()));
        let loopback = "127.0.0.1:8443".parse().unwrap();
        for (peer, allowed) in [("126.255.255.255", false), ("127.0.0.0", true),
            ("127.255.255.255", true), ("128.0.0.0", false), ("10.0.0.1", true),
            ("::ffff:127.0.0.1", true), ("::1", false)] {
            assert_eq!(peer_allowed(loopback, net, peer.parse().unwrap()), allowed, "{peer}");
        }
    }

    #[test]
    fn peers_must_share_the_configured_private_network() {
        let listen = "192.168.50.5:8443".parse().unwrap();
        let net = (Ipv4Addr::new(192, 168, 50, 0), 24);
        for (peer, accepted) in [
            ("192.168.50.1", true),
            ("192.168.50.254", true),
            ("192.168.51.1", false),
            ("10.1.2.3", false),
            ("100.64.0.1", false),
            ("8.8.8.8", false),
            ("::ffff:192.168.50.1", true),
            ("::1", false),
        ] {
            assert_eq!(peer_allowed(listen, net, peer.parse().unwrap()), accepted, "{peer}");
        }
        assert!(peer_allowed("10.1.2.3:1".parse().unwrap(),
            (Ipv4Addr::new(10, 1, 0, 0), 16), "10.1.3.4".parse().unwrap()));
        assert!(!peer_allowed("10.1.2.3:1".parse().unwrap(),
            (Ipv4Addr::UNSPECIFIED, 0), "8.8.8.8".parse().unwrap()));
        assert!(peer_allowed("127.0.0.1:1".parse().unwrap(),
            (Ipv4Addr::new(127, 0, 0, 0), 8), "127.0.0.2".parse().unwrap()));
        assert!(!peer_allowed("127.0.0.1:1".parse().unwrap(),
            (Ipv4Addr::new(127, 0, 0, 0), 8), "192.168.50.1".parse().unwrap()));
        assert!(peer_allowed(listen, (Ipv4Addr::new(192, 168, 60, 0), 24),
            "192.168.60.9".parse().unwrap()));
        assert!(!peer_allowed(listen, (Ipv4Addr::new(192, 168, 60, 0), 24),
            "192.168.50.9".parse().unwrap()));
        assert!(!peer_allowed(listen, (Ipv4Addr::UNSPECIFIED, 33),
            "192.168.50.1".parse().unwrap()));
        for (network, valid) in [
            ("10.0.0.0/8", true), ("172.16.0.0/12", true), ("172.16.0.0/11", true),
            ("192.168.60.0/24", true), ("100.64.0.0/10", false), ("8.8.8.0/24", false),
            ("127.0.0.0/8", false), ("0.0.0.0/0", true),
        ] {
            let net: AdminNet = network.parse().unwrap();
            assert_eq!(valid_admin_net(listen, (net.0, net.1)), valid, "{network}");
        }
    }
}
