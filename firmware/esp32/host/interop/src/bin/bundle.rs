use std::io::{self, Read};
use std::time::{SystemTime, UNIX_EPOCH};
use nova_pair::{hex, App, Bundle, SignedBundle};
use nova_pki::{Ca, Role};

fn decode(s: &str) -> Vec<u8> {
    s.as_bytes().chunks_exact(2).map(|p| {
        u8::from_str_radix(std::str::from_utf8(p).unwrap(), 16).unwrap()
    }).collect()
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
    for (name, code, nonce, signed) in cases {
        let nonce_arg = if nonce == "-" { None } else { Some(nonce) };
        assert_eq!(signed.verify(nonce_arg, fp, App::Control, now).is_ok(), code == 0, "{name}");
        println!("{name}|{code}|{nonce}|{fp}|{now}|{}|{}", hex(&signed.bundle), hex(&signed.sig));
    }
    Ok(())
}
