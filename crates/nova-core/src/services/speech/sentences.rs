#[derive(Default)]
pub(crate) struct SentenceSplitter { buffer: String }
impl SentenceSplitter {
    pub(crate) fn push(&mut self, delta: &str) -> Vec<String> {
        self.buffer.push_str(delta);
        let mut result = Vec::new();
        loop {
            let mut boundary = None;
            let mut fence = false;
            for (i, ch) in self.buffer.char_indices() {
                if (i == 0 || self.buffer.as_bytes()[i - 1] == b'\n') && (self.buffer[i..].trim_start_matches([' ', '\t']).starts_with("```") || self.buffer[i..].trim_start_matches([' ', '\t']).starts_with("~~~")) {
                    fence = !fence;
                }
                if fence || !matches!(ch, '.' | '!' | '?' | '…' | '\n') { continue; }
                let end = i + ch.len_utf8();
                let rest = &self.buffer[end..];
                if ch != '\n' && !rest.chars().next().is_some_and(char::is_whitespace) { continue; }
                let before = &self.buffer[..end];
                let token = before.split_whitespace().last().unwrap_or("").trim_start_matches(|c: char| !c.is_alphanumeric());
                if ch == '.' {
                    let lower = token.to_lowercase();
                    if matches!(lower.as_str(), "sr." | "sra." | "srta." | "dr." | "dra." | "mr." | "mrs." | "ms." | "prof." | "etc." | "ej." | "e.g." | "i.e.") { continue; }
                    if lower.chars().count() == 2 && lower.starts_with(|c: char| c.is_alphabetic()) && !rest.trim_start().chars().next().is_some_and(char::is_uppercase) { continue; }
                    if (lower.contains("://") || lower.starts_with("www.")) && rest.trim().is_empty() { continue; }
                }
                if before.trim().chars().count() >= 30 { boundary = Some(end); break; }
            }
            match boundary {
                Some(end) => { let text = self.buffer[..end].trim().to_owned(); self.buffer.drain(..end); result.push(text); }
                None => break,
            }
        }
        result
    }
    pub(crate) fn finish(&mut self) -> Option<String> { let text = std::mem::take(&mut self.buffer); (!text.trim().is_empty()).then(|| text.trim().to_owned()) }
}

#[cfg(test)]
mod tests {
    use super::SentenceSplitter;

    #[test]
    fn single_letter_endings_and_abbreviations() {
        let mut s = SentenceSplitter::default();
        assert!(s.push("Consideramos cuidadosamente el plan B. ").is_empty());
        assert_eq!(s.push("Después tomamos vitamina C. "), vec!["Consideramos cuidadosamente el plan B."]);
        assert_eq!(s.push("Además, esto funciona p. ej. en casa. "), vec!["Después tomamos vitamina C. Además, esto funciona p. ej. en casa."]);
    }

    #[test]
    fn incremental_spanish_abbreviations_decimals_and_url() {
        let mut s = SentenceSplitter::default();
        assert!(s.push("El Sr. Pérez dice, p. ").is_empty());
        assert!(s.push("ej., que cuesta 12,7 euros y 3.").is_empty());
        assert!(s.push("5 dólares en https://example.com/a.b. ").is_empty());
        assert_eq!(s.push("Después empieza otra frase larga y clara. "), vec!["El Sr. Pérez dice, p. ej., que cuesta 12,7 euros y 3.5 dólares en https://example.com/a.b.", "Después empieza otra frase larga y clara."]);
        assert_eq!(s.finish(), None);
    }

    #[test]
    fn english_short_fragments_newlines_and_emoji() {
        let mut s = SentenceSplitter::default();
        assert!(s.push("Hi! Dr. Smith, e.g. a friend, says ").is_empty());
        assert_eq!(s.push("hello to the whole world! 👩‍👩‍👧‍👦\n"), vec!["Hi! Dr. Smith, e.g. a friend, says hello to the whole world!"]);
        assert!(s.push("A short line.\n").is_empty());
        assert_eq!(s.push("This line completes a longer thought… "), vec!["👩‍👩‍👧‍👦\nA short line.\nThis line completes a longer thought…"]);
        assert_eq!(s.finish(), None);
    }

    #[test]
    fn arbitrary_delta_boundaries_match_whole_input() {
        let text = "El Sr. Pérez dice p. ej. que 12,7 es una cifra precisa en https://example.com/a.b. Después el Dr. Smith dice e.g. que 3.5 es otra cifra correcta. 👩‍👩‍👧‍👦 Esto termina aquí.";
        let split = |parts: Vec<&str>| {
            let mut s = SentenceSplitter::default();
            let mut out = Vec::new();
            for part in parts { out.extend(s.push(part)); }
            if let Some(tail) = s.finish() { out.push(tail); }
            out
        };
        let expected = vec!["El Sr. Pérez dice p. ej. que 12,7 es una cifra precisa en https://example.com/a.b.", "Después el Dr. Smith dice e.g. que 3.5 es otra cifra correcta.", "👩‍👩‍👧‍👦 Esto termina aquí."];
        assert_eq!(split(vec![text]), expected);
        let boundaries: Vec<_> = text.char_indices().map(|(i, _)| i).chain(std::iter::once(text.len())).collect();
        for seed in 1..=64u64 {
            let mut rng = seed;
            let mut parts = Vec::new(); let mut start = 0;
            while start < boundaries.len() - 1 {
                rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1);
                let end = (start + 1 + (rng as usize % 11)).min(boundaries.len() - 1);
                parts.push(&text[boundaries[start]..boundaries[end]]); start = end;
            }
            assert_eq!(split(parts), expected, "seed {seed}");
        }
        assert_eq!(split(vec!["El Sr. Pérez dice p. ", "ej. que 12,", "7 es una cifra precisa en https://exa", "mple.com/a.b. Después el Dr. Smith dice e.", "g. que 3.5 es otra cifra correcta. 👩‍👩‍👧‍👦 Esto termina aquí."]), expected);
    }

    #[test]
    fn finish_keeps_tail_and_split_boundary_waits_for_lookahead() {
        let mut s = SentenceSplitter::default();
        assert!(s.push("This is a sufficiently long sentence.").is_empty());
        assert_eq!(s.push(" Next"), vec!["This is a sufficiently long sentence."]);
        assert_eq!(s.finish().as_deref(), Some("Next"));
        assert_eq!(s.finish(), None);
    }
}
