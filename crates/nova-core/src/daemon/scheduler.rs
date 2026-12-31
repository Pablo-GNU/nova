use crate::{services::schedule::{Schedule, DEFAULT_HORIZON}, storage::{Error, Result, ScheduledRun, ScheduledTask, Store}};
use chrono::{DateTime, Utc};
use std::{collections::HashSet, future::Future, pin::Pin, sync::{Arc, Mutex}, time::Duration};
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
        ScheduledTask { id: "one".into(), name: "Noticias".into(), instruction: "Busca".into(), cron: "* * * * *".into(), enabled: true, deliver_ntfy: false, deliver_voice_device: None, voice_targets: vec![], deliver_conversation: true, created_at: 0, updated_at: 0, last_run_at: None, next_run_at: None }
    }
    struct BlockingExecutor { started: Arc<tokio::sync::Notify>, second: Arc<tokio::sync::Notify> }
    impl Executor for BlockingExecutor {
        fn run(&self, task: ScheduledTask) -> Pin<Box<dyn Future<Output = std::result::Result<String, String>> + Send + '_>> {
            Box::pin(async move {
                if task.id == "one" {
                    self.started.notify_one();
                    std::future::pending::<()>().await;
                } else { self.second.notify_one(); }
                Ok("done".into())
            })
        }
    }

    #[tokio::test]
    async fn scheduler_voice_group_resolution_failures_preserve_delivery() {
        use nova_proto::VoiceTarget;
        struct Fake(Mutex<Vec<ScheduledTask>>);
        impl Executor for Fake {
            fn run(&self, _: ScheduledTask) -> Pin<Box<dyn Future<Output = std::result::Result<String, String>> + Send + '_>> { Box::pin(async { Ok("news".into()) }) }
            fn deliver(&self, task: &ScheduledTask, _: &str, _: &str) -> Option<String> { self.0.lock().unwrap().push(task.clone()); None }
        }
        for (group_json, targets, expected, note) in [
            (Some("bad"), vec![VoiceTarget::Group("g".into()), VoiceTarget::Device("d".into())], vec![VoiceTarget::Device("d".into())], Some("voz: no se pudieron leer los grupos")),
            (Some("bad"), vec![VoiceTarget::Device("d".into())], vec![VoiceTarget::Device("d".into())], None),
            (Some("[]"), vec![VoiceTarget::Group("g".into())], vec![], Some("voz: el grupo Sala no tiene dispositivos")),
            (None, vec![VoiceTarget::Group("g".into())], vec![], Some("voz: el grupo g no tiene dispositivos")),
        ] {
            let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
            let mut task = task(); task.next_run_at = Some(1_700_000_100); task.deliver_ntfy = true; task.set_voice_targets(targets);
            { let db = store.lock().unwrap(); db.create_scheduled_task(&task).unwrap();
              if let Some(json) = group_json { db.conn.execute("INSERT INTO voice_groups(id,name,devices_json,updated_at) VALUES ('g','Sala',?1,0)", [json]).unwrap(); } }
            let executor = Arc::new(Fake(Mutex::new(Vec::new())));
            Scheduler { store: store.clone(), executor: executor.clone() }.tick(1_700_000_100, false).await.unwrap();
            let deliveries = executor.0.lock().unwrap(); assert_eq!(deliveries.len(), 1); assert_eq!(deliveries[0].voice_targets, expected); assert!(deliveries[0].deliver_ntfy && deliveries[0].deliver_conversation);
            let db = store.lock().unwrap(); let run = db.list_scheduled_runs("one", 1).unwrap().remove(0); assert_eq!(run.status, "ok"); assert_eq!(run.error.as_deref(), note);
        }
    }

    #[tokio::test]
    async fn scheduling_passes_remain_independent_with_blocked_execution() {
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let mut first = task();
        first.next_run_at = Some(1_700_000_100);
        store.lock().unwrap().create_scheduled_task(&first).unwrap();
        let started = Arc::new(tokio::sync::Notify::new());
        let second = Arc::new(tokio::sync::Notify::new());
        let scheduler = Scheduler { store: store.clone(), executor: Arc::new(BlockingExecutor { started: started.clone(), second: second.clone() }) };
        let (stop_tx, stop) = watch::channel(false);
        let active = Arc::new(Mutex::new(HashSet::new()));
        let mut executions = JoinSet::new();
        scheduler.start_tick(1_700_000_100, false, &mut executions, active.clone(), stop.clone()).unwrap();
        tokio::time::timeout(Duration::from_secs(2), started.notified()).await.unwrap();
        let mut next = task();
        next.id = "two".into();
        next.next_run_at = Some(1_700_000_101);
        store.lock().unwrap().create_scheduled_task(&next).unwrap();
        scheduler.start_tick(1_700_000_101, false, &mut executions, active, stop).unwrap();
        tokio::time::timeout(Duration::from_secs(2), second.notified()).await.unwrap();
        assert!(tokio::time::timeout(Duration::from_secs(2), executions.join_next()).await.unwrap().unwrap().unwrap().is_ok());
        stop_tx.send(true).unwrap();
        assert!(tokio::time::timeout(Duration::from_secs(2), executions.join_next()).await.unwrap().unwrap().unwrap().is_ok());
        let store = store.lock().unwrap();
        let blocked = store.list_scheduled_runs("one", 1).unwrap().remove(0);
        assert_eq!(blocked.status, "failed");
        assert_eq!(blocked.error.as_deref(), Some("interrumpida al apagar"));
        let completed = store.list_scheduled_runs("two", 1).unwrap().remove(0);
        assert_eq!(completed.status, "ok");
        assert_eq!(completed.output.as_deref(), Some("done"));
    }

    #[tokio::test]
    async fn loop_wakes_for_new_task_and_interrupts_blocked_run_on_stop() {
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let now = Utc::now().timestamp();
        let mut first = task();
        first.created_at = now - 120;
        first.next_run_at = Some(now);
        store.lock().unwrap().create_scheduled_task(&first).unwrap();
        let started = Arc::new(tokio::sync::Notify::new());
        let second = Arc::new(tokio::sync::Notify::new());
        let executor = Arc::new(BlockingExecutor { started: started.clone(), second: second.clone() });
        let (stop_tx, stop) = watch::channel(false);
        let wake = Arc::new(tokio::sync::Notify::new());
        let worker = tokio::spawn(run_with_wake(Scheduler { store: store.clone(), executor }, move || now, stop, wake.clone()));
        tokio::time::timeout(Duration::from_secs(2), started.notified()).await.unwrap();
        let mut next = task();
        next.id = "two".into();
        next.created_at = now;
        next.next_run_at = Some(now);
        store.lock().unwrap().create_scheduled_task(&next).unwrap();
        wake.notify_one();
        tokio::time::timeout(Duration::from_secs(2), second.notified()).await.expect("second task did not run");
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if store.lock().unwrap().list_scheduled_runs("two", 10).unwrap().first().is_some_and(|run| run.status == "ok") { break; }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.unwrap();
        stop_tx.send(true).unwrap();
        tokio::time::timeout(Duration::from_secs(2), worker).await.unwrap().unwrap();
        let store = store.lock().unwrap();
        let first = store.list_scheduled_runs("one", 10).unwrap();
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].status, "failed");
        assert_eq!(first[0].error.as_deref(), Some("interrumpida al apagar"));
        let second = store.list_scheduled_runs("two", 10).unwrap();
        assert_eq!(second.len(), 1);
        assert_eq!(second[0].status, "ok");
        assert_eq!(second[0].output.as_deref(), Some("done"));
    }

    #[test]
    fn scheduler_manual_runs_take_replace_bound_and_expiry() {
        let runs = ManualRuns::new();
        let now = std::time::Instant::now();
        runs.add_at("first", Some("old"), now);
        runs.add_at("first", Some("new"), now);
        assert_eq!(runs.take_at("first", now), Some(Some("new".into())));
        assert_eq!(runs.take_at("first", now), None);
        for i in 0..65 { runs.add_at(&format!("task-{i}"), None, now); }
        assert_eq!(runs.take_at("task-0", now), None);
        assert_eq!(runs.take_at("task-1", now), Some(None));
        assert_eq!(runs.take_at("task-2", now + Duration::from_secs(901)), None);
        let earlier = runs.add("token-task", Some("earlier"));
        let _later = runs.add("token-task", Some("later"));
        runs.rollback(earlier);
        assert_eq!(runs.take("token-task"), Some(Some("later".into())));
    }

    #[tokio::test]
    async fn scheduler_manual_no_news_delivers_but_normal_is_silent() {
        struct Fake { manual: bool, deliveries: Mutex<Vec<(bool, String)>> }
        impl Executor for Fake {
            fn run(&self, _: ScheduledTask) -> Pin<Box<dyn Future<Output = std::result::Result<String, String>> + Send + '_>> { Box::pin(async { Ok("SIN_NOVEDADES".into()) }) }
            fn take_manual(&self, _: &str) -> Option<Option<String>> { self.manual.then(|| Some("requester".into())) }
            fn deliver(&self, _: &ScheduledTask, _: &str, text: &str) -> Option<String> { self.deliveries.lock().unwrap().push((false, text.into())); None }
            fn deliver_manual(&self, _: &ScheduledTask, _: &str, text: &str, requester: Option<&str>) -> Option<String> { assert_eq!(requester, Some("requester")); self.deliveries.lock().unwrap().push((true, text.into())); None }
        }
        for manual in [true, false] {
            let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
            let mut task = task(); task.next_run_at = Some(1_700_000_100);
            store.lock().unwrap().create_scheduled_task(&task).unwrap();
            let executor = Arc::new(Fake { manual, deliveries: Mutex::new(Vec::new()) });
            Scheduler { store, executor: executor.clone() }.tick(1_700_000_100, false).await.unwrap();
            assert_eq!(*executor.deliveries.lock().unwrap(), if manual { vec![(true, "Sin novedades.".into())] } else { vec![] });
        }
    }

    #[tokio::test]
    async fn scheduler_silent_success_resolves_failure_notice() {
        struct Fake(Mutex<VecDeque<std::result::Result<String, String>>>, Mutex<Vec<(Option<i64>, Vec<i64>)>>);
        impl Executor for Fake {
            fn run(&self, _: ScheduledTask) -> Pin<Box<dyn Future<Output = std::result::Result<String, String>> + Send + '_>> {
                let result = self.0.lock().unwrap().pop_front().unwrap();
                Box::pin(async move { result })
            }
            fn attention_changed(&self, item: Option<&crate::storage::Attention>, resolved: Vec<i64>) {
                self.1.lock().unwrap().push((item.map(|item| item.id), resolved));
            }
        }
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let mut task = task(); task.deliver_ntfy = true; task.next_run_at = Some(1_700_000_100);
        store.lock().unwrap().create_scheduled_task(&task).unwrap();
        let executor = Arc::new(Fake(Mutex::new(vec![Err("error".into()), Ok("SIN_NOVEDADES".into()), Ok("SIN_NOVEDADES".into())].into()), Mutex::new(Vec::new())));
        let scheduler = Scheduler { store: store.clone(), executor: executor.clone() };
        scheduler.tick(1_700_000_100, false).await.unwrap();
        let notices = store.lock().unwrap().list_attention(true).unwrap();
        assert_eq!(notices.len(), 1);
        let failed_id = notices[0].id;
        assert_eq!(*executor.1.lock().unwrap(), vec![(Some(failed_id), vec![])]);
        executor.1.lock().unwrap().clear();
        task = store.lock().unwrap().get_scheduled_task("one").unwrap();
        task.deliver_ntfy = false;
        store.lock().unwrap().update_scheduled_task(&task).unwrap();
        scheduler.tick(1_700_000_160, false).await.unwrap();
        assert!(store.lock().unwrap().list_attention(true).unwrap().is_empty());
        let notices = store.lock().unwrap().list_attention(false).unwrap();
        assert_eq!(notices.len(), 1);
        assert!(notices[0].resolved_at.is_some());
        assert_eq!(*executor.1.lock().unwrap(), vec![(None, vec![failed_id])]);
        executor.1.lock().unwrap().clear();
        scheduler.tick(1_700_000_220, false).await.unwrap();
        assert!(executor.1.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn scheduler_silent_success_preserves_finished_notice() {
        struct Fake(Mutex<VecDeque<&'static str>>);
        impl Executor for Fake {
            fn run(&self, _: ScheduledTask) -> Pin<Box<dyn Future<Output = std::result::Result<String, String>> + Send + '_>> {
                let answer = self.0.lock().unwrap().pop_front().unwrap();
                Box::pin(async move { Ok(answer.into()) })
            }
        }
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let mut task = task(); task.deliver_ntfy = true; task.next_run_at = Some(1_700_000_100);
        store.lock().unwrap().create_scheduled_task(&task).unwrap();
        let scheduler = Scheduler { store: store.clone(), executor: Arc::new(Fake(Mutex::new(vec!["Noticias", "SIN_NOVEDADES", "Más noticias"].into()))) };
        scheduler.tick(1_700_000_100, false).await.unwrap();
        let original = store.lock().unwrap().list_attention(true).unwrap().remove(0);
        assert_eq!(original.kind, "finished");
        scheduler.tick(1_700_000_160, false).await.unwrap();
        assert_eq!(store.lock().unwrap().list_attention(true).unwrap()[0].id, original.id);
        scheduler.tick(1_700_000_220, false).await.unwrap();
        let open = store.lock().unwrap().list_attention(true).unwrap();
        assert_eq!(open.len(), 1);
        assert_ne!(open[0].id, original.id);
        assert_eq!(open[0].detail.as_deref(), Some("Más noticias"));
    }

    #[tokio::test]
    async fn scheduler_blank_answer_records_and_delivers_only_manual() {
        struct Fake { manual: bool, deliveries: Mutex<Vec<String>> }
        impl Executor for Fake {
            fn run(&self, _: ScheduledTask) -> Pin<Box<dyn Future<Output = std::result::Result<String, String>> + Send + '_>> { Box::pin(async { Ok(" \n ".into()) }) }
            fn take_manual(&self, _: &str) -> Option<Option<String>> { self.manual.then_some(None) }
            fn deliver(&self, _: &ScheduledTask, _: &str, text: &str) -> Option<String> { self.deliveries.lock().unwrap().push(text.into()); None }
        }
        for manual in [true, false] {
            let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
            let mut task = task(); task.next_run_at = Some(1_700_000_100);
            store.lock().unwrap().create_scheduled_task(&task).unwrap();
            let executor = Arc::new(Fake { manual, deliveries: Mutex::new(Vec::new()) });
            Scheduler { store: store.clone(), executor: executor.clone() }.tick(1_700_000_100, false).await.unwrap();
            assert_eq!(store.lock().unwrap().list_scheduled_runs("one", 1).unwrap()[0].output.as_deref(), Some("La tarea ha terminado sin decir nada."));
            assert_eq!(*executor.deliveries.lock().unwrap(), if manual { vec!["La tarea ha terminado sin decir nada.".to_owned()] } else { vec![] });
        }
    }

    #[test]
    fn scheduler_unicode_punctuation_marker() {
        for punctuation in ['«', '»', '“', '”', '‘', '’', '–', '—', '•', '·', '…', '¡', '¿'] {
            let answer = format!("{punctuation}SIN_NOVEDADES{punctuation}");
            assert_eq!(notice_outcome(&answer, false), ("Sin novedades".into(), None), "{answer}");
            assert_eq!(notice_outcome(&answer, true), ("Sin novedades".into(), Some("Sin novedades.".into())), "{answer}");
        }
    }

    #[test]
    fn scheduler_notice_outcomes() {
        for marker in ["SIN_NOVEDADES", " sin_novedades. ", "`\"Sin_Novedades.\"`", "'SIN_NOVEDADES'.", "**SIN_NOVEDADES**", "_SIN_NOVEDADES_", "- SIN_NOVEDADES", "> SIN_NOVEDADES", "# SIN_NOVEDADES", "[SIN_NOVEDADES]\n: -"] {
            assert_eq!(notice_outcome(marker, false), ("Sin novedades".into(), None), "{marker}");
            assert_eq!(notice_outcome(marker, true), ("Sin novedades".into(), Some("Sin novedades.".into())), "{marker}");
        }
        for (answer, expected) in [
            ("Hay correos urgentes. SIN_NOVEDADES", "Hay correos urgentes."),
            ("SIN_NOVEDADES\n🚨", "🚨"),
            ("No hay correos nuevos: SIN_NOVEDADES", "No hay correos nuevos"),
            ("SIN_NOVEDADES\nHay noticias", "Hay noticias"),
            ("Marcador: sin_novedades\nHay noticias", "Marcador\nHay noticias"),
            ("SIN_NOVEDADES\nPrimera noticia\nSegunda noticia", "Primera noticia\nSegunda noticia"),
            ("Primera noticia **SIN_NOVEDADES** y segunda noticia\nMás información", "Primera noticia y segunda noticia\nMás información"),
            ("Hay noticias", "Hay noticias"),
        ] {
            assert_eq!(notice_outcome(answer, false), (expected.into(), Some(expected.into())));
        }
        let long = format!("{} SIN_NOVEDADES noticia", "Noticias ".repeat(15));
        let expected = format!("{} noticia", "Noticias ".repeat(15).trim_end());
        assert_eq!(notice_outcome(&long, false), (expected.clone(), Some(expected)));
        assert_eq!(notice_outcome("", false), ("La tarea ha terminado sin decir nada.".into(), None));
    }

    #[tokio::test]
    async fn scheduled_brain_success_error_and_busy_retry() {
        for (answers, expected, calls) in [
            (vec![Ok("respuesta".into())], Ok("respuesta".into()), 1),
            (vec![Err(BrainError::Closed)], Err("brain connection closed".into()), 1),
            (vec![Err(BrainError::Busy), Ok("listo".into())], Ok("listo".into()), 2),
            (vec![Err(BrainError::Preempted), Ok("listo".into())], Ok("listo".into()), 2),
            (vec![Err(BrainError::Busy)], Err("el cerebro estuvo ocupado".into()), 0),
        ] {
            let brain = Arc::new(FakeBrain(Mutex::new(answers.into()), Mutex::new(Vec::new())));
            let executor = BrainExecutor { brain: brain.clone(), clock: Arc::new(|| 1_704_067_200), initial_backoff: Duration::from_millis(1), max_backoff: Duration::from_millis(1), retry_limit: Duration::from_millis(50), ask_timeout: Duration::from_secs(1) };
            assert_eq!(executor.run(task()).await, expected);
            let messages = brain.1.lock().unwrap();
            if calls == 0 { assert!(messages.len() >= 2); } else { assert_eq!(messages.len(), calls); }
            assert_eq!(messages[0], "[Tarea programada «Noticias» — 01/01 01:00 Europe/Madrid]\nBusca\n\n[Si esta tarea solo sirve para avisar de novedades y ahora no hay ninguna (por ejemplo, cero elementos nuevos), responde exactamente SIN_NOVEDADES. En cualquier otro caso responde con normalidad.]");
        }
    }
}

/// Requester of runs started by hand, kept in memory until the scheduler starts them.
type ManualEntry = (String, Option<String>, std::time::Instant, Arc<()>);
pub(crate) struct ManualToken { marker: Arc<()>, previous: Option<ManualEntry> }
pub(crate) struct ManualRuns(Mutex<Vec<ManualEntry>>);
impl ManualRuns {
    pub(crate) const fn new() -> Self { Self(Mutex::new(Vec::new())) }
    pub(crate) fn add(&self, task: &str, requester: Option<&str>) -> ManualToken { self.add_at(task, requester, std::time::Instant::now()) }
    fn add_at(&self, task: &str, requester: Option<&str>, now: std::time::Instant) -> ManualToken {
        let mut runs = self.0.lock().unwrap_or_else(|e| e.into_inner());
        runs.retain(|(_, _, time, _)| now.saturating_duration_since(*time) < Duration::from_secs(900));
        let previous = runs.iter().position(|(id, _, _, _)| id == task).map(|index| runs.remove(index));
        if runs.len() >= 64 { runs.remove(0); }
        let marker = Arc::new(());
        runs.push((task.into(), requester.map(str::to_owned), now, marker.clone()));
        ManualToken { marker, previous }
    }
    pub(crate) fn rollback(&self, token: ManualToken) {
        let mut runs = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(index) = runs.iter().position(|(_, _, _, marker)| Arc::ptr_eq(marker, &token.marker)) {
            runs.remove(index);
            if let Some(previous) = token.previous {
                if previous.2.elapsed() < Duration::from_secs(900) { runs.insert(0, previous); }
            }
        }
    }
    pub(crate) fn take(&self, task: &str) -> Option<Option<String>> { self.take_at(task, std::time::Instant::now()) }
    fn take_at(&self, task: &str, now: std::time::Instant) -> Option<Option<String>> {
        let mut runs = self.0.lock().unwrap_or_else(|e| e.into_inner());
        runs.retain(|(_, _, time, _)| now.saturating_duration_since(*time) < Duration::from_secs(900));
        runs.iter().position(|(id, _, _, _)| id == task).map(|index| runs.remove(index).1)
    }
}
pub(crate) static MANUAL_RUNS: ManualRuns = ManualRuns::new();
pub(crate) static MANUAL_REGISTRATION_LOCK: Mutex<()> = Mutex::new(());

pub trait Executor: Send + Sync + 'static {
    fn take_manual(&self, _task_id: &str) -> Option<Option<String>> { None }
    fn deliver_manual(&self, task: &ScheduledTask, id: &str, text: &str, _requester: Option<&str>) -> Option<String> { self.deliver(task, id, text) }
    fn run(&self, task: ScheduledTask) -> Pin<Box<dyn Future<Output = std::result::Result<String, String>> + Send + '_>>;
    fn deliver(&self, task: &ScheduledTask, _id: &str, _text: &str) -> Option<String> {
        (!task.voice_targets.is_empty()).then(|| "voice: dispositivo no conectado".into())
    }
    fn attention_changed(&self, _item: Option<&crate::storage::Attention>, _resolved: Vec<i64>) {}
    /// Notify consumers after a persisted schedule or run change.
    fn schedule_changed(&self) {}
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
            let tz = crate::services::time_zone::current();
            let time = DateTime::from_timestamp((self.clock)(), 0).ok_or_else(|| "fecha de tarea inválida".to_string())?.with_timezone(&tz);
            let message = format!("[Tarea programada «{}» — {} {}]\n{}\n\n[Si esta tarea solo sirve para avisar de novedades y ahora no hay ninguna (por ejemplo, cero elementos nuevos), responde exactamente SIN_NOVEDADES. En cualquier otro caso responde con normalidad.]", task.name, time.format("%d/%m %H:%M"), tz.name(), task.instruction);
            let deadline = tokio::time::Instant::now() + self.retry_limit;
            let mut delay = self.initial_backoff;
            loop {
                match self.brain.ask(message.clone(), self.ask_timeout).await {
                    Ok(text) => return Ok(text),
                    Err(BrainError::Busy | BrainError::Preempted) => {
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

fn notice_outcome(answer: &str, manual: bool) -> (String, Option<String>) {
    let no_news = || ("Sin novedades".into(), manual.then(|| "Sin novedades.".into()));
    if answer.trim().is_empty() {
        let text = "La tarea ha terminado sin decir nada.".to_owned();
        return (text.clone(), manual.then_some(text));
    }
    let marker = "SIN_NOVEDADES";
    let upper = answer.to_ascii_uppercase();
    if !upper.contains(marker) {
        return (answer.to_owned(), (!answer.trim().is_empty()).then(|| answer.to_owned()));
    }
    let mut lines = Vec::new();
    for line in answer.lines() {
        let mut text = line.to_owned();
        let mut changed = false;
        while let Some(index) = text.to_ascii_uppercase().find(marker) {
            let start = text[..index].trim_end_matches(['*', '_', '`']).len();
            let end = index + marker.len() + (text[index + marker.len()..].len() - text[index + marker.len()..].trim_start_matches(['*', '_', '`']).len());
            text.replace_range(start..end, "");
            changed = true;
        }
        if changed {
            while text.contains("  ") { text = text.replace("  ", " "); }
            for brackets in ["()", "[]", "{}", "( )", "[ ]", "{ }"] { text = text.replace(brackets, ""); }
            while text.contains("  ") { text = text.replace("  ", " "); }
            text = text.trim().trim_end_matches([ ':', '-' ]).trim_end().to_owned();
        }
        if !text.trim().is_empty() { lines.push(text); }
    }
    let text = lines.join("\n").trim().to_owned();
    if text.chars().all(|c| c.is_whitespace() || c.is_ascii_punctuation() || matches!(c, '«' | '»' | '“' | '”' | '‘' | '’' | '–' | '—' | '•' | '·' | '…' | '¡' | '¿')) { return no_news(); }
    (text.clone(), Some(text))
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
        let (_stop_tx, stop) = watch::channel(false);
        let mut executions = JoinSet::new();
        let active = Arc::new(Mutex::new(HashSet::new()));
        self.start_tick(now, startup, &mut executions, active, stop)?;
        while let Some(result) = executions.join_next().await { log_execution(result); }
        Ok(())
    }

    fn start_tick(&self, now: i64, startup: bool, executions: &mut JoinSet<Result<()>>, active: Arc<Mutex<HashSet<String>>>, stop: watch::Receiver<bool>) -> Result<()> {
        let instant = timestamp(now)?;
        let started = tokio::time::Instant::now();
        let mut recovered = false;
        let tasks = {
            let store = self.store.lock().map_err(|_| Error::InvalidState("schedule store lock poisoned".into()))?;
            store.transaction(|store| {
                let tasks = store.list_scheduled_tasks()?;
                if startup {
                    for task in &tasks {
                        for id in store.list_running_run_ids(&task.id)? {
                            store.finish_scheduled_run(&id, now, "failed", None, Some("ejecución interrumpida por reinicio"))?;
                            recovered = true;
                        }
                    }
                }
                Ok(tasks)
            })?
        };
        if recovered { self.executor.schedule_changed(); }
        for candidate in tasks {
            let mut skipped = false;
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
                    let running = store.has_running_run(&task.id)?;
                    let run = ScheduledRun { id: run_id()?, task_id: task.id.clone(), due_at: due, started_at: now, finished_at: running.then_some(now), status: if running { "skipped" } else { "running" }.into(), delayed: startup, output: None, error: None };
                    store.insert_scheduled_run(&run)?;
                    skipped = running;
                    task.next_run_at = schedule.next_after(instant).map(|d| d.timestamp());
                    store.update_scheduled_task(&task)?;
                    Ok((!running).then_some((task, run.id)))
                })
            })();
            let claimed = match claimed {
                Ok(claimed) => claimed,
                Err(error) => { eprintln!("scheduler: claim {}: {error}", candidate.id); continue; }
            };
            if skipped { self.executor.schedule_changed(); }
            if let Some((task, id)) = claimed {
                let manual = self.executor.take_manual(&task.id);
                let executor = self.executor.clone();
                let store = self.store.clone();
                let active = active.clone();
                let mut stop = stop.clone();
                active.lock().unwrap().insert(id.clone());
                executions.spawn(async move {
                    let run_id = id.clone();
                    let result = async {
                    let outcome = tokio::select! {
                        biased;
                        _ = stop.wait_for(|stopped| *stopped) => Err("interrumpida al apagar".to_string()),
                        result = executor.run(task.clone()) => result,
                    };
                    if let Err(error) = &outcome { eprintln!("scheduler: execution {}: {error}", task.id); }
                    let (outcome, delivery) = match outcome {
                        Ok(text) => { let (output, delivery) = notice_outcome(&text, manual.is_some()); (Ok(output), delivery) },
                        Err(error) => (Err(error.clone()), Some(error)),
                    };
                    let finished = now.saturating_add(i64::try_from(started.elapsed().as_secs()).unwrap_or(i64::MAX));
                    let store_guard = store.lock().map_err(|_| Error::InvalidState("schedule store lock poisoned".into()))?;
                    let mut attention = None;
                    let mut resolved = Vec::new();
                    let finish_result = store_guard.transaction(|store| {
                        match &outcome {
                            Ok(output) => store.finish_scheduled_run(&id, finished, "ok", Some(output), None)?,
                            Err(error) => store.finish_scheduled_run(&id, finished, "failed", None, Some(error))?,
                        }
                        {
                            let marker = format!("nova.schedule.task:{}", task.id);
                            for old in store.list_attention(true)? {
                                if old.node == "nova" && old.cwd == marker && (old.kind == "failed" || (old.kind == "finished" && task.deliver_ntfy && delivery.is_some())) {
                                    let old = store.resolve_attention(old.id, "cleared", finished)?;
                                    resolved.push(old.id);
                                    crate::daemon::serve::audit_attention(store, &old, "core", "attention.resolve", None, finished)?;
                                }
                            }
                            if task.deliver_ntfy && delivery.is_some() {
                            let text = match &outcome { Ok(text) | Err(text) => text };
                            let item = crate::storage::Attention { question: None,
                                id: 0, node: "nova".into(), session: format!("nova.schedule:{id}"),
                                kind: if outcome.is_ok() { "finished" } else { "failed" }.into(), title: task.name.clone(),
                                cwd: marker, detail: Some(text.chars().take(300).collect()), question_id: None, options: None,
                                since: finished, created_at: finished, updated_at: finished, resolved_at: None, resolution: None,
                            };
                            let (item, created) = store.upsert_attention(&item)?;
                            if created { crate::daemon::serve::audit_attention(store, &item, "core", "attention.create", None, finished)?; }
                            attention = Some(item);
                            }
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
                        let retried = store_guard.finish_scheduled_run(&id, finished, "failed", None, Some(&error.to_string()));
                        if let Err(retry_error) = &retried { eprintln!("scheduler: mark run {id} failed: {retry_error}"); }
                        drop(store_guard);
                        if retried.is_ok() { executor.schedule_changed(); }
                        return Err(error);
                    }
                    drop(store_guard);
                    if attention.is_some() || !resolved.is_empty() { executor.attention_changed(attention.as_ref(), resolved); }
                    let mut delivery_task = task.clone();
                    let mut notes = Vec::new();
                    let has_groups = task.voice_targets.iter().any(|target| matches!(target, nova_proto::VoiceTarget::Group(_)));
                    let groups = if has_groups {
                        match store.lock().map_err(|_| Error::InvalidState("schedule store lock poisoned".into())).and_then(|store| crate::services::voice_groups::list(&store)) {
                            Ok(groups) => Some(groups),
                            Err(error) => { eprintln!("scheduler: voice groups: {error}"); notes.push("voz: no se pudieron leer los grupos".to_owned()); None }
                        }
                    } else { Some(Vec::new()) };
                    let members = groups.as_ref().map(|groups| groups.iter().map(|group| (group.id.clone(), group.devices.clone())).collect()).unwrap_or_default();
                    let devices = crate::services::schedule_store::resolve_voice_devices(&task.voice_targets, &members);
                    if devices.is_empty() && delivery.is_some() {
                        if let Some(groups) = &groups {
                            for target in &task.voice_targets {
                                if let nova_proto::VoiceTarget::Group(id) = target {
                                    let name = groups.iter().find(|group| &group.id == id).map_or(id.as_str(), |group| group.name.as_str());
                                    notes.push(format!("voz: el grupo {name} no tiene dispositivos"));
                                }
                            }
                        }
                    }
                    delivery_task.set_voice_targets(devices.into_iter().map(nova_proto::VoiceTarget::Device).collect());
                    if let Some(note) = delivery.as_deref().and_then(|text| match &manual { Some(requester) => executor.deliver_manual(&delivery_task, &id, text, requester.as_deref()), None => executor.deliver(&delivery_task, &id, text) }) { notes.push(note); }
                    let note_result = if notes.is_empty() { Ok(()) } else {
                        store.lock().map_err(|_| Error::InvalidState("schedule store lock poisoned".into())).and_then(|store| store.append_scheduled_run_note(&id, &notes.join("\n")))
                    };
                    executor.schedule_changed();
                    note_result
                    }.await;
                    active.lock().unwrap().remove(&run_id);
                    result
                });
            }
        }
        Ok(())
    }
}

fn log_execution(result: std::result::Result<Result<()>, tokio::task::JoinError>) {
    match result {
        Ok(Ok(())) => (),
        Ok(Err(error)) => eprintln!("scheduler: execution: {error}"),
        Err(error) => eprintln!("scheduler: execution task: {error}"),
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
    let mut executions = JoinSet::new();
    let active = Arc::new(Mutex::new(HashSet::new()));
    loop {
        if *stop.borrow() { break; }
        if let Err(e) = scheduler.start_tick(clock(), startup, &mut executions, active.clone(), stop.clone()) { eprintln!("scheduler: {e}"); }
        startup = false;
        let now = clock();
        let wait = scheduler.store.lock().ok().and_then(|store| store.list_scheduled_tasks().ok()).and_then(|tasks| tasks.into_iter().filter(|t| t.enabled).filter_map(|t| t.next_run_at).min()).map(|next| next.saturating_sub(now).max(1) as u64).unwrap_or(30).min(30);
        tokio::select! {
            _ = stop.changed() => break,
            _ = wake.notified() => { scheduler.executor.schedule_changed(); },
            _ = tokio::time::sleep(Duration::from_secs(wait)) => {},
            Some(result) = executions.join_next(), if !executions.is_empty() => log_execution(result),
        }
    }
    if tokio::time::timeout(Duration::from_secs(10), async {
        while let Some(result) = executions.join_next().await { log_execution(result); }
    }).await.is_err() {
        executions.abort_all();
        while let Some(result) = executions.join_next().await { log_execution(result); }
        let ids = active.lock().unwrap().clone();
        if let Ok(store) = scheduler.store.lock() {
            for id in ids {
                if let Err(error) = store.finish_scheduled_run(&id, clock(), "failed", None, Some("interrumpida al apagar")) {
                    eprintln!("scheduler: mark run {id} interrupted: {error}");
                }
            }
        }
    }
}
