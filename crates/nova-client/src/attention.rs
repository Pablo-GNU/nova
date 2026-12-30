//! Detection of attention-worthy session state changes without attaching sessions.
use crate::gss::SessionInfo;
use nova_proto::{AttentionEvent, AttentionKind};

pub fn attention_changes(before: &[SessionInfo], after: &[SessionInfo]) -> Vec<AttentionEvent> {
    let mut result = Vec::new();
    for session in after {
        let old = before.iter().find(|old| old.id == session.id);
        let previous = old.and_then(|s| s.state.as_str());
        let current = session.state.as_str();
        if old.is_some() && previous == current {
            continue;
        }
        let mut kinds = Vec::new();
        if previous == Some("waiting") {
            kinds.push(AttentionKind::Cleared);
        }
        match current {
            Some("waiting") => kinds.push(AttentionKind::NeedsYou),
            Some("error") => kinds.push(AttentionKind::Failed),
            Some("idle") if previous == Some("working") => kinds.push(AttentionKind::Finished),
            _ => {}
        }
        let title = if session.title.trim().is_empty() {
            std::path::Path::new(&session.cwd)
                .file_name()
                .and_then(|name| name.to_str())
                .filter(|name| !name.is_empty())
                .unwrap_or("Session")
                .to_owned()
        } else {
            session.title.clone()
        };
        for kind in kinds {
            result.push(AttentionEvent {
                session: session.id.clone(),
                kind,
                title: title.clone(),
                cwd: session.cwd.clone(),
                since: session.since.as_u64().unwrap_or_default(),
                detail: None,
                question_id: None,
                options: None,
                question: None,
                update_only: false,
            });
        }
    }
    for session in before {
        if !after.iter().any(|next| next.id == session.id) {
            result.push(make_event(session, AttentionKind::Cleared));
        }
    }
    result
}

#[cfg(any(unix, test))]
fn baseline_changes(sessions: &[SessionInfo]) -> Vec<AttentionEvent> {
    let mut result = Vec::new();
    for session in sessions {
        if session.state.as_str() != Some("waiting") {
            result.push(make_event(session, AttentionKind::Cleared));
        }
        result.extend(attention_changes(&[], std::slice::from_ref(session)));
    }
    result
}

#[cfg(unix)]
pub(crate) async fn watch(
    handler: std::sync::Arc<crate::Handler>,
    minor: std::sync::Arc<std::sync::atomic::AtomicU16>,
) {
    watch_socket_inner(handler, None, minor).await;
}

#[cfg(all(unix, test))]
pub(crate) async fn watch_socket(
    handler: std::sync::Arc<crate::Handler>,
    socket: Option<std::path::PathBuf>,
) {
    watch_socket_inner(
        handler,
        socket,
        std::sync::Arc::new(std::sync::atomic::AtomicU16::new(4)),
    )
    .await;
}

#[cfg(unix)]
pub(crate) async fn watch_socket_inner(
    handler: std::sync::Arc<crate::Handler>,
    socket: Option<std::path::PathBuf>,
    minor: std::sync::Arc<std::sync::atomic::AtomicU16>,
) {
    use crate::gss::GssClient;
    use std::{collections::HashMap, time::Duration};
    use tokio::time::{sleep, sleep_until, Instant};
    let debounce = std::env::var("NOVA_ATTENTION_DEBOUNCE_MS").ok()
        .and_then(|value| value.parse::<u64>().ok())
        .map(Duration::from_millis)
        .unwrap_or(Duration::from_secs(2))
        .min(Duration::from_secs(2));
    let mut delay = Duration::from_secs(5);
    // Retain committed states across reconnects to avoid replaying a terminal
    // baseline that was already delivered before the connection closed.
    let mut committed: HashMap<String, SessionInfo> = HashMap::new();
    loop {
        let client = match GssClient::connect_with_start(socket.clone(), || async {
            Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "server unavailable",
            ))
        })
        .await
        {
            Ok(client) => client,
            Err(_) => {
                sleep(delay).await;
                delay = (delay * 2).min(Duration::from_secs(60));
                continue;
            }
        };
        let mut events = client.subscribe();
        let mut notices = crate::sessions::notices();
        let mut replay_done = crate::sessions::replay_done();
        let initial = match client.list().await {
            Ok(sessions) => sessions.into_iter().filter(|s| s.parent_id.is_none()).collect::<Vec<_>>(),
            Err(_) => {
                sleep(delay).await;
                delay = (delay * 2).min(Duration::from_secs(60));
                continue;
            }
        };
        committed.retain(|id, _| initial.iter().any(|session| &session.id == id));
        let mut latest: HashMap<String, SessionInfo> = HashMap::new();
        let mut pending: HashMap<String, (SessionInfo, Instant, Instant, bool)> = HashMap::new();
        let mut generations: HashMap<String, u64> = HashMap::new();
        let mut run_starts: HashMap<String, u64> = HashMap::new();
        let mut generation = 0u64;
        let (fetched_tx, mut fetched_rx) = tokio::sync::mpsc::unbounded_channel();
        for session in initial {
            generation += 1;
            generations.insert(session.id.clone(), generation);
            for event in baseline_changes(std::slice::from_ref(&session)) {
                let already_sent = event.kind == AttentionKind::Failed
                    && committed.get(&session.id).is_some_and(|old| old.state == session.state && old.since == session.since);
                if !already_sent {
                    send_watched(&handler, event, &minor, generation, &fetched_tx, None).await;
                }
            }
            latest.insert(session.id.clone(), session.clone());
            committed.insert(session.id.clone(), session);
        }
        loop {
            let deadline = pending
                .values()
                .map(|(_, deadline, _, _)| *deadline)
                .min()
                .unwrap_or_else(|| Instant::now() + Duration::from_secs(86400));
            tokio::select! {
                value = events.recv() => match value {
                    Ok(value) if value["type"] == "nova_gss_closed" => break,
                    Ok(value) if value["type"] == "sessions" => {
                        if let Ok(sessions) = serde_json::from_value::<Vec<SessionInfo>>(value["sessions"].clone()) {
                            delay = Duration::from_secs(5);
                            let mut next = HashMap::new();
                            for session in sessions.into_iter().filter(|s| s.parent_id.is_none()) {
                                let previous = latest.get(&session.id).and_then(|old| old.state.as_str());
                                let changed = latest.get(&session.id).is_none_or(|old| old.state != session.state);
                                if changed && previous == Some("idle") && session.state.as_str() != Some("working") {
                                    run_starts.remove(&session.id);
                                }
                                if changed && session.state.as_str() == Some("working") && (matches!(previous, Some("idle" | "error")) || !run_starts.contains_key(&session.id)) {
                                    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis().min(u128::from(u64::MAX)) as u64;
                                    run_starts.insert(session.id.clone(), now);
                                }
                                if changed {
                                    generation += 1;
                                    generations.insert(session.id.clone(), generation);
                                    let now = Instant::now();
                                    let entry = pending.entry(session.id.clone()).or_insert_with(|| (session.clone(), now, now, false));
                                    entry.0 = session.clone();
                                    entry.1 = (now + debounce).min(entry.2 + Duration::from_secs(10));
                                    entry.3 |= session.state.as_str() != Some("waiting");
                                } else if let Some((queued, _, _, _)) = pending.get_mut(&session.id) {
                                    *queued = session.clone();
                                } else {
                                    committed.insert(session.id.clone(), session.clone());
                                }
                                next.insert(session.id.clone(), session);
                            }
                            for (id, session) in &latest {
                                if !next.contains_key(id) {
                                    send_for_minor(&handler, make_event(session, AttentionKind::Cleared), &minor).await;
                                }
                            }
                            committed.retain(|id, _| next.contains_key(id));
                            pending.retain(|id, _| next.contains_key(id));
                            generations.retain(|id, _| next.contains_key(id));
                            run_starts.retain(|id, _| next.contains_key(id));
                            latest = next;
                        }
                    }
                    Ok(_) => {},
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        events = client.subscribe();
                        let sessions = match client.list().await {
                            Ok(sessions) => sessions.into_iter().filter(|s| s.parent_id.is_none()).collect::<Vec<_>>(),
                            Err(_) => break,
                        };
                        for (id, session) in &latest {
                            if !sessions.iter().any(|next| &next.id == id) {
                                send_for_minor(&handler, make_event(session, AttentionKind::Cleared), &minor).await;
                            }
                        }
                        generations.clear();
                        run_starts.clear();
                        for session in &sessions {
                            generation += 1;
                            generations.insert(session.id.clone(), generation);
                            for event in baseline_changes(std::slice::from_ref(session)) {
                                send_watched(&handler, event, &minor, generation, &fetched_tx, None).await;
                            }
                        }
                        latest = sessions.into_iter().map(|session| (session.id.clone(), session)).collect();
                        committed = latest.clone();
                        pending.clear();
                    },
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                },
                Some((mut event, version, result)) = fetched_rx.recv() => {
                    let expected_state = match event.kind { AttentionKind::Finished => "idle", AttentionKind::Failed => "error", _ => "waiting" };
                    if generations.get(&event.session) == Some(&version)
                        && latest.get(&event.session).is_some_and(|s| s.state.as_str() == Some(expected_state)) {
                        match result {
                            Ok(fields) => {
                                let (detail, id, options, described) = fields;
                                (event.detail, event.question_id, event.options) = (detail, id, options);
                                event.update_only = true;
                                send_for_minor_described(&handler, event, &minor, described).await;
                            }
                            Err(error) => eprintln!("attention retrieval failed for session {}: {error}", event.session),
                        }
                    }
                },
                replay = replay_done.recv() => if let Ok(id) = replay {
                    if let Some(session) = latest.get(&id) {
                        if session.state.as_str() == Some("waiting") && !crate::sessions::is_replaying(&id)
                            && crate::sessions::question_state(&id) != Some(false) {
                            generation += 1;
                            generations.insert(id.clone(), generation);
                            pending.remove(&id);
                            send_watched(&handler, make_event(session, AttentionKind::NeedsYou), &minor, generation, &fetched_tx, None).await;
                        }
                    }
                },
                notice = notices.recv() => if let Ok((id, message)) = notice {
                    if let Some(session) = latest.get(&id) {
                        let mut event = make_event(session, AttentionKind::Notice);
                        event.detail = Some(message);
                        send_for_minor(&handler, event, &minor).await;
                    }
                },
                _ = sleep_until(deadline), if !pending.is_empty() => {
                    let now = Instant::now();
                    let due: Vec<_> = pending.iter().filter(|(_, (_, deadline, _, _))| *deadline <= now).map(|(id, _)| id.clone()).collect();
                    for id in due {
                        flush_pending(&handler, &minor, &fetched_tx, &mut committed, &generations, &run_starts, pending.remove(&id).unwrap()).await;
                    }
                }
            }
        }
        // Start backoff at disconnect, not after flushing. Debounce is bounded
        // below the minimum reconnect backoff, so every pending terminal can
        // commit before the next baseline without delaying the reconnect.
        let reconnect_at = Instant::now() + delay;
        pending.retain(|id, (session, _, _, _)| {
            let before: Vec<_> = committed.get(id).cloned().into_iter().collect();
            attention_changes(&before, std::slice::from_ref(session)).iter()
                .any(|event| matches!(event.kind, AttentionKind::Finished | AttentionKind::Failed))
        });
        let mut terminal: Vec<_> = pending.into_values().collect();
        terminal.sort_by_key(|(_, deadline, _, _)| *deadline);
        for entry in terminal {
            sleep_until(entry.1).await;
            flush_pending(&handler, &minor, &fetched_tx, &mut committed, &generations, &run_starts, entry).await;
        }
        drop(fetched_rx);
        sleep_until(reconnect_at).await;
        delay = (delay * 2).min(Duration::from_secs(60));
    }
}

#[cfg(unix)]
async fn flush_pending(
    handler: &crate::Handler,
    minor: &std::sync::atomic::AtomicU16,
    fetched: &tokio::sync::mpsc::UnboundedSender<Fetched>,
    committed: &mut std::collections::HashMap<String, SessionInfo>,
    generations: &std::collections::HashMap<String, u64>,
    run_starts: &std::collections::HashMap<String, u64>,
    (session, _, _, saw_nonwaiting): (SessionInfo, tokio::time::Instant, tokio::time::Instant, bool),
) {
    let Some(&version) = generations.get(&session.id) else { return };
    let before: Vec<_> = committed.get(&session.id).cloned().into_iter().collect();
    if saw_nonwaiting && session.state.as_str() == Some("waiting") && before.first().is_some_and(|s| s.state.as_str() == Some("waiting")) {
        send_for_minor(handler, make_event(&session, AttentionKind::Cleared), minor).await;
        send_watched(handler, make_event(&session, AttentionKind::NeedsYou), minor, version, fetched, None).await;
    } else {
        for event in attention_changes(&before, std::slice::from_ref(&session)) {
            send_watched(handler, event, minor, version, fetched, run_starts.get(&session.id).copied()).await;
        }
    }
    committed.insert(session.id.clone(), session);
}

fn make_event(session: &SessionInfo, kind: AttentionKind) -> AttentionEvent {
    let mut baseline = session.clone();
    baseline.state = serde_json::json!("waiting");
    let mut event = attention_changes(&[], &[baseline]).remove(0);
    event.kind = kind;
    event
}

// Match the entire known report, not keywords inside a potentially useful notice.
#[cfg(unix)]
fn pure_performance_report(detail: &str) -> bool {
    fn number(value: &str) -> bool {
        let bytes = value.as_bytes();
        !bytes.is_empty()
            && bytes[0].is_ascii_digit()
            && bytes[bytes.len() - 1].is_ascii_digit()
            && bytes.iter().all(|b| b.is_ascii_digit() || matches!(b, b'.' | b','))
            && !bytes.windows(2).any(|pair| !pair[0].is_ascii_digit() && !pair[1].is_ascii_digit())
    }

    let detail = detail.trim();
    let spanish = detail.strip_prefix("Rendimiento del agente: ").unwrap_or(detail);
    let words: Vec<_> = spanish.trim_end_matches('.').split_whitespace().collect();
    if let [rate, "tokens/s,", total, "tokens", "totales", "y", duration, "segundos", "de", "ejecución"] = words.as_slice() {
        return number(rate) && number(total) && number(duration);
    }

    // gentle-tps emits this exact layout; require every field and no extra text.
    let words: Vec<_> = detail.split_whitespace().collect();
    match words.as_slice() {
        ["TPS", rate, "tok/s.", "out", output, "in", input, "cache", "r/w", cache, "total", total, duration] => {
            let comma_number = |value: &str| value.strip_suffix(',').is_some_and(number);
            let cache = cache.strip_suffix(',').and_then(|value| value.split_once('/'));
            number(rate)
                && comma_number(output)
                && comma_number(input)
                && cache.is_some_and(|(read, write)| number(read) && number(write))
                && comma_number(total)
                && duration.strip_suffix('s').is_some_and(number)
        }
        _ => false,
    }
}

#[cfg(unix)]
async fn send(handler: &crate::Handler, mut event: AttentionEvent) {
    if event.kind == AttentionKind::Notice
        && event.detail.as_deref().is_some_and(pure_performance_report)
    {
        return;
    }
    if event.kind == AttentionKind::NeedsYou && event.question_id.is_none() {
        let (detail, question_id, options, _, _) = crate::sessions::question(&event.session);
        (event.detail, event.question_id, event.options) = (detail, question_id, options);
    }
    if let Some(detail) = &mut event.detail {
        if detail.len() > nova_proto::MAX_ATTENTION_DETAIL_BYTES {
            let mut end = nova_proto::MAX_ATTENTION_DETAIL_BYTES;
            while !detail.is_char_boundary(end) {
                end -= 1;
            }
            detail.truncate(end);
        }
    }
    let update_only = event.update_only;
    let terminal_fallback = !update_only && matches!(event.kind, AttentionKind::Finished | AttentionKind::Failed);
    let mut envelope = handler.reply("", nova_proto::Message::AttentionEvent(event));
    envelope.r#ref = None;
    if update_only {
        envelope.crit = Some(vec!["update_only".into()]);
        handler.remember_critical_attention(&envelope.id);
    }
    if terminal_fallback {
        // Retry terminal notifications asynchronously when the queue is full,
        // so the watcher continues and temporary backpressure cannot drop them.
        match handler.outbound.try_send(envelope) {
            Ok(()) => {},
            Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => eprintln!("terminal attention event lost: upstream queue is closed"),
            Err(tokio::sync::mpsc::error::TrySendError::Full(envelope)) => {
                let outbound = handler.outbound.clone();
                tokio::spawn(async move {
                    if outbound.send(envelope).await.is_err() {
                        eprintln!("terminal attention event lost: upstream queue is closed");
                    }
                });
            }
        }
        return;
    }
    if let Err(error) = handler.outbound.try_send(envelope) {
        let (envelope, full) = match error {
            tokio::sync::mpsc::error::TrySendError::Full(envelope) => (envelope, true),
            tokio::sync::mpsc::error::TrySendError::Closed(envelope) => (envelope, false),
        };
        if update_only { handler.forget_critical_attention(&envelope.id); }
        if full {
            static DROPPED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            if DROPPED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) == 0 {
                eprintln!("attention event dropped: upstream queue is full");
            }
        }
    }
}

#[cfg(unix)]
type Described = Option<(Vec<String>, nova_proto::QuestionInfo)>;
#[cfg(unix)]
type QuestionFields = (Option<String>, Option<String>, Option<Vec<String>>, Described);
#[cfg(unix)]
type Fetched = (AttentionEvent, u64, Result<QuestionFields, String>);

#[cfg(unix)]
fn fallback_text(event: &AttentionEvent) -> String {
    let verb = if event.kind == AttentionKind::Failed { "falló" } else { "terminó" };
    format!("{} {verb}", event.title)
}

#[cfg(unix)]
pub(crate) fn message_timestamp(value: &serde_json::Value) -> Option<u64> {
    if value["type"] == "message_end" {
        if let Some(timestamp) = message_timestamp(&value["message"]) { return Some(timestamp); }
    }
    if let Some(timestamp) = value["timestamp"].as_u64() { return Some(timestamp); }
    let s = value["timestamp"].as_str()?;
    // Parse RFC 3339 timestamps without depending on the local timezone.
    let b = s.as_bytes();
    if b.len() < 20 || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || b[13] != b':' || b[16] != b':' { return None; }
    let num = |start: usize, end: usize| -> Option<i64> { s.get(start..end)?.parse().ok() };
    let (year, month, day, hour, minute, second) = (num(0,4)?, num(5,7)?, num(8,10)?, num(11,13)?, num(14,16)?, num(17,19)?);
    if !(1..=12).contains(&month) || hour > 23 || minute > 59 || second > 59 { return None; }
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let month_days = [31, if leap { 29 } else { 28 }, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    if !(1..=month_days[(month - 1) as usize]).contains(&day) { return None; }
    let mut pos = 19;
    let mut millis = 0i64;
    if b.get(pos) == Some(&b'.') {
        pos += 1;
        let start = pos;
        while b.get(pos).is_some_and(u8::is_ascii_digit) { pos += 1; }
        if start == pos { return None; }
        for (i, digit) in b[start..pos].iter().take(3).enumerate() { millis += i64::from(digit - b'0') * [100,10,1][i]; }
    }
    let offset = match b.get(pos) {
        Some(b'Z') if pos + 1 == b.len() => 0,
        Some(sign @ (b'+' | b'-')) if pos + 6 == b.len() && b[pos+3] == b':' => {
            let h = num(pos+1,pos+3)?; let m = num(pos+4,pos+6)?;
            if h > 23 || m > 59 { return None; }
            (h * 60 + m) * 60 * if *sign == b'+' { 1 } else { -1 }
        }
        _ => return None,
    };
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = month + if month > 2 { -3 } else { 9 };
    let days = era * 146097 + yoe * 365 + yoe / 4 - yoe / 100 + (153 * mp + 2) / 5 + day - 1 - 719468;
    u64::try_from(((days * 24 + hour) * 60 * 60 + minute * 60 + second - offset) * 1000 + millis).ok()
}

#[cfg(unix)]
fn finished_summary(records: &[nova_proto::SessionRecord], not_before: u64) -> Option<String> {
    let mut candidate = None;
    for record in records.iter().rev() {
        let value = &record.record;
        let message = if value["type"] == "message_end" { &value["message"] } else { value };
        if message["role"] == "user" { break; }
        if message["role"] != "assistant" || candidate.is_some() { continue; }
        let text = match &message["content"] {
            serde_json::Value::String(text) => text.clone(),
            serde_json::Value::Array(blocks) => blocks.iter().filter(|block| block["type"] == "text")
                .filter_map(|block| block["text"].as_str()).collect::<Vec<_>>().join("\n"),
            _ => String::new(),
        };
        if text.trim().is_empty() { continue; }
        if message_timestamp(value)? < not_before.saturating_sub(5_000) { return None; }
        candidate = Some(text);
    }
    let text = candidate?.trim().to_owned();
    const LIMIT: usize = 400;
    if text.chars().count() <= LIMIT { return Some(text); }
    let boundary = text.char_indices().nth(LIMIT).map(|(index, _)| index).unwrap_or(text.len());
    let prefix = &text[..boundary];
    let end = prefix.rfind(char::is_whitespace)
        .filter(|index| prefix[..*index].chars().count() >= LIMIT / 2)
        .unwrap_or(boundary);
    Some(format!("{}…", text[..end].trim_end()))
}

#[cfg(unix)]
fn summary_looks_old(records: &[nova_proto::SessionRecord], not_before: u64) -> bool {
    records.iter().rev().find_map(|record| {
        let value = &record.record;
        let message = if value["type"] == "message_end" { &value["message"] } else { value };
        (message["role"] == "assistant").then(|| message_timestamp(value).is_none_or(|ts| ts < not_before.saturating_sub(5_000)))
    }).unwrap_or(false)
}

#[cfg(unix)]
async fn send_watched(
    handler: &crate::Handler,
    mut event: AttentionEvent,
    minor: &std::sync::atomic::AtomicU16,
    generation: u64,
    fetched: &tokio::sync::mpsc::UnboundedSender<Fetched>,
    run_started: Option<u64>,
) {
    use std::sync::atomic::Ordering;
    if minor.load(Ordering::Acquire) < 4 { return; }
    if event.kind == AttentionKind::NeedsYou && crate::sessions::is_replaying(&event.session) { return; }
    let informational = matches!(event.kind, AttentionKind::Finished | AttentionKind::Failed);
    let needs_fetch = informational
        || (event.kind == AttentionKind::NeedsYou && crate::sessions::question(&event.session).3);
    if informational { event.detail = Some(fallback_text(&event)); }
    send_for_minor(handler, event.clone(), minor).await;
    if needs_fetch {
        let fetched = fetched.clone();
        tokio::spawn(async move {
            if informational {
                let lower = run_started.unwrap_or_else(|| event.since.saturating_sub(600_000));
                let mut refreshed = false;
                for attempt in 0..3 {
                    if fetched.is_closed() { return; }
                    let result = tokio::time::timeout(std::time::Duration::from_secs(10), async {
                        let read = || nova_proto::Message::SessionRead(nova_proto::SessionRead {
                            session: event.session.clone(), since_seq: None, max: Some(500),
                        });
                        let expected = if event.kind == AttentionKind::Failed { "error" } else { "idle" };
                        let get = |result| match result {
                            Ok(nova_proto::Message::SessionReadResult(read)) if read.state == expected => Ok(read),
                            _ => Err("session read failed or state changed"),
                        };
                        let first = get(crate::sessions::dispatch(read()).await)?;
                        if let Some(summary) = finished_summary(&first.records, lower) { return Ok::<_, &str>(Some(summary)); }
                        if !refreshed && summary_looks_old(&first.records, lower) {
                            refreshed = true;
                            crate::sessions::refresh_snapshot(&event.session).await.map_err(|_| "snapshot refresh failed")?;
                            return Ok(finished_summary(&get(crate::sessions::dispatch(read()).await)?.records, lower));
                        }
                        Ok(None)
                    }).await;
                    match result {
                        Ok(Ok(Some(summary))) => { let _ = fetched.send((event, generation, Ok((Some(summary), None, None, None)))); return; }
                        Ok(Ok(None)) => return,
                        Ok(Err(error)) => eprintln!("attention summary retrieval failed for session {}: {error}", event.session),
                        Err(_) => eprintln!("attention summary retrieval failed for session {}: session read timed out", event.session),
                    }
                    if attempt < 2 { tokio::time::sleep(std::time::Duration::from_secs(1 << attempt)).await; }
                }
                return;
            }
            for attempt in 0..3 {
                if fetched.is_closed() { return; }
                let request = nova_proto::Message::SessionRead(nova_proto::SessionRead {
                    session: event.session.clone(), since_seq: None, max: Some(500),
                });
                let result = match tokio::time::timeout(std::time::Duration::from_secs(10), crate::sessions::dispatch(request)).await {
                    Ok(Ok(nova_proto::Message::SessionReadResult(read))) if event.kind == AttentionKind::NeedsYou && read.state == "waiting" => question_fields_from_read(&read),
                    Ok(Ok(nova_proto::Message::SessionReadResult(_))) => Err((false, "session state changed".into())),
                    Ok(Ok(_)) => Err((true, "unexpected session read result".into())),
                    Ok(Err((_, error))) => Err((true, error)),
                    Err(_) => Err((true, "session read timed out".into())),
                };
                match result {
                    Ok(fields) => { let _ = fetched.send((event, generation, Ok(fields))); return; }
                    Err((transient, error)) => {
                        if event.kind == AttentionKind::NeedsYou {
                            eprintln!("attention question retrieval failed for session {}: {error}", event.session);
                        } else {
                            eprintln!("attention summary retrieval failed for session {}: {error}", event.session);
                        }
                        if !transient || attempt == 2 || fetched.is_closed() {
                            return;
                        }
                        tokio::time::sleep(std::time::Duration::from_secs(1 << attempt)).await;
                    }
                }
            }
        });
    }
}

#[cfg(unix)]
pub(crate) fn question_fields_from_read(read: &nova_proto::SessionReadResult) -> Result<QuestionFields, (bool, String)> {
    match read.questions.last() {
        Some(question) => {
            let fields = crate::sessions::question_fields(question);
            if crate::sessions::question_complete(question, &fields.0, &fields.1, &fields.2) {
                let records = read.records.iter().map(|record| record.record.clone()).collect::<Vec<_>>();
                let described = (question["method"] == "select").then(|| crate::question_info::describe(question, &records)).flatten();
                Ok((fields.0, fields.1, fields.2, described))
            } else { Err((true, "question text, id or options unavailable".into())) }
        }
        None => Err((true, "no pending question in session snapshot".into())),
    }
}

#[cfg(unix)]
async fn send_for_minor(
    handler: &crate::Handler,
    event: AttentionEvent,
    minor: &std::sync::atomic::AtomicU16,
) {
    send_for_minor_described(handler, event, minor, None).await;
}

#[cfg(unix)]
pub(crate) async fn send_for_minor_described(
    handler: &crate::Handler,
    mut event: AttentionEvent,
    minor: &std::sync::atomic::AtomicU16,
    mut described: Described,
) {
    if event.kind == AttentionKind::NeedsYou && crate::sessions::is_replaying(&event.session) { return; }
    if event.kind == AttentionKind::NeedsYou && event.question_id.is_none() {
        let (detail, id, options, _, info) = crate::sessions::question(&event.session);
        (event.detail, event.question_id, event.options) = (detail, id, options);
        described = info;
    }
    let version = minor.load(std::sync::atomic::Ordering::Acquire);
    if u64::from(version) >= nova_proto::QUESTION_MINOR {
        if let Some((labels, info)) = described { event.options = Some(labels); event.question = Some(info); }
    }
    if version >= 4 { send(handler, event).await; }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nova_proto::AttentionKind;
    use serde_json::json;

    #[cfg(unix)]
    #[test]
    fn terminal_summary_handles_window_and_textless_records() {
        let mut records: Vec<_> = (1..=500).map(|seq| nova_proto::SessionRecord {
            seq, record: json!({"role":"assistant","timestamp":10000,"content":"answer"}),
        }).collect();
        records.push(nova_proto::SessionRecord { seq: 501, record: json!({"role":"assistant","content":[{"type":"toolCall"}]}) });
        assert_eq!(finished_summary(&records, 10000).as_deref(), Some("answer"));
        records[499].record["timestamp"] = json!(1);
        assert_eq!(finished_summary(&records[499..], 10000), None);
        for value in [json!({"type":"message_end","timestamp":10000,"message":{}}), json!({"type":"message_end","message":{"timestamp":"1970-01-01T00:00:10Z"}})] {
            assert_eq!(message_timestamp(&value), Some(10000));
        }
    }

    #[cfg(unix)]
    #[test]
    fn terminal_summary_respects_latest_user_boundary() {
        let records = vec![
            nova_proto::SessionRecord { seq: 1, record: json!({"role":"assistant","timestamp":10000,"content":"old answer"}) },
            nova_proto::SessionRecord { seq: 2, record: json!({"type":"message_end","message":{"role":"user","timestamp":10001,"content":"new question"}}) },
            nova_proto::SessionRecord { seq: 3, record: json!({"role":"assistant","timestamp":10002,"content":[{"type":"toolCall"}]}) },
        ];
        assert_eq!(finished_summary(&records, 0), None);
    }

    #[cfg(unix)]
    #[test]
    fn terminal_summary_rejects_missing_timestamp() {
        let records = vec![
            nova_proto::SessionRecord { seq: 1, record: json!({"role":"user","content":"question"}) },
            nova_proto::SessionRecord { seq: 2, record: json!({"role":"assistant","content":"old answer"}) },
        ];
        assert_eq!(finished_summary(&records, 0), None);
    }

    #[cfg(unix)]
    #[test]
    fn terminal_summary_requires_recent_message_and_accepts_iso() {
        let records = |timestamp| vec![
            nova_proto::SessionRecord { seq: 1, record: json!({"role":"user","content":"question"}) },
            nova_proto::SessionRecord { seq: 2, record: json!({"timestamp":timestamp,"role":"assistant","content":"answer"}) },
        ];
        assert_eq!(finished_summary(&records(json!("2024-01-01T00:00:00Z")), 1_704_067_200_000).as_deref(), Some("answer"));
        assert_eq!(finished_summary(&records(json!(1_704_067_200_000u64)), 1_704_067_205_000).as_deref(), Some("answer"));
        assert_eq!(finished_summary(&records(json!(1_704_067_200_000u64)), 1_704_067_205_001), None);
        assert_eq!(finished_summary(&records(json!("2024-02-31T00:00:00Z")), 0), None);
    }

    fn session(state: &str) -> SessionInfo {
        SessionInfo {
            id: "s".into(),
            title: "".into(),
            cwd: "/tmp/work".into(),
            state: json!(state),
            since: json!(42),
            parent_id: None,
        }
    }

    #[test]
    fn baseline_reconciles_nonwaiting_sessions() {
        let mut working = session("working");
        working.id = "working".into();
        let mut idle = session("idle");
        idle.id = "idle".into();
        let mut error = session("error");
        error.id = "error".into();
        let mut waiting = session("waiting");
        waiting.id = "waiting".into();
        let events = baseline_changes(&[working, idle, error, waiting]);
        let pairs: Vec<_> = events
            .iter()
            .map(|event| (event.session.as_str(), event.kind))
            .collect();
        assert_eq!(
            pairs,
            vec![
                ("working", AttentionKind::Cleared),
                ("idle", AttentionKind::Cleared),
                ("error", AttentionKind::Cleared),
                ("error", AttentionKind::Failed),
                ("waiting", AttentionKind::NeedsYou)
            ]
        );
    }

    #[test]
    fn vanished_session_is_cleared() {
        for state in ["waiting", "working", "idle", "error"] {
            let events = attention_changes(&[session(state)], &[]);
            assert_eq!(events.len(), 1);
            assert_eq!(events[0].kind, AttentionKind::Cleared);
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn minor_gate_suppresses_old_core() {
        use std::sync::atomic::{AtomicU16, Ordering};
        let minor = AtomicU16::new(3);
        let (tx, mut rx) = tokio::sync::mpsc::channel(2);
        let handler = crate::Handler::new("node", tx);
        send_for_minor(
            &handler,
            make_event(&session("idle"), AttentionKind::Cleared),
            &minor,
        )
        .await;
        assert!(rx.try_recv().is_err());
        minor.store(4, Ordering::SeqCst);
        send_for_minor(
            &handler,
            make_event(&session("idle"), AttentionKind::Cleared),
            &minor,
        )
        .await;
        assert!(
            matches!(rx.try_recv().unwrap().message, nova_proto::Message::AttentionEvent(e) if e.kind == AttentionKind::Cleared)
        );
    }

    #[cfg(unix)]
    #[tokio::test(start_paused = true)]
    async fn full_upstream_queue_does_not_block() {
        let (tx, _rx) = tokio::sync::mpsc::channel(1);
        let handler = crate::Handler::new("node", tx);
        send(
            &handler,
            make_event(&session("idle"), AttentionKind::Notice),
        )
        .await;
        tokio::time::timeout(
            std::time::Duration::from_secs(1),
            send(
                &handler,
                make_event(&session("idle"), AttentionKind::Notice),
            ),
        )
        .await
        .expect("full queue blocked watcher");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn pure_performance_notices_are_not_sent() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(16);
        let handler = crate::Handler::new("node", tx);
        for detail in [
            "21,5 tokens/s, 78.852 tokens totales y 37,6 segundos de ejecución",
            "21.5 tokens/s, 78852 tokens totales y 37.6 segundos de ejecución.",
        ] {
            let mut event = make_event(&session("idle"), AttentionKind::Notice);
            event.detail = Some(detail.into());
            send(&handler, event).await;
            assert!(rx.try_recv().is_err(), "sent telemetry: {detail}");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn screenshot_performance_report_is_not_sent() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        let handler = crate::Handler::new("node", tx);
        let mut event = make_event(&session("idle"), AttentionKind::Notice);
        event.detail = Some("Rendimiento del agente: 21,5 tokens/s, 78.852 tokens totales y 37,6 segundos de ejecución.".into());
        send(&handler, event).await;
        assert!(rx.try_recv().is_err());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn gentle_tps_notice_is_not_sent() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(2);
        let handler = crate::Handler::new("node", tx);
        for detail in [
            "TPS 21.5 tok/s. out 809, in 78,043, cache r/w 1,000/200, total 80,052, 37.6s",
            "TPS 0.1 tok/s. out 1, in 0, cache r/w 0/0, total 1, 10.0s",
        ] {
            let mut event = make_event(&session("idle"), AttentionKind::Notice);
            event.detail = Some(detail.into());
            send(&handler, event).await;
            assert!(rx.try_recv().is_err(), "sent telemetry: {detail}");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn substantive_notices_and_other_attention_are_preserved() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(16);
        let handler = crate::Handler::new("node", tx);
        for detail in [
            "Decisión: usar la opción A.",
            "Error: 21,5 tokens/s, 78.852 tokens totales y 37,6 segundos de ejecución",
            "Trabajo terminado: 21,5 tokens/s, 78.852 tokens totales y 37,6 segundos de ejecución",
            "Necesito tu aprobación: 21,5 tokens/s, 78.852 tokens totales y 37,6 segundos de ejecución",
            "21,5 tokens/s, 78.852 tokens totales y 37,6 segundos de ejecución; revisa el resultado",
            "El rendimiento fue de 21,5 tokens/s.",
            "Rendimiento del agente: 21,5 tokens/s, 78.852 tokens totales y 37,6 segundos de ejecución. Revisa el error.",
            "TPS 21.5 tok/s. out 809, in 78,043, cache r/w 1,000/200, total 80,052, 37.6s; requiere aprobación",
            "Trabajo terminado: TPS 21.5 tok/s. out 809, in 78,043, cache r/w 1,000/200, total 80,052, 37.6s",
        ] {
            let mut event = make_event(&session("idle"), AttentionKind::Notice);
            event.detail = Some(detail.into());
            send(&handler, event).await;
            let envelope = rx.try_recv().expect("substantive notice lost");
            assert!(matches!(envelope.message, nova_proto::Message::AttentionEvent(e) if e.kind == AttentionKind::Notice && e.detail.as_deref() == Some(detail)));
        }
        for kind in [AttentionKind::Failed, AttentionKind::Finished, AttentionKind::NeedsYou] {
            let event = make_event(&session("idle"), kind);
            send(&handler, event).await;
            assert!(matches!(rx.try_recv().unwrap().message, nova_proto::Message::AttentionEvent(e) if e.kind == kind));
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn detail_is_truncated_at_utf8_boundary() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        let handler = crate::Handler::new("node", tx);
        let mut event = make_event(&session("idle"), AttentionKind::Notice);
        let original = format!(
            "{}é!",
            "a".repeat(nova_proto::MAX_ATTENTION_DETAIL_BYTES - 1)
        );
        event.detail = Some(original);
        send(&handler, event).await;
        let envelope = rx.recv().await.unwrap();
        assert_eq!(envelope.refusal(), None);
        let nova_proto::Message::AttentionEvent(event) = envelope.message else {
            panic!("expected attention")
        };
        assert_eq!(
            event.detail.unwrap(),
            "a".repeat(nova_proto::MAX_ATTENTION_DETAIL_BYTES - 1)
        );
    }

    #[cfg(unix)]
    #[tokio::test(start_paused = true)]
    async fn lagged_rebaselines_without_reconnecting() {
        use tokio::{
            io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
            net::UnixListener,
            time::{timeout, Duration},
        };
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("server.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::channel(10);
        let task = tokio::spawn(watch_socket(
            std::sync::Arc::new(crate::Handler::new("node", tx)),
            Some(path),
        ));
        let (socket, _) = listener.accept().await.unwrap();
        let (read, mut write) = socket.into_split();
        let mut lines = BufReader::new(read).lines();
        lines.next_line().await.unwrap().unwrap();
        write
            .write_all(b"{\"type\":\"hello\",\"version\":1}\n")
            .await
            .unwrap();
        lines.next_line().await.unwrap().unwrap();
        write
            .write_all(b"{\"type\":\"sessions\",\"sessions\":[]}\n")
            .await
            .unwrap();
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        write
            .write_all(b"{\"type\":\"x\"}\n".repeat(512).as_slice())
            .await
            .unwrap();
        let line = timeout(Duration::from_secs(2), lines.next_line())
            .await
            .expect("no re-list")
            .unwrap()
            .expect("connection closed");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&line).unwrap()["type"],
            "list"
        );
        write.write_all(b"{\"type\":\"sessions\",\"sessions\":[{\"id\":\"s\",\"title\":\"t\",\"cwd\":\"/tmp\",\"state\":\"working\",\"since\":1}]}\n").await.unwrap();
        assert!(
            matches!(timeout(Duration::from_secs(2), rx.recv()).await.unwrap().unwrap().message, nova_proto::Message::AttentionEvent(e) if e.kind == AttentionKind::Cleared)
        );
        assert!(
            timeout(Duration::from_secs(1), listener.accept())
                .await
                .is_err(),
            "reconnected after lag"
        );
        task.abort();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn full_outbound_does_not_stop_watcher_processing() {
        use tokio::{io::{AsyncBufReadExt, AsyncWriteExt, BufReader}, net::UnixListener, time::{timeout, Duration}};
        timeout(Duration::from_secs(10), async {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("server.sock");
            let listener = UnixListener::bind(&path).unwrap();
            let (tx, mut rx) = tokio::sync::mpsc::channel(1);
            let handler = std::sync::Arc::new(crate::Handler::new("node", tx.clone()));
            let task = tokio::spawn(watch_socket(handler, Some(path)));
            let (socket, _) = listener.accept().await.unwrap();
            let (r, mut w) = socket.into_split();
            let mut lines = BufReader::new(r).lines();
            lines.next_line().await.unwrap().unwrap();
            w.write_all(b"{\"type\":\"hello\",\"version\":1}\n").await.unwrap();
            lines.next_line().await.unwrap().unwrap();
            let list = |state| format!("{}\n", json!({"type":"sessions","sessions":[{"id":"s","title":"task","cwd":"/tmp","state":state,"since":1}]}));
            w.write_all(list("working").as_bytes()).await.unwrap();
            let _ = rx.recv().await.unwrap();
            tx.send(nova_proto::Envelope::new("occupy", "node", None, nova_proto::Message::SessionList(nova_proto::SessionList {}))).await.unwrap();
            w.write_all(list("idle").as_bytes()).await.unwrap();
            tokio::time::sleep(Duration::from_millis(2500)).await;
            w.write_all(b"{\"type\":\"x\"}\n".repeat(1024).as_slice()).await.unwrap();
            let line = timeout(Duration::from_secs(2), lines.next_line()).await.expect("watcher blocked on a full queue").unwrap().unwrap();
            assert_eq!(serde_json::from_str::<serde_json::Value>(&line).unwrap()["type"], "list");
            assert_eq!(rx.recv().await.unwrap().id, "occupy");
            let delivered = timeout(Duration::from_secs(2), rx.recv()).await.expect("terminal event was lost").unwrap();
            assert!(matches!(delivered.message, nova_proto::Message::AttentionEvent(e) if e.kind == AttentionKind::Finished && e.detail.as_deref() == Some("task terminó")));
            task.abort();
        }).await.unwrap();
    }

    #[cfg(unix)]
    #[tokio::test(start_paused = true)]
    async fn stream_reconnect_backoff_grows_caps_and_resets() {
        use tokio::{
            io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
            net::UnixListener,
            time::{timeout, Duration},
        };
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("server.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::channel(10);
        let task = tokio::spawn(watch_socket(
            std::sync::Arc::new(crate::Handler::new("node", tx)),
            Some(path),
        ));
        let mut next = listener.accept().await.unwrap().0;
        for (index, delay) in [5, 10, 20, 40, 60, 60, 5].into_iter().enumerate() {
            let (read, mut write) = next.into_split();
            let mut lines = BufReader::new(read).lines();
            lines.next_line().await.unwrap().unwrap();
            write
                .write_all(b"{\"type\":\"hello\",\"version\":1}\n")
                .await
                .unwrap();
            lines.next_line().await.unwrap().unwrap();
            write.write_all(b"{\"type\":\"sessions\",\"sessions\":[{\"id\":\"s\",\"title\":\"t\",\"cwd\":\"/tmp\",\"state\":\"working\",\"since\":1}]}\n").await.unwrap();
            rx.recv().await.unwrap();
            if index == 6 {
                write.write_all(b"{\"type\":\"sessions\",\"sessions\":[{\"id\":\"s\",\"title\":\"t\",\"cwd\":\"/tmp\",\"state\":\"idle\",\"since\":2}]}\n").await.unwrap();
                assert!(
                    matches!(rx.recv().await.unwrap().message, nova_proto::Message::AttentionEvent(e) if e.kind == AttentionKind::Finished)
                );
            }
            drop(write);
            drop(lines);
            assert!(
                timeout(Duration::from_secs(delay - 1), listener.accept())
                    .await
                    .is_err(),
                "round {index} reconnected too early"
            );
            next = timeout(Duration::from_secs(2), listener.accept())
                .await
                .expect("no reconnect")
                .unwrap()
                .0;
        }
        task.abort();
    }

    #[cfg(unix)]
    #[tokio::test(start_paused = true)]
    async fn list_failure_delays_reconnect() {
        use tokio::{
            io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
            net::UnixListener,
            time::{timeout, Duration},
        };
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("server.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let (tx, _rx) = tokio::sync::mpsc::channel(10);
        let task = tokio::spawn(watch_socket(
            std::sync::Arc::new(crate::Handler::new("node", tx)),
            Some(path),
        ));
        let (socket, _) = listener.accept().await.unwrap();
        let (read, mut write) = socket.into_split();
        let mut lines = BufReader::new(read).lines();
        lines.next_line().await.unwrap().unwrap();
        write
            .write_all(b"{\"type\":\"hello\",\"version\":1}\n")
            .await
            .unwrap();
        lines.next_line().await.unwrap().unwrap();
        write
            .write_all(b"{\"type\":\"error\",\"message\":\"no list\"}\n")
            .await
            .unwrap();
        assert!(
            timeout(Duration::from_secs(4), listener.accept())
                .await
                .is_err(),
            "reconnected before five seconds"
        );
        assert!(timeout(Duration::from_secs(2), listener.accept())
            .await
            .is_ok());
        task.abort();
    }

    #[cfg(unix)]
    async fn debounce_case(flap: bool) {
        use tokio::{
            io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
            net::UnixListener,
            time::{advance, Duration},
        };
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("server.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::channel(10);
        let task = tokio::spawn(watch_socket(
            std::sync::Arc::new(crate::Handler::new("node", tx)),
            Some(path),
        ));
        let (socket, _) = listener.accept().await.unwrap();
        let (read, mut write) = socket.into_split();
        let mut lines = BufReader::new(read).lines();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&lines.next_line().await.unwrap().unwrap())
                .unwrap()["type"],
            "hello"
        );
        write
            .write_all(b"{\"type\":\"hello\",\"version\":1}\n")
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&lines.next_line().await.unwrap().unwrap())
                .unwrap()["type"],
            "list"
        );
        let list = |state| {
            format!(
                "{}\n",
                json!({"type":"sessions","sessions":[{"id":"s","title":"t","cwd":"/tmp","state":state,"since":1}]})
            )
        };
        write
            .write_all(list(if flap { "waiting" } else { "working" }).as_bytes())
            .await
            .unwrap();
        let first = rx.recv().await.unwrap();
        assert!(
            matches!(first.message, nova_proto::Message::AttentionEvent(e) if e.kind == if flap {AttentionKind::NeedsYou} else {AttentionKind::Cleared})
        );
        if flap {
            write.write_all(list("working").as_bytes()).await.unwrap();
            for _ in 0..10 {
                tokio::task::yield_now().await;
            }
            advance(Duration::from_secs(1)).await;
            write.write_all(list("waiting").as_bytes()).await.unwrap();
            for _ in 0..10 {
                tokio::task::yield_now().await;
            }
            advance(Duration::from_secs(2)).await;
            for _ in 0..10 {
                tokio::task::yield_now().await;
            }
            let events: Vec<_> = std::iter::from_fn(|| rx.try_recv().ok())
                .map(|e| {
                    if let nova_proto::Message::AttentionEvent(e) = e.message {
                        e.kind
                    } else {
                        panic!("unexpected")
                    }
                })
                .collect();
            assert_eq!(
                events,
                vec![AttentionKind::Cleared, AttentionKind::NeedsYou]
            );
        } else {
            for second in 0..10 {
                write
                    .write_all(list(if second % 2 == 0 { "waiting" } else { "error" }).as_bytes())
                    .await
                    .unwrap();
                for _ in 0..10 {
                    tokio::task::yield_now().await;
                }
                advance(Duration::from_secs(1)).await;
            }
            for _ in 0..10 {
                tokio::task::yield_now().await;
            }
            assert!(
                matches!(rx.try_recv().unwrap().message, nova_proto::Message::AttentionEvent(e) if e.kind == AttentionKind::Failed)
            );
        }
        task.abort();
    }

    #[cfg(unix)]
    #[tokio::test(start_paused = true)]
    async fn waiting_flap_clears_and_reissues() {
        debounce_case(true).await;
    }

    #[cfg(unix)]
    #[tokio::test(start_paused = true)]
    async fn debounce_is_capped_at_ten_seconds() {
        debounce_case(false).await;
    }

    #[cfg(unix)]
    #[tokio::test(start_paused = true)]
    async fn burst_coalesces_to_final_state() {
        use tokio::{
            io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
            net::UnixListener,
        };
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("server.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::channel(10);
        let task = tokio::spawn(watch_socket(
            std::sync::Arc::new(crate::Handler::new("node", tx)),
            Some(path),
        ));
        let (socket, _) = listener.accept().await.unwrap();
        let (read, mut write) = socket.into_split();
        let mut lines = BufReader::new(read).lines();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&lines.next_line().await.unwrap().unwrap())
                .unwrap()["type"],
            "hello"
        );
        write
            .write_all(b"{\"type\":\"hello\",\"version\":1}\n")
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&lines.next_line().await.unwrap().unwrap())
                .unwrap()["type"],
            "list"
        );
        let list = |state| {
            format!(
                "{}\n",
                json!({"type":"sessions","sessions":[{"id":"s","title":"t","cwd":"/tmp","state":state,"since":1}]})
            )
        };
        write.write_all(list("working").as_bytes()).await.unwrap();
        assert!(
            matches!(rx.recv().await.unwrap().message, nova_proto::Message::AttentionEvent(e) if e.kind == AttentionKind::Cleared)
        );
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        write.write_all(list("waiting").as_bytes()).await.unwrap();
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        tokio::time::advance(std::time::Duration::from_secs(1)).await;
        write.write_all(list("working").as_bytes()).await.unwrap();
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        tokio::time::advance(std::time::Duration::from_secs(3)).await;
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        assert!(rx.try_recv().is_err());
        task.abort();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn fake_server_broadcasts_and_reconnects_without_attach() {
        use tokio::{
            io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
            net::UnixListener,
            time::{timeout, Duration},
        };
        timeout(Duration::from_secs(15), async {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("server.sock");
            let listener = UnixListener::bind(&path).unwrap();
            let (tx, mut rx) = tokio::sync::mpsc::channel(10);
            let task = tokio::spawn(watch_socket(std::sync::Arc::new(crate::Handler::new("node", tx)), Some(path)));
            for round in 0..2 {
                let (socket, _) = listener.accept().await.unwrap();
                let (read, mut write) = socket.into_split();
                let mut lines = BufReader::new(read).lines();
                assert_eq!(serde_json::from_str::<serde_json::Value>(&lines.next_line().await.unwrap().unwrap()).unwrap()["type"], "hello");
                write.write_all(b"{\"type\":\"hello\",\"version\":1}\n").await.unwrap();
                assert_eq!(serde_json::from_str::<serde_json::Value>(&lines.next_line().await.unwrap().unwrap()).unwrap()["type"], "list");
                let state = if round == 0 { "working" } else { "error" };
                write.write_all(format!("{}\n", json!({"type":"sessions","sessions":[{"id":"s","title":"t","cwd":"/tmp","state":state,"since":1}]})).as_bytes()).await.unwrap();
                assert!(matches!(rx.recv().await.unwrap().message, nova_proto::Message::AttentionEvent(e) if e.kind == AttentionKind::Cleared));
                if round == 0 {
                    tokio::task::yield_now().await;
                    write.write_all(format!("{}\n", json!({"type":"sessions","sessions":[{"id":"s","title":"t","cwd":"/tmp","state":"waiting","since":2}]})).as_bytes()).await.unwrap();
                }
                let envelope = rx.recv().await.unwrap();
                assert!(envelope.r#ref.is_none());
                assert!(matches!(envelope.message, nova_proto::Message::AttentionEvent(e) if e.session == "s" && e.kind == if round == 0 { AttentionKind::NeedsYou } else { AttentionKind::Failed }));
                assert!(timeout(Duration::from_millis(100), lines.next_line()).await.is_err(), "watcher sent an unexpected request");
            }
            task.abort();
        }).await.unwrap();
    }

    #[cfg(unix)]
    #[tokio::test(start_paused = true)]
    async fn disconnect_pending_terminal_does_not_delay_backoff() {
        use tokio::{io::{AsyncBufReadExt, AsyncWriteExt, BufReader}, net::UnixListener, time::{advance, timeout, Duration}};
        for (terminal, kind) in [("idle", AttentionKind::Finished), ("error", AttentionKind::Failed)] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("server.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::channel(20);
        let task = tokio::spawn(watch_socket(std::sync::Arc::new(crate::Handler::new("node", tx)), Some(path)));
        let (socket, _) = listener.accept().await.unwrap();
        let (read, mut write) = socket.into_split();
        let mut lines = BufReader::new(read).lines();
        lines.next_line().await.unwrap().unwrap();
        write.write_all(b"{\"type\":\"hello\",\"version\":1}\n").await.unwrap();
        lines.next_line().await.unwrap().unwrap();
        let list = |state| format!("{}\n", json!({"type":"sessions","sessions":[{"id":"s","title":"t","cwd":"/tmp","state":state,"since":1}]}));
        write.write_all(list("working").as_bytes()).await.unwrap();
        assert!(matches!(rx.recv().await.unwrap().message, nova_proto::Message::AttentionEvent(e) if e.kind == AttentionKind::Cleared));
        write.write_all(list(terminal).as_bytes()).await.unwrap();
        for _ in 0..20 { tokio::task::yield_now().await; }
        drop(write); drop(lines);
        for _ in 0..20 { tokio::task::yield_now().await; }
        advance(Duration::from_secs(2)).await;
        assert!(matches!(rx.recv().await.unwrap().message, nova_proto::Message::AttentionEvent(e) if e.kind == kind && !e.update_only));
        advance(Duration::from_secs(3)).await;
        let (socket, _) = timeout(Duration::from_millis(100), listener.accept()).await.expect("reconnect backoff started after flush").unwrap();
        let (read, mut write) = socket.into_split();
        let mut lines = BufReader::new(read).lines();
        lines.next_line().await.unwrap().unwrap();
        write.write_all(b"{\"type\":\"hello\",\"version\":1}\n").await.unwrap();
        lines.next_line().await.unwrap().unwrap();
        write.write_all(list(terminal).as_bytes()).await.unwrap();
        for _ in 0..20 { tokio::task::yield_now().await; }
        while let Ok(envelope) = rx.try_recv() {
            assert!(!matches!(envelope.message, nova_proto::Message::AttentionEvent(e) if e.kind == kind && !e.update_only));
        }
        task.abort();
        }
    }

    #[cfg(unix)]
    #[tokio::test(start_paused = true)]
    async fn child_sessions_do_not_emit_attention() {
        use tokio::{io::{AsyncBufReadExt, AsyncWriteExt, BufReader}, net::UnixListener, time::{advance, Duration}};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("server.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::channel(20);
        let task = tokio::spawn(watch_socket(std::sync::Arc::new(crate::Handler::new("node", tx)), Some(path)));
        let (socket, _) = listener.accept().await.unwrap();
        let (read, mut write) = socket.into_split();
        let mut lines = BufReader::new(read).lines();
        lines.next_line().await.unwrap().unwrap();
        write.write_all(b"{\"type\":\"hello\",\"version\":1}\n").await.unwrap();
        lines.next_line().await.unwrap().unwrap();
        let list = |state| format!("{}\n", json!({"type":"sessions","sessions":[
            {"id":"child","title":"child","cwd":"/tmp","state":state,"since":1,"parentId":"parent"},
            {"id":"parent","title":"parent","cwd":"/tmp","state":state,"since":1}
        ]}));
        write.write_all(list("working").as_bytes()).await.unwrap();
        assert!(matches!(rx.recv().await.unwrap().message, nova_proto::Message::AttentionEvent(e) if e.session == "parent" && e.kind == AttentionKind::Cleared));
        write.write_all(list("waiting").as_bytes()).await.unwrap();
        for _ in 0..20 { tokio::task::yield_now().await; }
        advance(Duration::from_secs(2)).await;
        for _ in 0..20 { tokio::task::yield_now().await; }
        assert!(matches!(rx.try_recv().unwrap().message, nova_proto::Message::AttentionEvent(e) if e.session == "parent" && e.kind == AttentionKind::NeedsYou));
        assert!(rx.try_recv().is_err());
        write.write_all(list("working").as_bytes()).await.unwrap();
        for _ in 0..20 { tokio::task::yield_now().await; }
        advance(Duration::from_secs(2)).await;
        for _ in 0..20 { tokio::task::yield_now().await; }
        assert!(matches!(rx.try_recv().unwrap().message, nova_proto::Message::AttentionEvent(e) if e.session == "parent" && e.kind == AttentionKind::Cleared));
        write.write_all(list("idle").as_bytes()).await.unwrap();
        for _ in 0..20 { tokio::task::yield_now().await; }
        advance(Duration::from_secs(2)).await;
        for _ in 0..20 { tokio::task::yield_now().await; }
        assert!(matches!(rx.try_recv().unwrap().message, nova_proto::Message::AttentionEvent(e) if e.session == "parent" && e.kind == AttentionKind::Finished));
        assert!(rx.try_recv().is_err());
        write.write_all(list("error").as_bytes()).await.unwrap();
        for _ in 0..20 { tokio::task::yield_now().await; }
        advance(Duration::from_secs(2)).await;
        for _ in 0..20 { tokio::task::yield_now().await; }
        assert!(matches!(rx.try_recv().unwrap().message, nova_proto::Message::AttentionEvent(e) if e.session == "parent" && e.kind == AttentionKind::Failed));
        assert!(rx.try_recv().is_err());
        task.abort();
    }

    #[test]
    fn edges_and_baseline() {
        let kinds = |before: Vec<SessionInfo>, after: Vec<SessionInfo>| {
            attention_changes(&before, &after)
                .into_iter()
                .map(|e| e.kind)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            kinds(vec![], vec![session("waiting")]),
            vec![AttentionKind::NeedsYou]
        );
        assert_eq!(
            kinds(vec![], vec![session("error")]),
            vec![AttentionKind::Failed]
        );
        assert!(kinds(vec![], vec![session("idle"), session("working")]).is_empty());
        assert_eq!(
            kinds(vec![session("working")], vec![session("idle")]),
            vec![AttentionKind::Finished]
        );
        assert_eq!(
            kinds(vec![session("waiting")], vec![session("error")]),
            vec![AttentionKind::Cleared, AttentionKind::Failed]
        );
        assert_eq!(
            kinds(vec![session("waiting")], vec![session("idle")]),
            vec![AttentionKind::Cleared]
        );
        assert!(kinds(vec![session("waiting")], vec![session("waiting")]).is_empty());
        assert!(kinds(vec![session("error")], vec![session("error")]).is_empty());
        assert_eq!(
            kinds(vec![session("idle")], vec![session("waiting")]),
            vec![AttentionKind::NeedsYou]
        );
        assert_eq!(
            kinds(vec![session("idle")], vec![session("error")]),
            vec![AttentionKind::Failed]
        );
        assert_eq!(
            kinds(vec![session("waiting")], vec![session("working")]),
            vec![AttentionKind::Cleared]
        );
        let sleeping: SessionInfo = serde_json::from_value(json!({"id":"sleeping","title":"", "cwd":"/tmp", "state":"idle", "since":1, "hibernated":true})).unwrap();
        assert!(attention_changes(&[], &[sleeping]).is_empty());
        let event = attention_changes(&[], &[session("waiting")]).pop().unwrap();
        assert_eq!((event.title.as_str(), event.since), ("work", 42));
        let mut root = session("waiting");
        root.cwd = "/".into();
        assert_eq!(attention_changes(&[], &[root])[0].title, "Session");
    }
}
