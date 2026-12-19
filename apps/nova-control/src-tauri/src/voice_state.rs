#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Phase { #[default] Idle, Listening(u32), Transcribing(u32), Speaking(u32), Error }

#[derive(Clone, Copy, Debug)]
pub enum Event { Listening(u32), Transcribing(u32), Transcript(u32), ListenEnded(u32, bool), ListenLimit(u32), Speaking(u32), SpeakEndReceived(u32, bool), SpeakEnded(u32), Error, Offline }

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureAction { Running, Finish, Cancel, Error, CoreEnded }

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaybackStatus { Running, Stopped, Error, Drained }

// Keep the device stream alive after the queue empties so WASAPI can play its buffered tail.
pub const PLAYBACK_TAIL_GRACE: std::time::Duration = std::time::Duration::from_millis(300);
pub fn playback_interrupted(reason: Option<&str>) -> bool { matches!(reason, Some("cancelled" | "superseded")) }
pub fn playback_tail_elapsed(elapsed: std::time::Duration) -> bool { elapsed >= PLAYBACK_TAIL_GRACE }

pub fn capture_stop(action: &std::sync::atomic::AtomicU8, target: CaptureAction) {
    use std::sync::atomic::Ordering;
    let _ = action.compare_exchange(CaptureAction::Running as u8, target as u8, Ordering::SeqCst, Ordering::SeqCst);
}
pub fn capture_core_ended(action: &std::sync::atomic::AtomicU8) {
    use std::sync::atomic::Ordering;
    let _ = action.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |current| (current != CaptureAction::Error as u8).then_some(CaptureAction::CoreEnded as u8));
}

pub fn capture_diagnostic(id: u32, dropped: u64) -> Option<String> {
    (dropped != 0).then(|| format!("voice capture {id}: dropped {dropped} buffers"))
}
pub fn playback_diagnostic(id: u32, underruns: u64, dropped: u64) -> Option<String> {
    (underruns != 0 || dropped != 0).then(|| format!("voice playback {id}: underruns {underruns}, dropped {dropped} samples"))
}

#[derive(Default)]
pub struct OutputAvailability { notice_shown: bool }
impl OutputAvailability {
    pub fn fail(&mut self) -> bool { let first = !self.notice_shown; self.notice_shown = true; first }
    pub fn playback_succeeded(&mut self) { self.clear_notice(); }
    pub fn disconnect(&mut self) { self.clear_notice(); }
    fn clear_notice(&mut self) { self.notice_shown = false; }
}

#[derive(Default)]
pub struct CaptureGate { next: u64, starting: Option<u64>, starting_id: Option<u32>, active: bool, ends: std::collections::VecDeque<(u32, String)> }
impl CaptureGate {
    pub fn reserve(&mut self) -> Option<u64> {
        if self.starting.is_some() || self.active { return None; }
        self.next = self.next.checked_add(1)?;
        self.starting = Some(self.next);
        Some(self.next)
    }
    pub fn cancel(&mut self) { self.starting = None; self.starting_id = None; self.active = false; self.ends.clear(); }
    pub fn set_starting_id(&mut self, token: u64, id: u32) { if self.is_starting(token) { self.starting_id = Some(id); } }
    pub fn starting_stream(&self, id: u32) -> bool { self.starting.is_some() && self.starting_id == Some(id) }
    pub fn record_end(&mut self, id: u32, reason: &str) {
        if self.starting.is_none() { return; }
        if self.ends.len() == 16 { self.ends.pop_front(); }
        self.ends.push_back((id, reason.to_owned()));
    }
    pub fn take_end(&mut self, token: u64, id: u32) -> Option<String> {
        if !self.is_starting(token) { return None; }
        let position = self.ends.iter().position(|(stream, _)| *stream == id)?;
        self.ends.remove(position).map(|(_, reason)| reason)
    }
    pub fn is_starting(&self, token: u64) -> bool { self.starting == Some(token) }
    pub fn activate(&mut self, token: u64) -> bool {
        if !self.is_starting(token) { return false; }
        self.starting = None;
        self.starting_id = None;
        self.ends.clear();
        self.active = true;
        true
    }
}

pub fn settings_rejection(command: nova_control_core::VoiceCommandKind) -> bool {
    matches!(command, nova_control_core::VoiceCommandKind::SetVoice)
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
            (Self::Listening(id), Event::Transcribing(other) | Event::ListenLimit(other)) if id == other => Self::Transcribing(id),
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
    fn playback_end_reasons_and_device_tail() {
        use std::time::Duration;
        assert!(!playback_interrupted(None));
        assert!(!playback_interrupted(Some("error")));
        assert!(playback_interrupted(Some("cancelled")));
        assert!(playback_interrupted(Some("superseded")));
        assert!(!playback_tail_elapsed(Duration::from_millis(299)));
        assert!(playback_tail_elapsed(Duration::from_millis(300)));
    }
    #[test]
    fn stream_diagnostics_only_report_nonzero_counts() {
        assert_eq!(capture_diagnostic(7, 0), None);
        assert_eq!(capture_diagnostic(7, 2).as_deref(), Some("voice capture 7: dropped 2 buffers"));
        assert_eq!(playback_diagnostic(8, 0, 0), None);
        assert_eq!(playback_diagnostic(8, 1, 3).as_deref(), Some("voice playback 8: underruns 1, dropped 3 samples"));
    }
    #[test]
    fn open_and_midstream_failures_share_notice_until_success_or_reconnect() {
        let mut output = OutputAvailability::default();
        assert!(output.fail()); // open failure
        assert!(!output.fail()); // mid-stream failure
        assert!(!output.fail()); // another mid-stream failure
        output.playback_succeeded();
        assert!(output.fail());
        output.disconnect();
        assert!(output.fail());
    }
    #[test]
    fn startup_remembers_matching_end_only_until_reservation_is_cancelled() {
        let mut gate = CaptureGate::default();
        gate.record_end(3, "limit");
        let token = gate.reserve().unwrap();
        assert!(!gate.starting_stream(7));
        gate.set_starting_id(token, 7);
        assert!(gate.starting_stream(7));
        assert!(!gate.starting_stream(8));
        gate.record_end(8, "error");
        gate.record_end(7, "limit");
        assert_eq!(gate.take_end(token, 7).as_deref(), Some("limit"));
        assert_eq!(gate.take_end(token, 7), None);
        assert_eq!(gate.take_end(token, 8).as_deref(), Some("error"));
        gate.record_end(7, "cancelled");
        gate.cancel();
        let next = gate.reserve().unwrap();
        assert_eq!(gate.take_end(next, 7), None);
        assert_eq!(gate.take_end(token, 3), None);
    }
    #[test]
    fn capture_stop_and_core_end_do_not_hide_microphone_failure() {
        use std::sync::atomic::{AtomicU8, Ordering};
        let action = AtomicU8::new(0);
        capture_stop(&action, CaptureAction::Finish);
        assert_eq!(action.load(Ordering::SeqCst), 1);
        action.store(3, Ordering::SeqCst);
        capture_stop(&action, CaptureAction::Cancel);
        capture_core_ended(&action);
        assert_eq!(action.load(Ordering::SeqCst), 3);
        action.store(1, Ordering::SeqCst);
        capture_core_ended(&action);
        assert_eq!(action.load(Ordering::SeqCst), 4);
    }
    #[test]
    fn limit_ends_listening_in_transcribing_without_cancelling() {
        let listening = Phase::Listening(7);
        assert_eq!(listening.transition(Event::ListenLimit(7)), Phase::Transcribing(7));
        assert_eq!(listening.transition(Event::ListenLimit(8)), listening);
        assert_eq!(Phase::Transcribing(7).transition(Event::ListenLimit(7)), Phase::Transcribing(7));
    }
    #[test]
    fn set_voice_rejection_is_a_settings_notice_not_a_stream_error() {
        use nova_control_core::VoiceCommandKind::*;
        assert!(settings_rejection(SetVoice));
        assert!(!settings_rejection(ListenCancel));
        assert!(!settings_rejection(SpeakDone));
        assert!(!settings_rejection(SpeakCancel));
        assert!(!Phase::Idle.accepts_rejection(SetVoice, None));
    }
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
