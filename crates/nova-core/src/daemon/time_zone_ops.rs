use crate::storage::{self, Store};

pub(crate) fn recalculate(store: &Store, tz: chrono_tz::Tz, now: i64) -> storage::Result<usize> {
    store.transaction(|store| {
        let Some(after) = chrono::DateTime::from_timestamp(now, 0) else { return Ok(0) };
        let mut moved = 0;
        for mut task in store.list_scheduled_tasks()? {
            if !task.enabled || !task.next_run_at.is_some_and(|t| t > now) { continue; }
            let Ok(schedule) = crate::services::schedule::Schedule::new(&task.cron) else { continue };
            let Some(next) = schedule.next_after_in(after, tz) else { continue };
            let next = next.timestamp();
            if task.next_run_at != Some(next) {
                task.next_run_at = Some(next);
                store.update_scheduled_task(&task)?;
                moved += 1;
            }
        }
        Ok(moved)
    })
}

pub(crate) fn load(store: &Store, state_dir: &std::path::Path, now: i64) {
    use crate::services::time_zone::{self, Source};
    let (zone, source) = time_zone::resolve(state_dir);
    time_zone::set(zone);
    let source = match source { Source::Manual => "manual", Source::Location => "location", Source::Server => "server", Source::Default => "default" };
    match recalculate(store, zone, now) {
        Ok(moved) => eprintln!("time zone: {zone} ({source}), {moved} tasks moved"),
        Err(error) => eprintln!("time zone: {zone} ({source}), recalculation failed: {error}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::ScheduledTask;
    use chrono::TimeZone;

    fn task(id: &str, next: Option<i64>) -> ScheduledTask {
        ScheduledTask { id: id.into(), name: "name".into(), instruction: "instruction".into(), cron: "30 7 * * *".into(), enabled: true, deliver_ntfy: true, deliver_voice_device: None, voice_targets: vec![], deliver_conversation: false, created_at: 1, updated_at: 2, last_run_at: Some(3), next_run_at: next }
    }

    #[test]
    fn time_zone_recalculate_preserves_ineligible_tasks() {
        let store = Store::open_in_memory().unwrap();
        let now = chrono::Utc.with_ymd_and_hms(2027, 1, 1, 0, 0, 0).unwrap().timestamp();
        let madrid = chrono::Utc.with_ymd_and_hms(2027, 1, 1, 6, 30, 0).unwrap().timestamp();
        let mexico = chrono::Utc.with_ymd_and_hms(2027, 1, 1, 13, 30, 0).unwrap().timestamp();
        let good = task("good", Some(madrid));
        let mut disabled = task("disabled", Some(madrid)); disabled.enabled = false;
        let due = task("due", Some(now));
        let past = task("past", Some(now - 1));
        let none = task("none", None);
        let damaged = task("damaged", Some(madrid));
        for item in [&good, &disabled, &due, &past, &none, &damaged] { store.create_scheduled_task(item).unwrap(); }
        store.conn.execute("UPDATE scheduled_tasks SET cron='broken' WHERE id='damaged'", []).unwrap();
        let damaged = store.get_scheduled_task("damaged").unwrap();
        assert_eq!(recalculate(&store, chrono_tz::Europe::Madrid, now).unwrap(), 0);
        assert_eq!(recalculate(&store, chrono_tz::America::Mexico_City, now).unwrap(), 1);
        let mut expected = good; expected.next_run_at = Some(mexico);
        assert_eq!(store.get_scheduled_task("good").unwrap(), expected);
        for item in [disabled, due, past, none, damaged] { assert_eq!(store.get_scheduled_task(&item.id).unwrap(), item); }
        assert_eq!(recalculate(&store, chrono_tz::America::Mexico_City, now).unwrap(), 0);
    }
}
