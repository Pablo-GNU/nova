//! A handshaken connection: gate (limits, `refusal()`, role ACL), hello, heartbeat.

use std::time::Duration;

use nova_proto::*;
use tokio::time::{timeout_at, Instant};

use crate::link::{BoxIo, Io, Link, Raw};
use crate::{Config, LinkError, Peer, MAX_JSON_DEPTH};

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
    /// Not fixed by the design; default 15 s, so a peer is offline after 45 s.
    pub heartbeat_interval_secs: u64,
    pub features: Vec<String>,
    pub limits: Option<AckLimits>,
}

impl Default for HelloPolicy {
    fn default() -> Self {
        Self {
            heartbeat_interval_secs: 15,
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

pub struct Session {
    link: Link,
    cfg: Config,
    peer: Option<Peer>,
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
    /// Reports a node sends to core.
    NodeReport,
    /// Requests core sends to a node.
    NodeRequest,
    ControlOnly,
    Other,
}

fn classify(m: &Message) -> Class {
    use Message::*;
    match m {
        Hello(_) | HelloAck(_) | Heartbeat(_) | Error(_) => Class::Common,
        InventoryReport(_) | ExecStream(_) | ExecResult(_) | FsResult(_) => Class::NodeReport,
        ExecRequest(_) | ExecStdin(_) | ExecCancel(_) | FsList(_) | FsRead(_) | FsWrite(_)
        | FsMkdir(_) => Class::NodeRequest,
        Unknown(u)
            if ["control.", "notify.", "confirm.", "avatar."]
                .iter()
                .any(|p| u.type_name.starts_with(p)) =>
        {
            Class::ControlOnly
        }
        Unknown(_) => Class::Other,
    }
}

/// nova-control §5.5 as seen by core. A node may send hello/heartbeat/error and its reports;
/// a control may send hello/heartbeat/error and control-only kinds. Requests are never
/// accepted from a peer, and core never sends a request (or a node kind) to a control.
fn inbound_allowed(role: Role, c: &Class) -> bool {
    match c {
        Class::Common | Class::Other => true,
        Class::NodeReport => role == Role::Node,
        Class::NodeRequest => false,
        Class::ControlOnly => role == Role::Control,
    }
}

fn outbound_allowed(role: Role, c: &Class) -> bool {
    match c {
        Class::Common | Class::Other => true,
        Class::NodeReport | Class::NodeRequest => role == Role::Node,
        Class::ControlOnly => role == Role::Control,
    }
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

    fn arm(&mut self, secs: u64) {
        self.ready = true;
        self.interval = (secs > 0).then(|| Duration::from_secs(secs));
        self.misses = 0;
        if let Some(iv) = self.interval {
            self.deadline = Instant::now() + iv;
        }
    }

    /// Send an envelope, applying the role ACL for the peer (core side).
    pub async fn send(&mut self, env: &Envelope) -> Result<(), LinkError> {
        if let Some(p) = &self.peer {
            if !outbound_allowed(p.role, &classify(&env.message)) {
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
        self.link
            .write_text(text.map_err(|e| LinkError::Encode(e.to_string()))?)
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
        let b = encode_binary_frame(f, self.cfg.limits.max_frame_bytes)
            .map_err(|e| LinkError::Encode(e.to_string()))?;
        self.link.write_binary(b).await
    }

    pub async fn send_heartbeat(&mut self, timestamp_ms: u64) -> Result<(), LinkError> {
        let env = Envelope::new(
            self.ids.next(),
            self.cfg.node.clone(),
            None,
            Message::Heartbeat(Heartbeat { timestamp_ms }),
        );
        self.send(&env).await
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
            let _ = self.link.write_text(t).await; // best effort: the peer may be gone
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

    /// Read one message and apply, in order: size limits, depth, major version, role ACL,
    /// `Envelope::refusal()`. Returns only what may reach a handler.
    async fn pull(&mut self) -> Result<Event, LinkError> {
        let limits = self.cfg.limits;
        let max = limits.max_envelope_bytes.max(limits.max_frame_bytes);
        loop {
            let raw = match self.interval.filter(|_| self.ready) {
                Some(iv) => match timeout_at(self.deadline, self.link.read(max)).await {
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
                None => self.link.read(max).await,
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
                    if matches!(&self.peer, Some(p) if p.role == Role::Node) {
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
                    if s.len() > limits.max_envelope_bytes + 2 {
                        self.reply_error(None, ErrorCode::Invalid, "envelope too large")
                            .await;
                        continue;
                    }
                    if json_depth(&s) > MAX_JSON_DEPTH {
                        self.reply_error(None, ErrorCode::Invalid, "nesting too deep")
                            .await;
                        continue;
                    }
                    let decoded = if self.link.is_ws() {
                        decode_frame(&s)
                    } else {
                        decode_line(&s)
                    };
                    let env = match decoded {
                        Ok(e) => e,
                        Err(ProtoError::UnsupportedVersion(v)) => {
                            self.reply_error(
                                None,
                                ErrorCode::Unsupported,
                                "unsupported protocol major",
                            )
                            .await;
                            return Err(LinkError::Version(v));
                        }
                        Err(e) => {
                            self.reply_error(None, ErrorCode::Invalid, &e.to_string())
                                .await;
                            continue;
                        }
                    };
                    let class = classify(&env.message);
                    if matches!(&self.peer, Some(p) if !inbound_allowed(p.role, &class)) {
                        let t = env.message.type_name().to_owned();
                        self.reply_error(
                            Some(&env.id),
                            ErrorCode::Unauthorized,
                            &format!("`{t}` not allowed for your role"),
                        )
                        .await;
                        continue;
                    }
                    if let Some(code) = env.refusal() {
                        // An unknown kind that answers something (has `ref`) is dropped and counted.
                        if matches!(env.message, Message::Unknown(_)) && env.r#ref.is_some() {
                            self.dropped += 1;
                        } else {
                            self.reply_error(Some(&env.id), code, "unsupported").await;
                        }
                        continue;
                    }
                    return Ok(Event::Message(env));
                }
            }
        }
    }

    async fn first_message(&mut self) -> Result<Envelope, LinkError> {
        match self.pull().await? {
            Event::Message(e) => Ok(e),
            _ => {
                self.reply_error(None, ErrorCode::Invalid, "expected hello")
                    .await;
                Err(LinkError::Handshake("expected hello".into()))
            }
        }
    }

    /// Accepting side: read `hello`, check it against the authenticated peer, answer
    /// `hello_ack` with `accepted_minor = min(both)`. The role is never read from the hello:
    /// `hello.app` must agree with the peer's role (certificate or local policy), and
    /// `hello.node_id` with its id; a mismatch is `unauthorized` and ends the handshake.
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
        if h.node_id != peer.id || !app_ok {
            let why = "hello does not match the authenticated identity";
            self.reply_error(Some(&env.id), ErrorCode::Unauthorized, why)
                .await;
            return Err(LinkError::Handshake(why.into()));
        }
        if let (Role::Control, Some(c)) = (peer.role, &h.capabilities) {
            if c.audio_out.is_none() && c.screen.is_none() && c.leds.is_none() {
                let why = "a surface needs audio_out, screen or leds";
                self.reply_error(Some(&env.id), ErrorCode::Invalid, why)
                    .await;
                return Err(LinkError::Handshake(why.into()));
            }
        }
        // `min` stays correct when PROTOCOL_MINOR is bumped (it is 0 in wire 1.0).
        #[allow(clippy::unnecessary_min_or_max)]
        let accepted_minor = h.protocol_minor.min(PROTOCOL_MINOR);
        let ack = HelloAck {
            accepted_version: PROTOCOL_VERSION,
            heartbeat_interval_secs: policy.heartbeat_interval_secs,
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
        self.arm(policy.heartbeat_interval_secs);
        Ok(Negotiated {
            accepted_minor,
            hello: h,
        })
    }

    /// Dialing side: send `hello`, wait for `hello_ack`.
    pub async fn client_hello(&mut self, hello: &Hello) -> Result<HelloAck, LinkError> {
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
