use std::sync::{Arc, Mutex, atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering}, mpsc};
use tauri::{Emitter, Manager};
use nova_control_app::audio::{downmix_f32, downmix_i16, downmix_u16, Chunker, JitterBuffer, PlaybackTiming, StreamingResampler};
use nova_control_core::{ClientError, ControlClient, VoiceEvent, VOICE_MAX_SECONDS, VOICE_SAMPLE_RATE};
use super::voice_state::{capture_core_ended, capture_diagnostic, capture_stop, playback_diagnostic, playback_interrupted, playback_tail_elapsed, CaptureAction, CaptureGate, Event, OutputAvailability, Phase, PlaybackStatus};

#[cfg(not(target_os = "ios"))]
const MIC_ERROR: &str = "Micrófono no disponible o bloqueado en Privacidad de Windows.";
#[cfg(target_os = "ios")]
const MIC_ERROR: &str = "No se pudo acceder al micrófono: flujo de entrada interrumpido";
const AUDIO_ERROR: &str = "No se pudo procesar el audio. Intenta de nuevo.";
const FORMAT_ERROR: &str = "Formato de micrófono no compatible.";
const SEND_ERROR: &str = "Se cortó el envío del audio.";

fn client_error_message(error: &ClientError) -> &'static str {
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

#[derive(Clone, Debug, Default)]
struct DeviceInfo { name: Option<String>, rate: Option<u32>, channels: Option<u16>, format: Option<String>, session: Option<String>, error: Option<String> }

fn output_error(info: &Mutex<DeviceInfo>, step: &str, error: impl std::fmt::Display) {
    let mut info = info.lock().unwrap();
    info.error = Some(format!("{step}: {error}"));
    voice_log(step, &info.error, &info);
}

fn append_voice_log(dir: &std::path::Path, line: &str) -> std::io::Result<()> {
    use std::io::{Read, Seek, SeekFrom, Write};
    const LIMIT: u64 = 256 * 1024;
    const KEEP: u64 = 200 * 1024;
    std::fs::create_dir_all(dir)?;
    let mut file = std::fs::OpenOptions::new().create(true).read(true).write(true).open(dir.join("voice.log"))?;
    let len = file.metadata()?.len();
    if len + line.len() as u64 + 1 > LIMIT {
        file.seek(SeekFrom::Start(len.saturating_sub(KEEP)))?;
        let mut tail = Vec::new();
        file.read_to_end(&mut tail)?;
        if len > KEEP { if let Some(pos) = tail.iter().position(|b| *b == b'\n') { tail.drain(..=pos); } else { tail.clear(); } }
        file.set_len(0)?;
        file.seek(SeekFrom::Start(0))?;
        file.write_all(&tail)?;
    } else { file.seek(SeekFrom::End(0))?; }
    writeln!(file, "{line}")
}

fn voice_log(step: &str, detail: &dyn std::fmt::Debug, device: &DeviceInfo) {
    static LOCK: Mutex<()> = Mutex::new(());
    let Ok(_guard) = LOCK.lock() else { return; };
    let timestamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis();
    let line = format!("timestamp_ms={timestamp} step={step:?} detail={detail:?} device={:?} rate={:?} channels={:?} format={:?}", device.name, device.rate, device.channels, device.format);
    if let Err(error) = super::bridge::state_dir().and_then(|dir| append_voice_log(&dir, &line).map_err(|e| e.to_string())) { eprintln!("voice log: {error}"); }
}
const CAPTURE_CANCELLED: &str = "Grabación cancelada.";
const DEVICE_MISSING: &str = "No se encontró el dispositivo seleccionado; uso el predeterminado.";

use super::settings::{DeviceKind, DEFAULT_DEVICE};

fn open_with_fallback<T>(selected: Option<&str>, mut open: impl FnMut(Option<&str>) -> Result<T, ()>) -> Result<(T, bool), ()> {
    let selected = selected.filter(|name| *name != DEFAULT_DEVICE);
    match open(selected) {
        Ok(value) => Ok((value, false)),
        Err(()) if selected.is_some() => open(None).map(|value| (value, true)),
        Err(()) => Err(()),
    }
}

#[cfg(windows)]
fn devices(kind: DeviceKind) -> Result<Vec<(String, cpal::Device)>, String> {
    use cpal::traits::{DeviceTrait, HostTrait};
    let host = cpal::default_host();
    let all = match kind { DeviceKind::Input => host.input_devices(), DeviceKind::Output => host.output_devices() }
        .map_err(|e| e.to_string())?;
    let mut result = Vec::new();
    for device in all {
        if let Ok(name) = device.name() {
            if name != DEFAULT_DEVICE && !result.iter().any(|(existing, _)| existing == &name) { result.push((name, device)); }
        }
    }
    Ok(result)
}
#[cfg(target_os = "ios")]
fn selected_device(kind: DeviceKind, _: Option<&str>) -> Result<cpal::Device, ()> {
    use cpal::traits::HostTrait;
    match kind { DeviceKind::Input => cpal::default_host().default_input_device(), DeviceKind::Output => cpal::default_host().default_output_device() }.ok_or(())
}
#[cfg(windows)]
fn selected_device(kind: DeviceKind, selected: Option<&str>) -> Result<cpal::Device, ()> {
    use cpal::traits::HostTrait;
    match selected {
        Some(name) => devices(kind).map_err(|_| ())?.into_iter().find(|(candidate, _)| candidate == name).map(|(_, device)| device).ok_or(()),
        None => match kind { DeviceKind::Input => cpal::default_host().default_input_device(), DeviceKind::Output => cpal::default_host().default_output_device() }.ok_or(()),
    }
}
#[tauri::command(async)]
pub fn voice_devices() -> Result<serde_json::Value, String> {
    let settings = super::settings::voice_settings()?;
    #[cfg(windows)]
    let (inputs, outputs) = (devices(DeviceKind::Input).map(|d| d.into_iter().map(|(name, _)| name).collect::<Vec<_>>()), devices(DeviceKind::Output).map(|d| d.into_iter().map(|(name, _)| name).collect::<Vec<_>>()));
    #[cfg(target_os = "ios")]
    let (inputs, outputs): (Result<Vec<String>, String>, Result<Vec<String>, String>) = (Ok(vec!["Predeterminado".into()]), Ok(vec!["Predeterminado".into()]));
    #[cfg(not(any(windows, target_os = "ios")))]
    let (inputs, outputs): (Result<Vec<String>, String>, Result<Vec<String>, String>) = (Ok(vec![]), Ok(vec![]));
    let (inputs, input_error) = match inputs { Ok(names) => (names, None), Err(error) => (vec![], Some(error)) };
    let (outputs, output_error) = match outputs { Ok(names) => (names, None), Err(error) => (vec![], Some(error)) };
    Ok(serde_json::json!({"inputs": inputs, "outputs": outputs, "input": settings.input_device, "output": settings.output_device, "input_error": input_error, "output_error": output_error, "missing_notice": DEVICE_MISSING}))
}
#[tauri::command]
pub fn settings_set_voice_input(name: Option<String>) -> Result<(), String> { super::settings::set_voice_device(DeviceKind::Input, name) }
#[tauri::command]
pub fn settings_set_voice_output(name: Option<String>) -> Result<(), String> { super::settings::set_voice_device(DeviceKind::Output, name) }
// Bound how long a new recording waits for the previous upload to finish.
const FINISHING_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

#[derive(Default)]
pub struct VoiceState {
    capture: tokio::sync::Mutex<CaptureSlot>,
    playback: tokio::sync::Mutex<Option<Playback>>,
    phase: Mutex<Phase>,
    output: Mutex<OutputAvailability>,
    capture_finished: tokio::sync::Notify,
}
#[derive(Default)]
struct CaptureSlot { gate: CaptureGate, starting_action: Option<Arc<AtomicU8>>, active: Option<Capture>, finishing: Option<(u32, Arc<AtomicU8>, Arc<AtomicBool>)> }
impl CaptureSlot {
    fn take_capture(&mut self) -> Option<Capture> {
        self.gate.cancel();
        if let Some(starting) = self.starting_action.take() { starting.store(CaptureAction::Cancel as u8, Ordering::SeqCst); }
        self.active.take()
    }
}
struct Capture { id: u32, action: Arc<AtomicU8>, core_ended: Arc<AtomicBool>, task: tauri::async_runtime::JoinHandle<Result<(), String>> }
struct Playback {
    id: u32,
    action: Arc<AtomicU8>,
    jitter: Arc<Mutex<JitterBuffer>>,
    resampler: StreamingResampler,
}

fn transition(app: &tauri::AppHandle, event: Event, message: Option<&str>) {
    let state = app.state::<VoiceState>();
    let mut phase = state.phase.lock().unwrap();
    let next = phase.transition(event);
    if next == *phase && message.is_none() { return; }
    *phase = next;
    let payload = match message { Some(message) => serde_json::json!({"state":next.label(),"message":message}), None => serde_json::json!({"state":next.label()}) };
    let _ = app.emit("voice-state", payload);
}

async fn abandon_start(state: &VoiceState, token: u64) -> bool {
    let mut slot = state.capture.lock().await;
    if !slot.gate.is_starting(token) { return false; }
    slot.gate.cancel();
    slot.starting_action = None;
    true
}

fn startup_ended(app: &tauri::AppHandle, id: u32, reason: &str) -> Result<(), String> {
    transition(app, Event::Listening(id), None);
    if reason == "error" { voice_log("listen_ended", &(id, reason), &DeviceInfo::default()); }
    if reason == "limit" { transition(app, Event::ListenLimit(id), None); }
    else { transition(app, Event::ListenEnded(id, reason == "error"), if reason == "error" { Some(AUDIO_ERROR) } else { None }); }
    if reason == "error" { Err(AUDIO_ERROR.into()) } else { Ok(()) }
}

async fn wait_for_finishing(slot: &tokio::sync::Mutex<CaptureSlot>, notify: &tokio::sync::Notify, timeout: std::time::Duration) -> bool {
    tokio::time::timeout(timeout, async {
        loop {
            let notified = notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if slot.lock().await.finishing.is_none() { break; }
            notified.await;
        }
    }).await.is_ok()
}

#[tauri::command]
pub async fn voice_listen_start(app: tauri::AppHandle) -> Result<(), String> {
    let state = app.state::<VoiceState>();
    let action = Arc::new(AtomicU8::new(CaptureAction::Running as u8));
    let deadline = tokio::time::Instant::now() + FINISHING_WAIT;
    let (token, previous) = loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if !wait_for_finishing(&state.capture, &state.capture_finished, remaining).await {
            return Err("La grabación anterior aún se está enviando.".into());
        }
        let mut slot = state.capture.lock().await;
        if slot.finishing.is_some() { continue; }
        let previous = if slot.active.as_ref().is_some_and(|c| c.action.load(Ordering::SeqCst) != CaptureAction::Running as u8) {
            slot.gate.cancel();
            slot.active.take()
        } else { None };
        let token = slot.gate.reserve().ok_or_else(|| "Ya hay una grabación en curso.".to_string())?;
        slot.starting_action = Some(action.clone());
        break (token, previous);
    };
    if let Some(previous) = previous { let _ = previous.task.await; }
    if action.load(Ordering::SeqCst) != CaptureAction::Running as u8 { return Err(CAPTURE_CANCELLED.into()); }
    let selected = super::settings::voice_settings().ok().and_then(|settings| settings.input_device);
    let device = Arc::new(Mutex::new(DeviceInfo { name: selected.clone(), ..DeviceInfo::default() }));
    let client = match super::bridge::client(&app) {
        Ok(c) => c,
        Err(e) => { voice_log("client", &e, &device.lock().unwrap()); if abandon_start(&state, token).await { transition(&app, Event::Error, Some("Sin conexión.")); } return Err(e); }
    };
    let playback = { state.playback.lock().await.take() };
    if let Some(playback) = playback {
        stop_playback(&playback);
        if let Err(error) = client.speak_cancel(playback.id).await {
            voice_log("speak_cancel", &error, &device.lock().unwrap());
            let message = client_error_message(&error);
            if abandon_start(&state, token).await { transition(&app, Event::Error, Some(message)); }
            return Err(message.into());
        }
    }
    if action.load(Ordering::SeqCst) != CaptureAction::Running as u8 { return Err(CAPTURE_CANCELLED.into()); }
    let started = std::time::Instant::now();
    let accepted = match client.listen_start(Some(VOICE_MAX_SECONDS * 1000)).await {
        Ok(value) => value,
        Err(error) => { voice_log("listen_start", &error, &device.lock().unwrap()); let message = client_error_message(&error); if abandon_start(&state, token).await { transition(&app, Event::Error, Some(message)); } return Err(message.into()); }
    };
    let id = accepted.stream_id;
    voice_log("listen_accept", &id, &device.lock().unwrap());
    {
        let mut slot = state.capture.lock().await;
        if !slot.gate.is_starting(token) {
            drop(slot);
            let _ = client.listen_cancel(id).await;
            return Err(CAPTURE_CANCELLED.into());
        }
        slot.gate.set_starting_id(token, id);
        if let Some(reason) = slot.gate.take_end(token, id) {
            slot.gate.cancel(); slot.starting_action = None;
            return startup_ended(&app, id, &reason);
        }
    }
    let (samples_tx, samples_rx) = mpsc::sync_channel::<Vec<i16>>(32);
    let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
    let capture_action = action.clone();
    let capture_device = device.clone();
    std::thread::spawn(move || input_thread(id, selected, capture_device, capture_action, samples_tx, ready_tx));
    let ready = ready_rx.await;
    let mut slot = state.capture.lock().await;
    if let Some(reason) = slot.gate.take_end(token, id) {
        capture_core_ended(&action);
        slot.gate.cancel(); slot.starting_action = None;
        return startup_ended(&app, id, &reason);
    }
    let (rate, missing) = match ready {
        Ok(Ok(value)) => value,
        error => {
            voice_log("input_ready", &error, &device.lock().unwrap());
            #[cfg(target_os = "ios")]
            let message = format!("No se pudo acceder al micrófono: {}", device.lock().unwrap().error.clone().unwrap_or_else(|| "hilo de entrada terminado".into()));
            #[cfg(not(target_os = "ios"))]
            let message = match error { Ok(Err(InputError::Format)) => FORMAT_ERROR, Ok(Err(InputError::PermissionDenied)) => "Nova no tiene permiso para usar el micrófono. Actívalo en Ajustes › Privacidad › Micrófono.", _ => MIC_ERROR }.to_string();
            action.store(CaptureAction::Cancel as u8, Ordering::SeqCst);
            let owned = slot.gate.is_starting(token);
            if owned { slot.gate.cancel(); slot.starting_action = None; }
            drop(slot);
            let _ = client.listen_cancel(id).await;
            if owned { transition(&app, Event::Error, Some(&message)); }
            return Err(message);
        }
    };
    if !slot.gate.activate(token) {
        drop(slot);
        action.store(CaptureAction::Cancel as u8, Ordering::SeqCst);
        let _ = client.listen_cancel(id).await;
        return Err(CAPTURE_CANCELLED.into());
    }
    slot.starting_action = None;
    transition(&app, Event::Listening(id), missing.then_some(DEVICE_MISSING));
    let worker_action = action.clone();
    let core_ended = Arc::new(AtomicBool::new(false));
    let worker_core_ended = core_ended.clone();
    let worker_app = app.clone();
    let task = tauri::async_runtime::spawn(async move { capture_worker(worker_app, client, id, rate, device, samples_rx, worker_action, worker_core_ended, started).await });
    slot.active = Some(Capture { id, action, core_ended, task });
    Ok(())
}

async fn finish_capture(app: tauri::AppHandle, action: CaptureAction) -> Result<(), String> {
    let state = app.state::<VoiceState>();
    let capture = {
        let mut slot = state.capture.lock().await;
        let capture = slot.take_capture();
        if let Some(capture) = &capture { slot.finishing = Some((capture.id, capture.action.clone(), capture.core_ended.clone())); }
        capture
    };
    let Some(capture) = capture else { return Ok(()); };
    capture_stop(&capture.action, action);
    // The supervisor owns and joins the capture even if the command caller goes away.
    let (done, result) = tokio::sync::oneshot::channel();
    tauri::async_runtime::spawn(async move {
        let outcome = capture.task.await.map_err(|_| AUDIO_ERROR.to_string()).and_then(|result| result);
        let state = app.state::<VoiceState>();
        let mut slot = state.capture.lock().await;
        if slot.finishing.as_ref().is_some_and(|(_, action, _)| Arc::ptr_eq(action, &capture.action)) { slot.finishing = None; state.capture_finished.notify_waiters(); }
        let _ = done.send(outcome);
    });
    result.await.map_err(|_| AUDIO_ERROR.to_string())?
}
#[tauri::command]
pub async fn voice_listen_stop(app: tauri::AppHandle) -> Result<(), String> { finish_capture(app, CaptureAction::Finish).await }
#[tauri::command]
pub async fn voice_listen_cancel(app: tauri::AppHandle) -> Result<(), String> { finish_capture(app, CaptureAction::Cancel).await }

#[derive(Debug)]
enum InputError { Format, PermissionDenied, Unavailable }

#[cfg(any(windows, target_os = "ios"))]
fn input_thread(id: u32, selected: Option<String>, info: Arc<Mutex<DeviceInfo>>, action: Arc<AtomicU8>, tx: mpsc::SyncSender<Vec<i16>>, ready: tokio::sync::oneshot::Sender<Result<(u32, bool), InputError>>) {
    use cpal::traits::{DeviceTrait, StreamTrait};
    #[cfg(target_os = "ios")]
    let (fresh_grant, _session) = {
        use super::ios_audio::{self, PermissionError};
        let fresh_grant = match ios_audio::request_record_permission() {
            Ok(granted) => granted,
            Err(error) => {
                let (kind, detail) = match error { PermissionError::Denied => (InputError::PermissionDenied, "permiso denegado"), PermissionError::Unavailable => (InputError::Unavailable, "solicitud de permiso agotada o interrumpida") };
                output_error(&info, "permiso", detail);
                let _ = ready.send(Err(kind));
                return;
            }
        };
        if action.load(Ordering::SeqCst) != CaptureAction::Running as u8 { let _ = ready.send(Err(InputError::Unavailable)); return; }
        match ios_audio::acquire_session() {
            Ok(session) => (fresh_grant, session),
            Err(error) => { output_error(&info, "sesión", error); let _ = ready.send(Err(InputError::Unavailable)); return; }
        }
    };
    let dropped = Arc::new(AtomicU64::new(0));
    let mut format_error = false;
    let retryable = std::cell::Cell::new(false);
    let mut open = || open_with_fallback(selected.as_deref(), |name| -> Result<(cpal::Stream, u32), ()> {
        format_error = false;
        retryable.set(false);
        let device = selected_device(DeviceKind::Input, name).map_err(|_| output_error(&info, "input_device", "dispositivo no disponible"))?;
        let config = device.default_input_config().map_err(|error| output_error(&info, "input_config", error))?;
        *info.lock().unwrap() = DeviceInfo { name: device.name().ok(), rate: Some(config.sample_rate().0), channels: Some(config.channels()), format: Some(format!("{:?}", config.sample_format())), ..DeviceInfo::default() };
        voice_log("input_config", &"capture start", &info.lock().unwrap());
        let rate = config.sample_rate().0;
        let channels = config.channels() as usize;
        let dropped_callback = dropped.clone();
        let tx = tx.clone();
        let send = move |data: Vec<i16>| { if let Err(mpsc::TrySendError::Full(_)) = tx.try_send(data) { dropped_callback.fetch_add(1, Ordering::Relaxed); } };
        let error_action = action.clone();
        let error_info = info.clone();
        let on_error = move |error| { output_error(&error_info, "input_stream", error); error_action.store(CaptureAction::Error as u8, Ordering::SeqCst); };
        let stream = match config.sample_format() {
            cpal::SampleFormat::F32 => device.build_input_stream(&config.clone().into(), move |data: &[f32], _| send(downmix_f32(data, channels)), on_error, None),
            cpal::SampleFormat::I16 => device.build_input_stream(&config.clone().into(), move |data: &[i16], _| send(downmix_i16(data, channels)), on_error, None),
            cpal::SampleFormat::U16 => device.build_input_stream(&config.clone().into(), move |data: &[u16], _| send(downmix_u16(data, channels)), on_error, None),
            other => { format_error = true; output_error(&info, "input_format", format!("no compatible: {other:?}")); return Err(()); },
        }.map_err(|error| { retryable.set(true); output_error(&info, "input_build", error); })?;
        stream.play().map_err(|error| { retryable.set(true); output_error(&info, "input_play", error); })?;
        Ok((stream, rate))
    });
    let result = open();
    #[cfg(target_os = "ios")]
    let result = if result.is_err() && fresh_grant && retryable.get() && action.load(Ordering::SeqCst) == CaptureAction::Running as u8 {
        match super::ios_audio::restart_session() {
            Ok(()) => open(),
            Err(error) => { output_error(&info, "sesión al reintentar", error); Err(()) }
        }
    } else { result };
    drop(open);
    match result { Ok(((stream, rate), missing)) => { let _ = ready.send(Ok((rate, missing))); while action.load(Ordering::SeqCst) == CaptureAction::Running as u8 { std::thread::sleep(std::time::Duration::from_millis(10)); } drop(stream); }, Err(()) => { let _ = ready.send(Err(if format_error { InputError::Format } else { InputError::Unavailable })); } }
    if let Some(message) = capture_diagnostic(id, dropped.load(Ordering::Relaxed)) { eprintln!("{message}"); }
}
#[cfg(not(any(windows, target_os = "ios")))]
fn input_thread(_: u32, _: Option<String>, _: Arc<Mutex<DeviceInfo>>, _: Arc<AtomicU8>, _: mpsc::SyncSender<Vec<i16>>, ready: tokio::sync::oneshot::Sender<Result<(u32, bool), InputError>>) { let _ = ready.send(Err(InputError::Unavailable)); }

fn input_runtime_error(info: &Mutex<DeviceInfo>) -> String {
    #[cfg(target_os = "ios")]
    { format!("No se pudo acceder al micrófono: {}", info.lock().unwrap().error.as_deref().unwrap_or("flujo de entrada interrumpido")) }
    #[cfg(not(target_os = "ios"))]
    { let _ = info; MIC_ERROR.into() }
}

async fn capture_worker(app: tauri::AppHandle, client: Arc<ControlClient>, id: u32, rate: u32, device: Arc<Mutex<DeviceInfo>>, rx: mpsc::Receiver<Vec<i16>>, action: Arc<AtomicU8>, core_ended: Arc<AtomicBool>, started: std::time::Instant) -> Result<(), String> {
    let mut resampler = match StreamingResampler::new(rate, VOICE_SAMPLE_RATE) {
        Ok(value) => value,
        Err(error) => { voice_log("input_resampler", &error, &device.lock().unwrap()); action.store(CaptureAction::Error as u8, Ordering::SeqCst); let _ = client.listen_cancel(id).await; transition(&app, Event::Error, Some(FORMAT_ERROR)); return Err(FORMAT_ERROR.into()); }
    };
    let mut chunker = Chunker::new();
    let mut seq = 0;
    let error_app = app.clone();
    let error_client = client.clone();
    let error_action = action.clone();
    let error_core_ended = core_ended.clone();
    let result: Result<(), String> = async move {
        loop {
            if started.elapsed() >= std::time::Duration::from_millis(u64::from(VOICE_MAX_SECONDS) * 1000 + 500) { let _ = action.compare_exchange(CaptureAction::Running as u8, CaptureAction::Finish as u8, Ordering::SeqCst, Ordering::SeqCst); }
            if action.load(Ordering::SeqCst) >= CaptureAction::Cancel as u8 { break; }
            match rx.try_recv() {
                Ok(samples) => for chunk in chunker.push(&resampler.push(&samples)) {
                    // The core silently drops frames already in flight after stream end.
                    if core_ended.load(Ordering::SeqCst) { break; }
                    seq = client.send_audio(id, seq, &chunk, false).await.map_err(|error| { voice_log("send_audio", &error, &device.lock().unwrap()); SEND_ERROR.to_string() })?;
                },
                Err(mpsc::TryRecvError::Disconnected) => {
                    if action.load(Ordering::SeqCst) == CaptureAction::Running as u8 { return Err(input_runtime_error(&device)); }
                    break;
                },
                Err(mpsc::TryRecvError::Empty) => tokio::time::sleep(std::time::Duration::from_millis(5)).await,
            }
        }
        match action.load(Ordering::SeqCst) {
            value if value == CaptureAction::Cancel as u8 => { if !core_ended.load(Ordering::SeqCst) { let _ = client.listen_cancel(id).await; transition(&app, Event::ListenEnded(id, false), None); } },
            value if value == CaptureAction::Error as u8 => return Err(input_runtime_error(&device)),
            value if value == CaptureAction::CoreEnded as u8 => {}, // The core already ended this stream: do not send a tail or cancel.
            _ => {
                for chunk in chunker.push(&resampler.flush()) {
                    if core_ended.load(Ordering::SeqCst) { break; }
                    seq = client.send_audio(id, seq, &chunk, false).await.map_err(|error| { voice_log("send_audio", &error, &device.lock().unwrap()); SEND_ERROR.to_string() })?;
                }
                if !core_ended.load(Ordering::SeqCst) {
                    client.send_audio(id, seq, &chunker.finish(), true).await.map_err(|error| { voice_log("send_audio", &error, &device.lock().unwrap()); SEND_ERROR.to_string() })?;
                    transition(&app, Event::Transcribing(id), None);
                }
            }
        }
        Ok(())
    }.await;
    if error_action.load(Ordering::SeqCst) == CaptureAction::CoreEnded as u8 { return Ok(()); }
    if let Err(error) = &result { error_action.store(CaptureAction::Error as u8, Ordering::SeqCst); if !error_core_ended.load(Ordering::SeqCst) { let _ = error_client.listen_cancel(id).await; } transition(&error_app, Event::Error, Some(error)); }
    result
}

pub async fn offline(app: &tauri::AppHandle) {
    let state = app.state::<VoiceState>();
    let capture = {
        let mut slot = state.capture.lock().await;
        slot.take_capture()
    };
    if let Some(capture) = capture { capture.action.store(CaptureAction::Cancel as u8, Ordering::SeqCst); capture.task.abort(); }
    if let Some(playback) = state.playback.lock().await.take() { stop_playback(&playback); }
    state.output.lock().unwrap().disconnect();
    transition(app, Event::Offline, None);
}

pub async fn voice_desync(app: &tauri::AppHandle, client: &Arc<ControlClient>) {
    voice_log("voice_desync", &"voice event stream desynchronized", &DeviceInfo::default());
    cleanup_error(app, client, "Se perdió audio de voz. Intenta de nuevo.").await;
}

async fn cleanup_error(app: &tauri::AppHandle, client: &Arc<ControlClient>, message: &str) {
    let _ = finish_capture(app.clone(), CaptureAction::Cancel).await;
    let state = app.state::<VoiceState>();
    if let Some(playback) = state.playback.lock().await.take() {
        stop_playback(&playback);
        let _ = client.speak_cancel(playback.id).await;
    }
    transition(app, Event::Error, Some(message));
}

fn stop_playback(playback: &Playback) {
    playback.action.store(PlaybackStatus::Stopped as u8, Ordering::SeqCst);
    if let Ok(mut jitter) = playback.jitter.lock() {
        if let Some(message) = playback_diagnostic(playback.id, jitter.underruns(), jitter.dropped_samples()) { eprintln!("{message}"); }
        jitter.clear();
    }
}

pub async fn voice_event(app: &tauri::AppHandle, client: &Arc<ControlClient>, event: VoiceEvent) {
    let state = app.state::<VoiceState>();
    match event {
        VoiceEvent::SpeakStart { stream_id, sample_rate, .. } => {
            let timing = Arc::new(Mutex::new(PlaybackTiming::new(std::time::Instant::now())));
            let mut slot = state.playback.lock().await;
            if let Some(old) = slot.take() { stop_playback(&old); }
            let action = Arc::new(AtomicU8::new(PlaybackStatus::Running as u8));
            let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
            let thread_action = action.clone();
            let selected = super::settings::voice_settings().ok().and_then(|settings| settings.output_device);
            let device = Arc::new(Mutex::new(DeviceInfo { name: selected.clone(), ..DeviceInfo::default() }));
            let output_device = device.clone();
            std::thread::spawn(move || output_thread(selected, output_device, thread_action, timing, Some(stream_id), ready_tx));
            let (rate, jitter, missing) = match ready_rx.await {
                Ok(Ok(value)) => value,
                _error => { action.store(PlaybackStatus::Stopped as u8, Ordering::SeqCst); state.output.lock().unwrap().fail(); let _ = client.speak_cancel(stream_id).await; let detail = device.lock().unwrap().error.clone().unwrap_or_else(|| "Altavoz no disponible.".into()); transition(app, Event::Error, Some(&detail)); return; }
            };
            let resampler = match StreamingResampler::new(sample_rate, rate) {
                Ok(value) => value,
                Err(error) => { voice_log("output_resampler", &error, &device.lock().unwrap()); action.store(PlaybackStatus::Stopped as u8, Ordering::SeqCst); let _ = client.speak_cancel(stream_id).await; transition(app, Event::Error, Some(&format!("output_resampler: {error}"))); return; }
            };
            *slot = Some(Playback { id: stream_id, action: action.clone(), jitter, resampler });
            transition(app, Event::Speaking(stream_id), missing.then_some(DEVICE_MISSING));
            let handle = app.clone();
            let client = client.clone();
            tauri::async_runtime::spawn(async move {
                let mut drained_at = None;
                loop {
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                    let status = action.load(Ordering::SeqCst);
                    if status == PlaybackStatus::Running as u8 { continue; }
                    if status == PlaybackStatus::Drained as u8 {
                        let since = drained_at.get_or_insert_with(std::time::Instant::now);
                        if !playback_tail_elapsed(since.elapsed()) { continue; }
                    }
                    let state = handle.state::<VoiceState>();
                    let mut slot = state.playback.lock().await;
                    if !slot.as_ref().is_some_and(|p| p.id == stream_id && Arc::ptr_eq(&p.action, &action)) { return; }
                    let playback = slot.take().unwrap();
                    stop_playback(&playback);
                    drop(slot);
                    if status == PlaybackStatus::Drained as u8 {
                        state.output.lock().unwrap().playback_succeeded();
                        match client.speak_done(stream_id).await {
                            Ok(()) => transition(&handle, Event::SpeakEnded(stream_id), None),
                            Err(error) => { voice_log("speak_done", &error, &device.lock().unwrap()); transition(&handle, Event::Error, Some(client_error_message(&error))); }
                        }
                    } else if status == PlaybackStatus::Error as u8 {
                        let _ = client.speak_cancel(stream_id).await;
                        state.output.lock().unwrap().fail();
                        let detail = device.lock().unwrap().error.clone().unwrap_or_else(|| "No se pudo reproducir el audio.".into());
                        transition(&handle, Event::Error, Some(&detail));
                    }
                    return;
                }
            });
        }
        VoiceEvent::SpeakAudio { stream_id, pcm, last, .. } => {
            let mut slot = state.playback.lock().await;
            if let Some(playback) = slot.as_mut().filter(|p| p.id == stream_id && p.action.load(Ordering::SeqCst) == PlaybackStatus::Running as u8) {
                let mut samples = playback.resampler.push(&pcm);
                if last { samples.extend(playback.resampler.flush()); }
                if let Ok(mut jitter) = playback.jitter.lock() { jitter.push(&samples); if last { jitter.mark_last(); } }
            }
        }
        VoiceEvent::SpeakEnd { stream_id, reason } => {
            let mut slot = state.playback.lock().await;
            if let Some(playback) = slot.as_mut().filter(|p| p.id == stream_id) {
                let interrupted = playback_interrupted(reason.as_deref());
                if interrupted {
                    stop_playback(&slot.take().unwrap());
                } else {
                    let tail = playback.resampler.flush();
                    if let Ok(mut jitter) = playback.jitter.lock() { jitter.push(&tail); jitter.mark_last(); }
                }
                transition(app, Event::SpeakEndReceived(stream_id, interrupted), None);
            }
        }
        VoiceEvent::Transcript { stream_id, .. } => transition(app, Event::Transcript(stream_id), None),
        VoiceEvent::ListenEnded { stream_id, reason } => {
            let matches_stream = { matches!(*state.phase.lock().unwrap(), Phase::Listening(id) | Phase::Transcribing(id) if id == stream_id) };
            let capture = {
                let mut slot = state.capture.lock().await;
                slot.gate.record_end(stream_id, &reason);
                if slot.gate.starting_stream(stream_id) { if let Some(action) = &slot.starting_action { capture_core_ended(action); } }
                if let Some((id, action, ended)) = &slot.finishing { if *id == stream_id { ended.store(true, Ordering::SeqCst); capture_core_ended(action); } }
                if slot.active.as_ref().is_some_and(|c| c.id == stream_id) {
                    slot.gate.cancel();
                    let capture = slot.active.take();
                    if let Some(active) = &capture { active.core_ended.store(true, Ordering::SeqCst); capture_core_ended(&active.action); }
                    capture
                } else { None }
            };
            if reason == "error" { voice_log("listen_ended", &(stream_id, &reason), &DeviceInfo::default()); }
            if reason == "limit" { transition(app, Event::ListenLimit(stream_id), None); }
            else { transition(app, Event::ListenEnded(stream_id, reason == "error"), if reason == "error" && matches_stream { Some(AUDIO_ERROR) } else { None }); }
            if let Some(active) = capture { let _ = active.task.await; }
        }
        VoiceEvent::VoiceRejected { command, stream_id, code, message } => {
            voice_log("voice_rejected", &(command, stream_id, &code, &message), &DeviceInfo::default());
            if super::voice_state::settings_rejection(command) {
                let notice = super::settings::rejection_notice(|| super::settings::set_voice(false));
                #[cfg(target_os = "ios")]
                if let Err(error) = super::ios_audio::set_voice_enabled(false) { eprintln!("iOS audio session: {error}"); }
                let _ = app.emit("settings-voice-rejected", serde_json::json!({"message": notice}));
                return;
            }
            let current = state.phase.lock().unwrap().accepts_rejection(command, stream_id);
            if !current {
                eprintln!("ignoring stale voice rejection: {command:?} {stream_id:?}: {code}: {message}");
                return;
            }
            // Tear down only the rejected stream, never an unrelated capture.
            if matches!(command, nova_control_core::VoiceCommandKind::ListenCancel) {
                let capture = {
                    let mut slot = state.capture.lock().await;
                    if slot.active.as_ref().is_some_and(|c| Some(c.id) == stream_id) {
                        slot.gate.cancel();
                        slot.active.take()
                    } else { None }
                };
                if let Some(capture) = capture { capture_stop(&capture.action, CaptureAction::Cancel); let _ = capture.task.await; }
            } else {
                let mut playback = state.playback.lock().await;
                if playback.as_ref().is_some_and(|p| Some(p.id) == stream_id) {
                    stop_playback(&playback.take().unwrap());
                }
            }
            transition(app, Event::Error, Some("La solicitud de voz fue rechazada."));
        }
    }
}

fn fill_output<T: Copy>(output: &mut [T], channels: usize, jitter: &Mutex<JitterBuffer>, action: &AtomicU8, timing: &Mutex<PlaybackTiming>, silence: T, convert: impl Fn(i16) -> T) {
    output.fill(silence);
    if channels == 0 { return; }
    if let Ok(mut buffer) = jitter.try_lock() {
        let mut mono = vec![0; output.len() / channels];
        buffer.fill(&mut mono);
        if let Ok(mut timing) = timing.try_lock() { timing.observe(&mono, std::time::Instant::now()); }
        for (frame, sample) in output.chunks_exact_mut(channels).zip(mono) { frame.fill(convert(sample)); }
        if buffer.is_drained() { let _ = action.compare_exchange(PlaybackStatus::Running as u8, PlaybackStatus::Drained as u8, Ordering::SeqCst, Ordering::SeqCst); }
    }
}

#[tauri::command]
pub async fn voice_test_microphone(window: tauri::WebviewWindow, app: tauri::AppHandle) -> Result<serde_json::Value, String> {
    if window.label() != "main" { return Err("Solo la ventana principal puede probar el micrófono".into()); }
    let state = app.state::<VoiceState>();
    let mut slot = state.capture.lock().await;
    if slot.finishing.is_some() { return Err("La grabación anterior aún se está enviando.".into()); }
    let token = slot.gate.reserve().ok_or_else(|| "Ya hay una grabación en curso.".to_string())?;
    let action = Arc::new(AtomicU8::new(CaptureAction::Running as u8));
    slot.starting_action = Some(action.clone());
    drop(slot);
    let info = Arc::new(Mutex::new(DeviceInfo::default()));
    let selected = super::settings::voice_settings().ok().and_then(|settings| settings.input_device);
    let (tx, rx) = mpsc::sync_channel(32);
    let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
    let thread_info = info.clone();
    let thread_action = action.clone();
    std::thread::spawn(move || input_thread(0, selected, thread_info, thread_action, tx, ready_tx));
    let mut peak = 0.0_f32;
    let mut result = match ready_rx.await {
        Ok(Ok(_)) => {
            let end = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
            while tokio::time::Instant::now() < end && action.load(Ordering::SeqCst) == CaptureAction::Running as u8 {
                while let Ok(samples) = rx.try_recv() { peak = peak.max(nova_control_app::audio::peak_level(&samples)); }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
            while let Ok(samples) = rx.try_recv() { peak = peak.max(nova_control_app::audio::peak_level(&samples)); }
            if action.load(Ordering::SeqCst) == CaptureAction::Running as u8 { "ok".to_string() } else { input_runtime_error(&info) }
        },
        _ => format!("No se pudo acceder al micrófono: {}", info.lock().unwrap().error.as_deref().unwrap_or("hilo de entrada terminado")),
    };
    if action.load(Ordering::SeqCst) == CaptureAction::Cancel as u8 { result = CAPTURE_CANCELLED.into(); }
    action.store(CaptureAction::Cancel as u8, Ordering::SeqCst);
    let mut slot = state.capture.lock().await;
    if slot.gate.is_starting(token) { slot.gate.cancel(); slot.starting_action = None; }
    let info = info.lock().unwrap();
    Ok(serde_json::json!({"input_device": info.name, "sample_rate": info.rate, "channels": info.channels, "sample_format": info.format, "peak": peak, "result": result}))
}

#[tauri::command]
pub async fn voice_test_tone(app: tauri::AppHandle) -> serde_json::Value {
    let state = app.state::<VoiceState>();
    let playback = state.playback.lock().await;
    let info = Arc::new(Mutex::new(DeviceInfo::default()));
    let action = Arc::new(AtomicU8::new(PlaybackStatus::Running as u8));
    let timing = Arc::new(Mutex::new(PlaybackTiming::new(std::time::Instant::now())));
    let result = if playback.is_some() {
        "Hay una reproducción en curso.".to_string()
    } else {
        let selected = super::settings::voice_settings().ok().and_then(|settings| settings.output_device);
        let (tx, rx) = tokio::sync::oneshot::channel();
        let thread_info = info.clone();
        let thread_action = action.clone();
        let thread_timing = timing.clone();
        std::thread::spawn(move || output_thread(selected, thread_info, thread_action, thread_timing, None, tx));
        match tokio::time::timeout(std::time::Duration::from_secs(5), rx).await {
            Ok(Ok(Ok((rate, jitter, _)))) => {
                { let mut buffer = jitter.lock().unwrap(); buffer.push(&nova_control_app::audio::test_tone(rate)); buffer.mark_last(); }
                let done = tokio::time::timeout(std::time::Duration::from_secs(5), async {
                    loop {
                        let status = action.load(Ordering::SeqCst);
                        if status != PlaybackStatus::Running as u8 { break status; }
                        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                    }
                }).await;
                match done {
                    Ok(status) if status == PlaybackStatus::Drained as u8 => {
                        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                        if action.load(Ordering::SeqCst) == PlaybackStatus::Error as u8 { info.lock().unwrap().error.clone().unwrap_or_else(|| "output stream error".into()) } else { "ok".into() }
                    },
                    Ok(_) => info.lock().unwrap().error.clone().unwrap_or_else(|| "output stream error".into()),
                    Err(_) => "Tiempo agotado esperando el audio.".into(),
                }
            },
            _ => info.lock().unwrap().error.clone().unwrap_or_else(|| "No se pudo abrir la salida de audio.".into()),
        }
    };
    action.store(PlaybackStatus::Stopped as u8, Ordering::SeqCst);
    let info = info.lock().unwrap();
    let first_output_ms = timing.lock().unwrap().first_output_ms();
    serde_json::json!({"platform": std::env::consts::OS, "output_device": info.name, "sample_rate": info.rate, "channels": info.channels, "sample_format": info.format, "session": info.session, "first_output_ms": first_output_ms, "prefill_ms": 100, "result": result})
}

#[cfg(any(windows, target_os = "ios"))]
fn output_thread(selected: Option<String>, info: Arc<Mutex<DeviceInfo>>, action: Arc<AtomicU8>, timing: Arc<Mutex<PlaybackTiming>>, utterance: Option<u32>, ready: tokio::sync::oneshot::Sender<Result<(u32, Arc<Mutex<JitterBuffer>>, bool), ()>>) {
    use cpal::traits::{DeviceTrait, StreamTrait};
    #[cfg(target_os = "ios")]
    let _session = match super::ios_audio::acquire_session() {
        Ok(session) => session,
        Err(error) => { output_error(&info, "iOS audio session", error); let _ = ready.send(Err(())); return; }
    };
    #[cfg(target_os = "ios")]
    match super::ios_audio::prepare_playback_route() {
        Ok(session) => info.lock().unwrap().session = Some(session),
        Err(error) => { output_error(&info, "iOS audio route", error); let _ = ready.send(Err(())); return; }
    }
    let result = open_with_fallback(selected.as_deref(), |name| -> Result<_, ()> {
        let device = selected_device(DeviceKind::Output, name).map_err(|_| output_error(&info, "output_device", "device unavailable"))?;
        let config = device.default_output_config().map_err(|error| output_error(&info, "output_config", error))?;
        { let mut details = info.lock().unwrap(); details.name = device.name().ok(); details.rate = Some(config.sample_rate().0); details.channels = Some(config.channels()); details.format = Some(format!("{:?}", config.sample_format())); details.error = None; }
        let rate = config.sample_rate().0;
        let channels = config.channels() as usize;
        let jitter = Arc::new(Mutex::new(JitterBuffer::new(rate).map_err(|error| output_error(&info, "output_buffer", error))?));
        let callback_jitter = jitter.clone();
        let callback_action = action.clone();
        let callback_timing = timing.clone();
        let error_action = action.clone();
        let error_info = info.clone();
        let on_error = move |error| { output_error(&error_info, "output_stream", error); let _ = error_action.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |current| (current == PlaybackStatus::Running as u8 || current == PlaybackStatus::Drained as u8).then_some(PlaybackStatus::Error as u8)); };
        let stream = match config.sample_format() {
            cpal::SampleFormat::F32 => device.build_output_stream(&config.clone().into(), move |out: &mut [f32], _| fill_output(out, channels, &callback_jitter, &callback_action, &callback_timing, 0.0, to_f32), on_error, None),
            cpal::SampleFormat::I16 => device.build_output_stream(&config.clone().into(), move |out: &mut [i16], _| fill_output(out, channels, &callback_jitter, &callback_action, &callback_timing, 0, |v| v), on_error, None),
            cpal::SampleFormat::U16 => device.build_output_stream(&config.clone().into(), move |out: &mut [u16], _| fill_output(out, channels, &callback_jitter, &callback_action, &callback_timing, 32768, to_u16), on_error, None),
            other => { output_error(&info, "output_format", format!("unsupported {other:?}")); return Err(()); },
        }.map_err(|error| output_error(&info, "output_build", error))?;
        stream.play().map_err(|error| output_error(&info, "output_play", error))?;
        Ok((stream, rate, jitter))
    });
    match result { Ok(((stream, rate, jitter), missing)) => { let _ = ready.send(Ok((rate, jitter, missing))); while matches!(action.load(Ordering::SeqCst), value if value == PlaybackStatus::Running as u8 || value == PlaybackStatus::Drained as u8) { std::thread::sleep(std::time::Duration::from_millis(10)); } drop(stream); if let Some(id) = utterance { eprintln!("voice playback stream_id={id} first_output_ms={:?} prefill_ms=100", timing.lock().unwrap().first_output_ms()); } }, Err(()) => { if let Some(id) = utterance { eprintln!("voice playback stream_id={id} first_output_ms=None prefill_ms=100"); } let _ = ready.send(Err(())); } }
}
#[cfg(not(any(windows, target_os = "ios")))]
fn output_thread(_: Option<String>, _: Arc<Mutex<DeviceInfo>>, _: Arc<AtomicU8>, _: Arc<Mutex<PlaybackTiming>>, _: Option<u32>, ready: tokio::sync::oneshot::Sender<Result<(u32, Arc<Mutex<JitterBuffer>>, bool), ()>>) { let _ = ready.send(Err(())); }

// PCM16 is signed; unsigned device formats center silence at 32768.
fn to_u16(sample: i16) -> u16 { (sample as i32 + 32768) as u16 }
fn to_f32(sample: i16) -> f32 { sample as f32 / 32768.0 }

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn client_error_messages_are_specific() {
        use nova_control_core::ClientError;
        for (code, expected) in [("busy", "Nova ya te está escuchando."), ("stt_unavailable", "La transcripción no está disponible en el servidor."), ("unsupported", "El servidor no admite voz."), ("rate_limited", "Demasiadas solicitudes de voz. Intenta más tarde."), ("muted", "El micrófono está silenciado en el servidor."), ("unauthorized", "No tienes permiso para usar la voz."), ("other", AUDIO_ERROR)] {
            assert_eq!(client_error_message(&ClientError::Core { code: code.into(), message: "detail".into() }), expected);
        }
        assert_eq!(client_error_message(&ClientError::Offline), "Sin conexión.");
        assert_eq!(client_error_message(&ClientError::Timeout), "El servidor tardó demasiado en responder.");
        assert_eq!(client_error_message(&ClientError::Protocol("detail".into())), AUDIO_ERROR);
        assert_eq!(AUDIO_ERROR, "No se pudo procesar el audio. Intenta de nuevo.");
    }
    #[test]
    fn voice_log_is_bounded_and_keeps_recent_complete_lines() {
        let dir = std::env::temp_dir().join(format!("nova-voice-log-{}-{:?}", std::process::id(), std::thread::current().id()));
        std::fs::create_dir_all(&dir).unwrap();
        for i in 0..4000 { append_voice_log(&dir, &format!("line {i:04} {}", "x".repeat(100))).unwrap(); }
        let log = std::fs::read_to_string(dir.join("voice.log")).unwrap();
        assert!(log.len() <= 256 * 1024);
        assert!(log.starts_with("line "));
        assert!(log.contains("line 3999 "));
        assert!(!log.contains("line 0000 "));
        std::fs::remove_dir_all(&dir).unwrap();
    }
    #[tokio::test]
    async fn starting_waits_for_finishing_capture_without_taking_it() {
        let slot = Arc::new(tokio::sync::Mutex::new(CaptureSlot::default()));
        let notify = Arc::new(tokio::sync::Notify::new());
        assert!(wait_for_finishing(&slot, &notify, std::time::Duration::from_millis(50)).await);
        slot.lock().await.finishing = Some((7, Arc::new(AtomicU8::new(1)), Arc::new(AtomicBool::new(false))));
        assert!(!wait_for_finishing(&slot, &notify, std::time::Duration::from_millis(5)).await);
        assert!(slot.lock().await.finishing.is_some());
        let other_slot = slot.clone();
        let other_notify = notify.clone();
        let task = tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            other_slot.lock().await.finishing = None;
            other_notify.notify_waiters();
        });
        assert!(wait_for_finishing(&slot, &notify, std::time::Duration::from_secs(1)).await);
        task.await.unwrap();
    }
    #[test]
    fn output_duplicates_mono_and_uses_silence_on_contention() {
        let jitter = Mutex::new(JitterBuffer::new(10).unwrap());
        jitter.lock().unwrap().push(&[i16::MIN, 0, i16::MAX]);
        jitter.lock().unwrap().mark_last();
        let action = AtomicU8::new(PlaybackStatus::Running as u8);
        let timing = Mutex::new(PlaybackTiming::new(std::time::Instant::now()));
        let held = jitter.lock().unwrap();
        let mut output = [0_u16; 6];
        fill_output(&mut output, 2, &jitter, &action, &timing, 32768, to_u16);
        assert_eq!(output, [32768; 6]);
        assert_eq!(action.load(Ordering::SeqCst), PlaybackStatus::Running as u8);
        drop(held);
        fill_output(&mut output, 2, &jitter, &action, &timing, 32768, to_u16);
        assert_eq!(output, [0, 0, 32768, 32768, 65535, 65535]);
        assert_eq!(action.load(Ordering::SeqCst), PlaybackStatus::Drained as u8);
    }
    #[test]
    fn saved_device_failure_tries_default_before_error() {
        assert_eq!(open_with_fallback(Some("saved"), |_| Ok::<_, ()>(1)), Ok((1, false)));
        assert_eq!(open_with_fallback(Some("saved"), |name| if name.is_some() { Err(()) } else { Ok(2) }), Ok((2, true)));
        assert_eq!(open_with_fallback(Some("saved"), |_| Err::<i32, _>(())), Err(()));
        let mut calls = 0;
        assert_eq!(open_with_fallback(None, |_| { calls += 1; Ok::<_, ()>(3) }), Ok((3, false)));
        assert_eq!(calls, 1);
    }
    #[test]
    fn pcm_output_conversions_preserve_silence_and_extremes() {
        assert_eq!(to_u16(i16::MIN), 0);
        assert_eq!(to_u16(0), 32768);
        assert_eq!(to_u16(i16::MAX), 65535);
        assert_eq!(to_f32(i16::MIN), -1.0);
        assert_eq!(to_f32(0), 0.0);
        assert!(to_f32(i16::MAX) < 1.0);
    }
}
