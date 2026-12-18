use std::sync::{Arc, Mutex, atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering}, mpsc};
use tauri::{Emitter, Manager};
use nova_control_app::audio::{downmix_f32, downmix_i16, downmix_u16, Chunker, JitterBuffer, StreamingResampler};
use nova_control_core::{ControlClient, VoiceEvent, VOICE_MAX_SECONDS, VOICE_SAMPLE_RATE};
use super::voice_state::{capture_core_ended, capture_diagnostic, capture_stop, playback_diagnostic, CaptureAction, CaptureGate, Event, OutputAvailability, Phase, PlaybackStatus};

const MIC_ERROR: &str = "Micrófono no disponible o bloqueado en Privacidad de Windows.";
const AUDIO_ERROR: &str = "No se pudo procesar el audio. Intentá de nuevo.";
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
    #[cfg(not(windows))]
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
    let client = match super::bridge::client(&app) {
        Ok(c) => c,
        Err(e) => { if abandon_start(&state, token).await { transition(&app, Event::Error, Some("Sin conexión.")); } return Err(e); }
    };
    let playback = { state.playback.lock().await.take() };
    if let Some(playback) = playback {
        stop_playback(&playback);
        if client.speak_cancel(playback.id).await.is_err() {
            if abandon_start(&state, token).await { transition(&app, Event::Error, Some(AUDIO_ERROR)); }
            return Err(AUDIO_ERROR.into());
        }
    }
    if action.load(Ordering::SeqCst) != CaptureAction::Running as u8 { return Err(CAPTURE_CANCELLED.into()); }
    let started = std::time::Instant::now();
    let accepted = match client.listen_start(Some(VOICE_MAX_SECONDS * 1000)).await {
        Ok(value) => value,
        Err(_) => { if abandon_start(&state, token).await { transition(&app, Event::Error, Some(AUDIO_ERROR)); } return Err(AUDIO_ERROR.into()); }
    };
    let id = accepted.stream_id;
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
    let selected = super::settings::voice_settings().ok().and_then(|settings| settings.input_device);
    std::thread::spawn(move || input_thread(id, selected, capture_action, samples_tx, ready_tx));
    let ready = ready_rx.await;
    let mut slot = state.capture.lock().await;
    if let Some(reason) = slot.gate.take_end(token, id) {
        capture_core_ended(&action);
        slot.gate.cancel(); slot.starting_action = None;
        return startup_ended(&app, id, &reason);
    }
    let (rate, missing) = match ready {
        Ok(Ok(value)) => value,
        _ => {
            action.store(CaptureAction::Cancel as u8, Ordering::SeqCst);
            let owned = slot.gate.is_starting(token);
            if owned { slot.gate.cancel(); slot.starting_action = None; }
            drop(slot);
            let _ = client.listen_cancel(id).await;
            if owned { transition(&app, Event::Error, Some(MIC_ERROR)); }
            return Err(MIC_ERROR.into());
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
    let task = tauri::async_runtime::spawn(async move { capture_worker(worker_app, client, id, rate, samples_rx, worker_action, worker_core_ended, started).await });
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

#[cfg(windows)]
fn input_thread(id: u32, selected: Option<String>, action: Arc<AtomicU8>, tx: mpsc::SyncSender<Vec<i16>>, ready: tokio::sync::oneshot::Sender<Result<(u32, bool), ()>>) {
    use cpal::traits::{DeviceTrait, StreamTrait};
    let dropped = Arc::new(AtomicU64::new(0));
    let result = open_with_fallback(selected.as_deref(), |name| -> Result<(cpal::Stream, u32), ()> {
        let device = selected_device(DeviceKind::Input, name)?;
        let config = device.default_input_config().map_err(|_| ())?;
        let rate = config.sample_rate().0;
        let channels = config.channels() as usize;
        let dropped_callback = dropped.clone();
        let tx = tx.clone();
        let send = move |data: Vec<i16>| { if let Err(mpsc::TrySendError::Full(_)) = tx.try_send(data) { dropped_callback.fetch_add(1, Ordering::Relaxed); } };
        let error_action = action.clone();
        let on_error = move |_| { error_action.store(CaptureAction::Error as u8, Ordering::SeqCst); };
        let stream = match config.sample_format() {
            cpal::SampleFormat::F32 => device.build_input_stream(&config.clone().into(), move |data: &[f32], _| send(downmix_f32(data, channels)), on_error, None),
            cpal::SampleFormat::I16 => device.build_input_stream(&config.clone().into(), move |data: &[i16], _| send(downmix_i16(data, channels)), on_error, None),
            cpal::SampleFormat::U16 => device.build_input_stream(&config.clone().into(), move |data: &[u16], _| send(downmix_u16(data, channels)), on_error, None),
            _ => return Err(()),
        }.map_err(|_| ())?;
        stream.play().map_err(|_| ())?;
        Ok((stream, rate))
    });
    match result { Ok(((stream, rate), missing)) => { let _ = ready.send(Ok((rate, missing))); while action.load(Ordering::SeqCst) == CaptureAction::Running as u8 { std::thread::sleep(std::time::Duration::from_millis(10)); } drop(stream); }, Err(()) => { let _ = ready.send(Err(())); } }
    if let Some(message) = capture_diagnostic(id, dropped.load(Ordering::Relaxed)) { eprintln!("{message}"); }
}
#[cfg(not(windows))]
fn input_thread(_: u32, _: Option<String>, _: Arc<AtomicU8>, _: mpsc::SyncSender<Vec<i16>>, ready: tokio::sync::oneshot::Sender<Result<(u32, bool), ()>>) { let _ = ready.send(Err(())); }

async fn capture_worker(app: tauri::AppHandle, client: Arc<ControlClient>, id: u32, rate: u32, rx: mpsc::Receiver<Vec<i16>>, action: Arc<AtomicU8>, core_ended: Arc<AtomicBool>, started: std::time::Instant) -> Result<(), String> {
    let mut resampler = StreamingResampler::new(rate, VOICE_SAMPLE_RATE).map_err(|_| AUDIO_ERROR.to_string())?;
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
                    seq = client.send_audio(id, seq, &chunk, false).await.map_err(|_| AUDIO_ERROR.to_string())?;
                },
                Err(mpsc::TryRecvError::Disconnected) => {
                    if action.load(Ordering::SeqCst) == CaptureAction::Running as u8 { return Err(MIC_ERROR.into()); }
                    break;
                },
                Err(mpsc::TryRecvError::Empty) => tokio::time::sleep(std::time::Duration::from_millis(5)).await,
            }
        }
        match action.load(Ordering::SeqCst) {
            value if value == CaptureAction::Cancel as u8 => { if !core_ended.load(Ordering::SeqCst) { let _ = client.listen_cancel(id).await; transition(&app, Event::ListenEnded(id, false), None); } },
            value if value == CaptureAction::Error as u8 => return Err(MIC_ERROR.into()),
            value if value == CaptureAction::CoreEnded as u8 => {}, // The core already ended this stream: do not send a tail or cancel.
            _ => {
                for chunk in chunker.push(&resampler.flush()) {
                    if core_ended.load(Ordering::SeqCst) { break; }
                    seq = client.send_audio(id, seq, &chunk, false).await.map_err(|_| AUDIO_ERROR.to_string())?;
                }
                if !core_ended.load(Ordering::SeqCst) {
                    client.send_audio(id, seq, &chunker.finish(), true).await.map_err(|_| AUDIO_ERROR.to_string())?;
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
    cleanup_error(app, client, "Se perdió audio de voz. Intentá de nuevo.").await;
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
            let mut slot = state.playback.lock().await;
            if let Some(old) = slot.take() { stop_playback(&old); }
            let action = Arc::new(AtomicU8::new(PlaybackStatus::Running as u8));
            let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
            let thread_action = action.clone();
            let selected = super::settings::voice_settings().ok().and_then(|settings| settings.output_device);
            std::thread::spawn(move || output_thread(selected, thread_action, ready_tx));
            let (rate, jitter, missing) = match ready_rx.await {
                Ok(Ok(value)) => value,
                _ => { action.store(PlaybackStatus::Stopped as u8, Ordering::SeqCst); let first = state.output.lock().unwrap().fail(); let _ = client.speak_cancel(stream_id).await; if first { transition(app, Event::Error, Some("Altavoz no disponible.")); } return; }
            };
            let resampler = match StreamingResampler::new(sample_rate, rate) {
                Ok(value) => value,
                Err(_) => { action.store(PlaybackStatus::Stopped as u8, Ordering::SeqCst); let _ = client.speak_cancel(stream_id).await; transition(app, Event::Error, Some(AUDIO_ERROR)); return; }
            };
            *slot = Some(Playback { id: stream_id, action: action.clone(), jitter, resampler });
            transition(app, Event::Speaking(stream_id), missing.then_some(DEVICE_MISSING));
            let handle = app.clone();
            let client = client.clone();
            tauri::async_runtime::spawn(async move {
                loop {
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                    let status = action.load(Ordering::SeqCst);
                    if status == PlaybackStatus::Running as u8 { continue; }
                    let state = handle.state::<VoiceState>();
                    let mut slot = state.playback.lock().await;
                    if !slot.as_ref().is_some_and(|p| p.id == stream_id && Arc::ptr_eq(&p.action, &action)) { return; }
                    let playback = slot.take().unwrap();
                    stop_playback(&playback);
                    drop(slot);
                    if status == PlaybackStatus::Drained as u8 {
                        state.output.lock().unwrap().playback_succeeded();
                        if client.speak_done(stream_id).await.is_ok() { transition(&handle, Event::SpeakEnded(stream_id), None); }
                        else { transition(&handle, Event::Error, Some(AUDIO_ERROR)); }
                    } else if status == PlaybackStatus::Error as u8 {
                        let _ = client.speak_cancel(stream_id).await;
                        // Runtime failures share the open-failure notice gate until playback succeeds.
                        let first = state.output.lock().unwrap().fail();
                        transition(&handle, Event::Error, first.then_some("No se pudo reproducir el audio."));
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
                let interrupted = reason.is_some();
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
            if reason == "limit" { transition(app, Event::ListenLimit(stream_id), None); }
            else { transition(app, Event::ListenEnded(stream_id, reason == "error"), if reason == "error" && matches_stream { Some(AUDIO_ERROR) } else { None }); }
            if let Some(active) = capture { let _ = active.task.await; }
        }
        VoiceEvent::VoiceRejected { command, stream_id, code, message } => {
            if super::voice_state::settings_rejection(command) {
                let notice = super::settings::rejection_notice(|| super::settings::set_voice(false));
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

fn fill_output<T: Copy>(output: &mut [T], channels: usize, jitter: &Mutex<JitterBuffer>, action: &AtomicU8, silence: T, convert: impl Fn(i16) -> T) {
    output.fill(silence);
    if channels == 0 { return; }
    if let Ok(mut buffer) = jitter.try_lock() {
        let mut mono = vec![0; output.len() / channels];
        buffer.fill(&mut mono);
        for (frame, sample) in output.chunks_exact_mut(channels).zip(mono) { frame.fill(convert(sample)); }
        if buffer.is_drained() { let _ = action.compare_exchange(PlaybackStatus::Running as u8, PlaybackStatus::Drained as u8, Ordering::SeqCst, Ordering::SeqCst); }
    }
}

#[cfg(windows)]
fn output_thread(selected: Option<String>, action: Arc<AtomicU8>, ready: tokio::sync::oneshot::Sender<Result<(u32, Arc<Mutex<JitterBuffer>>, bool), ()>>) {
    use cpal::traits::{DeviceTrait, StreamTrait};
    let result = open_with_fallback(selected.as_deref(), |name| -> Result<_, ()> {
        let device = selected_device(DeviceKind::Output, name)?;
        let config = device.default_output_config().map_err(|_| ())?;
        let rate = config.sample_rate().0;
        let channels = config.channels() as usize;
        let jitter = Arc::new(Mutex::new(JitterBuffer::new(rate).map_err(|_| ())?));
        let callback_jitter = jitter.clone();
        let callback_action = action.clone();
        let error_action = action.clone();
        let on_error = move |_| { let _ = error_action.compare_exchange(PlaybackStatus::Running as u8, PlaybackStatus::Error as u8, Ordering::SeqCst, Ordering::SeqCst); };
        let stream = match config.sample_format() {
            cpal::SampleFormat::F32 => device.build_output_stream(&config.clone().into(), move |out: &mut [f32], _| fill_output(out, channels, &callback_jitter, &callback_action, 0.0, to_f32), on_error, None),
            cpal::SampleFormat::I16 => device.build_output_stream(&config.clone().into(), move |out: &mut [i16], _| fill_output(out, channels, &callback_jitter, &callback_action, 0, |v| v), on_error, None),
            cpal::SampleFormat::U16 => device.build_output_stream(&config.clone().into(), move |out: &mut [u16], _| fill_output(out, channels, &callback_jitter, &callback_action, 32768, to_u16), on_error, None),
            _ => return Err(()),
        }.map_err(|_| ())?;
        stream.play().map_err(|_| ())?;
        Ok((stream, rate, jitter))
    });
    match result { Ok(((stream, rate, jitter), missing)) => { let _ = ready.send(Ok((rate, jitter, missing))); while action.load(Ordering::SeqCst) == PlaybackStatus::Running as u8 { std::thread::sleep(std::time::Duration::from_millis(10)); } drop(stream); }, Err(()) => { let _ = ready.send(Err(())); } }
}
#[cfg(not(windows))]
fn output_thread(_: Option<String>, _: Arc<AtomicU8>, ready: tokio::sync::oneshot::Sender<Result<(u32, Arc<Mutex<JitterBuffer>>, bool), ()>>) { let _ = ready.send(Err(())); }

// PCM16 is signed; unsigned device formats center silence at 32768.
fn to_u16(sample: i16) -> u16 { (sample as i32 + 32768) as u16 }
fn to_f32(sample: i16) -> f32 { sample as f32 / 32768.0 }

#[cfg(test)]
mod tests {
    use super::*;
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
        let held = jitter.lock().unwrap();
        let mut output = [0_u16; 6];
        fill_output(&mut output, 2, &jitter, &action, 32768, to_u16);
        assert_eq!(output, [32768; 6]);
        assert_eq!(action.load(Ordering::SeqCst), PlaybackStatus::Running as u8);
        drop(held);
        fill_output(&mut output, 2, &jitter, &action, 32768, to_u16);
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
