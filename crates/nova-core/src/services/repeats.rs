use std::collections::BTreeSet;
use crate::storage::{self, Store};
use rusqlite::params;

pub const MARK: &str = "\n\n[Nota interna de Nova] ";

pub fn without_hint(text: &str) -> &str {
    const LABEL: &str = "[Nota interna de Nova]";
    let complete = text.rfind(LABEL);
    let tail = text.strip_suffix('…').unwrap_or(text);
    let partial = tail.rfind('[').filter(|&i| {
        let prefix = &tail[i..];
        prefix.len() >= 6 && prefix.len() < LABEL.len() && LABEL.starts_with(prefix)
    });
    complete.into_iter().chain(partial).max().map_or(text, |i| text[..i].trim_end())
}

const DAY: i64 = 86_400;
const STOP: &[&str] = &["hey", "nova", "de", "la", "el", "los", "las", "un", "una", "que", "y", "a", "en", "por", "para", "con", "mi", "me", "te", "se", "lo", "al", "del", "es", "favor", "gracias", "hola", "puedes", "podrias", "quiero", "dime", "hazme", "hacerme", "haz", "hacer", "porfavor"];

pub fn significant_words(text: &str) -> BTreeSet<String> {
    if text.chars().count() > 2000 { return BTreeSet::new(); }
    let normalized: String = text.to_lowercase().chars().map(|c| match c {
        'á' => 'a', 'é' => 'e', 'í' => 'i', 'ó' => 'o', 'ú' | 'ü' => 'u', 'ñ' => 'n',
        c if c.is_alphanumeric() => c, _ => ' ',
    }).collect();
    let mut result = BTreeSet::new();
    for word in normalized.split_whitespace() {
        if word.chars().count() < 3 || word.chars().all(char::is_numeric) || STOP.contains(&word) { continue; }
        let mut word = word.to_string();
        if let Some(stem) = word.strip_suffix("es") {
            if stem.chars().last().is_some_and(|c| c.is_alphabetic() && !"aeiou".contains(c)) {
                word = stem.to_string();
            } else if word.chars().count() >= 5 { word.pop(); }
        } else if word.ends_with('s') && word.chars().count() >= 5 { word.pop(); }
        result.insert(word);
        if result.len() == 40 { break; }
    }
    result
}

fn similar(a: &BTreeSet<String>, b: &BTreeSet<String>) -> bool {
    a.intersection(b).count() * 5 >= a.union(b).count() * 3
}

pub fn record(store: &Store, text: &str, now: i64) -> Result<Option<u32>, storage::Error> {
    let words = significant_words(text);
    if words.len() < 4 { return Ok(None); }
    store.transaction(|store| {
        store.conn.execute("DELETE FROM repeated_requests WHERE created_at < ?1", [now.saturating_sub(90 * DAY)])?;
        let rows: Vec<(String, i64, Option<i64>)> = store.conn.prepare(
            "SELECT words_json, created_at, offered_at FROM repeated_requests WHERE actor = 'owner' AND created_at <= ?1 ORDER BY created_at DESC, id DESC"
        )?.query_map([now], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?.collect::<rusqlite::Result<_>>()?;
        let mut count = 1u32;
        let mut recent = false;
        let mut offered = false;
        for (json, created, offer) in rows {
            let existing: BTreeSet<String> = serde_json::from_str(&json).map_err(|_| storage::Error::Corrupt("invalid repeated request words".into()))?;
            if similar(&words, &existing) {
                if created > now.saturating_sub(600) { recent = true; }
                if created >= now.saturating_sub(30 * DAY) { count += 1; }
                if offer.is_some_and(|at| at >= now.saturating_sub(90 * DAY) && at <= now) { offered = true; }
            }
        }
        if recent { return Ok(None); }
        let offer = count >= 3 && !offered;
        let json = serde_json::to_string(&words).map_err(|_| storage::Error::InvalidState("cannot serialize repeated request words".into()))?;
        store.conn.execute("INSERT INTO repeated_requests (actor, words_json, created_at, offered_at) VALUES ('owner', ?1, ?2, ?3)", params![json, now, offer.then_some(now)])?;
        store.conn.execute("DELETE FROM repeated_requests WHERE id NOT IN (SELECT id FROM repeated_requests ORDER BY created_at DESC, id DESC LIMIT 500)", [])?;
        Ok(offer.then_some(count))
    })
}

pub fn withdraw_offer(store: &Store, now: i64) -> Result<(), storage::Error> {
    store.conn.execute("UPDATE repeated_requests SET offered_at = NULL WHERE actor = 'owner' AND created_at = ?1 AND offered_at = ?1", [now])?;
    Ok(())
}

pub fn time_note(now: chrono::DateTime<chrono::Utc>, zone: chrono_tz::Tz) -> String {
    use chrono::Datelike;
    let local = now.with_timezone(&zone);
    let weekdays = ["lunes", "martes", "miércoles", "jueves", "viernes", "sábado", "domingo"];
    format!("Ahora: {} {} ({}).", weekdays[local.weekday().num_days_from_monday() as usize], local.format("%d/%m/%Y %H:%M"), zone.name())
}

pub fn hint(count: u32) -> String {
    format!("The user has asked for something like this {count} times in the last 30 days. Do the task first. Then, only if it takes several steps or follows a fixed way of doing it, offer in one short sentence to learn it as a skill; otherwise say nothing about this.")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::Store;
    const A: &str = "Hazme el resumen semanal de las tareas del equipo";
    const B: &str = "puedes hacerme un resumen semanal de tareas del equipo, por favor";
    const DAY: i64 = 86400;

    #[test]
    fn normalization_and_privacy() {
        assert_eq!(significant_words(A), significant_words(B));
        assert_ne!(significant_words(A), significant_words("prepara informe mensual ventas clientes"));
        assert_eq!(significant_words("HEY NOVA áéíóú ü ñ 123"), ["aeiou".to_string()].into_iter().collect());
        assert!(significant_words(&"x".repeat(2001)).is_empty());
        assert!(significant_words(&format!("{}", (0..60).map(|i| format!("palabra{i} ")).collect::<String>())).len() <= 40);
        let store = Store::open_in_memory().unwrap();
        assert_eq!(record(&store, "hola", 100).unwrap(), None);
        assert_eq!(record(&store, A, 100).unwrap(), None);
        let (actor, json): (String, String) = store.conn.query_row("SELECT actor, words_json FROM repeated_requests", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!(actor, "owner");
        assert_eq!(serde_json::from_str::<std::collections::BTreeSet<String>>(&json).unwrap(), significant_words(A));
        assert!(!json.contains(A));
    }

    #[test]
    fn cooldown_and_offer_boundaries() {
        let s = Store::open_in_memory().unwrap();
        let start = 100 * DAY;
        assert_eq!(record(&s, A, start).unwrap(), None);
        assert_eq!(record(&s, B, start + 599).unwrap(), None);
        assert_eq!(record(&s, B, start + 600).unwrap(), None);
        assert_eq!(record(&s, A, start + 1200).unwrap(), Some(3));
        assert_eq!(record(&s, A, start + 1800).unwrap(), None);
        assert_eq!(record(&s, A, start + 600 + 90 * DAY).unwrap(), None);
        assert_eq!(record(&s, A, start + 1200 + 90 * DAY).unwrap(), None);
        assert_eq!(record(&s, A, start + 1201 + 90 * DAY).unwrap(), None); // ten-minute deduplication
        assert_eq!(record(&s, A, start + 1800 + 90 * DAY).unwrap(), Some(3));
    }

    #[test]
    fn windows_and_cap() {
        let s = Store::open_in_memory().unwrap();
        let t = 200 * DAY;
        record(&s, A, t - 30 * DAY).unwrap();
        record(&s, A, t - 600).unwrap();
        assert_eq!(record(&s, A, t).unwrap(), Some(3));
        let s = Store::open_in_memory().unwrap();
        record(&s, A, t - 30 * DAY - 1).unwrap();
        record(&s, A, t - 600).unwrap();
        assert_eq!(record(&s, A, t).unwrap(), None);
        let s = Store::open_in_memory().unwrap();
        record(&s, "organiza calendario eventos familiares", t - 90 * DAY - 1).unwrap();
        record(&s, A, t - 90 * DAY).unwrap();
        record(&s, "prepara informe mensual ventas clientes", t).unwrap();
        let count: i64 = s.conn.query_row("SELECT count(*) FROM repeated_requests", [], |r| r.get(0)).unwrap();
        assert_eq!(count, 2);
        for i in 0..501 {
            record(&s, &format!("informe mensual ventas cliente{i}"), t + i * 600).unwrap();
        }
        let count: i64 = s.conn.query_row("SELECT count(*) FROM repeated_requests", [], |r| r.get(0)).unwrap();
        assert_eq!(count, 500);
    }

    #[test]
    fn without_hint_uses_last_marker() {
        assert_eq!(without_hint("hola"), "hola");
        assert_eq!(without_hint("a\n\n[Nota interna de Nova] b\n\n[Nota interna de Nova] c"), "a\n\n[Nota interna de Nova] b");
    }

    #[test]
    fn time_note_formats_owner_zone() {
        use chrono::TimeZone;
        let instant = chrono::Utc.with_ymd_and_hms(2026, 12, 31, 12, 18, 0).unwrap();
        assert_eq!(time_note(instant, chrono_tz::Europe::Madrid), "Ahora: jueves 31/12/2026 13:18 (Europe/Madrid).");
        assert_eq!(time_note(instant, chrono_tz::America::Mexico_City), "Ahora: jueves 31/12/2026 06:18 (America/Mexico_City).");
    }

    #[test]
    fn hint_text() {
        assert_eq!(hint(3), "The user has asked for something like this 3 times in the last 30 days. Do the task first. Then, only if it takes several steps or follows a fixed way of doing it, offer in one short sentence to learn it as a skill; otherwise say nothing about this.");
    }
}
