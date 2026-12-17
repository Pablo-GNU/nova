use std::sync::{Arc, atomic::{AtomicU8, AtomicU64, Ordering}, mpsc};
use tauri::{Emitter, Manager};
use nova_control_app::audio::{downmix_f32, downmix_i16, downmix_u16, Chunker, StreamingResampler};
use nova_control_core::ControlClient;

const MIC_ERROR: &str = "Micrófono no disponible o bloqueado en Privacidad de Windows.";
const AUDIO_ERROR: &str = "No se pudo procesar el audio. Intentá de nuevo.";

#[derive(Default)]
pub struct VoiceState { capture: tokio::sync::Mutex<Option<Capture>> }
struct Capture { action: Arc<AtomicU8>, task: tauri::async_runtime::JoinHandle<Result<(), String>> }

fn emit(app: &tauri::AppHandle, state: &str, message: Option<&str>) {
    let payload = match message { Some(message) => serde_json::json!({"state":state,"message":message}), None => serde_json::json!({"state":state}) };
    let _ = app.emit("voice-state", payload);
}

#[tauri::command]
pub async fn voice_listen_start(app: tauri::AppHandle) -> Result<(), String> {
    let state = app.state::<VoiceState>();
    let mut slot = state.capture.lock().await;
    if slot.as_ref().is_some_and(|capture| capture.action.load(Ordering::SeqCst) != 0) {
        if let Some(previous) = slot.take() { let _ = previous.task.await; }
    }
    if slot.is_some() { return Err("Ya hay una grabación en curso.".into()); }
    let client = match super::bridge::client(&app) { Ok(c) => c, Err(e) => { emit(&app, "error", Some("Sin conexión.")); return Err(e); } };
    let accepted = match client.listen_start(Some(30_000)).await { Ok(v) => v, Err(_) => { emit(&app, "error", Some(AUDIO_ERROR)); return Err(AUDIO_ERROR.into()); } };
    let id = accepted.stream_id;
    let action = Arc::new(AtomicU8::new(0));
    let (samples_tx, samples_rx) = mpsc::sync_channel::<Vec<i16>>(32);
    let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
    let capture_action = action.clone();
    std::thread::spawn(move || input_thread(capture_action, samples_tx, ready_tx));
    let rate = match ready_rx.await { Ok(Ok(rate)) => rate, _ => { action.store(2, Ordering::SeqCst); let _ = client.listen_cancel(id).await; emit(&app, "error", Some(MIC_ERROR)); return Err(MIC_ERROR.into()); } };
    emit(&app, "listening", None);
    let worker_action = action.clone();
    let worker_app = app.clone();
    let task = tauri::async_runtime::spawn(async move { capture_worker(worker_app, client, id, rate, samples_rx, worker_action).await });
    *slot = Some(Capture { action, task });
    Ok(())
}

async fn finish_capture(app: tauri::AppHandle, action: u8) -> Result<(), String> {
    let state = app.state::<VoiceState>();
    let capture = state.capture.lock().await.take();
    let Some(capture) = capture else { return Ok(()); };
    capture.action.store(action, Ordering::SeqCst);
    capture.task.await.map_err(|_| AUDIO_ERROR.to_string())?
}
#[tauri::command]
pub async fn voice_listen_stop(app: tauri::AppHandle) -> Result<(), String> { finish_capture(app, 1).await }
#[tauri::command]
pub async fn voice_listen_cancel(app: tauri::AppHandle) -> Result<(), String> { finish_capture(app, 2).await }

#[cfg(windows)]
fn input_thread(action: Arc<AtomicU8>, tx: mpsc::SyncSender<Vec<i16>>, ready: tokio::sync::oneshot::Sender<Result<u32, ()>>) {
    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
    let result = (|| -> Result<(cpal::Stream, u32), ()> {
        let device = cpal::default_host().default_input_device().ok_or(())?;
        let config = device.default_input_config().map_err(|_| ())?;
        let rate = config.sample_rate().0;
        let channels = config.channels() as usize;
        let dropped = Arc::new(AtomicU64::new(0));
        let send = move |data: Vec<i16>| { if let Err(mpsc::TrySendError::Full(_)) = tx.try_send(data) { dropped.fetch_add(1, Ordering::Relaxed); } };
        let error_action = action.clone();
        let on_error = move |_| { error_action.store(3, Ordering::SeqCst); };
        let stream = match config.sample_format() {
            cpal::SampleFormat::F32 => device.build_input_stream(&config.clone().into(), move |data: &[f32], _| send(downmix_f32(data, channels)), on_error, None),
            cpal::SampleFormat::I16 => device.build_input_stream(&config.clone().into(), move |data: &[i16], _| send(downmix_i16(data, channels)), on_error, None),
            cpal::SampleFormat::U16 => device.build_input_stream(&config.clone().into(), move |data: &[u16], _| send(downmix_u16(data, channels)), on_error, None),
            _ => return Err(()),
        }.map_err(|_| ())?;
        stream.play().map_err(|_| ())?;
        Ok((stream, rate))
    })();
    match result { Ok((stream, rate)) => { let _ = ready.send(Ok(rate)); while action.load(Ordering::SeqCst) == 0 { std::thread::sleep(std::time::Duration::from_millis(10)); } drop(stream); }, Err(()) => { let _ = ready.send(Err(())); } }
}
#[cfg(not(windows))]
fn input_thread(_: Arc<AtomicU8>, _: mpsc::SyncSender<Vec<i16>>, ready: tokio::sync::oneshot::Sender<Result<u32, ()>>) { let _ = ready.send(Err(())); }

async fn capture_worker(app: tauri::AppHandle, client: Arc<ControlClient>, id: u32, rate: u32, rx: mpsc::Receiver<Vec<i16>>, action: Arc<AtomicU8>) -> Result<(), String> {
    let mut resampler = StreamingResampler::new(rate, 16_000).map_err(|_| AUDIO_ERROR.to_string())?;
    let mut chunker = Chunker::new();
    let mut seq = 0;
    let started = std::time::Instant::now();
    let error_app = app.clone();
    let error_client = client.clone();
    let error_action = action.clone();
    let result: Result<(), String> = async move {
        loop {
            if started.elapsed() >= std::time::Duration::from_secs(30) || chunker.cap_reached() { let _ = action.compare_exchange(0, 1, Ordering::SeqCst, Ordering::SeqCst); }
            if action.load(Ordering::SeqCst) >= 2 { break; }
            match rx.try_recv() {
                Ok(samples) => for chunk in chunker.push(&resampler.push(&samples)) { seq = client.send_audio(id, seq, &chunk, false).await.map_err(|_| AUDIO_ERROR.to_string())?; },
                Err(mpsc::TryRecvError::Disconnected) => {
                    if action.load(Ordering::SeqCst) == 0 { return Err(MIC_ERROR.into()); }
                    break;
                },
                Err(mpsc::TryRecvError::Empty) => tokio::time::sleep(std::time::Duration::from_millis(5)).await,
            }
        }
        match action.load(Ordering::SeqCst) {
            2 => { let _ = client.listen_cancel(id).await; emit(&app, "idle", None); },
            3 => return Err(MIC_ERROR.into()),
            _ => {
                for chunk in chunker.push(&resampler.flush()) { seq = client.send_audio(id, seq, &chunk, false).await.map_err(|_| AUDIO_ERROR.to_string())?; }
                client.send_audio(id, seq, &chunker.finish(), true).await.map_err(|_| AUDIO_ERROR.to_string())?;
                emit(&app, "transcribing", None);
            }
        }
        Ok(())
    }.await;
    if let Err(error) = &result { error_action.store(3, Ordering::SeqCst); let _ = error_client.listen_cancel(id).await; emit(&error_app, "error", Some(error)); }
    result
}

// PCM16 is signed; unsigned device formats center silence at 32768.
fn to_u16(sample: i16) -> u16 { (sample as i32 + 32768) as u16 }
fn to_f32(sample: i16) -> f32 { sample as f32 / 32768.0 }

#[cfg(test)]
mod tests {
    use super::*;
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
