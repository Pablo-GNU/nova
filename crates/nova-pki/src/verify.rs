use rustls_pki_types::{CertificateDer, UnixTime};
use webpki::{aws_lc_rs::ML_DSA_87, EndEntityCert, KeyUsage};
use x509_parser::extensions::GeneralName;

use crate::identity::{validate_id, ID_URI_PREFIX, ROLE_URI_PREFIX};
use crate::key::sha384_hex;
use crate::{Role, VerifyError};

/// The authenticated identity of a client certificate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientIdentity {
    pub id: String,
    pub role: Role,
    /// Lowercase hex serial: look it up with nova-core `Store::cert_status`.
    pub serial: String,
    /// Lowercase hex SHA-384 of the leaf DER.
    pub fingerprint: String,
    /// Lowercase hex SHA-384 of the leaf public-key SubjectPublicKeyInfo.
    pub key_fingerprint: String,
}

/// Verify a presented client chain (leaf first) against the CA certificate `ca_cert_der` at
/// `now` (UTC Unix seconds) and extract its identity.
///
/// Accepts only chains whose every signature is ML-DSA-87, with EKU clientAuth, exactly one
/// `urn:nova:id:<id>` SAN, at most one `urn:nova:role:<node|control>` SAN (absent = node).
///
/// **Revocation is not decided here.** Callers must look the serial up with nova-core
/// `Store::cert_status(&identity.serial)` and fail closed: accept only `CertStatus::Valid`;
/// `Revoked` and `Unknown` are rejections. They must also check that the role equals the one
/// stored for the node (nova-control §4.2).
pub fn verify_client_chain(
    chain: &[CertificateDer<'_>],
    ca_cert_der: &[u8],
    now: i64,
) -> Result<ClientIdentity, VerifyError> {
    verify_client_chain_with_trust(chain, &[ca_cert_der], now)
}

/// Verify a client chain against any of the supplied trust anchors.
pub fn verify_client_chain_with_trust(
    chain: &[CertificateDer<'_>],
    ca_certs_der: &[&[u8]],
    now: i64,
) -> Result<ClientIdentity, VerifyError> {
    let (leaf, intermediates) = chain.split_first().ok_or(VerifyError::Malformed)?;
    if ca_certs_der.is_empty() {
        return Err(VerifyError::Untrusted);
    }
    let certificates: Vec<_> = ca_certs_der.iter().map(|ca| CertificateDer::from(*ca)).collect();
    let anchors: Vec<_> = certificates
        .iter()
        .map(|ca| webpki::anchor_from_trusted_cert(ca).map_err(|_| VerifyError::Malformed))
        .collect::<Result<_, _>>()?;
    let ee = EndEntityCert::try_from(leaf).map_err(|_| VerifyError::Malformed)?;
    let secs = u64::try_from(now).map_err(|_| VerifyError::NotYetValid)?;
    ee.verify_for_usage(
        &[ML_DSA_87],
        &anchors,
        intermediates,
        UnixTime::since_unix_epoch(std::time::Duration::from_secs(secs)),
        KeyUsage::client_auth(),
        None,
        None,
    )
    .map_err(|e| match e {
        webpki::Error::CertExpired { .. } => VerifyError::Expired,
        webpki::Error::CertNotValidYet { .. } => VerifyError::NotYetValid,
        webpki::Error::BadDer | webpki::Error::BadDerTime => VerifyError::Malformed,
        _ => VerifyError::Untrusted,
    })?;

    let (_, x) = x509_parser::parse_x509_certificate(leaf).map_err(|_| VerifyError::Malformed)?;
    if x.public_key().algorithm.algorithm.to_id_string() != "2.16.840.1.101.3.4.3.19" {
        return Err(VerifyError::Untrusted);
    }
    // webpki treats an absent EKU as "any usage"; nova requires clientAuth to be explicit.
    match x.extended_key_usage() {
        Ok(Some(eku)) if eku.value.client_auth => {}
        _ => return Err(VerifyError::Untrusted),
    }
    let ident = |m: &str| VerifyError::Identity(m.to_string());
    let (mut ids, mut roles) = (Vec::new(), Vec::new());
    if let Ok(Some(san)) = x.subject_alternative_name() {
        for g in &san.value.general_names {
            if let GeneralName::URI(u) = g {
                if let Some(id) = u.strip_prefix(ID_URI_PREFIX) {
                    ids.push(id);
                } else if let Some(r) = u.strip_prefix(ROLE_URI_PREFIX) {
                    roles.push(r);
                }
            }
        }
    }
    let [id] = ids[..] else {
        return Err(ident("exactly one urn:nova:id SAN is required"));
    };
    let role = match roles[..] {
        [] => Role::Node,
        [r] => Role::parse(r).ok_or_else(|| ident("unknown role"))?,
        _ => return Err(ident("more than one urn:nova:role SAN")),
    };
    validate_id(id, role).map_err(VerifyError::Identity)?;
    Ok(ClientIdentity {
        id: id.to_string(),
        role,
        serial: x.raw_serial_as_string().replace(':', ""),
        fingerprint: sha384_hex(leaf),
        key_fingerprint: sha384_hex(x.public_key().raw),
    })
}
