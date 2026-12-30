#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AudioStats {
    pub milliseconds: u64,
    pub peak: u32,
    pub rms: u32,
    pub preroll_peak: u32,
    pub preroll_rms: u32,
}

pub fn audio_stats(samples: &[i16], rate: u32) -> AudioStats {
    audio_stats_iter(samples.iter().copied(), samples.len(), rate)
}

pub fn audio_stats_bytes(bytes: &[u8], rate: u32) -> AudioStats {
    let samples = bytes.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]]));
    audio_stats_iter(samples, bytes.len() / 2, rate)
}

fn audio_stats_iter(samples: impl Iterator<Item = i16>, len: usize, rate: u32) -> AudioStats {
    if rate == 0 {
        return AudioStats::default();
    }
    let preroll = (rate as usize).saturating_mul(3) / 2;
    let mut peak = 0u32;
    let mut preroll_peak = 0u32;
    let mut sum = 0u64;
    let mut preroll_sum = 0u64;
    for (index, sample) in samples.enumerate() {
        let magnitude = i32::from(sample).unsigned_abs();
        let square = u64::from(magnitude) * u64::from(magnitude);
        peak = peak.max(magnitude);
        sum += square;
        if index < preroll {
            preroll_peak = preroll_peak.max(magnitude);
            preroll_sum += square;
        }
    }
    let rms = |sum: u64, count: usize| {
        if count == 0 { 0 } else { ((sum / count as u64) as f64).sqrt() as u32 }
    };
    AudioStats {
        milliseconds: len as u64 * 1000 / u64::from(rate),
        peak,
        rms: rms(sum, len),
        preroll_peak,
        preroll_rms: rms(preroll_sum, len.min(preroll)),
    }
}

pub enum WakeAudio {
    Pcm(std::sync::Arc<crate::services::speech::Pcm>),
    Bytes(Vec<u8>),
}

impl WakeAudio {
    pub fn stats(&self, rate: u32) -> AudioStats {
        match self {
            Self::Pcm(pcm) => audio_stats(&pcm.samples, rate),
            Self::Bytes(bytes) => audio_stats_bytes(bytes, rate),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WakeOutcome {
    Confirmed,
    NotConfirmed,
    EmptyTranscript,
    SttError,
    CancelledByDevice,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Similarity { Exact, Near, Far }

#[derive(Clone, Copy, Debug)]
pub struct WakeDiagnostics {
    pub outcome: WakeOutcome,
    pub audio: AudioStats,
    pub words: usize,
    pub word_index: Option<usize>,
    pub similarity: Option<Similarity>,
}

impl WakeDiagnostics {
    pub fn line(&self, node: &str, stream: u32) -> String {
        let outcome = match self.outcome {
            WakeOutcome::Confirmed => "confirmed",
            WakeOutcome::NotConfirmed => "not_confirmed",
            WakeOutcome::EmptyTranscript => "empty_transcript",
            WakeOutcome::SttError => "stt_error",
            WakeOutcome::CancelledByDevice => "cancelled_by_device",
        };
        let similarity = match self.similarity {
            Some(Similarity::Exact) => "exact",
            Some(Similarity::Near) => "near",
            Some(Similarity::Far) => "far",
            None => "none",
        };
        let index = self.word_index.map_or_else(|| "none".into(), |value| value.to_string());
        let a = self.audio;
        format!("wake node={node:?} stream={stream} outcome={outcome} audio_ms={} peak={} \
                 rms={} preroll_peak={} preroll_rms={} words={} word_index={} similarity={}",
            a.milliseconds, a.peak, a.rms, a.preroll_peak, a.preroll_rms, self.words,
            index, similarity)
    }
}

const JOINED_HEY_NOVA: &[&str] = &["innovar", "innovad", "innovat"];

fn joined_greeting(word: &str) -> bool {
    word != "renova" && ["nova", "noba", "nnova"].iter().any(|suffix| {
        word.strip_suffix(suffix).is_some_and(|prefix| (1..=3).contains(&prefix.chars().count()))
    })
}
const HEY_PREFIXES: &[&str] = &["hey", "ey", "ei", "hei", "e", "y", "in", "oye", "oi"];
const PREFIXED_NOVA_VARIANTS: &[&str] = &["nomad", "novad"];

fn near(word: &str, target: &str, max_distance: usize) -> bool {
    let target: Vec<char> = target.chars().collect();
    let mut previous: Vec<usize> = (0..=target.len()).collect();
    let mut length = 0;
    for ch in word.chars() {
        length += 1;
        if length > target.len() + 2 { return false; }
        let mut current = vec![length];
        for (index, expected) in target.iter().enumerate() {
            current.push((previous[index + 1] + 1).min(current[index] + 1)
                .min(previous[index] + usize::from(ch != *expected)));
        }
        previous = current;
    }
    (1..=max_distance).contains(&previous[target.len()])
}

/// Remove a recognized wake phrase and up to three preceding words.
pub fn strip(text: &str) -> Option<String> {
    analyze_inner(text, false).0
}

pub fn analyze(text: &str) -> (Option<String>, usize, Option<usize>, Similarity) {
    analyze_inner(text, true)
}

fn analyze_inner(text: &str, check_similarity: bool)
    -> (Option<String>, usize, Option<usize>, Similarity) {
    let mut words = Vec::new();
    let mut start = None;
    for (index, ch) in text.char_indices() {
        if ch.is_alphanumeric() || (start.is_some() && ('\u{300}'..='\u{36f}').contains(&ch)) {
            start.get_or_insert(index);
        } else if let Some(begin) = start.take() {
            words.push((begin, index));
        }
    }
    if let Some(begin) = start {
        words.push((begin, text.len()));
    }
    let normalized: Vec<String> = words.iter().map(|(begin, end)| {
        text[*begin..*end].to_lowercase().chars()
            .filter(|ch| !('\u{300}'..='\u{36f}').contains(ch))
            .map(|ch| match ch {
                'á' | 'à' | 'ä' | 'â' => 'a',
                'é' | 'è' | 'ë' | 'ê' => 'e',
                'í' | 'ì' | 'ï' | 'î' => 'i',
                'ó' | 'ò' | 'ö' | 'ô' => 'o',
                'ú' | 'ù' | 'ü' | 'û' => 'u',
                other => other,
            }).collect()
    }).collect();
    let phrase_end = |index: usize| -> Option<usize> {
        let first = normalized.get(index)?.as_str();
        if first == "oyenova" {
            return Some(index + 1);
        }
        if !matches!(first, "oye" | "oi") {
            return None;
        }
        match normalized.get(index + 1)?.as_str() {
            "nova" | "noba" | "nuova" | "enova" | "enoba" | "noma" => Some(index + 2),
            "no" if (index == 0 || (index == 1
                && matches!(normalized[0].as_str(), "eh" | "ah")))
                && normalized.get(index + 2).is_some_and(|word| word == "va") => {
                    Some(index + 3)
                },
            _ => None,
        }
    };
    let similarity = if check_similarity && (normalized.iter()
        .any(|word| matches!(word.as_str(), "nova" | "oyenova"))
        || normalized.windows(2).any(|pair| {
            matches!(format!("{}{}", pair[0], pair[1]).as_str(), "nova" | "oyenova")
        })) {
        Similarity::Exact
    } else if check_similarity && normalized.iter().take(4).enumerate().any(|(index, word)| {
        let pair = normalized.get(index + 1).filter(|next| {
            index < 3 && (word != "oye" || near(next, "nova", 1))
        }).map(|next| format!("{word}{next}"));
        word == "enoba" || word == "ainomad" || joined_greeting(word)
            || JOINED_HEY_NOVA.contains(&word.as_str())
            || PREFIXED_NOVA_VARIANTS.contains(&word.as_str())
            || [("nova", 1), ("oyenova", 2)].iter().any(|(target, limit)| {
            near(word, target, *limit)
                || pair.as_deref().is_some_and(|pair| near(pair, target, *limit))
        })
    }) { Similarity::Near } else { Similarity::Far };
    let found = (0..=3).find_map(|index| phrase_end(index).map(|end| (index, end)))
        .or_else(|| normalized.iter().take(2).enumerate().find_map(|(index, word)| {
            ((index == 0 && (joined_greeting(word)
                || JOINED_HEY_NOVA.contains(&word.as_str()) || word == "ainomad"))
                || (index == 1 && HEY_PREFIXES.contains(&normalized[0].as_str())
                    && (joined_greeting(word) || JOINED_HEY_NOVA.contains(&word.as_str())
                        || PREFIXED_NOVA_VARIANTS.contains(&word.as_str()))))
                .then_some((index, index + 1))
        }))
        .or_else(|| normalized.iter().take(3)
            .position(|word| matches!(word.as_str(), "nova" | "noba" | "nuova" | "enova" | "enoba"))
            .map(|index| (index, index + 1)));
    let Some((index, mut end)) = found else {
        return (None, words.len(), None, similarity);
    };
    while end <= 3 {
        match phrase_end(end) {
            Some(next) => end = next,
            None => break,
        }
    }
    let rest = text[words[end - 1].1..]
        .trim_start_matches(|ch: char| !ch.is_alphanumeric()).to_owned();
    (Some(rest), words.len(), Some(index), similarity)
}

#[cfg(test)]
mod tests {
    use super::strip;

    #[test]
    fn audio_statistics_measure_known_and_empty_samples() {
        let audio = super::audio_stats(&[3, -4, 0, 0], 16000);
        assert_eq!((audio.peak, audio.rms), (4, 2));
        let empty = super::audio_stats(&[], 16000);
        assert_eq!((empty.peak, empty.rms), (0, 0));
        let split = super::audio_stats(&[0, 0, 0, -8], 2);
        assert_eq!((split.milliseconds, split.peak, split.rms), (2000, 8, 4));
        assert_eq!((split.preroll_peak, split.preroll_rms), (0, 0));
        let bytes = [0, 0, 0, 0, 0, 0, 248, 255];
        assert_eq!(super::audio_stats_bytes(&bytes, 2), split);
        let extreme = super::audio_stats(&[i16::MIN], 16000);
        assert_eq!((extreme.peak, extreme.rms), (32768, 32768));
    }

    #[test]
    fn diagnostics_similarity_rejected_boundaries() {
        for (word, expected) in [
            ("nova", "Exact"), ("noba", "Near"), ("nueva", "Far"), ("nora", "Near"),
            ("hola", "Far"), ("no", "Far"), ("va", "Far"), ("nada", "Far"),
            ("toda", "Far"), ("cosa", "Far"),
        ] {
            let input = format!("Maple Magnet Maple {word}");
            let (rest, _, _, similarity) = super::analyze(&input);
            assert_eq!(rest, None, "{word}");
            assert_eq!(format!("{similarity:?}"), expected, "{word}");
        }
        for word in ["oyenoba", "oyena"] {
            let input = format!("Maple Magnet Maple {word}");
            assert_eq!(format!("{:?}", super::analyze(&input).3), "Near");
        }
        assert_eq!(format!("{:?}", super::analyze("Nora Maple Magnet Nova").3), "Exact");
        let facts = super::WakeDiagnostics {
            outcome: super::WakeOutcome::NotConfirmed,
            audio: super::AudioStats::default(), words: 4, word_index: None,
            similarity: Some(super::analyze("Maple Magnet Maple Nova").3),
        };
        assert!(facts.line("control", 1).contains("similarity=exact"));
    }

    fn assert_rejected_classes(cases: &[(&str, super::Similarity)]) {
        for (text, expected) in cases {
            let (rest, _, index, similarity) = super::analyze(text);
            assert_eq!(rest, None, "{text}");
            assert_eq!(index, None, "{text}");
            assert_eq!(similarity, *expected, "{text}");
        }
    }

    #[test]
    fn diagnostics_similarity_full_exact() {
        use super::Similarity::{Exact, Far};
        assert_rejected_classes(&[
            ("Maple Magnet Maple Magnet Nova", Exact),
            ("Maple Magnet Maple Magnet Oyenova", Exact),
            ("Maple Magnet Maple Magnet nora", Far),
        ]);
    }

    #[test]
    fn diagnostics_similarity_joined_exact() {
        use super::Similarity::Exact;
        assert_rejected_classes(&[
            ("Maple Magnet no va", Exact),
            ("Maple oye no va", Exact),
            ("Maple Magnet Maple Magnet no va", Exact),
        ]);
    }

    #[test]
    fn diagnostics_similarity_oye_pairs() {
        use super::Similarity::{Far, Near};
        assert_rejected_classes(&[
            ("oye hola", Far), ("oye nada", Far), ("oye nora", Near),
        ]);
    }

    #[test]
    fn diagnostics_classify_and_keep_transcript_out_of_line() {
        use super::{analyze, AudioStats, Similarity, WakeDiagnostics, WakeOutcome};
        let (rest, words, index, similarity) = analyze("Maple Oye Nora");
        assert_eq!(rest, None);
        assert_eq!((words, index, similarity), (3, None, Similarity::Near));
        assert_eq!(analyze("Maple Magnet").3, Similarity::Far);
        assert_eq!(analyze("Maple oye no va").3, Similarity::Exact);
        assert_eq!(analyze("Maple Magnet Maple Magnet Nora").3, Similarity::Far);
        assert_eq!(analyze("Maple Óye Nóva Magnet").2, Some(1));
        let facts = WakeDiagnostics {
            outcome: WakeOutcome::NotConfirmed,
            audio: AudioStats::default(),
            words,
            word_index: index,
            similarity: Some(similarity),
        };
        let line = facts.line("control", 7);
        assert!(!line.contains("Maple"));
        assert!(!line.contains("Nora"));
        assert!(line.contains("similarity=near"));
    }

    #[test]
    fn parakeet_wake_spellings_and_boundaries() {
        use super::Similarity::Near;
        for (input, expected, index) in [
            ("Hoy enova enciende la luz del salón y baja a las persianas.", "enciende la luz del salón y baja a las persianas.", 1),
            ("Oye, enova, qué sesiones hay abiertas en el servidor.", "qué sesiones hay abiertas en el servidor.", 0),
            ("Hoy enova hace un deploy del back-end y crea un pull request.", "hace un deploy del back-end y crea un pull request.", 1),
            ("Oi enoba, prueba", "prueba", 0),
            ("uno dos enoba, prueba", "prueba", 2),
            ("Oye, Noma, ¿puedes mirar...?", "puedes mirar...?", 0),
            ("Oi noma, prueba", "prueba", 0),
            ("Oye noba, prueba", "prueba", 0),
            ("uno nuova, prueba", "prueba", 1),
        ] {
            let (rest, _, actual_index, similarity) = super::analyze(input);
            assert_eq!(rest.as_deref(), Some(expected), "{input}");
            assert_eq!(actual_index, Some(index), "{input}");
            assert_eq!(similarity, Near, "{input}");
            assert_eq!(strip(input).as_deref(), Some(expected), "{input}");
        }
        for input in ["noma busca eso", "oye nomás busca eso", "oye, no, busca eso", "hoy no va nadie", "hoy", "uno dos tres enova prueba", "uno dos tres enoba prueba"] {
            assert_eq!(strip(input), None, "{input}");
            assert_eq!(super::analyze(input).0, None, "{input}");
        }
    }

    #[test]
    fn joined_hey_nova_spellings_and_boundaries() {
        use super::Similarity::Near;
        for (input, expected, index) in [
            ("Inova, enciende la luz del salón", "enciende la luz del salón", 0),
            ("Innova, haz un push a master.", "haz un push a master.", 0),
            ("Innova has un push a master.", "has un push a master.", 0),
            ("e innova qué sesiones hay abiertas", "qué sesiones hay abiertas", 1),
            ("E Inova hace un deploy del backend", "hace un deploy del backend", 1),
            ("Innovar con la música al 30%.", "con la música al 30%.", 0),
            ("e innovad activa el modo no molestar.", "activa el modo no molestar.", 1),
            ("Innovat haz un deploy", "haz un deploy", 0),
            ("Hey Novad, haz un push", "haz un push", 1),
            ("Y Nomad hace un deploy del backend", "hace un deploy del backend", 1),
            ("In Nomad, haz un deploy", "haz un deploy", 1),
            ("Ainomad hace un deploy", "hace un deploy", 0),
        ] {
            let (rest, _, actual_index, similarity) = super::analyze(input);
            assert_eq!(rest.as_deref(), Some(expected), "{input}");
            assert_eq!(actual_index, Some(index), "{input}");
            assert_eq!(similarity, Near, "{input}");
            assert_eq!(strip(input).as_deref(), Some(expected), "{input}");
        }
        for word in ["inova", "innova", "einova", "einnova", "heinova", "innovar", "innovad", "innovat"] {
            for (input, index) in [(format!("{word} prueba"), 0), (format!("e {word} prueba"), 1)] {
                assert_eq!(super::analyze(&input), (Some("prueba".into()), index + 2, Some(index), Near), "{input}");
            }
            assert_eq!(strip(&format!("uno dos {word} prueba")), None, "{word}");
            let input = format!("se {word} prueba");
            assert_eq!(super::analyze(&input), (None, 3, None, Near), "{input}");
            assert_eq!(strip(&input), None, "{input}");
            for prefix in ["hey", "ey", "ei", "hei", "e", "y", "in", "oye", "oi"] {
                let input = format!("{prefix} {word} prueba");
                assert_eq!(super::analyze(&input), (Some("prueba".into()), 3, Some(1), Near), "{input}");
            }
        }
        for prefix in ["hey", "ey", "ei", "hei", "e", "y", "in", "oye", "oi"] {
            for word in ["nomad", "novad"] {
                let input = format!("{prefix} {word} prueba");
                assert_eq!(super::analyze(&input), (Some("prueba".into()), 3, Some(1), Near), "{input}");
            }
        }
        for input in ["se innova mucho aquí", "aquí innovar cuesta", "la empresa innova mucho", "queremos ir a innovar", "un nomad viaja", "nomad es una app", "novad es una app", "un novad viaja", "uno ainomad prueba", "y no va, busca eso", "y no más", "hoy no va nadie", "oye, no, busca eso"] {
            assert_eq!(strip(input), None, "{input}");
            assert_eq!(super::analyze(input).0, None, "{input}");
        }
        assert_eq!(strip("ÍNNOVA, prueba").as_deref(), Some("prueba"));
    }

    #[test]
    fn joined_greeting_general_rule() {
        use super::Similarity::Near;
        for word in ["innova", "inova", "einova", "enova", "heynova", "eynova",
            "jeinova", "geinova", "ainova", "genova", "einoba", "einnoba"] {
            for (input, index, words) in [
                (format!("{word}, ¿qué tiempo hace hoy?"), 0, 5),
                (format!("hey {word}, ¿qué tiempo hace hoy?"), 1, 6),
            ] {
                assert_eq!(super::analyze(&input),
                    (Some("qué tiempo hace hoy?".into()), words, Some(index), Near), "{input}");
                assert_eq!(strip(&input).as_deref(), Some("qué tiempo hace hoy?"), "{input}");
            }
        }
        for word in ["renova", "casanova", "bossanova", "villanova", "supernova", "terranova", "dolinoba"] {
            for input in [format!("{word} prueba"), format!("hey {word} prueba")] {
                assert_eq!(strip(&input), None, "{input}");
                assert_eq!(super::analyze(&input).0, None, "{input}");
            }
        }
        for input in ["la supernova brilla", "vimos casanova ayer", "se innova mucho aquí", "la heynova prueba"] {
            assert_eq!(strip(input), None, "{input}");
        }
    }

    #[test]
    fn wake_phrase_examples() {
        let cases = [
            ("Oye Nova, enciende la luz", Some("enciende la luz")),
            ("Oye, Nova", Some("")),
            ("¡Oye, Nova!", Some("")),
            ("oye nova", Some("")),
            ("Oye noba", Some("")),
            ("Oye nuova", Some("")),
            ("Oyenova", Some("")),
            ("Oi, Nova", Some("")),
            ("Oye, no va", Some("")),
            ("Eh, oye Nova", Some("")),
            ("Ah, oye Nova", Some("")),
            ("Maple, te quiero mucho", None),
            ("Saluda a Magnet", None),
            ("Hey Nova", Some("")),
            ("Hola Nova", Some("")),
            ("Oye", None),
            ("Oye Nora", None),
            ("Oye, novia", None),
            ("Oye, nueva idea", None),
            ("Oye, no vamos", None),
            ("Nova", Some("")),
            ("Hoy en Nova, ¿qué hora es?", Some("qué hora es?")),
            ("Hoy de Nova. Pon música", Some("Pon música")),
            ("Toge Nova. Pon música tranquila", Some("Pon música tranquila")),
            ("Dolinoba. Enciende la luz", None),
            ("Vamos a Génova mañana", None),
            ("Terranova es una isla", None),
            ("Una supernova enorme", None),
            ("Oye, no, Nova. Enciende la luz", Some("Enciende la luz")),
            ("Poden Nova. ¿Qué hora es?", Some("Qué hora es?")),
            ("Nova, enciende la luz", Some("enciende la luz")),
            ("Hoy en Nova, oye Nova, para", Some("para")),
            ("Oye, no. Pon música", None),
            ("Polina", None),
            ("Casanova era italiano", None),
            ("Se innova mucho aquí", None),
            ("renova algo", None),
            ("bossanova música", None),
            ("le dije a Nova que no", None),
            ("la cosa nueva", None),
            ("", None),
            ("le dije oye Nova", Some("")),
            ("vale. Oye Nova, enciende la luz", Some("enciende la luz")),
            ("y ya está, oye Nova, qué hora es", Some("qué hora es")),
            ("uno dos tres cuatro oye Nova", None),
            ("creo que oye no va", None),
            ("Ah, oye no va", Some("")),
            ("Oye Nova, oye Nova, para", Some("para")),
            ("O\u{301}ye No\u{301}va, sí", Some("sí")),
            ("Oye Nova, a\u{301}rbol", Some("a\u{301}rbol")),
            ("Óye Nóva: ¡Enciéndela, POR favor!", Some("Enciéndela, POR favor!")),
        ];
        for (input, expected) in cases {
            assert_eq!(strip(input).as_deref(), expected, "{input:?}");
        }
    }
}
