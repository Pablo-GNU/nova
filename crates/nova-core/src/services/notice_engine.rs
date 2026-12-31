//! Shared attention notification engine.
use crate::{daemon::serve::Shared, storage::{Attention, Store}};
use std::{collections::{HashMap, HashSet}, future::Future, sync::Arc, time::{Duration, SystemTime, UNIX_EPOCH}};
use tokio::{sync::watch, task::JoinSet};

pub(crate) struct Notice {
    pub id: i64, pub kind: String, pub node: String, pub title: String,
    pub body: String, pub silent: bool, pub identity: String, pub permission: bool,
}

pub(crate) enum Sent { Done, Failed }
pub(crate) trait Destination: Send + Sync + 'static {
    fn prefix(&self) -> &str;
    fn quiet(&self, store: &Store, now: chrono::DateTime<chrono_tz::Tz>) -> bool;
    fn skip_old_on_start(&self) -> bool { true }
    fn send(&self, notice: Notice) -> impl Future<Output = Sent> + Send;
}

fn notice(item: &Attention, silent: bool, identity: &str) -> Notice {
    let text = if crate::daemon::secret_proposals::is_proposal(&item.session) || crate::daemon::skill_proposals::is_proposal(&item.session) {
        item.title.as_str()
    } else {
        item.detail.as_deref().filter(|s| !s.is_empty())
            .or_else(|| if item.title.is_empty() { None } else { Some(item.title.as_str()) })
            .unwrap_or("Pregunta no disponible")
    };
    Notice { id: item.id, kind: item.kind.clone(), node: item.node.clone(),
        title: item.title.clone(), body: text.chars().take(300).collect(), silent,
        identity: identity.to_owned(), permission: is_permission(item) }
}

fn is_permission(item: &Attention) -> bool {
    let session = &item.session;
    (session.starts_with("nova.action.") && !session.starts_with("nova.action.outcome."))
        || session.starts_with("nova.desktop:")
        || session.starts_with("nova.secret.confirm:")
        || session.starts_with("nova.skill.confirm:")
        || session.starts_with("nova.schedule.confirm:")
}

#[derive(PartialEq, Eq)]
enum Plan { Send, SendSilently, Hold }

#[derive(PartialEq, Eq)]
enum Outcome { Done, Failed, Held }

fn plan(quiet: bool, item: &Attention) -> Plan {
    if !quiet || item.session.starts_with("nova.schedule:") {
        Plan::Send
    } else if is_permission(item) {
        Plan::SendSilently
    } else {
        Plan::Hold
    }
}

pub(crate) fn event_key(item: &Attention) -> String { event_key_for(item, "ntfy") }

pub(crate) fn event_key_for(item: &Attention, prefix: &str) -> String {
    let identity = item.question_id.as_ref().filter(|_| item.kind == "needs_you").map(|q| format!("q{}", q.as_bytes().iter().map(|b| format!("{b:02x}")).collect::<String>())).unwrap_or_else(|| format!("s{}", item.since));
    format!("{prefix}.sent.{}.{}.{}", item.id, item.kind, identity)
}

fn held_key(key: &str, prefix: &str) -> String {
    format!("{prefix}.held.{}", key.strip_prefix(&format!("{prefix}.sent.")).unwrap())
}

fn load_held(shared: &Shared, prefix: &str) -> Option<HashMap<String, i64>> {
    let guard = shared.lock().map_err(|e| eprintln!("{prefix} lock: {e}")).ok()?;
    let items = guard.0.list_attention(true)
        .map_err(|e| eprintln!("{prefix} load held attention: {e}")).ok()?;
    let mut held = HashMap::new();
    for item in items {
        if !super::attention::visible(&item.kind) { continue; }
        let key = event_key_for(&item, prefix);
        let marked = guard.0.get_setting(&held_key(&key, prefix))
            .map_err(|e| eprintln!("{prefix} read held marker: {e}")).ok()?;
        let sent = guard.0.get_setting(&key)
            .map_err(|e| eprintln!("{prefix} read marker: {e}")).ok()?;
        if marked.as_deref() == Some("1") && sent.is_none() {
            held.insert(key, item.id);
        }
    }
    Some(held)
}

fn current(shared: &Shared, id: i64, key: &str, prefix: &str) -> Option<Attention> {
    let guard = match shared.lock() { Ok(g) => g, Err(e) => { eprintln!("{prefix} lock: {e}"); return None; } };
    match guard.0.get_attention(id) {
        Ok(item) if item.resolved_at.is_none() && super::attention::visible(&item.kind) && event_key_for(&item, prefix) == key => Some(item),
        Ok(_) => None,
        Err(e) => { eprintln!("{prefix} attention {id}: {e}"); None }
    }
}

pub(crate) async fn run<D: Destination>(shared: Shared, destination: Arc<D>, mut shutdown: watch::Receiver<bool>) {
    let prefix = destination.prefix();
    let summary_key = format!("{prefix}.summary");
    let mut changes = match shared.lock() { Ok(g) => g.8.subscribe(), Err(e) => { eprintln!("{prefix} lock: {e}"); return; } };
    let mut quiet_changed = crate::daemon::quiet_ops::subscribe_changes();
    let mut jobs = JoinSet::new();
    let mut started = HashSet::new();
    let mut deferred = HashMap::new();
    let loaded_held = load_held(&shared, prefix);
    let mut held_loaded = loaded_held.is_some();
    let mut held = loaded_held.unwrap_or_default();
    let mut initial = true;
    let mut rescan = tokio::time::interval(Duration::from_secs(60));
    rescan.tick().await;
    loop {
        if !held_loaded {
            if let Some(loaded) = load_held(&shared, prefix) {
                held.extend(loaded);
                held_loaded = true;
            }
        }
        let items = match shared.lock() { Ok(g) => match g.0.list_attention(true) { Ok(items) => Some(items), Err(e) => { eprintln!("{prefix} list attention: {e}"); None } }, Err(e) => { eprintln!("{prefix} lock: {e}"); None } };
        if let Some(items) = items {
            let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() as i64;
            let quiet_now = chrono::Utc::now().with_timezone(&crate::services::time_zone::current());
            let quiet = shared.lock().ok().is_some_and(|g| destination.quiet(&g.0, quiet_now));
            if !quiet && !held.is_empty() && jobs.is_empty() {
                held.retain(|key, id| current(&shared, *id, key, prefix).is_some());
                if held.len() == 1 {
                    held.clear();
                } else if held.len() >= 2 && !deferred.get(summary_key.as_str())
                    .is_some_and(|until| *until > tokio::time::Instant::now()) {
                    let keys: Vec<String> = held.keys().cloned().collect();
                    let shared = shared.clone();
                    let destination = destination.clone();
                    let stop = shutdown.clone();
                    let summary_key = summary_key.clone();
                    jobs.spawn(async move {
                        let outcome = publish_summary(shared, destination, &keys, stop).await;
                        (summary_key, outcome, keys)
                    });
                }
            }
            for item in items {
                if !super::attention::visible(&item.kind) { continue; }
                let key = event_key_for(&item, prefix);
                if started.contains(&key) || deferred.get(&key).is_some_and(|until| *until > tokio::time::Instant::now()) { continue; }
                deferred.remove(&key);
                let sent = match shared.lock() { Ok(g) => match g.0.get_setting(&key) { Ok(value) => value.is_some(), Err(e) => { eprintln!("{prefix} read marker: {e}"); continue; } }, Err(e) => { eprintln!("{prefix} lock: {e}"); continue; } };
                // The old publisher recorded only the row id. Migrate its first observed
                // event once, so subsequent events on the same row remain publishable.
                let legacy_key = format!("{prefix}.sent.{}", item.id);
                let migrated = match shared.lock() {
                    Ok(g) => match g.0.get_setting(&legacy_key) {
                        Ok(Some(value)) if value == "1" => {
                            match g.0.set_setting(&key, "1").and_then(|_| g.0.set_setting(&legacy_key, &key)) {
                                Ok(()) => true,
                                Err(e) => { eprintln!("{prefix} migrate marker: {e}"); continue; }
                            }
                        },
                        Ok(_) => false,
                        Err(e) => { eprintln!("{prefix} read legacy marker: {e}"); continue; }
                    },
                    Err(e) => { eprintln!("{prefix} lock: {e}"); continue; }
                };
                if sent || migrated { continue; }
                if held.contains_key(&key) { continue; }
                if plan(quiet, &item) == Plan::Hold {
                    match shared.lock() {
                        Ok(g) => if let Err(e) = g.0.set_setting(&held_key(&key, prefix), "1") {
                            eprintln!("{prefix} save held marker: {e}");
                        },
                        Err(e) => eprintln!("{prefix} lock: {e}"),
                    }
                    held.insert(key, item.id);
                    continue;
                }
                if !held_loaded { continue; }
                let was_held = match shared.lock() {
                    Ok(g) => match g.0.get_setting(&held_key(&key, prefix)) {
                        Ok(value) => value.as_deref() == Some("1"),
                        Err(e) => { eprintln!("{prefix} read held marker: {e}"); continue; }
                    },
                    Err(e) => { eprintln!("{prefix} lock: {e}"); continue; }
                };
                if initial && destination.skip_old_on_start() && !was_held
                    && item.created_at < now - 600 {
                    match shared.lock() { Ok(g) => if let Err(e) = g.0.set_setting(&key, "1") { eprintln!("{prefix} save old marker: {e}"); }, Err(e) => eprintln!("{prefix} lock: {e}") }
                    continue;
                }
                // Only one HTTP publisher is active at once; leave remaining items for the next scan.
                if !jobs.is_empty() { continue; }
                started.insert(key.clone());
                let shared = shared.clone(); let destination = destination.clone(); let stop = shutdown.clone();
                jobs.spawn(async move {
                    let outcome = publish(shared, destination, item.id, &key, stop).await;
                    (key, outcome, Vec::new())
                });
            }
            if held_loaded { initial = false; }
        }
        tokio::select! {
            _ = shutdown.changed() => break,
            _ = rescan.tick() => {},
            _ = quiet_changed.recv() => {},
            result = changes.recv() => match result { Err(tokio::sync::broadcast::error::RecvError::Closed) => { eprintln!("{prefix} change stream closed"); break; }, Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => eprintln!("{prefix} change stream lagged by {n}"), Ok(_) => {} },
            Some(result) = jobs.join_next(), if !jobs.is_empty() => match result {
                Ok((key, outcome, keys)) => {
                    started.remove(&key);
                    if outcome == Outcome::Failed {
                        let until = tokio::time::Instant::now() + Duration::from_secs(180);
                        deferred.insert(key, until);
                    } else if outcome == Outcome::Done {
                        for key in keys {
                            held.remove(&key);
                        }
                    }
                },
                Err(error) => { eprintln!("{prefix} worker: {error}"); started.clear(); }
            },
        }
    }
    jobs.shutdown().await;
}

async fn publish<D: Destination>(shared: Shared, destination: Arc<D>, id: i64, key: &str, mut stop: watch::Receiver<bool>) -> Outcome {
    let prefix = destination.prefix();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(if current(&shared, id, key, prefix).is_some_and(|i| i.kind == "needs_you") { 5 } else { 8 });
    loop {
        let Some(item) = current(&shared, id, key, prefix) else { return Outcome::Done };
        let detail = item.detail.as_deref().filter(|s| !s.trim().is_empty());
        let ready = if item.kind == "needs_you" { detail.is_some() } else { detail.is_some_and(|s| s != format!("{} terminó", item.title) && s != format!("{} falló", item.title)) };
        if ready || tokio::time::Instant::now() >= deadline { break; }
        tokio::select! { _ = stop.changed() => return Outcome::Done, _ = tokio::time::sleep(Duration::from_millis(100)) => {} }
    }
    let delays = [1, 2, 5, 15, 30, 60];
    for attempt in 0..=delays.len() {
        let Some(item) = current(&shared, id, key, prefix) else { return Outcome::Done };
        let now = chrono::Utc::now().with_timezone(&crate::services::time_zone::current());
        let quiet = shared.lock().ok().is_some_and(|guard| destination.quiet(&guard.0, now));
        let decision = plan(quiet, &item);
        if decision == Plan::Hold { return Outcome::Held; }
        let silent = decision == Plan::SendSilently;
        let result = tokio::select! {
            _ = stop.changed() => return Outcome::Done,
            result = tokio::time::timeout(Duration::from_secs(5), destination.send(notice(&item, silent, key))) => {
                result
            }
        };
        if matches!(result, Ok(Sent::Done)) {
            match shared.lock() { Ok(g) => if let Err(e) = g.0.set_setting(key, "1") { eprintln!("{prefix} persist attention {id}: {e}"); }, Err(e) => eprintln!("{prefix} lock: {e}") }
            return Outcome::Done;
        }
        if attempt == delays.len() { eprintln!("{prefix} publish: attention {id} failed after {} attempts", delays.len() + 1); return Outcome::Failed; }
        tokio::select! { _ = stop.changed() => return Outcome::Done, _ = tokio::time::sleep(Duration::from_secs(delays[attempt])) => {} }
    }
    Outcome::Done
}

#[cfg(test)]
mod occurrence_tests {
    use super::*;
    use std::sync::Mutex;

    struct Output(Mutex<Vec<String>>);
    impl Destination for Output {
        fn prefix(&self) -> &str { "occurrence" }
        fn quiet(&self, _: &Store, _: chrono::DateTime<chrono_tz::Tz>) -> bool { false }
        fn skip_old_on_start(&self) -> bool { false }
        async fn send(&self, notice: Notice) -> Sent {
            self.0.lock().unwrap().push(notice.identity);
            Sent::Done
        }
    }

    async fn settle() {
        for _ in 0..100 { tokio::task::yield_now().await; }
    }

    #[tokio::test(start_paused = true)]
    async fn notice_storage_occurrences_are_published_once_each() {
        for scenario in 0..4 {
            let store = Store::open_in_memory().unwrap();
            let (changes, _) = tokio::sync::broadcast::channel(16);
            let shared: Shared = Arc::new(Mutex::new((store, HashMap::new(), HashMap::new(),
                HashSet::new(), Duration::from_secs(1), HashMap::new(), Duration::from_secs(1),
                HashMap::new(), changes, tokio::sync::mpsc::channel(8).0)));
            let output = Arc::new(Output(Mutex::new(Vec::new())));
            let (stop, receiver) = watch::channel(false);
            let worker = tokio::spawn(run(shared.clone(), output.clone(), receiver));
            settle().await;
            let mut input = Attention { question: None, id: 0, node: "n".into(), session: "s".into(),
                kind: "needs_you".into(), title: "question".into(), cwd: "/".into(),
                detail: Some("question".into()), question_id: Some("q1".into()), options: None,
                since: 1000, created_at: 1000, updated_at: 1000, resolved_at: None, resolution: None };
            let first = {
                let guard = shared.lock().unwrap();
                let row = guard.0.upsert_attention(&input).unwrap().0;
                super::super::attention::broadcast_change(&guard.0, &guard.8, Some(&row), vec![]); row
            };
            settle().await;
            assert_eq!(output.0.lock().unwrap().len(), 1, "scenario {scenario} first");
            {
                let guard = shared.lock().unwrap();
                guard.0.resolve_attention(first.id, if scenario == 1 { "resolved" } else { "cleared" }, 1001).unwrap();
                super::super::attention::broadcast_change(&guard.0, &guard.8, None, vec![first.id]);
            }
            settle().await;
            let at = 1001 + match scenario { 1 => 61, 2 => 601, _ => 1 };
            input.since = at; input.created_at = at; input.updated_at = at;
            if scenario == 0 || scenario == 3 { input.question_id = None; }
            let reopened = {
                let guard = shared.lock().unwrap();
                let row = guard.0.upsert_attention(&input).unwrap().0;
                super::super::attention::broadcast_change(&guard.0, &guard.8, Some(&row), vec![]); row
            };
            settle().await;
            if scenario == 0 || scenario == 3 {
                assert_eq!(reopened.id, first.id);
                input.question_id = Some(if scenario == 3 { "q2" } else { "q1" }.into());
                let guard = shared.lock().unwrap();
                assert_eq!(guard.0.upsert_attention(&input).unwrap().0.id, first.id);
                super::super::attention::broadcast_change(&guard.0, &guard.8, None, vec![]);
            } else { assert_ne!(reopened.id, first.id); }
            settle().await;
            assert_eq!(output.0.lock().unwrap().len(), if scenario == 0 { 1 } else { 2 }, "scenario {scenario}");
            stop.send(true).unwrap(); worker.await.unwrap();
        }
    }
}

async fn publish_summary<D: Destination>(
    shared: Shared, destination: Arc<D>, keys: &[String],
    mut stop: watch::Receiver<bool>,
) -> Outcome {
    let prefix = destination.prefix();
    let body = format!("Mientras estabas en no molestar han llegado {} avisos.", keys.len());
    let delays = [1, 2, 5, 15, 30, 60];
    for attempt in 0..=delays.len() {
        let now = chrono::Utc::now().with_timezone(&crate::services::time_zone::current());
        if shared.lock().ok().is_some_and(|guard| destination.quiet(&guard.0, now)) {
            return Outcome::Held;
        }
        let result = tokio::select! {
            _ = stop.changed() => return Outcome::Failed,
            result = tokio::time::timeout(Duration::from_secs(5),
                destination.send(Notice { id: 0, kind: "summary".into(), node: "Nova".into(),
                    title: "Nova".into(), body: body.clone(), silent: false,
                    identity: format!("{prefix}.summary"), permission: false })) => result,
        };
        if matches!(result, Ok(Sent::Done)) {
            let Ok(guard) = shared.lock() else { return Outcome::Failed };
            if let Err(error) = guard.0.transaction(|store| {
                for key in keys {
                    store.set_setting(key, "1")?;
                }
                Ok(())
            }) {
                eprintln!("{prefix} persist summary: {error}");
                return Outcome::Failed;
            }
            return Outcome::Done;
        }
        if attempt == delays.len() {
            eprintln!("{prefix} publish: summary failed after {} attempts", delays.len() + 1);
            return Outcome::Failed;
        }
        tokio::select! {
            _ = stop.changed() => return Outcome::Failed,
            _ = tokio::time::sleep(Duration::from_secs(delays[attempt])) => {}
        }
    }
    Outcome::Failed
}
