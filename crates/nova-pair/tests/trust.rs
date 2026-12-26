use nova_pair::TrustError;
use nova_pki::{Ca, PkiKey};
use std::path::Path;

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64
}

fn key() -> &'static PkiKey {
    static KEY: std::sync::OnceLock<PkiKey> = std::sync::OnceLock::new();
    KEY.get_or_init(|| PkiKey::generate().unwrap())
}

fn trusted_cas(dir: &Path, ca: &[u8], now: i64) -> Vec<Vec<u8>> {
    nova_pair::trusted_cas(dir, key(), ca, now).unwrap()
}

fn accept_trust_offer(dir: &Path, ca: &[u8], next: &[u8], sig: &[u8], now: i64)
    -> Result<String, TrustError> {
    nova_pair::accept_trust_offer(dir, key(), ca, next, sig, now)
}

fn offer(dir: &Path, bound: &Ca, from: &Ca, to: &Ca, time: i64) {
    let signed = from.sign_offer(to.cert_der()).unwrap();
    assert_eq!(
        accept_trust_offer(
            dir, bound.cert_der(), &signed.next_ca, &signed.signature, time,
        ).unwrap(),
        nova_pki::sha384_hex(to.cert_der())
    );
}

#[test]
fn offers_are_authenticated_idempotent_and_bidirectional() {
    let dir = tempfile::tempdir().unwrap();
    let t = now();
    let a = Ca::generate(t - 86400).unwrap();
    let b = Ca::generate_next(t, &a).unwrap();
    let c = Ca::generate_next(t + 86400, &b).unwrap();
    assert_eq!(trusted_cas(dir.path(), a.cert_der(), t), vec![a.cert_der().to_vec()]);
    let mut wrong_signature = a.sign_offer(b.cert_der()).unwrap();
    wrong_signature.signature[0] ^= 1;
    assert!(matches!(
        accept_trust_offer(
            dir.path(), a.cert_der(), &wrong_signature.next_ca, &wrong_signature.signature, t,
        ),
        Err(TrustError::Invalid)
    ));
    let bad = b.sign_offer(c.cert_der()).unwrap();
    assert!(matches!(
        accept_trust_offer(dir.path(), a.cert_der(), &bad.next_ca, &bad.signature, t),
        Err(TrustError::Invalid)
    ));
    assert!(!dir.path().join("trust.json").exists());
    offer(dir.path(), &a, &a, &b, t);
    let before = std::fs::read(dir.path().join("trust.json")).unwrap();
    offer(dir.path(), &a, &a, &b, t);
    assert_eq!(std::fs::read(dir.path().join("trust.json")).unwrap(), before);
    assert_eq!(trusted_cas(dir.path(), b.cert_der(), t), vec![b.cert_der(), a.cert_der()]);
    let later = t + 86400;
    offer(dir.path(), &a, &b, &c, later);
    for bound in [&a, &b, &c] {
        let cas = trusted_cas(dir.path(), bound.cert_der(), later);
        assert_eq!(cas[0], bound.cert_der());
        assert_eq!(cas.len(), 3);
        for ca in [&a, &b, &c] {
            assert!(cas.contains(&ca.cert_der().to_vec()));
        }
    }
    let expired = nova_pki::cert_validity(a.cert_der()).unwrap().1 + 1;
    let cas = trusted_cas(dir.path(), b.cert_der(), expired);
    assert_eq!(cas[0], b.cert_der());
    assert!(cas.contains(&c.cert_der().to_vec()));
    assert!(!cas.contains(&a.cert_der().to_vec()));
}

#[test]
fn expired_non_bound_signer_is_rejected_without_changing_trust() {
    let t = now();
    let expired = Ca::generate(t - 11 * 365 * 86400).unwrap();
    let when = nova_pki::cert_validity(expired.cert_der()).unwrap().1 - 86400;
    let bound = Ca::generate_next(when, &expired).unwrap();
    let next = Ca::generate_next(t, &expired).unwrap();
    let dir = tempfile::tempdir().unwrap();
    offer(dir.path(), &expired, &expired, &bound, when);
    let before = std::fs::read(dir.path().join("trust.json")).unwrap();
    let signed = expired.sign_offer(next.cert_der()).unwrap();
    assert!(matches!(accept_trust_offer(
        dir.path(), bound.cert_der(), &signed.next_ca, &signed.signature, t,
    ), Err(TrustError::Invalid)));
    assert_eq!(std::fs::read(dir.path().join("trust.json")).unwrap(), before);
}

#[test]
fn expired_bound_signer_is_refused_until_clock_corrected() {
    let t = now();
    let bound = Ca::generate(t).unwrap();
    let next = Ca::generate_next(t + 86400, &bound).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let signed = bound.sign_offer(next.cert_der()).unwrap();
    let expired = nova_pki::cert_validity(bound.cert_der()).unwrap().1 + 1;
    assert!(matches!(accept_trust_offer(
        dir.path(), bound.cert_der(), &signed.next_ca, &signed.signature, expired,
    ), Err(TrustError::Invalid)));
    assert!(!dir.path().join("trust.json").exists());
    accept_trust_offer(
        dir.path(), bound.cert_der(), &signed.next_ca, &signed.signature, t + 86400,
    ).unwrap();
    assert_eq!(trusted_cas(dir.path(), bound.cert_der(), t + 86400),
        vec![bound.cert_der().to_vec(), next.cert_der().to_vec()]);
}

#[cfg(unix)]
#[test]
fn failed_write_preserves_previous_trust() {
    use std::os::unix::fs::PermissionsExt;
    if rustix::process::geteuid().is_root() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let t = now();
    let a = Ca::generate(t - 86400).unwrap();
    let b = Ca::generate_next(t, &a).unwrap();
    let c = Ca::generate_next(t + 86400, &b).unwrap();
    offer(dir.path(), &a, &a, &b, t);
    let before = std::fs::read(dir.path().join("trust.json")).unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o500)).unwrap();
    let signed = b.sign_offer(c.cert_der()).unwrap();
    let result = accept_trust_offer(
        dir.path(), a.cert_der(), &signed.next_ca, &signed.signature, t + 86400,
    );
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(matches!(result, Err(TrustError::Storage)));
    assert_eq!(std::fs::read(dir.path().join("trust.json")).unwrap(), before);
}

#[cfg(unix)]
#[test]
fn unreadable_trust_file_is_not_modified() {
    use std::os::unix::fs::PermissionsExt;
    if rustix::process::geteuid().is_root() {
        eprintln!("skipping unreadable trust file test as root");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let t = now();
    let a = Ca::generate(t - 86400).unwrap();
    let b = Ca::generate_next(t, &a).unwrap();
    let c = Ca::generate_next(t + 86400, &b).unwrap();
    offer(dir.path(), &a, &a, &b, t);
    let path = dir.path().join("trust.json");
    let before = std::fs::read(&path).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
    assert_eq!(std::fs::read(&path).unwrap_err().kind(), std::io::ErrorKind::PermissionDenied);
    let signed = b.sign_offer(c.cert_der()).unwrap();
    let result = accept_trust_offer(
        dir.path(), a.cert_der(), &signed.next_ca, &signed.signature, t + 86400,
    );
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert!(matches!(result, Err(TrustError::Storage)));
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

#[test]
fn unsigned_reverse_link_cannot_add_attacker() {
    let dir = tempfile::tempdir().unwrap();
    let t = now();
    let x = Ca::generate(t - 172800).unwrap();
    let a = Ca::generate_next(t - 86400, &x).unwrap();
    let b = Ca::generate_next(t, &a).unwrap();
    let xa = x.sign_offer(a.cert_der()).unwrap();
    let ab = a.sign_offer(b.cert_der()).unwrap();
    let link = |from: &Ca, offer: &nova_pki::TrustOffer| serde_json::json!({
        "from":nova_pair::hex(from.cert_der()), "to":nova_pair::hex(&offer.next_ca),
        "signature":nova_pair::hex(&offer.signature)});
    let path = dir.path().join("trust.json");
    let other = PkiKey::generate().unwrap();
    let other_dir = tempfile::tempdir().unwrap();
    nova_pair::accept_trust_offer(
        other_dir.path(), &other, x.cert_der(), &xa.next_ca, &xa.signature, t,
    ).unwrap();
    nova_pair::accept_trust_offer(
        other_dir.path(), &other, x.cert_der(), &ab.next_ca, &ab.signature, t,
    ).unwrap();
    let wrong_key: serde_json::Value = serde_json::from_slice(
        &std::fs::read(other_dir.path().join("trust.json")).unwrap(),
    ).unwrap();
    offer(dir.path(), &a, &a, &b, t);
    let mut appended: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    appended["links"].as_array_mut().unwrap().push(link(&x, &xa));
    for file in [
        serde_json::json!({"version":1,"links":[link(&x, &xa), link(&a, &ab)]}),
        wrong_key,
        appended,
    ] {
        std::fs::write(&path, serde_json::to_vec(&file).unwrap()).unwrap();
        let cas = trusted_cas(dir.path(), a.cert_der(), t);
        assert!(cas.contains(&b.cert_der().to_vec()));
        assert!(!cas.contains(&x.cert_der().to_vec()));
        offer(dir.path(), &a, &a, &b, t);
        let cas = trusted_cas(dir.path(), b.cert_der(), t);
        assert!(cas.contains(&a.cert_der().to_vec()));
        assert!(!cas.contains(&x.cert_der().to_vec()));
        let stored: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap())
            .unwrap();
        assert!(!stored["seal"].as_str().unwrap().is_empty());
    }
    let unreadable = tempfile::tempdir().unwrap();
    std::fs::create_dir(unreadable.path().join("trust.json")).unwrap();
    assert!(matches!(
        accept_trust_offer(unreadable.path(), a.cert_der(), &ab.next_ca, &ab.signature, t),
        Err(TrustError::Storage)
    ));
}

#[test]
fn damaged_store_recovers_only_after_verified_offer() {
    let dir = tempfile::tempdir().unwrap();
    let t = now();
    let a = Ca::generate(t - 86400).unwrap();
    let b = Ca::generate_next(t, &a).unwrap();
    let signed = a.sign_offer(b.cert_der()).unwrap();
    let mut invalid = signed.signature.clone();
    invalid[0] ^= 1;
    let path = dir.path().join("trust.json");
    for damaged in [
        b"not json".to_vec(),
        br#"{"version":2,"links":[],"seal":""}"#.to_vec(),
        br#"{"version":1,"links":[],"seal":""}"#.to_vec(),
        vec![b' '; 256 * 1024 + 1],
    ] {
        std::fs::write(&path, &damaged).unwrap();
        let trust = nova_pair::trusted_cas(dir.path(), key(), a.cert_der(), t);
        if damaged == br#"{"version":1,"links":[],"seal":""}"# {
            assert_eq!(trust.unwrap(), vec![a.cert_der().to_vec()]);
        } else {
            assert!(trust.is_err());
        }
        assert!(matches!(
            accept_trust_offer(dir.path(), a.cert_der(), &signed.next_ca, &invalid, t),
            Err(TrustError::Invalid)
        ));
        assert_eq!(std::fs::read(&path).unwrap(), damaged);
        accept_trust_offer(dir.path(), a.cert_der(), &signed.next_ca, &signed.signature, t)
            .unwrap();
        assert_eq!(trusted_cas(dir.path(), b.cert_der(), t), vec![b.cert_der(), a.cert_der()]);
    }
}

#[test]
fn damaged_store_logs_once_per_change() {
    const CHILD: &str = "NOVA_TEST_TRUST_DAMAGE_LOG";
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "damaged_store_logs_once_per_change", "--nocapture"])
            .env(CHILD, "1")
            .output().unwrap();
        assert!(output.status.success());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(stderr.matches("trust file damaged:").count(), 3, "{stderr}");
        assert!(!stderr.contains("/tmp/"));
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let ca = Ca::generate(now() - 86400).unwrap();
    let path = dir.path().join("trust.json");
    for value in [b"bad".as_slice(), b"bad", b"bad", b"worse", b"worse"] {
        std::fs::write(&path, value).unwrap();
        let _ = nova_pair::trusted_cas(dir.path(), key(), ca.cert_der(), now());
    }
    let next = Ca::generate_next(now(), &ca).unwrap();
    offer(dir.path(), &ca, &ca, &next, now());
    let _ = nova_pair::trusted_cas(dir.path(), key(), ca.cert_der(), now());
    std::fs::write(&path, b"bad").unwrap();
    let _ = nova_pair::trusted_cas(dir.path(), key(), ca.cert_der(), now());
}

#[cfg(unix)]
#[test]
fn trust_storage_logs_error_kinds_without_paths() {
    if rustix::process::geteuid().is_root() {
        return;
    }
    for (test, expected) in [
        ("unreadable_trust_file_is_not_modified", "PermissionDenied"),
        ("corrupt_or_unrelated_links_do_not_add_trust", "oversized"),
    ] {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test, "--nocapture"])
            .output().unwrap();
        assert!(output.status.success());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(expected), "{stderr}");
        assert!(!stderr.contains("/tmp/"), "{stderr}");
    }
}

#[test]
fn corrupt_or_unrelated_links_do_not_add_trust() {
    let dir = tempfile::tempdir().unwrap();
    let t = now();
    let a = Ca::generate(t - 86400).unwrap();
    let b = Ca::generate_next(t, &a).unwrap();
    let x = Ca::generate(t - 86400).unwrap();
    let y = Ca::generate_next(t, &x).unwrap();
    offer(dir.path(), &a, &a, &b, t);
    let path = dir.path().join("trust.json");
    let original = std::fs::read(&path).unwrap();
    let parsed: serde_json::Value = serde_json::from_slice(&original).unwrap();
    for field in ["from", "to", "signature"] {
        let mut changed = parsed.clone();
        let value = changed["links"][0][field].as_str().unwrap();
        let first = if &value[..1] == "0" { "1" } else { "0" };
        changed["links"][0][field] = format!("{}{}", first, &value[1..]).into();
        std::fs::write(&path, serde_json::to_vec(&changed).unwrap()).unwrap();
        assert_eq!(nova_pair::trusted_cas(dir.path(), key(), a.cert_der(), t).unwrap(),
            vec![a.cert_der().to_vec()]);
    }
    std::fs::write(&path, &original[..original.len() / 2]).unwrap();
    assert!(nova_pair::trusted_cas(dir.path(), key(), a.cert_der(), t).is_err());
    std::fs::write(&path, vec![b' '; 256 * 1024 + 1]).unwrap();
    assert!(matches!(
        nova_pair::trusted_cas(dir.path(), key(), a.cert_der(), t),
        Err(TrustError::Storage)
    ));
    let xy = x.sign_offer(y.cert_der()).unwrap();
    let unrelated = serde_json::json!({"version":1,"links":[{
        "from":nova_pair::hex(x.cert_der()), "to":nova_pair::hex(y.cert_der()),
        "signature":nova_pair::hex(&xy.signature)
    }]});
    std::fs::write(&path, serde_json::to_vec(&unrelated).unwrap()).unwrap();
    assert_eq!(nova_pair::trusted_cas(dir.path(), key(), a.cert_der(), t).unwrap(),
        vec![a.cert_der().to_vec()]);
}
