use std::{future::Future, pin::Pin};

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub trait VoiceClient: Send + Sync + 'static {
    fn listen_start(&self) -> BoxFuture<'_, Result<u32, String>>;
    fn send(&self, stream: u32, seq: u32, pcm: Vec<i16>, last: bool)
        -> BoxFuture<'_, Result<u32, String>>;
    fn listen_cancel(&self, stream: u32) -> BoxFuture<'_, Result<(), String>>;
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
}

#[derive(Default)]
pub struct Capture {
    active: Option<Active>,
    starting: bool,
    transcribing: Option<u32>,
}
struct Active { stream: u32, seq: u32, rest: Vec<i16>, samples: usize }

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
}
impl BrowserVoice {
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
        self.event("error", Some("Se perdió audio de voz. Intenta de nuevo."));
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
