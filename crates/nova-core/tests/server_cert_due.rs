use nova_core::daemon::init::server_cert_due;
use nova_pki::{Ca, PkiKey};

#[test]
fn renewal_window_and_clock_boundaries() {
    let issued_at = 1_800_000_000;
    let ca = Ca::generate(issued_at).unwrap();
    let key = PkiKey::generate().unwrap();
    let cert = ca.issue_server(&["localhost".into()], &key, issued_at).unwrap();
    assert!(!server_cert_due(&cert.der, cert.not_after - 31 * 86_400));
    assert!(server_cert_due(&cert.der, cert.not_after - 30 * 86_400));
    assert!(server_cert_due(&cert.der, cert.not_after));
    assert!(server_cert_due(&cert.der, cert.not_after + 1));
    assert!(!server_cert_due(&cert.der, cert.not_before - 1));
}
