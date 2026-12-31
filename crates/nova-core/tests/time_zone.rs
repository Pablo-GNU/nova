use chrono::{TimeZone, Timelike, Utc};
use nova_core::{daemon::{init, serve::{self, Config}}, storage::{ScheduledTask, Store}};

fn next_daily(now: chrono::DateTime<Utc>, zone: chrono_tz::Tz) -> chrono::DateTime<Utc> {
    let date = now.with_timezone(&zone).date_naive();
    let today = zone.from_local_datetime(&date.and_hms_opt(7, 30, 0).unwrap()).single().unwrap().with_timezone(&Utc);
    if today > now { today } else {
        zone.from_local_datetime(&date.succ_opt().unwrap().and_hms_opt(7, 30, 0).unwrap()).single().unwrap().with_timezone(&Utc)
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn startup_recalculates_tasks_in_configured_time_zone() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("state");
    init::init(&dir, &["127.0.0.1".into()], 100).unwrap();
    std::fs::write(dir.join("settings.json"), r#"{"persona":"gentleman","time_zone":"America/Mexico_City"}"#).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    let now = Utc::now();
    let madrid = next_daily(now, chrono_tz::Europe::Madrid);
    let mexico = next_daily(now, chrono_tz::America::Mexico_City);
    assert_eq!((mexico.hour(), mexico.minute()), (13, 30));
    let mut task = ScheduledTask { id: "one".into(), name: "name".into(), instruction: "instruction".into(), cron: "30 7 * * *".into(), enabled: true, deliver_ntfy: false, deliver_voice_device: None, voice_targets: vec![], deliver_conversation: false, created_at: now.timestamp(), updated_at: now.timestamp(), last_run_at: None, next_run_at: Some(madrid.timestamp()) };
    store.create_scheduled_task(&task).unwrap();
    let server = serve::start(Config { state_dir: dir, listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
    task.next_run_at = Some(mexico.timestamp());
    assert_eq!(store.get_scheduled_task("one").unwrap(), task);
    server.shutdown().await;
}
