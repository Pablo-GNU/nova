use std::{sync::Arc, time::Duration};
use crate::{services::backup::manager::{Done, RunError, Status}, storage::{self, Attention, Store}};

pub(super) trait Copies: Send + Sync + 'static {
    fn due(&self, now: i64) -> bool;
    fn status(&self) -> Status;
    fn run(&self, now: i64) -> Result<Done, RunError>;
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Outcome { Failed(String), Incomplete(String), Recovered, RecoveredFailure }
fn incomplete_warning(w: &str) -> bool { w.starts_with("incomplete:") || w == "memory_busy" || w == "memory_unreadable" }
fn incomplete(done: &Done) -> bool {
    done.warnings.iter().any(|w| incomplete_warning(w))
}
impl Copies for crate::services::backup::manager::Manager {
    fn due(&self, now: i64) -> bool { self.due(now) }
    fn status(&self) -> Status { self.status() }
    fn run(&self, now: i64) -> Result<Done, RunError> {
        self.run(crate::services::backup::archive::Kind::Automatic, now)
    }
}

fn reason(message: &str) -> &'static str {
    match message {
        "No hay espacio suficiente." => "No hay espacio suficiente para la copia de seguridad.",
        "No se pudieron usar las claves." => "El archivo de claves de la copia está dañado.",
        _ => "Ha fallado un paso de la copia; el registro del servidor tiene el detalle.",
    }
}

async fn stopped(shutdown: &mut tokio::sync::watch::Receiver<bool>) {
    loop {
        if *shutdown.borrow_and_update() { return; }
        if shutdown.changed().await.is_err() { return; }
    }
}

pub(super) async fn run_loop(copies: Arc<dyn Copies>, clock: impl Fn() -> i64 + Send + 'static, notify: impl Fn(Outcome, i64) + Send + 'static, first: Duration, period: Duration, mut shutdown: tokio::sync::watch::Receiver<bool>) {
    let mut timer = tokio::time::interval_at(tokio::time::Instant::now() + first, period);
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut day = String::new();
    let mut failures = 0u32;
    let mut last_ok: Option<i64> = None;
    let mut good_day = String::new();
    let mut first_failure: Option<i64> = None;
    let mut memory_failure: Option<i64> = None;
    let mut memory_reason: Option<&str> = None;
    let mut notice_day = String::new();
    let mut incomplete_count = None::<u32>;
    loop {
        tokio::select! { biased; _ = stopped(&mut shutdown) => return, _ = timer.tick() => {} }
        let now = clock();
        let Some(date) = chrono::DateTime::from_timestamp(now, 0) else { continue };
        let today = date.with_timezone(&crate::services::time_zone::current()).format("%Y-%m-%d").to_string();
        if day != today { day = today; failures = 0; }
        let status = copies.status();
        let incomplete_count = incomplete_count.get_or_insert_with(|| u32::from(status.last_ok.as_ref().is_some_and(|ok| ok.automatic && incomplete(ok))));
        if let Some(ok) = &status.last_ok {
            if status.last_failure.as_ref().is_none_or(|failure| ok.at > failure.at)
                && memory_failure.is_none_or(|failure| ok.at > failure)
                && last_ok.is_none_or(|last| ok.at > last) {
                last_ok = Some(ok.at);
                first_failure = None;
                notify(if incomplete(ok) { Outcome::RecoveredFailure } else { Outcome::Recovered }, now);
            }
        }
        let due = copies.due(now);
        let newest_ok = status.last_ok.as_ref().map(|ok| ok.at).into_iter().chain(last_ok).max();
        let newest_failure = status.last_failure.as_ref().map(|failure| failure.at).into_iter().chain(memory_failure).max();
        if (due || status.last_ok.is_some() || status.last_failure.is_some()) && notice_day != day
            && newest_failure.is_some_and(|failure| newest_ok.is_none_or(|ok| failure > ok))
            && newest_ok.or(first_failure).is_some_and(|start| now.saturating_sub(start) > 48*3600) {
            notice_day = day.clone();
            let mut message = "Hace más de dos días que no se completa una copia de seguridad.".to_string();
            let persisted = status.last_failure.as_ref();
            let detail = if memory_failure.is_some_and(|at| persisted.is_none_or(|failure| at >= failure.at)) {
                memory_reason
            } else {
                persisted.filter(|failure| !failure.message.is_empty()).map(|failure| reason(&failure.message))
            };
            if let Some(detail) = detail { message.push(' '); message.push_str(detail); }
            notify(Outcome::Failed(message), now);
        }
        if status.attempts.day == day { failures = failures.max(status.attempts.failures); }
        if failures >= 3 || good_day == day || !due { continue; }
        let worker = copies.clone();
        let mut task = tokio::task::spawn_blocking(move || worker.run(now));
        let result = tokio::select! {
            biased;
            _ = stopped(&mut shutdown) => { let _ = tokio::time::timeout(Duration::from_secs(5), &mut task).await; return; }
            result = &mut task => result,
        };
        match result {
            Ok(Ok(done)) => {
                last_ok = Some(last_ok.map_or(done.at, |last| last.max(done.at))); good_day = day.clone();
                let had_failure = memory_failure.is_some() || status.last_failure.is_some();
                first_failure = None; memory_failure = None; memory_reason = None;
                if incomplete(&done) {
                    *incomplete_count = incomplete_count.saturating_add(1);
                    if had_failure { notify(Outcome::RecoveredFailure, now); }
                    if *incomplete_count == 2 {
                        let mut texts = Vec::new();
                        for warning in done.warnings.iter().filter(|w| incomplete_warning(w)) {
                            let text = crate::services::backup::warning_text(warning);
                            if !texts.contains(&text) { texts.push(text); }
                        }
                        notify(Outcome::Incomplete(format!("{}. Lo demás sí se ha copiado.", texts.join(". "))), now);
                    }
                } else { *incomplete_count = 0; notify(Outcome::Recovered, now); }
            }
            Ok(Err(RunError::Busy | RunError::NotConfigured)) => {}
            failure => {
                *incomplete_count = 0;
                let message = match failure { Ok(Err(RunError::Failed(message))) => message, Err(error) => format!("backup task failed: {error}"), _ => unreachable!() };
                eprintln!("backup failed: {message}");
                first_failure.get_or_insert(now);
                memory_failure = Some(now);
                memory_reason = Some(reason(&message));
                failures = failures.saturating_add(1);
                if failures == 3 { notify(Outcome::Failed(reason(&message).into()), now); }
            }
        }
    }
}

pub(super) fn apply(store: &mut Store, outcome: &Outcome, now: i64) -> storage::Result<(Option<Attention>, Vec<i64>)> {
    store.transaction(|store| {
        let open = store.open_attention("core", "nova.backup", "failed")?;
        match outcome {
            Outcome::Recovered | Outcome::RecoveredFailure => match open {
                Some(item) if matches!(outcome, Outcome::RecoveredFailure) && item.title == "La copia de seguridad está incompleta" => Ok((None, vec![])),
                Some(item) => {
                    let item = store.resolve_attention(item.id, "cleared", now)?;
                    super::serve::audit_attention(store, &item, "core", "attention.resolve", None, now)?;
                    Ok((None, vec![item.id]))
                }
                None => Ok((None, vec![])),
            },
            Outcome::Failed(reason) | Outcome::Incomplete(reason) => {
                let title = if matches!(outcome, Outcome::Incomplete(_)) { "La copia de seguridad está incompleta" } else { "No se pudo hacer la copia de seguridad" };
                let item = Attention { question: None, id: 0, node: "core".into(), session: "nova.backup".into(), kind: "failed".into(), title: title.into(), cwd: String::new(), detail: Some(reason.clone()), question_id: None, options: None, since: open.as_ref().map_or(now, |item| item.since), created_at: now, updated_at: now, resolved_at: None, resolution: None };
                let (item, created) = store.upsert_attention(&item)?;
                super::serve::audit_attention(store, &item, "core", if created { "attention.create" } else { "attention.update" }, None, now)?;
                Ok((Some(item), vec![]))
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Mutex, atomic::{AtomicUsize, Ordering}};
    struct Fake(AtomicUsize);
    impl Copies for Fake {
        fn due(&self, _: i64) -> bool { true }
        fn status(&self) -> Status { Status::default() }
        fn run(&self, _: i64) -> Result<Done, RunError> { self.0.fetch_add(1, Ordering::SeqCst); Err(RunError::Failed("No hay espacio suficiente.".into())) }
    }
    #[tokio::test]
    async fn backup_job_three_failures_only() {
        let fake = Arc::new(Fake(AtomicUsize::new(0)));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (_tx, rx) = tokio::sync::watch::channel(false);
        let f = fake.clone(); let s = seen.clone();
        let task = tokio::spawn(run_loop(f, || 1700000000, move |o, _| s.lock().unwrap().push(o), Duration::ZERO, Duration::from_millis(10), rx));
        tokio::time::sleep(Duration::from_millis(100)).await;
        task.abort();
        assert_eq!(fake.0.load(Ordering::SeqCst), 3);
        assert_eq!(seen.lock().unwrap().len(), 1);
    }
    struct Scenario { mode: AtomicUsize, calls: AtomicUsize, ticks: AtomicUsize, status: Mutex<Status> }
    impl Copies for Scenario {
        fn due(&self, _: i64) -> bool { self.mode.load(Ordering::SeqCst) != 0 }
        fn status(&self) -> Status { self.ticks.fetch_add(1, Ordering::SeqCst); self.status.lock().unwrap().clone() }
        fn run(&self, now: i64) -> Result<Done, RunError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            match self.mode.load(Ordering::SeqCst) {
                1 => Ok(Done { at: now, file: String::new(), bytes: 0, automatic: true, warnings: vec![] }),
                7 => Ok(Done { at: now, file: String::new(), bytes: 0, automatic: true, warnings: vec!["memory_busy".into()] }),
                8 => Ok(Done { at: now, file: String::new(), bytes: 0, automatic: true, warnings: vec!["rotation".into(), "memory_busy".into(), "incomplete:brain/root/work".into(), "memory_busy".into(), "memory_unreadable".into()] }),
                2 => Err(RunError::Busy),
                3 => Err(RunError::NotConfigured),
                4 => panic!("private path"),
                6 => { self.mode.store(0, Ordering::SeqCst); Err(RunError::Failed("private /path".into())) },
                _ => Err(RunError::Failed("private /path".into())),
            }
        }
    }
    fn scenario(mode: usize) -> Arc<Scenario> { Arc::new(Scenario { mode: AtomicUsize::new(mode), calls: AtomicUsize::new(0), ticks: AtomicUsize::new(0), status: Mutex::new(Status::default()) }) }
    #[tokio::test]
    async fn backup_job_incomplete_persistent_notice() {
        use std::sync::atomic::AtomicI64;
        let fake = scenario(7); let now = Arc::new(AtomicI64::new(1700000000));
        let seen = Arc::new(Mutex::new(Vec::new())); let (tx, rx) = tokio::sync::watch::channel(false);
        let n=now.clone(); let s=seen.clone();
        let task=tokio::spawn(run_loop(fake.clone(), move || n.load(Ordering::SeqCst), move |o,_| s.lock().unwrap().push(format!("{o:?}")), Duration::ZERO, Duration::from_millis(10), rx));
        for day in 0..3 {
            now.store(1700000000+day*86400, Ordering::SeqCst);
            tokio::time::timeout(Duration::from_secs(2), async { while fake.calls.load(Ordering::SeqCst)<day as usize+1 { tokio::time::sleep(Duration::from_millis(1)).await; } }).await.unwrap();
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
        tx.send(true).unwrap(); task.await.unwrap();
        assert_eq!(*seen.lock().unwrap(), vec!["Incomplete(\"La memoria estaba ocupada y no se incluyó. Lo demás sí se ha copiado.\")"]);
    }
    #[tokio::test]
    async fn backup_job_restart_incomplete_warning_details() {
        for (automatic, warnings, expect_notice) in [
            (true, vec!["memory_busy"], true),
            (false, vec!["memory_busy"], false),
            (true, vec!["rotation"], false),
        ] {
            let fake = scenario(8);
            fake.status.lock().unwrap().last_ok = Some(Done { at: 1699999999, file: String::new(), bytes: 0, automatic, warnings: warnings.into_iter().map(str::to_string).collect() });
            let seen = Arc::new(Mutex::new(Vec::new()));
            let (tx, rx) = tokio::sync::watch::channel(false); let s = seen.clone();
            let task = tokio::spawn(run_loop(fake.clone(), || 1700000000, move |o, _| s.lock().unwrap().push(o), Duration::ZERO, Duration::from_millis(10), rx));
            tokio::time::timeout(Duration::from_secs(2), async { while fake.calls.load(Ordering::SeqCst) < 1 { tokio::task::yield_now().await; } }).await.unwrap();
            // Wait for the worker result to be processed before shutdown.
            if expect_notice {
                tokio::time::timeout(Duration::from_secs(2), async { while !seen.lock().unwrap().iter().any(|o| matches!(o, Outcome::Incomplete(_))) { tokio::task::yield_now().await; } }).await.unwrap();
            } else {
                // A later tick is a processing barrier: good_day prevents a second run.
                tokio::time::timeout(Duration::from_secs(2), async { while fake.ticks.load(Ordering::SeqCst) < 2 { tokio::task::yield_now().await; } }).await.unwrap();
            }
            tx.send(true).unwrap(); task.await.unwrap();
            let notices: Vec<_> = seen.lock().unwrap().iter().filter(|o| matches!(o, Outcome::Incomplete(_))).cloned().collect();
            let expected = Outcome::Incomplete("La memoria estaba ocupada y no se incluyó. No se pudo copiar la carpeta de trabajo. No se pudo leer la memoria y no se incluyó. Lo demás sí se ha copiado.".into());
            assert_eq!(notices, if expect_notice { vec![expected] } else { vec![] });
        }
    }
    #[tokio::test]
    async fn backup_job_stale_persisted_failure_reason() {
        let fake = scenario(0);
        { let mut status = fake.status.lock().unwrap();
          status.last_ok = Some(Done { at: 1699700000, file: String::new(), bytes: 0, automatic: true, warnings: vec![] });
          status.last_failure = Some(crate::services::backup::manager::Failed { at: 1699999999, automatic: true, message: "No hay espacio suficiente.".into() }); }
        let seen = Arc::new(Mutex::new(Vec::new())); let s = seen.clone();
        let (tx, rx) = tokio::sync::watch::channel(false);
        let task = tokio::spawn(run_loop(fake, || 1700000000, move |o, _| s.lock().unwrap().push(o), Duration::ZERO, Duration::from_secs(60), rx));
        tokio::time::timeout(Duration::from_secs(2), async { while seen.lock().unwrap().is_empty() { tokio::task::yield_now().await; } }).await.unwrap();
        tx.send(true).unwrap(); task.await.unwrap();
        assert_eq!(*seen.lock().unwrap(), vec![Outcome::Failed("Hace más de dos días que no se completa una copia de seguridad. No hay espacio suficiente para la copia de seguridad.".into())]);
    }
    #[test]
    fn backup_job_incomplete_attention_recovery() {
        let mut store = Store::open_in_memory().unwrap();
        let failure = apply(&mut store, &Outcome::Failed("falló".into()), 1).unwrap().0.unwrap();
        assert_eq!(apply(&mut store, &Outcome::RecoveredFailure, 2).unwrap().1, vec![failure.id]);
        let item = apply(&mut store, &Outcome::Incomplete("detalle".into()), 3).unwrap().0.unwrap();
        assert_eq!(item.title, "La copia de seguridad está incompleta");
        assert_eq!((&*item.node, &*item.session, &*item.kind), ("core", "nova.backup", "failed"));
        assert_eq!(item.detail.as_deref(), Some("detalle"));
        assert!(apply(&mut store, &Outcome::RecoveredFailure, 4).unwrap().1.is_empty());
        assert_eq!(apply(&mut store, &Outcome::Recovered, 5).unwrap().1, vec![item.id]);
    }
    #[tokio::test]
    async fn backup_job_old_success_does_not_clear_newer_failure() {
        let fake = scenario(0);
        {
            let mut status = fake.status.lock().unwrap();
            status.last_ok = Some(Done { at: 1699999997, file: String::new(), bytes: 0, automatic: true, warnings: vec![] });
            status.last_failure = Some(crate::services::backup::manager::Failed { at: 1699999998, automatic: true, message: String::new() });
        }
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (tx, rx) = tokio::sync::watch::channel(false);
        let events = seen.clone();
        let task = tokio::spawn(run_loop(fake.clone(), || 1700000000, move |o, _| events.lock().unwrap().push(o), Duration::ZERO, Duration::from_millis(10), rx));
        tokio::time::sleep(Duration::from_millis(35)).await;
        assert!(seen.lock().unwrap().is_empty());
        fake.status.lock().unwrap().last_ok = Some(Done { at: 1699999999, file: String::new(), bytes: 0, automatic: false, warnings: vec![] });
        tokio::time::sleep(Duration::from_millis(35)).await;
        tx.send(true).unwrap(); task.await.unwrap();
        assert_eq!(*seen.lock().unwrap(), vec![Outcome::Recovered]);
    }
    #[tokio::test]
    async fn backup_job_unpersisted_success_once_per_day() {
        let fake = scenario(1);
        let (tx, rx) = tokio::sync::watch::channel(false);
        let task = tokio::spawn(run_loop(fake.clone(), || 1700000000, |_, _| {}, Duration::ZERO, Duration::from_millis(10), rx));
        tokio::time::sleep(Duration::from_millis(75)).await;
        tx.send(true).unwrap(); task.await.unwrap();
        assert_eq!(fake.calls.load(Ordering::SeqCst), 1);
    }
    #[tokio::test]
    async fn backup_job_stale_failure_notice_and_recovery() {
        use std::sync::atomic::AtomicI64;
        let fake = scenario(6);
        let now = Arc::new(AtomicI64::new(1700000000));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (tx, rx) = tokio::sync::watch::channel(false);
        let n=now.clone(); let s=seen.clone();
        let task=tokio::spawn(run_loop(fake.clone(), move || n.load(Ordering::SeqCst), move |o,_| s.lock().unwrap().push(o), Duration::ZERO, Duration::from_millis(10), rx));
        for day in 0..3 {
            now.store(1700000000 + day*86401, Ordering::SeqCst);
            fake.mode.store(6, Ordering::SeqCst);
            tokio::time::timeout(Duration::from_secs(2), async { while fake.calls.load(Ordering::SeqCst) < day as usize + 1 { tokio::time::sleep(Duration::from_millis(1)).await; } }).await.unwrap();
            tokio::time::timeout(Duration::from_secs(2), async { while fake.mode.load(Ordering::SeqCst) != 0 { tokio::time::sleep(Duration::from_millis(1)).await; } }).await.unwrap();
            if day < 2 { assert!(seen.lock().unwrap().is_empty()); }
        }
        assert_eq!(fake.calls.load(Ordering::SeqCst), 3);
        let notice=Outcome::Failed("Hace más de dos días que no se completa una copia de seguridad. Ha fallado un paso de la copia; el registro del servidor tiene el detalle.".into());
        assert_eq!(*seen.lock().unwrap(), vec![notice]);
        fake.mode.store(1, Ordering::SeqCst);
        tokio::time::timeout(Duration::from_secs(2), async { while seen.lock().unwrap().last() != Some(&Outcome::Recovered) { tokio::time::sleep(Duration::from_millis(1)).await; } }).await.unwrap();
        tx.send(true).unwrap(); task.await.unwrap();
        assert_eq!(seen.lock().unwrap().last(), Some(&Outcome::Recovered));
    }
    #[tokio::test]
    async fn backup_job_modes_and_recovery() {
        let fake = scenario(0);
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (tx, rx) = tokio::sync::watch::channel(false);
        let s = seen.clone();
        let task = tokio::spawn(run_loop(fake.clone(), || 1700000000, move |o, _| s.lock().unwrap().push(o), Duration::ZERO, Duration::from_millis(10), rx));
        tokio::time::sleep(Duration::from_millis(35)).await;
        assert_eq!(fake.calls.load(Ordering::SeqCst), 0);
        for mode in [2, 3] {
            fake.mode.store(mode, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(35)).await;
            assert!(seen.lock().unwrap().is_empty());
        }
        fake.mode.store(1, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(25)).await;
        assert!(seen.lock().unwrap().contains(&Outcome::Recovered));
        tx.send(true).unwrap(); task.await.unwrap();
    }
    #[tokio::test]
    async fn backup_job_panic_next_day_and_persisted_count() {
        use std::sync::atomic::AtomicI64;
        let fake = scenario(4);
        let now = Arc::new(AtomicI64::new(1700000000));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (tx, rx) = tokio::sync::watch::channel(false);
        let s = seen.clone(); let n = now.clone();
        let task = tokio::spawn(run_loop(fake.clone(), move || n.load(Ordering::SeqCst), move |o, _| s.lock().unwrap().push(o), Duration::ZERO, Duration::from_millis(10), rx));
        tokio::time::sleep(Duration::from_millis(70)).await;
        assert_eq!(fake.calls.load(Ordering::SeqCst), 3);
        assert_eq!(seen.lock().unwrap().len(), 1);
        assert_eq!(seen.lock().unwrap()[0], Outcome::Failed("Ha fallado un paso de la copia; el registro del servidor tiene el detalle.".into()));
        now.fetch_add(86400, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(70)).await;
        assert_eq!(fake.calls.load(Ordering::SeqCst), 6);
        assert_eq!(seen.lock().unwrap().len(), 2);
        tx.send(true).unwrap(); task.await.unwrap();
        let mut store = Store::open_in_memory().unwrap();
        for item in seen.lock().unwrap().iter() { apply(&mut store, item, 1).unwrap(); }
        assert_eq!(store.list_attention(true).unwrap().len(), 1);
    }
    #[tokio::test]
    async fn backup_job_shutdown_during_wait() {
        let fake = scenario(5);
        let (tx, rx) = tokio::sync::watch::channel(false);
        let task = tokio::spawn(run_loop(fake.clone(), || 1700000000, |_, _| {}, Duration::from_secs(60), Duration::from_secs(60), rx));
        tx.send(true).unwrap();
        tokio::time::timeout(Duration::from_secs(1), task).await.unwrap().unwrap();
        assert_eq!(fake.calls.load(Ordering::SeqCst), 0);
    }
    struct Slow(std::sync::mpsc::Sender<()>);
    impl Copies for Slow {
        fn due(&self, _: i64) -> bool { true }
        fn status(&self) -> Status { Status::default() }
        fn run(&self, _: i64) -> Result<Done, RunError> {
            self.0.send(()).unwrap(); std::thread::sleep(Duration::from_secs(6)); Err(RunError::Busy)
        }
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn backup_job_shutdown_during_copy() {
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (tx, rx) = tokio::sync::watch::channel(false);
        let task = tokio::spawn(run_loop(Arc::new(Slow(started_tx)), || 1700000000, |_, _| {}, Duration::ZERO, Duration::from_secs(60), rx));
        tokio::task::spawn_blocking(move || started_rx.recv_timeout(Duration::from_secs(2)).unwrap()).await.unwrap();
        tx.send(true).unwrap();
        tokio::time::timeout(Duration::from_millis(5500), task).await.unwrap().unwrap();
    }
    #[tokio::test]
    async fn backup_job_status_and_persisted_failures() {
        let fake = scenario(5);
        { let mut s = fake.status.lock().unwrap();
          s.attempts.day = "2023-11-14".into(); s.attempts.failures = 2;
          s.last_ok = Some(Done { at: 1699999999, file: String::new(), bytes: 0, automatic: false, warnings: vec![] }); }
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (tx, rx) = tokio::sync::watch::channel(false); let s = seen.clone();
        let task = tokio::spawn(run_loop(fake.clone(), || 1700000000, move |o, _| s.lock().unwrap().push(o), Duration::ZERO, Duration::from_millis(10), rx));
        tokio::time::sleep(Duration::from_millis(70)).await;
        assert_eq!(fake.calls.load(Ordering::SeqCst), 1);
        let events = seen.lock().unwrap().clone();
        assert_eq!(events.len(), 2); assert_eq!(events[0], Outcome::Recovered); assert!(matches!(events[1], Outcome::Failed(_)));
        tx.send(true).unwrap(); task.await.unwrap();
    }
    #[test]
    fn backup_job_apply_create_update_resolve() {
        let mut store = Store::open_in_memory().unwrap();
        let first = apply(&mut store, &Outcome::Failed("uno".into()), 1).unwrap().0.unwrap();
        let second = apply(&mut store, &Outcome::Failed("dos".into()), 2).unwrap().0.unwrap();
        assert_eq!(first.id, second.id);
        assert_eq!(second.detail.as_deref(), Some("dos"));
        assert_eq!(apply(&mut store, &Outcome::Recovered, 3).unwrap().1, vec![first.id]);
        assert!(apply(&mut store, &Outcome::Recovered, 4).unwrap().1.is_empty());
    }
}
