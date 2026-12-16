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
