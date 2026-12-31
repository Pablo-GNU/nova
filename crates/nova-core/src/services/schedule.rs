use chrono::{DateTime, Duration, Utc};
use chrono_tz::Tz;
use croner::Cron;

/// Default startup catch-up window.
pub const DEFAULT_HORIZON: Duration = Duration::hours(12);

/// A validated five-field cron expression interpreted in the installation time zone.
#[derive(Debug, Clone)]
pub struct Schedule {
    expr: String,
    cron: Cron,
}

impl Schedule {
    pub fn new(expr: impl Into<String>) -> Result<Self, String> {
        let expr = expr.into();
        if expr.split_whitespace().count() != 5 {
            return Err("Expresión cron no válida: se requieren cinco campos".into());
        }
        let cron = expr.parse::<Cron>()
            .map_err(|error| format!("Expresión cron no válida: {error}"))?;
        Ok(Self { expr, cron })
    }

    /// Fixed-time jobs in the spring gap run at the first valid local time;
    /// fixed-time jobs in the autumn overlap run at the earlier occurrence.
    /// Interval jobs follow the actual clock, including both sides of an overlap.
    pub fn next_after(&self, after: DateTime<Utc>) -> Option<DateTime<Utc>> {
        self.next_after_in(after, crate::services::time_zone::current())
    }

    pub fn next_after_in(&self, after: DateTime<Utc>, tz: Tz) -> Option<DateTime<Utc>> {
        self.cron.find_next_occurrence(&after.with_timezone(&tz), false)
            .ok().map(|time| time.with_timezone(&Utc))
    }

    /// Returns at most the latest occurrence in (last_run, now] and the horizon.
    pub fn missed_since(&self, last_run: DateTime<Utc>, now: DateTime<Utc>, horizon: Duration) -> Option<DateTime<Utc>> {
        self.missed_since_in(last_run, now, horizon, crate::services::time_zone::current())
    }

    pub fn missed_since_in(&self, last_run: DateTime<Utc>, now: DateTime<Utc>, horizon: Duration, tz: Tz) -> Option<DateTime<Utc>> {
        if horizon < Duration::zero() || last_run >= now { return None; }
        let due = self.cron.find_previous_occurrence(&now.with_timezone(&tz), true)
            .ok()?.with_timezone(&Utc);
        (due > last_run && due <= now && now.signed_duration_since(due) <= horizon).then_some(due)
    }

    /// Human-readable approval wording, retaining the exact expression.
    pub fn approval_description(&self) -> String {
        let f: Vec<_> = self.expr.split_whitespace().collect();
        let daily = f[2] == "*" && f[3] == "*" && f[4] == "*";
        let words = if daily && f[1] == "*" && f[0] == "*" {
            Some("cada minuto".to_owned())
        } else if daily && f[0] == "0" && f[1] == "*" {
            Some("cada hora".into())
        } else if daily && f[1] == "*" {
            f[0].strip_prefix("*/").and_then(|n| n.parse::<u8>().ok()).filter(|n| *n > 0 && 60 % n == 0).map(|n| format!("cada {n} minutos"))
        } else if daily && f[0] == "0" {
            f[1].strip_prefix("*/").and_then(|n| n.parse::<u8>().ok()).filter(|n| *n > 0 && 24 % n == 0).map(|n| format!("cada {n} horas"))
        } else if f[2] == "*" && f[3] == "*" && f[4].contains(',') {
            let day = |s: &str| match s.to_ascii_uppercase().as_str() { "0" | "7" | "SUN" => Some("domingo"), "1" | "MON" => Some("lunes"), "2" | "TUE" => Some("martes"), "3" | "WED" => Some("miércoles"), "4" | "THU" => Some("jueves"), "5" | "FRI" => Some("viernes"), "6" | "SAT" => Some("sábado"), _ => None };
            match (f[0].parse::<u8>(), f[1].parse::<u8>(), f[4].split(',').map(day).collect::<Option<Vec<_>>>()) {
                (Ok(m), Ok(h), Some(days)) => Some(format!("los {} a las {h:02}:{m:02}", days.join(", "))), _ => None
            }
        } else if f[3] == "*" && f[4] == "*" && f[2] != "*" {
            match (f[0].parse::<u8>(), f[1].parse::<u8>(), f[2].parse::<u8>()) {
                (Ok(m), Ok(h), Ok(d)) => Some(format!("el día {d} de cada mes a las {h:02}:{m:02}")), _ => None
            }
        } else { None };
        let words = words.unwrap_or_else(|| {
            let old = self.describe_es();
            if old.starts_with("cron: ") { format!("según el horario {}", self.expr) } else { old }
        });
        format!("{words} ({})", self.expr)
    }

    pub fn describe_es(&self) -> String {
        let fields: Vec<_> = self.expr.split_whitespace().collect();
        if fields[2] == "*" && fields[3] == "*" {
            if let (Ok(minute), Ok(hour)) = (fields[0].parse::<u8>(), fields[1].parse::<u8>()) {
                let day = fields[4].to_ascii_uppercase();
                let prefix = match day.as_str() {
                    "*" => Some("todos los días"),
                    "1-5" | "MON-FRI" => Some("de lunes a viernes"),
                    "0" | "7" | "SUN" => Some("los domingos"),
                    "1" | "MON" => Some("los lunes"),
                    "2" | "TUE" => Some("los martes"),
                    "3" | "WED" => Some("los miércoles"),
                    "4" | "THU" => Some("los jueves"),
                    "5" | "FRI" => Some("los viernes"),
                    "6" | "SAT" => Some("los sábados"),
                    _ => None,
                };
                if let Some(prefix) = prefix { return format!("{prefix} a las {hour:02}:{minute:02}"); }
            }
        }
        format!("cron: {}", self.expr)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn utc(y: i32, m: u32, d: u32, h: u32, min: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(y, m, d, h, min, 0).unwrap()
    }

    #[test]
    fn validation() {
        assert!(Schedule::new("0 7 * * *").is_ok());
        for expr in ["bad", "60 7 * * *", "0 7 * * * *"] {
            assert!(Schedule::new(expr).err().unwrap().starts_with("Expresión cron no válida:"));
        }
    }

    #[test]
    fn explicit_time_zones() {
        let s = Schedule::new("30 7 * * *").unwrap();
        let start = utc(2027, 1, 1, 0, 0);
        let end = utc(2027, 1, 1, 14, 0);
        for (tz, expected) in [(chrono_tz::America::Mexico_City, utc(2027, 1, 1, 13, 30)), (chrono_tz::Europe::Madrid, utc(2027, 1, 1, 6, 30))] {
            assert_eq!(s.next_after_in(start, tz), Some(expected));
            assert_eq!(s.missed_since_in(start, end, Duration::hours(14), tz), Some(expected));
        }
    }

    #[test]
    fn normal_day() {
        assert_eq!(Schedule::new("0 7 * * *").unwrap().next_after(utc(2027, 1, 1, 0, 0)), Some(utc(2027, 1, 1, 6, 0)));
    }

    #[test]
    fn daylight_transitions() {
        let s = Schedule::new("0 7 * * *").unwrap();
        for (start, expected, next) in [
            (utc(2027, 3, 27, 6, 0), utc(2027, 3, 28, 5, 0), utc(2027, 3, 29, 5, 0)),
            (utc(2027, 10, 30, 5, 0), utc(2027, 10, 31, 6, 0), utc(2027, 11, 1, 6, 0)),
        ] {
            assert_eq!(s.next_after(start), Some(expected));
            assert_eq!(s.next_after(expected), Some(next));
        }
    }

    #[test]
    fn skipped_hour() {
        let s = Schedule::new("30 2 * * *").unwrap();
        assert_eq!(s.next_after(utc(2027, 3, 27, 1, 30)), Some(utc(2027, 3, 28, 1, 0)));
        assert_eq!(s.next_after(utc(2027, 3, 28, 1, 0)), Some(utc(2027, 3, 29, 0, 30)));
    }

    #[test]
    fn missed_run() {
        let s = Schedule::new("0 * * * *").unwrap();
        let now = utc(2027, 1, 2, 12, 30);
        assert_eq!(s.missed_since(utc(2027, 1, 1, 0, 0), now, Duration::hours(12)), Some(utc(2027, 1, 2, 12, 0)));
        assert_eq!(s.missed_since(utc(2027, 1, 2, 12, 0), now, Duration::hours(12)), None);
        assert_eq!(s.missed_since(utc(2027, 1, 1, 0, 0), now, Duration::minutes(29)), None);
    }

    #[test]
    fn missed_run_dst_gap_and_overlap() {
        let s = Schedule::new("30 2 * * *").unwrap();
        assert_eq!(s.missed_since(utc(2027, 3, 27, 1, 30), utc(2027, 3, 28, 1, 10), DEFAULT_HORIZON), Some(utc(2027, 3, 28, 1, 0)));
        assert_eq!(s.next_after(utc(2027, 10, 30, 0, 30)), Some(utc(2027, 10, 31, 0, 30)));
        assert_eq!(s.next_after(utc(2027, 10, 31, 0, 30)), Some(utc(2027, 11, 1, 1, 30)));
        assert_eq!(s.missed_since(utc(2027, 10, 30, 0, 30), utc(2027, 10, 31, 2, 0), DEFAULT_HORIZON), Some(utc(2027, 10, 31, 0, 30)));
    }

    #[test]
    fn cron_approval_wording_table() {
        for (cron, words) in [("*/7 * * * *", "según el horario */7 * * * *"), ("0 */5 * * *", "según el horario 0 */5 * * *"), ("*/30 * * * *", "cada 30 minutos"), ("0 * * * *", "cada hora"), ("0 */2 * * *", "cada 2 horas"), ("15 7 * * *", "todos los días a las 07:15"), ("0 7 * * 1-5", "de lunes a viernes a las 07:00"), ("0 7 * * 1,3", "los lunes, miércoles a las 07:00"), ("0 7 12 * *", "el día 12 de cada mes a las 07:00"), ("0 7 12 2 *", "según el horario 0 7 12 2 *")] {
            assert_eq!(Schedule::new(cron).unwrap().approval_description(), format!("{words} ({cron})"));
        }
    }

    #[test]
    fn descriptions() {
        for (expr, expected) in [("0 7 * * *", "todos los días a las 07:00"), ("0 7 * * 1-5", "de lunes a viernes a las 07:00"), ("0 7 * * 1", "los lunes a las 07:00"), ("*/5 * * * *", "cron: */5 * * * *")] {
            assert_eq!(Schedule::new(expr).unwrap().describe_es(), expected);
        }
    }
}
