#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Phase { #[default] Idle, Listening(u32), Transcribing(u32), Speaking(u32), Error }

#[derive(Clone, Copy, Debug)]
pub enum Event { Listening(u32), Transcribing(u32), Transcript(u32), ListenEnded(u32, bool), Speaking(u32), SpeakEndReceived(u32, bool), SpeakEnded(u32), Error, Offline }

#[derive(Default)]
pub struct CaptureGate { next: u64, starting: Option<u64>, active: bool }
impl CaptureGate {
    pub fn reserve(&mut self) -> Option<u64> {
        if self.starting.is_some() || self.active { return None; }
        self.next = self.next.checked_add(1)?;
        self.starting = Some(self.next);
        Some(self.next)
    }
    pub fn cancel(&mut self) { self.starting = None; self.active = false; }
    pub fn is_starting(&self, token: u64) -> bool { self.starting == Some(token) }
    pub fn activate(&mut self, token: u64) -> bool {
        if !self.is_starting(token) { return false; }
        self.starting = None;
        self.active = true;
        true
    }
}

impl Phase {
    pub fn accepts_rejection(self, command: nova_control_core::VoiceCommandKind, stream_id: Option<u32>) -> bool {
        use nova_control_core::VoiceCommandKind::*;
        match (self, command, stream_id) {
            (Self::Listening(id) | Self::Transcribing(id), ListenCancel, Some(other)) => id == other,
            (Self::Speaking(id), SpeakCancel | SpeakDone, Some(other)) => id == other,
            _ => false,
        }
    }
    pub fn transition(self, event: Event) -> Self {
        match (self, event) {
            (_, Event::Offline) => Self::Idle,
            (_, Event::Error) => Self::Error,
            (_, Event::Listening(id)) => Self::Listening(id),
            (Self::Listening(id), Event::Transcribing(other)) if id == other => Self::Transcribing(id),
            (Self::Listening(id) | Self::Transcribing(id), Event::Transcript(other)) if id == other => Self::Idle,
            (Self::Listening(id) | Self::Transcribing(id), Event::ListenEnded(other, error)) if id == other => if error { Self::Error } else { Self::Idle },
            (_, Event::Speaking(id)) => Self::Speaking(id),
            (Self::Speaking(id), Event::SpeakEndReceived(other, true) | Event::SpeakEnded(other)) if id == other => Self::Idle,
            (Self::Speaking(id), Event::SpeakEndReceived(other, false)) if id == other => self,
            (phase, _) => phase,
        }
    }
    pub fn label(self) -> &'static str {
        match self { Self::Idle => "idle", Self::Listening(_) => "listening", Self::Transcribing(_) => "transcribing", Self::Speaking(_) => "speaking", Self::Error => "error" }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejection_only_matches_its_current_interaction() {
        use nova_control_core::VoiceCommandKind::*;
        assert!(Phase::Listening(7).accepts_rejection(ListenCancel, Some(7)));
        assert!(Phase::Transcribing(7).accepts_rejection(ListenCancel, Some(7)));
        assert!(!Phase::Listening(8).accepts_rejection(ListenCancel, Some(7)));
        assert!(Phase::Speaking(7).accepts_rejection(SpeakDone, Some(7)));
        assert!(Phase::Speaking(7).accepts_rejection(SpeakCancel, Some(7)));
        assert!(!Phase::Listening(7).accepts_rejection(SpeakCancel, Some(7)));
        assert!(!Phase::Listening(7).accepts_rejection(SetVoice, None));
    }
    #[test]
    fn normal_end_waits_for_drain_but_reason_ends_immediately() {
        let speaking = Phase::Speaking(8);
        assert_eq!(speaking.transition(Event::SpeakEndReceived(8, false)), speaking);
        assert_eq!(speaking.transition(Event::SpeakEnded(8)), Phase::Idle);
        assert_eq!(speaking.transition(Event::SpeakEndReceived(8, true)), Phase::Idle);
        assert_eq!(speaking.transition(Event::SpeakEndReceived(9, true)), speaking);
    }
    #[test]
    fn start_reservation_rejects_late_acceptance_after_cancel_or_offline() {
        let mut gate = CaptureGate::default();
        let old = gate.reserve().unwrap();
        assert!(gate.reserve().is_none());
        gate.cancel();
        assert!(!gate.activate(old));
        let new = gate.reserve().unwrap();
        assert!(!gate.activate(old));
        assert!(gate.is_starting(new));
        gate.cancel(); // offline follows the same cancellation path
        assert!(!gate.activate(new));
        let active = gate.reserve().unwrap();
        assert!(gate.activate(active));
        assert!(!gate.is_starting(active));
        assert!(gate.reserve().is_none());
        gate.cancel();
        assert!(gate.reserve().is_some());
    }
    #[test]
    fn matching_streams_drive_phases_and_stale_events_are_ignored() {
        let phase = Phase::Idle.transition(Event::Listening(7));
        assert_eq!(phase, Phase::Listening(7));
        assert_eq!(phase.transition(Event::Transcript(6)), phase);
        let phase = phase.transition(Event::Transcribing(7));
        assert_eq!(phase, Phase::Transcribing(7));
        assert_eq!(phase.transition(Event::Transcript(6)), phase);
        assert_eq!(phase.transition(Event::Transcript(7)), Phase::Idle);
        assert_eq!(Phase::Speaking(8).transition(Event::SpeakEnded(7)), Phase::Speaking(8));
        assert_eq!(Phase::Speaking(8).transition(Event::SpeakEnded(8)), Phase::Idle);
    }
    #[test]
    fn barge_in_errors_and_offline_have_explicit_transitions() {
        assert_eq!(Phase::Speaking(9).transition(Event::Listening(10)), Phase::Listening(10));
        assert_eq!(Phase::Listening(10).transition(Event::ListenEnded(10, true)), Phase::Error);
        assert_eq!(Phase::Listening(10).transition(Event::ListenEnded(10, false)), Phase::Idle);
        assert_eq!(Phase::Idle.transition(Event::Speaking(12)), Phase::Speaking(12));
        for phase in [Phase::Idle, Phase::Listening(1), Phase::Transcribing(1), Phase::Speaking(2), Phase::Error] {
            assert_eq!(phase.transition(Event::Offline), Phase::Idle);
            assert_eq!(phase.transition(Event::Error), Phase::Error);
        }
    }
}
