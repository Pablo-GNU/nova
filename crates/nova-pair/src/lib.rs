#![forbid(unsafe_code)]
//! nova pairing protocol (design phase-1 §4; nova-control §4). Library only, no CLI.
//!
//! * [`PairingClient`]: client/control side. States Unpaired -> Announcing -> Bound, the
//!   temporary LAN-only pairing listener, bundle validation, Bound store (`0600`), `reset`.
//! * [`connect`]: core side of the wire exchange (pins the listener key, fetches the CSR, sends
//!   the signed bundle). Issuing and recording belong to nova-core (`nova_core::pairing`).
//! * [`Announcer`]: mDNS behind a trait (no multicast in tests).

mod client;
mod core;
mod wire;
mod trust;
pub mod renewal;

pub use crate::core::{connect, dial, Contact, Dialed};
pub use client::{
    Announcement, Announcer, BoundCredentials, ClientInfo, DialCredentials, Listening,
    PairingClient, Peer, RenewalRequest, RenewalToken, Served, State, Status,
};
pub use wire::{hex, is_lan, is_lan_via, unhex, Bundle, Hello, SignedBundle};
pub use trust::{accept_trust_offer, trusted_cas, TrustError};

/// mDNS service type shared by clients and controls (nova-control §4.1).
pub const SERVICE_TYPE: &str = "_nova-client._tcp";

/// Which program pairs (`app` TXT record). Role mapping is fixed: client = node, control = control.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum App {
    Client,
    Control,
}

impl App {
    pub fn as_str(self) -> &'static str {
        match self {
            App::Client => "client",
            App::Control => "control",
        }
    }
    pub fn role(self) -> nova_pki::Role {
        match self {
            App::Client => nova_pki::Role::Node,
            App::Control => nova_pki::Role::Control,
        }
    }
}

/// Pairing errors. `AlreadyBound` is design §4.4: "client already bound to another core".
#[derive(Debug, thiserror::Error)]
pub enum PairError {
    #[error("client already bound to another core")]
    AlreadyBound,
    #[error("pairing peer is not on the LAN")]
    NotLan,
    /// The pairing endpoint could not be reached at all (refused, no route, timeout). A Bound
    /// client closes its listener for good, so this is also what a bound client looks like.
    #[error("pairing endpoint {addr} unreachable: {cause}")]
    Unreachable {
        addr: String,
        #[source]
        cause: std::io::Error,
    },
    #[error("pairing bundle rejected: {0}")]
    BadBundle(String),
    #[error("pairing protocol error: {0}")]
    Protocol(String),
    #[error("pairing peer refused: {0}")]
    Rejected(String),
    #[error("timeout: {0}")]
    Timeout(&'static str),
    #[error("tls: {0}")]
    Tls(String),
    #[error("state: {0}")]
    State(String),
    #[error("trust file damaged")]
    TrustDamaged,
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
}

impl From<nova_pki::Error> for PairError {
    fn from(e: nova_pki::Error) -> Self {
        PairError::Tls(e.to_string())
    }
}

pub(crate) fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}
