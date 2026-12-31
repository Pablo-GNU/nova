use chrono::{DateTime, Datelike, Duration, LocalResult, NaiveDate, NaiveTime, TimeZone};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Terminal,
    Desktop,
    Phone,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Target {
    All,
    Kind(Kind),
    Device(String),
}

impl Target {
    fn matches(&self, id: &str, kind: Kind) -> bool {
        match self {
            Self::All => true,
            Self::Kind(value) => *value == kind,
            Self::Device(value) => value == id,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuietSchedule {
    pub id: String,
    pub name: String,
    pub days: Vec<u8>,
    pub start: String,
    pub end: String,
    pub devices: Vec<Target>,
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Skip {
    pub target: Target,
    pub schedule_id: String,
    pub until: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManualRule {
    pub target: Target,
    pub on: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, try_from = "RawConfig")]
pub struct QuietConfig {
    pub version: u8,
    pub schedules: Vec<QuietSchedule>,
    pub manual: Vec<ManualRule>,
    pub skips: Vec<Skip>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawConfig {
    version: u8,
    schedules: Vec<QuietSchedule>,
    manual: Vec<ManualRule>,
    skips: Vec<Skip>,
}

fn clock(s: &str) -> Option<NaiveTime> {
    let b = s.as_bytes();
    if b.len() != 5 || b[2] != b':' || ![b[0], b[1], b[3], b[4]]
        .iter().all(u8::is_ascii_digit) {
        return None;
    }
    NaiveTime::from_hms_opt(s[0..2].parse().ok()?, s[3..5].parse().ok()?, 0)
}

impl TryFrom<RawConfig> for QuietConfig {
    type Error = String;

    fn try_from(raw: RawConfig) -> Result<Self, Self::Error> {
        let invalid = || "invalid quiet configuration".to_string();
        if raw.version != 1 || raw.schedules.len() > 20 || raw.manual.len() > 50
            || raw.skips.len() > 100 {
            return Err(invalid());
        }
        let mut ids = std::collections::HashSet::new();
        for s in &raw.schedules {
            if s.id.len() != 16 || !s.id.bytes().all(|b| b.is_ascii_hexdigit())
                || !ids.insert(&s.id) {
                return Err(invalid());
            }
            let start = clock(&s.start).ok_or_else(invalid)?;
            let end = clock(&s.end).ok_or_else(invalid)?;
            let count = s.name.chars().count();
            let mut days = s.days.clone();
            days.sort_unstable();
            days.dedup();
            if !(1..=60).contains(&count) || s.name.chars().any(char::is_control)
                || s.days.is_empty() || days.len() != s.days.len()
                || days.iter().any(|d| !(1..=7).contains(d)) || start == end
                || s.devices.is_empty() || s.devices.len() > 50 {
                return Err(invalid());
            }
        }
        Ok(Self {
            version: raw.version,
            schedules: raw.schedules,
            manual: raw.manual,
            skips: raw.skips,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    Manual,
    Schedule(String),
    None,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuietStatus {
    pub active: bool,
    pub source: Source,
    pub until: Option<DateTime<Tz>>,
}

fn resolve(tz: Tz, date: NaiveDate, time: NaiveTime) -> Option<DateTime<Tz>> {
    let mut local = date.and_time(time);
    loop {
        match tz.from_local_datetime(&local) {
            LocalResult::Single(t) => return Some(t),
            LocalResult::Ambiguous(a, b) => return Some(a.min(b)),
            LocalResult::None => local = local.checked_add_signed(Duration::minutes(1))?,
        }
    }
}

fn window(s: &QuietSchedule, now: DateTime<Tz>) -> Option<DateTime<Tz>> {
    let start = clock(&s.start)?;
    let end = clock(&s.end)?;
    for date in [now.date_naive().pred_opt()?, now.date_naive()] {
        if !s.days.contains(&(date.weekday().number_from_monday() as u8)) {
            continue;
        }
        let end_date = if end < start { date.succ_opt()? } else { date };
        let from = resolve(now.timezone(), date, start)?;
        let to = resolve(now.timezone(), end_date, end)?;
        if now >= from && now < to {
            return Some(to);
        }
    }
    None
}

pub fn status(config: &QuietConfig, device_id: &str, kind: Kind, now: DateTime<Tz>) -> QuietStatus {
    if config.manual.iter().rev().find(|r| r.target.matches(device_id, kind))
        .is_some_and(|r| r.on) {
        return QuietStatus { active: true, source: Source::Manual, until: None };
    }
    let eligible = |schedule: &&QuietSchedule| schedule.enabled
        && schedule.devices.iter().any(|t| t.matches(device_id, kind));
    let unskipped = |schedule: &QuietSchedule, at: DateTime<Tz>| {
        !config.skips.iter().any(|s| s.schedule_id == schedule.id
            && s.until > at.timestamp() && s.target.matches(device_id, kind))
    };
    let active = config.schedules.iter().filter(eligible)
        .filter_map(|s| window(s, now).filter(|_| unskipped(s, now)).map(|end| (s, end)))
        .min_by(|(a, _), (b, _)| a.id.cmp(&b.id));
    let Some((source, mut until)) = active else {
        return QuietStatus { active: false, source: Source::None, until: None };
    };
    // A gapless weekly cycle shows no end; active remains correct beyond this bound.
    let limit = now + Duration::days(8);
    loop {
        let next = config.schedules.iter().filter(eligible)
            .filter_map(|s| window(s, until).filter(|_| unskipped(s, until)))
            .max().unwrap_or(until);
        if next == until {
            break;
        }
        until = next;
        if until >= limit {
            return QuietStatus { active: true, source: Source::Schedule(source.name.clone()),
                until: None };
        }
    }
    QuietStatus { active: true, source: Source::Schedule(source.name.clone()), until: Some(until) }
}

fn overlaps(a: &Target, b: &Target, devices: &[(String, Kind)]) -> bool {
    match (a, b) {
        (Target::All, _) | (_, Target::All) => true,
        (Target::Kind(a), Target::Kind(b)) => a == b,
        (Target::Device(a), Target::Device(b)) => a == b,
        (Target::Kind(kind), Target::Device(id))
        | (Target::Device(id), Target::Kind(kind)) => {
            devices.iter().any(|(name, k)| name == id && k == kind)
        }
    }
}

fn manual_matches(rules: &[ManualRule], target: &Target, devices: &[(String, Kind)]) -> bool {
    let mut ids: Vec<&str> = devices.iter().map(|(id, _)| id.as_str()).collect();
    if let Target::Device(id) = target {
        ids.push(id);
    }
    for rule in rules {
        if let Target::Device(id) = &rule.target {
            ids.push(id);
        }
    }
    let mut candidates: Vec<(Option<&str>, Option<Kind>)> = ids.iter().map(|id| {
        (Some(*id), devices.iter().find(|(name, _)| name == id).map(|(_, kind)| *kind))
    }).collect();
    candidates.extend([Kind::Terminal, Kind::Desktop, Kind::Phone].map(|kind| (None, Some(kind))));
    candidates.into_iter().any(|(id, kind)| {
        let matches = |target: &Target| match target {
            Target::All => true,
            Target::Kind(value) => Some(*value) == kind,
            Target::Device(value) => Some(value.as_str()) == id,
        };
        matches(target) && rules.iter().rev().find(|r| matches(&r.target)).is_some_and(|r| r.on)
    })
}

fn clean(config: &mut QuietConfig, now: DateTime<Tz>) {
    config.skips.retain(|skip| {
        skip.until > now.timestamp() && config.schedules.iter().any(|s| s.id == skip.schedule_id)
    });
}

pub fn set_manual(
    config: &mut QuietConfig,
    targets: &[Target],
    on: bool,
    now: DateTime<Tz>,
    devices: &[(String, Kind)],
) -> Result<(), String> {
    let mut next = config.clone();
    clean(&mut next, now);
    for target in targets {
        if *target == Target::All {
            next.manual.clear();
        } else {
            next.manual.retain(|r| r.target != *target);
        }
        let was_on = manual_matches(&next.manual, target, devices);
        if on || (*target != Target::All && was_on) {
            next.manual.push(ManualRule { target: target.clone(), on });
        }
        if !on {
            for schedule in &next.schedules {
                if !schedule.enabled
                    || !schedule.devices.iter().any(|t| overlaps(t, target, devices))
                {
                    continue;
                }
                if let Some(until) = window(schedule, now) {
                    next.skips.retain(|s| s.schedule_id != schedule.id || s.target != *target);
                    next.skips.push(Skip {
                        target: target.clone(),
                        schedule_id: schedule.id.clone(),
                        until: until.timestamp(),
                    });
                }
            }
        }
    }
    validate(&next)?;
    *config = next;
    Ok(())
}

fn validate(config: &QuietConfig) -> Result<(), String> {
    let value = serde_json::to_value(config).map_err(|e| e.to_string())?;
    serde_json::from_value::<QuietConfig>(value).map_err(|e| e.to_string())?;
    Ok(())
}

pub fn add_schedule(
    config: &mut QuietConfig,
    mut schedule: QuietSchedule,
    now: DateTime<Tz>,
) -> Result<String, String> {
    let mut bytes = [0; 8];
    getrandom::fill(&mut bytes).map_err(|e| e.to_string())?;
    schedule.id = bytes.iter().map(|b| format!("{b:02x}")).collect();
    let id = schedule.id.clone();
    let mut next = config.clone();
    next.schedules.push(schedule);
    clean(&mut next, now);
    validate(&next)?;
    *config = next;
    Ok(id)
}

pub fn update_schedule(
    config: &mut QuietConfig,
    id: &str,
    mut schedule: QuietSchedule,
    now: DateTime<Tz>,
) -> Result<(), String> {
    let mut next = config.clone();
    let old = next.schedules.iter_mut().find(|s| s.id == id)
        .ok_or_else(|| "schedule not found".to_string())?;
    let changed = old.start != schedule.start || old.end != schedule.end
        || old.days != schedule.days;
    schedule.id = id.to_string();
    *old = schedule;
    if changed {
        next.skips.retain(|s| s.schedule_id != id);
    }
    clean(&mut next, now);
    validate(&next)?;
    *config = next;
    Ok(())
}

pub fn remove_schedule(
    config: &mut QuietConfig,
    id: &str,
    now: DateTime<Tz>,
) -> Result<(), String> {
    let mut next = config.clone();
    let len = next.schedules.len();
    next.schedules.retain(|s| s.id != id);
    if next.schedules.len() == len {
        return Err("schedule not found".into());
    }
    clean(&mut next, now);
    validate(&next)?;
    *config = next;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Utc};
    use chrono_tz::Europe::Madrid;

    fn config() -> QuietConfig {
        serde_json::from_value(serde_json::json!({
            "version": 1,
            "schedules": [
                {"id":"0000000000000001", "name":"week", "days":[1,3,5],
                 "start":"00:00", "end":"07:30",
                 "devices":["all"], "enabled":true},
                {"id":"0000000000000002", "name":"weekend", "days":[6,7],
                 "start":"00:30", "end":"05:00",
                 "devices":["all"], "enabled":true}
            ],
            "manual": [], "skips": []
        })).unwrap()
    }

    fn time(day: u32, hour: u32, minute: u32) -> DateTime<Tz> {
        Madrid.with_ymd_and_hms(2027, 1, day, hour, minute, 0).unwrap()
    }

    #[test]
    fn reviewer_overlap_chain_order_and_midnight() {
        let mut c = config();
        c.schedules[0].days = vec![1];
        c.schedules[0].end = "02:00".into();
        c.schedules[1].days = vec![1];
        c.schedules[1].start = "01:00".into();
        c.schedules[1].end = "07:00".into();
        for _ in 0..2 {
            let s = status(&c, "a", Kind::Phone, time(4, 1, 30));
            assert!(s.active);
            assert_eq!(s.until, Some(time(4, 7, 0)));
            c.schedules.reverse();
        }
        c.schedules[0].start = "23:00".into();
        c.schedules[0].end = "01:00".into();
        c.schedules[1].days = vec![2];
        c.schedules[1].start = "01:00".into();
        c.schedules[1].end = "03:00".into();
        for _ in 0..2 {
            assert_eq!(status(&c, "a", Kind::Phone, time(4, 23, 30)).until,
                Some(time(5, 3, 0)));
            c.schedules.reverse();
        }
    }

    #[test]
    fn quiet_user_schedule_boundaries() {
        let c = config();
        for (t, active) in [(time(4, 3, 0), true), (time(5, 3, 0), false),
            (time(9, 0, 29), false), (time(9, 0, 30), true),
            (time(9, 4, 59), true), (time(9, 5, 0), false)] {
            assert_eq!(status(&c, "a", Kind::Phone, t).active, active);
        }
    }

    #[test]
    fn quiet_crossing_overlap_and_targets() {
        let mut c = config();
        c.schedules[0].days = vec![5];
        c.schedules[0].start = "23:00".into();
        c.schedules[0].end = "07:00".into();
        c.schedules[0].devices = vec![Target::Device("a".into())];
        assert!(status(&c, "a", Kind::Phone, time(9, 0, 0)).active);
        assert!(!status(&c, "b", Kind::Phone, time(9, 0, 0)).active);
        assert!(status(&c, "b", Kind::Phone, time(9, 1, 0)).active);
        assert!(status(&c, "a", Kind::Phone, time(9, 1, 0)).active);
        assert!(!status(&c, "a", Kind::Phone, time(9, 7, 0)).active);
    }

    #[test]
    fn quiet_manual_and_skip() {
        let mut c = config();
        set_manual(&mut c, &[Target::All], true, time(4, 3, 0), &[]).unwrap();
        set_manual(&mut c, &[Target::Device("a".into())], false, time(4, 3, 0), &[])
            .unwrap();
        assert!(!status(&c, "a", Kind::Phone, time(4, 3, 0)).active);
        assert!(status(&c, "b", Kind::Phone, time(4, 8, 0)).active);
        assert!(!status(&c, "a", Kind::Phone, time(4, 8, 0)).active);
        assert!(status(&c, "a", Kind::Phone, time(6, 3, 0)).active);
    }

    #[test]
    fn quiet_mexico_and_new_york_spring_change() {
        let mut c = config();
        c.schedules.truncate(1);
        c.schedules[0].days = vec![1, 2, 3, 4, 5, 6, 7];
        c.schedules[0].start = "23:00".into();
        c.schedules[0].end = "07:00".into();
        let utc = |m, d, h, min| Utc.with_ymd_and_hms(2027, m, d, h, min, 0).unwrap();
        let mexico = chrono_tz::America::Mexico_City;
        assert!(status(&c, "a", Kind::Phone, utc(1, 5, 5, 30).with_timezone(&mexico)).active);
        assert!(!status(&c, "a", Kind::Phone, utc(1, 5, 14, 0).with_timezone(&mexico)).active);
        let ny = chrono_tz::America::New_York;
        let before = status(&c, "a", Kind::Phone, utc(3, 14, 6, 30).with_timezone(&ny));
        let after = status(&c, "a", Kind::Phone, utc(3, 14, 7, 30).with_timezone(&ny));
        assert!(before.active && after.active);
        assert_eq!(before.until.unwrap().with_timezone(&Utc), utc(3, 14, 11, 0));
        assert_eq!(after.until, before.until);
        assert!(!status(&c, "a", Kind::Phone, utc(3, 14, 11, 0).with_timezone(&ny)).active);
    }

    #[test]
    fn quiet_dst() {
        let mut c = config();
        c.schedules.truncate(1);
        c.schedules[0].days = vec![7];
        c.schedules[0].start = "02:30".into();
        c.schedules[0].end = "04:00".into();
        let at = |m, d, h, min| Utc.with_ymd_and_hms(2027, m, d, h, min, 0)
            .unwrap().with_timezone(&Madrid);
        assert!(!status(&c, "a", Kind::Phone, at(3, 28, 0, 59)).active);
        assert!(status(&c, "a", Kind::Phone, at(3, 28, 1, 0)).active);
        assert!(status(&c, "a", Kind::Phone, at(10, 31, 0, 30)).active);
        assert!(status(&c, "a", Kind::Phone, at(10, 31, 1, 30)).active);
    }

    #[test]
    fn quiet_ordered_manual_rules() {
        let mut c = config();
        c.schedules.clear();
        let now = time(4, 3, 0);
        set_manual(&mut c, &[Target::All], true, now, &[]).unwrap();
        set_manual(&mut c, &[Target::Kind(Kind::Desktop)], false, now, &[]).unwrap();
        assert!(!status(&c, "pc", Kind::Desktop, now).active);
        assert!(status(&c, "new", Kind::Phone, now).active);
        set_manual(&mut c, &[Target::All], false, now, &[]).unwrap();
        assert!(c.manual.is_empty());
        let devices = [("a".into(), Kind::Phone)];
        set_manual(&mut c, &[Target::Kind(Kind::Phone)], true, now, &devices).unwrap();
        set_manual(&mut c, &[Target::Device("a".into())], false, now, &devices).unwrap();
        assert!(!status(&c, "a", Kind::Phone, now).active);
        set_manual(&mut c, &[Target::Kind(Kind::Phone)], true, now, &devices).unwrap();
        assert!(status(&c, "a", Kind::Phone, now).active);
    }

    #[test]
    fn quiet_schedule_identity() {
        let mut c = config();
        let now = time(4, 3, 0);
        set_manual(&mut c, &[Target::All], false, now, &[]).unwrap();
        c.schedules.reverse();
        assert!(!status(&c, "a", Kind::Phone, now).active);
        let id = c.schedules[1].id.clone();
        let mut edited = c.schedules[1].clone();
        edited.end = "07:00".into();
        update_schedule(&mut c, &id, edited, now).unwrap();
        assert!(status(&c, "a", Kind::Phone, now).active);
    }

    #[test]
    fn quiet_known_devices_and_atomic_limit() {
        let mut c = config();
        c.schedules.clear();
        let now = time(4, 3, 0);
        let devices = [("pc".to_string(), Kind::Desktop)];
        set_manual(&mut c, &[Target::Kind(Kind::Phone)], true, now, &devices).unwrap();
        set_manual(&mut c, &[Target::Device("pc".into())], false, now, &devices).unwrap();
        assert_eq!(c.manual.len(), 1);
        set_manual(&mut c, &[Target::Device("solo".into())], true, now, &devices).unwrap();
        set_manual(&mut c, &[Target::Device("solo".into())], false, now, &devices).unwrap();
        assert_eq!(c.manual.len(), 1);
        for i in 0..49 {
            set_manual(&mut c, &[Target::Device(format!("d{i}"))], true, now, &devices)
                .unwrap();
        }
        let before = c.clone();
        assert!(set_manual(&mut c, &[Target::Device("extra".into())], true, now, &devices)
            .is_err());
        assert_eq!(before, c);
    }

    #[test]
    fn quiet_skips_only_matching_device_kinds() {
        let mut c = config();
        c.schedules.truncate(1);
        c.schedules[0].devices = vec![Target::Kind(Kind::Phone)];
        let now = time(4, 3, 0);
        let devices = [("pc".into(), Kind::Desktop), ("phone".into(), Kind::Phone)];
        set_manual(&mut c, &[Target::Device("pc".into())], false, now, &devices).unwrap();
        set_manual(&mut c, &[Target::Device("unknown".into())], false, now, &devices).unwrap();
        assert!(c.skips.is_empty());
        set_manual(&mut c, &[Target::Device("phone".into())], false, now, &devices).unwrap();
        assert_eq!(c.skips.len(), 1);
    }

    #[test]
    fn quiet_order_permutations() {
        let mut c = config();
        c.schedules.clear();
        let now = time(4, 3, 0);
        let all_on = ManualRule { target: Target::All, on: true };
        let phone_off = ManualRule { target: Target::Kind(Kind::Phone), on: false };
        let device_on = ManualRule { target: Target::Device("a".into()), on: true };
        for (rules, expected) in [
            (vec![all_on.clone(), phone_off.clone(), device_on.clone()], true),
            (vec![all_on.clone(), device_on.clone(), phone_off.clone()], false),
            (vec![phone_off.clone(), device_on.clone(), all_on.clone()], true),
            (vec![phone_off.clone(), all_on.clone(), device_on.clone()], true),
            (vec![device_on.clone(), all_on.clone(), phone_off.clone()], false),
            (vec![device_on, phone_off, all_on], true),
        ] {
            c.manual = rules;
            assert_eq!(status(&c, "a", Kind::Phone, now).active, expected);
        }
    }

    #[test]
    fn quiet_device_schedules() {
        let mut c = config();
        c.schedules[0].devices = vec![Target::Kind(Kind::Desktop)];
        c.schedules[1].devices = vec![Target::Kind(Kind::Terminal)];
        for (day, pc, terminal) in [(4, true, false), (9, false, true), (10, false, true)] {
            let now = time(day, 1, 0);
            assert_eq!(status(&c, "pc", Kind::Desktop, now).active, pc);
            assert_eq!(status(&c, "board", Kind::Terminal, now).active, terminal);
        }
    }

    #[test]
    fn quiet_schedule_and_skip_limits_are_atomic() {
        let mut c = config();
        let now = time(4, 3, 0);
        while c.schedules.len() < 20 {
            let schedule = c.schedules[0].clone();
            add_schedule(&mut c, schedule, now).unwrap();
        }
        let before = c.clone();
        let schedule = c.schedules[0].clone();
        assert!(add_schedule(&mut c, schedule, now).is_err());
        assert_eq!(before, c);
        c.schedules.truncate(1);
        for i in 0..100 {
            set_manual(&mut c, &[Target::Device(format!("d{i}"))], false, now, &[]).unwrap();
        }
        assert_eq!(c.skips.len(), 100);
        let before = c.clone();
        assert!(set_manual(&mut c, &[Target::Device("extra".into())], false, now, &[])
            .is_err());
        assert_eq!(before, c);
    }

    #[test]
    fn quiet_edit_skip_cleanup() {
        let mut c = config();
        let now = time(4, 3, 0);
        let id = c.schedules[0].id.clone();
        set_manual(&mut c, &[Target::All], false, now, &[]).unwrap();
        let mut s = c.schedules[0].clone();
        let before = c.clone();
        s.name.clear();
        assert!(update_schedule(&mut c, &id, s.clone(), now).is_err());
        assert_eq!(before, c);
        s.name = "renamed".into();
        update_schedule(&mut c, &id, s.clone(), now).unwrap();
        assert_eq!(c.skips.len(), 1);
        s.days.push(2);
        update_schedule(&mut c, &id, s.clone(), now).unwrap();
        assert!(c.skips.is_empty());
        set_manual(&mut c, &[Target::All], false, now, &[]).unwrap();
        remove_schedule(&mut c, &id, now).unwrap();
        assert!(c.skips.is_empty());
        let before = c.clone();
        assert!(remove_schedule(&mut c, &id, now).is_err());
        assert_eq!(before, c);
    }

    #[test]
    fn quiet_schedule_target_limit() {
        let mut c = config();
        let now = time(4, 3, 0);
        let mut s = c.schedules[0].clone();
        let id = s.id.clone();
        s.name = "x".repeat(60);
        s.devices = (0..50).map(|i| Target::Device(format!("d{i}"))).collect();
        update_schedule(&mut c, &id, s.clone(), now).unwrap();
        let before = c.clone();
        s.devices.push(Target::All);
        assert!(update_schedule(&mut c, &id, s, now).is_err());
        assert_eq!(before, c);
    }

    #[test]
    fn quiet_serde_roundtrip() {
        let c = config();
        let mut v = serde_json::to_value(&c).unwrap();
        assert_eq!(serde_json::from_value::<QuietConfig>(v.clone()).unwrap(), c);
        v["version"] = serde_json::json!(2);
        assert!(serde_json::from_value::<QuietConfig>(v).is_err());
        let mut v = serde_json::to_value(&c).unwrap();
        v["extra"] = serde_json::json!(true);
        assert!(serde_json::from_value::<QuietConfig>(v).is_err());
    }

    #[test]
    fn quiet_invalid_input() {
        let value = serde_json::to_value(config()).unwrap();
        for (key, bad) in [
            ("name", serde_json::json!("")),
            ("name", serde_json::json!("x".repeat(61))),
            ("days", serde_json::json!([1, 1])),
            ("days", serde_json::json!([0])),
            ("days", serde_json::json!([8])),
            ("start", serde_json::json!("24:00")),
            ("start", serde_json::json!("7:30")),
            ("end", serde_json::json!("00:00")),
            ("extra", serde_json::json!(true)),
        ] {
            let mut v = value.clone();
            v["schedules"][0][key] = bad;
            assert!(serde_json::from_value::<QuietConfig>(v).is_err(), "{key}");
        }
    }
}
