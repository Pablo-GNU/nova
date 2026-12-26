use nova_pki::{verify_client_chain_with_trust, Ca, PkiKey, Role};
use x509_parser::prelude::FromDer;

#[test]
fn next_ca_has_different_name_and_safe_persistence() {
    let now = 1_800_000_000;
    let dir = tempfile::tempdir().unwrap();
    let current = Ca::generate(now).unwrap();
    current.save(dir.path()).unwrap();
    let next = Ca::generate_next(now + 1, &current).unwrap();
    let old_x = x509_parser::certificate::X509Certificate::from_der(current.cert_der()).unwrap().1;
    let new_x = x509_parser::certificate::X509Certificate::from_der(next.cert_der()).unwrap().1;
    assert_ne!(old_x.subject(), new_x.subject());
    println!("generated CA certificate: {} bytes", next.cert_der().len());
    next.save_next(dir.path()).unwrap();
    assert_eq!(Ca::load_next(dir.path()).unwrap().cert_der(), next.cert_der());
    assert!(Ca::generate_next(now + 2, &current).unwrap().save_next(dir.path()).is_err());
    assert_eq!(Ca::load_next(dir.path()).unwrap().cert_der(), next.cert_der());
    assert_eq!(Ca::load(dir.path()).unwrap().cert_der(), current.cert_der());
}

#[test]
fn next_ca_preserves_incomplete_existing_save() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("next")).unwrap();
    std::fs::write(dir.path().join("next/ca.key"), b"existing").unwrap();
    let current = Ca::generate(1_800_000_000).unwrap();
    let next = Ca::generate_next(1_800_000_001, &current).unwrap();
    assert!(next.save_next(dir.path()).is_err());
    assert_eq!(std::fs::read(dir.path().join("next/ca.key")).unwrap(), b"existing");
    assert_eq!(std::fs::read_dir(dir.path().join("next")).unwrap().count(), 1);
}

fn offer_fixture() -> (Ca, Ca, i64) {
    let now = 1_800_000_000;
    let current = Ca::generate(now).unwrap();
    let next = Ca::generate_next(now + 86_400, &current).unwrap();
    (current, next, now + 86_400)
}

#[test]
fn offer_accepts_valid_successor() {
    let (current, next, now) = offer_fixture();
    let offer = current.sign_offer(next.cert_der()).unwrap();
    assert!(nova_pki::verify_offer(current.cert_der(), &offer, now).is_ok());
}

#[test]
fn offer_rejects_wrong_signer() {
    let (current, next, now) = offer_fixture();
    let other = Ca::generate(now).unwrap();
    let offer = other.sign_offer(next.cert_der()).unwrap();
    assert!(nova_pki::verify_offer(current.cert_der(), &offer, now).is_err());
}

#[test]
fn offer_rejects_altered_certificate() {
    let (current, next, now) = offer_fixture();
    let mut offer = current.sign_offer(next.cert_der()).unwrap();
    let index = offer.next_ca.len() / 2;
    offer.next_ca[index] ^= 1;
    assert!(nova_pki::verify_offer(current.cert_der(), &offer, now).is_err());
}

#[test]
fn offer_rejects_altered_signature() {
    let (current, next, now) = offer_fixture();
    let mut offer = current.sign_offer(next.cert_der()).unwrap();
    offer.signature[0] ^= 1;
    assert!(nova_pki::verify_offer(current.cert_der(), &offer, now).is_err());
}

#[test]
fn offer_rejects_expired() {
    let now = 1_800_000_000;
    let current = Ca::generate(now - 12 * 365 * 86_400).unwrap();
    let next = Ca::generate_next(now - 11 * 365 * 86_400, &current).unwrap();
    let offer = current.sign_offer(next.cert_der()).unwrap();
    assert!(nova_pki::verify_offer(current.cert_der(), &offer, now).is_err());
}

#[test]
fn offer_rejects_expired_current_ca_with_valid_successor() {
    let now = 1_800_000_000;
    let current = Ca::generate(now - 11 * 365 * 86_400).unwrap();
    let next = Ca::generate_next(now, &current).unwrap();
    let offer = current.sign_offer(next.cert_der()).unwrap();
    assert!(nova_pki::verify_offer(current.cert_der(), &offer, now).is_err());
}

fn self_signed_successor(ca: bool, key_cert_sign: bool, now: i64) -> Vec<u8> {
    let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ML_DSA_87).unwrap();
    let mut params = rcgen::CertificateParams::default();
    params.is_ca = if ca {
        rcgen::IsCa::Ca(rcgen::BasicConstraints::Constrained(0))
    } else {
        rcgen::IsCa::ExplicitNoCa
    };
    params.key_usages = if key_cert_sign {
        vec![rcgen::KeyUsagePurpose::KeyCertSign]
    } else {
        vec![rcgen::KeyUsagePurpose::DigitalSignature]
    };
    params.not_before = time::OffsetDateTime::from_unix_timestamp(now - 1).unwrap();
    params.not_after = time::OffsetDateTime::from_unix_timestamp(now + 11 * 365 * 86_400).unwrap();
    params.self_signed(&key).unwrap().der().to_vec()
}

#[test]
fn offer_rejects_self_signed_non_ca() {
    let (current, _, now) = offer_fixture();
    let next = self_signed_successor(false, true, now);
    let offer = current.sign_offer(&next).unwrap();
    assert!(nova_pki::verify_offer(current.cert_der(), &offer, now).is_err());
}

#[test]
fn offer_rejects_ca_without_key_cert_sign() {
    let (current, _, now) = offer_fixture();
    let next = self_signed_successor(true, false, now);
    let offer = current.sign_offer(&next).unwrap();
    assert!(nova_pki::verify_offer(current.cert_der(), &offer, now).is_err());
}

#[test]
fn offer_rejects_no_later_expiry() {
    let (current, _, now) = offer_fixture();
    let next = Ca::generate_next(now - 86_400, &current).unwrap();
    let offer = current.sign_offer(next.cert_der()).unwrap();
    assert!(nova_pki::verify_offer(current.cert_der(), &offer, now).is_err());
}

#[test]
fn offer_rejects_same_ca() {
    let (current, _, now) = offer_fixture();
    let offer = current.sign_offer(current.cert_der()).unwrap();
    assert!(nova_pki::verify_offer(current.cert_der(), &offer, now).is_err());
}

#[test]
fn offer_rejects_leaf() {
    let (current, _, now) = offer_fixture();
    let key = PkiKey::generate().unwrap();
    let leaf = current.issue_server(&["server.test".into()], &key, now).unwrap();
    let offer = current.sign_offer(&leaf.der).unwrap();
    assert!(nova_pki::verify_offer(current.cert_der(), &offer, now).is_err());
}

#[test]
fn offer_rejects_other_algorithm() {
    let (current, _, now) = offer_fixture();
    let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
    let mut params = rcgen::CertificateParams::default();
    params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Constrained(0));
    let cert = params.self_signed(&key).unwrap();
    let offer = current.sign_offer(cert.der()).unwrap();
    assert!(nova_pki::verify_offer(current.cert_der(), &offer, now).is_err());
}

#[test]
fn client_chain_accepts_either_anchor_and_rejects_others() {
    let now = 1_800_000_000;
    let a = Ca::generate(now).unwrap();
    let b = Ca::generate(now).unwrap();
    let c = Ca::generate(now).unwrap();
    let key = PkiKey::generate().unwrap();
    let csr = key.csr_der().unwrap();
    let trust = [a.cert_der(), b.cert_der()];
    for (ca, accepted) in [(&a, true), (&b, true), (&c, false)] {
        let cert = ca.issue_client(&csr, "node", Role::Node, now).unwrap();
        let chain = [cert.der.into()];
        assert_eq!(verify_client_chain_with_trust(&chain, &trust, now).is_ok(), accepted);
        assert!(verify_client_chain_with_trust(&chain, &[], now).is_err());
    }
}
