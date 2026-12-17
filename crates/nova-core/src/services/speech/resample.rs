/// Incremental equivalent of `resample_s16`, retaining only filter history and lookahead.
pub struct StreamingResampler {
    from: u32,
    to: u32,
    samples: std::collections::VecDeque<i16>,
    base: usize,
    received: usize,
    output: usize,
}
impl StreamingResampler {
    pub fn new(from: u32, to: u32) -> Self {
        assert!(from > 0 && to > 0);
        Self { from, to, samples: std::collections::VecDeque::new(), base: 0, received: 0, output: 0 }
    }
    pub fn push(&mut self, input: &[i16], last: bool) -> Vec<i16> {
        if self.from == self.to { return input.to_vec(); }
        self.samples.extend(input.iter().copied()); self.received += input.len();
        let radius = if self.from > self.to { ((self.from as f64 / self.to as f64).ceil() as usize).min(16) } else { 0 };
        let limit = (self.received as u128 * self.to as u128 / self.from as u128) as usize;
        let mut output = Vec::new();
        while self.output < limit {
            let pos = self.output as f64 * self.from as f64 / self.to as f64;
            let a = (pos as usize).min(self.received - 1);
            let b = (a + 1).min(self.received - 1);
            if !last && a + 1 + radius >= self.received { break; }
            let filtered = |i: usize| -> f64 {
                let start = i.saturating_sub(radius);
                let end = (i + radius + 1).min(self.received);
                (start..end).map(|j| self.samples[j - self.base] as f64).sum::<f64>() / (end - start) as f64
            };
            let x = filtered(a); let y = filtered(b);
            output.push((x + (y - x) * (pos - a as f64)).round().clamp(i16::MIN as f64, i16::MAX as f64) as i16);
            self.output += 1;
        }
        let next = (self.output as f64 * self.from as f64 / self.to as f64) as usize;
        let keep = next.saturating_sub(radius).min(self.received);
        while self.base < keep { self.samples.pop_front(); self.base += 1; }
        output
    }
}

#[cfg(test)]
mod streaming_tests {
    use super::*;
    #[test]
    fn history_stays_bounded() {
        let mut resampler = StreamingResampler::new(22050, 16000);
        for _ in 0..3000 {
            let _ = resampler.push(&[100; 441], false);
            assert!(resampler.samples.len() <= 40);
        }
        let _ = resampler.push(&[], true);
    }
}

pub fn resample_s16(input: &[i16], from: u32, to: u32) -> Vec<i16> {
    if input.is_empty() || from == 0 || to == 0 { return Vec::new(); }
    if from == to { return input.to_vec(); }
    let source: Vec<f64> = if from > to {
        let radius = ((from as f64 / to as f64).ceil() as usize).min(16);
        (0..input.len()).map(|i| { let start = i.saturating_sub(radius); let end = (i + radius + 1).min(input.len()); input[start..end].iter().map(|&x| x as f64).sum::<f64>() / (end-start) as f64 }).collect()
    } else { input.iter().map(|&x| x as f64).collect() };
    let len = (input.len() as u128 * to as u128 / from as u128) as usize;
    (0..len).map(|i| { let pos = i as f64 * from as f64 / to as f64; let a = (pos as usize).min(source.len()-1); let b = (a+1).min(source.len()-1); (source[a] + (source[b]-source[a]) * (pos-a as f64)).round().clamp(i16::MIN as f64, i16::MAX as f64) as i16 }).collect()
}
