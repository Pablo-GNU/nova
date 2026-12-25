use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use nova_pair::hex;
use nova_pki::{Ca, PkiKey, Role};
use rcgen::{BasicConstraints, CertificateParams, CustomExtension, ExtendedKeyUsagePurpose, IsCa, Issuer,
    KeyPair, KeyUsagePurpose, SanType, PKCS_ECDSA_P256_SHA256, PKCS_ML_DSA_87};
use rustls::client::danger::ServerCertVerifier;
use rustls_pki_types::{CertificateDer, ServerName, UnixTime};
use time::OffsetDateTime;

fn reference(cert: &[u8], ca: &[u8], host: &str, now: i64) -> bool {
    let mut roots = rustls::RootCertStore::empty();
    if roots.add(CertificateDer::from(ca.to_vec())).is_err() {
        return false;
    }
    let verifier = rustls::client::WebPkiServerVerifier::builder_with_provider(
        Arc::new(roots), nova_pki::cnsa_provider()).build().unwrap();
    let Ok(name) = ServerName::try_from(host.to_string()) else { return false };
    let Ok(seconds) = u64::try_from(now) else { return false };
    verifier.verify_server_cert(&CertificateDer::from(cert), &[], &name, &[],
        UnixTime::since_unix_epoch(Duration::from_secs(seconds))).is_ok()
}

fn emit(name: &str, code: i32, host: &str, now: i64, cert: &[u8], ca: &[u8], strict: bool) {
    let accepted = reference(cert, ca, host, now);
    if strict {
        assert!(accepted && code < 0, "{name}: expected stricter C rejection");
    } else {
        assert_eq!(accepted, code == 0, "{name}");
    }
    println!("{name}|{code}|{}|{}|{now}|{}|{}", u8::from(accepted),
        if host.is_empty() { "-" } else { host }, hex(cert), hex(ca));
}

fn custom(now: i64, key: &PkiKey, pinned: &[u8]) -> Result<(), Box<dyn std::error::Error>> {
    let ca_key = KeyPair::generate_for(&PKCS_ML_DSA_87)?;
    let leaf_key = KeyPair::from_pem_and_sign_algo(&key.to_pem(), &PKCS_ML_DSA_87)?;
    let mut params = CertificateParams::default();
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    params.key_usages = vec![KeyUsagePurpose::KeyCertSign];
    params.not_before = OffsetDateTime::from_unix_timestamp(now - 3600)?;
    params.not_after = OffsetDateTime::from_unix_timestamp(now + 86400)?;
    let ca_cert = params.self_signed(&ca_key)?;
    let issuer = Issuer::from_params(&params, &ca_key);
    for (name, code) in [("dns_ip_text", -8), ("no_eku", -10), ("client_eku", -10),
        ("wildcard", -8), ("other_ca", -5), ("other_key_type", -9),
        ("bad_dns", -8), ("numeric_dns", -8), ("trailing_dot", -8),
        ("embedded_nul", -8), ("nul_plus_good", -8), ("pre_epoch_leaf", -1),
        ("critical_leaf", -1), ("noncritical_leaf", 0)] {
        let mut p = CertificateParams::default();
        p.not_before = OffsetDateTime::from_unix_timestamp(
            if name == "pre_epoch_leaf" { -1 } else { now - 3600 })?;
        p.not_after = OffsetDateTime::from_unix_timestamp(now + 3600)?;
        let (san, host) = match name {
            "dns_ip_text" => ("127.0.0.1", "127.0.0.1"),
            "wildcard" => ("*.example.com", "node.example.com"),
            "bad_dns" => ("bad:name", "bad:name"),
            "numeric_dns" => ("01.2.3.4", "01.2.3.4"),
            "trailing_dot" => ("node.example.com", "node.example.com."),
            "embedded_nul" | "nul_plus_good" =>
                ("node.example.com\0.evil", "node.example.com"),
            _ => ("node.example.com", "node.example.com"),
        };
        p.subject_alt_names = vec![SanType::DnsName(san.try_into()?)];
        if name == "nul_plus_good" {
            p.subject_alt_names.push(SanType::DnsName("node.example.com".try_into()?));
        }
        if name == "critical_leaf" || name == "noncritical_leaf" {
            let mut ext = CustomExtension::from_oid_content(&[1, 3, 6, 1, 4, 1, 55555, 42],
                vec![0x05, 0x00]);
            ext.set_criticality(name == "critical_leaf");
            p.custom_extensions.push(ext);
        }
        if name == "client_eku" {
            p.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
        } else if name != "no_eku" {
            p.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        }
        let classical = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)?;
        let public_key = if name == "other_key_type" { &classical } else { &leaf_key };
        let cert = p.signed_by(public_key, &issuer)?;
        let trust = if name == "other_ca" { pinned } else { ca_cert.der().as_ref() };
        let strict = name == "no_eku" || name == "wildcard" || name == "other_key_type" ||
            name == "trailing_dot" || name == "nul_plus_good";
        emit(name, code, host, now, cert.der(), trust, strict);
    }
    for (name, code, before, after, strict) in [
        ("expired_anchor", -6, now - 7200, now - 3600, true),
        ("future_anchor", -7, now + 3600, now + 7200, true),
        ("pre_epoch_anchor", -1, -1, now + 3600, true),
        ("anchor_at_before", 0, now, now + 3600, false),
        ("anchor_at_after", 0, now - 3600, now, false),
    ] {
        let mut anchor_params = CertificateParams::default();
        anchor_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        anchor_params.key_usages = vec![KeyUsagePurpose::KeyCertSign];
        anchor_params.not_before = OffsetDateTime::from_unix_timestamp(before)?;
        anchor_params.not_after = OffsetDateTime::from_unix_timestamp(after)?;
        let anchor = anchor_params.self_signed(&ca_key)?;
        let anchor_issuer = Issuer::from_params(&anchor_params, &ca_key);
        let mut p = CertificateParams::default();
        p.subject_alt_names = vec![SanType::DnsName("node.example.com".try_into()?)];
        p.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        p.not_before = OffsetDateTime::from_unix_timestamp(now - 3600)?;
        p.not_after = OffsetDateTime::from_unix_timestamp(now + 3600)?;
        let leaf = p.signed_by(&leaf_key, &anchor_issuer)?;
        emit(name, code, "node.example.com", now, leaf.der(), anchor.der(), strict);
    }
    let mut critical_params = CertificateParams::default();
    critical_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    critical_params.key_usages = vec![KeyUsagePurpose::KeyCertSign];
    critical_params.not_before = OffsetDateTime::from_unix_timestamp(now - 3600)?;
    critical_params.not_after = OffsetDateTime::from_unix_timestamp(now + 3600)?;
    let mut ext = CustomExtension::from_oid_content(&[1, 3, 6, 1, 4, 1, 55555, 42],
        vec![0x05, 0x00]);
    ext.set_criticality(true);
    critical_params.custom_extensions.push(ext);
    let critical_anchor = critical_params.self_signed(&ca_key)?;
    let critical_issuer = Issuer::from_params(&critical_params, &ca_key);
    let mut critical_leaf = CertificateParams::default();
    critical_leaf.subject_alt_names = vec![SanType::DnsName("node.example.com".try_into()?)];
    critical_leaf.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    critical_leaf.not_before = OffsetDateTime::from_unix_timestamp(now - 3600)?;
    critical_leaf.not_after = OffsetDateTime::from_unix_timestamp(now + 3600)?;
    let critical_leaf = critical_leaf.signed_by(&leaf_key, &critical_issuer)?;
    emit("critical_anchor", -1, "node.example.com", now, critical_leaf.der(),
        critical_anchor.der(), true);
    let mut nonca_params = CertificateParams::default();
    nonca_params.not_before = OffsetDateTime::from_unix_timestamp(now - 3600)?;
    nonca_params.not_after = OffsetDateTime::from_unix_timestamp(now + 3600)?;
    let nonca = nonca_params.self_signed(&ca_key)?;
    let nonca_issuer = Issuer::from_params(&nonca_params, &ca_key);
    let mut p = CertificateParams::default();
    p.subject_alt_names = vec![SanType::DnsName("node.example.com".try_into()?)];
    p.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    p.not_before = OffsetDateTime::from_unix_timestamp(now - 3600)?;
    p.not_after = OffsetDateTime::from_unix_timestamp(now + 3600)?;
    let nonca_leaf = p.signed_by(&leaf_key, &nonca_issuer)?;
    emit("nonca_anchor", -5, "node.example.com", now, nonca_leaf.der(), nonca.der(), true);
    let mut intermediate_params = CertificateParams::default();
    intermediate_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    intermediate_params.key_usages = vec![KeyUsagePurpose::KeyCertSign];
    intermediate_params.distinguished_name.push(rcgen::DnType::CommonName, "intermediate");
    intermediate_params.not_before = OffsetDateTime::from_unix_timestamp(now - 3600)?;
    intermediate_params.not_after = OffsetDateTime::from_unix_timestamp(now + 3600)?;
    let intermediate_key = KeyPair::generate_for(&PKCS_ML_DSA_87)?;
    let intermediate = intermediate_params.signed_by(&intermediate_key, &issuer)?;
    let intermediate_issuer = Issuer::from_params(&intermediate_params, &intermediate_key);
    let mut leaf_params = CertificateParams::default();
    leaf_params.subject_alt_names = vec![SanType::DnsName("node.example.com".try_into()?)];
    leaf_params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    leaf_params.not_before = OffsetDateTime::from_unix_timestamp(now - 3600)?;
    leaf_params.not_after = OffsetDateTime::from_unix_timestamp(now + 3600)?;
    let leaf = leaf_params.signed_by(&leaf_key, &intermediate_issuer)?;
    emit("intermediate_anchor", -5, "node.example.com", now, leaf.der(), intermediate.der(), true);
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() as i64;
    let ca = Ca::generate(now)?;
    let other = Ca::generate(now)?;
    let key = PkiKey::generate()?;
    let cert = ca.issue_server(&["127.0.0.1".into(), "::1".into(),
        "node.example.com".into()], &key, now)?;
    let ca_der = ca.cert_der();
    for (name, code, host, at) in [
        ("ipv4", 0, "127.0.0.1", now), ("ipv6", 0, "::1", now),
        ("dns", 0, "node.example.com", now), ("dns_case", 0, "NODE.Example.COM", now),
        ("wrong_ip", -8, "127.0.0.2", now), ("wrong_dns", -8, "wrong.example.com", now),
        ("before", -7, "127.0.0.1", cert.not_before - 1),
        ("at_before", 0, "127.0.0.1", cert.not_before),
        ("at_after", 0, "127.0.0.1", cert.not_after),
        ("after", -6, "127.0.0.1", cert.not_after + 1),
        ("empty_host", -8, "", now),
    ] {
        emit(name, code, host, at, &cert.der, ca_der, false);
    }
    let ip_only = ca.issue_server(&["127.0.0.1".into()], &key, now)?;
    emit("dns_with_ip_san", -8, "node.example.com", now, &ip_only.der, ca_der, false);
    let other_cert = other.issue_server(&["127.0.0.1".into()], &key, now)?;
    emit("other_ca_same_name", -5, "127.0.0.1", now, &other_cert.der, ca_der, false);
    let client = ca.issue_client(&key.csr_der()?, "device", Role::Control, now)?;
    emit("client_cert", -10, "127.0.0.1", now, &client.der, ca_der, false);
    let mut changed = cert.der.clone();
    *changed.last_mut().unwrap() ^= 1;
    emit("signature", -5, "127.0.0.1", now, &changed, ca_der, false);
    changed = cert.der.clone();
    let pos = changed.windows(16).position(|w| w == b"node.example.com").unwrap();
    changed[pos] ^= 1;
    emit("tbs", -5, "127.0.0.1", now, &changed, ca_der, false);
    changed = cert.der.clone();
    changed.push(0);
    emit("trailing", -1, "127.0.0.1", now, &changed, ca_der, false);
    emit("truncated", -1, "127.0.0.1", now, &cert.der[..cert.der.len() - 1], ca_der, false);
    let mut trailing_ca = ca_der.to_vec();
    trailing_ca.push(0);
    emit("trailing_ca", -1, "127.0.0.1", now, &cert.der, &trailing_ca, false);
    emit("ca_leaf", -5, "127.0.0.1", now, ca_der, ca_der, false);
    let ipv6_extra = ca.issue_server(&["2001:db8:0:1::1".into(),
        "::ffff:192.0.2.1".into()], &key, now)?;
    emit("ipv6_expanded", 0, "2001:db8:0:1:0:0:0:1", now, &ipv6_extra.der, ca_der, false);
    emit("ipv6_embedded_ipv4", 0, "::ffff:192.0.2.1", now, &ipv6_extra.der, ca_der, false);
    let multi = ca.issue_server(&["a.example.com".into(), "127.0.0.1".into(),
        "z.example.com".into()], &key, now)?;
    emit("last_san", 0, "z.example.com", now, &multi.der, ca_der, false);
    custom(now, &key, ca_der)?;
    Ok(())
}
