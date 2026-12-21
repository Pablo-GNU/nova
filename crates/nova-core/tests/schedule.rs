use nova_core::storage::{ScheduledRun, ScheduledTask, Store};

fn sample_task() -> ScheduledTask {
    ScheduledTask { id: "one".into(), name: "name".into(), instruction: "instruction".into(), cron: "0 7 * * *".into(), enabled: true, deliver_ntfy: true, deliver_voice_device: None, deliver_conversation: false, created_at: 1, updated_at: 1, last_run_at: None, next_run_at: None }
}

#[test]
fn create_valid_schedule_and_reject_invalid_cron() {
    let store = Store::open_in_memory().unwrap();
    let mut task = sample_task();
    store.create_scheduled_task(&task).unwrap();
    task.id = "invalid".into();
    task.cron = "nope".into();
    assert!(store.create_scheduled_task(&task).is_err());
    assert_eq!(store.list_scheduled_tasks().unwrap(), vec![sample_task()]);
}

#[test]
fn task_crud_and_invalid_update() {
    let store = Store::open_in_memory().unwrap();
    let mut task = sample_task();
    store.create_scheduled_task(&task).unwrap();
    assert_eq!(store.get_scheduled_task("one").unwrap(), task);
    task.name = "changed".into();
    store.update_scheduled_task(&task).unwrap();
    let mut invalid = task.clone();
    invalid.cron = "nope".into();
    assert!(store.update_scheduled_task(&invalid).is_err());
    assert_eq!(store.list_scheduled_tasks().unwrap(), vec![task]);
    store.delete_scheduled_task("one").unwrap();
    assert!(store.get_scheduled_task("one").is_err());
    assert!(store.list_scheduled_tasks().unwrap().is_empty());
}

#[test]
fn run_history_is_bounded_sorted_and_pruned() {
    let store = Store::open_in_memory().unwrap();
    store.create_scheduled_task(&sample_task()).unwrap();
    for (id, started) in [("old", 1), ("new", 2)] {
        let run = ScheduledRun { id: id.into(), task_id: "one".into(), due_at: started, started_at: started, finished_at: None, status: "running".into(), delayed: false, output: None, error: None };
        store.insert_scheduled_run(&run).unwrap();
        store.finish_scheduled_run(id, started + 1, "ok", Some(&"é".repeat(9000)), None).unwrap();
    }
    let runs = store.list_scheduled_runs("one", 1).unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].id, "new");
    assert!(runs[0].output.as_ref().unwrap().len() <= 16 * 1024);
    assert_eq!(store.prune_scheduled_runs(90 * 86400 + 2).unwrap(), 1);
    assert_eq!(store.list_scheduled_runs("one", 5).unwrap().len(), 1);
}

struct FakeExecutor;
impl nova_core::daemon::scheduler::Executor for FakeExecutor {
    fn run(&self, task: ScheduledTask) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<String, String>> + Send + '_>> {
        Box::pin(async move { if task.name == "fail" { Err("failure".into()) } else { Ok("done".into()) } })
    }
}

#[tokio::test]
async fn scheduler_executes_due_tasks_and_records_outcome() {
    use std::sync::{Arc, Mutex};
    use nova_core::daemon::scheduler::Scheduler;
    let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
    let mut task = sample_task();
    task.created_at = 1_700_000_000;
    task.next_run_at = Some(1_700_000_100);
    store.lock().unwrap().create_scheduled_task(&task).unwrap();
    let scheduler = Scheduler { store: store.clone(), executor: Arc::new(FakeExecutor) };
    scheduler.tick(1_700_000_100, false).await.unwrap();
    let runs = store.lock().unwrap().list_scheduled_runs("one", 10).unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].status, "ok");
    assert_eq!(runs[0].output.as_deref(), Some("done"));
    assert!(!runs[0].delayed);
    let task = store.lock().unwrap().get_scheduled_task("one").unwrap();
    assert_eq!(task.last_run_at, Some(1_700_000_100));
    assert!(task.next_run_at.unwrap() > 1_700_000_100);
}

#[tokio::test]
async fn scheduled_ntfy_attention_tracks_latest_run() {
    use std::sync::{Arc, Mutex};
    use nova_core::daemon::scheduler::Scheduler;
    let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
    let mut task = sample_task();
    task.next_run_at = Some(1_700_000_100);
    store.lock().unwrap().create_scheduled_task(&task).unwrap();
    let scheduler = Scheduler { store: store.clone(), executor: Arc::new(FakeExecutor) };
    scheduler.tick(1_700_000_100, false).await.unwrap();
    let guard = store.lock().unwrap();
    let run = guard.list_scheduled_runs("one", 1).unwrap().remove(0);
    let items = guard.list_attention(true).unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].session, format!("nova.schedule:{}", run.id));
    assert_eq!(items[0].kind, "finished");
    assert_eq!(items[0].detail.as_deref(), Some("done"));
    drop(guard);
    let mut task = store.lock().unwrap().get_scheduled_task("one").unwrap();
    task.name = "fail".into();
    task.next_run_at = Some(1_700_000_200);
    store.lock().unwrap().update_scheduled_task(&task).unwrap();
    scheduler.tick(1_700_000_200, false).await.unwrap();
    let guard = store.lock().unwrap();
    let items = guard.list_attention(true).unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].kind, "failed");
    assert_eq!(items[0].detail.as_deref(), Some("failure"));
    assert_eq!(guard.list_attention(false).unwrap().len(), 2);
}

#[tokio::test]
async fn disconnected_voice_is_recorded_without_losing_outcome() {
    use std::sync::{Arc, Mutex};
    use nova_core::daemon::scheduler::Scheduler;
    let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
    let mut task = sample_task();
    task.deliver_ntfy = false;
    task.deliver_voice_device = Some("missing".into());
    task.next_run_at = Some(1_700_000_100);
    store.lock().unwrap().create_scheduled_task(&task).unwrap();
    let scheduler = Scheduler { store: store.clone(), executor: Arc::new(FakeExecutor) };
    scheduler.tick(1_700_000_100, false).await.unwrap();
    let guard = store.lock().unwrap();
    let run = guard.list_scheduled_runs("one", 1).unwrap().remove(0);
    assert_eq!(run.status, "ok");
    assert_eq!(run.output.as_deref(), Some("done"));
    assert_eq!(run.error.as_deref(), Some("voice: dispositivo no conectado"));
}

#[tokio::test]
async fn scheduler_pass_runs_two_due_tasks_once() {
    use std::sync::{Arc, Mutex};
    use nova_core::daemon::scheduler::Scheduler;
    let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
    let mut task = sample_task();
    task.next_run_at = Some(1_700_000_100);
    store.lock().unwrap().create_scheduled_task(&task).unwrap();
    task.id = "two".into();
    store.lock().unwrap().create_scheduled_task(&task).unwrap();
    let scheduler = Scheduler { store: store.clone(), executor: Arc::new(FakeExecutor) };
    scheduler.tick(1_700_000_100, false).await.unwrap();
    scheduler.tick(1_700_000_100, false).await.unwrap();
    for id in ["one", "two"] {
        let runs = store.lock().unwrap().list_scheduled_runs(id, 10).unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].status, "ok");
        assert_eq!(runs[0].output.as_deref(), Some("done"));
    }
}

#[tokio::test]
async fn scheduler_startup_runs_one_missed_occurrence_delayed() {
    use std::sync::{Arc, Mutex};
    use nova_core::daemon::scheduler::Scheduler;
    let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
    let mut task = sample_task();
    task.cron = "* * * * *".into();
    task.created_at = 1_700_000_000;
    task.next_run_at = Some(1_700_000_040);
    store.lock().unwrap().create_scheduled_task(&task).unwrap();
    let scheduler = Scheduler { store: store.clone(), executor: Arc::new(FakeExecutor) };
    scheduler.tick(1_700_000_300, true).await.unwrap();
    scheduler.tick(1_700_000_300, false).await.unwrap();
    let runs = store.lock().unwrap().list_scheduled_runs("one", 10).unwrap();
    assert_eq!(runs.len(), 1);
    assert!(runs[0].delayed);
    assert_eq!(runs[0].status, "ok");
}

#[tokio::test]
async fn scheduler_records_failures_and_skips_overlapping_execution() {
    use std::sync::{Arc, Mutex};
    use nova_core::daemon::scheduler::Scheduler;
    let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
    let mut task = sample_task();
    task.name = "fail".into();
    task.next_run_at = Some(1_700_000_100);
    store.lock().unwrap().create_scheduled_task(&task).unwrap();
    let scheduler = Scheduler { store: store.clone(), executor: Arc::new(FakeExecutor) };
    scheduler.tick(1_700_000_100, false).await.unwrap();
    let runs = store.lock().unwrap().list_scheduled_runs("one", 10).unwrap();
    assert_eq!(runs[0].status, "failed");
    assert_eq!(runs[0].error.as_deref(), Some("failure"));
    let mut task = store.lock().unwrap().get_scheduled_task("one").unwrap();
    task.next_run_at = Some(1_700_000_200);
    store.lock().unwrap().update_scheduled_task(&task).unwrap();
    let active = ScheduledRun { id: "active".into(), task_id: "one".into(), due_at: 1_700_000_101, started_at: 1_700_000_101, finished_at: None, status: "running".into(), delayed: false, output: None, error: None };
    store.lock().unwrap().insert_scheduled_run(&active).unwrap();
    scheduler.tick(1_700_000_200, false).await.unwrap();
    scheduler.tick(1_700_000_200, false).await.unwrap();
    let runs = store.lock().unwrap().list_scheduled_runs("one", 10).unwrap();
    assert_eq!(runs.len(), 3);
    assert_eq!(runs[0].status, "skipped");
    assert_eq!(runs[1], active);
}

#[tokio::test]
async fn startup_recovers_interrupted_run_and_catches_up() {
    use std::sync::{Arc, Mutex};
    use nova_core::daemon::scheduler::Scheduler;
    let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
    let mut task = sample_task();
    task.cron = "* * * * *".into();
    task.created_at = 1_700_000_000;
    task.next_run_at = Some(1_700_000_040);
    store.lock().unwrap().create_scheduled_task(&task).unwrap();
    let active = ScheduledRun { id: "interrupted".into(), task_id: "one".into(), due_at: 1_700_000_040, started_at: 1_700_000_040, finished_at: None, status: "running".into(), delayed: false, output: None, error: None };
    store.lock().unwrap().insert_scheduled_run(&active).unwrap();
    let scheduler = Scheduler { store: store.clone(), executor: Arc::new(FakeExecutor) };
    scheduler.tick(1_700_000_300, true).await.unwrap();
    let runs = store.lock().unwrap().list_scheduled_runs("one", 10).unwrap();
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[0].status, "ok");
    assert!(runs[0].delayed);
    assert_eq!(runs[1].status, "failed");
    assert!(runs[1].finished_at.is_some());
}

struct BlockingExecutor { started: std::sync::Arc<tokio::sync::Notify>, release: std::sync::Arc<tokio::sync::Notify> }
impl nova_core::daemon::scheduler::Executor for BlockingExecutor {
    fn run(&self, task: ScheduledTask) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<String, String>> + Send + '_>> {
        Box::pin(async move { if task.id == "one" { self.started.notify_one(); self.release.notified().await; } Ok("done".into()) })
    }
}

#[tokio::test]
async fn startup_catches_up_other_tasks_while_one_is_running() {
    use std::sync::{Arc, Mutex};
    use nova_core::daemon::scheduler::Scheduler;
    let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
    let mut task = sample_task();
    task.cron = "* * * * *".into();
    task.created_at = 1_700_000_000;
    task.next_run_at = Some(1_700_000_040);
    store.lock().unwrap().create_scheduled_task(&task).unwrap();
    task.id = "two".into();
    store.lock().unwrap().create_scheduled_task(&task).unwrap();
    let started = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let scheduler = Arc::new(Scheduler { store: store.clone(), executor: Arc::new(BlockingExecutor { started: started.clone(), release: release.clone() }) });
    let worker = { let scheduler = scheduler.clone(); tokio::spawn(async move { scheduler.tick(1_700_000_300, true).await.unwrap() }) };
    started.notified().await;
    scheduler.tick(1_700_000_301, false).await.unwrap();
    let runs = store.lock().unwrap().list_scheduled_runs("two", 10).unwrap();
    assert_eq!(runs.len(), 1);
    assert!(runs[0].delayed);
    release.notify_one();
    worker.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn scheduler_records_completion_after_execution_time() {
    use std::sync::{Arc, Mutex};
    use nova_core::daemon::scheduler::Scheduler;
    let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
    let mut task = sample_task();
    task.next_run_at = Some(1_700_000_100);
    store.lock().unwrap().create_scheduled_task(&task).unwrap();
    let started = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let scheduler = Arc::new(Scheduler { store: store.clone(), executor: Arc::new(BlockingExecutor { started: started.clone(), release: release.clone() }) });
    let worker = { let scheduler = scheduler.clone(); tokio::spawn(async move { scheduler.tick(1_700_000_100, false).await.unwrap() }) };
    started.notified().await;
    tokio::time::advance(std::time::Duration::from_secs(10)).await;
    release.notify_one();
    worker.await.unwrap();
    let runs = store.lock().unwrap().list_scheduled_runs("one", 1).unwrap();
    assert_eq!(runs[0].started_at, 1_700_000_100);
    assert_eq!(runs[0].finished_at, Some(1_700_000_110));
}

#[test]
fn scheduled_tables_are_created_and_survive_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("core.db");
    let store = Store::open(&path).unwrap();
    assert_eq!(store.schema_version().unwrap(), 7);
    drop(store);
    Store::open(&path).unwrap();
    let conn = rusqlite::Connection::open(path).unwrap();
    for table in ["tasks", "scheduled_tasks", "scheduled_runs"] {
        let count: i64 = conn.query_row("SELECT count(*) FROM sqlite_master WHERE type='table' AND name=?1", [table], |row| row.get(0)).unwrap();
        assert_eq!(count, 1, "missing table {table}");
    }
}
