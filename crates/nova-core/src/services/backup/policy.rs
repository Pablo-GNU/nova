use super::archive::{BackupInfo, Kind};
use chrono::{DateTime, Duration, Timelike};
use chrono_tz::Europe::Madrid;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

fn local(timestamp: i64) -> Option<DateTime<chrono_tz::Tz>> {
    DateTime::from_timestamp(timestamp, 0).map(|date| date.with_timezone(&Madrid))
}

/// Automatic archives to delete, retaining one per recent Madrid calendar day.
pub(crate) fn to_delete(all: &[BackupInfo], now: i64) -> Vec<String> {
    let Some(today) = local(now).map(|date| date.date_naive()) else { return vec![] };
    let newest = all.iter().filter(|item| item.kind == Kind::Automatic)
        .max_by(|a, b| a.created_at.cmp(&b.created_at).then_with(|| b.file.cmp(&a.file)));
    let mut by_day: BTreeMap<_, &BackupInfo> = BTreeMap::new();
    for item in all.iter().filter(|item| item.kind == Kind::Automatic && item.created_at <= now) {
        let Some(date) = local(item.created_at).map(|date| date.date_naive()) else { continue };
        if today.signed_duration_since(date) <= Duration::days(6) {
            by_day.entry(date).and_modify(|previous| {
                if item.created_at > previous.created_at || (item.created_at == previous.created_at && item.file < previous.file) { *previous = item; }
            }).or_insert(item);
        }
    }
    let mut result = Vec::new();
    for item in all.iter().filter(|item| item.kind == Kind::Automatic && item.created_at <= now) {
        let Some(date) = local(item.created_at).map(|date| date.date_naive()) else { continue };
        if newest.is_some_and(|newest| std::ptr::eq(newest, item)) || by_day.get(&date).is_some_and(|kept| std::ptr::eq(*kept, item)) { continue; }
        result.push(item.file.clone());
    }
    result.sort();
    result
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub(crate) struct Attempts {
    pub day: String,
    pub failures: u32,
    pub last_failure: Option<i64>,
    pub done: bool,
}

/// Whether the daily copy must run now.
pub(crate) fn due(attempts: &Attempts, now: i64) -> bool {
    let Some(local) = local(now) else { return false };
    if local.hour() < 4 { return false; }
    if attempts.day != local.format("%Y-%m-%d").to_string() { return true; }
    !attempts.done && attempts.failures < 3
        && attempts.last_failure.is_none_or(|last| i128::from(now) - i128::from(last) >= 3600)
}

/// New state after an automatic copy finished.
pub(crate) fn after(attempts: &Attempts, now: i64, ok: bool) -> Attempts {
    let Some(local) = local(now) else { return attempts.clone() };
    let day = local.format("%Y-%m-%d").to_string();
    if ok {
        Attempts { day, failures: 0, last_failure: None, done: true }
    } else {
        let failures = if attempts.day == day { attempts.failures } else { 0 };
        Attempts { day, failures: failures.saturating_add(1), last_failure: Some(now), done: false }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Duration, TimeZone};
    use chrono_tz::Europe::Madrid;

    fn time(y: i32, m: u32, d: u32, h: u32, min: u32) -> i64 {
        Madrid.with_ymd_and_hms(y, m, d, h, min, 0).single().unwrap().timestamp()
    }
    fn archive(file: &str, created_at: i64, kind: Kind) -> BackupInfo {
        BackupInfo { file: file.into(), bytes: 0, created_at, kind }
    }
    #[test]
    fn retention_ten_days_and_manual() {
        let now = time(2025, 5, 10, 12, 0);
        let mut all = Vec::new();
        for d in 1..=10 {
            all.push(archive(&format!("a-{d:02}"), time(2025, 5, d, 8, 0), Kind::Automatic));
            all.push(archive(&format!("b-{d:02}"), time(2025, 5, d, 9, 0), Kind::Automatic));
            all.push(archive(&format!("manual-{d:02}"), time(2025, 5, d, 7, 0), Kind::Manual));
        }
        let expected: Vec<_> = (1..=10).map(|d| format!("a-{d:02}")).chain((1..=3).map(|d| format!("b-{d:02}"))).collect();
        assert_eq!(to_delete(&all, now), expected);
    }
    #[test]
    fn retention_single_old_future_and_empty() {
        let now = time(2025, 5, 10, 12, 0);
        assert!(to_delete(&[], now).is_empty());
        let old = archive("old", time(2025, 1, 1, 0, 0), Kind::Automatic);
        assert!(to_delete(&[old], now).is_empty());
        let all = [archive("future", now + 60, Kind::Automatic), archive("old", time(2025, 1, 1, 0, 0), Kind::Automatic), archive("old2", time(2025, 1, 2, 0, 0), Kind::Automatic)];
        assert_eq!(to_delete(&all, now), vec!["old", "old2"]);
    }
    #[test]
    fn retry_and_daily_reset() {
        let now = time(2025, 5, 10, 4, 0);
        let fresh = Attempts::default();
        assert!(!due(&fresh, now - 1));
        assert!(due(&fresh, now));
        let mut state = fresh;
        for failures in 1..=3 {
            state = after(&state, now, false);
            assert_eq!(state, Attempts { day: "2025-05-10".into(), failures, last_failure: Some(now), done: false });
            assert!(!due(&state, now + 3599));
            assert_eq!(due(&state, now + 3600), failures < 3);
        }
        let next = time(2025, 5, 11, 4, 0);
        assert!(due(&state, next));
        let success = after(&state, next, true);
        assert_eq!(success, Attempts { day: "2025-05-11".into(), failures: 0, last_failure: None, done: true });
        assert!(!due(&success, next + 3600));
        assert!(due(&success, time(2025, 5, 12, 4, 0)));
    }
    #[test]
    fn daylight_saving_days_use_local_calendar() {
        for (y, m, d) in [(2025, 3, 30), (2025, 10, 26)] {
            let now = time(y, m, d, 4, 0);
            assert!(!due(&Attempts::default(), now - 1));
            assert!(due(&Attempts::default(), now));
            let today = Madrid.timestamp_opt(now, 0).unwrap().date_naive();
            let old = today - Duration::days(7);
            let kept = today - Duration::days(6);
            let at = |date: chrono::NaiveDate| Madrid.from_local_datetime(&date.and_hms_opt(12, 0, 0).unwrap()).single().unwrap().timestamp();
            let all = [archive("old", at(old), Kind::Automatic), archive("kept", at(kept), Kind::Automatic)];
            assert_eq!(to_delete(&all, now), vec!["old"]);
        }
    }
}
