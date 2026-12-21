//! In-memory desktop confirmation and session lifecycle. Call the expiry methods
//! regularly and deliver their events; authorization also rejects stale sessions.
use std::{collections::HashMap, time::{Duration, Instant}};
use sha2::{Digest, Sha256};

const PENDING_LIMIT: Duration = Duration::from_secs(120);
const IDLE_LIMIT: Duration = Duration::from_secs(1800);
pub type RequestId = u64;
pub type SessionId = u64;

#[derive(Debug, PartialEq, Eq)]
pub enum Error { Busy, NoRequest, NoSession, Forbidden, RandomUnavailable }
#[derive(Debug, PartialEq, Eq)]
pub enum CloseReason { Done, EmergencyStop, Expired }
#[derive(PartialEq, Eq)]
pub enum Event {
    Requested { node: String, request_id: RequestId, controller_label: String, actor_kind: String },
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
            Self::Denied { node, request_id } => f.debug_struct("Denied").field("node", node).field("request_id", request_id).finish(),
            Self::TimedOut { node, request_id } => f.debug_struct("TimedOut").field("node", node).field("request_id", request_id).finish(),
            Self::Closed { node, session_id, reason } => f.debug_struct("Closed").field("node", node).field("session_id", session_id).field("reason", reason).finish(),
        }
    }
}

enum State {
    Pending { id: RequestId, since: Instant, controller: String },
    Active { id: SessionId, hash: [u8; 32], since: Instant, last_activity: Instant, controller: String, running_execs: usize },
}
pub struct DesktopSessions { nodes: HashMap<String, State>, next_id: u64, idle_limit: Duration, pending_limit: Duration }

impl Default for DesktopSessions {
    fn default() -> Self { Self { nodes: HashMap::new(), next_id: 0, idle_limit: IDLE_LIMIT, pending_limit: PENDING_LIMIT } }
}

impl DesktopSessions {
    pub fn set_idle_limit(&mut self, limit: Duration) { assert!(!limit.is_zero()); self.idle_limit = limit; }
    pub fn set_pending_limit(&mut self, limit: Duration) { assert!(!limit.is_zero()); self.pending_limit = limit; }
    pub fn pending_limit(&self) -> Duration { self.pending_limit }
    fn next_id(&mut self) -> u64 {
        self.next_id = self.next_id.checked_add(1).expect("desktop ID space exhausted");
        self.next_id
    }
    pub fn request(&mut self, node: &str, controller_label: &str, actor_kind: &str, now: Instant) -> Result<(RequestId, Event), Error> {
        if self.nodes.contains_key(node) { return Err(Error::Busy); }
        let id = self.next_id();
        let controller_label: String = controller_label.chars().take(200).collect();
        self.nodes.insert(node.into(), State::Pending { id, since: now, controller: controller_label.clone() });
        Ok((id, Event::Requested { node: node.into(), request_id: id, controller_label, actor_kind: actor_kind.into() }))
    }
    pub fn answer(&mut self, request_id: RequestId, accept: bool, now: Instant) -> Result<Event, Error> {
        let (node, since, controller) = self.nodes.iter().find_map(|(node, state)| match state {
            State::Pending { id, since, controller } if *id == request_id => Some((node.clone(), *since, controller.clone())), _ => None,
        }).ok_or(Error::NoRequest)?;
        if now.saturating_duration_since(since) > self.pending_limit {
            self.nodes.remove(&node);
            return Ok(Event::TimedOut { node, request_id });
        }
        if !accept {
            self.nodes.remove(&node);
            return Ok(Event::Denied { node, request_id });
        }
        let mut bytes = [0u8; 16];
        getrandom::fill(&mut bytes).map_err(|_| Error::RandomUnavailable)?;
        let token: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        let hash = Sha256::digest(token.as_bytes()).into();
        let id = self.next_id();
        self.nodes.insert(node.clone(), State::Active { id, hash, since: now, last_activity: now, controller, running_execs: 0 });
        Ok(Event::Accepted { node, request_id, session_id: id, token })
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
                State::Pending { id, since, controller } => pending.push(nova_proto::ControlDesktopPending { request_id: *id, node: node.clone(), controller: controller.clone(), expires_ms: stamp(*since + self.pending_limit) }),
                State::Active { since, last_activity, controller, .. } => active.push(nova_proto::ControlDesktopActive { node: node.clone(), controller: controller.clone(), since_ms: stamp(*since), idle_expires_ms: stamp(*last_activity + self.idle_limit) }),
            }
        }
        pending.sort_by(|a, b| a.node.cmp(&b.node));
        active.sort_by(|a, b| a.node.cmp(&b.node));
        nova_proto::ControlDesktopChanged { pending, active }
    }
    pub fn expire_pending(&mut self, now: Instant) -> Vec<Event> {
        let expired: Vec<_> = self.nodes.iter().filter_map(|(node, state)| match state {
            State::Pending { id, since, .. } if now.saturating_duration_since(*since) > self.pending_limit => Some((node.clone(), *id)), _ => None,
        }).collect();
        expired.into_iter().map(|(node, request_id)| { self.nodes.remove(&node); Event::TimedOut { node, request_id } }).collect()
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
        Ok(Event::Closed { node: node.into(), session_id, reason: CloseReason::Done })
    }
    /// A stop cancels pending confirmations as well as terminating active sessions.
    pub fn emergency_stop(&mut self, node: Option<&str>) -> Vec<Event> {
        let nodes: Vec<_> = self.nodes.keys().filter(|n| node.is_none_or(|target| n.as_str() == target)).cloned().collect();
        nodes.into_iter().map(|node| match self.nodes.remove(&node).unwrap() {
            State::Active { id, .. } => Event::Closed { node, session_id: id, reason: CloseReason::EmergencyStop },
            State::Pending { id, .. } => Event::Denied { node, request_id: id },
        }).collect()
    }
    pub fn expire_idle(&mut self, now: Instant) -> Vec<Event> {
        let expired: Vec<_> = self.nodes.iter().filter_map(|(node, state)| match state {
            State::Active { id, last_activity, running_execs, .. } if *running_execs == 0 && now.saturating_duration_since(*last_activity) > self.idle_limit => Some((node.clone(), *id)), _ => None,
        }).collect();
        expired.into_iter().map(|(node, session_id)| { self.nodes.remove(&node); Event::Closed { node, session_id, reason: CloseReason::Expired } }).collect()
    }
}

#[cfg(test)]
mod tests {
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
