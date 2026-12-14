#![forbid(unsafe_code)]
//! nova connection layer (design phase-1 §6, nova-control §5): one [`Session`] over a
//! WebSocket + CNSA mTLS link, a Unix socket or stdio, with the hello/minor handshake, the
//! fail-closed gate (size limits, `Envelope::refusal()`, role ACL), heartbeat detection and
//! dial/backoff. Pairing, offline bookkeeping and the TTL queue are not here (T4b, T5).

mod link;
mod net;
mod session;

pub use link::{BoxIo, Io};
#[cfg(unix)]
pub use net::{accept_unix, PeerCred};
pub use net::{Acceptor, Backoff, CertStatus, Dialer, Revocation};
pub use session::{
    Event, HelloPolicy, Negotiated, Session, MAX_HEARTBEAT_SECS, MIN_HEARTBEAT_SECS,
};

use std::time::Duration;

use nova_proto::{ErrorCode, Role};

/// Receive-side size limits (nova-control §5.1). Envelope and frame sizes are in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub max_envelope_bytes: usize,
    pub max_frame_bytes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_envelope_bytes: 1 << 20,
            max_frame_bytes: nova_proto::DEFAULT_MAX_FRAME_BYTES,
        }
    }
}

/// Maximum JSON nesting depth accepted from a peer (nova-control §5.1).
pub const MAX_JSON_DEPTH: usize = 64;

/// Deadlines that keep a stalled or hostile peer from holding a task forever.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timeouts {
    /// Accepting side: TLS handshake plus WebSocket upgrade (default 10 s).
    pub handshake: Duration,
    /// Waiting for the peer's hello (`serve_hello`) or hello_ack (`client_hello`) (default 10 s).
    pub hello: Duration,
    /// One whole dial attempt: TCP, TLS, WebSocket upgrade and hello (default 30 s).
    pub dial: Duration,
    /// Base of one write's deadline (default 5 s). A gate error reply and a heartbeat get just
    /// this; every `send`/`send_frame` gets it plus `bytes / write_min_bandwidth`
    /// ([`Timeouts::write_deadline`]). On expiry the session is closed with
    /// [`LinkError::Timeout`] instead of blocking heartbeat detection.
    pub write: Duration,
    /// Slowest acceptable link, in bytes per second (default 64 KiB/s), used to extend the write
    /// deadline of a large message so a 1 MiB envelope can cross a slow link. `0` counts as 1.
    pub write_min_bandwidth: u64,
}

impl Timeouts {
    /// Deadline for writing `bytes`: `write + bytes / write_min_bandwidth`.
    pub fn write_deadline(&self, bytes: usize) -> Duration {
        let bw = self.write_min_bandwidth.max(1);
        self.write
            .saturating_add(Duration::from_secs_f64(bytes as f64 / bw as f64))
    }
}

impl Default for Timeouts {
    fn default() -> Self {
        Self {
            handshake: Duration::from_secs(10),
            hello: Duration::from_secs(10),
            dial: Duration::from_secs(30),
            write: Duration::from_secs(5),
            write_min_bandwidth: 64 * 1024,
        }
    }
}

/// Per-session settings: the `node` written in envelopes this side originates, limits and
/// deadlines.
#[derive(Debug, Clone)]
pub struct Config {
    pub node: String,
    pub limits: Limits,
    pub timeouts: Timeouts,
}

impl Config {
    pub fn new(node: impl Into<String>) -> Self {
        Self {
            node: node.into(),
            limits: Limits::default(),
            timeouts: Timeouts::default(),
        }
    }
}

/// The authenticated identity of the remote end. `role` comes from the certificate (TLS) or
/// from the caller's local policy (Unix socket, stdio), never from a message the peer sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Peer {
    pub id: String,
    pub role: Role,
    /// Certificate serial (TLS peers only).
    pub serial: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum LinkError {
    #[error("io: {0}")]
    Io(String),
    #[error("connection closed")]
    Closed,
    #[error("message exceeds the size limit")]
    Oversize,
    #[error("unsupported protocol major {0}")]
    Version(u64),
    /// This side refused the peer before any message was processed (certificate, revocation,
    /// local policy).
    #[error("peer rejected: {0}")]
    Rejected(String),
    /// Dialing side: the server refused our certificate (revoked, failed verification: HTTP 403
    /// on the upgrade, or a TLS certificate alert received after the server's own certificate
    /// was verified). Final: it is never retried and needs operator action (re-issue or
    /// re-pair the certificate); retrying cannot fix it.
    #[error("refused by the server: {0}")]
    Refused(String),
    /// Dialing side: the server does not know this certificate yet (`CertStatus::Unknown`:
    /// HTTP 403 with `x-nova-reason: not-enrolled`), e.g. before pairing completed. Not final:
    /// [`Dialer::connect`] retries it with `Dialer::not_enrolled_backoff` (at least 60 s).
    #[error("certificate not enrolled yet: {0}")]
    NotEnrolled(String),
    /// A deadline from [`Timeouts`] expired (the name says which).
    #[error("timeout: {0}")]
    Timeout(&'static str),
    #[error("handshake failed: {0}")]
    Handshake(String),
    /// The remote end answered the handshake with an `error`.
    #[error("remote error {code:?}: {message}")]
    Remote { code: ErrorCode, message: String },
    /// Role ACL: this side refuses to send the message to this peer.
    #[error("not allowed for this peer role: {0}")]
    AclDenied(String),
    #[error("binary frames need a WebSocket link")]
    BinaryUnsupported,
    #[error("hello not completed")]
    NotReady,
    #[error("encode: {0}")]
    Encode(String),
}
