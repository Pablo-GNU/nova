use crate::{services::schedule::{Schedule, DEFAULT_HORIZON}, storage::{Error, Result, ScheduledRun, ScheduledTask, Store}};
use chrono::{DateTime, Utc};
use std::{future::Future, pin::Pin, sync::{Arc, Mutex}, time::Duration};
use tokio::{sync::watch, task::JoinSet};

pub trait Executor: Send + Sync + 'static {
    fn run(&self, task: ScheduledTask) -> Pin<Box<dyn Future<Output = std::result::Result<String, String>> + Send + '_>>;
}

pub struct PendingExecutor;
impl Executor for PendingExecutor {
    fn run(&self, _task: ScheduledTask) -> Pin<Box<dyn Future<Output = std::result::Result<String, String>> + Send + '_>> {
        Box::pin(async { Err("ejecución pendiente de implementar".into()) })
    }
}

pub struct Scheduler<E> {
    pub store: Arc<Mutex<Store>>,
    pub executor: Arc<E>,
}

fn timestamp(value: i64) -> Result<DateTime<Utc>> {
    DateTime::from_timestamp(value, 0).ok_or_else(|| Error::InvalidState(format!("invalid schedule timestamp: {value}")))
}

fn run_id() -> Result<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|e| Error::InvalidState(format!("schedule run id: {e}")))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

impl<E: Executor> Scheduler<E> {
    /// Executes one scheduling pass using an explicitly supplied clock instant.
    pub async fn tick(&self, now: i64, startup: bool) -> Result<()> {
        let instant = timestamp(now)?;
        let started = tokio::time::Instant::now();
        let tasks = {
            let store = self.store.lock().map_err(|_| Error::InvalidState("schedule store lock poisoned".into()))?;
            store.transaction(|store| {
                let tasks = store.list_scheduled_tasks()?;
                if startup {
                    for task in &tasks {
                        for run in store.list_scheduled_runs(&task.id, usize::MAX)? {
                            if run.status == "running" {
                                store.finish_scheduled_run(&run.id, now, "failed", None, Some("ejecución interrumpida por reinicio"))?;
                            }
                        }
                    }
                }
                Ok(tasks)
            })?
        };
        let mut executions = JoinSet::new();
        for candidate in tasks {
            let claimed = {
                let store = self.store.lock().map_err(|_| Error::InvalidState("schedule store lock poisoned".into()))?;
                store.transaction(|store| {
                    let mut task = match store.get_scheduled_task(&candidate.id) {
                        Ok(task) => task,
                        Err(Error::NotFound { .. }) => return Ok(None),
                        Err(e) => return Err(e),
                    };
                    if !task.enabled { return Ok(None); }
                    let schedule = Schedule::new(&task.cron).map_err(Error::InvalidState)?;
                    let due = if startup {
                        schedule.missed_since(timestamp(task.last_run_at.unwrap_or(task.created_at))?, instant, DEFAULT_HORIZON).map(|d| d.timestamp())
                    } else {
                        task.next_run_at.filter(|&due| due <= now)
                    };
                    if due.is_none() {
                        if task.next_run_at.is_none() || (startup && task.next_run_at.is_some_and(|next| next <= now)) {
                            task.next_run_at = schedule.next_after(instant).map(|d| d.timestamp());
                            store.update_scheduled_task(&task)?;
                        }
                        return Ok(None);
                    }
                    let due = due.unwrap();
                    let running = store.list_scheduled_runs(&task.id, usize::MAX)?.iter().any(|r| r.status == "running");
                    let run = ScheduledRun { id: run_id()?, task_id: task.id.clone(), due_at: due, started_at: now, finished_at: running.then_some(now), status: if running { "skipped" } else { "running" }.into(), delayed: startup, output: None, error: None };
                    store.insert_scheduled_run(&run)?;
                    task.next_run_at = schedule.next_after(instant).map(|d| d.timestamp());
                    store.update_scheduled_task(&task)?;
                    Ok((!running).then_some((task, run.id)))
                })?
            };
            if let Some((task, id)) = claimed {
                let executor = self.executor.clone();
                let store = self.store.clone();
                executions.spawn(async move {
                    let outcome = executor.run(task.clone()).await;
                    let finished = now.saturating_add(i64::try_from(started.elapsed().as_secs()).unwrap_or(i64::MAX));
                    let store = store.lock().map_err(|_| Error::InvalidState("schedule store lock poisoned".into()))?;
                    store.transaction(|store| {
                        match &outcome {
                            Ok(output) => store.finish_scheduled_run(&id, finished, "ok", Some(output), None)?,
                            Err(error) => store.finish_scheduled_run(&id, finished, "failed", None, Some(error))?,
                        }
                        match store.get_scheduled_task(&task.id) {
                            Ok(mut current) => { current.last_run_at = Some(now); store.update_scheduled_task(&current)?; }
                            Err(Error::NotFound { .. }) => (),
                            Err(error) => return Err(error),
                        }
                        Ok(())
                    })
                });
            }
        }
        while let Some(result) = executions.join_next().await {
            result.map_err(|e| Error::InvalidState(format!("scheduled execution task: {e}")))??;
        }
        Ok(())
    }
}

/// Runs passes independently so a long execution does not block other due times.
pub async fn run(store: Arc<Mutex<Store>>, mut stop: watch::Receiver<bool>) {
    let scheduler = Arc::new(Scheduler { store, executor: Arc::new(PendingExecutor) });
    let mut jobs = JoinSet::new();
    let mut startup = true;
    loop {
        if *stop.borrow() { break; }
        let now = Utc::now().timestamp();
        let s = scheduler.clone();
        jobs.spawn(async move { if let Err(e) = s.tick(now, startup).await { eprintln!("scheduler: {e}"); } });
        startup = false;
        let wait = scheduler.store.lock().ok().and_then(|store| store.list_scheduled_tasks().ok()).and_then(|tasks| tasks.into_iter().filter(|t| t.enabled).filter_map(|t| t.next_run_at).min()).map(|next| next.saturating_sub(now).max(1) as u64).unwrap_or(30).min(30);
        tokio::select! { _ = stop.changed() => break, _ = tokio::time::sleep(Duration::from_secs(wait)) => {} }
        while let Some(result) = jobs.try_join_next() { if let Err(e) = result { eprintln!("scheduler worker: {e}"); } }
    }
    while let Some(result) = jobs.join_next().await { if let Err(e) = result { eprintln!("scheduler worker: {e}"); } }
}
