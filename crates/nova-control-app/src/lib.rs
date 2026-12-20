pub mod audio;

use nova_control_core::{ChatEvent, Status};
pub use nova_proto::{ControlTurnEvent, ControlTurnEventKind};
use serde::{Deserialize, Serialize};
use std::{net::SocketAddr, path::Path};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", content = "text", rename_all = "lowercase")]
pub enum TranscriptLine {
    Tool(String),
    Error(String),
}

#[derive(Debug, Clone, Serialize)]
pub struct TranscriptMessage {
    pub chat_id: String,
    pub role: &'static str,
    pub origin: &'static str,
    pub text: String,
    pub lines: Vec<TranscriptLine>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub position: Option<u32>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub local: bool,
}

#[derive(Debug, Default)]
pub struct Transcript {
    messages: Vec<TranscriptMessage>,
}
impl Transcript {
    pub fn messages(&self) -> &[TranscriptMessage] {
        &self.messages
    }
    pub fn start(&mut self, id: &str, text: &str) {
        for (role, text) in [("user", text), ("assistant", "")] {
            self.messages.push(TranscriptMessage {
                chat_id: id.into(),
                role,
                origin: "reply",
                text: text.into(),
                lines: Vec::new(),
                status: None,
                position: None,
                local: false,
            });
        }
    }
    pub fn apply_push(&mut self, id: &str, event: &ChatEvent) {
        if !self
            .messages
            .iter()
            .any(|m| m.chat_id == id && m.origin == "push")
        {
            self.messages.push(TranscriptMessage {
                chat_id: id.into(),
                role: "assistant",
                origin: "push",
                text: String::new(),
                lines: Vec::new(),
                status: None,
                position: None,
                local: false,
            });
        }
        self.apply_origin(id, "push", event);
    }
    pub fn apply(&mut self, id: &str, event: &ChatEvent) {
        self.apply_origin(id, "reply", event);
    }
    fn apply_origin(&mut self, id: &str, origin: &str, event: &ChatEvent) {
        let Some(message) = self
            .messages
            .iter_mut()
            .rev()
            .find(|m| m.chat_id == id && m.role == "assistant" && m.origin == origin)
        else {
            return;
        };
        match event {
            ChatEvent::Delta { text } => message.text.push_str(text),
            ChatEvent::Tool { name } => message.lines.push(TranscriptLine::Tool(name.clone())),
            ChatEvent::Final { text, aborted } => {
                message.text.clone_from(text);
                if *aborted {
                    message.lines.push(TranscriptLine::Error("Detenido".into()));
                }
            }
            ChatEvent::Error {
                code,
                message: error,
            } => message
                .lines
                .push(TranscriptLine::Error(if code == "cancelled" {
                    "Detenido".into()
                } else {
                    error.clone()
                })),
        }
    }
}

/// Shared turns, ordered by the core-assigned identifier.
#[derive(Debug, Default)]
pub struct TurnTranscript {
    pub turns: std::collections::BTreeMap<u64, Turn>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum TurnState { #[default] Queued, Running, Done, Cancelled, Error }

#[derive(Debug, Default)]
pub struct Turn {
    pub origin: String,
    pub local: bool,
    pub user: Option<String>,
    pub assistant: String,
    pub lines: Vec<TranscriptLine>,
    pub state: TurnState,
    pub position: Option<u32>,
    pub seen_events: bool,
    pub finished: bool,
}

impl Turn {
    fn reply(&mut self, event: &ChatEvent) {
        match event {
            ChatEvent::Delta { text } => self.assistant.push_str(text),
            ChatEvent::Tool { name } => self.lines.push(TranscriptLine::Tool(name.clone())),
            ChatEvent::Final { text, aborted } => {
                self.assistant.clone_from(text);
                if *aborted { self.lines.push(TranscriptLine::Error("Detenido".into())); }
                self.state = TurnState::Done;
            }
            ChatEvent::Error { code, message } => {
                self.lines.push(TranscriptLine::Error(if code == "cancelled" { "Detenido".into() } else { message.clone() }));
                self.state = if code == "cancelled" { TurnState::Cancelled } else { TurnState::Error };
            }
        }
    }
}

impl TurnTranscript {
    pub fn register_local(&mut self, id: u64, text: &str) {
        let turn = self.turns.entry(id).or_default();
        turn.local = true;
        turn.user = Some(text.into());
    }
    pub fn apply_own_reply(&mut self, id: u64, event: &ChatEvent) {
        let turn = self.turns.entry(id).or_default();
        if !turn.seen_events { turn.reply(event); }
    }
    pub fn apply_event(&mut self, event: &nova_proto::ControlTurnEvent) {
        use nova_proto::ControlTurnEventKind::*;
        let turn = self.turns.entry(event.turn_id).or_default();
        if !turn.seen_events {
            turn.assistant.clear();
            turn.lines.clear();
        }
        turn.seen_events = true;
        turn.origin.clone_from(&event.origin);
        match event.kind {
            User => { if !turn.local { turn.user.clone_from(&event.text); } }
            Queued => { turn.state = TurnState::Queued; turn.position = event.position; }
            Started => { turn.state = TurnState::Running; turn.position = None; }
            Delta => turn.reply(&ChatEvent::Delta { text: event.text.clone().unwrap_or_default() }),
            Tool => turn.reply(&ChatEvent::Tool { name: event.tool.clone().unwrap_or_default() }),
            Final => turn.reply(&ChatEvent::Final { text: event.text.clone().unwrap_or_default(), aborted: event.aborted.unwrap_or(false) }),
            Error => turn.reply(&ChatEvent::Error { code: event.code.clone().unwrap_or_default(), message: event.message.clone().unwrap_or_default() }),
            Cancelled => turn.reply(&ChatEvent::Error { code: "cancelled".into(), message: "cancelled".into() }),
        }
    }
    pub fn to_messages(&self) -> Vec<TranscriptMessage> {
        let mut messages = Vec::new();
        for (id, turn) in &self.turns {
            if let Some(text) = &turn.user {
                messages.push(TranscriptMessage { chat_id: id.to_string(), role: "user", origin: "reply", text: text.clone(), lines: Vec::new(), status: None, position: None, local: false });
            }
            let status = if turn.local && turn.finished { "done" } else { match turn.state {
                TurnState::Queued => "queued",
                TurnState::Running => "running",
                TurnState::Done | TurnState::Cancelled | TurnState::Error => "done",
            }};
            messages.push(TranscriptMessage { chat_id: id.to_string(), role: "assistant", origin: "reply", text: turn.assistant.clone(), lines: turn.lines.clone(), status: Some(status), position: turn.position, local: turn.local });
        }
        messages
    }
    pub fn reset(&mut self) { self.turns.clear(); }
}

/// A message displayed by the conversation view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConversationMessage {
    pub text: String,
    pub user: bool,
    pub push: bool,
    pub tail: bool,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum ConversationState {
    #[default]
    Idle,
    Thinking,
    Speaking,
}

pub enum ConversationEvent {
    UserSent(String),
    Delta(String),
    Final(String),
    Error(String),
    Push(String),
    Cancel,
}

#[derive(Debug, Default)]
pub struct Conversation {
    pub history: Vec<ConversationMessage>,
    pub current: Option<ConversationMessage>,
    pub state: ConversationState,
}

impl Conversation {
    fn archive(&mut self, mut message: ConversationMessage) {
        message.tail = false;
        self.history.push(message);
        if self.history.len() > 200 {
            self.history.drain(..self.history.len() - 200);
        }
    }

    fn archive_current(&mut self) {
        if let Some(message) = self.current.take() {
            self.archive(message);
        }
    }

    pub fn apply(&mut self, event: ConversationEvent) {
        match event {
            ConversationEvent::UserSent(text) => {
                self.archive_current();
                self.archive(ConversationMessage {
                    text,
                    user: true,
                    push: false,
                    tail: false,
                });
                self.state = ConversationState::Thinking;
            }
            ConversationEvent::Delta(text) => {
                let message = self.current.get_or_insert_with(|| ConversationMessage {
                    text: String::new(),
                    user: false,
                    push: false,
                    tail: true,
                });
                message.text.push_str(&text);
                self.state = ConversationState::Speaking;
            }
            ConversationEvent::Final(text) | ConversationEvent::Error(text) => {
                let message = self.current.get_or_insert_with(|| ConversationMessage {
                    text: String::new(),
                    user: false,
                    push: false,
                    tail: true,
                });
                message.text = text;
                self.state = ConversationState::Idle;
            }
            ConversationEvent::Push(text) => {
                self.archive_current();
                self.current = Some(ConversationMessage {
                    text,
                    user: false,
                    push: true,
                    tail: true,
                });
                self.state = ConversationState::Idle;
            }
            ConversationEvent::Cancel => self.state = ConversationState::Idle,
        }
    }
}

/// Visual state of the desktop companion, independent of the windowing backend.
#[derive(Debug, Default)]
pub struct AvatarState {
    streams: std::collections::HashMap<(bool, String), bool>,
    unread: bool,
}

#[derive(Debug, Clone, Copy)]
pub enum AvatarEvent<'a> {
    ChatStarted(&'a str),
    Delta(&'a str),
    Finished(&'a str),
    PushDelta(&'a str),
    PushFinished { id: &'a str, hidden: bool },
    Read,
}

impl AvatarState {
    pub fn apply(&mut self, event: AvatarEvent<'_>) {
        match event {
            AvatarEvent::ChatStarted(id) => {
                self.streams.insert((false, id.into()), false);
            }
            AvatarEvent::Delta(id) => {
                self.streams.insert((false, id.into()), true);
            }
            AvatarEvent::PushDelta(id) => {
                self.streams.insert((true, id.into()), true);
            }
            AvatarEvent::Finished(id) => {
                self.streams.remove(&(false, id.into()));
            }
            AvatarEvent::PushFinished { id, hidden } => {
                self.streams.remove(&(true, id.into()));
                self.unread |= hidden;
            }
            AvatarEvent::Read => self.unread = false,
        }
    }

    pub fn label(&self) -> &'static str {
        if self.streams.values().any(|speaking| *speaking) {
            "speaking"
        } else if !self.streams.is_empty() {
            "thinking"
        } else if self.unread {
            "attention"
        } else {
            "idle"
        }
    }
}

pub fn avatar_auto_open(user_active: bool, no_interrupt: bool) -> bool {
    !user_active && !no_interrupt
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

pub fn avatar_geometry(avatar: Rect, monitor: Rect) -> Rect {
    let width = 380.min(monitor.width);
    let height = 360.min(monitor.height);
    let x = (avatar.x + avatar.width - width)
        .max(monitor.x)
        .min(monitor.x + monitor.width - width);
    let y = (avatar.y + avatar.height - height)
        .max(monitor.y)
        .min(monitor.y + monitor.height - height);
    Rect {
        x,
        y,
        width,
        height,
    }
}

pub fn notification_body(text: &str) -> String {
    text.split_whitespace()
        .flat_map(|part| {
            part.chars()
                .filter(|c| !c.is_control())
                .chain(std::iter::once(' '))
        })
        .collect::<String>()
        .trim()
        .chars()
        .take(140)
        .collect()
}

pub fn should_send(now: u64, last_sent: Option<u64>, active: bool) -> bool {
    !active
        || last_sent.is_none_or(|last| {
            now.checked_sub(last)
                .is_some_and(|elapsed| elapsed >= 20_000)
        })
}

pub fn validate_chat(text: &str) -> Result<(), &'static str> {
    if text.trim().is_empty() {
        Err("Escribí un mensaje")
    } else if text.len() > 48 * 1024 {
        Err("El mensaje supera los 48 KiB")
    } else {
        Ok(())
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum ScreenState {
    Pairing,
    Main,
}
fn is_tailnet(ip: std::net::Ipv4Addr) -> bool {
    let octets = ip.octets();
    octets[0] == 100 && (64..=127).contains(&octets[1])
}

/// Find a Tailscale-range address on a tunnel interface.
pub fn tailscale_ipv4(addresses: &[(String, std::net::Ipv4Addr)]) -> Option<std::net::Ipv4Addr> {
    addresses.iter().find(|(name, ip)| name.starts_with("utun") && is_tailnet(*ip)).map(|(_, ip)| *ip)
}

/// Choose a usable pairing address, preferring Wi-Fi and LAN to tailnet.
pub fn pairing_ipv4(addresses: &[(String, std::net::Ipv4Addr)]) -> Option<std::net::Ipv4Addr> {
    addresses.iter().filter(|(name, ip)| {
        let o = ip.octets();
        !name.starts_with("pdp_ip") && !ip.is_unspecified() && !ip.is_loopback()
            && !(o[0] == 192 && o[1] == 0 && o[2] == 0)
            && !(o[0] == 169 && o[1] == 254)
            && (!is_tailnet(*ip) || name.starts_with("utun"))
    }).min_by_key(|(name, ip)| {
        if is_tailnet(*ip) { 3 } else if name == "en0" { 0 } else if name.starts_with("en") { 1 } else { 2 }
    }).map(|(_, ip)| *ip)
}
pub fn screen_state(status: &Status) -> ScreenState {
    match status {
        Status::Paired { .. } => ScreenState::Main,
        _ => ScreenState::Pairing,
    }
}
#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    pub listen: SocketAddr,
    pub nodes: Vec<String>,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            listen: SocketAddr::from(([0, 0, 0, 0], 7447)),
            nodes: ["linux-1", "linux-2", "win-desktop", "win-desktop/wsl"]
                .into_iter()
                .map(str::to_owned)
                .collect(),
        }
    }
}
pub fn settings(dir: &Path) -> Result<Settings, String> {
    match std::fs::read(dir.join("settings.json")) {
        Ok(data) => serde_json::from_slice(&data).map_err(|e| format!("settings.json: {e}")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Settings::default()),
        Err(e) => Err(format!("settings.json: {e}")),
    }
}
pub fn tray_state(count: u64) -> (bool, String) {
    (count > 0, format!("Nova — ⚑ {count} pendientes"))
}
