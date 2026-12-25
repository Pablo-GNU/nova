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
    let mut peer = Peer(Command::new(peer_path::program("link_peer"))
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
    let identity = line(&mut rx, 30).await?;
    let (fp, csr) = identity.split_once('|').ok_or("missing fingerprint and CSR")?;
    let cert = ca.issue_client(&unhex(csr), "esp-test", nova_pki::Role::Control, now())?;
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
    writeln!(peer.0.stdin.as_mut().unwrap(), "{}|{}|{}|good", address.port(),
        hex(ca.cert_der()), hex(&cert.der))?;
    state(&mut rx, "state 7 reason 0").await?;
    let initial = store.get_node("esp-test")?.last_seen;
    match timeout(Duration::from_secs(50), rx.recv()).await {
        Err(_) => (),
        Ok(value) => return Err(format!("unexpected state during hold: {value:?}").into()),
    }
    if store.get_node("esp-test")?.status != NodeStatus::Online {
        return Err("node went offline during hold".into());
    }
    server.shutdown().await;
    state(&mut rx, "state 8 reason ").await?;
    let mut server = serve::start(Config { state_dir: dir.clone(), listen: address }).await?;
    state(&mut rx, "state 7 reason 0").await?;
    let later = store.get_node("esp-test")?.last_seen;
    if initial.is_none() || later <= initial {
        return Err(format!("last_seen did not advance after restart: {initial:?} -> {later:?}").into());
    }
    store.revoke_certificate(&cert.serial, now(), "interop")?;
    match timeout(Duration::from_secs(3), rx.recv()).await {
        Ok(Some(value)) if value.starts_with("state 8 reason ") => {
            println!("live revocation: {value}");
        }
        Ok(value) => return Err(format!("unexpected revocation state: {value:?}").into()),
        Err(_) => {
            println!("revocation did not drop the live session; restarting daemon");
            server.shutdown().await;
            state(&mut rx, "state 8 reason ").await?;
            server = serve::start(Config { state_dir: dir, listen: address }).await?;
        }
    }
    state(&mut rx, "state 8 reason 5").await?;
    for _ in 0..2 {
        state(&mut rx, "attempt").await?;
    }
    let replacement = ca.issue_client(&unhex(csr), "esp-test", nova_pki::Role::Control, now())?;
    store.insert_certificate(&Certificate {
        serial: replacement.serial.clone(), node_id: "esp-test".into(), role: Role::Control,
        fingerprint: fp.into(), bundle_sent_at: Some(now()), not_before: replacement.not_before,
        not_after: replacement.not_after, revoked_at: None, revoke_reason: None,
    })?;
    writeln!(peer.0.stdin.as_mut().unwrap(), "cert|{}", hex(&replacement.der))?;
    state(&mut rx, "state 7 reason 0").await?;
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
    println!("link real-core interop passed: heartbeat, restart and revocation in {:?}",
        started.elapsed());
    Ok(())
}
