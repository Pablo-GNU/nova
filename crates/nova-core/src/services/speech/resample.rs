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
