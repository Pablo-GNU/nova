use std::{
    collections::HashSet,
    time::{Duration, Instant},
};

#[derive(Debug, PartialEq, Eq)]
pub enum Decision {
    Announce(Vec<i64>),
    Defer,
    Nothing,
}

/// State only: the caller supplies time and performs all delivery.
pub struct Conversation {
    idle: Duration,
    last_activity: Option<Instant>,
    in_flight: usize,
    pending: Vec<i64>,
    delivered: HashSet<i64>,
}

impl Conversation {
    pub fn new(idle: Duration) -> Self {
        Self {
            idle,
            last_activity: None,
            in_flight: 0,
            pending: Vec::new(),
            delivered: HashSet::new(),
        }
    }

    fn activity(&mut self, now: Instant) {
        self.last_activity = Some(self.last_activity.map_or(now, |last| last.max(now)));
    }

    pub fn ask_started(&mut self, now: Instant) {
        self.in_flight += 1;
        self.activity(now);
    }

    pub fn ask_finished(&mut self, now: Instant) {
        self.in_flight = self.in_flight.saturating_sub(1);
        self.activity(now);
    }

    pub fn presence(&mut self, active: bool, now: Instant) {
        if active {
            self.activity(now);
        }
    }

    pub fn item_added(&mut self, id: i64, _now: Instant) {
        if !self.delivered.contains(&id) && !self.pending.contains(&id) {
            self.pending.push(id);
        }
    }

    pub fn item_removed(&mut self, id: i64) {
        self.pending.retain(|pending| *pending != id);
    }

    pub fn announced(&mut self, ids: &[i64]) {
        self.pending.retain(|id| {
            if ids.contains(id) {
                self.delivered.insert(*id);
                false
            } else {
                true
            }
        });
    }

    pub fn decide(&self, now: Instant) -> Decision {
        if self.pending.is_empty() {
            Decision::Nothing
        } else if self.in_flight != 0
            || self
                .last_activity
                .is_some_and(|last| now.saturating_duration_since(last) < self.idle)
        {
            Decision::Defer
        } else {
            Decision::Announce(self.pending.clone())
        }
    }

    /// None means no timer is useful; an in-flight ask must finish first.
    /// A deadline at or before `now` means an immediate re-check is due.
    pub fn next_deadline(&self, now: Instant) -> Option<Instant> {
        if self.pending.is_empty() || self.in_flight != 0 {
            None
        } else {
            match self.last_activity {
                Some(last) => last.checked_add(self.idle),
                None => Some(now),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transitions_and_idle_boundary() {
        let t = Instant::now();
        let idle = Duration::from_secs(120);
        let mut c = Conversation::new(idle);
        assert_eq!(c.decide(t), Decision::Nothing);
        c.ask_started(t);
        c.item_added(1, t);
        assert_eq!(c.decide(t + idle * 2), Decision::Defer);
        c.ask_finished(t + idle * 2);
        assert_eq!(
            c.decide(t + idle * 3 - Duration::from_millis(1)),
            Decision::Defer
        );
        assert_eq!(c.decide(t + idle * 3), Decision::Announce(vec![1]));
        c.presence(true, t + idle * 3);
        assert_eq!(c.decide(t + idle * 3), Decision::Defer);
        c.presence(false, t + idle * 3 + Duration::from_secs(1));
        assert_eq!(c.decide(t + idle * 4), Decision::Announce(vec![1]));
        c.announced(&[1]);
        assert_eq!(c.decide(t + idle * 4), Decision::Nothing);
        c.item_added(1, t + idle * 4);
        assert_eq!(c.decide(t + idle * 4), Decision::Nothing);
    }

    #[test]
    fn removed_batch_order_and_deduplication() {
        let t = Instant::now();
        let mut c = Conversation::new(Duration::from_secs(10));
        c.item_added(3, t);
        c.item_added(1, t);
        c.item_added(3, t);
        c.item_added(2, t);
        c.item_removed(1);
        assert_eq!(c.decide(t), Decision::Announce(vec![3, 2]));
        c.announced(&[3]);
        assert_eq!(c.decide(t), Decision::Announce(vec![2]));
        c.item_removed(2);
        assert_eq!(c.decide(t), Decision::Nothing);
    }

    #[test]
    fn deadline_tracks_pending_activity_and_inflight() {
        let t = Instant::now();
        let idle = Duration::from_secs(10);
        let mut c = Conversation::new(idle);
        assert_eq!(c.next_deadline(t), None);
        c.presence(true, t);
        c.item_added(1, t);
        assert_eq!(c.next_deadline(t), Some(t + idle));
        assert_eq!(c.next_deadline(t + idle), Some(t + idle));
        c.ask_started(t + Duration::from_secs(1));
        assert_eq!(c.next_deadline(t + idle * 2), None);
        c.ask_finished(t + idle * 2);
        assert_eq!(c.next_deadline(t + idle * 2), Some(t + idle * 3));
        c.item_removed(1);
        assert_eq!(c.next_deadline(t + idle * 2), None);
    }
}
