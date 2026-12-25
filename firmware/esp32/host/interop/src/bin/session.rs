#[path = "../peer_path.rs"]
mod peer_path;

use nova_core::{
    daemon::{init, serve::{self, Config}},
    storage::{Certificate, Node, NodeStatus, Role, Store},
};
use nova_pair::hex;
use nova_pki::Ca;
use std::{io::{BufRead, BufReader, Read, Write}, process::{Command, Stdio}, time::{SystemTime, UNIX_EPOCH}};

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64
}

fn unhex(s: &str) -> Vec<u8> {
    assert_eq!(s.len() % 2, 0);
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i+2], 16).unwrap()).collect()
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path().join("state");
    init::init(&dir, &["127.0.0.1".into()], now())?;
    let ca = Ca::load(&dir.join("ca"))?;
    let store = Store::open(dir.join("core.db"))?;
    let server = serve::start(Config { state_dir: dir, listen: "127.0.0.1:0".parse()? }).await?;
    for wrong in [false, true] {
        let mut child = Command::new(peer_path::program("session_peer")).stdin(Stdio::piped())
            .stdout(Stdio::piped()).spawn()?;
        let mut output = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        assert_ne!(output.read_line(&mut line)?, 0, "client did not emit its CSR");
        let (fp, csr) = line.trim_end().split_once('|').expect("fingerprint and CSR");
        let other = if wrong { Some(Ca::generate(now())?) } else { None };
        let issuer = other.as_ref().unwrap_or(&ca);
        let cert = issuer.issue_client(&unhex(csr), "esp-test", nova_pki::Role::Control, now())?;
        if !wrong {
            store.insert_node(&Node { id: "esp-test".into(), display_name: "esp-test".into(),
                parent_id: None, os: "esp32".into(), user: "u".into(), host: "h".into(),
                fingerprint: fp.into(), role: Role::Control, status: NodeStatus::Offline,
                bound_at: now(), last_seen: None, client_version: None, inventory_json: None })?;
            store.insert_certificate(&Certificate { serial: cert.serial.clone(),
                node_id: "esp-test".into(), role: Role::Control, fingerprint: fp.into(),
                bundle_sent_at: Some(now()), not_before: cert.not_before, not_after: cert.not_after,
                revoked_at: None, revoke_reason: None })?;
        }
        writeln!(child.stdin.take().unwrap(), "{}|{}|{}|{}", server.local_addr.port(),
            hex(ca.cert_der()), hex(&cert.der), if wrong { "wrong" } else { "good" })?;
        let (status, rest) = tokio::task::spawn_blocking(move || {
            let mut rest = String::new();
            output.read_to_string(&mut rest).unwrap();
            (child.wait().unwrap(), rest)
        }).await?;
        assert!(status.success(), "client failed: {rest}");
        assert!(rest.contains(if wrong { "refused" } else { "hello_ack" }), "{rest}");
    }
    server.shutdown().await;
    println!("session real-core interop passed: hello_ack and wrong CA");
    Ok(())
}
