use nova_control_core::{Answer, ChatEvent, Status};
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

/// Session display rules are ported from nova-cli's human renderer; keep them in sync.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "type", content = "value", rename_all = "lowercase")]
pub enum SessionLine {
    Assistant(String),
    User(String),
    Ask {
        id: String,
        kind: String,
        text: String,
        options: Vec<String>,
    },
    Notice(String),
    Tool(String),
    Error(String),
    Done(String),
}

#[derive(Debug, Default)]
pub struct SessionCursor(Option<u64>);
impl SessionCursor {
    pub fn since(&self) -> Option<u64> {
        self.0
    }
    pub fn advance(&mut self, seq: u64) {
        self.0 = Some(self.0.unwrap_or(0).max(seq));
    }
    pub fn reset(&mut self) {
        self.0 = None;
    }
}

fn session_text(content: &serde_json::Value) -> String {
    if let Some(text) = content.as_str() {
        return text.into();
    }
    content
        .as_array()
        .map(|parts| {
            parts
                .iter()
                .filter(|part| part["type"] == "text")
                .filter_map(|part| part["text"].as_str())
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}
fn session_message(message: &serde_json::Value) -> Option<SessionLine> {
    let text = session_text(&message["content"]);
    if text.is_empty() {
        return None;
    }
    match message["role"].as_str()? {
        "assistant" => Some(SessionLine::Assistant(text)),
        "user" => Some(SessionLine::User(format!("> {text}"))),
        _ => None,
    }
}
pub fn render_session_record(record: &serde_json::Value) -> Vec<SessionLine> {
    let s = |key: &str| record[key].as_str().unwrap_or("");
    let mut lines = Vec::new();
    let snapshot_question = record.get("type").is_none()
        && record["id"].is_string()
        && matches!(s("method"), "confirm" | "select" | "input" | "editor");
    if record.get("type").is_none() && !snapshot_question {
        if s("role") == "assistant" {
            if let Some(parts) = record["content"].as_array() {
                for name in parts
                    .iter()
                    .filter(|p| p["type"] == "toolCall")
                    .filter_map(|p| p["name"].as_str())
                {
                    lines.push(SessionLine::Tool(format!("· {name}")));
                }
            }
        }
        if s("role") == "toolResult" && record["isError"] == true {
            let name = record["toolName"]
                .as_str()
                .or_else(|| record["toolCallId"].as_str())
                .unwrap_or("unknown");
            lines.push(SessionLine::Error(format!(
                "! tool {name}: {}",
                session_text(&record["content"])
            )));
        } else if let Some(line) = session_message(record) {
            lines.push(line);
        }
        return lines;
    }
    let line = match if snapshot_question {
        "extension_ui_request"
    } else {
        s("type")
    } {
        "message_end" => session_message(&record["message"]),
        "extension_ui_request" => match s("method") {
            method @ ("select" | "confirm" | "input" | "editor") => {
                let mut detail = s("title").to_owned();
                for field in ["message", "placeholder", "prefill"] {
                    if !s(field).is_empty() {
                        detail.push_str(&format!(" — {}", s(field)));
                    }
                }
                let options: Vec<String> = record["options"]
                    .as_array()
                    .map(|values| {
                        values
                            .iter()
                            .filter_map(|v| v.as_str().map(str::to_owned))
                            .collect()
                    })
                    .unwrap_or_default();
                if record["options"].is_array() {
                    detail.push_str(&format!(" — {}", options.join(", ")));
                }
                Some(SessionLine::Ask {
                    id: s("id").into(),
                    kind: method.into(),
                    text: format!("? [{method}] {detail}"),
                    options,
                })
            }
            "notify" => Some(SessionLine::Notice(format!(
                "! [{}] {}",
                record["notifyType"].as_str().unwrap_or("info"),
                s("message")
            ))),
            _ => None,
        },
        "tool_execution_start" => Some(SessionLine::Tool(format!("· {}", s("toolName")))),
        "tool_execution_end" if record["isError"] == true => Some(SessionLine::Error(format!(
            "! tool {}: {}",
            s("toolName"),
            session_text(&record["result"]["content"])
        ))),
        "nova_error" => Some(SessionLine::Error(format!(
            "! {}: {}",
            s("step"),
            s("message")
        ))),
        "nova_gap" => Some(SessionLine::Error(format!(
            "! {} records dropped",
            record["dropped"]
        ))),
        "nova_reattached" => Some(SessionLine::Error("! session reattached".into())),
        "extension_error" => Some(SessionLine::Error(format!("! extension: {}", s("error")))),
        "agent_end" | "agent_settled" => Some(SessionLine::Done("— done".into())),
        _ => None,
    };
    lines.extend(line);
    lines
}

pub fn merge_nodes(configured: &[String], attention: &[String]) -> Vec<String> {
    let mut nodes = Vec::new();
    for node in configured.iter().chain(attention) {
        let node = node.trim();
        if !node.is_empty() && !nodes.iter().any(|existing| existing == node) {
            nodes.push(node.to_owned());
        }
    }
    nodes
}

pub fn parse_session_answer(choice: &str, value: Option<String>) -> Result<Answer, &'static str> {
    match choice {
        "yes" => Ok(Answer::Yes),
        "no" => Ok(Answer::No),
        "cancel" => Ok(Answer::Cancel),
        "value" => value.map(Answer::Value).ok_or("Falta la respuesta"),
        _ => Err("Respuesta desconocida"),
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
pub fn kind_label(kind: &str) -> &str {
    match kind {
        "needs_you" => "Te necesita",
        "failed" => "Falló",
        "finished" => "Terminó",
        "notice" => "Aviso",
        _ => kind,
    }
}
pub fn age(since: i64, now: i64) -> String {
    let secs = now.saturating_sub(since).max(0) / 1000;
    let (value, unit) = if secs < 60 {
        (secs, "s")
    } else if secs < 3600 {
        (secs / 60, "min")
    } else if secs < 86400 {
        (secs / 3600, "h")
    } else {
        (secs / 86400, "d")
    };
    format!("hace {value} {unit}")
}
