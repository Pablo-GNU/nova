pub mod config;
pub mod resample;
pub(crate) mod sentences;
pub mod stt;
pub mod tts;
pub(crate) mod text;
pub mod wyoming;

use crate::services::ServiceError;
pub use config::SpeechConfig;
pub use stt::{Stt, WyomingStt};
pub use tts::{Tts, WyomingTts};

#[derive(Debug, Clone)]
pub struct Pcm { pub rate: u32, pub samples: Vec<i16> }
#[derive(Debug, Clone)]
pub struct Transcript { pub text: String }

pub struct SpeechService { pub stt: Stt, pub tts: Tts, pub config: SpeechConfig }
impl SpeechService {
    pub fn new(config: SpeechConfig) -> Self {
        Self { stt: Stt::Wyoming(WyomingStt::new(config.stt.endpoint.clone())), tts: Tts::Wyoming(WyomingTts::new(config.tts.clone())), config }
    }
}
fn error(code: &str, message: impl ToString) -> ServiceError { ServiceError { code: code.into(), message: message.to_string() } }

#[cfg(test)]
mod integration_tests;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn language_and_defaults() {
        assert_eq!(SpeechConfig::default().tts.default_language, "es");
        assert_eq!(SpeechConfig::default().tts.voices.len(), 1);
        assert_eq!(SpeechConfig::default().tts.out_rate, 16000);
    }
    #[tokio::test]
    async fn invalid_rate() {
        let stt = Stt::Wyoming(WyomingStt::new("tcp://127.0.0.1:1".into()));
        assert_eq!(stt.transcribe(&Pcm { rate: 22050, samples: vec![] }, None).await.unwrap_err().code, "invalid");
    }
}
