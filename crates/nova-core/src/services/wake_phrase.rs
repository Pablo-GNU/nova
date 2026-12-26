const NOVA_SUFFIX_EXCLUSIONS: &[&str] = &["casanova", "innova", "renova", "bossanova"];

/// Remove a recognized wake phrase and up to three preceding words.
pub fn strip(text: &str) -> Option<String> {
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
            "nova" | "noba" | "nuova" => Some(index + 2),
            "no" if (index == 0 || (index == 1
                && matches!(normalized[0].as_str(), "eh" | "ah")))
                && normalized.get(index + 2).is_some_and(|word| word == "va") => {
                    Some(index + 3)
                },
            _ => None,
        }
    };
    let mut end = (0..=3).find_map(phrase_end).or_else(|| {
        normalized.iter().take(3).position(|word| {
            !NOVA_SUFFIX_EXCLUSIONS.contains(&word.as_str())
                && ["nova", "noba", "nuova"].iter().any(|suffix| word.ends_with(suffix))
        }).map(|index| index + 1)
    })?;
    while end <= 3 {
        match phrase_end(end) {
            Some(next) => end = next,
            None => break,
        }
    }
    Some(text[words[end - 1].1..]
        .trim_start_matches(|ch: char| !ch.is_alphanumeric()).to_owned())
}

#[cfg(test)]
mod tests {
    use super::strip;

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
            ("Dolinoba. Enciende la luz", Some("Enciende la luz")),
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
