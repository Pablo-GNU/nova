//! Gate smoke test: CNSA 2.0 mTLS (ML-DSA-87 certificates, pure MLKEM1024, AES-256-GCM-SHA384)
//! over an in-memory pipe, no sockets (odd L16).

use std::sync::Arc;

use nova_pki::{
    client_config, cnsa_provider, server_config, verify_client_chain, Ca, IssuedCert, PkiKey, Role,
};
use rustls::crypto::aws_lc_rs::{self, kx_group};
use rustls::crypto::CryptoProvider;
use rustls::{ClientConfig, ClientConnection, NamedGroup, ServerConnection};
use rustls_pki_types::{CertificateDer, ServerName};

const SERVER_NAME: &str = "server.example.com";

#[derive(Debug)]
struct FixedTime(u64);

impl rustls::time_provider::TimeProvider for FixedTime {
    fn current_time(&self) -> Option<rustls_pki_types::UnixTime> {
        Some(rustls_pki_types::UnixTime::since_unix_epoch(
            std::time::Duration::from_secs(self.0),
        ))
    }
}

#[test]
fn multiple_roots_and_custom_clock_in_handshakes() {
    use nova_pki::{client_config_with, server_config_with};
    let t = now();
    let a = Ca::generate(t).unwrap();
    let b = Ca::generate(t).unwrap();
    let c = Ca::generate(t).unwrap();
    let trust = [a.cert_der(), b.cert_der()];
    let (client_chain, client_key) = client_identity(&a, "node", Role::Node);
    let server_key = PkiKey::generate().unwrap();
    let server = a.issue_server(&[SERVER_NAME.into()], &server_key, t).unwrap();
    assert!(server_config_with(&[], vec![server.der.clone().into()], &server_key, None).is_err());
    assert!(client_config_with(&[], client_chain.clone(), &client_key, None).is_err());
    for (ca, expected) in [(&a, true), (&b, true), (&c, false)] {
        let (chain, key) = client_identity(ca, "node", Role::Node);
        let sc = server_config_with(&trust, vec![server.der.clone().into()], &server_key, None)
            .unwrap();
        let cc = client_config_with(&[a.cert_der()], chain, &key, None).unwrap();
        assert_eq!(connect(Arc::new(cc), Arc::new(sc)).2.is_ok(), expected);
        let cert = ca.issue_server(&[SERVER_NAME.into()], &server_key, t).unwrap();
        let sc = server_config_with(&[a.cert_der()], vec![cert.der.into()], &server_key, None)
            .unwrap();
        let cc = client_config_with(&trust, client_chain.clone(), &client_key, None).unwrap();
        assert_eq!(connect(Arc::new(cc), Arc::new(sc)).2.is_ok(), expected);
    }
    let future = t + 9 * 365 * 86_400;
    let server = a.issue_server(&[SERVER_NAME.into()], &server_key, future).unwrap();
    let client = a
        .issue_client(&client_key.csr_der().unwrap(), "node", Role::Node, future)
        .unwrap();
    let clock: Arc<dyn rustls::time_provider::TimeProvider> = Arc::new(FixedTime(future as u64));
    for (clock, expected) in [(Some(clock), true), (None, false)] {
        let sc = server_config_with(
            &trust,
            vec![server.der.clone().into()],
            &server_key,
            clock.clone(),
        ).unwrap();
        let cc = client_config_with(&trust, vec![client.der.clone().into()], &client_key, clock)
            .unwrap();
        assert_eq!(connect(Arc::new(cc), Arc::new(sc)).2.is_ok(), expected);
    }
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

struct Pki {
    ca: Ca,
    server_chain: Vec<CertificateDer<'static>>,
    server_key: PkiKey,
}

fn pki() -> Pki {
    let ca = Ca::generate(now()).unwrap();
    let server_key = PkiKey::generate().unwrap();
    let srv = ca
        .issue_server(&[SERVER_NAME.to_string()], &server_key, now())
        .unwrap();
    Pki {
        ca,
        server_chain: vec![CertificateDer::from(srv.der)],
        server_key,
    }
}

fn client_identity(ca: &Ca, id: &str, role: Role) -> (Vec<CertificateDer<'static>>, PkiKey) {
    let key = PkiKey::generate().unwrap();
    let cert: IssuedCert = ca
        .issue_client(&key.csr_der().unwrap(), id, role, now())
        .unwrap();
    (vec![CertificateDer::from(cert.der)], key)
}

/// Shuttle bytes between the two ends until both are idle. Returns the first error from either.
fn pump(c: &mut ClientConnection, s: &mut ServerConnection) -> Result<(), String> {
    for _ in 0..100 {
        let mut moved = false;
        let mut buf = Vec::new();
        while c.wants_write() {
            c.write_tls(&mut buf).unwrap();
        }
        if !buf.is_empty() {
            moved = true;
            let mut rd = &buf[..];
            while !rd.is_empty() {
                s.read_tls(&mut rd).unwrap();
                s.process_new_packets()
                    .map_err(|e| format!("server: {e:?}"))?;
            }
        }
        let mut buf = Vec::new();
        while s.wants_write() {
            s.write_tls(&mut buf).unwrap();
        }
        if !buf.is_empty() {
            moved = true;
            let mut rd = &buf[..];
            while !rd.is_empty() {
                c.read_tls(&mut rd).unwrap();
                c.process_new_packets()
                    .map_err(|e| format!("client: {e}"))?;
            }
        }
        if !moved {
            return Ok(());
        }
    }
    Err("handshake did not settle".into())
}

fn connect(
    client: Arc<ClientConfig>,
    server: Arc<rustls::ServerConfig>,
) -> (ClientConnection, ServerConnection, Result<(), String>) {
    let name = ServerName::try_from(SERVER_NAME).unwrap();
    let mut c = ClientConnection::new(client, name).unwrap();
    let mut s = ServerConnection::new(server).unwrap();
    let r = pump(&mut c, &mut s);
    (c, s, r)
}

#[test]
fn mutual_cnsa_handshake_with_identity() {
    let p = pki();
    let (chain, key) = client_identity(&p.ca, "win-desktop/wsl", Role::Node);
    let server = server_config(p.ca.cert_der(), p.server_chain.clone(), &p.server_key).unwrap();
    let client = client_config(p.ca.cert_der(), chain, &key).unwrap();
    let (mut c, mut s, r) = connect(Arc::new(client), Arc::new(server));
    r.unwrap();
    assert!(!c.is_handshaking() && !s.is_handshaking());

    for suite in [c.negotiated_cipher_suite(), s.negotiated_cipher_suite()] {
        assert_eq!(
            suite.unwrap().suite(),
            rustls::CipherSuite::TLS13_AES_256_GCM_SHA384
        );
    }
    assert_eq!(c.protocol_version(), Some(rustls::ProtocolVersion::TLSv1_3));
    assert_eq!(
        c.negotiated_key_exchange_group().unwrap().name(),
        NamedGroup::MLKEM1024
    );
    assert_eq!(
        s.negotiated_key_exchange_group().unwrap().name(),
        NamedGroup::MLKEM1024
    );

    // the server sees who the client is
    let certs = s.peer_certificates().unwrap();
    let id = verify_client_chain(certs, p.ca.cert_der(), now()).unwrap();
    assert_eq!((id.id.as_str(), id.role), ("win-desktop/wsl", Role::Node));

    // application data flows both ways
    use std::io::{Read, Write};
    c.writer().write_all(b"ping").unwrap();
    pump(&mut c, &mut s).unwrap();
    let mut got = [0u8; 4];
    s.reader().read_exact(&mut got).unwrap();
    assert_eq!(&got, b"ping");
}

#[test]
fn control_role_is_visible_to_the_server() {
    let p = pki();
    let (chain, key) = client_identity(&p.ca, "win-desktop-control", Role::Control);
    let server = server_config(p.ca.cert_der(), p.server_chain.clone(), &p.server_key).unwrap();
    let client = client_config(p.ca.cert_der(), chain, &key).unwrap();
    let (_c, s, r) = connect(Arc::new(client), Arc::new(server));
    r.unwrap();
    let id = verify_client_chain(s.peer_certificates().unwrap(), p.ca.cert_der(), now()).unwrap();
    assert_eq!((id.id.as_str(), id.role), ("win-desktop-control", Role::Control));
}

#[test]
fn client_cert_from_another_ca_is_rejected() {
    let p = pki();
    let other = Ca::generate(now()).unwrap();
    let (chain, key) = client_identity(&other, "evil", Role::Node);
    let server = server_config(p.ca.cert_der(), p.server_chain.clone(), &p.server_key).unwrap();
    // the client still trusts the real CA for the server
    let client = client_config(p.ca.cert_der(), chain, &key).unwrap();
    let (_c, s, r) = connect(Arc::new(client), Arc::new(server));
    let err = r.unwrap_err();
    assert!(err.starts_with("server:"), "{err}");
    assert!(s.is_handshaking());
}

#[test]
fn client_without_certificate_is_rejected() {
    let p = pki();
    let server = server_config(p.ca.cert_der(), p.server_chain.clone(), &p.server_key).unwrap();
    let mut roots = rustls::RootCertStore::empty();
    roots
        .add(CertificateDer::from(p.ca.cert_der().to_vec()))
        .unwrap();
    let client = ClientConfig::builder_with_provider(cnsa_provider())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let (_c, s, r) = connect(Arc::new(client), Arc::new(server));
    let err = r.unwrap_err();
    assert!(err.starts_with("server:"), "{err}");
    assert!(err.contains("NoCertificatesPresented"), "{err}");
    assert!(s.is_handshaking());
}

#[test]
fn client_offering_only_x25519_fails() {
    let p = pki();
    let (chain, key) = client_identity(&p.ca, "n", Role::Node);
    let server = server_config(p.ca.cert_der(), p.server_chain.clone(), &p.server_key).unwrap();
    let mut roots = rustls::RootCertStore::empty();
    roots
        .add(CertificateDer::from(p.ca.cert_der().to_vec()))
        .unwrap();
    let provider = CryptoProvider {
        kx_groups: vec![kx_group::X25519],
        ..aws_lc_rs::default_provider()
    };
    let client = ClientConfig::builder_with_provider(Arc::new(provider))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .with_root_certificates(roots)
        .with_client_auth_cert(chain, key.private_key_der())
        .unwrap();
    let (_c, _s, r) = connect(Arc::new(client), Arc::new(server));
    let err = r.unwrap_err();
    assert!(err.starts_with("server:"), "{err}");
}

#[test]
fn provider_is_exactly_cnsa() {
    let p = cnsa_provider();
    assert_eq!(p.cipher_suites.len(), 1);
    assert_eq!(
        p.cipher_suites[0].suite(),
        rustls::CipherSuite::TLS13_AES_256_GCM_SHA384
    );
    assert_eq!(p.kx_groups.len(), 1);
    assert_eq!(p.kx_groups[0].name(), NamedGroup::MLKEM1024);
    assert_eq!(
        p.signature_verification_algorithms.supported_schemes(),
        vec![rustls::SignatureScheme::ML_DSA_87]
    );
}

#[test]
fn server_with_wrong_name_is_rejected_by_client() {
    let p = pki();
    let (chain, key) = client_identity(&p.ca, "n", Role::Node);
    let server = server_config(p.ca.cert_der(), p.server_chain.clone(), &p.server_key).unwrap();
    let client = client_config(p.ca.cert_der(), chain, &key).unwrap();
    let mut c = ClientConnection::new(
        Arc::new(client),
        ServerName::try_from("other.example").unwrap(),
    )
    .unwrap();
    let mut s = ServerConnection::new(Arc::new(server)).unwrap();
    assert!(pump(&mut c, &mut s).unwrap_err().starts_with("client:"));
}

#[test]
fn aes128_only_client_is_rejected() {
    let p = pki();
    let (chain, key) = client_identity(&p.ca, "desk-2", Role::Control);
    let mut provider = (*cnsa_provider()).clone();
    provider.cipher_suites = vec![aws_lc_rs::cipher_suite::TLS13_AES_128_GCM_SHA256];
    let mut roots = rustls::RootCertStore::empty();
    roots.add(p.ca.cert_der().into()).unwrap();
    let client = ClientConfig::builder_with_provider(provider.into())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .with_root_certificates(roots)
        .with_client_auth_cert(chain, key.private_key_der())
        .unwrap();
    let server = server_config(p.ca.cert_der(), p.server_chain, &p.server_key).unwrap();
    let (_, s, result) = connect(client.into(), server.into());
    assert!(result.unwrap_err().starts_with("server:"));
    assert!(s.is_handshaking());
}

#[test]
fn server_certificate_preserves_dns_and_ip_names() {
    use x509_parser::extensions::GeneralName::{DNSName, IPAddress};
    let p = pki();
    let cert =
        p.ca.issue_server(
            &["studio.test".into(), "127.0.0.1".into()],
            &p.server_key,
            now(),
        )
        .unwrap();
    let x = x509_parser::parse_x509_certificate(&cert.der).unwrap().1;
    let eku = x.extended_key_usage().unwrap().unwrap().value;
    assert!(eku.server_auth && !eku.client_auth);
    assert_eq!(
        x.subject_alternative_name()
            .unwrap()
            .unwrap()
            .value
            .general_names,
        vec![DNSName("studio.test"), IPAddress(&[127, 0, 0, 1])]
    );
}
