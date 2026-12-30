use super::{Actor, ServiceError};
use crate::{
    daemon::serve::{dispatch, fail_queued_request, now, Shared},
    runtime::{Dispatch, DispatchRequest},
    storage,
};
use nova_proto::{
    Envelope, Message, SessionAnswer, SessionClose, SessionList, SessionOpen, SessionRead,
    SessionSend,
};
use serde_json::Value;
use sha2::{Digest, Sha256};

fn audit_arrays(params: &mut Value, args: &Value) {
    for field in ["values", "following"] {
        if let Some(value) = args.get(field) {
            let count = value.as_array().map_or(0, Vec::len);
            let digest = format!("{:x}", Sha256::digest(value.to_string().as_bytes()));
            params[field] = serde_json::json!({"count":count,"sha256":&digest[..16]});
        }
    }
}

fn answer_deadline(values: Option<&Value>, following: Option<&Value>) -> std::time::Duration {
    let count = |value: Option<&Value>| value.and_then(Value::as_array).map_or(0u64, |v| v.len() as u64);
    let following = following.and_then(Value::as_array);
    let questions = 1u64.saturating_add(following.map_or(0, |v| v.len() as u64));
    let chosen = following.into_iter().flatten().fold(count(values), |total, answer| {
        total.saturating_add(count(answer.get("values")))
    });
    std::time::Duration::from_secs(60u64.max(chosen.saturating_add(questions.saturating_mul(2)).saturating_mul(10)))
}

fn error(code: &str, message: impl Into<String>) -> ServiceError {
    ServiceError {
        code: code.into(),
        message: message.into(),
    }
}

fn proto_error(code: nova_proto::ErrorCode, message: String) -> ServiceError {
    error(
        serde_json::to_value(code)
            .expect("serialize error code")
            .as_str()
            .expect("error code string"),
        message,
    )
}

pub async fn request(
    shared: &Shared,
    actor: &Actor,
    node: &str,
    action: &str,
    args: &Value,
) -> Result<Value, ServiceError> {
    let uncertain = std::sync::atomic::AtomicBool::new(false);
    request_marked(shared, actor, node, action, args, &uncertain).await
}

pub(crate) async fn request_marked(
    shared: &Shared,
    actor: &Actor,
    node: &str,
    action: &str,
    args: &Value,
    uncertain: &std::sync::atomic::AtomicBool,
) -> Result<Value, ServiceError> {
    use std::sync::atomic::Ordering;
    if node.is_empty() {
        return Err(error("invalid", "missing node"));
    }
    if matches!(action, "answer" | "answer_verified") {
        match actor {
            Actor::Operator => (),
            Actor::Control(id) => {
                let guard = shared.lock().map_err(|e| error("internal", e.to_string()))?;
                super::approvals::refuse_unless_approver(&guard.0, id)?;
            }
            _ => return Err(error("forbidden", "Apruébalo en el móvil o en el PC")),
        }
    }
    let message = match action {
        "list" => Ok(Message::SessionList(SessionList {})),
        "open" => serde_json::from_value::<SessionOpen>(args.clone()).map(Message::SessionOpen),
        "send" => serde_json::from_value::<SessionSend>(args.clone()).map(Message::SessionSend),
        "read" => serde_json::from_value::<SessionRead>(args.clone()).map(Message::SessionRead),
        "answer" => {
            serde_json::from_value::<SessionAnswer>(args.clone()).map(Message::SessionAnswer)
        }
        "answer_verified" => {
            serde_json::from_value::<SessionAnswer>(args.clone()).map(Message::SessionAnswerVerified)
        }
        "close" => serde_json::from_value::<SessionClose>(args.clone()).map(Message::SessionClose),
        _ => return Err(error("invalid", "invalid session action")),
    }
    .map_err(|e| error("invalid", e.to_string()))?;
    let mut random = [0u8; 16];
    getrandom::fill(&mut random).map_err(|_| error("internal", "task id generation failed"))?;
    let task_id: String = random.iter().map(|b| format!("{b:02x}")).collect();
    let kind = message.type_name().to_owned();
    let envelope = Envelope::new(task_id.clone(), node.to_owned(), None, message);
    if matches!(actor, Actor::Control(_)) && matches!(action, "open" | "send" | "answer" | "answer_verified" | "close")
    {
        let mut params =
            serde_json::json!({"node":node,"session":args.get("session"),"action":action});
        audit_arrays(&mut params, args);
        for field in ["cwd", "title", "prompt", "message", "question", "value"] {
            if let Some(text) = args[field].as_str() {
                let digest = format!("{:x}", Sha256::digest(text.as_bytes()));
                params[field] =
                    serde_json::json!({"sha256":&digest[..16],"chars":text.chars().count()});
            }
        }
        shared
            .lock()
            .map_err(|e| error("internal", e.to_string()))?
            .0
            .append_audit(&storage::NewAuditEntry {
                ts: now(),
                actor: actor.as_audit(),
                action: format!("session.{action}"),
                target_node: Some(node.into()),
                params_json: params.to_string(),
                outcome: "requested".into(),
            })
            .map_err(|e| error("internal", e.to_string()))?;
    }
    let dispatched = dispatch(
        shared,
        DispatchRequest {
            task_id: task_id.clone(),
            node_id: node.into(),
            kind,
            request_json: serde_json::to_string(&envelope).expect("serialize envelope"),
            queue_ttl_secs: None,
        },
        envelope,
        &actor.as_audit(),
    )
    .await;
    let result = match dispatched {
        Err(e) => {
            uncertain.store(true, Ordering::Relaxed);
            Err(error("internal", e.to_string()))
        }
        Ok(result) => match result.outcome {
            Dispatch::Rejected { code, message } => Err(proto_error(code, message)),
            _ => {
                let mut subscriber = result.subscriber;
                let deadline = tokio::time::Instant::now() + answer_deadline(args.get("values"), args.get("following"));
                loop {
                    let received = if let Some(rx) = &mut subscriber {
                        tokio::time::timeout_at(deadline, rx.recv()).await
                    } else {
                        Ok(None)
                    };
                    match received {
                        Err(_) => {
                            uncertain.store(true, Ordering::Relaxed);
                            if let Ok(mut guard) = shared.lock() {
                                if let Ok(task) = guard.0.get_task(&task_id) {
                                    if task.state == storage::TaskState::Running {
                                        let _ =
                                            fail_queued_request(&guard.0, &task, "session timeout");
                                        guard.2.remove(&task_id);
                                    }
                                }
                            }
                            break Err(error("timeout", "session request timed out"));
                        }
                        Ok(None) => {
                            uncertain.store(true, Ordering::Relaxed);
                            break Err(error("internal", "subscriber closed without result"))
                        }
                        Ok(Some(envelope)) => {
                            if envelope.node == "core"
                                && matches!(&envelope.message, Message::Error(_))
                            {
                                uncertain.store(true, Ordering::Relaxed);
                            }
                            let payload = match envelope.message {
                                Message::SessionListResult(v) if action == "list" => {
                                    serde_json::json!(v)
                                }
                                Message::SessionOpenResult(v) if action == "open" => {
                                    serde_json::json!(v)
                                }
                                Message::SessionSendResult(v) if action == "send" => {
                                    serde_json::json!(v)
                                }
                                Message::SessionReadResult(v) if action == "read" => {
                                    serde_json::json!(v)
                                }
                                Message::SessionAnswerResult(v) if action == "answer" => {
                                    serde_json::json!(v)
                                }
                                Message::SessionAnswerVerifiedResult(v) if action == "answer_verified" => {
                                    serde_json::json!(v)
                                }
                                Message::SessionCloseResult(v) if action == "close" => {
                                    serde_json::json!(v)
                                }
                                Message::Error(e) => {
                                    if matches!(e.code, nova_proto::ErrorCode::Timeout
                                        | nova_proto::ErrorCode::Internal)
                                    {
                                        uncertain.store(true, Ordering::Relaxed);
                                    }
                                    break Err(proto_error(e.code, e.message));
                                }
                                _ => continue,
                            };
                            break Ok(payload);
                        }
                    }
                }
            }
        },
    };
    if matches!(action, "open" | "send" | "answer" | "answer_verified" | "close") {
        let mut params =
            serde_json::json!({"node":node,"session":args.get("session"),"action":action});
        audit_arrays(&mut params, args);
        for field in ["cwd", "title", "prompt", "message", "question", "value"] {
            if let Some(text) = args[field].as_str() {
                let digest = format!("{:x}", Sha256::digest(text.as_bytes()));
                params[field] =
                    serde_json::json!({"sha256":&digest[..16],"chars":text.chars().count()});
            }
        }
        let audit = storage::NewAuditEntry {
            ts: now(),
            actor: actor.as_audit(),
            action: format!("session.{action}"),
            target_node: Some(node.into()),
            params_json: params.to_string(),
            outcome: if result.is_ok() { "ok" } else { "error" }.into(),
        };
        let audited = shared.lock().map_err(|e| error("internal", e.to_string()))
            .and_then(|guard| guard.0.append_audit(&audit)
                .map_err(|e| error("internal", e.to_string())));
        if let Err(error) = audited {
            uncertain.store(true, Ordering::Relaxed);
            return Err(error);
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audit_answer_arrays_hash_json_without_text() {
        let args = serde_json::json!({"values":["secret"],"following":[{"values":["private"],"value":"text"}]});
        let mut params = serde_json::json!({});
        audit_arrays(&mut params, &args);
        for field in ["values", "following"] {
            let digest = format!("{:x}", Sha256::digest(args[field].to_string().as_bytes()));
            assert_eq!(params[field], serde_json::json!({"count":1,"sha256":&digest[..16]}));
        }
        assert!(!params.to_string().contains("secret"));
        assert!(!params.to_string().contains("private"));
    }
    use std::{
        collections::{HashMap, HashSet},
        sync::{Arc, Mutex},
        time::Duration,
    };

    fn shared() -> Shared {
        Arc::new(Mutex::new((
            storage::Store::open_in_memory().unwrap(),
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

    #[test]
    fn attention_answer_deadline_counts_all_questions() {
        let values = serde_json::json!(["a", "b", "c"]);
        let following = serde_json::json!([{ "values": ["d", "e"] }, { "values": ["f", "g"] }]);
        assert_eq!(answer_deadline(None, None), Duration::from_secs(60));
        assert_eq!(answer_deadline(Some(&values), Some(&following)), Duration::from_secs(130));
    }

    #[tokio::test]
    async fn unknown_node_matches_operator_error() {
        let shared = shared();
        let err = request(
            &shared,
            &Actor::Operator,
            "missing",
            "list",
            &serde_json::json!({}),
        )
        .await
        .unwrap_err();
        assert_eq!(err.code, "not_found");
        assert_eq!(err.message, "node not found: missing");
        assert!(shared.lock().unwrap().0.list_audit().unwrap().is_empty());
    }

    #[tokio::test]
    async fn list_through_fake_node() {
        use crate::daemon::serve::SessionEntry;
        let shared = shared();
        let (sender, mut receiver) = tokio::sync::mpsc::channel(8);
        let (child_online, _child_rx) = tokio::sync::mpsc::unbounded_channel();
        {
            let mut guard = shared.lock().unwrap();
            guard
                .0
                .insert_node(&storage::Node {
                    id: "node".into(),
                    display_name: "node".into(),
                    parent_id: None,
                    os: "linux".into(),
                    user: "u".into(),
                    host: "h".into(),
                    fingerprint: "fingerprint".into(),
                    role: storage::Role::Node,
                    status: storage::NodeStatus::Online,
                    bound_at: 0,
                    last_seen: None,
                    client_version: None,
                    inventory_json: None,
                })
                .unwrap();
            guard.1.insert(
                "node".into(),
                SessionEntry {
                    minor: 17,
                    screen: None,
                    sender,
                    replaced: Arc::new(tokio::sync::Notify::new()),
                    revoked: Arc::new(tokio::sync::Notify::new()),
                    announced: HashSet::new(),
                    child_online,
                },
            );
        }
        let args = serde_json::json!({});
        let service = request(&shared, &Actor::Operator, "node", "list", &args);
        let fake = async {
            let envelope = receiver.recv().await.unwrap();
            assert!(matches!(envelope.message, Message::SessionList(_)));
            let response = nova_proto::decode_frame(&serde_json::json!({"v":1,"id":"reply","node":"node","type":"session.list.result","ref":envelope.id,"payload":{"sessions":[]}}).to_string()).unwrap();
            let tx = shared.lock().unwrap().2.get(&envelope.id).unwrap().clone();
            tx.send(response).await.unwrap();
        };
        let (result, ()) = tokio::join!(service, fake);
        assert_eq!(result.unwrap(), serde_json::json!({"sessions":[]}));
    }
}
