use std::{future::Future, pin::Pin};

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Debug, Clone, PartialEq)]
pub enum BrowserAudio {
    Start { id: u32, rate: u32 },
    Pcm { id: u32, bytes: Vec<u8>, last: bool },
    End { id: u32, cancelled: bool },
}

pub fn encode(frame: &BrowserAudio) -> Vec<u8> {
    let id = match frame {
        BrowserAudio::Start { id, .. } | BrowserAudio::Pcm { id, .. } |
        BrowserAudio::End { id, .. } => *id,
    };
    let mut result = vec![2];
    result.extend_from_slice(&id.to_le_bytes());
    match frame {
        BrowserAudio::Start { rate, .. } => {
            result.push(0);
            result.extend_from_slice(&rate.to_le_bytes());
        }
        BrowserAudio::Pcm { bytes, last, .. } => {
            result.push(1);
            result.extend_from_slice(bytes);
            result.push(u8::from(*last));
        }
        BrowserAudio::End { cancelled, .. } => {
            result.extend_from_slice(&[2, u8::from(*cancelled)]);
        }
    }
    result
}
pub fn decode_capture(frame: &[u8]) -> Option<(u32, &[u8])> {
    if frame.len() < 7 || frame.len() > 5 + 32 * 1024 || frame[0] != 1 ||
        (frame.len() - 5) % 2 != 0 { return None; }
    let id = u32::from_le_bytes(frame[1..5].try_into().ok()?);
    Some((id, &frame[5..]))
}

pub trait VoiceClient: Send + Sync + 'static {
    fn listen_start(&self) -> BoxFuture<'_, Result<u32, String>>;
    fn send(&self, stream: u32, seq: u32, pcm: Vec<i16>, last: bool)
        -> BoxFuture<'_, Result<u32, String>>;
    fn listen_cancel(&self, stream: u32) -> BoxFuture<'_, Result<(), String>>;
    fn speak_done(&self, _stream: u32) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }
    fn speak_cancel(&self, _stream: u32) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }
    fn timer_client(&self) -> Option<std::sync::Arc<dyn VoiceClient>> { None }
}

const AUDIO_ERROR: &str = "No se pudo procesar el audio. Intenta de nuevo.";
const SEND_ERROR: &str = "Se cortó el envío del audio.";
const LIMIT: usize = 30 * 16_000;

fn client_error(error: &nova_control_core::ClientError) -> &'static str {
    use nova_control_core::ClientError;
    match error {
        ClientError::Offline => "Sin conexión.",
        ClientError::Timeout => "El servidor tardó demasiado en responder.",
        ClientError::Core { code, .. } => match code.as_str() {
            "busy" => "Nova ya te está escuchando.",
            "stt_unavailable" => "La transcripción no está disponible en el servidor.",
            "unsupported" => "El servidor no admite voz.",
            "rate_limited" => "Demasiadas solicitudes de voz. Intenta más tarde.",
            "muted" => "El micrófono está silenciado en el servidor.",
            "unauthorized" => "No tienes permiso para usar la voz.",
            _ => AUDIO_ERROR,
        },
        _ => AUDIO_ERROR,
    }
}
impl VoiceClient for nova_control_core::ControlClient {
    fn listen_start(&self) -> BoxFuture<'_, Result<u32, String>> {
        Box::pin(async move { nova_control_core::ControlClient::listen_start(self,
            Some(nova_control_core::VOICE_MAX_SECONDS * 1000)).await
            .map(|accepted| accepted.stream_id).map_err(|error| client_error(&error).into()) })
    }
    fn send(&self, stream: u32, seq: u32, pcm: Vec<i16>, last: bool)
        -> BoxFuture<'_, Result<u32, String>> {
        Box::pin(async move { self.send_audio(stream, seq, &pcm, last).await
            .map_err(|_| SEND_ERROR.into()) })
    }
    fn listen_cancel(&self, stream: u32) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move { nova_control_core::ControlClient::listen_cancel(self, stream).await
            .map_err(|error| client_error(&error).into()) })
    }
    fn speak_done(&self, stream: u32) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move { nova_control_core::ControlClient::speak_done(self, stream).await
            .map_err(|error| client_error(&error).into()) })
    }
    fn speak_cancel(&self, stream: u32) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move { nova_control_core::ControlClient::speak_cancel(self, stream).await
            .map_err(|error| client_error(&error).into()) })
    }
}

#[derive(Default)]
pub struct Capture {
    active: Option<Active>,
    starting: bool,
    transcribing: Option<u32>,
}
struct Active { stream: u32, seq: u32, rest: Vec<i16>, samples: usize }
struct Playing {
    id: u32, rate: u32, samples: u64, ended: bool,
    timer: Option<tokio::task::AbortHandle>,
}

struct StartGuard<'a>(&'a std::sync::Mutex<Capture>);
impl Drop for StartGuard<'_> {
    fn drop(&mut self) {
        self.0.lock().unwrap_or_else(|error| error.into_inner()).starting = false;
    }
}

#[derive(Default)]
pub struct BrowserVoice {
    capture: std::sync::Mutex<Capture>,
    serial: tokio::sync::Mutex<()>,
    host: std::sync::Mutex<Option<std::sync::Arc<dyn crate::host::Host>>>,
    playing: std::sync::Mutex<Option<Playing>>,
}
impl BrowserVoice {
    pub fn is_current(&self, stream: u32) -> bool {
        self.capture.lock().unwrap().active.as_ref().is_some_and(|active| active.stream == stream)
    }
    pub fn attach(&self, host: std::sync::Arc<dyn crate::host::Host>) {
        *self.host.lock().unwrap() = Some(host);
    }
    // start: listening; stop: transcribing; cancel: idle; error: error + message.
    fn event(&self, state: &str, message: Option<&str>) {
        if let Some(host) = self.host.lock().unwrap().as_ref() {
            let payload = match message {
                Some(message) => serde_json::json!({"state":state,"message":message}),
                None => serde_json::json!({"state":state}),
            };
            host.emit("voice-state", payload);
        }
    }
    pub async fn start(&self, client: &dyn VoiceClient) -> Result<u32, String> {
        let _serial = self.serial.lock().await;
        {
            let mut capture = self.capture.lock().unwrap();
            if capture.active.is_some() || capture.starting {
                return Err("Ya hay una grabación en curso.".into());
            }
            capture.starting = true;
        }
        let guard = StartGuard(&self.capture);
        self.stop_playback(client).await;
        let result = client.listen_start().await;
        drop(guard);
        let mut capture = self.capture.lock().unwrap();
        match result {
            Ok(stream) => {
                capture.transcribing = None;
                capture.active = Some(Active { stream, seq: 0, rest: Vec::new(), samples: 0 });
                drop(capture);
                self.event("listening", None);
                Ok(stream)
            }
            Err(error) => { drop(capture); self.event("error", Some(&error)); Err(error) }
        }
    }
    pub async fn feed(&self, client: &dyn VoiceClient, bytes: &[u8]) -> Result<(), String> {
        let _serial = self.serial.lock().await;
        if self.capture.lock().unwrap().active.is_none() { return Ok(()); }
        if bytes.len() % 2 != 0 || bytes.len() > 32 * 1024 {
            self.fail(client, AUDIO_ERROR).await;
            return Err(AUDIO_ERROR.into());
        }
        let chunks = {
            let mut capture = self.capture.lock().unwrap();
            let active = capture.active.as_mut().unwrap();
            let count = (bytes.len() / 2).min(LIMIT - active.samples);
            active.samples += count;
            active.rest.extend(bytes.chunks_exact(2).take(count)
                .map(|chunk| i16::from_le_bytes([chunk[0], chunk[1]])));
            let complete = active.rest.len() / 320 * 320;
            let samples: Vec<_> = active.rest.drain(..complete).collect();
            (active.stream, samples, active.samples == LIMIT)
        };
        for chunk in chunks.1.chunks(320) {
            let seq = {
                let capture = self.capture.lock().unwrap();
                match capture.active.as_ref() {
                    Some(active) if active.stream == chunks.0 => active.seq,
                    _ => return Ok(()),
                }
            };
            match client.send(chunks.0, seq, chunk.to_vec(), false).await {
                Ok(next) => {
                    if let Some(active) = self.capture.lock().unwrap().active.as_mut() {
                        if active.stream == chunks.0 { active.seq = next; }
                    }
                }
                Err(_) => {
                    if !self.capture.lock().unwrap().active.as_ref()
                        .is_some_and(|active| active.stream == chunks.0) { return Ok(()); }
                    self.fail(client, SEND_ERROR).await;
                    return Err(SEND_ERROR.into());
                }
            }
        }
        if chunks.2 { self.finish(client).await?; }
        Ok(())
    }
    async fn fail(&self, client: &dyn VoiceClient, message: &str) {
        let active = self.capture.lock().unwrap().active.take();
        if let Some(active) = active { let _ = client.listen_cancel(active.stream).await; }
        self.event("error", Some(message));
    }
    async fn finish(&self, client: &dyn VoiceClient) -> Result<(), String> {
        let active = {
            let mut capture = self.capture.lock().unwrap();
            let active = capture.active.take();
            if let Some(active) = &active { capture.transcribing = Some(active.stream); }
            active
        };
        if let Some(active) = active {
            let sent = client.send(active.stream, active.seq, active.rest, true).await;
            let current = self.capture.lock().unwrap().transcribing == Some(active.stream);
            if !current { return Ok(()); }
            if sent.is_err() {
                self.capture.lock().unwrap().transcribing = None;
                let _ = client.listen_cancel(active.stream).await;
                self.event("error", Some(SEND_ERROR));
                return Err(SEND_ERROR.into());
            }
            self.event("transcribing", None);
        }
        Ok(())
    }
    pub async fn stop(&self, client: &dyn VoiceClient) -> Result<(), String> {
        let _serial = self.serial.lock().await;
        self.finish(client).await
    }
    pub async fn stop_stream(&self, client: &dyn VoiceClient, stream: u32) {
        let _serial = self.serial.lock().await;
        let matches = self.capture.lock().unwrap().active.as_ref()
            .is_some_and(|active| active.stream == stream);
        if matches { let _ = self.finish(client).await; }
    }
    pub async fn cancel(&self, client: &dyn VoiceClient) {
        let _serial = self.serial.lock().await;
        let active = self.capture.lock().unwrap().active.take();
        if let Some(active) = active {
            let _ = client.listen_cancel(active.stream).await;
            self.event("idle", None);
        }
    }
    pub async fn desync(&self, client: &dyn VoiceClient) {
        self.cancel(client).await;
        self.stop_playback(client).await;
        self.event("error", Some("Se perdió audio de voz. Intenta de nuevo."));
    }
    pub async fn voice_event(&self, session: &std::sync::Arc<crate::conversations::OwnedSession>,
        client: &dyn VoiceClient, event: nova_control_core::VoiceEvent) {
        use nova_control_core::{VoiceCommandKind, VoiceEvent};
        self.attach(session.host.clone());
        match event {
            VoiceEvent::SpeakStart { stream_id, sample_rate, .. } => {
                let enabled = session.host.state_dir().ok()
                    .and_then(|dir| crate::settings::voice(&dir).ok()).unwrap_or(false);
                if !enabled || sample_rate == 0 { let _ = client.speak_cancel(stream_id).await; return; }
                if let Some(old) = self.playing.lock().unwrap().take() {
                    if let Some(timer) = old.timer { timer.abort(); }
                    session.host.audio(BrowserAudio::End { id: old.id, cancelled: true });
                }
                *self.playing.lock().unwrap() = Some(Playing { id: stream_id, rate: sample_rate,
                    samples: 0, ended: false, timer: None });
                session.host.audio(BrowserAudio::Start { id: stream_id, rate: sample_rate });
                self.event("speaking", None);
            }
            VoiceEvent::SpeakAudio { stream_id, pcm, last, .. } => {
                let matches = {
                    let mut slot = self.playing.lock().unwrap();
                    if let Some(playing) = slot.as_mut().filter(|p| p.id == stream_id && !p.ended) {
                        playing.samples = playing.samples.saturating_add(pcm.len() as u64);
                        true
                    } else { false }
                };
                if matches {
                    let bytes = pcm.into_iter().flat_map(i16::to_le_bytes).collect();
                    session.host.audio(BrowserAudio::Pcm { id: stream_id, bytes, last });
                    if last { self.end_playback(session, client, stream_id).await; }
                }
            }
            VoiceEvent::SpeakEnd { stream_id, reason } => {
                if matches!(reason.as_deref(), Some("cancelled" | "superseded")) {
                    let old = { let mut slot = self.playing.lock().unwrap();
                        if slot.as_ref().is_some_and(|p| p.id == stream_id) { slot.take() }
                        else { None } };
                    if let Some(old) = old {
                        if let Some(timer) = old.timer { timer.abort(); }
                        session.host.audio(BrowserAudio::End { id: stream_id, cancelled: true });
                        self.event("idle", None);
                    }
                } else { self.end_playback(session, client, stream_id).await; }
            }
            VoiceEvent::ListenEnded { stream_id, reason } => self.core_ended_reason(stream_id, &reason),
            VoiceEvent::Transcript { stream_id, .. } => self.core_ended(stream_id),
            VoiceEvent::VoiceRejected { command: VoiceCommandKind::SetVoice, .. } => {
                let notice = crate::settings::rejection_notice(|| session.host.state_dir()
                    .and_then(|dir| crate::settings::set_voice(&dir, false)));
                session.view().emit("settings-voice-rejected", serde_json::json!({"message":notice}));
            }
            VoiceEvent::VoiceRejected { command, stream_id, .. } => {
                if command == VoiceCommandKind::ListenCancel {
                    let matched = {
                        let mut capture = self.capture.lock().unwrap();
                        let matched = capture.active.as_ref()
                            .is_some_and(|active| Some(active.stream) == stream_id) ||
                            capture.transcribing.is_some_and(|id| Some(id) == stream_id);
                        if matched { capture.active = None; capture.transcribing = None; }
                        matched
                    };
                    if matched { self.event("error", Some("La solicitud de voz fue rechazada.")); }
                    return;
                }
                let old = {
                    let mut slot = self.playing.lock().unwrap();
                    if matches!(command, VoiceCommandKind::SpeakCancel | VoiceCommandKind::SpeakDone)
                        && slot.as_ref().is_some_and(|playing| Some(playing.id) == stream_id) {
                        slot.take()
                    } else { None }
                };
                if let Some(old) = old {
                    if let Some(timer) = old.timer { timer.abort(); }
                    session.host.audio(BrowserAudio::End { id: old.id, cancelled: true });
                    self.event("error", Some("La solicitud de voz fue rechazada."));
                }
            }
        }
    }
    async fn end_playback(&self, session: &std::sync::Arc<crate::conversations::OwnedSession>,
        client: &dyn VoiceClient, id: u32) {
        let duration = {
            let mut slot = self.playing.lock().unwrap();
            let Some(playing) = slot.as_mut().filter(|p| p.id == id && !p.ended) else { return };
            playing.ended = true;
            std::time::Duration::from_secs_f64(playing.samples as f64 / playing.rate as f64 + 2.0)
        };
        session.host.audio(BrowserAudio::End { id, cancelled: false });
        let timer_client = client.timer_client();
        let weak = std::sync::Arc::downgrade(session);
        let timer = session.runtime.spawn(async move {
            tokio::time::sleep(duration).await;
            if let Some(session) = weak.upgrade() {
                let client = timer_client.or_else(|| session.state.client.lock().unwrap().clone()
                    .map(|client| client as std::sync::Arc<dyn VoiceClient>));
                if let Some(client) = client {
                    session.state.browser_voice.complete(&*client, id, true).await;
                }
            }
        });
        let mut slot = self.playing.lock().unwrap();
        if let Some(playing) = slot.as_mut().filter(|p| p.id == id) {
            playing.timer = Some(timer.abort_handle());
        } else { timer.abort(); }
    }
    pub async fn play_done(&self, client: &dyn VoiceClient, id: u32) {
        self.complete(client, id, false).await;
    }
    async fn complete(&self, client: &dyn VoiceClient, id: u32, from_timer: bool) {
        let playing = {
            let mut slot = self.playing.lock().unwrap();
            if slot.as_ref().is_some_and(|p| p.id == id && p.ended) { slot.take() } else { None }
        };
        if let Some(playing) = playing {
            if !from_timer { if let Some(timer) = playing.timer { timer.abort(); } }
            match client.speak_done(id).await {
                Ok(()) => self.event("idle", None),
                Err(error) => self.event("error", Some(&error)),
            }
        }
    }
    pub async fn stop_playback(&self, client: &dyn VoiceClient) {
        let playing = self.playing.lock().unwrap().take();
        if let Some(playing) = playing {
            if let Some(timer) = playing.timer { timer.abort(); }
            if let Some(host) = self.host.lock().unwrap().as_ref() {
                host.audio(BrowserAudio::End { id: playing.id, cancelled: true });
            }
            let _ = client.speak_cancel(playing.id).await;
        }
    }
    pub fn core_ended(&self, stream: u32) { self.core_ended_reason(stream, ""); }
    pub fn core_ended_reason(&self, stream: u32, reason: &str) {
        let mut capture = self.capture.lock().unwrap();
        if reason == "limit" && capture.transcribing == Some(stream) { return; }
        if capture.active.as_ref().is_some_and(|active| active.stream == stream) ||
            capture.transcribing == Some(stream) {
            capture.active = None;
            capture.transcribing = (reason == "limit").then_some(stream);
            drop(capture);
            match reason {
                "limit" => self.event("transcribing", None),
                "error" => self.event("error", Some(AUDIO_ERROR)),
                _ => self.event("idle", None),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn encode_matches_shared_browser_frames() {
        let fixtures: serde_json::Value = serde_json::from_str(include_str!(
            "../../../apps/nova-pwa/test/audio-frames.json")).unwrap();
        for item in fixtures.as_array().unwrap() {
            let data = &item["frame"];
            let id = data["id"].as_u64().unwrap() as u32;
            let frame = match data["kind"].as_str().unwrap() {
                "start" => BrowserAudio::Start { id, rate: data["rate"].as_u64().unwrap() as u32 },
                "pcm" => BrowserAudio::Pcm { id, last: data["last"].as_bool().unwrap(),
                    bytes: data["pcm"].as_array().unwrap().iter()
                        .flat_map(|sample| (sample.as_i64().unwrap() as i16).to_le_bytes()).collect() },
                "end" => BrowserAudio::End { id, cancelled: data["cancelled"].as_bool().unwrap() },
                _ => panic!("unknown fixture kind"),
            };
            let hex = item["bytes"].as_str().unwrap();
            let expected: Vec<u8> = hex.as_bytes().chunks_exact(2).map(|pair| {
                u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap()
            }).collect();
            assert_eq!(encode(&frame), expected, "{}", item["name"]);
        }
    }
    #[test]
    fn encode_table_to_bytes() {
        for (frame, bytes) in [
            (BrowserAudio::Start { id: 0x01020304, rate: 16000 },
                vec![2, 4, 3, 2, 1, 0, 128, 62, 0, 0]),
            (BrowserAudio::Pcm { id: 2, bytes: vec![0x34, 0x12], last: true },
                vec![2, 2, 0, 0, 0, 1, 0x34, 0x12, 1]),
            (BrowserAudio::End { id: 3, cancelled: false }, vec![2, 3, 0, 0, 0, 2, 0]),
            (BrowserAudio::End { id: 3, cancelled: true }, vec![2, 3, 0, 0, 0, 2, 1]),
        ] { assert_eq!(encode(&frame), bytes); }
    }
    #[test]
    fn decode_capture_table() {
        assert_eq!(decode_capture(&[1, 4, 3, 2, 1, 0x34, 0x12]),
            Some((0x01020304, &[0x34, 0x12][..])));
        for bytes in [&[][..], &[2, 0, 0, 0, 0, 1, 0], &[1, 0, 0, 0, 0],
            &[1, 0, 0, 0, 0, 1]] { assert_eq!(decode_capture(bytes), None); }
        let mut max = vec![0; 5 + 32768]; max[0] = 1;
        assert!(decode_capture(&max).is_some());
        max.extend_from_slice(&[0, 0]); assert!(decode_capture(&max).is_none());
    }
    #[derive(Default)]
    struct Fake(Mutex<Vec<(u32, u32, Vec<i16>, bool)>>);
    impl VoiceClient for Fake {
        fn listen_start(&self) -> BoxFuture<'_, Result<u32, String>> {
            Box::pin(async { Ok(7) })
        }
        fn send(&self, id: u32, seq: u32, pcm: Vec<i16>, last: bool)
            -> BoxFuture<'_, Result<u32, String>> {
            self.0.lock().unwrap().push((id, seq, pcm, last));
            Box::pin(async move { Ok(seq + 1) })
        }
        fn listen_cancel(&self, _: u32) -> BoxFuture<'_, Result<(), String>> {
            Box::pin(async { Ok(()) })
        }
    }
    #[tokio::test]
    async fn dropped_start_releases_reservation() {
        struct Pending(tokio::sync::Notify);
        impl VoiceClient for Pending {
            fn listen_start(&self) -> BoxFuture<'_, Result<u32, String>> {
                self.0.notify_one();
                Box::pin(std::future::pending())
            }
            fn send(&self, _: u32, _: u32, _: Vec<i16>, _: bool)
                -> BoxFuture<'_, Result<u32, String>> { unreachable!() }
            fn listen_cancel(&self, _: u32) -> BoxFuture<'_, Result<(), String>> { unreachable!() }
        }
        let voice = std::sync::Arc::new(BrowserVoice::default());
        let client = std::sync::Arc::new(Pending(tokio::sync::Notify::new()));
        let task = tokio::spawn({
            let voice = voice.clone();
            let client = client.clone();
            async move { voice.start(&*client).await }
        });
        client.0.notified().await;
        task.abort();
        let _ = task.await;
        assert_eq!(voice.start(&Fake::default()).await.unwrap(), 7);
    }
    #[tokio::test]
    async fn desync_cancels_active_capture_and_emits_error() {
        #[derive(Default)]
        struct Client(Mutex<Vec<u32>>);
        impl VoiceClient for Client {
            fn listen_start(&self) -> BoxFuture<'_, Result<u32, String>> {
                Box::pin(async { Ok(7) })
            }
            fn send(&self, _: u32, _: u32, _: Vec<i16>, _: bool)
                -> BoxFuture<'_, Result<u32, String>> { unreachable!() }
            fn listen_cancel(&self, id: u32) -> BoxFuture<'_, Result<(), String>> {
                self.0.lock().unwrap().push(id);
                Box::pin(async { Ok(()) })
            }
        }
        let client = Client::default();
        let voice = BrowserVoice::default();
        let host = std::sync::Arc::new(Events::default());
        voice.attach(host.clone());
        voice.start(&client).await.unwrap();
        voice.desync(&client).await;
        assert_eq!(*client.0.lock().unwrap(), vec![7]);
        assert_eq!(*host.0.lock().unwrap(), vec![
            serde_json::json!({"state":"listening"}),
            serde_json::json!({"state":"idle"}),
            serde_json::json!({"state":"error",
                "message":"Se perdió audio de voz. Intenta de nuevo."}),
        ]);
    }
    #[tokio::test(start_paused = true)]
    async fn playback_delivers_audio_and_acknowledges_only_once() {
        #[derive(Default)]
        struct Speaker(Mutex<Vec<BrowserAudio>>, Mutex<Vec<serde_json::Value>>);
        impl crate::host::Host for Speaker {
            fn emit(&self, _: &str, value: serde_json::Value) { self.1.lock().unwrap().push(value); }
            fn emit_to(&self, _: &str, _: &str, _: serde_json::Value) {}
            fn audio(&self, frame: BrowserAudio) { self.0.lock().unwrap().push(frame); }
            fn state_dir(&self) -> Result<std::path::PathBuf, String> {
                Ok(std::env::temp_dir().join(format!("nova-voice-test-{}", std::process::id())))
            }
        }
        #[derive(Default, Clone)]
        struct Client(std::sync::Arc<Mutex<Vec<u32>>>, std::sync::Arc<Mutex<Vec<u32>>>);
        impl VoiceClient for Client {
            fn listen_start(&self) -> BoxFuture<'_, Result<u32, String>> {
                Box::pin(async { Ok(7) })
            }
            fn send(&self, _: u32, _: u32, _: Vec<i16>, _: bool)
                -> BoxFuture<'_, Result<u32, String>> { unreachable!() }
            fn listen_cancel(&self, _: u32) -> BoxFuture<'_, Result<(), String>> { unreachable!() }
            fn speak_done(&self, id: u32) -> BoxFuture<'_, Result<(), String>> {
                self.0.lock().unwrap().push(id);
                Box::pin(async { Ok(()) })
            }
            fn speak_cancel(&self, id: u32) -> BoxFuture<'_, Result<(), String>> {
                self.1.lock().unwrap().push(id);
                Box::pin(async { Ok(()) })
            }
            fn timer_client(&self) -> Option<std::sync::Arc<dyn VoiceClient>> {
                Some(std::sync::Arc::new(self.clone()))
            }
        }
        struct Scratch(std::path::PathBuf);
        impl Drop for Scratch {
            fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); }
        }
        let host = std::sync::Arc::new(Speaker::default());
        let dir = crate::host::Host::state_dir(&*host).unwrap();
        let _scratch = Scratch(dir.clone());
        std::fs::create_dir_all(&dir).unwrap();
        crate::settings::set_voice(&dir, true).unwrap();
        let session = std::sync::Arc::new(crate::conversations::OwnedSession {
            state: std::sync::Arc::new(crate::host::Bridge::default()), host: host.clone(),
            runtime: tokio::runtime::Handle::current(),
        });
        let client = Client::default();
        let voice = &session.state.browser_voice;
        voice.voice_event(&session, &client, nova_control_core::VoiceEvent::SpeakStart {
            turn_id: 3, stream_id: 8, sample_rate: 16000, text: "".into(),
        }).await;
        voice.voice_event(&session, &client, nova_control_core::VoiceEvent::SpeakAudio {
            stream_id: 8, seq: 0, pcm: vec![1, -2], last: true,
        }).await;
        voice.voice_event(&session, &client, nova_control_core::VoiceEvent::SpeakEnd {
            stream_id: 8, reason: None,
        }).await;
        voice.play_done(&client, 99).await;
        voice.play_done(&client, 8).await;
        voice.play_done(&client, 8).await;
        assert_eq!(*host.0.lock().unwrap(), vec![BrowserAudio::Start { id: 8, rate: 16000 },
            BrowserAudio::Pcm { id: 8, bytes: vec![1, 0, 254, 255], last: true },
            BrowserAudio::End { id: 8, cancelled: false }]);
        assert_eq!(*client.0.lock().unwrap(), vec![8]);
        voice.voice_event(&session, &client, nova_control_core::VoiceEvent::SpeakStart {
            turn_id: 3, stream_id: 9, sample_rate: 2, text: "".into(),
        }).await;
        voice.voice_event(&session, &client, nova_control_core::VoiceEvent::SpeakAudio {
            stream_id: 9, seq: 0, pcm: vec![1, 2], last: true,
        }).await;
        tokio::task::yield_now().await;
        tokio::time::advance(std::time::Duration::from_secs(2)).await;
        tokio::task::yield_now().await;
        assert_eq!(*client.0.lock().unwrap(), vec![8]);
        tokio::time::advance(std::time::Duration::from_secs(1)).await;
        tokio::task::yield_now().await;
        assert_eq!(*client.0.lock().unwrap(), vec![8, 9]);
        voice.play_done(&client, 9).await;
        assert_eq!(*client.0.lock().unwrap(), vec![8, 9]);
        assert_eq!(*host.1.lock().unwrap(), vec![serde_json::json!({"state":"speaking"}),
            serde_json::json!({"state":"idle"}), serde_json::json!({"state":"speaking"}),
            serde_json::json!({"state":"idle"})]);
        for id in [10, 11] {
            voice.voice_event(&session, &client, nova_control_core::VoiceEvent::SpeakStart {
                turn_id: 3, stream_id: id, sample_rate: 16000, text: "".into(),
            }).await;
        }
        assert!(host.0.lock().unwrap().contains(&BrowserAudio::End { id: 10, cancelled: true }));
        assert_eq!(voice.start(&client).await.unwrap(), 7);
        assert_eq!(*client.1.lock().unwrap(), vec![11]);
        assert!(host.0.lock().unwrap().contains(&BrowserAudio::End { id: 11, cancelled: true }));
        crate::settings::set_voice(&dir, false).unwrap();
        voice.voice_event(&session, &client, nova_control_core::VoiceEvent::SpeakStart {
            turn_id: 3, stream_id: 12, sample_rate: 16000, text: "".into(),
        }).await;
        assert_eq!(*client.1.lock().unwrap(), vec![11, 12]);
        assert!(!host.0.lock().unwrap().contains(&BrowserAudio::Start { id: 12, rate: 16000 }));
        crate::settings::set_voice(&dir, true).unwrap();
        voice.voice_event(&session, &client, nova_control_core::VoiceEvent::SpeakStart {
            turn_id: 3, stream_id: 13, sample_rate: 16000, text: "".into(),
        }).await;
        voice.voice_event(&session, &client, nova_control_core::VoiceEvent::SpeakEnd {
            stream_id: 13, reason: Some("cancelled".into()),
        }).await;
        assert!(host.0.lock().unwrap().contains(&BrowserAudio::End { id: 13, cancelled: true }));
        voice.voice_event(&session, &client, nova_control_core::VoiceEvent::SpeakStart {
            turn_id: 3, stream_id: 14, sample_rate: 16000, text: "".into(),
        }).await;
        voice.voice_event(&session, &client, nova_control_core::VoiceEvent::VoiceRejected {
            command: nova_control_core::VoiceCommandKind::SpeakDone, stream_id: Some(14),
            code: "busy".into(), message: "detail".into(),
        }).await;
        assert_eq!(host.1.lock().unwrap().last().unwrap(),
            &serde_json::json!({"state":"error","message":"La solicitud de voz fue rechazada."}));
    }
    #[test]
    fn rejection_messages_match_native_voice() {
        use nova_control_core::ClientError;
        for (code, expected) in [("busy", "Nova ya te está escuchando."),
            ("stt_unavailable", "La transcripción no está disponible en el servidor."),
            ("unsupported", "El servidor no admite voz."),
            ("rate_limited", "Demasiadas solicitudes de voz. Intenta más tarde."),
            ("muted", "El micrófono está silenciado en el servidor."),
            ("unauthorized", "No tienes permiso para usar la voz."), ("other", AUDIO_ERROR)] {
            assert_eq!(client_error(&ClientError::Core { code: code.into(), message: "x".into() }),
                expected);
        }
        assert_eq!(client_error(&ClientError::Offline), "Sin conexión.");
        assert_eq!(client_error(&ClientError::Timeout), "El servidor tardó demasiado en responder.");
    }
    #[derive(Default)]
    struct Events(Mutex<Vec<serde_json::Value>>);
    impl crate::host::Host for Events {
        fn emit(&self, _: &str, value: serde_json::Value) { self.0.lock().unwrap().push(value); }
        fn emit_to(&self, _: &str, _: &str, _: serde_json::Value) {}
    }
    #[tokio::test]
    async fn lifecycle_events_errors_and_core_end() {
        let client = Fake::default();
        let voice = BrowserVoice::default();
        let host = std::sync::Arc::new(Events::default());
        voice.attach(host.clone());
        voice.stop(&client).await.unwrap();
        voice.start(&client).await.unwrap();
        assert_eq!(voice.start(&client).await.unwrap_err(), "Ya hay una grabación en curso.");
        voice.feed(&client, &[1]).await.unwrap_err();
        assert_eq!(host.0.lock().unwrap().as_slice(), &[
            serde_json::json!({"state":"listening"}),
            serde_json::json!({"state":"error","message":AUDIO_ERROR}),
        ]);
        voice.start(&client).await.unwrap();
        voice.core_ended(9);
        voice.feed(&client, &[0, 0]).await.unwrap();
        voice.core_ended(7);
        voice.feed(&client, &[1]).await.unwrap();
        voice.stop(&client).await.unwrap();
        assert!(client.0.lock().unwrap().is_empty());
        voice.start(&client).await.unwrap();
        voice.cancel(&client).await;
        assert_eq!(host.0.lock().unwrap().last().unwrap(), &serde_json::json!({"state":"idle"}));
    }
    #[tokio::test]
    async fn stop_and_core_limit_events_match_native_phase_order() {
        let client = Fake::default();
        let voice = BrowserVoice::default();
        let host = std::sync::Arc::new(Events::default());
        voice.attach(host.clone());
        voice.start(&client).await.unwrap();
        voice.stop(&client).await.unwrap();
        voice.core_ended(7);
        voice.start(&client).await.unwrap();
        voice.core_ended_reason(7, "limit");
        voice.core_ended(7);
        assert_eq!(*host.0.lock().unwrap(), vec![
            serde_json::json!({"state":"listening"}),
            serde_json::json!({"state":"transcribing"}),
            serde_json::json!({"state":"idle"}),
            serde_json::json!({"state":"listening"}),
            serde_json::json!({"state":"transcribing"}),
            serde_json::json!({"state":"idle"}),
        ]);
    }
    #[tokio::test]
    async fn varying_frame_sizes_and_empty_final_frame() {
        for piece in [1, 319, 320, 321, 5000] {
            let client = Fake::default();
            let voice = BrowserVoice::default();
            voice.start(&client).await.unwrap();
            let samples: Vec<i16> = (0..640).collect();
            let bytes: Vec<u8> = samples.iter().flat_map(|sample| sample.to_le_bytes()).collect();
            for part in bytes.chunks(piece * 2) { voice.feed(&client, part).await.unwrap(); }
            voice.stop(&client).await.unwrap();
            let frames = client.0.lock().unwrap();
            assert_eq!(frames.iter().flat_map(|frame| frame.2.clone()).collect::<Vec<_>>(), samples);
            assert_eq!(frames.iter().filter(|frame| frame.3).count(), 1);
            assert!(frames.last().unwrap().2.is_empty());
        }
    }
    #[tokio::test]
    async fn sample_limit_finishes_automatically() {
        let client = Fake::default();
        let voice = BrowserVoice::default();
        voice.start(&client).await.unwrap();
        for _ in 0..30 { voice.feed(&client, &vec![0; 32000]).await.unwrap(); }
        voice.feed(&client, &[0, 0]).await.unwrap();
        let frames = client.0.lock().unwrap();
        assert_eq!(frames.iter().map(|frame| frame.2.len()).sum::<usize>(), LIMIT);
        assert_eq!(frames.iter().filter(|frame| frame.3).count(), 1);
    }
    #[tokio::test]
    async fn chunks_and_final_tail_preserve_samples() {
        let client = Fake::default();
        let voice = BrowserVoice::default();
        assert_eq!(voice.start(&client).await.unwrap(), 7);
        let samples: Vec<i16> = (0..1000).collect();
        let bytes: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
        for piece in bytes.chunks(2) { voice.feed(&client, piece).await.unwrap(); }
        voice.stop(&client).await.unwrap();
        let sent = client.0.lock().unwrap();
        assert_eq!(sent.iter().map(|x| x.1).collect::<Vec<_>>(), vec![0, 1, 2, 3]);
        assert_eq!(sent.iter().map(|x| x.3).collect::<Vec<_>>(), vec![false, false, false, true]);
        assert_eq!(sent.iter().flat_map(|x| x.2.clone()).collect::<Vec<_>>(), samples);
    }
}
