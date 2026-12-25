#[path = "../peer_path.rs"]
mod peer_path;

use nova_core::{
    daemon::{init, serve::{self, Config}},
    storage::{Certificate, Node, NodeStatus, Role, Store},
};
use nova_pair::hex;
use nova_pki::Ca;
use std::{
    io::{BufRead, BufReader, Write},
    process::{Child, Command, Stdio},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{sync::mpsc, time::{sleep, timeout, Instant}};

type Error = Box<dyn std::error::Error + Send + Sync>;

struct Peer(Child);

impl Drop for Peer {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64
}

fn unhex(s: &str) -> Vec<u8> {
    assert_eq!(s.len() % 2, 0);
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
}

fn record_certificate(path: &std::path::Path) -> Result<Vec<u8>, Error> {
    let data = std::fs::read(path)?;
    if data.len() < 16 {
        return Err("short stored record".into());
    }
    let sizes: Vec<usize> = data[..16].chunks_exact(4)
        .map(|v| u32::from_ne_bytes(v.try_into().unwrap()) as usize).collect();
    let start = 16 + sizes[0] + sizes[1] + sizes[2];
    if start.checked_add(sizes[3]) != Some(data.len()) {
        return Err("invalid stored record size".into());
    }
    Ok(data[start..].to_vec())
}

async fn line(rx: &mut mpsc::UnboundedReceiver<String>, seconds: u64) -> Result<String, Error> {
    Ok(timeout(Duration::from_secs(seconds), rx.recv()).await?
        .ok_or("peer stdout closed")?)
}

async fn state(rx: &mut mpsc::UnboundedReceiver<String>, wanted: &str) -> Result<(), Error> {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let value = timeout(deadline.saturating_duration_since(Instant::now()), rx.recv())
            .await?.ok_or("peer stdout closed")?;
        println!("{value}");
        if value.starts_with(wanted) {
            return Ok(());
        }
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Error> {
    let started = Instant::now();
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path().join("state");
    init::init(&dir, &["127.0.0.1".into()], now())?;
    let ca = Ca::load(&dir.join("ca"))?;
    let store = Store::open(dir.join("core.db"))?;
    let server = serve::start(Config {
        state_dir: dir.clone(),
        listen: "127.0.0.1:0".parse()?,
    }).await?;
    let address = server.local_addr;
    let peer_dir = tmp.path().join("peer");
    std::fs::create_dir(&peer_dir)?;
    let mut peer = Peer(Command::new(peer_path::program("renew_peer"))
        .arg(&peer_dir)
        .stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?);
    let output = peer.0.stdout.take().unwrap();
    let (tx, mut rx) = mpsc::unbounded_channel();
    std::thread::spawn(move || {
        for value in BufReader::new(output).lines() {
            match value {
                Ok(value) => {
                    if tx.send(value).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });
    let signal = line(&mut rx, 30).await?;
    if signal != "identity" {
        return Err("peer did not produce identity".into());
    }
    let identity = std::fs::read_to_string(peer_dir.join("identity"))?;
    let (fp, csr) = identity.split_once('|').ok_or("missing fingerprint and CSR")?;
    let cert = ca.issue_client(&unhex(csr), "esp-test", nova_pki::Role::Control, now() - 120)?;
    store.insert_node(&Node {
        id: "esp-test".into(), display_name: "esp-test".into(), parent_id: None,
        os: "esp32".into(), user: "u".into(), host: "h".into(), fingerprint: fp.into(),
        role: Role::Control, status: NodeStatus::Offline, bound_at: now(), last_seen: None,
        client_version: None, inventory_json: None,
    })?;
    store.insert_certificate(&Certificate {
        serial: cert.serial.clone(), node_id: "esp-test".into(), role: Role::Control,
        fingerprint: fp.into(), bundle_sent_at: Some(now()), not_before: cert.not_before,
        not_after: cert.not_after, revoked_at: None, revoke_reason: None,
    })?;
    let bootstrap = format!("{}|{}|{}|good\n", address.port(),
        hex(ca.cert_der()), hex(&cert.der));
    std::fs::write(peer_dir.join("bootstrap.tmp"), bootstrap)?;
    std::fs::rename(peer_dir.join("bootstrap.tmp"), peer_dir.join("bootstrap"))?;
    state(&mut rx, "connected bound").await?;
    writeln!(peer.0.stdin.as_mut().unwrap(), "force")?;
    state(&mut rx, "requested").await?;
    state(&mut rx, "stored").await?;
    let certificates = store.list_certificates("esp-test")?;
    let pending = record_certificate(&peer_dir.join("PENDING"))?;
    let chain = [rustls_pki_types::CertificateDer::from(pending.clone())];
    let identity = nova_pki::verify_client_chain(&chain, ca.cert_der(), now())?;
    if certificates.len() != 2 || identity.serial == cert.serial ||
        !certificates.iter().any(|c| c.serial == identity.serial) {
        return Err("pending serial does not match the new store row".into());
    }
    writeln!(peer.0.stdin.as_mut().unwrap(), "drop")?;
    state(&mut rx, "connected pending").await?;
    state(&mut rx, "promoted").await?;
    if record_certificate(&peer_dir.join("BOUND"))? != pending ||
        peer_dir.join("PENDING").exists() {
        return Err("promotion did not move the pending certificate to bound".into());
    }
    writeln!(peer.0.stdin.as_mut().unwrap(), "drop")?;
    state(&mut rx, "connected bound").await?;
    writeln!(peer.0.stdin.as_mut().unwrap(), "quit")?;
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(status) = peer.0.try_wait()? {
            if !status.success() {
                return Err(format!("peer exited: {status}").into());
            }
            break;
        }
        if Instant::now() >= deadline {
            return Err("peer did not exit after quit".into());
        }
        sleep(Duration::from_millis(50)).await;
    }
    server.shutdown().await;
    println!("renewal scenario a passed in {:?}", started.elapsed());
    Ok(())
}
