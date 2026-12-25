use std::io::{self, Read};
use std::time::{SystemTime, UNIX_EPOCH};

use nova_pki::{cert_spki_fingerprint, csr_fingerprint, verify_client_chain, Ca, Role};
use rustls_pki_types::CertificateDer;

fn decode_hex(s: &str) -> Result<Vec<u8>, &'static str> {
    if s.len() % 2 != 0 {
        return Err("odd hex length");
    }
    s.as_bytes()
        .chunks_exact(2)
        .map(|pair| {
            let digit = |b| match b {
                b'0'..=b'9' => Ok(b - b'0'),
                b'a'..=b'f' => Ok(b - b'a' + 10),
                _ => Err("invalid lowercase hex"),
            };
            Ok((digit(pair[0])? << 4) | digit(pair[1])?)
        })
        .collect()
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut input = String::new();
    io::stdin().read_to_string(&mut input)?;
    let mut lines = input.lines();
    let fingerprint = lines.next().ok_or("missing fingerprint")?;
    let csr = decode_hex(lines.next().ok_or("missing CSR")?)?;
    if lines.next().is_some() || fingerprint.len() != 96 || decode_hex(fingerprint)?.len() != 48 {
        return Err("invalid input".into());
    }
    assert_eq!(csr_fingerprint(&csr)?, fingerprint);
    let now = i64::try_from(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())?;
    let ca = Ca::generate(now)?;
    let cert = ca.issue_client(&csr, "esp-test", Role::Control, now)?;
    assert_eq!(cert_spki_fingerprint(&cert.der)?, fingerprint);
    let chain = [CertificateDer::from(cert.der.as_slice())];
    let identity = verify_client_chain(&chain, ca.cert_der(), now)?;
    assert_eq!(identity.id, "esp-test");
    assert_eq!(identity.role, Role::Control);

    let mut altered = csr.clone();
    *altered.last_mut().ok_or("empty CSR")? ^= 1;
    assert!(csr_fingerprint(&altered).is_err());
    assert!(ca.issue_client(&altered, "esp-test", Role::Control, now).is_err());
    altered = csr.clone();
    let subject = altered.windows(6).position(|w| w == b"\x0c\x04nova")
        .ok_or("missing subject")?;
    altered[subject + 2] ^= 1;
    assert!(csr_fingerprint(&altered).is_err());
    assert!(ca.issue_client(&altered, "esp-test", Role::Control, now).is_err());
    altered = csr;
    altered.push(0);
    assert!(csr_fingerprint(&altered).is_err());
    assert!(ca.issue_client(&altered, "esp-test", Role::Control, now).is_err());
    println!("identity interop passed");
    Ok(())
}
