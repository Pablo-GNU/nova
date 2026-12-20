//! Device-independent PCM conversion and bounded playback buffering.
use std::collections::VecDeque;

/// Peak magnitude of signed PCM, normalized to the range 0–1.
pub fn peak_level(samples: &[i16]) -> f32 {
    samples.iter().map(|&sample| (sample as i32).abs()).max().unwrap_or(0) as f32 / 32768.0
}

/// Time from playback start to the first callback containing non-silent PCM.
pub struct PlaybackTiming { start: std::time::Instant, first_ms: Option<u128> }
impl PlaybackTiming {
    pub fn new(start: std::time::Instant) -> Self { Self { start, first_ms: None } }
    pub fn observe(&mut self, samples: &[i16], now: std::time::Instant) -> Option<u128> {
        if self.first_ms.is_none() && samples.iter().any(|&sample| sample != 0) {
            let ms = now.saturating_duration_since(self.start).as_millis();
            self.first_ms = Some(ms);
            Some(ms)
        } else { None }
    }
    pub fn first_output_ms(&self) -> Option<u128> { self.first_ms }
}

/// One second of 440 Hz mono PCM for output diagnostics.
pub fn test_tone(rate: u32) -> Vec<i16> {
    (0..rate).map(|i| ((i as f64 * std::f64::consts::TAU * 440.0 / rate as f64).sin() * 16000.0) as i16).collect()
}

/// Errors in audio stream configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioError { InvalidRate, InvalidCapacity }

impl std::fmt::Display for AudioError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self { Self::InvalidRate => "sample rate must be nonzero", Self::InvalidCapacity => "audio buffer capacity is invalid" })
    }
}
impl std::error::Error for AudioError {}

/// Incomplete interleaved frames are ignored. Zero channels returns an empty vector.
pub fn downmix_f32(input: &[f32], channels: usize) -> Vec<i16> {
    if channels == 0 { return Vec::new(); }
    input.chunks_exact(channels).map(|frame| {
        let avg = frame.iter().map(|&v| v as f64).sum::<f64>() / channels as f64;
        (avg.clamp(-1.0, 1.0) * 32767.0).round() as i16
    }).collect()
}

/// Downmix complete frames; zero channels returns an empty vector.
pub fn downmix_i16(input: &[i16], channels: usize) -> Vec<i16> {
    if channels == 0 { return Vec::new(); }
    input.chunks_exact(channels).map(|frame| {
        (frame.iter().map(|&v| v as i64).sum::<i64>() / channels as i64) as i16
    }).collect()
}

/// Downmix complete frames; zero channels returns an empty vector.
pub fn downmix_u16(input: &[u16], channels: usize) -> Vec<i16> {
    if channels == 0 { return Vec::new(); }
    input.chunks_exact(channels).map(|frame| {
        (frame.iter().map(|&v| v as f64 - 32768.0).sum::<f64>() / channels as f64).round() as i16
    }).collect()
}

/// Linear interpolation with one-sample lookahead. Call `flush` at end of stream.
/// Flushing ends the stream; repeated flushes return no samples and the next push starts a fresh stream.
pub struct StreamingResampler {
    from: u32,
    to: u32,
    samples: VecDeque<i16>,
    base: u64,
    received: u64,
    emitted: u64,
    finished: bool,
}
impl StreamingResampler {
    pub fn new(from: u32, to: u32) -> Result<Self, AudioError> {
        if from == 0 || to == 0 { return Err(AudioError::InvalidRate); }
        Ok(Self { from, to, samples: VecDeque::new(), base: 0, received: 0, emitted: 0, finished: false })
    }
    pub fn push(&mut self, input: &[i16]) -> Vec<i16> {
        if self.finished {
            self.samples.clear();
            self.base = 0;
            self.received = 0;
            self.emitted = 0;
            self.finished = false;
        }
        self.samples.extend(input.iter().copied());
        self.received += input.len() as u64;
        self.produce(false)
    }
    /// Emit the pending tail, extending the final input sample as needed.
    pub fn flush(&mut self) -> Vec<i16> {
        if self.finished { return Vec::new(); }
        self.finished = true;
        self.produce(true)
    }
    fn produce(&mut self, last: bool) -> Vec<i16> {
        let limit = self.received as u128 * self.to as u128 / self.from as u128;
        let mut out = Vec::new();
        while (self.emitted as u128) < limit {
            let pos = self.emitted as u128 * self.from as u128;
            let index = (pos / self.to as u128) as u64;
            let frac = (pos % self.to as u128) as f64 / self.to as f64;
            if frac != 0.0 && index + 1 >= self.received && !last { break; }
            let a = self.samples[(index - self.base) as usize] as f64;
            // Flush extends the last received sample when lookahead is unavailable.
            let b = self.samples[((index + 1).min(self.received - 1) - self.base) as usize] as f64;
            out.push((a + (b - a) * frac).round() as i16);
            self.emitted += 1;
        }
        let next = (self.emitted as u128 * self.from as u128 / self.to as u128) as u64;
        while self.base < next.min(self.received) { self.samples.pop_front(); self.base += 1; }
        out
    }
}

pub const CHUNK_SAMPLES: usize = nova_control_core::VOICE_SAMPLE_RATE as usize / 50;
pub const CAP_SAMPLES: usize = nova_control_core::VOICE_SAMPLE_RATE as usize * nova_control_core::VOICE_MAX_SECONDS as usize;

#[derive(Default)]
pub struct Chunker { pending: Vec<i16>, total: usize }
impl Chunker {
    pub fn new() -> Self { Self::default() }
    pub fn push(&mut self, input: &[i16]) -> Vec<Vec<i16>> {
        let n = input.len().min(CAP_SAMPLES - self.total);
        self.total += n;
        let mut chunks = Vec::new();
        for &sample in &input[..n] {
            self.pending.push(sample);
            if self.pending.len() == CHUNK_SAMPLES { chunks.push(std::mem::take(&mut self.pending)); }
        }
        chunks
    }
    pub fn finish(&mut self) -> Vec<i16> { std::mem::take(&mut self.pending) }
    pub fn total_samples(&self) -> usize { self.total }
    pub fn cap_reached(&self) -> bool { self.total == CAP_SAMPLES }
}

/// Playback queue, bounded to ten seconds; counters survive `clear`.
/// The larger margin tolerates device stalls even though core sends at most one second ahead.
pub struct JitterBuffer {
    samples: VecDeque<i16>, threshold: usize, capacity: usize,
    started: bool, last: bool, underruns: u64, dropped: u64,
}
impl JitterBuffer {
    pub fn new(device_rate: u32) -> Result<Self, AudioError> {
        if device_rate == 0 { return Err(AudioError::InvalidRate); }
        let capacity = (device_rate as usize).checked_mul(10).filter(|&n| n <= isize::MAX as usize / std::mem::size_of::<i16>()).ok_or(AudioError::InvalidCapacity)?;
        Ok(Self { samples: VecDeque::new(), threshold: (device_rate as usize / 10).max(1), capacity, started: false, last: false, underruns: 0, dropped: 0 })
    }
    pub fn push(&mut self, input: &[i16]) {
        for &sample in input {
            if self.samples.len() == self.capacity { self.samples.pop_front(); self.dropped += 1; }
            self.samples.push_back(sample);
        }
    }
    pub fn fill(&mut self, output: &mut [i16]) {
        output.fill(0);
        if !self.started && (self.samples.len() >= self.threshold || self.last) { self.started = true; }
        if !self.started { return; }
        let mut missing = false;
        for sample in output {
            if let Some(value) = self.samples.pop_front() { *sample = value; } else { missing = true; }
        }
        if missing && !self.last { self.underruns += 1; }
    }
    pub fn mark_last(&mut self) { self.last = true; }
    pub fn is_drained(&self) -> bool { self.last && self.samples.is_empty() }
    pub fn clear(&mut self) { self.samples.clear(); self.started = false; self.last = false; }
    pub fn underruns(&self) -> u64 { self.underruns }
    pub fn dropped_samples(&self) -> u64 { self.dropped }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_non_silent_callback_records_once() {
        let start = std::time::Instant::now();
        let mut timing = PlaybackTiming::new(start);
        assert_eq!(timing.observe(&[0, 0], start + std::time::Duration::from_millis(10)), None);
        assert_eq!(timing.observe(&[0, -1], start + std::time::Duration::from_millis(25)), Some(25));
        assert_eq!(timing.observe(&[1], start + std::time::Duration::from_millis(30)), None);
        assert_eq!(timing.first_output_ms(), Some(25));
    }

    #[test]
    fn peak_level_handles_silence_and_signed_extremes() {
        assert_eq!(peak_level(&[]), 0.0);
        assert_eq!(peak_level(&[0, 16384, -8192]), 0.5);
        assert_eq!(peak_level(&[i16::MIN, i16::MAX]), 1.0);
    }

    #[test]
    fn test_tone_is_one_second_at_440_hz() {
        let tone = test_tone(48000);
        assert_eq!(tone.len(), 48000);
        assert_eq!(tone[0], 0);
        assert!(tone.iter().any(|&v| v > 10000));
        assert_eq!(tone.windows(2).filter(|w| w[0] <= 0 && w[1] > 0).count(), 440);
        assert!(test_tone(0).is_empty());
    }

    #[test]
    fn invalid_audio_configuration_is_rejected_without_panics() {
        assert!(downmix_f32(&[1.0], 0).is_empty());
        assert!(downmix_i16(&[1], 0).is_empty());
        assert!(downmix_u16(&[1], 0).is_empty());
        assert!(matches!(StreamingResampler::new(0, 16000), Err(AudioError::InvalidRate)));
        assert!(matches!(StreamingResampler::new(16000, 0), Err(AudioError::InvalidRate)));
        assert!(matches!(JitterBuffer::new(0), Err(AudioError::InvalidRate)));
    }

    #[test]
    fn downmix_formats() {
        assert_eq!(downmix_f32(&[2.0, 2.0, -2.0, -2.0, 0.5, -0.5], 2), vec![32767, -32767, 0]);
        assert_eq!(downmix_i16(&[1000, -500, i16::MIN, i16::MAX], 2), vec![250, 0]);
        assert_eq!(downmix_u16(&[0, 0, 32768, 32768, 65535, 65535], 2), vec![-32768, 0, 32767]);
    }

    #[test]
    fn resampling_ratio_frequency_and_boundaries() {
        let input: Vec<i16> = (0..48000).map(|i| ((i as f64 * std::f64::consts::TAU * 440.0 / 48000.0).sin() * 20000.0) as i16).collect();
        let mut r = StreamingResampler::new(48000, 16000).unwrap();
        let mut output = Vec::new();
        for chunk in input.chunks(137) { output.extend(r.push(chunk)); }
        output.extend(r.flush());
        assert_eq!(output.len(), 16000);
        let crossings = output.windows(2).filter(|w| w[0] <= 0 && w[1] > 0).count();
        assert!((439..=441).contains(&crossings));
        let mut whole = StreamingResampler::new(48000, 16000).unwrap();
        let mut expected = whole.push(&input); expected.extend(whole.flush());
        assert_eq!(output, expected);
        let mut up = StreamingResampler::new(16000, 48000).unwrap();
        let mut result = Vec::new();
        for chunk in output.chunks(113) { result.extend(up.push(chunk)); }
        result.extend(up.flush());
        assert_eq!(result.len(), 48000);
        let mut identity = StreamingResampler::new(16000, 16000).unwrap();
        assert_eq!(identity.push(&[1, 2, 3]), vec![1, 2, 3]);
        assert!(identity.flush().is_empty());
    }

    #[test]
    fn resampler_uneven_streams_have_bounded_lag_and_flush_tail() {
        for (from, to) in [(16000_u32, 48000_u32), (48000, 16000), (44100, 16000)] {
            let input: Vec<i16> = (0..100_013).map(|i| ((i * 37 % 20000) as i16) - 10000).collect();
            let mut r = StreamingResampler::new(from, to).unwrap();
            let mut output = Vec::new();
            let mut consumed = 0;
            for size in [1, 7, 139, 2, 353, 19].into_iter().cycle() {
                if consumed == input.len() { break; }
                let end = (consumed + size).min(input.len());
                output.extend(r.push(&input[consumed..end]));
                consumed = end;
                let ideal = (consumed as u64 * to as u64 + from as u64 / 2) / from as u64;
                let lag = (to as u64).div_ceil(from as u64) + 1;
                assert!(output.len() as u64 <= ideal && ideal - output.len() as u64 <= lag,
                    "{from}->{to}: {consumed} inputs, {} outputs, ideal {ideal}", output.len());
            }
            output.extend(r.flush());
            let ideal = (input.len() as u64 * to as u64 + from as u64 / 2) / from as u64;
            assert!((output.len() as u64).abs_diff(ideal) <= 1);
            assert!(r.flush().is_empty());
            let mut whole = StreamingResampler::new(from, to).unwrap();
            let mut expected = whole.push(&input);
            expected.extend(whole.flush());
            assert_eq!(output, expected);
        }
        assert!(StreamingResampler::new(16000, 48000).unwrap().flush().is_empty());
    }

    #[test]
    fn resampler_push_after_flush_starts_fresh_stream() {
        let mut r = StreamingResampler::new(16000, 48000).unwrap();
        let mut first = r.push(&[100, 200]);
        first.extend(r.flush());
        assert_eq!(first, vec![100, 133, 167, 200, 200, 200]);
        assert!(r.flush().is_empty());
        let mut second = r.push(&[-300, -600]);
        second.extend(r.flush());
        let mut fresh = StreamingResampler::new(16000, 48000).unwrap();
        let mut expected = fresh.push(&[-300, -600]);
        expected.extend(fresh.flush());
        assert_eq!(second, expected);
        assert_eq!(second, vec![-300, -400, -500, -600, -600, -600]);
    }

    #[test]
    fn chunker_remainder_and_cap() {
        let mut c = Chunker::new();
        assert!(c.push(&[1; 100]).is_empty());
        assert_eq!(c.push(&[2; 300])[0].len(), 320);
        assert_eq!(c.finish(), vec![2; 80]);
        assert!(c.finish().is_empty());
        let chunks = c.push(&vec![3; 480_000]);
        assert_eq!(c.total_samples(), 480_000);
        assert!(c.cap_reached());
        assert_eq!(chunks.iter().map(Vec::len).sum::<usize>() + c.finish().len(), 479_600);
        assert!(c.push(&[4]).is_empty());
    }

    #[test]
    fn jitter_lifecycle_and_overflow() {
        let mut j = JitterBuffer::new(100).unwrap();
        j.push(&[1; 5]);
        let mut out = [9; 6]; j.fill(&mut out);
        assert_eq!(out, [0; 6]); assert_eq!(j.underruns(), 0);
        j.push(&[2; 6]); j.fill(&mut out);
        assert_eq!(out, [1, 1, 1, 1, 1, 2]);
        j.fill(&mut out); assert_eq!(out, [2, 2, 2, 2, 2, 0]); assert_eq!(j.underruns(), 1);
        j.mark_last(); assert!(j.is_drained());
        j.clear(); j.push(&[7; 3]); j.mark_last(); j.fill(&mut out);
        assert_eq!(out, [7, 7, 7, 0, 0, 0]); assert!(j.is_drained());
        j.clear(); j.push(&vec![1; 1005]);
        assert_eq!(j.dropped_samples(), 5);
        j.fill(&mut out); assert_eq!(out, [1; 6]);
        j.clear(); assert!(!j.is_drained());
    }
}
