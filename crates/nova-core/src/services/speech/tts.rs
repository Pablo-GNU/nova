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
pub(crate) fn speech_chunks(text: &str) -> Vec<String> {
    let language = guess_language(text);
    let normalized = super::text::normalize(text, language);
    let mut remaining = normalized.as_str();
    let mut chunks = Vec::new();
    while !remaining.is_empty() {
        let cap = remaining.char_indices().nth(2000).map(|(i, _)| i).unwrap_or(remaining.len());
        if cap == remaining.len() { chunks.push(remaining.to_owned()); break; }
        let prefix = &remaining[..cap];
        let boundary = prefix.char_indices().filter_map(|(i, c)| {
            let end = i + c.len_utf8();
            (matches!(c, '.' | '!' | '?' | '…') && remaining[end..].chars().next().is_none_or(char::is_whitespace)).then_some(end)
        }).last().or_else(|| prefix.char_indices().filter_map(|(i, c)| (c == ',').then_some(i + c.len_utf8())).last())
          .or_else(|| prefix.char_indices().filter_map(|(i, c)| c.is_whitespace().then_some(i)).last())
          .filter(|&n| n > 0).unwrap_or(cap);
        chunks.push(remaining[..boundary].trim().to_owned());
        remaining = remaining[boundary..].trim_start();
    }
    chunks
}

impl Tts {
    pub async fn health(&self) -> Result<(), ServiceError> { let Self::Wyoming(p) = self; connect(&p.config.endpoint).await.map(|_| ()) }
    pub async fn synthesize_stream(&self, text: &str, lang: Option<&str>, voice: Option<&str>, tx: tokio::sync::mpsc::Sender<Pcm>) -> Result<(), ServiceError> {
        if text.chars().count() > 2000 { return Err(error("invalid", "text exceeds 2000 characters")); }
        let Self::Wyoming(p) = self;
        let language = lang.unwrap_or_else(|| guess_language(text));
        let text = super::text::normalize(text, language);
        if text.is_empty() { return Ok(()); }
        let name = voice.or_else(|| p.config.voices.get(language).map(String::as_str)).or_else(|| p.config.voices.get(&p.config.default_language).map(String::as_str)).ok_or_else(|| error("invalid", "no configured voice"))?;
        // Two times the expected speech duration at 15 characters per second,
        // plus one minute. This bound is per synthesis chunk, not per reply.
        let seconds = 60 + (2 * text.chars().count() as u64).div_ceil(15);
        let total_deadline = tokio::time::Instant::now() + Duration::from_secs(seconds);
        let stream = tokio::time::timeout_at(total_deadline, connect(&p.config.endpoint)).await.map_err(|_| error("timeout", "TTS total timed out"))??;
        {
            let (r, mut w) = stream.into_split(); let mut r = BufReader::new(r);
            tokio::time::timeout_at(total_deadline.min(tokio::time::Instant::now() + Duration::from_secs(20)), write_event(&mut w, "synthesize", json!({"text":text,"voice":{"name":name}}), &[])).await.map_err(|_| error("timeout", "TTS timed out"))?.map_err(|e| error("internal", e))?;
            let mut rate = None; let mut resampler = None; let mut emitted = false;
            let mut idle_deadline = tokio::time::Instant::now() + Duration::from_secs(20);
            let mut got_audio = false;
            loop {
                if tokio::time::Instant::now() >= total_deadline { return Err(error("timeout", "TTS total timed out")); }
                let deadline = idle_deadline.min(total_deadline);
                let event = tokio::time::timeout_at(deadline, read_event(&mut r)).await.map_err(|_| error("timeout", if total_deadline <= idle_deadline { "TTS total timed out" } else if got_audio { "TTS idle timed out" } else { "TTS first audio timed out" }))?.map_err(|e| error("internal", e))?;
                match event.kind.as_str() {
                    "audio-start" => {
                        let n = event.data.get("rate").and_then(|v| v.as_u64()).filter(|&v| v > 0 && v <= 192000).ok_or_else(|| error("internal", "invalid audio rate"))? as u32;
                        if rate.is_some() || event.data.get("width").and_then(|v| v.as_u64()) != Some(2) || event.data.get("channels").and_then(|v| v.as_u64()) != Some(1) { return Err(error("internal", "invalid audio format")); }
                        rate = Some(n);
                        resampler = Some(super::resample::StreamingResampler::new(n, p.config.out_rate));
                    }
                    "audio-chunk" => {
                        rate.ok_or_else(|| error("internal", "audio before start"))?;
                        if event.payload.len() % 2 != 0 { return Err(error("internal", "invalid audio")); }
                        if !event.payload.is_empty() { got_audio = true; idle_deadline = tokio::time::Instant::now() + Duration::from_secs(20); }
                        let input: Vec<i16> = event.payload.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
                        let samples = resampler.as_mut().expect("audio start initializes resampler").push(&input, false);
                        if !samples.is_empty() {
                            let started = tokio::time::Instant::now();
                            for part in samples.chunks(p.config.out_rate as usize) {
                                tokio::time::timeout_at(total_deadline, tx.send(Pcm { rate: p.config.out_rate, samples: part.to_vec() })).await.map_err(|_| error("timeout", "TTS total timed out"))?.map_err(|_| error("internal", "audio receiver closed"))?;
                            }
                            idle_deadline += started.elapsed();
                            emitted = true;
                        }
                    }
                    "audio-stop" => {
                        rate.ok_or_else(|| error("internal", "audio before start"))?;
                        let samples = resampler.as_mut().expect("audio start initializes resampler").push(&[], true);
                        if !samples.is_empty() || !emitted { tokio::time::timeout_at(total_deadline, tx.send(Pcm { rate: p.config.out_rate, samples })).await.map_err(|_| error("timeout", "TTS total timed out"))?.map_err(|_| error("internal", "audio receiver closed"))?; }
                        return Ok(());
                    }
                    _ => {}
                }
            }
        }
    }
    pub async fn synthesize(&self, text: &str, lang: Option<&str>, voice: Option<&str>) -> Result<Pcm, ServiceError> {
        if text.chars().count() > 2000 { return Err(error("invalid", "text exceeds 2000 characters")); }
        let Self::Wyoming(p) = self;
        let language = lang.unwrap_or_else(|| guess_language(text));
        let text = super::text::normalize(text, language);
        if text.is_empty() { return Ok(Pcm { rate: p.config.out_rate, samples: Vec::new() }); }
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
