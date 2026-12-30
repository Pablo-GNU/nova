use std::time::Duration;
use serde_json::json;
use tokio::io::BufReader;
use super::{error, wyoming::{connect, read_event, write_event}, Pcm, Transcript};
use crate::services::ServiceError;

const STT_TIMEOUT_MIN: Duration = Duration::from_secs(15);
const STT_TIMEOUT_BASE: Duration = Duration::from_secs(10);
const STT_TIMEOUT_AUDIO_FACTOR: u32 = 1;
const STT_SAMPLE_RATE: u32 = 16000;
const DEFAULT_STT_LANGUAGE: &str = "es";

pub fn timeout_for_samples(samples: usize) -> Duration {
    let audio_duration = Duration::from_secs_f64(samples as f64 / STT_SAMPLE_RATE as f64);
    STT_TIMEOUT_MIN.max(STT_TIMEOUT_BASE + audio_duration * STT_TIMEOUT_AUDIO_FACTOR)
}

pub enum Stt { Wyoming(WyomingStt) }
pub struct WyomingStt { pub endpoint: String }
impl WyomingStt { pub fn new(endpoint: String) -> Self { Self { endpoint } } }
impl Stt {
    pub async fn health(&self) -> Result<(), ServiceError> { let Self::Wyoming(p) = self; connect(&p.endpoint).await.map(|_| ()) }
    pub async fn transcribe(&self, pcm: &Pcm, lang: Option<&str>) -> Result<Transcript, ServiceError> {
        if pcm.rate != 16000 || pcm.samples.len() > 16000 * 30 { return Err(error("invalid", "STT requires at most 30 seconds of 16 kHz PCM")); }
        let Self::Wyoming(p) = self; let stream = connect(&p.endpoint).await?;
        let timeout = timeout_for_samples(pcm.samples.len());
        tokio::time::timeout(timeout, async {
            let (r, mut w) = stream.into_split(); let mut r = BufReader::new(r);
            let data = json!({"language": lang.unwrap_or(DEFAULT_STT_LANGUAGE)});
            write_event(&mut w, "transcribe", data, &[]).await.map_err(|e| error("internal", e))?;
            let format = json!({"rate":16000,"width":2,"channels":1});
            write_event(&mut w, "audio-start", format.clone(), &[]).await.map_err(|e| error("internal", e))?;
            for chunk in pcm.samples.chunks(320) { let bytes: Vec<u8> = chunk.iter().flat_map(|s| s.to_le_bytes()).collect(); write_event(&mut w, "audio-chunk", format.clone(), &bytes).await.map_err(|e| error("internal", e))?; }
            write_event(&mut w, "audio-stop", json!({}), &[]).await.map_err(|e| error("internal", e))?;
            loop { let event = read_event(&mut r).await.map_err(|e| error("internal", e))?; if event.kind == "transcript" { return Ok(Transcript { text: event.data.get("text").and_then(|v| v.as_str()).ok_or_else(|| error("internal", "missing transcript text"))?.into() }); } }
        }).await.map_err(|_| error("timeout", "STT timed out"))?
    }
}
