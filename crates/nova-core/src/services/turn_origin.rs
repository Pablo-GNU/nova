use std::time::{Duration, Instant};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TurnOrigin {
    pub actor_id: String,
    pub trusted: bool,
}

#[derive(Default)]
pub struct BrainOrigin {
    current: Option<(u64, TurnOrigin)>,
    tainted_until: Option<Instant>,
    tainted_actor: Option<String>,
}

pub const LATE_CALL_WINDOW: Duration = Duration::from_secs(10);
pub const REFUSAL: &str = "Desde este dispositivo no puedo hacer eso. Pídemelo desde el móvil o el PC.";

impl BrainOrigin {
    pub fn begin(&mut self, turn: u64, origin: TurnOrigin, now: Instant) {
        if let Some((_, previous)) = self.current.take() {
            if !previous.trusted {
                self.tainted_until = Some(now + LATE_CALL_WINDOW);
                self.tainted_actor = Some(previous.actor_id);
            }
        }
        self.current = Some((turn, origin));
    }

    pub fn end(&mut self, turn: u64, now: Instant) {
        if self.current.as_ref().map(|(id, _)| *id) != Some(turn) {
            return;
        }
        if let Some((_, origin)) = self.current.take() {
            if !origin.trusted {
                self.tainted_until = Some(now + LATE_CALL_WINDOW);
                self.tainted_actor = Some(origin.actor_id);
            }
        }
    }

    pub fn settled(&mut self) {
        self.tainted_until = None;
        self.tainted_actor = None;
    }

    pub fn effective(&self, now: Instant) -> TurnOrigin {
        if self.tainted_until.is_some_and(|until| now < until) {
            if let Some(actor_id) = &self.tainted_actor {
                return TurnOrigin {
                    actor_id: actor_id.clone(),
                    trusted: false,
                };
            }
        }
        self.current
            .as_ref()
            .map(|(_, origin)| origin.clone())
            .unwrap_or_else(|| TurnOrigin {
                actor_id: "unknown".into(),
                trusted: false,
            })
    }
}

pub fn brain_operation_allowed(op: &str, action: Option<&str>, trusted: bool) -> bool {
    // Starting a configured local MCP server is harmless; its relay checks every call.
    trusted
        || matches!(
            (op, action),
            (
                "node.list" | "inventory" | "secret.list" | "style.get" | "style.set" | "http.request" | "mcp.run",
                _
            )
                | ("fs", Some("list" | "stat" | "read"))
                | ("session", Some("list" | "read"))
                | ("attention", Some("list"))
                | (
                    "schedule",
                    Some("list" | "runs" | "create" | "update" | "delete" | "set_enabled")
                )
                | ("email", Some("accounts_list" | "search" | "read"))
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn origin(actor_id: &str, trusted: bool) -> TurnOrigin {
        TurnOrigin {
            actor_id: actor_id.into(),
            trusted,
        }
    }

    #[test]
    fn operation_table() {
        let allowed = [
            ("node.list", None),
            ("inventory", None),
            ("secret.list", None),
            ("style.get", None),
            ("style.set", None),
            ("http.request", None),
            ("mcp.run", None),
            ("fs", Some("list")),
            ("fs", Some("stat")),
            ("fs", Some("read")),
            ("session", Some("list")),
            ("session", Some("read")),
            ("attention", Some("list")),
            ("schedule", Some("list")),
            ("schedule", Some("runs")),
            ("schedule", Some("create")),
            ("schedule", Some("update")),
            ("schedule", Some("delete")),
            ("schedule", Some("set_enabled")),
            ("email", Some("accounts_list")),
            ("email", Some("search")),
            ("email", Some("read")),
        ];
        let denied = [
            ("node.add", None),
            ("node.approve", None),
            ("node.revoke", None),
            ("exec", None),
            ("desktop", None),
            ("approvals", None),
            ("file", None),
            ("brain.ask", None),
            ("secret.propose", None),
            ("speech", None),
            ("unknown", None),
            ("fs", None),
            ("fs", Some("write")),
            ("session", Some("open")),
            ("attention", Some("resolve")),
            ("schedule", Some("run")),
            ("email", Some("send")),
            ("email", Some("unknown")),
        ];
        for (op, action) in allowed {
            assert!(brain_operation_allowed(op, action, false), "{op} {action:?}");
            assert!(brain_operation_allowed(op, action, true), "{op} {action:?}");
        }
        for (op, action) in denied {
            assert!(!brain_operation_allowed(op, action, false), "{op} {action:?}");
            assert!(brain_operation_allowed(op, action, true), "{op} {action:?}");
        }
    }

    #[test]
    fn late_window_and_settled() {
        let now = Instant::now();
        let mut brain = BrainOrigin::default();
        assert_eq!(brain.effective(now), origin("unknown", false));
        brain.begin(1, origin("child", false), now);
        brain.end(1, now);
        brain.begin(2, origin("phone", true), now);
        assert_eq!(
            brain.effective(now + Duration::from_millis(9900)),
            origin("child", false)
        );
        assert_eq!(
            brain.effective(now + Duration::from_millis(10100)),
            origin("phone", true)
        );
        brain.settled();
        assert_eq!(brain.effective(now), origin("phone", true));
    }

    #[test]
    fn trusted_and_wrong_turn() {
        let now = Instant::now();
        let mut brain = BrainOrigin::default();
        brain.begin(1, origin("phone", true), now);
        brain.end(2, now);
        assert_eq!(brain.effective(now), origin("phone", true));
        brain.end(1, now);
        assert_eq!(brain.effective(now), origin("unknown", false));
        brain.begin(2, origin("pc", true), now);
        assert_eq!(brain.effective(now), origin("pc", true));
    }

    #[test]
    fn overlapping_untrusted_turns_keep_taint() {
        let now = Instant::now();
        let mut brain = BrainOrigin::default();
        brain.begin(1, origin("child", false), now);
        brain.begin(2, origin("other", false), now);
        assert_eq!(brain.effective(now), origin("child", false));
        brain.begin(3, origin("phone", true), now + Duration::from_secs(1));
        assert!(!brain.effective(now + Duration::from_secs(2)).trusted);
        assert_eq!(
            brain.effective(now + Duration::from_secs(12)),
            origin("phone", true)
        );
    }
}
