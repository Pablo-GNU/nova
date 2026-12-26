use std::io::{self, BufRead, Write};
use std::time::{SystemTime, UNIX_EPOCH};
use nova_pair::{hex, Bundle};
use nova_pki::{Ca, PkiKey, Role};

fn decode(text: &str) -> Vec<u8> {
    text.as_bytes().chunks_exact(2).map(|p| {
        u8::from_str_radix(std::str::from_utf8(p).unwrap(), 16).unwrap()
    }).collect()
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let stdin = io::stdin();
    let mut input = stdin.lock();
    let mut line = String::new();
    input.read_line(&mut line)?;
    let csr = decode(line.trim());
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() as i64;
    let ca = Ca::generate(now - 30 * 86400)?;
    let old = ca.issue_client(&csr, "esp-test", Role::Control, now - 15 * 86400)?;
    let pending = ca.issue_client(&csr, "esp-test", Role::Control, now - 5 * 86400)?;
    let newer = ca.issue_client(&csr, "esp-test", Role::Control, now)?;
    let next_ca = Ca::generate_next(now, &ca)?;
    let next_cert = next_ca.issue_client(&csr, "esp-test", Role::Control, now)?;
    let other_key = PkiKey::generate()?;
    let other = ca.issue_client(&other_key.csr_der()?, "esp-test", Role::Control, now)?;
    let mut output = io::BufWriter::new(io::stdout().lock());
    writeln!(output, "{now}")?;
    writeln!(output, "{}", hex(ca.cert_der()))?;
    writeln!(output, "{}", hex(&old.der))?;
    writeln!(output, "{}", hex(&pending.der))?;
    writeln!(output, "{}", hex(&newer.der))?;
    writeln!(output, "{}", hex(&other.der))?;
    writeln!(output, "{}", hex(next_ca.cert_der()))?;
    writeln!(output, "{}", hex(&next_cert.der))?;
    output.flush()?;
    let mut use_next = false;
    loop {
        line.clear();
        if input.read_line(&mut line)? == 0 {
            break;
        }
        if line.trim() == "MODE_B" {
            use_next = true;
            continue;
        }
        if line.trim() == "MODE_A" {
            use_next = false;
            continue;
        }
        let nonce = line.trim().to_owned();
        line.clear();
        if input.read_line(&mut line)? == 0 {
            break;
        }
        let id = line.trim();
        let (issuer, cert) = if use_next { (&next_ca, &next_cert) } else { (&ca, &newer) };
        let bundle = Bundle {
            node_id: "esp-test".into(), role: "control".into(), nonce,
            core_addrs: vec!["localhost:1234".into()], ca_cert: hex(issuer.cert_der()),
            client_cert: hex(&cert.der),
        }.sign(issuer)?;
        let payload = serde_json::json!({"bundle": serde_json::to_string(&bundle)?});
        let reply = serde_json::json!({"v": 1, "id": "reply", "node": "core", "ref": id,
            "type": "cert.renew.result", "payload": payload});
        writeln!(output, "{reply}")?;
        output.flush()?;
    }
    Ok(())
}
