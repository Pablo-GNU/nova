use nova_control_core::{ChatEvent, Status};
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
