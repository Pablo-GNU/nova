//! FIFO scheduling for control chat turns.
use std::{collections::{HashSet, VecDeque}, future::Future, sync::{Arc, Mutex, Weak}};
use tokio::sync::{mpsc, oneshot, watch, Notify};
use nova_proto::{ControlTextInput, ControlTextReply, ControlTextReplyKind, ControlTurnEvent, ControlTurnEventKind, Envelope, Message};
use super::ServiceError;

pub(crate) const MAX_QUEUED_TURNS: usize = 32;
pub(crate) const TURN_EVENTS_MINOR: u64 = 8;
const MAX_BUFFERED_DELTAS: usize = 8;
const MAX_OUTBOX_MESSAGES: usize = 256;
const CANCEL_GRACE: std::time::Duration = crate::daemon::serve::TURN_CANCEL_GRACE;
const SETTINGS_RESTART_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

pub(crate) struct Turn {
    pub turn_id: u64,
    pub conn: u64,
    pub request_id: String,
    pub input: ControlTextInput,
    pub actor_id: String,
    pub spoken: bool,
    pub sender: TurnSender,
    cancel: watch::Sender<bool>,
}

pub(crate) enum OpKind { New, Switch { id: String } }
pub(crate) struct OpJob {
    pub conn: u64,
    pub request_id: String,
    pub actor_id: String,
    pub kind: OpKind,
    pub reply: oneshot::Sender<Result<serde_json::Value, ServiceError>>,
}
enum Job { Chat(Turn), Op(OpJob) }
impl Job {
    fn identity(&self) -> (u64, &str) {
        match self { Self::Chat(turn) => (turn.conn, &turn.request_id), Self::Op(op) => (op.conn, &op.request_id) }
    }
}

struct OutboxState {
    messages: VecDeque<Envelope>,
    dropped_turns: HashSet<Option<u64>>,
    senders: usize,
    stopped: bool,
    lagging: bool,
}
struct Outbox {
    state: Mutex<OutboxState>,
    wake: Notify,
    id: String,
    disconnect: Arc<Notify>,
}

pub(crate) type PeerSnapshot = Arc<dyn Fn() -> Vec<(String, u64, mpsc::Sender<Envelope>, Arc<Notify>)> + Send + Sync>;

pub(crate) struct TurnSender { outbox: Arc<Outbox>, fan: Option<Arc<Fan>> }
struct Fan { turn_id: u64, origin: String, origin_events: bool, peers: Vec<TurnSender> }

impl Clone for TurnSender {
    fn clone(&self) -> Self {
        self.outbox.state.lock().unwrap_or_else(|e| e.into_inner()).senders += 1;
        Self { outbox: self.outbox.clone(), fan: self.fan.clone() }
    }
}

fn delta_class(message: &Envelope) -> Option<(u8, Option<u64>)> {
    match &message.message {
        Message::ControlTextReply(reply) if reply.kind == ControlTextReplyKind::Delta => Some((1, reply.turn_id)),
        Message::ControlTurnEvent(event) if event.kind == ControlTurnEventKind::Delta => Some((2, Some(event.turn_id))),
        _ => None,
    }
}

impl TurnSender {
    fn push(&self, message: Envelope) {
        let mut state = self.outbox.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.lagging { return; }
        if let Some(class) = delta_class(&message) {
            if state.messages.iter().filter(|m| delta_class(m) == Some(class)).count() >= MAX_BUFFERED_DELTAS {
                if let Some(index) = state.messages.iter().position(|m| delta_class(m) == Some(class)) { state.messages.remove(index); }
                if state.dropped_turns.insert(class.1) { eprintln!("turn outbox: control {} turn_id={}: dropping oldest delta", self.outbox.id, class.1.map_or_else(|| "unknown".into(), |id| id.to_string())); }
            }
        }
        if state.messages.len() >= MAX_OUTBOX_MESSAGES {
            state.lagging = true;
            state.messages.clear();
            state.dropped_turns.clear();
            eprintln!("turn outbox: control {} exceeded buffer limit; disconnecting", self.outbox.id);
            self.outbox.disconnect.notify_one();
        } else {
            let terminal = match &message.message {
                Message::ControlTextReply(reply) if matches!(reply.kind, ControlTextReplyKind::Final | ControlTextReplyKind::Error) => reply.turn_id,
                Message::ControlTurnEvent(event) if matches!(event.kind, ControlTurnEventKind::Final | ControlTurnEventKind::Error | ControlTurnEventKind::Cancelled) => Some(event.turn_id),
                _ => None,
            };
            if let Some(turn_id) = terminal { state.dropped_turns.remove(&Some(turn_id)); }
            state.messages.push_back(message);
        }
        drop(state);
        self.outbox.wake.notify_one();
    }
    pub fn publish(&self, event: Envelope) {
        if let Some(fan) = &self.fan {
            if fan.origin_events { self.push(event.clone()); }
            for peer in &fan.peers { peer.push(event.clone()); }
        }
    }
    fn publish_accept(&self, mut event: Envelope, request_id: &str) {
        if let Some(fan) = &self.fan {
            if fan.origin_events {
                event.r#ref = Some(request_id.to_owned());
                self.push(event.clone());
                event.r#ref = None;
            }
            for peer in &fan.peers { peer.push(event.clone()); }
        }
    }
    pub fn send(&self, message: Envelope) -> Result<(), ()> {
        let event = if let (Some(fan), Message::ControlTextReply(reply)) = (&self.fan, &message.message) {
            let kind = match reply.kind {
                ControlTextReplyKind::Delta => ControlTurnEventKind::Delta,
                ControlTextReplyKind::Tool => ControlTurnEventKind::Tool,
                ControlTextReplyKind::Final => ControlTurnEventKind::Final,
                ControlTextReplyKind::Error if reply.code.as_deref() == Some("cancelled") => ControlTurnEventKind::Cancelled,
                ControlTextReplyKind::Error => ControlTurnEventKind::Error,
            };
            Some(Envelope::new(format!("turn-{}", fan.turn_id), "core", None, Message::ControlTurnEvent(ControlTurnEvent {
                conversation_id: None, turn_id: fan.turn_id, origin: fan.origin.clone(), kind,
                text: reply.text.clone(), tool: reply.tool.clone(), aborted: reply.aborted,
                code: reply.code.clone(), message: reply.message.clone(), position: None,
            })))
        } else { None };
        self.push(message);
        if let Some(event) = event { self.publish(event); }
        Ok(())
    }
}

impl Drop for TurnSender {
    fn drop(&mut self) {
        let mut state = self.outbox.state.lock().unwrap_or_else(|e| e.into_inner());
        state.senders -= 1;
        drop(state);
        self.outbox.wake.notify_one();
    }
}

fn spawn_outbox(sender: mpsc::Sender<Envelope>, id: String, disconnect: Arc<Notify>) -> Arc<Outbox> {
    let outbox = Arc::new(Outbox { state: Mutex::new(OutboxState { messages: VecDeque::new(), dropped_turns: HashSet::new(), senders: 1, stopped: false, lagging: false }), wake: Notify::new(), id, disconnect });
    let outbound = outbox.clone();
    tokio::spawn(async move {
        loop {
            let notified = outbound.wake.notified();
            let (empty, closed, lagging) = { let mut state = outbound.state.lock().unwrap_or_else(|e| e.into_inner()); let empty = state.messages.is_empty(); let closed = empty && state.senders == 0; if closed { state.stopped = true; } (empty, closed, state.lagging) };
            if lagging { sender.closed().await; break; }
            if empty {
                if closed { break; }
                tokio::select! { _ = sender.closed() => break, _ = notified => {} }
            } else {
                let permit = tokio::select! { _ = sender.closed() => break, _ = notified => continue, result = sender.reserve() => match result { Ok(permit) => permit, Err(_) => break } };
                if let Some(message) = outbound.state.lock().unwrap_or_else(|e| e.into_inner()).messages.pop_front() { permit.send(message); }
            }
        }
    });
    outbox
}

struct Running {
    turn_id: u64,
    conn: u64,
    request_id: String,
    cancel: watch::Sender<bool>,
}

struct RunningGuard {
    inner: Arc<Mutex<Inner>>,
    turn_id: u64,
}

impl Drop for RunningGuard {
    fn drop(&mut self) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner.running.as_ref().is_some_and(|running| running.turn_id == self.turn_id) {
            inner.running = None;
        }
    }
}

struct Inner {
    next_id: u64,
    queue: VecDeque<Job>,
    running: Option<Running>,
    running_op: Option<(u64, String)>,
    outboxes: Vec<(mpsc::WeakSender<Envelope>, Weak<Outbox>)>,
    pending_restart: bool,
    scheduled: usize,
    restarting: Option<RestartWait>,
}

#[derive(Clone)]
struct RestartWait {
    clients: watch::Receiver<Option<crate::brain::client::BrainClient>>,
    requested: tokio::time::Instant,
    sequence: u64,
    deadline: tokio::time::Instant,
}

impl Inner {
    fn outbox(&mut self, sender: mpsc::Sender<Envelope>, id: String, disconnect: Arc<Notify>) -> Arc<Outbox> {
        self.outboxes.retain(|(channel, outbox)| channel.upgrade().is_some() && outbox.strong_count() > 0);
        for (channel, weak) in &self.outboxes {
            if channel.upgrade().is_some_and(|existing| existing.same_channel(&sender)) {
                if let Some(outbox) = weak.upgrade() {
                    let mut state = outbox.state.lock().unwrap_or_else(|e| e.into_inner());
                    if !state.stopped || state.lagging {
                        state.senders += 1;
                        drop(state);
                        return outbox;
                    }
                }
            }
        }
        let weak_sender = sender.downgrade();
        let outbox = spawn_outbox(sender, id, disconnect);
        self.outboxes.push((weak_sender, Arc::downgrade(&outbox)));
        outbox
    }
}

#[derive(Clone)]
pub(crate) struct TurnHub {
    inner: Arc<Mutex<Inner>>,
    wake: Arc<Notify>,
    cancelled_turn: Arc<std::sync::atomic::AtomicBool>,
    peers: PeerSnapshot,
    settings: Option<Arc<SettingsContext>>,
}

pub(crate) struct SettingsContext {
    pub state: std::path::PathBuf,
    pub lock: Mutex<()>,
    pub model_gate: tokio::sync::Mutex<()>,
    pub location_zone_changed: Arc<Notify>,
    pub announced_zone: Mutex<Option<(String, String, String, Option<String>, Option<String>)>>,
    pub zone_recalculation_pending: std::sync::atomic::AtomicBool,
    restart: Arc<Notify>,
    observed: Arc<Notify>,
    clients: watch::Receiver<Option<crate::brain::client::BrainClient>>,
}

impl Turn {
    pub fn event(&self, kind: ControlTurnEventKind, position: Option<u32>) -> Envelope {
        Envelope::new(format!("turn-{}", self.turn_id), "core", None, Message::ControlTurnEvent(ControlTurnEvent {
            conversation_id: None, turn_id: self.turn_id, origin: self.actor_id.clone(), kind,
            text: None, tool: None, aborted: None, code: None, message: None, position,
        }))
    }
}

impl Turn {
    fn send_cancelled(self) {
        let reply = Envelope::new(format!("reply-{}", self.request_id), "core", Some(self.request_id.clone()), Message::ControlTextReply(ControlTextReply {
            r#ref: self.request_id.clone(), turn_id: Some(self.turn_id), kind: ControlTextReplyKind::Error,
            text: None, tool: None, aborted: None, code: Some("cancelled".into()), message: Some("request cancelled".into()),
        }));
        let _ = self.sender.send(reply);
    }
}

pub(crate) struct ScheduledLease { hub: TurnHub }
impl Drop for ScheduledLease {
    fn drop(&mut self) {
        let mut inner = self.hub.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.scheduled -= 1;
        self.hub.restart_if_idle(&mut inner);
        self.hub.wake.notify_one();
    }
}

impl TurnHub {
    #[cfg(test)]
    pub fn new() -> Self { Self::with_send_timeout(std::time::Duration::from_secs(10)) }

    #[cfg(test)]
    pub fn with_send_timeout(timeout: std::time::Duration) -> Self { Self::with_peers(timeout, Arc::new(Vec::new)) }

    pub fn with_peers(_send_timeout: std::time::Duration, peers: PeerSnapshot) -> Self {
        Self { inner: Arc::new(Mutex::new(Inner { next_id: 1, queue: VecDeque::new(), running: None, running_op: None, outboxes: Vec::new(), pending_restart: false, scheduled: 0, restarting: None })),  wake: Arc::new(Notify::new()), cancelled_turn: Arc::new(std::sync::atomic::AtomicBool::new(false)), peers, settings: None }
    }

    pub fn with_settings(mut self, state: std::path::PathBuf, restart: Arc<Notify>, observed: Arc<Notify>, clients: watch::Receiver<Option<crate::brain::client::BrainClient>>) -> Self {
        self.settings = Some(Arc::new(SettingsContext { state, lock: Mutex::new(()), model_gate: tokio::sync::Mutex::new(()), location_zone_changed: Arc::new(Notify::new()), announced_zone: Mutex::new(None), zone_recalculation_pending: std::sync::atomic::AtomicBool::new(false), restart, observed, clients }));
        self
    }

    pub fn settings(&self) -> &SettingsContext { self.settings.as_deref().expect("settings configured") }

    #[allow(dead_code)] // The restart decision holds the same lock through notification.
    pub fn is_idle(&self) -> bool {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.queue.is_empty() && inner.running.is_none() && inner.running_op.is_none() && inner.restarting.is_none()
    }

    /// Reserve the restart gate before attempting an idle-only scheduled ask.
    pub fn try_scheduled(&self) -> Option<ScheduledLease> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner.pending_restart || inner.restarting.is_some() { return None; }
        inner.scheduled += 1;
        Some(ScheduledLease { hub: self.clone() })
    }

    pub fn request_settings_restart(&self) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.pending_restart = true;
        self.restart_if_idle(&mut inner);
        self.wake.notify_one();
    }

    fn restart_if_idle(&self, inner: &mut Inner) {
        if inner.pending_restart && inner.running.is_none() && inner.running_op.is_none() && inner.scheduled == 0 && inner.restarting.is_none() {
            inner.pending_restart = false;
            if let Some(settings) = &self.settings {
                let mut clients = settings.clients.clone();
                clients.borrow_and_update();
                let requested = tokio::time::Instant::now();
                let sequence = crate::brain::client::next_spawn_sequence();
                inner.restarting = Some(RestartWait { clients, requested, sequence, deadline: requested + SETTINGS_RESTART_TIMEOUT });
                settings.restart.notify_one();
                settings.observed.notify_one();
            }
        }
    }

    async fn wait_for_restart(mut restart: RestartWait) {
        let result = tokio::time::timeout_at(restart.deadline, async {
            loop {
                restart.clients.changed().await.map_err(|_| ())?;
                let current = restart.clients.borrow_and_update().clone();
                if current.as_ref().is_some_and(|client| client.spawned_at() >= restart.requested && client.spawn_sequence() > restart.sequence) {
                    return Ok::<(), ()>(());
                }
            }
        }).await;
        match result {
            Err(_) => eprintln!("warning: settings brain restart did not complete within {:?}; continuing", restart.deadline.duration_since(restart.requested)),
            Ok(Err(())) => eprintln!("warning: settings brain restart watch closed; continuing"),
            Ok(Ok(())) => (),
        }
    }

    /// Latest allocated turn, or zero when no turn has been queued.
    pub fn history_turn_ids(&self) -> (u64, Option<u64>) {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        (inner.next_id - 1, inner.running.as_ref().map(|turn| turn.turn_id))
    }

    pub fn cancelled_turn_flag(&self) -> Arc<std::sync::atomic::AtomicBool> { self.cancelled_turn.clone() }

    pub fn contains(&self, conn: u64, request_id: &str) -> bool {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.queue.iter().any(|job| job.identity() == (conn, request_id))
            || inner.running.as_ref().is_some_and(|turn| turn.conn == conn && turn.request_id == request_id)
            || inner.running_op.as_ref().is_some_and(|(owner, id)| *owner == conn && id == request_id)
    }

    /// Queue without waiting for the originating connection's outbound capacity.
    pub fn enqueue(&self, conn: u64, request_id: String, input: ControlTextInput, actor_id: String, sender: mpsc::Sender<Envelope>, minor: u64) -> Result<(u64, u32), ServiceError> {
        self.enqueue_with_origin(conn, request_id, input, actor_id, sender, minor, false)
    }

    pub fn enqueue_spoken(&self, conn: u64, request_id: String, input: ControlTextInput, actor_id: String, sender: mpsc::Sender<Envelope>, minor: u64) -> Result<(u64, u32), ServiceError> {
        self.enqueue_with_origin(conn, request_id, input, actor_id, sender, minor, true)
    }

    fn enqueue_with_origin(&self, conn: u64, request_id: String, input: ControlTextInput, actor_id: String, sender: mpsc::Sender<Envelope>, minor: u64, spoken: bool) -> Result<(u64, u32), ServiceError> {
        let peers = (self.peers)();
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner.queue.iter().any(|job| job.identity() == (conn, request_id.as_str()))
            || inner.running.as_ref().is_some_and(|turn| turn.conn == conn && turn.request_id == request_id)
            || inner.running_op.as_ref().is_some_and(|(owner, id)| *owner == conn && *id == request_id) {
            return Err(ServiceError { code: "invalid".into(), message: "duplicate in-flight request id".into() });
        }
        if inner.queue.len() >= MAX_QUEUED_TURNS {
            return Err(ServiceError { code: "busy".into(), message: format!("chat queue full (max {MAX_QUEUED_TURNS} queued turns)") });
        }
        let turn_id = inner.next_id;
        inner.next_id = inner.next_id.checked_add(1).expect("turn id exhausted");
        let position = (inner.queue.len() + 1) as u32;
        let (cancel, _) = watch::channel(false);
        let disconnect = peers.iter().find(|(_, _, peer, _)| peer.same_channel(&sender)).map(|(_, _, _, notify)| notify.clone()).unwrap_or_else(|| Arc::new(Notify::new()));
        let peers = peers.into_iter().filter(|(id, minor, _, _)| id != &actor_id && *minor >= TURN_EVENTS_MINOR).map(|(id, _, sender, disconnect)| TurnSender { outbox: inner.outbox(sender, id, disconnect), fan: None }).collect();
        let fan = Fan { turn_id, origin: actor_id.clone(), origin_events: minor >= TURN_EVENTS_MINOR, peers };
        let turn = Turn { turn_id, conn, request_id, input, sender: TurnSender { outbox: inner.outbox(sender, actor_id.clone(), disconnect), fan: Some(Arc::new(fan)) }, actor_id, spoken, cancel };
        turn.sender.publish_accept(turn.event(ControlTurnEventKind::Queued, Some(position)), &turn.request_id);
        let mut user = turn.event(ControlTurnEventKind::User, None);
        if let Message::ControlTurnEvent(event) = &mut user.message { event.text = Some(turn.input.text.clone()); }
        turn.sender.publish_accept(user, &turn.request_id);
        inner.queue.push_back(Job::Chat(turn));
        drop(inner);
        self.wake.notify_one();
        Ok((turn_id, position))
    }

    pub fn enqueue_op(&self, op: OpJob) -> Result<(), ServiceError> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner.queue.iter().any(|job| job.identity() == (op.conn, op.request_id.as_str()))
            || inner.running.as_ref().is_some_and(|turn| turn.conn == op.conn && turn.request_id == op.request_id)
            || inner.running_op.as_ref().is_some_and(|(conn, id)| *conn == op.conn && *id == op.request_id) {
            return Err(ServiceError { code: "invalid".into(), message: "duplicate in-flight request id".into() });
        }
        if inner.queue.len() >= MAX_QUEUED_TURNS {
            return Err(ServiceError { code: "busy".into(), message: format!("chat queue full (max {MAX_QUEUED_TURNS} queued turns)") });
        }
        inner.queue.push_back(Job::Op(op));
        drop(inner);
        self.wake.notify_one();
        Ok(())
    }

    /// A turn id takes precedence; legacy references are scoped to a connection.
    pub fn cancel(&self, conn: u64, request_id: Option<&str>, turn_id: Option<u64>) -> bool {
        let removed = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let matches = |id, owner, reference: &str| match turn_id { Some(target) => id == target, None => owner == conn && request_id == Some(reference) };
            if let Some(index) = inner.queue.iter().position(|job| match job { Job::Chat(t) => matches(t.turn_id, t.conn, &t.request_id), Job::Op(_) => false }) {
                match inner.queue.remove(index) { Some(Job::Chat(turn)) => Some(turn), _ => unreachable!() }
            } else {
                if let Some(running) = &inner.running {
                    if matches(running.turn_id, running.conn, &running.request_id) {
                        running.cancel.send_replace(true);
                        return true;
                    }
                }
                return false;
            }
        };
        if let Some(turn) = removed {
            turn.send_cancelled();
            true
        } else { false }
    }

    pub fn disconnect(&self, conn: u64) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.queue.retain(|job| job.identity().0 != conn);
        if let Some(running) = &inner.running {
            if running.conn == conn { running.cancel.send_replace(true); }
        }
    }

    /// Process one turn at a time; the callback owns the actual chat operation.
    #[cfg(test)]
    pub async fn worker<F, Fut>(&self, shutdown: watch::Receiver<bool>, run: F)
    where F: Fn(Turn, watch::Receiver<bool>) -> Fut + Clone + Send + 'static, Fut: Future<Output = ()> + Send + 'static {
        self.worker_with_ops(shutdown, run, |_| async {}).await;
    }

    pub async fn worker_with_ops<F, Fut, O, OpFut>(&self, mut shutdown: watch::Receiver<bool>, run: F, run_op: O)
    where F: Fn(Turn, watch::Receiver<bool>) -> Fut + Clone + Send + 'static, Fut: Future<Output = ()> + Send + 'static,
          O: Fn(OpJob) -> OpFut + Clone + Send + 'static, OpFut: Future<Output = ()> + Send + 'static {
        loop {
            let notified = self.wake.notified();
            let restart = {
                let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                self.restart_if_idle(&mut inner);
                inner.restarting.clone()
            };
            if let Some(restart) = restart {
                tokio::select! { _ = shutdown.changed() => break, _ = Self::wait_for_restart(restart) => {} }
                self.inner.lock().unwrap_or_else(|e| e.into_inner()).restarting = None;
                continue;
            }
            let turn = {
                let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                // A restart may have been requested between the two lock acquisitions.
                if inner.restarting.is_some() || inner.pending_restart { continue; }
                let turn = inner.queue.pop_front();
                match &turn {
                    Some(Job::Chat(turn)) => inner.running = Some(Running { turn_id: turn.turn_id, conn: turn.conn, request_id: turn.request_id.clone(), cancel: turn.cancel.clone() }),
                    Some(Job::Op(op)) => inner.running_op = Some((op.conn, op.request_id.clone())),
                    None => {}
                }
                turn
            };
            if let Some(Job::Op(op)) = turn {
                let mut task = tokio::spawn(run_op.clone()(op));
                tokio::select! { _ = shutdown.changed() => { task.abort(); let _ = task.await; break; }, result = &mut task => { if let Err(error) = result { eprintln!("conversation operation task failed: {error}"); } } }
                self.inner.lock().unwrap_or_else(|e| e.into_inner()).running_op = None;
            } else if let Some(Job::Chat(turn)) = turn {
                let _running_guard = RunningGuard { inner: self.inner.clone(), turn_id: turn.turn_id };
                let mut cancel = turn.cancel.subscribe();
                let cancelled = *cancel.borrow();
                if cancelled {
                    turn.send_cancelled();
                } else {
                    let sender = turn.sender.clone();
                    let request_id = turn.request_id.clone();
                    let turn_id = turn.turn_id;
                    let runner = run.clone();
                    let turn_cancel = cancel.clone();
                    let mut task = tokio::spawn(async move { runner(turn, turn_cancel).await; });
                    let result = tokio::select! {
                        biased;
                        _ = shutdown.changed() => { task.abort(); let _ = task.await; break; },
                        result = &mut task => Some(result),
                        _ = cancel.changed() => {
                            match tokio::time::timeout(CANCEL_GRACE, &mut task).await {
                                Ok(result) => Some(result),
                                Err(_) => { task.abort(); let _ = task.await; None }
                            }
                        }
                    };
                    if *cancel.borrow() { self.cancelled_turn.store(true, std::sync::atomic::Ordering::SeqCst); }
                    let failure = match result {
                        Some(Ok(())) => None,
                        Some(Err(error)) => { eprintln!("turn {turn_id} task failed: {error}"); Some(("internal", "turn task failed")) },
                        None => Some(("cancelled", "request cancelled")),
                    };
                    if let Some((code, message)) = failure {
                        let reply = Envelope::new(format!("reply-{request_id}"), "core", Some(request_id.clone()), Message::ControlTextReply(ControlTextReply { r#ref: request_id, turn_id: Some(turn_id), kind: ControlTextReplyKind::Error, text: None, tool: None, aborted: None, code: Some(code.into()), message: Some(message.into()) }));
                        let _ = sender.send(reply);
                    }
                }
            } else {
                tokio::select! { _ = shutdown.changed() => break, _ = notified => {} }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn input() -> ControlTextInput { ControlTextInput { attachments: Vec::new(), text: "hello".into(), timeout_secs: None } }

    #[tokio::test]
    async fn settings_restart_waits_for_scheduled_brain_turn() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        use std::time::Duration;
        let (brain, fake) = tokio::io::duplex(8192);
        let (read, write) = tokio::io::split(brain);
        let client = crate::brain::client::BrainClient::new(read, write);
        let (read, mut write) = tokio::io::split(fake);
        let mut lines = BufReader::new(read).lines();
        let (_tx, rx) = watch::channel(Some(client.clone()));
        let restart = Arc::new(Notify::new());
        let hub = TurnHub::new().with_settings(std::path::PathBuf::new(), restart.clone(), Arc::new(Notify::new()), rx);
        let lease = hub.try_scheduled().unwrap();
        let scheduled = tokio::spawn(async move { let _lease = lease; client.try_ask_when_idle("scheduled", Duration::from_secs(2)).await });
        let prompt: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        write.write_all(format!("{}\n", serde_json::json!({"type":"response","id":prompt["id"],"success":true,"data":{"disposition":"started"}})).as_bytes()).await.unwrap();
        hub.request_settings_restart();
        assert!(tokio::time::timeout(Duration::from_millis(100), restart.notified()).await.is_err(), "restart interrupted scheduled turn");
        write.write_all(b"{\"type\":\"agent_settled\",\"aborted\":false}\n").await.unwrap();
        let last: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        write.write_all(format!("{}\n", serde_json::json!({"type":"response","id":last["id"],"success":true,"data":{"text":"done"}})).as_bytes()).await.unwrap();
        scheduled.await.unwrap().unwrap();
        tokio::time::timeout(Duration::from_secs(1), restart.notified()).await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn settings_restart_accepts_new_client_at_equal_spawn_instant() {
        let requested = tokio::time::Instant::now();
        let (old_brain, _old_peer) = tokio::io::duplex(128);
        let (read, write) = tokio::io::split(old_brain);
        let old = crate::brain::client::BrainClient::new(read, write).with_spawned_at(requested);
        let (tx, mut rx) = watch::channel(Some(old.clone()));
        rx.borrow_and_update();
        let sequence = crate::brain::client::next_spawn_sequence();
        let wait = RestartWait { clients: rx, requested, sequence, deadline: requested + SETTINGS_RESTART_TIMEOUT };
        let mut task = tokio::spawn(TurnHub::wait_for_restart(wait));
        tx.send_replace(Some(old));
        tokio::task::yield_now().await;
        assert!(!task.is_finished(), "old child must not release the restart gate");
        let (brain, _peer) = tokio::io::duplex(128);
        let (read, write) = tokio::io::split(brain);
        tx.send_replace(Some(crate::brain::client::BrainClient::new(read, write).with_spawned_at(requested)));
        tokio::time::timeout(std::time::Duration::from_secs(1), &mut task).await.expect("new child did not release the restart gate").unwrap();
    }

    #[tokio::test]
    async fn settings_restart_without_client_unblocks_on_first_publication() {
        let (watch_tx, watch_rx) = watch::channel(None);
        let observer = Arc::new(Notify::new());
        let hub = TurnHub::new().with_settings(std::path::PathBuf::new(), Arc::new(Notify::new()), observer.clone(), watch_rx);
        let (stop, shutdown) = watch::channel(false);
        let (ran, mut received) = mpsc::channel(1);
        let worker_hub = hub.clone();
        let worker = tokio::spawn(async move {
            worker_hub.worker(shutdown, move |turn, _| {
                let ran = ran.clone();
                async move { ran.send(turn.request_id).await.unwrap(); }
            }).await;
        });
        let (stale_brain, _stale_fake) = tokio::io::duplex(8192);
        let (stale_read, stale_write) = tokio::io::split(stale_brain);
        let stale = crate::brain::client::BrainClient::new(stale_read, stale_write);
        hub.request_settings_restart();
        tokio::time::timeout(std::time::Duration::from_secs(2), observer.notified()).await.unwrap();
        let (out, _recv) = mpsc::channel(32);
        hub.enqueue(1, "queued".into(), input(), "control".into(), out, 8).unwrap();
        watch_tx.send_replace(Some(stale));
        assert!(tokio::time::timeout(std::time::Duration::from_millis(100), received.recv()).await.is_err(), "stale child released restart gate");
        let (brain, _fake) = tokio::io::duplex(8192);
        let (read, write) = tokio::io::split(brain);
        watch_tx.send_replace(Some(crate::brain::client::BrainClient::new(read, write)));
        assert_eq!(tokio::time::timeout(std::time::Duration::from_secs(2), received.recv()).await.unwrap().as_deref(), Some("queued"));
        stop.send(true).unwrap();
        worker.await.unwrap();
    }

    #[tokio::test]
    async fn settings_restart_gates_idle_and_deferred_jobs_until_new_brain() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        use crate::brain::client::BrainClient;
        for deferred in [false, true] {
            let (old_brain, old_fake) = tokio::io::duplex(8192);
            let (old_read, old_write) = tokio::io::split(old_brain);
            let old = BrainClient::new(old_read, old_write);
            let (old_read, mut old_write) = tokio::io::split(old_fake);
            let mut old_lines = BufReader::new(old_read).lines();
            let (watch_tx, watch_rx) = watch::channel(Some(old));
            let restart = Arc::new(Notify::new());
            let observer = Arc::new(Notify::new());
            let hub = TurnHub::new().with_settings(std::path::PathBuf::new(), restart, observer.clone(), watch_rx.clone());
            let (stop, shutdown) = watch::channel(false);
            let worker_hub = hub.clone();
            let worker = tokio::spawn(async move {
                worker_hub.worker(shutdown, move |turn, _| {
                    let client = watch_rx.borrow().clone().unwrap();
                    async move { let _ = client.command(serde_json::json!({"type":"prompt","message":turn.request_id})).await; }
                }).await;
            });
            let (out, _recv) = mpsc::channel(32);
            if deferred {
                hub.enqueue(1, "first".into(), input(), "control".into(), out.clone(), 8).unwrap();
                let prompt: serde_json::Value = serde_json::from_str(&tokio::time::timeout(std::time::Duration::from_secs(2), old_lines.next_line()).await.unwrap().unwrap().unwrap()).unwrap();
                hub.request_settings_restart();
                hub.enqueue(1, "second".into(), input(), "control".into(), out.clone(), 8).unwrap();
                old_write.write_all(format!("{}\n", serde_json::json!({"type":"response","id":prompt["id"],"success":true})).as_bytes()).await.unwrap();
            } else { hub.request_settings_restart(); }
            tokio::time::timeout(std::time::Duration::from_secs(2), observer.notified()).await.unwrap();
            if !deferred { hub.enqueue(1, "second".into(), input(), "control".into(), out, 8).unwrap(); }
            assert!(tokio::time::timeout(std::time::Duration::from_millis(150), old_lines.next_line()).await.is_err(), "queued job reached old brain (deferred={deferred})");
            watch_tx.send_replace(None);
            let (new_brain, new_fake) = tokio::io::duplex(8192);
            let (new_read, new_write) = tokio::io::split(new_brain);
            let new = BrainClient::new(new_read, new_write);
            let (new_read, mut new_write) = tokio::io::split(new_fake);
            let mut new_lines = BufReader::new(new_read).lines();
            watch_tx.send_replace(Some(new));
            let prompt: serde_json::Value = serde_json::from_str(&tokio::time::timeout(std::time::Duration::from_secs(2), new_lines.next_line()).await.unwrap().unwrap().unwrap()).unwrap();
            assert_eq!(prompt["message"], "second");
            new_write.write_all(format!("{}\n", serde_json::json!({"type":"response","id":prompt["id"],"success":true})).as_bytes()).await.unwrap();
            stop.send(true).unwrap();
            worker.await.unwrap();
        }
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn forwarders_exit_after_turns_finish() {
        let hub = TurnHub::new();
        let (stop, shutdown) = watch::channel(false);
        let worker_hub = hub.clone();
        let worker = tokio::spawn(async move { worker_hub.worker(shutdown, |_, _| async {}).await; });
        for n in 0..200 {
            let (tx, mut rx) = mpsc::channel(8);
            hub.enqueue(1, n.to_string(), input(), "control".into(), tx, 8).unwrap();
            tokio::time::timeout(std::time::Duration::from_secs(2), async { while rx.recv().await.is_some() {} }).await.expect("forwarder must drop sender after the turn ends");
        }
        stop.send(true).unwrap(); worker.await.unwrap();
    }
    #[tokio::test]
    async fn slow_peer_preserves_cross_turn_order_without_blocking_worker() {
        let (peer, mut rx) = mpsc::channel(1);
        peer.send(Envelope::new("occupied", "core", None, Message::ControlTextInput(input()))).await.unwrap();
        let snapshot = Arc::new(move || vec![("peer".into(), 8, peer.clone(), Arc::new(Notify::new()))]);
        let hub = TurnHub::with_peers(std::time::Duration::from_secs(1), snapshot);
        let (a, mut a_rx) = mpsc::channel(32);
        hub.enqueue(1, "one".into(), input(), "a".into(), a.clone(), 8).unwrap();
        tokio::task::yield_now().await;
        hub.enqueue(1, "two".into(), input(), "a".into(), a, 8).unwrap();
        let (done, mut completed) = mpsc::unbounded_channel();
        let (stop, shutdown) = watch::channel(false);
        let worker_hub = hub.clone();
        let worker = tokio::spawn(async move {
            worker_hub.worker(shutdown, move |turn, _| {
                let done = done.clone();
                async move {
                    turn.sender.publish(turn.event(ControlTurnEventKind::Started, None));
                    for n in 0..10 {
                        turn.sender.send(Envelope::new("delta", "core", Some(turn.request_id.clone()), Message::ControlTextReply(ControlTextReply { r#ref: turn.request_id.clone(), turn_id: Some(turn.turn_id), kind: ControlTextReplyKind::Delta, text: Some(n.to_string()), tool: None, aborted: None, code: None, message: None }))).unwrap();
                    }
                    turn.sender.send(Envelope::new("final", "core", Some(turn.request_id.clone()), Message::ControlTextReply(ControlTextReply { r#ref: turn.request_id.clone(), turn_id: Some(turn.turn_id), kind: ControlTextReplyKind::Final, text: Some("done".into()), tool: None, aborted: Some(false), code: None, message: None }))).unwrap();
                    done.send(turn.turn_id).unwrap();
                }
            }).await;
        });
        assert_eq!(tokio::time::timeout(std::time::Duration::from_secs(2), completed.recv()).await.unwrap(), Some(1));
        assert_eq!(tokio::time::timeout(std::time::Duration::from_secs(2), completed.recv()).await.unwrap(), Some(2));
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop { if matches!(a_rx.recv().await.unwrap().message, Message::ControlTextReply(ControlTextReply { turn_id: Some(2), kind: ControlTextReplyKind::Final, .. })) { break; } }
        }).await.expect("slow peer must not block origin replies");
        assert_eq!(rx.recv().await.unwrap().id, "occupied");
        let mut final_one = false;
        let mut deltas = [0, 0];
        for _ in 0..24 {
            let envelope = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv()).await.unwrap().unwrap();
            let Message::ControlTurnEvent(event) = envelope.message else { panic!("expected event") };
            if event.kind == ControlTurnEventKind::Delta { deltas[(event.turn_id - 1) as usize] += 1; }
            if event.turn_id == 1 && event.kind == ControlTurnEventKind::Final { final_one = true; }
            if event.turn_id == 2 && event.kind == ControlTurnEventKind::Started { assert!(final_one, "turn 2 started before turn 1 final"); }
        }
        assert_eq!(deltas, [8, 8]);
        assert!(final_one);
        stop.send(true).unwrap(); worker.await.unwrap();
    }
    #[tokio::test]
    async fn stalled_peer_outbox_is_bounded() {
        let (peer, _peer_rx) = mpsc::channel(1);
        peer.send(Envelope::new("occupied", "core", None, Message::ControlTextInput(input()))).await.unwrap();
        let peer_check = peer.clone();
        let (healthy, mut healthy_rx) = mpsc::channel(512);
        let disconnect = Arc::new(Notify::new());
        let peer_disconnect = disconnect.clone();
        let hub = TurnHub::with_peers(std::time::Duration::from_secs(1), Arc::new(move || vec![("slow".into(), 8, peer.clone(), peer_disconnect.clone()), ("healthy".into(), 8, healthy.clone(), Arc::new(Notify::new()))]));
        let (origin, mut origin_rx) = mpsc::channel(512);
        hub.enqueue(1, "one".into(), input(), "origin".into(), origin, 8).unwrap();
        let (done, done_rx) = tokio::sync::oneshot::channel();
        let done = Arc::new(Mutex::new(Some(done)));
        let (stop, shutdown) = watch::channel(false);
        let worker_hub = hub.clone();
        let worker = tokio::spawn(async move { worker_hub.worker(shutdown, move |turn, _| {
            let done = done.clone();
            async move {
                for _ in 0..300 { turn.sender.publish(turn.event(ControlTurnEventKind::Started, None)); tokio::task::yield_now().await; }
                done.lock().unwrap().take().unwrap().send(()).unwrap();
                std::future::pending::<()>().await;
            }
        }).await; });
        tokio::time::timeout(std::time::Duration::from_secs(2), done_rx).await.unwrap().unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(2), disconnect.notified()).await.expect("stalled peer must be disconnected");
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            for _ in 0..302 { assert!(origin_rx.recv().await.is_some()); assert!(healthy_rx.recv().await.is_some()); }
        }).await.expect("origin and healthy peer must receive every lifecycle event");
        let inner = hub.inner.lock().unwrap();
        let outbox = inner.outboxes.iter().find(|(channel, _)| channel.upgrade().is_some_and(|s| s.same_channel(&peer_check))).unwrap().1.upgrade().unwrap();
        let state = outbox.state.lock().unwrap();
        assert!(state.lagging);
        assert_eq!(state.messages.len(), 0, "stalled peer accumulated events after disconnect");
        drop(state);
        drop(inner);
        stop.send(true).unwrap(); worker.await.unwrap();
    }
    async fn receive_kind(rx: &mut mpsc::Receiver<Envelope>, id: u64, kind: ControlTurnEventKind) -> ControlTurnEvent {
        tokio::time::timeout(CANCEL_GRACE + std::time::Duration::from_secs(2), async {
            loop { if let Message::ControlTurnEvent(event) = rx.recv().await.unwrap().message { if event.turn_id == id && event.kind == kind { return event; } } }
        }).await.expect("turn event")
    }

    #[tokio::test]
    async fn cancellation_and_panic_events_reach_origin_and_peer() {
        let (peer, mut peer_rx) = mpsc::channel(64);
        let hub = TurnHub::with_peers(std::time::Duration::from_secs(1), Arc::new(move || vec![("peer".into(), 8, peer.clone(), Arc::new(Notify::new()))]));
        let (origin, mut origin_rx) = mpsc::channel(64);
        hub.enqueue(1, "queued".into(), input(), "origin".into(), origin.clone(), 8).unwrap();
        assert!(hub.cancel(1, None, Some(1)));
        for rx in [&mut origin_rx, &mut peer_rx] {
            let event = receive_kind(rx, 1, ControlTurnEventKind::Cancelled).await;
            assert_eq!(event.origin, "origin"); assert_eq!(event.code.as_deref(), Some("cancelled"));
        }
        hub.enqueue(1, "running".into(), input(), "origin".into(), origin.clone(), 8).unwrap();
        let (started, mut started_rx) = mpsc::unbounded_channel();
        let (stop, shutdown) = watch::channel(false); let worker_hub = hub.clone();
        let worker = tokio::spawn(async move { worker_hub.worker(shutdown, move |turn, _| {
            let started = started.clone();
            async move { if turn.turn_id == 2 { started.send(()).unwrap(); std::future::pending::<()>().await; } else { panic!("test panic"); } }
        }).await; });
        started_rx.recv().await.unwrap();
        assert!(hub.cancel(1, None, Some(2)));
        for rx in [&mut origin_rx, &mut peer_rx] {
            let event = receive_kind(rx, 2, ControlTurnEventKind::Cancelled).await;
            assert_eq!(event.origin, "origin"); assert_eq!(event.code.as_deref(), Some("cancelled"));
        }
        hub.enqueue(1, "panic".into(), input(), "origin".into(), origin, 8).unwrap();
        for rx in [&mut origin_rx, &mut peer_rx] {
            let event = receive_kind(rx, 3, ControlTurnEventKind::Error).await;
            assert_eq!(event.origin, "origin"); assert_eq!(event.code.as_deref(), Some("internal")); assert_eq!(event.message.as_deref(), Some("turn task failed"));
        }
        stop.send(true).unwrap(); worker.await.unwrap();
    }

    #[tokio::test]
    async fn legacy_origin_fans_out_and_late_peer_misses_running_turn() {
        let (peer, mut peer_rx) = mpsc::channel(32);
        let peers = Arc::new(Mutex::new(vec![("peer".into(), 8, peer, Arc::new(Notify::new()))]));
        let snapshot = peers.clone();
        let hub = TurnHub::with_peers(std::time::Duration::from_secs(1), Arc::new(move || snapshot.lock().unwrap().clone()));
        let (origin, mut origin_rx) = mpsc::channel(32);
        hub.enqueue(1, "legacy".into(), input(), "legacy".into(), origin, 7).unwrap();
        let (started, started_rx) = tokio::sync::oneshot::channel(); let started = Arc::new(Mutex::new(Some(started)));
        let (release, release_rx) = watch::channel(false);
        let (stop, shutdown) = watch::channel(false); let worker_hub = hub.clone();
        let worker = tokio::spawn(async move { worker_hub.worker(shutdown, move |turn, _| {
            let started = started.clone(); let mut release_rx = release_rx.clone();
            async move {
                turn.sender.publish(turn.event(ControlTurnEventKind::Started, None));
                started.lock().unwrap().take().unwrap().send(()).unwrap();
                release_rx.changed().await.unwrap();
                turn.sender.send(Envelope::new("final", "core", Some(turn.request_id.clone()), Message::ControlTextReply(ControlTextReply { r#ref: turn.request_id, turn_id: Some(turn.turn_id), kind: ControlTextReplyKind::Final, text: Some("done".into()), tool: None, aborted: Some(false), code: None, message: None }))).unwrap();
            }
        }).await; });
        started_rx.await.unwrap();
        let (late, mut late_rx) = mpsc::channel(32);
        peers.lock().unwrap().push(("late".into(), 8, late, Arc::new(Notify::new())));
        release.send(true).unwrap();
        for kind in [ControlTurnEventKind::Queued, ControlTurnEventKind::User, ControlTurnEventKind::Started, ControlTurnEventKind::Final] {
            assert_eq!(receive_kind(&mut peer_rx, 1, kind).await.origin, "legacy");
        }
        assert!(matches!(origin_rx.recv().await.unwrap().message, Message::ControlTextReply(ControlTextReply { kind: ControlTextReplyKind::Final, .. })));
        assert!(origin_rx.try_recv().is_err());
        // Mid-turn catch-up requires the resynchronization planned in T11b-3.
        assert!(tokio::time::timeout(std::time::Duration::from_millis(100), late_rx.recv()).await.is_err());
        stop.send(true).unwrap(); worker.await.unwrap();
    }
    #[tokio::test]
    async fn enqueue_does_not_wait_for_full_sender() {
        let hub = TurnHub::new();
        let (tx, _rx) = mpsc::channel(1);
        tx.send(Envelope::new("occupied", "core", None, Message::ControlTextInput(input()))).await.unwrap();
        let result = tokio::time::timeout(std::time::Duration::from_millis(100), async {
            hub.enqueue(1, "one".into(), input(), "control".into(), tx, 8)
        }).await.expect("enqueue must not wait for outbound capacity");
        assert_eq!(result.unwrap(), (1, 1));
    }
    #[tokio::test]
    async fn slow_origin_keeps_events_and_does_not_block_next_turn() {
        let hub = TurnHub::with_send_timeout(std::time::Duration::from_millis(50));
        let (slow, mut slow_rx) = mpsc::channel(1);
        slow.send(Envelope::new("occupied", "core", None, Message::ControlTextInput(input()))).await.unwrap();
        let (fast, mut fast_rx) = mpsc::channel(8);
        hub.enqueue(1, "slow".into(), input(), "a".into(), slow, 8).unwrap();
        hub.enqueue(2, "fast".into(), input(), "b".into(), fast, 8).unwrap();
        let (ran, mut seen) = mpsc::unbounded_channel();
        let (stop, shutdown) = watch::channel(false);
        let worker_hub = hub.clone();
        let worker = tokio::spawn(async move {
            worker_hub.worker(shutdown, move |turn, cancel| {
                let ran = ran.clone();
                async move {
                    assert!(!*cancel.borrow(), "slow delivery must not cancel the turn");
                    let event = turn.event(ControlTurnEventKind::Started, None);
                    let final_reply = Envelope::new("final", "core", Some(turn.request_id.clone()), Message::ControlTextReply(ControlTextReply { r#ref: turn.request_id.clone(), turn_id: Some(turn.turn_id), kind: ControlTextReplyKind::Final, text: Some("done".into()), tool: None, aborted: Some(false), code: None, message: None }));
                    let _ = turn.sender.send(event);
                    let _ = turn.sender.send(final_reply);
                    ran.send(turn.turn_id).unwrap();
                }
            }).await;
        });
        assert_eq!(tokio::time::timeout(std::time::Duration::from_secs(2), seen.recv()).await.unwrap(), Some(1));
        assert_eq!(tokio::time::timeout(std::time::Duration::from_secs(2), seen.recv()).await.unwrap(), Some(2));
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert_eq!(slow_rx.recv().await.unwrap().id, "occupied");
        let queued = tokio::time::timeout(std::time::Duration::from_secs(2), slow_rx.recv()).await.unwrap().unwrap();
        assert!(matches!(queued.message, Message::ControlTurnEvent(ControlTurnEvent { kind: ControlTurnEventKind::Queued, .. })));
        assert!(matches!(slow_rx.recv().await.unwrap().message, Message::ControlTurnEvent(ControlTurnEvent { kind: ControlTurnEventKind::User, .. })));
        let started = slow_rx.recv().await.unwrap();
        assert!(matches!(started.message, Message::ControlTurnEvent(ControlTurnEvent { kind: ControlTurnEventKind::Started, .. })));
        assert!(matches!(slow_rx.recv().await.unwrap().message, Message::ControlTextReply(ControlTextReply { kind: ControlTextReplyKind::Final, .. })));
        assert!(fast_rx.recv().await.is_some());
        stop.send(true).unwrap(); worker.await.unwrap();
    }
    #[tokio::test]
    async fn slow_outbox_discards_oldest_deltas_but_keeps_terminal() {
        let hub = TurnHub::new();
        let (sender, mut rx) = mpsc::channel(1);
        sender.send(Envelope::new("occupied", "core", None, Message::ControlTextInput(input()))).await.unwrap();
        hub.enqueue(1, "chat".into(), input(), "control".into(), sender, 8).unwrap();
        let (stop, shutdown) = watch::channel(false);
        let (done, done_rx) = tokio::sync::oneshot::channel();
        let done = Arc::new(Mutex::new(Some(done)));
        let worker_hub = hub.clone();
        let worker = tokio::spawn(async move {
            worker_hub.worker(shutdown, move |turn, _| {
                let done = done.clone();
                async move {
                    turn.sender.send(turn.event(ControlTurnEventKind::Started, None)).unwrap();
                    for n in 0..12 {
                        turn.sender.send(Envelope::new("delta", "core", Some("chat".into()), Message::ControlTextReply(ControlTextReply { r#ref: "chat".into(), turn_id: Some(1), kind: ControlTextReplyKind::Delta, text: Some(n.to_string()), tool: None, aborted: None, code: None, message: None }))).unwrap();
                    }
                    turn.sender.send(Envelope::new("final", "core", Some("chat".into()), Message::ControlTextReply(ControlTextReply { r#ref: "chat".into(), turn_id: Some(1), kind: ControlTextReplyKind::Final, text: Some("done".into()), tool: None, aborted: Some(false), code: None, message: None }))).unwrap();
                    done.lock().unwrap().take().unwrap().send(()).unwrap();
                }
            }).await;
        });
        done_rx.await.unwrap();
        assert_eq!(rx.recv().await.unwrap().id, "occupied");
        assert!(matches!(rx.recv().await.unwrap().message, Message::ControlTurnEvent(ControlTurnEvent { kind: ControlTurnEventKind::Queued, .. })));
        assert!(matches!(rx.recv().await.unwrap().message, Message::ControlTurnEvent(ControlTurnEvent { kind: ControlTurnEventKind::User, .. })));
        assert!(matches!(rx.recv().await.unwrap().message, Message::ControlTurnEvent(ControlTurnEvent { kind: ControlTurnEventKind::Started, .. })));
        for n in 4..12 {
            assert!(matches!(rx.recv().await.unwrap().message, Message::ControlTextReply(ControlTextReply { kind: ControlTextReplyKind::Delta, text: Some(text), .. }) if text == n.to_string()));
            assert!(matches!(rx.recv().await.unwrap().message, Message::ControlTurnEvent(ControlTurnEvent { kind: ControlTurnEventKind::Delta, text: Some(text), .. }) if text == n.to_string()));
        }
        assert!(matches!(rx.recv().await.unwrap().message, Message::ControlTextReply(ControlTextReply { kind: ControlTextReplyKind::Final, .. })));
        stop.send(true).unwrap(); worker.await.unwrap();
    }
    #[tokio::test]
    async fn deferred_queued_precedes_started() {
        let hub = TurnHub::new();
        let (tx, mut rx) = mpsc::channel(1);
        tx.send(Envelope::new("occupied", "core", None, Message::ControlTextInput(input()))).await.unwrap();
        hub.enqueue(1, "one".into(), input(), "control".into(), tx, 8).unwrap();
        let (stop, shutdown) = watch::channel(false);
        let worker_hub = hub.clone();
        let worker = tokio::spawn(async move {
            worker_hub.worker(shutdown, |turn, _| async move {
                let event = turn.event(ControlTurnEventKind::Started, None);
                turn.sender.send(event).unwrap();
            }).await;
        });
        assert_eq!(rx.recv().await.unwrap().id, "occupied");
        let queued = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv()).await.unwrap().unwrap();
        assert!(matches!(queued.message, Message::ControlTurnEvent(ControlTurnEvent { turn_id: 1, kind: ControlTurnEventKind::Queued, .. })));
        assert!(matches!(rx.recv().await.unwrap().message, Message::ControlTurnEvent(ControlTurnEvent { kind: ControlTurnEventKind::User, .. })));
        let started = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv()).await.unwrap().unwrap();
        assert!(matches!(started.message, Message::ControlTurnEvent(ControlTurnEvent { turn_id: 1, kind: ControlTurnEventKind::Started, .. })));
        stop.send(true).unwrap();
        worker.await.unwrap();
    }
    #[tokio::test]
    async fn panicking_turn_does_not_stop_worker() {
        let hub = TurnHub::new();
        let (tx, mut rx) = mpsc::channel(16);
        hub.enqueue(1, "panic".into(), input(), "control".into(), tx.clone(), 8).unwrap();
        hub.enqueue(1, "next".into(), input(), "control".into(), tx, 8).unwrap();
        for _ in 0..4 { rx.recv().await.unwrap(); }
        let (ran, mut seen) = mpsc::unbounded_channel();
        let (stop, shutdown) = watch::channel(false);
        let worker_hub = hub.clone();
        let worker = tokio::spawn(async move {
            worker_hub.worker(shutdown, move |turn, _| {
                let ran = ran.clone();
                async move {
                    if turn.turn_id == 1 { panic!("test panic"); }
                    ran.send(turn.turn_id).unwrap();
                }
            }).await;
        });
        let reply = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv()).await.unwrap().unwrap();
        assert!(matches!(reply.message, Message::ControlTextReply(ControlTextReply { turn_id: Some(1), kind: ControlTextReplyKind::Error, code: Some(code), .. }) if code == "internal"));
        let event = rx.recv().await.unwrap();
        assert!(matches!(event.message, Message::ControlTurnEvent(ControlTurnEvent { turn_id: 1, kind: ControlTurnEventKind::Error, .. })));
        assert_eq!(tokio::time::timeout(std::time::Duration::from_secs(2), seen.recv()).await.unwrap(), Some(2));
        stop.send(true).unwrap(); worker.await.unwrap();
    }
    #[tokio::test]
    async fn stuck_cancelled_task_does_not_hold_next_turn() {
        let hub = TurnHub::new();
        let (tx, mut rx) = mpsc::channel(16);
        hub.enqueue(1, "stuck".into(), input(), "a".into(), tx.clone(), 8).unwrap();
        hub.enqueue(2, "next".into(), input(), "b".into(), tx, 8).unwrap();
        for _ in 0..4 { rx.recv().await.unwrap(); }
        let (ran, mut seen) = mpsc::unbounded_channel();
        let (stop, shutdown) = watch::channel(false);
        let worker_hub = hub.clone();
        let worker = tokio::spawn(async move {
            worker_hub.worker(shutdown, move |turn, _| {
                let ran = ran.clone();
                async move { ran.send(turn.turn_id).unwrap(); if turn.turn_id == 1 { std::future::pending::<()>().await; } }
            }).await;
        });
        assert_eq!(seen.recv().await, Some(1));
        hub.disconnect(1);
        assert_eq!(tokio::time::timeout(CANCEL_GRACE + std::time::Duration::from_secs(2), seen.recv()).await.unwrap(), Some(2));
        let reply = rx.recv().await.unwrap();
        assert!(matches!(reply.message, Message::ControlTextReply(ControlTextReply { turn_id: Some(1), kind: ControlTextReplyKind::Error, code: Some(code), .. }) if code == "cancelled"));
        stop.send(true).unwrap(); worker.await.unwrap();
    }
    #[tokio::test]
    async fn restarted_worker_clears_stale_running_turn() {
        struct PanicClone;
        impl Clone for PanicClone { fn clone(&self) -> Self { panic!("clone panic"); } }
        let hub = TurnHub::new();
        let (tx, mut rx) = mpsc::channel(16);
        hub.enqueue(1, "same".into(), input(), "control".into(), tx.clone(), 8).unwrap();
        rx.recv().await.unwrap();
        let (_stop, shutdown) = watch::channel(false);
        let failed_hub = hub.clone();
        let captured = PanicClone;
        let failed = tokio::spawn(async move {
            failed_hub.worker(shutdown, move |_, _| { let _ = &captured; async {} }).await;
        }).await.unwrap_err();
        assert!(failed.is_panic());
        let (stop, shutdown) = watch::channel(false);
        let (ran, mut seen) = mpsc::unbounded_channel();
        let restarted_hub = hub.clone();
        let worker = tokio::spawn(async move {
            restarted_hub.worker(shutdown, move |turn, _| { let ran = ran.clone(); async move { ran.send(turn.turn_id).unwrap(); } }).await;
        });
        tokio::task::yield_now().await;
        hub.enqueue(1, "same".into(), input(), "control".into(), tx, 8).expect("stale turn must not block request id");
        assert!(tokio::time::timeout(std::time::Duration::from_secs(2), seen.recv()).await.unwrap().is_some());
        stop.send(true).unwrap(); worker.await.unwrap();
    }
    #[tokio::test]
    async fn duplicate_queued_id_is_rejected_without_allocating_id() {
        let hub = TurnHub::new();
        let (tx, mut rx) = mpsc::channel(8);
        assert_eq!(hub.enqueue(1, "same".into(), input(), "control".into(), tx.clone(), 8).unwrap().0, 1);
        let error = hub.enqueue(1, "same".into(), input(), "control".into(), tx.clone(), 8).unwrap_err();
        assert_eq!((error.code.as_str(), error.message.as_str()), ("invalid", "duplicate in-flight request id"));
        assert_eq!(hub.enqueue(2, "same".into(), input(), "other".into(), tx, 8).unwrap().0, 2);
        for _ in 0..4 { assert!(rx.recv().await.is_some()); } assert!(rx.try_recv().is_err());
    }
    #[tokio::test]
    async fn positions_and_capacity() {
        let hub = TurnHub::new();
        let (tx, mut rx) = mpsc::channel(64);
        for n in 1..=MAX_QUEUED_TURNS {
            assert_eq!(hub.enqueue(1, n.to_string(), input(), "control".into(), tx.clone(), 8).unwrap(), (n as u64, n as u32));
            let event = rx.recv().await.unwrap();
            assert!(matches!(event.message, Message::ControlTurnEvent(ControlTurnEvent { kind: ControlTurnEventKind::Queued, turn_id, position: Some(position), .. }) if turn_id == n as u64 && position == n as u32));
            assert!(matches!(rx.recv().await.unwrap().message, Message::ControlTurnEvent(ControlTurnEvent { kind: ControlTurnEventKind::User, .. })));
        }
        let error = hub.enqueue(1, "overflow".into(), input(), "control".into(), tx, 8).unwrap_err();
        assert_eq!((error.code.as_str(), error.message.as_str()), ("busy", "chat queue full (max 32 queued turns)"));
        assert!(rx.try_recv().is_err());
    }
    #[tokio::test]
    async fn cancel_queued_by_id_and_legacy_ref() {
        let hub = TurnHub::new();
        let (tx, mut rx) = mpsc::channel(16);
        hub.enqueue(1, "one".into(), input(), "control".into(), tx.clone(), 8).unwrap();
        hub.enqueue(1, "two".into(), input(), "control".into(), tx, 8).unwrap();
        for _ in 0..4 { rx.recv().await.unwrap(); }
        assert!(!hub.cancel(2, Some("two"), None));
        assert!(!hub.cancel(1, Some("one"), Some(99)));
        assert!(hub.cancel(2, Some("two"), Some(1)));
        assert!(matches!(rx.recv().await.unwrap().message, Message::ControlTextReply(ControlTextReply { turn_id: Some(1), kind: ControlTextReplyKind::Error, code: Some(code), .. }) if code == "cancelled"));
        assert!(matches!(rx.recv().await.unwrap().message, Message::ControlTurnEvent(ControlTurnEvent { turn_id: 1, kind: ControlTurnEventKind::Cancelled, .. })));
        assert!(hub.cancel(1, Some("two"), None));
        assert!(matches!(rx.recv().await.unwrap().message, Message::ControlTextReply(ControlTextReply { turn_id: Some(2), kind: ControlTextReplyKind::Error, .. })));
        assert!(matches!(rx.recv().await.unwrap().message, Message::ControlTurnEvent(ControlTurnEvent { turn_id: 2, kind: ControlTurnEventKind::Cancelled, .. })));
    }
}
