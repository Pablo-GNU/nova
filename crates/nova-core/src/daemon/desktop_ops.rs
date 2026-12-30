//! Desktop operator protocol and session management.
use crate::{
    daemon::{operator::server::write_json, serve::{broadcast_desktop, dispatch, now, Shared}},
    runtime::{Dispatch, DispatchRequest},
    storage::{self, NodeStatus},
};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use nova_proto::{Envelope, Message};
use serde_json::Value;
use std::sync::{Arc, Mutex};
use tokio::sync::watch;

enum TicketState { Queued, Pending, Granted(String), Denied, Cancelled, TimedOut, Failed { code: String, message: String } }
struct Slot {
    secret: String,
    node: String,
    state: TicketState,
    notify: Arc<tokio::sync::Notify>,
    delivered: bool,
    deliveries: usize,
    terminal_at: Option<std::time::Instant>,
    grant_session: Option<u64>,
    owner_turn: Option<u64>,
    asked: Option<String>,
    origin: Option<String>,
}

pub(crate) struct DesktopState {
    tickets: std::collections::HashMap<u64, Slot>,
    shutdown: Option<watch::Receiver<bool>>,
    sessions: crate::services::desktop::DesktopSessions,
    views: std::collections::HashMap<u64, (String, u32, u32, u32)>,
    ack_timeout: std::time::Duration,
    grant_timeout: std::time::Duration,
    terminal_ttl: std::time::Duration,
    waiters: std::collections::HashMap<u64, tokio::sync::oneshot::Sender<crate::services::desktop::Event>>,
    opening: std::collections::HashMap<u64, (u64, Option<nova_proto::DesktopCloseReason>)>,
    attention: std::collections::HashMap<u64, i64>,
    permissions: crate::services::desktop::Permissions,
    last_screens: std::collections::HashMap<String, bool>,
    askers: std::collections::HashMap<u64, (String, String, bool)>,
    trusted_askers: std::collections::HashSet<String>,
}

impl Default for DesktopState {
    fn default() -> Self {
        Self { tickets: Default::default(), shutdown: None, sessions: Default::default(), views: Default::default(), ack_timeout: std::time::Duration::from_secs(30), grant_timeout: std::time::Duration::from_secs(120), terminal_ttl: std::time::Duration::from_secs(300), waiters: Default::default(), opening: Default::default(), attention: Default::default(), permissions: Default::default(), last_screens: Default::default(), askers: Default::default(), trusted_askers: Default::default() }
    }
}

impl DesktopState {
    pub(crate) fn revoke_device_permissions(&mut self, device: &str) {
        let approver = format!("control:{device}");
        self.permissions.revoke_where(|asker, node, owner| asker == device || node == device || owner == approver);
        self.trusted_askers.remove(device);
    }
    pub(crate) fn set_permission_limit(&mut self, limit: std::time::Duration) { self.permissions = crate::services::desktop::Permissions::new(limit); }
    pub(crate) fn set_shutdown(&mut self, shutdown: watch::Receiver<bool>) { self.shutdown = Some(shutdown); }
    pub(crate) fn set_ack_timeout(&mut self, timeout: std::time::Duration) { assert!(!timeout.is_zero()); self.ack_timeout = timeout; }
    pub(crate) fn set_grant_timeout(&mut self, timeout: std::time::Duration) { assert!(!timeout.is_zero()); self.grant_timeout = timeout; }
    pub(crate) fn set_terminal_ttl(&mut self, timeout: std::time::Duration) { assert!(!timeout.is_zero()); self.terminal_ttl = timeout; }
    pub(crate) fn snapshot(&self) -> nova_proto::ControlDesktopChanged { self.sessions.snapshot() }
    pub(crate) fn set_idle_limit(&mut self, idle: std::time::Duration) { self.sessions.set_idle_limit(idle); }
    pub(crate) fn set_pending_limit(&mut self, pending: std::time::Duration) { self.sessions.set_pending_limit(pending); }
}

fn desktop_attention_create(
    shared: &Shared, request_id: u64, node: &str, controller: &str, asked: Option<&str>,
) -> storage::Result<i64> {
    let guard = shared.lock().map_err(|_| storage::Error::InvalidState("serve lock poisoned".into()))?;
    let at = now();
    let text = format!("{controller} pide control remoto de {node}");
    let text = asked.map_or(text.clone(), |asked| format!("{asked}\n{text}"));
    let item = storage::Attention { question: None, id: 0, node: node.into(), session: format!("nova.desktop:{request_id}"), kind: "needs_you".into(), title: "Control remoto solicitado".into(), cwd: crate::services::attention::DESKTOP_REQUEST_MARKER.into(), detail: Some(text), question_id: Some(crate::services::attention::DESKTOP_REQUEST_MARKER.into()), options: Some(vec!["Permitir".into(), "Rechazar".into()]), since: at, created_at: at, updated_at: at, resolved_at: None, resolution: None };
    let (item, _) = guard.0.upsert_attention(&item)?;
    crate::services::attention::broadcast_change(&guard.0, &guard.8, Some(&item), vec![]);
    Ok(item.id)
}

fn desktop_attention_resolve(shared: &Shared, state: &mut DesktopState, request_id: u64) {
    if let Some(id) = state.attention.remove(&request_id) {
        if let Err(error) = crate::services::attention::resolve(shared, &crate::services::Actor::Core, id, None) {
            if error.code != "invalid" { eprintln!("desktop attention resolve {id}: {}", error.message); }
        }
    }
}

fn desktop_changed(shared: &Shared, state: &DesktopState) {
    broadcast_desktop(shared, Message::ControlDesktopChanged(state.sessions.snapshot()));
}

fn set_ticket(state: &mut DesktopState, ticket: u64, value: TicketState) {
    if let Some(slot) = state.tickets.get_mut(&ticket) {
        if matches!(value, TicketState::Denied | TicketState::Cancelled | TicketState::TimedOut | TicketState::Failed { .. }) { slot.terminal_at.get_or_insert_with(std::time::Instant::now); }
        slot.state = value;
        slot.notify.notify_waiters();
    }
}

fn prune_terminal(state: &mut DesktopState) {
    let ttl = state.terminal_ttl;
    let sessions = &state.sessions;
    state.tickets.retain(|_, slot| {
        let expired = slot.terminal_at.is_some_and(|at| at.elapsed() >= ttl) || slot.grant_session.is_some_and(|id| !sessions.is_active(&slot.node, id, std::time::Instant::now()));
        if expired { slot.notify.notify_waiters(); }
        !expired
    });
}

struct GrantDelivery { desktop: Arc<Mutex<DesktopState>>, ticket: u64, delivered: bool }
impl Drop for GrantDelivery {
    fn drop(&mut self) {
        if let Ok(mut state) = self.desktop.lock() {
            if let Some(slot) = state.tickets.get_mut(&self.ticket) {
                slot.deliveries -= 1;
                slot.delivered |= self.delivered;
                slot.notify.notify_waiters();
            }
        }
    }
}

fn control_device(shared: &Shared, device: &str) -> bool {
    shared.lock().ok().is_some_and(|guard| guard.0.get_node(device).is_ok_and(|node| {
        node.role == storage::Role::Control && node.status != NodeStatus::Revoked
    }))
}

/// The approver of a still valid standing permission, rechecked live.
fn standing_approver(shared: &Shared, state: &DesktopState, device: &str, node: &str) -> Option<String> {
    let approver = state.permissions.valid(device, node, std::time::Instant::now(), std::time::SystemTime::now())?;
    let guard = shared.lock().ok()?;
    let asker = guard.0.get_node(device).ok()?;
    if asker.role != storage::Role::Control || asker.status == NodeStatus::Revoked { return None; }
    if state.trusted_askers.contains(device)
        && !crate::services::approvals::may_approve(&guard.0, device) { return None; }
    if approver != "operator" && !approver.strip_prefix("control:").is_some_and(|id| {
        crate::services::approvals::may_approve(&guard.0, id)
    }) { return None; }
    Some(approver.to_owned())
}

fn accept_standing(shared: &Shared, state: &mut DesktopState, request_id: u64)
    -> Option<tokio::sync::oneshot::Receiver<crate::services::desktop::Event>>
{
    use crate::services::desktop::Event;
    let (device, node, _) = state.askers.get(&request_id)?;
    let approver = standing_approver(shared, state, device, node)?;
    let node = node.clone();
    let event = state.sessions.answer(request_id, true, std::time::Instant::now()).ok()?;
    let Event::Accepted { session_id, .. } = &event else { return None; };
    state.opening.insert(*session_id, (request_id, None));
    state.askers.remove(&request_id);
    let (tx, rx) = tokio::sync::oneshot::channel();
    let _ = tx.send(event);
    desktop_changed(shared, state);
    let audit = serde_json::json!({"actor":"core"});
    if let Err(error) = audit_desktop(shared, &audit, "permission", Some(&node),
        serde_json::json!({"request_id":request_id,"approver":approver,"standing":true})) {
        eprintln!("desktop permission audit: {error}");
    }
    Some(rx)
}

fn start_promotions(shared: &Shared, desktop: &Arc<Mutex<DesktopState>>, state: &mut DesktopState) {
    use crate::services::desktop::Event;
    loop {
        let events = state.sessions.take_promotions();
        if events.is_empty() { break; }
        for event in events {
        let Event::Requested { node, request_id, controller_label, actor_kind } = event else { continue };
        let asked = state.tickets.get(&request_id).and_then(|slot| slot.asked.clone());
        let origin = state.tickets.get(&request_id).and_then(|slot| slot.origin.clone());
        let standing = accept_standing(shared, state, request_id);
        let attention = if standing.is_none() { match desktop_attention_create(
            shared, request_id, &node, &controller_label, asked.as_deref(),
        ) {
            Ok(id) => id,
            Err(error) => {
                eprintln!("desktop promotion attention: {error}");
                set_ticket(state, request_id, TicketState::Failed { code: "internal".into(), message: "desktop attention unavailable".into() });
                let _ = state.sessions.answer(request_id, false, std::time::Instant::now());
                continue;
            }
        }} else { 0 };
        let (reader, writer) = match tokio::net::UnixStream::pair() {
            Ok(pair) => pair,
            Err(error) => {
                eprintln!("desktop promotion socket: {error}");
                if attention != 0 { state.attention.insert(request_id, attention); }
                if let Some(mut receiver) = standing {
                    if let Ok(Event::Accepted { session_id, token, .. }) = receiver.try_recv() {
                        state.opening.remove(&session_id);
                        let _ = state.sessions.close(&node, Some(&token), std::time::Instant::now());
                    }
                }
                desktop_attention_resolve(shared, state, request_id);
                set_ticket(state, request_id, TicketState::Failed { code: "internal".into(), message: "desktop state unavailable".into() });
                let _ = state.sessions.answer(request_id, false, std::time::Instant::now());
                desktop_changed(shared, state);
                continue;
            }
        };
        if attention != 0 { state.attention.insert(request_id, attention); }
        let audit = serde_json::json!({"actor":actor_kind});
        if let Err(error) = audit_desktop(shared, &audit, "promote", Some(&node), serde_json::json!({"ticket":request_id})) { eprintln!("desktop promote audit: {error}"); }
        let rx = if let Some(rx) = standing { rx } else {
            let (tx, rx) = tokio::sync::oneshot::channel();
            state.waiters.insert(request_id, tx);
            broadcast_desktop(shared, Message::ControlDesktopRequest(nova_proto::ControlDesktopRequest { request_id, node: node.clone(), controller: controller_label.clone() }));
            rx
        };
        set_ticket(state, request_id, TicketState::Pending);
        desktop_changed(shared, state);
        let limit = state.sessions.pending_limit();
        let grant_timeout = state.grant_timeout;
        let Some(mut shutdown) = state.shutdown.clone() else { eprintln!("desktop promotion missing shutdown"); continue; };
        let shared = shared.clone(); let desktop = desktop.clone();
        tokio::spawn(async move {
            use tokio::io::AsyncBufReadExt;
            let (_, mut writer) = writer.into_split();
            let request = serde_json::json!({
                "node":node,"controller":controller_label,"actor":actor_kind,"_core_origin":origin
            });
            desktop_open_pending(request, &shared, &desktop, &mut writer, &mut shutdown, request_id, rx, limit).await;
            drop(writer);
            let mut line = String::new();
            let _ = tokio::io::BufReader::new(reader).read_line(&mut line).await;
            let result: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
            let value = if let Some(token) = result["token"].as_str() { TicketState::Granted(token.into()) } else {
                let code = result["error"]["code"].as_str().unwrap_or("internal");
                let message = result["error"]["message"].as_str().unwrap_or("desktop request interrupted");
                match code {
                    "denied" => TicketState::Denied,
                    "timed_out" => TicketState::TimedOut,
                    "stopped" => TicketState::Cancelled,
                    _ => TicketState::Failed { code: code.into(), message: message.into() },
                }
            };
            let granted = if let TicketState::Granted(token) = &value { Some(token.clone()) } else { None };
            if let Ok(mut state) = desktop.lock() {
                let session_id = granted.as_ref().and_then(|_| state.sessions.list().1.into_iter().find_map(|(name, id)| (name == node).then_some(id)));
                if let Some(slot) = state.tickets.get_mut(&request_id) { slot.grant_session = session_id; }
                set_ticket(&mut state, request_id, value);
            }
            if let Some(token) = granted {
                tokio::select! {
                    _ = shutdown.changed() => return,
                    _ = tokio::time::sleep(grant_timeout) => {}
                }
                let session_id = loop {
                    let (session_id, waiting) = if let Ok(mut state) = desktop.lock() {
                        match state.tickets.get(&request_id) {
                            Some(slot) if matches!(&slot.state, TicketState::Granted(current) if current == &token) && !slot.delivered && slot.deliveries > 0 => {
                                let mut notified = Box::pin(slot.notify.clone().notified_owned()); notified.as_mut().enable();
                                (None, Some(notified))
                            }
                            Some(slot) if matches!(&slot.state, TicketState::Granted(current) if current == &token) && !slot.delivered => {
                                state.tickets.remove(&request_id);
                                let event = state.sessions.close(&node, Some(&token), std::time::Instant::now());
                                if event.is_ok() { desktop_changed(&shared, &state); start_promotions(&shared, &desktop, &mut state); }
                                (match event { Ok(Event::Closed { session_id, .. }) => Some(session_id), _ => None }, None)
                            }
                            _ => (None, None),
                        }
                    } else { (None, None) };
                    if let Some(waiting) = waiting { tokio::select! { _ = shutdown.changed() => return, _ = waiting => {} } } else { break session_id; }
                };
                if let Some(session_id) = session_id {
                    if let Err(error) = dispatch_desktop_close(&shared, &node, session_id, nova_proto::DesktopCloseReason::Done, "core", &mut shutdown).await { eprintln!("desktop uncollected close {node}: {error}"); }
                }
            }
        });
        }
    }
}

struct PendingDesktop {
    state: Arc<Mutex<DesktopState>>,
    shared: Shared,
    id: u64,
}
impl Drop for PendingDesktop {
    fn drop(&mut self) {
        if let Ok(mut state) = self.state.lock() {
            if state.waiters.remove(&self.id).is_some() {
                if state.sessions.answer(self.id, false, std::time::Instant::now()).is_ok() { desktop_changed(&self.shared, &state); }
            }
            desktop_attention_resolve(&self.shared, &mut state, self.id);
            state.askers.remove(&self.id);
            state.opening.retain(|_, (request_id, _)| *request_id != self.id);
            start_promotions(&self.shared, &self.state, &mut state);
        }
    }
}

struct RunningDesktopExec {
    state: Arc<Mutex<DesktopState>>,
    node: String,
    session: u64,
}
impl Drop for RunningDesktopExec {
    fn drop(&mut self) {
        if let Ok(mut state) = self.state.lock() {
            state.sessions.end_exec(&self.node, self.session, std::time::Instant::now());
        }
    }
}

struct AcceptedDesktop {
    state: Arc<Mutex<DesktopState>>,
    shared: Shared,
    node: String,
    token: Option<String>,
}
impl Drop for AcceptedDesktop {
    fn drop(&mut self) {
        if let Some(token) = self.token.take() {
            if let Ok(mut state) = self.state.lock() {
                if state.sessions.close(&self.node, Some(&token), std::time::Instant::now()).is_ok() { desktop_changed(&self.shared, &state); start_promotions(&self.shared, &self.state, &mut state); }
            }
        }
    }
}

fn audit_desktop(shared: &Shared, request: &Value, action: &str, node: Option<&str>, params: Value) -> storage::Result<()> {
    audit_desktop_outcome(shared, request, action, node, params, "ok")
}

fn audit_desktop_outcome(
    shared: &Shared, request: &Value, action: &str, node: Option<&str>,
    mut params: Value, outcome: &str,
) -> storage::Result<()> {
    if let Some(origin) = request["_core_origin"].as_str() {
        if let Some(params) = params.as_object_mut() {
            params.insert("origin".into(), origin.into());
        }
    }
    let guard = shared.lock().map_err(|_| storage::Error::InvalidState("serve lock poisoned".into()))?;
    guard.0.append_audit(&storage::NewAuditEntry { ts: now(), actor: request["actor"].as_str().unwrap_or("operator").into(), action: format!("desktop.{action}"), target_node: node.map(str::to_owned), params_json: params.to_string(), outcome: outcome.into() })?;
    Ok(())
}

fn summarize_desktop(value: &Value) -> Value {
    use sha2::{Digest, Sha256};
    match value {
        Value::String(text) => { let hash = format!("{:x}", Sha256::digest(text.as_bytes())); serde_json::json!({"sha256": &hash[..16], "chars":text.chars().count()}) }
        Value::Array(values) => Value::Array(values.iter().map(summarize_desktop).collect()),
        Value::Object(values) => Value::Object(values.iter().filter(|(key, _)| key.as_str() != "token").map(|(key, value)| (key.clone(), summarize_desktop(value))).collect()),
        _ => value.clone(),
    }
}

pub(crate) fn desktop_dequeue(request: &Value, shared: &Shared, desktop: &Arc<Mutex<DesktopState>>) -> Value {
    let id = request.get("id").cloned().unwrap_or(Value::Null);
    let failure = |code: &str, message: &str| serde_json::json!({"id":id,"ok":false,"error":{"code":code,"message":message}});
    let Some(queue_id) = request["queue_id"].as_u64() else { return failure("invalid", "missing queue_id"); };
    let Ok(mut state) = desktop.lock() else { return failure("internal", "desktop state unavailable"); };
    match state.sessions.dequeue(queue_id) {
        Ok(crate::services::desktop::Event::Cancelled { node, request_id }) => {
            set_ticket(&mut state, request_id, TicketState::Cancelled);
            desktop_changed(shared, &state);
            if let Err(error) = audit_desktop(shared, request, "dequeue", Some(&node), serde_json::json!({"queue_id":queue_id})) { eprintln!("desktop dequeue audit: {error}"); }
            serde_json::json!({"id":id,"ok":true})
        }
        _ => failure("no_request", "request not found"),
    }
}

fn still_trusted(shared: &Shared, actor: &str) -> bool {
    shared.lock().ok().is_some_and(|guard| crate::services::approvals::origin_still_trusted(
        &guard.0, &crate::services::turn_origin::TurnOrigin::new(actor, true),
    ))
}
pub(crate) fn desktop_answer(request: &Value, shared: &Shared, desktop: &Arc<Mutex<DesktopState>>) -> Value {
    use crate::services::desktop::{Error, Event};
    use std::time::Instant;
    let id = request.get("id").cloned().unwrap_or(Value::Null);
    let failure = |code: &str, message: &str| serde_json::json!({"id":id,"ok":false,"error":{"code":code,"message":message}});
    let actor = request["actor"].as_str().unwrap_or("operator");
    if let Some(control_id) = actor.strip_prefix("control:") {
        let guard = match shared.lock() { Ok(guard) => guard, Err(_) => return failure("internal", "store unavailable") };
        if let Err(error) = crate::services::approvals::refuse_unless_approver(&guard.0, control_id) { return failure(&error.code, &error.message); }
    } else if actor != "operator" {
        return failure("forbidden", "Apruébalo en el móvil o en el PC");
    }
    let response = if let (Some(request_id), Some(accept)) = (request["request_id"].as_u64(), request["accept"].as_bool()) {
        match desktop.lock() {
            Ok(mut state) => {
                let withdrawn = accept && state.sessions.opener(request_id)
                    .is_some_and(|actor| !still_trusted(shared, actor));
                let result = match state.sessions.answer(request_id, accept && !withdrawn, Instant::now()) {
                Ok(event) => {
                    desktop_attention_resolve(shared, &mut state, request_id);
                    desktop_changed(shared, &state);
                    let accepted = matches!(event, Event::Accepted { .. });
                    if !accepted { state.askers.remove(&request_id); }
                    if matches!(event, Event::TimedOut { .. }) {
                        if let Some(waiter) = state.waiters.remove(&request_id) { let _ = waiter.send(event); }
                        failure("timed_out", "desktop request timed out")
                    } else if let Some(waiter) = state.waiters.remove(&request_id) {
                        if let Event::Accepted { session_id, .. } = &event { state.opening.insert(*session_id, (request_id, None)); }
                        match waiter.send(event) {
                            Ok(()) => {
                                if accepted {
                                    if let Some((device, node, trusted)) = state.askers.remove(&request_id) {
                                        if trusted { state.trusted_askers.insert(device.clone()); }
                                        state.permissions.grant(&device, &node, actor, Instant::now(), std::time::SystemTime::now());
                                    }
                                }
                                serde_json::json!({"id":id,"ok":true})
                            },
                            Err(Event::Accepted { node, token, session_id, .. }) => { state.opening.remove(&session_id); let _ = state.sessions.close(&node, Some(&token), Instant::now()); desktop_changed(shared, &state); failure("no_request", "requester disconnected") },
                            Err(_) => failure("no_request", "requester disconnected"),
                        }
                    } else { failure("no_request", "request not found") }
                }
                Err(Error::NoRequest) => failure("no_request", "request not found"),
                Err(_) => failure("internal", "answer failed"),
                };
                if withdrawn { failure("no_request", "request not found") } else { result }
            },
            Err(_) => failure("internal", "desktop state unavailable"),
        }
    } else { failure("invalid", "missing request_id or accept") };
    if let Ok(mut state) = desktop.lock() { start_promotions(shared, desktop, &mut state); }
    let outcome = if response["ok"] == true { Some("ok") } else if response["error"]["code"] == "timed_out" { Some("timed_out") } else { None };
    if let Some(outcome) = outcome {
        if let Err(error) = audit_desktop_outcome(shared, request, "answer", None, serde_json::json!({"request_id":request["request_id"],"accept":request["accept"]}), outcome) { eprintln!("desktop answer audit: {error}"); }
    }
    response
}

pub(crate) fn desktop_attention_answer(shared: &Shared, desktop: &Arc<Mutex<DesktopState>>, actor: &crate::services::Actor, id: i64, value: &str) -> Option<Result<(), crate::services::ServiceError>> {
    use crate::services::ServiceError;
    let invalid = |message: &str| ServiceError { code: "invalid".into(), message: message.into() };
    let item = match shared.lock() {
        Ok(guard) => match guard.0.get_attention(id) { Ok(item) => item, Err(_) => return None },
        Err(_) => return Some(Err(ServiceError { code: "internal".into(), message: "store unavailable".into() })),
    };
    let legacy = item.cwd.is_empty() && item.title == "Control remoto solicitado" && item.question_id.is_none();
    if item.kind != "needs_you" || !(item.cwd == crate::services::attention::DESKTOP_REQUEST_MARKER || legacy) { return None; }
    let request_id = match item.session.strip_prefix("nova.desktop:").and_then(|id| id.parse::<u64>().ok()) { Some(id) => id, None => return Some(Err(invalid("Esta solicitud ya no está pendiente"))) };
    if item.resolved_at.is_some() { return Some(Err(invalid("Esta solicitud ya no está pendiente"))); }
    let accept = match value.trim().to_lowercase().as_str() {
        "sí" | "si" | "permitir" | "acepto" | "hazlo" | "ok" | "yes" | "y" | "allow" | "accept" => true,
        "no" | "rechazar" | "deniego" | "n" | "deny" | "reject" => false,
        _ => return Some(Err(invalid("Responde Permitir o Rechazar"))),
    };
    let result = desktop_answer(&serde_json::json!({"actor":actor.as_audit(),"request_id":request_id,"accept":accept}), shared, desktop);
    Some(if result["ok"] == true { Ok(()) } else {
        match result["error"]["code"].as_str() {
            Some("no_request" | "timed_out") => Err(invalid("Esta solicitud ya no está pendiente")),
            _ => Err(ServiceError { code: result["error"]["code"].as_str().unwrap_or("internal").into(), message: result["error"]["message"].as_str().unwrap_or("desktop answer failed").into() }),
        }
    })
}

pub(super) async fn desktop_request(
    mut request: Value,
    origin: Option<&crate::services::turn_origin::TurnOrigin>,
    shared: &Shared,
    desktop: &Arc<Mutex<DesktopState>>,
    writer: &mut tokio::net::unix::OwnedWriteHalf,
    shutdown: &mut watch::Receiver<bool>,
    running_turn: &(dyn Fn() -> Option<u64> + Send + Sync),
) {
    use crate::services::desktop::{Error, Event};
    use std::time::Instant;
    let untrusted = origin.filter(|origin| !origin.trusted);
    let owner = untrusted.map(|origin| origin.turn);
    let asked = untrusted.map(|origin| crate::services::turn_origin::asked_line(shared, origin));
    if let Some(object) = request.as_object_mut() {
        object.remove("_core_origin");
        if let Some(origin) = untrusted {
            object.insert("_core_origin".into(), origin.actor_id.clone().into());
        }
    }
    let id = request.get("id").cloned().unwrap_or(Value::Null);
    let failure = |code: &str, message: &str| serde_json::json!({"id":id,"ok":false,"error":{"code":code,"message":message}});
    let action = request["action"].as_str().unwrap_or("");
    if action == "list" {
        let response = match desktop.lock() {
            Ok(state) => {
                let (pending, sessions) = state.sessions.list();
                let queue = state.sessions.queue().into_iter().map(|(entry, position)| serde_json::json!({"node":entry.node,"controller":entry.controller,"position":position})).collect::<Vec<_>>();
                serde_json::json!({"id":id,"ok":true,"pending":pending.into_iter().map(|(node, request_id)| serde_json::json!({"node":node,"request_id":request_id})).collect::<Vec<_>>(),"sessions":sessions.into_iter().map(|(node, session_id)| serde_json::json!({"node":node,"session_id":session_id})).collect::<Vec<_>>(),"queue":queue})
            }
            Err(_) => failure("internal", "desktop state unavailable"),
        };
        let _ = write_json(writer, &response).await;
        return;
    }
    if action == "dequeue" {
        let response = match request["ticket"].as_str() {
            None => failure("invalid", "missing ticket"),
            Some(ticket) => match desktop.lock() {
                Ok(mut state) => match state.tickets.iter().find_map(|(id, slot)| (slot.secret == ticket).then_some(*id)).ok_or(()).and_then(|id| state.sessions.dequeue(id).map_err(|_| ())) {
                    Ok(Event::Cancelled { node, request_id }) => {
                        set_ticket(&mut state, request_id, TicketState::Cancelled);
                        desktop_changed(shared, &state);
                        if let Err(error) = audit_desktop(shared, &request, "dequeue", Some(&node), serde_json::json!({})) { eprintln!("desktop dequeue audit: {error}"); }
                        serde_json::json!({"id":id,"ok":true})
                    }
                    _ => failure("no_request", "request not found"),
                },
                Err(_) => failure("internal", "desktop state unavailable"),
            },
        };
        let _ = write_json(writer, &response).await;
        return;
    }
    if action == "wait" {
        let Some(secret) = request["ticket"].as_str() else { let _ = write_json(writer, &failure("invalid", "missing ticket")).await; return; };
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(110);
        loop {
            let mut delivery = None;
            let (response, notify) = match desktop.lock() {
                Ok(mut state) => { prune_terminal(&mut state); match state.tickets.iter().find_map(|(id, slot)| (slot.secret == secret).then_some(*id)) {
                    None => (Some(failure("no_request", "request not found")), None),
                    Some(ticket) if owner.is_some()
                        && state.tickets[&ticket].owner_turn != owner => {
                        (Some(failure("forbidden", crate::services::turn_origin::REFUSAL)), None)
                    }
                    Some(ticket) => {
                        let slot = &state.tickets[&ticket];
                        let response = match &slot.state {
                            TicketState::Queued | TicketState::Pending if tokio::time::Instant::now() < deadline => None,
                            TicketState::Queued | TicketState::Pending => Some(serde_json::json!({"id":id,"ok":true,"queued":true,"position":state.sessions.queue().iter().find_map(|(entry, pos)| (entry.ticket == ticket).then_some(*pos)).unwrap_or(1)})),
                            TicketState::Granted(token) => Some(serde_json::json!({"id":id,"ok":true,"token":token})),
                            TicketState::Denied => Some(failure("denied", "desktop request denied")),
                            TicketState::Cancelled => Some(failure("cancelled", "desktop request cancelled")),
                            TicketState::TimedOut => Some(failure("timed_out", "desktop request timed out")),
                            TicketState::Failed { code, message } => Some(failure(code, message)),
                        };
                        let granted = matches!(slot.state, TicketState::Granted(_));
                        let mut notified = Box::pin(slot.notify.clone().notified_owned()); notified.as_mut().enable();
                        if granted { state.tickets.get_mut(&ticket).unwrap().deliveries += 1; delivery = Some(GrantDelivery { desktop: desktop.clone(), ticket, delivered: false }); }
                        (response, Some(notified))
                    }
                } },
                Err(_) => (Some(failure("internal", "desktop state unavailable")), None),
            };
            if let Some(response) = response {
                if response["error"]["code"] == "forbidden" {
                    if let Err(error) = audit_desktop_outcome(
                        shared, &request, "wait", None, serde_json::json!({}), "denied",
                    ) {
                        eprintln!("desktop wait refusal audit: {error}");
                    }
                }
                let written = write_json(writer, &response).await.is_ok();
                if let Some(delivery) = delivery.as_mut() { delivery.delivered = written; }
                return;
            }
            if let Some(notify) = notify { tokio::select! { _ = shutdown.changed() => return, _ = tokio::time::sleep_until(deadline) => {}, _ = notify => {} } }
        }
    }
    if action == "answer" {
        let response = if request["actor"] == "mcp" {
            failure("forbidden", "automated requesters cannot answer desktop requests")
        } else {
            desktop_answer(&request, shared, desktop)
        };
        let _ = write_json(writer, &response).await;
        return;
    }
    if owner.is_some() && matches!(action, "act" | "close") {
        let allowed = desktop.lock().ok().is_some_and(|state| {
            request["node"].as_str().is_some_and(|node| state.sessions.owned_by(node, owner))
        });
        if !allowed {
            if let Err(error) = audit_desktop_outcome(
                shared, &request, action, request["node"].as_str(), serde_json::json!({}), "denied",
            ) {
                eprintln!("desktop {action} refusal audit: {error}");
            }
            let response = failure("forbidden", crate::services::turn_origin::REFUSAL);
            let _ = write_json(writer, &response).await;
            return;
        }
    }
    if action == "act" {
        desktop_act(&request, shared, desktop, writer, shutdown).await;
        return;
    }
    if matches!(action, "close" | "stop") {
        desktop_close(&request, shared, desktop, writer, shutdown).await;
        return;
    }
    let Some(node) = request["node"].as_str().filter(|n| !n.is_empty()).filter(|_| action == "open") else {
        let _ = write_json(writer, &failure("unsupported", "desktop control unavailable")).await;
        return;
    };
    let check = match shared.lock() {
        Ok(guard) => match guard.0.get_node(node) {
            Err(storage::Error::NotFound { .. }) => Some(failure("not_found", &format!("node not found: {node}"))),
            Err(_) => Some(failure("internal", "store unavailable")),
            Ok(target) if target.status != NodeStatus::Online => Some(failure("offline", "node is offline")),
            Ok(target) => {
                if let Some(session) = guard.1.get(node).filter(|session| !session.sender.is_closed()) {
                    if session.screen.is_none() { Some(failure("no_screen", "node has no screen")) } else { None }
                } else if target.parent_id.as_deref().and_then(|parent| guard.1.get(parent)).is_some_and(|session| !session.sender.is_closed()) {
                    Some(failure("no_screen", "node has no screen"))
                } else {
                    Some(failure("offline", "node is offline"))
                }
            }
        },
        Err(_) => Some(failure("internal", "store unavailable")),
    };
    if let Some(response) = check { let _ = write_json(writer, &response).await; return; }
    let pending = match desktop.lock() {
        Ok(_state) if owner.is_some() && running_turn() != owner => {
            Err(failure("forbidden", crate::services::turn_origin::REFUSAL))
        }
        Ok(mut state) => match state.sessions.request_or_queue_owned(
            node, request["controller"].as_str().unwrap_or("operator"),
            request["actor"].as_str().unwrap_or("operator"), owner, Instant::now(),
        ).map(|result| {
            if let Some(origin) = origin.filter(|origin| origin.trusted) {
                state.sessions.set_opener(result.0, &origin.actor_id);
            }
            if let Some(origin) = origin.filter(|origin| control_device(shared, &origin.actor_id)) {
                state.askers.insert(result.0, (origin.actor_id.clone(), node.into(), origin.trusted));
            }
            result
        }) {
            Ok((ticket, Event::Queued { position, .. })) => {
                let mut bytes = [0u8; 16];
                if getrandom::fill(&mut bytes).is_err() { let _ = state.sessions.dequeue(ticket); Err(failure("internal", "ticket generation failed")) } else {
                let secret: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
                if state.tickets.values().any(|slot| slot.secret == secret) { let _ = state.sessions.dequeue(ticket); Err(failure("internal", "ticket generation failed")) } else {
                state.tickets.insert(ticket, Slot {
                    secret: secret.clone(),
                    node: node.into(),
                    state: TicketState::Queued,
                    notify: Arc::new(tokio::sync::Notify::new()),
                    delivered: false,
                    deliveries: 0,
                    terminal_at: None,
                    grant_session: None,
                    owner_turn: owner,
                    asked: asked.clone(),
                    origin: untrusted.map(|origin| origin.actor_id.clone()),
                });
                desktop_changed(shared, &state);
                if let Err(error) = audit_desktop(shared, &request, "enqueue", Some(node), serde_json::json!({"ticket":ticket,"position":position})) { eprintln!("desktop enqueue audit: {error}"); }
                Err(serde_json::json!({"id":id,"ok":true,"queued":true,"ticket":secret,"position":position}))
                }}
            },
            Ok((request_id, event)) => {
                let Event::Requested { node, controller_label, .. } = event else { unreachable!() };
                if let Some(rx) = accept_standing(shared, &mut state, request_id) {
                    Ok((request_id, rx, state.sessions.pending_limit()))
                } else { match desktop_attention_create(
                    shared, request_id, &node, &controller_label, asked.as_deref(),
                ) {
                    Ok(id) => {
                        state.attention.insert(request_id, id);
                        broadcast_desktop(shared, Message::ControlDesktopRequest(nova_proto::ControlDesktopRequest { request_id, node, controller: controller_label }));
                        desktop_changed(shared, &state);
                        let (tx, rx) = tokio::sync::oneshot::channel();
                        state.waiters.insert(request_id, tx);
                        Ok((request_id, rx, state.sessions.pending_limit()))
                    }
                    Err(error) => { eprintln!("desktop attention create: {error}"); let _ = state.sessions.answer(request_id, false, Instant::now()); state.askers.remove(&request_id); Err(failure("internal", "desktop attention unavailable")) }
                }}
            }
            Err(Error::Busy) => Err(failure("busy", "desktop session already exists")),
            Err(_) => Err(failure("internal", "desktop request failed")),
        },
        Err(_) => Err(failure("internal", "desktop state unavailable")),
    };
    let (request_id, rx, pending_limit) = match pending { Ok(pending) => pending, Err(response) => { let _ = write_json(writer, &response).await; return; } };
    desktop_open_pending(request, shared, desktop, writer, shutdown, request_id, rx, pending_limit).await;
}

async fn desktop_open_pending(request: Value, shared: &Shared, desktop: &Arc<Mutex<DesktopState>>, writer: &mut tokio::net::unix::OwnedWriteHalf, shutdown: &mut watch::Receiver<bool>, request_id: u64, rx: tokio::sync::oneshot::Receiver<crate::services::desktop::Event>, pending_limit: std::time::Duration) {
    use crate::services::desktop::Event;
    use std::time::{Duration, Instant};
    let id = request.get("id").cloned().unwrap_or(Value::Null);
    let failure = |code: &str, message: &str| serde_json::json!({"id":id,"ok":false,"error":{"code":code,"message":message}});
    let node = request["node"].as_str().expect("pending desktop node");
    let _pending = PendingDesktop { state: desktop.clone(), shared: shared.clone(), id: request_id };
    if let Err(error) = audit_desktop(shared, &request, "request", Some(node), serde_json::json!({"request_id":request_id,"controller":summarize_desktop(&request["controller"])})) {
        eprintln!("desktop request audit: {error}");
        let _ = write_json(writer, &failure("internal", "desktop audit unavailable")).await;
        return;
    }
    let event = tokio::select! {
        _ = shutdown.changed() => return,
        result = tokio::time::timeout(pending_limit, rx) => result,
    };
    if matches!(&event, Err(_) | Ok(Err(_))) {
        if let Ok(mut state) = desktop.lock() { desktop_attention_resolve(shared, &mut state, request_id); }
    }
    let response = match event {
        Ok(Ok(Event::Accepted { token, session_id, .. })) => {
            let mut accepted = AcceptedDesktop { state: desktop.clone(), shared: shared.clone(), node: node.into(), token: Some(token) };
            if let Err(error) = audit_desktop(shared, &request, "open", Some(node), serde_json::json!({"session_id":session_id})) {
                eprintln!("desktop open audit: {error}");
                let _ = write_json(writer, &failure("internal", "desktop audit unavailable")).await;
                return;
            }
            let mut random = [0u8; 16];
            if getrandom::fill(&mut random).is_err() {
                failure("internal", "task id generation failed")
            } else {
                let task_id: String = random.iter().map(|b| format!("{b:02x}")).collect();
                let session = session_id.to_string();
                let controller: String = request["controller"].as_str().unwrap_or("operator").chars().take(200).collect();
                let envelope = Envelope::new(task_id.clone(), node.to_owned(), None, Message::DesktopOpen(nova_proto::DesktopOpen { session: session.clone(), controller, purple_border: true }));
                let dispatched = tokio::select! {
                    _ = shutdown.changed() => return,
                    result = dispatch(shared, DispatchRequest { task_id, node_id: node.into(), kind: "desktop.open".into(), request_json: serde_json::to_string(&envelope).expect("serialize envelope"), queue_ttl_secs: None }, envelope, request["actor"].as_str().unwrap_or("operator")) => result,
                };
                match dispatched {
                    Ok(result) => match (result.outcome, result.subscriber) {
                        (Dispatch::Rejected { code, message }, _) => serde_json::json!({"id":id,"ok":false,"error":{"code":code,"message":message}}),
                        (Dispatch::Deliver(_), Some(mut subscriber)) => {
                            let ack_timeout = desktop.lock().map(|state| state.ack_timeout).unwrap_or(Duration::from_secs(30));
                            let received = tokio::select! {
                                _ = shutdown.changed() => None,
                                result = tokio::time::timeout(ack_timeout, subscriber.recv()) => Some(result),
                            };
                            if received.is_none() || matches!(received, Some(Err(_))) {
                                // Shutdown must not cancel the best-effort close before it is dispatched.
                                let (_close_tx, mut close_shutdown) = watch::channel(false);
                                let close = dispatch_desktop_close(shared, node, session_id, nova_proto::DesktopCloseReason::Done, request["actor"].as_str().unwrap_or("operator"), &mut close_shutdown);
                                if !matches!(tokio::time::timeout(Duration::from_secs(2), close).await, Ok(Ok(()))) {
                                    eprintln!("desktop open cleanup close {node} failed or timed out");
                                }
                                if received.is_none() { return; }
                            }
                            match received.expect("shutdown handled above") {
                                Ok(Some(envelope)) => match envelope.message {
                                    Message::DesktopResult(result) if result.session == session && result.ok => {
                                        let stopped = desktop.lock().map_err(|_| ()).map(|mut state| {
                                            let reason = state.opening.remove(&session_id).and_then(|(_, reason)| reason);
                                            if state.sessions.is_active(node, session_id, Instant::now()) { None } else { Some(reason.unwrap_or(nova_proto::DesktopCloseReason::Expired)) }
                                        });
                                        match stopped {
                                            Ok(Some(reason)) => {
                                                accepted.token.take();
                                                let shared = shared.clone();
                                                let node = node.to_owned();
                                                let actor = request["actor"].as_str().unwrap_or("operator").to_owned();
                                                let mut shutdown = shutdown.clone();
                                                tokio::spawn(async move {
                                                    if let Err(error) = dispatch_desktop_close(&shared, &node, session_id, reason, &actor, &mut shutdown).await { eprintln!("desktop stopped open close {node}: {error}"); }
                                                });
                                                let _ = write_json(writer, &failure("stopped", "desktop session stopped")).await;
                                                return;
                                            }
                                            Err(_) => {
                                                let _ = write_json(writer, &failure("internal", "desktop state unavailable")).await;
                                                return;
                                            }
                                            Ok(None) => {}
                                        }
                                        if let Ok(state) = desktop.lock() { desktop_changed(shared, &state); }
                                        let response = serde_json::json!({"id":id,"ok":true,"token":accepted.token.as_deref().unwrap()});
                                        if write_json(writer, &response).await.is_ok() {
                                            accepted.token.take();
                                        } else {
                                            if let Some(token) = accepted.token.take() {
                                                if let Ok(mut state) = desktop.lock() { let _ = state.sessions.close(node, Some(&token), Instant::now()); desktop_changed(shared, &state); start_promotions(shared, desktop, &mut state); }
                                            }
                                            let _ = dispatch_desktop_close(shared, node, session_id, nova_proto::DesktopCloseReason::Done, request["actor"].as_str().unwrap_or("operator"), shutdown).await;
                                        }
                                        return;
                                    },
                                    Message::Error(error) => serde_json::json!({"id":id,"ok":false,"error":{"code":error.code,"message":error.message}}),
                                    _ => failure("internal", "invalid desktop open result"),
                                },
                                Err(_) => failure("timeout", "desktop open timed out"),
                                _ => failure("internal", "desktop subscriber closed"),
                            }
                        }
                        _ => failure("offline", "node is offline"),
                    },
                    Err(_) => failure("internal", "desktop dispatch failed"),
                }
            }
        },
        Ok(Ok(Event::Denied { .. })) => failure("denied", "desktop request denied"),
        Ok(Ok(Event::Cancelled { .. })) => failure("cancelled", "desktop request cancelled"),
        Ok(Ok(Event::TimedOut { .. })) | Err(_) => failure("timed_out", "desktop request timed out"),
        _ => failure("internal", "desktop request interrupted"),
    };
    let _ = write_json(writer, &response).await;
}

fn process_desktop_events(
    shared: &Shared,
    desktop: &Arc<Mutex<DesktopState>>,
    state: &mut DesktopState,
    events: Vec<crate::services::desktop::Event>,
    reason: nova_proto::DesktopCloseReason,
) -> Vec<(crate::services::desktop::Event, bool)> {
    use crate::services::desktop::Event;
    for event in &events {
        match event {
            Event::Closed { session_id, .. } => {
                if let Some((_, pending_reason)) = state.opening.get_mut(session_id) {
                    *pending_reason = Some(reason);
                }
                for slot in state.tickets.values_mut() {
                    if slot.grant_session == Some(*session_id) {
                        slot.state = TicketState::Cancelled;
                        slot.terminal_at.get_or_insert_with(std::time::Instant::now);
                        slot.notify.notify_waiters();
                    }
                }
            }
            Event::Cancelled { node, request_id } => {
                state.askers.remove(request_id);
                desktop_attention_resolve(shared, state, *request_id);
                set_ticket(state, *request_id, TicketState::Cancelled);
                if let Some(waiter) = state.waiters.remove(request_id) {
                    let _ = waiter.send(Event::Cancelled {
                        node: node.clone(), request_id: *request_id,
                    });
                }
            }
            Event::TimedOut { node, request_id } => {
                state.askers.remove(request_id);
                desktop_attention_resolve(shared, state, *request_id);
                if let Some(waiter) = state.waiters.remove(request_id) {
                    let _ = waiter.send(Event::TimedOut {
                        node: node.clone(), request_id: *request_id,
                    });
                }
            }
            _ => {}
        }
    }
    if !events.is_empty() {
        desktop_changed(shared, state);
    }
    start_promotions(shared, desktop, state);
    events.into_iter().map(|event| {
        let opening = matches!(&event, Event::Closed { session_id, .. }
            if state.opening.contains_key(session_id));
        (event, opening)
    }).collect()
}

pub(crate) async fn desktop_expiry_worker(
    shared: Shared,
    desktop: Arc<Mutex<DesktopState>>,
    mut tick: watch::Receiver<std::time::Duration>,
    mut shutdown: watch::Receiver<bool>,
    running_turn: Arc<dyn Fn() -> Option<u64> + Send + Sync>,
) {
    use crate::services::desktop::Event;
    let mut ends = crate::brain::client::turn_ends();
    let mut ends_open = true;
    let mut jobs = tokio::task::JoinSet::new();
    let mut delay = *tick.borrow_and_update();
    let mut next_tick = tokio::time::Instant::now() + delay;
    loop {
        let ended_turn = tokio::select! {
            _ = shutdown.changed() => break,
            result = tick.changed() => {
                if result.is_err() { break; }
                delay = *tick.borrow_and_update();
                next_tick = tokio::time::Instant::now() + delay;
                continue;
            },
            _ = tokio::time::sleep_until(next_tick) => {
                next_tick = tokio::time::Instant::now() + delay;
                None
            },
            turn = ends.recv(), if ends_open => match turn {
                Ok(turn) => Some(Some(turn)),
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => Some(None),
                Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                    ends_open = false;
                    continue;
                }
            },
            Some(_) = jobs.join_next(), if !jobs.is_empty() => continue,
        };
        let events = match desktop.lock() {
            Ok(mut state) => {
                let now = std::time::Instant::now();
                let ended = match ended_turn {
                    Some(Some(turn)) => state.sessions.close_owned(turn, now),
                    _ => state.sessions.close_orphans(running_turn(), now),
                };
                let mut events: Vec<_> = process_desktop_events(
                    &shared, &desktop, &mut state, ended, nova_proto::DesktopCloseReason::Done,
                ).into_iter().map(|(event, opening)| (event, opening, Some("turn_ended"))).collect();
                let distrusted: std::collections::HashSet<_> = state.trusted_askers.iter()
                    .filter(|device| !still_trusted(&shared, device)).cloned().collect();
                state.trusted_askers.retain(|device| !distrusted.contains(device));
                state.permissions.revoke_where(|device, _, approver| {
                    distrusted.contains(device) || !control_device(&shared, device)
                        || approver.strip_prefix("control:")
                            .is_some_and(|id| !still_trusted(&shared, id))
                });
                let withdrawn = state.sessions.close_distrusted(|actor| still_trusted(&shared, actor), now);
                events.extend(process_desktop_events(
                    &shared, &desktop, &mut state, withdrawn, nova_proto::DesktopCloseReason::Done,
                ).into_iter().map(|(event, opening)| (event, opening, Some("trust_withdrawn"))));
                if ended_turn.is_none() {
                    prune_terminal(&mut state);
                    let sessions = &state.sessions;
                    let stale: Vec<_> = state.views.iter().filter_map(|(id, (node, _, _, _))| {
                        (!sessions.is_active(node, *id, now)).then_some(*id)
                    }).collect();
                    for id in stale { state.views.remove(&id); }
                    state.permissions.prune(now, std::time::SystemTime::now());
                    let stale: Vec<_> = state.askers.keys().copied()
                        .filter(|id| !state.sessions.ticket_owned_by(*id, None)).collect();
                    for id in stale { state.askers.remove(&id); }
                    let mut expired = state.sessions.expire_pending(now);
                    expired.extend(state.sessions.expire_idle(now));
                    events.extend(process_desktop_events(
                        &shared, &desktop, &mut state, expired,
                        nova_proto::DesktopCloseReason::Expired,
                    ).into_iter().map(|(event, opening)| (event, opening, None)));
                }
                events
            }
            Err(error) => { eprintln!("desktop expiry state: {error}"); continue; }
        };
        for (event, opening, audit_reason) in events {
            if let Event::Closed { node, session_id, .. } = event {
                let shared = shared.clone();
                let mut shutdown = shutdown.clone();
                jobs.spawn(async move {
                    let audit = serde_json::json!({"actor":"core"});
                    let reason = if audit_reason.is_some() {
                        nova_proto::DesktopCloseReason::Done
                    } else {
                        nova_proto::DesktopCloseReason::Expired
                    };
                    let (action, params) = if let Some(audit_reason) = audit_reason {
                        let params = serde_json::json!({
                            "session_id":session_id,"reason":audit_reason
                        });
                        ("close", params)
                    } else {
                        ("expire", serde_json::json!({"session_id":session_id}))
                    };
                    if let Err(error) = audit_desktop(&shared, &audit, action, Some(&node), params)
                    {
                        eprintln!("desktop {action} audit: {error}");
                    }
                    if !opening {
                        if let Err(error) = dispatch_desktop_close(&shared, &node, session_id,
                            reason, "core", &mut shutdown).await {
                            eprintln!("desktop {action} close {node}: {error}");
                        }
                    }
                });
            }
        }
    }
    while jobs.join_next().await.is_some() {}
}

async fn dispatch_desktop_close(shared: &Shared, node: &str, session_id: u64, reason: nova_proto::DesktopCloseReason, actor: &str, shutdown: &mut watch::Receiver<bool>) -> Result<(), &'static str> {
    let mut random = [0u8; 16];
    getrandom::fill(&mut random).map_err(|_| "internal")?;
    let task_id: String = random.iter().map(|b| format!("{b:02x}")).collect();
    let session = session_id.to_string();
    let envelope = Envelope::new(task_id.clone(), node.to_owned(), None, Message::DesktopClose(nova_proto::DesktopClose { session: session.clone(), reason }));
    let result = tokio::select! { _ = shutdown.changed() => return Err("shutdown"), result = dispatch(shared, DispatchRequest { task_id, node_id:node.into(), kind:"desktop.close".into(), request_json:serde_json::to_string(&envelope).expect("serialize envelope"), queue_ttl_secs:None }, envelope, actor) => result.map_err(|_| "internal")? };
    let mut subscriber = match (result.outcome, result.subscriber) { (Dispatch::Deliver(_), Some(rx)) => rx, _ => return Err("offline") };
    let received = tokio::select! { _ = shutdown.changed() => return Err("shutdown"), result = tokio::time::timeout(std::time::Duration::from_secs(30), subscriber.recv()) => result };
    match received { Ok(Some(envelope)) if matches!(envelope.message, Message::DesktopResult(ref result) if result.session == session && result.ok) => Ok(()), Err(_) => Err("timeout"), _ => Err("internal") }
}

pub(crate) fn node_connected(
    node: &str, screen: bool, shared: &Shared, desktop: &Arc<Mutex<DesktopState>>,
    state: &mut DesktopState,
) {
    node_disconnected(node, shared, state);
    if state.last_screens.insert(node.into(), screen) == Some(true) && !screen {
        state.permissions.revoke_node(node);
    }
    if screen {
        state.sessions.promote_connected(node, std::time::Instant::now());
        start_promotions(shared, desktop, state);
    }
}

pub(crate) fn node_disconnected(node: &str, shared: &Shared, state: &mut DesktopState) {
    use crate::services::desktop::Event;
    let event = state.sessions.close_disconnected(node);
    if let Some(Event::Closed { session_id, .. }) = &event {
        if let Some((_, reason)) = state.opening.get_mut(session_id) {
            *reason = Some(nova_proto::DesktopCloseReason::Done);
        }
        for slot in state.tickets.values_mut() {
            if slot.grant_session == Some(*session_id) {
                slot.state = TicketState::Cancelled;
                slot.terminal_at.get_or_insert_with(std::time::Instant::now);
                slot.notify.notify_waiters();
            }
        }
        desktop_changed(shared, state);
    }
    if let Some(Event::Closed { session_id, .. }) = event {
        let request = serde_json::json!({"actor":"core"});
        let params = serde_json::json!({"session_id":session_id,"reason":"disconnected"});
        if let Err(error) = audit_desktop(shared, &request, "close", Some(node), params) {
            eprintln!("desktop disconnect audit: {error}");
        }
    }
}

pub(crate) fn desktop_stop(request: &Value, shared: &Shared, desktop: &Arc<Mutex<DesktopState>>, shutdown: &watch::Receiver<bool>) -> Value {
    use crate::services::desktop::Event;
    let id = request.get("id").cloned().unwrap_or(Value::Null);
    let fail = |code: &str, message: &str| serde_json::json!({"id":id,"ok":false,"error":{"code":code,"message":message}});
    let node = request["node"].as_str().filter(|n| !n.is_empty());
    if request.get("node").is_some_and(|v| !v.is_null() && node.is_none()) { return fail("invalid", "invalid node"); }
    let events = match desktop.lock() {
        Ok(mut state) => {
            if let Some(node) = node { state.permissions.revoke_node(node); }
            else { state.permissions.revoke_where(|_, _, _| true); }
            let events = state.sessions.emergency_stop(node);
            for event in &events {
                if let Event::Closed { session_id, .. } = event {
                    if let Some((_, reason)) = state.opening.get_mut(session_id) { *reason = Some(nova_proto::DesktopCloseReason::EmergencyStop); }
                }
                if let Event::Cancelled { request_id, .. } = event {
                    state.askers.remove(request_id);
                    set_ticket(&mut state, *request_id, TicketState::Cancelled);
                }
                if let Event::Denied { request_id, node } = event {
                    state.askers.remove(request_id);
                    desktop_attention_resolve(shared, &mut state, *request_id);
                    if let Some(waiter) = state.waiters.remove(request_id) { let _ = waiter.send(Event::Denied { node: node.clone(), request_id: *request_id }); }
                }
            }
            if !events.is_empty() { desktop_changed(shared, &state); }
            start_promotions(shared, desktop, &mut state);
            events.into_iter().filter(|event| !matches!(event, Event::Closed { session_id, .. } if state.opening.contains_key(session_id))).collect::<Vec<_>>()
        }
        Err(_) => return fail("internal", "desktop state unavailable"),
    };
    for event in events {
        if let Event::Closed { node, session_id, .. } = event {
            let shared = shared.clone(); let mut shutdown = shutdown.clone();
            let actor = request["actor"].as_str().unwrap_or("operator").to_owned();
            tokio::spawn(async move {
                match tokio::time::timeout(std::time::Duration::from_secs(2), dispatch_desktop_close(&shared, &node, session_id, nova_proto::DesktopCloseReason::EmergencyStop, &actor, &mut shutdown)).await {
                    Ok(Ok(())) => {}, Ok(Err(error)) => eprintln!("desktop emergency close {node}: {error}"), Err(_) => eprintln!("desktop emergency close {node}: timeout"),
                }
            });
        }
    }
    if let Err(error) = audit_desktop(shared, request, "stop", node, serde_json::json!({})) { eprintln!("desktop stop audit: {error}"); }
    serde_json::json!({"id":id,"ok":true})
}

async fn desktop_close(request: &Value, shared: &Shared, desktop: &Arc<Mutex<DesktopState>>, writer: &mut tokio::net::unix::OwnedWriteHalf, shutdown: &mut watch::Receiver<bool>) {
    use crate::services::desktop::{Error, Event};
    let id = request.get("id").cloned().unwrap_or(Value::Null);
    let fail = |code: &str, message: &str| serde_json::json!({"id":id,"ok":false,"error":{"code":code,"message":message}});
    let action = request["action"].as_str().unwrap_or("");
    let node = request["node"].as_str().filter(|n| !n.is_empty());
    if action == "stop" { let response = desktop_stop(request, shared, desktop, shutdown); let _ = write_json(writer, &response).await; return; }
    if node.is_none() { let _ = write_json(writer, &fail("invalid", "missing node")).await; return; }
    let events = desktop.lock().map_err(|_| ()).map(|mut state| {
        let result = state.sessions.close(node.unwrap(), request["token"].as_str(), std::time::Instant::now()).map(|event| vec![event]);
        if result.is_ok() {
            if request["actor"].as_str() != Some("mcp") {
                state.permissions.revoke_node(node.unwrap());
            }
            desktop_changed(shared, &state);
            start_promotions(shared, desktop, &mut state);
        }
        result
    });
    let events = match events {
        Ok(Ok(events)) => events,
        Ok(Err(Error::Forbidden)) => { let _ = write_json(writer, &fail("forbidden", "invalid token")).await; return; }
        Ok(Err(Error::NoSession)) => { let _ = write_json(writer, &fail("no_session", "no active session")).await; return; }
        _ => { let _ = write_json(writer, &fail("internal", "desktop state unavailable")).await; return; }
    };
    let mut failure = None;
    for event in events {
        if let Event::Closed { node, session_id, reason } = event {
            let reason = match reason { crate::services::desktop::CloseReason::Done => nova_proto::DesktopCloseReason::Done, crate::services::desktop::CloseReason::EmergencyStop => nova_proto::DesktopCloseReason::EmergencyStop, crate::services::desktop::CloseReason::Expired => nova_proto::DesktopCloseReason::Expired };
            if let Err(code) = dispatch_desktop_close(shared, &node, session_id, reason, request["actor"].as_str().unwrap_or("operator"), shutdown).await { failure = Some(code); }
        }
    }
    let response = match failure { Some(code) => fail(code, "desktop close failed"), None => serde_json::json!({"id":id,"ok":true}) };
    if let Err(error) = audit_desktop(shared, request, action, node, serde_json::json!({})) { eprintln!("desktop {action} audit: {error}"); }
    let _ = write_json(writer, &response).await;
}

fn desktop_action_timeout(exec_timeout: Option<u64>) -> std::time::Duration {
    std::time::Duration::from_secs(exec_timeout.map_or(60, |seconds| seconds.saturating_add(5)))
}

fn desktop_map_point(point: (i32, i32), view: (u32, u32), screen: (u32, u32))
    -> Option<(i32, i32)>
{
    if point.0 < 0 || point.1 < 0 || point.0 as u32 >= view.0 || point.1 as u32 >= view.1 {
        return None;
    }
    let scale = |p: i32, from: u32, to: u32| {
        (((p as f64 + 0.5) * to as f64 / from as f64 - 0.5).round())
            .clamp(0.0, (to - 1).min(i32::MAX as u32) as f64) as i32
    };
    if screen.0 == 0 || screen.1 == 0 { return Some(point); }
    Some((scale(point.0, view.0, screen.0), scale(point.1, view.1, screen.1)))
}

#[test]
fn desktop_map_coordinates() {
    let view = (816, 341);
    let screen = (3440, 1440);
    assert_eq!(desktop_map_point((0, 0), view, screen), Some((2, 2)));
    assert_eq!(desktop_map_point((90, 83), view, screen), Some((381, 352)));
    assert_eq!(desktop_map_point((815, 340), view, screen), Some((3437, 1437)));
    assert_eq!(desktop_map_point((90, 83), view, view), Some((90, 83)));
    assert_eq!(desktop_map_point((i32::MIN, 0), view, screen), None);
    assert_eq!(desktop_map_point((i32::MAX, 0), view, screen), None);
    assert_eq!(desktop_map_point((0, 341), view, screen), None);
}

#[test]
fn desktop_exec_deadline_honors_resolved_timeout() {
    use std::time::Duration;
    assert_eq!(desktop_action_timeout(Some(120)), Duration::from_secs(125));
    assert_eq!(desktop_action_timeout(Some(3600)), Duration::from_secs(3605));
    assert_eq!(desktop_action_timeout(Some(60)), Duration::from_secs(65));
    assert_eq!(desktop_action_timeout(None), Duration::from_secs(60));
}

async fn desktop_act(request: &Value, shared: &Shared, desktop: &Arc<Mutex<DesktopState>>, writer: &mut tokio::net::unix::OwnedWriteHalf, shutdown: &mut watch::Receiver<bool>) {
    use crate::services::desktop::Error;
    use std::time::Instant;
    let id = request.get("id").cloned().unwrap_or(Value::Null);
    let fail = |code: &str, message: &str| serde_json::json!({"id":id,"ok":false,"error":{"code":code,"message":message}});
    let Some(node) = request["node"].as_str().filter(|node| !node.is_empty()) else { let _ = write_json(writer, &fail("invalid", "missing node")).await; return; };
    let kind = request["request"]["type"].as_str().unwrap_or("");
    let session = desktop.lock().map_err(|_| ()).map(|mut state| {
        let token = request["token"].as_str();
        let result = if kind == "desktop.exec" { state.sessions.authorize_exec(node, token, Instant::now()) } else { state.sessions.authorize(node, token, Instant::now()) };
        if result.is_ok() { state.tickets.retain(|_, slot| !matches!(&slot.state, TicketState::Granted(granted) if Some(granted.as_str()) == token)); }
        result
    });
    let session = match session {
        Ok(Ok(session)) => session.to_string(),
        Ok(Err(Error::Forbidden)) => { let _ = write_json(writer, &fail("forbidden", "invalid token")).await; return; }
        Ok(Err(Error::NoSession)) => { let _ = write_json(writer, &fail("no_session", "no active session")).await; return; }
        _ => { let _ = write_json(writer, &fail("internal", "authorization failed")).await; return; }
    };
    if !matches!(kind, "desktop.screenshot" | "desktop.pointer.move" | "desktop.pointer.click" | "desktop.pointer.scroll" | "desktop.key" | "desktop.type" | "desktop.launch" | "desktop.exec") {
        let _ = write_json(writer, &fail("invalid", "invalid desktop action")).await; return;
    }
    let Some(mut payload) = request["request"]["payload"].as_object().cloned() else { let _ = write_json(writer, &fail("invalid", "missing action payload")).await; return; };
    let mut real_point = None;
    if kind == "desktop.pointer.move" {
        let point = payload.get("x").and_then(Value::as_i64)
            .zip(payload.get("y").and_then(Value::as_i64))
            .and_then(|(x, y)| Some((i32::try_from(x).ok()?, i32::try_from(y).ok()?)));
        let view = desktop.lock().ok().and_then(|state| {
            session.parse::<u64>().ok().and_then(|id| state.views.get(&id).cloned())
        });
        if let (Some((x, y)), Some((_, width, height, display))) = (point, view) {
            let screen = shared.lock().ok().and_then(|guard| {
                guard.1.get(node).and_then(|entry| entry.screen.clone())
            });
            let size = screen.filter(|s| display == 0 && (s.width > width || s.height > height))
                .map(|s| (s.width, s.height)).unwrap_or((width, height));
            match desktop_map_point((x, y), (width, height), size) {
                Some((rx, ry)) => {
                    payload.insert("x".into(), serde_json::json!(rx));
                    payload.insert("y".into(), serde_json::json!(ry));
                    real_point = Some((rx, ry));
                }
                None => {
                    let message = "Las coordenadas deben estar dentro de la última captura (ancho × alto)";
                    let _ = write_json(writer, &fail("invalid", message)).await;
                    return;
                }
            }
        } else if let Some(point) = point {
            real_point = Some(point);
        }
    }
    payload.insert("session".into(), Value::String(session.clone()));
    let mut random = [0u8; 16];
    if getrandom::fill(&mut random).is_err() { let _ = write_json(writer, &fail("internal", "task id generation failed")).await; return; }
    let task_id: String = random.iter().map(|b| format!("{b:02x}")).collect();
    let wire = serde_json::json!({"v":1,"id":task_id,"node":node,"type":kind,"ref":null,"payload":payload});
    let mut envelope = match nova_proto::decode_frame(&wire.to_string()) { Ok(envelope) => envelope, Err(_) => { let _ = write_json(writer, &fail("invalid", "invalid action payload")).await; return; } };
    // Match nova-client's default policy and clamp through the shared proto resolver.
    let mut exec_timeout = None;
    let output_limit = if let Message::DesktopExec(exec) = &mut envelope.message {
        let policy = nova_proto::NodeLimits { default_timeout_secs: 60, max_timeout_secs: 3600, default_max_output_bytes: 1_048_576, max_output_bytes: 16_777_216 };
        match exec.request.resolve_limits(&policy) {
            Ok(limits) => { exec_timeout = Some(limits.timeout_secs); exec.request.timeout_secs = Some(limits.timeout_secs); exec.request.max_output_bytes = Some(limits.max_output_bytes); limits.max_output_bytes }
            Err(_) => { let _ = write_json(writer, &fail("invalid", "invalid exec limits")).await; return; }
        }
    } else { 0 };
    let mut audit_payload = summarize_desktop(&request["request"]["payload"]);
    if let (Some((x, y)), Some(payload)) = (real_point, audit_payload.as_object_mut()) {
        payload.insert("real".into(), serde_json::json!({"x":x,"y":y}));
    }
    if kind == "desktop.type" {
        if let (Some(text), Some(payload)) = (request["request"]["payload"]["text"].as_str(), audit_payload.as_object_mut()) {
            payload.insert("text".into(), serde_json::json!({"chars": text.chars().count()}));
        }
    }
    if let Err(error) = audit_desktop(shared, request, "act", Some(node), serde_json::json!({"type":kind,"payload":audit_payload})) {
        eprintln!("desktop act audit: {error}");
        let _ = write_json(writer, &fail("internal", "desktop audit unavailable")).await;
        return;
    }
    let _running_exec = if kind == "desktop.exec" {
        let started = desktop.lock().map_err(|_| ()).and_then(|mut state| state.sessions.begin_exec(node, request["token"].as_str(), Instant::now()).map_err(|_| ()));
        match started {
            Ok(generation) if generation.to_string() == session => Some(RunningDesktopExec { state: desktop.clone(), node: node.into(), session: generation }),
            Ok(generation) => { if let Ok(mut state) = desktop.lock() { state.sessions.end_exec(node, generation, Instant::now()); } let _ = write_json(writer, &fail("no_session", "no active session")).await; return; }
            Err(_) => { let _ = write_json(writer, &fail("no_session", "no active session")).await; return; }
        }
    } else { None };
    let result = tokio::select! { _ = shutdown.changed() => return, result = dispatch(shared, DispatchRequest { task_id:task_id.clone(), node_id:node.into(), kind:kind.into(), request_json:serde_json::to_string(&envelope).expect("serialize envelope"), queue_ttl_secs:None }, envelope, request["actor"].as_str().unwrap_or("operator")) => result };
    let mut subscriber = match result {
        Ok(result) => match result.outcome {
            Dispatch::Rejected { code, message } => { let _ = write_json(writer, &serde_json::json!({"id":id,"ok":false,"error":{"code":code,"message":message}})).await; return; }
            Dispatch::Deliver(_) => match result.subscriber { Some(rx) => rx, None => { let _ = write_json(writer, &fail("internal", "subscriber unavailable")).await; return; } },
            _ => { let _ = write_json(writer, &fail("offline", "node is offline")).await; return; }
        },
        Err(_) => { let _ = write_json(writer, &fail("internal", "desktop dispatch failed")).await; return; }
    };
    let mut streams = Vec::new();
    let mut output_bytes = 0u64;
    let deadline = tokio::time::Instant::now() + desktop_action_timeout(exec_timeout);
    let response = loop {
        let received = tokio::select! { _ = shutdown.changed() => return, result = tokio::time::timeout_at(deadline, subscriber.recv()) => result };
        match received {
            Ok(Some(envelope)) => match envelope.message {
                Message::DesktopResult(v) if v.session == session && kind != "desktop.exec" && kind != "desktop.screenshot" => break serde_json::json!({"id":id,"ok":v.ok,"result":v}),
                Message::DesktopScreenshotResult(v) if v.session == session && kind == "desktop.screenshot" => {
                    if let (Ok(mut state), Ok(session_id)) = (desktop.lock(), session.parse::<u64>()) {
                        if state.sessions.is_active(node, session_id, Instant::now()) {
                            state.views.insert(session_id, (node.into(), v.width, v.height, v.display));
                        }
                    }
                    break serde_json::json!({"id":id,"ok":true,"result":v});
                },
                Message::DesktopExecStream(v) if v.session == session && kind == "desktop.exec" => {
                    let decoded = match STANDARD.decode(&v.stream.chunk) { Ok(bytes) => bytes, Err(_) => break fail("invalid", "invalid exec output") };
                    if decoded.is_empty() { continue; }
                    output_bytes = output_bytes.saturating_add(decoded.len() as u64);
                    if output_bytes > output_limit || streams.len() >= 4096 { break fail("output_limit", "desktop exec output limit exceeded"); }
                    streams.push(serde_json::json!(v));
                },
                Message::DesktopExecResult(v) if v.session == session && kind == "desktop.exec" => break serde_json::json!({"id":id,"ok":true,"result":v,"streams":streams}),
                Message::Error(e) => break serde_json::json!({"id":id,"ok":false,"error":{"code":e.code,"message":e.message}}),
                _ => break fail("internal", "invalid desktop result"),
            },
            Err(_) => break fail("timeout", "desktop action timed out"),
            _ => break fail("internal", "desktop subscriber closed"),
        }
    };
    let _ = write_json(writer, &response).await;
}

#[cfg(test)]
mod race_tests {
    use super::*;
    use std::time::Duration;
    use tokio::io::AsyncBufReadExt;

    fn shared() -> Shared {
        Arc::new(Mutex::new((
            storage::Store::open_in_memory().unwrap(), Default::default(), Default::default(),
            Default::default(), Duration::from_secs(1), Default::default(), Duration::from_secs(1),
            Default::default(), tokio::sync::broadcast::channel(4).0,
            tokio::sync::mpsc::channel(4).0,
        )))
    }

    struct PermissionFixture {
        shared: Shared,
        desktop: Arc<Mutex<DesktopState>>,
        _receivers: Vec<tokio::sync::mpsc::Receiver<Envelope>>,
        shutdown: watch::Receiver<bool>,
        _shutdown_tx: watch::Sender<bool>,
    }

    impl PermissionFixture {
        fn new(limit: Duration) -> Self {
            let shared = shared();
            let mut receivers = Vec::new();
            {
                let mut guard = shared.lock().unwrap();
                for (id, role) in [("screen", storage::Role::Node),
                    ("screen2", storage::Role::Node), ("board", storage::Role::Control),
                    ("board2", storage::Role::Control), ("phone", storage::Role::Control)] {
                    guard.0.insert_node(&storage::Node {
                        id: id.into(), display_name: id.into(), parent_id: None,
                        os: "linux".into(), user: "u".into(), host: "h".into(),
                        fingerprint: id.into(), role, status: NodeStatus::Online, bound_at: 0,
                        last_seen: None, client_version: None, inventory_json: None,
                    }).unwrap();
                    if id.starts_with("screen") {
                        let (sender, receiver) = tokio::sync::mpsc::channel(32);
                        receivers.push(receiver);
                        guard.1.insert(id.into(), crate::daemon::serve::SessionEntry {
                            minor: 17,
                            screen: Some(nova_proto::Screen { width: 1, height: 1,
                                color: "rgba".into(), fps_max: 1 }),
                            sender, replaced: Arc::new(tokio::sync::Notify::new()),
                            revoked: Arc::new(tokio::sync::Notify::new()),
                            announced: Default::default(),
                            child_online: tokio::sync::mpsc::unbounded_channel().0,
                        });
                    }
                }
                guard.0.set_setting("approvals.device.phone", "1").unwrap();
            }
            let mut state = DesktopState::default();
            state.set_permission_limit(limit);
            let (shutdown_tx, shutdown) = watch::channel(false);
            state.set_shutdown(shutdown.clone());
            Self { shared, desktop: Arc::new(Mutex::new(state)), _receivers: receivers,
                shutdown, _shutdown_tx: shutdown_tx }
        }

        async fn open(&self, device: &str, node: &str, turn: u64, answer: Option<bool>) -> bool {
            let shared = self.shared.clone();
            let desktop = self.desktop.clone();
            let mut shutdown = self.shutdown.clone();
            let device = device.to_owned();
            let node = node.to_owned();
            let (_reader, writer) = tokio::net::UnixStream::pair().unwrap();
            let (_, mut writer) = writer.into_split();
            let task = tokio::spawn(async move {
                let mut origin = crate::services::turn_origin::TurnOrigin::new(device, false);
                origin.turn = turn;
                origin.running = true;
                desktop_request(serde_json::json!({"id":1,"action":"open","node":node}),
                    Some(&origin), &shared, &desktop, &mut writer, &mut shutdown,
                    &|| Some(turn)).await;
            });
            let notice = tokio::time::timeout(Duration::from_secs(1), async {
                loop {
                    let pending = self.shared.lock().unwrap().0.list_attention(true).unwrap()
                        .into_iter().find(|item| item.title == "Control remoto solicitado");
                    if let Some(item) = pending {
                        let id = item.session.strip_prefix("nova.desktop:").unwrap()
                            .parse::<u64>().unwrap();
                        if let Some(accept) = answer {
                            let reply = desktop_answer(&serde_json::json!({"actor":"control:phone",
                                "request_id":id,"accept":accept}), &self.shared, &self.desktop);
                            assert_eq!(reply["ok"], true, "{reply}");
                        }
                        break true;
                    }
                    if !self.desktop.lock().unwrap().sessions.list().1.is_empty() {
                        break false;
                    }
                    assert!(!task.is_finished(), "open ended before notice or session");
                    tokio::task::yield_now().await;
                }
            }).await.expect("open timed out");
            self.desktop.lock().unwrap().sessions.close_owned(turn, std::time::Instant::now());
            task.abort();
            let _ = task.await;
            notice
        }

        fn stop(&self, node: Option<&str>) {
            let result = desktop_stop(&serde_json::json!({"actor":"operator","node":node}),
                &self.shared, &self.desktop, &self.shutdown);
            assert_eq!(result["ok"], true);
        }
    }

    #[tokio::test]
    async fn desktop_permission_revoked_for_each_identity() {
        for revoked in ["board", "phone", "screen"] {
            let fixture = PermissionFixture::new(Duration::from_secs(30));
            assert!(fixture.open("board", "screen", 1, Some(true)).await);
            fixture.desktop.lock().unwrap().revoke_device_permissions(revoked);
            assert!(fixture.open("board", "screen", 2, None).await, "{revoked}");
        }
    }

    #[tokio::test]
    async fn desktop_permission_close_actor_policy() {
        for (actor, revoked) in [(Some("operator"), true), (None, true),
            (Some("control:phone"), true), (Some("mcp"), false)] {
            let fixture = PermissionFixture::new(Duration::from_secs(30));
            assert!(fixture.open("board", "screen", 1, Some(true)).await);
            let token = {
                let mut state = fixture.desktop.lock().unwrap();
                let (id, _) = state.sessions.request("screen", "test", "mcp", std::time::Instant::now()).unwrap();
                let crate::services::desktop::Event::Accepted { token, .. } =
                    state.sessions.answer(id, true, std::time::Instant::now()).unwrap() else { unreachable!() };
                token
            };
            let (reader, writer) = tokio::net::UnixStream::pair().unwrap();
            let (_, mut writer) = writer.into_split();
            let mut shutdown = fixture.shutdown.clone();
            let shared = fixture.shared.clone();
            let desktop = fixture.desktop.clone();
            let task = tokio::spawn(async move {
                desktop_close(&serde_json::json!({"action":"close","node":"screen","actor":actor,"token":token}),
                    &shared, &desktop, &mut writer, &mut shutdown).await;
            });
            tokio::time::timeout(Duration::from_secs(1), async {
                loop {
                    if fixture.desktop.lock().unwrap().sessions.list().1.is_empty() { break; }
                    tokio::task::yield_now().await;
                }
            }).await.unwrap();
            task.abort();
            let _ = task.await;
            drop(reader);
            assert_eq!(fixture.open("board", "screen", 2, None).await, revoked, "{actor:?}");
        }
    }

    #[tokio::test]
    async fn desktop_permission_reused_then_expires() {
        let fixture = PermissionFixture::new(Duration::from_secs(2));
        assert!(fixture.open("board", "screen", 1, Some(true)).await);
        let now = std::time::Instant::now();
        let wall = std::time::SystemTime::now();
        fixture.desktop.lock().unwrap().permissions.grant("board", "screen", "control:phone",
            now - Duration::from_secs(1), wall - Duration::from_secs(1));
        assert!(!fixture.open("board", "screen", 2, None).await);
        assert_eq!(fixture.desktop.lock().unwrap().permissions.valid("board", "screen",
            now + Duration::from_millis(1500), wall + Duration::from_millis(1500)), None);
        fixture.desktop.lock().unwrap().permissions.grant("board", "screen", "control:phone",
            now - Duration::from_secs(3), wall - Duration::from_secs(3));
        assert!(fixture.open("board", "screen", 3, None).await);
    }

    #[tokio::test]
    async fn desktop_permission_is_for_one_device_and_node() {
        let fixture = PermissionFixture::new(Duration::from_secs(30));
        assert!(fixture.open("board", "screen", 1, Some(true)).await);
        assert!(fixture.open("board2", "screen", 2, None).await);
        assert!(fixture.open("board", "screen2", 3, None).await);
        assert!(!fixture.open("board", "screen", 4, None).await);
    }

    #[tokio::test]
    async fn desktop_permission_ends_on_stop() {
        let fixture = PermissionFixture::new(Duration::from_secs(30));
        assert!(fixture.open("board", "screen", 1, Some(true)).await);
        fixture.stop(Some("screen"));
        assert!(fixture.open("board", "screen", 2, Some(true)).await);
        fixture.stop(None);
        assert!(fixture.open("board", "screen", 3, None).await);
    }

    #[tokio::test]
    async fn desktop_permission_ends_when_approver_is_withdrawn() {
        let fixture = PermissionFixture::new(Duration::from_secs(30));
        assert!(fixture.open("board", "screen", 1, Some(true)).await);
        fixture.shared.lock().unwrap().0.set_setting("approvals.device.phone", "0").unwrap();
        assert!(fixture.open("board", "screen", 2, None).await);
    }

    #[tokio::test]
    async fn desktop_permission_not_granted_by_denial() {
        let fixture = PermissionFixture::new(Duration::from_secs(30));
        assert!(fixture.open("board", "screen", 1, Some(false)).await);
        assert!(fixture.open("board", "screen", 2, None).await);
    }

    #[tokio::test]
    async fn desktop_permission_not_for_pseudo_origins() {
        let fixture = PermissionFixture::new(Duration::from_secs(30));
        for (turn, device) in [(1, "schedule"), (3, "unknown")] {
            assert!(fixture.open(device, "screen", turn, Some(true)).await);
            assert!(fixture.open(device, "screen", turn + 1, None).await);
        }
    }

    #[tokio::test]
    async fn desktop_stale_owner_inserts_nothing() {
        let shared = shared();
        let (sender, _receiver) = tokio::sync::mpsc::channel(4);
        {
            let mut guard = shared.lock().unwrap();
            guard.0.insert_node(&storage::Node {
                id: "screen".into(), display_name: "screen".into(), parent_id: None,
                os: "linux".into(), user: "u".into(), host: "h".into(),
                fingerprint: "fingerprint".into(), role: storage::Role::Node,
                status: NodeStatus::Online, bound_at: 0, last_seen: None,
                client_version: None, inventory_json: None,
            }).unwrap();
            guard.1.insert("screen".into(), crate::daemon::serve::SessionEntry {
                minor: 17,
                screen: Some(nova_proto::Screen { width: 1, height: 1, color: "rgba".into(), fps_max: 1 }),
                sender, replaced: Arc::new(tokio::sync::Notify::new()),
                revoked: Arc::new(tokio::sync::Notify::new()), announced: Default::default(),
                child_online: tokio::sync::mpsc::unbounded_channel().0,
            });
        }
        let desktop = Arc::new(Mutex::new(DesktopState::default()));
        let (reader, writer) = tokio::net::UnixStream::pair().unwrap();
        let (_, mut writer) = writer.into_split();
        let (_shutdown_tx, mut shutdown) = watch::channel(false);
        let mut origin = crate::services::turn_origin::TurnOrigin::new("terminal", false);
        origin.turn = 17;
        origin.running = true;
        let result = tokio::time::timeout(Duration::from_millis(100), desktop_request(
            serde_json::json!({"id":1,"action":"open","node":"screen"}), Some(&origin),
            &shared, &desktop, &mut writer, &mut shutdown, &|| None,
        )).await;
        assert!(result.is_ok(), "stale request did not return");
        let mut line = String::new();
        tokio::io::BufReader::new(reader).read_line(&mut line).await.unwrap();
        let response: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(response["error"]["code"], "forbidden");
        assert_eq!(response["error"]["message"], crate::services::turn_origin::REFUSAL);
        let state = desktop.lock().unwrap();
        assert!(state.sessions.list().0.is_empty());
        assert!(state.sessions.queue().is_empty());
        assert!(state.tickets.is_empty());
        assert!(state.attention.is_empty());
        assert!(shared.lock().unwrap().0.list_attention(true).unwrap().is_empty());
    }

    #[tokio::test]
    async fn desktop_expiry_survives_frequent_turn_ends() {
        let shared = shared();
        let desktop = Arc::new(Mutex::new(DesktopState::default()));
        {
            let mut state = desktop.lock().unwrap();
            state.set_pending_limit(Duration::from_millis(40));
            state.sessions.request_or_queue_owned(
                "screen", "operator", "operator", None, std::time::Instant::now(),
            ).unwrap();
        }
        let (_tick_tx, tick) = watch::channel(Duration::from_millis(100));
        let (shutdown_tx, shutdown) = watch::channel(false);
        let worker = tokio::spawn(desktop_expiry_worker(
            shared, desktop.clone(), tick, shutdown, Arc::new(|| None),
        ));
        tokio::task::yield_now().await;
        for _ in 0..10 {
            tokio::time::sleep(Duration::from_millis(30)).await;
            crate::brain::client::test_end_turn(u64::MAX - 10);
        }
        let empty = desktop.lock().unwrap().sessions.list().0.is_empty();
        shutdown_tx.send(true).unwrap();
        worker.await.unwrap();
        assert!(empty, "pending request was starved by turn ends");
    }
}

