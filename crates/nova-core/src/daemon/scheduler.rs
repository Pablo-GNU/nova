use crate::{services::schedule::{Schedule, DEFAULT_HORIZON}, storage::{Error, Result, ScheduledRun, ScheduledTask, Store}};
use chrono::{DateTime, Utc};
use std::{future::Future, pin::Pin, sync::{Arc, Mutex}, time::Duration};
use tokio::{sync::watch, task::JoinSet};

#[cfg(test)]
mod brain_executor_tests {
    use super::*;
    use crate::brain::client::BrainError;
    use std::collections::VecDeque;

    struct FakeBrain(Mutex<VecDeque<std::result::Result<String, BrainError>>>, Mutex<Vec<String>>);
    impl ScheduledBrain for FakeBrain {
        fn ask(&self, message: String, _timeout: Duration) -> Pin<Box<dyn Future<Output = std::result::Result<String, BrainError>> + Send + '_>> {
            self.1.lock().unwrap().push(message);
            let result = self.0.lock().unwrap().pop_front().unwrap_or(Err(BrainError::Busy));
            Box::pin(async move { result })
        }
    }
    fn task() -> ScheduledTask {
        ScheduledTask { id: "one".into(), name: "Noticias".into(), instruction: "Busca".into(), cron: "* * * * *".into(), enabled: true, deliver_ntfy: false, deliver_voice_device: None, deliver_conversation: true, created_at: 0, updated_at: 0, last_run_at: None, next_run_at: None }
    }
    #[tokio::test]
    async fn scheduled_brain_success_error_and_busy_retry() {
        for (answers, expected, calls) in [
            (vec![Ok("respuesta".into())], Ok("respuesta".into()), 1),
            (vec![Err(BrainError::Closed)], Err("brain connection closed".into()), 1),
            (vec![Err(BrainError::Busy), Ok("listo".into())], Ok("listo".into()), 2),
            (vec![Err(BrainError::Busy)], Err("el cerebro estuvo ocupado".into()), 0),
        ] {
            let brain = Arc::new(FakeBrain(Mutex::new(answers.into()), Mutex::new(Vec::new())));
            let executor = BrainExecutor { brain: brain.clone(), clock: Arc::new(|| 1_704_067_200), initial_backoff: Duration::from_millis(1), max_backoff: Duration::from_millis(1), retry_limit: Duration::from_millis(50), ask_timeout: Duration::from_secs(1) };
            assert_eq!(executor.run(task()).await, expected);
            let messages = brain.1.lock().unwrap();
            if calls == 0 { assert!(messages.len() >= 2); } else { assert_eq!(messages.len(), calls); }
            assert_eq!(messages[0], "[Tarea programada «Noticias» — 01/01 01:00 Madrid]\nBusca");
        }
    }
}

pub trait Executor: Send + Sync + 'static {
    fn run(&self, task: ScheduledTask) -> Pin<Box<dyn Future<Output = std::result::Result<String, String>> + Send + '_>>;
    fn deliver(&self, task: &ScheduledTask, _id: &str, _text: &str) -> Option<String> {
        task.deliver_voice_device.as_ref().map(|_| "voice: dispositivo no conectado".into())
    }
    fn attention_changed(&self, _item: &crate::storage::Attention, _resolved: Vec<i64>) {}
}

pub trait ScheduledBrain: Send + Sync + 'static {
    fn ask(&self, message: String, timeout: Duration) -> Pin<Box<dyn Future<Output = std::result::Result<String, crate::brain::client::BrainError>> + Send + '_>>;
}

pub struct BrainExecutor<B> {
    pub brain: Arc<B>,
    pub clock: Arc<dyn Fn() -> i64 + Send + Sync>,
    pub initial_backoff: Duration,
    pub max_backoff: Duration,
    pub retry_limit: Duration,
    pub ask_timeout: Duration,
}
impl<B: ScheduledBrain> Executor for BrainExecutor<B> {
    fn run(&self, task: ScheduledTask) -> Pin<Box<dyn Future<Output = std::result::Result<String, String>> + Send + '_>> {
        Box::pin(async move {
            use crate::brain::client::BrainError;
            let time = DateTime::from_timestamp((self.clock)(), 0).ok_or_else(|| "fecha de tarea inválida".to_string())?.with_timezone(&chrono_tz::Europe::Madrid);
            let message = format!("[Tarea programada «{}» — {} Madrid]\n{}", task.name, time.format("%d/%m %H:%M"), task.instruction);
            let deadline = tokio::time::Instant::now() + self.retry_limit;
            let mut delay = self.initial_backoff;
            loop {
                match self.brain.ask(message.clone(), self.ask_timeout).await {
                    Ok(text) => return Ok(text),
                    Err(BrainError::Busy) => {
                        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                        if remaining.is_zero() { return Err("el cerebro estuvo ocupado".into()); }
                        tokio::time::sleep(delay.min(remaining)).await;
                        if tokio::time::Instant::now() >= deadline { return Err("el cerebro estuvo ocupado".into()); }
                        delay = delay.saturating_mul(2).min(self.max_backoff);
                    }
                    Err(error) => return Err(error.to_string()),
                }
            }
        })
    }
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
            let claimed = (|| -> Result<_> {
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
                })
            })();
            let claimed = match claimed {
                Ok(claimed) => claimed,
                Err(error) => { eprintln!("scheduler: claim {}: {error}", candidate.id); continue; }
            };
            if let Some((task, id)) = claimed {
                let executor = self.executor.clone();
                let store = self.store.clone();
                executions.spawn(async move {
                    let outcome = executor.run(task.clone()).await;
                    if let Err(error) = &outcome { eprintln!("scheduler: execution {}: {error}", task.id); }
                    let finished = now.saturating_add(i64::try_from(started.elapsed().as_secs()).unwrap_or(i64::MAX));
                    let store_guard = store.lock().map_err(|_| Error::InvalidState("schedule store lock poisoned".into()))?;
                    let mut attention = None;
                    let mut resolved = Vec::new();
                    let finish_result = store_guard.transaction(|store| {
                        match &outcome {
                            Ok(output) => store.finish_scheduled_run(&id, finished, "ok", Some(output), None)?,
                            Err(error) => store.finish_scheduled_run(&id, finished, "failed", None, Some(error))?,
                        }
                        if task.deliver_ntfy {
                            let marker = format!("nova.schedule.task:{}", task.id);
                            for old in store.list_attention(true)? {
                                if old.node == "nova" && old.cwd == marker && matches!(old.kind.as_str(), "finished" | "failed") {
                                    let old = store.resolve_attention(old.id, "cleared", finished)?;
                                    resolved.push(old.id);
                                    crate::daemon::serve::audit_attention(store, &old, "core", "attention.resolve", None, finished)?;
                                }
                            }
                            let text = match &outcome { Ok(text) | Err(text) => text };
                            let item = crate::storage::Attention {
                                id: 0, node: "nova".into(), session: format!("nova.schedule:{id}"),
                                kind: if outcome.is_ok() { "finished" } else { "failed" }.into(), title: task.name.clone(),
                                cwd: marker, detail: Some(text.chars().take(300).collect()), question_id: None, options: None,
                                since: finished, created_at: finished, updated_at: finished, resolved_at: None, resolution: None,
                            };
                            let (item, created) = store.upsert_attention(&item)?;
                            if created { crate::daemon::serve::audit_attention(store, &item, "core", "attention.create", None, finished)?; }
                            attention = Some(item);
                        }
                        match store.get_scheduled_task(&task.id) {
                            Ok(mut current) => { current.last_run_at = Some(now); store.update_scheduled_task(&current)?; }
                            Err(Error::NotFound { .. }) => (),
                            Err(error) => return Err(error),
                        }
                        Ok(())
                    });
                    if let Err(error) = finish_result {
                        eprintln!("scheduler: finish {}: {error}", task.id);
                        if let Err(retry_error) = store_guard.finish_scheduled_run(&id, finished, "failed", None, Some(&error.to_string())) {
                            eprintln!("scheduler: mark run {id} failed: {retry_error}");
                        }
                        return Err(error);
                    }
                    drop(store_guard);
                    if let Some(item) = attention { executor.attention_changed(&item, resolved); }
                    let text = match &outcome { Ok(text) | Err(text) => text };
                    if let Some(note) = executor.deliver(&task, &id, text) {
                        let store = store.lock().map_err(|_| Error::InvalidState("schedule store lock poisoned".into()))?;
                        store.append_scheduled_run_note(&id, &note)?;
                    }
                    Ok::<(), Error>(())
                });
            }
        }
        while let Some(result) = executions.join_next().await {
            match result {
                Ok(Ok(())) => (),
                Ok(Err(error)) => eprintln!("scheduler: execution: {error}"),
                Err(error) => eprintln!("scheduler: execution task: {error}"),
            }
        }
        Ok(())
    }
}

/// Runs startup catch-up and periodic passes sequentially.
pub async fn run<E: Executor>(store: Arc<Mutex<Store>>, executor: Arc<E>, stop: watch::Receiver<bool>, wake: Arc<tokio::sync::Notify>) {
    let scheduler = Scheduler { store, executor };
    run_with_wake(scheduler, || Utc::now().timestamp(), stop, wake).await;
}

pub async fn run_with_clock<E: Executor>(scheduler: Scheduler<E>, clock: impl Fn() -> i64, stop: watch::Receiver<bool>) {
    run_with_wake(scheduler, clock, stop, Arc::new(tokio::sync::Notify::new())).await;
}

async fn run_with_wake<E: Executor>(scheduler: Scheduler<E>, clock: impl Fn() -> i64, mut stop: watch::Receiver<bool>, wake: Arc<tokio::sync::Notify>) {
    let mut startup = true;
    loop {
        if *stop.borrow() { break; }
        if let Err(e) = scheduler.tick(clock(), startup).await { eprintln!("scheduler: {e}"); }
        startup = false;
        let now = clock();
        let wait = scheduler.store.lock().ok().and_then(|store| store.list_scheduled_tasks().ok()).and_then(|tasks| tasks.into_iter().filter(|t| t.enabled).filter_map(|t| t.next_run_at).min()).map(|next| next.saturating_sub(now).max(1) as u64).unwrap_or(30).min(30);
        tokio::select! { _ = stop.changed() => break, _ = wake.notified() => {}, _ = tokio::time::sleep(Duration::from_secs(wait)) => {} }
    }
}
