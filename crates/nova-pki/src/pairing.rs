//! Pre-pairing TLS (design §4.2 steps 2, 5) and CA signatures over the pairing bundle.
//!
//! The unpaired client serves a self-signed certificate made from its own key; core pins the
//! key by SHA-384 fingerprint instead of validating a chain (nothing is trusted yet, §4.4).
//! Same CNSA 2.0 suite, group and signature algorithm as the mTLS configs.

use std::sync::Arc;

use aws_lc_rs::signature::{UnparsedPublicKey, ML_DSA_87 as AWS_ML_DSA_87};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{verify_tls13_signature, WebPkiSupportedAlgorithms};
use rustls::{ClientConfig, DigitallySignedStruct, ServerConfig, SignatureScheme};
use rustls_pki_types::{CertificateDer, ServerName, UnixTime};
use x509_parser::prelude::FromDer;

use crate::tls::{cnsa_provider, Mlkem1024Only, ML_DSA_87_ONLY};
use crate::{sha384_hex, Error, PkiKey};

fn spki_of(der: &[u8]) -> Result<(Vec<u8>, Vec<u8>), Error> {
    let (_, c) = x509_parser::certificate::X509Certificate::from_der(der)
        .map_err(|_| Error::InvalidMaterial("not an X.509 certificate".into()))?;
    let spki = &c.tbs_certificate.subject_pki;
    Ok((spki.raw.to_vec(), spki.subject_public_key.data.to_vec()))
}

/// SHA-384 (hex) of a certificate's SubjectPublicKeyInfo: equals [`PkiKey::spki_fingerprint`]
/// of the key that made it.
pub fn cert_spki_fingerprint(cert_der: &[u8]) -> Result<String, Error> {
    Ok(sha384_hex(&spki_of(cert_der)?.0))
}

/// `(not_before, not_after)` of a certificate, UTC Unix seconds (for recording a certificate
/// that was verified with [`crate::verify_client_chain`]).
pub fn cert_validity(cert_der: &[u8]) -> Result<(i64, i64), Error> {
    let (_, c) = x509_parser::certificate::X509Certificate::from_der(cert_der)
        .map_err(|_| Error::InvalidMaterial("not an X.509 certificate".into()))?;
    let v = c.validity();
    Ok((v.not_before.timestamp(), v.not_after.timestamp()))
}

/// Checks `sig` (made with [`crate::Ca::sign`]) over `msg` against the public key inside
/// `ca_cert_der`. This proves the bundle was made by whoever holds that CA key, not who that is.
pub fn verify_ca_signature(ca_cert_der: &[u8], msg: &[u8], sig: &[u8]) -> Result<(), Error> {
    let (_, key) = spki_of(ca_cert_der)?;
    UnparsedPublicKey::new(&AWS_ML_DSA_87, key)
        .verify(msg, sig)
        .map_err(|_| Error::InvalidMaterial("signature does not verify".into()))
}

/// Server config of the temporary pairing listener: TLS 1.3 CNSA 2.0, a self-signed certificate
/// from `key`, no client authentication.
pub fn pairing_server_config(key: &PkiKey) -> Result<ServerConfig, Error> {
    let cert = rcgen::CertificateParams::default().self_signed(&key.kp)?;
    ServerConfig::builder_with_provider(cnsa_provider())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| Error::Tls(e.to_string()))?
        .with_no_client_auth()
        .with_single_cert(vec![cert.der().clone()], key.private_key_der())
        .map_err(|e| Error::Tls(e.to_string()))
}

#[derive(Debug)]
struct PinVerifier(Option<String>);

impl ServerCertVerifier for PinVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let fp =
            cert_spki_fingerprint(end_entity).map_err(|e| rustls::Error::General(e.to_string()))?;
        match &self.0 {
            Some(want) if *want != fp => Err(rustls::Error::General(
                "pairing listener key does not match the approved fingerprint".into(),
            )),
            _ => Ok(ServerCertVerified::assertion()),
        }
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Err(rustls::Error::General("TLS 1.2 is not supported".into()))
    }

    fn verify_tls13_signature(
        &self,
        msg: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        let algs: &WebPkiSupportedAlgorithms = &ML_DSA_87_ONLY;
        verify_tls13_signature(msg, cert, dss, algs)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SignatureScheme::ML_DSA_87]
    }
}

/// Core's side of the pairing TLS: pins the listener key. With `expected` (the approved
/// fingerprint) a different key fails the handshake; with `None` (`nova node add`) any key is
/// accepted and the caller reads it with [`cert_spki_fingerprint`] on the peer certificate.
pub fn pairing_client_config(expected: Option<String>) -> Result<ClientConfig, Error> {
    let mut cfg = ClientConfig::builder_with_provider(cnsa_provider())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| Error::Tls(e.to_string()))?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(PinVerifier(expected)))
        .with_no_client_auth();
    cfg.kx_selector = &Mlkem1024Only;
    Ok(cfg)
}
