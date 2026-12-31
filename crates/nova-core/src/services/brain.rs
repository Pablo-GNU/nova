use super::{Actor, ServiceError};
use crate::{brain::{client::BrainClient, supervisor::BrainStatus}, daemon::serve::Shared};

fn unavailable_message(status: BrainStatus) -> &'static str {
    match status {
        BrainStatus::NotSetUp => "brain is not running (run nova-core brain setup)",
        BrainStatus::Starting | BrainStatus::Ready => "brain is starting, try again in a moment",
        BrainStatus::Failing => "brain keeps failing to start; check the nova-core journal",
        BrainStatus::SandboxFailed => "brain is not running: its sandbox (bubblewrap) is missing or failing; check the nova-core journal",
    }
}

/// Fetch live model metadata without acquiring the conversation turn gate.
pub async fn options(client: Option<BrainClient>, status: BrainStatus) -> Result<nova_proto::ControlBrainOptionsResult, ServiceError> {
    let error = |code: &str, message: &str| ServiceError { code: code.into(), message: message.into() };
    let client = client.ok_or_else(|| error("unavailable", unavailable_message(status)))?;
    let rpc_error = |e: crate::brain::client::BrainError| match e {
        crate::brain::client::BrainError::Closed => error("unavailable", "brain connection closed"),
        crate::brain::client::BrainError::Timeout => error("timeout", "brain operation timed out"),
        crate::brain::client::BrainError::Busy => error("busy", "brain is busy"),
        crate::brain::client::BrainError::Command(message) if message.contains("busy") => error("busy", "brain is busy"),
        _ => error("internal", "brain options query failed"),
    };
    let models = client.command(serde_json::json!({"type":"get_available_models"})).await.map_err(rpc_error)?;
    let state = client.command(serde_json::json!({"type":"get_state"})).await.map_err(rpc_error)?;
    let levels = client.command(serde_json::json!({"type":"get_available_thinking_levels"})).await.map_err(rpc_error)?;
    let invalid = || error("internal", "invalid brain options result");
    let models = serde_json::from_value(models.get("models").cloned().ok_or_else(invalid)?).map_err(|_| invalid())?;
    let levels = serde_json::from_value(levels.get("levels").cloned().ok_or_else(invalid)?).map_err(|_| invalid())?;
    let current = if state.get("model").is_none_or(serde_json::Value::is_null) {
        None
    } else {
        let model = &state["model"];
        Some(nova_proto::ControlBrainModel {
            provider: model["provider"].as_str().ok_or_else(invalid)?.into(),
            model: model["id"].as_str().ok_or_else(invalid)?.into(),
            level: state["thinkingLevel"].as_str().ok_or_else(invalid)?.into(),
        })
    };
    let result = nova_proto::ControlBrainOptionsResult { models, current, selected: None, levels, fallback: None };
    if nova_proto::Envelope::new("", "", None, nova_proto::Message::ControlBrainOptionsResult(result.clone())).refusal().is_some() {
        return Err(invalid());
    }
    Ok(result)
}

#[derive(Debug, PartialEq, Eq)]
pub enum BrainEvent {
    Tool { name: String },
    Text { delta: String },
}
pub struct BrainAnswer {
    pub text: String,
    pub aborted: bool,
}

pub async fn ask(
    shared: &Shared,
    client: Option<BrainClient>,
    status: BrainStatus,
    actor: &Actor,
    message: &str,
    timeout_secs: Option<u64>,
    events: tokio::sync::mpsc::UnboundedSender<BrainEvent>,
    cancel: tokio::sync::oneshot::Receiver<()>,
) -> Result<BrainAnswer, ServiceError> {
    ask_with_images(shared, client, status, actor, message, Vec::new(), false, timeout_secs, events, cancel).await
}

struct PendingOffer<'a> {
    shared: &'a Shared,
    at: Option<i64>,
}

impl Drop for PendingOffer<'_> {
    fn drop(&mut self) {
        if let Some(at) = self.at {
            let result = self.shared.lock().map_err(|_| ()).and_then(|guard| {
                crate::services::repeats::withdraw_offer(&guard.0, at).map_err(|_| ())
            });
            if result.is_err() { eprintln!("failed to withdraw repeated request offer"); }
        }
    }
}

pub async fn ask_with_images(
    shared: &Shared,
    client: Option<BrainClient>,
    status: BrainStatus,
    actor: &Actor,
    message: &str,
    images: Vec<(String, String)>,
    spoken: bool,
    timeout_secs: Option<u64>,
    events: tokio::sync::mpsc::UnboundedSender<BrainEvent>,
    cancel: tokio::sync::oneshot::Receiver<()>,
) -> Result<BrainAnswer, ServiceError> {
    use crate::{brain::client::BrainError, daemon::serve::now, storage::NewAuditEntry};
    use sha2::{Digest, Sha256};
    let error = |code: &str, message: String| ServiceError {
        code: code.into(),
        message,
    };
    let timeout = timeout_secs.unwrap_or(300);
    let result = if message.len() > 48 * 1024 {
        Err(error(
            "invalid",
            "message too large (max 49152 bytes)".into(),
        ))
    } else if message.is_empty() || !(1..=1800).contains(&timeout) {
        Err(error("invalid", "invalid message or timeout_secs".into()))
    } else if let Some(client) = client {
        let origin = match actor {
            Actor::Operator => crate::services::turn_origin::TurnOrigin::new("operator", true)
                .with_request(message),
            Actor::Control(id) => crate::services::turn_origin::TurnOrigin::new(
                id.clone(),
                shared.lock().ok().is_some_and(|guard| {
                    crate::services::approvals::may_approve(&guard.0, id)
                }),
            ).with_request(message).spoken(spoken),
            _ => crate::services::turn_origin::TurnOrigin::new(actor.as_audit(), false),
        };
        let mut brain_message = message.to_owned();
        brain_message.push_str(crate::services::repeats::MARK);
        brain_message.push_str(&crate::services::repeats::time_note(chrono::Utc::now(), crate::services::time_zone::current()));
        let mut pending_offer = PendingOffer { shared, at: None };
        if matches!(actor, Actor::Control(_)) {
            let owner_text = message.rsplit_once("\n\n[Adjuntos: ")
                .filter(|(_, suffix)| suffix.ends_with(']'))
                .map_or(message, |(text, _)| text);
            let recorded_at = now();
            let recorded = shared.lock().map_err(|_| "store lock unavailable".to_owned())
                .and_then(|guard| crate::services::repeats::record(&guard.0, owner_text, recorded_at).map_err(|e| e.to_string()));
            match recorded {
                Ok(Some(count)) => {
                    pending_offer.at = Some(recorded_at);
                    brain_message.push(' ');
                    brain_message.push_str(&crate::services::repeats::hint(count));
                }
                Ok(None) => {}
                Err(_) => eprintln!("failed to record repeated request"),
            }
        }
        let ask = client.ask_with_events(
            &brain_message,
            images,
            std::time::Duration::from_secs(timeout),
            origin,
            move |event| {
                let event = match event["type"].as_str() {
                    Some("tool_execution_start") => event["toolName"]
                        .as_str()
                        .map(|name| BrainEvent::Tool { name: name.into() }),
                    Some("message_update")
                        if event["assistantMessageEvent"]["type"] == "text_delta" =>
                    {
                        event["assistantMessageEvent"]["delta"]
                            .as_str()
                            .map(|delta| BrainEvent::Text {
                                delta: delta.into(),
                            })
                    }
                    _ => None,
                };
                if let Some(event) = event {
                    let _ = events.send(event);
                }
            },
        );
        let result = tokio::select! { biased; _ = cancel => Err(error("cancelled", "request cancelled".into())), result = ask => result.map_err(|e| {
            let code = match e {
                BrainError::Timeout => "timeout",
                BrainError::Closed => "unavailable",
                BrainError::Model(_) => "model",
                _ => "internal",
            };
            error(code, e.to_string())
        }) };
        if matches!(&result, Ok(answer) if !answer.aborted) { pending_offer.at = None; }
        drop(pending_offer);
        result.map(|answer| BrainAnswer {
            text: answer.text,
            aborted: answer.aborted,
        })
    } else {
        Err(error(
            "unavailable",
            unavailable_message(status).into(),
        ))
    };
    let digest = format!("{:x}", Sha256::digest(message.as_bytes()));
    let audit = NewAuditEntry {
        ts: now(),
        actor: actor.as_audit(),
        action: "brain.ask".into(),
        target_node: None,
        params_json:
            serde_json::json!({"message_sha256":&digest[..16],"chars":message.chars().count()})
                .to_string(),
        outcome: match &result {
            Ok(_) => "ok",
            Err(e) if e.code == "cancelled" => "cancelled",
            Err(_) => "error",
        }
        .into(),
    };
    shared
        .lock()
        .map_err(|e| error("internal", e.to_string()))?
        .0
        .append_audit(&audit)
        .map_err(|e| error("internal", e.to_string()))?;
    result
}

/// Control operations on the core-owned brain, never on a node session.
pub enum ConversationRequest {
    List(Option<String>),
    History,
    New,
    Switch(String),
    QueuedNew,
    QueuedSwitch(String),
}

pub async fn conversation(
    shared: &Shared,
    client: Option<BrainClient>,
    status: BrainStatus,
    actor: &Actor,
    request: ConversationRequest,
) -> Result<serde_json::Value, ServiceError> {
    use crate::{brain::client::BrainError, daemon::serve::now, storage::NewAuditEntry};
    let (action, is_list) = match &request {
        ConversationRequest::List(_) => ("brain.conversation.list", true),
        ConversationRequest::History => ("brain.conversation.history", false),
        ConversationRequest::New | ConversationRequest::QueuedNew => ("brain.conversation.new", false),
        ConversationRequest::Switch(_) | ConversationRequest::QueuedSwitch(_) => ("brain.conversation.switch", false),
    };
    let err = |code: &str, message: &str| ServiceError { code: code.into(), message: message.into() };
    let result = if let Some(client) = client {
        let result = match request {
            ConversationRequest::List(cursor) => client.conversation_list(cursor).await,
            ConversationRequest::History => client.conversation_history().await,
            ConversationRequest::New => client.conversation_new().await,
            ConversationRequest::Switch(id) => client.conversation_switch(id).await,
            ConversationRequest::QueuedNew => client.conversation_new_queued().await,
            ConversationRequest::QueuedSwitch(id) => client.conversation_switch_queued(id).await,
        };
        result.map_err(|error| match error {
            BrainError::Timeout => err("timeout", "brain operation timed out"),
            BrainError::Busy => err("busy", "brain is busy"),
            BrainError::Closed => err("offline", "brain is not running"),
            BrainError::Command(message) if message.contains("busy") => err("busy", "brain is busy"),
            BrainError::Protocol(_) => err("invalid", "invalid brain conversation operation"),
            _ => err("internal", "brain conversation operation failed"),
        }).and_then(|value| {
            if nova_proto::valid_brain_result(&value)
                && if is_list { value.get("items").is_some() } else { value.get("id").is_some() }
            {
                Ok(value)
            } else {
                Err(err("internal", "invalid brain conversation result"))
            }
        })
    } else {
        Err(err("offline", unavailable_message(status)))
    };
    let audit = NewAuditEntry {
        ts: now(), actor: actor.as_audit(), action: action.into(), target_node: None,
        params_json: "{}".into(), outcome: if result.is_ok() { "ok" } else { "error" }.into(),
    };
    shared.lock().map_err(|_| err("internal", "audit unavailable"))?.0.append_audit(&audit)
        .map_err(|_| err("internal", "audit unavailable"))?;
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};
    use std::{
        collections::{HashMap, HashSet},
        sync::{Arc, Mutex},
        time::Duration,
    };
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    fn shared() -> Shared {
        Arc::new(Mutex::new((
            crate::storage::Store::open_in_memory().unwrap(),
            HashMap::new(),
            HashMap::new(),
            HashSet::new(),
            Duration::from_secs(1),
            HashMap::new(),
            Duration::from_secs(1),
            HashMap::new(),
            tokio::sync::broadcast::channel(64).0,
            tokio::sync::mpsc::channel(256).0,
        )))
    }

    #[tokio::test]
    async fn failed_repeat_ask_can_offer_again() {
        let shared = shared();
        let text = "resumen semanal tareas equipo proyecto";
        let now = crate::daemon::serve::now();
        {
            let guard = shared.lock().unwrap();
            crate::services::repeats::record(&guard.0, text, now - 1200).unwrap();
            crate::services::repeats::record(&guard.0, text, now - 600).unwrap();
        }
        let (stream, peer) = tokio::io::duplex(8192);
        let (reader, writer) = tokio::io::split(stream);
        let client = BrainClient::new(reader, writer);
        drop(peer);
        let (events, _) = tokio::sync::mpsc::unbounded_channel();
        let (_cancel, rx) = tokio::sync::oneshot::channel();
        assert!(ask(&shared, Some(client), BrainStatus::Ready, &Actor::Control("phone".into()), text, None, events, rx).await.is_err());
        let guard = shared.lock().unwrap();
        assert_eq!(crate::services::repeats::record(&guard.0, text, now + 601).unwrap(), Some(4));
    }

    #[tokio::test]
    async fn repeats_control_hint_and_operator_preservation() {
        let shared = shared();
        let text = "resumen semanal tareas equipo proyecto";
        let now = crate::daemon::serve::now();
        {
            let guard = shared.lock().unwrap();
            crate::services::repeats::record(&guard.0, text, now - 1200).unwrap();
            crate::services::repeats::record(&guard.0, text, now - 600).unwrap();
        }
        for (actor, expected_hint) in [(Actor::Operator, false), (Actor::Control("phone".into()), true), (Actor::Control("pc".into()), false)] {
            let (stream, peer) = tokio::io::duplex(8192);
            let (reader, writer) = tokio::io::split(stream);
            let client = BrainClient::new(reader, writer);
            let mut lines = BufReader::new(peer).lines();
            let original = format!("{text}\n\n[Adjuntos: archivo]");
            let task = tokio::spawn({ let shared = shared.clone(); let client = client.clone(); let original = original.clone(); async move {
                let (events, _) = tokio::sync::mpsc::unbounded_channel();
                let (_cancel, rx) = tokio::sync::oneshot::channel();
                ask(&shared, Some(client), BrainStatus::Ready, &actor, &original, None, events, rx).await
            }});
            let prompt: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            let sent = prompt["message"].as_str().unwrap();
            assert_eq!(crate::services::repeats::without_hint(sent), original);
            let note = sent.strip_prefix(&format!("{original}{}", crate::services::repeats::MARK)).unwrap();
            assert!(note.starts_with("Ahora: "), "{note}");
            assert!(note.contains(&format!(" ({}).", crate::services::time_zone::current().name())), "{note}");
            assert_eq!(note.contains(&crate::services::repeats::hint(3)), expected_hint);
            assert_eq!(sent.matches(crate::services::repeats::MARK).count(), 1);
            assert_eq!(client.effective_origin().request.as_deref(), Some("resumen semanal tareas equipo proyecto  [Adjuntos: archivo]"));
            assert!(shared.try_lock().is_ok());
            task.abort(); let _ = task.await;
        }
    }

    #[tokio::test]
    async fn turns_spoken_enqueue_reaches_effective_origin() {
        use crate::services::turns::TurnHub;
        let shared = shared();
        let hub = TurnHub::new();
        let (output, _rx) = tokio::sync::mpsc::channel(32);
        hub.enqueue_spoken(1, "typed-looking".into(), nova_proto::ControlTextInput { text: "hello".into(), attachments: vec![], timeout_secs: None }, "phone".into(), output.clone(), 8).unwrap();
        hub.enqueue(1, "voice-looking".into(), nova_proto::ControlTextInput { text: "hello".into(), attachments: vec![], timeout_secs: None }, "phone".into(), output, 8).unwrap();
        let (observed, mut results) = tokio::sync::mpsc::unbounded_channel();
        let (stop, shutdown) = tokio::sync::watch::channel(false);
        let worker = tokio::spawn(async move {
            hub.worker(shutdown, move |turn, _| {
                let shared = shared.clone();
                let observed = observed.clone();
                async move {
                    let (stream, peer) = tokio::io::duplex(8192);
                    let (reader, writer) = tokio::io::split(stream);
                    let client = BrainClient::new(reader, writer);
                    let mut lines = BufReader::new(peer).lines();
                    let task = tokio::spawn({ let client = client.clone(); async move {
                        let (events, _) = tokio::sync::mpsc::unbounded_channel();
                        let (_cancel, rx) = tokio::sync::oneshot::channel();
                        ask_with_images(&shared, Some(client), BrainStatus::Ready, &Actor::Control(turn.actor_id), &turn.input.text, vec![], turn.spoken, None, events, rx).await
                    }});
                    let _: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
                    observed.send(client.effective_origin().spoken).unwrap();
                    task.abort();
                    let _ = task.await;
                }
            }).await;
        });
        assert_eq!(results.recv().await, Some(true));
        assert_eq!(results.recv().await, Some(false));
        stop.send(true).unwrap();
        worker.await.unwrap();
    }

    #[tokio::test]
    async fn ask_origin_matches_actor_approval() {
        let shared = shared();
        {
            use crate::storage::{Node, NodeStatus, Role};
            let guard = shared.lock().unwrap();
            guard.0.insert_node(&Node { id: "phone".into(), display_name: "phone".into(), parent_id: None, os: "android".into(), user: "user".into(), host: "host".into(), fingerprint: "phone".into(), role: Role::Control, status: NodeStatus::Online, bound_at: 1, last_seen: None, client_version: None, inventory_json: None }).unwrap();
            guard.0.set_setting("approvals.device.phone", "1").unwrap();
        }
        for (actor, id, trusted) in [(Actor::Operator, "operator", true), (Actor::Control("phone".into()), "phone", true), (Actor::Control("terminal".into()), "terminal", false), (Actor::Mcp, "mcp", false)] {
            let (stream, peer) = tokio::io::duplex(8192);
            let (reader, writer) = tokio::io::split(stream);
            let client = BrainClient::new(reader, writer);
            let mut lines = BufReader::new(peer).lines();
            let task = tokio::spawn({ let shared = shared.clone(); let client = client.clone(); async move {
                let (events, _) = tokio::sync::mpsc::unbounded_channel();
                let (_cancel, rx) = tokio::sync::oneshot::channel();
                ask(&shared, Some(client), BrainStatus::Ready, &actor, "hello", None, events, rx).await
            }});
            let prompt: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(prompt["type"], "prompt");
            assert_eq!(client.effective_origin().actor_id, id);
            assert_eq!(client.effective_origin().trusted, trusted);
            let expected = if id == "mcp" { None } else { Some("hello") };
            assert_eq!(client.effective_origin().request.as_deref(), expected);
            assert!(shared.try_lock().is_ok());
            task.abort();
            let _ = task.await;
        }
    }

    #[tokio::test]
    async fn ask_origin_includes_wrapped_control_message() {
        let shared = shared();
        let (stream, peer) = tokio::io::duplex(8192);
        let (reader, writer) = tokio::io::split(stream);
        let client = BrainClient::new(reader, writer);
        let mut lines = BufReader::new(peer).lines();
        let task = tokio::spawn({
            let client = client.clone();
            async move {
                let (events, _) = tokio::sync::mpsc::unbounded_channel();
                let (_cancel, rx) = tokio::sync::oneshot::channel();
                ask_with_images(
                    &shared, Some(client), BrainStatus::Ready, &Actor::Control("phone".into()),
                    "hola\n\n[Adjuntos: archivo]", Vec::new(), false, None, events, rx,
                ).await
            }
        });
        let _: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(client.effective_origin().request.as_deref(), Some("hola  [Adjuntos: archivo]"));
        task.abort();
        let _ = task.await;
    }

    #[tokio::test]
    async fn successful_control_ask_is_audited() {
        let shared = shared();
        let (client, fake) = tokio::io::duplex(8192);
        let (r, w) = tokio::io::split(client);
        let client = BrainClient::new(r, w);
        let fake_task = tokio::spawn(async move {
            let (r, mut w) = tokio::io::split(fake);
            let mut lines = BufReader::new(r).lines();
            let prompt: Value =
                serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            for event in [
                json!({"type":"response","id":prompt["id"],"success":true,"data":{"disposition":"started"}}),
                json!({"type":"tool_execution_start","toolName":"search"}),
                json!({"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"ok"}}),
                json!({"type":"agent_settled","aborted":false}),
            ] {
                w.write_all(format!("{event}\n").as_bytes()).await.unwrap();
            }
            let last: Value =
                serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            w.write_all(
                format!(
                    "{}\n",
                    json!({"type":"response","id":last["id"],"success":true,"data":{"text":"ok"}})
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        });
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let (_cancel_tx, cancel_rx) = tokio::sync::oneshot::channel();
        let result = ask(
            &shared,
            Some(client),
            BrainStatus::Starting,
            &Actor::Control("win-desktop-control".into()),
            "secret",
            None,
            tx,
            cancel_rx,
        )
        .await;
        let answer = result.unwrap();
        assert_eq!(
            rx.try_recv().unwrap(),
            BrainEvent::Tool {
                name: "search".into()
            }
        );
        assert_eq!(
            rx.try_recv().unwrap(),
            BrainEvent::Text { delta: "ok".into() }
        );
        assert!(rx.try_recv().is_err());
        assert_eq!(answer.text, "ok");
        assert!(!answer.aborted);
        fake_task.await.unwrap();
        let guard = shared.lock().unwrap();
        let audit = guard.0.list_audit().unwrap();
        let entry = audit.last().unwrap();
        assert_eq!(entry.actor, "control:win-desktop-control");
        assert_eq!(entry.outcome, "ok");
        assert!(!entry.params_json.contains("secret"));
    }

    #[test]
    fn not_setup_message_does_not_require_manual_restart() {
        assert_eq!(super::unavailable_message(BrainStatus::NotSetUp), "brain is not running (run nova-core brain setup)");
    }

    #[tokio::test]
    async fn oversized_message_is_rejected() {
        let shared = shared();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let (_cancel_tx, cancel_rx) = tokio::sync::oneshot::channel();
        let error = ask(
            &shared,
            None,
            BrainStatus::NotSetUp,
            &Actor::Operator,
            &"x".repeat(48 * 1024 + 1),
            None,
            tx,
            cancel_rx,
        )
        .await
        .err()
        .unwrap();
        assert_eq!(error.code, "invalid");
        assert_eq!(error.message, "message too large (max 49152 bytes)");
        assert!(rx.try_recv().is_err());
        assert_eq!(
            shared
                .lock()
                .unwrap()
                .0
                .list_audit()
                .unwrap()
                .last()
                .unwrap()
                .outcome,
            "error"
        );
    }

    #[tokio::test]
    async fn queued_ask_times_out_without_aborting_first() {
        let shared = shared();
        let (client, fake) = tokio::io::duplex(8192);
        let (r, w) = tokio::io::split(client);
        let client = BrainClient::new(r, w);
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (finish_tx, finish_rx) = tokio::sync::oneshot::channel();
        let fake_task = tokio::spawn(async move {
            let (r, mut w) = tokio::io::split(fake);
            let mut lines = BufReader::new(r).lines();
            let prompt: Value =
                serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            assert!(prompt["message"].as_str().unwrap().starts_with("first\n\n[Nota interna de Nova] Ahora: "));
            w.write_all(format!("{}\n", json!({"type":"response","id":prompt["id"],"success":true,"data":{"disposition":"started"}})).as_bytes()).await.unwrap();
            started_tx.send(()).unwrap();
            finish_rx.await.unwrap();
            w.write_all(b"{\"type\":\"agent_settled\",\"aborted\":false}\n")
                .await
                .unwrap();
            let last: Value =
                serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(last["type"], "get_last_assistant_text");
            w.write_all(
                format!(
                    "{}\n",
                    json!({"type":"response","id":last["id"],"success":true,"data":{"text":"done"}})
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        });
        let first_shared = shared.clone();
        let first_client = client.clone();
        let first = tokio::spawn(async move {
            let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
            let (_cancel_tx, cancel_rx) = tokio::sync::oneshot::channel();
            ask(
                &first_shared,
                Some(first_client),
                BrainStatus::Starting,
                &Actor::Operator,
                "first",
                Some(10),
                tx,
                cancel_rx,
            )
            .await
        });
        started_rx.await.unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let (_cancel_tx, cancel_rx) = tokio::sync::oneshot::channel();
        let error = ask(
            &shared,
            Some(client),
            BrainStatus::Starting,
            &Actor::Operator,
            "second",
            Some(1),
            tx,
            cancel_rx,
        )
        .await
        .err()
        .unwrap();
        assert_eq!(error.code, "timeout");
        assert_eq!(error.message, "brain operation timed out");
        finish_tx.send(()).unwrap();
        assert_eq!(first.await.unwrap().unwrap().text, "done");
        fake_task.await.unwrap();
    }
}
