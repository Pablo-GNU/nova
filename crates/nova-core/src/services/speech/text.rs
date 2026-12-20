fn symbol(c: char) -> bool {
    matches!(c as u32, 0x00a9 | 0x00ae | 0x203c | 0x2049 | 0x2122 | 0x2139 | 0x2190..=0x21ff | 0x2300..=0x23ff | 0x2500..=0x27ff | 0x2934..=0x2935 | 0x2b00..=0x2bff | 0x3030 | 0x303d | 0x3297 | 0x3299 | 0x1f000..=0x1faff | 0xfe0e..=0xfe0f | 0x200d | 0x20e3)
}

fn email_token(token: &str) -> Option<String> {
    let trailing = token.trim_end_matches(['.', ',', ';', ':', '!', '?']);
    let suffix = &token[trailing.len()..];
    let address = trailing.trim_matches(['*', '_', '~', '`']);
    let (local, domain) = address.split_once('@')?;
    if local.is_empty() || local.starts_with('.') || local.ends_with('.') || local.contains("..")
        || !local.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '%' | '+' | '-')) { return None; }
    let labels: Vec<_> = domain.split('.').collect();
    if labels.len() < 2 || labels.last()?.len() < 2 || !labels.last()?.chars().all(|c| c.is_ascii_alphabetic())
        || labels.iter().any(|label| label.is_empty() || label.starts_with('-') || label.ends_with('-') || !label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')) { return None; }
    Some(format!("{address}{suffix}"))
}

fn inline(input: &str, lang: &str) -> String {
    let mut out = String::new();
    let mut rest = input;
    while !rest.is_empty() {
        if rest.starts_with("![") || rest.starts_with('[') {
            let start = if rest.starts_with("![") { 2 } else { 1 };
            if let Some(end) = rest[start..].find("](") {
                let end = start + end;
                if let Some(close) = rest[end + 2..].find(')') {
                    out.push_str(&inline(&rest[start..end], lang));
                    rest = &rest[end + 2 + close + 1..];
                    continue;
                }
            }
        }
        if rest.starts_with("https://") || rest.starts_with("http://") {
            let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
            let url = &rest[..end];
            let trimmed = url.trim_end_matches(&['.', ',', ';', ':', '!', '?'][..]);
            out.push_str(if lang == "es" { "el enlace" } else { "the link" });
            out.push_str(&url[trimmed.len()..]);
            rest = &rest[end..];
            continue;
        }
        let offset = input.len() - rest.len();
        let token_start = offset == 0 || input[..offset].chars().next_back().is_some_and(char::is_whitespace);
        if token_start {
            let token_end = rest.find(char::is_whitespace).unwrap_or(rest.len());
            let token = &rest[..token_end];
            if let Some(email) = email_token(token) {
                out.push_str(&email);
                rest = &rest[token_end..];
                continue;
            }
        }
        let c = rest.chars().next().unwrap();
        rest = &rest[c.len_utf8()..];
        if (c.is_ascii_digit() || c == '#' || c == '*') && (rest.starts_with('\u{20e3}') || rest.starts_with("\u{fe0f}\u{20e3}")) {
            rest = rest.trim_start_matches('\u{fe0f}').trim_start_matches('\u{20e3}');
            continue;
        }
        if symbol(c) { continue; }
        if !c.is_alphanumeric() && !c.is_whitespace() && !matches!(c, '.' | ',' | ';' | ':' | '!' | '?' | '¡' | '¿' | '…' | '\'' | '’' | '-' | '€' | '$' | '%' | '°') { continue; }
        if c == '.' && rest.starts_with("..") {
            out.push('…');
            rest = rest.trim_start_matches('.');
        } else if (c == '!' || c == '?') && out.ends_with(c) {
            continue;
        } else {
            out.push(c);
        }
    }
    let mut cleaned = String::new();
    for c in out.split_whitespace().collect::<Vec<_>>().join(" ").chars() {
        if matches!(c, '.' | ',' | ';' | ':' | '!' | '?') {
            while cleaned.ends_with(' ') { cleaned.pop(); }
            if cleaned.is_empty() { continue; }
            if cleaned.ends_with(c) && c != '.' { continue; }
            if cleaned.ends_with([',', ';', ':']) { cleaned.pop(); }
        }
        cleaned.push(c);
    }
    cleaned.trim().to_owned()
}

fn sentence(s: &mut String) {
    if !s.is_empty() && !s.ends_with(['.', '!', '?', '…', ':', ';']) { s.push('.'); }
}

pub fn normalize(text: &str, lang: &str) -> String {
    let mut parts = Vec::new();
    let mut fence = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with("```") || line.starts_with("~~~") {
            if !fence { parts.push(if lang == "es" { "Te dejo el código en el chat." } else { "The code is in the chat." }.to_owned()); }
            fence = !fence;
            continue;
        }
        if fence || line.is_empty() { continue; }
        let rule = line.replace(' ', "");
        if rule.len() >= 3 && (rule.chars().all(|c| c == '-') || rule.chars().all(|c| c == '*') || rule.chars().all(|c| c == '_')) { continue; }
        if line.contains('|') {
            let cells: Vec<_> = line.trim_matches('|').split('|').map(str::trim).collect();
            if cells.iter().all(|c| !c.is_empty() && c.chars().all(|x| matches!(x, '-' | ':' | ' '))) { continue; }
            let mut row = cells.iter().map(|c| inline(c, lang)).filter(|c| !c.is_empty()).collect::<Vec<_>>().join(", ");
            sentence(&mut row);
            if !row.is_empty() { parts.push(row); }
            continue;
        }
        let mut content = line;
        while content.starts_with('>') || content.starts_with('#') { content = content[1..].trim_start(); }
        let mut list = false;
        if content.starts_with("- ") || content.starts_with("* ") || content.starts_with("+ ") { content = &content[2..]; list = true; }
        else {
            let digits = content.bytes().take_while(u8::is_ascii_digit).count();
            if digits > 0 && content[digits..].starts_with(". ") { content = &content[digits + 2..]; list = true; }
        }
        let mut value = inline(content, lang);
        if list { sentence(&mut value); }
        if !value.is_empty() { parts.push(value); }
    }
    for i in 0..parts.len().saturating_sub(1) { sentence(&mut parts[i]); }
    let result = parts.join(" ");
    if result.chars().any(char::is_alphanumeric) { result } else { String::new() }
}

#[cfg(test)]
mod tests {
    use super::normalize;

    #[test]
    fn punctuation_around_removed_emoji() {
        for (input, expected) in [("Listo 🟢!", "Listo!"), ("🟢 ¡Hecho!", "¡Hecho!"), ("Bien ✅, sigue", "Bien, sigue"), ("Bien, 🟢, sigue", "Bien, sigue"), ("🟢, Hecho", "Hecho"), ("Bien, 🟢!", "Bien!")] {
            assert_eq!(normalize(input, "es"), expected, "{input}");
        }
    }

    #[test]
    fn emails_are_strict_and_markdown_is_removed() {
        for (input, expected) in [
            ("Escribe **user_name@example.com**.", "Escribe user_name@example.com."),
            ("`user_name@example.com` 🟢", "user_name@example.com"),
            ("Escribe user🟢@example.com.", "Escribe userexample.com."),
            ("Escribe user@example.com🟢.", "Escribe userexample.com."),
            ("Email user_name@example.com please.", "Email user_name@example.com please."),
        ] { assert_eq!(normalize(input, "es"), expected, "{input}"); }
    }

    #[test]
    fn pictographs_removed_and_common_characters_preserved() {
        for input in ["🇪🇸", "1️⃣", "👨‍👩‍👧", "👍🏽", "☀", "✿", "⬅", "⯿", "🀄", "🫠", "←", "⇿", "─", "■"] {
            assert_eq!(normalize(&format!("áÉñ 42 {input} € $ % °"), "es"), "áÉñ 42 € $ % °", "{input}");
        }
    }

    #[test]
    fn examples_and_markdown() {
        for (input, lang, expected) in [
            ("¡Eso es perfecto!", "es", "¡Eso es perfecto!"),
            ("¿Te parece bien?", "es", "¿Te parece bien?"),
            ("¡Eso es perfecto! ¿Te parece bien?", "es", "¡Eso es perfecto! ¿Te parece bien?"),
            ("Todo correcto 🟢 y listo.", "es", "Todo correcto y listo."),
            ("**Nota:** usa `cargo` y mira [la guía](https://x.y).", "es", "Nota: usa cargo y mira la guía."),
            ("- uno\n- dos!\n1. tres", "es", "uno. dos! tres."),
            ("| nombre | valor |\n| --- | --- |\n| uno | dos |", "es", "nombre, valor. uno, dos."),
            ("Antes\n```rust\nlet x = 1;\n```\nDespués", "es", "Antes. Te dejo el código en el chat. Después"),
            ("See https://x.y and ![diagram](https://x.y).", "en", "See the link and diagram."),
            ("```\nx\n```", "en", "The code is in the chat."),
            ("🟢 ✅ ⚠️ 1️⃣ #️⃣", "es", ""),
            ("Email user_name@example.com please.", "en", "Email user_name@example.com please."),
            ("Hello!!! Really??? ...", "en", "Hello! Really? …"),
        ] { assert_eq!(normalize(input, lang), expected, "{input}"); }
    }
}
