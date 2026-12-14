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
    /// `Ca::save` found `ca.key` or `ca.crt` already in the directory; it never replaces a CA.
    #[error("a CA already exists in {0}; refusing to overwrite it")]
    CaExists(String),
    /// The CA directory holds `ca.key` but no `ca.crt`: a `Ca::save` was interrupted.
    #[error("incomplete CA in {0}: ca.key exists but ca.crt is missing (interrupted save); move {0}/ca.key aside and back up that file, then investigate why the save was interrupted before generating a new CA")]
    IncompleteCa(String),
    /// Issuance at a time outside the CA certificate's validity window.
    #[error("the CA certificate is not valid at the issuance time")]
    CaNotValid,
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
