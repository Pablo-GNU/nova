//! Public-API tests for the CNSA 2.0 PKI: CA, issuance, verification (design phase-1 §4/§5,
//! nova-control §4.3, odd L15/L16).

use nova_pki::{
    verify_client_chain, Ca, Error, IssuedCert, PkiKey, Role, VerifyError, CA_VALIDITY_DAYS,
    CLIENT_CERT_DAYS,
};
use rcgen::{
    BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, KeyPair,
    KeyUsagePurpose, SanType, SignatureAlgorithm, PKCS_ECDSA_P256_SHA256, PKCS_ML_DSA_87,
};
use rustls_pki_types::CertificateDer;
use x509_parser::prelude::*;

const NOW: i64 = 1_800_000_000; // 2027-01-15
const DAY: i64 = 86_400;
const ML_DSA_87_OID: &str = "2.16.840.1.101.3.4.3.19";

fn issue(ca: &Ca, id: &str, role: Role, now: i64) -> (PkiKey, IssuedCert) {
    let key = PkiKey::generate().unwrap();
    let csr = key.csr_der().unwrap();
    let cert = ca.issue_client(&csr, id, role, now).unwrap();
    (key, cert)
}

fn chain(cert: &IssuedCert) -> Vec<CertificateDer<'static>> {
    vec![CertificateDer::from(cert.der.clone())]
}

#[test]
fn ca_is_ml_dsa_87_self_signed_ca() {
    let ca = Ca::generate(NOW).unwrap();
    let der = ca.cert_der().to_vec();
    let (_, x) = X509Certificate::from_der(&der).unwrap();
    assert_eq!(
        x.signature_algorithm.algorithm.to_id_string(),
        ML_DSA_87_OID
    );
    assert!(x.is_ca());
    assert_eq!(x.issuer(), x.subject());
    let v = x.validity();
    assert_eq!(v.not_after.timestamp() - NOW, CA_VALIDITY_DAYS * DAY);
    assert!(v.not_before.timestamp() <= NOW);
}

#[test]
fn ca_round_trip_and_key_file_mode() {
    let dir = tempfile::tempdir().unwrap();
    let ca = Ca::generate(NOW).unwrap();
    ca.save(dir.path()).unwrap();
    let loaded = Ca::load(dir.path()).unwrap();
    assert_eq!(loaded.cert_der(), ca.cert_der());
    // The loaded CA signs certificates that verify against the original certificate.
    let (_, cert) = issue(&loaded, "win-desktop", Role::Node, NOW);
    let id = verify_client_chain(&chain(&cert), ca.cert_der(), NOW).unwrap();
    assert_eq!(id.id, "win-desktop");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dir.path().join("ca.key"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}

#[cfg(unix)]
#[test]
fn saving_over_a_wide_key_file_tightens_the_mode() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("ca.key");
    std::fs::write(&p, b"old").unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o644)).unwrap();
    PkiKey::generate().unwrap().save(&p).unwrap();
    assert_eq!(
        std::fs::metadata(&p).unwrap().permissions().mode() & 0o777,
        0o600
    );
}

#[test]
fn loading_a_missing_or_garbage_ca_fails() {
    let dir = tempfile::tempdir().unwrap();
    assert!(matches!(Ca::load(dir.path()), Err(Error::Io(_))));
    std::fs::write(dir.path().join("ca.crt"), "nope").unwrap();
    std::fs::write(dir.path().join("ca.key"), "nope").unwrap();
    assert!(Ca::load(dir.path()).is_err());
}

#[test]
fn client_key_pem_round_trip_and_file_mode() {
    let dir = tempfile::tempdir().unwrap();
    let key = PkiKey::generate().unwrap();
    let p = dir.path().join("client.key");
    key.save(&p).unwrap();
    let back = PkiKey::load(&p).unwrap();
    assert_eq!(back.spki_fingerprint(), key.spki_fingerprint());
    assert_eq!(key.spki_fingerprint().len(), 96); // SHA-384 hex
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&p).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}

#[test]
fn client_cert_fields() {
    let ca = Ca::generate(NOW).unwrap();
    let (key, cert) = issue(&ca, "win-desktop/wsl", Role::Node, NOW);
    let (_, x) = X509Certificate::from_der(&cert.der).unwrap();
    assert_eq!(
        x.signature_algorithm.algorithm.to_id_string(),
        ML_DSA_87_OID
    );
    assert_eq!(
        x.public_key().algorithm.algorithm.to_id_string(),
        ML_DSA_87_OID
    );
    assert!(!x.is_ca());
    assert_eq!(
        x.validity().not_after.timestamp() - NOW,
        CLIENT_CERT_DAYS * DAY
    );
    assert_eq!(CLIENT_CERT_DAYS, 30);
    let eku = x.extended_key_usage().unwrap().unwrap().value;
    assert!(eku.client_auth && !eku.server_auth);
    let san = x.subject_alternative_name().unwrap().unwrap().value;
    let uris: Vec<&str> = san
        .general_names
        .iter()
        .filter_map(|g| match g {
            GeneralName::URI(u) => Some(*u),
            _ => None,
        })
        .collect();
    assert_eq!(uris, vec!["urn:nova:id:win-desktop/wsl", "urn:nova:role:node"]);
    // The certificate carries the key of the CSR, not a key made by the CA.
    assert_eq!(
        nova_pki::sha384_hex(x.public_key().raw),
        key.spki_fingerprint()
    );
    // Serial: lowercase hex, 20 random bytes, differs per issuance.
    assert_eq!(cert.serial.len(), 40);
    assert!(cert
        .serial
        .chars()
        .all(|c| c.is_ascii_hexdigit() && !c.is_uppercase()));
    assert_eq!(x.raw_serial_as_string().replace(':', ""), cert.serial);
    let (_, cert2) = issue(&ca, "win-desktop/wsl", Role::Node, NOW);
    assert_ne!(cert.serial, cert2.serial);
    assert_eq!(cert.fingerprint, nova_pki::sha384_hex(&cert.der));
    assert_eq!(
        (cert.not_before, cert.not_after),
        (NOW - 300, NOW + 30 * DAY)
    );
}

#[test]
fn control_role_san() {
    let ca = Ca::generate(NOW).unwrap();
    let (_, cert) = issue(&ca, "win-desktop-control", Role::Control, NOW);
    let (_, x) = X509Certificate::from_der(&cert.der).unwrap();
    let san = x.subject_alternative_name().unwrap().unwrap().value;
    assert!(san
        .general_names
        .iter()
        .any(|g| matches!(g, GeneralName::URI("urn:nova:role:control"))));
}

#[test]
fn issuance_rejects_bad_ids_and_bad_csrs() {
    let ca = Ca::generate(NOW).unwrap();
    let key = PkiKey::generate().unwrap();
    let csr = key.csr_der().unwrap();
    let long = "a".repeat(129);
    for bad in [
        "",
        "A",
        "a b",
        "a//b",
        "/a",
        "a/",
        "a\0b",
        "urn:x",
        long.as_str(),
    ] {
        assert!(
            matches!(
                ca.issue_client(&csr, bad, Role::Node, NOW),
                Err(Error::InvalidId(_))
            ),
            "id {bad:?}"
        );
    }
    // controls are never child paths (nova-control §4.1)
    assert!(matches!(
        ca.issue_client(&csr, "a/b", Role::Control, NOW),
        Err(Error::InvalidId(_))
    ));
    // garbage CSR
    assert!(matches!(
        ca.issue_client(b"garbage", "x", Role::Node, NOW),
        Err(Error::InvalidCsr(_))
    ));
    // tampered CSR: flip a byte inside the signed part
    let mut bad = csr.clone();
    let n = bad.len() / 2;
    bad[n] ^= 0xff;
    assert!(matches!(
        ca.issue_client(&bad, "x", Role::Node, NOW),
        Err(Error::InvalidCsr(_))
    ));
    // CSR made with another algorithm
    let ec = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
    let ec_csr = CertificateParams::default().serialize_request(&ec).unwrap();
    assert!(matches!(
        ca.issue_client(ec_csr.der(), "x", Role::Node, NOW),
        Err(Error::InvalidCsr(_))
    ));
}

#[test]
fn verify_accepts_and_extracts_identity() {
    let ca = Ca::generate(NOW).unwrap();
    let (_, cert) = issue(&ca, "win-desktop/wsl", Role::Node, NOW);
    let id = verify_client_chain(&chain(&cert), ca.cert_der(), NOW + DAY).unwrap();
    assert_eq!(id.id, "win-desktop/wsl");
    assert_eq!(id.role, Role::Node);
    assert_eq!(id.serial, cert.serial);
    assert_eq!(id.fingerprint, cert.fingerprint);
    let (_, c) = issue(&ca, "ctl", Role::Control, NOW);
    let id = verify_client_chain(&chain(&c), ca.cert_der(), NOW).unwrap();
    assert_eq!(id.role, Role::Control);
}

#[test]
fn cert_validity_matches_the_issued_window() {
    let ca = Ca::generate(NOW).unwrap();
    let (_, cert) = issue(&ca, "win-desktop", Role::Node, NOW);
    assert_eq!(
        nova_pki::cert_validity(&cert.der).unwrap(),
        (cert.not_before, cert.not_after)
    );
    assert!(nova_pki::cert_validity(b"junk").is_err());
}

#[test]
fn verify_rejects_expired_and_not_yet_valid() {
    let ca = Ca::generate(NOW).unwrap();
    let (_, cert) = issue(&ca, "n", Role::Node, NOW);
    let last = NOW + 30 * DAY;
    assert!(verify_client_chain(&chain(&cert), ca.cert_der(), last).is_ok());
    assert_eq!(
        verify_client_chain(&chain(&cert), ca.cert_der(), last + 1).unwrap_err(),
        VerifyError::Expired
    );
    assert!(verify_client_chain(&chain(&cert), ca.cert_der(), NOW - 300).is_ok());
    assert_eq!(
        verify_client_chain(&chain(&cert), ca.cert_der(), NOW - 301).unwrap_err(),
        VerifyError::NotYetValid
    );
}

#[test]
fn verify_rejects_other_ca_empty_chain_and_garbage() {
    let ca = Ca::generate(NOW).unwrap();
    let other = Ca::generate(NOW).unwrap();
    let (_, cert) = issue(&other, "n", Role::Node, NOW);
    assert_eq!(
        verify_client_chain(&chain(&cert), ca.cert_der(), NOW).unwrap_err(),
        VerifyError::Untrusted
    );
    assert_eq!(
        verify_client_chain(&[], ca.cert_der(), NOW).unwrap_err(),
        VerifyError::Malformed
    );
    let junk = vec![CertificateDer::from(vec![1, 2, 3])];
    assert_eq!(
        verify_client_chain(&junk, ca.cert_der(), NOW).unwrap_err(),
        VerifyError::Malformed
    );
}

#[test]
fn verify_rejects_server_auth_only_cert() {
    let ca = Ca::generate(NOW).unwrap();
    let key = PkiKey::generate().unwrap();
    let srv = ca
        .issue_server(&["server.example.com".to_string()], &key, NOW)
        .unwrap();
    assert_eq!(
        verify_client_chain(&chain(&srv), ca.cert_der(), NOW).unwrap_err(),
        VerifyError::Untrusted
    );
}

/// A CA made outside `Ca`, to craft certificates `Ca::issue_client` would never produce.
struct Rogue {
    cert: rcgen::Certificate,
    params: CertificateParams,
    signer: KeyPair,
}

fn rogue_ca(alg: &'static SignatureAlgorithm) -> Rogue {
    let signer = KeyPair::generate_for(alg).unwrap();
    let mut params = CertificateParams::default();
    params.distinguished_name.push(DnType::CommonName, "rogue");
    params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    params.key_usages = vec![KeyUsagePurpose::KeyCertSign];
    let cert = params.self_signed(&signer).unwrap();
    Rogue {
        cert,
        params,
        signer,
    }
}

fn leaf(
    r: &Rogue,
    alg: &'static SignatureAlgorithm,
    uris: &[&str],
) -> Vec<CertificateDer<'static>> {
    let key = KeyPair::generate_for(alg).unwrap();
    let mut p = CertificateParams::default();
    p.distinguished_name.push(DnType::CommonName, "leaf");
    p.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
    p.subject_alt_names = uris
        .iter()
        .map(|u| SanType::URI((*u).try_into().unwrap()))
        .collect();
    let issuer = rcgen::Issuer::from_params(&r.params, &r.signer);
    let c = p.signed_by(&key, &issuer).unwrap();
    vec![c.der().clone()]
}

#[test]
fn verify_identity_san_rules() {
    let r = rogue_ca(&PKCS_ML_DSA_87);
    let ca = r.cert.der().to_vec();
    let ok = |u: &[&str]| {
        verify_client_chain(&leaf(&r, &PKCS_ML_DSA_87, u), &ca, NOW).map(|i| (i.id, i.role))
    };
    // positive controls; role absent = node
    assert_eq!(ok(&["urn:nova:id:a"]).unwrap(), ("a".into(), Role::Node));
    assert_eq!(
        ok(&["urn:nova:id:a", "urn:nova:role:control"]).unwrap(),
        ("a".into(), Role::Control)
    );
    for (name, uris) in [
        ("no id", vec!["urn:nova:role:node"]),
        ("no san", vec![]),
        ("empty id", vec!["urn:nova:id:"]),
        ("dup id", vec!["urn:nova:id:a", "urn:nova:id:b"]),
        (
            "dup role",
            vec!["urn:nova:id:a", "urn:nova:role:node", "urn:nova:role:node"],
        ),
        (
            "conflicting role",
            vec![
                "urn:nova:id:a",
                "urn:nova:role:node",
                "urn:nova:role:control",
            ],
        ),
        ("unknown role", vec!["urn:nova:id:a", "urn:nova:role:admin"]),
        ("empty role", vec!["urn:nova:id:a", "urn:nova:role:"]),
        ("bad id", vec!["urn:nova:id:A b"]),
        (
            "control child path",
            vec!["urn:nova:id:a/b", "urn:nova:role:control"],
        ),
    ] {
        assert!(
            matches!(ok(&uris), Err(VerifyError::Identity(_))),
            "{name}: {:?}",
            ok(&uris)
        );
    }
}

#[test]
fn verify_rejects_non_ml_dsa_87() {
    // ECDSA CA + ECDSA leaf
    let e = rogue_ca(&PKCS_ECDSA_P256_SHA256);
    let ca = e.cert.der().to_vec();
    let c = leaf(&e, &PKCS_ECDSA_P256_SHA256, &["urn:nova:id:a"]);
    assert_eq!(
        verify_client_chain(&c, &ca, NOW).unwrap_err(),
        VerifyError::Untrusted
    );
    // ML-DSA-87 CA, ECDSA leaf
    let r = rogue_ca(&PKCS_ML_DSA_87);
    let c = leaf(&r, &PKCS_ECDSA_P256_SHA256, &["urn:nova:id:a"]);
    assert_eq!(
        verify_client_chain(&c, r.cert.der(), NOW).unwrap_err(),
        VerifyError::Untrusted
    );
}

// ---- T3 reopen (S5): verifier regression tests (adapted from /tmp/nova-t3-regression) ----

#[test]
fn control_ids_require_lowercase_alphanumeric_or_hyphen() {
    let ca = Ca::generate(NOW).unwrap();
    let csr = PkiKey::generate().unwrap().csr_der().unwrap();
    let r = rogue_ca(&PKCS_ML_DSA_87);
    for id in ["desk.cam", "desk_cam"] {
        assert!(matches!(
            ca.issue_client(&csr, id, Role::Control, NOW),
            Err(Error::InvalidId(_))
        ));
        let uri = format!("urn:nova:id:{id}");
        let c = leaf(&r, &PKCS_ML_DSA_87, &[&uri, "urn:nova:role:control"]);
        assert!(matches!(
            verify_client_chain(&c, r.cert.der(), NOW),
            Err(VerifyError::Identity(_))
        ));
    }
    assert!(ca.issue_client(&csr, "desk-2", Role::Control, NOW).is_ok());
}

#[test]
fn node_ids_keep_dot_and_underscore() {
    let ca = Ca::generate(NOW).unwrap();
    let (_, c) = issue(&ca, "my_host.lan/wsl", Role::Node, NOW);
    let id = verify_client_chain(&chain(&c), ca.cert_der(), NOW).unwrap();
    assert_eq!(id.id, "my_host.lan/wsl");
}

#[test]
fn verify_requires_explicit_client_auth_eku() {
    let r = rogue_ca(&PKCS_ML_DSA_87);
    let mut p = CertificateParams::default();
    p.subject_alt_names = vec![SanType::URI("urn:nova:id:desk".try_into().unwrap())];
    let key = KeyPair::generate_for(&PKCS_ML_DSA_87).unwrap();
    let issuer = rcgen::Issuer::from_params(&r.params, &r.signer);
    let cert = p.signed_by(&key, &issuer).unwrap();
    assert_eq!(
        verify_client_chain(&[cert.der().clone()], r.cert.der(), NOW),
        Err(VerifyError::Untrusted)
    );
}

#[test]
fn csr_subject_and_role_do_not_override_approval() {
    let ca = Ca::generate(NOW).unwrap();
    let key = KeyPair::generate_for(&PKCS_ML_DSA_87).unwrap();
    let mut p = CertificateParams::default();
    p.distinguished_name.push(DnType::CommonName, "wrong");
    p.subject_alt_names = vec![SanType::URI("urn:nova:role:control".try_into().unwrap())];
    let csr = p.serialize_request(&key).unwrap();
    let c = ca.issue_client(csr.der(), "desk", Role::Node, NOW).unwrap();
    let x = X509Certificate::from_der(&c.der).unwrap().1;
    assert!(!x.subject().to_string().contains("wrong"));
    assert_eq!(
        nova_pki::csr_fingerprint(csr.der()).unwrap(),
        nova_pki::sha384_hex(x.public_key().raw)
    );
    let i = verify_client_chain(&chain(&c), ca.cert_der(), NOW).unwrap();
    assert_eq!((i.id.as_str(), i.role), ("desk", Role::Node));
    let mut bad = csr.der().to_vec();
    *bad.last_mut().unwrap() ^= 1;
    assert!(nova_pki::csr_fingerprint(&bad).is_err());
}

// ---- T3 reopen: Ca::save / write_secret ----

#[test]
fn ca_save_refuses_to_overwrite_an_existing_ca() {
    let dir = tempfile::tempdir().unwrap();
    let first = Ca::generate(NOW).unwrap();
    first.save(dir.path()).unwrap();
    let key_before = std::fs::read(dir.path().join("ca.key")).unwrap();
    let crt_before = std::fs::read(dir.path().join("ca.crt")).unwrap();
    let second = Ca::generate(NOW).unwrap();
    assert!(matches!(second.save(dir.path()), Err(Error::CaExists(_))));
    assert_eq!(
        std::fs::read(dir.path().join("ca.key")).unwrap(),
        key_before
    );
    assert_eq!(
        std::fs::read(dir.path().join("ca.crt")).unwrap(),
        crt_before
    );
    assert_eq!(Ca::load(dir.path()).unwrap().cert_der(), first.cert_der());
}

#[test]
fn ca_save_refuses_when_only_one_file_exists_and_leaves_it_alone() {
    for existing in ["ca.key", "ca.crt"] {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(existing), b"old").unwrap();
        let r = Ca::generate(NOW).unwrap().save(dir.path());
        // A lone key is an interrupted save (own error); a lone certificate is "exists".
        if existing == "ca.key" {
            assert!(matches!(r, Err(Error::IncompleteCa(_))), "{r:?}");
        } else {
            assert!(matches!(r, Err(Error::CaExists(_))), "{r:?}");
        }
        assert_eq!(std::fs::read(dir.path().join(existing)).unwrap(), b"old");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}

#[test]
fn ca_save_leaves_no_temp_files() {
    let dir = tempfile::tempdir().unwrap();
    Ca::generate(NOW).unwrap().save(dir.path()).unwrap();
    let mut names: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    assert_eq!(names, ["ca.crt", "ca.key"]);
}

#[cfg(unix)]
#[test]
fn key_save_does_not_follow_a_symlink_at_the_target() {
    let dir = tempfile::tempdir().unwrap();
    let victim = dir.path().join("victim");
    std::fs::write(&victim, b"precious").unwrap();
    let target = dir.path().join("client.key");
    std::os::unix::fs::symlink(&victim, &target).unwrap();
    PkiKey::generate().unwrap().save(&target).unwrap();
    assert_eq!(std::fs::read(&victim).unwrap(), b"precious");
    assert!(!std::fs::symlink_metadata(&target)
        .unwrap()
        .file_type()
        .is_symlink());
    assert!(PkiKey::load(&target).is_ok());
}

#[test]
fn key_save_leaves_no_temp_files() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("client.key");
    PkiKey::generate().unwrap().save(&p).unwrap();
    PkiKey::generate().unwrap().save(&p).unwrap();
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
}

// ---- T3 reopen: CA validity window ----

#[test]
fn issuance_fails_outside_the_ca_window() {
    let ca = Ca::generate(NOW).unwrap();
    let csr = PkiKey::generate().unwrap().csr_der().unwrap();
    let last = NOW + CA_VALIDITY_DAYS * DAY;
    for t in [NOW - 301, last + 1] {
        assert!(
            matches!(
                ca.issue_client(&csr, "n", Role::Node, t),
                Err(Error::CaNotValid)
            ),
            "client at {t}"
        );
        let k = PkiKey::generate().unwrap();
        assert!(
            matches!(
                ca.issue_server(&["a.test".into()], &k, t),
                Err(Error::CaNotValid)
            ),
            "server at {t}"
        );
    }
    assert!(ca.issue_client(&csr, "n", Role::Node, NOW - 300).is_ok());
    assert!(ca.issue_client(&csr, "n", Role::Node, last).is_ok());
}

#[test]
fn leaf_not_after_is_clamped_to_the_ca_not_after() {
    let ca = Ca::generate(NOW).unwrap();
    let ca_na = NOW + CA_VALIDITY_DAYS * DAY;
    let now = ca_na - 10 * DAY;
    let (_, c) = issue(&ca, "n", Role::Node, now);
    assert_eq!(c.not_after, ca_na);
    assert_eq!(c.not_before, now - 300);
    let x = X509Certificate::from_der(&c.der).unwrap().1;
    assert_eq!(x.validity().not_after.timestamp(), ca_na);
    assert!(verify_client_chain(&chain(&c), ca.cert_der(), ca_na).is_ok());
    // far enough from expiry: not clamped
    let (_, c) = issue(&ca, "n", Role::Node, ca_na - 40 * DAY);
    assert_eq!(c.not_after, ca_na - 10 * DAY);
}

// ---- T3 reopen: csr_fingerprint and Ca::load ----

#[test]
fn csr_fingerprint_equals_signer_spki_fingerprint() {
    let key = PkiKey::generate().unwrap();
    assert_eq!(
        nova_pki::csr_fingerprint(&key.csr_der().unwrap()).unwrap(),
        key.spki_fingerprint()
    );
}

#[test]
fn csr_fingerprint_rejects_tampered_and_non_ml_dsa_csrs() {
    let key = PkiKey::generate().unwrap();
    let csr = key.csr_der().unwrap();
    let mut bad = csr.clone();
    let n = bad.len() / 2;
    bad[n] ^= 0xff;
    assert!(matches!(
        nova_pki::csr_fingerprint(&bad),
        Err(Error::InvalidCsr(_))
    ));
    assert!(matches!(
        nova_pki::csr_fingerprint(b"garbage"),
        Err(Error::InvalidCsr(_))
    ));
    let ec = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
    let ec_csr = CertificateParams::default().serialize_request(&ec).unwrap();
    assert!(matches!(
        nova_pki::csr_fingerprint(ec_csr.der()),
        Err(Error::InvalidCsr(_))
    ));
}

#[test]
fn ca_load_rejects_key_and_cert_from_different_cas() {
    let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    Ca::generate(NOW).unwrap().save(a.path()).unwrap();
    Ca::generate(NOW).unwrap().save(b.path()).unwrap();
    std::fs::copy(b.path().join("ca.crt"), a.path().join("ca.crt")).unwrap();
    assert!(matches!(Ca::load(a.path()), Err(Error::InvalidMaterial(_))));
}

#[test]
fn ca_load_rejects_a_non_ca_certificate_for_the_same_key() {
    let dir = tempfile::tempdir().unwrap();
    let ca = Ca::generate(NOW).unwrap();
    let key = PkiKey::generate().unwrap();
    let srv = ca.issue_server(&["a.test".into()], &key, NOW).unwrap();
    key.save(&dir.path().join("ca.key")).unwrap();
    std::fs::write(
        dir.path().join("ca.crt"),
        ::pem::encode(&::pem::Pem::new("CERTIFICATE", srv.der)),
    )
    .unwrap();
    match Ca::load(dir.path()) {
        Err(Error::InvalidMaterial(m)) => assert!(m.contains("not a CA certificate"), "{m}"),
        other => panic!("{:?}", other.map(|_| ())),
    }
}

#[test]
fn both_leaf_types_clamp_to_both_ca_boundaries() {
    let ca = Ca::generate(NOW).unwrap();
    let key = PkiKey::generate().unwrap();
    let csr = key.csr_der().unwrap();
    let first = NOW - 300;
    let last = NOW + 3650 * DAY;

    for t in [first, first + 1, last - 1, last] {
        for (c, days) in [
            (
                ca.issue_server(&["desk.test".into()], &key, t).unwrap(),
                365,
            ),
            (ca.issue_client(&csr, "desk", Role::Control, t).unwrap(), 30),
            (ca.issue_client(&csr, "desk", Role::Node, t).unwrap(), 30),
        ] {
            let x = X509Certificate::from_der(&c.der).unwrap().1;
            let expected = ((t - 300).max(first), (t + days * DAY).min(last));
            assert_eq!((c.not_before, c.not_after), expected);
            assert_eq!(
                (
                    x.validity().not_before.timestamp(),
                    x.validity().not_after.timestamp()
                ),
                expected
            );
        }
    }
}

#[test]
fn lone_key_file_is_an_incomplete_ca_for_load_and_save() {
    let dir = tempfile::tempdir().unwrap();
    let ca = Ca::generate(NOW).unwrap();
    ca.save(dir.path()).unwrap();
    std::fs::remove_file(dir.path().join("ca.crt")).unwrap();
    for e in [
        Ca::load(dir.path()).unwrap_err(),
        ca.save(dir.path()).unwrap_err(),
    ] {
        assert!(matches!(e, Error::IncompleteCa(_)), "{e:?}");
        let msg = e.to_string();
        assert!(msg.contains("ca.key"), "{msg}");
        assert!(
            msg.contains("move") && msg.contains("back up") && msg.contains("investigate"),
            "{msg}"
        );
        assert!(!msg.contains("remove") && !msg.contains("delete"), "{msg}");
        assert!(msg.contains(&dir.path().display().to_string()), "{msg}");
    }
    assert!(dir.path().join("ca.key").exists());
    // Following the advice (move the key away) recovers.
    std::fs::rename(dir.path().join("ca.key"), dir.path().join("ca.key.bak")).unwrap();
    ca.save(dir.path()).unwrap();
    Ca::load(dir.path()).unwrap();
}

#[test]
fn ca_signature_verifies_only_for_the_signed_message_and_ca() {
    let ca = Ca::generate(1_700_000_000).unwrap();
    let sig = ca.sign_message(b"bundle").unwrap();
    assert!(nova_pki::verify_ca_signature(ca.cert_der(), b"bundle", &sig).is_ok());
    assert!(nova_pki::verify_ca_signature(ca.cert_der(), b"bundlE", &sig).is_err());
    let other = Ca::generate(1_700_000_000).unwrap();
    assert!(nova_pki::verify_ca_signature(other.cert_der(), b"bundle", &sig).is_err());
}
