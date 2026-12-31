use std::collections::{HashMap, HashSet};
use std::time::Duration;
use crate::daemon::{quiet_ops, serve::{ScheduledVoice, Shared}};
use crate::storage::Attention;
use tokio::sync::{broadcast, watch};
use tokio::time::Instant;

type Key = String;

struct Terminal {
    announced: HashSet<Key>,
    in_flight: HashSet<Key>,
    connection: u64,
    persisted: bool,
    started: std::sync::Arc<std::sync::Mutex<Vec<Key>>>,
}

fn voice_changes() -> &'static broadcast::Sender<()> {
    static CHANGES: std::sync::OnceLock<broadcast::Sender<()>> = std::sync::OnceLock::new();
    CHANGES.get_or_init(|| broadcast::channel(16).0)
}

pub(crate) fn voice_enabled() {
    let _ = voice_changes().send(());
}

pub(crate) fn phrase(count: usize) -> String {
    if count == 1 {
        "Tienes una notificación pendiente en el móvil para revisar.".to_string()
    } else {
        format!("Tienes {count} notificaciones pendientes en el móvil para revisar.")
    }
}

#[cfg(test)]
fn plan(
    keys: &[Key], announced: &HashSet<Key>, in_flight: &HashSet<Key>,
    first_seen: &HashMap<Key, Instant>, quiet: bool, online: bool, now: Instant,
) -> (Vec<Key>, Option<Instant>) {
    plan_with_core(keys, announced, in_flight, first_seen, &HashSet::new(), quiet, online, now)
}

fn plan_with_core(
    keys: &[Key], announced: &HashSet<Key>, in_flight: &HashSet<Key>,
    first_seen: &HashMap<Key, Instant>, core_keys: &HashSet<Key>, quiet: bool, online: bool, now: Instant,
) -> (Vec<Key>, Option<Instant>) {
    if quiet || !online { return (Vec::new(), None); }
    let mut pending: Vec<_> = keys.iter().filter(|key| {
        !announced.contains(*key) && !in_flight.contains(*key)
    }).cloned().collect();
    pending.sort();
    if pending.is_empty() { return (pending, None); }
    let age = |key: &Key| if key.contains(".needs_you.s") && !core_keys.contains(key) { 10 } else { 3 };
    let ready_at = |key: &Key| first_seen.get(key).map(|seen| *seen + Duration::from_secs(age(key)));
    let due_for = |keys: &[Key]| {
        let first = keys.iter().filter_map(|key| ready_at(key).map(|at| (at, age(key)))).min_by_key(|(at, _)| *at);
        first.and_then(|(earliest, minimum_age)| {
            let latest = keys.iter().filter(|key| age(key) == minimum_age).filter_map(&ready_at).max()?;
            Some(latest.min(earliest + Duration::from_secs(3)))
        })
    };
    let Some(due) = due_for(&pending) else { return (Vec::new(), None) };
    if now < due { return (Vec::new(), Some(due)); }
    let (ready, waiting): (Vec<_>, Vec<_>) = pending.into_iter().partition(|key| {
        ready_at(key).is_some_and(|at| at <= now)
    });
    let next = due_for(&waiting);
    (ready, next)
}

fn read_marker(
    store: &crate::storage::Store, id: &str,
) -> crate::storage::Result<Option<HashSet<Key>>> {
    let Some(value) = store.get_setting(&format!("terminal.notices.{id}"))? else {
        return Ok(None);
    };
    match serde_json::from_str::<Vec<Key>>(&value) {
        Ok(keys) => Ok(Some(keys.into_iter().collect())),
        _ => {
            eprintln!("terminal notice {id}: invalid marker");
            Ok(None)
        }
    }
}

fn initial_terminal(
    store: &crate::storage::Store, id: &str, items: &[Attention], connection: u64,
) -> Terminal {
    let marker = match read_marker(store, id) {
        Ok(marker) => marker,
        Err(error) => { eprintln!("terminal notice {id}: marker: {error}"); None }
    };
    let persisted = marker.is_some();
    let announced = marker.unwrap_or_else(|| {
        let mut keys: Vec<_> = items.iter()
            .filter(|item| item.updated_at < chrono::Utc::now().timestamp() - 600)
            .map(super::notice_engine::event_key).collect();
        keys.sort();
        keys.into_iter().collect()
    });
    Terminal { announced, in_flight: HashSet::new(), connection, persisted,
        started: Default::default() }
}

fn retained_keys(items: &[Attention], now: i64) -> HashSet<Key> {
    items.iter().filter(|item| item.kind == "needs_you"
        && item.resolved_at.is_none_or(|at| at > now.saturating_sub(600)))
        .map(super::notice_engine::event_key).collect()
}

fn idless_marker(key: &str) -> Option<String> {
    let (id, _) = key.strip_prefix("ntfy.sent.")?.split_once(".needs_you.s")?;
    id.parse::<i64>().ok().map(|id| format!("idless:{id}"))
}

fn reconcile_announced(announced: &mut HashSet<Key>, items: &[Attention], open: &HashSet<Key>, now: i64) {
    let eligible: Vec<_> = items.iter().filter(|item| item.kind == "needs_you"
        && item.resolved_at.is_none_or(|at| at > now.saturating_sub(600))).collect();
    for item in &eligible {
        let marker = format!("idless:{}", item.id);
        let key = super::notice_engine::event_key(item);
        if item.question_id.is_none() && announced.contains(&key) { announced.insert(marker); }
        else if item.resolved_at.is_none() && item.question_id.is_some() && announced.remove(&marker) {
            announced.insert(key);
        }
    }
    let mut retained = retained_keys(items, now);
    retained.extend(open.iter().cloned());
    for item in &eligible {
        retained.insert(format!("idless:{}", item.id));
    }
    announced.retain(|key| retained.contains(key));
}

fn persist_marker(
    store: &crate::storage::Store, id: &str, terminal: &mut Terminal, open: &HashSet<Key>, items: &[Attention],
) -> crate::storage::Result<()> {
    if terminal.persisted { return Ok(()); }
    if let Some(keys) = read_marker(store, id)? { terminal.announced.extend(keys); }
    reconcile_announced(&mut terminal.announced, items, open, chrono::Utc::now().timestamp());
    let mut keys: Vec<_> = terminal.announced.iter().cloned().collect();
    keys.sort();
    let value = serde_json::to_string(&keys).expect("serializing marker keys");
    store.set_setting(&format!("terminal.notices.{id}"), &value)?;
    terminal.persisted = true;
    Ok(())
}

pub(crate) fn persist_started(shared: &Shared, id: &str, keys: &[Key]) {
    let Ok(guard) = shared.lock() else { return };
    let Ok(items) = guard.0.list_attention_since(chrono::Utc::now().timestamp().saturating_sub(600)) else { return };
    let open = items.iter().filter(|item| item.resolved_at.is_none() && item.kind == "needs_you")
        .map(super::notice_engine::event_key).collect();
    let mut terminal = initial_terminal(&guard.0, id, &items.iter().filter(|item| item.resolved_at.is_none()).cloned().collect::<Vec<_>>(), 0);
    terminal.announced.extend(keys.iter().cloned());
    terminal.announced.extend(keys.iter().filter_map(|key| idless_marker(key)));
    terminal.persisted = false;
    if let Err(error) = persist_marker(&guard.0, id, &mut terminal, &open, &items) {
        eprintln!("terminal notice {id}: persist: {error}");
    }
}

pub(crate) fn started(shared: &Shared, id: &str, connection: u64, keys: &[Key]) {
    let Ok(mut guard) = shared.lock() else { return };
    if !guard.7.get(id).is_some_and(|entry| entry.notice_connection == connection) { return; }
    if let Some(entry) = guard.7.get_mut(id) {
        if let Ok(mut started) = entry.notice_started.lock() {
            started.extend(keys.iter().cloned());
        }
    }
    voice_enabled();
}

pub(crate) async fn run(shared: Shared, mut shutdown: watch::Receiver<bool>) {
    let mut changes = match shared.lock() {
        Ok(guard) => guard.8.subscribe(),
        Err(_) => return,
    };
    let mut quiet_changes = quiet_ops::subscribe_changes();
    let mut voice_changes = voice_changes().subscribe();
    let mut rescan = tokio::time::interval(Duration::from_secs(60));
    let mut first_seen: HashMap<Key, Instant> = HashMap::new();
    let mut terminals: HashMap<String, Terminal> = HashMap::new();
    loop {
        let mut next_due: Option<Instant> = None;
        if let Ok(guard) = shared.lock() {
            match guard.0.list_attention_since(chrono::Utc::now().timestamp().saturating_sub(600)) {
                Ok(all_items) => {
                    let retained = retained_keys(&all_items, chrono::Utc::now().timestamp());
                    let items: Vec<_> = all_items.iter().filter(|item| item.resolved_at.is_none() && item.kind == "needs_you"
                        && super::attention::visible(&item.kind)).cloned().collect();
                    let keys: Vec<Key> = items.iter().map(super::notice_engine::event_key).collect();
                    let open: HashSet<_> = keys.iter().cloned().collect();
                    let core_keys: HashSet<_> = items.iter().filter(|item| item.node == "core")
                        .map(super::notice_engine::event_key).collect();
                    first_seen.retain(|key, _| open.contains(key));
                    let instant = Instant::now();
                    for key in &keys { first_seen.entry(key.clone()).or_insert(instant); }
                    let connected: HashSet<_> = guard.7.keys().cloned().collect();
                    for (id, terminal) in &mut terminals {
                        let started = terminal.started.lock().map(|mut started| {
                            std::mem::take(&mut *started)
                        }).unwrap_or_default();
                        for key in started {
                            terminal.in_flight.remove(&key);
                            if retained.contains(&key) || idless_marker(&key).is_some() {
                                if let Some(marker) = idless_marker(&key) { terminal.announced.insert(marker); }
                                terminal.announced.insert(key);
                                terminal.persisted = false;
                            }
                        }
                        let before = terminal.announced.clone();
                        reconcile_announced(&mut terminal.announced, &all_items, &open, chrono::Utc::now().timestamp());
                        if terminal.announced != before { terminal.persisted = false; }
                        terminal.in_flight.retain(|key| open.contains(key));
                        if !connected.contains(id) {
                            terminal.in_flight.clear();
                            if let Err(error) = persist_marker(&guard.0, id, terminal, &open, &all_items) {
                                eprintln!("terminal notice {id}: persist: {error}");
                            }
                        }
                    }
                    let now = chrono::Utc::now().with_timezone(&crate::services::time_zone::current());
                    let ids: Vec<_> = guard.7.keys().cloned().collect();
                    for id in ids {
                        let Ok(node) = guard.0.get_node(&id) else { continue };
                        if quiet_ops::kind_of(&node) != Some(super::quiet::Kind::Terminal) {
                            continue;
                        }
                        let entry = &guard.7[&id];
                        let connection = entry.notice_connection;
                        if !terminals.contains_key(&id) {
                            let mut terminal = initial_terminal(&guard.0, &id, &items, connection);
                            terminal.started = entry.notice_started.clone();
                            terminals.insert(id.clone(), terminal);
                        }
                        let terminal = terminals.get_mut(&id).unwrap();
                        if terminal.connection != connection {
                            terminal.connection = connection;
                            terminal.in_flight.clear();
                            terminal.started = guard.7[&id].notice_started.clone();
                            match read_marker(&guard.0, &id) {
                                Ok(Some(keys)) => terminal.announced.extend(keys),
                                Ok(None) => {},
                                Err(error) => eprintln!("terminal notice {id}: marker: {error}"),
                            }
                        }
                        let before = terminal.announced.clone();
                        reconcile_announced(&mut terminal.announced, &all_items, &open, chrono::Utc::now().timestamp());
                        if before != terminal.announced { terminal.persisted = false; }
                        if let Err(error) = persist_marker(&guard.0, &id, terminal, &open, &all_items) {
                            eprintln!("terminal notice {id}: persist: {error}");
                        }
                        let entry = &guard.7[&id];
                        let Some((sender, enabled)) = &entry.schedule_voice else { continue };
                        let online = !entry.sender.is_closed()
                            && enabled.load(std::sync::atomic::Ordering::SeqCst);
                        let quiet = quiet_ops::is_quiet(&guard.0, &id, now);
                        let (ready, due) = plan_with_core(&keys, &terminal.announced, &terminal.in_flight,
                            &first_seen, &core_keys, quiet, online, instant);
                        if let Some(due) = due {
                            next_due = Some(next_due.map_or(due, |old| old.min(due)));
                        }
                        if !ready.is_empty()
                            && sender.try_send(ScheduledVoice::Notice(ready.clone())).is_ok() {
                            terminal.in_flight.extend(ready);
                        }
                    }
                }
                Err(error) => eprintln!("terminal notice list: {error}"),
            }
        }
        tokio::select! {
            _ = shutdown.changed() => break,
            _ = changes.recv() => {},
            _ = quiet_changes.recv() => {},
            _ = voice_changes.recv() => {},
            _ = rescan.tick() => {},
            _ = async { match next_due {
                Some(deadline) => tokio::time::sleep_until(deadline).await,
                None => std::future::pending().await,
            }} => {},
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notice_storage_occurrences_are_announced_once_each() {
        for scenario in 0..4 {
            let store = crate::storage::Store::open_in_memory().unwrap();
            let clock = Instant::now();
            let mut input = item(0, 1000, "q1");
            let first = store.upsert_attention(&input).unwrap().0;
            let mut announced = HashSet::new();
            let mut count = 0;
            let mut announce = |row: &Attention, at: i64, announced: &mut HashSet<Key>| {
                let key = super::super::notice_engine::event_key(row);
                let open = HashSet::from([key.clone()]);
                let items = store.list_attention_since(at - 600).unwrap();
                reconcile_announced(announced, &items, &open, at);
                let seen = HashMap::from([(key.clone(), clock)]);
                let ready = plan(&[key], announced, &HashSet::new(), &seen, false, true,
                    clock + Duration::from_secs(10)).0;
                count += ready.len();
                announced.extend(ready);
            };
            announce(&first, 1000, &mut announced);
            store.resolve_attention(first.id, if scenario == 1 { "resolved" } else { "cleared" }, 1001).unwrap();
            let closed = store.list_attention_since(401).unwrap();
            reconcile_announced(&mut announced, &closed, &HashSet::new(), 1001);
            let at = 1001 + match scenario { 1 => 61, 2 => 601, _ => 1 };
            input.since = at; input.created_at = at; input.updated_at = at;
            if scenario == 0 || scenario == 3 { input.question_id = None; }
            let reopened = store.upsert_attention(&input).unwrap().0;
            if scenario == 0 || scenario == 3 { assert_eq!(reopened.id, first.id); }
            else { assert_ne!(reopened.id, first.id); }
            announce(&reopened, at, &mut announced);
            if scenario == 0 || scenario == 3 {
                input.question_id = Some(if scenario == 3 { "q2" } else { "q1" }.into());
                let enriched = store.upsert_attention(&input).unwrap().0;
                assert_eq!(enriched.id, first.id);
                announce(&enriched, at, &mut announced);
            }
            assert_eq!(count, if scenario == 0 { 1 } else { 2 }, "scenario {scenario}");
        }
    }

    #[test]
    fn notice_storage_returns_only_open_and_recently_resolved() {
        let store = crate::storage::Store::open_in_memory().unwrap();
        let mut a = item(0, 1, "a"); a.session = "a".into();
        let old = store.upsert_attention(&a).unwrap().0;
        store.resolve_attention(old.id, "cleared", 100).unwrap();
        a.session = "b".into(); let boundary = store.upsert_attention(&a).unwrap().0;
        store.resolve_attention(boundary.id, "cleared", 200).unwrap();
        a.session = "c".into(); let recent = store.upsert_attention(&a).unwrap().0;
        store.resolve_attention(recent.id, "cleared", 201).unwrap();
        a.session = "d".into(); let open = store.upsert_attention(&a).unwrap().0;
        let ids: Vec<_> = store.list_attention_since(200).unwrap().iter().map(|item| item.id).collect();
        assert_eq!(ids, vec![open.id, recent.id]);
    }

    #[test]
    fn notice_retains_closed_question_across_restart() {
        let store = crate::storage::Store::open_in_memory().unwrap();
        let now = chrono::Utc::now().timestamp();
        let question = store.upsert_attention(&item(0, now, "q")).unwrap().0;
        let key = super::super::notice_engine::event_key(&question);
        let mut terminal = initial_terminal(&store, "device", &[question.clone()], 1);
        terminal.announced.insert(key.clone());
        persist_marker(&store, "device", &mut terminal, &HashSet::from([key.clone()]), &store.list_attention_since(chrono::Utc::now().timestamp().saturating_sub(600)).unwrap()).unwrap();
        store.resolve_attention(question.id, "cleared", now).unwrap();
        terminal.persisted = false;
        persist_marker(&store, "device", &mut terminal, &HashSet::new(), &store.list_attention_since(chrono::Utc::now().timestamp().saturating_sub(600)).unwrap()).unwrap();
        let restarted = initial_terminal(&store, "device", &[], 2);
        assert!(restarted.announced.contains(&key));
    }

    #[test]
    fn notice_retention_uses_resolution_time_and_keeps_open_items() {
        let mut closed = item(1, 100, "q"); closed.resolved_at = Some(200);
        let key = super::super::notice_engine::event_key(&closed);
        assert!(retained_keys(&[closed.clone()], 799).contains(&key));
        assert!(!retained_keys(&[closed.clone()], 800).contains(&key));
        closed.resolved_at = None;
        assert!(retained_keys(&[closed], 5000).contains(&key));
    }

    #[test]
    fn notice_without_question_id_waits_ten_seconds() {
        let now = Instant::now();
        let mut question = item(5, 1, "q"); question.question_id = None;
        let key = super::super::notice_engine::event_key(&question);
        let keys = vec![key.clone()];
        let seen = HashMap::from([(key, now)]);
        assert!(plan(&keys, &HashSet::new(), &HashSet::new(), &seen, false, true, now + Duration::from_secs(3)).0.is_empty());
        assert_eq!(plan(&keys, &HashSet::new(), &HashSet::new(), &seen, false, true, now + Duration::from_secs(10)).0, keys);
    }

    #[test]
    fn notice_live_clear_idless_enrichment_is_once() {
        let store = crate::storage::Store::open_in_memory().unwrap();
        let now = chrono::Utc::now().timestamp(); let clock = Instant::now();
        let mut input = item(0, now, "q");
        let first = store.upsert_attention(&input).unwrap().0;
        let key = super::super::notice_engine::event_key(&first);
        let mut terminal = initial_terminal(&store, "board", &[first.clone()], 1);
        let seen = HashMap::from([(key.clone(), clock)]);
        let first_notice = plan(&[key.clone()], &terminal.announced, &terminal.in_flight, &seen, false, true, clock + Duration::from_secs(3)).0;
        assert_eq!(first_notice.len(), 1); terminal.announced.extend(first_notice);
        persist_marker(&store, "board", &mut terminal, &HashSet::from([key.clone()]), &store.list_attention_since(chrono::Utc::now().timestamp().saturating_sub(600)).unwrap()).unwrap();
        store.auto_clear(&first.node, &first.session, now + 1).unwrap();
        terminal.persisted = false; persist_marker(&store, "board", &mut terminal, &HashSet::new(), &store.list_attention_since(chrono::Utc::now().timestamp().saturating_sub(600)).unwrap()).unwrap();
        input.question_id = None; input.created_at = now + 1; input.updated_at = now + 1; input.since = now + 1;
        let sparse = store.upsert_attention(&input).unwrap().0;
        terminal.persisted = false; persist_marker(&store, "board", &mut terminal, &HashSet::from([super::super::notice_engine::event_key(&sparse)]), &store.list_attention_since(chrono::Utc::now().timestamp().saturating_sub(600)).unwrap()).unwrap();
        input.question_id = Some("q".into());
        let enriched = store.upsert_attention(&input).unwrap().0;
        terminal.persisted = false; persist_marker(&store, "board", &mut terminal, &HashSet::from([super::super::notice_engine::event_key(&enriched)]), &store.list_attention_since(chrono::Utc::now().timestamp().saturating_sub(600)).unwrap()).unwrap();
        assert!(plan(&[key.clone()], &terminal.announced, &terminal.in_flight, &seen, false, true, clock + Duration::from_secs(20)).0.is_empty());
        store.resolve_attention(enriched.id, "cleared", now + 5).unwrap();
        assert_eq!(store.list_attention(false).unwrap().len(), 1);
    }

    #[test]
    fn notice_idless_announcement_carries_to_enrichment_only() {
        let store = crate::storage::Store::open_in_memory().unwrap();
        let now = chrono::Utc::now().timestamp(); let clock = Instant::now();
        let mut input = item(0, now, "unused"); input.question_id = None;
        let sparse = store.upsert_attention(&input).unwrap().0;
        let sparse_key = super::super::notice_engine::event_key(&sparse);
        let mut terminal = initial_terminal(&store, "board", &[sparse.clone()], 1);
        let seen = HashMap::from([(sparse_key.clone(), clock)]);
        let notice = plan(&[sparse_key.clone()], &terminal.announced, &terminal.in_flight, &seen, false, true, clock + Duration::from_secs(10)).0;
        assert_eq!(notice.len(), 1); terminal.announced.extend(notice);
        persist_marker(&store, "board", &mut terminal, &HashSet::from([sparse_key]), &store.list_attention_since(chrono::Utc::now().timestamp().saturating_sub(600)).unwrap()).unwrap();
        input.question_id = Some("q".into());
        let enriched = store.upsert_attention(&input).unwrap().0;
        let key = super::super::notice_engine::event_key(&enriched);
        terminal.persisted = false; persist_marker(&store, "board", &mut terminal, &HashSet::from([key.clone()]), &store.list_attention_since(chrono::Utc::now().timestamp().saturating_sub(600)).unwrap()).unwrap();
        let seen = HashMap::from([(key.clone(), clock)]);
        assert!(plan(&[key], &terminal.announced, &terminal.in_flight, &seen, false, true, clock + Duration::from_secs(10)).0.is_empty());
        input.question_id = Some("another".into());
        let next = store.upsert_attention(&input).unwrap().0;
        let key = super::super::notice_engine::event_key(&next);
        terminal.persisted = false; persist_marker(&store, "board", &mut terminal, &HashSet::from([key.clone()]), &store.list_attention_since(chrono::Utc::now().timestamp().saturating_sub(600)).unwrap()).unwrap();
        let seen = HashMap::from([(key.clone(), clock)]);
        assert_eq!(plan(&[key.clone()], &terminal.announced, &terminal.in_flight, &seen, false, true, clock + Duration::from_secs(10)).0, vec![key]);
    }

    #[test]
    fn notice_identified_is_not_delayed_by_idless() {
        let now = Instant::now();
        let identified = super::super::notice_engine::event_key(&item(1, 1, "q"));
        let mut sparse = item(2, 1, "q"); sparse.question_id = None;
        let idless = super::super::notice_engine::event_key(&sparse);
        let keys = vec![identified.clone(), idless.clone()];
        let seen = keys.iter().map(|key| (key.clone(), now)).collect();
        let none = HashSet::new();
        let (ready, due) = plan(&keys, &none, &none, &seen, false, true, now + Duration::from_secs(3));
        assert_eq!(ready, vec![identified.clone()]);
        assert_eq!(due, Some(now + Duration::from_secs(10)));
        let (ready, _) = plan(&keys, &HashSet::from([identified]), &none, &seen, false, true, now + Duration::from_secs(10));
        assert_eq!(ready, vec![idless]);
    }

    #[test]
    fn notice_core_idless_is_ready_after_three_seconds() {
        let now = Instant::now();
        let mut question = item(5, 1, "q"); question.node = "core".into(); question.question_id = None;
        let key = super::super::notice_engine::event_key(&question);
        let keys = vec![key.clone()];
        let seen = HashMap::from([(key, now)]);
        assert_eq!(plan_with_core(&keys, &HashSet::new(), &HashSet::new(), &seen, &keys.iter().cloned().collect(), false, true, now + Duration::from_secs(3)).0, keys);
    }

    #[test]
    fn notice_old_question_marker_is_recognized() {
        let store = crate::storage::Store::open_in_memory().unwrap();
        let mut question = item(42, chrono::Utc::now().timestamp(), "question");
        question.question_id = Some("q".into());
        let mut repeated = question.clone(); repeated.id += 1;
        assert_ne!(super::super::notice_engine::event_key(&question), super::super::notice_engine::event_key(&repeated));
        let legacy = format!("ntfy.sent.{}.needs_you.q71", question.id);
        store.set_setting("terminal.notices.device", &serde_json::to_string(&vec![legacy]).unwrap()).unwrap();
        let terminal = initial_terminal(&store, "device", &[question.clone()], 1);
        assert!(terminal.announced.contains(&super::super::notice_engine::event_key(&question)));
    }

    fn load_announced(
        store: &crate::storage::Store, id: &str, items: &[Attention],
    ) -> crate::storage::Result<HashSet<Key>> {
        let mut terminal = initial_terminal(store, id, items, 0);
        let open = items.iter().map(super::super::notice_engine::event_key).collect();
        persist_marker(store, id, &mut terminal, &open, &store.list_attention_since(chrono::Utc::now().timestamp().saturating_sub(600))?)?;
        Ok(terminal.announced)
    }

    fn item(id: i64, updated_at: i64, question: &str) -> Attention {
        Attention { question: None,
            id, node: "n".into(), session: id.to_string(), kind: "needs_you".into(),
            title: "private".into(), cwd: "/".into(), detail: None,
            question_id: Some(question.into()), options: None, since: updated_at,
            created_at: updated_at, updated_at, resolved_at: None, resolution: None,
        }
    }

    #[test]
    fn terminal_notices_marker_first_run_and_restart() {
        let store = crate::storage::Store::open_in_memory().unwrap();
        let now = chrono::Utc::now().timestamp();
        let items = vec![item(1, now - 601, "old"), item(2, now, "recent")];
        let first = load_announced(&store, "board", &items).unwrap();
        assert_eq!(first, HashSet::from([super::super::notice_engine::event_key(&items[0])]));
        let old = vec![super::super::notice_engine::event_key(&items[0])];
        let seen = HashMap::from([(old[0].clone(), Instant::now() - Duration::from_secs(4))]);
        assert!(plan(&old, &first, &HashSet::new(), &seen, false, true,
            Instant::now()).0.is_empty());
        let key = super::super::notice_engine::event_key(&items[1]);
        store.set_setting("terminal.notices.board", &serde_json::to_string(&vec![&key]).unwrap())
            .unwrap();
        assert_eq!(load_announced(&store, "board", &items).unwrap(), HashSet::from([key]));
        store.set_setting("terminal.notices.board", "broken").unwrap();
        assert_eq!(load_announced(&store, "board", &items).unwrap(), first);
    }

    #[test]
    fn terminal_notices_first_sight_survives_reconnect_and_restart() {
        let store = crate::storage::Store::open_in_memory().unwrap();
        let now = chrono::Utc::now().timestamp();
        assert!(load_announced(&store, "fresh", &[]).unwrap().is_empty());
        assert_eq!(store.get_setting("terminal.notices.fresh").unwrap().as_deref(), Some("[]"));
        let items = vec![item(1, now - 601, "held")];
        assert!(load_announced(&store, "fresh", &items).unwrap().is_empty());
        assert!(load_announced(&store, "fresh", &items).unwrap().is_empty());
        let keys = vec![super::super::notice_engine::event_key(&items[0])];
        let seen = HashMap::from([(keys[0].clone(), Instant::now() - Duration::from_secs(4))]);
        let announced = load_announced(&store, "fresh", &items).unwrap();
        assert_eq!(plan(&keys, &announced, &HashSet::new(), &seen, false, true,
            Instant::now()).0, keys);
    }

    #[test]
    fn terminal_notices_invalid_marker_is_replaced_only_at_first_sight() {
        let store = crate::storage::Store::open_in_memory().unwrap();
        let now = chrono::Utc::now().timestamp();
        let mut items = vec![item(1, now - 601, "old"), item(2, now, "held")];
        store.set_setting("terminal.notices.bad", "broken").unwrap();
        let first = load_announced(&store, "bad", &items).unwrap();
        assert_eq!(first, HashSet::from([super::super::notice_engine::event_key(&items[0])]));
        let marker = store.get_setting("terminal.notices.bad").unwrap().unwrap();
        assert_eq!(serde_json::from_str::<HashSet<String>>(&marker).unwrap(), first);
        items[1].updated_at = now - 601;
        assert_eq!(load_announced(&store, "bad", &items).unwrap(), first);
    }

    #[test]
    fn terminal_notices_failed_initial_write_retries_without_marker() {
        let store = crate::storage::Store::open_in_memory().unwrap();
        let now = chrono::Utc::now().timestamp();
        let mut items = vec![item(1, now - 601, "baseline"), item(2, now, "fresh")];
        store.conn.pragma_update(None, "query_only", true).unwrap();
        let mut terminal = initial_terminal(&store, "readonly", &items, 1);
        let keys: Vec<_> = items.iter().map(super::super::notice_engine::event_key).collect();
        let open: HashSet<_> = keys.iter().cloned().collect();
        let seen = keys.iter().map(|key| (key.clone(), Instant::now() - Duration::from_secs(4)))
            .collect();
        assert!(persist_marker(&store, "readonly", &mut terminal, &open, &store.list_attention_since(chrono::Utc::now().timestamp().saturating_sub(600)).unwrap()).is_err());
        items[1].updated_at = now - 601;
        let (ready, _) = plan(&keys, &terminal.announced, &terminal.in_flight, &seen,
            false, true, Instant::now());
        assert_eq!(ready, vec![keys[1].clone()]);
        terminal.announced.extend(ready);
        assert!(persist_marker(&store, "readonly", &mut terminal, &open, &store.list_attention_since(chrono::Utc::now().timestamp().saturating_sub(600)).unwrap()).is_err());
        assert!(plan(&keys, &terminal.announced, &terminal.in_flight, &seen,
            false, true, Instant::now()).0.is_empty());
        store.conn.pragma_update(None, "query_only", false).unwrap();
        persist_marker(&store, "readonly", &mut terminal, &open, &store.list_attention_since(chrono::Utc::now().timestamp().saturating_sub(600)).unwrap()).unwrap();
        assert_eq!(read_marker(&store, "readonly").unwrap(), Some(open));
    }

    #[tokio::test(start_paused = true)]
    async fn terminal_notices_worker_keeps_baseline_through_failed_writes() {
        use crate::storage::{Node, NodeStatus, Role, Store};
        use std::sync::{Arc, Mutex};
        for recover in [true, false] {
            let store = Store::open_in_memory().unwrap();
            store.insert_node(&Node {
                id: "board".into(), display_name: "board".into(), parent_id: None,
                os: "esp32".into(), user: "u".into(), host: "h".into(), fingerprint: "f".into(),
                role: Role::Control, status: NodeStatus::Online, bound_at: 0, last_seen: None,
                client_version: None, inventory_json: None,
            }).unwrap();
            let now = chrono::Utc::now().timestamp();
            let old = store.upsert_attention(&item(0, now - 601, "old")).unwrap().0;
            let mut fresh = item(0, now, "fresh");
            fresh.session = "fresh".into();
            fresh = store.upsert_attention(&fresh).unwrap().0;
            let old_key = super::super::notice_engine::event_key(&old);
            let fresh_key = super::super::notice_engine::event_key(&fresh);
            store.conn.pragma_update(None, "query_only", true).unwrap();
            let (voice, mut received) = tokio::sync::mpsc::channel(8);
            let (entry, _control) = crate::daemon::serve::terminal_notice_test_entry(voice.clone());
            let (changes, _) = broadcast::channel(16);
            let shared: Shared = Arc::new(Mutex::new((
                store, HashMap::new(), HashMap::new(), HashSet::new(), Duration::from_secs(1),
                HashMap::new(), Duration::from_secs(1), HashMap::from([("board".into(), entry)]),
                changes, tokio::sync::mpsc::channel(8).0,
            )));
            let (stop, shutdown) = watch::channel(false);
            let worker = tokio::spawn(run(shared.clone(), shutdown));
            tokio::task::yield_now().await;
            {
                let guard = shared.lock().unwrap();
                assert!(guard.0.get_setting("terminal.notices.board").unwrap().is_none());
                guard.0.conn.pragma_update(None, "query_only", false).unwrap();
                fresh.updated_at = now - 601;
                guard.0.upsert_attention(&fresh).unwrap();
                guard.0.conn.pragma_update(None, "query_only", true).unwrap();
            }
            tokio::time::advance(Duration::from_secs(3)).await;
            let message = tokio::time::timeout(Duration::from_secs(1), received.recv())
                .await.unwrap().unwrap();
            let ScheduledVoice::Notice(keys) = message else { panic!("expected notice") };
            assert_eq!(keys, vec![fresh_key.clone()]);
            started(&shared, "board", 1, &keys);
            let (mut replacement, _replacement_control) =
                crate::daemon::serve::terminal_notice_test_entry(voice);
            replacement.notice_connection = 2;
            shared.lock().unwrap().7.insert("board".into(), replacement);
            tokio::task::yield_now().await;
            tokio::time::advance(Duration::from_secs(60)).await;
            assert!(received.try_recv().is_err());
            if recover {
                shared.lock().unwrap().0.conn.pragma_update(None, "query_only", false).unwrap();
                voice_enabled();
                tokio::task::yield_now().await;
                let marker = shared.lock().unwrap().0.get_setting("terminal.notices.board")
                    .unwrap().unwrap();
                assert_eq!(serde_json::from_str::<HashSet<Key>>(&marker).unwrap(),
                    HashSet::from([old_key, fresh_key]));
            } else {
                assert!(shared.lock().unwrap().0.get_setting("terminal.notices.board")
                    .unwrap().is_none());
            }
            stop.send(true).unwrap();
            worker.await.unwrap();
        }
    }

    #[test]
    fn terminal_notices_grouping_deadline_and_resolved_item() {
        let now = Instant::now();
        let keys = vec!["one".to_string(), "two".to_string()];
        let seen = HashMap::from([
            (keys[0].clone(), now), (keys[1].clone(), now + Duration::from_secs(5)),
        ]);
        let none = HashSet::new();
        let (ready, due) = plan(&keys, &none, &none, &seen, false, true,
            now + Duration::from_secs(5));
        assert!(ready.is_empty());
        assert_eq!(due, Some(now + Duration::from_secs(6)));
        let (ready, due) = plan(&keys, &none, &none, &seen, false, true,
            now + Duration::from_secs(6));
        assert_eq!(ready, vec![keys[0].clone()]);
        assert_eq!(due, Some(now + Duration::from_secs(8)));
        let remaining = vec![keys[1].clone()];
        let (ready, _) = plan(&remaining, &none, &none, &seen, false, true,
            now + Duration::from_secs(8));
        assert_eq!(ready, remaining);
    }

    #[test]
    fn terminal_notices_group_and_respect_per_terminal_state() {
        let now = Instant::now();
        let keys = vec!["one".to_string(), "two".to_string()];
        let seen = HashMap::from([(keys[0].clone(), now), (keys[1].clone(), now)]);
        let none = HashSet::new();
        assert!(plan(&keys, &none, &none, &seen, false, true, now).0.is_empty());
        let later = now + Duration::from_secs(3);
        assert_eq!(plan(&keys, &none, &none, &seen, false, true, later).0, keys);
        assert!(plan(&keys, &none, &none, &seen, true, true, later).0.is_empty());
        assert!(plan(&keys, &none, &none, &seen, false, false, later).0.is_empty());
        let sent = HashSet::from([keys[0].clone()]);
        assert_eq!(plan(&keys, &sent, &none, &seen, false, true, later).0, vec![keys[1].clone()]);
        assert_eq!(plan(&keys, &none, &sent, &seen, false, true, later).0, vec![keys[1].clone()]);
        assert_eq!(phrase(1), "Tienes una notificación pendiente en el móvil para revisar.");
        assert_eq!(phrase(2), "Tienes 2 notificaciones pendientes en el móvil para revisar.");
    }
}
