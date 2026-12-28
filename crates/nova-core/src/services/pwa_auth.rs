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
    pub fn create(&self, now: Instant) -> Result<Code, getrandom::Error> {
        let mut plain = Vec::with_capacity(10);
        while plain.len() < 10 {
            let mut random = [0u8; 16];
            getrandom::fill(&mut random)?;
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
        Ok(Code(String::from_utf8(plain).expect("code is ASCII")))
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
        let mut guard = self.0.lock().unwrap();
        let left = guard.as_ref().and_then(|live| {
            LIFETIME.checked_sub(now.saturating_duration_since(live.created))
                .filter(|left| !left.is_zero())
        });
        if left.is_none() { *guard = None; }
        left
    }
}

pub struct SessionToken(String);

impl fmt::Debug for SessionToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionToken").finish_non_exhaustive()
    }
}

impl fmt::Display for SessionToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str(&self.0) }
}

#[derive(Debug, PartialEq, Eq)]
pub struct PwaSession { pub node_id: String, pub renewed: bool }

pub fn create(store: &crate::storage::Store, node_id: &str, now: i64)
    -> crate::storage::Result<SessionToken> {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
    let mut random = [0u8; 32];
    getrandom::fill(&mut random).map_err(|_| {
        crate::storage::Error::InvalidState("operating system randomness unavailable".into())
    })?;
    let token = URL_SAFE_NO_PAD.encode(random);
    let hash: [u8; 32] = Sha256::digest(token.as_bytes()).into();
    store.put_pwa_session(node_id, &hash, now)?;
    Ok(SessionToken(token))
}

pub fn resolve(store: &crate::storage::Store, presented: &str, now: i64)
    -> crate::storage::Result<Option<PwaSession>> {
    if presented.len() != 43 || !presented.bytes().all(|b| {
        b.is_ascii_alphanumeric() || b == b'-' || b == b'_'
    }) {
        return Ok(None);
    }
    let hash: [u8; 32] = Sha256::digest(presented.as_bytes()).into();
    let mut touch_failed = false;
    let result = store.transaction(|store| {
        let Some((node_id, last_used)) = store.find_pwa_session(&hash)? else {
            return Ok(None);
        };
        let elapsed = now.saturating_sub(last_used);
        if elapsed >= 90 * 86_400 {
            store.delete_pwa_session_hash(&hash)?;
            return Ok(None);
        }
        let renewed = if elapsed >= 86_400 {
            match store.touch_pwa_session(&hash, now) {
                Ok(touched) => touched,
                Err(error) => { touch_failed = true; return Err(error); }
            }
        } else {
            false
        };
        Ok(Some(PwaSession { node_id, renewed }))
    });
    if touch_failed {
        eprintln!("pwa session: failed to update last_used");
        return Ok(store.find_pwa_session(&hash)?.and_then(|(node_id, last_used)| {
            (now.saturating_sub(last_used) < 90 * 86_400)
                .then_some(PwaSession { node_id, renewed: false })
        }));
    }
    result
}

pub fn end(store: &crate::storage::Store, node_id: &str) -> crate::storage::Result<bool> {
    store.delete_pwa_session(node_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Barrier};
    use std::time::{Duration, Instant};

    fn node(store: &crate::storage::Store, id: &str, role: &str) {
        store.conn.execute("INSERT INTO nodes(id,display_name,os,user,host,fingerprint,role,\
            status,bound_at) VALUES(?1,?1,'x','x','x',?1,?2,'offline',1)",
            rusqlite::params![id, role]).unwrap();
    }

    #[test]
    fn pwa_auth_session_replacement_validation_and_end() {
        use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
        let store = crate::storage::Store::open_in_memory().unwrap();
        node(&store, "a", "control");
        let first = create(&store, "a", 100).unwrap();
        let text = first.to_string();
        assert_eq!(text.len(), 43);
        assert_eq!(URL_SAFE_NO_PAD.decode(&text).unwrap().len(), 32);
        assert!(!format!("{first:?}").contains(&text));
        assert_eq!(resolve(&store, &text, 100).unwrap().unwrap().node_id, "a");
        let second = create(&store, "a", 101).unwrap().to_string();
        assert_ne!(text, second);
        assert!(resolve(&store, &text, 101).unwrap().is_none());
        for input in ["", "x", &"a".repeat(44), &"!".repeat(43), &"a".repeat(43)] {
            assert!(resolve(&store, input, 101).unwrap().is_none());
        }
        assert!(resolve(&store, &second, 101).unwrap().is_some());
        assert!(end(&store, "a").unwrap());
        assert!(!end(&store, "a").unwrap());
        assert!(resolve(&store, &second, 101).unwrap().is_none());
    }

    #[test]
    fn pwa_auth_session_touch_failure_preserves_authentication() {
        let store = crate::storage::Store::open_in_memory().unwrap();
        node(&store, "a", "control");
        let token = create(&store, "a", 100).unwrap().to_string();
        store.conn.execute_batch("CREATE TRIGGER fail_pwa_touch BEFORE UPDATE ON pwa_sessions
            BEGIN SELECT RAISE(FAIL, 'injected'); END;").unwrap();
        let session = resolve(&store, &token, 100 + 86_400).unwrap().unwrap();
        assert_eq!(session.node_id, "a");
        assert!(!session.renewed);
        assert_eq!(store.conn.query_row("SELECT last_used FROM pwa_sessions", [],
            |r| r.get::<_, i64>(0)).unwrap(), 100);
    }

    #[test]
    fn pwa_auth_session_rollback_on_touch_preserves_authentication() {
        let store = crate::storage::Store::open_in_memory().unwrap();
        node(&store, "a", "control");
        let token = create(&store, "a", 100).unwrap().to_string();
        store.conn.execute_batch("CREATE TRIGGER fail_pwa_touch BEFORE UPDATE ON pwa_sessions
            BEGIN SELECT RAISE(ROLLBACK, 'injected'); END;").unwrap();
        let session = resolve(&store, &token, 100 + 86_400).unwrap().unwrap();
        assert_eq!(session.node_id, "a");
        assert!(!session.renewed);
    }

    #[test]
    fn pwa_auth_session_read_only_database_remains_valid() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("core.db");
        let store = crate::storage::Store::open(&path).unwrap();
        node(&store, "a", "control");
        let token = create(&store, "a", 100).unwrap().to_string();
        drop(store);
        let store = crate::storage::Store::open_read_only(&path).unwrap();
        let session = resolve(&store, &token, 100 + 86_400).unwrap().unwrap();
        assert_eq!(session.node_id, "a");
        assert!(!session.renewed);
    }

    #[test]
    fn pwa_auth_session_just_before_expiry() {
        let store = crate::storage::Store::open_in_memory().unwrap();
        node(&store, "a", "control");
        let token = create(&store, "a", 100).unwrap().to_string();
        let session = resolve(&store, &token, 100 + 90 * 86_400 - 1).unwrap().unwrap();
        assert_eq!(session.node_id, "a");
        assert!(session.renewed);
    }

    #[test]
    fn pwa_auth_session_expiry_and_renewal_boundaries() {
        let store = crate::storage::Store::open_in_memory().unwrap();
        node(&store, "a", "control");
        let token = create(&store, "a", 100).unwrap().to_string();
        assert!(!resolve(&store, &token, 100 + 86_399).unwrap().unwrap().renewed);
        assert!(resolve(&store, &token, 100 + 86_400).unwrap().unwrap().renewed);
        assert!(!resolve(&store, &token, 100 + 86_401).unwrap().unwrap().renewed);
        let last: i64 = store.conn.query_row("SELECT last_used FROM pwa_sessions", [],
            |r| r.get(0)).unwrap();
        assert_eq!(last, 100 + 86_400);
        assert!(resolve(&store, &token, last + 90 * 86_400).unwrap().is_none());
        let count: i64 = store.conn.query_row("SELECT count(*) FROM pwa_sessions", [],
            |r| r.get(0)).unwrap();
        assert_eq!(count, 0);
    }

    #[test]
    fn pwa_auth_session_node_revocation_deletion_and_role() {
        let store = crate::storage::Store::open_in_memory().unwrap();
        for id in ["revoked", "deleted", "role"] { node(&store, id, "control"); }
        let revoked = create(&store, "revoked", 1).unwrap().to_string();
        let deleted = create(&store, "deleted", 1).unwrap().to_string();
        let role = create(&store, "role", 1).unwrap().to_string();
        store.conn.execute("UPDATE nodes SET status='revoked' WHERE id='revoked'", []).unwrap();
        store.conn.execute("DELETE FROM nodes WHERE id='deleted'", []).unwrap();
        store.conn.execute("UPDATE nodes SET role='node' WHERE id='role'", []).unwrap();
        for token in [&revoked, &deleted, &role] {
            assert!(resolve(&store, token, 1).unwrap().is_none());
        }
        assert!(create(&store, "revoked", 1).is_err());
        assert!(create(&store, "deleted", 1).is_err());
        assert!(create(&store, "role", 1).is_err());
    }

    #[test]
    fn pwa_auth_session_disk_does_not_contain_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("core.db");
        let store = crate::storage::Store::open(&path).unwrap();
        node(&store, "a", "control");
        let token = create(&store, "a", 1).unwrap().to_string();
        let code = Codes::default().create(Instant::now()).unwrap().to_string();
        drop(store);
        let bytes = std::fs::read(path).unwrap();
        let hash = Sha256::digest(token.as_bytes());
        assert!(bytes.windows(hash.len()).any(|window| window == hash.as_slice()));
        assert!(!bytes.windows(token.len()).any(|window| window == token.as_bytes()));
        assert!(!bytes.windows(code.len()).any(|window| window == code.as_bytes()));
    }

    #[test]
    fn pwa_auth_status_discards_expired_code() {
        let codes = Codes::default();
        let now = Instant::now();
        let code = codes.create(now).unwrap().to_string();
        assert_eq!(codes.status(now + Duration::from_secs(600)), None);
        assert_eq!(codes.take(&code, now), Err(CodeError::NoCode));
    }

    #[test]
    fn pwa_auth_codes_shape_replacement_and_debug() {
        let codes = Codes::default();
        let now = Instant::now();
        let first: Code = codes.create(now).unwrap();
        let text = first.to_string();
        assert_eq!(text.len(), 11);
        assert_eq!(&text[5..6], "-");
        assert!(text.bytes().filter(|b| *b != b'-')
            .all(|b| b"23456789ABCDEFGHJKMNPQRSTVWXYZ".contains(&b)));
        assert!(!format!("{first:?}").contains(&text));
        assert!(!format!("{codes:?}").contains(&text));
        let second = codes.create(now).unwrap();
        assert_ne!(text, second.to_string());
        assert_eq!(codes.take(&text, now), Err(CodeError::Wrong));
        assert_eq!(codes.take(&second.to_string(), now), Ok(()));
        assert_eq!(codes.take(&second.to_string(), now), Err(CodeError::NoCode));
    }

    #[test]
    fn pwa_auth_codes_expiry_cancel_and_typing() {
        let codes = Codes::default();
        let now = Instant::now();
        let code = codes.create(now).unwrap().to_string();
        assert_eq!(codes.status(now), Some(Duration::from_secs(600)));
        assert_eq!(codes.status(now + Duration::from_secs(600)), None);
        assert_eq!(codes.take(&code, now + Duration::from_secs(600)), Err(CodeError::NoCode));
        let code = codes.create(now).unwrap().to_string();
        assert_eq!(codes.take(&code, now + Duration::from_secs(600)), Err(CodeError::Expired));
        let code = codes.create(now).unwrap().to_string().to_lowercase().replace('-', " - ");
        assert_eq!(codes.take(&code, now), Ok(()));
        codes.create(now).unwrap();
        codes.cancel();
        assert_eq!(codes.status(now), None);
    }

    #[test]
    fn pwa_auth_codes_wrong_attempts() {
        let codes = Codes::default();
        let now = Instant::now();
        let code = codes.create(now).unwrap().to_string();
        for wrong in ["", "!", "23456789AB0", "23456789A"] {
            assert_eq!(codes.take(wrong, now), Err(CodeError::Wrong));
        }
        assert_eq!(codes.take(&code, now), Ok(()));
        let code = codes.create(now).unwrap().to_string();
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
        let code = codes.create(now).unwrap().to_string();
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
