use crate::storage::{self, Store};

pub(crate) fn state(dir: &std::path::Path) -> nova_proto::ControlTimeZoneResult {
    use crate::services::{settings, time_zone::{self, Source}};
    let (zone, source) = time_zone::resolve(dir);
    nova_proto::ControlTimeZoneResult {
        setting: settings::get_time_zone(dir).ok().flatten().map(|z| z.name().to_owned()).unwrap_or_else(|| "auto".into()),
        effective: zone.name().into(),
        source: match source { Source::Manual => "manual", Source::Location => "location", Source::Server => "server", Source::Default => "default" }.into(),
        server: time_zone::server_zone().map(|z| z.name().into()),
        location: settings::cached_location_zone(dir).map(|z| z.name().into()),
    }
}

pub(crate) fn apply(shared: &super::serve::Shared, turns: &crate::services::turns::TurnHub, wake: &tokio::sync::Notify, dir: &std::path::Path) -> bool {
    use crate::services::time_zone;
    let (zone, source) = time_zone::resolve(dir);
    let old = time_zone::current();
    let changed = old != zone;
    let settings = turns.settings();
    let pending = &settings.zone_recalculation_pending;
    if !changed && !pending.load(std::sync::atomic::Ordering::SeqCst) { return false; }
    time_zone::set(zone);
    if crate::services::settings::get_location(dir).ok().flatten().is_some() {
        if let Err(error) = crate::services::settings::set_last_time_zone(dir, zone) { eprintln!("failed to save last time zone: {error}"); }
    }
    let now = chrono::Utc::now();
    {
        let mut guard = shared.lock().unwrap_or_else(|e| e.into_inner());
        match recalculate(&guard.0, zone, now.timestamp()) {
            Ok(_) => pending.store(false, std::sync::atomic::Ordering::SeqCst),
            Err(error) => { if !pending.swap(true, std::sync::atomic::Ordering::SeqCst) { settings.location_zone_changed.notify_one(); } eprintln!("time zone recalculation failed: {error}"); }
        }
        super::serve::broadcast_schedule(&guard, wake);
        for control in guard.7.values_mut() { control.quiet_last = None; }
        super::quiet_ops::broadcast(&mut guard, now.with_timezone(&zone));
    }
    if changed { turns.request_settings_restart(); }
    wake.notify_one();
    if changed {
        let source = match source { time_zone::Source::Manual => "manual", time_zone::Source::Location => "location", time_zone::Source::Server => "server", time_zone::Source::Default => "default" };
        eprintln!("time zone changed: {old} -> {zone} ({source})");
    } else { eprintln!("time zone: tasks recalculated"); }
    true
}

pub(crate) fn announce(shared: &super::serve::Shared, result: &nova_proto::ControlTimeZoneResult, except: Option<&str>) {
    use nova_proto::{Envelope, Message};
    let event = Envelope::new("timezone-changed", "core", None, Message::ControlTimeZoneChanged(nova_proto::ControlTimeZoneChanged { setting: result.setting.clone(), effective: result.effective.clone(), source: result.source.clone(), server: result.server.clone(), location: result.location.clone() }));
    let guard = shared.lock().unwrap_or_else(|e| e.into_inner());
    for control in guard.7.values().filter(|c| c.minor >= nova_proto::TIME_ZONE_MINOR && Some(c.id.as_str()) != except) {
        if let Err(tokio::sync::mpsc::error::TrySendError::Full(_)) = control.sender.try_send(event.clone()) { eprintln!("control {}: time zone change dropped: outbound queue full", control.id); }
    }
}

pub(crate) fn apply_and_announce(shared: &super::serve::Shared, turns: &crate::services::turns::TurnHub, wake: &tokio::sync::Notify, dir: &std::path::Path, except: Option<&str>) -> nova_proto::ControlTimeZoneResult {
    apply(shared, turns, wake, dir);
    let result = state(dir);
    let mut last = turns.settings().announced_zone.lock().unwrap_or_else(|e| e.into_inner());
    let current = (result.setting.clone(), result.effective.clone(), result.source.clone(), result.server.clone(), result.location.clone());
    if last.as_ref() != Some(&current) { announce(shared, &result, except); *last = Some(current); }
    result
}

pub(crate) async fn follow_location<F>(shared: super::serve::Shared, turns: crate::services::turns::TurnHub, wake: std::sync::Arc<tokio::sync::Notify>, dir: std::path::PathBuf, geocode: F, changed: std::sync::Arc<tokio::sync::Notify>, mut shutdown: tokio::sync::watch::Receiver<bool>, delays: &'static [std::time::Duration])
where F: Fn(String) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Option<chrono_tz::Tz>, ()>> + Send>> + Send + Sync + 'static {
    let mut retry = 0usize;
    loop {
        if *shutdown.borrow() { break; }
        let t = turns.clone(); let s = shared.clone(); let w = wake.clone(); let d = dir.clone();
        let snapshot = tokio::task::spawn_blocking(move || {
            let settings = t.settings(); let _lock = settings.lock.lock().unwrap_or_else(|e| e.into_inner());
            let location = crate::services::settings::get_location(&d).ok().flatten();
            let cached = crate::services::settings::cached_location_answer(&d);
            if location.is_some() && cached.is_none() {
                if let Err(error) = crate::services::settings::set_last_time_zone(&d, crate::services::time_zone::current()) { eprintln!("failed to save last time zone: {error}"); }
            }
            if location.is_none() || cached.is_some() || settings.zone_recalculation_pending.load(std::sync::atomic::Ordering::SeqCst) {
                apply_and_announce(&s, &t, &w, &d, None);
            }
            (location, cached)
        }).await;
        let Ok((location, cached)) = snapshot else { break };
        if let Some(location) = location.filter(|_| cached.is_none()) {
            let answer = tokio::select! { _ = shutdown.changed() => break, _ = changed.notified() => { retry = 0; continue }, result = geocode(location.clone()) => result };
            let failed = if let Ok(zone) = answer {
                let t = turns.clone(); let s = shared.clone(); let w = wake.clone(); let d = dir.clone();
                let outcome = tokio::task::spawn_blocking(move || {
                    let settings = t.settings(); let _lock = settings.lock.lock().unwrap_or_else(|e| e.into_inner());
                    let saved = crate::services::settings::set_location_zone(&d, &location, zone).is_ok();
                    if !saved { return None; }
                    apply_and_announce(&s, &t, &w, &d, None);
                    Some(crate::services::settings::get_location(&d).ok().flatten().as_deref() == Some(location.as_str()))
                }).await.unwrap_or(None);
                match outcome {
                    Some(true) => false,
                    Some(false) => { retry = 0; continue; },
                    None => true,
                }
            } else { true };
            if failed {
                if retry == 0 { eprintln!("time zone lookup failed; retrying"); }
                let delay = delays[retry.min(delays.len() - 1)]; retry = retry.saturating_add(1);
                tokio::select! { _ = shutdown.changed() => break, _ = changed.notified() => { retry = 0; }, _ = tokio::time::sleep(delay) => {} }
                continue;
            }
        }
        if turns.settings().zone_recalculation_pending.load(std::sync::atomic::Ordering::SeqCst) {
            let delay = delays[retry.min(delays.len() - 1)]; retry = retry.saturating_add(1);
            tokio::select! { _ = shutdown.changed() => break, _ = changed.notified() => { retry = 0; }, _ = tokio::time::sleep(delay) => {} }
        } else {
            retry = 0;
            tokio::select! { _ = shutdown.changed() => break, _ = changed.notified() => {} }
        }
    }
}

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

pub(crate) fn load(store: &Store, state_dir: &std::path::Path, now: i64) -> bool {
    use crate::services::time_zone::{self, Source};
    let (zone, source) = time_zone::resolve(state_dir);
    time_zone::set(zone);
    if crate::services::settings::get_location(state_dir).ok().flatten().is_some() {
        if let Err(error) = crate::services::settings::set_last_time_zone(state_dir, zone) { eprintln!("failed to save last time zone: {error}"); }
    }
    let source = match source { Source::Manual => "manual", Source::Location => "location", Source::Server => "server", Source::Default => "default" };
    match recalculate(store, zone, now) {
        Ok(moved) => { eprintln!("time zone: {zone} ({source}), {moved} tasks moved"); false },
        Err(error) => { eprintln!("time zone: {zone} ({source}), recalculation failed: {error}"); true },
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
