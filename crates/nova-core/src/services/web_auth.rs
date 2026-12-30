use argon2::{password_hash::{PasswordHasher, PasswordVerifier}, Algorithm, Argon2, Params, Version};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use serde::{Deserialize, Serialize};
use std::fmt;

use crate::storage::Store;

#[allow(dead_code)] // Used when T2 wires web authentication.
const CREDENTIALS_KEY: &str = "web.credentials";

#[allow(dead_code)] // Used when T2 wires web authentication.
#[derive(Debug, PartialEq, Eq)]
pub enum CredentialError {
    InvalidUser,
    InvalidPassword,
    Storage,
}

#[allow(dead_code)] // Used when T2 wires web authentication.
#[derive(Serialize, Deserialize)]
pub struct Credentials {
    pub user: String,
    hash: String,
    pub generation: u64,
}

impl fmt::Debug for Credentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Credentials").field("user", &self.user).finish()
    }
}

#[allow(dead_code)] // Used when T2 wires web authentication.
#[derive(Debug, PartialEq, Eq)]
pub struct Status {
    pub user: String,
    pub generation: u64,
}

#[allow(dead_code)] // Used when T2 wires web authentication.
pub fn credentials(store: &Store) -> Result<Option<Credentials>, CredentialError> {
    store
        .get_setting(CREDENTIALS_KEY)
        .map_err(|_| CredentialError::Storage)?
        .map(|value| serde_json::from_str(&value).map_err(|_| CredentialError::Storage))
        .transpose()
}

#[allow(dead_code)] // Used when T2 wires web authentication.
pub fn status(store: &Store) -> Option<Status> {
    credentials(store).ok().flatten().map(|value| Status {
        user: value.user,
        generation: value.generation,
    })
}

#[allow(dead_code)] // Used when T2 wires web authentication.
pub struct PreparedCredentials {
    user: String,
    hash: String,
}

pub fn prepare_credentials(user: &str, password: &str)
    -> Result<PreparedCredentials, CredentialError> {
    prepare_credentials_with_hook(user, password, None)
}

pub(crate) fn prepare_credentials_with_hook(
    user: &str,
    password: &str,
    hook: Option<&(dyn Fn() + Send + Sync)>,
) -> Result<PreparedCredentials, CredentialError> {
    if !(1..=32).contains(&user.len())
        || !user.bytes().all(|c| {
            c.is_ascii_lowercase() || c.is_ascii_digit() || b"._-".contains(&c)
        })
    {
        return Err(CredentialError::InvalidUser);
    }
    if !(10..=256).contains(&password.chars().count()) {
        return Err(CredentialError::InvalidPassword);
    }
    let mut salt = [0; 16];
    getrandom::fill(&mut salt).map_err(|_| CredentialError::Storage)?;
    let params = Params::new(19_456, 2, 1, None).map_err(|_| CredentialError::Storage)?;
    if let Some(hook) = hook {
        hook();
    }
    let hash = Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_with_salt(password.as_bytes(), &salt)
        .map_err(|_| CredentialError::Storage)?
        .to_string();
    Ok(PreparedCredentials { user: user.to_owned(), hash })
}

pub fn save_credentials(store: &Store, prepared: PreparedCredentials)
    -> Result<(), CredentialError> {
    store.transaction(|store| {
        let current = store.get_setting(CREDENTIALS_KEY)?
            .map(|json| serde_json::from_str::<Credentials>(&json)
                .map_err(|error| crate::storage::Error::Corrupt(error.to_string())))
            .transpose()?;
        let generation = current.map_or(Some(1), |value| value.generation.checked_add(1))
            .ok_or_else(|| crate::storage::Error::InvalidState("generation overflow".into()))?;
        let value = Credentials { user: prepared.user, hash: prepared.hash, generation };
        let json = serde_json::to_string(&value)
            .map_err(|error| crate::storage::Error::Corrupt(error.to_string()))?;
        store.set_setting(CREDENTIALS_KEY, &json)
    }).map_err(|_| CredentialError::Storage)
}

pub fn set_credentials(store: &Store, user: &str, password: &str) -> Result<(), CredentialError> {
    save_credentials(store, prepare_credentials(user, password)?)
}

use std::collections::{HashMap, VecDeque};
use std::net::IpAddr;

#[allow(dead_code)] // Used when T2 wires web authentication.
const WINDOW: u64 = 900;

#[allow(dead_code)] // Used when T2 wires web authentication.
#[derive(Default)]
struct Attempts {
    failures: VecDeque<u64>,
}

#[allow(dead_code)] // Used when T2 wires web authentication.
#[derive(Default)]
struct Limiter {
    by_addr: HashMap<IpAddr, Attempts>,
    global: VecDeque<u64>,
    successful: HashMap<IpAddr, u64>,
    alerted_until: Option<u64>,
    alert_pending: bool,
}

#[allow(dead_code)] // Used when T2 wires web authentication.
fn remaining(failures: &VecDeque<u64>, threshold: usize, now: u64) -> Option<u64> {
    let mut active = failures.iter().copied().filter(|t| now.saturating_sub(*t) < WINDOW);
    let first = active.next()?;
    let mut count = 1usize;
    let mut last = first;
    for t in active {
        count += 1;
        last = t;
    }
    if count < threshold {
        return None;
    }
    let delay = 1u64.checked_shl((count - threshold).min(9) as u32).unwrap_or(512).min(300);
    let left = last.saturating_add(delay).saturating_sub(now);
    (left > 0).then_some(left)
}

#[allow(dead_code)] // Used when T2 wires web authentication.
impl Limiter {
    fn wait(&self, addr: IpAddr, now: u64) -> Option<u64> {
        let local = self.by_addr.get(&addr).and_then(|a| remaining(&a.failures, 5, now));
        let recent = self.successful.get(&addr)
            .is_some_and(|last| now.saturating_sub(*last) < 86_400);
        let global = if recent { None } else { remaining(&self.global, 20, now) };
        local.into_iter().chain(global).max()
    }

    fn failed(&mut self, addr: IpAddr, now: u64) {
        self.global.retain(|t| now.saturating_sub(*t) < WINDOW);
        self.global.push_back(now);
        if self.global.len() >= 10 && self.alerted_until.is_none_or(|until| now >= until) {
            self.alerted_until = Some(now.saturating_add(WINDOW));
            self.alert_pending = true;
        }
        if !self.by_addr.contains_key(&addr) && self.by_addr.len() >= 256 {
            if let Some(oldest) = self.by_addr.iter()
                .min_by_key(|(_, a)| a.failures.back().copied().unwrap_or(0))
                .map(|(addr, _)| *addr)
            {
                self.by_addr.remove(&oldest);
            }
        }
        let attempts = self.by_addr.entry(addr).or_default();
        attempts.failures.retain(|t| now.saturating_sub(*t) < WINDOW);
        attempts.failures.push_back(now);
    }

    fn succeeded(&mut self, addr: IpAddr, now: u64) {
        self.by_addr.remove(&addr);
        self.successful.retain(|_, last| now.saturating_sub(*last) < 86_400);
        self.successful.insert(addr, now);
    }

    fn take_alert(&mut self) -> bool {
        std::mem::take(&mut self.alert_pending)
    }
}

#[allow(dead_code)] // Used when T2 wires web authentication.
pub struct Issued {
    pub cookie: String,
    pub csrf: String,
}

impl fmt::Debug for Issued {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Issued").finish_non_exhaustive()
    }
}

#[allow(dead_code)] // Used when T2 wires web authentication.
#[derive(Debug, PartialEq, Eq)]
pub enum LoginError {
    Wait(u64),
    Rejected,
}

#[allow(dead_code)] // Used when T2 wires web authentication.
#[derive(PartialEq, Eq)]
pub struct Session {
    pub user: String,
    pub csrf: String,
}

impl fmt::Debug for Session {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Session").field("user", &self.user).finish_non_exhaustive()
    }
}

pub struct Ticket {
    hash: String,
    user: String,
    addr: IpAddr,
    generation: Option<u64>,
    matching: bool,
}

impl Ticket {
    pub fn generation(&self) -> Option<u64> { self.generation }
}

pub fn verify(ticket: &Ticket, password: &str) -> bool {
    Argon2::default().verify_password(password.as_bytes(), ticket.hash.as_str()).is_ok()
}

#[allow(dead_code)] // Used when T2 wires web authentication.
struct SessionEntry {
    user: String,
    cookie: [u8; 32],
    csrf: [u8; 32],
    csrf_token: String,
    created: u64,
    last_active: u64,
}

impl fmt::Debug for SessionEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionEntry").field("user", &self.user).finish()
    }
}

#[allow(dead_code)] // Used when T2 wires web authentication.
pub struct WebAuth {
    sessions: Vec<SessionEntry>,
    limiter: Limiter,
    params: Params,
    clock: Box<dyn Fn() -> u64 + Send>,
    dummy_hash: String,
    generation: Option<u64>,
    #[cfg(test)]
    verify_count: usize,
}

impl fmt::Debug for WebAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WebAuth").field("sessions", &self.sessions.len()).finish()
    }
}

#[allow(dead_code)] // Used when T2 wires web authentication.
fn digest(value: &str) -> [u8; 32] {
    Sha256::digest(value.as_bytes()).into()
}

#[allow(dead_code)] // Used when T2 wires web authentication.
fn token() -> Result<String, LoginError> {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).map_err(|_| LoginError::Rejected)?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

#[allow(dead_code)] // Used when T2 wires web authentication.
impl WebAuth {
    pub fn new(clock: Box<dyn Fn() -> u64 + Send>, params: Params) -> Self {
        let dummy_hash = Argon2::new(Algorithm::Argon2id, Version::V0x13, params.clone())
            .hash_password_with_salt(b"nova-web-dummy-password", b"nova-dummy-salt!")
            .expect("valid Argon2 parameters for dummy hash")
            .to_string();
        Self {
            sessions: Vec::new(),
            limiter: Limiter::default(),
            params,
            clock,
            dummy_hash,
            generation: None,
            #[cfg(test)]
            verify_count: 0,
        }
    }

    pub fn production(clock: Box<dyn Fn() -> u64 + Send>) -> Self {
        Self::new(clock, Params::new(19_456, 2, 1, None).expect("valid production parameters"))
    }

    fn set_generation(&mut self, generation: u64) {
        if self.generation.is_some_and(|current| current != generation) {
            self.sessions.clear();
        }
        self.generation = Some(generation);
    }

    pub fn begin(&mut self, stored: Option<&Credentials>, user: &str, addr: IpAddr)
        -> Result<Ticket, LoginError> {
        let now = (self.clock)();
        if let Some(wait) = self.limiter.wait(addr, now) {
            return Err(LoginError::Wait(wait));
        }
        if let Some(stored) = stored {
            self.set_generation(stored.generation);
        } else {
            self.sessions.clear();
            self.generation = None;
        }
        let matching = stored.filter(|c| c.user == user);
        #[cfg(test)]
        { self.verify_count += 1; }
        Ok(Ticket {
            hash: matching.map_or(&self.dummy_hash, |c| &c.hash).clone(),
            user: user.to_owned(),
            addr,
            generation: stored.map(|c| c.generation),
            matching: matching.is_some(),
        })
    }

    pub(crate) fn finish_check(&mut self, ticket: Ticket, verified: bool) -> Result<(), LoginError> {
        self.finish_check_inner(&ticket, verified)
    }

    fn finish_check_inner(&mut self, ticket: &Ticket, verified: bool) -> Result<(), LoginError> {
        let now = (self.clock)();
        if ticket.generation != self.generation {
            return Err(LoginError::Rejected);
        }
        if let Some(wait) = self.limiter.wait(ticket.addr, now) {
            return Err(LoginError::Wait(wait));
        }
        if !ticket.matching || !verified {
            self.limiter.failed(ticket.addr, now);
            return Err(LoginError::Rejected);
        }
        self.limiter.succeeded(ticket.addr, now);
        Ok(())
    }

    pub fn finish(&mut self, ticket: Ticket, verified: bool) -> Result<Issued, LoginError> {
        self.finish_check_inner(&ticket, verified)?;
        let now = (self.clock)();
        let cookie = token()?;
        let csrf = token()?;
        self.sessions.retain(|entry| now.saturating_sub(entry.last_active) < 1800
            && now.saturating_sub(entry.created) < 43_200);
        if self.sessions.len() >= 8 {
            self.sessions.remove(0);
        }
        self.sessions.push(SessionEntry {
            user: ticket.user,
            cookie: digest(&cookie),
            csrf: digest(&csrf),
            csrf_token: csrf.clone(),
            created: now,
            last_active: now,
        });
        Ok(Issued { cookie, csrf })
    }

    pub fn login(&mut self, stored: Option<&Credentials>, user: &str, password: &str,
        addr: IpAddr) -> Result<Issued, LoginError> {
        let ticket = self.begin(stored, user, addr)?;
        let verified = verify(&ticket, password);
        self.finish(ticket, verified)
    }

    fn check_inner(&mut self, generation: u64, cookie: &str, csrf: Option<&str>)
        -> Option<Session> {
        self.set_generation(generation);
        let now = (self.clock)();
        self.sessions.retain(|entry| now.saturating_sub(entry.last_active) < 1800
            && now.saturating_sub(entry.created) < 43_200);
        let cookie = digest(cookie);
        let csrf = csrf.map(digest);
        let entry = self.sessions.iter_mut().find(|entry| {
            bool::from(entry.cookie.ct_eq(&cookie))
                && csrf.as_ref().is_none_or(|value| bool::from(entry.csrf.ct_eq(value)))
        })?;
        entry.last_active = now;
        Some(Session { user: entry.user.clone(), csrf: entry.csrf_token.clone() })
    }

    pub(crate) fn has_session_hash(&mut self, generation: u64, cookie: &[u8; 32]) -> bool {
        self.set_generation(generation);
        let now = (self.clock)();
        self.sessions.retain(|entry| now.saturating_sub(entry.last_active) < 1800
            && now.saturating_sub(entry.created) < 43_200);
        self.sessions.iter().any(|entry| bool::from(entry.cookie.ct_eq(cookie)))
    }

    pub fn check(&mut self, generation: u64, cookie: &str) -> Option<Session> {
        self.check_inner(generation, cookie, None)
    }

    pub fn check_change(&mut self, generation: u64, cookie: &str, csrf: &str)
        -> Option<Session> {
        self.check_inner(generation, cookie, Some(csrf))
    }

    pub fn logout(&mut self, cookie: &str) {
        let cookie = digest(cookie);
        self.sessions.retain(|entry| !bool::from(entry.cookie.ct_eq(&cookie)));
    }

    pub fn clear(&mut self) {
        self.sessions.clear();
    }

    pub fn take_alert(&mut self) -> bool {
        self.limiter.take_alert()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::sync::{Arc, atomic::{AtomicU64, Ordering}};

    fn auth() -> (WebAuth, Arc<AtomicU64>, Credentials) {
        let clock = Arc::new(AtomicU64::new(0));
        let clock_copy = Arc::clone(&clock);
        let params = Params::new(8, 1, 1, None).unwrap();
        let hash = Argon2::new(Algorithm::Argon2id, Version::V0x13, params.clone())
            .hash_password_with_salt(b"1234567890", b"1234567890123456")
            .unwrap().to_string();
        (WebAuth::new(Box::new(move || clock_copy.load(Ordering::SeqCst)), params), clock,
            Credentials { user: "admin".into(), hash, generation: 1 })
    }

    #[test]
    fn login_verifies_once_except_during_wait() {
        let (mut auth, _, credentials) = auth();
        for (n, stored, user) in [
            (1, None, "admin"),
            (2, Some(&credentials), "unknown"),
            (3, Some(&credentials), "admin"),
            (4, Some(&credentials), "unknown"),
            (5, Some(&credentials), "unknown"),
        ] {
            assert!(matches!(auth.login(stored, user, "wrong", ip(1)), Err(LoginError::Rejected)));
            assert_eq!(auth.verify_count, n);
        }
        assert!(matches!(auth.login(Some(&credentials), "admin", "wrong", ip(1)),
            Err(LoginError::Wait(1))));
        assert_eq!(auth.verify_count, 5);
    }

    #[test]
    fn finish_check_rates_limits_without_creating_sessions() {
        let (mut auth, _, credentials) = auth();
        let ticket = auth.begin(Some(&credentials), "admin", ip(1)).unwrap();
        assert_eq!(auth.finish_check(ticket, true), Ok(()));
        assert!(auth.sessions.is_empty());
        for _ in 0..5 {
            let ticket = auth.begin(Some(&credentials), "admin", ip(1)).unwrap();
            assert_eq!(auth.finish_check(ticket, false), Err(LoginError::Rejected));
        }
        assert!(matches!(auth.begin(Some(&credentials), "admin", ip(1)), Err(LoginError::Wait(1))));
        assert!(auth.sessions.is_empty());
    }

    #[test]
    fn simultaneous_tickets_do_not_bypass_wait() {
        let (mut auth, _, credentials) = auth();
        for _ in 0..4 {
            assert!(matches!(auth.login(Some(&credentials), "admin", "wrong", ip(1)),
                Err(LoginError::Rejected)));
        }
        let first = auth.begin(Some(&credentials), "admin", ip(1)).unwrap();
        let second = auth.begin(Some(&credentials), "admin", ip(1)).unwrap();
        assert!(matches!(auth.finish(first, false), Err(LoginError::Rejected)));
        assert!(matches!(auth.finish(second, false), Err(LoginError::Wait(1))));
    }

    #[test]
    fn sessions_tokens_csrf_logout_and_clear() {
        let (mut auth, _, credentials) = auth();
        let first = auth.login(Some(&credentials), "admin", "1234567890", ip(1)).ok().unwrap();
        assert_eq!(first.cookie.len(), 43);
        assert_eq!(first.csrf.len(), 43);
        assert_eq!(URL_SAFE_NO_PAD.decode(&first.cookie).unwrap().len(), 32);
        assert_eq!(URL_SAFE_NO_PAD.decode(&first.csrf).unwrap().len(), 32);
        assert_ne!(first.cookie, first.csrf);
        assert_eq!(auth.sessions[0].cookie, digest(&first.cookie));
        assert_eq!(auth.sessions[0].csrf, digest(&first.csrf));
        assert_eq!(auth.check(1, &first.cookie).unwrap().user, "admin");
        assert!(auth.check_change(1, &first.cookie, "wrong").is_none());
        assert!(auth.check_change(1, &first.cookie, &first.csrf).is_some());
        auth.logout(&first.cookie);
        assert!(auth.check(1, &first.cookie).is_none());
        let next = auth.login(Some(&credentials), "admin", "1234567890", ip(1)).ok().unwrap();
        auth.clear();
        assert!(auth.check(1, &next.cookie).is_none());
    }

    #[test]
    fn sessions_idle_and_absolute_boundaries() {
        let (mut auth, clock, credentials) = auth();
        let first = auth.login(Some(&credentials), "admin", "1234567890", ip(1)).ok().unwrap();
        clock.store(1799, Ordering::SeqCst);
        assert!(auth.check(1, &first.cookie).is_some());
        clock.store(3599, Ordering::SeqCst);
        assert!(auth.check(1, &first.cookie).is_none());
        clock.store(4000, Ordering::SeqCst);
        let second = auth.login(Some(&credentials), "admin", "1234567890", ip(1)).ok().unwrap();
        for n in 1..=24 {
            clock.store(4000 + n * 1799, Ordering::SeqCst);
            assert!(auth.check(1, &second.cookie).is_some());
        }
        clock.store(4000 + 43200, Ordering::SeqCst);
        assert!(auth.check(1, &second.cookie).is_none());
    }

    #[test]
    fn sessions_evict_oldest_and_generation_clears_all() {
        let (mut auth, _, credentials) = auth();
        let mut tokens = Vec::new();
        for _ in 0..9 {
            tokens.push(auth.login(Some(&credentials), "admin", "1234567890", ip(1))
                .ok().unwrap().cookie);
        }
        assert!(auth.check(1, &tokens[0]).is_none());
        assert!(auth.check(1, &tokens[1]).is_some());
        assert!(auth.check(2, &tokens[1]).is_none());
        assert!(auth.check(1, &tokens[2]).is_none());
    }

    #[test]
    fn login_rejects_unknown_and_waits_after_five_failures() {
        let (mut auth, clock, credentials) = auth();
        for n in 0..5 {
            let stored = if n == 0 { None } else { Some(&credentials) };
            assert!(matches!(auth.login(stored, "unknown", "wrong", ip(1)),
                Err(LoginError::Rejected)));
        }
        assert!(matches!(auth.login(Some(&credentials), "admin", "1234567890", ip(1)),
            Err(LoginError::Wait(1))));
        clock.store(1, Ordering::SeqCst);
        assert!(auth.login(Some(&credentials), "admin", "1234567890", ip(1)).is_ok());
        assert!(auth.login(Some(&credentials), "admin", "wrong", ip(1)).is_err());
        assert!(auth.login(Some(&credentials), "admin", "1234567890", ip(1)).is_ok());
    }

    fn ip(n: u16) -> std::net::IpAddr {
        std::net::Ipv4Addr::new(10, 0, (n >> 8) as u8, n as u8).into()
    }

    #[test]
    fn limiter_address_backoff_and_expiration() {
        let mut limiter = Limiter::default();
        for _ in 0..4 {
            limiter.failed(ip(1), 0);
        }
        assert_eq!(limiter.wait(ip(1), 0), None);
        limiter.failed(ip(1), 0);
        assert_eq!(limiter.wait(ip(1), 0), Some(1));
        assert_eq!(limiter.wait(ip(1), 1), None);
        limiter.failed(ip(1), 1);
        assert_eq!(limiter.wait(ip(1), 1), Some(2));
        for n in 2..12 {
            limiter.failed(ip(1), n);
        }
        assert_eq!(limiter.wait(ip(1), 11), Some(300));
        assert_eq!(limiter.wait(ip(1), 911), None);
    }

    #[test]
    fn recent_success_bypasses_only_global_wait_for_24_hours() {
        let (mut auth, clock, credentials) = auth();
        clock.store(100, Ordering::SeqCst);
        auth.login(Some(&credentials), "admin", "1234567890", ip(500)).unwrap();
        let limiter = &mut auth.limiter;
        for n in 0..20 {
            limiter.failed(ip(n), 101);
        }
        assert_eq!(limiter.wait(ip(500), 101), None);
        assert_eq!(limiter.wait(ip(501), 101), Some(1));
        for _ in 0..5 {
            limiter.failed(ip(500), 102);
        }
        assert_eq!(limiter.wait(ip(500), 102), Some(1));
        for n in 0..20 {
            limiter.failed(ip(n), 86_500);
        }
        assert_eq!(limiter.wait(ip(500), 86_500), Some(1));
    }

    #[test]
    fn limiter_global_and_success_is_local() {
        let mut limiter = Limiter::default();
        for n in 0..19 {
            limiter.failed(ip(n), 100);
        }
        assert_eq!(limiter.wait(ip(500), 100), None);
        limiter.failed(ip(19), 100);
        assert_eq!(limiter.wait(ip(500), 100), Some(1));
        limiter.succeeded(ip(19), 100);
        assert_eq!(limiter.wait(ip(500), 100), Some(1));
        assert_eq!(limiter.wait(ip(500), 101), None);
    }

    #[test]
    fn limiter_success_clears_only_the_matching_address() {
        let mut limiter = Limiter::default();
        for _ in 0..5 {
            limiter.failed(ip(1), 0);
            limiter.failed(ip(2), 0);
        }
        limiter.succeeded(ip(1), 0);
        assert_eq!(limiter.wait(ip(1), 0), None);
        assert_eq!(limiter.wait(ip(2), 0), Some(1));
        assert_eq!(limiter.global.len(), 10);
    }

    #[test]
    fn limiter_evicts_oldest_address_and_alerts_once_per_window() {
        let mut limiter = Limiter::default();
        for n in 0..256 {
            limiter.failed(ip(n), n as u64);
        }
        assert!(limiter.take_alert());
        assert!(!limiter.take_alert());
        limiter.failed(ip(256), 256);
        assert!(!limiter.by_addr.contains_key(&ip(0)));
        assert_eq!(limiter.by_addr.len(), 256);
        for _ in 0..10 {
            limiter.failed(ip(500), 1200);
        }
        assert!(limiter.take_alert());
        assert!(!limiter.take_alert());
    }

    #[test]
    fn credential_generation_serializes_concurrent_writers() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("database.sqlite");
        let store = Store::open(&path).unwrap();
        set_credentials(&store, "admin", "1234567890").unwrap();
        let barrier = Arc::new(std::sync::Barrier::new(4));
        let threads: Vec<_> = (0..4).map(|_| {
            let path = path.clone();
            let barrier = Arc::clone(&barrier);
            std::thread::spawn(move || {
                let store = Store::open(path).unwrap();
                barrier.wait();
                set_credentials(&store, "admin", "1234567890").unwrap();
            })
        }).collect();
        for thread in threads {
            thread.join().unwrap();
        }
        assert_eq!(credentials(&store).unwrap().unwrap().generation, 5);
    }

    #[test]
    fn debug_never_reveals_credentials_or_tokens() {
        let (mut auth, _, credentials) = auth();
        let issued = auth.login(Some(&credentials), "admin", "1234567890", ip(1)).ok().unwrap();
        for output in [format!("{credentials:?}"), format!("{issued:?}"),
            format!("{auth:?}"), format!("{:?}", auth.sessions[0])] {
            assert!(!output.contains(&credentials.hash));
            assert!(!output.contains("1234567890"));
            assert!(!output.contains(&issued.cookie));
            assert!(!output.contains(&issued.csrf));
        }
    }

    #[test]
    fn credential_bounds_hash_and_generation() {
        let store = Store::open_in_memory().unwrap();
        assert_eq!(set_credentials(&store, "", "1234567890"), Err(CredentialError::InvalidUser));
        assert_eq!(set_credentials(&store, &"a".repeat(33), "1234567890"),
            Err(CredentialError::InvalidUser));
        assert_eq!(set_credentials(&store, "admin", &"é".repeat(257)),
            Err(CredentialError::InvalidPassword));
        assert!(credentials(&store).unwrap().is_none());
        let username = "a".repeat(32);
        set_credentials(&store, &username, &"é".repeat(256)).unwrap();
        let first = credentials(&store).unwrap().unwrap();
        assert!(first.hash.starts_with("$argon2id$v=19$m=19456,t=2,p=1$"));
        assert_eq!(status(&store), Some(Status { user: username.clone(), generation: 1 }));
        set_credentials(&store, &username, &"é".repeat(256)).unwrap();
        let second = credentials(&store).unwrap().unwrap();
        assert_eq!(second.generation, 2);
        assert_ne!(first.hash, second.hash);
    }

    #[test]
    fn web_auth_alert_is_delivered_once() {
        let (mut auth, _, credentials) = auth();
        for n in 0..10 {
            assert!(matches!(auth.login(Some(&credentials), "nobody", "wrong", ip(n)),
                Err(LoginError::Rejected)));
        }
        assert!(auth.take_alert());
        assert!(!auth.take_alert());
    }

    #[test]
    fn credential_validation_preserves_stored_data() {
        let store = Store::open_in_memory().unwrap();
        assert_eq!(
            set_credentials(&store, "admin", "123456789"),
            Err(CredentialError::InvalidPassword)
        );
        assert!(store.get_setting("web.credentials").unwrap().is_none());
        assert_eq!(
            set_credentials(&store, "Admin", "1234567890"),
            Err(CredentialError::InvalidUser)
        );
        assert!(store.get_setting("web.credentials").unwrap().is_none());
        assert_eq!(set_credentials(&store, "admin", "1234567890"), Ok(()));
        let before = store.get_setting("web.credentials").unwrap();
        assert_eq!(
            set_credentials(&store, "admin", "123456789"),
            Err(CredentialError::InvalidPassword)
        );
        assert_eq!(store.get_setting("web.credentials").unwrap(), before);
    }
}
