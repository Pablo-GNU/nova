//! Optional, isolated HTTP publisher for control attention items.
use crate::{daemon::serve::Shared, storage::{Attention, Store}};
use std::{collections::{HashMap, HashSet}, time::{Duration, SystemTime, UNIX_EPOCH}};
use tokio::{io::{AsyncReadExt, AsyncWriteExt}, net::TcpStream, sync::watch, task::JoinSet};

struct Config { host: String, topic: String, token: String }
impl Config {
    fn load() -> Result<Option<Self>, &'static str> {
        let values = ["NOVA_NTFY_URL", "NOVA_NTFY_TOPIC", "NOVA_NTFY_TOKEN"].map(|key| std::env::var(key).unwrap_or_default());
        if values.iter().all(String::is_empty) { return Ok(None); }
        if values.iter().any(String::is_empty) { return Err("NOVA_NTFY_URL, NOVA_NTFY_TOPIC and NOVA_NTFY_TOKEN must all be set"); }
        let host = values[0].strip_prefix("http://").ok_or("NOVA_NTFY_URL must use http:// (HTTPS is not supported)")?.trim_end_matches('/');
        if host.is_empty() || host.bytes().any(|b| b <= b' ' || b >= 127 || b == b'/' || b == b'@' || b == b'?' || b == b'#') { return Err("invalid NOVA_NTFY_URL authority"); }
        if !values[1].bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')) { return Err("invalid NOVA_NTFY_TOPIC"); }
        if !values[2].bytes().all(|b| (33..=126).contains(&b)) { return Err("invalid NOVA_NTFY_TOKEN"); }
        Ok(Some(Self { host: host.into(), topic: values[1].clone(), token: values[2].clone() }))
    }
}

fn is_permission(item: &Attention) -> bool {
    let session = &item.session;
    (session.starts_with("nova.action.") && !session.starts_with("nova.action.outcome."))
        || session.starts_with("nova.desktop:")
        || session.starts_with("nova.secret.confirm:")
        || session.starts_with("nova.schedule.confirm:")
}

fn phones_quiet(store: &Store, now: chrono::DateTime<chrono_tz::Tz>) -> bool {
    let Ok(nodes) = store.list_nodes() else {
        return false;
    };
    let phones: Vec<_> = nodes.iter().filter(|node| {
        crate::daemon::quiet_ops::kind_of(node) == Some(crate::services::quiet::Kind::Phone)
    }).collect();
    !phones.is_empty() && phones.iter().all(|node| {
        crate::daemon::quiet_ops::is_quiet(store, &node.id, now)
    })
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

pub(crate) fn event_key(item: &Attention) -> String {
    let identity = item.question_id.as_ref().filter(|_| item.kind == "needs_you").map(|q| format!("q{}", q.as_bytes().iter().map(|b| format!("{b:02x}")).collect::<String>())).unwrap_or_else(|| format!("s{}", item.since));
    format!("ntfy.sent.{}.{}.{}", item.id, item.kind, identity)
}

fn held_key(key: &str) -> String {
    format!("ntfy.held.{}", key.strip_prefix("ntfy.sent.").unwrap())
}

fn load_held(shared: &Shared) -> Option<HashMap<String, i64>> {
    let guard = shared.lock().map_err(|e| eprintln!("ntfy lock: {e}")).ok()?;
    let items = guard.0.list_attention(true)
        .map_err(|e| eprintln!("ntfy load held attention: {e}")).ok()?;
    let mut held = HashMap::new();
    for item in items {
        if !super::attention::visible(&item.kind) { continue; }
        let key = event_key(&item);
        let marked = guard.0.get_setting(&held_key(&key))
            .map_err(|e| eprintln!("ntfy read held marker: {e}")).ok()?;
        let sent = guard.0.get_setting(&key)
            .map_err(|e| eprintln!("ntfy read marker: {e}")).ok()?;
        if marked.as_deref() == Some("1") && sent.is_none() {
            held.insert(key, item.id);
        }
    }
    Some(held)
}

fn current(shared: &Shared, id: i64, key: &str) -> Option<Attention> {
    let guard = match shared.lock() { Ok(g) => g, Err(e) => { eprintln!("ntfy lock: {e}"); return None; } };
    match guard.0.get_attention(id) {
        Ok(item) if item.resolved_at.is_none() && super::attention::visible(&item.kind) && event_key(&item) == key => Some(item),
        Ok(_) => None,
        Err(e) => { eprintln!("ntfy attention {id}: {e}"); None }
    }
}

pub(crate) async fn run(shared: Shared, mut shutdown: watch::Receiver<bool>) {
    let config = match Config::load() { Ok(Some(config)) => std::sync::Arc::new(config), Ok(None) => return, Err(error) => { eprintln!("ntfy config: {error}"); return; } };
    let mut changes = match shared.lock() { Ok(g) => g.8.subscribe(), Err(e) => { eprintln!("ntfy lock: {e}"); return; } };
    let mut quiet_changed = crate::daemon::quiet_ops::subscribe_changes();
    let mut jobs = JoinSet::new();
    let mut started = HashSet::new();
    let mut deferred = HashMap::new();
    let loaded_held = load_held(&shared);
    let mut held_loaded = loaded_held.is_some();
    let mut held = loaded_held.unwrap_or_default();
    let mut initial = true;
    let mut rescan = tokio::time::interval(Duration::from_secs(60));
    rescan.tick().await;
    loop {
        if !held_loaded {
            if let Some(loaded) = load_held(&shared) {
                held.extend(loaded);
                held_loaded = true;
            }
        }
        let items = match shared.lock() { Ok(g) => match g.0.list_attention(true) { Ok(items) => Some(items), Err(e) => { eprintln!("ntfy list attention: {e}"); None } }, Err(e) => { eprintln!("ntfy lock: {e}"); None } };
        if let Some(items) = items {
            let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() as i64;
            let quiet_now = chrono::Utc::now().with_timezone(&chrono_tz::Europe::Madrid);
            let quiet = shared.lock().ok().is_some_and(|g| phones_quiet(&g.0, quiet_now));
            if !quiet && !held.is_empty() && jobs.is_empty() {
                held.retain(|key, id| current(&shared, *id, key).is_some());
                if held.len() == 1 {
                    held.clear();
                } else if held.len() >= 2 && !deferred.get("ntfy.summary")
                    .is_some_and(|until| *until > tokio::time::Instant::now()) {
                    let keys: Vec<String> = held.keys().cloned().collect();
                    let shared = shared.clone();
                    let config = config.clone();
                    let stop = shutdown.clone();
                    jobs.spawn(async move {
                        let outcome = publish_summary(shared, config, &keys, stop).await;
                        ("ntfy.summary".to_string(), outcome, keys)
                    });
                }
            }
            for item in items {
                if !super::attention::visible(&item.kind) { continue; }
                let key = event_key(&item);
                if started.contains(&key) || deferred.get(&key).is_some_and(|until| *until > tokio::time::Instant::now()) { continue; }
                deferred.remove(&key);
                let sent = match shared.lock() { Ok(g) => match g.0.get_setting(&key) { Ok(value) => value.is_some(), Err(e) => { eprintln!("ntfy read marker: {e}"); continue; } }, Err(e) => { eprintln!("ntfy lock: {e}"); continue; } };
                // The old publisher recorded only the row id. Migrate its first observed
                // event once, so subsequent events on the same row remain publishable.
                let legacy_key = format!("ntfy.sent.{}", item.id);
                let migrated = match shared.lock() {
                    Ok(g) => match g.0.get_setting(&legacy_key) {
                        Ok(Some(value)) if value == "1" => {
                            match g.0.set_setting(&key, "1").and_then(|_| g.0.set_setting(&legacy_key, &key)) {
                                Ok(()) => true,
                                Err(e) => { eprintln!("ntfy migrate marker: {e}"); continue; }
                            }
                        },
                        Ok(_) => false,
                        Err(e) => { eprintln!("ntfy read legacy marker: {e}"); continue; }
                    },
                    Err(e) => { eprintln!("ntfy lock: {e}"); continue; }
                };
                if sent || migrated { continue; }
                if held.contains_key(&key) { continue; }
                if plan(quiet, &item) == Plan::Hold {
                    match shared.lock() {
                        Ok(g) => if let Err(e) = g.0.set_setting(&held_key(&key), "1") {
                            eprintln!("ntfy save held marker: {e}");
                        },
                        Err(e) => eprintln!("ntfy lock: {e}"),
                    }
                    held.insert(key, item.id);
                    continue;
                }
                if !held_loaded { continue; }
                let was_held = match shared.lock() {
                    Ok(g) => match g.0.get_setting(&held_key(&key)) {
                        Ok(value) => value.as_deref() == Some("1"),
                        Err(e) => { eprintln!("ntfy read held marker: {e}"); continue; }
                    },
                    Err(e) => { eprintln!("ntfy lock: {e}"); continue; }
                };
                if initial && !was_held && item.created_at < now - 600 {
                    match shared.lock() { Ok(g) => if let Err(e) = g.0.set_setting(&key, "1") { eprintln!("ntfy save old marker: {e}"); }, Err(e) => eprintln!("ntfy lock: {e}") }
                    continue;
                }
                // Only one HTTP publisher is active at once; leave remaining items for the next scan.
                if !jobs.is_empty() { continue; }
                started.insert(key.clone());
                let shared = shared.clone(); let config = config.clone(); let stop = shutdown.clone();
                jobs.spawn(async move {
                    let outcome = publish(shared, config, item.id, &key, stop).await;
                    (key, outcome, Vec::new())
                });
            }
            if held_loaded { initial = false; }
        }
        tokio::select! {
            _ = shutdown.changed() => break,
            _ = rescan.tick() => {},
            _ = quiet_changed.recv() => {},
            result = changes.recv() => match result { Err(tokio::sync::broadcast::error::RecvError::Closed) => { eprintln!("ntfy change stream closed"); break; }, Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => eprintln!("ntfy change stream lagged by {n}"), Ok(_) => {} },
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
                Err(error) => { eprintln!("ntfy worker: {error}"); started.clear(); }
            },
        }
    }
    jobs.shutdown().await;
}

async fn publish(shared: Shared, config: std::sync::Arc<Config>, id: i64, key: &str, mut stop: watch::Receiver<bool>) -> Outcome {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(if current(&shared, id, key).is_some_and(|i| i.kind == "needs_you") { 5 } else { 8 });
    loop {
        let Some(item) = current(&shared, id, key) else { return Outcome::Done };
        let detail = item.detail.as_deref().filter(|s| !s.trim().is_empty());
        let ready = if item.kind == "needs_you" { detail.is_some() } else { detail.is_some_and(|s| s != format!("{} terminó", item.title) && s != format!("{} falló", item.title)) };
        if ready || tokio::time::Instant::now() >= deadline { break; }
        tokio::select! { _ = stop.changed() => return Outcome::Done, _ = tokio::time::sleep(Duration::from_millis(100)) => {} }
    }
    let delays = [1, 2, 5, 15, 30, 60];
    for attempt in 0..=delays.len() {
        let Some(item) = current(&shared, id, key) else { return Outcome::Done };
        let now = chrono::Utc::now().with_timezone(&chrono_tz::Europe::Madrid);
        let quiet = shared.lock().ok().is_some_and(|guard| phones_quiet(&guard.0, now));
        let decision = plan(quiet, &item);
        if decision == Plan::Hold { return Outcome::Held; }
        let silent = decision == Plan::SendSilently;
        let result = tokio::select! {
            _ = stop.changed() => return Outcome::Done,
            result = tokio::time::timeout(Duration::from_secs(5), send(&config, &item, silent)) => {
                result
            }
        };
        if matches!(result, Ok(Ok(()))) {
            match shared.lock() { Ok(g) => if let Err(e) = g.0.set_setting(key, "1") { eprintln!("ntfy persist attention {id}: {e}"); }, Err(e) => eprintln!("ntfy lock: {e}") }
            return Outcome::Done;
        }
        if attempt == delays.len() { eprintln!("ntfy publish: attention {id} failed after {} attempts", delays.len() + 1); return Outcome::Failed; }
        tokio::select! { _ = stop.changed() => return Outcome::Done, _ = tokio::time::sleep(Duration::from_secs(delays[attempt])) => {} }
    }
    Outcome::Done
}

async fn publish_summary(
    shared: Shared, config: std::sync::Arc<Config>, keys: &[String],
    mut stop: watch::Receiver<bool>,
) -> Outcome {
    let body = format!("Mientras estabas en no molestar han llegado {} avisos.", keys.len());
    let delays = [1, 2, 5, 15, 30, 60];
    for attempt in 0..=delays.len() {
        let now = chrono::Utc::now().with_timezone(&chrono_tz::Europe::Madrid);
        if shared.lock().ok().is_some_and(|guard| phones_quiet(&guard.0, now)) {
            return Outcome::Held;
        }
        let result = tokio::select! {
            _ = stop.changed() => return Outcome::Failed,
            result = tokio::time::timeout(Duration::from_secs(5),
                send_request(&config, "Nova", &body, "default", "white_check_mark")) => result,
        };
        if matches!(result, Ok(Ok(()))) {
            let Ok(guard) = shared.lock() else { return Outcome::Failed };
            if let Err(error) = guard.0.transaction(|store| {
                for key in keys {
                    store.set_setting(key, "1")?;
                }
                Ok(())
            }) {
                eprintln!("ntfy persist summary: {error}");
                return Outcome::Failed;
            }
            return Outcome::Done;
        }
        if attempt == delays.len() {
            eprintln!("ntfy publish: summary failed after {} attempts", delays.len() + 1);
            return Outcome::Failed;
        }
        tokio::select! {
            _ = stop.changed() => return Outcome::Failed,
            _ = tokio::time::sleep(Duration::from_secs(delays[attempt])) => {}
        }
    }
    Outcome::Failed
}

async fn send(config: &Config, item: &Attention, silent: bool) -> std::io::Result<()> {
    let title: String = item.node.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    let text = if crate::daemon::secret_proposals::is_proposal(&item.session) { item.title.as_str() } else { item.detail.as_deref().filter(|s| !s.is_empty()).or_else(|| if item.title.is_empty() { None } else { Some(item.title.as_str()) }).unwrap_or("Pregunta no disponible") };
    let body: String = text.chars().take(300).collect();
    let (priority, tags) = if item.kind == "needs_you" { ("high", "question") } else if item.kind == "failed" { ("default", "x") } else { ("default", "white_check_mark") };
    let priority = if silent { "min" } else { priority };
    let tags = if silent { "" } else { tags };
    send_request(config, &title, &body, priority, tags).await
}

async fn send_request(
    config: &Config, title: &str, body: &str, priority: &str, tags: &str,
) -> std::io::Result<()> {
    let address = if config.host.contains(':') {
        config.host.clone()
    } else {
        format!("{}:80", config.host)
    };
    let mut stream = TcpStream::connect(address).await?;
    let tags = if tags.is_empty() { String::new() } else { format!("Tags: {tags}\r\n") };
    let request = format!(
        concat!("POST /{} HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\n",
            "Title: Nova · {}\r\nPriority: {}\r\n{}Click: nova://notifications\r\n",
            "Content-Length: {}\r\nConnection: close\r\n\r\n{}"),
        config.topic, config.host, config.token, title, priority, tags, body.len(), body,
    );
    stream.write_all(request.as_bytes()).await?;
    let mut response = Vec::new();
    loop {
        let mut b = [0; 1];
        if stream.read(&mut b).await? == 0 { break; }
        response.push(b[0]);
        if response.ends_with(b"\r\n") || response.len() >= 1024 { break; }
    }
    let status = std::str::from_utf8(&response).ok().and_then(|s| s.split_whitespace().nth(1)).and_then(|s| s.parse::<u16>().ok());
    if status.is_some_and(|s| (200..300).contains(&s)) { Ok(()) } else { Err(std::io::Error::other("ntfy returned an invalid or unsuccessful response")) }
}
