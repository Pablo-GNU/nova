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

#[cfg(unix)]
pub(crate) async fn watch(handler: std::sync::Arc<crate::Handler>) {
    watch_socket(handler, None).await;
}

#[cfg(unix)]
async fn watch_socket(handler: std::sync::Arc<crate::Handler>, socket: Option<std::path::PathBuf>) {
    use crate::gss::GssClient;
    use std::{collections::HashMap, time::Duration};
    use tokio::time::{sleep, sleep_until, Instant};
    let mut delay = Duration::from_secs(5);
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
        let initial = match client.list().await {
            Ok(sessions) => sessions,
            Err(_) => continue,
        };
        delay = Duration::from_secs(5);
        let mut committed: HashMap<String, SessionInfo> = HashMap::new();
        let mut latest: HashMap<String, SessionInfo> = HashMap::new();
        let mut pending: HashMap<String, (SessionInfo, Instant)> = HashMap::new();
        for session in initial {
            for event in attention_changes(&[], std::slice::from_ref(&session)) {
                send(&handler, event).await;
            }
            latest.insert(session.id.clone(), session.clone());
            committed.insert(session.id.clone(), session);
        }
        loop {
            let deadline = pending
                .values()
                .map(|(_, deadline)| *deadline)
                .min()
                .unwrap_or_else(|| Instant::now() + Duration::from_secs(86400));
            tokio::select! {
                value = events.recv() => match value {
                    Ok(value) if value["type"] == "nova_gss_closed" => break,
                    Ok(value) if value["type"] == "sessions" => {
                        if let Ok(sessions) = serde_json::from_value::<Vec<SessionInfo>>(value["sessions"].clone()) {
                            let mut next = HashMap::new();
                            for session in sessions {
                                let changed = latest.get(&session.id).is_none_or(|old| old.state != session.state);
                                if changed {
                                    pending.insert(session.id.clone(), (session.clone(), Instant::now() + Duration::from_secs(2)));
                                } else if let Some((queued, _)) = pending.get_mut(&session.id) {
                                    *queued = session.clone();
                                } else {
                                    committed.insert(session.id.clone(), session.clone());
                                }
                                next.insert(session.id.clone(), session);
                            }
                            for (id, session) in &latest {
                                if !next.contains_key(id) {
                                    send(&handler, make_event(session, AttentionKind::Cleared)).await;
                                }
                            }
                            committed.retain(|id, _| next.contains_key(id));
                            pending.retain(|id, _| next.contains_key(id));
                            latest = next;
                        }
                    }
                    Ok(_) => {},
                    Err(_) => break,
                },
                notice = notices.recv() => if let Ok((id, message)) = notice {
                    if let Some(session) = latest.get(&id) {
                        let mut event = make_event(session, AttentionKind::Notice);
                        event.detail = Some(message);
                        send(&handler, event).await;
                    }
                },
                _ = sleep_until(deadline), if !pending.is_empty() => {
                    let now = Instant::now();
                    let due: Vec<_> = pending.iter().filter(|(_, (_, deadline))| *deadline <= now).map(|(id, _)| id.clone()).collect();
                    for id in due {
                        let (session, _) = pending.remove(&id).unwrap();
                        let before: Vec<_> = committed.get(&id).cloned().into_iter().collect();
                        for event in attention_changes(&before, std::slice::from_ref(&session)) {
                            send(&handler, event).await;
                        }
                        committed.insert(id, session);
                    }
                }
            }
        }
    }
}

fn make_event(session: &SessionInfo, kind: AttentionKind) -> AttentionEvent {
    let mut baseline = session.clone();
    baseline.state = serde_json::json!("waiting");
    let mut event = attention_changes(&[], &[baseline]).remove(0);
    event.kind = kind;
    event
}

#[cfg(unix)]
async fn send(handler: &crate::Handler, mut event: AttentionEvent) {
    if event.kind == AttentionKind::NeedsYou {
        (event.detail, event.question_id) = crate::sessions::question(&event.session).await;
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
    let mut envelope = handler.reply("", nova_proto::Message::AttentionEvent(event));
    envelope.r#ref = None;
    if let Err(tokio::sync::mpsc::error::TrySendError::Full(_)) =
        handler.outbound.try_send(envelope)
    {
        static DROPPED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        if DROPPED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) == 0 {
            eprintln!("attention event dropped: upstream queue is full");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nova_proto::AttentionKind;
    use serde_json::json;

    fn session(state: &str) -> SessionInfo {
        SessionInfo {
            id: "s".into(),
            title: "".into(),
            cwd: "/tmp/work".into(),
            state: json!(state),
            since: json!(42),
        }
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
