use std::sync::Arc;

use rustls::client::{KeyShareSelection, KeyShareSelector};
use rustls::crypto::aws_lc_rs::{self, cipher_suite, kx_group};
use rustls::crypto::{CryptoProvider, SupportedKxGroup, WebPkiSupportedAlgorithms};
use rustls::server::WebPkiClientVerifier;
use rustls::{ClientConfig, NamedGroup, RootCertStore, ServerConfig, SignatureScheme};
use rustls_pki_types::CertificateDer;
use webpki::aws_lc_rs::ML_DSA_87;

use crate::{Error, PkiKey};

pub(crate) static ML_DSA_87_ONLY: WebPkiSupportedAlgorithms = WebPkiSupportedAlgorithms {
    all: &[ML_DSA_87],
    mapping: &[(SignatureScheme::ML_DSA_87, &[ML_DSA_87])],
};

/// Sends a key share for MLKEM1024 only (never a classical one, never a hybrid).
#[derive(Debug)]
pub(crate) struct Mlkem1024Only;

impl KeyShareSelector for Mlkem1024Only {
    fn select_key_shares(
        &self,
        _hint: Option<usize>,
        supported: &[&'static dyn SupportedKxGroup],
    ) -> KeyShareSelection {
        let mut sel = KeyShareSelection::new();
        for (i, g) in supported.iter().enumerate() {
            if g.name() == NamedGroup::MLKEM1024 {
                sel.insert(i);
            }
        }
        sel
    }
}

/// The CNSA 2.0 provider: cipher suite `TLS13_AES_256_GCM_SHA384`, key exchange group
/// `MLKEM1024` only (pure, no hybrid, no classical), signature verification `ML_DSA_87` only.
/// With a single TLS 1.3 suite, TLS 1.2 is impossible.
///
/// The ML-KEM and ML-DSA TLS codepoints are still IETF drafts; this is the non-FIPS aws-lc-rs
/// build, not a validated cryptographic module.
pub fn cnsa_provider() -> Arc<CryptoProvider> {
    let base = aws_lc_rs::default_provider();
    Arc::new(CryptoProvider {
        cipher_suites: vec![cipher_suite::TLS13_AES_256_GCM_SHA384],
        kx_groups: vec![kx_group::MLKEM1024],
        signature_verification_algorithms: ML_DSA_87_ONLY,
        secure_random: base.secure_random,
        key_provider: base.key_provider,
    })
}

fn roots(trusted: &[&[u8]]) -> Result<Arc<RootCertStore>, Error> {
    if trusted.is_empty() {
        return Err(Error::Tls("no trusted CA certificates".into()));
    }
    let mut r = RootCertStore::empty();
    for ca in trusted {
        r.add(CertificateDer::from(ca.to_vec()))
            .map_err(|e| Error::Tls(format!("CA certificate rejected: {e}")))?;
    }
    Ok(Arc::new(r))
}

fn tls(e: impl std::fmt::Display) -> Error {
    Error::Tls(e.to_string())
}

/// mTLS server config: TLS 1.3 + CNSA 2.0 only, presents `chain`/`key`, requires a client
/// certificate chaining to `ca_cert_der`. The caller extracts the identity after the handshake
/// with [`crate::verify_client_chain`] on `ServerConnection::peer_certificates()` and then
/// checks revocation (`Store::cert_status`, fail closed).
pub fn server_config(
    ca_cert_der: &[u8],
    chain: Vec<CertificateDer<'static>>,
    key: &PkiKey,
) -> Result<ServerConfig, Error> {
    server_config_with(&[ca_cert_der], chain, key, None)
}

/// Configure a server with several trusted CAs and an optional clock.
pub fn server_config_with(
    trusted: &[&[u8]],
    chain: Vec<CertificateDer<'static>>,
    key: &PkiKey,
    time: Option<Arc<dyn rustls::time_provider::TimeProvider>>,
) -> Result<ServerConfig, Error> {
    let provider = cnsa_provider();
    let verifier = WebPkiClientVerifier::builder_with_provider(roots(trusted)?, provider.clone())
        .build()
        .map_err(tls)?;
    let builder = match time {
        Some(time) => ServerConfig::builder_with_details(provider, time),
        None => ServerConfig::builder_with_provider(provider),
    };
    builder
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(tls)?
        .with_client_cert_verifier(verifier)
        .with_single_cert(chain, key.private_key_der())
        .map_err(tls)
}

/// mTLS client config: trusts only `ca_cert_der`, presents `chain`/`key`, offers a single
/// MLKEM1024 key share.
pub fn client_config(
    ca_cert_der: &[u8],
    chain: Vec<CertificateDer<'static>>,
    key: &PkiKey,
) -> Result<ClientConfig, Error> {
    client_config_with(&[ca_cert_der], chain, key, None)
}

/// Configure a client with several trusted CAs and an optional clock.
pub fn client_config_with(
    trusted: &[&[u8]],
    chain: Vec<CertificateDer<'static>>,
    key: &PkiKey,
    time: Option<Arc<dyn rustls::time_provider::TimeProvider>>,
) -> Result<ClientConfig, Error> {
    let provider = cnsa_provider();
    let builder = match time {
        Some(time) => ClientConfig::builder_with_details(provider, time),
        None => ClientConfig::builder_with_provider(provider),
    };
    let mut cfg = builder
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(tls)?
        .with_root_certificates(roots(trusted)?)
        .with_client_auth_cert(chain, key.private_key_der())
        .map_err(tls)?;
    cfg.kx_selector = &Mlkem1024Only;
    Ok(cfg)
}
