use aws_lc_rs::digest::{digest, SHA384};
use aws_lc_rs::signature::{UnparsedPublicKey, ML_DSA_87};

use crate::{verify_ca_signature, Ca, Error};

const PURPOSE: &[u8] = b"nova trust offer v1";
const ML_DSA_87_OID: &str = "2.16.840.1.101.3.4.3.19";

/// A successor CA and the current CA's detached authorization.
#[derive(Debug, Clone)]
pub struct TrustOffer {
    pub next_ca: Vec<u8>,
    pub signature: Vec<u8>,
}

fn message(current: &[u8], next: &[u8]) -> Vec<u8> {
    let mut message = Vec::with_capacity(PURPOSE.len() + 48 + next.len());
    message.extend_from_slice(PURPOSE);
    message.extend_from_slice(digest(&SHA384, current).as_ref());
    message.extend_from_slice(next);
    message
}

impl Ca {
    /// Sign a successor offer, binding it to this CA and the protocol purpose.
    pub fn sign_offer(&self, next_ca_der: &[u8]) -> Result<TrustOffer, Error> {
        Ok(TrustOffer {
            next_ca: next_ca_der.to_vec(),
            signature: self.sign_message(&message(self.cert_der(), next_ca_der))?,
        })
    }
}

/// Verify an offer's authorization and the successor's CA profile and validity.
pub fn verify_offer(current_ca_der: &[u8], offer: &TrustOffer, now: i64) -> Result<(), Error> {
    let invalid = || Error::InvalidMaterial("invalid trust offer".into());
    let (rest, current) = x509_parser::parse_x509_certificate(current_ca_der)
        .map_err(|_| invalid())?;
    if !rest.is_empty()
        || current.public_key().algorithm.algorithm.to_id_string() != ML_DSA_87_OID
        || now > current.validity().not_after.timestamp()
    {
        return Err(invalid());
    }
    verify_ca_signature(current_ca_der, &message(current_ca_der, &offer.next_ca), &offer.signature)?;
    let (rest, next) = x509_parser::parse_x509_certificate(&offer.next_ca)
        .map_err(|_| invalid())?;
    if !rest.is_empty()
        || current_ca_der == offer.next_ca
        || next.subject() != next.issuer()
        || next.public_key().algorithm.algorithm.to_id_string() != ML_DSA_87_OID
        || next.signature_algorithm.algorithm.to_id_string() != ML_DSA_87_OID
        || next.tbs_certificate.signature.algorithm.to_id_string() != ML_DSA_87_OID
    {
        return Err(invalid());
    }
    let constraints = next.basic_constraints().map_err(|_| invalid())?.ok_or_else(invalid)?;
    if !constraints.value.ca || constraints.value.path_len_constraint != Some(0) {
        return Err(invalid());
    }
    if next.key_usage().map_err(|_| invalid())?
        .is_some_and(|usage| !usage.value.key_cert_sign())
    {
        return Err(invalid());
    }
    let validity = next.validity();
    if now < validity.not_before.timestamp()
        || now > validity.not_after.timestamp()
        || validity.not_after.timestamp() <= current.validity().not_after.timestamp()
    {
        return Err(invalid());
    }
    UnparsedPublicKey::new(&ML_DSA_87, next.public_key().subject_public_key.data.as_ref())
        .verify(next.tbs_certificate.as_ref(), next.signature_value.data.as_ref())
        .map_err(|_| invalid())?;
    Ok(())
}
