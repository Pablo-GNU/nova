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
    path::{Path, PathBuf},
    os::unix::fs::PermissionsExt,
    process::{Child, Command, Stdio},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{sync::mpsc, time::{timeout, Instant}};

type Error = Box<dyn std::error::Error + Send + Sync>;

struct Peer {
    child: Child,
    lines: mpsc::UnboundedReceiver<String>,
}

impl Drop for Peer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Peer {
    fn start(dir: &Path, args: &[&str]) -> Result<Self, Error> {
        let mut child = Command::new(peer_path::program("renew_peer"))
            .arg(dir).args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
        let output = child.stdout.take().ok_or("missing peer stdout")?;
        let (tx, lines) = mpsc::unbounded_channel();
        std::thread::spawn(move || {
            for line in BufReader::new(output).lines() {
                match line {
                    Ok(line) => {
                        if tx.send(line).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        });
        Ok(Self { child, lines })
    }

    fn send(&mut self, command: &str) -> Result<(), Error> {
        writeln!(self.child.stdin.as_mut().ok_or("missing peer stdin")?, "{command}")?;
        Ok(())
    }

    async fn expect(&mut self, expected: &str) -> Result<(), Error> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let line = timeout(deadline.saturating_duration_since(Instant::now()),
                self.lines.recv()).await.map_err(|_| format!("timeout waiting for {expected}"))?
                .ok_or_else(|| format!("peer exited waiting for {expected}"))?;
            println!("{line}");
            if line == expected {
                return Ok(());
            }
            if !line.starts_with("reply size ") {
                return Err(format!("expected {expected}, got {line}").into());
            }
        }
    }

    async fn quiet(&mut self, seconds: u64) -> Result<(), Error> {
        match timeout(Duration::from_secs(seconds), self.lines.recv()).await {
            Err(_) => Ok(()),
            Ok(value) => Err(format!("unexpected peer event during hold: {value:?}").into()),
        }
    }

    fn kill(&mut self) -> Result<(), Error> {
        self.child.kill()?;
        self.child.wait()?;
        Ok(())
    }
}

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64
}

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
}

fn record_certificate(path: &Path) -> Result<Vec<u8>, Error> {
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

struct Fixture {
    tmp: tempfile::TempDir,
    dir: PathBuf,
    ca: Ca,
    store: Store,
    server: Option<serve::ServeHandle>,
    initial: String,
}

impl Fixture {
    async fn new() -> Result<(Self, Peer), Error> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path().join("state");
        init::init(&dir, &["127.0.0.1".into()], now())?;
        let ca = Ca::load(&dir.join("ca"))?;
        let store = Store::open(dir.join("core.db"))?;
        let server = serve::start(Config {
            state_dir: dir, listen: "127.0.0.1:0".parse()?,
        }).await?;
        let port = server.local_addr.port();
        let peer_dir = tmp.path().join("peer");
        std::fs::create_dir(&peer_dir)?;
        let mut peer = Peer::start(&peer_dir, &[])?;
        peer.expect("identity").await?;
        let identity = std::fs::read_to_string(peer_dir.join("identity"))?;
        let (fp, csr) = identity.split_once('|').ok_or("missing identity")?;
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
        let bootstrap = format!("{}|{}|{}|good\n", port, hex(ca.cert_der()), hex(&cert.der));
        std::fs::write(peer_dir.join("bootstrap.tmp"), bootstrap)?;
        std::fs::rename(peer_dir.join("bootstrap.tmp"), peer_dir.join("bootstrap"))?;
        peer.expect("connected bound").await?;
        if std::fs::metadata(peer_dir.join("KEY"))?.permissions().mode() & 0o777 != 0o600 {
            return Err("peer key permissions are not 0600".into());
        }
        let f = Self { tmp, dir: peer_dir, ca, store, server: Some(server), initial: cert.serial };
        Ok((f, peer))
    }

    fn serial(&self, slot: &str) -> Result<String, Error> {
        let cert = record_certificate(&self.dir.join(slot))?;
        let chain = [rustls_pki_types::CertificateDer::from(cert)];
        Ok(nova_pki::verify_client_chain(&chain, self.ca.cert_der(), now())?.serial)
    }

    fn check(&self, slot: &str, count: usize) -> Result<String, Error> {
        let serial = self.serial(slot)?;
        let certs = self.store.list_certificates("esp-test")?;
        if certs.len() != count || !certs.iter().any(|c| c.serial == serial) {
            return Err(format!("{slot} serial or certificate count does not match store").into());
        }
        Ok(serial)
    }

    async fn close(mut self) {
        self.server.take().unwrap().shutdown().await;
        drop(self.tmp);
    }
}

async fn request(peer: &mut Peer) -> Result<(), Error> {
    peer.send("force")?;
    peer.expect("requested").await?;
    peer.expect("stored").await
}

async fn scenario_a() -> Result<(), Error> {
    println!("scenario a promotion");
    let (f, mut peer) = Fixture::new().await?;
    request(&mut peer).await?;
    let serial = f.check("PENDING", 2)?;
    if serial == f.initial {
        return Err("renewal did not change serial".into());
    }
    peer.send("drop")?;
    peer.expect("connected pending").await?;
    peer.expect("promoted").await?;
    if f.check("BOUND", 2)? != serial || f.dir.join("PENDING").exists() {
        return Err("promotion did not replace bound".into());
    }
    peer.send("drop")?;
    peer.expect("connected bound").await?;
    peer.send("quit")?;
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(status) = peer.child.try_wait()? {
            if !status.success() {
                return Err("peer quit failed".into());
            }
            break;
        }
        if Instant::now() >= deadline {
            return Err("timeout waiting for peer quit".into());
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    f.close().await;
    Ok(())
}

async fn scenario_c(cut: bool) -> Result<(), Error> {
    println!("scenario c {}", if cut { "interrupted promotion" } else { "stored restart" });
    let (f, mut peer) = Fixture::new().await?;
    request(&mut peer).await?;
    peer.kill()?;
    let serial = f.check("PENDING", 2)?;
    if serial == f.initial {
        return Err("renewal did not change serial".into());
    }
    let mut peer = Peer::start(&f.dir, if cut { &["--reuse", "--cut-after-bound"] }
        else { &["--reuse"] })?;
    peer.expect("connected pending").await?;
    if cut {
        peer.expect("bound replaced").await?;
        let status = peer.child.wait()?;
        if status.code() != Some(86) || f.check("BOUND", 2)? != serial ||
            f.check("PENDING", 2)? != serial {
            return Err("promotion interruption did not preserve both records".into());
        }
        let mut peer = Peer::start(&f.dir, &["--reuse"])?;
        peer.expect("connected bound").await?;
        peer.quiet(1).await?;
        if f.check("BOUND", 2)? != serial {
            return Err("restarted peer did not retain promoted serial".into());
        }
    } else {
        peer.expect("promoted").await?;
        if f.check("BOUND", 2)? != serial || f.dir.join("PENDING").exists() {
            return Err("restart did not promote the stored certificate".into());
        }
    }
    f.close().await;
    Ok(())
}

async fn scenario_d() -> Result<(), Error> {
    println!("scenario d pending refusal");
    let (f, mut peer) = Fixture::new().await?;
    request(&mut peer).await?;
    let serial = f.check("PENDING", 2)?;
    f.store.revoke_certificate(&serial, now(), "interop")?;
    peer.send("drop")?;
    peer.expect("refused").await?;
    peer.expect("attempt bound").await?;
    peer.expect("connected bound").await?;
    peer.quiet(5).await?;
    let certs = f.store.list_certificates("esp-test")?;
    if f.check("BOUND", 2)? != f.initial || f.serial("PENDING")? != serial ||
        !certs.iter().any(|c| c.serial == serial && c.revoked_at.is_some()) ||
        !certs.iter().any(|c| c.serial == f.initial && c.revoked_at.is_none()) ||
        f.store.get_node("esp-test")?.status != NodeStatus::Online {
        return Err("refusal changed stored credentials or disconnected peer".into());
    }
    f.close().await;
    Ok(())
}

async fn scenario_b() -> Result<(), Error> {
    println!("scenario b not due");
    let (f, mut peer) = Fixture::new().await?;
    peer.quiet(5).await?;
    if f.check("BOUND", 1)? != f.initial || f.dir.join("PENDING").exists() ||
        f.store.get_node("esp-test")?.status != NodeStatus::Online {
        return Err("not-due peer changed store or disconnected".into());
    }
    println!("no request for 5 seconds");
    f.close().await;
    Ok(())
}

async fn scenario_e() -> Result<(), Error> {
    println!("scenario e rate limit");
    let (f, mut peer) = Fixture::new().await?;
    for count in 1..=5 {
        request(&mut peer).await?;
        f.check("PENDING", count + 1)?;
    }
    let pending = f.check("PENDING", 6)?;
    peer.send("force")?;
    peer.expect("requested").await?;
    peer.expect("refused rate_limited").await?;
    peer.quiet(5).await?;
    if f.check("PENDING", 6)? != pending || f.check("BOUND", 6)? != f.initial ||
        f.store.get_node("esp-test")?.status != NodeStatus::Online {
        return Err("rate limit changed store or disconnected peer".into());
    }
    f.close().await;
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Error> {
    let started = Instant::now();
    scenario_a().await?;
    scenario_c(false).await?;
    scenario_c(true).await?;
    scenario_d().await?;
    scenario_b().await?;
    scenario_e().await?;
    println!("renewal scenarios passed in {:?}", started.elapsed());
    Ok(())
}
