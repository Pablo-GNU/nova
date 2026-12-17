use std::time::Duration;
use serde_json::json;
use tokio::io::BufReader;
use super::{config::TtsConfig, error, resample::resample_s16, wyoming::{connect, read_event, write_event}, Pcm};
use crate::services::ServiceError;

pub enum Tts { Wyoming(WyomingTts) }
pub struct WyomingTts { pub config: TtsConfig }
impl WyomingTts { pub fn new(config: TtsConfig) -> Self { Self { config } } }
pub fn guess_language(text: &str) -> &'static str {
    let lower = text.to_lowercase();
    if lower.chars().any(|c| "áéíóúüñ¿¡".contains(c)) || lower.split(|c: char| !c.is_alphabetic()).any(|w| matches!(w, "el" | "la" | "los" | "las" | "que" | "de" | "hola" | "una" | "por" | "gracias")) { "es" } else { "en" }
}
impl Tts {
    pub async fn health(&self) -> Result<(), ServiceError> { let Self::Wyoming(p) = self; connect(&p.config.endpoint).await.map(|_| ()) }
    pub async fn synthesize_stream(&self, text: &str, lang: Option<&str>, voice: Option<&str>, tx: tokio::sync::mpsc::Sender<Pcm>) -> Result<(), ServiceError> {
        if text.chars().count() > 2000 { return Err(error("invalid", "text exceeds 2000 characters")); }
        let Self::Wyoming(p) = self;
        let language = lang.unwrap_or_else(|| guess_language(text));
        let name = voice.or_else(|| p.config.voices.get(language).map(String::as_str)).or_else(|| p.config.voices.get(&p.config.default_language).map(String::as_str)).ok_or_else(|| error("invalid", "no configured voice"))?;
        let stream = connect(&p.config.endpoint).await?;
        tokio::time::timeout(Duration::from_secs(20), async {
            let (r, mut w) = stream.into_split(); let mut r = BufReader::new(r);
            write_event(&mut w, "synthesize", json!({"text":text,"voice":{"name":name}}), &[]).await.map_err(|e| error("internal", e))?;
            let mut rate = None; let mut total = 0usize; let mut pending = Vec::new(); let mut emitted = false;
            loop {
                let event = read_event(&mut r).await.map_err(|e| error("internal", e))?;
                match event.kind.as_str() {
                    "audio-start" => {
                        let n = event.data.get("rate").and_then(|v| v.as_u64()).filter(|&v| v > 0 && v <= 192000).ok_or_else(|| error("internal", "invalid audio rate"))? as u32;
                        if rate.is_some() || event.data.get("width").and_then(|v| v.as_u64()) != Some(2) || event.data.get("channels").and_then(|v| v.as_u64()) != Some(1) { return Err(error("internal", "invalid audio format")); }
                        rate = Some(n);
                    }
                    "audio-chunk" => {
                        let input_rate = rate.ok_or_else(|| error("internal", "audio before start"))?;
                        total = total.checked_add(event.payload.len()/2).ok_or_else(|| error("internal", "invalid or oversized audio"))?;
                        if event.payload.len() % 2 != 0 || total > input_rate as usize * 60 { return Err(error("internal", "invalid or oversized audio")); }
                        pending.extend(event.payload.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])));
                        let mut a = input_rate; let mut b = p.config.out_rate;
                        while b != 0 { let t = a % b; a = b; b = t; }
                        let block = if input_rate == p.config.out_rate { 1 } else { (input_rate / a) as usize };
                        let count = pending.len() / block * block;
                        if count > 0 {
                            let samples = resample_s16(&pending[..count], input_rate, p.config.out_rate);
                            pending.drain(..count);
                            if !samples.is_empty() { tx.send(Pcm { rate: p.config.out_rate, samples }).await.map_err(|_| error("internal", "audio receiver closed"))?; emitted = true; }
                        }
                    }
                    "audio-stop" => {
                        let input_rate = rate.ok_or_else(|| error("internal", "audio before start"))?;
                        let samples = resample_s16(&pending, input_rate, p.config.out_rate);
                        if !samples.is_empty() || !emitted { tx.send(Pcm { rate: p.config.out_rate, samples }).await.map_err(|_| error("internal", "audio receiver closed"))?; }
                        return Ok(());
                    }
                    _ => {}
                }
            }
        }).await.map_err(|_| error("timeout", "TTS timed out"))?
    }
    pub async fn synthesize(&self, text: &str, lang: Option<&str>, voice: Option<&str>) -> Result<Pcm, ServiceError> {
        if text.chars().count() > 2000 { return Err(error("invalid", "text exceeds 2000 characters")); }
        let Self::Wyoming(p) = self;
        let language = lang.unwrap_or_else(|| guess_language(text));
        let name = voice.or_else(|| p.config.voices.get(language).map(String::as_str)).or_else(|| p.config.voices.get(&p.config.default_language).map(String::as_str)).ok_or_else(|| error("invalid", "no configured voice"))?;
        let stream = connect(&p.config.endpoint).await?;
        tokio::time::timeout(Duration::from_secs(20), async {
            let (r, mut w) = stream.into_split(); let mut r = BufReader::new(r);
            write_event(&mut w, "synthesize", json!({"text":text,"voice":{"name":name}}), &[]).await.map_err(|e| error("internal", e))?;
            let mut rate = None; let mut samples = Vec::new();
            loop { let event = read_event(&mut r).await.map_err(|e| error("internal", e))?; match event.kind.as_str() {
                "audio-start" => { let n = event.data.get("rate").and_then(|v| v.as_u64()).filter(|&v| v > 0 && v <= 192000).ok_or_else(|| error("internal", "invalid audio rate"))? as u32; if rate.is_some() || event.data.get("width").and_then(|v| v.as_u64()) != Some(2) || event.data.get("channels").and_then(|v| v.as_u64()) != Some(1) { return Err(error("internal", "invalid audio format")); } rate = Some(n); }
                "audio-chunk" => { let r = rate.ok_or_else(|| error("internal", "audio before start"))?; if event.payload.len() % 2 != 0 || samples.len() + event.payload.len()/2 > r as usize * 60 { return Err(error("internal", "invalid or oversized audio")); } samples.extend(event.payload.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]]))); }
                "audio-stop" => { let r = rate.ok_or_else(|| error("internal", "audio before start"))?; return Ok(Pcm { rate: p.config.out_rate, samples: resample_s16(&samples, r, p.config.out_rate) }); }
                _ => {}
            } }
        }).await.map_err(|_| error("timeout", "TTS timed out"))?
    }
}
