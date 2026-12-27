//! Server CA switch decision.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Issuer { Current, Next, Other }

#[derive(Clone, Copy, Debug)]
pub(super) struct Device {
    pub confirmed: bool,
    pub confirmed_at: Option<i64>,
    pub last_seen: Option<i64>,
    pub protocol_supported: bool,
}

pub(super) struct Facts<'a> {
    pub next_ready: bool,
    pub issuer: Issuer,
    pub devices: &'a [Device],
    pub current_not_after: i64,
    pub now: i64,
    pub clock_credible: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Reason { AllConfirmed, LastYear }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Decision { Stay, Switch(Reason) }

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(super) struct Agreement {
    fingerprint: String,
    reason: String,
    elapsed: u64,
    seen: Option<i64>,
}

#[derive(Default)]
pub(super) struct SwitchGate {
    initialized: bool,
    current: Option<Agreement>,
    last: Option<std::time::Duration>,
    pub(super) clear_pending: bool,
    pub(super) error_logged: bool,
}

impl SwitchGate {
    pub(super) fn needs_record(&self) -> bool {
        !self.initialized
    }

    pub(super) fn reset(&mut self) {
        self.initialized = true;
        self.current = None;
        self.last = None;
        self.clear_pending = true;
    }

    pub(super) fn check(
        &mut self, fingerprint: &str, reason: Reason, at: i64,
        monotonic: std::time::Duration, synchronized: bool, saved: Option<&str>,
    ) -> (String, bool) {
        let reason = match reason {
            Reason::AllConfirmed => "all_confirmed",
            Reason::LastYear => "last_year",
        };
        let matches = |record: &Agreement| {
            record.fingerprint == fingerprint && record.reason == reason
        };
        let mut current = if !self.initialized {
            self.initialized = true;
            saved.and_then(|value| {
                let json: serde_json::Value = serde_json::from_str(value).ok()?;
                if !json.as_object()?.contains_key("seen") { return None; }
                let record: Agreement = serde_json::from_value(json).ok()?;
                if !matches(&record) || record.seen.is_some_and(|seen| seen < 0 || seen > at) {
                    return None;
                }
                Some(record)
            }).map(|mut record| {
                if synchronized {
                    if let Some(seen) = record.seen {
                        record.elapsed = record.elapsed
                            .saturating_add(at.saturating_sub(seen) as u64);
                    }
                }
                record
            })
        } else {
            self.current.take().filter(&matches).map(|mut record| {
                if let Some(delta) = self.last.and_then(|last| monotonic.checked_sub(last)) {
                    record.elapsed = record.elapsed.saturating_add(delta.as_secs());
                }
                record
            })
        }.unwrap_or_else(|| Agreement {
            fingerprint: fingerprint.to_owned(), reason: reason.into(), elapsed: 0, seen: None,
        });
        current.seen = synchronized.then_some(at);
        self.last = Some(monotonic);
        let passed = current.elapsed >= 86_400;
        let encoded = serde_json::to_string(&current).expect("agreement serializes");
        self.current = Some(current);
        (encoded, passed)
    }
}

pub(super) fn ready(device: &Device, now: i64) -> bool {
    let recent = |instant: Option<i64>| {
        instant.is_some_and(|at| at <= now && at >= now.saturating_sub(90 * 86_400))
    };
    device.confirmed && device.protocol_supported
        && (recent(device.confirmed_at) || recent(device.last_seen))
}

pub(super) fn decide(facts: &Facts<'_>) -> Decision {
    if !facts.clock_credible || !facts.next_ready || facts.issuer != Issuer::Current {
        return Decision::Stay;
    }
    if !facts.devices.is_empty() && facts.devices.iter().all(|device| ready(device, facts.now)) {
        return Decision::Switch(Reason::AllConfirmed);
    }
    if facts.current_not_after.saturating_sub(facts.now) <= 365 * 86_400 {
        return Decision::Switch(Reason::LastYear);
    }
    Decision::Stay
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: i64 = 86_400;
    const NOW: i64 = 1_900_000_000;

    fn device() -> Device {
        Device { confirmed: true, confirmed_at: Some(NOW - 90 * DAY),
            last_seen: None, protocol_supported: true }
    }

    #[test]
    fn accumulator_uses_monotonic_time_and_saturates() {
        let mut gate = SwitchGate::default();
        let (value, passed) = gate.check("a", Reason::AllConfirmed, NOW,
            std::time::Duration::ZERO, true, None);
        assert!(!passed);
        let (value, passed) = gate.check("a", Reason::AllConfirmed, NOW + DAY,
            std::time::Duration::from_secs(10), true, Some(&value));
        assert!(!passed);
        let value: Agreement = serde_json::from_str(&value).unwrap();
        assert_eq!(value.elapsed, 10);
        gate.current.as_mut().unwrap().elapsed = u64::MAX - 1;
        let (value, passed) = gate.check("a", Reason::AllConfirmed, NOW + DAY + 10,
            std::time::Duration::from_secs(20), true, None);
        assert!(passed);
        let value: Agreement = serde_json::from_str(&value).unwrap();
        assert_eq!(value.elapsed, u64::MAX);
    }

    #[test]
    fn accumulator_counts_off_time_only_with_synchronized_seen() {
        for (seen, sync, expected) in [(Some(NOW), true, 110), (Some(NOW), false, 10),
            (None, true, 10), (None, false, 10)]
        {
            let saved = serde_json::json!({"fingerprint": "a", "reason": "all_confirmed",
                "elapsed": 10, "seen": seen}).to_string();
            let mut gate = SwitchGate::default();
            let (value, _) = gate.check("a", Reason::AllConfirmed, NOW + 100,
                std::time::Duration::ZERO, sync, Some(&saved));
            let value: Agreement = serde_json::from_str(&value).unwrap();
            assert_eq!(value.elapsed, expected);
        }
    }

    #[test]
    fn accumulator_resets_for_changed_candidate() {
        let mut gate = SwitchGate::default();
        gate.check("a", Reason::AllConfirmed, NOW, std::time::Duration::ZERO, true, None);
        let (value, _) = gate.check("b", Reason::AllConfirmed, NOW + 100,
            std::time::Duration::from_secs(100), true, None);
        let value: Agreement = serde_json::from_str(&value).unwrap();
        assert_eq!(value.elapsed, 0);
        let (value, _) = gate.check("b", Reason::LastYear, NOW + 200,
            std::time::Duration::from_secs(200), true, None);
        let value: Agreement = serde_json::from_str(&value).unwrap();
        assert_eq!(value.elapsed, 0);
    }

    #[test]
    fn switch_decision_boundaries_and_safety() {
        let one = [device()];
        let mut facts = Facts { next_ready: true, issuer: Issuer::Current, devices: &one,
            current_not_after: NOW + 2 * 365 * DAY, now: NOW, clock_credible: true };
        assert_eq!(decide(&facts), Decision::Switch(Reason::AllConfirmed));
        facts.next_ready = false;
        assert_eq!(decide(&facts), Decision::Stay);
        facts.next_ready = true;
        facts.clock_credible = false;
        assert_eq!(decide(&facts), Decision::Stay);
        facts.clock_credible = true;
        facts.issuer = Issuer::Other;
        assert_eq!(decide(&facts), Decision::Stay);
        facts.issuer = Issuer::Next;
        assert_eq!(decide(&facts), Decision::Stay);
        facts.current_not_after = NOW + 365 * DAY;
        assert_eq!(decide(&facts), Decision::Stay);
        facts.issuer = Issuer::Current;
        facts.devices = &[];
        facts.current_not_after = NOW + 365 * DAY + 1;
        assert_eq!(decide(&facts), Decision::Stay);
        facts.current_not_after = NOW + 365 * DAY;
        assert_eq!(decide(&facts), Decision::Switch(Reason::LastYear));
    }

    #[test]
    fn each_device_needs_confirmation_and_recent_evidence() {
        for peer in [
            Device { confirmed: false, ..device() },
            Device { protocol_supported: false, ..device() },
            Device { confirmed_at: Some(NOW - 90 * DAY - 1), ..device() },
            Device { confirmed_at: Some(NOW + 1), ..device() },
            Device { confirmed_at: None, last_seen: Some(NOW + 1), ..device() },
            Device { confirmed_at: None, last_seen: None, ..device() },
        ] {
            let peers = [device(), peer];
            let mut facts = Facts { next_ready: true, issuer: Issuer::Current, devices: &peers,
                current_not_after: NOW + 365 * DAY + 1, now: NOW, clock_credible: true };
            assert_eq!(decide(&facts), Decision::Stay);
            facts.current_not_after = NOW + 365 * DAY;
            assert_eq!(decide(&facts), Decision::Switch(Reason::LastYear));
        }
        let seen = [Device { confirmed_at: None, last_seen: Some(NOW - 90 * DAY), ..device() }];
        let facts = Facts { next_ready: true, issuer: Issuer::Current, devices: &seen,
            current_not_after: NOW + 365 * DAY + 1, now: NOW, clock_credible: true };
        assert_eq!(decide(&facts), Decision::Switch(Reason::AllConfirmed));
    }
}
