use super::*;
use serde_json::json;
use tokio::{io::BufReader, net::TcpListener};
use super::wyoming::{read_event, write_event};

async fn listener() -> (TcpListener, String) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("tcp://{}", listener.local_addr().unwrap());
    (listener, endpoint)
}

#[tokio::test]
async fn stt_sequence_and_transcript() {
    let (listener, endpoint) = listener().await;
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (r, mut w) = stream.into_split();
        let mut r = BufReader::new(r);
        let e = read_event(&mut r).await.unwrap();
        assert_eq!(e.kind, "transcribe"); assert_eq!(e.data, json!({"language":"es"}));
        let e = read_event(&mut r).await.unwrap();
        assert_eq!(e.kind, "audio-start"); assert_eq!(e.data, json!({"rate":16000,"width":2,"channels":1}));
        for _ in 0..2 {
            let e = read_event(&mut r).await.unwrap();
            assert_eq!(e.kind, "audio-chunk"); assert_eq!(e.data, json!({"rate":16000,"width":2,"channels":1}));
            assert_eq!(e.payload.len(), 640); assert_eq!(e.payload, vec![0; 640]);
        }
        assert_eq!(read_event(&mut r).await.unwrap().kind, "audio-stop");
        write_event(&mut w, "future-event", json!({}), &[1, 2]).await.unwrap();
        write_event(&mut w, "transcript", json!({"text":"hola"}), &[]).await.unwrap();
    });
    let stt = Stt::Wyoming(WyomingStt::new(endpoint));
    assert_eq!(stt.transcribe(&Pcm { rate: 16000, samples: vec![0; 640] }, Some("es")).await.unwrap().text, "hola");
    server.await.unwrap();
}

#[tokio::test]
async fn streaming_explicit_language_keeps_default_voice_and_explicit_voice_wins() {
    for (voice, expected) in [(None, "em_alex"), (Some("custom"), "custom")] {
        let (listener, endpoint) = listener().await;
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (r, mut w) = stream.into_split();
            let event = read_event(&mut BufReader::new(r)).await.unwrap();
            assert_eq!(event.kind, "synthesize");
            assert_eq!(event.data["voice"]["name"], expected);
            write_event(&mut w, "audio-start", json!({"rate":16000,"width":2,"channels":1}), &[]).await.unwrap();
            write_event(&mut w, "audio-stop", json!({}), &[]).await.unwrap();
        });
        let mut config = config::TtsConfig::default(); config.endpoint = endpoint;
        config.voices.insert("es".into(), "em_alex".into());
        config.voices.insert("en".into(), "english".into());
        let tts = Tts::Wyoming(WyomingTts::new(config));
        let (tx, _rx) = tokio::sync::mpsc::channel(4);
        tts.synthesize_stream("hello", Some("en"), voice, tx).await.unwrap();
        server.await.unwrap();
    }
}

#[tokio::test]
async fn tts_sequence_and_resampling() {
    let (listener, endpoint) = listener().await;
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (r, mut w) = stream.into_split();
        let mut r = BufReader::new(r);
        let e = read_event(&mut r).await.unwrap();
        assert_eq!(e.kind, "synthesize"); assert_eq!(e.data, json!({"text":"hola", "voice":{"name":"es_ES-davefx-medium"}}));
        write_event(&mut w, "audio-start", json!({"rate":22050,"width":2,"channels":1}), &[]).await.unwrap();
        let chunk: Vec<u8> = (0..11025).flat_map(|_| 1000i16.to_le_bytes()).collect();
        for _ in 0..2 { write_event(&mut w, "audio-chunk", json!({}), &chunk).await.unwrap(); }
        write_event(&mut w, "audio-stop", json!({}), &[]).await.unwrap();
    });
    let mut config = config::TtsConfig::default(); config.endpoint = endpoint;
    let pcm = Tts::Wyoming(WyomingTts::new(config)).synthesize("hola", Some("es"), None).await.unwrap();
    assert_eq!(pcm.rate, 16000); assert_eq!(pcm.samples.len(), 16000); assert!(pcm.samples.iter().all(|&s| s == 1000));
    server.await.unwrap();
}

#[tokio::test]
async fn streaming_matches_buffered_across_chunk_boundaries() {
    let input: Vec<i16> = (0..10000).map(|i| ((i * 1777 % 50000) as i32 - 25000) as i16).collect();
    let expected = resample::resample_s16(&input, 22050, 16000);
    for size in [1, 7, 513, 2048] {
        let (listener, endpoint) = listener().await;
        let source = input.clone();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap(); let (r, mut w) = stream.into_split();
            let _ = read_event(&mut BufReader::new(r)).await.unwrap();
            write_event(&mut w, "audio-start", json!({"rate":22050,"width":2,"channels":1}), &[]).await.unwrap();
            for chunk in source.chunks(size) {
                let bytes: Vec<u8> = chunk.iter().flat_map(|x| x.to_le_bytes()).collect();
                write_event(&mut w, "audio-chunk", json!({}), &bytes).await.unwrap();
            }
            write_event(&mut w, "audio-stop", json!({}), &[]).await.unwrap();
        });
        let mut config = config::TtsConfig::default(); config.endpoint = endpoint;
        let tts = Tts::Wyoming(WyomingTts::new(config));
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        let (result, samples) = tokio::join!(tts.synthesize_stream("hello", None, None, tx), async {
            let mut samples = Vec::new(); while let Some(pcm) = rx.recv().await { assert_eq!(pcm.rate, 16000); samples.extend(pcm.samples); } samples
        });
        result.unwrap(); server.await.unwrap();
        assert_eq!(samples.len(), expected.len(), "chunk size {size}");
        for (i, (&a, &b)) in samples.iter().zip(&expected).enumerate() { assert!((a as i32 - b as i32).abs() <= 1, "chunk size {size}, sample {i}: {a} != {b}"); }
    }
}

#[tokio::test]
async fn streaming_tts_backpressure_does_not_consume_idle_timeout() {
    let (listener, endpoint) = listener().await;
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (r, mut w) = stream.into_split();
        let _ = read_event(&mut BufReader::new(r)).await.unwrap();
        write_event(&mut w, "audio-start", json!({"rate":16000,"width":2,"channels":1}), &[]).await.unwrap();
        for _ in 0..6 { write_event(&mut w, "audio-chunk", json!({}), &[0; 320]).await.unwrap(); }
        write_event(&mut w, "audio-stop", json!({}), &[]).await.unwrap();
    });
    let mut config = config::TtsConfig::default(); config.endpoint = endpoint;
    let tts = Tts::Wyoming(WyomingTts::new(config));
    let (tx, mut rx) = tokio::sync::mpsc::channel(1);
    let producer = tokio::spawn(async move { tts.synthesize_stream("hello", None, None, tx).await });
    let mut samples = rx.recv().await.unwrap().samples.len();
    tokio::time::pause();
    tokio::time::advance(std::time::Duration::from_secs(21)).await;
    while let Some(pcm) = rx.recv().await { samples += pcm.samples.len(); }
    producer.await.unwrap().unwrap();
    assert_eq!(samples, 960);
    server.await.unwrap();
}

#[tokio::test]
async fn streaming_tts_accepts_more_than_sixty_seconds() {
    let (listener, endpoint) = listener().await;
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap(); let (r, mut w) = stream.into_split();
        let _ = read_event(&mut BufReader::new(r)).await.unwrap();
        write_event(&mut w, "audio-start", json!({"rate":100,"width":2,"channels":1}), &[]).await.unwrap();
        write_event(&mut w, "audio-chunk", json!({}), &vec![0; 12200]).await.unwrap();
        write_event(&mut w, "audio-stop", json!({}), &[]).await.unwrap();
    });
    let mut config = config::TtsConfig::default(); config.endpoint = endpoint;
    let tts = Tts::Wyoming(WyomingTts::new(config));
    let (tx, mut rx) = tokio::sync::mpsc::channel(4);
    let (result, samples) = tokio::join!(tts.synthesize_stream("hello", None, None, tx), async {
        let mut n = 0; while let Some(pcm) = rx.recv().await { n += pcm.samples.len(); } n
    });
    result.unwrap(); assert_eq!(samples, 61 * 16000); server.await.unwrap();
}

#[test]
fn long_unbroken_unicode_token_is_split_without_loss() {
    let input = "ñ".repeat(4101);
    let chunks = tts::speech_chunks(&input, "es");
    assert_eq!(chunks.iter().map(|s| s.chars().count()).collect::<Vec<_>>(), vec![2000, 2000, 101]);
    assert_eq!(chunks.concat(), input);
}

#[tokio::test]
async fn streaming_tts_first_audio_deadline_ignores_non_audio_events() {
    let (listener, endpoint) = listener().await;
    let mut config = config::TtsConfig::default(); config.endpoint = endpoint;
    let tts = Tts::Wyoming(WyomingTts::new(config));
    let (tx, _rx) = tokio::sync::mpsc::channel(4);
    let client = tokio::spawn(async move { tts.synthesize_stream("hello", None, None, tx).await });
    let (stream, _) = listener.accept().await.unwrap();
    let (r, mut w) = stream.into_split();
    let _ = read_event(&mut BufReader::new(r)).await.unwrap();
    tokio::time::pause();
    write_event(&mut w, "audio-start", json!({"rate":16000,"width":2,"channels":1}), &[]).await.unwrap();
    tokio::task::yield_now().await;
    tokio::time::advance(std::time::Duration::from_secs(10)).await;
    write_event(&mut w, "future-event", json!({}), &[]).await.unwrap();
    tokio::task::yield_now().await;
    tokio::time::advance(std::time::Duration::from_secs(11)).await;
    tokio::task::yield_now().await;
    assert!(client.is_finished(), "non-audio events must not extend first-audio deadline");
    assert_eq!(client.await.unwrap().unwrap_err().code, "timeout");
}

#[tokio::test]
async fn streaming_tts_idle_deadline_ignores_non_audio_after_audio() {
    let (listener, endpoint) = listener().await;
    let mut config = config::TtsConfig::default(); config.endpoint = endpoint;
    let (tx, mut rx) = tokio::sync::mpsc::channel(4);
    let client = tokio::spawn(async move { Tts::Wyoming(WyomingTts::new(config)).synthesize_stream("hello", None, None, tx).await });
    let (stream, _) = listener.accept().await.unwrap();
    let (r, mut w) = stream.into_split();
    let _ = read_event(&mut BufReader::new(r)).await.unwrap();
    tokio::time::pause();
    write_event(&mut w, "audio-start", json!({"rate":16000,"width":2,"channels":1}), &[]).await.unwrap();
    write_event(&mut w, "audio-chunk", json!({}), &[0; 320]).await.unwrap();
    assert!(rx.recv().await.is_some());
    tokio::time::advance(std::time::Duration::from_secs(10)).await;
    write_event(&mut w, "future-event", json!({}), &[]).await.unwrap();
    tokio::task::yield_now().await;
    tokio::time::advance(std::time::Duration::from_secs(11)).await;
    tokio::task::yield_now().await;
    assert!(client.is_finished(), "non-audio events must not extend idle deadline");
    assert_eq!(client.await.unwrap().unwrap_err().code, "timeout");
}

#[tokio::test]
async fn streaming_tts_total_deadline_bounds_continuous_audio() {
    let (listener, endpoint) = listener().await;
    let mut config = config::TtsConfig::default(); config.endpoint = endpoint;
    let (tx, mut rx) = tokio::sync::mpsc::channel(4);
    let client = tokio::spawn(async move { Tts::Wyoming(WyomingTts::new(config)).synthesize_stream("hello", None, None, tx).await });
    let (stream, _) = listener.accept().await.unwrap();
    let (r, mut w) = stream.into_split();
    let _ = read_event(&mut BufReader::new(r)).await.unwrap();
    tokio::time::pause();
    write_event(&mut w, "audio-start", json!({"rate":16000,"width":2,"channels":1}), &[]).await.unwrap();
    for _ in 0..6 {
        write_event(&mut w, "audio-chunk", json!({}), &[0; 320]).await.unwrap();
        assert!(rx.recv().await.is_some());
        tokio::time::advance(std::time::Duration::from_secs(10)).await;
    }
    tokio::time::advance(std::time::Duration::from_secs(2)).await;
    tokio::task::yield_now().await;
    assert!(client.is_finished(), "short text must time out after its proportional deadline");
    assert_eq!(client.await.unwrap().unwrap_err().code, "timeout");
}

#[tokio::test]
async fn streaming_tts_total_deadline_scales_with_chunk_characters() {
    let (listener, endpoint) = listener().await;
    let mut config = config::TtsConfig::default(); config.endpoint = endpoint;
    let (tx, mut rx) = tokio::sync::mpsc::channel(4);
    let client = tokio::spawn(async move { Tts::Wyoming(WyomingTts::new(config)).synthesize_stream(&"ñ".repeat(1500), None, None, tx).await });
    let (stream, _) = listener.accept().await.unwrap();
    let (r, mut w) = stream.into_split();
    let _ = read_event(&mut BufReader::new(r)).await.unwrap();
    tokio::time::pause();
    write_event(&mut w, "audio-start", json!({"rate":16000,"width":2,"channels":1}), &[]).await.unwrap();
    for i in 0..26 {
        write_event(&mut w, "audio-chunk", json!({}), &[0; 320]).await.unwrap();
        assert!(rx.recv().await.is_some());
        tokio::time::advance(std::time::Duration::from_secs(10)).await;
        if i == 19 { assert!(!client.is_finished(), "long text needs more than 200 seconds"); }
    }
    tokio::time::advance(std::time::Duration::from_secs(1)).await;
    tokio::task::yield_now().await;
    assert!(client.is_finished(), "long text must still have a total deadline");
    assert_eq!(client.await.unwrap().unwrap_err().code, "timeout");
}

#[tokio::test]
async fn streaming_tts_total_deadline_covers_final_send() {
    let (listener, endpoint) = listener().await;
    let mut config = config::TtsConfig::default(); config.endpoint = endpoint;
    let (tx, _rx) = tokio::sync::mpsc::channel(1);
    tx.send(Pcm { rate: 16000, samples: vec![1] }).await.unwrap();
    let client = tokio::spawn(async move { Tts::Wyoming(WyomingTts::new(config)).synthesize_stream("hello", None, None, tx).await });
    let (stream, _) = listener.accept().await.unwrap();
    let (r, mut w) = stream.into_split();
    let _ = read_event(&mut BufReader::new(r)).await.unwrap();
    tokio::time::pause();
    write_event(&mut w, "audio-start", json!({"rate":16000,"width":2,"channels":1}), &[]).await.unwrap();
    write_event(&mut w, "audio-stop", json!({}), &[]).await.unwrap();
    tokio::task::yield_now().await;
    tokio::time::advance(std::time::Duration::from_secs(63)).await;
    tokio::task::yield_now().await;
    assert!(client.is_finished(), "blocked final send must observe the total deadline");
    assert_eq!(client.await.unwrap().unwrap_err().code, "timeout");
}

#[test]
fn config_defaults_invalid_and_loopback() {
    let dir = tempfile::tempdir().unwrap();
    let defaults = SpeechConfig::load(dir.path());
    assert_eq!(defaults.stt.endpoint, "tcp://127.0.0.1:10300");
    assert_eq!(defaults.tts.out_rate, 16000);
    std::fs::write(dir.path().join("speech.json"), "not json").unwrap();
    let fallback = SpeechConfig::load(dir.path());
    assert_eq!(serde_json::to_value(fallback).unwrap(), serde_json::to_value(SpeechConfig::default()).unwrap());
    for endpoint in ["tcp://192.0.2.1:1234", "http://127.0.0.1:1234", "tcp://example.com:1234", "tcp://127.0.0.1:0", "tcp://localhost:1234"] { assert!(!config::valid_endpoint(endpoint)); }
    for endpoint in ["tcp://127.0.0.1:1234", "tcp://127.12.3.4:1234", "tcp://[::1]:1234"] { assert!(config::valid_endpoint(endpoint)); }
    std::fs::write(dir.path().join("speech.json"), r#"{"stt":{"endpoint":"tcp://localhost:10301"},"tts":{"endpoint":"tcp://localhost:10201"}}"#).unwrap();
    let normalized = SpeechConfig::load(dir.path());
    assert_eq!(normalized.stt.endpoint, "tcp://127.0.0.1:10301");
    assert_eq!(normalized.tts.endpoint, "tcp://127.0.0.1:10201");
    std::fs::write(dir.path().join("speech.json"), r#"{"stt":{"endpoint":"tcp://192.0.2.1:10300"}}"#).unwrap();
    assert_eq!(SpeechConfig::load(dir.path()).stt.endpoint, "tcp://127.0.0.1:10300");
    std::fs::write(dir.path().join("speech.json"), r#"{"tts":{"endpoint":"tcp://127.0.0.1:10210","voices":{"es":"em_alex","en":"en_US-lessac-medium"}}}"#).unwrap();
    let live = SpeechConfig::load(dir.path());
    assert_eq!(live.tts.endpoint, "tcp://127.0.0.1:10210");
    assert_eq!(live.tts.voices[&live.tts.default_language], "em_alex");
    assert_eq!(tts::speech_chunks("See https://example.com", &live.tts.default_language), vec!["See el enlace"]);
}

#[test]
fn invalid_config_logs_warning() {
    const CHILD: &str = "NOVA_SPEECH_LOG_TEST_CHILD";
    if std::env::var_os(CHILD).is_some() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("speech.json"), "not json").unwrap();
        assert_eq!(SpeechConfig::load(dir.path()).tts.out_rate, 16000);
        return;
    }
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "services::speech::integration_tests::invalid_config_logs_warning", "--nocapture"])
        .env(CHILD, "1").output().unwrap();
    assert!(output.status.success());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("speech.json"), "{stderr}");
    assert!(stderr.contains("using defaults"), "{stderr}");
}

#[tokio::test]
async fn voice_selection_precedence() {
    let (listener, endpoint) = listener().await;
    let server = tokio::spawn(async move {
        for expected in ["custom", "es_ES-davefx-medium", "es_ES-davefx-medium", "es_ES-davefx-medium"] {
            let (stream, _) = listener.accept().await.unwrap(); let (r, mut w) = stream.into_split();
            let e = read_event(&mut BufReader::new(r)).await.unwrap();
            assert_eq!(e.data["voice"]["name"], expected);
            write_event(&mut w, "audio-start", json!({"rate":16000,"width":2,"channels":1}), &[]).await.unwrap();
            write_event(&mut w, "audio-stop", json!({}), &[]).await.unwrap();
        }
    });
    let mut config = config::TtsConfig::default(); config.endpoint = endpoint;
    config.voices.insert("en".into(), "en_US-lessac-medium".into());
    let tts = Tts::Wyoming(WyomingTts::new(config));
    for (text, lang, voice) in [("hello", Some("en"), Some("custom")), ("hello", Some("en"), None), ("hello", Some("fr"), None), ("hello", None, None)] {
        let pcm = tts.synthesize(text, lang, voice).await.unwrap(); assert_eq!(pcm.rate, 16000); assert!(pcm.samples.is_empty());
    }
    server.await.unwrap();
}

#[tokio::test]
async fn empty_normalized_text_skips_provider() {
    let mut config = config::TtsConfig::default(); config.endpoint = "tcp://127.0.0.1:1".into();
    let tts = Tts::Wyoming(WyomingTts::new(config));
    let (tx, mut rx) = tokio::sync::mpsc::channel(1);
    tts.synthesize_stream("🟢 ✅", Some("es"), None, tx).await.unwrap();
    assert!(rx.recv().await.is_none());
    assert!(tts.synthesize("🟢", Some("es"), None).await.unwrap().samples.is_empty());
}

#[tokio::test]
async fn error_bounds_and_refusal() {
    let endpoint = "tcp://127.0.0.1:1".to_string();
    let stt = Stt::Wyoming(WyomingStt::new(endpoint.clone()));
    let pcm = Pcm { rate: 16000, samples: vec![] };
    assert_eq!(stt.transcribe(&pcm, None).await.unwrap_err().code, "unavailable");
    assert_eq!(stt.transcribe(&Pcm { rate: 8000, samples: vec![] }, None).await.unwrap_err().code, "invalid");
    assert_eq!(stt.transcribe(&Pcm { rate: 16000, samples: vec![0; 480001] }, None).await.unwrap_err().code, "invalid");
    let mut config = config::TtsConfig::default(); config.endpoint = endpoint;
    let tts = Tts::Wyoming(WyomingTts::new(config));
    assert_eq!(tts.synthesize(&"é".repeat(2001), None, None).await.unwrap_err().code, "invalid");
    assert_eq!(tts.synthesize("hello", None, None).await.unwrap_err().code, "unavailable");
}

#[tokio::test]
async fn stt_timeout_without_reply() {
    let (listener, endpoint) = listener().await;
    let stt = Stt::Wyoming(WyomingStt::new(endpoint));
    let client = tokio::spawn(async move { stt.transcribe(&Pcm { rate: 16000, samples: vec![] }, None).await });
    let (stream, _) = listener.accept().await.unwrap();
    let mut reader = BufReader::new(stream);
    loop { if read_event(&mut reader).await.unwrap().kind == "audio-stop" { break; } }
    tokio::time::pause();
    tokio::time::advance(std::time::Duration::from_secs(14)).await;
    tokio::task::yield_now().await;
    assert!(!client.is_finished(), "short clips must have at least 15 seconds");
    tokio::time::advance(std::time::Duration::from_secs(2)).await;
    assert_eq!(client.await.unwrap().unwrap_err().code, "timeout");
}

#[tokio::test]
async fn stt_allows_processing_time_proportional_to_audio() {
    let (listener, endpoint) = listener().await;
    let stt = Stt::Wyoming(WyomingStt::new(endpoint));
    let client = tokio::spawn(async move { stt.transcribe(&Pcm { rate: 16000, samples: vec![0; 16 * 16000] }, None).await });
    let (stream, _) = listener.accept().await.unwrap();
    let (r, mut w) = stream.into_split();
    let mut reader = BufReader::new(r);
    let mut bytes = 0;
    loop {
        let event = read_event(&mut reader).await.unwrap();
        bytes += event.payload.len();
        if event.kind == "audio-stop" { break; }
    }
    assert_eq!(bytes, 16 * 32000);
    tokio::time::pause();
    tokio::time::advance(std::time::Duration::from_secs(16)).await;
    tokio::task::yield_now().await;
    assert!(!client.is_finished());
    write_event(&mut w, "transcript", json!({"text":"delayed"}), &[]).await.unwrap();
    assert_eq!(client.await.unwrap().unwrap().text, "delayed");
}

#[tokio::test]
async fn tts_rejects_output_over_sixty_seconds() {
    let (listener, endpoint) = listener().await;
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap(); let (r, mut w) = stream.into_split();
        let _ = read_event(&mut BufReader::new(r)).await.unwrap();
        write_event(&mut w, "audio-start", json!({"rate":100,"width":2,"channels":1}), &[]).await.unwrap();
        write_event(&mut w, "audio-chunk", json!({}), &vec![0; 12002]).await.unwrap();
    });
    let mut config = config::TtsConfig::default(); config.endpoint = endpoint;
    assert_eq!(Tts::Wyoming(WyomingTts::new(config)).synthesize("hello", None, None).await.unwrap_err().code, "internal");
    server.await.unwrap();
}

#[tokio::test]
async fn codec_bounds_merge_and_truncation() {
    let mut oversized = vec![b' '; 8192]; oversized.push(b'\n');
    assert_eq!(read_event(&mut BufReader::new(oversized.as_slice())).await.err().unwrap().kind(), std::io::ErrorKind::InvalidData);
    // No payload follows: InvalidData rather than EOF proves the header was rejected first.
    let header = b"{\"type\":\"chunk\",\"payload_length\":65537}\n";
    assert_eq!(read_event(&mut BufReader::new(header.as_slice())).await.err().unwrap().kind(), std::io::ErrorKind::InvalidData);
    let extra = br#"{"a":2,"b":3}"#;
    let input = format!("{{\"type\":\"example\",\"data\":{{\"a\":1}},\"data_length\":{}}}\n{}", extra.len(), std::str::from_utf8(extra).unwrap());
    let event = read_event(&mut BufReader::new(input.as_bytes())).await.unwrap();
    assert_eq!(event.data, json!({"a":2,"b":3}));
    for input in [b"{\"type\":\"x\"}".as_slice(), b"{\"type\":\"x\",\"payload_length\":2}\nX".as_slice(), b"{\"type\":\"x\",\"data_length\":5}\n{}".as_slice()] {
        assert_eq!(read_event(&mut BufReader::new(input)).await.err().unwrap().kind(), std::io::ErrorKind::UnexpectedEof);
    }
}
