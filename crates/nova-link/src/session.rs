//! A handshaken connection: gate (limits, `refusal()`, role ACL), hello, heartbeat.

use std::time::Duration;

use nova_proto::*;
use serde::Deserialize;
use tokio::time::{timeout, timeout_at, Instant};

use crate::link::{line_body, BoxIo, Io, Link, Raw};
use crate::{Config, LinkError, Peer, MAX_JSON_DEPTH};

/// Accepted range of `hello_ack.heartbeat_interval_secs`, in seconds.
pub const MIN_HEARTBEAT_SECS: u64 = 1;
pub const MAX_HEARTBEAT_SECS: u64 = 3600;

/// What [`Session::next`] yields. Everything refused by the gate never appears here.
#[derive(Debug)]
#[allow(clippy::large_enum_variant)]
pub enum Event {
    Message(Envelope),
    Frame(Frame),
    /// One more heartbeat interval passed without any traffic (1, 2, ...).
    Missed(u32),
    /// [`OFFLINE_MISSED_HEARTBEATS`] misses in a row: the caller marks the peer offline.
    /// Further intervals keep reporting it until traffic arrives or the caller closes.
    Offline,
}

/// What the accepting side answers in `hello_ack`.
#[derive(Debug, Clone)]
pub struct HelloPolicy {
    /// `Some(n)`: heartbeat interval in seconds, not fixed by the design; default 15 s, so a
    /// peer is offline after 45 s. A non-zero or zero value is clamped to
    /// [`MIN_HEARTBEAT_SECS`]..=[`MAX_HEARTBEAT_SECS`] (`Some(0)` is 1 s, never "off").
    /// `None`: heartbeat monitoring disabled on this side (`next()` never yields `Missed` or
    /// `Offline`, `heartbeat_interval()` is `None`); `hello_ack` then carries
    /// [`MAX_HEARTBEAT_SECS`] because the wire refuses 0.
    pub heartbeat_interval_secs: Option<u64>,
    pub features: Vec<String>,
    pub limits: Option<AckLimits>,
}

impl Default for HelloPolicy {
    fn default() -> Self {
        Self {
            heartbeat_interval_secs: Some(15),
            features: vec![],
            limits: None,
        }
    }
}

/// Result of the accepting side's handshake.
#[derive(Debug, Clone)]
pub struct Negotiated {
    pub accepted_minor: u64,
    pub hello: Hello,
}

/// `unsupported` replies to unknown requests: a burst, then one per second (nova-control §5.1).
const UNSUPPORTED_BURST: f64 = 10.0;
const UNSUPPORTED_PER_SEC: f64 = 1.0;

pub struct Session {
    link: Link,
    cfg: Config,
    /// Accepting side: the authenticated remote end.
    peer: Option<Peer>,
    /// Dialing side: our own role (from `hello.app`), used for the inbound table.
    local_role: Option<Role>,
    accepted_minor: Option<u64>,
    /// A write timed out: the link may hold a half-written line and is finished.
    dead: bool,
    tokens: f64,
    refilled: Instant,
    ready: bool,
    interval: Option<Duration>,
    deadline: Instant,
    misses: u32,
    dropped: u64,
    ids: Ids,
}

/// ULID-like ids: 48-bit millisecond time + 80 random bits, Crockford base32.
struct Ids;

impl Ids {
    fn next(&self) -> String {
        let ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as u64);
        let mut r = [0u8; 10];
        let _ = aws_lc_rs::rand::fill(&mut r);
        let mut v = (u128::from(ms) << 80) | r.iter().fold(0u128, |a, b| (a << 8) | u128::from(*b));
        let mut out = [b'0'; 26];
        for c in out.iter_mut().rev() {
            *c = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ"[(v & 31) as usize];
            v >>= 5;
        }
        String::from_utf8_lossy(&out).into_owned()
    }
}

#[derive(PartialEq)]
enum Class {
    Common,
    CertRenewRequest,
    CertRenewResult,
    TrustUpdate,
    TrustUpdateResult,
    /// File traffic travels in either direction on a core-to-peer session.
    FileRelay,
    /// Reports a node sends to core.
    NodeReport,
    /// Requests core sends to a node.
    NodeRequest,
    ControlOnly,
    /// A request sent only by a control to core.
    ControlRequest,
    ControlPush,
    Other,
}

/// Class of a wire `type` string. Always the string, never the decoded variant: a
/// [`Message::Unknown`] carrying `fs.list` is an `fs.list` as far as the ACL is concerned.
fn classify(t: &str) -> Class {
    match t {
        "cert.renew" => Class::CertRenewRequest,
        "cert.renew.result" => Class::CertRenewResult,
        "trust.update" => Class::TrustUpdate,
        "trust.update.result" => Class::TrustUpdateResult,
        "file.offer" | "file.accept" | "file.reject" | "file.chunk" | "file.ack" | "file.done" | "file.result" | "file.cancel" | "file.status" => Class::FileRelay,
        "control.files.targets" | "control.files.attachment.read" => Class::ControlRequest,
        "control.files.targets.result" | "control.files.attachment.result" => Class::ControlPush,
        "control.secret.list" | "control.secret.upsert" | "control.secret.delete" => Class::ControlRequest,
        "control.secret.result" | "control.secret.changed" => Class::ControlPush,
        "control.mcp.list" | "control.mcp.upsert" | "control.mcp.delete" | "control.mcp.test" => Class::ControlRequest,
        "control.mcp.result" | "control.mcp.changed" => Class::ControlPush,
        "control.email.accounts" | "control.email.upsert" | "control.email.delete" | "control.email.test" => Class::ControlRequest,
        "control.email.result" | "control.email.changed" => Class::ControlPush,
        "control.schedule.list" | "control.schedule.upsert" | "control.schedule.delete" | "control.schedule.enable" | "control.schedule.run_now" | "control.schedule.runs" => Class::ControlRequest,
        "control.schedule.result" | "control.schedule.changed" => Class::ControlPush,
        "control.voice.devices.get" | "control.voice.group.put" | "control.voice.group.delete" => Class::ControlRequest,
        "control.voice.devices.result" => Class::ControlPush,
        "control.desktop.request" | "control.desktop.changed" | "control.chat.push" | "control.turn.event" | "control.conversation.changed" | "control.settings.changed" | "control.brain.model.changed"
        | "control.listen.accept" | "control.listen.reject" | "control.listen.end" | "control.transcript"
        | "control.speak.start" | "control.speak.end" => Class::ControlPush,
        "hello" | "hello_ack" | "heartbeat" | "error" => Class::Common,
        "node.desktop.call" | "desktop.result" | "desktop.screenshot.result" | "desktop.exec.stream" | "desktop.exec.result"
        | "inventory.report"
        | "exec.stream"
        | "exec.result"
        | "fs.result"
        | "fs.stat.result"
        | "session.list.result"
        | "session.open.result"
        | "session.send.result"
        | "session.read.result"
        | "session.answer.result"
        | "session.answer.verified.result"
        | "session.close.result"
        | "attention.event" => Class::NodeReport,
        "file.fetch" | "node.desktop.result" | "desktop.open" | "desktop.close" | "desktop.screenshot" | "desktop.pointer.move"
        | "desktop.pointer.click" | "desktop.pointer.scroll" | "desktop.key" | "desktop.type"
        | "desktop.launch" | "desktop.exec"
        | "inventory.request" | "exec.request" | "exec.stdin" | "exec.cancel" | "fs.list"
        | "fs.stat" | "fs.read" | "fs.write" | "fs.mkdir" | "session.list" | "session.open"
        | "session.send" | "session.read" | "session.answer" | "session.answer.verified" | "session.close" => {
            Class::NodeRequest
        }
        t if ["control.", "notify.", "confirm.", "avatar."]
            .iter()
            .any(|p| t.starts_with(p)) =>
        {
            Class::ControlOnly
        }
        _ => Class::Other,
    }
}

/// nova-control §5.5 as seen by core. A node may send hello/heartbeat/error and its reports;
/// a control may send hello/heartbeat/error and control-only kinds. Requests are never
/// accepted from a peer, and core never sends a request (or a node kind) to a control.
fn inbound_allowed(role: Role, c: &Class) -> bool {
    match c {
        Class::Common | Class::FileRelay | Class::Other | Class::CertRenewRequest
        | Class::TrustUpdateResult => true,
        Class::CertRenewResult | Class::TrustUpdate => false,
        Class::NodeReport => role == Role::Node,
        Class::NodeRequest | Class::ControlPush => false,
        Class::ControlOnly | Class::ControlRequest => role == Role::Control,
    }
}

/// What the dialing side accepts from core, by its own role: a node takes requests (and the
/// common kinds), a control takes control kinds; neither takes the other's, nor node reports.
fn dialer_inbound_allowed(local: Role, c: &Class) -> bool {
    match c {
        Class::Common | Class::FileRelay | Class::Other | Class::CertRenewResult
        | Class::TrustUpdate => true,
        Class::CertRenewRequest | Class::TrustUpdateResult => false,
        Class::NodeRequest => local == Role::Node,
        Class::ControlOnly | Class::ControlPush => local == Role::Control,
        Class::NodeReport | Class::ControlRequest => false,
    }
}

fn outbound_allowed(role: Role, c: &Class) -> bool {
    match c {
        Class::Common | Class::FileRelay | Class::Other | Class::CertRenewResult
        | Class::TrustUpdate => true,
        Class::CertRenewRequest | Class::TrustUpdateResult => false,
        Class::NodeReport | Class::NodeRequest => role == Role::Node,
        Class::ControlOnly | Class::ControlPush => role == Role::Control,
        Class::ControlRequest => false,
    }
}

/// Envelope origin allowed for an authenticated peer: its own id; a node also its child paths
/// `<id>/<child>` (design phase-1 §2, e.g. `win-desktop/wsl`), whose segments are non-empty and
/// not `.`/`..`. A control has no children.
fn origin_allowed(peer: &Peer, node: &str) -> bool {
    if node == peer.id {
        return true;
    }
    peer.role == Role::Node
        && node
            .strip_prefix(peer.id.as_str())
            .and_then(|r| r.strip_prefix('/'))
            .is_some_and(|rest| {
                rest.split('/')
                    .all(|seg| !seg.is_empty() && seg != "." && seg != "..")
            })
}

/// The few envelope fields read before the payload is decoded. Every other key, the payload
/// included, is skipped without being parsed into a type; a repeated key is an error.
#[derive(Deserialize)]
struct Header {
    v: Option<u64>,
    id: Option<String>,
    node: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
}

/// Nesting depth of the JSON text (brackets outside strings).
fn json_depth(s: &str) -> usize {
    let (mut d, mut max, mut in_str, mut esc) = (0usize, 0usize, false, false);
    for b in s.bytes() {
        if in_str {
            match (esc, b) {
                (true, _) => esc = false,
                (_, b'\\') => esc = true,
                (_, b'"') => in_str = false,
                _ => {}
            }
        } else {
            match b {
                b'"' => in_str = true,
                b'{' | b'[' => {
                    d += 1;
                    max = max.max(d);
                }
                b'}' | b']' => d = d.saturating_sub(1),
                _ => {}
            }
        }
    }
    max
}

impl Session {
    /// A line-framed session (Unix socket, stdio, in-memory duplex). `peer` is the identity
    /// the caller established locally (None on the dialing side).
    pub fn from_io(io: impl Io, cfg: Config, peer: Option<Peer>) -> Self {
        Self::new(Link::lines(Box::new(io)), cfg, peer)
    }

    /// This process's stdin/stdout as a line-framed link (`nova-client run --stdio`).
    pub fn stdio(cfg: Config, peer: Option<Peer>) -> Self {
        Self::from_io(
            tokio::io::join(tokio::io::stdin(), tokio::io::stdout()),
            cfg,
            peer,
        )
    }

    pub(crate) fn ws(
        ws: tokio_tungstenite::WebSocketStream<BoxIo>,
        cfg: Config,
        peer: Option<Peer>,
    ) -> Self {
        Self::new(Link::Ws(Box::new(ws)), cfg, peer)
    }

    fn new(link: Link, cfg: Config, peer: Option<Peer>) -> Self {
        Self {
            link,
            cfg,
            peer,
            local_role: None,
            accepted_minor: None,
            dead: false,
            tokens: UNSUPPORTED_BURST,
            refilled: Instant::now(),
            ready: false,
            interval: None,
            deadline: Instant::now(),
            misses: 0,
            dropped: 0,
            ids: Ids,
        }
    }

    pub fn peer(&self) -> Option<&Peer> {
        self.peer.as_ref()
    }

    pub fn heartbeat_interval(&self) -> Option<Duration> {
        self.interval
    }

    /// Messages dropped silently by the gate (unknown kinds that answer something).
    pub fn dropped(&self) -> u64 {
        self.dropped
    }

    pub fn new_id(&self) -> String {
        self.ids.next()
    }

    /// Out-of-range values are clamped to `MIN_HEARTBEAT_SECS..=MAX_HEARTBEAT_SECS`.
    fn arm(&mut self, secs: u64) {
        let iv = Duration::from_secs(secs.clamp(MIN_HEARTBEAT_SECS, MAX_HEARTBEAT_SECS));
        self.ready = true;
        self.interval = Some(iv);
        self.misses = 0;
        self.deadline = Instant::now() + iv;
    }

    /// Handshake done with heartbeat monitoring disabled (`HelloPolicy::heartbeat_interval_secs`
    /// = `None`).
    fn arm_unmonitored(&mut self) {
        self.ready = true;
        self.interval = None;
        self.misses = 0;
    }

    /// Whether the remote end may send binary frames: only a control (table, nova-control §5.5).
    fn frames_inbound_allowed(&self) -> bool {
        match (&self.peer, self.local_role) {
            (Some(p), _) => p.role == Role::Control,
            (None, Some(r)) => r == Role::Control,
            (None, None) => false,
        }
    }

    fn inbound_ok(&self, c: &Class) -> bool {
        match (&self.peer, self.local_role) {
            (Some(p), _) => inbound_allowed(p.role, c),
            (None, Some(r)) => dialer_inbound_allowed(r, c),
            (None, None) => *c == Class::Common,
        }
    }

    /// One token per `unsupported` reply: a burst of [`UNSUPPORTED_BURST`], then one per second.
    fn unsupported_token(&mut self) -> bool {
        let now = Instant::now();
        let gained = now.duration_since(self.refilled).as_secs_f64() * UNSUPPORTED_PER_SEC;
        self.tokens = (self.tokens + gained).min(UNSUPPORTED_BURST);
        self.refilled = now;
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }

    /// Write bounded by `Timeouts::write` (`scaled`: plus the payload-size allowance of
    /// `Timeouts::write_deadline`). On expiry the session is finished (`dead`): a stalled peer
    /// must not hold the gate, and the half-written line is never followed by another.
    async fn write_bounded(&mut self, text: String, scaled: bool) -> Result<(), LinkError> {
        if self.dead {
            return Err(LinkError::Timeout("write"));
        }
        let limit = if scaled {
            self.cfg.timeouts.write_deadline(text.len())
        } else {
            self.cfg.timeouts.write
        };
        match timeout(limit, self.link.write_text(text)).await {
            Ok(r) => r,
            Err(_) => {
                self.dead = true;
                Err(LinkError::Timeout("write"))
            }
        }
    }

    /// Send an envelope, applying the role ACL for the peer (core side). The write deadline
    /// grows with the message size (`Timeouts::write_deadline`).
    pub async fn send(&mut self, env: &Envelope) -> Result<(), LinkError> {
        self.send_envelope(env, true).await
    }

    async fn send_envelope(&mut self, env: &Envelope, scaled: bool) -> Result<(), LinkError> {
        let kind = env.message.type_name();
        if matches!(kind, "trust.update" | "trust.update.result") {
            let allowed = self.accepted_minor.is_some_and(|n| n >= TRUST_MINOR)
                && match (&self.peer, self.local_role, kind) {
                    (Some(p), _, "trust.update") => env.node == p.id,
                    (None, Some(_), "trust.update.result") => env.node == self.cfg.node,
                    _ => false,
                };
            if !allowed {
                return Err(LinkError::AclDenied("trust message not permitted".into()));
            }
        }
        if kind.starts_with("control.secret.") {
            let allowed = self.accepted_minor.is_some_and(|n| n >= SECRETS_MINOR)
                && match (&self.peer, self.local_role) {
                    (Some(p), _) => outbound_allowed(p.role, &classify(kind)),
                    (None, Some(Role::Control)) => matches!(classify(kind), Class::ControlRequest),
                    _ => false,
                };
            if !allowed { return Err(LinkError::AclDenied("secret message not permitted".into())); }
        }
        if let Some(p) = &self.peer {
            if env.message.type_name() == "node.desktop.call" || !outbound_allowed(p.role, &classify(env.message.type_name())) {
                return Err(LinkError::AclDenied(format!(
                    "`{}` to a {} peer",
                    env.message.type_name(),
                    p.role.as_str()
                )));
            }
        }
        let text = if self.link.is_ws() {
            encode_frame(env)
        } else {
            encode_line(env)
        };
        self.write_bounded(text.map_err(|e| LinkError::Encode(e.to_string()))?, scaled)
            .await
    }

    /// Send a binary frame (WebSocket links only; a node peer never receives frames).
    pub async fn send_frame(&mut self, f: &Frame) -> Result<(), LinkError> {
        if !self.link.is_ws() {
            return Err(LinkError::BinaryUnsupported);
        }
        if matches!(&self.peer, Some(p) if p.role == Role::Node) {
            return Err(LinkError::AclDenied("binary frame to a node peer".into()));
        }
        if self.dead {
            return Err(LinkError::Timeout("write"));
        }
        let b = encode_binary_frame(f, self.cfg.limits.max_frame_bytes)
            .map_err(|e| LinkError::Encode(e.to_string()))?;
        let limit = self.cfg.timeouts.write_deadline(b.len());
        match timeout(limit, self.link.write_binary(b)).await {
            Ok(r) => r,
            Err(_) => {
                self.dead = true;
                Err(LinkError::Timeout("write"))
            }
        }
    }

    /// Send one heartbeat; bounded by the base write deadline only.
    pub async fn send_heartbeat(&mut self, timestamp_ms: u64) -> Result<(), LinkError> {
        let env = Envelope::new(
            self.ids.next(),
            self.cfg.node.clone(),
            None,
            Message::Heartbeat(Heartbeat { timestamp_ms }),
        );
        self.send_envelope(&env, false).await
    }

    async fn reply_error(&mut self, rf: Option<&str>, code: ErrorCode, msg: &str) {
        let env = Envelope::new(
            self.ids.next(),
            self.cfg.node.clone(),
            rf.map(str::to_owned),
            Message::Error(ErrorPayload {
                code,
                message: msg.into(),
                r#ref: rf.map(str::to_owned),
            }),
        );
        let text = if self.link.is_ws() {
            encode_frame(&env)
        } else {
            encode_line(&env)
        };
        if let Ok(t) = text {
            // Best effort (the peer may be gone), but bounded: see `write_bounded`.
            let _ = self.write_bounded(t, false).await;
        }
    }

    /// Next event that passed the gate. Fails with `NotReady` before a handshake.
    pub async fn next(&mut self) -> Result<Event, LinkError> {
        if !self.ready {
            return Err(LinkError::NotReady);
        }
        loop {
            match self.pull().await? {
                Event::Message(e)
                    if matches!(e.message, Message::Hello(_) | Message::HelloAck(_)) =>
                {
                    self.reply_error(Some(&e.id), ErrorCode::Invalid, "hello already completed")
                        .await;
                }
                ev => return Ok(ev),
            }
        }
    }

    /// Read one message and apply, in order: size limits, depth, a bounded header (version,
    /// `type`, `id`, `node`), role ACL on the wire `type`, origin binding, only then the typed
    /// decode, then `Envelope::refusal()`. Returns only what may reach a handler.
    async fn pull(&mut self) -> Result<Event, LinkError> {
        let limits = self.cfg.limits;
        let ws = self.link.is_ws();
        loop {
            if self.dead {
                return Err(LinkError::Timeout("write"));
            }
            let read = self.link.read(limits.max_envelope_bytes);
            let raw = match self.interval.filter(|_| self.ready) {
                Some(iv) => match timeout_at(self.deadline, read).await {
                    Ok(r) => r,
                    Err(_) => {
                        self.misses += 1;
                        self.deadline += iv;
                        return Ok(if self.misses >= OFFLINE_MISSED_HEARTBEATS {
                            Event::Offline
                        } else {
                            Event::Missed(self.misses)
                        });
                    }
                },
                None => read.await,
            };
            let raw = match raw {
                Err(LinkError::Oversize) => {
                    // The stream cannot be resynchronised: answer once, then give up.
                    self.reply_error(None, ErrorCode::Invalid, "message too large")
                        .await;
                    return Err(LinkError::Oversize);
                }
                r => r?,
            };
            if let (true, Some(iv)) = (self.ready, self.interval) {
                self.misses = 0;
                self.deadline = Instant::now() + iv;
            }
            match raw {
                Raw::Invalid => {
                    self.reply_error(None, ErrorCode::Invalid, "not UTF-8")
                        .await
                }
                Raw::Binary(b) => {
                    if !self.frames_inbound_allowed() {
                        self.reply_error(
                            None,
                            ErrorCode::Unauthorized,
                            "binary frames are control-only",
                        )
                        .await;
                    } else {
                        match decode_binary_frame(&b, limits.max_frame_bytes) {
                            Ok(f) if matches!(f.kind, FrameKind::Unknown(_)) => self.dropped += 1,
                            Ok(f) => return Ok(Event::Frame(f)),
                            Err(e) => {
                                self.reply_error(None, ErrorCode::Invalid, &e.to_string())
                                    .await
                            }
                        }
                    }
                }
                Raw::Text(s) => {
                    if let Some(ev) = self.gate_text(&s, ws).await? {
                        return Ok(ev);
                    }
                }
            }
        }
    }

    /// The text half of the gate. `Ok(None)`: refused or dropped, keep reading.
    async fn gate_text(&mut self, s: &str, ws: bool) -> Result<Option<Event>, LinkError> {
        let max_env = self.cfg.limits.max_envelope_bytes;
        // The exact body: for a line only its actual terminator is removed, nothing else.
        let body = if ws {
            s
        } else {
            std::str::from_utf8(line_body(s.as_bytes())).unwrap_or(s)
        };
        if body.len() > max_env {
            self.reply_error(None, ErrorCode::Invalid, "envelope too large")
                .await;
            return Ok(None);
        }
        if json_depth(body) > MAX_JSON_DEPTH {
            self.reply_error(None, ErrorCode::Invalid, "nesting too deep")
                .await;
            return Ok(None);
        }
        if !ws && (body.contains('\n') || body.contains('\r')) {
            self.reply_error(None, ErrorCode::Invalid, "embedded newline")
                .await;
            return Ok(None);
        }
        let h: Header = match serde_json::from_str(body) {
            Ok(h) => h,
            Err(e) => {
                self.reply_error(
                    None,
                    ErrorCode::Invalid,
                    &format!("malformed envelope: {e}"),
                )
                .await;
                return Ok(None);
            }
        };
        if let Some(v) = h.v.filter(|v| *v != PROTOCOL_VERSION) {
            self.reply_error(None, ErrorCode::Unsupported, "unsupported protocol major")
                .await;
            return Err(LinkError::Version(v));
        }
        let Some(kind) = h.kind.as_deref() else {
            self.reply_error(h.id.as_deref(), ErrorCode::Invalid, "missing type")
                .await;
            return Ok(None);
        };
        // ACL on the wire type, before the payload is decoded (nova-control §5.5).
        if !self.inbound_ok(&classify(kind)) {
            self.reply_error(
                h.id.as_deref(),
                ErrorCode::Unauthorized,
                &format!("`{kind}` not allowed for your role"),
            )
            .await;
            return Ok(None);
        }
        if kind.starts_with("control.secret.") && !self.accepted_minor.is_some_and(|n| n >= SECRETS_MINOR) {
            self.reply_error(h.id.as_deref(), ErrorCode::Unsupported, "secret messages require minor 13").await;
            return Ok(None);
        }
        if matches!(kind, "trust.update" | "trust.update.result") {
            if !self.accepted_minor.is_some_and(|n| n >= TRUST_MINOR) {
                self.reply_error(h.id.as_deref(), ErrorCode::Unsupported, "trust messages require minor 17").await;
                return Ok(None);
            }
            let direct = match (&self.peer, self.local_role, h.node.as_deref()) {
                (Some(p), _, Some(node)) => node == p.id,
                (None, Some(_), Some(node)) => node == self.cfg.node,
                _ => false,
            };
            if !direct {
                self.reply_error(h.id.as_deref(), ErrorCode::Unauthorized, "trust message is not direct").await;
                return Ok(None);
            }
        }
        // Origin: what the peer says it is must be what the certificate / policy says it is.
        if let (Some(p), Some(node)) = (self.peer.clone(), h.node.as_deref()) {
            if !origin_allowed(&p, node) || (kind == "cert.renew" && node != p.id) {
                self.reply_error(
                    h.id.as_deref(),
                    ErrorCode::Unauthorized,
                    "origin does not match the authenticated identity",
                )
                .await;
                return Ok(None);
            }
        }
        let decoded = if ws { decode_frame(s) } else { decode_line(s) };
        let env = match decoded {
            Ok(e) => e,
            Err(ProtoError::UnsupportedVersion(v)) => {
                self.reply_error(None, ErrorCode::Unsupported, "unsupported protocol major")
                    .await;
                return Err(LinkError::Version(v));
            }
            Err(e) => {
                let detail = if kind == "control.secret.upsert" { "malformed secret request".to_owned() } else { e.to_string() };
                self.reply_error(h.id.as_deref(), ErrorCode::Invalid, &detail)
                    .await;
                return Ok(None);
            }
        };
        // The header and the full decode must agree on what was authorized.
        if env.message.type_name() != kind || Some(env.node.as_str()) != h.node.as_deref() {
            self.reply_error(Some(&env.id), ErrorCode::Invalid, "inconsistent envelope")
                .await;
            return Ok(None);
        }
        if let Some(code) = env.refusal() {
            // An unknown kind that answers something (has `ref`) is dropped and counted;
            // other refusals are answered, within the per-session `unsupported` budget.
            if matches!(env.message, Message::Unknown(_)) && env.r#ref.is_some() {
                self.dropped += 1;
            } else if self.unsupported_token() {
                self.reply_error(Some(&env.id), code, "unsupported").await;
            } else {
                self.dropped += 1;
            }
            return Ok(None);
        }
        Ok(Some(Event::Message(env)))
    }

    /// The first message of a handshake, within `Timeouts::hello` overall (junk the gate
    /// refuses meanwhile does not extend it).
    async fn first_message(&mut self) -> Result<Envelope, LinkError> {
        let wait = self.cfg.timeouts.hello;
        match timeout(wait, self.pull()).await {
            Err(_) => Err(LinkError::Timeout("hello")),
            Ok(r) => match r? {
                Event::Message(e) => Ok(e),
                _ => {
                    self.reply_error(None, ErrorCode::Invalid, "expected hello")
                        .await;
                    Err(LinkError::Handshake("expected hello".into()))
                }
            },
        }
    }

    /// Accepting side: read `hello`, check it against the authenticated peer, answer
    /// `hello_ack` with `accepted_minor = min(both)`. The role is never read from the hello:
    /// `hello.app` must agree with the peer's role (certificate or local policy), `hello.node_id`
    /// with its id and the envelope origin with its id exactly; a mismatch is `unauthorized`
    /// and ends the handshake. A control must declare an output in `capabilities`.
    pub async fn serve_hello(&mut self, policy: &HelloPolicy) -> Result<Negotiated, LinkError> {
        let env = self.first_message().await?;
        let Message::Hello(h) = env.message.clone() else {
            self.reply_error(Some(&env.id), ErrorCode::Invalid, "expected hello")
                .await;
            return Err(LinkError::Handshake("first message is not hello".into()));
        };
        if h.protocol_version != PROTOCOL_VERSION {
            self.reply_error(
                Some(&env.id),
                ErrorCode::Unsupported,
                "unsupported protocol major",
            )
            .await;
            return Err(LinkError::Version(h.protocol_version));
        }
        let Some(peer) = self.peer.clone() else {
            return Err(LinkError::Handshake("no authenticated peer".into()));
        };
        let app_ok = match peer.role {
            Role::Node => matches!(h.app.as_deref(), None | Some("client")),
            Role::Control => h.app.as_deref() == Some("control"),
        };
        if h.node_id != peer.id || env.node != peer.id || !app_ok {
            let why = "hello does not match the authenticated identity";
            self.reply_error(Some(&env.id), ErrorCode::Unauthorized, why)
                .await;
            return Err(LinkError::Handshake(why.into()));
        }
        if peer.role == Role::Control {
            let has_output = h
                .capabilities
                .as_ref()
                .is_some_and(|c| c.audio_out.is_some() || c.screen.is_some() || c.leds.is_some());
            if !has_output {
                let why = "a surface needs capabilities with audio_out, screen or leds";
                self.reply_error(Some(&env.id), ErrorCode::Invalid, why)
                    .await;
                return Err(LinkError::Handshake(why.into()));
            }
        }
        // `min` stays correct when PROTOCOL_MINOR is bumped (it is 0 in wire 1.0).
        #[allow(clippy::unnecessary_min_or_max)]
        let accepted_minor = h.protocol_minor.min(PROTOCOL_MINOR);
        let monitored = policy.heartbeat_interval_secs.is_some();
        let interval = policy
            .heartbeat_interval_secs
            .unwrap_or(MAX_HEARTBEAT_SECS)
            .clamp(MIN_HEARTBEAT_SECS, MAX_HEARTBEAT_SECS);
        let ack = HelloAck {
            accepted_version: PROTOCOL_VERSION,
            heartbeat_interval_secs: interval,
            server_time_ms: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_millis() as u64),
            accepted_minor,
            features: policy.features.clone(),
            limits: policy.limits.clone(),
        };
        let reply = Envelope::new(
            self.ids.next(),
            self.cfg.node.clone(),
            Some(env.id),
            Message::HelloAck(ack),
        );
        self.send(&reply).await?;
        self.accepted_minor = Some(accepted_minor);
        if monitored {
            self.arm(interval);
        } else {
            self.arm_unmonitored();
        }
        Ok(Negotiated {
            accepted_minor,
            hello: h,
        })
    }

    /// Dialing side: send `hello`, wait for `hello_ack`. Our role for the inbound table comes
    /// from `hello.app` (`control` or else node); core enforces the certificate's role anyway.
    /// A `heartbeat_interval_secs` outside `MIN_HEARTBEAT_SECS..=MAX_HEARTBEAT_SECS` is refused.
    pub async fn client_hello(&mut self, hello: &Hello) -> Result<HelloAck, LinkError> {
        if self.peer.is_none() {
            self.local_role = Some(if hello.app.as_deref() == Some("control") {
                Role::Control
            } else {
                Role::Node
            });
        }
        let env = Envelope::new(
            self.ids.next(),
            self.cfg.node.clone(),
            None,
            Message::Hello(hello.clone()),
        );
        self.send(&env).await?;
        let reply = self.first_message().await?;
        match reply.message {
            Message::HelloAck(a) => {
                if a.accepted_version != PROTOCOL_VERSION {
                    return Err(LinkError::Version(a.accepted_version));
                }
                #[allow(clippy::unnecessary_min_or_max)]
                let ours = hello.protocol_minor.min(PROTOCOL_MINOR);
                if a.accepted_minor > ours {
                    return Err(LinkError::Handshake("accepted_minor above ours".into()));
                }
                if !(MIN_HEARTBEAT_SECS..=MAX_HEARTBEAT_SECS).contains(&a.heartbeat_interval_secs) {
                    return Err(LinkError::Handshake(format!(
                        "heartbeat interval {} s outside {MIN_HEARTBEAT_SECS}..={MAX_HEARTBEAT_SECS}",
                        a.heartbeat_interval_secs
                    )));
                }
                self.accepted_minor = Some(a.accepted_minor);
                self.arm(a.heartbeat_interval_secs);
                Ok(a)
            }
            Message::Error(p) => Err(LinkError::Remote {
                code: p.code,
                message: p.message,
            }),
            _ => Err(LinkError::Handshake("expected hello_ack".into())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message as Ws;

    #[test]
    fn every_typed_kind_is_classified() {
        for t in Message::KNOWN_TYPES {
            assert!(classify(t) != Class::Other, "{t} is not in the ACL table");
        }
        assert!(classify("control.wake") == Class::ControlOnly);
        assert!(classify("control.text.cancel") == Class::ControlOnly);
        assert!(!inbound_allowed(
            Role::Node,
            &classify("control.text.cancel")
        ));
        assert!(inbound_allowed(
            Role::Control,
            &classify("control.text.cancel")
        ));
        assert!(classify("future.kind") == Class::Other);
    }

    #[test]
    fn secret_acl_both_roles_and_directions() {
        for kind in ["control.secret.list", "control.secret.upsert", "control.secret.delete"] {
            let c = classify(kind);
            assert!(inbound_allowed(Role::Control, &c), "{kind}");
            assert!(!inbound_allowed(Role::Node, &c), "{kind}");
            assert!(!dialer_inbound_allowed(Role::Control, &c), "{kind}");
            assert!(!dialer_inbound_allowed(Role::Node, &c), "{kind}");
            assert!(!outbound_allowed(Role::Control, &c), "{kind}");
            assert!(!outbound_allowed(Role::Node, &c), "{kind}");
        }
        for kind in ["control.secret.result", "control.secret.changed"] {
            let c = classify(kind);
            assert!(!inbound_allowed(Role::Control, &c), "{kind}");
            assert!(!inbound_allowed(Role::Node, &c), "{kind}");
            assert!(dialer_inbound_allowed(Role::Control, &c), "{kind}");
            assert!(!dialer_inbound_allowed(Role::Node, &c), "{kind}");
            assert!(outbound_allowed(Role::Control, &c), "{kind}");
            assert!(!outbound_allowed(Role::Node, &c), "{kind}");
        }
    }

    #[test]
    fn trust_acl_both_roles_and_directions() {
        let update = classify("trust.update");
        let result = classify("trust.update.result");
        for role in [Role::Node, Role::Control] {
            assert!(!inbound_allowed(role, &update));
            assert!(dialer_inbound_allowed(role, &update));
            assert!(outbound_allowed(role, &update));
            assert!(inbound_allowed(role, &result));
            assert!(!dialer_inbound_allowed(role, &result));
            assert!(!outbound_allowed(role, &result));
        }
    }

    #[test]
    fn renewal_acl_both_roles_and_directions() {
        let request = classify("cert.renew");
        let result = classify("cert.renew.result");
        for role in [Role::Node, Role::Control] {
            assert!(inbound_allowed(role, &request));
            assert!(!dialer_inbound_allowed(role, &request));
            assert!(!outbound_allowed(role, &request));
            assert!(!inbound_allowed(role, &result));
            assert!(dialer_inbound_allowed(role, &result));
            assert!(outbound_allowed(role, &result));
        }
    }

    #[test]
    fn file_relay_acl_both_roles_and_directions() {
        for kind in ["file.offer", "file.accept", "file.reject", "file.chunk", "file.ack", "file.done", "file.result", "file.cancel", "file.status"] {
            let class = classify(kind);
            assert!(class == Class::FileRelay, "{kind}");
            for role in [Role::Node, Role::Control] {
                assert!(inbound_allowed(role, &class), "{kind}");
                assert!(dialer_inbound_allowed(role, &class), "{kind}");
                assert!(outbound_allowed(role, &class), "{kind}");
            }
        }
    }

    #[test]
    fn file_fetch_is_core_to_node_only() {
        let class = classify("file.fetch");
        assert!(class == Class::NodeRequest);
        for role in [Role::Node, Role::Control] {
            assert!(!inbound_allowed(role, &class));
            assert_eq!(dialer_inbound_allowed(role, &class), role == Role::Node);
            assert_eq!(outbound_allowed(role, &class), role == Role::Node);
        }
    }

    #[test]
    fn verified_answer_acl_matches_legacy_answer() {
        for (verified, legacy, expected) in [
            ("session.answer.verified", "session.answer", Class::NodeRequest),
            ("session.answer.verified.result", "session.answer.result", Class::NodeReport),
        ] {
            let actual = classify(verified);
            let old = classify(legacy);
            assert!(actual == expected && actual == old, "incorrect classification for {verified}");
            for role in [Role::Node, Role::Control] {
                assert_eq!(inbound_allowed(role, &actual), inbound_allowed(role, &old));
                assert_eq!(dialer_inbound_allowed(role, &actual), dialer_inbound_allowed(role, &old));
                assert_eq!(outbound_allowed(role, &actual), outbound_allowed(role, &old));
            }
        }
    }

    #[test]
    fn control_v1_types_are_restricted_to_control_roles() {
        for kind in Message::KNOWN_TYPES
            .iter()
            .filter(|kind| kind.starts_with("control.") && !kind.starts_with("control.schedule.") && !kind.starts_with("control.email.") && !kind.starts_with("control.mcp.") && !kind.starts_with("control.secret.") && !kind.starts_with("control.files.") && !matches!(**kind, "control.voice.devices.get" | "control.voice.devices.result" | "control.voice.group.put" | "control.voice.group.delete" | "control.desktop.request" | "control.desktop.changed" | "control.chat.push" | "control.turn.event" | "control.conversation.changed" | "control.settings.changed" | "control.brain.model.changed" | "control.listen.accept" | "control.listen.reject" | "control.listen.end" | "control.transcript" | "control.speak.start" | "control.speak.end"))
        {
            let class = classify(kind);
            assert!(class == Class::ControlOnly, "{kind}");
            assert!(!inbound_allowed(Role::Node, &class), "{kind}");
            assert!(inbound_allowed(Role::Control, &class), "{kind}");
            assert!(!dialer_inbound_allowed(Role::Node, &class), "{kind}");
            assert!(dialer_inbound_allowed(Role::Control, &class), "{kind}");
            assert!(!outbound_allowed(Role::Node, &class), "{kind}");
            assert!(outbound_allowed(Role::Control, &class), "{kind}");
        }
    }

    #[test]
    fn desktop_direction_acl() {
        for (kinds, expected) in [
            (&["node.desktop.result", "desktop.open", "desktop.close", "desktop.screenshot", "desktop.pointer.move", "desktop.pointer.click", "desktop.pointer.scroll", "desktop.key", "desktop.type", "desktop.launch", "desktop.exec"][..], Class::NodeRequest),
            (&["node.desktop.call", "desktop.result", "desktop.screenshot.result", "desktop.exec.stream", "desktop.exec.result"][..], Class::NodeReport),
            (&["control.desktop.request", "control.desktop.changed"][..], Class::ControlPush),
            (&["control.desktop.answer", "control.desktop.stop", "control.desktop.list", "control.desktop.dequeue"][..], Class::ControlOnly),
        ] {
            for kind in kinds {
                let c = classify(kind);
                assert!(c == expected, "{kind}");
                assert_eq!(inbound_allowed(Role::Node, &c), expected == Class::NodeReport, "{kind}");
                assert_eq!(inbound_allowed(Role::Control, &c), expected == Class::ControlOnly, "{kind}");
                assert_eq!(dialer_inbound_allowed(Role::Node, &c), expected == Class::NodeRequest, "{kind}");
                assert_eq!(dialer_inbound_allowed(Role::Control, &c), matches!(expected, Class::ControlOnly | Class::ControlPush), "{kind}");
            }
        }
    }

    #[test]
    fn voice_direction_acl() {
        for kind in ["control.listen.accept", "control.listen.reject", "control.listen.end", "control.transcript", "control.speak.start", "control.speak.end"] {
            let class = classify(kind);
            assert!(class == Class::ControlPush, "{kind}");
            assert!(!inbound_allowed(Role::Control, &class), "{kind}");
            assert!(outbound_allowed(Role::Control, &class), "{kind}");
            assert!(dialer_inbound_allowed(Role::Control, &class), "{kind}");
        }
        for kind in ["control.listen.start", "control.listen.cancel", "control.speak.cancel", "control.speak.done", "control.voice.set"] {
            let class = classify(kind);
            assert!(class == Class::ControlOnly, "{kind}");
            assert!(inbound_allowed(Role::Control, &class), "{kind}");
            assert!(!inbound_allowed(Role::Node, &class), "{kind}");
        }
    }

    #[test]
    fn turn_event_is_core_to_control_only() {
        let class = classify("control.turn.event");
        assert!(class == Class::ControlPush);
        assert!(!inbound_allowed(Role::Control, &class));
        assert!(!inbound_allowed(Role::Node, &class));
        assert!(dialer_inbound_allowed(Role::Control, &class));
        assert!(!dialer_inbound_allowed(Role::Node, &class));
        assert!(outbound_allowed(Role::Control, &class));
        assert!(!outbound_allowed(Role::Node, &class));
    }

    #[test]
    fn conversation_changed_is_core_to_control_only() {
        let class = classify("control.conversation.changed");
        assert!(class == Class::ControlPush);
        assert!(!inbound_allowed(Role::Control, &class));
        assert!(!inbound_allowed(Role::Node, &class));
        assert!(dialer_inbound_allowed(Role::Control, &class));
        assert!(!dialer_inbound_allowed(Role::Node, &class));
        assert!(outbound_allowed(Role::Control, &class));
        assert!(!outbound_allowed(Role::Node, &class));
    }

    #[test]
    fn brain_model_acl_matches_settings() {
        for (new, old) in [
            ("control.brain.options.get", "control.settings.get"),
            ("control.brain.options.result", "control.settings.result"),
            ("control.brain.model.set", "control.settings.set"),
            ("control.brain.model.result", "control.settings.result"),
            ("control.brain.model.changed", "control.settings.changed"),
        ] {
            let actual = classify(new);
            let expected = classify(old);
            assert!(actual == expected, "{new}");
            for role in [Role::Node, Role::Control] {
                assert_eq!(inbound_allowed(role, &actual), inbound_allowed(role, &expected));
                assert_eq!(dialer_inbound_allowed(role, &actual), dialer_inbound_allowed(role, &expected));
                assert_eq!(outbound_allowed(role, &actual), outbound_allowed(role, &expected));
            }
        }
    }

    #[test]
    fn email_direction_and_roles() {
        for (new, old) in [
            ("control.files.targets", "control.mcp.list"),
            ("control.files.targets.result", "control.mcp.result"),
            ("control.files.attachment.read", "control.mcp.list"),
            ("control.files.attachment.result", "control.mcp.result"),
            ("control.mcp.list", "control.schedule.list"),
            ("control.mcp.upsert", "control.schedule.upsert"),
            ("control.mcp.delete", "control.schedule.delete"),
            ("control.mcp.test", "control.schedule.run_now"),
            ("control.mcp.result", "control.schedule.result"),
            ("control.mcp.changed", "control.schedule.changed"),
            ("control.email.accounts", "control.schedule.list"),
            ("control.email.upsert", "control.schedule.upsert"),
            ("control.email.delete", "control.schedule.delete"),
            ("control.email.test", "control.schedule.run_now"),
            ("control.email.result", "control.schedule.result"),
            ("control.email.changed", "control.schedule.changed"),
        ] {
            let actual = classify(new);
            let expected = classify(old);
            assert!(actual == expected, "{new}");
            for role in [Role::Node, Role::Control] {
                assert_eq!(inbound_allowed(role, &actual), inbound_allowed(role, &expected));
                assert_eq!(dialer_inbound_allowed(role, &actual), dialer_inbound_allowed(role, &expected));
                assert_eq!(outbound_allowed(role, &actual), outbound_allowed(role, &expected));
            }
        }
    }

    #[test]
    fn voice_groups_direction_acl() {
        for (kind, request) in [
            ("control.voice.devices.get", true),
            ("control.voice.group.put", true),
            ("control.voice.group.delete", true),
            ("control.voice.devices.result", false),
        ] {
            let class = classify(kind);
            assert!(class == if request { Class::ControlRequest } else { Class::ControlPush }, "{kind}");
            assert!(!inbound_allowed(Role::Node, &class), "{kind}");
            assert!(!dialer_inbound_allowed(Role::Node, &class), "{kind}");
            assert!(!outbound_allowed(Role::Node, &class), "{kind}");
            assert_eq!(inbound_allowed(Role::Control, &class), request, "{kind}");
            assert_eq!(dialer_inbound_allowed(Role::Control, &class), !request, "{kind}");
            assert_eq!(outbound_allowed(Role::Control, &class), !request, "{kind}");
        }
    }

    #[test]
    fn schedule_direction_and_roles() {
        for kind in ["control.schedule.list", "control.schedule.upsert", "control.schedule.delete", "control.schedule.enable", "control.schedule.run_now", "control.schedule.runs"] {
            let class = classify(kind);
            assert!(class == Class::ControlRequest, "{kind}");
            assert!(inbound_allowed(Role::Control, &class));
            assert!(!inbound_allowed(Role::Node, &class));
            for role in [Role::Node, Role::Control] {
                assert!(!dialer_inbound_allowed(role, &class));
                assert!(!outbound_allowed(role, &class));
            }
        }
        for kind in ["control.schedule.result", "control.schedule.changed"] {
            let class = classify(kind);
            assert!(class == Class::ControlPush, "{kind}");
            for role in [Role::Node, Role::Control] { assert!(!inbound_allowed(role, &class)); }
            assert!(dialer_inbound_allowed(Role::Control, &class));
            assert!(!dialer_inbound_allowed(Role::Node, &class));
            assert!(outbound_allowed(Role::Control, &class));
            assert!(!outbound_allowed(Role::Node, &class));
        }
    }

    #[test]
    fn settings_changed_is_core_to_control_only() {
        let class = classify("control.settings.changed");
        assert!(class == Class::ControlPush);
        assert!(!inbound_allowed(Role::Control, &class));
        assert!(!inbound_allowed(Role::Node, &class));
        assert!(dialer_inbound_allowed(Role::Control, &class));
        assert!(!dialer_inbound_allowed(Role::Node, &class));
        assert!(outbound_allowed(Role::Control, &class));
        assert!(!outbound_allowed(Role::Node, &class));
    }

    #[test]
    fn proactive_push_is_core_to_control_only() {
        let class = classify("control.chat.push");
        assert!(!inbound_allowed(Role::Control, &class));
        assert!(!inbound_allowed(Role::Node, &class));
        assert!(dialer_inbound_allowed(Role::Control, &class));
        assert!(!dialer_inbound_allowed(Role::Node, &class));
        assert!(outbound_allowed(Role::Control, &class));
        assert!(!outbound_allowed(Role::Node, &class));
        assert!(inbound_allowed(
            Role::Control,
            &classify("control.presence")
        ));
        assert!(!inbound_allowed(Role::Node, &classify("control.presence")));
    }

    #[test]
    fn child_origins_follow_the_rule() {
        let n = |id: &str, role| Peer {
            id: id.into(),
            role,
            serial: None,
        };
        let node = n("win-desktop", Role::Node);
        for ok in ["win-desktop", "win-desktop/wsl", "win-desktop/a/b"] {
            assert!(origin_allowed(&node, ok), "{ok}");
        }
        for bad in [
            "",
            "pont",
            "pontix",
            "win-desktop/",
            "win-desktop//x",
            "win-desktop/.",
            "win-desktop/../x",
            "/win-desktop",
        ] {
            assert!(!origin_allowed(&node, bad), "{bad}");
        }
        let ctl = n("kitchen", Role::Control);
        assert!(origin_allowed(&ctl, "kitchen") && !origin_allowed(&ctl, "kitchen/x"));
    }

    /// A node client over a real WebSocket refuses binary frames from core (they are
    /// control-only), a control client accepts them.
    #[tokio::test]
    async fn dialing_node_refuses_binary_frames_and_dialing_control_accepts_them() {
        for (app, accepted) in [(None, false), (Some("control"), true)] {
            let (a, b) = tokio::io::duplex(65536);
            let server = tokio_tungstenite::accept_async(Box::new(a) as BoxIo);
            let client = tokio_tungstenite::client_async("ws://x/", Box::new(b) as BoxIo);
            let (srv, cli) = tokio::join!(server, client);
            let mut srv = srv.unwrap();
            let mut cli = Session::ws(cli.unwrap().0, Config::new("n"), None);
            let hello = Hello {
                node_id: "n".into(),
                client_version: "0".into(),
                protocol_version: 1,
                os: "linux".into(),
                child_nodes: vec![],
                protocol_minor: 0,
                app: app.map(Into::into),
                capabilities: None,
            };
            let ack = Envelope::new(
                "a",
                "core",
                None,
                Message::HelloAck(HelloAck {
                    accepted_version: 1,
                    heartbeat_interval_secs: 15,
                    server_time_ms: 0,
                    accepted_minor: 0,
                    features: vec![],
                    limits: None,
                }),
            );
            let frame = Frame {
                kind: FrameKind::Audio,
                last: false,
                stream_id: 1,
                seq: 0,
                payload: vec![1],
            };
            let bin = encode_binary_frame(&frame, 4096).unwrap();
            let hb = Envelope::new(
                "hb",
                "n",
                None,
                Message::Heartbeat(Heartbeat { timestamp_ms: 1 }),
            );
            let script = async {
                srv.next().await.unwrap().unwrap();
                srv.send(Ws::text(encode_frame(&ack).unwrap()))
                    .await
                    .unwrap();
                srv.send(Ws::binary(bin)).await.unwrap();
                srv.send(Ws::text(encode_frame(&hb).unwrap()))
                    .await
                    .unwrap();
                srv
            };
            let (r, mut srv) = tokio::join!(cli.client_hello(&hello), script);
            r.unwrap();
            match cli.next().await.unwrap() {
                Event::Frame(f) => assert!(accepted && f == frame),
                Event::Message(e) => assert!(!accepted && e.id == "hb"),
                _ => panic!(),
            }
            if !accepted {
                // the refused frame was answered `unauthorized`
                let Ws::Text(t) = srv.next().await.unwrap().unwrap() else {
                    panic!("expected text")
                };
                assert!(t.as_str().contains("unauthorized"), "{t}");
            }
        }
    }
}
