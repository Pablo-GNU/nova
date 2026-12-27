use std::time::{Duration, Instant};
use nova_proto::{ControlListenStart, ControlListenRejectReason, Frame, FrameKind};

pub const RATE: u32 = 16000;
pub const FRAME_MS: u32 = 20;
pub const MAX_SECS: u32 = 30;
pub const MAX_BYTES: usize = 32_000 * 30;
pub const BAD_FRAME_LIMIT: u32 = 100;

pub struct Uplink { pub stream_id: u32, pub request_id: String, buf: Vec<u8>, next_seq: u32, deadline: Instant, max_bytes: usize }
pub struct Voice { next_stream: u32, active: Option<Uplink>, bad: u32, dropped: u64 }
#[derive(Debug, PartialEq, Eq)]
pub enum FrameOutcome { Buffered, Done { stream_id: u32, request_id: String, samples: Vec<i16> }, Limit { stream_id: u32, request_id: String, samples: Vec<i16> }, Dropped, TooManyBad }
impl Default for Voice { fn default() -> Self { Self { next_stream: 1, active: None, bad: 0, dropped: 0 } } }
impl Voice {
    pub fn start(&mut self, request_id: String, start: &ControlListenStart, now: Instant) -> Result<(u32, u32), ControlListenRejectReason> {
        if start.format != "pcm16" || start.rate != RATE || start.channels != 1 { return Err(ControlListenRejectReason::Unsupported); }
        if self.active.is_some() || self.next_stream == 0 { return Err(ControlListenRejectReason::Busy); }
        let secs = start.max_ms.map_or(MAX_SECS, |ms| (ms / 1000).clamp(1, MAX_SECS));
        let id = self.next_stream;
        self.next_stream = id.checked_add(1).unwrap_or(0);
        self.active = Some(Uplink { stream_id: id, request_id, buf: Vec::new(), next_seq: 0, deadline: now + Duration::from_secs(secs.into()), max_bytes: (secs as usize * 32_000).min(MAX_BYTES) });
        self.bad = 0;
        Ok((id, secs))
    }
    pub fn frame(&mut self, f: Frame, now: Instant) -> FrameOutcome {
        // Stream ids are never reused; any allocated id other than the active one has ended.
        if f.kind == FrameKind::Audio && f.stream_id != 0
            && (self.next_stream == 0 || f.stream_id < self.next_stream)
            && !self.active.as_ref().is_some_and(|u| u.stream_id == f.stream_id)
        {
            self.dropped = self.dropped.saturating_add(1);
            return FrameOutcome::Dropped;
        }
        let valid = self.active.as_ref().is_some_and(|u| f.kind == FrameKind::Audio && f.stream_id == u.stream_id && f.seq == u.next_seq && f.payload.len() % 2 == 0);
        if !valid {
            self.bad = self.bad.saturating_add(1);
            self.dropped = self.dropped.saturating_add(1);
            return if self.bad >= BAD_FRAME_LIMIT { FrameOutcome::TooManyBad } else { FrameOutcome::Dropped };
        }
        self.bad = 0;
        let u = self.active.as_mut().unwrap();
        if now >= u.deadline || f.payload.len() > u.max_bytes.saturating_sub(u.buf.len()) || (u.next_seq == u32::MAX && !f.last) {
            if now < u.deadline {
                let remaining = u.max_bytes.saturating_sub(u.buf.len());
                u.buf.extend_from_slice(&f.payload[..remaining.min(f.payload.len())]);
            }
            return Self::limited(self.active.take().unwrap());
        }
        u.buf.extend_from_slice(&f.payload);
        if f.last {
            let u = self.active.take().unwrap();
            let samples = u.buf.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
            FrameOutcome::Done { stream_id: u.stream_id, request_id: u.request_id, samples }
        } else {
            u.next_seq += 1;
            FrameOutcome::Buffered
        }
    }
    pub fn cancel(&mut self, stream_id: u32) -> bool {
        self.cancel_bytes(stream_id).is_some()
    }
    pub fn cancel_bytes(&mut self, stream_id: u32) -> Option<Vec<u8>> {
        if !self.active.as_ref().is_some_and(|u| u.stream_id == stream_id) { return None; }
        Some(self.active.take().unwrap().buf)
    }
    pub fn active_stream(&self) -> Option<u32> { self.active.as_ref().map(|u| u.stream_id) }
    pub fn deadline(&self) -> Option<Instant> { self.active.as_ref().map(|u| u.deadline) }
    fn limited(u: Uplink) -> FrameOutcome {
        let samples = u.buf.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
        FrameOutcome::Limit { stream_id: u.stream_id, request_id: u.request_id, samples }
    }
    pub fn expire(&mut self, now: Instant) -> Option<FrameOutcome> {
        if self.deadline().is_some_and(|deadline| now >= deadline) { self.active.take().map(Self::limited) } else { None }
    }
    pub fn clear(&mut self) { self.active = None; }
    pub fn dropped(&self) -> u64 { self.dropped }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn start() -> ControlListenStart { ControlListenStart { format: "pcm16".into(), rate: RATE, channels: 1, max_ms: None, wake: false } }
    fn frame(id: u32, seq: u32, last: bool, bytes: &[u8]) -> Frame { Frame { kind: FrameKind::Audio, stream_id: id, seq, last, payload: bytes.to_vec() } }
    #[test]
    fn accept_busy_and_monotonic() {
        let now = Instant::now(); let mut v = Voice::default();
        assert_eq!(v.start("a".into(), &start(), now), Ok((1, 30)));
        assert_eq!(v.start("b".into(), &start(), now), Err(ControlListenRejectReason::Busy));
        assert!(!v.cancel(2)); assert!(v.cancel(1)); assert!(!v.cancel(1));
        let mut s = start(); s.max_ms = Some(999);
        assert_eq!(v.start("b".into(), &s, now), Ok((2, 1)));
        v.clear(); s.max_ms = Some(40_000); assert_eq!(v.start("c".into(), &s, now), Ok((3, 30)));
    }
    #[test]
    fn unsupported_formats() {
        let now = Instant::now(); let mut v = Voice::default();
        for s in [ControlListenStart { format: "opus".into(), ..start() }, ControlListenStart { rate: 8000, ..start() }, ControlListenStart { channels: 2, ..start() }] {
            assert_eq!(v.start("x".into(), &s, now), Err(ControlListenRejectReason::Unsupported));
        }
        assert_eq!(v.start("ok".into(), &start(), now), Ok((1, 30)));
    }
    #[test]
    fn invalid_frames_count_and_reset() {
        let now = Instant::now(); let mut v = Voice::default(); v.start("x".into(), &start(), now).unwrap();
        assert_eq!(v.frame(frame(2, 0, false, &[]), now), FrameOutcome::Dropped);
        assert_eq!(v.frame(frame(1, 1, false, &[]), now), FrameOutcome::Dropped);
        assert_eq!(v.frame(frame(1, 0, false, &[1]), now), FrameOutcome::Dropped);
        let mut blob = frame(1, 0, false, &[]); blob.kind = FrameKind::Blob;
        assert_eq!(v.frame(blob, now), FrameOutcome::Dropped);
        assert_eq!(v.frame(frame(1, 0, false, &[]), now), FrameOutcome::Buffered);
        assert_eq!(v.frame(frame(1, 0, false, &[]), now), FrameOutcome::Dropped);
        for _ in 0..98 { assert_eq!(v.frame(frame(2, 0, false, &[]), now), FrameOutcome::Dropped); }
        assert_eq!(v.frame(frame(2, 0, false, &[]), now), FrameOutcome::TooManyBad);
        assert_eq!(v.dropped(), 104);
        assert_eq!(v.frame(frame(1, 1, false, &[]), now), FrameOutcome::Buffered);
        assert_eq!(v.frame(frame(2, 0, false, &[]), now), FrameOutcome::Dropped);
        assert_eq!(v.dropped(), 105);
    }
    #[test]
    fn trailing_frames_do_not_exhaust_bad_frame_budget() {
        let now = Instant::now(); let mut v = Voice::default();
        v.start("one".into(), &start(), now).unwrap();
        assert!(v.cancel(1));
        for seq in 0..150 { assert_eq!(v.frame(frame(1, seq, false, &[]), now), FrameOutcome::Dropped); }
        assert_eq!(v.dropped(), 150);
        v.start("two".into(), &start(), now).unwrap();
        assert_eq!(v.frame(frame(2, 0, true, &[]), now), FrameOutcome::Done { stream_id: 2, request_id: "two".into(), samples: vec![] });
    }
    #[test]
    fn start_resets_bad_frame_budget() {
        let now = Instant::now(); let mut v = Voice::default();
        for _ in 0..99 { assert_eq!(v.frame(frame(999, 0, false, &[]), now), FrameOutcome::Dropped); }
        v.start("one".into(), &start(), now).unwrap();
        assert_eq!(v.frame(frame(999, 0, false, &[]), now), FrameOutcome::Dropped);
    }
    #[test]
    fn final_samples_and_empty() {
        let now = Instant::now(); let mut v = Voice::default(); v.start("req".into(), &start(), now).unwrap();
        assert_eq!(v.frame(frame(1, 0, false, &[0x34, 0x12]), now), FrameOutcome::Buffered);
        assert_eq!(v.frame(frame(1, 1, true, &[0xfe, 0xff]), now), FrameOutcome::Done { stream_id: 1, request_id: "req".into(), samples: vec![0x1234, -2] });
        assert_eq!(v.frame(frame(1, 2, true, &[]), now), FrameOutcome::Dropped);
        v.start("empty".into(), &start(), now).unwrap();
        assert_eq!(v.frame(frame(2, 0, true, &[]), now), FrameOutcome::Done { stream_id: 2, request_id: "empty".into(), samples: vec![] });
    }
    #[test]
    fn caps_and_deadline() {
        let now = Instant::now(); let mut v = Voice::default(); let mut s = start(); s.max_ms = Some(1000);
        v.start("x".into(), &s, now).unwrap(); assert_eq!(v.deadline(), Some(now + Duration::from_secs(1)));
        assert_eq!(v.frame(frame(1, 0, false, &vec![0; 32_000]), now), FrameOutcome::Buffered);
        assert_eq!(v.frame(frame(1, 1, false, &[0, 0]), now), FrameOutcome::Limit { stream_id: 1, request_id: "x".into(), samples: vec![0; 16_000] });
        assert_eq!(v.deadline(), None);
        v.start("x".into(), &s, now).unwrap(); assert_eq!(v.expire(now), None);
        assert_eq!(v.expire(now + Duration::from_secs(1)), Some(FrameOutcome::Limit { stream_id: 2, request_id: "x".into(), samples: vec![] })); assert_eq!(v.expire(now + Duration::from_secs(2)), None);
        v.start("x".into(), &s, now).unwrap();
        assert_eq!(v.frame(frame(3, 0, true, &[]), now + Duration::from_secs(2)), FrameOutcome::Limit { stream_id: 3, request_id: "x".into(), samples: vec![] });
    }
}
