#[path = "../peer_path.rs"]
mod peer_path;

use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};
use nova_pair::{hex, App, Bundle, Hello};
use nova_pki::{csr_fingerprint, Ca, PkiKey, Role};
use serde_json::{json, Value};

fn decode(s: &str) -> Vec<u8> {
    s.as_bytes().chunks_exact(2).map(|p| {
        u8::from_str_radix(std::str::from_utf8(p).unwrap(), 16).unwrap()
    }).collect()
}

fn read_line(r: &mut impl BufRead) -> Value {
    let mut line = String::new();
    assert!(r.read_line(&mut line).unwrap() > 0);
    serde_json::from_str(&line).unwrap()
}

fn send(w: &mut impl Write, value: &Value, bytes: bool) {
    let mut line = serde_json::to_vec(value).unwrap();
    line.push(b'\n');
    if bytes {
        for b in line {
            w.write_all(&[b]).unwrap();
        }
    } else {
        w.write_all(&line).unwrap();
    }
    w.flush().unwrap();
}

fn scenario(name: &str) -> Result<(), Box<dyn std::error::Error>> {
    let mut child = Command::new(peer_path::program("pairing_peer"))
        .arg(name).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
    let mut input = child.stdin.take().ok_or("stdin")?;
    let mut output = BufReader::new(child.stdout.take().ok_or("stdout")?);
    let first = read_line(&mut output);
    if name == "already_bound" {
        assert_eq!(first, json!({"t":"already_bound", "core":"core", "cert_fingerprint":"cert"}));
    } else {
        assert_eq!(first["t"], "hello");
        let hello: Hello = serde_json::from_value(first)?;
        assert_eq!(hello.app, App::Control);
        assert_eq!(hello.name, "esp-test");
        let fragmented = name == "bytes";
        send(&mut input, &json!({"t":"csr_request"}), fragmented);
        let response = read_line(&mut output);
        assert_eq!(response["t"], "csr");
        let csr = decode(response["csr"].as_str().ok_or("csr")?);
        assert_eq!(csr_fingerprint(&csr)?, hello.fingerprint);
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() as i64;
        let ca = Ca::generate(now)?;
        let csr = if name == "other_key" { PkiKey::generate()?.csr_der()? } else { csr };
        let cert = ca.issue_client(&csr, "esp-test", Role::Control, now)?;
        let b = Bundle { node_id: "esp-test".into(), role: "control".into(),
            nonce: if name == "wrong_nonce" { "wrong".into() } else { hello.nonce },
            core_addrs: vec!["localhost:1234".into()], ca_cert: hex(ca.cert_der()),
            client_cert: hex(&cert.der) };
        let signed = b.sign(&ca)?;
        send(&mut input, &json!({"t":"bundle", "bundle":hex(&signed.bundle),
            "sig":hex(&signed.sig)}), fragmented);
        if name == "after_commit" {
            let mut line = String::new();
            assert_eq!(output.read_line(&mut line)?, 0);
            drop(input);
            assert!(child.wait()?.success());
            return Ok(());
        }
        let result = read_line(&mut output);
        if matches!(name, "success" | "bytes") {
            assert_eq!(result["t"], "bound", "{name}");
        } else {
            assert_eq!(result["t"], "rejected", "{name}");
            if name == "storage" {
                assert_eq!(result["reason"], "storage");
            }
            if name == "expired" {
                assert_eq!(result["reason"],
                    "pairing bundle rejected: client certificate: certificate expired");
            }
        }
    }
    drop(input);
    assert!(child.wait()?.success());
    Ok(())
}

fn allocation() -> Result<(), Box<dyn std::error::Error>> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() as i64;
    let ca = Ca::generate(now)?;
    for nth in 1.. {
        let mut child = Command::new(peer_path::program("pairing_peer"))
            .arg("allocation").arg(nth.to_string())
            .stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
        let mut input = child.stdin.take().ok_or("stdin")?;
        let mut output = BufReader::new(child.stdout.take().ok_or("stdout")?);
        let mut line = String::new();
        if output.read_line(&mut line)? > 0 {
            let hello: Hello = serde_json::from_str(&line)?;
            if writeln!(input, "{{\"t\":\"csr_request\"}}").is_ok() {
                line.clear();
                if output.read_line(&mut line)? > 0 {
                    let reply: Value = serde_json::from_str(&line)?;
                    if let Some(csr_hex) = reply.get("csr").and_then(Value::as_str) {
                        let cert = ca.issue_client(&decode(csr_hex), "esp-test", Role::Control, now)?;
                        let b = Bundle { node_id: "esp-test".into(), role: "control".into(),
                            nonce: hello.nonce, core_addrs: vec!["localhost:1234".into()],
                            ca_cert: hex(ca.cert_der()), client_cert: hex(&cert.der) };
                        let signed = b.sign(&ca)?;
                        let msg = json!({"t":"bundle", "bundle":hex(&signed.bundle),
                            "sig":hex(&signed.sig)});
                        let _ = writeln!(input, "{msg}");
                        let _ = writeln!(input, "{}", b.ca_cert);
                        let _ = writeln!(input, "{}", b.client_cert);
                        let _ = input.flush();
                    }
                }
            }
        }
        drop(input);
        let mut rest = String::new();
        output.read_line(&mut rest)?;
        let status = child.wait()?;
        match status.code() {
            Some(2) => {},
            Some(0) => {
                assert!(nth > 1, "allocation injection was not exercised");
                assert!(rest.contains("\"bound\""));
                println!("pairing allocation passed: {} failure positions", nth - 1);
                return Ok(());
            },
            other => return Err(format!("allocation {nth}: child status {other:?}").into()),
        }
    }
    unreachable!()
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    allocation()?;
    for name in ["success", "bytes", "wrong_nonce", "other_key", "expired", "storage",
        "after_commit", "already_bound"] {
        scenario(name)?;
    }
    println!("pairing interop passed: 8 scenarios");
    Ok(())
}
