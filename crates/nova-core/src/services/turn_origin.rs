use std::time::{Duration, Instant};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TurnOrigin {
    pub actor_id: String,
    pub trusted: bool,
    pub turn: u64,
    pub running: bool,
    pub request: Option<String>,
}

impl TurnOrigin {
    pub fn new(actor_id: impl Into<String>, trusted: bool) -> Self {
        Self { actor_id: actor_id.into(), trusted, turn: 0, running: false, request: None }
    }

    pub fn with_request(mut self, text: &str) -> Self {
        self.request = Some(sanitize_request(text));
        self
    }
}

#[derive(Default)]
pub struct BrainOrigin {
    current: Option<(u64, TurnOrigin)>,
    tainted_until: Option<Instant>,
    tainted: Option<(u64, String)>,
}

pub const LATE_CALL_WINDOW: Duration = Duration::from_secs(10);
pub const REFUSAL: &str = "Desde este dispositivo no puedo hacer eso. Pídemelo desde el móvil o el PC.";

pub(crate) fn sanitize_request(message: &str) -> String {
    message.chars().take(200).map(|character| {
        if character.is_control() || matches!(character,
            '\u{061c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}'
                | '\u{2060}' | '\u{2066}'..='\u{2069}' | '\u{feff}') {
            ' '
        } else {
            character
        }
    }).collect()
}

impl BrainOrigin {
    pub fn begin(&mut self, turn: u64, mut origin: TurnOrigin, now: Instant) {
        if let Some((previous_turn, previous)) = self.current.take() {
            if !previous.trusted {
                self.tainted_until = Some(now + LATE_CALL_WINDOW);
                self.tainted = Some((previous_turn, previous.actor_id));
            }
        }
        origin.turn = turn;
        origin.running = true;
        self.current = Some((turn, origin));
    }

    pub fn end(&mut self, turn: u64, now: Instant) {
        if self.current.as_ref().map(|(id, _)| *id) != Some(turn) {
            return;
        }
        if let Some((_, origin)) = self.current.take() {
            if !origin.trusted {
                self.tainted_until = Some(now + LATE_CALL_WINDOW);
                self.tainted = Some((turn, origin.actor_id));
            }
        }
    }

    pub fn running_turn(&self) -> Option<u64> {
        self.current.as_ref().map(|(turn, _)| *turn)
    }

    pub fn settled(&mut self) {
        self.tainted_until = None;
        self.tainted = None;
    }

    pub fn effective(&self, now: Instant) -> TurnOrigin {
        if self.tainted_until.is_some_and(|until| now < until) {
            if let Some((turn, actor_id)) = &self.tainted {
                return TurnOrigin { turn: *turn, ..TurnOrigin::new(actor_id, false) };
            }
        }
        self.current
            .as_ref()
            .map(|(_, origin)| origin.clone())
            .unwrap_or_else(|| TurnOrigin::new("unknown", false))
    }
}

pub fn brain_operation_allowed(
    op: &str, action: Option<&str>, trusted: bool, running: bool,
) -> bool {
    // Starting a configured local MCP server is harmless; its relay checks every call.
    trusted
        || (running && matches!((op, action), ("desktop", Some("open" | "wait" | "act" | "close"))))
        || matches!(
            (op, action),
            (
                "node.list" | "inventory" | "secret.list" | "style.get" | "style.set"
                    | "quiet.get" | "quiet.set" | "http.request" | "mcp.run",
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
        TurnOrigin::new(actor_id, trusted)
    }

    fn running(actor_id: &str, trusted: bool, turn: u64) -> TurnOrigin {
        TurnOrigin { turn, running: true, ..origin(actor_id, trusted) }
    }

    fn late(actor_id: &str, turn: u64) -> TurnOrigin {
        TurnOrigin { turn, ..origin(actor_id, false) }
    }

    #[test]
    fn origin_metadata_tracks_running_and_late_turns() {
        let now = Instant::now();
        let mut brain = BrainOrigin::default();
        let unknown = brain.effective(now);
        assert_eq!((unknown.turn, unknown.running, unknown.request), (0, false, None));
        brain.begin(42, TurnOrigin::new("child", false).with_request("hola\nPC"), now);
        let running = brain.effective(now);
        assert_eq!((running.turn, running.running, running.request.as_deref()),
            (42, true, Some("hola PC")));
        brain.end(42, now);
        let late = brain.effective(now);
        assert_eq!((late.actor_id.as_str(), late.turn, late.running, late.request),
            ("child", 42, false, None));
    }

    #[test]
    fn reviewer_unicode_controls_are_hidden() {
        for c in ['\u{061c}', '\u{200e}', '\u{200f}', '\u{202a}', '\u{202b}',
            '\u{202c}', '\u{202d}', '\u{202e}', '\u{2066}', '\u{2067}', '\u{2068}',
            '\u{2069}', '\u{200b}', '\u{200c}', '\u{200d}', '\u{2060}', '\u{feff}',
            '\u{2028}', '\u{2029}'] {
            assert_eq!(sanitize_request(&format!("a{c}b")), "a b", "{c:?}");
        }
        assert_eq!(sanitize_request("niño é 😀"), "niño é 😀");
    }

    #[test]
    fn request_text_is_bounded_and_control_free() {
        assert_eq!(sanitize_request("hola\n\tPC"), "hola  PC");
        assert_eq!(sanitize_request(&"é".repeat(201)), "é".repeat(200));
        assert_eq!(sanitize_request(""), "");
    }

    #[test]
    fn operation_table() {
        let allowed = [
            ("node.list", None),
            ("inventory", None),
            ("secret.list", None),
            ("style.get", None),
            ("style.set", None),
            ("quiet.get", None),
            ("quiet.set", None),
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
            ("quiet.schedule_save", None),
            ("quiet.schedule_remove", None),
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
            assert!(brain_operation_allowed(op, action, false, false), "{op} {action:?}");
            assert!(brain_operation_allowed(op, action, true, false), "{op} {action:?}");
        }
        for (op, action) in denied {
            assert!(!brain_operation_allowed(op, action, false, true), "{op} {action:?}");
            assert!(brain_operation_allowed(op, action, true, false), "{op} {action:?}");
        }
        for action in ["open", "wait", "act", "close"] {
            assert!(brain_operation_allowed("desktop", Some(action), false, true));
            assert!(!brain_operation_allowed("desktop", Some(action), false, false));
        }
        for action in ["stop", "list", "answer", "dequeue"] {
            assert!(!brain_operation_allowed("desktop", Some(action), false, true));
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
            late("child", 1)
        );
        assert_eq!(
            brain.effective(now + Duration::from_millis(10100)),
            running("phone", true, 2)
        );
        brain.settled();
        assert_eq!(brain.effective(now), running("phone", true, 2));
    }

    #[test]
    fn trusted_and_wrong_turn() {
        let now = Instant::now();
        let mut brain = BrainOrigin::default();
        brain.begin(1, origin("phone", true), now);
        brain.end(2, now);
        assert_eq!(brain.effective(now), running("phone", true, 1));
        brain.end(1, now);
        assert_eq!(brain.effective(now), origin("unknown", false));
        brain.begin(2, origin("pc", true), now);
        assert_eq!(brain.effective(now), running("pc", true, 2));
    }

    #[test]
    fn overlapping_untrusted_turns_keep_taint() {
        let now = Instant::now();
        let mut brain = BrainOrigin::default();
        brain.begin(1, origin("child", false), now);
        brain.begin(2, origin("other", false), now);
        assert_eq!(brain.effective(now), late("child", 1));
        brain.begin(3, origin("phone", true), now + Duration::from_secs(1));
        assert!(!brain.effective(now + Duration::from_secs(2)).trusted);
        assert_eq!(
            brain.effective(now + Duration::from_secs(12)),
            running("phone", true, 3)
        );
    }
}
