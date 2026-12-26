//! In-memory desktop confirmation and session lifecycle. Call the expiry methods
//! regularly and deliver their events; authorization also rejects stale sessions.
use std::{collections::{HashMap, VecDeque}, time::{Duration, Instant, SystemTime}};
use sha2::{Digest, Sha256};

const PENDING_LIMIT: Duration = Duration::from_secs(120);
const IDLE_LIMIT: Duration = Duration::from_secs(1800);
pub const PERMISSION_LIMIT: Duration = Duration::from_secs(1800);

pub struct Permissions {
    entries: HashMap<(String, String), (String, Instant, SystemTime)>,
    limit: Duration,
}

impl Default for Permissions {
    fn default() -> Self { Self::new(PERMISSION_LIMIT) }
}

impl Permissions {
    pub fn new(limit: Duration) -> Self { Self { entries: HashMap::new(), limit } }
    pub fn grant(&mut self, device: &str, node: &str, approver: &str, now: Instant, wall: SystemTime) {
        self.entries.insert((device.into(), node.into()), (approver.into(), now, wall));
    }
    pub fn valid(&self, device: &str, node: &str, now: Instant, wall: SystemTime) -> Option<&str> {
        self.entries.get(&(device.into(), node.into()))
            .filter(|(_, granted, at)| now.saturating_duration_since(*granted) <= self.limit
                && wall.duration_since(*at).is_ok_and(|elapsed| elapsed <= self.limit))
            .map(|(approver, _, _)| approver.as_str())
    }
    pub fn revoke_node(&mut self, node: &str) {
        self.entries.retain(|(_, entry_node), _| entry_node != node);
    }
    pub fn revoke_where(&mut self, predicate: impl Fn(&str, &str, &str) -> bool) {
        self.entries.retain(|(device, node), (approver, _, _)| !predicate(device, node, approver));
    }
    pub fn prune(&mut self, now: Instant, wall: SystemTime) {
        self.entries.retain(|_, (_, granted, at)| now.saturating_duration_since(*granted) <= self.limit
            && wall.duration_since(*at).is_ok_and(|elapsed| elapsed <= self.limit));
    }
}
pub type RequestId = u64;
pub type SessionId = u64;

#[derive(Debug, PartialEq, Eq)]
pub enum Error { Busy, NoRequest, NoSession, Forbidden, RandomUnavailable }
#[derive(Debug, PartialEq, Eq)]
pub enum CloseReason { Done, EmergencyStop, Expired }
#[derive(PartialEq, Eq)]
pub enum Event {
    Requested { node: String, request_id: RequestId, controller_label: String, actor_kind: String },
    Queued { node: String, request_id: RequestId, position: usize },
    Cancelled { node: String, request_id: RequestId },
    Accepted { node: String, request_id: RequestId, session_id: SessionId, token: String },
    Denied { node: String, request_id: RequestId },
    TimedOut { node: String, request_id: RequestId },
    Closed { node: String, session_id: SessionId, reason: CloseReason },
}
// Tokens must not accidentally enter logs through event debugging.
impl std::fmt::Debug for Event {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Accepted { node, request_id, session_id, .. } => f.debug_struct("Accepted").field("node", node).field("request_id", request_id).field("session_id", session_id).field("token", &"[redacted]").finish(),
            Self::Requested { node, request_id, controller_label, actor_kind } => f.debug_struct("Requested").field("node", node).field("request_id", request_id).field("controller_label", controller_label).field("actor_kind", actor_kind).finish(),
            Self::Queued { node, request_id, position } => f.debug_struct("Queued").field("node", node).field("request_id", request_id).field("position", position).finish(),
            Self::Cancelled { node, request_id } => f.debug_struct("Cancelled").field("node", node).field("request_id", request_id).finish(),
            Self::Denied { node, request_id } => f.debug_struct("Denied").field("node", node).field("request_id", request_id).finish(),
            Self::TimedOut { node, request_id } => f.debug_struct("TimedOut").field("node", node).field("request_id", request_id).finish(),
            Self::Closed { node, session_id, reason } => f.debug_struct("Closed").field("node", node).field("session_id", session_id).field("reason", reason).finish(),
        }
    }
}

enum State {
    Pending { id: RequestId, since: Instant, controller: String, owner_turn: Option<u64> },
    Active {
        id: SessionId, hash: [u8; 32], since: Instant, last_activity: Instant,
        controller: String, running_execs: usize, owner_turn: Option<u64>,
    },
}
pub struct QueueEntry {
    pub ticket: RequestId, pub node: String, pub controller: String, pub actor_kind: String,
    pub since: Instant, pub owner_turn: Option<u64>,
}
pub struct DesktopSessions { nodes: HashMap<String, State>, queues: HashMap<String, VecDeque<QueueEntry>>, openers: HashMap<u64, String>, promotions: Vec<Event>, next_id: u64, idle_limit: Duration, pending_limit: Duration }

impl Default for DesktopSessions {
    fn default() -> Self { Self { nodes: HashMap::new(), queues: HashMap::new(), openers: HashMap::new(), promotions: Vec::new(), next_id: 0, idle_limit: IDLE_LIMIT, pending_limit: PENDING_LIMIT } }
}

impl DesktopSessions {
    pub fn set_opener(&mut self, ticket: RequestId, actor: &str) { self.openers.insert(ticket, actor.into()); }
    pub fn opener(&self, id: u64) -> Option<&str> { self.openers.get(&id).map(String::as_str) }
    pub fn set_idle_limit(&mut self, limit: Duration) { assert!(!limit.is_zero()); self.idle_limit = limit; }
    pub fn set_pending_limit(&mut self, limit: Duration) { assert!(!limit.is_zero()); self.pending_limit = limit; }
    pub fn pending_limit(&self) -> Duration { self.pending_limit }
    fn next_id(&mut self) -> u64 {
        self.next_id = self.next_id.checked_add(1).expect("desktop ID space exhausted");
        self.next_id
    }
    pub fn request(&mut self, node: &str, controller_label: &str, actor_kind: &str, now: Instant) -> Result<(RequestId, Event), Error> {
        if self.nodes.contains_key(node) { return Err(Error::Busy); }
        self.request_or_queue(node, controller_label, actor_kind, now)
    }
    pub fn request_or_queue(&mut self, node: &str, controller_label: &str, actor_kind: &str, now: Instant) -> Result<(RequestId, Event), Error> {
        self.request_or_queue_owned(node, controller_label, actor_kind, None, now)
    }
    pub fn request_or_queue_owned(
        &mut self, node: &str, controller_label: &str, actor_kind: &str,
        owner_turn: Option<u64>, now: Instant,
    ) -> Result<(RequestId, Event), Error> {
        let id = self.next_id();
        let controller_label: String = controller_label.chars().take(200).collect();
        if self.nodes.contains_key(node) {
            let queue = self.queues.entry(node.into()).or_default();
            queue.push_back(QueueEntry {
                ticket: id, node: node.into(), controller: controller_label,
                actor_kind: actor_kind.into(), since: now, owner_turn,
            });
            return Ok((id, Event::Queued { node: node.into(), request_id: id, position: queue.len() }));
        }
        self.nodes.insert(node.into(), State::Pending {
            id, since: now, controller: controller_label.clone(), owner_turn,
        });
        Ok((id, Event::Requested { node: node.into(), request_id: id, controller_label, actor_kind: actor_kind.into() }))
    }
    fn promote(&mut self, node: &str, now: Instant) {
        let entry = self.queues.get_mut(node).and_then(VecDeque::pop_front);
        if self.queues.get(node).is_some_and(VecDeque::is_empty) { self.queues.remove(node); }
        if let Some(entry) = entry {
            self.nodes.insert(node.into(), State::Pending {
                id: entry.ticket, since: now, controller: entry.controller.clone(),
                owner_turn: entry.owner_turn,
            });
            self.promotions.push(Event::Requested { node: node.into(), request_id: entry.ticket, controller_label: entry.controller, actor_kind: entry.actor_kind });
        }
    }
    pub fn take_promotions(&mut self) -> Vec<Event> { std::mem::take(&mut self.promotions) }
    pub fn queue(&self) -> Vec<(&QueueEntry, usize)> {
        let mut entries: Vec<_> = self.queues.values().flat_map(|queue| queue.iter().enumerate().map(|(i, entry)| (entry, i + 1))).collect();
        entries.sort_by(|a, b| a.0.node.cmp(&b.0.node).then(a.1.cmp(&b.1)));
        entries
    }
    pub fn dequeue(&mut self, ticket: RequestId) -> Result<Event, Error> {
        let node = self.queues.iter().find_map(|(node, queue)| queue.iter().any(|entry| entry.ticket == ticket).then(|| node.clone())).ok_or(Error::NoRequest)?;
        let queue = self.queues.get_mut(&node).unwrap();
        let index = queue.iter().position(|entry| entry.ticket == ticket).unwrap();
        queue.remove(index);
        if queue.is_empty() { self.queues.remove(&node); }
        Ok(Event::Cancelled { node, request_id: ticket })
    }
    pub fn answer(&mut self, request_id: RequestId, accept: bool, now: Instant) -> Result<Event, Error> {
        let (node, since, controller, owner_turn) = self.nodes.iter().find_map(|(node, state)| {
            match state {
                State::Pending { id, since, controller, owner_turn } if *id == request_id => {
                    Some((node.clone(), *since, controller.clone(), *owner_turn))
                }
                _ => None,
            }
        }).ok_or(Error::NoRequest)?;
        if now.saturating_duration_since(since) > self.pending_limit {
            self.openers.remove(&request_id);
            self.nodes.remove(&node);
            self.promote(&node, now);
            return Ok(Event::TimedOut { node, request_id });
        }
        if !accept {
            self.openers.remove(&request_id);
            self.nodes.remove(&node);
            self.promote(&node, now);
            return Ok(Event::Denied { node, request_id });
        }
        let mut bytes = [0u8; 16];
        getrandom::fill(&mut bytes).map_err(|_| Error::RandomUnavailable)?;
        let token: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        let hash = Sha256::digest(token.as_bytes()).into();
        let id = self.next_id();
        if let Some(actor) = self.openers.remove(&request_id) { self.openers.insert(id, actor); }
        self.nodes.insert(node.clone(), State::Active {
            id, hash, since: now, last_activity: now, controller, running_execs: 0, owner_turn,
        });
        Ok(Event::Accepted { node, request_id, session_id: id, token })
    }
    /// `None` is a trusted caller; `Some(turn)` an untrusted caller during that turn.
    pub fn owned_by(&self, node: &str, turn: Option<u64>) -> bool {
        matches!(self.nodes.get(node), Some(State::Active { owner_turn, .. })
            if turn.is_none() || *owner_turn == turn)
    }
    pub fn ticket_owned_by(&self, ticket: RequestId, turn: Option<u64>) -> bool {
        let pending = self.nodes.values().any(|state| {
            matches!(state, State::Pending { id, owner_turn, .. }
                if *id == ticket && (turn.is_none() || *owner_turn == turn))
        });
        pending || self.queues.values().flatten().any(|entry| {
            entry.ticket == ticket && (turn.is_none() || entry.owner_turn == turn)
        })
    }
    /// Ends everything opened by an untrusted turn.
    pub fn close_owned(&mut self, turn: u64, now: Instant) -> Vec<Event> {
        self.close_matching(|_, owner| owner == Some(turn), now)
    }
    /// Ends owned requests and sessions other than the currently running turn.
    pub fn close_orphans(&mut self, running: Option<u64>, now: Instant) -> Vec<Event> {
        self.close_matching(|_, owner| owner.is_some() && owner != running, now)
    }
    pub fn close_distrusted(&mut self, trusted: impl Fn(&str) -> bool, now: Instant) -> Vec<Event> {
        let ids: std::collections::HashSet<_> = self.openers.iter()
            .filter_map(|(id, actor)| (!trusted(actor)).then_some(*id)).collect();
        self.openers.retain(|id, _| !ids.contains(id) && (
            self.nodes.values().any(|state| match state {
                State::Pending { id: current, .. } | State::Active { id: current, .. } => id == current,
            }) || self.queues.values().flatten().any(|entry| entry.ticket == *id)));
        self.close_matching(|id, _| ids.contains(&id), now)
    }
    fn close_matching(&mut self, matches: impl Fn(u64, Option<u64>) -> bool, now: Instant) -> Vec<Event> {
        let mut events = Vec::new();
        let queued: Vec<_> = self.queues.values().flatten()
            .filter(|entry| matches(entry.ticket, entry.owner_turn))
            .map(|entry| entry.ticket).collect();
        for ticket in queued {
            events.push(self.dequeue(ticket).expect("queued ticket exists"));
        }
        let nodes: Vec<_> = self.nodes.iter().filter_map(|(node, state)| {
            let (id, owner) = match state {
                State::Pending { id, owner_turn, .. } | State::Active { id, owner_turn, .. } => (id, owner_turn),
            };
            matches(*id, *owner).then(|| node.clone())
        }).collect();
        for node in nodes {
            let event = match self.nodes.remove(&node).expect("owned node exists") {
                State::Pending { id, .. } => Event::Cancelled { node: node.clone(), request_id: id },
                State::Active { id, .. } => Event::Closed {
                    node: node.clone(), session_id: id, reason: CloseReason::Done,
                },
            };
            events.push(event);
            self.promote(&node, now);
        }
        events
    }
    /// Verify the exact active generation without refreshing its idle deadline.
    pub fn is_active(&self, node: &str, session_id: SessionId, now: Instant) -> bool {
        matches!(self.nodes.get(node), Some(State::Active { id, last_activity, running_execs, .. }) if *id == session_id && (*running_execs > 0 || now.saturating_duration_since(*last_activity) <= self.idle_limit))
    }
    /// Public snapshots never contain the token or its hash.
    pub fn list(&self) -> (Vec<(String, RequestId)>, Vec<(String, SessionId)>) {
        let mut pending = Vec::new();
        let mut active = Vec::new();
        for (node, state) in &self.nodes {
            match state {
                State::Pending { id, .. } => pending.push((node.clone(), *id)),
                State::Active { id, .. } => active.push((node.clone(), *id)),
            }
        }
        pending.sort();
        active.sort();
        (pending, active)
    }
    /// Snapshot timestamps are Unix milliseconds, derived from the monotonic deadlines.
    pub fn snapshot(&self) -> nova_proto::ControlDesktopChanged {
        let now = Instant::now();
        let wall = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis().min(u64::MAX as u128) as u64;
        let stamp = |instant: Instant| -> u64 {
            if instant >= now { wall.saturating_add(instant.duration_since(now).as_millis().min(u64::MAX as u128) as u64) }
            else { wall.saturating_sub(now.duration_since(instant).as_millis().min(u64::MAX as u128) as u64) }
        };
        let mut pending = Vec::new();
        let mut active = Vec::new();
        for (node, state) in &self.nodes {
            match state {
                State::Pending { id, since, controller, .. } => pending.push(nova_proto::ControlDesktopPending { request_id: *id, node: node.clone(), controller: controller.clone(), expires_ms: stamp(*since + self.pending_limit) }),
                State::Active { since, last_activity, controller, .. } => active.push(nova_proto::ControlDesktopActive { node: node.clone(), controller: controller.clone(), since_ms: stamp(*since), idle_expires_ms: stamp(*last_activity + self.idle_limit) }),
            }
        }
        pending.sort_by(|a, b| a.node.cmp(&b.node));
        active.sort_by(|a, b| a.node.cmp(&b.node));
        let queue = self.queue().into_iter().map(|(entry, position)| nova_proto::ControlDesktopQueue { queue_id: entry.ticket, node: entry.node.clone(), controller: entry.controller.clone(), position, since_ms: stamp(entry.since) }).collect();
        nova_proto::ControlDesktopChanged { pending, active, queue }
    }
    pub fn expire_pending(&mut self, now: Instant) -> Vec<Event> {
        let expired: Vec<_> = self.nodes.iter().filter_map(|(node, state)| match state {
            State::Pending { id, since, .. } if now.saturating_duration_since(*since) > self.pending_limit => Some((node.clone(), *id)), _ => None,
        }).collect();
        expired.into_iter().map(|(node, request_id)| { self.nodes.remove(&node); self.promote(&node, now); Event::TimedOut { node, request_id } }).collect()
    }
    pub fn authorize(&mut self, node: &str, token: Option<&str>, now: Instant) -> Result<SessionId, Error> {
        match self.nodes.get_mut(node) {
            Some(State::Active { id, hash, last_activity, running_execs, .. }) if *running_execs > 0 || now.saturating_duration_since(*last_activity) <= self.idle_limit => {
                let token = token.ok_or(Error::Forbidden)?;
                let candidate: [u8; 32] = Sha256::digest(token.as_bytes()).into();
                // Black-box each accumulated comparison to avoid optimization into an early exit.
                let mut difference = 0u8;
                for (a, b) in hash.iter().zip(candidate.iter()) {
                    difference = std::hint::black_box(difference | (a ^ b));
                }
                if difference != 0 { return Err(Error::Forbidden); }
                *last_activity = now.max(*last_activity);
                Ok(*id)
            }
            _ => Err(Error::NoSession),
        }
    }
    pub fn authorize_exec(&mut self, node: &str, token: Option<&str>, now: Instant) -> Result<SessionId, Error> {
        self.authorize(node, token, now)
    }
    pub fn begin_exec(&mut self, node: &str, token: Option<&str>, now: Instant) -> Result<SessionId, Error> {
        let session = self.authorize(node, token, now)?;
        if let Some(State::Active { running_execs, .. }) = self.nodes.get_mut(node) { *running_execs += 1; }
        Ok(session)
    }
    pub fn end_exec(&mut self, node: &str, session: SessionId, now: Instant) {
        if let Some(State::Active { id, running_execs, last_activity, .. }) = self.nodes.get_mut(node) {
            if *id == session && *running_execs > 0 { *running_execs -= 1; *last_activity = now.max(*last_activity); }
        }
    }
    pub fn close(&mut self, node: &str, token: Option<&str>, now: Instant) -> Result<Event, Error> {
        let session_id = self.authorize(node, token, now)?;
        self.nodes.remove(node);
        self.promote(node, now);
        Ok(Event::Closed { node: node.into(), session_id, reason: CloseReason::Done })
    }
    /// End an active session without disturbing pending requests or the offline queue.
    pub fn close_disconnected(&mut self, node: &str) -> Option<Event> {
        let Some(State::Active { id, .. }) = self.nodes.get(node) else { return None };
        let session_id = *id;
        self.nodes.remove(node);
        Some(Event::Closed { node: node.into(), session_id, reason: CloseReason::Done })
    }
    pub fn promote_connected(&mut self, node: &str, now: Instant) {
        if !self.nodes.contains_key(node) {
            self.promote(node, now);
        }
    }
    /// A stop cancels pending confirmations as well as terminating active sessions.
    pub fn emergency_stop(&mut self, node: Option<&str>) -> Vec<Event> {
        let nodes: Vec<_> = self.nodes.keys().filter(|n| node.is_none_or(|target| n.as_str() == target)).cloned().collect();
        let mut events: Vec<_> = nodes.into_iter().map(|node| match self.nodes.remove(&node).unwrap() {
            State::Active { id, .. } => Event::Closed { node, session_id: id, reason: CloseReason::EmergencyStop },
            State::Pending { id, .. } => Event::Denied { node, request_id: id },
        }).collect();
        let queued_nodes: Vec<_> = self.queues.keys().filter(|n| node.is_none_or(|target| n.as_str() == target)).cloned().collect();
        for node in queued_nodes { if let Some(queue) = self.queues.remove(&node) { events.extend(queue.into_iter().map(|entry| Event::Cancelled { node: node.clone(), request_id: entry.ticket })); } }
        events
    }
    pub fn expire_idle(&mut self, now: Instant) -> Vec<Event> {
        let expired: Vec<_> = self.nodes.iter().filter_map(|(node, state)| match state {
            State::Active { id, last_activity, running_execs, .. } if *running_execs == 0 && now.saturating_duration_since(*last_activity) > self.idle_limit => Some((node.clone(), *id)), _ => None,
        }).collect();
        expired.into_iter().map(|(node, session_id)| { self.nodes.remove(&node); self.promote(&node, now); Event::Closed { node, session_id, reason: CloseReason::Expired } }).collect()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn desktop_permission_requires_both_clocks() {
        let mono = Instant::now();
        let wall = std::time::SystemTime::now();
        let mut permissions = Permissions::new(Duration::from_secs(2));
        permissions.grant("phone", "pc", "operator", mono, wall);
        assert_eq!(permissions.valid("phone", "pc", mono, wall + Duration::from_secs(2)), Some("operator"));
        assert_eq!(permissions.valid("phone", "pc", mono, wall + Duration::from_secs(3)), None);
        assert_eq!(permissions.valid("phone", "pc", mono, wall - Duration::from_secs(1)), None);
        assert_eq!(permissions.valid("phone", "pc", mono + Duration::from_secs(3), wall), None);
        permissions.prune(mono, wall - Duration::from_secs(1));
        assert_eq!(permissions.valid("phone", "pc", mono, wall), None);
    }

    #[test]
    fn standing_permission_boundaries_and_revocation() {
        use super::*;
        let now = Instant::now();
        let wall = SystemTime::now();
        let mut permissions = Permissions::new(Duration::from_secs(10));
        permissions.grant("phone", "pc", "control:owner", now, wall);
        assert_eq!(permissions.valid("phone", "pc", now, wall), Some("control:owner"));
        assert_eq!(permissions.valid("other", "pc", now, wall), None);
        assert_eq!(permissions.valid("phone", "other", now, wall), None);
        assert_eq!(permissions.valid("phone", "pc", now + Duration::from_secs(10), wall), Some("control:owner"));
        assert_eq!(permissions.valid("phone", "pc", now + Duration::from_secs(11), wall), None);
        permissions.prune(now + Duration::from_secs(11), wall);
        assert_eq!(permissions.valid("phone", "pc", now, wall), None);
        permissions.grant("phone", "pc", "control:owner", now, wall);
        permissions.revoke_where(|device, _, approver| device == "phone" && approver == "control:owner");
        assert_eq!(permissions.valid("phone", "pc", now, wall), None);
        permissions.grant("phone", "pc", "operator", now, wall);
        permissions.revoke_node("pc");
        assert_eq!(permissions.valid("phone", "pc", now, wall), None);
    }
    use super::*;
    use std::time::{Duration, Instant};

    fn accepted(s: &mut DesktopSessions, node: &str, now: Instant) -> (SessionId, String) {
        let (id, _) = s.request(node, "controller", "mcp", now).unwrap();
        match s.answer(id, true, now).unwrap() {
            Event::Accepted { session_id, token, .. } => (session_id, token),
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn close_distrusted_removes_all_states_and_preserves_others() {
        let now = Instant::now();
        let mut s = DesktopSessions::default();
        let (active, _) = s.request_or_queue("a", "a", "mcp", now).unwrap();
        s.set_opener(active, "bad");
        let session = match s.answer(active, true, now).unwrap() {
            Event::Accepted { session_id, .. } => session_id,
            _ => panic!("expected accepted"),
        };
        let (queued, _) = s.request_or_queue("a", "q", "mcp", now).unwrap();
        s.set_opener(queued, "bad");
        let (pending, _) = s.request_or_queue("b", "b", "mcp", now).unwrap();
        s.set_opener(pending, "bad");
        let (good, _) = s.request_or_queue("a", "good", "mcp", now).unwrap();
        s.set_opener(good, "good");
        let (operator, _) = s.request_or_queue("c", "operator", "operator", now).unwrap();
        let events = s.close_distrusted(|actor| actor == "good", now);
        assert!(events.contains(&Event::Closed {
            node: "a".into(), session_id: session, reason: CloseReason::Done,
        }));
        assert!(events.contains(&Event::Cancelled { node: "a".into(), request_id: queued }));
        assert!(events.contains(&Event::Cancelled { node: "b".into(), request_id: pending }));
        assert!(s.ticket_owned_by(good, None));
        assert!(s.ticket_owned_by(operator, None));
        assert_eq!(s.opener(good), Some("good"));
    }

    #[test]
    fn close_orphans_preserves_running_and_trusted_sessions() {
        let now = Instant::now();
        let mut sessions = DesktopSessions::default();
        let (trusted, _) = sessions.request_or_queue_owned("a", "trusted", "mcp", None, now)
            .unwrap();
        let (old, _) = sessions.request_or_queue_owned("b", "old", "mcp", Some(1), now).unwrap();
        let (running, _) = sessions.request_or_queue_owned("c", "running", "mcp", Some(2), now)
            .unwrap();
        let (queued, _) = sessions.request_or_queue_owned("a", "old", "mcp", Some(1), now).unwrap();
        let (active, _) = sessions.request_or_queue_owned("d", "old", "mcp", Some(3), now).unwrap();
        let session = match sessions.answer(active, true, now).unwrap() {
            Event::Accepted { session_id, .. } => session_id,
            other => panic!("expected accepted, got {other:?}"),
        };
        let events = sessions.close_orphans(Some(2), now);
        assert_eq!(events.len(), 3);
        assert!(events.contains(&Event::Closed {
            node: "d".into(), session_id: session, reason: CloseReason::Done,
        }));
        assert!(events.contains(&Event::Cancelled { node: "b".into(), request_id: old }));
        assert!(events.contains(&Event::Cancelled { node: "a".into(), request_id: queued }));
        assert!(sessions.ticket_owned_by(trusted, None));
        assert!(sessions.ticket_owned_by(running, Some(2)));
        assert_eq!(sessions.close_orphans(None, now), vec![Event::Cancelled {
            node: "c".into(), request_id: running,
        }]);
        assert!(sessions.ticket_owned_by(trusted, None));
    }

    #[test]
    fn ownership_survives_queue_promotion_and_answer() {
        let now = Instant::now();
        let mut s = DesktopSessions::default();
        let (first, _) = s.request_or_queue_owned("a", "one", "mcp", None, now).unwrap();
        let (second, _) = s.request_or_queue_owned("a", "two", "mcp", Some(7), now).unwrap();
        assert!(s.ticket_owned_by(first, None));
        assert!(!s.ticket_owned_by(first, Some(7)));
        assert!(s.ticket_owned_by(second, None));
        assert!(s.ticket_owned_by(second, Some(7)));
        assert!(!s.ticket_owned_by(second, Some(8)));
        assert!(!s.owned_by("a", None));
        s.answer(first, false, now).unwrap();
        assert!(s.ticket_owned_by(second, Some(7)));
        s.answer(second, true, now).unwrap();
        assert!(!s.ticket_owned_by(second, None));
        assert!(s.owned_by("a", None));
        assert!(s.owned_by("a", Some(7)));
        assert!(!s.owned_by("a", Some(8)));
        assert!(!s.owned_by("missing", None));
    }

    #[test]
    fn close_owned_removes_only_turn_and_promotes_remaining_queue() {
        let now = Instant::now();
        let mut s = DesktopSessions::default();
        let (active, _) = s.request_or_queue_owned("a", "a", "mcp", Some(1), now).unwrap();
        let session = match s.answer(active, true, now).unwrap() {
            Event::Accepted { session_id, .. } => session_id,
            _ => panic!("expected accepted"),
        };
        let (pending, _) = s.request_or_queue_owned("b", "b", "mcp", Some(1), now).unwrap();
        let (a_own, _) = s.request_or_queue_owned("a", "a1", "mcp", Some(1), now).unwrap();
        let (a_other, _) = s.request_or_queue_owned("a", "a2", "mcp", Some(2), now).unwrap();
        let (b_other, _) = s.request_or_queue_owned("b", "b2", "mcp", Some(2), now).unwrap();
        let (b_own, _) = s.request_or_queue_owned("b", "b1", "mcp", Some(1), now).unwrap();
        let events = s.close_owned(1, now);
        assert_eq!(events.len(), 4);
        assert!(events.contains(&Event::Closed {
            node: "a".into(), session_id: session, reason: CloseReason::Done,
        }));
        for (node, id) in [("b", pending), ("a", a_own), ("b", b_own)] {
            assert!(events.contains(&Event::Cancelled { node: node.into(), request_id: id }));
        }
        assert_eq!(s.list().0, vec![("a".into(), a_other), ("b".into(), b_other)]);
        assert!(s.queue().is_empty());
        let promotions = s.take_promotions();
        assert_eq!(promotions.len(), 2);
        for id in [a_other, b_other] {
            assert!(promotions.iter().any(|event| {
                matches!(event, Event::Requested { request_id, .. } if *request_id == id)
            }));
        }
        assert!(s.ticket_owned_by(a_other, Some(2)));
        assert!(s.ticket_owned_by(b_other, Some(2)));
        assert!(s.close_owned(1, now).is_empty());
    }

    #[test]
    fn request_accept_deny_timeout_and_label() {
        let now = Instant::now();
        let mut s = DesktopSessions::default();
        let label = "é".repeat(201);
        let (id, event) = s.request("a", &label, "mcp", now).unwrap();
        assert!(matches!(event, Event::Requested { controller_label, actor_kind, .. } if controller_label == "é".repeat(200) && actor_kind == "mcp"));
        assert!(matches!(s.answer(id, false, now).unwrap(), Event::Denied { request_id, .. } if request_id == id));
        let (id, _) = s.request("a", "x", "mcp", now).unwrap();
        assert!(s.expire_pending(now + Duration::from_secs(120)).is_empty());
        assert!(matches!(s.expire_pending(now + Duration::from_secs(121)).as_slice(), [Event::TimedOut { request_id, .. }] if *request_id == id));
        assert_eq!(s.answer(id, true, now), Err(Error::NoRequest));
        let (id, _) = s.request("a", "x", "mcp", now).unwrap();
        assert!(matches!(s.answer(id, true, now).unwrap(), Event::Accepted { request_id, ref token, .. } if request_id == id && token.len() == 32 && token.chars().all(|c| c.is_ascii_hexdigit())));
    }

    #[test]
    fn queued_requests_promote_fifo_after_denial() {
        let now = Instant::now();
        let mut s = DesktopSessions::default();
        let (first, _) = s.request("a", "one", "mcp", now).unwrap();
        let (second, _) = s.request_or_queue("a", "two", "mcp", now).unwrap();
        let (third, _) = s.request_or_queue("a", "three", "mcp", now).unwrap();
        assert_eq!(s.list().0, vec![("a".into(), first)]);
        assert!(matches!(s.answer(first, false, now).unwrap(), Event::Denied { .. }));
        assert_eq!(s.list().0, vec![("a".into(), second)]);
        assert!(matches!(s.answer(second, false, now).unwrap(), Event::Denied { .. }));
        assert_eq!(s.list().0, vec![("a".into(), third)]);
    }

    #[test]
    fn queue_positions_dequeue_and_stop_are_per_node() {
        let now = Instant::now();
        let mut s = DesktopSessions::default();
        let _ = s.request("a", "one", "mcp", now).unwrap();
        let _ = s.request("b", "one", "mcp", now).unwrap();
        let (a, event) = s.request_or_queue("a", "two", "mcp", now).unwrap();
        assert!(matches!(event, Event::Queued { position: 1, .. }));
        let (b, event) = s.request_or_queue("a", "three", "mcp", now).unwrap();
        assert!(matches!(event, Event::Queued { position: 2, .. }));
        let (other, _) = s.request_or_queue("b", "other", "mcp", now).unwrap();
        assert!(matches!(s.dequeue(a).unwrap(), Event::Cancelled { request_id, .. } if request_id == a));
        assert_eq!(s.queue().iter().map(|(entry, pos)| (entry.ticket, *pos)).collect::<Vec<_>>(), vec![(b, 1), (other, 1)]);
        assert_eq!(s.dequeue(a), Err(Error::NoRequest));
        assert!(s.emergency_stop(Some("a")).iter().any(|e| matches!(e, Event::Cancelled { request_id, .. } if *request_id == b)));
        assert_eq!(s.queue().len(), 1);
        assert!(s.emergency_stop(None).iter().any(|e| matches!(e, Event::Cancelled { request_id, .. } if *request_id == other)));
        assert!(s.queue().is_empty());
    }

    #[test]
    fn queue_promotes_after_close_and_expirations() {
        let now = Instant::now();
        let mut s = DesktopSessions::default();
        s.set_idle_limit(Duration::from_secs(1));
        s.set_pending_limit(Duration::from_secs(1));
        let (_, token) = accepted(&mut s, "a", now);
        let (first, _) = s.request_or_queue("a", "two", "mcp", now).unwrap();
        let (second, _) = s.request_or_queue("a", "three", "mcp", now).unwrap();
        s.close("a", Some(&token), now).unwrap();
        assert!(matches!(s.take_promotions().as_slice(), [Event::Requested { request_id, .. }] if *request_id == first));
        assert!(matches!(s.expire_pending(now + Duration::from_secs(2)).as_slice(), [Event::TimedOut { request_id, .. }] if *request_id == first));
        assert!(matches!(s.take_promotions().as_slice(), [Event::Requested { request_id, .. }] if *request_id == second));
        let (_, token) = match s.answer(second, true, now + Duration::from_secs(2)).unwrap() { Event::Accepted { session_id, token, .. } => (session_id, token), _ => panic!("expected accepted") };
        let (third, _) = s.request_or_queue("a", "four", "mcp", now).unwrap();
        assert!(!token.is_empty());
        assert!(matches!(s.expire_idle(now + Duration::from_secs(4)).as_slice(), [Event::Closed { reason: CloseReason::Expired, .. }]));
        assert!(matches!(s.take_promotions().as_slice(), [Event::Requested { request_id, .. }] if *request_id == third));
    }

    #[test]
    fn one_per_node_and_token_gating() {
        let now = Instant::now();
        let mut s = DesktopSessions::default();
        let (id, _) = s.request("a", "x", "mcp", now).unwrap();
        assert_eq!(s.request("a", "x", "mcp", now), Err(Error::Busy));
        s.answer(id, false, now).unwrap();
        let (session, token) = accepted(&mut s, "a", now);
        assert_eq!(s.request("a", "x", "mcp", now), Err(Error::Busy));
        assert_eq!(s.authorize("a", None, now), Err(Error::Forbidden));
        assert_eq!(s.authorize("a", Some("wrong"), now), Err(Error::Forbidden));
        assert_eq!(s.authorize("b", Some(&token), now), Err(Error::NoSession));
        assert_eq!(s.authorize("a", Some(&token), now), Ok(session));
        assert_eq!(s.authorize_exec("a", Some("wrong"), now), Err(Error::Forbidden));
        assert_eq!(s.authorize_exec("a", Some(&token), now), Ok(session));
    }

    #[test]
    fn idle_boundary_refresh_and_close() {
        let now = Instant::now();
        let mut s = DesktopSessions::default();
        let (id, token) = accepted(&mut s, "a", now);
        assert!(s.expire_idle(now + Duration::from_secs(1800)).is_empty());
        assert_eq!(s.authorize("a", Some(&token), now + Duration::from_secs(1800)), Ok(id));
        assert!(s.expire_idle(now + Duration::from_secs(3600)).is_empty());
        assert!(matches!(s.expire_idle(now + Duration::from_secs(3601)).as_slice(), [Event::Closed { session_id, reason: CloseReason::Expired, .. }] if *session_id == id));
        let (id, token) = accepted(&mut s, "a", now);
        assert_eq!(s.close("a", None, now), Err(Error::Forbidden));
        assert!(matches!(s.close("a", Some(&token), now).unwrap(), Event::Closed { session_id, reason: CloseReason::Done, .. } if session_id == id));
        assert_eq!(s.authorize("a", Some(&token), now), Err(Error::NoSession));
    }

    #[test]
    fn emergency_single_and_all() {
        let now = Instant::now();
        let mut s = DesktopSessions::default();
        let (a, _) = accepted(&mut s, "a", now);
        let (b, token) = accepted(&mut s, "b", now);
        assert!(matches!(s.emergency_stop(Some("a")).as_slice(), [Event::Closed { session_id, reason: CloseReason::EmergencyStop, .. }] if *session_id == a));
        assert_eq!(s.authorize("b", Some(&token), now), Ok(b));
        assert!(matches!(s.emergency_stop(None).as_slice(), [Event::Closed { session_id, reason: CloseReason::EmergencyStop, .. }] if *session_id == b));
        assert_eq!(s.authorize("b", Some(&token), now), Err(Error::NoSession));
    }
}
