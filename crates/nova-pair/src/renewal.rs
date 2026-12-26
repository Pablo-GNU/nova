//! Synchronous renewal decisions; the caller owns transport and invokes this on connect and hourly.
use crate::{
    hex, BoundCredentials, DialCredentials, PairError, PairingClient, RenewalToken, SignedBundle,
};
use aws_lc_rs::rand::{SecureRandom, SystemRandom};
use std::time::Instant;

/// Minimum protocol minor; equal to `nova_proto::CERT_RENEW_MINOR`.
pub const CERT_RENEW_MINOR: u64 = 12;
/// Renewal starts at least this long before expiry.
pub const RENEW_BEFORE: i64 = 20 * 86400;
/// Maximum amount by which renewal is brought forward.
pub const RENEW_JITTER: u64 = 12 * 3600;
/// Maximum time to wait for an answer.
pub const REPLY_TIMEOUT: i64 = 120;
/// Retry delay for transient failures.
pub const RETRY_SHORT: i64 = 3600;
/// Maximum additional transient retry delay.
pub const RETRY_JITTER: u64 = 600;
/// Retry delay for policy refusals.
pub const RETRY_LONG: i64 = 86400;

/// Request payload. Do not log its fields.
pub struct RenewalSend {
    pub csr: String,
    pub nonce: String,
}
impl std::fmt::Debug for RenewalSend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RenewalSend([REDACTED])")
    }
}
/// Refusal reasons, with unknown values mapped to `Unknown` by the caller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RetryReason {
    Unavailable,
    RateLimited,
    Revoked,
    KeyMismatch,
    InvalidCsr,
    Unknown,
}
/// A response to an in-flight request. Never format its contents for logs.
pub enum RenewalReply<'a> {
    Bundle(&'a SignedBundle),
    Refused(RetryReason),
}
/// Result of handling a reply. Invalid bundles retain the validation error for logging.
pub enum RenewalOutcome {
    Ignored,
    Stored,
    Failed,
    InvalidBundle(PairError),
}

// Track wall time for simulated/normal progress, but also monotonic time so clock corrections
// cannot hold a retry indefinitely. A backwards wall jump rebases without granting extra delay.
struct Timer {
    remaining: i64,
    wall: i64,
    monotonic: Instant,
}
impl Timer {
    fn new(now: i64, seconds: i64) -> Self {
        Self {
            remaining: seconds,
            wall: now,
            monotonic: Instant::now(),
        }
    }
    fn expired(&mut self, now: i64) -> bool {
        let instant = Instant::now();
        let monotonic = instant
            .duration_since(self.monotonic)
            .as_secs()
            .min(i64::MAX as u64) as i64;
        let wall = now.saturating_sub(self.wall).max(0);
        self.remaining = self.remaining.saturating_sub(monotonic.max(wall));
        self.wall = now;
        if monotonic.max(wall) > 0 {
            self.monotonic = instant;
        }
        self.remaining <= 0
    }
}
struct Flight {
    id: String,
    nonce: String,
    deadline: Timer,
}
/// Renewal state associated with a shared pairing handle. No networking is performed here.
pub struct Renewer {
    client: PairingClient,
    jitter: Option<u64>,
    retry: Option<Timer>,
    prepared: Option<String>,
    flight: Option<Flight>,
    set_aside: Option<RenewalToken>,
    trusted: std::cell::RefCell<Vec<Vec<u8>>>,
    anchor: std::cell::RefCell<crate::client::TrustAnchor>,
}
fn random(max: u64) -> Result<u64, PairError> {
    let mut bytes = [0; 8];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| PairError::State("renewal randomness unavailable".into()))?;
    Ok(u64::from_le_bytes(bytes) % (max + 1))
}
impl Renewer {
    pub fn new(client: PairingClient, credentials: &BoundCredentials) -> Self {
        Self {
            client,
            trusted: std::cell::RefCell::new(credentials.ca_certs_all.clone()),
            anchor: std::cell::RefCell::new(crate::client::TrustAnchor {
                ca: credentials.ca_cert_der.clone(),
                identity: credentials.key.spki_fingerprint(),
            }),
            jitter: None,
            retry: None,
            prepared: None,
            flight: None,
            set_aside: None,
        }
    }
    /// Select credentials for a new connection.
    pub fn dial(&self) -> Result<Option<DialCredentials>, PairError> {
        let selected = self.client.dial_credentials_with_trust(
            &self.trusted.borrow(), Some(&self.anchor.borrow()),
        )?;
        if let Some(dial) = &selected {
            self.trusted.replace(dial.credentials.ca_certs_all.clone());
            self.anchor.replace(crate::client::TrustAnchor {
                ca: dial.bound_ca.clone(),
                identity: dial.credentials.key.spki_fingerprint(),
            });
        }
        if let (Some(token), Some(dial)) = (&self.set_aside, &selected) {
            if dial.pending.as_ref() == Some(token) {
                if let Some(old) = self.client.bound_for_pending(
                    token, &self.trusted, Some(&self.anchor.borrow()),
                )? {
                    if old.not_after > crate::now() { return Ok(Some(old)); }
                }
            }
        }
        Ok(selected)
    }
    /// Promote only the pending snapshot accepted by the core.
    pub fn accepted(&mut self, pending: Option<&RenewalToken>) -> Result<bool, PairError> {
        match pending {
            Some(p) => self.client.promote_renewal_with_trust(
                p, &self.trusted, Some(&self.anchor.borrow()),
            ),
            None => Ok(false),
        }
    }
    /// Set aside a refused snapshot only while the old certificate remains valid.
    pub fn refused(&mut self, pending: Option<&RenewalToken>) -> Result<bool, PairError> {
        let Some(token) = pending else { return Ok(false) };
        // A repeated refusal of the same snapshot must never trigger immediate redial loops,
        // including if the old certificate expires between selection and redial.
        if self.set_aside.as_ref() == Some(token) { return Ok(false) }
        let Some(old) = self.client.bound_for_pending(
            token, &self.trusted, Some(&self.anchor.borrow()),
        )? else {
            return Ok(false);
        };
        if old.not_after <= crate::now() { return Ok(false) }
        self.set_aside = Some(token.clone());
        self.short_delay(crate::now());
        Ok(true)
    }
    fn short_delay(&mut self, now: i64) {
        // If randomness fails, use the longest permitted delay rather than silently spinning.
        self.retry = Some(Timer::new(
            now,
            RETRY_SHORT + random(RETRY_JITTER).unwrap_or(RETRY_JITTER) as i64,
        ));
    }
    /// Prepare a request if due. Errors are surfaced and throttled like transient failures.
    pub fn poll(
        &mut self,
        accepted_minor: u64,
        now: i64,
    ) -> Result<Option<RenewalSend>, PairError> {
        if accepted_minor < CERT_RENEW_MINOR {
            return Ok(None);
        }
        if let Some(f) = &mut self.flight {
            if !f.deadline.expired(now) {
                return Ok(None);
            }
            self.flight = None;
            self.short_delay(now);
        }
        if self.prepared.is_some() {
            return Ok(None);
        }
        if let Some(timer) = &mut self.retry {
            if !timer.expired(now) {
                return Ok(None);
            }
            self.retry = None;
        }
        let result = (|| {
            let Some(mut dial) = self.client.dial_credentials_with_trust(
                &self.trusted.borrow(), Some(&self.anchor.borrow()),
            )? else {
                return Ok(None);
            };
            self.trusted.replace(dial.credentials.ca_certs_all.clone());
            self.anchor.replace(crate::client::TrustAnchor {
                ca: dial.bound_ca.clone(),
                identity: dial.credentials.key.spki_fingerprint(),
            });
            if let Some(token) = &self.set_aside {
                if dial.pending.as_ref() == Some(token) {
                    if let Some(old) = self.client.bound_for_pending(
                        token, &self.trusted, Some(&self.anchor.borrow()),
                    )?
                    {
                        dial = old;
                    }
                }
            }
            let jitter = match self.jitter {
                Some(j) => j,
                None => {
                    let j = random(RENEW_JITTER)?;
                    self.jitter = Some(j);
                    j
                }
            };
            if dial.not_after.saturating_sub(now) > RENEW_BEFORE + jitter as i64 {
                return Ok(None);
            }
            let request = self.client.renewal_request()?;
            self.prepared = Some(request.nonce.clone());
            Ok(Some(RenewalSend {
                csr: hex(&request.csr),
                nonce: request.nonce,
            }))
        })();
        if result.is_err() {
            self.short_delay(now);
        }
        result
    }
    /// Associate the prepared request with the envelope actually sent.
    pub fn sent(&mut self, request_id: &str, now: i64) {
        if let Some(nonce) = self.prepared.take() {
            self.flight = Some(Flight {
                id: request_id.into(),
                nonce,
                deadline: Timer::new(now, REPLY_TIMEOUT),
            });
        }
    }
    /// Ignore unrelated and late replies; validate and stage a matching bundle.
    pub fn reply(
        &mut self,
        request_id: &str,
        outcome: RenewalReply<'_>,
        now: i64,
    ) -> RenewalOutcome {
        let Some(f) = &mut self.flight else {
            return RenewalOutcome::Ignored;
        };
        if f.id != request_id {
            return RenewalOutcome::Ignored;
        }
        if f.deadline.expired(now) {
            self.flight = None;
            self.short_delay(now);
            return RenewalOutcome::Ignored;
        }
        let Some(flight) = self.flight.take() else {
            return RenewalOutcome::Ignored;
        };
        match outcome {
            RenewalReply::Bundle(bundle) => {
                match self.client.store_renewal(bundle, &flight.nonce) {
                    Ok(()) => RenewalOutcome::Stored,
                    Err(e) => {
                        self.short_delay(now);
                        RenewalOutcome::InvalidBundle(e)
                    }
                }
            }
            RenewalReply::Refused(reason) => {
                if reason == RetryReason::Unavailable {
                    self.short_delay(now);
                } else {
                    self.retry = Some(Timer::new(now, RETRY_LONG));
                }
                RenewalOutcome::Failed
            }
        }
    }
    /// An unanswered or prepared-but-unsent request is a failed attempt.
    pub fn disconnected(&mut self, now: i64) {
        if self.prepared.take().is_some() || self.flight.take().is_some() {
            self.short_delay(now);
        }
    }
}
