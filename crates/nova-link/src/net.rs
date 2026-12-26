//! Network edges: the accepting side (TLS identity + revocation) and the dialing side.

use std::sync::Arc;
use std::time::Duration;

use nova_pki::{verify_client_chain_with_trust, ClientIdentity};
use nova_proto::{Hello, HelloAck, Role};
use tokio::net::TcpStream;
#[cfg(unix)]
use tokio::net::UnixStream;
use tokio::time::timeout;
use tokio_rustls::{TlsAcceptor, TlsConnector};
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::http::{HeaderValue, StatusCode};
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::Error as WsError;

use crate::link::{BoxIo, Io};
use crate::{Config, LinkError, Peer, Session};

/// Revocation state of a certificate, same semantics as nova-core's `CertStatus`. Only
/// `Valid` is accepted; `Revoked` and `Unknown` both fail closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CertStatus {
    Valid,
    Revoked,
    Unknown,
}

/// Caller-supplied check run after the chain verifies and before any message is read. It gets
/// the verified id, role and serial (so it can also compare the role with the stored one).
pub type Revocation = Arc<dyn Fn(&ClientIdentity) -> CertStatus + Send + Sync>;

/// Header on the HTTP 403 that tells a dialer the certificate is merely not enrolled yet.
const REASON_HEADER: &str = "x-nova-reason";
const NOT_ENROLLED: &str = "not-enrolled";

fn ws_config(cfg: &Config) -> WebSocketConfig {
    let max = cfg
        .limits
        .max_envelope_bytes
        .max(cfg.limits.max_frame_bytes);
    WebSocketConfig::default()
        .max_message_size(Some(max))
        .max_frame_size(Some(max))
}

fn io(e: impl std::fmt::Display) -> LinkError {
    LinkError::Io(e.to_string())
}

/// Server side of the mTLS WebSocket listener.
pub struct Acceptor {
    tls: TlsAcceptor,
    ca_certs_der: Vec<Vec<u8>>,
    cfg: Config,
    revocation: Revocation,
    clock: Arc<dyn Fn() -> i64 + Send + Sync>,
}

impl Acceptor {
    /// `tls` comes from `nova_pki::server_config`.
    pub fn new(
        tls: rustls::ServerConfig,
        ca_cert_der: Vec<u8>,
        cfg: Config,
        revocation: Revocation,
    ) -> Self {
        let clock = Arc::new(|| {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs() as i64)
        });
        Self::with_trust(tls, vec![ca_cert_der], cfg, revocation, clock)
    }

    /// Construct an acceptor with multiple CA certificates and a verification clock.
    pub fn with_trust(
        tls: rustls::ServerConfig,
        ca_certs_der: Vec<Vec<u8>>,
        cfg: Config,
        revocation: Revocation,
        clock: Arc<dyn Fn() -> i64 + Send + Sync>,
    ) -> Self {
        Self {
            tls: TlsAcceptor::from(Arc::new(tls)),
            ca_certs_der,
            cfg,
            revocation,
            clock,
        }
    }

    /// Replace the time source used to verify certificate validity (UTC Unix seconds).
    pub fn with_clock(mut self, clock: Arc<dyn Fn() -> i64 + Send + Sync>) -> Self {
        self.clock = clock;
        self
    }

    /// TLS handshake, identity from the client certificate, revocation check (exactly once),
    /// then the WebSocket upgrade, all within `Timeouts::handshake`. A certificate that fails
    /// verification or revocation is refused with HTTP 403 on the upgrade (so the dialer can
    /// tell a refusal from a transient failure) and no message is ever read; the caller then
    /// runs [`Session::serve_hello`].
    pub async fn accept(&self, tcp: impl Io) -> Result<Session, LinkError> {
        timeout(self.cfg.timeouts.handshake, self.accept_inner(tcp))
            .await
            .map_err(|_| LinkError::Timeout("handshake"))?
    }

    async fn accept_inner(&self, tcp: impl Io) -> Result<Session, LinkError> {
        let tls = self.tls.accept(tcp).await.map_err(io)?;
        let verdict = self.verdict(&tls);
        let refusal = verdict
            .as_ref()
            .err()
            .map(|(_, not_enrolled)| *not_enrolled);
        let callback = move |_: &Request, resp: Response| -> Result<Response, ErrorResponse> {
            match refusal {
                None => Ok(resp),
                Some(not_enrolled) => {
                    let mut r = ErrorResponse::new(Some("certificate refused".to_owned()));
                    *r.status_mut() = StatusCode::FORBIDDEN;
                    if not_enrolled {
                        r.headers_mut()
                            .insert(REASON_HEADER, HeaderValue::from_static(NOT_ENROLLED));
                    }
                    Err(r)
                }
            }
        };
        let ws = tokio_tungstenite::accept_hdr_async_with_config(
            Box::new(tls) as BoxIo,
            callback,
            Some(ws_config(&self.cfg)),
        )
        .await;
        let id = verdict.map_err(|(why, _)| LinkError::Rejected(why))?;
        let ws = ws.map_err(io)?;
        let role = match id.role {
            nova_pki::Role::Node => Role::Node,
            nova_pki::Role::Control => Role::Control,
        };
        Ok(Session::ws(
            ws,
            self.cfg.clone(),
            Some(Peer {
                id: id.id,
                role,
                serial: Some(id.serial),
            }),
        ))
    }

    /// Chain verification then the revocation closure (called here once per connection). The
    /// flag of an error is true for `CertStatus::Unknown` (not enrolled: may become valid).
    fn verdict(
        &self,
        tls: &tokio_rustls::server::TlsStream<impl Io>,
    ) -> Result<ClientIdentity, (String, bool)> {
        let certs = tls
            .get_ref()
            .1
            .peer_certificates()
            .ok_or_else(|| ("no client certificate".to_owned(), false))?;
        let anchors: Vec<_> = self.ca_certs_der.iter().map(Vec::as_slice).collect();
        let id = verify_client_chain_with_trust(certs, &anchors, (self.clock)())
            .map_err(|e| (e.to_string(), false))?;
        match (self.revocation)(&id) {
            CertStatus::Valid => Ok(id),
            s => Err((format!("certificate {s:?}"), s == CertStatus::Unknown)),
        }
    }
}

#[cfg(unix)]
/// Operating-system credentials of a Unix-socket peer (`SO_PEERCRED`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeerCred {
    pub uid: u32,
    pub gid: u32,
    pub pid: Option<i32>,
}

/// Accept a Unix-socket peer. A local socket is not trusted for being local (design §4.3): the
/// caller's `policy` maps the kernel-reported credentials to a [`Peer`] (operator uid, or the
/// node approved for that uid) or returns `None` to reject before any message is read.
#[cfg(unix)]
pub fn accept_unix(
    stream: UnixStream,
    cfg: Config,
    policy: impl FnOnce(&PeerCred) -> Option<Peer>,
) -> Result<Session, LinkError> {
    let c = stream.peer_cred().map_err(io)?;
    let cred = PeerCred {
        uid: c.uid(),
        gid: c.gid(),
        pid: c.pid(),
    };
    let peer = policy(&cred)
        .ok_or_else(|| LinkError::Rejected(format!("uid {} not allowed", cred.uid)))?;
    Ok(Session::from_io(stream, cfg, Some(peer)))
}

/// Exponential backoff with jitter: `delay(n)` is in `[d/2, d]` for `d = min(initial * 2^n, max)`.
#[derive(Debug, Clone, Copy)]
pub struct Backoff {
    pub initial: Duration,
    pub max: Duration,
}

impl Backoff {
    pub fn new(initial: Duration, max: Duration) -> Self {
        Self { initial, max }
    }

    pub fn delay(&self, attempt: u32) -> Duration {
        let d = self
            .initial
            .saturating_mul(1u32 << attempt.min(20))
            .min(self.max);
        let mut r = [0u8; 4];
        let _ = aws_lc_rs::rand::fill(&mut r);
        let frac = f64::from(u32::from_be_bytes(r)) / f64::from(u32::MAX);
        d.mul_f64(0.5 + 0.5 * frac)
    }
}

impl Default for Backoff {
    /// 1 s doubling to 60 s.
    fn default() -> Self {
        Self::new(Duration::from_secs(1), Duration::from_secs(60))
    }
}

/// Client side: dial core over CNSA mTLS + WebSocket and run the hello handshake.
pub struct Dialer {
    pub addr: String,
    pub server_name: String,
    pub tls: Arc<rustls::ClientConfig>,
    pub cfg: Config,
    pub backoff: Backoff,
    /// Wait between attempts after [`LinkError::NotEnrolled`]. Never shorter than its
    /// `initial` (default 60 s doubling to 10 min), so an unpaired node does not hammer core.
    pub not_enrolled_backoff: Backoff,
}

impl Dialer {
    /// `tls` comes from `nova_pki::client_config`.
    pub fn new(
        addr: impl Into<String>,
        server_name: impl Into<String>,
        tls: Arc<rustls::ClientConfig>,
        cfg: Config,
    ) -> Self {
        Self {
            addr: addr.into(),
            server_name: server_name.into(),
            tls,
            cfg,
            backoff: Backoff::default(),
            not_enrolled_backoff: Backoff::new(Duration::from_secs(60), Duration::from_secs(600)),
        }
    }

    /// One attempt: TCP, TLS, WebSocket upgrade, hello, all within `Timeouts::dial`.
    async fn attempt(&self, hello: &Hello) -> Result<(Session, HelloAck), LinkError> {
        timeout(self.cfg.timeouts.dial, async {
            let mut s = self.dial().await?;
            let ack = s.client_hello(hello).await?;
            Ok((s, ack))
        })
        .await
        .map_err(|_| LinkError::Timeout("dial"))?
    }

    async fn dial(&self) -> Result<Session, LinkError> {
        let tcp = TcpStream::connect(&self.addr).await.map_err(io)?;
        let host = self
            .server_name
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .unwrap_or(&self.server_name);
        let name = match host.parse::<std::net::IpAddr>() {
            Ok(ip) => rustls::pki_types::ServerName::IpAddress(ip.into()),
            Err(_) => rustls::pki_types::ServerName::try_from(host.to_owned()).map_err(io)?,
        };
        let tls = TlsConnector::from(self.tls.clone())
            .connect(name, tcp)
            .await
            // An alert here arrives before the server's certificate is verified (an on-path
            // party can forge it): transient, never a refusal.
            .map_err(io)?;
        let uri_host = if host.parse::<std::net::Ipv6Addr>().is_ok() {
            format!("[{host}]")
        } else {
            host.to_owned()
        };
        let port = self
            .addr
            .rsplit_once(':')
            .map(|(_, port)| port)
            .ok_or_else(|| io("missing address port"))?;
        let url = format!("wss://{uri_host}:{port}/");
        let (ws, _) = tokio_tungstenite::client_async_with_config(
            url,
            Box::new(tls) as BoxIo,
            Some(ws_config(&self.cfg)),
        )
        .await
        .map_err(|e| match e {
            WsError::Http(r) if matches!(r.status().as_u16(), 401 | 403) => {
                let why = format!("HTTP {}", r.status());
                if r.headers().get(REASON_HEADER).and_then(|v| v.to_str().ok())
                    == Some(NOT_ENROLLED)
                {
                    LinkError::NotEnrolled(why)
                } else {
                    LinkError::Refused(why)
                }
            }
            WsError::Io(e) => refusal_or_io(e),
            e => io(e),
        })?;
        Ok(Session::ws(ws, self.cfg.clone(), None))
    }

    /// Dial and handshake, retrying with backoff on transient failures (core down or
    /// restarting, I/O errors, timeouts). A refusal is final and returned at once: the server
    /// refused our certificate ([`LinkError::Refused`], which needs operator action), or the
    /// peer refused the hello (version, identity, remote `error`). [`LinkError::NotEnrolled`]
    /// is retried with `not_enrolled_backoff` (at least 60 s by default). `max_attempts = None`
    /// retries non-final failures forever.
    pub async fn connect(
        &self,
        hello: &Hello,
        max_attempts: Option<u32>,
    ) -> Result<(Session, HelloAck), LinkError> {
        let mut attempt = 0u32;
        loop {
            match self.attempt(hello).await {
                Err(e @ (LinkError::Io(_) | LinkError::Closed | LinkError::Timeout(_))) => {
                    attempt += 1;
                    if max_attempts.is_some_and(|m| attempt >= m) {
                        return Err(e);
                    }
                    tokio::time::sleep(self.backoff.delay(attempt - 1)).await;
                }
                Err(e @ LinkError::NotEnrolled(_)) => {
                    attempt += 1;
                    if max_attempts.is_some_and(|m| attempt >= m) {
                        return Err(e);
                    }
                    let b = &self.not_enrolled_backoff;
                    tokio::time::sleep(b.delay(attempt - 1).max(b.initial)).await;
                }
                r => return r,
            }
        }
    }
}

/// A TLS certificate alert read after our handshake completed (so after the server's
/// certificate was verified; TLS 1.3 reports the server's verdict on our certificate on the
/// first read) means the authenticated core refused our certificate: final, not transient.
/// Only call this for errors after the TLS handshake.
fn refusal_or_io(e: std::io::Error) -> LinkError {
    use rustls::AlertDescription as A;
    let alert = e
        .get_ref()
        .and_then(|i| i.downcast_ref::<rustls::Error>())
        .and_then(|r| match r {
            rustls::Error::AlertReceived(a) => Some(*a),
            _ => None,
        });
    match alert {
        Some(
            a @ (A::BadCertificate
            | A::UnsupportedCertificate
            | A::CertificateRevoked
            | A::CertificateExpired
            | A::CertificateUnknown
            | A::UnknownCA
            | A::DecryptError // rustls' alert for a certificate with a bad signature
            | A::AccessDenied
            | A::CertificateRequired),
        ) => LinkError::Refused(format!("TLS alert {a:?}")),
        _ => io(e),
    }
}
