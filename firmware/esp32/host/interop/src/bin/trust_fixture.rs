use std::time::{SystemTime, UNIX_EPOCH};
use nova_pair::hex;
use nova_pki::{Ca, PkiKey};

fn invalid_profile(ca: bool, now: i64) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ML_DSA_87)?;
    let mut params = rcgen::CertificateParams::default();
    params.is_ca = if ca {
        rcgen::IsCa::Ca(rcgen::BasicConstraints::Constrained(1))
    } else {
        rcgen::IsCa::ExplicitNoCa
    };
    params.key_usages = vec![rcgen::KeyUsagePurpose::KeyCertSign];
    params.not_before = time::OffsetDateTime::from_unix_timestamp(now - 1)?;
    params.not_after = time::OffsetDateTime::from_unix_timestamp(now + 12 * 366 * 86400)?;
    Ok(params.self_signed(&key)?.der().to_vec())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() as i64;
    let a = Ca::generate(now - 86400)?;
    let b = Ca::generate_next(now, &a)?;
    let c = Ca::generate(now - 2 * 86400)?;
    let expired = Ca::generate(now - 20 * 366 * 86400)?;
    let leaf = b.issue_server(&["node.example.com".into()], &PkiKey::generate()?, now)?;
    println!("{now}");
    for value in [a.cert_der(), b.cert_der(), c.cert_der(), expired.cert_der(), &leaf.der] {
        println!("{}", hex(value));
    }
    let mut bad_self = b.cert_der().to_vec();
    *bad_self.last_mut().unwrap() ^= 1;
    for (signer, next) in [(&a, b.cert_der()), (&c, b.cert_der()), (&a, a.cert_der()),
        (&a, c.cert_der()), (&expired, b.cert_der()), (&a, leaf.der.as_slice())] {
        println!("{}", hex(&signer.sign_offer(next)?.signature));
    }
    println!("{}", hex(&bad_self));
    println!("{}", hex(&a.sign_offer(&bad_self)?.signature));
    let mut trailing = b.cert_der().to_vec();
    trailing.push(0);
    println!("{}", hex(&trailing));
    println!("{}", hex(&a.sign_offer(&trailing)?.signature));
    for ca in [true, false] {
        let cert = invalid_profile(ca, now)?;
        println!("{}", hex(&cert));
        println!("{}", hex(&a.sign_offer(&cert)?.signature));
    }
    let mut current_trailing = a.cert_der().to_vec();
    current_trailing.push(0);
    let suite = rustls::crypto::aws_lc_rs::cipher_suite::TLS13_AES_256_GCM_SHA384;
    let rustls::SupportedCipherSuite::Tls13(suite) = suite else { unreachable!() };
    let hash = suite.common.hash_provider.hash(&current_trailing);
    let mut message = b"nova trust offer v1".to_vec();
    message.extend_from_slice(hash.as_ref());
    message.extend_from_slice(b.cert_der());
    println!("{}", hex(&current_trailing));
    println!("{}", hex(&a.sign_message(&message)?));
    let later = Ca::generate_next(now + 86400, &b)?;
    println!("{}", hex(later.cert_der()));
    println!("{}", hex(&b.sign_offer(later.cert_der())?.signature));
    println!("{}", hex(&a.sign_offer(later.cert_der())?.signature));
    Ok(())
}
