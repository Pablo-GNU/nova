#![forbid(unsafe_code)]
//! nova connection layer (design phase-1 §6, nova-control §5): one [`Session`] over a
//! WebSocket + CNSA mTLS link, a Unix socket or stdio, with the hello/minor handshake, the
//! fail-closed gate (size limits, `Envelope::refusal()`, role ACL), heartbeat detection and
//! dial/backoff. Pairing, offline bookkeeping and the TTL queue are not here (T4b, T5).

mod link;
mod net;
mod session;

pub use link::{BoxIo, Io};
pub use net::{accept_unix, Acceptor, Backoff, CertStatus, Dialer, PeerCred, Revocation};
pub use session::{Event, HelloPolicy, Negotiated, Session};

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

/// Per-session settings: the `node` written in envelopes this side originates, and limits.
#[derive(Debug, Clone)]
pub struct Config {
    pub node: String,
    pub limits: Limits,
}

impl Config {
    pub fn new(node: impl Into<String>) -> Self {
        Self {
            node: node.into(),
            limits: Limits::default(),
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
    /// Peer refused before any message was processed (certificate, revocation, local policy).
    #[error("peer rejected: {0}")]
    Rejected(String),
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
