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
    let ready = pending.into_iter().filter(|key| {
        first_seen.get(key).is_some_and(|seen| *seen + Duration::from_secs(3) <= now)
    }).collect();
    (ready, None)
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

fn load_announced(
    store: &crate::storage::Store, id: &str, items: &[Attention],
) -> crate::storage::Result<HashSet<Key>> {
    if let Some(keys) = read_marker(store, id)? { return Ok(keys); }
    let mut keys: Vec<Key> = items.iter()
        .filter(|item| item.updated_at < chrono::Utc::now().timestamp() - 600)
        .map(super::ntfy::event_key).collect();
    keys.sort();
    keys.truncate(200);
    let value = serde_json::to_string(&keys).expect("serializing marker keys");
    store.set_setting(&format!("terminal.notices.{id}"), &value)?;
    Ok(keys.into_iter().collect())
}

pub(crate) fn started(shared: &Shared, id: &str, connection: u64, keys: &[Key]) {
    let Ok(mut guard) = shared.lock() else { return };
    if !guard.7.get(id).is_some_and(|entry| entry.notice_connection == connection) { return; }
    let Ok(items) = guard.0.list_attention(true) else { return };
    let open: HashSet<Key> = items.iter().filter(|item| item.kind == "needs_you")
        .map(super::ntfy::event_key).collect();
    let mut announced = match read_marker(&guard.0, id) {
        Ok(value) => value.unwrap_or_default(),
        Err(error) => { eprintln!("terminal notice {id}: marker: {error}"); return; }
    };
    announced.extend(keys.iter().filter(|key| open.contains(*key)).cloned());
    announced.retain(|key| open.contains(key));
    let mut stored: Vec<_> = announced.into_iter().collect();
    stored.sort();
    stored.truncate(200);
    if let Ok(value) = serde_json::to_string(&stored) {
        if let Err(error) = guard.0.set_setting(&format!("terminal.notices.{id}"), &value) {
            eprintln!("terminal notice {id}: persist: {error}");
        }
    }
    if let Some(entry) = guard.7.get_mut(id) {
        entry.notice_started.extend(keys.iter().cloned());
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
        if let Ok(mut guard) = shared.lock() {
            match guard.0.list_attention(true) {
                Ok(items) => {
                    let items: Vec<_> = items.into_iter().filter(|item| item.kind == "needs_you"
                        && super::attention::visible(&item.kind)).collect();
                    let keys: Vec<Key> = items.iter().map(super::ntfy::event_key).collect();
                    let open: HashSet<_> = keys.iter().cloned().collect();
                    first_seen.retain(|key, _| open.contains(key));
                    let instant = Instant::now();
                    for key in &keys { first_seen.entry(key.clone()).or_insert(instant); }
                    let connected: HashSet<_> = guard.7.keys().cloned().collect();
                    for (id, terminal) in &mut terminals {
                        if !connected.contains(id) { terminal.in_flight.clear(); }
                        terminal.announced.retain(|key| open.contains(key));
                        terminal.in_flight.retain(|key| open.contains(key));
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
                            let announced = match load_announced(&guard.0, &id, &items) {
                                Ok(announced) => announced,
                                Err(error) => {
                                    eprintln!("terminal notice {id}: initialize: {error}");
                                    continue;
                                }
                            };
                            terminals.insert(id.clone(), Terminal {
                                announced, in_flight: HashSet::new(), connection,
                            });
                        }
                        let terminal = terminals.get_mut(&id).unwrap();
                        if terminal.connection != connection {
                            terminal.connection = connection;
                            terminal.in_flight.clear();
                            match read_marker(&guard.0, &id) {
                                Ok(Some(keys)) => terminal.announced.extend(keys),
                                Ok(None) => {},
                                Err(error) => eprintln!("terminal notice {id}: marker: {error}"),
                            }
                        }
                        let started =
                            std::mem::take(&mut guard.7.get_mut(&id).unwrap().notice_started);
                        for key in started {
                            terminal.in_flight.remove(&key);
                            terminal.announced.insert(key);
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
        assert_eq!(first, HashSet::from([super::super::ntfy::event_key(&items[0])]));
        let old = vec![super::super::ntfy::event_key(&items[0])];
        let seen = HashMap::from([(old[0].clone(), Instant::now() - Duration::from_secs(4))]);
        assert!(plan(&old, &first, &HashSet::new(), &seen, false, true,
            Instant::now()).0.is_empty());
        let key = super::super::ntfy::event_key(&items[1]);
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
        let keys = vec![super::super::ntfy::event_key(&items[0])];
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
        assert_eq!(first, HashSet::from([super::super::ntfy::event_key(&items[0])]));
        let marker = store.get_setting("terminal.notices.bad").unwrap().unwrap();
        assert_eq!(serde_json::from_str::<HashSet<String>>(&marker).unwrap(), first);
        items[1].updated_at = now - 601;
        assert_eq!(load_announced(&store, "bad", &items).unwrap(), first);
    }

    #[test]
    fn terminal_notices_failed_initial_write_retries_without_marker() {
        let store = crate::storage::Store::open_in_memory().unwrap();
        store.conn.pragma_update(None, "query_only", true).unwrap();
        assert!(load_announced(&store, "readonly", &[]).is_err());
        assert!(store.get_setting("terminal.notices.readonly").unwrap().is_none());
        store.conn.pragma_update(None, "query_only", false).unwrap();
        assert!(load_announced(&store, "readonly", &[]).unwrap().is_empty());
        assert_eq!(store.get_setting("terminal.notices.readonly").unwrap().as_deref(), Some("[]"));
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
        let (ready, _) = plan(&keys, &none, &none, &seen, false, true,
            now + Duration::from_secs(6));
        assert_eq!(ready, vec![keys[0].clone()]);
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
