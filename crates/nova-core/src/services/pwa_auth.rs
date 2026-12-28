use sha2::{Digest, Sha256};
use std::fmt;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use subtle::ConstantTimeEq;

const ALPHABET: &[u8] = b"23456789ABCDEFGHJKMNPQRSTVWXYZ";
const LIFETIME: Duration = Duration::from_secs(600);

struct LiveCode {
    hash: [u8; 32],
    created: Instant,
    failures: u8,
}

#[derive(Default)]
pub struct Codes(Mutex<Option<LiveCode>>);

impl fmt::Debug for Codes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Codes").finish_non_exhaustive()
    }
}

pub struct Code(String);

impl fmt::Debug for Code {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Code").finish_non_exhaustive()
    }
}

impl fmt::Display for Code {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum CodeError { NoCode, Expired, Wrong, TooMany }

impl Codes {
    pub fn create(&self, now: Instant) -> Code {
        let mut plain = Vec::with_capacity(10);
        while plain.len() < 10 {
            let mut random = [0u8; 16];
            getrandom::fill(&mut random).expect("operating system randomness unavailable");
            for byte in random {
                if (byte as usize) < 256 / ALPHABET.len() * ALPHABET.len() {
                    plain.push(ALPHABET[byte as usize % ALPHABET.len()]);
                    if plain.len() == 10 { break; }
                }
            }
        }
        let hash = Sha256::digest(&plain).into();
        let mut live = self.0.lock().unwrap();
        *live = Some(LiveCode { hash, created: now, failures: 0 });
        plain.insert(5, b'-');
        Code(String::from_utf8(plain).expect("code is ASCII"))
    }

    pub fn take(&self, typed: &str, now: Instant) -> Result<(), CodeError> {
        let mut guard = self.0.lock().unwrap();
        let mut live = guard.take().ok_or(CodeError::NoCode)?;
        if now.saturating_duration_since(live.created) >= LIFETIME {
            return Err(CodeError::Expired);
        }
        let normalized: Vec<u8> = typed.bytes().filter(|b| *b != b' ' && *b != b'-')
            .map(|b| b.to_ascii_uppercase()).collect();
        let hash: [u8; 32] = Sha256::digest(&normalized).into();
        let matches = bool::from(live.hash.ct_eq(&hash));
        if normalized.len() == 10 && normalized.iter().all(|b| ALPHABET.contains(b)) && matches {
            return Ok(());
        }
        live.failures += 1;
        if live.failures >= 5 {
            return Err(CodeError::TooMany);
        }
        *guard = Some(live);
        Err(CodeError::Wrong)
    }

    pub fn cancel(&self) {
        *self.0.lock().unwrap() = None;
    }

    pub fn status(&self, now: Instant) -> Option<Duration> {
        self.0.lock().unwrap().as_ref().and_then(|live| {
            LIFETIME.checked_sub(now.saturating_duration_since(live.created))
                .filter(|left| !left.is_zero())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Barrier};
    use std::time::{Duration, Instant};

    #[test]
    fn pwa_auth_codes_shape_replacement_and_debug() {
        let codes = Codes::default();
        let now = Instant::now();
        let first = codes.create(now);
        let text = first.to_string();
        assert_eq!(text.len(), 11);
        assert_eq!(&text[5..6], "-");
        assert!(text.bytes().filter(|b| *b != b'-')
            .all(|b| b"23456789ABCDEFGHJKMNPQRSTVWXYZ".contains(&b)));
        assert!(!format!("{first:?}").contains(&text));
        assert!(!format!("{codes:?}").contains(&text));
        let second = codes.create(now);
        assert_ne!(text, second.to_string());
        assert_eq!(codes.take(&text, now), Err(CodeError::Wrong));
        assert_eq!(codes.take(&second.to_string(), now), Ok(()));
        assert_eq!(codes.take(&second.to_string(), now), Err(CodeError::NoCode));
    }

    #[test]
    fn pwa_auth_codes_expiry_cancel_and_typing() {
        let codes = Codes::default();
        let now = Instant::now();
        let code = codes.create(now).to_string();
        assert_eq!(codes.status(now), Some(Duration::from_secs(600)));
        assert_eq!(codes.status(now + Duration::from_secs(600)), None);
        assert_eq!(codes.take(&code, now + Duration::from_secs(600)), Err(CodeError::Expired));
        let code = codes.create(now).to_string().to_lowercase().replace('-', " - ");
        assert_eq!(codes.take(&code, now), Ok(()));
        codes.create(now);
        codes.cancel();
        assert_eq!(codes.status(now), None);
    }

    #[test]
    fn pwa_auth_codes_wrong_attempts() {
        let codes = Codes::default();
        let now = Instant::now();
        let code = codes.create(now).to_string();
        for wrong in ["", "!", "23456789AB0", "23456789A"] {
            assert_eq!(codes.take(wrong, now), Err(CodeError::Wrong));
        }
        assert_eq!(codes.take(&code, now), Ok(()));
        let code = codes.create(now).to_string();
        for _ in 0..4 {
            assert_eq!(codes.take("!", now), Err(CodeError::Wrong));
        }
        assert_eq!(codes.take("!", now), Err(CodeError::TooMany));
        assert_eq!(codes.take(&code, now), Err(CodeError::NoCode));
    }

    #[test]
    fn pwa_auth_codes_concurrent_take() {
        let codes = Arc::new(Codes::default());
        let now = Instant::now();
        let code = codes.create(now).to_string();
        let barrier = Arc::new(Barrier::new(2));
        let threads: Vec<_> = (0..2).map(|_| {
            let codes = Arc::clone(&codes);
            let barrier = Arc::clone(&barrier);
            let code = code.clone();
            std::thread::spawn(move || { barrier.wait(); codes.take(&code, now) })
        }).collect();
        let results: Vec<_> = threads.into_iter().map(|t| t.join().unwrap()).collect();
        assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
        assert_eq!(results.iter().filter(|r| **r == Err(CodeError::NoCode)).count(), 1);
    }
}
