use nova_core::daemon::{init, server_cert::{self, Outcome}};
use nova_pki::{Ca, PkiKey};
use std::{fs, sync::{Arc, Barrier}, thread};

const DAY: i64 = 86_400;
const NOW: i64 = 1_800_000_000;

fn setup() -> (tempfile::TempDir, std::path::PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    init::init(&dir, &["localhost".into(), "127.0.0.1".into()], NOW).unwrap();
    (tmp, dir)
}

#[cfg(unix)]
#[test]
fn load_accepts_regular_symlink_but_rejects_fifo_and_fifo_symlink_promptly() {
    use std::{os::unix::fs::symlink, time::Duration};
    let (_tmp, dir) = setup();
    let path = dir.join("server/server.crt");
    let target = dir.join("server/regular.crt");
    fs::rename(&path, &target).unwrap();
    symlink("regular.crt", &path).unwrap();
    assert!(server_cert::load(&dir).is_ok());
    fs::remove_file(&path).unwrap();
    let fifo = dir.join("server/pipe");
    assert!(std::process::Command::new("mkfifo").arg(&fifo).status().unwrap().success());
    for link in [false, true] {
        if link { symlink("pipe", &path).unwrap(); }
        else { fs::rename(&fifo, &path).unwrap(); }
        let dir = dir.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        thread::spawn(move || { tx.send(server_cert::load(&dir).is_err()).ok(); });
        let result = rx.recv_timeout(Duration::from_secs(2));
        if !link { fs::rename(&path, &fifo).unwrap(); }
        else { fs::remove_file(&path).unwrap(); }
        assert_eq!(result, Ok(true));
    }
}

#[test]
fn manual_reissue_refuses_pending_retirement() {
    let (_tmp, dir) = setup();
    let marker = dir.join("ca/retire.json");
    fs::write(&marker, b"pending").unwrap();
    let before = fs::read(dir.join("server/server.crt")).unwrap();
    let error = match init::reissue_server(&dir, &["localhost".into()], NOW) {
        Ok(_) => panic!("pending retirement was not refused"),
        Err(error) => error,
    };
    assert!(error.to_string().contains("start nova-core once to finish the CA retirement"));
    assert_eq!(fs::read(dir.join("server/server.crt")).unwrap(), before);
    assert_eq!(fs::read(marker).unwrap(), b"pending");
}

#[test]
fn oversized_certificate_is_rejected() {
    let (_tmp, dir) = setup();
    fs::write(dir.join("server/server.crt"), vec![b'x'; 65_537]).unwrap();
    assert!(server_cert::load(&dir).is_err());
}

#[test]
fn outcomes_and_repeated_rotation() {
    let (_tmp, dir) = setup();
    let first = server_cert::load(&dir).unwrap();
    assert!(matches!(server_cert::renew_if_due(&dir, &first, NOW).unwrap(), Outcome::NotDue));
    assert!(matches!(server_cert::renew_if_due(&dir, &first, NOW - 301).unwrap(), Outcome::ClockNotCredible));
    let ca = Ca::load(&dir.join("ca")).unwrap();
    let key = PkiKey::load(&dir.join("server/server.key")).unwrap();
    let mut previous = first;
    for _ in 0..3 {
        let at = previous.not_after - 30 * DAY;
        let old_pem = fs::read(dir.join("server/server.crt")).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let next = loop {
            match server_cert::renew_if_due(&dir, &previous, at) {
                Ok(Outcome::Renewed(next)) => break next,
                Err(init::Error::RenewalBusy) if std::time::Instant::now() < deadline => {
                    thread::sleep(std::time::Duration::from_millis(5));
                }
                result => panic!("expected renewal: {result:?}"),
            }
        };
        assert_eq!(fs::read(dir.join("server/server.crt.auto.bak")).unwrap(), old_pem);
        assert!(next.not_after > previous.not_after);
        assert_eq!(nova_pki::cert_spki_fingerprint(&next.der).unwrap(), nova_pki::cert_spki_fingerprint(&previous.der).unwrap());
        assert_eq!(ca.server_names_verified(&next.der, &key, at, false).unwrap(), vec!["localhost", "127.0.0.1"]);
        assert!(matches!(server_cert::renew_if_due(&dir, &previous, at).unwrap(), Outcome::ChangedOnDisk(_)));
        previous = next;
    }
    server_cert::tls_config(&dir, &previous).unwrap();
}

#[test]
fn successor_switch_preserves_key_names_and_backup() {
    let (_tmp, dir) = setup();
    let ca = Ca::load(&dir.join("ca")).unwrap();
    let next = Ca::generate_next(NOW + 60, &ca).unwrap();
    next.save_next(&dir.join("ca")).unwrap();
    let previous = server_cert::load(&dir).unwrap();
    let original = fs::read(dir.join("server/server.crt")).unwrap();
    assert!(matches!(server_cert::switch_server_cert(&dir, NOW - 301).unwrap(),
        Outcome::ClockNotCredible));
    let switched = match server_cert::switch_server_cert(&dir, NOW).unwrap() {
        Outcome::Renewed(cert) => cert,
        other => panic!("expected switch: {other:?}"),
    };
    let key = PkiKey::load(&dir.join("server/server.key")).unwrap();
    assert_eq!(next.server_names_verified(&switched.der, &key, NOW, false).unwrap(),
        vec!["localhost", "127.0.0.1"]);
    assert_eq!(nova_pki::cert_spki_fingerprint(&previous.der).unwrap(),
        nova_pki::cert_spki_fingerprint(&switched.der).unwrap());
    assert_eq!(fs::read(dir.join("server/server.crt.auto.bak")).unwrap(), original);
    assert!(matches!(server_cert::switch_server_cert(&dir, NOW).unwrap(), Outcome::NotDue));
    assert_eq!(server_cert::load(&dir).unwrap().der, switched.der);
}

#[test]
fn automatic_renewal_keeps_the_successor_issuer() {
    let (_tmp, dir) = setup();
    let ca = Ca::load(&dir.join("ca")).unwrap();
    let next = Ca::generate_next(NOW + 60, &ca).unwrap();
    next.save_next(&dir.join("ca")).unwrap();
    let key = PkiKey::load(&dir.join("server/server.key")).unwrap();
    let issued = next.issue_server(&["localhost".into(), "127.0.0.1".into()], &key, NOW + 60)
        .unwrap();
    let path = dir.join("server/server.crt");
    let pem = pem::encode(&pem::Pem::new("CERTIFICATE", issued.der));
    nova_pki::write_certificate(&path, pem.as_bytes()).unwrap();
    let old = server_cert::load(&dir).unwrap();
    let at = old.not_after - 30 * DAY;
    let renewed = match server_cert::renew_if_due(&dir, &old, at).unwrap() {
        Outcome::Renewed(renewed) => renewed,
        other => panic!("expected successor renewal: {other:?}"),
    };
    assert_eq!(next.server_names_verified(&renewed.der, &key, at, false).unwrap(),
        vec!["localhost", "127.0.0.1"]);
    assert!(ca.server_names_verified(&renewed.der, &key, at, false).is_err());
    assert_eq!(Ca::load(&dir.join("ca")).unwrap().cert_der(), ca.cert_der());
}

#[test]
fn tls_build_failure_after_write_restores_old_leaf() {
    let (_tmp, dir) = setup();
    let old = server_cert::load(&dir).unwrap();
    let before = fs::read(dir.join("server/server.crt")).unwrap();
    let result = server_cert::renew_if_due_with(&dir, &old, old.not_after - 30 * DAY, |next| {
        assert_ne!(next.der, old.der);
        assert_eq!(server_cert::load(&dir).unwrap().der, next.der);
        let other = fs::OpenOptions::new().write(true)
            .open(dir.join("server/renew.lock")).unwrap();
        assert!(other.try_lock().is_err());
        Err(init::Error::Io(std::io::Error::other("injected TLS build failure")))
    });
    assert!(result.is_err());
    assert_eq!(fs::read(dir.join("server/server.crt")).unwrap(), before);
    assert_eq!(server_cert::load(&dir).unwrap().der, old.der);
    assert_eq!(fs::read(dir.join("server/server.crt.auto.bak")).unwrap(), before);
}

#[test]
fn future_clock_renewals_remain_valid_when_clock_is_corrected() {
    use rustls_pki_types::{CertificateDer, UnixTime};
    use std::time::Duration;
    for days in [335, 9 * 365] {
        let (_tmp, dir) = setup();
        let old = server_cert::load(&dir).unwrap();
        let next = match server_cert::renew_if_due(&dir, &old, NOW + days * DAY).unwrap() {
            Outcome::Renewed(next) => next,
            other => panic!("expected renewal, got {other:?}"),
        };
        let (old_start, _) = nova_pki::cert_validity(&old.der).unwrap();
        let (new_start, _) = nova_pki::cert_validity(&next.der).unwrap();
        assert_eq!(new_start, old_start);
        let ca = Ca::load(&dir.join("ca")).unwrap();
        let ca_der = CertificateDer::from(ca.cert_der().to_vec());
        let leaf_der = CertificateDer::from(next.der.clone());
        let leaf = webpki::EndEntityCert::try_from(&leaf_der).unwrap();
        let anchor = webpki::anchor_from_trusted_cert(&ca_der).unwrap();
        leaf.verify_for_usage(
            &[webpki::aws_lc_rs::ML_DSA_87], &[anchor], &[],
            UnixTime::since_unix_epoch(Duration::from_secs(NOW as u64)),
            webpki::KeyUsage::server_auth(), None, None,
        ).unwrap();
        assert!(matches!(server_cert::renew_if_due(&dir, &next, NOW).unwrap(), Outcome::NotDue));
    }
}

#[test]
fn automatic_backup_never_touches_manual_backup() {
    let (_tmp, dir) = setup();
    let old = server_cert::load(&dir).unwrap();
    let manual = dir.join("server/server.crt.bak");
    fs::write(&manual, b"manual backup").unwrap();
    let outcome = server_cert::renew_if_due(&dir, &old, old.not_after - 30 * DAY).unwrap();
    assert!(matches!(outcome, Outcome::Renewed(_)));
    assert_eq!(fs::read(&manual).unwrap(), b"manual backup");
    assert!(dir.join("server/server.crt.auto.bak").exists());
    assert!(init::reissue_server(&dir, &[], old.not_after - 30 * DAY + 1).is_err());
}

#[test]
fn behind_clock_keeps_manually_reissued_certificate() {
    let (_tmp, dir) = setup();
    let old = server_cert::load(&dir).unwrap();
    let now = NOW + 336 * DAY;
    assert!(matches!(server_cert::renew_if_due(&dir, &old, now).unwrap(), Outcome::Renewed(_)));
    init::reissue_server(&dir, &["new.example".into()], now + 1).unwrap();
    let manual = server_cert::load(&dir).unwrap();
    let before = fs::read(dir.join("server/server.crt")).unwrap();
    assert!(matches!(server_cert::renew_if_due(&dir, &manual, now - 1_000).unwrap(),
        Outcome::ClockNotCredible));
    assert_eq!(fs::read(dir.join("server/server.crt")).unwrap(), before);
}

#[test]
fn automatic_renewal_does_not_prevent_later_manual_reissue() {
    let (_tmp, dir) = setup();
    let old = server_cert::load(&dir).unwrap();
    let now = old.not_after - 30 * DAY;
    assert!(matches!(server_cert::renew_if_due(&dir, &old, now).unwrap(), Outcome::Renewed(_)));
    init::reissue_server(&dir, &[], now + 1).unwrap();
    assert!(dir.join("server/server.crt.bak").exists());
    assert!(dir.join("server/server.crt.auto.bak").exists());
}

#[test]
fn expired_leaf_can_renew_and_foreign_leaf_is_rejected() {
    let (_tmp, dir) = setup();
    let old = server_cert::load(&dir).unwrap();
    let at = old.not_after + 1;
    assert!(matches!(server_cert::renew_if_due(&dir, &old, at).unwrap(), Outcome::Renewed(_)));
    let current = server_cert::load(&dir).unwrap();
    let ca = Ca::generate(at).unwrap();
    let key = PkiKey::load(&dir.join("server/server.key")).unwrap();
    let foreign = ca.issue_server(&["localhost".into()], &key, at).unwrap();
    fs::write(dir.join("server/server.crt"), pem::encode(&pem::Pem::new("CERTIFICATE", foreign.der))).unwrap();
    assert!(server_cert::renew_if_due(&dir, &current, at).is_err());
}

#[test]
fn failed_backup_publication_preserves_leaf() {
    let (_tmp, dir) = setup();
    let loaded = server_cert::load(&dir).unwrap();
    let path = dir.join("server/server.crt");
    let before = fs::read(&path).unwrap();
    fs::create_dir(dir.join("server/server.crt.auto.bak")).unwrap();
    assert!(server_cert::renew_if_due(&dir, &loaded, loaded.not_after - 30 * DAY).is_err());
    assert_eq!(fs::read(path).unwrap(), before);
}

#[test]
fn lock_contention_is_retryable_and_healthy_leaf_needs_no_lock() {
    let (_tmp, dir) = setup();
    let loaded = server_cert::load(&dir).unwrap();
    let lock = fs::File::create(dir.join("server/renew.lock")).unwrap();
    lock.lock().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let path = dir.clone();
    let leaf = loaded.clone();
    let worker = thread::spawn(move || {
        let healthy = server_cert::renew_if_due(&path, &leaf, NOW);
        let due = server_cert::renew_if_due(&path, &leaf, leaf.not_after - 30 * DAY);
        tx.send((healthy, due)).unwrap();
    });
    let result = rx.recv_timeout(std::time::Duration::from_secs(2));
    drop(lock);
    worker.join().unwrap();
    let (healthy, due) = result.expect("renewal blocked on lock");
    assert!(matches!(healthy.unwrap(), Outcome::NotDue));
    assert!(matches!(due, Err(init::Error::RenewalBusy)));
    assert_eq!(server_cert::load(&dir).unwrap().der, loaded.der);
}

#[test]
fn simultaneous_calls_do_not_overwrite_each_other() {
    let (_tmp, dir) = setup();
    let loaded = Arc::new(server_cert::load(&dir).unwrap());
    let barrier = Arc::new(Barrier::new(2));
    let mut threads = Vec::new();
    for _ in 0..2 {
        let dir = dir.clone();
        let loaded = loaded.clone();
        let barrier = barrier.clone();
        threads.push(thread::spawn(move || {
            barrier.wait();
            server_cert::renew_if_due(&dir, &loaded, loaded.not_after - 30 * DAY)
        }));
    }
    let outcomes: Vec<_> = threads.into_iter().map(|t| t.join().unwrap()).collect();
    assert_eq!(outcomes.iter().filter(|o| matches!(o, Ok(Outcome::Renewed(_)))).count(), 1);
    assert_eq!(outcomes.iter().filter(|o| matches!(o, Ok(Outcome::ChangedOnDisk(_) | Outcome::NotDue) | Err(init::Error::RenewalBusy))).count(), 1);
}
