use thiserror::Error;

/// Errors from key handling, issuance and TLS configuration.
#[derive(Debug, Error)]
pub enum Error {
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    #[error("certificate generation failed: {0}")]
    Rcgen(String),
    #[error("invalid node id: {0}")]
    InvalidId(String),
    #[error("invalid CSR: {0}")]
    InvalidCsr(String),
    #[error("invalid key or certificate material: {0}")]
    InvalidMaterial(String),
    #[error("TLS configuration failed: {0}")]
    Tls(String),
    #[error("time out of range")]
    Time,
}

impl From<rcgen::Error> for Error {
    fn from(e: rcgen::Error) -> Self {
        Error::Rcgen(e.to_string())
    }
}

/// Why a presented client chain was rejected. Every variant means "do not authenticate".
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum VerifyError {
    #[error("certificate expired")]
    Expired,
    #[error("certificate not yet valid")]
    NotYetValid,
    /// Not issued by the trusted CA, wrong usage, or a signature that is not ML-DSA-87.
    #[error("certificate not trusted")]
    Untrusted,
    #[error("malformed certificate chain")]
    Malformed,
    /// Chain verified but the nova identity SANs are missing or inconsistent.
    #[error("invalid nova identity: {0}")]
    Identity(String),
}
