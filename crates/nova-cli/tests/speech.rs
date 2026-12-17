#![cfg(unix)]
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::process::Command;

#[test]
fn tts_then_stt_wav_round_trip() {
    let tmp = tempfile::tempdir().unwrap();
    let wav = tmp.path().join("speech.wav");
    let listener = UnixListener::bind(tmp.path().join("operator.sock")).unwrap();
    listener.set_nonblocking(true).unwrap();
    let server = std::thread::spawn(move || {
        let mut requests = Vec::new();
        for response in [
            "{\"id\":1,\"event\":\"audio\",\"rate\":16000,\"data\":\"AQD//w==\"}\n{\"id\":1,\"ok\":true,\"event\":\"done\"}\n",
            "{\"id\":1,\"event\":\"transcript\",\"text\":\"hola\"}\n{\"id\":1,\"ok\":true,\"event\":\"done\"}\n",
        ] {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            let mut socket = loop {
                match listener.accept() {
                    Ok((socket, _)) => break socket,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && std::time::Instant::now() < deadline => std::thread::sleep(std::time::Duration::from_millis(10)),
                    Err(_) => return requests,
                }
            };
            let mut line = String::new();
            BufReader::new(&socket).read_line(&mut line).unwrap();
            requests.push(serde_json::from_str::<serde_json::Value>(&line).unwrap());
            socket.write_all(response.as_bytes()).unwrap();
        }
        requests
    });
    let output = Command::new(env!("CARGO_BIN_EXE_nova"))
        .arg("--state-dir").arg(tmp.path()).args(["speech", "tts", "hola", "-o"]).arg(&wav)
        .args(["--language", "es", "--voice", "custom"]).output().unwrap();
    let tts_ok = output.status.success();
    let stt = if tts_ok {
        Some(Command::new(env!("CARGO_BIN_EXE_nova"))
            .arg("--state-dir").arg(tmp.path()).args(["speech", "stt"]).arg(&wav)
            .args(["--language", "es"]).output().unwrap())
    } else { None };
    let requests = server.join().unwrap();
    assert!(tts_ok, "tts failed: {}", String::from_utf8_lossy(&output.stderr));
    assert!(output.stdout.is_empty());
    assert!(output.stderr.is_empty());
    let bytes = std::fs::read(&wav).unwrap();
    assert_eq!(&bytes[..4], b"RIFF");
    assert_eq!(&bytes[8..12], b"WAVE");
    assert_eq!(&bytes[bytes.len()-4..], &[1, 0, 255, 255]);
    let stt = stt.unwrap();
    assert_eq!(stt.status.code(), Some(0));
    assert_eq!(stt.stdout, b"hola\n");
    assert!(stt.stderr.is_empty());
    assert_eq!(requests[0], serde_json::json!({"id":1,"op":"speech","action":"tts","text":"hola","language":"es","voice":"custom"}));
    assert_eq!(requests[1], serde_json::json!({"id":1,"op":"speech","action":"stt","path":wav,"language":"es"}));
}

#[tokio::test(flavor = "multi_thread")]
async fn real_core_speech_errors_are_reported() {
    use nova_core::daemon::{init, serve::{self, Config}};
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("state");
    init::init(&dir, &["127.0.0.1".into()], 100).unwrap();
    let absent = tokio::net::TcpSocket::new_v4().unwrap();
    absent.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let endpoint = format!("tcp://{}", absent.local_addr().unwrap());
    std::fs::write(dir.join("speech.json"), serde_json::json!({"stt":{"endpoint":endpoint},"tts":{"endpoint":endpoint}}).to_string()).unwrap();
    let server = serve::start(Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
    let wav = tmp.path().join("bad.wav");
    std::fs::write(&wav, b"not a wav").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_nova")).arg("--state-dir").arg(&dir).args(["speech", "stt"]).arg(&wav).output().unwrap();
    assert!(!output.status.success()); assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("speech invalid:"), "{}", String::from_utf8_lossy(&output.stderr));
    let output = Command::new(env!("CARGO_BIN_EXE_nova")).arg("--state-dir").arg(&dir).args(["speech", "tts", "hello", "-o"]).arg(tmp.path().join("out.wav")).output().unwrap();
    assert!(!output.status.success()); assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("speech unavailable:"), "{}", String::from_utf8_lossy(&output.stderr));
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn real_core_wyoming_round_trip() {
    use nova_core::daemon::{init, serve::{self, Config}};
    use std::{io::Read, net::TcpListener};
    let tmp = tempfile::tempdir().unwrap(); let dir = tmp.path().join("state");
    init::init(&dir, &["127.0.0.1".into()], 100).unwrap();
    let stt = TcpListener::bind("127.0.0.1:0").unwrap(); let tts = TcpListener::bind("127.0.0.1:0").unwrap();
    std::fs::write(dir.join("speech.json"), serde_json::json!({"stt":{"endpoint":format!("tcp://{}", stt.local_addr().unwrap())},"tts":{"endpoint":format!("tcp://{}", tts.local_addr().unwrap())}}).to_string()).unwrap();
    let server = serve::start(Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
    let fake_tts = std::thread::spawn(move || {
        let (mut socket, _) = tts.accept().unwrap(); socket.set_read_timeout(Some(std::time::Duration::from_secs(5))).unwrap();
        let mut line = String::new(); BufReader::new(&socket).read_line(&mut line).unwrap();
        let request: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(request["type"], "synthesize"); assert_eq!(request["data"]["text"], "hola"); assert_eq!(request["data"]["voice"]["name"], "custom");
        write!(socket, "{{\"type\":\"audio-start\",\"data\":{{\"rate\":16000,\"width\":2,\"channels\":1}}}}\n{{\"type\":\"audio-chunk\",\"payload_length\":4}}\n").unwrap();
        socket.write_all(&[1, 0, 255, 255]).unwrap(); writeln!(socket, "{{\"type\":\"audio-stop\"}}").unwrap();
    });
    let fake_stt = std::thread::spawn(move || {
        let (socket, _) = stt.accept().unwrap(); socket.set_read_timeout(Some(std::time::Duration::from_secs(5))).unwrap();
        let mut reader = BufReader::new(socket); let mut samples = Vec::new();
        loop {
            let mut line = String::new(); reader.read_line(&mut line).unwrap(); let event: serde_json::Value = serde_json::from_str(&line).unwrap();
            let mut payload = vec![0; event["payload_length"].as_u64().unwrap_or(0) as usize]; reader.read_exact(&mut payload).unwrap();
            if event["type"] == "transcribe" { assert_eq!(event["data"]["language"], "es"); }
            if event["type"] == "audio-chunk" { samples.extend(payload); }
            if event["type"] == "audio-stop" { break; }
        }
        assert_eq!(samples, [1, 0, 255, 255]);
        writeln!(reader.get_mut(), "{{\"type\":\"transcript\",\"data\":{{\"text\":\"hola fake\"}}}}").unwrap();
    });
    let wav = tmp.path().join("out.wav");
    let output = Command::new(env!("CARGO_BIN_EXE_nova")).arg("--state-dir").arg(&dir).args(["speech", "tts", "hola", "-o"]).arg(&wav).args(["--language", "es", "--voice", "custom"]).output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr)); assert!(output.stdout.is_empty()); assert!(output.stderr.is_empty());
    let output = Command::new(env!("CARGO_BIN_EXE_nova")).arg("--state-dir").arg(&dir).args(["speech", "stt"]).arg(&wav).args(["--language", "es"]).output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr)); assert_eq!(output.stdout, b"hola fake\n"); assert!(output.stderr.is_empty());
    fake_tts.join().unwrap(); fake_stt.join().unwrap(); server.shutdown().await;
}
