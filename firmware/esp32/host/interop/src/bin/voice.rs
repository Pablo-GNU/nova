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
use tokio::{sync::mpsc, time::{timeout, Instant}};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};
use std::sync::{Arc, Mutex};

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

async fn speech() -> Result<(u16, Arc<Mutex<Vec<u8>>>, Vec<u8>), Error> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let received = Arc::new(Mutex::new(Vec::new()));
    let recorded = received.clone();
    let pcm: Vec<u8> = (0..16000i32)
        .flat_map(|i| ((i % 200 - 100) as i16).to_le_bytes())
        .collect();
    let sent = pcm.clone();
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else { break };
            let recorded = recorded.clone();
            let sent = sent.clone();
            tokio::spawn(async move {
                let (read, mut write) = stream.into_split();
                let mut reader = tokio::io::BufReader::new(read);
                let mut audio = Vec::new();
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
                        break;
                    }
                    let Ok(event) = serde_json::from_str::<serde_json::Value>(&line) else {
                        break;
                    };
                    let len = event["payload_length"].as_u64().unwrap_or(0) as usize;
                    let mut payload = vec![0; len];
                    if reader.read_exact(&mut payload).await.is_err() {
                        break;
                    }
                    match event["type"].as_str().unwrap_or("") {
                        "audio-chunk" => audio.extend_from_slice(&payload),
                        "audio-stop" => {
                            *recorded.lock().unwrap() = audio;
                            let _ = write.write_all(
                                b"{\"type\":\"transcript\",\"data\":{\"text\":\"hello\"}}\n"
                            ).await;
                            break;
                        }
                        "synthesize" => {
                            let _ = write.write_all(
                                b"{\"type\":\"audio-start\",\"data\":{\"rate\":16000,\"width\":2,\"channels\":1}}\n"
                            ).await;
                            let header = format!(
                                "{{\"type\":\"audio-chunk\",\"payload_length\":{}}}\n",
                                sent.len()
                            );
                            let _ = write.write_all(header.as_bytes()).await;
                            let _ = write.write_all(&sent).await;
                            let _ = write.write_all(b"{\"type\":\"audio-stop\"}\n").await;
                            break;
                        }
                        _ => {}
                    }
                }
            });
        }
    });
    Ok((port, received, pcm))
}

fn hash(bytes: &[u8]) -> u32 {
    bytes.iter().fold(2166136261u32, |h, b| (h ^ u32::from(*b)).wrapping_mul(16777619))
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Error> {
    let started = Instant::now();
    let (port, recorded, pcm) = speech().await?;
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path().join("state");
    init::init(&dir, &["127.0.0.1".into()], now())?;
    std::fs::write(dir.join("speech.json"), serde_json::to_vec(&serde_json::json!({
        "stt":{"kind":"wyoming","endpoint":format!("tcp://127.0.0.1:{port}")},
        "tts":{"kind":"wyoming","endpoint":format!("tcp://127.0.0.1:{port}"),
            "voices":{"es":"x"},"out_rate":16000}
    }))?)?;
    let ca = Ca::load(&dir.join("ca"))?;
    let store = Store::open(dir.join("core.db"))?;
    let server = serve::start(Config {
        state_dir: dir.clone(),
        listen: "127.0.0.1:0".parse()?,
    }).await?;
    let (brain, fake) = tokio::io::duplex(8192);
    let (read, write) = tokio::io::split(brain);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(read, write));
    tokio::spawn(async move {
        let (read, mut write) = tokio::io::split(fake);
        let mut lines = tokio::io::BufReader::new(read).lines();
        if let Ok(Some(line)) = lines.next_line().await {
            let prompt: serde_json::Value = serde_json::from_str(&line).unwrap();
            for event in [
                serde_json::json!({"type":"response","id":prompt["id"],"success":true,
                    "data":{"disposition":"started"}}),
                serde_json::json!({"type":"agent_settled","aborted":false}),
            ] {
                let _ = write.write_all(format!("{event}\n").as_bytes()).await;
            }
            if let Ok(Some(line)) = lines.next_line().await {
                let last: serde_json::Value = serde_json::from_str(&line).unwrap();
                let event = serde_json::json!({"type":"response","id":last["id"],
                    "success":true,"data":{"text":"All done."}});
                let _ = write.write_all(format!("{event}\n").as_bytes()).await;
            }
        }
    });
    let mut peer = Peer(Command::new(peer_path::program("voice_peer"))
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
    writeln!(peer.0.stdin.as_mut().unwrap(), "{}|{}|{}|good", server.local_addr.port(),
        hex(ca.cert_der()), hex(&cert.der))?;
    state(&mut rx, "voice 1 0").await?;
    writeln!(peer.0.stdin.as_mut().unwrap(), "press")?;
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut listening = false;
    let mut thinking = false;
    let mut transcript = false;
    let mut reply = false;
    let mut speaking = false;
    let mut mic = None;
    let mut play = None;
    loop {
        let value = timeout(deadline.saturating_duration_since(Instant::now()), rx.recv())
            .await.map_err(|_| "timed out waiting for full voice turn")?
            .ok_or("peer stdout closed during voice turn")?;
        println!("{value}");
        if value == "voice 2 0" {
            listening = true;
        }
        if value == "voice 3 0" {
            if !listening {
                return Err("THINKING before LISTENING".into());
            }
            thinking = true;
        }
        if value == "transcript hello" {
            if !thinking {
                return Err("transcript before THINKING".into());
            }
            transcript = true;
        }
        if value == "reply All done." {
            if !transcript {
                return Err("reply before transcript".into());
            }
            reply = true;
        }
        if value == "voice 4 0" {
            if !thinking {
                return Err("SPEAKING before THINKING".into());
            }
            speaking = true;
        }
        let fields: Vec<_> = value.split_whitespace().collect();
        if fields.first() == Some(&"mic") && fields.len() == 3 {
            mic = Some((fields[1].parse::<usize>()?, fields[2].parse::<u32>()?));
        }
        if fields.first() == Some(&"play") && fields.len() == 4 {
            play = Some((fields[2].parse::<usize>()?, fields[3].parse::<u32>()?));
        }
        if value == "voice 1 0" {
            break;
        }
    }
    if !(listening && thinking && transcript && reply && speaking) {
        return Err("missing expected voice states or text".into());
    }
    let input = recorded.lock().unwrap().clone();
    let input = if input.starts_with(b"RIFF") { &input[44..] } else { &input[..] };
    if mic != Some((input.len() / 2, hash(input))) {
        return Err(format!("microphone mismatch: {mic:?}, {} {}", input.len() / 2,
            hash(input)).into());
    }
    if play != Some((pcm.len() / 2, hash(&pcm))) {
        return Err(format!("playback mismatch: {play:?}, {} {}", pcm.len() / 2,
            hash(&pcm)).into());
    }
    writeln!(peer.0.stdin.as_mut().unwrap(), "quit")?;
    server.shutdown().await;
    println!("voice interop passed in {:?}", started.elapsed());
    Ok(())
}
