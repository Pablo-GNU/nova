use nova_control_core::{pair, ConnState, ControlClient, VoiceCommandKind, VoiceEvent, VOICE_MAX_SECONDS, VOICE_SAMPLE_RATE};
use nova_link::{Acceptor, CertStatus, Config, Event, HelloPolicy};
use nova_pair::{connect, hex, App, Bundle};
use nova_pki::{Ca, PkiKey};
use nova_proto::*;
use std::{sync::Arc, time::{Duration, SystemTime, UNIX_EPOCH}};
use tokio::net::TcpListener;

const MAX_VOICE_REFS: usize = 16;

#[test]
fn unmatched_core_errors_emit_rate_limited_diagnostic() {
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "voice_roundtrip", "--nocapture"])
        .output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "voice fixture failed: {stderr}");
    assert!(stderr.contains("unmatched core error: denied: 0"), "missing diagnostic: {stderr}");
    assert_eq!(stderr.matches("unmatched core error:").count(), 1, "diagnostic must be rate-limited: {stderr}");
}

#[tokio::test]
async fn voice_roundtrip() {
    assert_eq!(VOICE_MAX_SECONDS, 30);
    assert_eq!(VOICE_SAMPLE_RATE, 16_000);
    tokio::time::timeout(Duration::from_secs(20), async {
        let tmp = tempfile::tempdir().unwrap();
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
        let ca = Ca::generate(now).unwrap();
        let key = PkiKey::generate().unwrap();
        let cert = ca.issue_server(&["127.0.0.1".into()], &key, now).unwrap();
        let tls = nova_pki::server_config(ca.cert_der(), vec![cert.der.into()], &key).unwrap();
        let acceptor = Acceptor::new(tls, ca.cert_der().to_vec(), Config::new("core"), Arc::new(|_| CertStatus::Valid));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let path = tmp.path().to_owned();
        let (tx, rx) = tokio::sync::oneshot::channel();
        let pairing = tokio::spawn(async move { pair(&path, "127.0.0.1:0".parse().unwrap(), "control", |a| { let _ = tx.send(a); }).await.unwrap() });
        let announcement = rx.await.unwrap();
        let mut contact = connect(&announcement.endpoint, None).await.unwrap();
        let csr = contact.fetch_csr().await.unwrap();
        let cert = ca.issue_client(&csr, "control", App::Control.role(), now).unwrap();
        let bundle = Bundle { node_id: "control".into(), role: "control".into(), nonce: contact.hello.nonce.clone(), core_addrs: vec![addr.to_string()], ca_cert: hex(ca.cert_der()), client_cert: hex(&cert.der) };
        contact.send_bundle(&bundle.sign(&ca).unwrap()).await.unwrap();
        pairing.await.unwrap();
        let client = ControlClient::connect(tmp.path()).await.unwrap();
        let mut voice = client.subscribe_voice();
        let (tcp, _) = listener.accept().await.unwrap();
        let mut session = acceptor.accept(tcp).await.unwrap();
        let hello = session.serve_hello(&HelloPolicy::default()).await.unwrap().hello;
        let caps = hello.capabilities.unwrap();
        assert_eq!(caps.audio_in.unwrap(), AudioIn { codecs: vec!["pcm16".into()], sample_rates: vec![16000], channels: 1, frame_ms: vec![20] });
        assert_eq!(caps.audio_out.unwrap(), AudioOut { codecs: vec!["pcm16".into()], sample_rates: vec![16000], channels: 1 });
        assert!(matches!(session.next().await.unwrap(), Event::Message(env) if matches!(env.message, Message::ControlAttentionList(_))));
        assert!(matches!(session.next().await.unwrap(), Event::Message(env) if matches!(env.message, Message::ControlDesktopList(_))));
        let Event::Message(schedule_list) = session.next().await.unwrap() else { panic!("expected schedule list") };
        assert!(matches!(schedule_list.message, Message::ControlScheduleList(_)));
        session.send(&Envelope::new("schedule", "core", Some(schedule_list.id), Message::ControlScheduleResult(ControlScheduleResult { ok:true, tasks:Some(vec![]), task:None, runs:None, error:None }))).await.unwrap();
        let Event::Message(email_list) = session.next().await.unwrap() else { panic!("expected email list") };
        assert!(matches!(email_list.message, Message::ControlEmailAccounts(_)));
        session.send(&Envelope::new("email", "core", Some(email_list.id), Message::ControlEmailResult(ControlEmailResult { ok:true, accounts:Some(vec![]), account:None, test:None, error:None }))).await.unwrap();
        let Event::Message(mcp_list) = session.next().await.unwrap() else { panic!("expected MCP list") };
        assert!(matches!(mcp_list.message, Message::ControlMcpList(_)));
        session.send(&Envelope::new("mcp", "core", Some(mcp_list.id), Message::ControlMcpResult(ControlMcpResult { ok:true, servers:Some(vec![]), server:None, tools:None, error:None }))).await.unwrap();
        assert!(matches!(session.next().await.unwrap(), Event::Message(env) if matches!(env.message, Message::ControlSecretList(_))));
        let mut state = client.connection_state();
        while !matches!(*state.borrow_and_update(), ConnState::Connected) { state.changed().await.unwrap(); }
        let (listen, ()) = tokio::join!(client.listen_start(Some(1000)), async {
            let Event::Message(request) = session.next().await.unwrap() else { panic!() };
            assert!(matches!(request.message, Message::ControlListenStart(ControlListenStart { max_ms: Some(1000), .. })));
            session.send(&Envelope::new("accept", "core", Some(request.id), Message::ControlListenAccept(ControlListenAccept { stream_id: 7, codec: "pcm16".into(), sample_rate: 16000, frame_ms: 20, max_secs: 30 }))).await.unwrap();
        });
        let listen = listen.unwrap();
        assert_eq!((listen.stream_id, listen.sample_rate, listen.frame_ms, listen.max_secs), (7,16000,20,30));
        let samples: Vec<i16> = (0..400).map(|x| x as i16 - 200).collect();
        let (sent, ()) = tokio::join!(client.send_audio(7, 0, &samples, true), async {
            for (seq, chunk) in samples.chunks(320).enumerate() {
                let Event::Frame(frame) = session.next().await.unwrap() else { panic!() };
                assert_eq!(frame, Frame { kind: FrameKind::Audio, stream_id: 7, seq: seq as u32, last: seq == 1, payload: chunk.iter().flat_map(|x| x.to_le_bytes()).collect() });
            }
        });
        sent.unwrap();
        let (next, ()) = tokio::join!(client.send_audio(7, 42, &[], true), async {
            let Event::Frame(frame) = session.next().await.unwrap() else { panic!() };
            assert_eq!(frame, Frame { kind: FrameKind::Audio, stream_id: 7, seq: 42, last: true, payload: vec![] });
        });
        assert_eq!(next.unwrap(), 43);
        let (rejected, ()) = tokio::join!(client.listen_start(None), async {
            let Event::Message(request) = session.next().await.unwrap() else { panic!() };
            session.send(&Envelope::new("reject", "core", Some(request.id), Message::ControlListenReject(ControlListenReject { reason: ControlListenRejectReason::Busy }))).await.unwrap();
        });
        assert!(matches!(rejected, Err(nova_control_core::ClientError::Core { code, .. }) if code == "busy"));
        for (stream_id, reason, expected) in [(7, ControlListenEndReason::Limit, "limit"), (8, ControlListenEndReason::Cancelled, "cancelled"), (9, ControlListenEndReason::Error, "error")] {
            session.send(&Envelope::new("listen-end", "core", None, Message::ControlListenEnd(ControlListenEnd { stream_id, reason }))).await.unwrap();
            assert_eq!(voice.recv().await.unwrap(), VoiceEvent::ListenEnded { stream_id, reason: expected.into() });
        }
        session.send(&Envelope::new("partial", "core", None, Message::ControlTranscript(ControlTranscript { stream_id: 7, text: "partial".into(), final_: false, provider: None }))).await.unwrap();
        session.send(&Envelope::new("transcript", "core", None, Message::ControlTranscript(ControlTranscript { stream_id: 7, text: "hello".into(), final_: true, provider: None }))).await.unwrap();
        session.send(&Envelope::new("start", "core", None, Message::ControlSpeakStart(ControlSpeakStart { turn_id: 9, stream_id: 10, codec: "pcm16".into(), sample_rate: 16000, text: "hi".into() }))).await.unwrap();
        session.send_frame(&Frame { kind: FrameKind::Audio, stream_id: 99, seq: 0, last: true, payload: vec![0,0] }).await.unwrap();
        session.send_frame(&Frame { kind: FrameKind::Audio, stream_id: 10, seq: 0, last: false, payload: vec![1] }).await.unwrap();
        session.send_frame(&Frame { kind: FrameKind::Audio, stream_id: 10, seq: 0, last: true, payload: vec![0xfe,0xff,0x34,0x12] }).await.unwrap();
        session.send(&Envelope::new("end", "core", None, Message::ControlSpeakEnd(ControlSpeakEnd { stream_id: 10, reason: None }))).await.unwrap();
        session.send_frame(&Frame { kind: FrameKind::Audio, stream_id: 10, seq: 1, last: true, payload: vec![0,0] }).await.unwrap();
        session.send(&Envelope::new("after-end", "core", None, Message::ControlTranscript(ControlTranscript { stream_id: 7, text: "after".into(), final_: true, provider: None }))).await.unwrap();
        assert_eq!(voice.recv().await.unwrap(), VoiceEvent::Transcript { stream_id: 7, text: "hello".into() });
        assert_eq!(voice.recv().await.unwrap(), VoiceEvent::SpeakStart { turn_id: 9, stream_id: 10, sample_rate: 16000, text: "hi".into() });
        assert_eq!(voice.recv().await.unwrap(), VoiceEvent::SpeakAudio { stream_id: 10, seq: 0, pcm: vec![-2, 0x1234], last: true });
        assert_eq!(voice.recv().await.unwrap(), VoiceEvent::SpeakEnd { stream_id: 10, reason: None });
        assert_eq!(voice.recv().await.unwrap(), VoiceEvent::Transcript { stream_id: 7, text: "after".into() });
        let (result, ()) = tokio::join!(client.set_voice(true), async {
            let Event::Message(request) = session.next().await.unwrap() else { panic!() };
            assert!(matches!(request.message, Message::ControlVoiceSet(_)));
            session.send(&Envelope::new("error", "core", Some(request.id.clone()), Message::Error(ErrorPayload { code: ErrorCode::Unsupported, message: "no audio".into(), r#ref: Some(request.id) }))).await.unwrap();
        });
        result.unwrap();
        assert_eq!(voice.recv().await.unwrap(), VoiceEvent::VoiceRejected { command: VoiceCommandKind::SetVoice, stream_id: None, code: "unsupported".into(), message: "no audio".into() });
        // nova-link refusal uses this correlated error shape; it must surface as a voice rejection.
        let (result, ()) = tokio::join!(client.set_voice(true), async {
            let Event::Message(request) = session.next().await.unwrap() else { panic!() };
            session.send(&Envelope::new("gate-refusal", "core", Some(request.id.clone()), Message::Error(ErrorPayload { code: ErrorCode::Unsupported, message: "unsupported".into(), r#ref: Some(request.id) }))).await.unwrap();
        });
        result.unwrap();
        assert_eq!(voice.recv().await.unwrap(), VoiceEvent::VoiceRejected { command: VoiceCommandKind::SetVoice, stream_id: None, code: "unsupported".into(), message: "unsupported".into() });
        assert_eq!(client.send_audio(7, 0, &vec![0; 16001], false).await, Err(nova_control_core::ClientError::InvalidInput("audio exceeds one second".into())));
        assert!(client.send_audio(7, u32::MAX, &[0], true).await.is_err());
        for kind in 0..3 {
            let (result, ()) = tokio::join!(async {
                match kind { 0 => client.listen_cancel(7).await, 1 => client.speak_cancel(7).await, _ => client.speak_done(7).await }
            }, async {
                let Event::Message(request) = session.next().await.unwrap() else { panic!() };
                match (kind, &request.message) {
                    (0, Message::ControlListenCancel(m)) => assert_eq!(m.stream_id, 7),
                    (1, Message::ControlSpeakCancel(m)) => assert_eq!(m.stream_id, 7),
                    (2, Message::ControlSpeakDone(m)) => assert_eq!(m.stream_id, 7),
                    _ => panic!("wrong command"),
                }
                session.send(&Envelope::new("cancel-error", "core", Some(request.id.clone()), Message::Error(ErrorPayload { code: ErrorCode::Denied, message: kind.to_string(), r#ref: Some(request.id) }))).await.unwrap();
            });
            result.unwrap();
            assert_eq!(tokio::time::timeout(Duration::from_secs(1), voice.recv()).await.unwrap().unwrap(), VoiceEvent::VoiceRejected { command: [VoiceCommandKind::ListenCancel, VoiceCommandKind::SpeakCancel, VoiceCommandKind::SpeakDone][kind], stream_id: Some(7), code: "denied".into(), message: kind.to_string() });
        }
        let mut ids = Vec::new();
        for _ in 0..(MAX_VOICE_REFS + 4) {
            let (result, id) = tokio::join!(client.set_voice(true), async {
                let Event::Message(request) = session.next().await.unwrap() else { panic!() };
                assert!(matches!(request.message, Message::ControlVoiceSet(_)));
                request.id
            });
            result.unwrap();
            ids.push(id);
        }
        for (i, id) in ids.into_iter().enumerate() {
            session.send(&Envelope::new(format!("err-{i}"), "core", Some(id.clone()), Message::Error(ErrorPayload { code: ErrorCode::Denied, message: i.to_string(), r#ref: Some(id) }))).await.unwrap();
        }
        for i in 4..(MAX_VOICE_REFS + 4) {
            assert_eq!(voice.recv().await.unwrap(), VoiceEvent::VoiceRejected { command: VoiceCommandKind::SetVoice, stream_id: None, code: "denied".into(), message: i.to_string() });
        }
        session.send(&Envelope::new("marker", "core", None, Message::ControlTranscript(ControlTranscript { stream_id: 7, text: "marker".into(), final_: true, provider: None }))).await.unwrap();
        assert_eq!(voice.recv().await.unwrap(), VoiceEvent::Transcript { stream_id: 7, text: "marker".into() });
        drop(session);
        while !matches!(*state.borrow_and_update(), ConnState::Offline { .. }) { state.changed().await.unwrap(); }
        assert_eq!(client.listen_start(None).await, Err(nova_control_core::ClientError::Offline));
        assert_eq!(client.send_audio(7, 0, &[], true).await, Err(nova_control_core::ClientError::Offline));
        assert_eq!(client.set_voice(true).await, Err(nova_control_core::ClientError::Offline));
        assert_eq!(client.listen_cancel(7).await, Err(nova_control_core::ClientError::Offline));
        assert_eq!(client.speak_cancel(7).await, Err(nova_control_core::ClientError::Offline));
        assert_eq!(client.speak_done(7).await, Err(nova_control_core::ClientError::Offline));
    }).await.unwrap();
}
