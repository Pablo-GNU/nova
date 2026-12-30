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
    let text = if crate::daemon::secret_proposals::is_proposal(&item.session) {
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

pub(crate) fn legacy_event_key_for(item: &Attention, prefix: &str) -> String {
    let identity = item.question_id.as_ref().filter(|_| item.kind == "needs_you").map(|q| format!("q{}", q.as_bytes().iter().map(|b| format!("{b:02x}")).collect::<String>())).unwrap_or_else(|| format!("s{}", item.since));
    format!("{prefix}.sent.{}.{}.{}", item.id, item.kind, identity)
}

pub(crate) fn event_key_for(item: &Attention, prefix: &str) -> String {
    if let Some(q) = item.question_id.as_ref().filter(|_| item.kind == "needs_you") {
        let hex = |s: &str| s.as_bytes().iter().map(|b| format!("{b:02x}")).collect::<String>();
        format!("{prefix}.sent.question.{}.{}.{}", hex(&item.node), hex(&item.session), hex(q))
    } else { legacy_event_key_for(item, prefix) }
}

fn sent_marker(store: &Store, item: &Attention, prefix: &str) -> crate::storage::Result<bool> {
    let key = event_key_for(item, prefix);
    let legacy = legacy_event_key_for(item, prefix);
    if key != legacy && store.get_setting(&key)?.as_deref() == Some(format!("sent:{}", item.id).as_str()) {
        return Ok(true);
    }
    Ok(store.get_setting(&legacy)?.is_some())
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
        let legacy = legacy_event_key_for(&item, prefix);
        let marked = guard.0.get_setting(&held_key(&key, prefix))
            .and_then(|value| if value.is_some() { Ok(value) } else { guard.0.get_setting(&held_key(&legacy, prefix)) })
            .map_err(|e| eprintln!("{prefix} read held marker: {e}")).ok()?;
        let sent = sent_marker(&guard.0, &item, prefix)
            .map_err(|e| eprintln!("{prefix} read marker: {e}")).ok()?;
        if marked.as_deref() == Some("1") && !sent {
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
            let quiet_now = chrono::Utc::now().with_timezone(&chrono_tz::Europe::Madrid);
            let quiet = shared.lock().ok().is_some_and(|g| destination.quiet(&g.0, quiet_now));
            if !quiet && !held.is_empty() && jobs.is_empty() {
                held.retain(|key, id| current(&shared, *id, key, prefix).is_some());
                if held.len() == 1 {
                    held.clear();
                } else if held.len() >= 2 && !deferred.get(summary_key.as_str())
                    .is_some_and(|until| *until > tokio::time::Instant::now()) {
                    let entries: Vec<(String, i64)> = held.iter().map(|(key, id)| (key.clone(), *id)).collect();
                    let keys: Vec<String> = entries.iter().map(|(key, _)| key.clone()).collect();
                    let shared = shared.clone();
                    let destination = destination.clone();
                    let stop = shutdown.clone();
                    let summary_key = summary_key.clone();
                    jobs.spawn(async move {
                        let outcome = publish_summary(shared, destination, &entries, stop).await;
                        (summary_key, outcome, keys)
                    });
                }
            }
            for item in items {
                if !super::attention::visible(&item.kind) { continue; }
                let key = event_key_for(&item, prefix);
                if started.contains(&key) || deferred.get(&key).is_some_and(|until| *until > tokio::time::Instant::now()) { continue; }
                deferred.remove(&key);
                let sent = match shared.lock() { Ok(g) => match sent_marker(&g.0, &item, prefix) { Ok(value) => value, Err(e) => { eprintln!("{prefix} read marker: {e}"); continue; } }, Err(e) => { eprintln!("{prefix} lock: {e}"); continue; } };
                // The old publisher recorded only the row id. Migrate its first observed
                // event once, so subsequent events on the same row remain publishable.
                let legacy_key = format!("{prefix}.sent.{}", item.id);
                let migrated = match shared.lock() {
                    Ok(g) => match g.0.get_setting(&legacy_key) {
                        Ok(Some(value)) if value == "1" => {
                            match g.0.set_setting(&key, &format!("sent:{}", item.id)).and_then(|_| g.0.set_setting(&legacy_key, &key)) {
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
                    match shared.lock() { Ok(g) => if let Err(e) = g.0.set_setting(&key, &format!("sent:{}", item.id)) { eprintln!("{prefix} save old marker: {e}"); }, Err(e) => eprintln!("{prefix} lock: {e}") }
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
        let now = chrono::Utc::now().with_timezone(&chrono_tz::Europe::Madrid);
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
            match shared.lock() { Ok(g) => if let Err(e) = g.0.set_setting(key, &format!("sent:{id}")) { eprintln!("{prefix} persist attention {id}: {e}"); }, Err(e) => eprintln!("{prefix} lock: {e}") }
            return Outcome::Done;
        }
        if attempt == delays.len() { eprintln!("{prefix} publish: attention {id} failed after {} attempts", delays.len() + 1); return Outcome::Failed; }
        tokio::select! { _ = stop.changed() => return Outcome::Done, _ = tokio::time::sleep(Duration::from_secs(delays[attempt])) => {} }
    }
    Outcome::Done
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Mutex, atomic::{AtomicUsize, Ordering}};
    struct Output(AtomicUsize);
    impl Destination for Output {
        fn prefix(&self) -> &str { "test" }
        fn quiet(&self, _: &Store, _: chrono::DateTime<chrono_tz::Tz>) -> bool { false }
        fn skip_old_on_start(&self) -> bool { false }
        async fn send(&self, _: Notice) -> Sent { self.0.fetch_add(1, Ordering::SeqCst); Sent::Done }
    }
    #[tokio::test(start_paused = true)]
    async fn notice_question_occurrences_and_legacy_marker() {
        let store = Store::open_in_memory().unwrap();
        let mut item = Attention { id: 0, node: "n".into(), session: "s".into(), kind: "needs_you".into(), title: "t".into(), cwd: "/".into(), detail: Some("detail".into()), question_id: Some("q".into()), options: None, since: 1, created_at: 1, updated_at: 1, resolved_at: None, resolution: None };
        let first = store.upsert_attention(&item).unwrap().0;
        let shared: Shared = Arc::new(Mutex::new((store, HashMap::new(), HashMap::new(), HashSet::new(), Duration::from_secs(1), HashMap::new(), Duration::from_secs(1), HashMap::new(), tokio::sync::broadcast::channel(16).0, tokio::sync::mpsc::channel(16).0)));
        let output = Arc::new(Output(AtomicUsize::new(0)));
        let (stop, rx) = watch::channel(false);
        let task = tokio::spawn(run(shared.clone(), output.clone(), rx));
        for _ in 0..10 { tokio::task::yield_now().await; }
        assert_eq!(output.0.load(Ordering::SeqCst), 1);
        {
            let guard = shared.lock().unwrap();
            guard.0.resolve_attention(first.id, "cleared", 10).unwrap();
            item.created_at = 609;
            assert_eq!(guard.0.upsert_attention(&item).unwrap().0.id, first.id);
        }
        tokio::time::advance(Duration::from_secs(60)).await;
        for _ in 0..10 { tokio::task::yield_now().await; }
        assert_eq!(output.0.load(Ordering::SeqCst), 1);
        {
            let guard = shared.lock().unwrap();
            guard.0.resolve_attention(first.id, "cleared", 610).unwrap();
            item.created_at = 1210;
            assert_ne!(guard.0.upsert_attention(&item).unwrap().0.id, first.id);
        }
        tokio::time::advance(Duration::from_secs(60)).await;
        for _ in 0..10 { tokio::task::yield_now().await; }
        assert_eq!(output.0.load(Ordering::SeqCst), 2);
        {
            let guard = shared.lock().unwrap();
            let current = guard.0.list_attention(true).unwrap().pop().unwrap();
            guard.0.resolve_attention(current.id, "cleared", 1220).unwrap();
            item.created_at = 1820;
            let next = guard.0.upsert_attention(&item).unwrap().0;
            guard.0.set_setting(&event_key_for(&next, "test"), "1").unwrap();
        }
        tokio::time::advance(Duration::from_secs(60)).await;
        for _ in 0..10 { tokio::task::yield_now().await; }
        assert_eq!(output.0.load(Ordering::SeqCst), 3);
        stop.send(true).unwrap();
        task.await.unwrap();
    }
    #[tokio::test(start_paused = true)]
    async fn notice_idless_publishes_immediately() {
        let store = Store::open_in_memory().unwrap();
        let item = Attention { id: 0, node: "n".into(), session: "s".into(), kind: "needs_you".into(), title: "t".into(), cwd: "/".into(), detail: Some("detail".into()), question_id: None, options: None, since: 1, created_at: 1, updated_at: 1, resolved_at: None, resolution: None };
        let item = store.upsert_attention(&item).unwrap().0;
        let shared: Shared = Arc::new(Mutex::new((store, HashMap::new(), HashMap::new(), HashSet::new(), Duration::from_secs(1), HashMap::new(), Duration::from_secs(1), HashMap::new(), tokio::sync::broadcast::channel(16).0, tokio::sync::mpsc::channel(16).0)));
        let output = Arc::new(Output(AtomicUsize::new(0)));
        let (_stop, rx) = watch::channel(false);
        let key = event_key_for(&item, "test");
        let sender = output.clone();
        let task = tokio::spawn(async move { publish(shared, sender, item.id, &key, rx).await });
        tokio::task::yield_now().await;
        assert_eq!(output.0.load(Ordering::SeqCst), 1);
        task.await.unwrap();
        assert_eq!(output.0.load(Ordering::SeqCst), 1);
    }
}

async fn publish_summary<D: Destination>(
    shared: Shared, destination: Arc<D>, entries: &[(String, i64)],
    mut stop: watch::Receiver<bool>,
) -> Outcome {
    let prefix = destination.prefix();
    let body = format!("Mientras estabas en no molestar han llegado {} avisos.", entries.len());
    let delays = [1, 2, 5, 15, 30, 60];
    for attempt in 0..=delays.len() {
        let now = chrono::Utc::now().with_timezone(&chrono_tz::Europe::Madrid);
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
                for (key, id) in entries {
                    store.set_setting(key, &format!("sent:{id}"))?;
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
