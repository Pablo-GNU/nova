#[path = "../peer_path.rs"]
mod peer_path;

use nova_core::{
    daemon::{init, serve::{self, Config}},
    storage::{Attention, Certificate, Node, NodeStatus, Role, Store},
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

async fn speech() -> Result<(u16, Arc<Mutex<Vec<Vec<u8>>>>, Vec<u8>, Arc<Mutex<String>>), Error> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let received = Arc::new(Mutex::new(Vec::new()));
    let recorded = received.clone();
    let text = Arc::new(Mutex::new(String::from("hello")));
    let current = text.clone();
    let pcm: Vec<u8> = (0..64000i32)
        .flat_map(|i| ((i % 200 - 100) as i16).to_le_bytes())
        .collect();
    let sent = pcm.clone();
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else { break };
            let recorded = recorded.clone();
            let current = current.clone();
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
                            recorded.lock().unwrap().push(audio);
                            let text = current.lock().unwrap().clone();
                            let response = serde_json::json!({
                                "type":"transcript", "data":{"text":text}
                            });
                            let _ = write.write_all(format!("{response}\n").as_bytes()).await;
                            break;
                        }
                        "synthesize" => {
                            let start = serde_json::json!({
                                "type":"audio-start",
                                "data":{"rate":16000,"width":2,"channels":1}
                            });
                            let _ = write.write_all(format!("{start}\n").as_bytes()).await;
                            for chunk in sent.chunks(6400) {
                                let header = format!(
                                    "{{\"type\":\"audio-chunk\",\"payload_length\":{}}}\n",
                                    chunk.len()
                                );
                                let _ = write.write_all(header.as_bytes()).await;
                                let _ = write.write_all(chunk).await;
                            }
                            let _ = write.write_all(b"{\"type\":\"audio-stop\"}\n").await;
                            break;
                        }
                        _ => {}
                    }
                }
            });
        }
    });
    Ok((port, received, pcm, text))
}

fn hash(bytes: &[u8]) -> u32 {
    bytes.iter().fold(2166136261u32, |h, b| (h ^ u32::from(*b)).wrapping_mul(16777619))
}

struct Harness {
    peer: Peer,
    rx: mpsc::UnboundedReceiver<String>,
    server: Option<serve::ServeHandle>,
    dir: std::path::PathBuf,
    address: std::net::SocketAddr,
    _tmp: tempfile::TempDir,
    recorded: Arc<Mutex<Vec<Vec<u8>>>>,
    pcm: Vec<u8>,
    text: Arc<Mutex<String>>,
    recent: std::collections::VecDeque<String>,
    stopped: Option<u32>,
}

impl Harness {
    fn command(&mut self, command: &str) -> Result<(), Error> {
        writeln!(self.peer.0.stdin.as_mut().ok_or("peer stdin closed")?, "{command}")?;
        Ok(())
    }

    async fn next(&mut self, deadline: Instant, waiting: &str) -> Result<String, Error> {
        let value = timeout(deadline.saturating_duration_since(Instant::now()), self.rx.recv())
            .await
            .map_err(|_| format!("timed out waiting for {waiting}; recent: {:?}", self.recent))?
            .ok_or_else(|| {
                format!("peer closed while waiting for {waiting}; recent: {:?}", self.recent)
            })?;
        println!("{value}");
        self.recent.push_back(value.clone());
        if self.recent.len() > 25 {
            self.recent.pop_front();
        }
        if let Some(id) = self.stopped {
            if value.starts_with(&format!("play {id} ")) {
                return Err(format!("interrupted stream drained: {value}").into());
            }
        }
        Ok(value)
    }

    async fn wait(&mut self, wanted: &str, seconds: u64) -> Result<String, Error> {
        let deadline = Instant::now() + Duration::from_secs(seconds);
        loop {
            let value = self.next(deadline, wanted).await?;
            if value.starts_with(wanted) {
                return Ok(value);
            }
        }
    }

    fn requests(&self) -> usize {
        self.recorded.lock().unwrap().len()
    }

    async fn full_turn(&mut self, already_listening: bool) -> Result<(), Error> {
        if !already_listening {
            self.command("press")?;
            self.wait("voice 2 0", 10).await?;
        }
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut thinking = false;
        let mut transcript = false;
        let mut reply = false;
        let mut speaking = false;
        let mut mic = None;
        let mut play = None;
        loop {
            let value = self.next(deadline, "full turn IDLE and audio").await?;
            if value == "voice 3 0" {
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
        if !(thinking && transcript && reply && speaking) {
            return Err(format!("missing full-turn events; recent: {:?}", self.recent).into());
        }
        let recorded = self.recorded.lock().unwrap();
        let input = recorded.last().ok_or("no STT request")?;
        let input = if input.starts_with(b"RIFF") { &input[44..] } else { &input[..] };
        if mic != Some((input.len() / 2, hash(input))) {
            return Err(format!("microphone mismatch: {mic:?}, {} {}", input.len() / 2,
                hash(input)).into());
        }
        if play != Some((self.pcm.len() / 2, hash(&self.pcm))) {
            return Err(format!("playback mismatch: {play:?}, {} {}", self.pcm.len() / 2,
                hash(&self.pcm)).into());
        }
        Ok(())
    }

    async fn notice(&mut self, phrase: &str) -> Result<(), Error> {
        *self.text.lock().unwrap() = phrase.into();
        self.command("press")?;
        self.wait("voice 2 0", 10).await?;
        let start = self.wait("speak ", 15).await?;
        let fields: Vec<_> = start.split_whitespace().collect();
        if fields.len() != 3 || fields[2] != "0" {
            return Err(format!("expected notice turn 0: {start}").into());
        }
        self.wait("voice 4 0", 15).await?;
        let play = self.wait("play ", 15).await?;
        let fields: Vec<_> = play.split_whitespace().collect();
        if fields.len() != 4 || fields[2].parse::<usize>()? != self.pcm.len() / 2 ||
            fields[3].parse::<u32>()? != hash(&self.pcm) {
            return Err(format!("notice audio mismatch: {play}").into());
        }
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            let value = self.next(deadline, "notice IDLE after drain").await?;
            if value.starts_with("voice 3 ") {
                return Err(format!("notice returned to THINKING: {value}").into());
            }
            if value == "voice 1 0" {
                break;
            }
        }
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            match timeout(deadline.saturating_duration_since(Instant::now()), self.rx.recv()).await {
                Err(_) => break,
                Ok(Some(value)) if value.starts_with("voice 3 ") => {
                    return Err(format!("notice returned to THINKING after idle: {value}").into());
                }
                Ok(Some(value)) => {
                    println!("{value}");
                    self.recent.push_back(value);
                }
                Ok(None) => return Err("peer closed after notice".into()),
            }
        }
        Ok(())
    }

    async fn scenario_five(&mut self, store: &Store) -> Result<(), Error> {
        println!("scenario 5");
        store.upsert_attention(&Attention {
            id: 0, node: "esp-test".into(), session: "demo".into(), kind: "finished".into(),
            title: "task".into(), cwd: "/tmp".into(), detail: Some("task finished".into()),
            question_id: None, options: None, since: now(), created_at: now(), updated_at: now(),
            resolved_at: None, resolution: None,
        })?;
        self.notice("dime las notificaciones").await?;
        self.notice("vale").await?;
        *self.text.lock().unwrap() = "hello".into();
        self.full_turn(false).await
    }

    async fn scenario_six(&mut self) -> Result<(), Error> {
        println!("scenario 6");
        self.command("press")?;
        self.wait("voice 2 0", 10).await?;
        self.wait("voice 4 0", 15).await?;
        self.wait("progress ", 10).await?;
        let deadline = Instant::now() + Duration::from_secs(5);
        let server = self.server.take().ok_or("daemon missing")?;
        timeout(deadline.saturating_duration_since(Instant::now()), server.shutdown())
            .await.map_err(|_| "timed out shutting down daemon while speaking")?;
        let mut stopped = false;
        loop {
            let value = self.next(deadline, "player stop and OFFLINE after shutdown").await?;
            if value.starts_with("stop ") {
                stopped = true;
            }
            if value == "voice 0 5" {
                break;
            }
        }
        if !stopped {
            return Err("daemon shutdown did not stop playback".into());
        }
        let server = serve::start(Config { state_dir: self.dir.clone(), listen: self.address })
            .await?;
        attach_brain(&server);
        self.server = Some(server);
        self.wait("voice 1 0", 30).await?;
        self.full_turn(false).await
    }

    async fn silence(&mut self) -> Result<(), Error> {
        println!("scenario 2");
        let before = self.requests();
        self.command("mic silence")?;
        self.command("press")?;
        self.wait("voice 2 0", 10).await?;
        let start = Instant::now();
        let deadline = start + Duration::from_secs(9);
        let mut mic_off = false;
        loop {
            let value = self.next(deadline, "silence microphone off and NOTHING_HEARD").await?;
            if value == "voice 3 0" || value.starts_with("transcript ") {
                return Err(format!("unexpected silence event: {value}").into());
            }
            if value.starts_with("mic ") && value != "mic on" && value != "mic 500ms" {
                let samples: usize = value.split_whitespace().nth(1).ok_or("mic count")?.parse()?;
                if !(94400..=97600).contains(&samples) {
                    return Err(format!("silence duration unexpected: {samples} samples").into());
                }
                mic_off = true;
            }
            if value == "voice 1 2" {
                break;
            }
        }
        if !mic_off || self.requests() != before {
            return Err("silence did not stop microphone or issued STT".into());
        }
        self.command("mic speech")?;
        self.full_turn(false).await?;
        if self.requests() != before + 1 {
            return Err("silence produced an unexpected STT request".into());
        }
        Ok(())
    }

    async fn interrupt(&mut self) -> Result<(), Error> {
        println!("scenario 3");
        self.command("press")?;
        self.wait("voice 2 0", 10).await?;
        self.wait("voice 4 0", 15).await?;
        let progress = self.wait("progress ", 10).await?;
        let id: u32 = progress.split_whitespace().nth(1).ok_or("progress stream")?.parse()?;
        let when = Instant::now();
        self.command("press")?;
        let deadline = when + Duration::from_millis(200);
        let stop = loop {
            let value = self.next(deadline, "player stop after interrupt").await?;
            if value.starts_with("stop ") {
                break value;
            }
        };
        let fields: Vec<_> = stop.split_whitespace().collect();
        let stopped_id: u32 = fields[1].parse()?;
        let played: usize = fields[2].parse()?;
        if stopped_id != id || !(8000..64000).contains(&played) {
            return Err(format!("bad interruption: {stop}").into());
        }
        self.stopped = Some(id);
        self.wait("voice 2 0", 10).await?;
        self.full_turn(true).await
    }

    async fn cancel_recording(&mut self) -> Result<(), Error> {
        println!("scenario 4");
        let before = self.requests();
        self.command("press")?;
        self.wait("voice 2 0", 10).await?;
        self.wait("mic 500ms", 10).await?;
        self.command("press")?;
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut stopped = false;
        loop {
            let value = self.next(deadline, "recording cancel and IDLE").await?;
            if value == "voice 3 0" || value.starts_with("transcript ") {
                return Err(format!("unexpected cancel event: {value}").into());
            }
            if value.starts_with("mic ") && value != "mic on" && value != "mic 500ms" {
                stopped = true;
            }
            if value == "voice 1 0" {
                break;
            }
        }
        if !stopped || self.requests() != before {
            return Err("cancel failed to stop microphone or sent STT".into());
        }
        self.full_turn(false).await?;
        if self.requests() != before + 1 {
            return Err("cancel produced an unexpected STT request".into());
        }
        Ok(())
    }
}

fn attach_brain(server: &serve::ServeHandle) {
    let (brain, fake) = tokio::io::duplex(8192);
    let (read, write) = tokio::io::split(brain);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(read, write));
    tokio::spawn(async move {
        let (read, mut write) = tokio::io::split(fake);
        let mut lines = tokio::io::BufReader::new(read).lines();
        while let Ok(Some(line)) = lines.next_line().await {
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
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Error> {
    let started = Instant::now();
    let (port, recorded, pcm, text) = speech().await?;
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
    attach_brain(&server);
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
    let identity = timeout(Duration::from_secs(30), rx.recv()).await
        .map_err(|_| "timed out waiting for peer identity; no lines seen")?
        .ok_or("peer stdout closed waiting for identity")?;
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


    let mut harness = Harness {
        peer, rx, address: server.local_addr, server: Some(server), dir, _tmp: tmp,
        recorded, pcm, text,
        recent: std::collections::VecDeque::new(), stopped: None,
    };
    harness.wait("voice 1 0", 30).await?;
    println!("scenario 1");
    harness.full_turn(false).await?;
    harness.silence().await?;
    harness.interrupt().await?;
    harness.cancel_recording().await?;
    harness.scenario_five(&store).await?;
    harness.scenario_six().await?;
    harness.command("quit")?;
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(status) = harness.peer.0.try_wait()? {
            if !status.success() {
                return Err(format!("voice peer exited: {status}").into());
            }
            break;
        }
        if Instant::now() >= deadline {
            return Err("timed out waiting for voice peer exit".into());
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    harness.server.take().unwrap().shutdown().await;
    println!("voice interop scenarios 1-6 passed in {:?}", started.elapsed());
    Ok(())
}
