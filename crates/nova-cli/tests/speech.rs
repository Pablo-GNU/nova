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
