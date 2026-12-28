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

fn plan(
    keys: &[Key], announced: &HashSet<Key>, in_flight: &HashSet<Key>,
    first_seen: &HashMap<Key, Instant>, quiet: bool, online: bool, now: Instant,
) -> (Vec<Key>, Option<Instant>) {
    if quiet || !online { return (Vec::new(), None); }
    let mut pending: Vec<_> = keys.iter().filter(|key| {
        !announced.contains(*key) && !in_flight.contains(*key)
    }).cloned().collect();
    pending.sort();
    if pending.is_empty() { return (pending, None); }
    let oldest = pending.iter().filter_map(|key| first_seen.get(key)).min().copied();
    let newest = pending.iter().filter_map(|key| first_seen.get(key)).max().copied();
    let Some((oldest, newest)) = oldest.zip(newest) else { return (Vec::new(), None) };
    let due = (newest + Duration::from_secs(3)).min(oldest + Duration::from_secs(6));
    if now < due { return (Vec::new(), Some(due)); }
    let (ready, waiting): (Vec<_>, Vec<_>) = pending.into_iter().partition(|key| {
        first_seen.get(key).is_some_and(|seen| *seen + Duration::from_secs(3) <= now)
    });
    let oldest = waiting.iter().filter_map(|key| first_seen.get(key)).min().copied();
    let newest = waiting.iter().filter_map(|key| first_seen.get(key)).max().copied();
    let next = oldest.zip(newest).map(|(oldest, newest)| {
        (newest + Duration::from_secs(3)).min(oldest + Duration::from_secs(6))
    });
    (ready, next)
}

fn read_marker(
    store: &crate::storage::Store, id: &str,
) -> crate::storage::Result<Option<HashSet<Key>>> {
    let Some(value) = store.get_setting(&format!("terminal.notices.{id}"))? else {
        return Ok(None);
    };
    match serde_json::from_str::<Vec<Key>>(&value) {
        Ok(keys) if keys.len() <= 200 => Ok(Some(keys.into_iter().collect())),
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
        keys.truncate(200);
        keys.into_iter().collect()
    });
    Terminal { announced, in_flight: HashSet::new(), connection, persisted,
        started: Default::default() }
}

fn persist_marker(
    store: &crate::storage::Store, id: &str, terminal: &mut Terminal, open: &HashSet<Key>,
) -> crate::storage::Result<()> {
    if terminal.persisted { return Ok(()); }
    if let Some(keys) = read_marker(store, id)? { terminal.announced.extend(keys); }
    terminal.announced.retain(|key| open.contains(key));
    let mut keys: Vec<_> = terminal.announced.iter().cloned().collect();
    keys.sort();
    keys.truncate(200);
    let value = serde_json::to_string(&keys).expect("serializing marker keys");
    store.set_setting(&format!("terminal.notices.{id}"), &value)?;
    terminal.persisted = true;
    Ok(())
}

pub(crate) fn persist_started(shared: &Shared, id: &str, keys: &[Key]) {
    let Ok(guard) = shared.lock() else { return };
    let Ok(items) = guard.0.list_attention(true) else { return };
    let open = items.iter().filter(|item| item.kind == "needs_you")
        .map(super::notice_engine::event_key).collect();
    let mut terminal = initial_terminal(&guard.0, id, &items, 0);
    terminal.announced.extend(keys.iter().cloned());
    terminal.persisted = false;
    if let Err(error) = persist_marker(&guard.0, id, &mut terminal, &open) {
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
            match guard.0.list_attention(true) {
                Ok(items) => {
                    let items: Vec<_> = items.into_iter().filter(|item| item.kind == "needs_you"
                        && super::attention::visible(&item.kind)).collect();
                    let keys: Vec<Key> = items.iter().map(super::notice_engine::event_key).collect();
                    let open: HashSet<_> = keys.iter().cloned().collect();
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
                            if open.contains(&key) && terminal.announced.insert(key) {
                                terminal.persisted = false;
                            }
                        }
                        terminal.announced.retain(|key| open.contains(key));
                        terminal.in_flight.retain(|key| open.contains(key));
                        if !connected.contains(id) {
                            terminal.in_flight.clear();
                            if let Err(error) = persist_marker(&guard.0, id, terminal, &open) {
                                eprintln!("terminal notice {id}: persist: {error}");
                            }
                        }
                    }
                    let now = chrono::Utc::now().with_timezone(&chrono_tz::Europe::Madrid);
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
                        if let Err(error) = persist_marker(&guard.0, &id, terminal, &open) {
                            eprintln!("terminal notice {id}: persist: {error}");
                        }
                        let entry = &guard.7[&id];
                        let Some((sender, enabled)) = &entry.schedule_voice else { continue };
                        let online = !entry.sender.is_closed()
                            && enabled.load(std::sync::atomic::Ordering::SeqCst);
                        let quiet = quiet_ops::is_quiet(&guard.0, &id, now);
                        let (mut ready, due) = plan(&keys, &terminal.announced, &terminal.in_flight,
                            &first_seen, quiet, online, instant);
                        let room = 200usize.saturating_sub(
                            terminal.announced.len() + terminal.in_flight.len(),
                        );
                        ready.truncate(room);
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

    fn load_announced(
        store: &crate::storage::Store, id: &str, items: &[Attention],
    ) -> crate::storage::Result<HashSet<Key>> {
        let mut terminal = initial_terminal(store, id, items, 0);
        let open = items.iter().map(super::super::notice_engine::event_key).collect();
        persist_marker(store, id, &mut terminal, &open)?;
        Ok(terminal.announced)
    }

    fn item(id: i64, updated_at: i64, question: &str) -> Attention {
        Attention {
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
        assert!(persist_marker(&store, "readonly", &mut terminal, &open).is_err());
        items[1].updated_at = now - 601;
        let (ready, _) = plan(&keys, &terminal.announced, &terminal.in_flight, &seen,
            false, true, Instant::now());
        assert_eq!(ready, vec![keys[1].clone()]);
        terminal.announced.extend(ready);
        assert!(persist_marker(&store, "readonly", &mut terminal, &open).is_err());
        assert!(plan(&keys, &terminal.announced, &terminal.in_flight, &seen,
            false, true, Instant::now()).0.is_empty());
        store.conn.pragma_update(None, "query_only", false).unwrap();
        persist_marker(&store, "readonly", &mut terminal, &open).unwrap();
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
