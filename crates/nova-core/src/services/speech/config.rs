use std::{collections::HashMap, path::Path};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SpeechConfig { pub stt: SttConfig, pub tts: TtsConfig }
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SttConfig { pub kind: String, pub endpoint: String }
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct TtsConfig { pub kind: String, pub endpoint: String, pub default_language: String, pub voices: HashMap<String, String>, pub out_rate: u32 }
impl Default for SpeechConfig { fn default() -> Self { Self { stt: SttConfig::default(), tts: TtsConfig::default() } } }
impl Default for SttConfig { fn default() -> Self { Self { kind: "wyoming".into(), endpoint: "tcp://127.0.0.1:10300".into() } } }
impl Default for TtsConfig { fn default() -> Self { Self { kind: "wyoming".into(), endpoint: "tcp://127.0.0.1:10200".into(), default_language: "es".into(), voices: [("es".into(), "es_ES-davefx-medium".into()), ("en".into(), "en_US-lessac-medium".into())].into(), out_rate: 16000 } } }
pub fn valid_endpoint(endpoint: &str) -> bool {
    let Some(address) = endpoint.strip_prefix("tcp://") else { return false };
    address.parse::<std::net::SocketAddr>().is_ok_and(|addr| addr.ip().is_loopback() && addr.port() != 0)
}

// Configured localhost is rewritten at load to avoid DNS resolution and ensure loopback.
fn normalize_endpoint(endpoint: &mut String) {
    if let Some(port) = endpoint.strip_prefix("tcp://localhost:") {
        *endpoint = format!("tcp://127.0.0.1:{port}");
    }
}
impl SpeechConfig {
    pub fn load(state_dir: &Path) -> Self {
        let path = state_dir.join("speech.json");
        match std::fs::read(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Self::default(),
            result => match result.map_err(|e| e.to_string()).and_then(|b| serde_json::from_slice::<Self>(&b).map_err(|e| e.to_string())).and_then(|mut c| { normalize_endpoint(&mut c.stt.endpoint); normalize_endpoint(&mut c.tts.endpoint); if c.stt.kind == "wyoming" && c.tts.kind == "wyoming" && valid_endpoint(&c.stt.endpoint) && valid_endpoint(&c.tts.endpoint) && c.tts.out_rate > 0 { Ok(c) } else { Err("invalid speech configuration".into()) } }) {
                Ok(c) => c, Err(e) => { eprintln!("invalid {}: {e}; using defaults", path.display()); Self::default() }
            }
        }
    }
}
