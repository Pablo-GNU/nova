#![forbid(unsafe_code)]
//! nova PKI, CNSA 2.0 profile (design phase-1 §4, §5; nova-control §4.3, §15.1 T3; odd L15/L16).
//! Library only: no sockets, no server or client loops (those are T4).
//!
//! * [`Ca`]: the core's self-signed ML-DSA-87 CA, persisted as a certificate file plus a PKCS#8
//!   private key file (mode `0600`).
//! * [`Ca::issue_client`]: client certificates from a client-made CSR, 30 days, random serial,
//!   SAN URIs `urn:nova:id:<id>` / `urn:nova:role:<node|control>`, EKU clientAuth.
//! * [`Ca::issue_server`]: the core's TLS server certificate.
//! * [`verify_client_chain`]: chain check at an injected time plus identity extraction.
//! * [`cnsa_provider`], [`server_config`], [`client_config`]: rustls mTLS, TLS 1.3 only,
//!   `TLS13_AES_256_GCM_SHA384`, pure `MLKEM1024`, signatures ML-DSA-87 only.
//!
//! Revocation is **not** decided here: callers check `Store::cert_status(serial)` from nova-core
//! and fail closed unless `Valid` (this crate does not depend on nova-core).
//!
//! Caveats: ML-KEM/ML-DSA TLS codepoints are IETF drafts, versions are pinned, and the aws-lc-rs
//! build is non-FIPS (not a validated module). All times are UTC Unix seconds.

mod ca;
mod error;
mod identity;
mod key;
mod pairing;
mod tls;
mod trust;
mod verify;

pub use ca::{csr_fingerprint, Ca, IssuedCert, CA_CERT_FILE, CA_KEY_FILE};
pub use error::{Error, VerifyError};
pub use identity::{validate_node_id, Role};
pub use key::{
    replace_certificate_with_backup, rotate_certificate_with_backup, sha384_hex,
    write_certificate, write_secret, PkiKey,
};
pub use pairing::{
    cert_spki_fingerprint, cert_validity, pairing_client_config, pairing_server_config,
    verify_ca_signature,
};
pub use tls::{client_config, client_config_with, cnsa_provider, server_config, server_config_with};
pub use trust::{verify_offer, TrustOffer};
pub use verify::{verify_client_chain, verify_client_chain_with_trust, ClientIdentity};

/// Client certificate lifetime (design §5.2).
pub const CLIENT_CERT_DAYS: i64 = 30;
/// CA lifetime. Design is silent: 10 years; the CA key is rotated by procedure (§5.2).
pub const CA_VALIDITY_DAYS: i64 = 3650;
/// Server certificate lifetime. Design is silent: 1 year.
pub const SERVER_CERT_DAYS: i64 = 365;
/// Issued certificates are valid from `now - 5 min` to tolerate clock skew on a fresh node.
pub const CLOCK_SKEW_SECS: i64 = 300;
