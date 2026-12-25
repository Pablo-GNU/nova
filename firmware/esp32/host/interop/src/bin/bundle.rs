use std::io::{self, Read};
use std::time::{SystemTime, UNIX_EPOCH};
use nova_pair::{hex, App, Bundle, SignedBundle};
use nova_pki::{Ca, PkiKey, Role};
use rcgen::{BasicConstraints, CertificateParams, CustomExtension, ExtendedKeyUsagePurpose,
    IsCa, Issuer, KeyPair, KeyUsagePurpose, SanType, SigningKey, PKCS_ML_DSA_87};
use time::OffsetDateTime;

fn decode(s: &str) -> Vec<u8> {
    s.as_bytes().chunks_exact(2).map(|p| {
        u8::from_str_radix(std::str::from_utf8(p).unwrap(), 16).unwrap()
    }).collect()
}

fn custom_cases(now: i64) -> Result<(), Box<dyn std::error::Error>> {
    let ca_key = KeyPair::generate_for(&PKCS_ML_DSA_87)?;
    let device = PkiKey::generate()?;
    let device_key = KeyPair::from_pem_and_sign_algo(&device.to_pem(), &PKCS_ML_DSA_87)?;
    let fp = device.spki_fingerprint();
    let mut ca_params = CertificateParams::default();
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca_params.key_usages = vec![KeyUsagePurpose::KeyCertSign];
    ca_params.not_before = OffsetDateTime::from_unix_timestamp(now - 3600)?;
    ca_params.not_after = OffsetDateTime::from_unix_timestamp(now + 86400)?;
    let ca_cert = ca_params.self_signed(&ca_key)?;
    let issuer = Issuer::from_params(&ca_params, &ca_key);
    for (name, code) in [("critical_extension", -5), ("noncritical_extension", 0),
        ("no_digital_signature", 0), ("no_eku", -5)] {
        let mut p = CertificateParams::default();
        p.not_before = OffsetDateTime::from_unix_timestamp(now - 3600)?;
        p.not_after = OffsetDateTime::from_unix_timestamp(now + 3600)?;
        p.subject_alt_names = vec![SanType::URI("urn:nova:id:esp-test".try_into()?),
            SanType::URI("urn:nova:role:control".try_into()?)];
        if name != "no_eku" {
            p.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
        }
        if name == "no_digital_signature" {
            p.key_usages = vec![KeyUsagePurpose::KeyEncipherment];
        } else {
            p.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        }
        if name.ends_with("extension") {
            let mut ext = CustomExtension::from_oid_content(&[1, 3, 6, 1, 4, 1, 55555, 42],
                vec![0x05, 0x00]);
            ext.set_criticality(name == "critical_extension");
            p.custom_extensions.push(ext);
        }
        let client = p.signed_by(&device_key, &issuer)?;
        let b = Bundle { node_id: "esp-test".into(), role: "control".into(),
            nonce: "abc123".into(), core_addrs: vec!["localhost:1234".into()],
            ca_cert: hex(ca_cert.der()), client_cert: hex(client.der()) };
        let bundle = serde_json::to_vec(&b)?;
        let msg = [b"nova-pairing-bundle-v1\0".as_slice(), &bundle].concat();
        let signed = SignedBundle { sig: ca_key.sign(&msg)?, bundle };
        assert_eq!(signed.verify(Some("abc123"), &fp, App::Control, now).is_ok(), code == 0,
            "{name}");
        println!("{name}|{code}|abc123|{fp}|{now}|{}|{}", hex(&signed.bundle), hex(&signed.sig));
    }
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    assert_eq!(std::env::args().nth(1).as_deref(), Some("make"));
    let mut input = String::new();
    io::stdin().read_to_string(&mut input)?;
    let mut lines = input.lines();
    let fp = lines.next().ok_or("missing fingerprint")?;
    let csr = decode(lines.next().ok_or("missing CSR")?);
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() as i64;
    let ca = Ca::generate(now)?;
    let cert = ca.issue_client(&csr, "esp-test", Role::Control, now)?;
    let b = Bundle {
        node_id: "esp-test".into(), role: "control".into(), nonce: "abc123".into(),
        core_addrs: vec!["localhost:1234".into()], ca_cert: hex(ca.cert_der()),
        client_cert: hex(&cert.der),
    };
    let valid = b.sign(&ca)?;
    let mut cases: Vec<(&str, i32, &str, SignedBundle)> = Vec::new();
    let sign = |bytes: Vec<u8>| -> SignedBundle {
        let msg = [b"nova-pairing-bundle-v1\0".as_slice(), &bytes].concat();
        SignedBundle { sig: ca.sign_message(&msg).unwrap(), bundle: bytes }
    };
    cases.push(("valid", 0, "abc123", valid.clone()));
    cases.push(("no_nonce", 0, "-", valid.clone()));
    let mut v = valid.clone();
    let at = v.bundle.windows(8).position(|w| w == b"esp-test").unwrap();
    v.bundle[at] ^= 1;
    cases.push(("altered_bundle", -2, "abc123", v));
    let mut v = valid.clone();
    v.sig[0] ^= 1;
    cases.push(("altered_signature", -2, "abc123", v));
    let mut v = valid.clone();
    v.sig.pop();
    cases.push(("short_signature", -2, "abc123", v));
    let mut v = valid.clone();
    v.sig.push(0);
    cases.push(("long_signature", -2, "abc123", v));
    cases.push(("wrong_nonce", -3, "wrong", valid.clone()));
    let mut value = serde_json::to_value(&b)?;
    value["core_addrs"] = serde_json::json!([]);
    cases.push(("no_address", -4, "abc123", sign(serde_json::to_vec(&value)?)));
    value = serde_json::to_value(&b)?;
    value.as_object_mut().unwrap().remove("role");
    cases.push(("missing", -1, "abc123", sign(serde_json::to_vec(&value)?)));
    let mut dup = valid.bundle.clone();
    dup.splice(1..1, b"\"role\":\"control\",".iter().copied());
    cases.push(("duplicate", -1, "abc123", sign(dup)));
    value = serde_json::to_value(&b)?;
    value["role"] = serde_json::json!(42);
    cases.push(("wrong_type", -1, "abc123", sign(serde_json::to_vec(&value)?)));
    value = serde_json::to_value(&b)?;
    value["ca_cert"] = serde_json::json!(b.ca_cert.to_uppercase());
    cases.push(("uppercase_hex", 0, "abc123", sign(serde_json::to_vec(&value)?)));
    value = serde_json::to_value(&b)?;
    value["ca_cert"] = serde_json::json!(format!("{}0", b.ca_cert));
    cases.push(("odd_hex", -1, "abc123", sign(serde_json::to_vec(&value)?)));
    value = serde_json::to_value(&b)?;
    value["ca_cert"] = serde_json::json!("00");
    cases.push(("garbage_ca", -2, "abc123", sign(serde_json::to_vec(&value)?)));
    let other_ca = Ca::generate(now)?;
    let other_key = PkiKey::generate()?;
    let other_cert = other_ca.issue_client(&csr, "esp-test", Role::Control, now)?;
    let node_cert = ca.issue_client(&csr, "esp-test", Role::Node, now)?;
    let device_cert = ca.issue_client(&other_key.csr_der()?, "esp-test", Role::Control, now)?;
    let server = ca.issue_server(&["localhost".into()], &other_key, now)?;
    let with_cert = |der: &[u8]| -> SignedBundle {
        let mut v = serde_json::to_value(&b).unwrap();
        v["client_cert"] = serde_json::json!(hex(der));
        sign(serde_json::to_vec(&v).unwrap())
    };
    let mut extra: Vec<(&str, i32, i64, SignedBundle)> = Vec::new();
    extra.push(("other_ca", -5, now, with_cert(&other_cert.der)));
    let mut altered = cert.der.clone();
    *altered.last_mut().unwrap() ^= 1;
    extra.push(("leaf_signature", -5, now, with_cert(&altered)));
    altered = cert.der.clone();
    let at = altered.windows(8).position(|w| w == b"esp-test").unwrap();
    altered[at] ^= 1;
    extra.push(("leaf_tbs", -5, now, with_cert(&altered)));
    extra.push(("node_cert", -8, now, with_cert(&node_cert.der)));
    let mut value = serde_json::to_value(&b)?;
    value["role"] = serde_json::json!("node");
    extra.push(("bundle_node", -8, now, sign(serde_json::to_vec(&value)?)));
    value = serde_json::to_value(&b)?;
    value["node_id"] = serde_json::json!("different");
    extra.push(("different_id", -8, now, sign(serde_json::to_vec(&value)?)));
    extra.push(("server_cert", -5, now, with_cert(&server.der)));
    extra.push(("other_device", -9, now, with_cert(&device_cert.der)));
    extra.push(("before", -7, cert.not_before - 1, valid.clone()));
    extra.push(("at_before", 0, cert.not_before, valid.clone()));
    extra.push(("at_after", 0, cert.not_after, valid.clone()));
    extra.push(("after", -6, cert.not_after + 1, valid.clone()));
    altered = cert.der.clone();
    altered.push(0);
    let trailing_leaf = with_cert(&altered);
    let trailing_leaf_code = if trailing_leaf.verify(Some("abc123"), fp, App::Control, now).is_ok() { 0 } else { -5 };
    extra.push(("trailing_leaf", trailing_leaf_code, now, trailing_leaf));
    value = serde_json::to_value(&b)?;
    value["ca_cert"] = serde_json::json!(format!("{}00", b.ca_cert));
    let trailing_ca = sign(serde_json::to_vec(&value)?);
    let trailing_ca_code = if trailing_ca.verify(Some("abc123"), fp, App::Control, now).is_ok() { 0 } else { -2 };
    extra.push(("trailing_ca", trailing_ca_code, now, trailing_ca));
    extra.push(("empty_leaf", -5, now, with_cert(&[])));
    value = serde_json::to_value(&b)?;
    value["node_id"] = serde_json::json!("BAD_ID");
    extra.push(("malformed_id", -8, now, sign(serde_json::to_vec(&value)?)));
    for (name, code, nonce, signed) in cases {
        let nonce_arg = if nonce == "-" { None } else { Some(nonce) };
        assert_eq!(signed.verify(nonce_arg, fp, App::Control, now).is_ok(), code == 0, "{name}");
        println!("{name}|{code}|{nonce}|{fp}|{now}|{}|{}", hex(&signed.bundle), hex(&signed.sig));
    }
    for (name, code, at, signed) in extra {
        assert_eq!(signed.verify(Some("abc123"), fp, App::Control, at).is_ok(), code == 0, "{name}");
        println!("{name}|{code}|abc123|{fp}|{at}|{}|{}", hex(&signed.bundle), hex(&signed.sig));
    }
    custom_cases(now)?;
    Ok(())
}
