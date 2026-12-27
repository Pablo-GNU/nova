//! In-memory coordination for one core's pairing exchange.
use std::sync::{Arc, Mutex};
use crate::storage::PendingNode;

pub(super) type SessionKey = [u8; 32];

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Owner {
    Operator,
    Web { session: SessionKey },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Ticket(u64);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct WaitingData {
    pub request_id: String,
    pub pending: PendingNode,
    pub created_by_us: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Cleanup {
    Probing { owner: Owner },
    Waiting { owner: Owner, data: WaitingData },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Busy;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct NotFound;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CommitResult {
    Finished,
    Retry,
}

#[derive(Debug)]
enum State {
    Free,
    Probing { owner: Owner, ticket: Ticket, deadline: i64 },
    Waiting { owner: Owner, ticket: Ticket, data: WaitingData, deadline: i64 },
    Committing {
        owner: Owner,
        ticket: Ticket,
        waiting_ticket: Ticket,
        data: WaitingData,
        deadline: i64,
    },
}

#[derive(Debug)]
struct Inner {
    state: State,
    next_ticket: u64,
}

#[derive(Debug)]
pub(super) struct PairingSlot {
    inner: Mutex<Inner>,
}

impl Default for PairingSlot {
    fn default() -> Self {
        Self { inner: Mutex::new(Inner { state: State::Free, next_ticket: 0 }) }
    }
}

#[derive(Debug)]
enum GuardPhase {
    Probe,
    Commit,
}

/// Releases an abandoned probe or commit. Old guards cannot affect a later phase.
#[derive(Debug)]
pub(super) struct Guard {
    slot: Arc<PairingSlot>,
    ticket: Ticket,
    phase: GuardPhase,
}

impl Drop for Guard {
    fn drop(&mut self) {
        let mut inner = self.slot.inner.lock().unwrap_or_else(|error| error.into_inner());
        let matches = match (&inner.state, &self.phase) {
            (State::Probing { ticket, .. }, GuardPhase::Probe) => *ticket == self.ticket,
            (State::Committing { ticket, .. }, GuardPhase::Commit) => *ticket == self.ticket,
            _ => false,
        };
        if matches {
            inner.state = State::Free;
        }
    }
}

impl PairingSlot {
    /// `now` and `limit` use the same units; expiration is inclusive at the deadline.
    pub(super) fn begin_probe(
        self: &Arc<Self>,
        owner: Owner,
        now: i64,
        limit: i64,
    ) -> Result<(Ticket, Guard), Busy> {
        let mut inner = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        if !matches!(inner.state, State::Free) {
            return Err(Busy);
        }
        let next = inner.next_ticket.checked_add(1).expect("pairing tickets exhausted");
        inner.next_ticket = next;
        let ticket = Ticket(next);
        inner.state = State::Probing { owner, ticket, deadline: now.saturating_add(limit.max(0)) };
        Ok((ticket, Guard { slot: Arc::clone(self), ticket, phase: GuardPhase::Probe }))
    }

    /// A rejected completion leaves cleanup of a newly created row to its caller.
    pub(super) fn probe_done(&self, ticket: Ticket, data: Option<WaitingData>) -> bool {
        let mut inner = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        if !matches!(&inner.state, State::Probing { ticket: current, .. } if *current == ticket) {
            return false;
        }
        let State::Probing { owner, deadline, .. } =
            std::mem::replace(&mut inner.state, State::Free) else { unreachable!() };
        if let Some(data) = data {
            inner.state = State::Waiting { owner, ticket, data, deadline };
        }
        true
    }

    pub(super) fn begin_commit(
        self: &Arc<Self>,
        owner: &Owner,
        request_id: &str,
        now: i64,
    ) -> Result<(Ticket, PendingNode, Guard), NotFound> {
        let mut inner = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        if !matches!(&inner.state, State::Waiting {
            owner: current, data, deadline, ..
        } if current == owner && data.request_id == request_id && now < *deadline) {
            return Err(NotFound);
        }
        let next = inner.next_ticket.checked_add(1).expect("pairing tickets exhausted");
        inner.next_ticket = next;
        let State::Waiting { owner, ticket: waiting_ticket, data, deadline } =
            std::mem::replace(&mut inner.state, State::Free) else { unreachable!() };
        let pending = data.pending.clone();
        let ticket = Ticket(next);
        inner.state = State::Committing { owner, ticket, waiting_ticket, data, deadline };
        Ok((ticket, pending, Guard { slot: Arc::clone(self), ticket, phase: GuardPhase::Commit }))
    }

    pub(super) fn commit_done(&self, ticket: Ticket, result: CommitResult) -> bool {
        let mut inner = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        if !matches!(&inner.state, State::Committing { ticket: current, .. } if *current == ticket) {
            return false;
        }
        let State::Committing { owner, waiting_ticket, data, deadline, .. } =
            std::mem::replace(&mut inner.state, State::Free) else { unreachable!() };
        if result == CommitResult::Retry {
            inner.state = State::Waiting { owner, ticket: waiting_ticket, data, deadline };
        }
        true
    }

    pub(super) fn cancel(&self, owner: &Owner, request_id: Option<&str>) -> Option<Cleanup> {
        self.remove_if(|state| match state {
            State::Probing { owner: current, .. } => current == owner && request_id.is_none(),
            State::Waiting { owner: current, data, .. } => {
                current == owner && request_id.is_none_or(|id| id == data.request_id)
            }
            _ => false,
        })
    }

    pub(super) fn end_session(&self, session: SessionKey) -> Option<Cleanup> {
        self.cancel(&Owner::Web { session }, None)
    }

    pub(super) fn expire(&self, now: i64) -> Option<Cleanup> {
        self.remove_if(|state| match state {
            State::Probing { deadline, .. } | State::Waiting { deadline, .. } => now >= *deadline,
            _ => false,
        })
    }

    pub(super) fn shutdown(&self) -> Option<Cleanup> {
        self.remove_if(|state| matches!(state, State::Probing { .. } | State::Waiting { .. }))
    }

    fn remove_if(&self, predicate: impl FnOnce(&State) -> bool) -> Option<Cleanup> {
        let mut inner = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        if !predicate(&inner.state) {
            return None;
        }
        match std::mem::replace(&mut inner.state, State::Free) {
            State::Probing { owner, .. } => Some(Cleanup::Probing { owner }),
            State::Waiting { owner, data, .. } => Some(Cleanup::Waiting { owner, data }),
            _ => unreachable!(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::{App, PendingSource};
    use std::sync::{Arc, Barrier};

    fn web(n: u8) -> Owner {
        Owner::Web { session: [n; 32] }
    }

    fn pending() -> PendingNode {
        PendingNode {
            id: "maple".into(),
            parent_id: None,
            name: "Maple".into(),
            address: "127.0.0.1".into(),
            pairing_endpoint: "127.0.0.1:1234".into(),
            inventory_json: None,
            os: "linux".into(),
            user: "user".into(),
            fingerprint: "fingerprint".into(),
            app: App::Client,
            role: None,
            source: PendingSource::Manual,
            first_seen: 1,
            expires_at: 100,
        }
    }

    fn waiting(created_by_us: bool) -> WaitingData {
        WaitingData { request_id: "request".into(), pending: pending(), created_by_us }
    }

    #[test]
    fn probe_completion_cancel_and_stale_tickets() {
        let slot = Arc::new(PairingSlot::default());
        let (ticket, guard) = slot.begin_probe(web(1), 10, 5).unwrap();
        assert_eq!(slot.begin_probe(web(2), 10, 5).unwrap_err(), Busy);
        assert_eq!(slot.cancel(&web(2), None), None);
        assert_eq!(slot.cancel(&web(1), Some("wrong")), None);
        assert_eq!(slot.cancel(&web(1), None), Some(Cleanup::Probing { owner: web(1) }));
        let (next, next_guard) = slot.begin_probe(web(2), 10, 5).unwrap();
        assert_ne!(ticket, next);
        assert!(!slot.probe_done(ticket, Some(waiting(true))));
        drop(guard);
        assert_eq!(slot.begin_probe(web(1), 10, 5).unwrap_err(), Busy);
        assert!(slot.probe_done(next, None));
        drop(next_guard);
        assert!(slot.begin_probe(web(1), 10, 5).is_ok());
    }

    #[test]
    fn waiting_commit_retry_and_finish() {
        let slot = Arc::new(PairingSlot::default());
        let (ticket, probe_guard) = slot.begin_probe(web(1), 10, 5).unwrap();
        assert!(slot.probe_done(ticket, Some(waiting(true))));
        drop(probe_guard);
        assert_eq!(slot.begin_commit(&web(2), "request", 11).unwrap_err(), NotFound);
        assert_eq!(slot.begin_commit(&web(1), "wrong", 11).unwrap_err(), NotFound);
        let (commit, node, guard) = slot.begin_commit(&web(1), "request", 11).unwrap();
        assert_ne!(commit, ticket);
        assert_eq!(node, pending());
        assert_eq!(slot.cancel(&web(1), None), None);
        assert_eq!(slot.end_session([1; 32]), None);
        assert_eq!(slot.expire(100), None);
        assert_eq!(slot.shutdown(), None);
        assert!(!slot.commit_done(Ticket(commit.0 + 1), CommitResult::Finished));
        assert!(slot.commit_done(commit, CommitResult::Retry));
        drop(guard);
        assert_eq!(slot.begin_commit(&web(1), "request", 15).unwrap_err(), NotFound);
        assert_eq!(slot.expire(14), None);
        assert_eq!(slot.expire(15), Some(Cleanup::Waiting { owner: web(1), data: waiting(true) }));
        let (ticket, guard) = slot.begin_probe(Owner::Operator, 20, 10).unwrap();
        assert!(slot.probe_done(ticket, Some(waiting(false))));
        drop(guard);
        let (ticket, _, guard) = slot.begin_commit(&Owner::Operator, "request", 21).unwrap();
        assert!(slot.commit_done(ticket, CommitResult::Finished));
        drop(guard);
        assert!(slot.begin_probe(web(1), 22, 1).is_ok());
    }

    #[test]
    fn cancellation_expiry_and_shutdown_return_cleanup() {
        let slot = Arc::new(PairingSlot::default());
        assert_eq!(slot.shutdown(), None);
        let (ticket, guard) = slot.begin_probe(web(1), 10, 5).unwrap();
        assert_eq!(slot.expire(14), None);
        assert_eq!(slot.end_session([2; 32]), None);
        assert_eq!(slot.end_session([1; 32]), Some(Cleanup::Probing { owner: web(1) }));
        assert!(!slot.probe_done(ticket, None));
        drop(guard);
        let (ticket, guard) = slot.begin_probe(web(1), 10, 5).unwrap();
        assert!(slot.probe_done(ticket, Some(waiting(false))));
        drop(guard);
        assert_eq!(slot.cancel(&web(1), Some("wrong")), None);
        assert_eq!(slot.shutdown(), Some(Cleanup::Waiting { owner: web(1), data: waiting(false) }));
        let (_, guard) = slot.begin_probe(Owner::Operator, 10, 5).unwrap();
        assert_eq!(slot.end_session([1; 32]), None);
        assert_eq!(slot.expire(15), Some(Cleanup::Probing { owner: Owner::Operator }));
        drop(guard);
    }

    #[test]
    fn guards_release_only_their_own_phase_even_on_panic() {
        let slot = Arc::new(PairingSlot::default());
        let result = std::panic::catch_unwind(|| {
            let _guard = slot.begin_probe(web(1), 0, 10).unwrap();
            panic!("probe panic");
        });
        assert!(result.is_err());
        let (ticket, old_guard) = slot.begin_probe(web(1), 0, 10).unwrap();
        assert!(slot.probe_done(ticket, Some(waiting(true))));
        let (_, _, guard) = slot.begin_commit(&web(1), "request", 1).unwrap();
        drop(old_guard);
        assert_eq!(slot.begin_probe(web(2), 0, 10).unwrap_err(), Busy);
        drop(guard);
        let (ticket, guard) = slot.begin_probe(web(2), 0, 10).unwrap();
        assert!(slot.probe_done(ticket, Some(waiting(true))));
        drop(guard);
        let (ticket, _, first_guard) = slot.begin_commit(&web(2), "request", 1).unwrap();
        assert!(slot.commit_done(ticket, CommitResult::Retry));
        let (second_ticket, _, second_guard) = slot.begin_commit(&web(2), "request", 1).unwrap();
        assert_ne!(ticket, second_ticket);
        assert!(!slot.commit_done(ticket, CommitResult::Finished));
        drop(first_guard);
        assert_eq!(slot.begin_probe(web(1), 0, 10).unwrap_err(), Busy);
        drop(second_guard);
        let (ticket, guard) = slot.begin_probe(web(1), 0, 10).unwrap();
        assert!(slot.probe_done(ticket, Some(waiting(true))));
        drop(guard);
        let result = std::panic::catch_unwind(|| {
            let _guard = slot.begin_commit(&web(1), "request", 1).unwrap();
            panic!("commit panic");
        });
        assert!(result.is_err());
        assert!(slot.begin_probe(web(2), 0, 10).is_ok());
    }

    #[test]
    fn guard_is_owned_and_send() {
        fn assert_send_static<T: Send + 'static>() {}
        assert_send_static::<Guard>();
        let slot = Arc::new(PairingSlot::default());
        let (_, guard) = slot.begin_probe(web(1), 0, 10).unwrap();
        std::thread::spawn(move || drop(guard)).join().unwrap();
        assert!(slot.begin_probe(web(2), 0, 10).is_ok());
    }

    #[test]
    fn cancel_and_commit_have_exactly_one_winner() {
        for _ in 0..1000 {
            let slot = Arc::new(PairingSlot::default());
            let (ticket, guard) = slot.begin_probe(web(1), 0, 10).unwrap();
            assert!(slot.probe_done(ticket, Some(waiting(true))));
            drop(guard);
            let barrier = Arc::new(Barrier::new(3));
            let release = Arc::new(Barrier::new(2));
            std::thread::scope(|scope| {
                let a = Arc::clone(&slot);
                let b = Arc::clone(&barrier);
                let cancel = scope.spawn(move || {
                    b.wait();
                    a.cancel(&web(1), Some("request")).is_some()
                });
                let a = Arc::clone(&slot);
                let b = Arc::clone(&barrier);
                let done = Arc::clone(&release);
                let commit = scope.spawn(move || {
                    b.wait();
                    let result = a.begin_commit(&web(1), "request", 1);
                    let won = result.is_ok();
                    done.wait();
                    drop(result);
                    won
                });
                barrier.wait();
                let cancelled = cancel.join().unwrap();
                release.wait();
                let committed = commit.join().unwrap();
                assert_ne!(cancelled, committed);
            });
        }
    }
}
