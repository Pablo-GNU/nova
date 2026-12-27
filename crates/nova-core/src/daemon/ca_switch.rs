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

#[derive(Default)]
pub(super) struct SwitchGate {
    gate: super::ca_preparation::DueGate,
    candidate: Option<(String, Reason)>,
}

impl SwitchGate {
    pub(super) fn check(
        &mut self, candidate: Option<(&str, Reason)>, wall: i64, monotonic: std::time::Duration,
    ) -> bool {
        let candidate = candidate.map(|(fingerprint, reason)| (fingerprint.to_owned(), reason));
        if self.candidate != candidate {
            self.gate.check(false, wall, monotonic);
            self.candidate = candidate;
        }
        self.gate.check(self.candidate.is_some(), wall, monotonic)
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
