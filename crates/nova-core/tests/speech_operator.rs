#![cfg(unix)]
use nova_core::daemon::{init, serve::{self, Config}};
use std::{io::{BufRead, BufReader, Write}, os::unix::net::UnixStream, time::Duration};
use serde_json::{json, Value};

fn request(dir: &std::path::Path, value: Value) -> Vec<Value> {
    let mut socket = UnixStream::connect(dir.join("operator.sock")).unwrap();
    socket.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    writeln!(socket, "{value}").unwrap();
    let mut events = Vec::new();
    for line in BufReader::new(socket).lines() {
        let event: Value = serde_json::from_str(&line.unwrap()).unwrap();
        let terminal = event.get("ok").is_some();
        events.push(event);
        if terminal { break; }
    }
    events
}

#[tokio::test(flavor = "multi_thread")]
async fn unavailable_and_invalid_wav() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("state");
    init::init(&dir, &["127.0.0.1".into()], 100).unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("tcp://{}", listener.local_addr().unwrap());
    drop(listener);
    std::fs::write(dir.join("speech.json"), json!({"tts":{"endpoint":endpoint}}).to_string()).unwrap();
    let server = serve::start(Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
    let events = request(&dir, json!({"id":1,"op":"speech","action":"tts","text":"hola"}));
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["id"], 1); assert_eq!(events[0]["ok"], false); assert_eq!(events[0]["error"]["code"], "unavailable");
    let wav = tmp.path().join("bad.wav"); std::fs::write(&wav, b"not wav").unwrap();
    let events = request(&dir, json!({"id":2,"op":"speech","action":"stt","path":wav}));
    assert_eq!(events.len(), 1); assert_eq!(events[0]["id"], 2); assert_eq!(events[0]["ok"], false); assert_eq!(events[0]["error"]["code"], "invalid");
    server.shutdown().await;
}

fn wav(rate: u32, samples: &[i16]) -> Vec<u8> {
    let size = (samples.len() * 2) as u32;
    let mut out = Vec::new();
    out.extend_from_slice(b"RIFF"); out.extend_from_slice(&(36 + size).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt "); out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&rate.to_le_bytes()); out.extend_from_slice(&(rate * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes()); out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data"); out.extend_from_slice(&size.to_le_bytes());
    for sample in samples { out.extend_from_slice(&sample.to_le_bytes()); }
    out
}

#[tokio::test(flavor = "multi_thread")]
async fn invalid_wav_formats_and_bounds() {
    let tmp = tempfile::tempdir().unwrap(); let dir = tmp.path().join("state");
    init::init(&dir, &["127.0.0.1".into()], 100).unwrap();
    let server = serve::start(Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
    let path = tmp.path().join("bad.wav");
    let fifo = tmp.path().join("input.fifo");
    rustix::fs::mknodat(rustix::fs::CWD, &fifo, rustix::fs::FileType::Fifo, rustix::fs::Mode::from_bits_truncate(0o600), 0).unwrap();
    let start = std::time::Instant::now();
    let response = request(&dir, json!({"id":8,"op":"speech","action":"stt","path":fifo}));
    assert!(start.elapsed() < Duration::from_secs(2));
    assert_eq!(response.len(), 1); assert_eq!(response[0]["id"], 8); assert_eq!(response[0]["ok"], false); assert_eq!(response[0]["error"]["code"], "invalid");
    let mut non_pcm = wav(16000, &[1, 2]); non_pcm[20..22].copy_from_slice(&3u16.to_le_bytes());
    let mut stereo = wav(16000, &[1, 2]); stereo[22..24].copy_from_slice(&2u16.to_le_bytes());
    let oversized = vec![0; 3_000_001];
    let too_long = wav(8000, &vec![0; 8000 * 30 + 1]);
    for input in [non_pcm, stereo, oversized, too_long] {
        std::fs::write(&path, input).unwrap();
        let response = request(&dir, json!({"id":7,"op":"speech","action":"stt","path":path}));
        assert_eq!(response.len(), 1); assert_eq!(response[0]["id"], 7); assert_eq!(response[0]["ok"], false); assert_eq!(response[0]["error"]["code"], "invalid");
    }
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn stt_resamples_mono_wav() {
    use std::io::Read;
    let tmp = tempfile::tempdir().unwrap(); let dir = tmp.path().join("state");
    init::init(&dir, &["127.0.0.1".into()], 100).unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    std::fs::write(dir.join("speech.json"), json!({"stt":{"endpoint":format!("tcp://{}", listener.local_addr().unwrap())}}).to_string()).unwrap();
    let server = serve::start(Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
    let fake = std::thread::spawn(move || {
        let until = std::time::Instant::now() + Duration::from_secs(3);
        let mut stream = loop { match listener.accept() { Ok((s, _)) => break s, Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && std::time::Instant::now() < until => std::thread::sleep(Duration::from_millis(5)), Err(_) => return None } };
        stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap()); let mut data = Vec::new(); let mut kinds = Vec::new();
        loop { let mut line = String::new(); reader.read_line(&mut line).unwrap(); let event: Value = serde_json::from_str(&line).unwrap(); let kind = event["type"].as_str().unwrap().to_string(); let mut payload = vec![0; event["payload_length"].as_u64().unwrap_or(0) as usize]; reader.read_exact(&mut payload).unwrap(); if kind == "audio-chunk" { data.extend(payload); } kinds.push(kind.clone()); if kind == "audio-stop" { break; } }
        writeln!(stream, "{}", json!({"type":"transcript","data":{"text":"hola"}})).unwrap(); Some((kinds, data))
    });
    let path = tmp.path().join("in.wav"); std::fs::write(&path, wav(8000, &[1000; 320])).unwrap();
    let events = request(&dir, json!({"id":9,"op":"speech","action":"stt","path":path,"language":"es"}));
    let got = fake.join().unwrap(); server.shutdown().await;
    assert_eq!(events, vec![json!({"id":9,"event":"transcript","text":"hola"}), json!({"id":9,"ok":true,"event":"done"})]);
    let (kinds, data) = got.unwrap(); assert_eq!(kinds, ["transcribe", "audio-start", "audio-chunk", "audio-chunk", "audio-stop"]); assert_eq!(data.len(), 1280); assert!(data.chunks_exact(2).all(|s| s == [232, 3]));
}

#[tokio::test(flavor = "multi_thread")]
async fn stt_operator_language_defaults_to_spanish_and_preserves_explicit_english() {
    use std::io::Read;
    let tmp = tempfile::tempdir().unwrap(); let dir = tmp.path().join("state");
    init::init(&dir, &["127.0.0.1".into()], 100).unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    std::fs::write(dir.join("speech.json"), json!({"stt":{"endpoint":format!("tcp://{}", listener.local_addr().unwrap())}}).to_string()).unwrap();
    let server = serve::start(Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
    let fake = std::thread::spawn(move || {
        let mut languages = Vec::new();
        for _ in 0..2 {
            let (mut stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            loop {
                let mut line = String::new(); reader.read_line(&mut line).unwrap();
                let event: Value = serde_json::from_str(&line).unwrap();
                if event["type"] == "transcribe" { languages.push(event["data"]["language"].clone()); }
                let mut payload = vec![0; event["payload_length"].as_u64().unwrap_or(0) as usize]; reader.read_exact(&mut payload).unwrap();
                if event["type"] == "audio-stop" { break; }
            }
            writeln!(stream, "{}", json!({"type":"transcript","data":{"text":"hola"}})).unwrap();
        }
        languages
    });
    let path = tmp.path().join("in.wav"); std::fs::write(&path, wav(16000, &[1, 2])).unwrap();
    for input in [json!({"id":9,"op":"speech","action":"stt","path":path}), json!({"id":9,"op":"speech","action":"stt","path":path,"language":"en"})] {
        assert_eq!(request(&dir, input), vec![json!({"id":9,"event":"transcript","text":"hola"}), json!({"id":9,"ok":true,"event":"done"})]);
    }
    let languages = fake.join().unwrap(); server.shutdown().await;
    assert_eq!(languages, [json!("es"), json!("en")]);
}

#[tokio::test(flavor = "multi_thread")]
async fn tts_stream_errors_end_without_done() {
    let tmp = tempfile::tempdir().unwrap(); let dir = tmp.path().join("state");
    init::init(&dir, &["127.0.0.1".into()], 100).unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    std::fs::write(dir.join("speech.json"), json!({"tts":{"endpoint":format!("tcp://{}", listener.local_addr().unwrap())}}).to_string()).unwrap();
    let server = serve::start(Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
    let fake = std::thread::spawn(move || {
        for case in 0..3 {
            let (mut socket, _) = listener.accept().unwrap(); socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut line = String::new(); BufReader::new(&socket).read_line(&mut line).unwrap();
            writeln!(socket, "{}", json!({"type":"audio-start","data":{"rate":100,"width":2,"channels":1}})).unwrap();
            if case == 1 { writeln!(socket, "not-json").unwrap(); }
            if case == 2 { writeln!(socket, "{}", json!({"type":"audio-chunk","payload_length":12002})).unwrap(); socket.write_all(&vec![0; 12002]).unwrap(); }
        }
    });
    for _ in 0..3 {
        let events = request(&dir, json!({"id":12,"op":"speech","action":"tts","text":"hello"}));
        assert_eq!(events.last().unwrap()["id"], 12); assert_eq!(events.last().unwrap()["ok"], false);
        assert_eq!(events.last().unwrap()["error"]["code"], "internal");
        assert!(events.iter().all(|e| e["event"] != "done"));
    }
    fake.join().unwrap(); server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn tts_emits_audio_before_piper_stops() {
    let tmp = tempfile::tempdir().unwrap(); let dir = tmp.path().join("state");
    init::init(&dir, &["127.0.0.1".into()], 100).unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    std::fs::write(dir.join("speech.json"), json!({"tts":{"endpoint":format!("tcp://{}", listener.local_addr().unwrap())}}).to_string()).unwrap();
    let server = serve::start(Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
    let (release, wait) = std::sync::mpsc::channel();
    let fake = std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap(); socket.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        let mut line = String::new(); BufReader::new(&socket).read_line(&mut line).unwrap(); let event: Value = serde_json::from_str(&line).unwrap(); assert_eq!(event["type"], "synthesize");
        writeln!(socket, "{}", json!({"type":"audio-start","data":{"rate":16000,"width":2,"channels":1}})).unwrap();
        writeln!(socket, "{}", json!({"type":"audio-chunk","payload_length":4})).unwrap(); socket.write_all(&[1, 0, 255, 255]).unwrap();
        let _ = wait.recv_timeout(Duration::from_secs(3)); let _ = writeln!(socket, "{}", json!({"type":"audio-stop"}));
    });
    let mut socket = UnixStream::connect(dir.join("operator.sock")).unwrap(); socket.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
    writeln!(socket, "{}", json!({"id":1,"op":"speech","action":"tts","text":"hello"})).unwrap();
    let mut reader = BufReader::new(socket); let mut line = String::new(); let result = reader.read_line(&mut line);
    let _ = release.send(()); fake.join().unwrap(); server.shutdown().await;
    assert!(result.is_ok(), "audio was not emitted before Piper completed: {result:?}");
    let event: Value = serde_json::from_str(&line).unwrap(); assert_eq!(event, json!({"id":1,"event":"audio","rate":16000,"data":"AQD//w=="}));
}
